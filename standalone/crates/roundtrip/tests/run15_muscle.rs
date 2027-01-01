//! Run 15: transplant the human-muscle-rig female skeleton (118 joints,
//! muscles + ease bones, 8 clips, CC-BY-4.0 attribution) onto the placed
//! run-14 female character, conform it to her T-pose rig, rebind, carry the
//! clips, export. Run 18 adds the conform step (run-17 playback tore the mesh:
//! the hanging-arm muscle rig was weighted onto her T-pose arms).
//! `studio_playback_matches_flipped_source` reads the GLB this test writes and
//! Blender ground truth dumped from it (`probe_redump.py`), so run this first.

use bw_ir::IrScene;
use bw_plugin_host::{OpOptions, Registry};

const TARGET: &str = r"H:\Temp\bw_rar\full_rig_out\run14\female_full_rig_dance.glb";
const MUSCLE: &str = r"H:\Temp\bw_rar\human_muscle_rig\female\human-muscle-rig-female-head-muscles-1.2.0\human-muscle-rig.female.complete.glb";
/// The source rig: `BW_MUSCLE_SRC` overrides [`MUSCLE`] (e.g. the copy
/// with a ribcage added by `--add-ribcage`).
fn muscle_src() -> std::path::PathBuf {
    std::env::var_os("BW_MUSCLE_SRC").map_or_else(|| MUSCLE.into(), Into::into)
}
const OUT: &str = r"H:\Temp\bw_rar\full_rig_out\run18\female_muscle_transplant.glb";

/// Names of `root` and every bone below it.
fn subtree(sk: &bw_ir::IrSkeleton, root: &str) -> std::collections::HashSet<usize> {
    let mut set = std::collections::HashSet::new();
    if let Some(r) = sk.bones.iter().position(|b| b.name == root) {
        set.insert(r);
    }
    let mut grew = true;
    while grew {
        grew = false;
        for (i, b) in sk.bones.iter().enumerate() {
            if b.parent_index >= 0 && set.contains(&(b.parent_index as usize)) && set.insert(i) {
                grew = true;
            }
        }
    }
    set
}

