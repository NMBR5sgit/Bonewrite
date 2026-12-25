//! Host-level import tests: the samples in
//! `crates/conformance/tests/samples/x3d` and small generated scenes.

use bw_ir::{AlphaMode, AnimPath, AnimTarget, IrScene};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use std::io::Write;
use std::path::{Path, PathBuf};

fn samples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/conformance/tests/samples/x3d")
}

fn registry() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(crate::ENTRY).unwrap();
    r
}

fn import(path: &Path) -> ImportOutcome {
    registry().import(path, OpOptions::default()).unwrap()
}

fn sample(name: &str) -> ImportOutcome {
    import(&samples().join(name))
}

fn codes(o: &ImportOutcome) -> Vec<String> {
    o.report.entries.iter().map(|e| e.code.clone()).collect()
}

fn has(o: &ImportOutcome, code: &str) -> bool {
    o.report.entries.iter().any(|e| e.code == code)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_x3d_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn node<'a>(s: &'a IrScene, name: &str) -> &'a bw_ir::IrNode {
    s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no node {name}"))
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5)
}

fn x3d4(scene: &str) -> String {
    format!("<?xml version='1.0' encoding='UTF-8'?>\n<X3D profile='Full' version='4.0'><Scene>{scene}</Scene></X3D>\n")
}

#[test]
fn def_use_texture_inline_and_route() {
    let o = sample("textured_instances.x3d");
    let s = &o.scene;
    // DEF/USE: both Transforms place the one mesh.
    let left = node(s, "Left");
    let right = node(s, "Right");
    let users: Vec<_> = s.nodes.iter().filter(|n| n.mesh.is_some() && n.name == "Crate").collect();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].mesh, users[1].mesh);
    assert_eq!(users[0].parent, Some(left.id));
    assert_eq!(users[1].parent, Some(right.id));
    assert!((right.local.r[1] - (std::f64::consts::FRAC_PI_8).sin()).abs() < 1e-5, "{:?}", right.local.r);
    assert_eq!(right.local.s, [0.5; 3]);
    // The cube: 6 quads, unshared corners (per-face UVs), texture with a baked transform.
    let crate_mesh = &s.meshes[users[0].mesh.unwrap() as usize];
    assert_eq!((crate_mesh.positions.len(), crate_mesh.indices.len(), crate_mesh.uvs.len()), (24, 36, 1));
    // TextureTransform scale 2, centre 0.5, by the specification's
    // Tc' = −C × S × R × C × T × Tc: (Tc + 0.5) × 2 − 0.5, so 0 → 0.5 and 1 → 2.5.
    let us: Vec<f32> = crate_mesh.uvs[0].iter().map(|uv| uv[0]).collect();
    assert!(us.iter().all(|u| (*u - 0.5).abs() < 1e-6 || (*u - 2.5).abs() < 1e-6), "{us:?}");
    let mat = &s.materials[crate_mesh.submeshes[0].material.unwrap() as usize];
    assert_eq!(mat.base_color, [1.0; 4], "X3D 3.3: RGB texture replaces diffuse");
    let tex = mat.base_color_texture.as_ref().unwrap();
    assert_eq!(s.images[tex.image as usize].mime_type, "image/png");
    assert_eq!(s.images[tex.image as usize].data, std::fs::read(samples().join("checker.png")).unwrap());
    // The non-convex L polygon: 6 corners → 4 triangles, two-sided, transparent.
    let ell = &s.meshes[node(s, "Ell").mesh.unwrap() as usize];
    assert_eq!((ell.positions.len(), ell.indices.len()), (6, 12));
    let glass = &s.materials[ell.submeshes[0].material.unwrap() as usize];
    assert_eq!(glass.name, "GlassRed");
    assert!((glass.base_color[3] - 0.75).abs() < 1e-6);
    assert_eq!(glass.alpha_mode, AlphaMode::Blend);
    assert!(glass.double_sided);
    // Inline in centimetres: a wrapper node scales it into the parent's metres.
    let inline = node(s, "TetraFile");
    assert_eq!(inline.parent, Some(node(s, "Below").id));
    assert!(close(inline.local.s, [0.01; 3]));
    assert_eq!(node(s, "Tetra").parent, Some(inline.id));
    // ROUTE TimeSensor → OrientationInterpolator → Transform.rotation.
    assert_eq!(s.animations.len(), 1);
    let clip = &s.animations[0];
    assert_eq!(clip.name, "Clock");
    let ch = &clip.channels[0];
    assert_eq!(ch.target, AnimTarget::Node { node: node(s, "Spinner").id });
    assert_eq!(ch.path, AnimPath::Rotation);
    assert_eq!(ch.times, vec![0.0, 1.0, 2.0]);
    for c in ["X3D_INLINE_READ", "X3D_TEXTURE_TRANSFORM_BAKED", "X3D_TEXTURE_REPLACES_DIFFUSE", "X3D_ANIMATION_CONVERTED", "X3D_NODE_IGNORED"] {
        assert!(has(&o, c), "{c}: {:?}", codes(&o));
    }
    assert_eq!(s.source_metadata.format.as_deref(), Some("x3d"));
}

