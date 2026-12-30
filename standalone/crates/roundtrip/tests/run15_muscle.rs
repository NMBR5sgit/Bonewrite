//! Run 15: transplant the human-muscle-rig female skeleton (118 joints,
//! muscles + ease bones, 8 clips, CC-BY-4.0 attribution) onto the placed
//! run-14 female character, rebind, retarget the squat clip, export.
//! Numeric assertions only (the model cannot read images).

use bw_ir::{IrScene, IrSkinBinding};
use bw_plugin_host::{OpOptions, Registry};

const TARGET: &str = r"H:\Temp\bw_rar\full_rig_out\run14\female_full_rig_dance.glb";
const MUSCLE: &str = r"H:\Temp\bw_rar\human_muscle_rig\female\human-muscle-rig-female-head-muscles-1.2.0\human-muscle-rig.female.complete.glb";
const OUT: &str = r"H:\Temp\bw_rar\full_rig_out\run16\female_muscle_transplant.glb";

#[test]
fn muscle_transplant_run15() {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let mut scene: IrScene = r.import(std::path::Path::new(TARGET), OpOptions::default()).unwrap().scene;
    let src: IrScene = r.import(std::path::Path::new(MUSCLE), OpOptions::default()).unwrap().scene;
    assert!(!src.skeletons.is_empty(), "muscle rig has no skeleton");
    let src_sk = src.skeletons[0].clone();
    println!("SRC bones={} anims={}", src_sk.bones.len(), src.animations.len());
    for a in &src.animations {
        println!("SRC CLIP {} channels={} dur={:.2}", a.name, a.channels.len(), a.duration());
    }

    // Union mesh bounds (run-14 meshes sit at identity node worlds).
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for m in &scene.meshes {
        for p in &m.positions {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i] as f64);
                hi[i] = hi[i].max(p[i] as f64);
            }
        }
    }
    println!("TARGET bounds lo=({:.3},{:.3},{:.3}) hi=({:.3},{:.3},{:.3}) meshes={}", lo[0], lo[1], lo[2], hi[0], hi[1], hi[2], scene.meshes.len());

    let opts = bw_rig_engine::TransplantOptions { mesh_bounds: (lo, hi), ..Default::default() };
    let mut t = bw_rig_engine::fit_skeleton(&src_sk, &opts).unwrap();
    assert!(t.flipped, "muscle rig (+Z toes) onto -Z target must flip");
    assert!(t.muscle_bones >= 30, "expected >=30 muscle bones, got {}", t.muscle_bones);
    assert!(t.ease_bones >= 8, "expected >=8 ease bones, got {}", t.ease_bones);
    println!("FIT scale={:.4} flipped={} muscles={} ease={}", t.scale, t.flipped, t.muscle_bones, t.ease_bones);

    // Feet on the mesh's actual feet: ankle on the leg axis, toes at the tips.
    let all_pos: Vec<[f32; 3]> = scene.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
    let snapped = bw_rig_engine::snap_feet_to_mesh(&mut t.skeleton, &all_pos, (lo, hi));
    assert_eq!(snapped, 2, "both feet must snap onto the mesh");
    let w = t.skeleton.world_rest_matrices();
    let head_of = |name: &str| {
        let i = t.skeleton.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}"));
        (i, bw_math::mat4_transform_point(&w[i], [0.0; 3]))
    };
    // Ankle x/z must sit on the mesh's leg axis: the calf column just above
    // the ankle (0.06..0.22 of the mesh height), same side of the body.
    let mesh_h = hi[1] - lo[1];
    let cx_body = (lo[0] + hi[0]) * 0.5;
    for (side, sgn) in [("_r", -1.0f64), ("_l", 1.0)] {
        let (_, ah) = head_of(&format!("foot{side}"));
        let (mut cx, mut cz, mut n) = (0.0f64, 0.0f64, 0usize);
        for p in &all_pos {
            let (x, y, z) = (p[0] as f64, p[1] as f64, p[2] as f64);
            if y < ah[1] + 0.06 * mesh_h || y > ah[1] + 0.22 * mesh_h || (x - cx_body).signum() != sgn || (x - ah[0]).abs() > 0.3 {
                continue;
            }
            cx += x;
            cz += z;
            n += 1;
        }
        assert!(n > 10, "calf band for {side} has {n} vertices");
        println!("ANKLE foot{side} head=({:.3},{:.3},{:.3}) calf_axis=({:.3},{:.3}) n={n}", ah[0], ah[1], ah[2], cx / n as f64, cz / n as f64);
        assert!((ah[0] - cx / n as f64).abs() < 0.02, "ankle {side} x {:.3} off leg axis {:.3}", ah[0], cx / n as f64);
        assert!((ah[2] - cz / n as f64).abs() < 0.02, "ankle {side} z {:.3} off leg axis {:.3}", ah[2], cz / n as f64);
    }

    // Facing check on the fitted skeleton: toe bones sit at -Z of their foot
    // (toe bone tails extend +Y per glTF convention, so compare heads).
    let mut checked = 0;
    for side in ["_r", "_l"] {
        let (_, th) = head_of(&format!("foot{side}"));
        let (ti, tt) = head_of(&format!("toes{side}"));
        println!("TOE toes{side} head=({:.3},{:.3},{:.3}) foot_head=({:.3},{:.3},{:.3})", tt[0], tt[1], tt[2], th[0], th[1], th[2]);
        assert!(tt[2] < th[2], "toes{side} z {:.3} must be in front of foot{side} z {:.3} (-Z facing)", tt[2], th[2]);
        let _ = ti;
        checked += 1;
    }
    assert_eq!(checked, 2, "expected toes_r and toes_l");

    // Replace skeleton 0, keep its id so nodes/clips stay valid.
    let sk_id = scene.skeletons[0].id;
    let mut sk = t.skeleton.clone();
    sk.id = sk_id;
    scene.skeletons[0] = sk.clone();

    // Rebind every mesh to the new skeleton.
    use bw_skinning::auto::{AutoInput, AutoSettings, auto_weights};
    let mut total_unweighted = 0usize;
    for mi in 0..scene.meshes.len() {
        let plan = bw_skinning::plan_bind(&scene, mi as u32, sk_id).unwrap_or_else(|e| panic!("mesh {mi}: {e}"));
        let out = auto_weights(
            &AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: plan.existing.as_deref() },
            &AutoSettings::default(),
            &mut |_, _| true,
        )
        .unwrap_or_else(|e| panic!("mesh {mi} weights: {e}"));
        total_unweighted += out.weights.iter().filter(|v| v.is_empty()).count();
        // IBM = inverse of each joint's world in the exported node graph. The
        // writer emits joint node TRS from rest_local, so the joint's graph
        // world is the skeleton node's world times the rest chain; at rest the
        // palette (joint world · IBM) is the identity.
        let node_worlds = bw_rig_engine::node_world_matrices(&scene);
        let tnode = scene
            .nodes
            .iter()
            .position(|n| n.skeleton == Some(sk_id))
            .map_or(bw_math::IDENTITY, |i| node_worlds[i]);
        let ibms: Vec<[f64; 16]> = sk
            .world_rest_matrices()
            .iter()
            .map(|m| bw_math::mat4_inverse(&bw_math::mat4_mul(&tnode, m)).unwrap_or([0.0; 16]))
            .collect();
        scene.meshes[mi].skin = Some(IrSkinBinding { skeleton: sk_id, influences_per_vertex: out.weights, inverse_bind_matrices: ibms });
    }
    println!("REBIND meshes={} unweighted_vertices={}", scene.meshes.len(), total_unweighted);
    assert_eq!(total_unweighted, 0, "every vertex must get weights");

    // Carry every source clip verbatim: the fit preserves bone ids, names and
    // hierarchy, so the channels stay valid as-is (copy_clip scales
    // translations, fixes the root's keys for the Ry180 facing flip, and
    // rewrites the channel skeleton id to the kept target id).
    let mut carried = 0usize;
    for a in &src.animations {
        let clip = bw_rig_engine::copy_clip(&src_sk, a, t.scale, t.flipped, sk_id);
        assert!(!clip.channels.is_empty(), "carried clip {} has no channels", a.name);
        assert!(clip.duration() > 0.1, "clip {} too short: {}", a.name, clip.duration());
        assert_eq!(clip.channels.len(), a.channels.len(), "clip {} must carry every channel", a.name);
        println!("CLIP {} channels={} dur={:.2}", a.name, clip.channels.len(), clip.duration());
        scene.animations.push(clip);
        carried += 1;
    }
    assert!(carried >= 8, "expected the 8 muscle clips, carried {carried}");

    // Key-level proof: a non-root bone's rotation keys are copied verbatim,
    // and the root's translation keys are the flipped, scaled source keys.
    use bw_ir::{AnimPath, AnimTarget};
    let bone_id = |name: &str| src_sk.bones.iter().find(|b| b.name == name).expect("bone").id;
    fn chan(clip: &bw_ir::IrAnimationClip, id: u32, path: AnimPath) -> &[f32] {
        &clip
            .channels
            .iter()
            .find(|c| matches!(&c.target, AnimTarget::Bone { bone_id: b, .. } if *b == id) && c.path == path)
            .unwrap_or_else(|| panic!("no {path:?} channel for bone {id}"))
            .values
    }
    let src_push = src.animations.iter().find(|a| a.name == "push_up").expect("push_up");
    let out_push = scene.animations.iter().find(|a| a.name == "push_up").expect("push_up");
    // shin_l / foot_l rotations: verbatim (these were scrambled by the old
    // humanoid-retarget path).
    for nm in ["shin_l", "foot_l", "thigh_l"] {
        let id = bone_id(nm);
        assert_eq!(chan(src_push, id, AnimPath::Rotation), chan(out_push, id, AnimPath::Rotation), "{nm} rotation keys must be verbatim");
    }
    // root translation: (x,y,z) -> (-x, y, -z) * scale.
    let root_id = bone_id("root");
    let (rs, ro) = (chan(src_push, root_id, AnimPath::Translation), chan(out_push, root_id, AnimPath::Translation));
    assert_eq!(rs.len(), ro.len(), "root translation key count");
    for k in 0..rs.len() / 3 {
        let (s, o) = (&rs[k * 3..k * 3 + 3], &ro[k * 3..k * 3 + 3]);
        assert!((o[0] - (-s[0] * t.scale as f32)).abs() < 1e-4, "root t x key {k}: {} vs {}", o[0], -s[0] * t.scale as f32);
        assert!((o[1] - (s[1] * t.scale as f32)).abs() < 1e-4, "root t y key {k}");
        assert!((o[2] - (-s[2] * t.scale as f32)).abs() < 1e-4, "root t z key {k}");
    }
    println!("CLIP KEYS verbatim rotations + flipped/scaled root translation verified on push_up");

    // Carry the muscle rig's attribution into the exported asset.
    if let Some(v) = src.extensions.data.get("gltf:asset") {
        scene.extensions.data.insert("gltf:asset".into(), v.clone());
    }

    let out_path = std::path::Path::new(OUT);
    let rep = r.export(&scene, out_path, OpOptions::default()).unwrap();
    println!("EXPORT {}", rep.report.to_text());
    let raw = String::from_utf8_lossy(&std::fs::read(out_path).unwrap()).to_string();
    assert!(raw.contains("Robin Neubauer"), "attribution missing from export");
    assert!(raw.contains("BodyParts3D"), "BodyParts3D credit missing from export");

    // Re-import: tags, clip and attribution must all survive.
    let back: IrScene = r.import(out_path, OpOptions::default()).unwrap().scene;
    let muscles = back.skeletons[0].bones.iter().filter(|b| b.semantic_tags.iter().any(|t| t == "muscle")).count();
    let ease = back.skeletons[0].bones.iter().filter(|b| b.semantic_tags.iter().any(|t| t == "ease")).count();
    println!("BACK bones={} muscle_tags={} ease_tags={} anims={}", back.skeletons[0].bones.len(), muscles, ease, back.animations.len());
    assert_eq!(muscles, 36, "muscle tags must survive export/import");
    assert_eq!(ease, 16, "ease tags must survive export/import");
    for want in ["crunch", "side_bend", "chin_up", "push_up", "handstand_push_up", "jumping_jack", "pike_push_up", "squat"] {
        assert!(back.animations.iter().any(|a| a.name == want && !a.channels.is_empty()), "clip {want} missing after re-import");
    }
    let att = back.extensions.data.get("gltf:asset").expect("attribution bag missing");
    assert!(att.to_string().contains("Robin Neubauer"), "attribution bag missing after re-import");

    // Studio path proof: Bonewrite's reader reconstructs bind_world = inv(file
    // IBM) and rest_local = node TRS. With rest == bind in the transplant, the
    // re-imported skeleton must have rest_world == bind_world for every bone,
    // i.e. the rest-pose skin deform Bonewrite/Studio applies is the identity.
    // (Blender's importer instead strips the root's pure-Y flip as bone roll,
    // which is a pre-existing Bonewrite->Blender artifact: the un-transplanted
    // run-14 rig shows the same chest sag.)
    let bsk = &back.skeletons[0];
    let rw = bsk.world_rest_matrices();
    let bw = bsk.world_bind_matrices();
    let mut max_rest_bind = 0f64;
    for (r, b) in rw.iter().zip(bw.iter()) {
        for i in 0..16 {
            max_rest_bind = max_rest_bind.max((r[i] - b[i]).abs());
        }
    }
    println!("REST_VS_BIND max_abs_diff={max_rest_bind:.2e}");
    assert!(max_rest_bind < 1e-6, "re-imported rest_world must equal bind_world (identity Studio rest deform), max diff {max_rest_bind}");
    println!("DONE size={}", std::fs::metadata(out_path).unwrap().len());
}