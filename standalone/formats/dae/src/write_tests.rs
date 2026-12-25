//! COLLADA exporter tests through the real plugin host: IR → DAE → IR round
//! trips (meshes, materials, textures, skins, morphs, animations),
//! byte-identical determinism and report coverage.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{
    AnimPath, AnimTarget, Influence, Interpolation, IrAnimChannel, IrAnimationClip, IrBlendShape, IrBone, IrImage, IrMaterial, IrMesh, IrNode, IrScene,
    IrSkeleton, IrSkinBinding, IrTextureRef, Submesh,
};
use bw_math::{QUAT_IDENTITY, Trs, mat4_inverse, quat_from_axis_angle};
use bw_plugin_host::{ExportOutcome, OpOptions, Registry};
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
        let p = std::env::temp_dir().join(format!("bw_daex_{tag}_{}_{n}", std::process::id()));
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

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn export(s: &IrScene, path: &Path) -> ExportOutcome {
    reg().export(s, path, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn import(path: &Path) -> (IrScene, FidelityReport) {
    let o = reg().import(path, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"));
    (o.scene, o.report)
}

fn round(s: &IrScene, tag: &str) -> (ExportOutcome, IrScene, FidelityReport, String) {
    let t = Tmp::new(tag);
    let p = t.path("out.dae");
    let x = export(s, &p);
    let text = std::fs::read_to_string(&p).unwrap();
    let (back, rep) = import(&p);
    (x, back, rep, text)
}

fn node(id: u32, name: &str, parent: Option<u32>, local: Trs, mesh: Option<u32>, skeleton: Option<u32>) -> IrNode {
    IrNode { id, name: name.into(), parent, local, mesh, skeleton, tags: vec![], visible: true }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-5 * a.abs().max(b.abs()).max(1.0)
}

fn close_all(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| close(*x, *y))
}

/// Quad with normals, two UV sets, a colour set and two materials.
fn quad() -> IrMesh {
    IrMesh {
        id: 0,
        name: "Quad".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]], vec![[0.25, 0.5], [0.75, 0.5], [0.25, 0.0], [0.75, 0.0]]],
        colors: vec![vec![[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 1.0, 0.5]]],
        indices: vec![0, 1, 2, 2, 1, 3],
        submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }, Submesh { start: 3, count: 3, material: Some(1) }],
        ..Default::default()
    }
}

fn mat(name: &str, c: [f32; 4]) -> IrMaterial {
    IrMaterial { name: name.into(), base_color: c, metallic: 0.0, roughness: 1.0, ..IrMaterial::default() }
}

fn static_scene() -> IrScene {
    IrScene {
        meshes: vec![quad()],
        materials: vec![mat("red", [1.0, 0.0, 0.0, 1.0]), mat("glass", [0.2, 0.4, 0.6, 0.5])],
        nodes: vec![
            node(0, "Root", None, Trs { t: [1.0, 2.0, 3.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.5), s: [2.0, 2.0, 2.0] }, None, None),
            node(1, "Quad", Some(0), Trs { t: [0.5, 0.0, 0.0], ..Trs::IDENTITY }, Some(0), None),
        ],
        ..Default::default()
    }
}

#[test]
fn static_mesh_materials_and_hierarchy_round_trip() {
    let s = static_scene();
    let (x, b, _, text) = round(&s, "static");
    assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<COLLADA xmlns=\"http://www.collada.org/2005/11/COLLADASchema\" version=\"1.4.1\">"));
    assert!(text.contains("<unit name=\"meter\" meter=\"1\"/><up_axis>Y_UP</up_axis>"), "{text}");
    assert!(text.contains(&format!("<created>{FIXED_TIME}</created>")));
    assert_eq!(b.meshes.len(), 1);
    let m = &b.meshes[0];
    assert_eq!(m.positions, s.meshes[0].positions);
    assert_eq!(m.indices, s.meshes[0].indices);
    assert_eq!(m.normals, s.meshes[0].normals);
    assert_eq!(m.uvs, s.meshes[0].uvs, "two UV sets, v flipped twice");
    assert_eq!(m.colors, s.meshes[0].colors);
    assert_eq!(m.submeshes, s.meshes[0].submeshes);
    assert_eq!(b.materials.len(), 2);
    assert_eq!(b.materials[0].name, "red");
    assert_eq!(b.materials[1].base_color, [0.2, 0.4, 0.6, 0.5]);
    assert_eq!(b.materials[1].alpha_mode, bw_ir::AlphaMode::Blend);
    assert_eq!(b.nodes.len(), 2);
    assert_eq!(b.nodes[1].parent, Some(b.nodes[0].id));
    for (a, c) in s.nodes.iter().zip(&b.nodes) {
        assert_eq!(a.name, c.name);
        for k in 0..3 {
            assert!(close(a.local.t[k] as f32, c.local.t[k] as f32) && close(a.local.s[k] as f32, c.local.s[k] as f32));
        }
        assert!(close_all(&a.local.r.map(|v| v as f32), &c.local.r.map(|v| v as f32)));
    }
    assert!(has(&x.report, "DAE_ASSET_REGENERATED"));
    assert!(!has(&x.report, "DAE_VERTICES_REORDERED"));
    assert!(!has(&x.report, "DAE_SUBMESHES_REBUILT"));
}