#[test]
fn hanim_skeleton_skin_and_rest_pose() {
    let o = sample("hanim_figure.x3d");
    let s = &o.scene;
    assert_eq!(s.skeletons.len(), 1);
    let sk = &s.skeletons[0];
    let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["humanoid_root", "l_hip", "l_knee", "r_hip", "r_knee", "vl5", "skullbase"]);
    let map = |n: &str| sk.bones.iter().find(|b| b.name == n).unwrap().standard_map.get("humanoid").cloned();
    assert_eq!(map("humanoid_root").as_deref(), Some("hips"));
    assert_eq!(map("l_hip").as_deref(), Some("leftUpperLeg"));
    assert_eq!(map("r_knee").as_deref(), Some("rightLowerLeg"));
    assert_eq!(map("skullbase").as_deref(), Some("head"));
    assert_eq!(sk.bones[1].side, bw_ir::BoneSide::Left);
    assert_eq!(sk.bones[3].side, bw_ir::BoneSide::Right);
    // Bind = default pose (joint centres); rest carries the knee's rotation.
    assert!(close(sk.bones[2].bind_local.t, [0.0, -0.4, 0.0]));
    assert!((sk.bones[2].rest_local.r[0] - (0.15f64).sin()).abs() < 1e-9);
    // The skin: 12 points, every one weighted, sums 1.
    let skin_node = node(s, "Figure_SkinShape");
    let skin_index = skin_node.mesh.unwrap() as usize;
    let mesh = &s.meshes[skin_index];
    let skin = mesh.skin.as_ref().unwrap();
    assert_eq!(skin.influences_per_vertex.len(), 12);
    assert!(skin.influences_per_vertex.iter().all(|i| (i.iter().map(|x| x.weight).sum::<f32>() - 1.0).abs() < 1e-6));
    // At the rest pose (the file's pose) the left shin follows the knee:
    // c + Rx(0.3)(v − c) with c = (0.1, 0.5, 0).
    let mut def = bw_rig_engine::Deformed::default();
    let mut pose = bw_rig_engine::ScenePose::rest(s);
    bw_rig_engine::deform_mesh(s, skin_index, &pose, None, None, &mut def).unwrap();
    let at = |p: [f32; 3]| mesh.positions.iter().position(|q| *q == p).unwrap();
    let f64s = |p: [f32; 3]| p.map(f64::from);
    let foot = f64s(def.positions[at([0.05, 0.1, 0.0])]);
    assert!(close(foot, [0.05, 0.5 - 0.4 * 0.3f64.cos(), -0.4 * 0.3f64.sin()]), "{foot:?}");
    assert!(close(f64s(def.positions[at([-0.05, 0.1, 0.0])]), f64s([-0.05, 0.1, 0.0])));
    // At the bind pose the skin is where the file put it.
    pose.skeletons[0] = bw_rig_engine::Pose::bind(sk);
    bw_rig_engine::deform_mesh(s, skin_index, &pose, None, None, &mut def).unwrap();
    for (a, b) in def.positions.iter().zip(&mesh.positions) {
        assert!(close(f64s(*a), f64s(*b)), "{a:?} vs {b:?}");
    }
    // Segment geometry: rigid to its joint, under the humanoid node.
    assert_eq!(s.rig.rigid.len(), 2);
    assert_eq!(s.rig.rigid[0].bone_id, 0);
    assert_eq!(s.rig.rigid[1].bone_id, 6);
    let figure = node(s, "Figure");
    assert_eq!(figure.skeleton, Some(sk.id));
    assert!(s.nodes.iter().filter(|n| n.mesh.is_some()).all(|n| n.parent == Some(figure.id)));
    // Limits and the site are kept in the bone extension.
    let rigj = serde_json::to_value(&sk.bones[1]).unwrap();
    assert_eq!(rigj["extensions"]["x3d:hanim"]["llimit"], serde_json::json!([-1.5, 0.0, 0.0]), "{rigj}");
    let skull = serde_json::to_value(&sk.bones[6]).unwrap();
    assert_eq!(skull["extensions"]["x3d:hanim"]["sites"][0]["name"], "skull_tip_pt");
    // Joint animation: rotation on the knee, translation on the root (plus its centre).
    let clip = &s.animations[0];
    assert_eq!(clip.name, "WalkClock");
    let tr = clip.channels.iter().find(|c| c.path == AnimPath::Translation).unwrap();
    assert_eq!(tr.target, AnimTarget::Bone { skeleton: sk.id, bone_id: 0 });
    assert!((tr.values[4] - 0.95).abs() < 1e-6, "{:?}", tr.values);
    for c in ["X3D_HANIM_SKELETON", "X3D_HANIM_SEGMENT_RIGID", "X3D_HANIM_LIMITS_KEPT"] {
        assert!(has(&o, c), "{c}: {:?}", codes(&o));
    }
    assert!(!has(&o, "X3D_HANIM_UNWEIGHTED") && !has(&o, "X3D_HANIM_WEIGHTS_RENORMALIZED"));
}

