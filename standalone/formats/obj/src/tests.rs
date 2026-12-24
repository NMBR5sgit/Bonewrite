//! fmt_obj tests through the real plugin host (capability gate, IR
//! validation): the fixture, report codes, malformed input, determinism.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::IrScene;
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

fn import(p: &Path) -> ImportOutcome {
    reg()
        .import(p, OpOptions::default())
        .unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries
        .iter()
        .find(|e| e.code == code)
        .unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn plugin_err(r: Result<ImportOutcome, HostError>) -> (i32, FidelityReport) {
    match r {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!(
            "expected plugin error, got {:?}",
            other.map(|o| o.report.to_text())
        ),
    }
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_obj_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tri_area_z(s: &IrScene, mesh: usize, start: u32, count: u32) -> (f64, bool) {
    let m = &s.meshes[mesh];
    let mut sum = 0.0;
    let mut ccw = true;
    for t in m.indices[start as usize..(start + count) as usize]
        .as_chunks::<3>()
        .0
    {
        let p = t.map(|i| m.positions[i as usize].map(f64::from));
        let z = tri::tri_cross(p[0], p[1], p[2])[2] / 2.0;
        ccw &= z > 0.0;
        sum += z.abs();
    }
    (sum, ccw)
}

// ------------------------------------------------------------------ sniffing

#[test]
fn sniff_recognises_obj_text_only() {
    assert_eq!(
        sniff(b"# Blender\n# x\nmtllib a.mtl\no Cube\nv 1 2 3\n"),
        40
    );
    assert_eq!(sniff(b"v 1 2 3\nv 4 5 6"), 40);
    assert_eq!(sniff(b"\xEF\xBB\xBF\r\n\r\ng group\n"), 40);
    assert_eq!(sniff(b"# only comments"), 10);
    assert_eq!(sniff(b"solid cube\nfacet normal 0 0 1\n"), 0);
    assert_eq!(sniff(b"glTF\x02\0\0\0"), 0);
    assert_eq!(sniff(b"Kaydara FBX Binary  \0"), 0);
    assert_eq!(sniff(b"; FBX 7.4.0 project file"), 0);
    assert_eq!(sniff(b"{\"asset\":{}}"), 0);
    assert_eq!(
        sniff(b"v 1 2 3\0\0\0binary"),
        0,
        "binary content is never OBJ"
    );
    assert_eq!(sniff(b"v"), 0);
    assert_eq!(sniff(b""), 0);
}

// ------------------------------------------------------------------ fixture

#[test]
fn fixture_quad_ngon_imports_with_materials_uvs_and_triangulation() {
    let out = import(&fixtures().join("quad_ngon.obj"));
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(out.plugin_id, PLUGIN_ID);
    assert!(!r.has_errors(), "{}", r.to_text());
    assert!(s.skeletons.is_empty(), "OBJ never claims a skeleton");
    assert_eq!(s.meshes.len(), 1);
    assert_eq!(s.nodes.len(), 1);
    assert_eq!(s.nodes[0].name, "quad_ngon");
    assert_eq!(s.nodes[0].mesh, Some(s.meshes[0].id));
    let m = &s.meshes[0];
    assert_eq!(m.name, "quad_ngon");
    assert_eq!(m.positions.len(), 9);
    assert_eq!(m.indices.len(), 15);
    assert_eq!(m.normals, vec![[0.0, 0.0, 1.0]; 9]);
    assert_eq!(m.uvs.len(), 1);
    assert_eq!(m.uvs[0][0], [0.0, 1.0], "v flipped");
    assert_eq!(m.uvs[0][3], [0.5, 0.75]);
    assert!(m.colors.is_empty());

    // Materials: MTL order, Kd + d / Tr.
    assert_eq!(s.materials.len(), 2);
    assert_eq!(
        (s.materials[0].name.as_str(), s.materials[0].base_color),
        ("red", [1.0, 0.0, 0.0, 1.0])
    );
    assert_eq!(
        (s.materials[1].name.as_str(), s.materials[1].base_color),
        ("blue", [0.0, 0.0, 1.0, 0.75])
    );
    assert_eq!(m.submeshes.len(), 2);
    let (a, b) = (&m.submeshes[0], &m.submeshes[1]);
    assert_eq!((a.start, a.count, a.material), (0, 9, Some(0)));
    assert_eq!((b.start, b.count, b.material), (9, 6, Some(1)));

    // Ear clipping: the concave pentagon keeps its area (10) and winding.
    assert_eq!(tri_area_z(s, 0, 0, 9), (10.0, true));
    assert_eq!(tri_area_z(s, 0, 9, 6), (4.0, true));

    for (code, cat) in [
        ("OBJ_UNITS_ASSUMED", Category::Warning),
        ("OBJ_UV_FLIPPED", Category::Converted),
        ("OBJ_TRIANGULATED", Category::Converted),
        ("OBJ_SMOOTHING_GROUPS_DROPPED", Category::Dropped),
        ("OBJ_MTL_PROPERTIES_DROPPED", Category::Dropped),
        // v2: map_Kd is imported as a texture; blue.png is not shipped, so it is kept without pixels.
        ("OBJ_IMAGE_MISSING", Category::Dropped),
        ("OBJ_MTL_READ", Category::Read),
        ("OBJ_READ", Category::Read),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}");
    }
    assert!(
        entry(r, "OBJ_TRIANGULATED").message.contains("count 2"),
        "{}",
        r.to_text()
    );
    assert!(entry(r, "OBJ_IMAGE_MISSING").message.contains("blue.png"));
    assert_eq!(s.images.len(), 1);
    assert!(s.images[0].data.is_empty());
    assert_eq!(s.images[0].uri.as_deref(), Some("blue.png"));
    assert_eq!(s.materials[1].base_color_texture.map(|t| t.image), Some(0));
    assert!(s.materials[0].base_color_texture.is_none());
    assert!(
        entry(r, "OBJ_MTL_PROPERTIES_DROPPED")
            .message
            .contains("Ns")
    );
    assert_eq!(s.source_metadata.format.as_deref(), Some("obj"));
    assert_eq!(s.source_metadata.source_unit_scale_meters, Some(1.0));
}

#[test]
fn import_is_deterministic() {
    let p = fixtures().join("quad_ngon.obj");
    let (a, b) = (import(&p), import(&p));
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
}

// ------------------------------------------------------------------ mapping

#[test]
fn objects_groups_colours_and_missing_normals() {
    let t = Tmp::new("objs");
    let p = t.write(
        "multi.obj",
        "v 0 0 0 1 0 0\nv 1 0 0 0 1 0\nv 1 1 0 0 0 1\nv 0 1 0\nf 1 2 3\no second\nf 1 3 4\ng first\n",
    );
    let out = import(&p);
    let s = &out.scene;
    let names: Vec<&str> = s.meshes.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        ["multi", "second"],
        "faces before o/g use the file stem; empty trailing group not emitted"
    );
    assert_eq!(s.nodes.len(), 2);
    assert!(
        s.nodes
            .iter()
            .all(|n| n.parent.is_none() && n.mesh.is_some())
    );
    assert!(
        s.meshes
            .iter()
            .all(|m| m.normals.is_empty() && m.uvs.is_empty())
    );
    assert!(
        s.meshes.iter().all(|m| m.submeshes.len() == 1
            && m.submeshes[0].start == 0
            && m.submeshes[0].count as usize == m.indices.len()
            && m.submeshes[0].material.is_none()),
        "no usemtl: one material-less submesh over the whole mesh"
    );
    assert_eq!(
        s.meshes[0].colors[0],
        vec![
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0]
        ]
    );
    assert_eq!(
        s.meshes[1].colors[0][2], [1.0; 4],
        "uncoloured vertex filled white"
    );
    let r = &out.report;
    assert!(entry(r, "OBJ_NORMALS_MISSING").message.contains("count 2"));
    assert_eq!(
        entry(r, "OBJ_VERTEX_COLORS_FILLED").category,
        Category::Approximated
    );
    assert_eq!(
        entry(r, "OBJ_EMPTY_OBJECTS_DROPPED").category,
        Category::Dropped
    );
}

