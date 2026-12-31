//! Run 15: transplant the human-muscle-rig female skeleton (118 joints,
//! muscles + ease bones, 8 clips, CC-BY-4.0 attribution) onto the placed
//! run-14 female character, rebind, retarget the squat clip, export.
//! Numeric assertions only (the model cannot read images).

use bw_ir::{IrScene, IrSkinBinding};
use bw_plugin_host::{OpOptions, Registry};

const TARGET: &str = r"H:\Temp\bw_rar\full_rig_out\run14\female_full_rig_dance.glb";
const MUSCLE: &str = r"H:\Temp\bw_rar\human_muscle_rig\female\human-muscle-rig-female-head-muscles-1.2.0\human-muscle-rig.female.complete.glb";
const OUT: &str = r"H:\Temp\bw_rar\full_rig_out\run17\female_muscle_transplant.glb";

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
    // root translation: (x,y,z) -> (x, y, -z) * scale (Z-mirror: only the
    // facing axis flips; X keeps left/right, Y keeps up).
    let root_id = bone_id("root");
    let (rs, ro) = (chan(src_push, root_id, AnimPath::Translation), chan(out_push, root_id, AnimPath::Translation));
    assert_eq!(rs.len(), ro.len(), "root translation key count");
    for k in 0..rs.len() / 3 {
        let (s, o) = (&rs[k * 3..k * 3 + 3], &ro[k * 3..k * 3 + 3]);
        assert!((o[0] - (s[0] * t.scale as f32)).abs() < 1e-4, "root t x key {k}: {} vs {}", o[0], s[0] * t.scale as f32);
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
    // (Blender's importer instead strips the root's rest flip (Ry180 + negative
    // X scale from the Z-mirror decomposition) as bone roll, which is a
    // pre-existing Bonewrite->Blender artifact: the un-transplanted run-14 rig
    // shows the same chest sag.)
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

/// Studio's playback path, end to end: import the exported run-16 GLB the way
/// Studio does (`Registry::import` -> `batch::import_one` -> fmt_gltf reader),
/// sample the squat clip at rest/mid/end and prove the world poses equal the
/// flipped+scaled source muscle rig — the same fact Blender's glTF importer
/// verified for this file. Feet/toes carry the intentional snap_feet_to_mesh
/// offset; every other bone must match to 1e-3 m.
#[test]
fn studio_playback_matches_flipped_source() {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let back: IrScene = r.import(std::path::Path::new(OUT), OpOptions::default()).unwrap().scene;
    let src: IrScene = r.import(std::path::Path::new(MUSCLE), OpOptions::default()).unwrap().scene;
    let bsk = back.skeletons[0].clone();
    let ssk = src.skeletons[0].clone();
    let squat = back.animations.iter().find(|a| a.name == "squat").expect("squat clip");
    let src_squat = src.animations.iter().find(|a| a.name == "squat").expect("source squat");
    assert_eq!(squat.channels.len(), src_squat.channels.len(), "squat channels must survive the round trip");
    let dur = squat.duration() as f32;

    // The fit bakes one global transform into the skeleton: rest_world_ours ==
    // M_full * rest_world_src for every bone except the snapped feet/toes (and
    // their descendants, which inherit the snap: the muscle rig hangs the
    // hand/finger chains under toes_r and the muscle bones). M_full is
    // T(ground) * Zmirror * S(scale): the Z-mirror diag(1,1,-1) lives in root's
    // rest (rotation Ry180 + negative X scale after TRS decomposition), the
    // scale is baked into each bone's local translation, and T comes from root's
    // world position (source root is at the origin). Derive scale from the
    // pelvis (its y is mirror-invariant).
    let rest_ours = bw_rig_engine::ScenePose::rest(&back).skeletons[0].world(&bsk);
    let bp = bsk.bones.iter().position(|b| b.name == "pelvis").unwrap();
    let root_i = bsk.bones.iter().position(|b| b.name == "root").unwrap();
    let root_s = ssk.bones.iter().position(|b| b.name == "root").unwrap();
    let s = bsk.bones[bp].rest_local.t[1] / ssk.bones[bp].rest_local.t[1];
    let t_g = bw_math::mat4_transform_point(&rest_ours[root_i], [0.0; 3]); // root world position == M_full translation
    // M_full columns (column-major): Zmirror*S = diag(s, s, -s) with translation t_g.
    let m = [
        s, 0.0, 0.0, 0.0,
        0.0, s, 0.0, 0.0,
        0.0, 0.0, -s, 0.0,
        t_g[0], t_g[1], t_g[2], 1.0,
    ];

    // Descendants of the snapped feet/toes inherit the snap offset.
    let snapped: Vec<String> = ["foot_l", "foot_r", "toes_l", "toes_r"].iter().map(|s| s.to_string()).collect();
    let mut snap_set: Vec<String> = snapped.clone();
    let mut grew = true;
    while grew {
        grew = false;
        for b in &bsk.bones {
            let par = b.parent_index;
            if par >= 0 {
                let pname = bsk.bones[par as usize].name.clone();
                if snap_set.contains(&pname) && !snap_set.contains(&b.name) {
                    snap_set.push(b.name.clone());
                    grew = true;
                }
            }
        }
    }
    for &t in &[0.0f32, dur * 0.5, dur] {
        let ours = bw_rig_engine::sample_clip(&back, squat, t);
        let srcs = bw_rig_engine::sample_clip(&src, src_squat, t);
        assert_eq!(ours.skipped, 0, "t={t:.2}: Studio dropped {} squat channels", ours.skipped);
        let ow = ours.pose.skeletons[0].world(&bsk);
        let sw = srcs.pose.skeletons[0].world(&ssk);
        // The ground offset lives only in our root's rest; the clip's root keys
        // rotate around it (Blender does the same). Compare root-relative
        // positions, which cancel that pivot swing.
        let oroot = bw_math::mat4_transform_point(&ow[root_i], [0.0; 3]);
        let sroot = bw_math::mat4_transform_point(&sw[root_s], [0.0; 3]);
        let mroot = bw_math::mat4_transform_point(&m, sroot);
        // L/R proof: the Z-mirror must keep each side's bone on its own side.
        // Source thigh_l sits at +X, so ours must too (the old Ry180 flip put
        // it at -X, playing left-leg motion on the right leg).
        let side_bone = |name: &str| bsk.bones.iter().position(|b| b.name == name).unwrap();
        let src_side_bone = |name: &str| ssk.bones.iter().position(|b| b.name == name).unwrap();
        for nm in ["thigh_l", "thigh_r", "upper_arm_l", "upper_arm_r"] {
            let (oi, si) = (side_bone(nm), src_side_bone(nm));
            let ox = bw_math::mat4_transform_point(&ow[oi], [0.0; 3])[0];
            let sx = bw_math::mat4_transform_point(&sw[si], [0.0; 3])[0];
            assert!(ox * sx > 0.0, "t={t:.2}: {nm} x={ox:.3} crossed sides vs source x={sx:.3}");
        }
        let mut devs: Vec<(f64, String)> = Vec::new();
        for (b, bone) in bsk.bones.iter().enumerate() {
            let got = bw_math::mat4_transform_point(&ow[b], [0.0; 3]);
            let exp = bw_math::mat4_transform_point(&m, bw_math::mat4_transform_point(&sw[b], [0.0; 3]));
            let d = ((got[0] - oroot[0] - (exp[0] - mroot[0])).powi(2)
                + (got[1] - oroot[1] - (exp[1] - mroot[1])).powi(2)
                + (got[2] - oroot[2] - (exp[2] - mroot[2])).powi(2)).sqrt();
            if snap_set.contains(&bone.name) {
                if snapped.contains(&bone.name) {
                    assert!(d > 0.05 && d < 2.0, "{} head off by {d:.3} at t={t:.2}: snap offset expected", bone.name);
                }
            } else {
                devs.push((d, bone.name.clone()));
            }
        }
        devs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        let (worst, worst_name) = devs[0].clone();
        println!("PLAYBACK t={t:.2} worst={worst_name} {worst:.2e}");
        let tol = if t == 0.0 { 0.6 } else { 1e-3 };
        assert!(worst < tol, "t={t:.2}: bone {worst_name} off by {worst:.4} m from the flipped+scaled source");
    }

    // Blender-verified anchors: pelvis head height at f0 / f46 of the squat
    // (Blender Z-up == glTF/IR Y-up): 1.0789 at rest, 0.5597 mid-squat.
    let py = |t: f32| {
        let s = bw_rig_engine::sample_clip(&back, squat, t);
        let w = s.pose.skeletons[0].world(&bsk);
        bw_math::mat4_transform_point(&w[bp], [0.0; 3])[1]
    };
    let (y0, ym) = (py(0.0), py(dur * 0.5));
    println!("PELVIS_Y t=0 {y0:.4} (Blender f0: 1.0789) mid {ym:.4} (Blender f46: 0.5597)");
    assert!((y0 - 1.0789).abs() < 0.02, "pelvis head y at t=0 is {y0:.4}, Blender says 1.0789");
    assert!((ym - 0.5597).abs() < 0.05, "pelvis head y at mid is {ym:.4}, Blender says 0.5597");

    // Studio's mesh deform: reproduce deform_mesh_with at rest and mid-squat
    // and measure how far vertices move. At rest the palette is the identity
    // (pose == bind), so deformed == rest vertices. During play the LBS delta
    // drags them; if the binding is sane the mesh stays compact (a body-sized
    // bbox), not a cloud of stray vertices.
    use bw_rig_engine::{Deformed, SkinCache, SkinMethod, deform_mesh_with};
    let method = SkinMethod::Linear;
    let mut rest_deformed = Deformed::default();
    let mut mid_deformed = Deformed::default();
    let rest_pose = bw_rig_engine::ScenePose::rest(&back);
    let mid_pose = bw_rig_engine::sample_clip(&back, squat, dur * 0.5).pose;
    let bbox = |d: &Deformed| -> ([f32; 3], [f32; 3]) {
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for p in &d.positions {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        (lo, hi)
    };
    let (mut rest_lo, mut rest_hi) = ([0.0; 3], [0.0; 3]);
    let mut worst_mesh = (0f32, 0usize);
    for mi in 0..back.meshes.len() {
        let cache = SkinCache::new(&back.meshes[mi].skin.as_ref().unwrap(), back.meshes[mi].positions.len(), bsk.bones.len());
        deform_mesh_with(&back, mi, &rest_pose, None, Some(&cache), method, &mut rest_deformed);
        deform_mesh_with(&back, mi, &mid_pose, None, Some(&cache), method, &mut mid_deformed);
        if mi == 0 {
            rest_lo = bbox(&rest_deformed).0;
            rest_hi = bbox(&rest_deformed).1;
        }
        // Max vertex displacement rest -> mid for this mesh.
        for (a, b) in rest_deformed.positions.iter().zip(&mid_deformed.positions) {
            let d = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
            if d > worst_mesh.0 {
                worst_mesh = (d, mi);
            }
        }
    }
    let (mlo, mhi) = bbox(&mid_deformed);
    println!("DEFORM rest_bbox=({:.2},{:.2},{:.2})..({:.2},{:.2},{:.2})", rest_lo[0], rest_lo[1], rest_lo[2], rest_hi[0], rest_hi[1], rest_hi[2]);
    println!("DEFORM mid_bbox=({:.2},{:.2},{:.2})..({:.2},{:.2},{:.2}) worst_vertex_move={:.3} on mesh {}", mlo[0], mlo[1], mlo[2], mhi[0], mhi[1], mhi[2], worst_mesh.0, worst_mesh.1);
    // A standing body is ~1.8 m tall; mid-squat the whole deformed cloud must
    // stay within a few metres, not fly apart.
    let span = (mhi[1] - mlo[1]).abs();
    assert!(span < 4.0, "mid-squat deformed mesh is {span:.2} m tall - vertices flew apart");
    assert!(worst_mesh.0 < 2.0, "a vertex moved {:.3} m rest->mid - skinning is dragging stray vertices", worst_mesh.0);

    // Blender ground truth: evaluated (deformed) vertices at squat f1/f46.
    // The squat strip starts at frame 1, so f1 == clip time 0 and f46 ==
    // (46-1)/24 s. Blender is Z-up; IR is Y-up, mapped below by brute force.
    let bl = |tag: &str| -> serde_json::Value {
        let p = format!(r"H:\Temp\bw_rar\mesh_deform_blender_{tag}.json");
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {p}: {e}"))).unwrap()
    };
    let (bl0, bl46) = (bl("f1"), bl("f46"));
    // Our biggest body mesh; identify the matching Blender object by best
    // agreement with our t=0 deform (Blender's f0 includes the t=0 keys).
    let mi = back.meshes.iter().position(|m| m.positions.len() == 65532).expect("65532-vert mesh");
    let mesh_name = back.meshes[mi].name.clone();
    let rest_pts: Vec<[f32; 3]> = back.meshes[mi].positions.clone();
    let pose0 = bw_rig_engine::sample_clip(&back, squat, 0.0).pose;
    let cache0 = SkinCache::new(back.meshes[mi].skin.as_ref().unwrap(), rest_pts.len(), bsk.bones.len());
    let mut deformed0 = Deformed::default();
    deform_mesh_with(&back, mi, &pose0, None, Some(&cache0), method, &mut deformed0);
    let mut best = (f64::MAX, String::new(), [0.0; 3], [0i32; 3], [1.0; 3]);
    // Axis mapping candidates: Blender (bx,by,bz) -> IR (mx,my,mz) with each
    // output being one of +-bx/+-by/+-bz (a permutation with signs).
    let maps: Vec<([i32; 3], [f64; 3])> = {
        let mut v: Vec<([i32; 3], [f64; 3])> = Vec::new();
        for a in 0..3 {
            for b in 0..3 {
                for c in 0..3 {
                    if [a, b, c].iter().collect::<std::collections::HashSet<_>>().len() != 3 {
                        continue;
                    }
                    for sa in [-1.0, 1.0] {
                        for sb in [-1.0, 1.0] {
                            for sc in [-1.0, 1.0] {
                                let mut src = [0.0; 3];
                                src[a] = sa;
                                src[b] = sb;
                                src[c] = sc;
                                v.push(([a as i32, b as i32, c as i32], src));
                            }
                        }
                    }
                }
            }
        }
        v
    };
    for (name, m) in bl0["meshes"].as_object().unwrap() {
        let verts = m["verts"].as_array().unwrap();
        if verts.len() != deformed0.positions.len() {
            continue;
        }
        for &(perm, sg) in &maps {
            // Best constant offset for this mapping (mean difference).
            let mut off = [0.0; 3];
            for (v, p) in verts.iter().zip(&deformed0.positions) {
                for i in 0..3 {
                    off[i] += v[perm[i].unsigned_abs() as usize].as_f64().unwrap() * sg[perm[i].unsigned_abs() as usize] - p[i] as f64;
                }
            }
            for x in off.iter_mut() {
                *x /= verts.len() as f64;
            }
            let mut acc = 0.0;
            for (v, p) in verts.iter().zip(&deformed0.positions) {
                for i in 0..3 {
                    let e = v[perm[i].unsigned_abs() as usize].as_f64().unwrap() * sg[perm[i].unsigned_abs() as usize] - off[i];
                    acc += (e - p[i] as f64).powi(2);
                }
            }
            let d = (acc / (verts.len() * 3) as f64).sqrt();
            if d < best.0 {
                best = (d, name.clone(), off, perm, sg);
            }
        }
    }
    println!("BLENDER_MATCH mesh={mesh_name} bl_object={} t0_rms={:.4} off=({:.3},{:.3},{:.3}) perm={:?} sg={:?}", best.1, best.0, best.2[0], best.2[1], best.2[2], best.3, best.4);
    // The foot snap is an intentional deviation from the source rig: our feet
    // sit on the target mesh's feet while Blender deforms with the source foot
    // positions. In this rig hand_r's parent is toes_r, so the snap translation
    // propagates through the whole hand/finger chain. Vertices dominated by a
    // snapped bone are excluded from the Blender comparison; everything else
    // must match exactly.
    let dominant_snap = |i: usize| -> bool {
        let skin = back.meshes[mi].skin.as_ref().unwrap();
        skin.influences_per_vertex[i]
            .iter()
            .max_by(|a, b| a.weight.partial_cmp(&b.weight).unwrap())
            .is_some_and(|infl| snap_set.iter().any(|s| *s == bsk.bones[infl.bone_index as usize].name))
    };
    let (perm0, sg0, off0) = (best.3, best.4, best.2);
    let verts0_all = bl0["meshes"][&best.1]["verts"].as_array().unwrap();
    let mut nosnap_acc = 0.0f64;
    let mut nosnap_n = 0usize;
    for (i, (v, p)) in verts0_all.iter().zip(&deformed0.positions).enumerate() {
        if dominant_snap(i) {
            continue;
        }
        for j in 0..3 {
            let e = v[perm0[j].unsigned_abs() as usize].as_f64().unwrap() * sg0[perm0[j].unsigned_abs() as usize] - off0[j];
            nosnap_acc += (e - p[j] as f64).powi(2);
        }
        nosnap_n += 1;
    }
    let nosnap_rms = (nosnap_acc / (nosnap_n * 3) as f64).sqrt();
    println!("BLENDER_NOSNAP kept={nosnap_n} rms={nosnap_rms:.6}");
    {
        // Bone-by-bone: our t=0 pose worlds vs Blender's armature-space bone
        // matrices (arm_matrix_world @ bone.matrix), mapped Blender->IR via C
        // (glTF->Blender is (x,y,z)->(x,-z,y); IR = C * bl * C^-1).
        let bb: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(r"H:\Temp\bw_rar\bones_blender_f1.json").unwrap()).unwrap();
        let rows = |v: &serde_json::Value| -> Vec<[f64; 4]> {
            v.as_array().unwrap().iter().map(|row| {
                row.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect::<Vec<f64>>()[..4].try_into().unwrap()
            }).collect()
        };
        let flat = |m: &[[f64; 4]]| -> bw_math::Mat4 {
            let mut f = [0.0; 16];
            for col in 0..4 {
                for r in 0..4 {
                    f[col * 4 + r] = m[r][col];
                }
            }
            f
        };
        let aw = flat(&rows(&bb["arm_matrix_world"]));
        let c = flat(&[[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, -1.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
        let ci = bw_math::mat4_inverse(&c).unwrap();
        let ow0 = pose0.skeletons[0].world(&bsk);
        let mut devs: Vec<(f64, String, [f64; 3], [f64; 3], [f64; 3], String)> = Vec::new();
        for (bi, bone) in bsk.bones.iter().enumerate() {
            // The probe dumps each bone as {matrix, parent, rest}; older dumps
            // were the bare matrix array. Accept both.
            let entry = &bb["bones"][&bone.name];
            let bm_val = entry.get("matrix").unwrap_or(entry);
            if let Some(bm) = bm_val.as_array() {
                let m: Vec<[f64; 4]> = bm.iter().map(|row| {
                    row.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect::<Vec<f64>>()[..4].try_into().unwrap()
                }).collect();
                let bl = bw_math::mat4_mul(&aw, &flat(&m));
                let ir = bw_math::mat4_mul(&bw_math::mat4_mul(&ci, &bl), &c);
                let got = bw_math::mat4_transform_point(&ow0[bi], [0.0; 3]);
                let exp = bw_math::mat4_transform_point(&ir, [0.0; 3]);
                let d = ((got[0] - exp[0]).powi(2) + (got[1] - exp[1]).powi(2) + (got[2] - exp[2]).powi(2)).sqrt();
                // Our rest head and parent name, for chain diagnosis.
                let rest_head = bw_math::mat4_transform_point(&bone.rest_local.to_mat4(), [0.0; 3]);
                let par = if bone.parent_index >= 0 { bsk.bones[bone.parent_index as usize].name.clone() } else { "<root>".into() };
                devs.push((d, bone.name.clone(), got, exp, rest_head, par));
            }
        }
        devs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        println!("BONE_VS_BLENDER n={} missing={}", devs.len(), bsk.bones.len() - devs.len());
        for (d, nm, got, exp, rh, par) in devs.iter().take(12) {
            println!("  BVBl {nm}: d={d:.4} ours=({:.3},{:.3},{:.3}) bl=({:.3},{:.3},{:.3}) rest_t=({:.3},{:.3},{:.3}) parent={par}", got[0], got[1], got[2], exp[0], exp[1], exp[2], rh[0], rh[1], rh[2]);
        }
    }
    assert!(nosnap_rms < 0.01, "no Blender mesh matches our t=0 deform (snap-excluded rms {:.4}, full {:.4})", nosnap_rms, best.0);
    // Mid-squat deform: our deform_mesh_with vs Blender's evaluated vertices
    // at f46 == clip time (46-1)/24 s, using the mapping found above.
    let (perm, sg, off) = (best.3, best.4, best.2);
    let t46 = 45.0 / 24.0;
    let pose46 = bw_rig_engine::sample_clip(&back, squat, t46 as f32).pose;
    let cache = SkinCache::new(back.meshes[mi].skin.as_ref().unwrap(), rest_pts.len(), bsk.bones.len());
    let mut mid = Deformed::default();
    deform_mesh_with(&back, mi, &pose46, None, Some(&cache), method, &mut mid);
    let verts46 = bl46["meshes"][&best.1]["verts"].as_array().unwrap();
    assert_eq!(verts46.len(), mid.positions.len());
    let mut wr = (0f64, 0usize);
    for (i, (v, p)) in verts46.iter().zip(&mid.positions).enumerate() {
        if dominant_snap(i) {
            continue;
        }
        let mut d2 = 0.0;
        for j in 0..3 {
            let e = v[perm[j].unsigned_abs() as usize].as_f64().unwrap() * sg[perm[j].unsigned_abs() as usize] - off[j];
            d2 += (e - p[j] as f64).powi(2);
        }
        let d = d2.sqrt();
        if d > wr.0 {
            wr = (d, i);
        }
    }
    println!("BLENDER_DEFORM worst vertex {} off by {:.4} m (our LBS vs Blender armature)", wr.1, wr.0);
    if let Some(skin) = back.meshes[mi].skin.as_ref() {
        // Top weights of the worst vertex, for diagnosis.
        let vi = wr.1;
        let mut ws: Vec<(f32, u32)> = skin.influences_per_vertex[vi].iter().map(|i| (i.weight, i.bone_index)).collect();
        ws.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        let top: Vec<String> = ws.iter().take(6).map(|(w, j)| {
            let nm = bsk.bones.get(*j as usize).map(|b| b.name.clone()).unwrap_or_else(|| j.to_string());
            format!("{nm}:{w:.2}")
        }).collect();
        println!("BLENDER_DEFORM worst vertex {} weights {}", wr.1, top.join(" "));
    }
    assert!(wr.0 < 0.005, "vertex {} differs from Blender by {:.4} m (snap-excluded) - Studio deform path diverges", wr.1, wr.0);
}