#[test]
fn muscle_transplant_run15() {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let mut scene: IrScene = r.import(std::path::Path::new(TARGET), OpOptions::default()).unwrap().scene;
    let src: IrScene = r.import(&muscle_src(), OpOptions::default()).unwrap().scene;
    assert!(!src.skeletons.is_empty(), "muscle rig has no skeleton");
    // The author's skin decides what deforms: root (ground -> pelvis), the
    // girdles and acromions carry no weight in the muscle rig's own skin.
    let (src_sk, non_deform) = bw_rig_engine::source_deform_skeleton(&src, 0);
    println!("NON_DEFORM {non_deform:?}");
    assert_eq!(non_deform, ["root", "girdle_r", "girdle_l", "acromion_r", "acromion_l"], "the muscle rig's unweighted bones (fixture changed?)");
    println!("SRC bones={} anims={}", src_sk.bones.len(), src.animations.len());
    for a in &src.animations {
        println!("SRC CLIP {} channels={} dur={:.2}", a.name, a.channels.len(), a.duration());
    }

    // Union mesh bounds (run-14 meshes sit at identity node worlds).
    let (lo, hi) = bw_rig_engine::scene_mesh_bounds(&scene).expect("meshes");
    println!("TARGET bounds lo=({:.3},{:.3},{:.3}) hi=({:.3},{:.3},{:.3}) meshes={}", lo[0], lo[1], lo[2], hi[0], hi[1], hi[2], scene.meshes.len());
    let old_sk = scene.skeletons[0].clone();
    let old_clips: Vec<String> = scene.animations.iter().map(|a| a.name.clone()).collect();
    let old_constraints: Vec<String> = scene.rig.constraints.iter().filter(|c| c.owner.skeleton == old_sk.id).map(|c| c.name.clone()).collect();

    // The shipped path (the CLI's --transplant runs the same call): fit,
    // conform to her rig's joints, snap the feet, swap the skeleton in.
    let anchor = scene.meshes.iter().position(|m| m.skin.is_some()).expect("skinned mesh") as u32;
    let opts = bw_rig_engine::TransplantOptions { mesh_bounds: (lo, hi), ..Default::default() };
    let t = bw_rig_engine::transplant_scene(&mut scene, anchor, &src_sk, &opts).unwrap();
    // Facing is measured from her body, never assumed: her toes are at +Z
    // (feet reach ~0.20 m ahead of the leg axis, ~0.06 m behind), like the
    // muscle rig's, so nothing may be mirrored. (v1.11.x assumed every target
    // faced -Z and put the rig in her backwards.)
    let facing = t.facing.clone().expect("transplant_scene measures the facing");
    println!("FACING {facing:?}");
    assert_eq!(facing.sign, 1.0, "she faces +Z: {facing:?}");
    assert_eq!(facing.evidence, "mesh feet", "{facing:?}");
    assert!(facing.foot_reach.iter().all(|(fwd, back)| fwd > &(2.0 * back)), "toes reach further than heels: {facing:?}");
    // Her run-14 auto-rig was itself backwards (toes at -Z): the feet win,
    // and the disagreement is reported.
    assert_eq!(facing.rig_sign, Some(-1.0), "her run-14 rig faced -Z (fixture changed?)");
    assert!(t.rig_notes.iter().any(|n| n.contains("follows the feet")), "{:?}", t.rig_notes);
    assert!(!t.flipped, "same facing as the source: no mirror");
    assert!(t.muscle_bones >= 30, "expected >=30 muscle bones, got {}", t.muscle_bones);
    assert!(t.ease_bones >= 8, "expected >=8 ease bones, got {}", t.ease_bones);
    println!("FIT scale={:.4} flipped={} muscles={} ease={}", t.scale, t.flipped, t.muscle_bones, t.ease_bones);
    assert_eq!(t.feet_snapped, 2, "both feet must snap onto the mesh");
    // Her auto-rig's IK / hinge constraints named her old bones by id: none
    // may survive onto the new bones that now carry those ids.
    println!("RIG_NOTES {:?}", t.rig_notes);
    assert!(!old_constraints.is_empty(), "her run-14 rig has IK constraints (fixture changed?)");
    assert!(scene.rig.constraints.iter().all(|c| c.owner.skeleton != old_sk.id), "constraints of the replaced rig survived: {:?}", scene.rig.constraints.iter().map(|c| &c.name).collect::<Vec<_>>());
    for n in &old_constraints {
        assert!(t.rig_notes.iter().any(|l| l.contains(&format!("'{n}'"))), "removal of {n} not reported: {:?}", t.rig_notes);
    }
    assert!(scene.rig.ik_fk.is_empty() && scene.rig.stretch.is_empty() && scene.rig.pose_drivers.is_empty(), "limb rig data of the replaced rig survived");
    // Frames: no mirror, so no frame needed re-framing; no negative scale
    // anywhere (.vrm and Blender).
    assert!(t.unmirrored.iter().all(|&m| m == t.flipped), "frames re-framed iff mirrored: {:?}", t.unmirrored);
    for b in &scene.skeletons[0].bones {
        assert!(b.rest_local.s.iter().chain(&b.bind_local.s).all(|&v| v > 0.0), "{}: negative scale {:?}", b.name, b.rest_local.s);
    }
    // The rig faces the way her body does, bone by bone, in her mesh space:
    // toes ahead of the ankle and inside her foot, the chest muscles in front
    // of the spine and of the back (trapezius) muscles.
    {
        let fsk = &scene.skeletons[0];
        let w = fsk.world_rest_matrices();
        let idx = |n: &str| fsk.bones.iter().position(|b| b.name == n).unwrap_or_else(|| panic!("bone {n}"));
        let head = |n: &str| bw_math::mat4_transform_point(&w[idx(n)], [0.0; 3]);
        let tail = |n: &str| {
            let i = idx(n);
            bw_math::mat4_transform_point(&w[i], [0.0, fsk.bones[i].length, 0.0])
        };
        let all: Vec<[f32; 3]> = scene.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
        for (side, sgn) in [("l", 1.0f64), ("r", -1.0)] {
            let (ankle, toe_tip) = (head(&format!("foot_{side}")), tail(&format!("toes_{side}")));
            let mut fz: Vec<f64> = all.iter().filter(|p| (p[1] as f64) < lo[1] + 0.03 * (hi[1] - lo[1]) && p[0] as f64 * sgn > 0.04).map(|p| p[2] as f64).collect();
            fz.sort_by(f64::total_cmp);
            let (heel, toes) = (fz[fz.len() / 100], fz[fz.len() * 99 / 100]);
            println!("FOOT_{side} ankle z={:.3} toe tip z={:.3} mesh heel z={heel:.3} toes z={toes:.3}", ankle[2], toe_tip[2]);
            assert!(toe_tip[2] > ankle[2] + 0.05, "{side}: toes must point +Z like her foot (ankle {:.3}, tip {:.3})", ankle[2], toe_tip[2]);
            assert!(toe_tip[2] > toes - 0.03 && toe_tip[2] < toes + 0.02, "{side}: toe tip {:.3} must reach her toes at {toes:.3}", toe_tip[2]);
            assert!(ankle[2] > heel, "{side}: ankle {:.3} must sit in front of her heel {heel:.3}", ankle[2]);
        }
        // Hands: she is in a T-pose, palms down, thumbs forward (+Z, her
        // facing). The source is authored palms forward, thumbs out; the
        // forearm roll must turn the fingers into her fingers (owner report:
        // palms out, thumbs down, push-ups on the backs of her hands).
        println!("HAND_TWIST {:?}", t.hand_twist);
        assert_eq!(t.hand_twist.len(), 2, "both hands measured: {:?}", t.hand_twist);
        let size = (0..3).map(|k| hi[k] - lo[k]).fold(0.0f64, f64::max);
        for (side, tw) in [("l", &t.hand_twist[0]), ("r", &t.hand_twist[1])] {
            let hand = head(&format!("hand_{side}"));
            let thumb = head(&format!("thumb_03_{side}"));
            println!("HAND_{side} hand={hand:?} thumb_03={thumb:?} index_02={:?} little_02={:?}", head(&format!("index_02_{side}")), head(&format!("little_02_{side}")));
            for f in ["thumb_01", "thumb_02", "thumb_03", "index_01", "index_02", "index_03", "middle_02", "ring_02", "little_01", "little_02"] {
                if let Some(i) = fsk.bones.iter().position(|b| b.name == format!("{f}_{side}")) {
                    let p = bw_math::mat4_transform_point(&w[i], [0.0; 3]);
                    let d = all.iter().map(|m| ((m[0] as f64 - p[0]).powi(2) + (m[1] as f64 - p[1]).powi(2) + (m[2] as f64 - p[2]).powi(2)).sqrt()).fold(f64::MAX, f64::min);
                    println!("HAND_{side} {f:<10} d_mesh={d:.4}");
                }
            }
            assert!(tw.after < 0.6 * tw.before, "{side}: the roll must bring the fingers into her mesh: {tw:?}");
            // The thumb curls toward the palm (owner: "I could tell which way
            // the skeleton palm was facing by the curve of the thumb"). Hers
            // faces down, so the bend of thumb_01 -> 02 -> 03 points -Y (in
            // the source, palms forward, it points forward). The thumb is not
            // flattened, so this is the author's own curve, rolled.
            let (t1, t2, t3) = (head(&format!("thumb_01_{side}")), head(&format!("thumb_02_{side}")), head(&format!("thumb_03_{side}")));
            let bend = bw_math::sub(bw_math::sub(t3, t2), bw_math::sub(t2, t1));
            let bl = bw_math::length(bend);
            println!("HAND_{side} thumb bend dir=({:+.2},{:+.2},{:+.2})", bend[0] / bl, bend[1] / bl, bend[2] / bl);
            {
                let sw = src_sk.world_rest_matrices();
                let sh = |n: &str| bw_math::mat4_transform_point(&sw[src_sk.bones.iter().position(|b| b.name == n).unwrap()], [0.0; 3]);
                let (s1, s2, s3) = (sh(&format!("thumb_01_{side}")), sh(&format!("thumb_02_{side}")), sh(&format!("thumb_03_{side}")));
                let sb = bw_math::sub(bw_math::sub(s3, s2), bw_math::sub(s2, s1));
                let sl = bw_math::length(sb);
                let (hh, i1, l1, m3) = (sh(&format!("hand_{side}")), sh(&format!("index_01_{side}")), sh(&format!("little_01_{side}")), sh(&format!("middle_03_{side}")));
                println!("SRC_HAND_{side} thumb bend dir=({:+.2},{:+.2},{:+.2}) hand={hh:.3?} t1={s1:.3?} t3={s3:.3?} i1={i1:.3?} l1={l1:.3?} m3={m3:.3?}", sb[0] / sl, sb[1] / sl, sb[2] / sl);
                // The same reading on the source: palm forward = thumb tip in
                // front of its knuckles (guards the fixture's meaning).
                assert!(s3[2] > (i1[2] + l1[2]) * 0.5, "{side}: source thumb on the palm (front) side: t3 {s3:?} knuckles {i1:?} {l1:?}");
                let _ = (hh, m3);
            }
            // The curve tells the palm: the thumb sits on the palm side of the
            // knuckles and bends across toward the fingers. In the source
            // (palms forward) the tip is in front of the knuckles; on her
            // (palms down) it must be below them, bending toward her fingers
            // (-Z, they are behind the thumb).
            let knuckles_y = (head(&format!("index_01_{side}"))[1] + head(&format!("little_01_{side}"))[1]) * 0.5;
            assert!(t3[1] < knuckles_y - 0.01 * size, "{side}: thumb tip {t3:?} must be on the palm side (below the knuckles at y {knuckles_y:.3})");
            assert!(bend[2] < -0.5 * bl, "{side}: the thumb must bend across toward her fingers (-Z): {bend:?}");
            assert!(thumb[2] - hand[2] > 0.02 * size, "{side}: thumb must point forward (+Z) like hers: hand {hand:?} thumb {thumb:?}");
            assert!((thumb[1] - hand[1]).abs() < (thumb[2] - hand[2]), "{side}: thumb forward, not up/down: hand {hand:?} thumb {thumb:?}");
            for f in ["thumb_02", "thumb_03", "index_02", "middle_02", "little_02"] {
                let p = head(&format!("{f}_{side}"));
                let d = all.iter().map(|m| ((m[0] as f64 - p[0]).powi(2) + (m[1] as f64 - p[1]).powi(2) + (m[2] as f64 - p[2]).powi(2)).sqrt()).fold(f64::MAX, f64::min);
                assert!(d < 0.012 * size, "{side}: {f} head {p:?} is {d:.4} from her mesh (> 1.2 % of size)");
            }
        }
        let spine = head("spine_05")[2];
        for side in ["l", "r"] {
            let p = head(&format!("pectoral_inner_{side}"))[2];
            let back = head(&format!("trapezius_middle_{side}"))[2];
            println!("CHEST pectoral_inner_{side} z={p:.3} spine_05 z={spine:.3} trapezius_middle z={back:.3}");
            assert!(p > spine + 0.03 && back < spine - 0.03, "pectoral_inner_{side} (z {p:.3}) must be on her chest and trapezius_middle ({back:.3}) on her back, either side of the spine ({spine:.3})");
        }
        // Every bone that clearly points forward or backward in the source
        // rig points the same way in hers (the conform moves heads onto her
        // joints, but a backwards rig reverses every bone's Z direction).
        let sw = src_sk.world_rest_matrices();
        let sidx = |n: &str| src_sk.bones.iter().position(|b| b.name == n).unwrap();
        // Head -> child head: independent of each rig's bone frames.
        let dir_z = |sk: &bw_ir::IrSkeleton, w: &[bw_math::Mat4], i: usize| {
            let c = sk.bones.iter().position(|c| c.parent_index == i as i32)?;
            let d = bw_math::sub(bw_math::mat4_transform_point(&w[c], [0.0; 3]), bw_math::mat4_transform_point(&w[i], [0.0; 3]));
            let l = bw_math::length(d);
            (l > 1e-6).then(|| d[2] / l)
        };
        let (mut checked, mut wrong) = (0usize, Vec::new());
        for (i, b) in fsk.bones.iter().enumerate() {
            // Fingers: the source's palms face forward and hers down (the
            // hand roll turns them on purpose; HAND_ checks them above).
            if ["thumb", "index", "middle", "ring", "little"].iter().any(|f| b.name.starts_with(f)) {
                continue;
            }
            let si = sidx(&b.name);
            let (Some(ds), Some(d)) = (dir_z(&src_sk, &sw, si), dir_z(fsk, &w, i)) else { continue };
            if ds.abs() > 0.5 {
                checked += 1;
                if d.signum() != ds.signum() {
                    wrong.push(format!("{} (dir z {d:+.2} vs source {ds:+.2})", b.name));
                }
            }
        }
        println!("FRONT_BACK checked={checked} wrong={}", wrong.len());
        // 15 with the fingers; 3 without (feet / toes / chest helpers).
        assert!(checked >= 3, "enough bones point clearly forward/backward ({checked})");
        assert!(wrong.is_empty(), "bones pointing the wrong way along her facing: {wrong:?}");
    }
    assert!(
        scene.meshes.iter().all(|m| m.skin.as_ref().is_none_or(|s| s.influences_per_vertex.is_empty())),
        "every mesh bound to the replaced skeleton must have its stale weights cleared"
    );

    // Conform: the muscle rig hangs its arms down while she stands in a
    // T-pose; the transplant must pin the body joints to her rig's, or the
    // auto weights tie her arms to the wrong bones (run-17 playback tore the
    // mesh apart). Every pinned joint lands exactly on her rig's joint.
    println!("CONFORM pinned={} filled={} aimed={} max_move={:.3}", t.conform.pinned.len(), t.conform.filled, t.conform.aimed, t.conform.max_move);
    assert!(t.conform.pinned.len() >= 12, "expected all 12 body joints pinned, got {:?}", t.conform.pinned);
    {
        let nw = t.skeleton.world_rest_matrices();
        let ow = old_sk.world_rest_matrices();
        let at = |sk: &bw_ir::IrSkeleton, w: &[[f64; 16]], name: &str| {
            let i = sk.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}"));
            bw_math::mat4_transform_point(&w[i], [0.0; 3])
        };
        for (h, sb, gb) in &t.conform.pinned {
            if gb == "(derived)" {
                continue;
            }
            let (a, b) = (at(&t.skeleton, &nw, sb), at(&old_sk, &ow, gb));
            let d = bw_math::length(bw_math::sub(a, b));
            let moved = t.conform.centred.iter().find(|c| &c.0 == h).map_or(0.0, |c| c.1);
            println!("PIN {h:<14} {sb:<12} -> {gb:<12} off {d:.4} (centred into the mesh by {moved:.4})");
            // On her joint, moved only by the reported mesh centring (her
            // auto-rig's arms sit up to 13 cm outside the skin).
            assert!((d - moved).abs() < 1e-6, "{h}: {sb} head {a:?} must sit on her {gb} {b:?} + the centring move {moved:.4}");
            assert!(moved < 0.2, "{h}: centring moved it {moved:.3} m: implausible");
        }
        // Inside the limbs: halfway along each limb bone, the bone passes
        // through the middle of the mesh's cross-section (measured here
        // independently: slab, side filter, trimmed centroid).
        let pts: Vec<[f64; 3]> = scene.meshes.iter().flat_map(|m| m.positions.iter().map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])).collect();
        let mut tube_fail: Vec<String> = Vec::new();
        for (bone, child) in [("upper_arm_l", "forearm_l"), ("upper_arm_r", "forearm_r"), ("radius_l", "hand_l"), ("radius_r", "hand_r"), ("thigh_l", "shin_l"), ("thigh_r", "shin_r")] {
            let (a, b) = (at(&t.skeleton, &nw, bone), at(&t.skeleton, &nw, child));
            let d = bw_math::normalize(bw_math::sub(b, a)).unwrap();
            let c = bw_math::scale(bw_math::add(a, b), 0.5);
            let side = if bone.ends_with("_l") { 1.0 } else { -1.0 };
            let mut sel: Vec<[f64; 3]> = pts
                .iter()
                .filter(|q| q[0] * side > 0.01)
                .filter_map(|q| {
                    let v = bw_math::sub(*q, c);
                    let al = bw_math::dot(v, d);
                    let perp = bw_math::sub(v, bw_math::scale(d, al));
                    (al.abs() < 0.006 && bw_math::length(perp) < 0.15).then_some(perp)
                })
                .collect();
            let mut cen = [0.0; 3];
            for _ in 0..3 {
                cen = bw_math::scale(sel.iter().fold([0.0; 3], |s, p| bw_math::add(s, *p)), 1.0 / sel.len() as f64);
                let rms = (sel.iter().map(|p| bw_math::dot(bw_math::sub(*p, cen), bw_math::sub(*p, cen))).sum::<f64>() / sel.len() as f64).sqrt();
                sel.retain(|p| bw_math::length(bw_math::sub(*p, cen)) < 2.0 * rms);
            }
            let off = bw_math::length(cen);
            println!("TUBE {bone:<12} mid-bone offset from the mesh cross-section centre {off:.4} m (n={})", sel.len());
            assert!(sel.len() > 20, "{bone}: no mesh around the bone's middle");
            tube_fail.extend((off >= 0.02).then(|| format!("{bone} runs {off:.3} m off the middle of her limb")));
        }
        assert!(tube_fail.is_empty(), "{tube_fail:?}");
        // T-pose kept: the hands are out at shoulder height, not by the hips.
        for (side, sgn) in [("l", 1.0), ("r", -1.0)] {
            let (hand, sh) = (at(&t.skeleton, &nw, &format!("hand_{side}")), at(&t.skeleton, &nw, &format!("upper_arm_{side}")));
            assert!(hand[0] * sgn > 0.6, "hand_{side} x {:.3}: arms must stay out in her T-pose", hand[0]);
            assert!((hand[1] - sh[1]).abs() < 0.1, "hand_{side} y {:.3} vs shoulder {:.3}: arms must be level", hand[1], sh[1]);
            // Fingers ride with the hand: they continue outward past the wrist.
            let f = at(&t.skeleton, &nw, &format!("middle_01_{side}"));
            assert!((f[0] - hand[0]) * sgn > 0.03, "middle_01_{side} must lie beyond the wrist, x {:.3} vs {:.3}", f[0], hand[0]);
            // Ease twins follow their main bone's head.
            let (e, u) = (at(&t.skeleton, &nw, &format!("upper_arm_ease1_{side}")), sh);
            assert!(bw_math::length(bw_math::sub(e, u)) < 1e-6, "upper_arm_ease1_{side} must follow upper_arm_{side}");
        }
        // Every sided bone (`_l` / `_r`) sits on its own side of her midline,
        // muscles and fingers included (her run-14 rig itself has breast.L,
        // buttock.L and eye_left on the wrong side; the transplant must not).
        let mut sided = 0;
        for (b, m) in t.skeleton.bones.iter().zip(&nw) {
            let sgn = if b.name.ends_with("_l") { 1.0 } else if b.name.ends_with("_r") { -1.0 } else { continue };
            let x = bw_math::mat4_transform_point(m, [0.0; 3])[0];
            // Bones on the midline (e.g. a muscle's medial origin) may sit at
            // |x| < 1 cm; anything further must be on its side.
            assert!(x * sgn > -0.01, "{} at x {x:.3} is on the wrong side", b.name);
            sided += 1;
        }
        assert!(sided >= 90, "checked only {sided} sided bones");
        // Main joints stay within her body: inside the mesh bounds.
        for (i, b) in t.skeleton.bones.iter().enumerate() {
            let p = bw_math::mat4_transform_point(&nw[i], [0.0; 3]);
            assert!((0..3).all(|k| p[k] >= lo[k] - 0.02 && p[k] <= hi[k] + 0.02), "{} head {p:?} lies outside her mesh bounds", b.name);
        }
        let head_y = at(&t.skeleton, &nw, "head")[1];
        assert!((head_y - at(&old_sk, &ow, "head_01")[1]).abs() < 1e-6, "head pinned to head_01");
    }

    // Her own clips named her old bones: they must now be retargeted onto the
    // new skeleton, not left pointing at whichever muscle bone reuses the id.
    for name in &old_clips {
        let fate = t.scene_clips.iter().find(|f| &f.name == name).unwrap_or_else(|| panic!("no fate for clip {name}"));
        println!("SCENE_CLIP {} retargeted={} kept={} dropped={} err={:?}", fate.name, fate.retargeted_channels, fate.kept_channels, fate.dropped, fate.error);
        assert!(!fate.dropped || fate.kept_channels == 0, "clip {name} was dropped although it had channels to keep");
    }
    // face_capture keys jaw/eye bones the muscle rig lacks: its bone channels
    // cannot transfer (reported), but its morph channel must survive.
    let face = t.scene_clips.iter().find(|f| f.name == "face_capture").expect("face clip");
    assert!(face.kept_channels >= 1 && !face.dropped, "face_capture must keep its morph channel: {face:?}");
    assert!(face.error.as_deref().is_some_and(|e| e.contains("RETARGET_NOTHING")), "face_capture's lost bone channels must be reported: {face:?}");
    let mixamo = t.scene_clips.iter().find(|f| f.name == "mixamo.com").expect("dance clip");
    assert!(mixamo.retargeted_channels >= 20, "the dance must keep its body motion, got {} channels", mixamo.retargeted_channels);
    let all_pos: Vec<[f32; 3]> = scene.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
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

    // Facing check on the fitted skeleton: toe heads sit ahead of their foot
    // head along her measured facing (v1.11.x demanded -Z here, which is
    // exactly the backwards rig).
    let mut checked = 0;
    for side in ["_r", "_l"] {
        let (_, th) = head_of(&format!("foot{side}"));
        let (ti, tt) = head_of(&format!("toes{side}"));
        println!("TOE toes{side} head=({:.3},{:.3},{:.3}) foot_head=({:.3},{:.3},{:.3})", tt[0], tt[1], tt[2], th[0], th[1], th[2]);
        assert!((tt[2] - th[2]) * facing.sign > 0.05, "toes{side} z {:.3} must be in front of foot{side} z {:.3} (facing {:+})", tt[2], th[2], facing.sign);
        let _ = ti;
        checked += 1;
    }
    assert_eq!(checked, 2, "expected toes_r and toes_l");

    // transplant_scene swapped skeleton 0 in under its old id.
    let sk_id = scene.skeletons[0].id;
    assert_eq!(sk_id, old_sk.id, "the skeleton id must survive the swap");
    let sk = scene.skeletons[0].clone();

    // Rebind every mesh the way the CLI does: automatic weights, then the
    // muscle rig author's weights transferred from the source body laid onto
    // the fitted joints (BW_HEAT_ONLY=1 skips the transfer, for comparison).
    let src_skin = bw_skinning::transplant_bind::SourceSkin { scene: &src, skeleton_index: 0, scale: t.scale, mirror_z: t.flipped, reach: bw_skinning::transplant_bind::DEFAULT_REACH };
    let heat_only = std::env::var_os("BW_HEAT_ONLY").is_some();
    let rb = bw_skinning::transplant_bind::rebind_transplanted(&mut scene, sk_id, (!heat_only).then_some(&src_skin)).unwrap();
    println!("REBIND {rb:?}");
    assert_eq!(rb.meshes, scene.meshes.len());
    assert_eq!(rb.unweighted, 0, "every vertex must get weights");
    if !heat_only {
        // Her body is the source's shape class: nearly every vertex must be
        // within reach of the laid-on source body.
        assert!(rb.transferred * 100 >= rb.vertices * 95, "only {}/{} vertices took the author's weights", rb.transferred, rb.vertices);
    }
    for m in &scene.meshes {
        assert_eq!(m.skin.as_ref().unwrap().inverse_bind_matrices.len(), sk.bones.len());
        assert!(m.skin.as_ref().unwrap().influences_per_vertex.iter().all(|v| v.len() <= 4), "{}: more than 4 influences", m.name);
    }
    for (mi, m) in scene.meshes.iter().enumerate() {
        let skin = m.skin.as_ref().unwrap();
        let bad = skin.influences_per_vertex.iter().flatten().filter(|w| w.weight > 0.0 && !sk.bones[w.bone_index as usize].deform).count();
        assert_eq!(bad, 0, "mesh {mi}: {bad} influence(s) on bones the source never weights");
    }
    for nm in &non_deform {
        assert!(!sk.bones.iter().find(|b| &b.name == nm).unwrap().deform, "{nm} must stay non-deforming through the fit");
    }

    // The root cause of the run-17 tear, checked directly: her T-pose arm
    // vertices (out past the elbow-side of the shoulder) must be weighted to
    // the arm's bones, not to the torso/hips the unconformed arms hung by.
    // Two checks, both of which the unconformed run-17 rig fails (nearest-bone
    // weights still pick *some* arm bone, so "dominated by the arm" alone
    // is not enough): past her elbow the forearm chain must lead, and every
    // arm vertex lies close to its dominant bone (arms are thin).
    let sw = sk.world_rest_matrices();
    let seg_dist = |bi: usize, p: [f64; 3]| {
        let h = bw_math::mat4_transform_point(&sw[bi], [0.0; 3]);
        let tl = bw_math::mat4_transform_point(&sw[bi], [0.0, sk.bones[bi].length.max(1e-6), 0.0]);
        let d = bw_math::sub(tl, h);
        let u = (bw_math::dot(bw_math::sub(p, h), d) / bw_math::dot(d, d)).clamp(0.0, 1.0);
        bw_math::length(bw_math::sub(p, bw_math::add(h, bw_math::scale(d, u))))
    };
    let elbow_x = |side: &str| {
        let i = old_sk.bones.iter().position(|b| b.name == format!("forearm.{}", side.to_uppercase())).unwrap();
        bw_math::mat4_transform_point(&old_sk.world_rest_matrices()[i], [0.0; 3])[0].abs()
    };
    for (side, sgn) in [("l", 1.0f64), ("r", -1.0)] {
        let arm = subtree(&sk, &format!("upper_arm_{side}"));
        let fore = subtree(&sk, &format!("forearm_{side}"));
        let ex = elbow_x(side);
        let (mut n, mut on_arm, mut n_fore, mut on_fore, mut far, mut worst_d) = (0usize, 0usize, 0usize, 0usize, 0usize, (0f64, String::new()));
        let mut worst_p = [0.0f64; 3];
        let mut far_by_mesh: std::collections::BTreeMap<String, ([f64; 3], [f64; 3], usize)> = Default::default();
        for m in &scene.meshes {
            let skin = m.skin.as_ref().unwrap();
            for (p, inf) in m.positions.iter().zip(&skin.influences_per_vertex) {
                let p = [p[0] as f64, p[1] as f64, p[2] as f64];
                if p[0] * sgn < 0.4 || p[1] < 1.3 {
                    continue;
                }
                n += 1;
                let top = inf.iter().max_by(|a, b| a.weight.total_cmp(&b.weight)).unwrap().bone_index as usize;
                on_arm += arm.contains(&top) as usize;
                if p[0] * sgn > ex + 0.05 {
                    n_fore += 1;
                    on_fore += fore.contains(&top) as usize;
                }
                // The author leads forearm skin with forearm_l, the 2 cm elbow
                // pivot that carries radius_l: a bone owns skin near itself or
                // near the children it moves; a muscle/ease helper (kept short
                // by cap_helper_lengths) lies along its family: radius_ease2_l
                // hangs off the forearm_l pivot beside radius_l.
                let tb = &sk.bones[top];
                let bones = &sk.bones;
                let kids = |b: usize| (0..bones.len()).filter(move |&c| bones[c].parent_index == b as i32);
                let family: Vec<usize> = match (tb.semantic_tags.iter().any(|t| t == "muscle" || t == "ease"), tb.parent_index) {
                    (true, p) if p >= 0 => std::iter::once(p as usize).chain(kids(p as usize)).collect(),
                    _ => std::iter::once(top).chain(kids(top)).collect(),
                };
                let d = family.into_iter().map(|b| seg_dist(b, p)).fold(f64::MAX, f64::min);
                if d > 0.12 {
                    far += 1;
                    if std::env::var_os("BW_ARM_DIAG").is_some() {
                        let e = far_by_mesh.entry(m.name.clone()).or_insert(([f64::MAX; 3], [f64::MIN; 3], 0usize));
                        for k in 0..3 {
                            e.0[k] = e.0[k].min(p[k]);
                            e.1[k] = e.1[k].max(p[k]);
                        }
                        e.2 += 1;
                    }
                }
                if d > worst_d.0 {
                    worst_d = (d, format!("({:.4},{:.4},{:.4}) -> {}", p[0], p[1], p[2], sk.bones[top].name));
                    worst_p = p;
                }
            }
        }
        if std::env::var_os("BW_ARM_DIAG").is_some() {
            for &bi in &arm {
                let h = bw_math::mat4_transform_point(&sw[bi], [0.0; 3]);
                let tl = bw_math::mat4_transform_point(&sw[bi], [0.0, sk.bones[bi].length, 0.0]);
                let b = &sk.bones[bi];
                if !b.name.contains("01") && !b.name.contains("02") && !b.name.contains("03") {
                    println!("ARMBONE {:<28} deform={} len={:.3} head=({:.3},{:.3},{:.3}) tail=({:.3},{:.3},{:.3}) tags={:?}", b.name, b.deform, b.length, h[0], h[1], h[2], tl[0], tl[1], tl[2], b.semantic_tags);
                }
            }
        }
        let diag_vert = |want: [f64; 3]| {
            for m in &scene.meshes {
                let skin = m.skin.as_ref().unwrap();
                for (p, inf) in m.positions.iter().zip(&skin.influences_per_vertex) {
                    if (0..3).all(|k| (p[k] as f64 - want[k]).abs() < 0.001) {
                        let mut ws: Vec<_> = inf.iter().map(|i| (i.weight, sk.bones[i.bone_index as usize].name.clone())).collect();
                        ws.sort_by(|a, b| b.0.total_cmp(&a.0));
                        println!("WORSTVERT {p:?} {ws:?}");
                        return;
                    }
                }
            }
        };
        if std::env::var_os("BW_ARM_DIAG").is_some() {
            diag_vert(worst_p);
            for (k, (lo, hi, c)) in &far_by_mesh {
                println!("FAR {side} {k}: {c} verts in ({:.3},{:.3},{:.3})..({:.3},{:.3},{:.3})", lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]);
            }
            // Her arm's cross-section at mid-forearm: z extent of vertices.
            let (mut zlo, mut zhi, mut ylo, mut yhi) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
            for m in &scene.meshes {
                for p in &m.positions {
                    if ((p[0] as f64) * sgn - 0.61).abs() < 0.005 && p[1] > 1.2 {
                        zlo = zlo.min(p[2] as f64);
                        zhi = zhi.max(p[2] as f64);
                        ylo = ylo.min(p[1] as f64);
                        yhi = yhi.max(p[1] as f64);
                    }
                }
            }
            println!("SECTION {side} x=0.61: y {ylo:.3}..{yhi:.3} z {zlo:.3}..{zhi:.3}");
        }
        let pct = |a: usize, b: usize| a as f64 * 100.0 / b.max(1) as f64;
        println!(
            "ARM_WEIGHTS {side}: arm {on_arm}/{n} ({:.2}%), past elbow x>{:.3} forearm-led {on_fore}/{n_fore} ({:.2}%), >12cm from dominant bone {far}, worst {:.3} m at {}",
            pct(on_arm, n),
            ex + 0.05,
            pct(on_fore, n_fore),
            worst_d.0,
            worst_d.1
        );
        assert!(n > 1000 && n_fore > 300, "expected her {side} arm out at x>0.4, y>1.3; found {n} ({n_fore} past the elbow)");
        assert!(pct(on_arm, n) > 99.5, "{side} arm: only {:.2}% of arm vertices follow the arm bones", pct(on_arm, n));
        assert!(pct(on_fore, n_fore) > 99.0, "{side} forearm: only {:.2}% of the vertices past the elbow follow the forearm chain", pct(on_fore, n_fore));
        assert!(far == 0, "{side} arm: {far} vertices lie >12 cm from their dominant bone (worst {:.3} m at {})", worst_d.0, worst_d.1);
    }

    // Carry every source clip verbatim: the fit preserves bone ids, names and
    // hierarchy, so the channels stay valid as-is (copy_clip scales
    // translations, fixes the root's keys for the Ry180 facing flip, and
    // rewrites the channel skeleton id to the kept target id).
    let mut carried = 0usize;
    for a in &src.animations {
        let clip = t.carry_clip(&src_sk, a, sk_id);
        assert!(!clip.channels.is_empty(), "carried clip {} has no channels", a.name);
        assert!(clip.duration() > 0.1, "clip {} too short: {}", a.name, clip.duration());
        assert_eq!(clip.channels.len(), a.channels.len(), "clip {} must carry every channel", a.name);
        println!("CLIP {} channels={} dur={:.2}", a.name, clip.channels.len(), clip.duration());
        scene.animations.push(clip);
        carried += 1;
    }
    assert!(carried >= 8, "expected the 8 muscle clips, carried {carried}");
    // No clip may point at a bone the skeleton does not have.
    for a in &scene.animations {
        for c in &a.channels {
            if let bw_ir::AnimTarget::Bone { skeleton, bone_id } = c.target {
                let sk = scene.skeleton(skeleton).unwrap_or_else(|| panic!("clip {} targets missing skeleton {skeleton}", a.name));
                assert!(sk.index_of(bone_id).is_some(), "clip {} targets missing bone {bone_id}", a.name);
            }
        }
    }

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
    // shin_l / foot_l rotations: the source keys carried into the unmirrored
    // frames (parent re-framed by Mx = diag(-1,1,1): q -> Mx q Mx =
    // (x,-y,-z,w)), then turned into the aligned frames, q' = X_parent^-1 q
    // X_bone; nothing else (these were scrambled by the old humanoid-retarget
    // path).
    assert_eq!(t.axis_fix.len(), sk.bones.len(), "one axis turn per bone");
    let turned = t.axis_fix.iter().filter(|q| **q != bw_math::QUAT_IDENTITY).count();
    println!("AXES turned={turned}/{}", sk.bones.len());
    assert!(turned > 80, "the muscle rig's unrotated joints must be aligned, turned {turned}");
    for nm in ["shin_l", "foot_l", "thigh_l", "upper_arm_r", "hand_l"] {
        let id = bone_id(nm);
        let i = sk.index_of(id).unwrap();
        let xi = t.axis_fix[i];
        let xp = t.axis_fix[sk.bones[i].parent_index as usize];
        let (s, o) = (chan(src_push, id, AnimPath::Rotation), chan(out_push, id, AnimPath::Rotation));
        assert_eq!(s.len(), o.len(), "{nm} key count");
        for (k, (sq, oq)) in s.chunks(4).zip(o.chunks(4)).enumerate() {
            let p = sk.bones[i].parent_index as usize;
            let q = if t.unmirrored[p] { [sq[0] as f64, -sq[1] as f64, -sq[2] as f64, sq[3] as f64] } else { [sq[0] as f64, sq[1] as f64, sq[2] as f64, sq[3] as f64] };
            let want = bw_math::quat_mul(bw_math::quat_mul(bw_math::quat_conj(xp), q), xi);
            let got = [oq[0] as f64, oq[1] as f64, oq[2] as f64, oq[3] as f64];
            let dot = (0..4).map(|j| want[j] * got[j]).sum::<f64>().abs();
            assert!(dot > 1.0 - 1e-6, "{nm} key {k}: {got:?} != X_p^-1 q X {want:?}");
        }
    }
    // Every main bone's +Y now runs to the child it continues into, so the
    // skinner's head->tail segments lie along the limbs.
    {
        let w = sk.world_rest_matrices();
        for (bone, child) in [("upper_arm_l", "forearm_l"), ("radius_r", "hand_r"), ("thigh_l", "shin_l"), ("shin_r", "foot_r"), ("spine_02", "spine_03")] {
            let (i, c) = (sk.bones.iter().position(|b| b.name == bone).unwrap(), sk.bones.iter().position(|b| b.name == child).unwrap());
            let h = bw_math::mat4_transform_point(&w[i], [0.0; 3]);
            let tail = bw_math::mat4_transform_point(&w[i], [0.0, sk.bones[i].length, 0.0]);
            let ch = bw_math::mat4_transform_point(&w[c], [0.0; 3]);
            // The feet snap moves the ankle after the alignment: allow 6 cm.
            let tol = if child.starts_with("foot") { 0.06 } else { 1e-6 };
            assert!(bw_math::length(bw_math::sub(tail, ch)) < tol, "{bone} tail {tail:?} must reach {child} head {ch:?} (head {h:?})");
        }
    }
    // root translation: scaled; with a Z-mirror (opposite facing) Z negates.
    let zs: f32 = if t.flipped { -1.0 } else { 1.0 };
    let root_id = bone_id("root");
    let (rs, ro) = (chan(src_push, root_id, AnimPath::Translation), chan(out_push, root_id, AnimPath::Translation));
    assert_eq!(rs.len(), ro.len(), "root translation key count");
    for k in 0..rs.len() / 3 {
        let (s, o) = (&rs[k * 3..k * 3 + 3], &ro[k * 3..k * 3 + 3]);
        assert!((o[0] - (s[0] * t.scale as f32)).abs() < 1e-4, "root t x key {k}: {} vs {}", o[0], s[0] * t.scale as f32);
        assert!((o[1] - (s[1] * t.scale as f32)).abs() < 1e-4, "root t y key {k}");
        assert!((o[2] - (zs * s[2] * t.scale as f32)).abs() < 1e-4, "root t z key {k}");
    }
    println!("CLIP KEYS verbatim rotations + scaled root translation verified on push_up");

    // Carry the muscle rig's attribution into the exported asset.
    if let Some(v) = src.extensions.data.get("gltf:asset") {
        scene.extensions.data.insert("gltf:asset".into(), v.clone());
    }

    {
        // The conform is rigid and moves rest and bind together.
        let s0 = &scene.skeletons[0];
        let (rw, bw) = (s0.world_rest_matrices(), s0.world_bind_matrices());
        let d = rw.iter().zip(&bw).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs())).fold(0.0, f64::max);
        assert!(d < 1e-12, "in-memory rest and bind worlds differ by {d:.2e}");
        for b in &s0.bones {
            for (k, v) in [b.rest_local.s[0].abs(), b.rest_local.s[1], b.rest_local.s[2]].into_iter().enumerate() {
                assert!((v - 1.0).abs() < 1e-9, "{} rest scale[{k}] = {v}: the conform must stay rigid", b.name);
            }
        }
    }
    // Soft tissue (ADR-0082): breast, glute and belly jiggle bones with
    // springs, baked into every clip (BW_NO_SOFT=1 leaves them out).
    if std::env::var_os("BW_NO_SOFT").is_none() {
        let soft = bw_skinning::soft_tissue::add_soft_tissue(&mut scene, sk_id, &Default::default()).unwrap();
        for b in &soft.bones {
            println!("SOFT {} <- {} head {:.4?} tail {:.4?} radius {:.4?} verts {}", b.name, b.parent, b.head, b.tail, b.radius, b.vertices);
        }
        assert_eq!(soft.bones.len(), 5, "two breasts, two glutes, a belly");
        for m in &scene.meshes {
            let skin = m.skin.as_ref().unwrap();
            assert_eq!(skin.inverse_bind_matrices.len(), scene.skeletons[0].bones.len());
            assert!(skin.influences_per_vertex.iter().all(|v| v.len() <= 4 && (v.iter().map(|x| x.weight).sum::<f32>() - 1.0).abs() < 1e-3));
        }
        let bakes = bw_dynamics::bake_springs(&mut scene, 30.0).unwrap();
        println!("SOFT baked {:?}", bakes.iter().map(|b| (b.bones, b.keys)).collect::<Vec<_>>());
    }    let out_path = std::path::Path::new(OUT);
    std::fs::create_dir_all(out_path.parent().unwrap()).unwrap();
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

    // VRM naming: the new bones carry VRM humanoid names, in the VRM order,
    // and they survive the GLB.
    println!("HUMANOID written={} missing={:?} {:?}", t.humanoid.written, t.humanoid.missing_required, t.humanoid.mapped);
    assert!(t.humanoid.missing_required.is_empty(), "VRM-required bones unmapped: {:?}", t.humanoid.missing_required);
    for (h, b) in [
        ("hips", "pelvis"),
        ("spine", "spine_01"),
        ("chest", "spine_03"),
        ("upperChest", "spine_05"),
        ("neck", "neck_01"),
        ("head", "head"),
        ("leftShoulder", "shoulder_l"),
        ("rightShoulder", "shoulder_r"),
        ("leftUpperArm", "upper_arm_l"),
        ("leftLowerArm", "forearm_l"),
        ("leftHand", "hand_l"),
        ("rightHand", "hand_r"),
        ("leftUpperLeg", "thigh_l"),
        ("rightLowerLeg", "shin_r"),
        ("leftFoot", "foot_l"),
        ("rightToes", "toes_r"),
        ("leftThumbMetacarpal", "thumb_01_l"),
        ("rightLittleDistal", "little_03_r"),
        ("leftIndexIntermediate", "index_02_l"),
    ] {
        assert_eq!(t.humanoid.mapped.get(h).map(String::as_str), Some(b), "humanoid {h}");
    }
    assert_eq!(t.humanoid.mapped.len(), 22 + 2 * 15, "body, toes, shoulders and 15 finger bones a side: {:?}", t.humanoid.mapped);
    let back_h: std::collections::BTreeMap<String, String> =
        back.skeletons[0].bones.iter().filter_map(|b| b.standard_map.get("humanoid").map(|h| (h.clone(), b.name.clone()))).collect();
    assert_eq!(back_h, t.humanoid.mapped, "humanoid names must survive the GLB");

    // .vrm export through the real exporter: no errors, every required bone
    // on the expected node, no facing / T-pose / hierarchy complaints.
    let vrm_path = out_path.with_extension("vrm");
    let meta = serde_json::json!({ "meta": {
        "name": "female muscle transplant (run 18 test)",
        "authors": ["Bonewrite test harness"],
        "licenseUrl": "https://creativecommons.org/licenses/by/4.0/",
        "copyrightInformation": "human-muscle-rig (c) 2026 Robin Neubauer, CC BY 4.0; BodyParts3D (c) DBCLS, CC BY-SA 2.1 JP",
    }});
    let vx = r.export(&scene, &vrm_path, OpOptions { options_json: Some(meta.to_string()), ..OpOptions::default() }).unwrap_or_else(|e| panic!("vrm export failed: {e:?}"));
    let vtext = vx.report.to_text();
    println!("VRM_EXPORT {}", vtext.lines().filter(|l| l.contains("VRM")).collect::<Vec<_>>().join(" | "));
    assert!(!vx.report.has_errors(), "{vtext}");
    for bad in ["VRM_HUMANOID", "VRM_NOT_FACING", "VRM_NOT_T_POSE", "VRM_FEET_NOT_ON_GROUND"] {
        assert!(vx.report.entries.iter().all(|e| !e.code.starts_with(bad)), "{bad}: {vtext}");
    }
    let bytes = std::fs::read(&vrm_path).unwrap();
    let jlen = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let root: serde_json::Value = serde_json::from_slice(&bytes[20..20 + jlen]).unwrap();
    let hb = root["extensions"]["VRMC_vrm"]["humanoid"]["humanBones"].as_object().expect("VRMC_vrm humanBones");
    let node_name = |h: &str| hb.get(h).and_then(|v| v["node"].as_u64()).map(|n| root["nodes"][n as usize]["name"].as_str().unwrap_or("").to_string());
    for (h, b) in &t.humanoid.mapped {
        assert_eq!(node_name(h).as_deref(), Some(b.as_str()), "VRM humanBones.{h}");
    }
    assert_eq!(hb.len(), t.humanoid.mapped.len());
    let vraw = String::from_utf8_lossy(&bytes);
    assert!(vraw.contains("Robin Neubauer") && vraw.contains("BodyParts3D"), "attribution missing from the .vrm");

    // Studio path proof: Bonewrite's reader reconstructs bind_world = inv(file
    // IBM) and rest_local = node TRS. With rest == bind in the transplant, the
    // re-imported skeleton must have rest_world == bind_world for every bone,
    // i.e. the rest-pose skin deform Bonewrite/Studio applies is the identity.
    // (Blender's importer instead strips the root's rest flip (Ry180 + negative
    // X scale from the Z-mirror decomposition) as bone roll, which is a
    // pre-existing Bonewrite->Blender artifact: the un-transplanted run-14 rig
    // shows the same chest sag.)
    let bsk = &back.skeletons[0];
    for b in &bsk.bones {
        let o = scene.skeletons[0].bones.iter().find(|x| x.name == b.name).unwrap();
        let dt = bw_math::length(bw_math::sub(o.rest_local.t, b.rest_local.t));
        let dr = bw_math::quat_angle(bw_math::quat_mul(bw_math::quat_conj(o.rest_local.r), b.rest_local.r));
        let dbt = bw_math::length(bw_math::sub(o.bind_local.t, b.bind_local.t));
        // The writer's IBM fixed-point loop once ratcheted fingertip binds 3e-5
        // away (run 18): rest and bind must both survive the file to 1e-6.
        assert!(dt < 1e-6 && dr < 1e-5 && dbt < 1e-6, "{} drifts through the GLB: rest dt={dt:.2e} dr={dr:.2e} bind dt={dbt:.2e}", b.name);
    }
    let rw = bsk.world_rest_matrices();
    let bw = bsk.world_bind_matrices();
    let mut max_rest_bind = 0f64;
    let mut worst_bone = String::new();
    for (bi, (r, b)) in rw.iter().zip(bw.iter()).enumerate() {
        for i in 0..16 {
            if (r[i] - b[i]).abs() > max_rest_bind {
                max_rest_bind = (r[i] - b[i]).abs();
                worst_bone = format!("{} [{i}] rest {:.7} bind {:.7}", bsk.bones[bi].name, r[i], b[i]);
            }
        }
    }
    println!("REST_VS_BIND max_abs_diff={max_rest_bind:.2e} at {worst_bone}");
    assert!(max_rest_bind < 1e-6, "re-imported rest_world must equal bind_world (identity Studio rest deform), max diff {max_rest_bind}");
    println!("DONE size={}", std::fs::metadata(out_path).unwrap().len());
}

