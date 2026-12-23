//! Parsed OBJ → IR through the host scene API (mapping: crate docs).

use crate::mtl::{self, MtlMaterial};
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
                    lib(&bytes, arg, &mut defs, &mut mtl_tally, &mut warnings, w);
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
            match host.read_file(&dir.join(&name).to_string_lossy()) {
                Ok(bytes) => lib(&bytes, &name, &mut defs, &mut mtl_tally, &mut warnings, w),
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
    }
    if clamped {
        tally.add(
            "OBJ_MTL_VALUE_CLAMPED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "material colour/alpha/metallic/roughness values clamped to 0..1",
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
    defs: &mut Vec<MtlMaterial>,
    tally: &mut Tally,
    warnings: &mut Vec<String>,
    w: &mut SceneWriter<'_>,
) {
    let m = mtl::parse(bytes, name, tally, warnings);
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "OBJ_MTL_READ",
        &format!("material library '{name}': {} material(s)", m.len()),
    );
    defs.extend(m);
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
