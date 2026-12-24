//! IR → Wavefront OBJ (+ MTL) with an in-house writer. The same `build` runs
//! for `validate` (option-independent issues only, the host passes no options
//! there) and `write` (option-dependent issues), so what the user is warned
//! about is exactly what gets written. Output is deterministic: no
//! timestamps, instances and groups in scene order, numbers in Rust's
//! shortest round-trip `f32` form with `-0` normalised to `0`.

use bw_math::{
    IDENTITY, Mat4, Trs, cross, dot, mat4_inverse, mat4_max_abs_diff, mat4_mul,
    mat4_transform_point, normalize,
};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub(crate) struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
    /// Depends on the export options, so only `write` (which receives them)
    /// reports it; `validate` reports the rest.
    pub by_option: bool,
}

/// Export options (schema: `export_schema` in lib.rs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Opts {
    /// Apply node world transforms (`transform = "world"`, default).
    pub world: bool,
    /// Write `v x y z r g b` vertex colours (default off).
    pub colors: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            world: true,
            colors: false,
        }
    }
}

impl Opts {
    pub(crate) fn parse(json: &str) -> Self {
        let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        Self {
            world: v.get("transform").and_then(Value::as_str) != Some("local"),
            colors: v
                .get("vertex_colors")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

pub(crate) struct Output<'a> {
    pub obj: Vec<u8>,
    pub mtl: Option<Vec<u8>>,
    /// Texture files next to the OBJ: (file name, encoded bytes).
    pub files: Vec<(String, &'a [u8])>,
}

/// What the exporter could not express about textures and material extras.
#[derive(Default)]
struct TexStats {
    occlusion: usize,
    other_uv_set: usize,
    no_pixels: usize,
    /// Textures on a pixel-less image written by their relative path only.
    kept_refs: usize,
    rotation: usize,
    sampler: usize,
    packed_mr: usize,
    mask: usize,
    /// Materials with settings only the glTF-style IR carries, by field.
    extras: BTreeSet<&'static str>,
    extras_materials: usize,
}

/// Texture statements of one export: image file names are assigned on first
/// use (`<stem>_<index>_<name>.<ext>`), so equal scenes give equal files.
struct Tex<'r, 'a> {
    r: &'r SceneReader<'a>,
    stem: &'r str,
    names: BTreeMap<usize, String>,
    st: TexStats,
}

impl<'a> Tex<'_, 'a> {
    /// `[options] file` of one map statement, or `None` when the texture
    /// cannot be written (counted in `st`).
    fn tail(&mut self, t: &RigTextureDesc, bump_scale: Option<f32>, bad: &mut usize) -> Option<String> {
        if t.uv_set != 0 {
            self.st.other_uv_set += 1;
            return None;
        }
        let idx = usize::try_from(t.image).ok()?;
        let img: ImageInfo<'a> = self.r.image(idx)?;
        let name = if img.data.is_empty() {
            // No pixels (the file was missing on import): keep the reference by its relative path.
            match img.uri.as_deref().and_then(|u| crate::tex::safe_rel(u).ok()) {
                Some(rel) => {
                    self.st.kept_refs += 1;
                    rel
                }
                None => {
                    self.st.no_pixels += 1;
                    return None;
                }
            }
        } else {
            self.names
                .entry(idx)
                .or_insert_with(|| format!("{}_{idx}_{}.{}", self.stem, crate::tex::sanitize_stem(&img.name), crate::tex::ext_for(&img.mime_type, img.data)))
                .clone()
        };
        let mut s = String::new();
        if let Some(b) = bump_scale.filter(|b| *b != 1.0) {
            s.push_str("-bm ");
            num(&mut s, b, bad);
            s.push(' ');
        }
        if t.has_transform != 0 {
            if t.rotation != 0.0 {
                self.st.rotation += 1;
            }
            // IR transforms act on top-left coordinates, OBJ's -o/-s on bottom-left ones.
            let (o, sc) = ([t.offset[0], 1.0 - t.scale[1] - t.offset[1]], t.scale);
            if o != [0.0, 0.0] {
                s.push_str("-o ");
                for v in o {
                    num(&mut s, v, bad);
                    s.push(' ');
                }
            }
            if sc != [1.0, 1.0] {
                s.push_str("-s ");
                for v in sc {
                    num(&mut s, v, bad);
                    s.push(' ');
                }
            }
        }
        match (t.wrap_u, t.wrap_v) {
            (RIG_WRAP_REPEAT, RIG_WRAP_REPEAT) => {}
            (RIG_WRAP_CLAMP_TO_EDGE, RIG_WRAP_CLAMP_TO_EDGE) => s.push_str("-clamp on "),
            _ => self.st.sampler += 1,
        }
        if t.mag_filter != RIG_FILTER_UNSET || t.min_filter != RIG_FILTER_UNSET {
            self.st.sampler += 1;
        }
        s.push_str(&name);
        Some(s)
    }
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn add(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.0.push(Issue {
            category,
            severity,
            code,
            message,
            by_option: false,
        });
    }
    fn add_opt(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.0.push(Issue {
            category,
            severity,
            code,
            message,
            by_option: true,
        });
    }
}

const GENERATOR: &str = concat!("Bonewrite OBJ exporter ", env!("CARGO_PKG_VERSION"));

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r, Opts::default(), "x.mtl", "x")
        .1
        .into_iter()
        .filter(|i| !i.by_option)
        .collect()
}