#[test]
fn export_is_byte_identical_and_reports_each_issue_once() {
    let s = skinned_scene();
    let (a, b) = (Tmp::new("det_a"), Tmp::new("det_b"));
    let xa = export(&s, &a.path("rig.dae"));
    let xb = export(&s, &b.path("rig.dae"));
    let (da, db) = (std::fs::read(a.path("rig.dae")).unwrap(), std::fs::read(b.path("rig.dae")).unwrap());
    assert_eq!(da, db);
    assert_eq!(xa.report.to_text(), xb.report.to_text());
    // validate (the plan) and write report each issue once.
    let codes: Vec<&str> = xa.report.entries.iter().filter(|e| e.code.starts_with("DAE_")).map(|e| e.code.as_str()).collect();
    let unique: std::collections::BTreeSet<&str> = codes.iter().copied().collect();
    assert_eq!(codes.len(), unique.len(), "{}", xa.report.to_text());
    assert!(!codes.is_empty());
}

/// Two-bone chain held by an "Armature" node, a skinned strip and a clip
/// rotating the tip bone.
fn skinned_scene() -> IrScene {
    let root = Trs::IDENTITY;
    let tip = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
    let bones = vec![IrBone::new(0, -1, "Hip", root, 1.0), IrBone::new(1, 0, "Tip", tip, 1.0)];
    let ibm = vec![mat4_inverse(&root.to_mat4()).unwrap(), mat4_inverse(&tip.to_mat4()).unwrap()];
    let one = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
    let half = vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: 1, weight: 0.5 }];
    let mesh = IrMesh {
        id: 0,
        name: "Strip".into(),
        positions: vec![[0.0, 0.0, 0.0], [0.2, 0.0, 0.0], [0.0, 1.0, 0.0], [0.2, 1.0, 0.0], [0.0, 2.0, 0.0], [0.2, 2.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 6],
        indices: vec![0, 1, 2, 2, 1, 3, 2, 3, 4, 4, 3, 5],
        submeshes: vec![Submesh { start: 0, count: 12, material: Some(0) }],
        skin: Some(IrSkinBinding { skeleton: 0, influences_per_vertex: vec![one(0), one(0), half.clone(), half, one(1), one(1)], inverse_bind_matrices: ibm }),
        ..Default::default()
    };
    let q = |a: f64| quat_from_axis_angle([0.0, 0.0, 1.0], a).map(|v| v as f32);
    let rot: Vec<f32> = [0.0, 0.6, 1.2].iter().flat_map(|&a| q(a)).collect();
    IrScene {
        meshes: vec![mesh],
        materials: vec![mat("skin", [0.8, 0.6, 0.5, 1.0])],
        skeletons: vec![IrSkeleton { id: 0, name: "Armature".into(), bones, root_count: 1 }],
        nodes: vec![node(0, "Armature", None, Trs::IDENTITY, None, Some(0)), node(1, "Strip", None, Trs::IDENTITY, Some(0), Some(0))],
        animations: vec![IrAnimationClip {
            name: "Wave".into(),
            channels: vec![IrAnimChannel {
                target: AnimTarget::Bone { skeleton: 0, bone_id: 1 },
                path: AnimPath::Rotation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 0.5, 1.0],
                values: rot,
            }],
        }],
        ..Default::default()
    }
}

