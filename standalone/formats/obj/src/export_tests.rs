//! OBJ exporter tests through the real plugin host (capability gate, option
//! validation, requirement pre-flight): round trips, world transforms,
//! options, dropped-data reports, determinism, empty scenes.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{
    Influence, IrBlendShape, IrBone, IrExtensionBag, IrMaterial, IrMesh, IrNode, IrScene,
    IrSkeleton, IrSkinBinding, Submesh,
};
use bw_math::{QUAT_IDENTITY, Trs, quat_from_axis_angle};
use bw_plugin_host::{HostError, OpOptions, Registry};
use std::path::{Path, PathBuf};

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_objx_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn opts(json: &str) -> OpOptions {
    OpOptions {
        options_json: Some(json.to_string()),
        ..Default::default()
    }
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries
        .iter()
        .find(|e| e.code == code)
        .unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn node(id: u32, name: &str, parent: Option<u32>, local: Trs, mesh: Option<u32>) -> IrNode {
    IrNode {
        id,
        name: name.into(),
        parent,
        local,
        mesh,
        skeleton: None,
        tags: vec![],
        visible: true,
    }
}

/// A unit quad in the XY plane (counter-clockwise seen from +Z) with normals,
/// UVs (0/1 only, so the v flip is exact) and one material submesh.
fn quad(id: u32, name: &str) -> IrMesh {
    IrMesh {
        id,
        name: name.into(),
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]],
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![Submesh {
            start: 0,
            count: 6,
            material: Some(0),
        }],
        ..Default::default()
    }
}

fn red() -> IrMaterial {
    IrMaterial {
        name: "red".into(),
        base_color: [1.0, 0.0, 0.0, 0.5],
        metallic: 0.25,
        roughness: 0.75,
        ..IrMaterial::default()
    }
}

fn scene_with(meshes: Vec<IrMesh>, nodes: Vec<IrNode>, materials: Vec<IrMaterial>) -> IrScene {
    IrScene {
        meshes,
        nodes,
        materials,
        ..Default::default()
    }
}

fn simple() -> IrScene {
    scene_with(
        vec![quad(0, "Quad")],
        vec![node(0, "Quad", None, Trs::IDENTITY, Some(0))],
        vec![red()],
    )
}

fn export(s: &IrScene, path: &Path, o: OpOptions) -> bw_plugin_host::ExportOutcome {
    reg().export(s, path, o).unwrap_or_else(|e| panic!("{e:?}"))
}

fn import(path: &Path) -> IrScene {
    reg()
        .import(path, OpOptions::default())
        .unwrap_or_else(|e| panic!("{e:?}"))
        .scene
}

/// Corner positions of every triangle, in index order.
fn tri_positions(m: &IrMesh) -> Vec<[[f32; 3]; 3]> {
    m.indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| t.map(|i| m.positions[i as usize]))
        .collect()
}

fn close3(a: [f32; 3], b: [f32; 3]) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-5)
}

// ------------------------------------------------------------------ round trips

#[test]
fn round_trip_keeps_positions_indices_uvs_normals_and_material() {
    let t = Tmp::new("rt");
    let s = simple();
    let (o, mtl) = (t.path("q.obj"), t.path("q.mtl"));
    let out = export(&s, &o, OpOptions::default());
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    assert!(mtl.is_file(), "sibling .mtl written");
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(text.contains("mtllib q.mtl\n"), "{text}");
    assert!(
        text.contains("o Quad\n") && text.contains("usemtl red\n"),
        "{text}"
    );
    assert!(
        text.contains("f 1/1/1 2/2/2 3/3/3\n"),
        "1-based v/vt/vn: {text}"
    );
    assert!(
        text.contains("vt 0 1\n"),
        "v flipped to bottom-left: {text}"
    );

    let b = import(&o);
    assert_eq!(b.meshes.len(), 1);
    let (a, bm) = (&s.meshes[0], &b.meshes[0]);
    assert_eq!(bm.name, "Quad");
    assert_eq!(b.nodes[0].name, "Quad");
    assert_eq!(tri_positions(a), tri_positions(bm));
    assert_eq!(bm.positions, a.positions, "vertex order kept");
    assert_eq!(bm.indices, a.indices);
    assert_eq!(bm.uvs, a.uvs);
    assert_eq!(bm.normals, a.normals);
    assert_eq!(b.materials.len(), 1);
    assert_eq!(b.materials[0], s.materials[0]);
    assert_eq!(bm.submeshes[0].material, Some(0));
}

