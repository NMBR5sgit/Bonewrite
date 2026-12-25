//! fmt_dae tests through the real plugin host (capability gate, IR
//! validation): fixture, space conversion, transforms, triangulation,
//! vertex splitting, skins, morphs, dropped-data reporting, hostile input,
//! determinism.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::IrScene;
use bw_math::{UpAxis, mat4_transform_point, quat_from_axis_angle};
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

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries
        .iter()
        .find(|e| e.code == code)
        .unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_dae_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn try_import(data: impl AsRef<[u8]>) -> Result<ImportOutcome, HostError> {
    let t = Tmp::new("in");
    let p = t.write("in.dae", data);
    reg().import(&p, OpOptions::default())
}

fn run(data: impl AsRef<[u8]>) -> ImportOutcome {
    let out = try_import(data).unwrap_or_else(|e| match e {
        HostError::Plugin { report, .. } => panic!("import failed:\n{}", report.to_text()),
        e => panic!("import failed: {e:?}"),
    });
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    out
}

/// Import must fail with `RIG_ERR_FORMAT` and an Error entry `code`.
fn fail(data: impl AsRef<[u8]>, code: &str) -> FidelityReport {
    match try_import(data) {
        Err(HostError::Plugin {
            code: rc, report, ..
        }) => {
            assert_eq!(rc, RIG_ERR_FORMAT, "{}", report.to_text());
            assert!(report.has_errors());
            assert_eq!(
                entry(&report, code).category,
                Category::Error,
                "{}",
                report.to_text()
            );
            report
        }
        other => panic!(
            "expected {code}, got {:?}",
            other.map(|o| o.report.to_text())
        ),
    }
}

// ------------------------------------------------------------------ document builders

fn src(id: &str, vals: &str, stride: usize) -> String {
    let n = vals.split_whitespace().count();
    format!(
        r##"<source id="{id}"><float_array id="{id}-a" count="{n}">{vals}</float_array><technique_common><accessor source="#{id}-a" count="{}" stride="{stride}"/></technique_common></source>"##,
        n / stride
    )
}

fn name_src(id: &str, kind: &str, vals: &str) -> String {
    let n = vals.split_whitespace().count();
    format!(
        r##"<source id="{id}"><{kind} id="{id}-a" count="{n}">{vals}</{kind}><technique_common><accessor source="#{id}-a" count="{n}" stride="1"><param name="JOINT" type="name"/></accessor></technique_common></source>"##
    )
}

/// `<geometry id>` with positions `pos`, extra `<source>`s and primitives.
fn geom(id: &str, pos: &str, sources: &str, prims: &str) -> String {
    format!(
        r##"<geometry id="{id}" name="{id}"><mesh>{}{sources}<vertices id="{id}-v"><input semantic="POSITION" source="#{id}-p"/></vertices>{prims}</mesh></geometry>"##,
        src(&format!("{id}-p"), pos, 3)
    )
}

fn vin(id: &str) -> String {
    format!(r##"<input semantic="VERTEX" source="#{id}-v" offset="0"/>"##)
}

fn collada(asset: &str, libs: &str, nodes: &str) -> String {
    format!(
        r##"<?xml version="1.0" encoding="utf-8"?>
<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema" version="1.4.1"><asset>{asset}</asset>{libs}<library_visual_scenes><visual_scene id="S" name="S">{nodes}</visual_scene></library_visual_scenes><scene><instance_visual_scene url="#S"/></scene></COLLADA>"##
    )
}

const TRI: &str = "0 0 0  1 0 0  0 1 0";

fn tri_doc() -> String {
    let g = geom(
        "Tri",
        TRI,
        "",
        &format!(
            "<triangles count=\"1\">{}<p>0 1 2</p></triangles>",
            vin("Tri")
        ),
    );
    collada(
        "",
        &format!("<library_geometries>{g}</library_geometries>"),
        r##"<node id="N" name="N"><instance_geometry url="#Tri"/></node>"##,
    )
}

fn close(a: [f32; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (f64::from(a[i]) - b[i]).abs() < 1e-5)
}

fn close64(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-9)
}

fn node<'a>(s: &'a IrScene, name: &str) -> &'a bw_ir::IrNode {
    s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| {
        panic!(
            "node {name} missing: {:?}",
            s.nodes.iter().map(|n| &n.name).collect::<Vec<_>>()
        )
    })
}

// ------------------------------------------------------------------ sniffing

#[test]
fn sniff_recognises_collada_only() {
    assert_eq!(
        sniff(b"<?xml version=\"1.0\"?>\n<COLLADA version=\"1.4.1\">"),
        90
    );
    assert_eq!(sniff(b"\xEF\xBB\xBF  <COLLADA>"), 90);
    assert_eq!(sniff(b"<?xml version=\"1.0\"?><!-- long comment"), 5);
    assert_eq!(sniff(b"<?xml version=\"1.0\"?><svg/>"), 5);
    assert_eq!(sniff(b"v 1 2 3\n<COLLADA"), 0);
    assert_eq!(sniff(b"glTF\x02\0\0\0"), 0);
    assert_eq!(sniff(b"Kaydara FBX Binary  \0"), 0);
    assert_eq!(sniff(b""), 0);
}