#[test]
fn skin_skeleton_and_bone_animation_round_trip() {
    let s = skinned_scene();
    let (x, b, rep, text) = round(&s, "skin");
    assert!(text.contains("type=\"JOINT\""), "{text}");
    assert!(text.contains("<skeleton>#Hip</skeleton>"), "{text}");
    assert!(text.contains("<bind_shape_matrix>1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1</bind_shape_matrix>"));
    assert_eq!(b.skeletons.len(), 1);
    let sk = &b.skeletons[0];
    assert_eq!(sk.name, "Armature", "named after the node holding the joints");
    assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["Hip", "Tip"]);
    assert_eq!(sk.bones[1].parent_index, 0);
    assert!((sk.bones[1].rest_local.t[1] - 1.0).abs() < 1e-9);
    let skin = b.meshes[0].skin.as_ref().unwrap();
    assert_eq!(skin.influences_per_vertex, s.meshes[0].skin.as_ref().unwrap().influences_per_vertex);
    for (a, c) in skin.inverse_bind_matrices.iter().zip(&s.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices) {
        assert!(bw_math::mat4_max_abs_diff(a, c) < 1e-9);
    }
    assert_eq!(b.animations.len(), 1);
    let clip = &b.animations[0];
    assert_eq!(clip.name, "Wave");
    assert_eq!(clip.channels.len(), 1, "rest translation/scale are not emitted: {:?}", clip.channels);
    let ch = &clip.channels[0];
    assert_eq!(ch.target, AnimTarget::Bone { skeleton: sk.id, bone_id: sk.bones[1].id });
    assert_eq!(ch.path, AnimPath::Rotation);
    assert_eq!(ch.interpolation, Interpolation::Linear);
    assert_eq!(ch.times, [0.0, 0.5, 1.0]);
    assert!(close_all(&ch.values, &s.animations[0].channels[0].values), "{:?}", ch.values);
    assert!(has(&x.report, "DAE_ANIMATION_AS_MATRIX"));
    assert!(has(&x.report, "DAE_NODE_SKELETON_LINKS_DROPPED"), "the Armature node's skeleton reference");
    assert!(has(&rep, "DAE_ANIMATIONS_READ"));
}

#[test]
fn morph_targets_and_weight_animation_round_trip() {
    let mut m = quad();
    m.name = "Face".into();
    m.uvs.truncate(1);
    m.colors.clear();
    m.submeshes = vec![Submesh { start: 0, count: 6, material: None }];
    m.blend_shapes = vec![
        IrBlendShape {
            name: "Smile".into(),
            position_deltas: vec![[0.0, 0.0, 0.5], [0.0; 3], [0.0; 3], [0.0, 0.0, 0.25]],
            normal_deltas: None,
            default_weight: 0.25,
        },
        IrBlendShape { name: "Frown".into(), position_deltas: vec![[0.0; 3], [0.0, -0.5, 0.0], [0.0; 3], [0.0; 3]], normal_deltas: None, default_weight: 0.0 },
    ];
    let s = IrScene {
        meshes: vec![m],
        nodes: vec![node(0, "Face", None, Trs::IDENTITY, Some(0), None)],
        animations: vec![IrAnimationClip {
            name: "Talk".into(),
            channels: vec![IrAnimChannel {
                target: AnimTarget::Morph { mesh: 0 },
                path: AnimPath::Weights,
                interpolation: Interpolation::Step,
                times: vec![0.0, 1.0],
                values: vec![0.0, 1.0, 1.0, 0.5],
            }],
        }],
        ..Default::default()
    };
    let (_, b, _, text) = round(&s, "morph");
    assert!(text.contains("method=\"NORMALIZED\""));
    assert!(text.contains("-weights-array(1)\""), "{text}");
    let bm = &b.meshes[0];
    assert_eq!(bm.blend_shapes.len(), 2);
    assert_eq!(bm.blend_shapes[0].name, "Smile");
    assert_eq!(bm.blend_shapes[0].default_weight, 0.25);
    for (a, c) in bm.blend_shapes.iter().zip(&s.meshes[0].blend_shapes) {
        assert!(close_all(&a.position_deltas.concat(), &c.position_deltas.concat()));
    }
    let ch = &b.animations[0].channels[0];
    assert_eq!(ch.target, AnimTarget::Morph { mesh: bm.id });
    assert_eq!((ch.path, ch.interpolation), (AnimPath::Weights, Interpolation::Step));
    assert_eq!(ch.values, [0.0, 1.0, 1.0, 0.5]);
}