/// 3x3 linear part of `a * b^-1` (column-major), i.e. the world-space change
/// that takes pose `b` to pose `a`.
fn delta3(a: &bw_math::Mat4, b: &bw_math::Mat4) -> [f64; 9] {
    let d = bw_math::mat4_mul(a, &bw_math::mat4_inverse(b).expect("invertible bone world"));
    [d[0], d[1], d[2], d[4], d[5], d[6], d[8], d[9], d[10]]
}

/// Triangle-edge growth of every skinned mesh of `sc` over `clip` at `times`
/// against rest (Studio's linear blend skinning).
struct Growth {
    edges: usize,
    over: [usize; 3], // grew by > GROWTH_LIMITS x the model's size
    worst: Vec<(f32, String)>,
}

/// 0.5 / 1.5 / 2.5 % of the model's size (about 1 / 3 / 5 cm on a 1.9 m
/// body), so bodies of any size compare.
const GROWTH_LIMITS: [f32; 3] = [0.005, 0.015, 0.025];

/// Largest rest bounding-box extent of all of `sc`'s meshes.
fn scene_size(sc: &IrScene) -> f32 {
    let all: Vec<[f32; 3]> = sc.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
    bw_skinning::transplant_bind::model_size(&all) as f32
}

fn edge_growth(sc: &IrScene, clip: &bw_ir::IrAnimationClip, times: &[f32]) -> Growth {
    let size = scene_size(sc);
    use bw_rig_engine::{Deformed, SkinCache, SkinMethod, deform_mesh_with, sample_clip};
    let sk = &sc.skeletons[0];
    let rest_pose = bw_rig_engine::ScenePose::rest(sc);
    let poses: Vec<(f32, bw_rig_engine::ScenePose)> = times.iter().map(|&t| (t, sample_clip(sc, clip, t).pose)).collect();
    let len = |p: &[[f32; 3]], a: u32, b: u32| {
        let (a, b) = (p[a as usize], p[b as usize]);
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    };
    let mut g = Growth { edges: 0, over: [0; 3], worst: Vec::new() };
    for (mi, m) in sc.meshes.iter().enumerate().filter(|(_, m)| m.skin.is_some()) {
        let skin = m.skin.as_ref().unwrap();
        let cache = SkinCache::new(skin, m.positions.len(), sk.bones.len());
        let (mut rest, mut cur) = (Deformed::default(), Deformed::default());
        deform_mesh_with(sc, mi, &rest_pose, None, Some(&cache), SkinMethod::Linear, &mut rest);
        let top = |v: u32| {
            let w = &skin.influences_per_vertex[v as usize];
            let mut w: Vec<_> = w.iter().map(|x| (x.weight, sk.bones[x.bone_index as usize].name.as_str())).collect();
            w.sort_by(|a, b| b.0.total_cmp(&a.0));
            w.iter().take(3).map(|(x, n)| format!("{n}:{x:.2}")).collect::<Vec<_>>().join(",")
        };
        for (t, pose) in &poses {
            deform_mesh_with(sc, mi, pose, None, Some(&cache), SkinMethod::Linear, &mut cur);
            for tri in m.indices.as_chunks::<3>().0 {
                for (a, b, c) in [(tri[0], tri[1], tri[2]), (tri[1], tri[2], tri[0]), (tri[2], tri[0], tri[1])] {
                    let (l0, l1) = (len(&rest.positions, a, b), len(&cur.positions, a, b));
                    g.edges += 1;
                    let d = l1 - l0;
                    for (k, lim) in GROWTH_LIMITS.iter().enumerate() {
                        g.over[k] += (d > lim * size) as usize;
                    }
                    if d > GROWTH_LIMITS[1] * size && (g.worst.len() < 8 || d > g.worst[g.worst.len() - 1].0) {
                        let p = rest.positions[a as usize];
                        g.worst.push((d, format!("mesh {mi} t={t:.2} x{:.1} rest {l0:.4} (other sides {:.4} {:.4}) at ({:.2},{:.2},{:.2}) [{}] / [{}] v{a}/v{b}", l1 / l0.max(1e-9), len(&rest.positions, b, c), len(&rest.positions, c, a), p[0], p[1], p[2], top(a), top(b))));
                        g.worst.sort_by(|x, y| y.0.total_cmp(&x.0));
                        g.worst.truncate(8);
                    }
                }
            }
        }
    }
    g
}