#[test]
fn several_meshes_get_global_offsets_and_unique_names() {
    let t = Tmp::new("multi");
    let mut plain = quad(1, "Quad"); // same name as mesh 0, but no uvs/normals
    plain.uvs.clear();
    plain.normals.clear();
    plain.submeshes.clear();
    plain.positions.iter_mut().for_each(|p| p[2] = 5.0);
    let s = scene_with(
        vec![quad(0, "Quad"), plain],
        vec![
            node(0, "a", None, Trs::IDENTITY, Some(0)),
            node(1, "b", None, Trs::IDENTITY, Some(1)),
        ],
        vec![red()],
    );
    let o = t.path("m.obj");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "OBJ_NAMES_DEDUPLICATED"),
        "{}",
        out.report.to_text()
    );
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(
        text.contains("o Quad\n") && text.contains("o Quad.001\n"),
        "{text}"
    );
    assert!(
        text.contains("f 5 6 7\n"),
        "plain mesh: global v offsets, no vt/vn: {text}"
    );
    assert!(
        text.contains("usemtl\n"),
        "material run ended for unassigned faces: {text}"
    );
    assert!(has(&out.report, "OBJ_USEMTL_RESET"));
    let b = import(&o);
    assert_eq!(b.meshes.len(), 2);
    assert_eq!(tri_positions(&b.meshes[0]), tri_positions(&s.meshes[0]));
    assert_eq!(tri_positions(&b.meshes[1]), tri_positions(&s.meshes[1]));
    assert!(b.meshes[1].uvs.is_empty() && b.meshes[1].normals.is_empty());
    assert_eq!(b.meshes[1].submeshes[0].material, None);
}

#[test]
fn no_materials_means_no_mtl_file() {
    let t = Tmp::new("nomtl");
    let mut s = simple();
    s.materials.clear();
    s.meshes[0].submeshes.clear();
    let o = t.path("n.obj");
    export(&s, &o, OpOptions::default());
    assert!(!t.path("n.mtl").exists());
    assert!(!std::fs::read_to_string(&o).unwrap().contains("mtllib"));
}

#[test]
fn mtl_path_rules() {
    assert_eq!(write::mtl_path("a/b/c.obj"), "a/b/c.mtl");
    assert_eq!(write::mtl_path("C:\\x\\c.OBJ"), "C:\\x\\c.mtl");
    assert_eq!(write::mtl_path("noext"), "noext.mtl");
    assert_eq!(
        write::mtl_path("a.mtl"),
        "a.mtl.mtl",
        "never overwrite the OBJ itself"
    );
    assert_eq!(
        write::mtl_path("d.v1/c"),
        "d.v1/c.mtl",
        "dots in directories are not extensions"
    );
}

// ------------------------------------------------------------------ transforms

#[test]
fn world_transforms_are_applied_through_the_hierarchy() {
    let t = Tmp::new("world");
    let parent = Trs {
        t: [10.0, 0.0, 0.0],
        r: quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2),
        s: [2.0, 2.0, 2.0],
    };
    let child = Trs {
        t: [0.0, 1.0, 0.0],
        ..Trs::IDENTITY
    };
    let mut s = simple();
    s.nodes = vec![
        node(0, "p", None, parent, None),
        node(1, "c", Some(0), child, Some(0)),
    ];
    let o = t.path("w.obj");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "OBJ_WORLD_TRANSFORMS_APPLIED"),
        "{}",
        out.report.to_text()
    );
    assert!(has(&out.report, "OBJ_HIERARCHY_FLATTENED"));
    let m = &import(&o).meshes[0];
    // world = T(10,0,0) * Rz(90) * S(2) * T(0,1,0): (x,y,0) -> (10 - 2(y+1), 2x, 0)
    let want = |p: [f32; 3]| [10.0 - 2.0 * (p[1] + 1.0), 2.0 * p[0], 0.0];
    for (g, p) in m.positions.iter().zip(&s.meshes[0].positions) {
        assert!(close3(*g, want(*p)), "{g:?} vs {:?}", want(*p));
    }
    assert!(
        m.normals.iter().all(|n| close3(*n, [0.0, 0.0, 1.0])),
        "{:?}",
        m.normals
    );
}

