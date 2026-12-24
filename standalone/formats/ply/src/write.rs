//! IR -> PLY. One file: every mesh instance merged with its node's world
//! transform applied. The same `build` runs for `validate` (issues only) and
//! `write`, so the user is warned about exactly what gets written. Output is
//! deterministic: no timestamps, fixed property order, shortest round-trip
//! float text in ASCII.

use bw_math::{IDENTITY, Mat4, Trs, mat4_mul, mat4_transform_point};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;

pub(crate) const GENERATOR: &str = concat!("Bonewrite PLY exporter ", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Ascii,
    Little,
    Big,
}

impl Format {
    fn keyword(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::Little => "binary_little_endian",
            Self::Big => "binary_big_endian",
        }
    }
}

/// Parse the export options JSON (already validated against the schema by
/// the host; a direct caller with bad text gets the default).
pub(crate) fn parse_format(json: &str) -> Format {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    match v.get("format").and_then(serde_json::Value::as_str) {
        Some("ascii") => Format::Ascii,
        Some("binary_big_endian") => Format::Big,
        _ => Format::Little,
    }
}

pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Merged {
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    pub uvs: Option<Vec<[f32; 2]>>,
    pub colors: Option<Vec<[f32; 4]>>,
    pub indices: Vec<u32>,
}

fn trs_of(t: &RigTrs) -> Trs {
    Trs { t: t.t, r: t.r, s: t.s }
}

/// World matrix of every node (parents resolved iteratively; cycles and
/// dangling parents fall back to the local transform).
fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let n = nodes.len();
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    for i in 0..n {
        let mut chain = vec![i];
        while let Some(&c) = chain.last() {
            match usize::try_from(nodes[c].parent).ok().filter(|&p| p < n && world[p].is_none() && chain.len() <= n) {
                Some(p) if !chain.contains(&p) => chain.push(p),
                _ => break,
            }
        }
        for &c in chain.iter().rev() {
            if world[c].is_none() {
                let l = trs_of(&nodes[c].local).to_mat4();
                let pw = usize::try_from(nodes[c].parent).ok().filter(|&p| p < n && p != c).and_then(|p| world[p]);
                world[c] = Some(pw.map_or(l, |p| mat4_mul(&p, &l)));
            }
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}

fn det3(m: &Mat4) -> f64 {
    // Column-major: element (r, c) = m[c * 4 + r].
    let a = |r: usize, c: usize| m[c * 4 + r];
    a(0, 0) * (a(1, 1) * a(2, 2) - a(1, 2) * a(2, 1)) - a(0, 1) * (a(1, 0) * a(2, 2) - a(1, 2) * a(2, 0))
        + a(0, 2) * (a(1, 0) * a(2, 1) - a(1, 1) * a(2, 0))
}

/// Normal matrix (cofactor of the upper 3x3, sign-corrected so that a
/// mirroring transform keeps normals pointing outwards), row-major 3x3.
fn normal_matrix(m: &Mat4) -> [[f64; 3]; 3] {
    let a = |r: usize, c: usize| m[c * 4 + r];
    let cof = |r: usize, c: usize| {
        let (r1, r2) = ((r + 1) % 3, (r + 2) % 3);
        let (c1, c2) = ((c + 1) % 3, (c + 2) % 3);
        a(r1, c1) * a(r2, c2) - a(r1, c2) * a(r2, c1)
    };
    let sign = if det3(m) < 0.0 { -1.0 } else { 1.0 };
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = sign * cof(r, c);
        }
    }
    out
}

struct Instance {
    mesh: usize,
    world: Mat4,
}

pub(crate) struct Plan {
    pub merged: Merged,
    pub issues: Vec<Issue>,
    pub fatal: bool,
    /// Index of the image written as the mesh's base-colour texture.
    pub texture: Option<usize>,
}

fn quantise(c: f32) -> u8 {
    (f64::from(c).clamp(0.0, 1.0) * 255.0).round() as u8
}

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r).issues
}