/// Cracks between the 64k-vertex chunks: vertices that coincide at rest in
/// different meshes must stay together. Returns (pairs, worst gap, where).
fn seam_gaps(sc: &IrScene, clip: &bw_ir::IrAnimationClip, times: &[f32]) -> (usize, f32, String) {
    use bw_rig_engine::{Deformed, SkinCache, SkinMethod, deform_mesh_with, sample_clip};
    let sk = &sc.skeletons[0];
    let key = |p: [f32; 3]| [(p[0] * 1e4).round() as i64, (p[1] * 1e4).round() as i64, (p[2] * 1e4).round() as i64];
    let mut first: std::collections::HashMap<[i64; 3], (usize, usize)> = Default::default();
    let mut pairs: Vec<((usize, usize), (usize, usize))> = Vec::new();
    for (mi, m) in sc.meshes.iter().enumerate().filter(|(_, m)| m.skin.is_some()) {
        for (v, p) in m.positions.iter().enumerate() {
            match first.get(&key(*p)) {
                Some(&(m0, v0)) if m0 != mi => pairs.push(((m0, v0), (mi, v))),
                Some(_) => {}
                None => {
                    first.insert(key(*p), (mi, v));
                }
            }
        }
    }
    let (mut worst, mut at) = (0.0f32, String::new());
    for &t in times {
        let pose = sample_clip(sc, clip, t).pose;
        let def: Vec<Option<Vec<[f32; 3]>>> = sc
            .meshes
            .iter()
            .enumerate()
            .map(|(mi, m)| {
                m.skin.as_ref().map(|s| {
                    let mut d = Deformed::default();
                    deform_mesh_with(sc, mi, &pose, None, Some(&SkinCache::new(s, m.positions.len(), sk.bones.len())), SkinMethod::Linear, &mut d);
                    d.positions
                })
            })
            .collect();
        for &((m0, v0), (m1, v1)) in &pairs {
            let (a, b) = (def[m0].as_ref().unwrap()[v0], def[m1].as_ref().unwrap()[v1]);
            let d = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
            if d > worst {
                worst = d;
                let top = |m: usize, v: usize| {
                    let mut w: Vec<_> = sc.meshes[m].skin.as_ref().unwrap().influences_per_vertex[v].iter().map(|x| (x.weight, sk.bones[x.bone_index as usize].name.as_str())).collect();
                    w.sort_by(|a, b| b.0.total_cmp(&a.0));
                    w.iter().take(3).map(|(x, n)| format!("{n}:{x:.2}")).collect::<Vec<_>>().join(",")
                };
                let r = sc.meshes[m0].positions[v0];
                at = format!("t={t:.2} mesh {m0}/{m1} rest ({:.3},{:.3},{:.3}) [{}] / [{}]", r[0], r[1], r[2], top(m0, v0), top(m1, v1));
            }
        }
    }
    (pairs.len(), worst, at)
}