#[test]
fn local_option_keeps_mesh_coordinates_and_reports_it() {
    let t = Tmp::new("local");
    let mut s = simple();
    s.nodes[0].local.t = [5.0, 5.0, 5.0];
    let o = t.path("l.obj");
    let out = export(&s, &o, opts(r#"{"transform":"local"}"#));
    assert!(
        has(&out.report, "OBJ_NODE_TRANSFORMS_NOT_APPLIED"),
        "{}",
        out.report.to_text()
    );
    assert!(!has(&out.report, "OBJ_WORLD_TRANSFORMS_APPLIED"));
    assert_eq!(import(&o).meshes[0].positions, s.meshes[0].positions);
}

#[test]
fn mirrored_transform_flips_winding_and_keeps_normals_outward() {
    let t = Tmp::new("mirror");
    let mut s = simple();
    s.nodes[0].local.s = [-1.0, 1.0, 1.0];
    let o = t.path("mi.obj");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "OBJ_MIRROR_WINDING_FLIPPED"),
        "{}",
        out.report.to_text()
    );
    let m = &import(&o).meshes[0];
    assert!(m.positions.iter().all(|p| p[0] <= 0.0));
    for tri in tri_positions(m) {
        let (u, v) = (
            [tri[1][0] - tri[0][0], tri[1][1] - tri[0][1]],
            [tri[2][0] - tri[0][0], tri[2][1] - tri[0][1]],
        );
        assert!(
            u[0] * v[1] - u[1] * v[0] > 0.0,
            "still counter-clockwise from +Z: {tri:?}"
        );
    }
    assert!(m.normals.iter().all(|n| close3(*n, [0.0, 0.0, 1.0])));
}

#[test]
fn mesh_instanced_by_two_nodes_is_written_twice_in_world_mode() {
    let t = Tmp::new("inst");
    let mut s = simple();
    s.nodes = vec![
        node(0, "a", None, Trs::IDENTITY, Some(0)),
        node(
            1,
            "b",
            None,
            Trs {
                t: [0.0, 0.0, 3.0],
                ..Trs::IDENTITY
            },
            Some(0),
        ),
    ];
    let o = t.path("i.obj");
    export(&s, &o, OpOptions::default());
    let b = import(&o);
    assert_eq!(b.meshes.len(), 2);
    assert!(b.meshes[1].positions.iter().all(|p| p[2] == 3.0));
    let o2 = t.path("i2.obj");
    let out = export(&s, &o2, opts(r#"{"transform":"local"}"#));
    assert!(has(&out.report, "OBJ_INSTANCES_MERGED"));
    assert_eq!(import(&o2).meshes.len(), 1);
}

#[test]
fn mesh_without_a_node_is_written_in_its_own_coordinates() {
    let t = Tmp::new("nonode");
    let mut s = simple();
    s.nodes.clear();
    let o = t.path("nn.obj");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "OBJ_MESH_WITHOUT_NODE"),
        "{}",
        out.report.to_text()
    );
    assert_eq!(import(&o).meshes[0].positions, s.meshes[0].positions);
}

// ------------------------------------------------------------------ options

fn coloured() -> IrScene {
    let mut s = simple();
    s.meshes[0].colors = vec![vec![
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 0.5],
        [1.0, 1.0, 1.0, 1.0],
    ]];
    s
}

#[test]
fn vertex_colors_are_off_by_default_and_reported() {
    let t = Tmp::new("col_off");
    let o = t.path("c.obj");
    let out = export(&coloured(), &o, OpOptions::default());
    assert_eq!(
        entry(&out.report, "OBJ_COLORS_DROPPED").category,
        Category::Dropped
    );
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(
        text.contains("v 1 0 0\n") && !text.contains("v 1 0 0 "),
        "{text}"
    );
    assert!(import(&o).meshes[0].colors.is_empty());
}