/// The `.mtl` path next to `path` (same directory and stem).
pub(crate) fn mtl_path(path: &str) -> String {
    let split = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let (dir, file) = path.split_at(split);
    let stem = match file.rfind('.') {
        Some(i) if i > 0 => &file[..i],
        _ => file,
    };
    let p = format!("{dir}{stem}.mtl");
    if p == path { format!("{path}.mtl") } else { p }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, opts: Opts) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building OBJ");
    let mtl = mtl_path(path);
    let name = file_name(path);
    let stem = match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    };
    let (out, issues) = build(&r, opts, file_name(&mtl), stem);
    for i in issues
        .iter()
        .filter(|i| i.by_option || i.category == RIG_CAT_ERROR)
    {
        let (c, m) = (c_string(i.code), c_string(&i.message));
        (host.raw().scene_report)(
            scene as *mut RigScene,
            i.category,
            i.severity,
            c.as_ptr(),
            m.as_ptr(),
        );
    }
    let Some(out) = out else {
        return Err(RIG_ERR_FORMAT);
    };
    host.checkpoint(0.8, "writing")?;
    // Images and the library first, so a failure never leaves an OBJ naming a missing file.
    let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
    for (file, data) in &out.files {
        host.write_file(&format!("{dir}{file}"), data)?;
    }
    if let Some(m) = &out.mtl {
        host.write_file(&mtl, m)?;
    }
    host.write_file(path, &out.obj)?;
    host.progress(1.0, "OBJ written");
    Ok(())
}

// ------------------------------------------------------------------ helpers

fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let n = nodes.len();
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    for i in 0..n {
        let mut chain = vec![i];
        while let Some(&c) = chain.last() {
            match usize::try_from(nodes[c].parent)
                .ok()
                .filter(|&p| p < n && world[p].is_none() && chain.len() <= n)
            {
                Some(p) if !chain.contains(&p) => chain.push(p),
                _ => break,
            }
        }
        for &c in chain.iter().rev() {
            if world[c].is_none() {
                let l = Trs {
                    t: nodes[c].local.t,
                    r: nodes[c].local.r,
                    s: nodes[c].local.s,
                }
                .to_mat4();
                let pw = usize::try_from(nodes[c].parent)
                    .ok()
                    .filter(|&p| p < n && p != c)
                    .and_then(|p| world[p]);
                world[c] = Some(pw.map_or(l, |p| mat4_mul(&p, &l)));
            }
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}

/// Control characters become `_`; the result is trimmed. `changed` is set
/// when the name differs, or was empty and replaced by `fallback`.
fn clean_name(name: &str, fallback: &str, changed: &mut usize) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    let s = s.trim();
    let out = if s.is_empty() {
        fallback.to_string()
    } else {
        s.to_string()
    };
    if out != name {
        *changed += 1;
    }
    out
}

/// `name`, or `name.001`, `name.002`, … if taken. Returns whether it changed.
fn unique(used: &mut BTreeSet<String>, name: String) -> (String, bool) {
    if used.insert(name.clone()) {
        return (name, false);
    }
    let mut k = 1usize;
    loop {
        let c = format!("{name}.{k:03}");
        if used.insert(c.clone()) {
            return (c, true);
        }
        k += 1;
    }
}