pub(crate) fn build(r: &SceneReader) -> Plan {
    let mut issues = Vec::new();
    let mut issue = |category, severity, code, message: String| issues.push(Issue { category, severity, code, message });
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let mesh_count = r.mesh_count();
    let worlds = node_worlds(&nodes);

    // Instances in node order; meshes no node refers to export untransformed.
    let mut inst: Vec<Instance> = Vec::new();
    let mut used = vec![0usize; mesh_count];
    for (i, n) in nodes.iter().enumerate() {
        if let Some(m) = usize::try_from(n.mesh).ok().filter(|&m| m < mesh_count) {
            used[m] += 1;
            inst.push(Instance { mesh: m, world: worlds[i] });
        }
    }
    let unplaced: Vec<usize> = (0..mesh_count).filter(|&m| used[m] == 0).collect();
    for &m in &unplaced {
        inst.push(Instance { mesh: m, world: IDENTITY });
    }
    if !unplaced.is_empty() {
        issue(RIG_CAT_WARNING, RIG_SEV_LOW, "PLY_MESH_WITHOUT_NODE", format!("{} mesh(es) are not referenced by any node and were written untransformed", unplaced.len()));
    }
    let instanced = used.iter().filter(|&&u| u > 1).count();
    if instanced > 0 {
        issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "PLY_INSTANCES_BAKED", format!("{instanced} mesh(es) used by several nodes were written once per node"));
    }

    // Which optional attributes can be written for every vertex.
    let infos: Vec<_> = inst.iter().filter_map(|i| r.mesh(i.mesh).map(|m| (i, m))).filter(|(_, m)| !m.positions.is_empty()).collect();
    let all = |f: &dyn Fn(usize, usize, usize) -> bool| !infos.is_empty() && infos.iter().all(|(i, m)| f(i.mesh, m.positions.len(), m.uv_set_count + m.color_set_count));
    let has_normals = all(&|m, n, _| r.vertex_attr(m, RIG_ATTR_NORMAL, 0).is_some_and(|d| d.len() == n * 3 && n > 0));
    let has_uvs = all(&|m, n, _| r.vertex_attr(m, RIG_ATTR_UV, 0).is_some_and(|d| d.len() == n * 2));
    let has_colors = all(&|m, n, _| r.vertex_attr(m, RIG_ATTR_COLOR, 0).is_some_and(|d| d.len() == n * 4));
    let any = |kind: u32, comps: usize| infos.iter().any(|(i, m)| r.vertex_attr(i.mesh, kind, 0).is_some_and(|d| d.len() == m.positions.len() * comps && !d.is_empty()));
    for (present, any_present, code, what) in [
        (has_normals, any(RIG_ATTR_NORMAL, 3), "PLY_NORMALS_PARTIAL", "normals"),
        (has_uvs, any(RIG_ATTR_UV, 2), "PLY_UVS_PARTIAL", "UV set 0"),
        (has_colors, any(RIG_ATTR_COLOR, 4), "PLY_COLORS_PARTIAL", "vertex colours"),
    ] {
        if !present && any_present {
            issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, code, format!("{what} exist on some meshes only; PLY needs them on every vertex, so they were not written"));
        }
    }

    // Merge.
    let mut m = Merged::default();
    let mut normals = has_normals.then(Vec::new);
    let mut uvs = has_uvs.then(Vec::new);
    let mut colors = has_colors.then(Vec::new);
    let (mut mirrored, mut transformed) = (0usize, 0usize);
    let mut fatal = false;
    for (i, mi) in &infos {
        let base = m.positions.len();
        let nm = normal_matrix(&i.world);
        let flip = det3(&i.world) < 0.0;
        if i.world != IDENTITY {
            transformed += 1;
        }
        mirrored += usize::from(flip);
        for p in mi.positions {
            let q = mat4_transform_point(&i.world, p.map(f64::from)).map(|v| v as f32);
            if !q.iter().all(|v| v.is_finite()) {
                fatal = true;
            }
            m.positions.push(q);
        }
        if let (Some(out), Some(src)) = (normals.as_mut(), r.vertex_attr(i.mesh, RIG_ATTR_NORMAL, 0)) {
            for n in src.as_chunks::<3>().0 {
                let v = n.map(f64::from);
                let t = [0, 1, 2].map(|k| nm[k][0] * v[0] + nm[k][1] * v[1] + nm[k][2] * v[2]);
                let len = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
                let t = if len > 0.0 && len.is_finite() { t.map(|c| (c / len) as f32) } else { [0.0; 3] };
                out.push(t);
            }
        }
        if let (Some(out), Some(src)) = (uvs.as_mut(), r.vertex_attr(i.mesh, RIG_ATTR_UV, 0)) {
            out.extend(src.as_chunks::<2>().0.iter().map(|t| [t[0], 1.0 - t[1]]));
        }
        if let (Some(out), Some(src)) = (colors.as_mut(), r.vertex_attr(i.mesh, RIG_ATTR_COLOR, 0)) {
            out.extend(src.as_chunks::<4>().0.iter().copied());
        }
        for t in mi.indices.as_chunks::<3>().0 {
            if t.iter().any(|&v| v as usize >= mi.positions.len()) {
                fatal = true;
                continue;
            }
            let ix = |v: u32| v + base as u32;
            m.indices.extend_from_slice(&if flip { [ix(t[0]), ix(t[2]), ix(t[1])] } else { [ix(t[0]), ix(t[1]), ix(t[2])] });
        }
        if m.positions.len() > i32::MAX as usize {
            fatal = true;
        }
    }
    m.normals = normals;
    m.uvs = uvs;
    m.colors = colors;
    if fatal {
        issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "PLY_BAD_MESH", "a mesh has non-finite transformed positions, an out-of-range index, or more than 2^31 vertices".into());
    }
    if infos.is_empty() {
        fatal = true;
        issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "PLY_NO_MESH", "the scene has no mesh with vertices to write".into());
    }
    if transformed > 0 {
        issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PLY_TRANSFORMS_BAKED", format!("{transformed} node world transform(s) applied to positions and normals; PLY has no node hierarchy"));
    }
    if mirrored > 0 {
        issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "PLY_WINDING_FLIPPED", format!("{mirrored} mesh instance(s) under a mirroring transform had their triangle winding reversed"));
    }
    if infos.len() > 1 {
        issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "PLY_MESHES_MERGED", format!("{} mesh instance(s) merged into one PLY mesh; names and the node hierarchy are not stored", infos.len()));
    }
    if has_uvs {
        issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PLY_UV_FLIPPED", "UV origin moved from top-left (IR) to bottom-left (PLY): v = 1 - v".into());
    }
    if has_colors {
        issue(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "PLY_COLOR_QUANTISED", "vertex colours written as 8-bit RGBA (uchar); values outside 0..1 clamped".into());
    }
    issue(RIG_CAT_WARNING, RIG_SEV_LOW, "PLY_UNITS_AXES", "PLY carries no unit or axis convention; coordinates written as Y-up metres".into());

    // Everything PLY cannot carry.
    let (mut extra_uv, mut extra_color, mut morphs, mut skinned, mut tangents, mut submesh_mats) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for (i, mi) in &infos {
        extra_uv += mi.uv_set_count.saturating_sub(1);
        extra_color += mi.color_set_count.saturating_sub(1);
        morphs += mi.morph_count;
        skinned += usize::from(mi.skin_skeleton >= 0);
        tangents += usize::from(r.vertex_attr(i.mesh, RIG_ATTR_TANGENT, 0).is_some_and(|d| !d.is_empty()));
        submesh_mats += (0..mi.submesh_count).filter_map(|s| r.submesh(i.mesh, s)).filter(|&(_, _, mat)| mat >= 0).count();
    }
    let bones: usize = (0..r.skeleton_count()).filter_map(|s| r.skeleton(s)).map(|(_, n)| n).sum();
    let drops: [(&'static str, usize, &str, u32); 8] = [
        ("PLY_SKELETON_DROPPED", r.skeleton_count(), "skeleton(s) (PLY has no bones)", RIG_SEV_MEDIUM),
        ("PLY_BONES_DROPPED", bones, "bone(s)", RIG_SEV_MEDIUM),
        ("PLY_SKIN_DROPPED", skinned, "skinned mesh(es): skin weights are not stored; positions are the bind pose", RIG_SEV_HIGH),
        ("PLY_MORPHS_DROPPED", morphs, "morph target(s)", RIG_SEV_MEDIUM),
        ("PLY_MATERIALS_DROPPED", r.material_count().max(submesh_mats), "material(s) / material assignment(s); only vertex colour and one base-colour texture are stored", RIG_SEV_MEDIUM),
        ("PLY_UV_SETS_DROPPED", extra_uv, "additional UV set(s); only set 0 is written", RIG_SEV_LOW),
        ("PLY_COLOR_SETS_DROPPED", extra_color, "additional colour set(s); only set 0 is written", RIG_SEV_LOW),
        ("PLY_TANGENTS_DROPPED", tangents, "mesh(es) with tangents", RIG_SEV_LOW),
    ];
    for (code, n, what, sev) in drops {
        if n > 0 {
            issue(RIG_CAT_DROPPED, sev, code, format!("{n} {what}"));
        }
    }

    // Textures: PLY (by the `comment TextureFile` convention) names one image
    // for the whole mesh, mapped through UV set 0 as base colour. The first
    // usable base-colour texture of an assigned material is written.
    let mut texture: Option<usize> = None;
    let mut settings_lost = 0usize;
    if has_uvs {
        'pick: for (i, mi) in &infos {
            for s in 0..mi.submesh_count {
                let Some((_, _, mat)) = r.submesh(i.mesh, s) else { continue };
                let Some(t) = usize::try_from(mat).ok().and_then(|k| r.material_texture(k, RIG_TEX_BASE_COLOR)) else { continue };
                let Some(idx) = usize::try_from(t.image).ok().filter(|&x| t.uv_set == 0 && r.image(x).is_some_and(|im| !im.data.is_empty())) else { continue };
                settings_lost += usize::from(t.has_transform != 0 || t.wrap_u != RIG_WRAP_REPEAT || t.wrap_v != RIG_WRAP_REPEAT || t.mag_filter != RIG_FILTER_UNSET || t.min_filter != RIG_FILTER_UNSET);
                texture = Some(idx);
                break 'pick;
            }
        }
    }
    let slots = [RIG_TEX_BASE_COLOR, RIG_TEX_NORMAL, RIG_TEX_EMISSIVE, RIG_TEX_METALLIC_ROUGHNESS, RIG_TEX_OCCLUSION];
    let total_textures: usize = (0..r.material_count()).map(|k| slots.iter().filter(|&&s| r.material_texture(k, s).is_some()).count()).sum();
    let unwritten = total_textures - usize::from(texture.is_some()).min(total_textures);
    if unwritten > 0 {
        issue(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "PLY_TEXTURES_DROPPED",
            format!("{unwritten} texture slot(s) not written: PLY stores one base-colour texture file for the whole mesh on UV set 0 (normal, emissive, metallic-roughness and occlusion maps, further images, textures on other UV sets and images without pixels are lost)"),
        );
    }
    if settings_lost > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "PLY_TEXTURE_SETTINGS_DROPPED", "the written texture's UV transform, wrapping and filters are not stored (PLY has no sampler)".into());
    }
    if texture.is_some() {
        issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PLY_TEXTURE_WRITTEN", "base-colour texture written as `comment TextureFile` plus an image file next to the PLY".into());
    }
    let image_total = r.image_count();
    if image_total > usize::from(texture.is_some()) {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PLY_IMAGES_DROPPED", format!("{} of {image_total} image(s) not written", image_total - usize::from(texture.is_some())));
    }
    let extras = (0..r.material_count())
        .filter_map(|k| r.material_ext(k))
        .filter(|e| e.emissive_factor != [0.0; 3] || e.alpha_mode != RIG_ALPHA_OPAQUE || e.double_sided != 0 || e.normal_scale != 1.0 || e.occlusion_strength != 1.0)
        .count();
    if extras > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PLY_MATERIAL_EXTRAS_DROPPED", format!("{extras} material(s) with emissive, alpha mode, double-sided, normal scale or occlusion strength settings; PLY stores none of them"));
    }
    if r.animation_count() > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_HIGH, "PLY_ANIMATIONS_DROPPED", format!("{} animation clip(s) not written: PLY has no animation", r.animation_count()));
    }
    if r.extension_count() > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "PLY_EXTENSIONS_DROPPED", format!("{} extension-bag entr(ies) (PLY has no extension mechanism)", r.extension_count()));
    }
    let skin_nodes = nodes.iter().filter(|n| n.skeleton >= 0).count();
    if skin_nodes > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "PLY_SKELETON_NODES_DROPPED", format!("{skin_nodes} node(s) with a skeleton attached were written as plain transforms"));
    }
    Plan { merged: m, issues, fatal, texture }
}