#[test]
fn every_ignored_statement_is_reported() {
    let t = Tmp::new("ign");
    let p = t.write(
        "ign.obj",
        "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 5 5 5\nvt 0 0\nvn 0 0 1\nl 1 2\np 1\ns 1\ncstype bspline\nsurf 0 1 0 1 1 2 3\nusemap x\nlod 3\nweird 1\nv 2 2 2 0.5\nf 1 2 3\n",
    );
    let r = import(&p).report;
    for (code, cat) in [
        ("OBJ_LINES_DROPPED", Category::Dropped),
        ("OBJ_POINTS_DROPPED", Category::Dropped),
        ("OBJ_SMOOTHING_GROUPS_DROPPED", Category::Dropped),
        ("OBJ_FREEFORM_DROPPED", Category::Dropped),
        ("OBJ_TEXTURES_DROPPED", Category::Dropped),
        ("OBJ_RENDER_ATTRIBUTES_DROPPED", Category::Dropped),
        ("OBJ_VERTEX_W_DROPPED", Category::Dropped),
        ("OBJ_LOOSE_VERTICES_DROPPED", Category::Dropped),
        ("OBJ_UNUSED_UVS_DROPPED", Category::Dropped),
        ("OBJ_UNUSED_NORMALS_DROPPED", Category::Dropped),
        ("OBJ_UNKNOWN_STATEMENT", Category::Warning),
    ] {
        assert_eq!(entry(&r, code).category, cat, "{code}");
    }
    assert!(entry(&r, "OBJ_UNKNOWN_STATEMENT").message.contains("weird"));
    assert!(
        entry(&r, "OBJ_LOOSE_VERTICES_DROPPED")
            .message
            .contains("count 2")
    );
    // Reported once per code.
    let mut codes: Vec<&str> = r.entries.iter().map(|e| e.code.as_str()).collect();
    let n = codes.len();
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), n, "{}", r.to_text());
}