#[test]
fn vrml97_primitives_switch_proto_and_routes() {
    let o = sample("primitives.wrl");
    let s = &o.scene;
    assert_eq!(s.source_metadata.format.as_deref(), Some("vrml"));
    // USE RedBox: one mesh, two nodes.
    let boxes: Vec<_> = s.nodes.iter().filter(|n| n.name == "RedBox").collect();
    assert_eq!(boxes.len(), 2);
    assert_eq!(boxes[0].mesh, boxes[1].mesh);
    let mesh = |n: &bw_ir::IrNode| &s.meshes[n.mesh.unwrap() as usize];
    let b = mesh(boxes[0]);
    assert_eq!(b.positions.len(), 24);
    let ext = |m: &bw_ir::IrMesh, k: usize| m.positions.iter().map(|p| p[k]).fold(f32::MIN, f32::max);
    assert_eq!([ext(b, 0), ext(b, 1), ext(b, 2)], [0.5, 1.0, 1.5]);
    // Sphere (33 × 17 grid), open Cylinder, Cone, ElevationGrid with per-face colour.
    let counts: Vec<(usize, usize)> = s.meshes.iter().map(|m| (m.positions.len(), m.indices.len() / 3)).collect();
    assert_eq!(counts, [(24, 12), (561, 960), (100, 96), (130, 64), (24, 12), (561, 960), (4, 2)]);
    let grid = &s.meshes[4];
    assert_eq!(grid.colors.len(), 1);
    // Switch: only choice 1 (the raised small sphere).
    let sw = node(s, "Switch");
    let kids: Vec<_> = s.nodes.iter().filter(|n| n.parent == Some(sw.id)).collect();
    assert_eq!(kids.len(), 1);
    assert_eq!(kids[0].local.t, [0.0, 3.0, 0.0]);
    let mover = node(s, "Mover");
    let ch = &s.animations[0].channels[0];
    assert_eq!(ch.target, AnimTarget::Node { node: mover.id });
    assert_eq!(ch.times, vec![0.0, 2.0, 4.0]);
    assert_eq!(&ch.values[3..6], &[2.0, -3.0, 0.0]);
    for c in
        ["X3D_PROTO_UNSUPPORTED", "X3D_ROUTE_IGNORED", "X3D_SWITCH_CHOICE", "X3D_PRIMITIVE_TESSELLATED", "X3D_MATERIAL_DEFAULT", "X3D_COLOR_REPLACES_DIFFUSE"]
    {
        assert!(has(&o, c), "{c}: {:?}", codes(&o));
    }
}