// ------------------------------------------------------------------ encoding

enum Sink {
    Text(String),
    Bytes(Vec<u8>, bool),
}

impl Sink {
    fn f32(&mut self, v: f32) {
        match self {
            Self::Text(s) => {
                use std::fmt::Write;
                let _ = write!(s, "{v} ");
            }
            Self::Bytes(b, le) => b.extend_from_slice(&if *le { v.to_le_bytes() } else { v.to_be_bytes() }),
        }
    }
    fn u8(&mut self, v: u8) {
        match self {
            Self::Text(s) => {
                use std::fmt::Write;
                let _ = write!(s, "{v} ");
            }
            Self::Bytes(b, _) => b.push(v),
        }
    }
    fn i32(&mut self, v: i32) {
        match self {
            Self::Text(s) => {
                use std::fmt::Write;
                let _ = write!(s, "{v} ");
            }
            Self::Bytes(b, le) => b.extend_from_slice(&if *le { v.to_le_bytes() } else { v.to_be_bytes() }),
        }
    }
    fn end_row(&mut self) {
        if let Self::Text(s) = self {
            if s.ends_with(' ') {
                s.pop();
            }
            s.push('\n');
        }
    }
}

pub(crate) fn encode(m: &Merged, format: Format, texture_file: Option<&str>) -> Vec<u8> {
    let mut head = String::new();
    head.push_str("ply\n");
    head.push_str(&format!("format {} 1.0\n", format.keyword()));
    head.push_str(&format!("comment {GENERATOR}\n"));
    head.push_str("comment Y-up, metres; v origin bottom-left\n");
    if let Some(f) = texture_file {
        head.push_str(&format!("comment TextureFile {f}\n"));
    }
    head.push_str(&format!("element vertex {}\n", m.positions.len()));
    for n in ["x", "y", "z"] {
        head.push_str(&format!("property float {n}\n"));
    }
    if m.normals.is_some() {
        for n in ["nx", "ny", "nz"] {
            head.push_str(&format!("property float {n}\n"));
        }
    }
    if m.uvs.is_some() {
        head.push_str("property float s\nproperty float t\n");
    }
    if m.colors.is_some() {
        for n in ["red", "green", "blue", "alpha"] {
            head.push_str(&format!("property uchar {n}\n"));
        }
    }
    head.push_str(&format!("element face {}\nproperty list uchar int vertex_indices\nend_header\n", m.indices.len() / 3));

    let mut sink = match format {
        Format::Ascii => Sink::Text(head),
        Format::Little | Format::Big => {
            let mut b = head.into_bytes();
            b.reserve(m.positions.len() * 40 + m.indices.len() / 3 * 13);
            Sink::Bytes(b, format == Format::Little)
        }
    };
    for (i, p) in m.positions.iter().enumerate() {
        p.iter().for_each(|&v| sink.f32(v));
        if let Some(n) = &m.normals {
            n[i].iter().for_each(|&v| sink.f32(v));
        }
        if let Some(t) = &m.uvs {
            t[i].iter().for_each(|&v| sink.f32(v));
        }
        if let Some(c) = &m.colors {
            c[i].iter().for_each(|&v| sink.u8(quantise(v)));
        }
        sink.end_row();
    }
    for t in m.indices.as_chunks::<3>().0 {
        sink.u8(3);
        t.iter().for_each(|&v| sink.i32(v as i32));
        sink.end_row();
    }
    match sink {
        Sink::Text(s) => s.into_bytes(),
        Sink::Bytes(b, _) => b,
    }
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, options_json: &str) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building PLY");
    let plan = build(&r);
    if plan.fatal {
        for i in plan.issues.iter().filter(|i| i.category == RIG_CAT_ERROR) {
            let (c, m) = (c_string(i.code), c_string(&i.message));
            (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
        }
        return Err(RIG_ERR_FORMAT);
    }
    host.checkpoint(0.6, "encoding")?;
    // The texture image goes next to the PLY as `<stem>_<index>_<name>.<ext>`.
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = match file.rfind('.') {
        Some(i) if i > 0 => &file[..i],
        _ => file,
    };
    let image = plan.texture.and_then(|i| r.image(i).map(|im| (i, im)));
    let tex_name = image.as_ref().map(|(i, im)| format!("{stem}_{i}_{}.{}", crate::tex::sanitize_stem(&im.name), crate::tex::ext_for(&im.mime_type, im.data)));
    let bytes = encode(&plan.merged, parse_format(options_json), tex_name.as_deref());
    if let (Some(name), Some((_, im))) = (&tex_name, &image) {
        let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
        host.write_file(&format!("{dir}{name}"), im.data)?;
    }
    host.write_file(path, &bytes)?;
    host.progress(1.0, "PLY written");
    Ok(())
}