// ------------------------------------------------------------------ fixture

#[test]
fn fixture_two_bone_column_imports_and_deforms() {
    let out = reg()
        .import(&fixtures().join("skinned_2bone.dae"), OpOptions::default())
        .unwrap_or_else(|e| panic!("{e:?}"));
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(out.plugin_id, PLUGIN_ID);
    assert!(!r.has_errors(), "{}", r.to_text());

    assert_eq!(s.skeletons.len(), 1);
    let sk = &s.skeletons[0];
    assert_eq!(sk.name, "Armature");
    assert_eq!(
        sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        ["Bone1", "Bone2"]
    );
    assert_eq!(sk.bones[0].parent_index, -1);
    assert_eq!(sk.bones[1].parent_index, 0);
    assert!(close64(sk.bones[1].rest_local.t, [0.0, 1.0, 0.0]));
    assert!(close64(sk.bones[1].bind_local.t, [0.0, 1.0, 0.0]));
    assert!((sk.bones[0].length - 1.0).abs() < 1e-9);
    entry(r, "BONE_LENGTH_DERIVED");

    assert_eq!(s.meshes.len(), 1);
    let m = &s.meshes[0];
    assert_eq!(
        m.positions.len(),
        12,
        "one vertex per position (no attribute splits)"
    );
    assert_eq!(m.indices.len(), 8 * 6, "8 quads fan-triangulated");
    assert_eq!(entry(r, "DAE_TRIANGULATED").category, Category::Converted);
    assert_eq!(m.submeshes.len(), 1);
    assert!(m.submeshes[0].material.is_some());
    assert_eq!(s.materials.len(), 1);
    let bc = s.materials[0].base_color;
    assert!((bc[0] - 0.8).abs() < 1e-6 && (bc[1] - 0.2).abs() < 1e-6 && (bc[3] - 1.0).abs() < 1e-6);
    entry(r, "DAE_SHADING_TO_BASE_COLOR");

    let skin = m.skin.as_ref().expect("skin");
    assert_eq!(skin.skeleton, sk.id);
    assert_eq!(skin.influences_per_vertex.len(), 12);
    assert_eq!(skin.inverse_bind_matrices.len(), 2);
    assert!(
        (skin.inverse_bind_matrices[1][13] + 1.0).abs() < 1e-9,
        "IBM of Bone2 translates by -1 in Y"
    );
    for (v, p) in m.positions.iter().enumerate() {
        let inf = &skin.influences_per_vertex[v];
        let sum: f32 = inf.iter().map(|i| i.weight).sum();
        assert!((sum - 1.0).abs() < 1e-6);
        let expect = if p[1] < 0.5 {
            1
        } else if p[1] < 1.5 {
            2
        } else {
            1
        };
        assert_eq!(inf.len(), expect, "vertex {v} at {p:?}");
    }

    let column = node(s, "Column");
    assert_eq!(column.mesh, Some(m.id));
    assert_eq!(column.skeleton, Some(sk.id));
    assert!(
        !s.nodes
            .iter()
            .any(|n| n.name == "Bone1" || n.name == "Bone2"),
        "joints are bones, not nodes"
    );
    assert!(s.extensions.data.contains_key("dae:asset"));
    assert_eq!(s.source_metadata.format.as_deref(), Some("dae"));

    // Rest pose reproduces the mesh; bending Bone2 moves the top ring.
    let mut def = bw_rig_engine::Deformed::default();
    let mut pose = bw_rig_engine::ScenePose::rest(s);
    bw_rig_engine::deform_mesh(s, 0, &pose, None, None, &mut def).expect("skinned");
    for (a, b) in def.positions.iter().zip(&m.positions) {
        assert!(close(*a, b.map(f64::from)), "{a:?} vs {b:?}");
    }
    pose.skeletons[0].locals[1].r =
        quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
    bw_rig_engine::deform_mesh(s, 0, &pose, None, None, &mut def).expect("skinned");
    let at = |p: [f32; 3]| m.positions.iter().position(|q| *q == p).unwrap();
    assert!(
        close(def.positions[at([-0.5, 2.0, -0.5])], [-1.0, 0.5, -0.5]),
        "{:?}",
        def.positions[at([-0.5, 2.0, -0.5])]
    );
    assert!(
        close(def.positions[at([-0.5, 1.0, -0.5])], [-0.25, 0.75, -0.5]),
        "{:?}",
        def.positions[at([-0.5, 1.0, -0.5])]
    );
    assert!(close(
        def.positions[at([-0.5, 0.0, -0.5])],
        [-0.5, 0.0, -0.5]
    ));
}

