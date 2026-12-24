//! Parsed OBJ → IR through the host scene API (mapping: crate docs).

use crate::mtl::{self, MapRef, MtlMaterial};
use crate::tex;
use crate::parse::{self, NONE, Obj, Object};
use crate::tally::Tally;
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

type R<T> = Result<T, i32>;

pub fn import(host: Host<'_>, path: &str, scene: *mut RigScene) -> R<()> {
    let mut w = SceneWriter::new(host, scene);
    let bytes = host.read_file(path)?;
    host.checkpoint(0.05, "parsing OBJ")?;
    let stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut obj = parse::parse(&bytes, &stem, &mut |f| {
        host.checkpoint(0.05 + 0.6 * f, "parsing OBJ")
    })?;
    drop(bytes);
    let mut tally = std::mem::take(&mut obj.tally);

    if obj.error_count > 0 {
        for e in &obj.errors {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, e.code, &e.message);
        }
        if obj.error_count > obj.errors.len() {
            w.report(
                RIG_CAT_ERROR,
                RIG_SEV_HIGH,
                "OBJ_ERRORS_TRUNCATED",
                &format!(
                    "{} further error(s) not listed",
                    obj.error_count - obj.errors.len()
                ),
            );
        }
        tally.flush(&mut w);
        return Err(RIG_ERR_FORMAT);
    }

    w.set_metadata("format", "\"obj\"")?;
    w.set_metadata("source_up_axis", "\"y\"")?;
    w.set_metadata("source_unit_scale_meters", "1.0")?;
    w.set_metadata("source_right_handed", "true")?;
    w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "OBJ_UNITS_ASSUMED", "units unspecified, assumed metres (OBJ is taken as right-handed Y-up; coordinates imported unchanged)");

    host.checkpoint(0.7, "materials")?;
    let (slot_handle, material_count) = materials(host, path, &obj, &mut w, &mut tally)?;

    host.checkpoint(0.8, "meshes")?;
    let (mut meshes, mut verts, mut tris) = (0usize, 0usize, 0usize);
    let mut empty = 0usize;
    for ob in &obj.objects {
        if ob.tris.is_empty() {
            empty += 1;
            continue;
        }
        mesh(&obj, ob, &slot_handle, &mut w, &mut tally)?;
        meshes += 1;
        verts += ob.corners.len();
        tris += ob.tris.len();
    }
    tally.add(
        "OBJ_EMPTY_OBJECTS_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "objects/groups without faces not emitted (their names are lost)",
        empty,
    );
    unused(&obj, &mut tally);

    if meshes == 0 {
        w.report(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "OBJ_NO_FACES",
            "the file has no faces; no mesh was imported",
        );
    }
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "OBJ_READ",
        &format!("{meshes} mesh(es), {verts} vertices, {tris} triangles from {} face(s); {material_count} material(s); no skeleton (OBJ carries none)", obj.faces),
    );
    tally.flush(&mut w);
    host.progress(1.0, "OBJ imported");
    Ok(())
}