fn num(out: &mut String, v: f32, bad: &mut usize) {
    let v = if v.is_finite() {
        v + 0.0 // -0.0 -> 0.0
    } else {
        *bad += 1;
        0.0
    };
    let _ = write!(out, "{v}");
}

fn det3(m: &Mat4) -> f64 {
    dot(
        cross([m[0], m[1], m[2]], [m[4], m[5], m[6]]),
        [m[8], m[9], m[10]],
    )
}

/// Rows of the matrix that maps a normal to world space: the inverse
/// transpose of the upper 3x3 (the matrix itself when singular).
fn normal_matrix(m: &Mat4) -> ([[f64; 3]; 3], bool) {
    match mat4_inverse(m) {
        Some(i) => (
            std::array::from_fn(|r| std::array::from_fn(|c| i[r * 4 + c])),
            true,
        ),
        None => (
            std::array::from_fn(|r| std::array::from_fn(|c| m[c * 4 + r])),
            false,
        ),
    }
}

struct Prep<'a> {
    m: MeshInfo<'a>,
    name: String,
    normals: Option<&'a [f32]>,
    uvs: Option<&'a [f32]>,
    colors: Option<&'a [f32]>,
    /// Triangles per material (`None` = unassigned), in submesh order.
    groups: Vec<(Option<usize>, Vec<[u32; 3]>)>,
}

// ------------------------------------------------------------------ build