#[test]
fn skin_space_conversion_keeps_rest_pose_consistent() {
    // The fixture authored as Z-up centimetres: joints, IBMs and vertices
    // convert with one basis change, so the rest pose still reproduces the mesh.
    let text = std::fs::read_to_string(fixtures().join("skinned_2bone.dae")).unwrap();
    let text = text
        .replace(
            r#"<unit name="meter" meter="1"/>"#,
            r#"<unit meter="0.01"/>"#,
        )
        .replace("Y_UP", "Z_UP");
    let out = run(text);
    let s = &out.scene;
    let sk = &s.skeletons[0];
    assert!(
        close64(sk.bones[1].rest_local.t, [0.0, 0.0, -0.01]),
        "{:?}",
        sk.bones[1].rest_local.t
    );
    assert!(close64(sk.bones[1].bind_local.t, [0.0, 0.0, -0.01]));
    let m = &s.meshes[0];
    assert!(
        m.positions
            .iter()
            .any(|p| close(*p, [-0.005, 0.005, -0.02])),
        "{:?}",
        m.positions
    );
    let mut def = bw_rig_engine::Deformed::default();
    bw_rig_engine::deform_mesh(
        s,
        0,
        &bw_rig_engine::ScenePose::rest(s),
        None,
        None,
        &mut def,
    )
    .unwrap();
    for (a, b) in def.positions.iter().zip(&m.positions) {
        assert!(close(*a, b.map(f64::from)), "{a:?} vs {b:?}");
    }
    entry(&out.report, "DAE_SPACE_CONVERTED");
}

#[test]
fn import_is_deterministic() {
    let f = fixtures().join("skinned_2bone.dae");
    let a = reg().import(&f, OpOptions::default()).unwrap();
    let b = reg().import(&f, OpOptions::default()).unwrap();
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
    let t = Tmp::new("det");
    let p = t.write("d.dae", dropped_doc());
    let a = reg().import(&p, OpOptions::default()).unwrap();
    let b = reg().import(&p, OpOptions::default()).unwrap();
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
}

// ------------------------------------------------------------------ geometry

fn cube_doc() -> String {
    let pos = "-1 -1 -1  1 -1 -1  1 1 -1  -1 1 -1  -1 -1 1  1 -1 1  1 1 1  -1 1 1";
    let nrm = "0 0 -1  0 0 1  0 -1 0  0 1 0  -1 0 0  1 0 0";
    let quads = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [3, 7, 6, 2],
        [0, 4, 7, 3],
        [1, 2, 6, 5],
    ];
    let mut p = String::new();
    for (n, q) in quads.iter().enumerate() {
        for t in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            for v in t {
                p.push_str(&format!("{v} {n} "));
            }
        }
    }
    let prim = format!(
        r##"<triangles material="m" count="12">{}<input semantic="NORMAL" source="#Cube-n" offset="1"/><p>{p}</p></triangles>"##,
        vin("Cube")
    );
    let g = geom("Cube", pos, &src("Cube-n", nrm, 3), &prim);
    let libs = format!(
        r##"<library_effects><effect id="RedFx"><profile_COMMON><technique sid="c"><phong><diffuse><color>1 0 0 1</color></diffuse><shininess><float>20</float></shininess></phong></technique></profile_COMMON></effect></library_effects><library_materials><material id="Red" name="Red"><instance_effect url="#RedFx"/></material></library_materials><library_geometries>{g}</library_geometries>"##
    );
    collada(
        r#"<unit meter="1"/><up_axis>Y_UP</up_axis>"#,
        &libs,
        r##"<node id="Cube" name="Cube"><instance_geometry url="#Cube"><bind_material><technique_common><instance_material symbol="m" target="#Red"/></technique_common></bind_material></instance_geometry></node>"##,
    )
}