/// Read every `mtllib`, create IR materials (MTL definitions in file order,
/// then names used but never defined), and return the handle per `usemtl`
/// slot and the number of materials created.
fn materials(
    host: Host<'_>,
    path: &str,
    obj: &Obj,
    w: &mut SceneWriter<'_>,
    tally: &mut Tally,
) -> R<(Vec<i32>, usize)> {
    let dir = Path::new(path).parent().unwrap_or(Path::new(""));
    let mut defs: Vec<MtlMaterial> = Vec::new();
    let mut seen_libs: BTreeSet<String> = BTreeSet::new();
    let mut warnings = Vec::new();
    let mut mtl_tally = Tally::default();
    for (line, arg) in &obj.mtllibs {
        // The whole argument first (names with spaces), then each word.
        let whole = dir.join(arg);
        let names: Vec<String> = match host.read_file(&whole.to_string_lossy()) {
            Ok(bytes) => {
                if seen_libs.insert(arg.clone()) {
                    let ldir = whole.parent().unwrap_or(dir);
                    lib(&bytes, arg, ldir, &mut defs, &mut mtl_tally, &mut warnings, w);
                }
                Vec::new()
            }
            Err(_) if arg.split_ascii_whitespace().count() > 1 => {
                arg.split_ascii_whitespace().map(str::to_string).collect()
            }
            Err(rc) => {
                not_read(w, *line, arg, rc);
                Vec::new()
            }
        };
        for name in names {
            if !seen_libs.insert(name.clone()) {
                continue;
            }
            let file = dir.join(&name);
            match host.read_file(&file.to_string_lossy()) {
                Ok(bytes) => lib(&bytes, &name, file.parent().unwrap_or(dir), &mut defs, &mut mtl_tally, &mut warnings, w),
                Err(rc) => not_read(w, *line, &name, rc),
            }
        }
    }
    for m in warnings {
        w.report(
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "OBJ_MTL_BAD_VALUE",
            &format!("{m}; value ignored"),
        );
    }
    tally.merge(mtl_tally);

    let mut handle_of: HashMap<String, i32> = HashMap::new();
    let mut imgs: HashMap<String, i32> = HashMap::new();
    let mut clamped = false;
    for d in &defs {
        if handle_of.contains_key(&d.name) {
            tally.keyword(
                "OBJ_MTL_DUPLICATE",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "material defined more than once; the first definition is used",
                &d.name,
            );
            continue;
        }
        let (col, metallic, roughness) = d.ir(&mut clamped);
        let h = w.add_material(&d.name, col, metallic, roughness)?;
        handle_of.insert(d.name.clone(), h);
        textures(host, w, tally, &mut imgs, d, h, &mut clamped)?;
    }
    if clamped {
        tally.add(
            "OBJ_MTL_VALUE_CLAMPED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "material colour/alpha/emissive/metallic/roughness values clamped to 0..1",
            1,
        );
    }
    let mut slots = Vec::with_capacity(obj.materials.len());
    for name in &obj.materials {
        let h = match handle_of.get(name) {
            Some(&h) => h,
            None => {
                tally.keyword("OBJ_MATERIAL_UNDEFINED", RIG_CAT_WARNING, RIG_SEV_MEDIUM, "'usemtl' names no material read from any MTL; a default grey material was created", name);
                let h = w.add_material(name, [0.8, 0.8, 0.8, 1.0], 0.0, 0.5)?;
                handle_of.insert(name.clone(), h);
                h
            }
        };
        slots.push(h);
    }
    Ok((slots, handle_of.len()))
}

fn lib(
    bytes: &[u8],
    name: &str,
    dir: &Path,
    defs: &mut Vec<MtlMaterial>,
    tally: &mut Tally,
    warnings: &mut Vec<String>,
    w: &mut SceneWriter<'_>,
) {
    let mut m = mtl::parse(bytes, name, tally, warnings);
    for d in &mut m {
        d.dir = dir.to_path_buf();
    }
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "OBJ_MTL_READ",
        &format!("material library '{name}': {} material(s)", m.len()),
    );
    defs.extend(m);
}

/// Resolved path of a texture statement's file, `None` when it is rejected.
fn resolve(d: &MtlMaterial, file: &str) -> Option<String> {
    tex::safe_rel(file).ok().map(|r| d.dir.join(r).to_string_lossy().into_owned())
}

/// The image behind a texture statement: resolved relative to the MTL file,
/// read through the host once per path. `None` when the path is rejected
/// (absolute, URL, `..`). An unreadable file keeps a pixel-less image with
/// its path, so the texture reference survives (reported
/// `OBJ_IMAGE_MISSING`). Also returns the resolved path (the identity of
/// the image for comparing statements).
fn load_image(
    host: Host<'_>,
    w: &mut SceneWriter<'_>,
    tally: &mut Tally,
    imgs: &mut HashMap<String, i32>,
    d: &MtlMaterial,
    file: &str,
) -> R<Option<(i32, String)>> {
    let rel = match tex::safe_rel(file) {
        Ok(r) => r,
        Err(_) => {
            tally.keyword(
                "OBJ_IMAGE_PATH_REJECTED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "texture paths that are absolute, URLs, drive paths or escape the model directory are never read; the texture is dropped",
                file,
            );
            return Ok(None);
        }
    };
    let full = d.dir.join(&rel).to_string_lossy().into_owned();
    if let Some(&h) = imgs.get(&full) {
        return Ok(Some((h, full)));
    }
    let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
    let h = match host.read_file(&full) {
        Ok(bytes) => {
            tally.add("OBJ_IMAGES_READ", RIG_CAT_READ, RIG_SEV_INFO, "texture image file(s) read (kept encoded, never decoded)", 1);
            let mime = tex::mime_for(&name, &bytes).to_string();
            w.add_image(&ImageInfo { name, mime_type: mime, data: &bytes, uri: Some(rel) })?
        }
        Err(_) => {
            tally.keyword(
                "OBJ_IMAGE_MISSING",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "texture image files that could not be read; the images are kept without pixels",
                &rel,
            );
            let mime = tex::mime_for(&name, &[]).to_string();
            w.add_image(&ImageInfo { name, mime_type: mime, data: &[], uri: Some(rel) })?
        }
    };
    imgs.insert(full.clone(), h);
    Ok(Some((h, full)))
}