pub(crate) fn build<'a>(r: &SceneReader<'a>, opts: Opts, mtl_name: &str, stem: &str) -> (Option<Output<'a>>, Vec<Issue>) {
    let mut is = Issues::default();
    let mut tex = Tex { r, stem, names: BTreeMap::new(), st: TexStats::default() };
    if r.animation_count() > 0 {
        let channels: usize = (0..r.animation_count()).filter_map(|i| r.animation(i)).map(|(_, c)| c).sum();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "OBJ_ANIMATIONS_DROPPED",
            format!("{} animation clip(s) with {channels} channel(s) not written: OBJ has no animation", r.animation_count()),
        );
    }
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let mesh_count = r.mesh_count();
    let mat_count = r.material_count();

    // Scene-level data OBJ cannot carry.
    let sk = r.skeleton_count();
    if sk > 0 {
        let bones: usize = (0..sk).filter_map(|s| r.skeleton(s)).map(|(_, n)| n).sum();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "OBJ_SKELETONS_DROPPED",
            format!("{sk} skeleton(s) with {bones} bone(s) not written: OBJ has no skeleton"),
        );
    }
    if r.extension_count() > 0 {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "OBJ_EXTENSIONS_DROPPED",
            format!("{} extension-bag entr(y/ies) have no OBJ representation; use .bonewrite or glTF to keep them", r.extension_count()),
        );
    }

    // Materials -> MTL.
    let mut changed = 0usize;
    let mut used_mat = BTreeSet::new();
    let mut renamed = 0usize;
    let mut mat_names = Vec::with_capacity(mat_count);
    let mut mtl = String::new();
    if mat_count > 0 {
        let _ = writeln!(
            mtl,
            "# {GENERATOR}\n# Kd = base colour, d = alpha, Pm = metallic, Pr = roughness (PBR extension keys)"
        );
    }
    let mut bad = 0usize;
    for k in 0..mat_count {
        let m = r.material(k).unwrap_or(MaterialInfo {
            name: String::new(),
            base_color: [0.8, 0.8, 0.8, 1.0],
            metallic: 0.0,
            roughness: 0.5,
        });
        let n = clean_name(&m.name, &format!("material_{k}"), &mut changed);
        let (n, dup) = unique(&mut used_mat, n);
        renamed += dup as usize;
        let _ = writeln!(mtl, "\nnewmtl {n}");
        let ext = r.material_ext(k).unwrap_or_default();
        let slot = |s| r.material_texture(k, s);
        let (t_kd, t_n, t_ke, t_mr, t_ao) = (
            slot(RIG_TEX_BASE_COLOR),
            slot(RIG_TEX_NORMAL),
            slot(RIG_TEX_EMISSIVE),
            slot(RIG_TEX_METALLIC_ROUGHNESS),
            slot(RIG_TEX_OCCLUSION),
        );
        let mut lines: Vec<(&str, Vec<f32>)> = vec![
            ("Kd", m.base_color[..3].to_vec()),
            ("d", m.base_color[3..].to_vec()),
            ("Pm", vec![m.metallic]),
            ("Pr", vec![m.roughness]),
        ];
        if ext.emissive_factor != [0.0; 3] || t_ke.is_some() {
            lines.push(("Ke", ext.emissive_factor.to_vec()));
        }
        for (key, vals) in &lines {
            mtl.push_str(key);
            for v in vals {
                mtl.push(' ');
                num(&mut mtl, *v, &mut bad);
            }
            mtl.push('\n');
        }
        let mut extras = BTreeSet::new();
        let mut alpha_by_map = false;
        if let Some(t) = &t_kd
            && let Some(tail) = tex.tail(t, None, &mut bad)
        {
            let _ = writeln!(mtl, "map_Kd {tail}");
            if ext.alpha_mode != RIG_ALPHA_OPAQUE {
                let _ = writeln!(mtl, "map_d {tail}");
                alpha_by_map = true;
                if ext.alpha_mode == RIG_ALPHA_MASK {
                    tex.st.mask += 1;
                }
            }
        }
        let mut normal_written = false;
        if let Some(t) = &t_n
            && let Some(tail) = tex.tail(t, Some(ext.normal_scale), &mut bad)
        {
            let _ = writeln!(mtl, "map_Bump {tail}");
            normal_written = true;
        }
        if let Some(t) = &t_ke
            && let Some(tail) = tex.tail(t, None, &mut bad)
        {
            let _ = writeln!(mtl, "map_Ke {tail}");
        }
        if let Some(t) = &t_mr
            && let Some(tail) = tex.tail(t, None, &mut bad)
        {
            let _ = writeln!(mtl, "map_Pr {tail}\nmap_Pm {tail}");
            tex.st.packed_mr += 1;
        }
        tex.st.occlusion += usize::from(t_ao.is_some());
        if ext.occlusion_strength != 1.0 {
            extras.insert("occlusion_strength");
        }
        if ext.normal_scale != 1.0 && !normal_written {
            extras.insert("normal_scale");
        }
        if ext.double_sided != 0 {
            extras.insert("double_sided");
        }
        if ext.alpha_mode != RIG_ALPHA_OPAQUE && !alpha_by_map {
            extras.insert("alpha_mode (only the d factor is written)");
        }
        if ext.alpha_mode == RIG_ALPHA_MASK && ext.alpha_cutoff != 0.5 {
            extras.insert("alpha_cutoff");
        }
        if !extras.is_empty() {
            tex.st.extras_materials += 1;
            tex.st.extras.extend(extras);
        }
        mat_names.push(n);
    }
    if mat_count > 0 {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "OBJ_MATERIALS_WRITTEN",
            format!("{mat_count} material(s) written to {mtl_name} (Kd, d, Ke, Pm, Pr and texture maps); other viewers may ignore Pm/Pr"),
        );
    }
    let st = &tex.st;
    if !tex.names.is_empty() {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "OBJ_IMAGES_WRITTEN",
            format!("{} texture image file(s) written next to the OBJ as <name>_<index>_<image>.<ext>", tex.names.len()),
        );
    }
    let image_total = r.image_count();
    if image_total > tex.names.len() {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "OBJ_IMAGES_DROPPED",
            format!("{} of {image_total} image(s) not written: not used by a texture OBJ can express, or without pixels", image_total - tex.names.len()),
        );
    }
    if st.occlusion > 0 || st.other_uv_set > 0 {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "OBJ_TEXTURES_DROPPED",
            format!("{} occlusion texture(s) (MTL has no occlusion map) and {} texture(s) on a UV set other than the first (OBJ carries one UV set) not written", st.occlusion, st.other_uv_set),
        );
    }
    if st.no_pixels > 0 {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "OBJ_IMAGE_DATA_MISSING",
            format!("{} texture(s) reference an image without pixels and without a usable relative path (its file was missing on import); their map statements are not written", st.no_pixels),
        );
    }
    if st.kept_refs > 0 {
        is.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "OBJ_IMAGE_REFERENCE_KEPT",
            format!("{} texture(s) reference an image without pixels; the map statement names its original relative path and no file is written", st.kept_refs),
        );
    }
    if st.rotation > 0 {
        is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "OBJ_UV_ROTATION_DROPPED", format!("{} texture transform(s) with a rotation: MTL has -o/-s only, the rotation is not written", st.rotation));
    }
    if st.sampler > 0 {
        is.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "OBJ_SAMPLER_APPROXIMATED", format!("{} texture(s) with filters or mirrored/mixed wrapping: MTL has only -clamp, so they are written as repeat (or clamp when both axes clamp)", st.sampler));
    }
    if st.packed_mr > 0 {
        is.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "OBJ_MR_TEXTURE_APPROXIMATED", format!("{} packed metallic-roughness texture(s) written as map_Pr and map_Pm naming one image (G = roughness, B = metallic; other tools may read them as plain maps)", st.packed_mr));
    }
    if st.mask > 0 {
        is.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "OBJ_ALPHA_MODE_APPROXIMATED", format!("{} Mask material(s) written with map_d (re-imported as Blend): MTL has no alpha cutoff", st.mask));
    }
    if st.extras_materials > 0 {
        let list: Vec<&str> = st.extras.iter().copied().collect();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "OBJ_MATERIAL_EXTRAS_DROPPED",
            format!("{} material(s) with settings MTL cannot carry not written: {}", st.extras_materials, list.join(", ")),
        );
    }
    if renamed > 0 {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "OBJ_MATERIAL_NAMES_DEDUPLICATED",
            format!("{renamed} duplicate material name(s) given a numeric suffix"),
        );
    }

    // Meshes: per-mesh preparation (once, however many nodes instance it).
    let mut preps: Vec<Option<Prep>> = Vec::with_capacity(mesh_count);
    let (mut skins, mut morphs, mut extra_uv, mut tangents, mut colored, mut extra_col, mut alpha) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (
        mut empty,
        mut trailing,
        mut bad_tris,
        mut bad_sub,
        mut overlap,
        mut bad_mat,
        mut no_faces,
    ) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut names_changed = 0usize;
    for mi in 0..mesh_count {
        let Some(m) = r.mesh(mi) else {
            preps.push(None);
            continue;
        };
        let vc = m.positions.len();
        if vc == 0 {
            empty += 1;
            preps.push(None);
            continue;
        }
        if m.skin_skeleton >= 0 || r.skin(mi).is_some() {
            skins += 1;
        }
        morphs += m.morph_count;
        extra_uv += m.uv_set_count.saturating_sub(1);
        if r.vertex_attr(mi, RIG_ATTR_TANGENT, 0)
            .is_some_and(|t| !t.is_empty())
        {
            tangents += 1;
        }
        let attr = |kind, set, n: usize| r.vertex_attr(mi, kind, set).filter(|a| a.len() == vc * n);
        let uvs = if m.uv_set_count > 0 {
            attr(RIG_ATTR_UV, 0, 2)
        } else {
            None
        };
        let normals = attr(RIG_ATTR_NORMAL, 0, 3);
        let has_colors = m.color_set_count > 0 && attr(RIG_ATTR_COLOR, 0, 4).is_some();
        let colors = if has_colors {
            attr(RIG_ATTR_COLOR, 0, 4)
        } else {
            None
        };
        if has_colors {
            colored += 1;
            if opts.colors {
                extra_col += m.color_set_count - 1;
                if colors.is_some_and(|c| c.chunks(4).any(|p| p[3] != 1.0)) {
                    alpha += 1;
                }
            }
        }

        // Triangles per material.
        let len = m.indices.len();
        trailing += len % 3;
        let tri_count = len / 3;
        let tris: Vec<[u32; 3]> = m.indices.as_chunks::<3>().0.to_vec();
        let ok_tri: Vec<bool> = tris
            .iter()
            .map(|t| t.iter().all(|&i| (i as usize) < vc))
            .collect();
        bad_tris += ok_tri.iter().filter(|o| !**o).count();
        let mut taken = vec![false; tri_count];
        let mut groups: Vec<(Option<usize>, Vec<[u32; 3]>)> = Vec::new();
        for k in 0..m.submesh_count {
            let Some((start, count, mat)) = r.submesh(mi, k) else {
                continue;
            };
            let (s, c) = (start as usize, count as usize);
            if s % 3 != 0 || c % 3 != 0 || s + c > len {
                bad_sub += 1;
                continue;
            }
            let mat = match usize::try_from(mat) {
                Ok(x) if x < mat_count => Some(x),
                Ok(_) => {
                    bad_mat += 1;
                    None
                }
                Err(_) => None,
            };
            let mut g = Vec::new();
            for t in s / 3..(s + c) / 3 {
                if taken[t] {
                    overlap += 1;
                } else {
                    taken[t] = true;
                    if ok_tri[t] {
                        g.push(tris[t]);
                    }
                }
            }
            if !g.is_empty() {
                groups.push((mat, g));
            }
        }
        let rest: Vec<[u32; 3]> = (0..tri_count)
            .filter(|&t| !taken[t] && ok_tri[t])
            .map(|t| tris[t])
            .collect();
        if !rest.is_empty() {
            groups.push((None, rest));
        }
        if groups.is_empty() {
            no_faces += 1;
        }
        let name = clean_name(
            &r.mesh_name(mi).unwrap_or_default(),
            &format!("mesh_{mi}"),
            &mut names_changed,
        );
        preps.push(Some(Prep {
            m,
            name,
            normals,
            uvs,
            colors,
            groups,
        }));
    }
    let mut dropped = |n: usize, sev, code: &'static str, what: &str| {
        if n > 0 {
            is.add(
                RIG_CAT_DROPPED,
                sev,
                code,
                what.replace("{n}", &n.to_string()),
            );
        }
    };
    dropped(
        empty,
        RIG_SEV_MEDIUM,
        "OBJ_EMPTY_MESH",
        "{n} mesh(es) without vertices not written",
    );
    dropped(
        skins,
        RIG_SEV_HIGH,
        "OBJ_SKIN_WEIGHTS_DROPPED",
        "skin weights of {n} mesh(es) not written: OBJ has no skinning",
    );
    dropped(
        morphs,
        RIG_SEV_MEDIUM,
        "OBJ_MORPHS_DROPPED",
        "{n} morph target(s) not written: OBJ has no morph targets",
    );
    dropped(
        extra_uv,
        RIG_SEV_MEDIUM,
        "OBJ_UV_SETS_DROPPED",
        "{n} UV set(s) beyond the first not written: OBJ carries one UV set",
    );
    dropped(
        tangents,
        RIG_SEV_LOW,
        "OBJ_TANGENTS_DROPPED",
        "tangents of {n} mesh(es) not written: OBJ has no tangents",
    );
    dropped(
        trailing,
        RIG_SEV_LOW,
        "OBJ_TRAILING_INDICES",
        "{n} trailing index(es) not forming a triangle not written",
    );
    dropped(
        bad_tris,
        RIG_SEV_MEDIUM,
        "OBJ_BAD_TRIANGLES",
        "{n} triangle(s) with an out-of-range vertex index not written",
    );
    dropped(
        bad_mat,
        RIG_SEV_LOW,
        "OBJ_MATERIAL_INDEX_INVALID",
        "{n} submesh(es) name a material that does not exist; written without one",
    );
    if bad_sub > 0 {
        is.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "OBJ_SUBMESH_INVALID",
            format!("{bad_sub} submesh range(s) are not whole triangles inside the index buffer; their triangles are written without a material"),
        );
    }
    if overlap > 0 {
        is.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "OBJ_SUBMESH_OVERLAP",
            format!("{overlap} triangle(s) lie in several submeshes; written once, in the first"),
        );
    }
    if no_faces > 0 {
        is.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "OBJ_NO_FACES",
            format!("{no_faces} mesh(es) have vertices but no triangles; written as bare vertices (OBJ importers, including Bonewrite's, drop them)"),
        );
    }
    if names_changed > 0 {
        is.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "OBJ_NAMES_SANITIZED", format!("{names_changed} name(s) had control characters replaced or were empty and got a generated name"));
    }
    if changed > 0 {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "OBJ_MATERIAL_NAMES_SANITIZED",
            format!("{changed} material name(s) had control characters replaced or were empty"),
        );
    }
    if colored > 0 && !opts.colors {
        is.add_opt(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "OBJ_COLORS_DROPPED",
            format!("vertex colours of {colored} mesh(es) not written (enable the vertex_colors option for the `v x y z r g b` extension)"),
        );
    }
    if extra_col > 0 {
        is.add_opt(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "OBJ_COLOR_SETS_DROPPED",
            format!("{extra_col} colour set(s) beyond the first not written"),
        );
    }
    if alpha > 0 {
        is.add_opt(RIG_CAT_DROPPED, RIG_SEV_LOW, "OBJ_COLOR_ALPHA_DROPPED", format!("vertex colour alpha of {alpha} mesh(es) not written: the extension carries r g b only"));
    }

    // Instances: one per mesh-bearing node (world), else each mesh once.
    let worlds = node_worlds(&nodes);
    let mut insts: Vec<(usize, Mat4)> = Vec::new();
    let mut referenced = vec![false; mesh_count];
    if opts.world {
        for (i, n) in nodes.iter().enumerate() {
            if let Some(m) = usize::try_from(n.mesh).ok().filter(|&m| m < mesh_count) {
                referenced[m] = true;
                if preps[m].is_some() {
                    insts.push((m, worlds[i]));
                }
            }
        }
        let flat = nodes.iter().filter(|n| n.parent >= 0 || n.mesh < 0).count();
        if flat > 0 {
            is.add_opt(RIG_CAT_CONVERTED, RIG_SEV_INFO, "OBJ_HIERARCHY_FLATTENED", format!("{flat} node(s) are parents or carry no mesh; OBJ has no node hierarchy, so only meshes are written"));
        }
        let unplaced = (0..mesh_count)
            .filter(|&m| !referenced[m] && preps[m].is_some())
            .count();
        if unplaced > 0 {
            is.add_opt(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "OBJ_MESH_WITHOUT_NODE",
                format!(
                    "{unplaced} mesh(es) are not used by any node; written in their own coordinates"
                ),
            );
        }
    } else {
        let mut applied = false;
        for (i, n) in nodes.iter().enumerate() {
            if let Some(m) = usize::try_from(n.mesh).ok().filter(|&m| m < mesh_count) {
                referenced[m] = true;
                applied |= mat4_max_abs_diff(&worlds[i], &IDENTITY) > 0.0;
            }
        }
        if applied {
            is.add_opt(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "OBJ_NODE_TRANSFORMS_NOT_APPLIED", "transform = local: node transforms are not applied; meshes are written in their own coordinates".into());
        }
        let instanced = nodes
            .iter()
            .filter(|n| usize::try_from(n.mesh).is_ok_and(|m| m < mesh_count))
            .count();
        if instanced > referenced.iter().filter(|x| **x).count() {
            is.add_opt(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "OBJ_INSTANCES_MERGED",
                "transform = local: meshes used by several nodes are written once".into(),
            );
        }
    }
    if opts.world {
        for m in 0..mesh_count {
            if !referenced[m] && preps[m].is_some() {
                insts.push((m, IDENTITY));
            }
        }
    } else {
        insts = (0..mesh_count)
            .filter(|&m| preps[m].is_some())
            .map(|m| (m, IDENTITY))
            .collect();
    }

    let mut obj = String::new();
    let _ = writeln!(
        obj,
        "# {GENERATOR}\n# units: metres, right-handed, Y-up (the canonical scene space)"
    );
    if mat_count > 0 {
        let _ = writeln!(obj, "mtllib {mtl_name}");
    }
    let mut used_obj = BTreeSet::new();
    let (mut v_off, mut vt_off, mut vn_off) = (0usize, 0usize, 0usize);
    let mut cur_mat: Option<usize> = None;
    let (mut applied, mut flipped, mut singular, mut resets, mut names_dup) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut bad_values = bad;
    let mut total_verts = 0usize;
    for (mi, world) in &insts {
        let Some(p) = preps[*mi].as_ref() else {
            continue;
        };
        let vc = p.m.positions.len();
        let identity = mat4_max_abs_diff(world, &IDENTITY) == 0.0;
        let (nm, invertible) = normal_matrix(world);
        if !identity {
            applied += 1;
        }
        if !invertible {
            singular += 1;
        }
        let flip = det3(world) < 0.0;
        if flip {
            flipped += 1;
        }
        let (name, dup) = unique(&mut used_obj, p.name.clone());
        names_dup += dup as usize;
        let _ = writeln!(obj, "o {name}");
        for (i, q) in p.m.positions.iter().enumerate() {
            let w: [f32; 3] = if identity {
                *q
            } else {
                mat4_transform_point(world, q.map(f64::from)).map(|x| x as f32)
            };
            obj.push('v');
            for x in w {
                obj.push(' ');
                num(&mut obj, x, &mut bad_values);
            }
            if let Some(c) = p.colors.filter(|_| opts.colors) {
                for x in &c[i * 4..i * 4 + 3] {
                    obj.push(' ');
                    num(&mut obj, *x, &mut bad_values);
                }
            }
            obj.push('\n');
        }
        if let Some(uv) = p.uvs {
            for t in uv.chunks(2) {
                obj.push_str("vt ");
                num(&mut obj, t[0], &mut bad_values);
                obj.push(' ');
                num(&mut obj, 1.0 - t[1], &mut bad_values); // IR is top-left, OBJ bottom-left
                obj.push('\n');
            }
        }
        if let Some(ns) = p.normals {
            for n in ns.chunks(3) {
                let n = xform_normal(n, identity, &nm);
                obj.push_str("vn");
                for x in n {
                    obj.push(' ');
                    num(&mut obj, x, &mut bad_values);
                }
                obj.push('\n');
            }
        }
        for (mat, tris) in &p.groups {
            if *mat != cur_mat {
                match mat {
                    Some(k) => {
                        let _ = writeln!(obj, "usemtl {}", mat_names[*k]);
                    }
                    None => {
                        obj.push_str("usemtl\n");
                        resets += 1;
                    }
                }
                cur_mat = *mat;
            }
            for t in tris {
                let mut c = *t;
                if flip {
                    c.swap(1, 2);
                }
                obj.push('f');
                for i in c {
                    let i = i as usize;
                    let _ = write!(obj, " {}", v_off + i + 1);
                    match (p.uvs.is_some(), p.normals.is_some()) {
                        (true, true) => {
                            let _ = write!(obj, "/{}/{}", vt_off + i + 1, vn_off + i + 1);
                        }
                        (true, false) => {
                            let _ = write!(obj, "/{}", vt_off + i + 1);
                        }
                        (false, true) => {
                            let _ = write!(obj, "//{}", vn_off + i + 1);
                        }
                        (false, false) => {}
                    }
                }
                obj.push('\n');
            }
        }
        v_off += vc;
        if p.uvs.is_some() {
            vt_off += vc;
        }
        if p.normals.is_some() {
            vn_off += vc;
        }
        total_verts += vc;
    }

    if bad_values > 0 {
        is.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_HIGH,
            "OBJ_NON_FINITE_VALUES",
            format!("{bad_values} non-finite value(s) (NaN or infinity) cannot be written and were replaced by 0"),
        );
    }
    if names_dup > 0 {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "OBJ_NAMES_DEDUPLICATED",
            format!("{names_dup} object name(s) used more than once were given a numeric suffix"),
        );
    }
    if opts.world && applied > 0 {
        is.add_opt(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "OBJ_WORLD_TRANSFORMS_APPLIED",
            format!("node world transforms applied to {applied} object(s) (transform = world)"),
        );
    }
    if flipped > 0 {
        is.add_opt(RIG_CAT_CONVERTED, RIG_SEV_LOW, "OBJ_MIRROR_WINDING_FLIPPED", format!("{flipped} object(s) have a mirroring transform; triangle winding flipped to keep faces outward"));
    }
    if singular > 0 {
        is.add_opt(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "OBJ_SINGULAR_TRANSFORM", format!("{singular} object(s) have a non-invertible transform; their normals were transformed by the matrix itself"));
    }
    if resets > 0 {
        is.add_opt(RIG_CAT_CONVERTED, RIG_SEV_INFO, "OBJ_USEMTL_RESET", format!("{resets} bare `usemtl` statement(s) written to end a material run for unassigned faces"));
    }
    if total_verts == 0 {
        is.add(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "OBJ_NO_GEOMETRY",
            "the scene has no mesh with vertices; an OBJ without geometry is not written".into(),
        );
        return (None, is.0);
    }
    let mtl_bytes = (mat_count > 0).then(|| mtl.into_bytes());
    let files: Vec<(String, &'a [u8])> = tex
        .names
        .iter()
        .filter_map(|(&i, n)| r.image(i).map(|img| (n.clone(), img.data)))
        .collect();
    (
        Some(Output {
            obj: obj.into_bytes(),
            mtl: mtl_bytes,
            files,
        }),
        is.0,
    )
}

/// Transform a stored normal by the normal matrix and renormalise (a
/// degenerate result keeps the original).
fn xform_normal(n: &[f32], identity: bool, nm: &[[f64; 3]; 3]) -> [f32; 3] {
    let n = [n[0], n[1], n[2]];
    if identity {
        return n;
    }
    let v = n.map(f64::from);
    let w: [f64; 3] = std::array::from_fn(|r| nm[r][0] * v[0] + nm[r][1] * v[1] + nm[r][2] * v[2]);
    normalize(w).map_or(n, |u| u.map(|x| x as f32))
}