#[test]
fn classic_encoding_unit_statement() {
    let o = sample("tetra.x3dv");
    let s = &o.scene;
    assert_eq!(s.source_metadata.source_unit_scale_meters, Some(0.01));
    let root = node(s, "X3D");
    assert_eq!(root.parent, None);
    assert!(close(root.local.s, [0.01; 3]));
    assert_eq!(node(s, "Tetra").parent, Some(root.id));
    // normalPerVertex FALSE: faceted, 4 × 3 corners; the fan: 5 points, 4 triangles.
    assert_eq!((s.meshes[0].positions.len(), s.meshes[0].indices.len()), (12, 12));
    assert_eq!((s.meshes[1].positions.len(), s.meshes[1].indices.len()), (5, 12));
    assert!(has(&o, "X3D_UNIT_CONVERTED"));
}

fn comparable(mut s: IrScene) -> IrScene {
    s.source_metadata.source_path = None;
    s
}

#[test]
fn gzip_forms_match_the_plain_file() {
    let tmp = Tmp::new("gzip");
    for (src, gz) in [("hanim_figure.x3d", "hanim_figure.x3dz"), ("primitives.wrl", "primitives.wrz"), ("tetra.x3dv", "tetra.x3dvz")] {
        let plain = std::fs::read(samples().join(src)).unwrap();
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&plain).unwrap();
        let p = tmp.file(gz, &enc.finish().unwrap());
        let a = import(&p);
        let b = sample(src);
        assert_eq!(comparable(a.scene), comparable(b.scene), "{gz}");
        assert_eq!(a.report, b.report, "{gz}");
    }
    let bad = tmp.file("broken.x3dz", &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3]);
    let e = registry().import(&bad, OpOptions::default()).unwrap_err();
    assert!(matches!(&e, HostError::Plugin { report, .. } if report.entries.iter().any(|x| x.code == "X3D_GZIP_INVALID")), "{e:?}");
}

#[test]
fn json_encoding() {
    let tmp = Tmp::new("json");
    let p = tmp.file(
        "scene.x3dj",
        br#"{"X3D":{"encoding":"UTF-8","@profile":"Interchange","@version":"4.0","Scene":{"-children":[
            {"Transform":{"@DEF":"T","@translation":[1,2,3],"-children":[{"Shape":{
              "-appearance":{"Appearance":{"-material":{"PhysicalMaterial":{"@baseColor":[0.5,0.25,1],"@metallic":0.75,"@roughness":0.5}}}},
              "-geometry":{"IndexedTriangleSet":{"@index":[0,1,2],"-coord":{"Coordinate":{"@point":[0,0,0,1,0,0,0,1,0]}}}}}}]}},
            {"Transform":{"@translation":[0,0,-1],"-children":[{"Transform":{"@USE":"T"}}]}}]}}}"#,
    );
    let o = import(&p);
    let s = &o.scene;
    assert_eq!(s.meshes.len(), 1);
    assert_eq!(s.meshes[0].indices.len(), 3);
    let m = &s.materials[0];
    assert_eq!(m.base_color, [0.5, 0.25, 1.0, 1.0]);
    assert_eq!((m.metallic, m.roughness), (0.75, 0.5));
    let ts: Vec<_> = s.nodes.iter().filter(|n| n.name == "T").collect();
    assert_eq!(ts.len(), 2);
    assert_eq!(ts[0].local.t, [1.0, 2.0, 3.0]);
    assert!(ts[1].parent.is_some());
}

