//! Exporter tests (ADR-0065) through the real plugin host: IR -> ABC -> IR
//! round trips (hierarchy, static meshes, normals, UV sets, colours, face
//! sets), animated exports checked sample by sample against the rig engine
//! (re-imported with `point_cache = "morphs"`), byte-identical output,
//! options and report coverage.

use super::archive::{Archive, PropType};
use super::*;
use bw_core::FidelityReport;
use bw_ir::{
    AnimPath, AnimTarget, Influence, Interpolation, IrAnimChannel, IrAnimationClip, IrBlendShape, IrBone, IrMaterial, IrMesh, IrNode, IrScene, IrSkeleton,
    IrSkinBinding, Submesh,
};
use bw_math::{Trs, mat4_inverse, quat_from_axis_angle};
use bw_plugin_host::{ExportOutcome, HostError, OpOptions, Registry};
use bw_rig_engine::{Deformed, apply_constraints, deform_mesh, sample_clip};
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
        let p = std::env::temp_dir().join(format!("bw_abcw_{tag}_{}_{n}", std::process::id()));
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

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn message<'a>(r: &'a FidelityReport, code: &str) -> &'a str {
    r.entries.iter().find(|e| e.code == code).map(|e| e.message.as_str()).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn export_with(s: &IrScene, path: &Path, options: &str) -> Result<ExportOutcome, HostError> {
    reg().export(s, path, OpOptions { options_json: Some(options.into()), ..OpOptions::default() })
}

fn export(s: &IrScene, path: &Path, options: &str) -> ExportOutcome {
    export_with(s, path, options).unwrap_or_else(|e| panic!("{e:?}"))
}

fn import(path: &Path, options: &str) -> (IrScene, FidelityReport) {
    let o = reg().import(path, OpOptions { options_json: Some(options.into()), ..OpOptions::default() }).unwrap_or_else(|e| panic!("{e:?}"));
    (o.scene, o.report)
}

fn node(id: u32, name: &str, parent: Option<u32>, local: Trs, mesh: Option<u32>, skeleton: Option<u32>) -> IrNode {
    IrNode { id, name: name.into(), parent, local, mesh, skeleton, tags: vec![], visible: true }
}

fn close(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps * a.abs().max(b.abs()).max(1.0)
}

fn close3(a: [f32; 3], b: [f32; 3], eps: f64) -> bool {
    (0..3).all(|k| close(f64::from(a[k]), f64::from(b[k]), eps))
}

fn mat(name: &str) -> IrMaterial {
    IrMaterial { name: name.into(), base_color: [0.5, 0.5, 0.5, 1.0], metallic: 0.0, roughness: 1.0, ..IrMaterial::default() }
}

/// Quad with normals, two UV sets, a colour set and two materials.
fn quad() -> IrMesh {
    IrMesh {
        id: 0,
        name: "Quad".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0], [0.0, 0.6, 0.8], [0.0, 0.0, 1.0], [0.6, 0.0, 0.8]],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]], vec![[0.25, 0.5], [0.75, 0.5], [0.25, 0.0], [0.75, 0.0]]],
        colors: vec![vec![[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 1.0, 0.5]]],
        indices: vec![0, 1, 2, 2, 1, 3],
        submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }, Submesh { start: 3, count: 3, material: Some(1) }],
        ..Default::default()
    }
}

fn static_scene() -> IrScene {
    IrScene {
        meshes: vec![quad()],
        materials: vec![mat("red"), mat("glass")],
        nodes: vec![
            node(0, "Root", None, Trs { t: [1.0, 2.0, 3.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.5), s: [2.0, 2.0, 2.0] }, None, None),
            node(1, "Quad", Some(0), Trs { t: [0.5, 0.0, 0.0], ..Trs::IDENTITY }, Some(0), None),
            node(2, "Empty", Some(0), Trs { t: [0.0, -1.0, 0.0], ..Trs::IDENTITY }, None, None),
        ],
        ..Default::default()
    }
}