#[test]
fn cube_with_face_normals_splits_corners() {
    let out = run(cube_doc());
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(s.meshes.len(), 1);
    let m = &s.meshes[0];
    assert_eq!(m.positions.len(), 24, "8 corners × 3 face normals");
    assert_eq!(m.indices.len(), 36);
    assert_eq!(m.normals.len(), 24);
    for n in &m.normals {
        assert!((n.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-6);
    }
    assert!(m.positions.iter().all(|p| p.iter().all(|v| v.abs() == 1.0)));
    assert_eq!(s.materials.len(), 1);
    assert_eq!(s.materials[0].name, "Red");
    assert_eq!(s.materials[0].base_color, [1.0, 0.0, 0.0, 1.0]);
    assert!(m.submeshes[0].material.is_some());
    assert_eq!(node(s, "Cube").mesh, Some(m.id));
    assert!(
        !has(r, "DAE_SPACE_CONVERTED"),
        "Y-up metres need no conversion"
    );
    let bag = s
        .extensions
        .data
        .keys()
        .find(|k| k.starts_with("dae:material:"))
        .expect("material bag");
    assert!(s.extensions.data[bag].to_string().contains("shininess"));
    entry(r, "DAE_READ");
}

#[test]
fn z_up_centimetres_convert_to_y_up_metres() {
    let g = geom(
        "Tri",
        "0 0 0  100 0 0  0 0 100",
        "",
        &format!(
            "<triangles count=\"1\">{}<p>0 1 2</p></triangles>",
            vin("Tri")
        ),
    );
    let doc = collada(
        r#"<unit name="centimeter" meter="0.01"/><up_axis>Z_UP</up_axis>"#,
        &format!("<library_geometries>{g}</library_geometries>"),
        r##"<node id="N" name="N"><translate>0 0 100</translate><rotate>0 0 1 90</rotate><instance_geometry url="#Tri"/></node>"##,
    );
    let out = run(doc);
    let (s, r) = (&out.scene, &out.report);
    let m = &s.meshes[0];
    assert!(close(m.positions[1], [1.0, 0.0, 0.0]), "{:?}", m.positions);
    assert!(
        close(m.positions[2], [0.0, 1.0, 0.0]),
        "file +Z is canonical +Y: {:?}",
        m.positions
    );
    let n = node(s, "N");
    assert!(close64(n.local.t, [0.0, 1.0, 0.0]), "{:?}", n.local.t);
    // Canonical +X → file +X (100 units) → rotated to file +Y → + file (0,0,100).
    let p = mat4_transform_point(&n.local.to_mat4(), [1.0, 0.0, 0.0]);
    assert!(close64(p, [0.0, 1.0, -1.0]), "{p:?}");
    assert_eq!(s.source_metadata.source_up_axis, Some(UpAxis::Z));
    assert_eq!(s.source_metadata.source_unit_scale_meters, Some(0.01));
    assert_eq!(
        entry(r, "DAE_SPACE_CONVERTED").category,
        Category::Converted
    );
}

#[test]
fn node_transform_stacks_compose_in_document_order() {
    let nodes = r##"
<node id="A" name="A"><translate>1 2 3</translate><rotate>0 1 0 90</rotate><scale>2 2 2</scale>
  <node id="A1" name="A1"><translate>0 0 1</translate></node></node>
<node id="B" name="B"><matrix>1 0 0 5  0 1 0 6  0 0 1 7  0 0 0 1</matrix></node>
<node id="C" name="C"><rotate>0 0 1 90</rotate><translate>1 0 0</translate></node>
<node id="D" name="D"><lookat>0 0 5  0 0 0  0 1 0</lookat></node>
<node id="E" name="E"><skew>45 0 1 0 1 0 0</skew></node>"##;
    let out = run(collada("", "", nodes));
    let (s, r) = (&out.scene, &out.report);
    let a = node(s, "A");
    assert!(close64(a.local.t, [1.0, 2.0, 3.0]) && close64(a.local.s, [2.0, 2.0, 2.0]));
    assert!(close64(
        mat4_transform_point(&a.local.to_mat4(), [1.0, 0.0, 0.0]),
        [1.0, 2.0, 1.0]
    ));
    let a1 = node(s, "A1");
    assert_eq!(a1.parent, Some(a.id));
    assert!(
        close64(a1.local.t, [0.0, 0.0, 1.0]),
        "exact local under a plain node"
    );
    assert!(
        close64(node(s, "B").local.t, [5.0, 6.0, 7.0]),
        "row-major <matrix>"
    );
    assert!(
        close64(node(s, "C").local.t, [0.0, 1.0, 0.0]),
        "rotate then translate"
    );
    let d = node(s, "D");
    assert!(close64(d.local.t, [0.0, 0.0, 5.0]));
    assert!(close64(
        mat4_transform_point(&d.local.to_mat4(), [0.0, 0.0, -1.0]),
        [0.0, 0.0, 4.0]
    ));
    entry(r, "DAE_LOOKAT_CONVERTED");
    entry(r, "DAE_SKEW_CONVERTED");
    assert_eq!(entry(r, "DAE_SHEAR").category, Category::Approximated);
    let e = node(s, "E");
    assert!(
        s.extensions
            .data
            .keys()
            .any(|k| k.starts_with("dae:node:") && k.ends_with(":matrix")),
        "raw sheared matrix kept: {:?}",
        e.name
    );
}

#[test]
fn polylists_polygons_and_strips_are_triangulated() {
    let pos = "0 0 0  1 0 0  1 1 0  0 1 0  0.5 1.5 0  2 0 0  2 1 0";
    let l = "2 0 0  2 1 0  1 1 0  1 2 0  0 2 0  0 0 0";
    let v = vin("P");
    let prims = format!(
        "<polylist count=\"3\">{v}<vcount>3 4 5</vcount><p>1 5 6  0 1 2 3  0 1 2 4 3</p></polylist>\
         <polygons count=\"1\">{v}<ph><p>0 1 2 3</p><h>0 1 2</h></ph></polygons>\
         <tristrips count=\"1\">{v}<p>0 1 3 2</p></tristrips>\
         <lines count=\"1\">{v}<p>0 1</p></lines>"
    );
    let concave = format!(
        "<polylist count=\"1\">{}<vcount>6</vcount><p>0 1 2 3 4 5</p></polylist>",
        vin("L")
    );
    let libs = format!(
        "<library_geometries>{}{}</library_geometries>",
        geom("P", pos, "", &prims),
        geom("L", l, "", &concave)
    );
    let out = run(collada(
        "",
        &libs,
        r##"<node id="N" name="N"><instance_geometry url="#P"/><instance_geometry url="#L"/></node>"##,
    ));
    let (s, r) = (&out.scene, &out.report);
    let p = &s.meshes[0];
    assert_eq!(p.name, "P");
    assert_eq!(
        p.submeshes.iter().map(|m| m.count).collect::<Vec<_>>(),
        [18, 6, 6],
        "polylist, polygon outline, strip; lines dropped"
    );
    assert_eq!(p.indices.len(), 30);
    assert_eq!(s.meshes[1].indices.len(), 12);
    assert!(
        entry(r, "DAE_TRIANGULATED").message.contains("count 4"),
        "{}",
        r.to_text()
    );
    assert_eq!(entry(r, "DAE_CONCAVE_FAN").category, Category::Approximated);
    assert!(entry(r, "DAE_CONCAVE_FAN").message.contains("count 1"));
    assert_eq!(
        entry(r, "DAE_POLYGON_HOLES_DROPPED").category,
        Category::Approximated
    );
    assert_eq!(
        entry(r, "DAE_STRIPS_FANS_CONVERTED").category,
        Category::Converted
    );
    assert_eq!(entry(r, "DAE_LINES_DROPPED").category, Category::Dropped);
    // Second instance on one node becomes an extra child node.
    entry(r, "DAE_MULTI_INSTANCE");
    assert_eq!(s.nodes.len(), 2);
}

#[test]
fn differing_attribute_indices_split_vertices() {
    let uv = "0 0  1 0  1 1  0 1  0.5 0.25";
    let prims = format!(
        r##"<polylist count="2">{}<input semantic="TEXCOORD" source="#Q-uv" offset="1" set="0"/><input semantic="TEXTANGENT" source="#nothing" offset="1"/><vcount>4 3</vcount><p>0 0 1 1 2 2 3 3  0 4 2 2 1 1</p></polylist><triangles count="1">{}<p>1 2 3</p></triangles>"##,
        vin("Q"),
        vin("Q")
    );
    let g = geom(
        "Q",
        "0 0 0  1 0 0  1 1 0  0 1 0",
        &src("Q-uv", uv, 2),
        &prims,
    );
    let out = run(collada(
        "",
        &format!("<library_geometries>{g}</library_geometries>"),
        r##"<node id="N"><instance_geometry url="#Q"/></node>"##,
    ));
    let (s, r) = (&out.scene, &out.report);
    let m = &s.meshes[0];
    assert_eq!(
        m.positions.len(),
        5 + 3,
        "position 0 splits by UV; the UV-less triangle gets its own vertices"
    );
    assert_eq!(m.uvs.len(), 1);
    assert_eq!(m.uvs[0][4], [0.5, 0.75], "v flipped");
    assert_eq!(m.uvs[0][2], [1.0, 0.0]);
    assert_eq!(m.uvs[0][7], [0.0, 1.0], "filled with (0,0), then flipped");
    entry(r, "DAE_UV_FLIPPED");
    assert_eq!(entry(r, "DAE_ATTR_FILLED").category, Category::Warning);
    let d = entry(r, "DAE_INPUT_DROPPED");
    assert!(
        d.category == Category::Dropped && d.message.contains("TEXTANGENT"),
        "{}",
        d.message
    );
}

// ------------------------------------------------------------------ controllers

#[test]
fn morph_targets_become_blend_shapes() {
    for (method, expect) in [
        ("NORMALIZED", [0.0, 0.0, 1.0]),
        ("RELATIVE", [0.0, 0.0, 1.0]),
    ] {
        let target = if method == "RELATIVE" {
            "0 0 1  0 0 1  0 0 1"
        } else {
            "0 0 1  1 0 1  0 1 1"
        };
        let libs = format!(
            r##"<library_geometries>{}{}{}</library_geometries><library_controllers><controller id="M" name="M"><morph source="#Base" method="{method}">{}{}<targets><input semantic="MORPH_TARGET" source="#M-t"/><input semantic="MORPH_WEIGHT" source="#M-w"/></targets></morph></controller></library_controllers>"##,
            geom(
                "Base",
                TRI,
                "",
                &format!(
                    "<triangles count=\"1\">{}<p>0 1 2</p></triangles>",
                    vin("Base")
                )
            ),
            geom(
                "T1",
                target,
                "",
                &format!(
                    "<triangles count=\"1\">{}<p>0 1 2</p></triangles>",
                    vin("T1")
                )
            ),
            geom("T2", "0 0 0  1 0 0", "", ""),
            name_src("M-t", "IDREF_array", "T1 T2"),
            src("M-w", "0.25 0.5", 1),
        );
        let out = run(collada(
            "",
            &libs,
            r##"<node id="N" name="N"><instance_controller url="#M"/></node>"##,
        ));
        let (s, r) = (&out.scene, &out.report);
        assert_eq!(
            s.meshes.len(),
            1,
            "targets are not emitted as meshes ({method})"
        );
        let m = &s.meshes[0];
        assert_eq!(m.blend_shapes.len(), 1);
        let b = &m.blend_shapes[0];
        assert_eq!(b.name, "T1");
        assert!((b.default_weight - 0.25).abs() < 1e-6);
        assert!(
            b.position_deltas.iter().all(|d| close(*d, expect)),
            "{method}: {:?}",
            b.position_deltas
        );
        let mm = entry(r, "DAE_MORPH_TARGET_MISMATCH");
        assert!(mm.category == Category::Dropped && mm.message.contains("T2"));
        assert_eq!(node(s, "N").mesh, Some(m.id));
    }
}

fn many_joint_doc() -> String {
    let joints: Vec<String> = (0..9).map(|k| format!("J{k}")).collect();
    let names = format!("{} Ghost", joints.join(" "));
    // Vertex 0: all ten joints at 0.2 each (sum 2); vertex 1: J0 plus a bind-shape (-1) influence; vertex 2: J0.
    let mut v = String::new();
    for j in 0..10 {
        v.push_str(&format!("{j} 0 "));
    }
    v.push_str("0 1 -1 0 0 1");
    let libs = format!(
        r##"<library_geometries>{}</library_geometries><library_controllers><controller id="Sk" name="Sk"><skin source="#Tri">{}{}<joints><input semantic="JOINT" source="#Sk-j"/></joints><vertex_weights count="3"><input semantic="JOINT" source="#Sk-j" offset="0"/><input semantic="WEIGHT" source="#Sk-w" offset="1"/><vcount>10 2 1</vcount><v>{v}</v></vertex_weights></skin></controller></library_controllers>"##,
        geom(
            "Tri",
            TRI,
            "",
            &format!(
                "<triangles count=\"1\">{}<p>0 1 2</p></triangles>",
                vin("Tri")
            )
        ),
        name_src("Sk-j", "Name_array", &names),
        src("Sk-w", "0.2 1", 1),
    );
    let mut nodes = String::from(r#"<node id="Rig" name="Rig">"#);
    for (k, j) in joints.iter().enumerate() {
        nodes.push_str(&format!(r#"<node id="{j}" sid="{j}" name="{j}" type="JOINT"><translate>{k} 0 0</translate></node>"#));
    }
    nodes.push_str(r##"</node><node id="Body" name="Body"><instance_controller url="#Sk"><skeleton>#Rig</skeleton></instance_controller></node>"##);
    collada("", &libs, &nodes)
}

#[test]
fn skin_weights_are_normalised_and_unusual_influences_reported() {
    let out = run(many_joint_doc());
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(s.skeletons.len(), 1, "one skin's joints form one skeleton");
    let sk = &s.skeletons[0];
    assert_eq!(sk.name, "Rig");
    assert_eq!(sk.bones.len(), 10);
    assert!(sk.bones.iter().any(|b| b.name == "Ghost"));
    let skin = s.meshes[0].skin.as_ref().unwrap();
    let v0 = &skin.influences_per_vertex[0];
    assert_eq!(v0.len(), 10);
    assert!((v0.iter().map(|i| i.weight).sum::<f32>() - 1.0).abs() < 1e-5);
    assert!(v0.iter().all(|i| (i.weight - 0.1).abs() < 1e-6));
    assert_eq!(skin.influences_per_vertex[1].len(), 1);
    assert_eq!(entry(r, "DAE_MANY_INFLUENCES").category, Category::Warning);
    assert_eq!(
        entry(r, "DAE_WEIGHTS_NORMALIZED").category,
        Category::Converted
    );
    assert_eq!(
        entry(r, "DAE_BIND_SHAPE_WEIGHTS_DROPPED").category,
        Category::Approximated
    );
    let u = entry(r, "DAE_JOINT_UNRESOLVED");
    assert!(u.category == Category::Warning && u.message.contains("Ghost"));
    entry(r, "DAE_IBM_MISSING");
    assert_eq!(node(s, "Body").skeleton, Some(sk.id));
}

#[test]
fn library_nodes_are_instanced_and_cycles_cut() {
    let g = geom(
        "Tri",
        TRI,
        "",
        &format!(
            "<triangles count=\"1\">{}<p>0 1 2</p></triangles>",
            vin("Tri")
        ),
    );
    let libs = format!(
        r##"<library_geometries>{g}</library_geometries><library_nodes><node id="Leg" name="Leg"><instance_geometry url="#Tri"/></node><node id="Loop" name="Loop"><instance_node url="#Loop"/></node></library_nodes>"##
    );
    let nodes = r##"<node id="L1" name="L1"><instance_node url="#Leg"/></node><node id="L2" name="L2"><translate>3 0 0</translate><instance_node url="#Leg"/><instance_node url="#Loop"/></node>"##;
    let out = run(collada("", &libs, nodes));
    let (s, r) = (&out.scene, &out.report);
    let legs: Vec<_> = s.nodes.iter().filter(|n| n.name == "Leg").collect();
    assert_eq!(legs.len(), 2);
    assert_eq!(s.meshes.len(), 1, "one mesh shared by both instances");
    assert!(legs.iter().all(|n| n.mesh == Some(s.meshes[0].id)));
    assert_eq!(legs[1].parent, Some(node(s, "L2").id));
    assert_eq!(
        entry(r, "DAE_INSTANCE_NODE_CYCLE").category,
        Category::Warning
    );
}

// ------------------------------------------------------------------ dropped data

fn dropped_doc() -> String {
    let g = geom(
        "Tri",
        TRI,
        "",
        &format!(
            "<triangles material=\"m\" count=\"1\">{}<p>0 1 2</p></triangles>",
            vin("Tri")
        ),
    );
    let libs = format!(
        r##"<library_animations><animation id="walk"><channel source="#s" target="N/translate"/><channel source="#s" target="N/rotate"/></animation></library_animations>
<library_animation_clips><animation_clip id="clip1"/></library_animation_clips>
<library_cameras><camera id="cam" name="cam"/></library_cameras>
<library_lights><light id="sun" name="sun"/></library_lights>
<library_images><image id="tex" name="tex"><init_from>tex.png</init_from></image></library_images>
<library_effects><effect id="Fx"><profile_COMMON><newparam sid="surf"><surface type="2D"><init_from>tex</init_from></surface></newparam><newparam sid="samp"><sampler2D><source>surf</source></sampler2D></newparam><technique sid="c"><lambert><diffuse><texture texture="samp" texcoord="UV0"/></diffuse></lambert></technique></profile_COMMON><profile_GLSL/></effect></library_effects>
<library_materials><material id="Mat" name="Mat"><instance_effect url="#Fx"/></material></library_materials>
<library_geometries>{g}</library_geometries>
<library_physics_scenes><physics_scene id="ps"/></library_physics_scenes>
<library_kinematics_models><kinematics_model id="km"/></library_kinematics_models>
<library_nodes><node id="Spare" name="Spare"/></library_nodes>
<library_foo/>"##
    );
    let nodes = r##"<node id="N" name="N"><instance_geometry url="#Tri"><bind_material><technique_common><instance_material symbol="m" target="#Mat"/></technique_common></bind_material></instance_geometry><instance_camera url="#cam"/><extra><technique profile="MAX3D"><x>1</x></technique></extra></node>"##;
    collada(
        "<contributor><authoring_tool>test</authoring_tool></contributor>",
        &libs,
        nodes,
    )
}

#[test]
fn unsupported_content_is_reported_dropped_with_names() {
    let out = run(dropped_doc());
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(s.meshes.len(), 1);
    for (code, name) in [
        // Component targets (not a whole <matrix>), and a clip naming no animation.
        ("DAE_ANIMATION_TARGET_UNSUPPORTED", "N/translate"),
        ("DAE_ANIMATION_CLIPS_DROPPED", "clip1"),
        ("DAE_CAMERAS_DROPPED", "cam"),
        ("DAE_LIGHTS_DROPPED", "sun"),
        // The diffuse texture is imported now; its file is absent.
        ("DAE_IMAGE_MISSING", "tex.png"),
        ("DAE_EFFECT_PROFILES_DROPPED", "profile_GLSL"),
        ("DAE_PHYSICS_DROPPED", "ps"),
        ("DAE_KINEMATICS_DROPPED", "km"),
        ("DAE_NODE_INSTANCES_DROPPED", "instance_camera"),
        ("DAE_EXTRA_DROPPED", "MAX3D"),
        ("DAE_LIBRARY_NODES_UNUSED", "Spare"),
        ("DAE_UNKNOWN_ELEMENT_DROPPED", "library_foo"),
    ] {
        let e = entry(r, code);
        assert_eq!(e.category, Category::Dropped, "{code}");
        assert!(e.message.contains(name), "{code}: {}", e.message);
    }
    assert!(
        entry(r, "DAE_ANIMATION_TARGET_UNSUPPORTED")
            .message
            .contains("count 2")
    );
    let info = s.extensions.data["dae:asset"].to_string();
    assert!(
        info.contains("authoring_tool") && info.contains("1.4.1"),
        "{info}"
    );
}

// ------------------------------------------------------------------ hostile input

#[test]
fn malformed_input_fails_cleanly() {
    fail("", "DAE_XML");
    fail("<COLLADA version=\"1.4.1\"><asset>", "DAE_XML");
    fail("<?xml version=\"1.0\"?><foo/>", "DAE_NOT_COLLADA");
    fail("<COLLADA version=\"1.4.1\">&ent;</COLLADA>", "DAE_XML");
    fail(
        b"<COLLADA version=\"1.4.1\">\xff\xfe</COLLADA>".as_slice(),
        "DAE_ENCODING",
    );
    fail(b"\xFF\xFE<\0C\0".as_slice(), "DAE_ENCODING");
    let bad_index = tri_doc().replace("<p>0 1 2</p>", "<p>0 1 7</p>");
    assert!(
        fail(bad_index, "DAE_GEOMETRY")
            .to_text()
            .contains("index 7")
    );
    fail(
        tri_doc().replace("<p>0 1 2</p>", "<p>0 1</p>"),
        "DAE_GEOMETRY",
    );
    fail(
        tri_doc().replace("count=\"9\"", "count=\"99999999999\""),
        "DAE_GEOMETRY",
    );
    fail(
        tri_doc().replace("0 1 0</float_array>", "0 nan 0</float_array>"),
        "DAE_GEOMETRY",
    );
    fail(tri_doc().replace("#S\"", "#Nope\""), "DAE_SCENE");
    let vcount = tri_doc()
        .replace("<triangles count=\"1\">", "<polylist count=\"1\">")
        .replace(
            "<p>0 1 2</p></triangles>",
            "<vcount>4</vcount><p>0 1 2</p></polylist>",
        );
    fail(vcount, "DAE_GEOMETRY");
    let skin = many_joint_doc().replace("<vcount>10 2 1</vcount>", "<vcount>10 2 2</vcount>");
    fail(skin, "DAE_SKIN");
    fail(
        tri_doc().replace(
            "<node id=\"N\" name=\"N\">",
            "<node id=\"N\" name=\"N\"><matrix>1 2 3</matrix>",
        ),
        "DAE_NODE_GRAPH",
    );
}

#[test]
fn hostile_xml_is_bounded() {
    // Entity expansion is never performed: the internal subset is skipped
    // and an undeclared reference is an error.
    let lol = r#"<?xml version="1.0"?><!DOCTYPE lolz [<!ENTITY lol "lol"><!ENTITY lol2 "&lol;&lol;&lol;&lol;">]><COLLADA version="1.4.1">&lol2;</COLLADA>"#;
    fail(lol, "DAE_XML");
    let deep = format!(
        "<COLLADA version=\"1.4.1\">{}{}</COLLADA>",
        "<a>".repeat(400),
        "</a>".repeat(400)
    );
    fail(deep, "DAE_XML");
    let attrs: String = (0..100).map(|k| format!(" a{k}=\"1\"")).collect();
    fail(format!("<COLLADA{attrs}/>"), "DAE_XML");
    // DOCTYPE without entities is counted and ignored.
    let out = run(tri_doc().replacen("<COLLADA", "<!DOCTYPE COLLADA><COLLADA", 1));
    entry(&out.report, "DAE_DOCTYPE_IGNORED");
    // Deep node nesting beyond the node limit is refused.
    let nested = format!("{}{}", r#"<node>"#.repeat(1100), "</node>".repeat(1100));
    assert!(matches!(
        try_import(collada("", "", &nested)),
        Err(HostError::Plugin { .. })
    ));
}

#[test]
fn truncated_and_garbage_input_never_panics() {
    let full = std::fs::read(fixtures().join("skinned_2bone.dae")).unwrap();
    for cut in (0..full.len()).step_by(61) {
        match try_import(&full[..cut]) {
            Ok(o) => assert!(!o.report.has_errors()),
            Err(HostError::Plugin { code, .. }) => assert_eq!(code, RIG_ERR_FORMAT),
            Err(e) => panic!("cut {cut}: {e:?}"),
        }
    }
    let mut x: u32 = 0x1234_5678;
    for _ in 0..8 {
        let mut doc = full.clone();
        for _ in 0..40 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let at = x as usize % doc.len();
            doc[at] = b"<>/\"=0 -9.e#&;x"[(x >> 8) as usize % 15];
        }
        match try_import(&doc) {
            Ok(_) | Err(HostError::Plugin { .. }) => {}
            Err(e) => panic!("{e:?}"),
        }
    }
}