#[test]
fn mixed_normals_and_uvs_are_filled_and_reported() {
    let t = Tmp::new("mix");
    let p = t.write(
        "mix.obj",
        "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvn 0 0 2\nf 1/1/1 2/1/1 3/1/1\nf 1 3 4\n",
    );
    let out = import(&p);
    let m = &out.scene.meshes[0];
    assert_eq!(m.positions.len(), 6);
    assert_eq!(
        m.normals,
        vec![[0.0, 0.0, 1.0]; 6],
        "normalised and filled with the face normal"
    );
    assert_eq!(m.uvs[0][3..], [[0.0, 0.0]; 3]);
    let r = &out.report;
    assert_eq!(
        entry(r, "OBJ_NORMALS_FILLED").category,
        Category::Approximated
    );
    assert_eq!(
        entry(r, "OBJ_NORMALS_NORMALIZED").category,
        Category::Converted
    );
    assert_eq!(entry(r, "OBJ_UV_FILLED").category, Category::Approximated);
}

#[test]
fn missing_or_escaping_mtl_is_reported_and_defaults_are_used() {
    let t = Tmp::new("mtl");
    let p = t.write(
        "m.obj",
        "mtllib nope.mtl ../outside.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nusemtl skin\nf 1 2 3\n",
    );
    let out = import(&p);
    let r = &out.report;
    let not_read: Vec<&str> = r
        .entries
        .iter()
        .filter(|e| e.code == "OBJ_MTL_NOT_READ")
        .map(|e| e.message.as_str())
        .collect();
    assert_eq!(not_read.len(), 2, "{}", r.to_text());
    assert!(
        not_read[0].contains("'nope.mtl'") && not_read[1].contains("'../outside.mtl'"),
        "{not_read:?}"
    );
    assert!(
        r.entries
            .iter()
            .filter(|e| e.code == "OBJ_MTL_NOT_READ")
            .all(|e| e.category == Category::Dropped)
    );
    assert_eq!(
        entry(r, "OBJ_MATERIAL_UNDEFINED").category,
        Category::Warning
    );
    assert_eq!(out.scene.materials.len(), 1);
    assert_eq!(out.scene.materials[0].name, "skin");
    assert_eq!(out.scene.materials[0].base_color, [0.8, 0.8, 0.8, 1.0]);
    assert_eq!(out.scene.meshes[0].submeshes[0].material, Some(0));
}