#[test]
fn textures_are_written_as_sibling_files_and_read_back() {
    let png: Vec<u8> = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels".to_vec();
    let mut s = static_scene();
    s.images = vec![IrImage { name: "albedo.png".into(), mime_type: "image/png".into(), data: png.clone(), uri: None }];
    s.materials[0].base_color = [1.0; 4];
    s.materials[0].base_color_texture = Some(IrTextureRef { uv_set: 1, ..IrTextureRef::new(0) });
    let t = Tmp::new("tex");
    let p = t.path("scene.dae");
    let x = export(&s, &p);
    let file = "scene_0_albedo.png";
    assert_eq!(std::fs::read(t.path(file)).unwrap(), png);
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains(&format!("<init_from>{file}</init_from>")), "{text}");
    assert!(text.contains("<bind_vertex_input semantic=\"UVSET1\" input_semantic=\"TEXCOORD\" input_set=\"1\"/>"), "{text}");
    assert!(has(&x.report, "DAE_IMAGES_WRITTEN"));
    let (b, _) = import(&p);
    let tr = b.materials[0].base_color_texture.as_ref().expect("texture read back");
    assert_eq!(tr.uv_set, 1);
    assert_eq!(b.images[tr.image as usize].data, png);
}

#[test]
fn losses_are_reported() {
    let mut s = static_scene();
    s.nodes[0].name = "my node#1".into();
    s.materials[0].metallic = 0.5;
    s.meshes[0].tangents = vec![[1.0, 0.0, 0.0, 1.0]; 4];
    s.meshes[0].positions.push([9.0, 9.0, 9.0]);
    s.meshes[0].normals.push([0.0, 0.0, 1.0]);
    for uv in &mut s.meshes[0].uvs {
        uv.push([0.0, 0.0]);
    }
    s.meshes[0].colors[0].push([0.0; 4]);
    s.extensions.data.insert("vendor:thing".into(), serde_json::json!({"a": 1}));
    let (x, b, _, text) = round(&s, "loss");
    assert!(text.contains("name=\"my_node_1\""), "{text}");
    for (code, cat) in [
        ("DAE_NAMES_SANITIZED", Category::Converted),
        ("DAE_PBR_APPROXIMATED", Category::Approximated),
        ("DAE_TANGENTS_DROPPED", Category::Dropped),
        ("DAE_LOOSE_VERTICES_DROPPED", Category::Dropped),
        ("DAE_EXTENSIONS_DROPPED", Category::Dropped),
        ("DAE_ASSET_REGENERATED", Category::Converted),
    ] {
        assert_eq!(entry(&x.report, code).category, cat, "{code}");
    }
    assert_eq!(b.meshes[0].positions.len(), 4, "the loose vertex is not read back");
}

#[test]
fn unplaced_skin_and_non_finite_values_are_reported() {
    let mut s = skinned_scene();
    s.nodes.truncate(1);
    s.meshes[0].positions[0][0] = f32::NAN;
    let t = Tmp::new("nan");
    let x = export(&s, &t.path("a.dae"));
    assert_eq!(entry(&x.report, "DAE_NON_FINITE_VALUES").category, Category::Approximated);
    assert_eq!(entry(&x.report, "DAE_UNPLACED_CONTROLLERS").category, Category::Dropped);
    let (b, _) = import(&t.path("a.dae"));
    assert!(b.meshes[0].positions.iter().flatten().all(|v| v.is_finite()));
}

#[test]
fn ncname_rules() {
    assert_eq!(write::ncname("Hip", "x"), "Hip");
    assert_eq!(write::ncname("1st bone", "x"), "_1st_bone");
    assert_eq!(write::ncname("", "joint_0"), "joint_0");
    assert_eq!(write::ncname("a:b/c", "x"), "a_b_c");
    assert_eq!(write::ncname("-x", "x"), "_-x");
    assert_eq!(write::ncname("Größe", "x"), "Größe");
}

#[test]
fn node_animation_with_step_translation_round_trips() {
    let mut s = static_scene();
    s.animations = vec![IrAnimationClip {
        name: "Slide".into(),
        channels: vec![IrAnimChannel {
            target: AnimTarget::Node { node: 1 },
            path: AnimPath::Translation,
            interpolation: Interpolation::Step,
            times: vec![0.0, 1.0, 2.0],
            values: vec![0.5, 0.0, 0.0, 1.5, 0.0, 0.0, 2.5, 1.0, 0.0],
        }],
    }];
    let _ = QUAT_IDENTITY;
    let (_, b, _, _) = round(&s, "nodeanim");
    let clip = &b.animations[0];
    assert_eq!(clip.channels.len(), 1, "{:?}", clip.channels);
    let ch = &clip.channels[0];
    assert_eq!(ch.target, AnimTarget::Node { node: b.nodes[1].id });
    assert_eq!((ch.path, ch.interpolation), (AnimPath::Translation, Interpolation::Step));
    assert!(close_all(&ch.values, &s.animations[0].channels[0].values), "{:?}", ch.values);
}