#[test]
fn static_hierarchy_mesh_uvs_normals_and_face_sets_round_trip() {
    let s = static_scene();
    let t = Tmp::new("static");
    let p = t.path("quad.abc");
    let x = export(&s, &p, "{}");
    let (b, rep) = import(&p, "{}");
    assert!(!has(&rep, "ABC_VERTICES_SPLIT"), "one point per vertex keeps the vertex order:\n{}", rep.to_text());
    assert_eq!(b.nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["Root", "Quad", "Empty"]);
    assert_eq!(b.nodes[0].parent, None);
    assert_eq!(b.nodes[1].parent, Some(b.nodes[0].id));
    assert_eq!(b.nodes[2].parent, Some(b.nodes[0].id));
    for (a, c) in s.nodes.iter().zip(&b.nodes) {
        for k in 0..3 {
            assert!(close(a.local.t[k], c.local.t[k], 1e-12) && close(a.local.s[k], c.local.s[k], 1e-12), "{a:?} vs {c:?}");
        }
        let dot: f64 = (0..4).map(|k| a.local.r[k] * c.local.r[k]).sum();
        assert!(dot.abs() > 1.0 - 1e-12, "{a:?} vs {c:?}");
    }
    assert_eq!(b.meshes.len(), 1);
    assert_eq!(b.nodes[1].mesh, Some(b.meshes[0].id));
    let (m, o) = (&b.meshes[0], &s.meshes[0]);
    assert_eq!(m.name, "Quad");
    assert_eq!(m.positions, o.positions);
    assert_eq!(m.indices, o.indices, "corners reversed twice");
    assert_eq!(m.normals, o.normals);
    assert_eq!(m.uvs.len(), 2);
    for (su, bu) in o.uvs.iter().zip(&m.uvs) {
        for (a, c) in su.iter().zip(bu) {
            assert!((a[0] - c[0]).abs() < 1e-6 && (a[1] - c[1]).abs() < 1e-6, "{su:?} vs {bu:?}");
        }
    }
    assert_eq!(m.colors, o.colors);
    assert_eq!(m.submeshes.len(), 2);
    assert_eq!(m.submeshes.iter().map(|x| (x.start, x.count)).collect::<Vec<_>>(), [(0, 3), (3, 3)]);
    let names: Vec<&str> = m.submeshes.iter().map(|x| b.materials[x.material.unwrap() as usize].name.as_str()).collect();
    assert_eq!(names, ["red", "glass"]);
    for code in ["ABC_AXES", "ABC_REST_POSE", "ABC_FACESETS", "ABC_MATERIALS_DROPPED"] {
        assert!(has(&x.report, code), "{code}:\n{}", x.report.to_text());
    }
    assert!(!has(&x.report, "ABC_SKELETON_BAKED"));
    assert!(message(&rep, "ABC_ARCHIVE_INFO").contains("Bonewrite"));
}

#[test]
fn archive_layout_follows_the_alembic_schemas() {
    let t = Tmp::new("layout");
    let p = t.path("quad.abc");
    export(&static_scene(), &p, "{}");
    let bytes = std::fs::read(&p).unwrap();
    let ar = Archive::open(&bytes).unwrap();
    assert_eq!((ar.file_version, ar.library_version), (0, ogawa_write::LIBRARY_VERSION));
    assert_eq!(ar.meta.get("_ai_Application"), "Bonewrite");
    assert_eq!(ar.meta.get("_ai_AlembicVersion"), GENERATOR);
    assert_eq!(ar.meta.get("_ai_DateWritten"), "", "no timestamp: output is reproducible");
    assert!(ar.top.props.iter().any(|p| p.name == ".childBnds"));
    let root = &ar.top.children[0];
    assert_eq!(root.schema(), "AbcGeom_Xform_v3");
    let quad = root.children.iter().find(|c| c.name == "Quad").unwrap();
    let shape = &quad.children[0];
    assert_eq!(shape.schema(), "AbcGeom_PolyMesh_v1");
    let geom = shape.prop(".geom").unwrap();
    for name in [".selfBnds", "P", ".faceIndices", ".faceCounts", "N", "uv", ".arbGeomParams"] {
        assert!(geom.child(name).is_some(), "{name}");
    }
    let n = geom.child("N").unwrap();
    assert_eq!((n.ty, n.meta.get("geoScope"), n.meta.get("interpretation")), (PropType::Compound, "fvr", "normal"));
    let ni = ar.sample(n.child(".indices").unwrap(), 0).unwrap().i64s().unwrap();
    assert_eq!(ni, [2, 1, 0, 3, 1, 2], "indexed normals: one value per vertex");
    let uv = geom.child("uv").unwrap();
    assert_eq!(uv.ty, PropType::Compound);
    assert_eq!(uv.meta.get("sourceName"), "UVMap");
    let fi = ar.sample(geom.child(".faceIndices").unwrap(), 0).unwrap().i64s().unwrap();
    assert_eq!(fi, [2, 1, 0, 3, 1, 2], "clockwise corners");
    let sets: Vec<&str> = shape.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(sets, ["red", "glass"]);
    assert_eq!(shape.children[0].schema(), "AbcGeom_FaceSet_v1");
}