#[test]
fn mtl_library_name_with_spaces_and_bad_values() {
    let t = Tmp::new("sp");
    t.write(
        "my lib.mtl",
        "newmtl a\nKd 0.5 oops 1\nd 0.5\nnewmtl a\nKd 1 1 1\n",
    );
    let p = t.write(
        "s.obj",
        "mtllib my lib.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nusemtl a\nf 1 2 3\n",
    );
    let out = import(&p);
    let r = &out.report;
    assert!(entry(r, "OBJ_MTL_READ").message.contains("2 material(s)"));
    assert!(
        entry(r, "OBJ_MTL_BAD_VALUE")
            .message
            .contains("my lib.mtl:2"),
        "{}",
        r.to_text()
    );
    assert_eq!(entry(r, "OBJ_MTL_DUPLICATE").category, Category::Warning);
    assert_eq!(out.scene.materials.len(), 1);
    assert_eq!(out.scene.materials[0].base_color, [0.8, 0.8, 0.8, 0.5]);
}

#[test]
fn file_without_faces_imports_empty_with_a_warning() {
    let t = Tmp::new("nof");
    let p = t.write(
        "empty.obj",
        "# nothing but points\nv 0 0 0\nv 1 0 0\np 1 2\n",
    );
    let out = import(&p);
    assert!(out.scene.meshes.is_empty() && out.scene.nodes.is_empty());
    let r = &out.report;
    assert!(!r.has_errors());
    assert_eq!(entry(r, "OBJ_NO_FACES").category, Category::Warning);
    assert!(
        entry(r, "OBJ_LOOSE_VERTICES_DROPPED")
            .message
            .contains("count 2")
    );
    assert_eq!(entry(r, "OBJ_POINTS_DROPPED").category, Category::Dropped);
}

// ------------------------------------------------------------------ errors

#[test]
fn malformed_files_fail_with_line_numbered_errors() {
    let t = Tmp::new("bad");
    for (i, (src, code, line)) in [
        (
            "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 7\n",
            "OBJ_INDEX_OUT_OF_RANGE",
            4,
        ),
        ("v 0 0 0\nv a 0 0\n", "OBJ_BAD_NUMBER", 2),
        ("v 0 0 0\nv 1 0 0\nf 1 2\n", "OBJ_BAD_FACE", 3),
        ("v 1e39 0 0\n", "OBJ_NON_FINITE", 1),
    ]
    .into_iter()
    .enumerate()
    {
        let p = t.write(&format!("bad{i}.obj"), src);
        let (rc, r) = plugin_err(reg().import(&p, OpOptions::default()));
        assert_eq!(rc, RIG_ERR_FORMAT);
        let e = entry(&r, code);
        assert_eq!(e.category, Category::Error);
        assert!(
            e.message.starts_with(&format!("line {line}:")),
            "{}",
            e.message
        );
    }
    // Many errors: listed up to the cap, then summarised.
    let p = t.write("many.obj", "f 1 2 3\n".repeat(50));
    let (_, r) = plugin_err(reg().import(&p, OpOptions::default()));
    assert_eq!(
        r.entries
            .iter()
            .filter(|e| e.code == "OBJ_INDEX_OUT_OF_RANGE")
            .count(),
        parse::MAX_ERRORS
    );
    assert!(entry(&r, "OBJ_ERRORS_TRUNCATED").message.starts_with("30 "));
}