#[test]
fn unsupported_encodings_fail_with_a_reason() {
    let tmp = Tmp::new("unsup");
    let cases: [(&str, &[u8], &str); 3] = [
        ("a.x3db", &[0xE0, 0x00, 0x00, 0x01, 0x00, 0x00], "X3D_BINARY_UNSUPPORTED"),
        ("b.wrl", b"#VRML V1.0 ascii\nSeparator { Cube { } }\n", "X3D_VRML1_UNSUPPORTED"),
        ("c.x3d", b"<?xml version='1.0'?><X3D version='3.3'><Scene><Transform></Scene></X3D>", "X3D_PARSE_ERROR"),
    ];
    for (name, bytes, code) in cases {
        let p = tmp.file(name, bytes);
        let e = registry().import(&p, OpOptions::default()).unwrap_err();
        assert!(matches!(&e, HostError::Plugin { report, .. } if report.entries.iter().any(|x| x.code == code)), "{name}: {e:?}");
    }
}

#[test]
fn options_are_an_empty_object() {
    let opts = OpOptions { options_json: Some(r#"{"scale":2}"#.into()), ..OpOptions::default() };
    assert!(registry().import(&samples().join("tetra.x3dv"), opts).is_err());
    assert_eq!(crate::read::check_options("{}"), Ok(()));
    assert!(crate::read::check_options(r#"{"x":1}"#).is_err());
}

#[test]
fn inline_cycle_missing_texture_and_unresolved_use() {
    let tmp = Tmp::new("cycle");
    let a = x3d4(
        "<Inline url='\"self.x3d\"'/><Shape USE='Nope'/>\
         <Shape><Appearance><ImageTexture url='\"gone.png\" \"../outside.png\"'/></Appearance><Box/></Shape>",
    );
    let p = tmp.file("self.x3d", a.as_bytes());
    let o = import(&p);
    for c in ["X3D_INLINE_CYCLE", "X3D_TEXTURE_UNRESOLVED", "X3D_USE_UNRESOLVED"] {
        assert!(has(&o, c), "{c}: {:?}", codes(&o));
    }
    assert_eq!(o.scene.meshes.len(), 1);
    assert!(o.scene.images.is_empty());
}

#[test]
fn angle_unit_converts_rotations() {
    let tmp = Tmp::new("angle");
    let src = "<?xml version='1.0' encoding='UTF-8'?>\n<X3D profile='Full' version='4.0'><head>\
               <unit category='angle' name='degree' conversionFactor='0.017453292519943295'/>\
               <unit category='length' name='millimetre' conversionFactor='0.001'/></head>\
               <Scene><Transform DEF='R' rotation='0 1 0 90'><Shape><Box/></Shape></Transform></Scene></X3D>\n";
    let o = import(&tmp.file("deg.x3d", src.as_bytes()));
    let r = node(&o.scene, "R").local.r;
    let h = std::f64::consts::FRAC_1_SQRT_2;
    assert!((r[1] - h).abs() < 1e-9 && (r[3] - h).abs() < 1e-9, "{r:?}");
    assert_eq!(o.scene.source_metadata.source_unit_scale_meters, Some(0.001));
    assert!(has(&o, "X3D_UNIT_ANGLE") && has(&o, "X3D_UNIT_CONVERTED"));
}

#[test]
fn x3d4_texture_multiplies_and_physical_material() {
    let tmp = Tmp::new("x3d4tex");
    std::fs::copy(samples().join("checker.png"), tmp.0.join("checker.png")).unwrap();
    let src = x3d4(
        "<Shape><Appearance><Material diffuseColor='0.5 0.5 0.5' shininess='0.25'/><ImageTexture url='\"checker.png\"'/></Appearance>\
         <IndexedFaceSet coordIndex='0 1 2 3'><Coordinate point='0 0 0 1 0 0 1 1 0 0 1 0'/></IndexedFaceSet></Shape>",
    );
    let o = import(&tmp.file("t.x3d", src.as_bytes()));
    let m = &o.scene.materials[0];
    assert_eq!(m.base_color, [0.5, 0.5, 0.5, 1.0], "X3D 4: the texture modulates the diffuse colour");
    assert!((m.roughness - 0.75).abs() < 1e-6);
    // No TextureCoordinate: the default bounding-box projection.
    let uv = &o.scene.meshes[0].uvs[0];
    assert_eq!(uv.len(), 4);
    assert!(has(&o, "X3D_TEXCOORD_GENERATED"), "{:?}", codes(&o));
}

/// Blender 5.3's X3D importer (the Web3D X3D/VRML2 extension 2.5.2) read
/// the samples into `blender_reference.json` (`blender_x3d_dump.py`). For
/// meshes with exact geometry (no tessellated primitive) Bonewrite has the
/// same distinct points, triangles, instance count and world positions
/// (Blender is Z-up: (x, −z, y)). Blender's add-on fails on
/// `primitives.wrl`'s per-face ElevationGrid colours (RGB written to an
/// RGBA array), so it read a copy without that `color` field.
/// `tetra.x3dv`: Blender ignores the UNIT statement, so its positions are
/// compared in the file's centimetres.
#[test]
fn matches_blender_reference() {
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(samples().join("blender_reference.json")).unwrap()).unwrap();
    assert_eq!(r["addon"]["version"], serde_json::json!([2, 5, 2]));
    assert!(r["files"]["primitives.wrl"]["error"].as_str().unwrap().contains("internal error setting the array"));
    // (sample, Blender file, Blender mesh, Bonewrite mesh index, position scale)
    let cases = [
        ("textured_instances.x3d", "textured_instances.x3d", "Crate_IndexedFaceSet", 0, 1.0),
        ("textured_instances.x3d", "textured_instances.x3d", "Ell_IndexedFaceSet", 1, 1.0),
        ("hanim_figure.x3d", "hanim_figure.x3d", "Figure_SkinShape_IndexedFaceSet", 0, 1.0),
        ("tetra.x3dv", "tetra.x3dv", "Shape_IndexedTriangleSet", 0, 100.0),
        ("tetra.x3dv", "tetra.x3dv", "Shape_IndexedTriangleFanSet", 1, 100.0),
        ("primitives.wrl", "primitives_nogridcolor.wrl", "RedBox_Box", 0, 1.0),
        ("primitives.wrl", "primitives_nogridcolor.wrl", "Shape_ElevationGrid", 4, 1.0),
        ("primitives.wrl", "primitives_nogridcolor.wrl", "Shape_IndexedFaceSet", 6, 1.0),
    ];
    for (sample_name, bfile, bmesh, mi, unit) in cases {
        let s = sample(sample_name).scene;
        let objs: Vec<&serde_json::Value> = r["files"][bfile]["objects"].as_array().unwrap().iter().filter(|o| o["mesh"] == bmesh).collect();
        assert!(!objs.is_empty(), "{bfile}: no {bmesh}");
        let m = &s.meshes[mi];
        let distinct: std::collections::BTreeSet<[u32; 3]> = m.positions.iter().map(|p| p.map(f32::to_bits)).collect();
        assert_eq!(distinct.len() as u64, objs[0]["verts"].as_u64().unwrap(), "{sample_name} {bmesh}: points");
        assert_eq!((m.indices.len() / 3) as u64, objs[0]["tris"].as_u64().unwrap(), "{sample_name} {bmesh}: triangles");
        let worlds = bw_rig_engine::node_world_matrices(&s);
        let mut ours: Vec<[i64; 3]> = s
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.mesh == Some(mi as u32))
            .map(|(i, _)| {
                let w = &worlds[i];
                [w[12], -w[14], w[13]].map(|x| (x * unit * 1e4).round() as i64)
            })
            .collect();
        let mut theirs: Vec<[i64; 3]> = objs.iter().map(|o| [0, 1, 2].map(|k| (o["t"][k].as_f64().unwrap() * 1e4).round() as i64)).collect();
        ours.sort();
        theirs.sort();
        assert_eq!(ours, theirs, "{sample_name} {bmesh}: instances and world positions");
    }
}

/// Prefixes and corrupted copies of every sample (and of a gzip form) are
/// errors or partial scenes, never panics; the host would turn a panic
/// into an ABI error, so the decoder is called directly too.
#[test]
fn truncated_and_corrupted_inputs_never_panic() {
    let tmp = Tmp::new("fuzz");
    std::fs::copy(samples().join("checker.png"), tmp.0.join("checker.png")).unwrap();
    std::fs::copy(samples().join("tetra.x3dv"), tmp.0.join("tetra.x3dv")).unwrap();
    let reg = registry();
    // `guard` turns a panic into RIG_ERR_INTERNAL: that must never come back.
    let run = |p: &Path| {
        if let Err(HostError::Plugin { code, report, .. }) = reg.import(p, OpOptions::default()) {
            assert_ne!(code, bw_plugin_abi::RIG_ERR_INTERNAL, "{}: {:?}", p.display(), report.entries.iter().map(|e| &e.code).collect::<Vec<_>>());
        }
    };
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for f in ["textured_instances.x3d", "hanim_figure.x3d", "primitives.wrl", "tetra.x3dv"] {
        let plain = std::fs::read(samples().join(f)).unwrap();
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&plain).unwrap();
        for bytes in [plain.clone(), enc.finish().unwrap()] {
            let ext = if bytes == plain { f.rsplit('.').next().unwrap().to_string() } else { "x3dz".to_string() };
            for (k, n) in (0..bytes.len()).step_by(41).enumerate() {
                let _ = crate::read::decode(&bytes[..n]);
                if k % 4 == 0 {
                    run(&tmp.file(&format!("cut.{ext}"), &bytes[..n]));
                }
            }
            for _ in 0..60 {
                let mut b = bytes.clone();
                for _ in 0..1 + next() % 8 {
                    let i = (next() % b.len() as u64) as usize;
                    b[i] = next() as u8;
                }
                run(&tmp.file(&format!("bad.{ext}"), &b));
            }
        }
    }
}

#[test]
fn imports_are_deterministic_and_sniffed() {
    for f in ["textured_instances.x3d", "hanim_figure.x3d", "primitives.wrl", "tetra.x3dv"] {
        let a = sample(f);
        let b = sample(f);
        assert_eq!(a.scene, b.scene, "{f}");
        assert_eq!(a.report, b.report, "{f}");
        let head = std::fs::read(samples().join(f)).unwrap();
        assert_eq!(crate::sniff(&head[..head.len().min(512)]), 100, "{f}");
    }
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&std::fs::read(samples().join("primitives.wrl")).unwrap()).unwrap();
    let gz = enc.finish().unwrap();
    // The manifest's sniff_bytes (512) of a gzip file inflate far enough.
    assert_eq!(crate::sniff(&gz[..512.min(gz.len())]), 100);
    assert_eq!(crate::sniff(b"solid cube\nfacet normal"), 0);
}