/// Two-bone chain, a skinned strip on an animated node, a morphed quad and
/// a clip that bends the chain, moves the node and drives the morphs.
fn animated_scene() -> IrScene {
    let root = Trs::IDENTITY;
    let tip = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
    let bones = vec![IrBone::new(0, -1, "Hip", root, 1.0), IrBone::new(1, 0, "Tip", tip, 1.0)];
    let ibm = vec![mat4_inverse(&root.to_mat4()).unwrap(), mat4_inverse(&tip.to_mat4()).unwrap()];
    let one = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
    let half = vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: 1, weight: 0.5 }];
    let strip = IrMesh {
        id: 0,
        name: "Strip".into(),
        positions: vec![[0.0, 0.0, 0.0], [0.2, 0.0, 0.0], [0.0, 1.0, 0.0], [0.2, 1.0, 0.0], [0.0, 2.0, 0.0], [0.2, 2.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 6],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 0.5], [1.0, 0.5], [0.0, 1.0], [1.0, 1.0]]],
        indices: vec![0, 1, 2, 2, 1, 3, 2, 3, 4, 4, 3, 5],
        skin: Some(IrSkinBinding { skeleton: 0, influences_per_vertex: vec![one(0), one(0), half.clone(), half, one(1), one(1)], inverse_bind_matrices: ibm }),
        ..Default::default()
    };
    let mut face = quad();
    face.id = 1;
    face.name = "Face".into();
    face.submeshes.clear();
    face.blend_shapes = vec![
        IrBlendShape {
            name: "Smile".into(),
            position_deltas: vec![[0.0, 0.0, 0.5], [0.0; 3], [0.0; 3], [0.0, 0.0, 0.25]],
            normal_deltas: None,
            default_weight: 0.25,
        },
        IrBlendShape { name: "Frown".into(), position_deltas: vec![[0.0; 3], [0.0, -0.5, 0.0], [0.0; 3], [0.0; 3]], normal_deltas: None, default_weight: 0.0 },
    ];
    let q = |a: f64| quat_from_axis_angle([0.0, 0.0, 1.0], a).map(|v| v as f32);
    let rot: Vec<f32> = [0.0, 0.6, 1.2].iter().flat_map(|&a| q(a)).collect();
    IrScene {
        meshes: vec![strip, face],
        skeletons: vec![IrSkeleton { id: 0, name: "Armature".into(), bones, root_count: 1 }],
        nodes: vec![
            node(0, "Armature", None, Trs::IDENTITY, None, Some(0)),
            node(1, "Strip", Some(0), Trs { t: [0.0, 0.0, 0.5], ..Trs::IDENTITY }, Some(0), None),
            node(2, "Face", None, Trs { t: [2.0, 0.0, 0.0], ..Trs::IDENTITY }, Some(1), None),
        ],
        animations: vec![IrAnimationClip {
            name: "Wave".into(),
            channels: vec![
                IrAnimChannel {
                    target: AnimTarget::Bone { skeleton: 0, bone_id: 1 },
                    path: AnimPath::Rotation,
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 0.5, 1.0],
                    values: rot,
                },
                IrAnimChannel {
                    target: AnimTarget::Node { node: 1 },
                    path: AnimPath::Translation,
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 1.0],
                    values: vec![0.0, 0.0, 0.5, 1.0, 0.0, 0.5],
                },
                IrAnimChannel {
                    target: AnimTarget::Morph { mesh: 1 },
                    path: AnimPath::Weights,
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 1.0],
                    values: vec![0.0, 1.0, 1.0, 0.5],
                },
            ],
        }],
        ..Default::default()
    }
}