/// Texture settings of one MTL map statement (OBJ `-o`/`-s` act on bottom-left
/// coordinates, the IR's transform on top-left ones: `v' = sv*v + (1 - sv - ov)`).
fn texture_desc(image: i32, m: &MapRef, tally: &mut Tally) -> RigTextureDesc {
    let mut t = RigTextureDesc::new(image);
    if m.clamp {
        t.wrap_u = RIG_WRAP_CLAMP_TO_EDGE;
        t.wrap_v = RIG_WRAP_CLAMP_TO_EDGE;
        tally.add("OBJ_CLAMP_READ", RIG_CAT_CONVERTED, RIG_SEV_INFO, "-clamp on mapped to ClampToEdge wrapping", 1);
    }
    if let Some((o, s)) = m.xform {
        t.has_transform = 1;
        t.offset = [o[0], 1.0 - s[1] - o[1]];
        t.scale = s;
        tally.add("OBJ_UV_TRANSFORM_CONVERTED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "-o/-s mapped to a UV transform (v offset converted from bottom-left to top-left)", 1);
    }
    t
}

fn set_texture(w: &mut SceneWriter<'_>, tally: &mut Tally, material: i32, slot: u32, t: &RigTextureDesc) -> R<()> {
    match w.set_material_texture(material, slot, t) {
        Ok(()) => {
            tally.add("OBJ_TEXTURES_READ", RIG_CAT_READ, RIG_SEV_INFO, "texture reference(s) mapped to material slots", 1);
            Ok(())
        }
        Err(RIG_ERR_INVALID) => {
            tally.add("OBJ_TEXTURE_INVALID", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture references with a non-finite UV transform dropped", 1);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Texture slots and material extras of one MTL material.
fn textures(
    host: Host<'_>,
    w: &mut SceneWriter<'_>,
    tally: &mut Tally,
    imgs: &mut HashMap<String, i32>,
    d: &MtlMaterial,
    h: i32,
    clamped: &mut bool,
) -> R<()> {
    let mut ext = RigMaterialExt { emissive_factor: d.emissive(clamped), ..RigMaterialExt::default() };

    let mut kd_path = None;
    if let Some(m) = &d.map_kd
        && let Some((img, full)) = load_image(host, w, tally, imgs, d, &m.file)?
    {
        let t = texture_desc(img, m, tally);
        set_texture(w, tally, h, RIG_TEX_BASE_COLOR, &t)?;
        kd_path = Some(full);
    }
    if let Some(m) = &d.map_bump
        && let Some((img, _)) = load_image(host, w, tally, imgs, d, &m.file)?
    {
        let t = texture_desc(img, m, tally);
        set_texture(w, tally, h, RIG_TEX_NORMAL, &t)?;
        ext.normal_scale = m.bump_mult.unwrap_or(1.0);
        if m.assumed_normal {
            tally.add("OBJ_BUMP_ASSUMED_NORMAL", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "map_Bump/bump maps are taken to be tangent-space normal maps (the Blender, Unity and Unreal convention); height maps are not converted", 1);
        }
    }
    if let Some(m) = &d.map_ke
        && let Some((img, _)) = load_image(host, w, tally, imgs, d, &m.file)?
    {
        let t = texture_desc(img, m, tally);
        set_texture(w, tally, h, RIG_TEX_EMISSIVE, &t)?;
    }
    if let Some(m) = &d.map_d {
        // The IR has no separate alpha texture: alpha is the base colour texture's alpha channel.
        let same = matches!((resolve(d, &m.file), &kd_path), (Some(p), Some(k)) if p == *k);
        if same {
            ext.alpha_mode = RIG_ALPHA_BLEND;
            tally.add("OBJ_ALPHA_MODE_BLEND", RIG_CAT_CONVERTED, RIG_SEV_INFO, "map_d naming the map_Kd image imported as alpha_mode Blend (alpha comes from the base colour texture's alpha channel; the MTL has no cutoff, so Mask is never chosen)", 1);
        } else {
            tally.add("OBJ_MAP_D_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "map_d images other than the map_Kd image dropped: the IR carries alpha only in the base colour texture and the host never decodes pixels to merge channels", 1);
        }
    }
    match (&d.map_pr, &d.map_pm) {
        (None, None) => {}
        (Some(pr), Some(pm)) => {
            let shared = matches!((resolve(d, &pr.file), resolve(d, &pm.file)), (Some(a), Some(b)) if a == b);
            let loaded = if shared { load_image(host, w, tally, imgs, d, &pr.file)? } else { None };
            match loaded {
                Some((img, _)) => {
                    let t = texture_desc(img, pr, tally);
                    set_texture(w, tally, h, RIG_TEX_METALLIC_ROUGHNESS, &t)?;
                    tally.add("OBJ_MR_PACKED_ASSUMED", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "map_Pr and map_Pm naming one image imported as a glTF-style packed metallic-roughness texture (G = roughness, B = metallic)", 1);
                }
                None => tally.add("OBJ_MAP_PBR_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "map_Pr/map_Pm that do not name one shared image dropped: separate or single roughness/metallic maps cannot be packed without decoding pixels", 1),
            }
        }
        _ => tally.add("OBJ_MAP_PBR_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "map_Pr/map_Pm that do not name one shared image dropped: separate or single roughness/metallic maps cannot be packed without decoding pixels", 1),
    }
    if ext != RigMaterialExt::default() && w.set_material_ext(h, &ext) == Err(RIG_ERR_INVALID) {
        tally.add("OBJ_MATERIAL_NON_FINITE", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "non-finite normal scale or emissive values reset to the defaults", 1);
    }
    Ok(())
}

fn not_read(w: &mut SceneWriter<'_>, line: usize, name: &str, rc: i32) {
    w.report(
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "OBJ_MTL_NOT_READ",
        &format!("line {line}: material library '{name}' could not be read (rc {rc}); its materials are not imported"),
    );
}

fn unit(n: [f32; 3], normalized: &mut usize, zero: &mut usize) -> [f32; 3] {
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len == 0.0 || !len.is_finite() {
        *zero += 1;
        return n;
    }
    if (len - 1.0).abs() > 1e-4 {
        *normalized += 1;
    }
    let r = n.map(|x| x / len);
    if r.iter().all(|x| x.is_finite()) {
        r
    } else {
        n
    }
}

fn mesh(
    obj: &Obj,
    ob: &Object,
    slot_handle: &[i32],
    w: &mut SceneWriter<'_>,
    tally: &mut Tally,
) -> R<()> {
    let positions: Vec<[f32; 3]> = ob
        .corners
        .iter()
        .map(|c| obj.positions[c.v as usize])
        .collect();

    // Triangles grouped per material, in first-use order within the mesh.
    let has_mats = ob.tri_mat.iter().any(|&m| m != NONE);
    let mut order: Vec<usize> = (0..ob.tris.len()).collect();
    if has_mats {
        let mut rank: HashMap<u32, usize> = HashMap::new();
        for &m in &ob.tri_mat {
            let n = rank.len();
            rank.entry(m).or_insert(n);
        }
        order.sort_by_key(|&t| rank[&ob.tri_mat[t]]);
    }
    let indices: Vec<u32> = order.iter().flat_map(|&t| ob.tris[t]).collect();
    let degenerate = ob
        .tris
        .iter()
        .filter(|t| t[0] == t[1] || t[1] == t[2] || t[0] == t[2])
        .count();
    tally.add(
        "OBJ_DEGENERATE_TRIANGLES",
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "triangles repeating a vertex kept as-is",
        degenerate,
    );

    let h = w.add_mesh(&ob.name, &positions, &indices)?;

    if ob.any_normal {
        let (mut filled, mut normalized, mut zero) = (0usize, 0usize, 0usize);
        let data: Vec<f32> = ob
            .corners
            .iter()
            .flat_map(|c| {
                if c.vn == NONE {
                    filled += 1;
                    c.fill
                } else {
                    unit(obj.normals[c.vn as usize], &mut normalized, &mut zero)
                }
            })
            .collect();
        w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, &data)?;
        tally.add(
            "OBJ_NORMALS_FILLED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "vertices without 'vn' in a mesh that has normals given their face normal",
            filled,
        );
        tally.add(
            "OBJ_NORMALS_NORMALIZED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "non-unit 'vn' normals normalised",
            normalized,
        );
        tally.add(
            "OBJ_ZERO_NORMALS",
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "zero-length normals kept as-is",
            zero,
        );
    } else {
        tally.add(
            "OBJ_NORMALS_MISSING",
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "meshes without 'vn' normals imported without normals (consumers compute them)",
            1,
        );
    }

    if ob.any_uv {
        let mut filled = 0usize;
        let data: Vec<f32> = ob
            .corners
            .iter()
            .flat_map(|c| {
                if c.vt == NONE {
                    filled += 1;
                    [0.0, 0.0]
                } else {
                    let uv = obj.uvs[c.vt as usize];
                    [uv[0], 1.0 - uv[1]]
                }
            })
            .collect();
        w.set_vertex_attr(h, RIG_ATTR_UV, 0, &data)?;
        tally.add(
            "OBJ_UV_FLIPPED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "UV origin moved from bottom-left (OBJ) to top-left (IR): v = 1 - v",
            1,
        );
        tally.add(
            "OBJ_UV_FILLED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "vertices without 'vt' in a mesh that has UVs set to (0, 0)",
            filled,
        );
    }

    if ob.corners.iter().any(|c| obj.colored[c.v as usize]) {
        let filled = ob
            .corners
            .iter()
            .filter(|c| !obj.colored[c.v as usize])
            .count();
        let data: Vec<f32> = ob
            .corners
            .iter()
            .flat_map(|c| obj.colors[c.v as usize])
            .collect();
        w.set_vertex_attr(h, RIG_ATTR_COLOR, 0, &data)?;
        tally.add(
            "OBJ_VERTEX_COLORS_READ",
            RIG_CAT_READ,
            RIG_SEV_INFO,
            "meshes with per-vertex colours ('v x y z r g b')",
            1,
        );
        tally.add(
            "OBJ_VERTEX_COLORS_FILLED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "vertices without a colour in a mesh with vertex colours set to white",
            filled,
        );
    }

    if has_mats {
        let mut start = 0usize;
        while start < order.len() {
            let slot = ob.tri_mat[order[start]];
            let end = order[start..]
                .iter()
                .position(|&t| ob.tri_mat[t] != slot)
                .map_or(order.len(), |p| start + p);
            let mat = if slot == NONE {
                -1
            } else {
                slot_handle.get(slot as usize).copied().unwrap_or(-1)
            };
            w.add_submesh(h, (start * 3) as u32, ((end - start) * 3) as u32, mat)?;
            start = end;
        }
    } else {
        // One material-less submesh over the whole mesh, the shape every
        // importer gives a single unassigned primitive (round trips stable).
        w.add_submesh(h, 0, (order.len() * 3) as u32, -1)?;
    }

    w.add_node(&ob.name, -1, RigTrs::IDENTITY, h, -1)?;
    Ok(())
}

/// Vertex data that no face references.
fn unused(obj: &Obj, tally: &mut Tally) {
    let mut used_v = vec![false; obj.positions.len()];
    let mut used_t = vec![false; obj.uvs.len()];
    let mut used_n = vec![false; obj.normals.len()];
    for c in obj.objects.iter().flat_map(|o| &o.corners) {
        used_v[c.v as usize] = true;
        if c.vt != NONE {
            used_t[c.vt as usize] = true;
        }
        if c.vn != NONE {
            used_n[c.vn as usize] = true;
        }
    }
    let count = |v: &[bool]| v.iter().filter(|u| !**u).count();
    tally.add(
        "OBJ_LOOSE_VERTICES_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "positions ('v') not used by any face dropped",
        count(&used_v),
    );
    tally.add(
        "OBJ_UNUSED_UVS_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_INFO,
        "texture coordinates ('vt') not used by any face dropped",
        count(&used_t),
    );
    tally.add(
        "OBJ_UNUSED_NORMALS_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_INFO,
        "normals ('vn') not used by any face dropped",
        count(&used_n),
    );
}
