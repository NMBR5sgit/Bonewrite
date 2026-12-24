//! STL exporter tests through the real plugin host (capability gate, option
//! validation, requirement pre-flight): binary layout, round trips, world
//! transforms, scale, dropped-data reports, determinism, empty scenes.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{
    Influence, IrBlendShape, IrBone, IrExtensionBag, IrMaterial, IrMesh, IrNode, IrScene,
    IrSkeleton, IrSkinBinding, Submesh,
};
use bw_math::{Trs, quat_from_axis_angle};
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
        let p = std::env::temp_dir().join(format!("bw_stlx_{tag}_{}_{n}", std::process::id()));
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

/// A tetrahedron with outward (counter-clockwise) faces.
fn tetra(id: u32, name: &str) -> IrMesh {
    IrMesh {
        id,
        name: name.into(),
        positions: vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ],
        indices: vec![0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3],
        ..Default::default()
    }
}

fn scene_with(meshes: Vec<IrMesh>, nodes: Vec<IrNode>) -> IrScene {
    IrScene {
        meshes,
        nodes,
        ..Default::default()
    }
}

fn simple() -> IrScene {
    scene_with(
        vec![tetra(0, "Tetra")],
        vec![node(0, "Tetra", None, Trs::IDENTITY, Some(0))],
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

type Facet = ([f32; 3], [[f32; 3]; 3]);

/// Decode a binary STL written by the exporter (strict about size and attribute bytes).
fn decode(bytes: &[u8]) -> (Vec<u8>, Vec<Facet>) {
    let n = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(), 84 + 50 * n, "size matches the facet count");
    let f = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
    let facets = (0..n)
        .map(|i| {
            let b = 84 + 50 * i;
            assert_eq!(&bytes[b + 48..b + 50], &[0, 0], "attribute bytes are zero");
            let v = |k: usize| [f(b + k), f(b + k + 4), f(b + k + 8)];
            (v(0), [v(12), v(24), v(36)])
        })
        .collect();
    (bytes[..80].to_vec(), facets)
}

/// Triangle corner positions in index order.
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

// ------------------------------------------------------------------ binary layout

#[test]
fn binary_layout_header_and_facet_normals() {
    let t = Tmp::new("bin");
    let o = t.path("t.stl");
    let out = export(&simple(), &o, OpOptions::default());
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    let bytes = std::fs::read(&o).unwrap();
    let (header, facets) = decode(&bytes);
    assert!(
        header.starts_with(b"Bonewrite"),
        "{:?}",
        String::from_utf8_lossy(&header)
    );
    assert!(!header[..5].eq_ignore_ascii_case(b"solid"));
    assert!(String::from_utf8_lossy(&header).contains("metres"));
    assert_eq!(
        sniff(&bytes[..256.min(bytes.len())]),
        0,
        "never mistaken for ASCII"
    );
    assert_eq!(facets.len(), 4);
    // Facet 0 is the z = 0 face (0,2,1): outward normal -Z; facet 3 the slanted one.
    assert!(close3(facets[0].0, [0.0, 0.0, -1.0]), "{:?}", facets[0]);
    assert!(
        close3(facets[3].0, [1.0, 1.0, 1.0].map(|x: f32| x / 3f32.sqrt())),
        "{:?}",
        facets[3]
    );
    assert_eq!(
        facets[0].1,
        [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]
    );
    assert_eq!(
        entry(&out.report, "STL_UNITS").category,
        Category::Converted
    );
    assert!(entry(&out.report, "STL_UNITS").message.contains("metres"));
}

#[test]
fn binary_round_trip_through_the_importer() {
    let t = Tmp::new("rt");
    let s = simple();
    let o = t.path("t.stl");
    export(&s, &o, OpOptions::default());
    let b = import(&o);
    assert_eq!(b.meshes.len(), 1);
    assert_eq!(
        b.meshes[0].positions.len(),
        4,
        "welded back to the tetrahedron"
    );
    assert_eq!(tri_positions(&b.meshes[0]), tri_positions(&s.meshes[0]));
}

#[test]
fn ascii_option_writes_text_and_round_trips() {
    let t = Tmp::new("ascii");
    let s = simple();
    let o = t.path("t.stl");
    export(&s, &o, opts(r#"{"format":"ascii"}"#));
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(
        text.starts_with(
            "solid Bonewrite\n  facet normal 0 0 -1\n    outer loop\n      vertex 0 0 0\n"
        ),
        "{text}"
    );
    assert!(text.ends_with("endsolid Bonewrite\n"));
    assert!(
        text.is_ascii() && !text.contains('\r') && !text.contains("-0 ") && !text.contains("-0\n")
    );
    assert_eq!(text.matches("endfacet").count(), 4);
    assert!(sniff(text.as_bytes()) >= 60);
    assert_eq!(
        tri_positions(&import(&o).meshes[0]),
        tri_positions(&s.meshes[0])
    );
}

#[test]
fn fixture_cube_round_trips_binary_and_ascii() {
    let a =
        import(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/cube_ascii.stl"));
    let t = Tmp::new("cube");
    for (name, json) in [("b.stl", ""), ("a.stl", r#"{"format":"ascii"}"#)] {
        let o = t.path(name);
        let o_opts = if json.is_empty() {
            OpOptions::default()
        } else {
            opts(json)
        };
        export(&a, &o, o_opts);
        let b = import(&o);
        assert_eq!(b.meshes.len(), 1, "{name}");
        assert_eq!(b.meshes[0].positions, a.meshes[0].positions, "{name}");
        assert_eq!(b.meshes[0].indices, a.meshes[0].indices, "{name}");
    }
}

// ------------------------------------------------------------------ transforms, merging, units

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
    let o = t.path("w.stl");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "STL_WORLD_TRANSFORMS_APPLIED")
            && has(&out.report, "STL_HIERARCHY_FLATTENED"),
        "{}",
        out.report.to_text()
    );
    let m = &import(&o).meshes[0];
    // world = T(10,0,0) * Rz(90) * S(2) * T(0,1,0): (x,y,z) -> (10 - 2(y+1), 2x, 2z)
    let want = |p: [f32; 3]| [10.0 - 2.0 * (p[1] + 1.0), 2.0 * p[0], 2.0 * p[2]];
    let got: Vec<[f32; 3]> = tri_positions(m).into_iter().flatten().collect();
    let exp: Vec<[f32; 3]> = tri_positions(&s.meshes[0])
        .into_iter()
        .flatten()
        .map(want)
        .collect();
    assert!(
        got.iter().zip(&exp).all(|(g, e)| close3(*g, *e)),
        "{got:?}\n{exp:?}"
    );
}

#[test]
fn mirrored_transform_flips_winding_so_normals_stay_outward() {
    let t = Tmp::new("mirror");
    let mut s = simple();
    s.nodes[0].local.s = [-1.0, 1.0, 1.0];
    let o = t.path("m.stl");
    let out = export(&s, &o, OpOptions::default());
    assert!(
        has(&out.report, "STL_MIRROR_WINDING_FLIPPED"),
        "{}",
        out.report.to_text()
    );
    let (_, facets) = decode(&std::fs::read(&o).unwrap());
    // The z = 0 face still points down, the slanted face now points to (-1,1,1).
    assert!(close3(facets[0].0, [0.0, 0.0, -1.0]), "{:?}", facets[0]);
    assert!(
        close3(facets[3].0, [-1.0, 1.0, 1.0].map(|x: f32| x / 3f32.sqrt())),
        "{:?}",
        facets[3]
    );
}

#[test]
fn meshes_are_merged_into_one_solid_and_instances_repeat() {
    let t = Tmp::new("merge");
    let mut s = scene_with(
        vec![tetra(0, "A"), tetra(1, "B")],
        vec![
            node(0, "a", None, Trs::IDENTITY, Some(0)),
            node(
                1,
                "b",
                None,
                Trs {
                    t: [5.0, 0.0, 0.0],
                    ..Trs::IDENTITY
                },
                Some(1),
            ),
            node(
                2,
                "c",
                None,
                Trs {
                    t: [0.0, 5.0, 0.0],
                    ..Trs::IDENTITY
                },
                Some(0),
            ),
        ],
    );
    s.meshes.push(tetra(2, "unused"));
    let o = t.path("mg.stl");
    let out = export(&s, &o, OpOptions::default());
    assert_eq!(
        entry(&out.report, "STL_MESHES_MERGED").category,
        Category::Converted
    );
    assert!(has(&out.report, "STL_MESH_WITHOUT_NODE"));
    let (_, facets) = decode(&std::fs::read(&o).unwrap());
    assert_eq!(facets.len(), 4 * 4, "3 node instances + 1 unplaced mesh");
    assert_eq!(import(&o).meshes.len(), 1, "one solid");
}

#[test]
fn scale_option_writes_millimetres_and_reports_the_unit() {
    let t = Tmp::new("scale");
    let o = t.path("mm.stl");
    let out = export(&simple(), &o, opts(r#"{"scale":1000}"#));
    assert!(
        entry(&out.report, "STL_UNITS")
            .message
            .contains("millimetres"),
        "{}",
        out.report.to_text()
    );
    let (header, facets) = decode(&std::fs::read(&o).unwrap());
    assert!(String::from_utf8_lossy(&header).contains("millimetres"));
    assert_eq!(facets[0].1[1], [0.0, 1000.0, 0.0]);
    assert!(
        close3(facets[3].0, [1.0, 1.0, 1.0].map(|x: f32| x / 3f32.sqrt())),
        "normals stay unit length"
    );
    let out = export(&simple(), &o, opts(r#"{"scale":25.4}"#));
    assert!(
        entry(&out.report, "STL_UNITS")
            .message
            .contains("metres x 25.4")
    );
}

#[test]
fn options_are_validated_by_the_host() {
    let t = Tmp::new("badopt");
    for bad in [
        r#"{"format":"obj"}"#,
        r#"{"scale":0}"#,
        r#"{"scale":"big"}"#,
        r#"{"transform":"local"}"#,
    ] {
        let e = reg()
            .export(&simple(), &t.path("x.stl"), opts(bad))
            .unwrap_err();
        assert!(matches!(e, HostError::Options(_)), "{bad}: {e:?}");
    }
}

// ------------------------------------------------------------------ dropped data

fn rigged() -> IrScene {
    let mut s = simple();
    s.materials.push(IrMaterial {
        name: "red".into(),
        base_color: [1.0, 0.0, 0.0, 1.0],
        metallic: 0.0,
        roughness: 0.5,
        ..IrMaterial::default()
    });
    let m = &mut s.meshes[0];
    m.normals = vec![[0.0, 0.0, 1.0]; 4];
    m.tangents = vec![[1.0, 0.0, 0.0, 1.0]; 4];
    m.uvs = vec![vec![[0.0, 0.0]; 4]];
    m.colors = vec![vec![[1.0; 4]; 4]];
    m.submeshes = vec![Submesh {
        start: 0,
        count: 12,
        material: Some(0),
    }];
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
        bones: vec![IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0)],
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
fn everything_stl_cannot_carry_is_reported_as_dropped() {
    let t = Tmp::new("drop");
    let o = t.path("d.stl");
    let out = export(&rigged(), &o, OpOptions::default());
    for code in [
        "STL_SKELETONS_DROPPED",
        "STL_SKIN_WEIGHTS_DROPPED",
        "STL_MORPHS_DROPPED",
        "STL_UVS_DROPPED",
        "STL_COLORS_DROPPED",
        "STL_MATERIALS_DROPPED",
        "STL_VERTEX_NORMALS_DROPPED",
        "STL_TANGENTS_DROPPED",
        "STL_EXTENSIONS_DROPPED",
        "EXPORT_ANIMATIONS_DROPPED", // reported by the host: animations are not visible to plugins
    ] {
        assert_eq!(
            entry(&out.report, code).category,
            Category::Dropped,
            "{code}\n{}",
            out.report.to_text()
        );
    }
    // The geometry itself is complete and the stored vertex normals did not leak in.
    let (_, facets) = decode(&std::fs::read(&o).unwrap());
    assert_eq!(facets.len(), 4);
    assert!(close3(facets[0].0, [0.0, 0.0, -1.0]));
    let b = import(&o);
    assert!(b.skeletons.is_empty() && b.materials.is_empty() && b.meshes[0].uvs.is_empty());
}

#[test]
fn invalid_input_is_reported_not_hidden() {
    let t = Tmp::new("invalid");
    let mut s = simple();
    s.meshes[0].indices = vec![0, 2, 1, 0, 1, 9, 3];
    let o = t.path("inv.stl");
    let out = export(&s, &o, OpOptions::default());
    for code in ["STL_TRAILING_INDICES", "STL_BAD_TRIANGLES"] {
        assert!(has(&out.report, code), "{code}\n{}", out.report.to_text());
    }
    assert_eq!(decode(&std::fs::read(&o).unwrap()).1.len(), 1);
}

#[test]
fn zero_area_facets_keep_a_zero_normal_and_warn() {
    let t = Tmp::new("zero");
    let mut s = simple();
    s.meshes[0].positions[3] = [1.0, 0.0, 0.0]; // collapses faces onto the x axis
    let o = t.path("z.stl");
    let out = export(&s, &o, OpOptions::default());
    assert_eq!(
        entry(&out.report, "STL_ZERO_AREA_FACETS").category,
        Category::Warning
    );
    let (_, facets) = decode(&std::fs::read(&o).unwrap());
    assert_eq!(facets.len(), 4);
    assert_eq!(facets[1].0, [0.0; 3]);
}

#[test]
fn non_finite_and_overflowing_coordinates_are_replaced_and_reported() {
    let t = Tmp::new("nan");
    let mut s = simple();
    s.meshes[0].positions[1][0] = f32::NAN;
    let out = export(&s, &t.path("n.stl"), OpOptions::default());
    assert_eq!(
        entry(&out.report, "STL_NON_FINITE_VALUES").category,
        Category::Approximated
    );
    let mut s = simple();
    s.meshes[0].positions[1][0] = f32::MAX;
    let out = export(&s, &t.path("o.stl"), opts(r#"{"scale":1000000}"#));
    assert!(
        has(&out.report, "STL_NON_FINITE_VALUES"),
        "{}",
        out.report.to_text()
    );
    let (_, facets) = decode(&std::fs::read(t.path("o.stl")).unwrap());
    assert!(
        facets
            .iter()
            .all(|f| f.1.iter().flatten().all(|v| v.is_finite()))
    );
}

// ------------------------------------------------------------------ determinism, empty scenes

#[test]
fn export_is_byte_identical_twice_in_both_formats() {
    let t = Tmp::new("det");
    let mut s = rigged();
    s.meshes[0].positions[0] = [-0.0, 0.1, 1e-7];
    s.nodes[0].local = Trs {
        t: [0.5, -0.0, 0.25],
        r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.3),
        s: [1.5, 1.5, 1.5],
    };
    for (i, json) in ["", r#"{"format":"ascii","scale":1000}"#, r#"{"scale":0.5}"#]
        .into_iter()
        .enumerate()
    {
        let (a, b) = (t.path(&format!("a{i}.stl")), t.path(&format!("b{i}.stl")));
        let o = || {
            if json.is_empty() {
                OpOptions::default()
            } else {
                opts(json)
            }
        };
        export(&s, &a, o());
        export(&s, &b, o());
        assert_eq!(
            std::fs::read(&a).unwrap(),
            std::fs::read(&b).unwrap(),
            "{json}"
        );
    }
    let text = std::fs::read_to_string(t.path("a1.stl")).unwrap();
    assert!(
        !text.contains("-0 ") && !text.contains("-0\n"),
        "negative zero normalised: {text}"
    );
}

#[test]
fn empty_scene_is_a_clear_error_and_writes_nothing() {
    let t = Tmp::new("empty");
    let o = t.path("e.stl");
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
            assert!(has(&report, "STL_NO_GEOMETRY"), "{}", report.to_text());
        }
        other => panic!("{other:?}"),
    }
    assert!(!o.exists());
}

#[test]
fn a_mesh_without_triangles_is_an_error_too() {
    let t = Tmp::new("notri");
    let mut s = simple();
    s.meshes[0].indices.clear();
    let e = reg()
        .export(
            &s,
            &t.path("h.stl"),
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