#[test]
fn vertex_colors_option_writes_rgb_extension() {
    let t = Tmp::new("col_on");
    let o = t.path("c.obj");
    let out = export(&coloured(), &o, opts(r#"{"vertex_colors":true}"#));
    assert!(
        !has(&out.report, "OBJ_COLORS_DROPPED"),
        "{}",
        out.report.to_text()
    );
    assert_eq!(
        entry(&out.report, "OBJ_COLOR_ALPHA_DROPPED").category,
        Category::Dropped
    );
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(
        text.contains("v 0 0 0 1 0 0\n") && text.contains("v 1 0 0 0 1 0\n"),
        "{text}"
    );
    let m = &import(&o).meshes[0];
    assert_eq!(m.colors[0][1], [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(m.colors[0][2], [0.0, 0.0, 1.0, 1.0], "alpha is not carried");
}

#[test]
fn options_are_validated_by_the_host() {
    let t = Tmp::new("badopt");
    let s = simple();
    for bad in [
        r#"{"transform":"sideways"}"#,
        r#"{"vertex_colors":"yes"}"#,
        r#"{"scale":2}"#,
    ] {
        let e = reg().export(&s, &t.path("x.obj"), opts(bad)).unwrap_err();
        assert!(matches!(e, HostError::Options(_)), "{bad}: {e:?}");
    }
}

// ------------------------------------------------------------------ dropped data

fn rigged() -> IrScene {
    let mut s = simple();
    let m = &mut s.meshes[0];
    m.uvs.push(m.uvs[0].clone());
    m.tangents = vec![[1.0, 0.0, 0.0, 1.0]; 4];
    m.blend_shapes = vec![IrBlendShape {
        name: "smile".into(),
        position_deltas: vec![[0.0, 0.1, 0.0]; 4],
        normal_deltas: None,
        default_weight: 0.0,
    }];
    m.skin = Some(IrSkinBinding {
        skeleton: 0,
        influences_per_vertex: vec![
            vec![Influence {
                bone_index: 0,
                weight: 1.0
            }];
            4
        ],
        inverse_bind_matrices: vec![bw_math::IDENTITY],
    });
    let mut sk = IrSkeleton {
        id: 0,
        name: "rig".into(),
        bones: vec![IrBone::new(
            0,
            -1,
            "root",
            Trs {
                r: QUAT_IDENTITY,
                ..Trs::IDENTITY
            },
            1.0,
        )],
        root_count: 1,
    };
    sk.recount_roots();
    s.skeletons.push(sk);
    s.extensions = IrExtensionBag {
        data: [("vrm:meta".to_string(), serde_json::json!({"a": 1}))].into(),
    };
    s.animations.push(bw_ir::IrAnimationClip {
        name: "walk".into(),
        channels: vec![],
    });
    s
}

#[test]
fn everything_obj_cannot_carry_is_reported_as_dropped() {
    let t = Tmp::new("drop");
    let o = t.path("d.obj");
    let out = export(&rigged(), &o, OpOptions::default());
    for code in [
        "OBJ_SKELETONS_DROPPED",
        "OBJ_SKIN_WEIGHTS_DROPPED",
        "OBJ_MORPHS_DROPPED",
        "OBJ_UV_SETS_DROPPED",
        "OBJ_TANGENTS_DROPPED",
        "OBJ_EXTENSIONS_DROPPED",
        "OBJ_ANIMATIONS_DROPPED", // v2 exporters report animations themselves (the host no longer does)
    ] {
        assert_eq!(
            entry(&out.report, code).category,
            Category::Dropped,
            "{code}\n{}",
            out.report.to_text()
        );
    }
    // The geometry itself still round-trips.
    let m = &import(&o).meshes[0];
    assert_eq!(m.positions, rigged().meshes[0].positions);
    assert!(import(&o).skeletons.is_empty());
}

#[test]
fn invalid_input_is_reported_not_hidden() {
    let t = Tmp::new("invalid");
    let mut s = simple();
    let m = &mut s.meshes[0];
    m.indices = vec![0, 1, 2, 0, 2, 9, 1];
    m.submeshes = vec![
        Submesh {
            start: 0,
            count: 3,
            material: Some(7),
        },
        Submesh {
            start: 1,
            count: 3,
            material: Some(0),
        },
    ];
    let o = t.path("inv.obj");
    let out = export(&s, &o, OpOptions::default());
    for code in [
        "OBJ_TRAILING_INDICES",
        "OBJ_BAD_TRIANGLES",
        "OBJ_MATERIAL_INDEX_INVALID",
        "OBJ_SUBMESH_INVALID",
    ] {
        assert!(has(&out.report, code), "{code}\n{}", out.report.to_text());
    }
    assert_eq!(
        import(&o).meshes[0].indices.len(),
        3,
        "only the one valid triangle"
    );
}

#[test]
fn non_finite_values_are_replaced_and_reported() {
    let t = Tmp::new("nan");
    let mut s = simple();
    s.meshes[0].positions[1][0] = f32::NAN;
    let o = t.path("nan.obj");
    let out = export(&s, &o, OpOptions::default());
    assert_eq!(
        entry(&out.report, "OBJ_NON_FINITE_VALUES").category,
        Category::Approximated
    );
    assert!(!std::fs::read_to_string(&o).unwrap().contains("NaN"));
}

// ------------------------------------------------------------------ determinism, empty scenes

#[test]
fn export_is_byte_identical_twice_and_uses_stable_numbers() {
    let t = Tmp::new("det");
    let mut s = rigged();
    s.meshes[0].positions[0] = [-0.0, 0.1, 1e-7];
    s.nodes[0].local = Trs {
        t: [0.5, -0.0, 0.25],
        r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.3),
        s: [1.5, 1.5, 1.5],
    };
    // The OBJ names its MTL, so the two runs use two directories and one file name.
    let (a, b) = (t.path("one/a.obj"), t.path("two/a.obj"));
    std::fs::create_dir_all(a.parent().unwrap()).unwrap();
    std::fs::create_dir_all(b.parent().unwrap()).unwrap();
    export(&s, &a, opts(r#"{"vertex_colors":true}"#));
    export(&s, &b, opts(r#"{"vertex_colors":true}"#));
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    assert_eq!(
        std::fs::read(t.path("one/a.mtl")).unwrap(),
        std::fs::read(t.path("two/a.mtl")).unwrap()
    );
    let text = std::fs::read_to_string(&a).unwrap();
    assert!(
        !text.contains("-0 ") && !text.contains("-0\n"),
        "negative zero normalised: {text}"
    );
    assert!(text.is_ascii() && !text.contains('\r') && !text.starts_with('\u{FEFF}'));
    assert!(text.starts_with("# Bonewrite OBJ exporter "));
}

#[test]
fn empty_scene_is_a_clear_error_and_writes_nothing() {
    let t = Tmp::new("empty");
    let o = t.path("e.obj");
    // The host's `requires = ["mesh"]` pre-flight blocks it first.
    let e = reg()
        .export(&IrScene::default(), &o, OpOptions::default())
        .unwrap_err();
    assert!(matches!(e, HostError::ExportBlocked { .. }), "{e:?}");
    assert!(!o.exists());
    // Forced past the pre-flight, the plugin itself refuses.
    let e = reg()
        .export(
            &IrScene::default(),
            &o,
            OpOptions {
                force: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    match e {
        HostError::Plugin { code, report, .. } => {
            assert_eq!(code, RIG_ERR_FORMAT);
            assert!(has(&report, "OBJ_NO_GEOMETRY"), "{}", report.to_text());
        }
        other => panic!("{other:?}"),
    }
    assert!(!o.exists() && !t.path("e.mtl").exists());
}

#[test]
fn meshes_without_vertices_only_are_an_error_too() {
    let t = Tmp::new("emptymesh");
    let mut s = simple();
    s.meshes[0] = IrMesh {
        id: 0,
        name: "hollow".into(),
        ..Default::default()
    };
    let e = reg()
        .export(
            &s,
            &t.path("h.obj"),
            OpOptions {
                force: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            HostError::Plugin {
                code: RIG_ERR_FORMAT,
                ..
            }
        ),
        "{e:?}"
    );
}

#[test]
fn names_with_control_characters_are_sanitised() {
    let t = Tmp::new("names");
    let mut s = simple();
    s.meshes[0].name = "bad\nname\t".into();
    s.materials[0].name = String::new();
    let o = t.path("s.obj");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "OBJ_NAMES_SANITIZED") && has(&out.report, "OBJ_MATERIAL_NAMES_SANITIZED"),
        "{}",
        out.report.to_text()
    );
    let b = import(&o);
    assert_eq!(b.meshes[0].name, "bad_name_");
    assert_eq!(b.materials[0].name, "material_0");
}