/// What the rig engine shows for mesh `mi` at `t` (Studio preview order).
fn evaluated(s: &IrScene, mi: usize, t: f32) -> Vec<[f32; 3]> {
    let c = sample_clip(s, &s.animations[0], t);
    let mut pose = c.pose;
    apply_constraints(s, &mut pose);
    let mut d = Deformed::default();
    match deform_mesh(s, mi, &pose, c.morph_weights[mi].as_deref(), None, &mut d) {
        Some(_) => d.positions,
        None => d.morphed,
    }
}

#[test]
fn animated_samples_match_the_rig_engine_exactly() {
    let s = animated_scene();
    let t = Tmp::new("anim");
    let p = t.path("wave.abc");
    let x = export(&s, &p, r#"{"fps": 24}"#);
    let baked = message(&x.report, "ABC_ANIMATION_BAKED");
    assert!(baked.contains("25 sample(s) at 24 fps (the fps option)"), "{baked}");
    for code in ["ABC_SKELETON_BAKED", "ABC_MORPHS_BAKED"] {
        assert!(has(&x.report, code), "{code}:\n{}", x.report.to_text());
    }
    assert!(message(&x.report, "ABC_SKELETON_BAKED").contains("the skeleton is not written"));

    let (b, rep) = import(&p, r#"{"point_cache": "morphs"}"#);
    assert!(has(&rep, "ABC_POINT_CACHE_MORPHS"), "{}", rep.to_text());
    assert!(b.skeletons.is_empty());
    let times: Vec<f64> = (0..25).map(|i| f64::from(i) / 24.0).collect();
    for (src, name) in [(0usize, "Strip"), (1, "Face")] {
        let m = b.meshes.iter().find(|m| m.name == name).unwrap();
        assert_eq!(m.positions.len(), s.meshes[src].positions.len());
        assert_eq!(m.indices, s.meshes[src].indices);
        assert_eq!(m.blend_shapes.len(), 24, "{name}: one morph per sample after the first");
        for (i, &tm) in times.iter().enumerate() {
            let want = evaluated(&s, src, tm as f32);
            let got: Vec<[f32; 3]> = if i == 0 {
                m.positions.clone()
            } else {
                let d = &m.blend_shapes[i - 1];
                assert_eq!(d.name, format!("sample_{i:04}"));
                m.positions.iter().zip(&d.position_deltas).map(|(p, d)| [p[0] + d[0], p[1] + d[1], p[2] + d[2]]).collect()
            };
            for (a, c) in want.iter().zip(&got) {
                assert!(close3(*a, *c, 1e-6), "{name} sample {i}: {a:?} vs {c:?}");
            }
        }
    }
    // The base sample is exactly the evaluated rest of the clip.
    let strip = b.meshes.iter().find(|m| m.name == "Strip").unwrap();
    assert_eq!(strip.positions, evaluated(&s, 0, 0.0));
    // The carrying node's translation channel survives as xform samples.
    let strip_node = b.nodes.iter().position(|n| n.name == "Strip").unwrap();
    let clip = &b.animations[0];
    let ch = clip.channels.iter().find(|c| c.target == AnimTarget::Node { node: b.nodes[strip_node].id } && c.path == AnimPath::Translation).unwrap();
    assert_eq!(ch.times.len(), 25);
    for (k, &tm) in ch.times.iter().enumerate() {
        let want = s.animations[0].channels[1].sample(tm);
        assert!((ch.values[3 * k] - want[0]).abs() < 1e-6, "t={tm}");
    }
    assert!(
        !clip.channels.iter().any(|c| c.target == AnimTarget::Node { node: b.nodes.iter().find(|n| n.name == "Face").unwrap().id }),
        "static nodes stay static"
    );
}

#[test]
fn export_is_byte_identical_and_reports_each_issue_once() {
    let s = animated_scene();
    let (a, b) = (Tmp::new("det_a"), Tmp::new("det_b"));
    let xa = export(&s, &a.path("x.abc"), "{}");
    let xb = export(&s, &b.path("x.abc"), "{}");
    let (da, db) = (std::fs::read(a.path("x.abc")).unwrap(), std::fs::read(b.path("x.abc")).unwrap());
    assert_eq!(da, db);
    assert_eq!(xa.report.to_text(), xb.report.to_text());
    let codes: Vec<&str> = xa.report.entries.iter().filter(|e| e.code.starts_with("ABC_")).map(|e| e.code.as_str()).collect();
    let unique: std::collections::BTreeSet<&str> = codes.iter().copied().collect();
    assert_eq!(codes.len(), unique.len(), "{}", xa.report.to_text());
    // Default rate: the clip's keys sit on whole frames of 2 fps.
    assert!(message(&xa.report, "ABC_ANIMATION_BAKED").contains("3 sample(s) at 2 fps (the clip's key spacing)"), "{}", xa.report.to_text());
    // The in-process build gives the same bytes.
    let built = build(&s, &ExportOptions::default(), &mut |_| Ok(())).unwrap();
    assert_eq!(built.bytes.unwrap(), da);
}

#[test]
fn options_rest_pose_missing_clip_and_frame_rate() {
    let s = animated_scene();
    let t = Tmp::new("opts");
    let x = export(&s, &t.path("rest.abc"), r#"{"clip": -1}"#);
    assert!(has(&x.report, "ABC_REST_POSE") && has(&x.report, "ABC_CLIPS_NOT_EXPORTED"), "{}", x.report.to_text());
    let (b, _) = import(&t.path("rest.abc"), r#"{"point_cache": "morphs"}"#);
    assert!(b.animations.is_empty(), "one sample, nothing animated");
    let strip = b.meshes.iter().find(|m| m.name == "Strip").unwrap();
    let mut d = Deformed::default();
    let mut pose = bw_rig_engine::ScenePose::rest(&s);
    apply_constraints(&s, &mut pose);
    deform_mesh(&s, 0, &pose, None, None, &mut d).unwrap();
    assert_eq!(strip.positions, d.positions);
    let face = b.meshes.iter().find(|m| m.name == "Face").unwrap();
    assert_eq!(face.positions[0], [0.0, 0.0, 0.125], "default morph weight 0.25 baked in");

    match export_with(&s, &t.path("bad.abc"), r#"{"clip": 3}"#) {
        Err(HostError::ExportBlocked { report } | HostError::Plugin { report, .. }) => assert!(has(&report, "ABC_CLIP_MISSING"), "{}", report.to_text()),
        other => panic!("{other:?}"),
    }
    assert!(!t.path("bad.abc").exists());

    let clip = |times: Vec<f32>| IrAnimationClip {
        name: "c".into(),
        channels: vec![IrAnimChannel {
            target: AnimTarget::Node { node: 0 },
            path: AnimPath::Translation,
            interpolation: Interpolation::Linear,
            values: vec![0.0; times.len() * 3],
            times,
        }],
    };
    assert_eq!(clip_fps(&clip((0..=48).map(|i| i as f32 / 24.0).collect())), Some(24.0));
    assert_eq!(clip_fps(&clip(vec![0.0, 1.0 / 30.0, 0.5])), Some(30.0));
    assert_eq!(clip_fps(&clip(vec![0.0, 0.3, 0.5])), None);
    assert_eq!(clip_fps(&clip(vec![0.0])), None);
}

#[test]
fn names_rig_data_and_losses_are_reported() {
    let mut s = animated_scene();
    s.nodes[2].name = "a/b".into();
    s.nodes.push(node(3, "a_b", None, Trs::IDENTITY, None, None));
    s.meshes[1].tangents = vec![[1.0, 0.0, 0.0, 1.0]; 4];
    s.meshes.push(IrMesh { id: 2, name: "Loose".into(), positions: vec![[0.0; 3]; 3], indices: vec![0, 1, 2], ..Default::default() });
    s.rig.selection_sets.push(bw_ir::SelectionSet { name: "all".into(), bones: vec![] });
    let t = Tmp::new("names");
    let p = t.path("n.abc");
    let x = export(&s, &p, "{}");
    let renamed = message(&x.report, "ABC_NAMES_CHANGED");
    assert!(renamed.contains("'a/b' -> 'a_b'") && renamed.contains("'a_b' -> 'a_b_1'"), "{renamed}");
    assert!(message(&x.report, "ABC_RIG_DATA_DROPPED").contains("1 selection set(s)"));
    for code in ["ABC_TANGENTS_DROPPED", "ABC_MESH_UNPLACED"] {
        assert!(has(&x.report, code), "{code}:\n{}", x.report.to_text());
    }
    let (b, _) = import(&p, "{}");
    assert!(b.nodes.iter().any(|n| n.name == "Loose" && n.mesh.is_some()), "unplaced mesh at the root");
}