/// glTF/IR (Y-up) point from a Blender (Z-up) point: the importer maps
/// IR (x,y,z) -> Blender (x,-z,y).
fn from_blender(v: &[f64]) -> [f64; 3] {
    [v[0], v[2], -v[1]]
}

/// Studio's playback path, end to end on the run-18 GLB: import it the way
/// Studio does (`Registry::import`, fmt_gltf reader), play every clip, and
/// prove (1) no channel is dropped, (2) every bone's world motion is the
/// source muscle rig's motion seen through the Z-mirror, whatever the
/// conform / unmirror / axis alignment did to the rest frames, (3) the bones
/// and the deformed mesh equal Blender's glTF import of the same file at
/// squat f1 and f46 (dumped by probe_redump.py), and (4) the mesh does not
/// tear: no triangle edge grows more than the source rig's own body does
/// under its author's weights (scaled by the measured body sizes), and the
/// 64k-vertex chunk seams stay closed.
#[test]
fn studio_playback_matches_flipped_source() {
    use bw_rig_engine::{Deformed, SkinCache, SkinMethod, deform_mesh_with, sample_clip};
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let back: IrScene = r.import(std::path::Path::new(OUT), OpOptions::default()).unwrap().scene;
    let src: IrScene = r.import(&muscle_src(), OpOptions::default()).unwrap().scene;
    let (bsk, ssk) = (back.skeletons[0].clone(), src.skeletons[0].clone());
    let at = |sk: &bw_ir::IrSkeleton, n: &str| {
        sk.bones.iter().position(|b| b.name == n).unwrap_or_else(|| panic!("bone {n} is missing: {OUT} was built from another source than {:?} (set BW_MUSCLE_SRC to the one it was built from, or re-run muscle_transplant_run15 and probe_redump.py)", muscle_src()))
    };

    // (1) Studio plays every clip without dropping a channel.
    for clip in &back.animations {
        let d = clip.duration() as f32;
        for t in [0.0, d * 0.5, d] {
            let s = sample_clip(&back, clip, t);
            assert_eq!(s.skipped, 0, "clip {} t={t:.2}: Studio dropped {} channel(s)", clip.name, s.skipped);
        }
    }

    // (2) Motion == mirrored source motion. Ours is W_o(t) = G W_s(t) X_i
    // per bone (G = ground * Zmirror * scale, X_i the bone's frame fix), so
    // the change from t=0 is the source's change conjugated by Zmirror:
    // W_o(t) W_o(0)^-1 = Mz (W_s(t) W_s(0)^-1) Mz on the 3x3 part. Rest
    // offsets (conform, feet snap) cancel; only a wrong key would not.
    let squat = back.animations.iter().find(|a| a.name == "squat").expect("squat clip");
    let src_squat = src.animations.iter().find(|a| a.name == "squat").expect("source squat");
    // Soft-tissue jiggle bones (ADR-0082) are hers alone: baked spring keys
    // the source has no counterpart for.
    let soft: Vec<bool> = bsk.bones.iter().map(|b| b.semantic_tags.iter().any(|t| t == bw_skinning::soft_tissue::SOFT_TISSUE_TAG)).collect();
    let soft_channels = squat.channels.iter().filter(|c| matches!(c.target, bw_ir::AnimTarget::Bone { bone_id, .. } if bsk.index_of(bone_id).is_some_and(|i| soft[i]))).count();
    if std::env::var_os("BW_NO_SOFT").is_none() {
        assert_eq!(soft.iter().filter(|s| **s).count(), 5, "the soft-tissue bones and their tags survive the GLB");
    }
    assert_eq!(squat.channels.len() - soft_channels, src_squat.channels.len(), "squat channels must survive the round trip");
    let dur = squat.duration() as f32;
    let world = |sc: &IrScene, clip, sk, t| sample_clip(sc, clip, t).pose.skeletons[0].world(sk);
    let (o0, s0) = (world(&back, squat, &bsk, 0.0), world(&src, src_squat, &ssk, 0.0));
    // Facing, from the files alone: her feet (mesh) and both rigs' toes.
    let toe_z = |sk: &bw_ir::IrSkeleton, w: &[bw_math::Mat4]| {
        let (f, t) = (at(sk, "foot_l"), at(sk, "toes_l"));
        bw_math::mat4_transform_point(&w[t], [0.0, sk.bones[t].length, 0.0])[2] - bw_math::mat4_transform_point(&w[f], [0.0; 3])[2]
    };
    let (our_toes, src_toes) = (toe_z(&bsk, &o0), toe_z(&ssk, &s0));
    let all: Vec<[f32; 3]> = back.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
    let body = bw_rig_engine::target_facing(&all, bw_rig_engine::scene_mesh_bounds(&back).unwrap(), None);
    println!("FACING body {body:?} our toes dz={our_toes:.3} source toes dz={src_toes:.3}");
    assert_eq!(body.evidence, "mesh feet");
    assert_eq!(our_toes.signum(), body.sign, "the rig's toes must point the way her feet do");
    let mirrored = our_toes.signum() != src_toes.signum();
    let mz = if mirrored { [1.0, 1.0, -1.0] } else { [1.0, 1.0, 1.0] };
    for t in [dur * 0.25, dur * 0.5, dur] {
        let (ot, st) = (world(&back, squat, &bsk, t), world(&src, src_squat, &ssk, t));
        let mut worst = (0.0f64, String::new());
        for (i, b) in bsk.bones.iter().enumerate().filter(|(i, _)| !soft[*i]) {
            let j = at(&ssk, &b.name);
            let (dov, ds) = (delta3(&ot[i], &o0[i]), delta3(&st[j], &s0[j]));
            for c in 0..3 {
                for rr in 0..3 {
                    let e = (dov[c * 3 + rr] - mz[c] * mz[rr] * ds[c * 3 + rr]).abs();
                    if e > worst.0 {
                        worst = (e, b.name.clone());
                    }
                }
            }
        }
        println!("MOTION t={t:.2} worst {} {:.2e}", worst.1, worst.0);
        assert!(worst.0 < 1e-3, "t={t:.2}: {} moves differently from the mirrored source ({:.2e})", worst.1, worst.0);
        // Sides: source thigh_l / upper_arm_l sit at +X; the Z-mirror keeps
        // them there (the old Ry180 flip played the left leg on the right).
        for nm in ["thigh_l", "thigh_r", "upper_arm_l", "upper_arm_r", "hand_l", "hand_r"] {
            let ox = bw_math::mat4_transform_point(&ot[at(&bsk, nm)], [0.0; 3])[0];
            let sx = bw_math::mat4_transform_point(&st[at(&ssk, nm)], [0.0; 3])[0];
            assert!(ox * sx > 0.0 && (ox > 0.0) == nm.ends_with("_l"), "t={t:.2}: {nm} x={ox:.3} on the wrong side (source {sx:.3})");
        }
    }

    // (3) Blender ground truth. The squat strip starts at frame 1, so frame
    // f is clip time (f-1)/24 s.
    let bl = |kind: &str, tag: &str| -> serde_json::Value {
        let p = format!(r"H:\Temp\bw_rar\{kind}_blender_{tag}.json");
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {p} (run probe_redump.py on {OUT}): {e}"))).unwrap()
    };
    let num = |v: &serde_json::Value| v.as_f64().unwrap();
    let mi = back.meshes.iter().enumerate().filter(|(_, m)| m.skin.is_some()).max_by_key(|(_, m)| m.positions.len()).map(|(i, _)| i).expect("skinned mesh");
    let mesh = &back.meshes[mi];
    let cache = SkinCache::new(mesh.skin.as_ref().unwrap(), mesh.positions.len(), bsk.bones.len());
    let mut bl_object = String::new();
    for (frame, tag) in [(1u32, "f1"), (46, "f46")] {
        let t = (frame - 1) as f32 / 24.0;
        let pose = sample_clip(&back, squat, t).pose;
        let ow = pose.skeletons[0].world(&bsk);
        // Bone heads: Blender armature space -> world (matrix_world) -> IR.
        let bb = bl("bones", tag);
        let row = |m: &serde_json::Value, r: usize, c: usize| num(&m[r][c]);
        let aw = &bb["arm_matrix_world"];
        let mut worst = (0.0f64, String::new());
        for (i, b) in bsk.bones.iter().enumerate() {
            let m = &bb["bones"][&b.name]["matrix"];
            assert!(m.is_array(), "{tag}: Blender has no bone {}", b.name);
            let h: Vec<f64> = (0..3).map(|r| (0..3).map(|c| row(aw, r, c) * row(m, c, 3)).sum::<f64>() + row(aw, r, 3)).collect();
            let (e, g) = (from_blender(&h), bw_math::mat4_transform_point(&ow[i], [0.0; 3]));
            let d = ((e[0] - g[0]).powi(2) + (e[1] - g[1]).powi(2) + (e[2] - g[2]).powi(2)).sqrt();
            if d > worst.0 {
                worst = (d, b.name.clone());
            }
        }
        println!("BONES_VS_BLENDER {tag} worst {} {:.2e} m", worst.1, worst.0);
        assert!(worst.0 < 1e-3, "{tag}: bone {} head {:.4} m from Blender's", worst.1, worst.0);
        // Deformed mesh, vertex for vertex.
        let mut ours = Deformed::default();
        deform_mesh_with(&back, mi, &pose, None, Some(&cache), SkinMethod::Linear, &mut ours);
        let md = bl("mesh_deform", tag);
        let objs = md["meshes"].as_object().unwrap();
        if bl_object.is_empty() {
            // Blender names objects after nodes: pick the one with our vertex
            // count that agrees best at f1.
            let rms = |vs: &[serde_json::Value]| {
                let acc: f64 = vs.iter().zip(&ours.positions).map(|(v, p)| {
                    let e = from_blender(&v.as_array().unwrap().iter().map(num).collect::<Vec<_>>());
                    (0..3).map(|k| (e[k] - p[k] as f64).powi(2)).sum::<f64>()
                }).sum();
                (acc / vs.len() as f64).sqrt()
            };
            bl_object = objs
                .iter()
                .filter(|(_, o)| o["verts"].as_array().unwrap().len() == ours.positions.len())
                .min_by(|a, b| rms(a.1["verts"].as_array().unwrap()).total_cmp(&rms(b.1["verts"].as_array().unwrap())))
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| panic!("no Blender mesh with {} vertices", ours.positions.len()));
        }
        let verts = objs[&bl_object]["verts"].as_array().unwrap();
        assert_eq!(verts.len(), ours.positions.len());
        let mut wv = (0.0f64, 0usize);
        for (i, (v, p)) in verts.iter().zip(&ours.positions).enumerate() {
            let e = from_blender(&v.as_array().unwrap().iter().map(num).collect::<Vec<_>>());
            let d = (0..3).map(|k| (e[k] - p[k] as f64).powi(2)).sum::<f64>().sqrt();
            if d > wv.0 {
                wv = (d, i);
            }
        }
        println!("MESH_VS_BLENDER {tag} object={bl_object} worst vertex {} {:.2e} m", wv.1, wv.0);
        assert!(wv.0 < 2e-3, "{tag}: vertex {} is {:.4} m from Blender's deform - Studio and Blender disagree", wv.1, wv.0);
    }

    // (4) Tearing: no triangle edge may grow visibly during the squat (the
    // v1.11.1 explosion grew edges by metres; run 18 caught helper-weighted
    // elbows growing 18 cm), measured against the source rig's own body
    // under its author's weights, scaled by the two bodies' sizes (measured
    // from the models, never assumed). Every skinned mesh:
    // the glTF splits her body into 64k-vertex chunks, whose seams must not
    // crack either.
    let times: Vec<f32> = [0.25, 0.5, 0.75, 1.0].iter().map(|f| dur * f).collect();
    let ours = edge_growth(&back, squat, &times);
    let base = edge_growth(&src, src_squat, &times);
    let rate = |g: &Growth, k: usize| g.over[k] as f64 * 1e6 / g.edges.max(1) as f64;
    for (name, g) in [("ours", &ours), ("source", &base)] {
        println!("GROWTH {name}: edges={} >0.5%={} ({:.0} ppm) >1.5%={} ({:.0} ppm) >2.5%={} ({:.0} ppm)", g.edges, g.over[0], rate(g, 0), g.over[1], rate(g, 1), g.over[2], rate(g, 2));
        for (d, w) in g.worst.iter().take(if std::env::var_os("BW_STRETCH_DIAG").is_some() { 8 } else { 3 }) {
            println!("  GROW {name} +{d:.3} m {w}");
        }
    }
    let worst = |g: &Growth| g.worst.first().map_or(0.0, |w| w.0);
    let (seam_pairs, seam_gap, seam_at) = seam_gaps(&back, squat, &times);
    println!("SEAMS pairs={seam_pairs} worst gap {seam_gap:.4} m {seam_at}");
    assert!(seam_pairs > 1000, "her body chunks share seam vertices ({seam_pairs})");
    let (size, src_size) = (scene_size(&back), scene_size(&src));
    let scale = size / src_size;
    println!("SIZES ours={size:.3} source={src_size:.3} ratio={scale:.4}");
    assert!(size > 0.0 && src_size > 0.0);
    assert!(seam_gap < 0.0025 * size, "the chunk seam cracks open by {seam_gap:.4} at {seam_at} (limit 0.25 % of {size:.3})");
    // No worse than the author's own rig on its own body, scaled to hers.
    assert!(
        worst(&ours) <= worst(&base) * scale + 0.005 * size,
        "worst edge growth {:.3} vs the source's {:.3} (x{scale:.3}, +0.5 % of {size:.3}): {:?}",
        worst(&ours),
        worst(&base),
        ours.worst.first()
    );
    assert!(rate(&ours, 1) <= rate(&base, 1) + 50.0, ">1.5 % growth at {:.0} ppm vs the source's {:.0} ppm", rate(&ours, 1), rate(&base, 1));
}