#[test]
fn garbage_and_binary_input_never_panics() {
    let t = Tmp::new("junk");
    let mut bytes: Vec<u8> = (0..8192u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 11) as u8)
        .collect();
    bytes.extend_from_slice(b"\nf -99999999999 1 1\nv 1 2\n");
    let p = t.write("junk.obj", &bytes);
    let r = reg().import(&p, OpOptions::default());
    assert!(
        matches!(r, Err(HostError::Plugin { .. }) | Ok(_)),
        "{:?}",
        r.as_ref().err()
    );
}

// ------------------------------------------------------------------ scale

#[test]
fn large_grid_and_huge_polygon_stay_linear() {
    let n = 120usize;
    let mut s = String::with_capacity(n * n * 40);
    for y in 0..=n {
        for x in 0..=n {
            s.push_str(&format!("v {x} {y} 0\n"));
        }
    }
    for y in 0..n {
        for x in 0..n {
            let i = y * (n + 1) + x + 1;
            s.push_str(&format!("f {} {} {} {}\n", i, i + 1, i + n + 2, i + n + 1));
        }
    }
    // One polygon with 5000 corners (a circle): fanned, never ear-clipped.
    let k = 5000usize;
    s.push_str("o circle\n");
    for i in 0..k {
        let a = i as f64 / k as f64 * std::f64::consts::TAU;
        s.push_str(&format!("v {} {} 1\n", a.cos(), a.sin()));
    }
    s.push('f');
    for i in 0..k {
        s.push_str(&format!(" {}", -((k - i) as i64)));
    }
    s.push('\n');
    let t = Tmp::new("big");
    let out = import(&t.write("grid.obj", s));
    let m = &out.scene.meshes[0];
    assert_eq!(m.positions.len(), (n + 1) * (n + 1));
    assert_eq!(m.indices.len(), n * n * 6);
    assert_eq!(out.scene.meshes[1].indices.len(), (k - 2) * 3);
    assert!(
        entry(&out.report, "OBJ_TRIANGULATION_FAN")
            .message
            .contains("count 1")
    );
}

// ------------------------------------------------------------------ registry

#[test]
fn obj_has_importer_and_exporter_selected_by_extension() {
    let r = reg();
    assert!(
        r.get(PLUGIN_ID)
            .is_some_and(|p| p.has_importer() && p.has_exporter())
    );
    let scene = import(&fixtures().join("quad_ngon.obj")).scene;
    let t = Tmp::new("exp");
    let out = r
        .export(&scene, &t.0.join("out.obj"), OpOptions::default())
        .unwrap();
    assert_eq!(out.plugin_id, PLUGIN_ID);
    assert!(t.0.join("out.obj").is_file() && t.0.join("out.mtl").is_file());
    // Another extension still has no exporter.
    assert!(matches!(
        r.export(&scene, &t.0.join("out.xyz"), OpOptions::default()),
        Err(HostError::NoExporter(_))
    ));
}

#[test]
fn fixture_re_export_round_trips_geometry() {
    let a = import(&fixtures().join("quad_ngon.obj")).scene;
    let t = Tmp::new("fixrt");
    reg()
        .export(&a, &t.0.join("o.obj"), OpOptions::default())
        .unwrap();
    let b = import(&t.0.join("o.obj")).scene;
    assert_eq!(b.meshes.len(), a.meshes.len());
    // Vertex numbering follows first appearance in the faces, so compare corners.
    let corners = |m: &bw_ir::IrMesh| -> Vec<([f32; 3], [f32; 3], [f32; 2])> {
        m.indices
            .iter()
            .map(|&i| {
                (
                    m.positions[i as usize],
                    m.normals[i as usize],
                    m.uvs[0][i as usize],
                )
            })
            .collect()
    };
    assert_eq!(corners(&b.meshes[0]), corners(&a.meshes[0]));
    assert_eq!(b.meshes[0].submeshes, a.meshes[0].submeshes);
    assert_eq!(b.materials, a.materials);
    // The pixel-less image is kept by its relative path; no file is invented.
    let mtl = std::fs::read_to_string(t.0.join("o.mtl")).unwrap();
    assert!(mtl.contains("map_Kd blue.png\n"), "{mtl}");
    assert!(!t.0.join("blue.png").exists());
}
