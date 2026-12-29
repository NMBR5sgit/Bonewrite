//! Tests for the anatomical template's spec-driven extras: twist leaf
//! joints (3.2/4.1), patella half-angle driver (4.1), chest_volume helper
//! (2.3) and the heel pivot control (4.2).

mod common;

use bw_ir::IrScene;
use bw_templates::{LandmarkPositions, ParamValues};
use common::*;

fn anat() -> (IrScene, bw_templates::Generated) {
    let t = template("anatomical");
    let g = gen_new(&t, &ParamValues::default(), &LandmarkPositions::new());
    (applied(&IrScene::default(), &g), g)
}

fn parent_name(sk: &bw_ir::IrSkeleton, name: &str) -> String {
    let b = bone(sk, name);
    sk.bones[b.parent_index.max(0) as usize].name.clone()
}

fn lerp(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6 && (a[2] - b[2]).abs() < 1e-6
}

// ---- Section 3: twist leaf joints --------------------------------------------

#[test]
fn twist_leaves_exist_on_both_sides() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    for n in [
        "upperarm_twist_1.L", "upperarm_twist_2.L",
        "forearm_twist_1.L", "forearm_twist_2.L",
        "thigh_twist_1.L", "thigh_twist_2.L",
        "upperarm_twist_1.R", "upperarm_twist_2.R",
        "forearm_twist_1.R", "forearm_twist_2.R",
        "thigh_twist_1.R", "thigh_twist_2.R",
    ] {
        assert!(has(sk, n), "missing twist bone {n}");
    }
}

#[test]
fn twist_leaves_hang_at_their_fraction_and_run_to_the_next_joint() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    // upperarm: shoulder -> elbow; leaves at 1/3 and 2/3, tails at the elbow.
    let (uh, ut) = head_tail(&s, sk, "upperarm.L");
    let (elbow, _) = head_tail(&s, sk, "forearm.L"); // the forearm's head is the elbow joint
    let (h1, t1) = head_tail(&s, sk, "upperarm_twist_1.L");
    let (h2, _) = head_tail(&s, sk, "upperarm_twist_2.L");
    assert_eq!(parent_name(sk, "upperarm_twist_1.L"), "upperarm.L");
    assert_eq!(parent_name(sk, "upperarm_twist_2.L"), "upperarm.L");
    assert!(near(h1, lerp(uh, ut, 1.0 / 3.0)), "twist_1 head {h1:?} not at 1/3 of upperarm {uh:?}->{ut:?}");
    assert!(near(h2, lerp(uh, ut, 2.0 / 3.0)), "twist_2 head {h2:?} not at 2/3");
    assert!(near(t1, elbow), "twist_1 tail {t1:?} not at the elbow {elbow:?}");

    // thigh: hip -> knee.
    let (th, tt) = head_tail(&s, sk, "thigh.L");
    let (kh, _) = head_tail(&s, sk, "shin.L");
    let (thh, tht) = head_tail(&s, sk, "thigh_twist_1.L");
    let (th2h, _) = head_tail(&s, sk, "thigh_twist_2.L");
    assert_eq!(parent_name(sk, "thigh_twist_1.L"), "thigh.L");
    assert!(near(thh, lerp(th, tt, 1.0 / 3.0)), "thigh twist_1 head wrong");
    assert!(near(th2h, lerp(th, tt, 2.0 / 3.0)), "thigh twist_2 head wrong");
    assert!(near(tht, kh), "thigh twist tail not at the knee");

    // forearm: elbow -> wrist.
    let (fh, ft) = head_tail(&s, sk, "forearm.L");
    let (wh, _) = head_tail(&s, sk, "hand.L");
    let (fh1, ft1) = head_tail(&s, sk, "forearm_twist_1.L");
    assert_eq!(parent_name(sk, "forearm_twist_1.L"), "forearm.L");
    assert!(near(fh1, lerp(fh, ft, 1.0 / 3.0)), "forearm twist head wrong");
    assert!(near(ft1, wh), "forearm twist tail not at the wrist");
}

#[test]
fn mirrored_twists_mirror_their_heads() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    let (lh, _) = head_tail(&s, sk, "upperarm_twist_1.L");
    let (rh, _) = head_tail(&s, sk, "upperarm_twist_1.R");
    assert!(near(rh, [-lh[0], lh[1], lh[2]]), "mirrored twist head {rh:?} is not the reflection of {lh:?}");
    assert_eq!(sk.bones.iter().filter(|b| b.name.starts_with("upperarm_twist")).count(), 4);
}

// ---- Section 4: patella half-angle driver -----------------------------------

#[test]
fn patella_exists_on_both_sides_and_hangs_from_the_shin() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    for n in ["patella.L", "patella.R"] {
        assert!(has(sk, n), "missing {n}");
        assert_eq!(parent_name(sk, n), if n.ends_with(".L") { "shin.L" } else { "shin.R" }, "{n} is not parented to the shin");
    }
    // The patella sits at the knee joint, i.e. the head of the shin.
    let (kh, _) = head_tail(&s, sk, "shin.L");
    let (ph, pt) = head_tail(&s, sk, "patella.L");
    assert!(near(ph, kh), "patella head {ph:?} not at the knee {kh:?}");
    assert!(pt[2] < ph[2], "patella tail {pt:?} should be in front of the knee (lower z), got {ph:?}");
}

#[test]
fn patella_driver_is_half_angle_from_the_thigh() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    let pb = bone(sk, "patella.L").id;
    let con: Vec<_> = s.rig.constraints.iter().filter(|c| c.owner.bone == pb).collect();
    let driver = con.iter().find_map(|c| match &c.kind {
        bw_ir::ConstraintKind::Driver { source, channel, ratio, offset, .. } => Some((source, channel, ratio, offset)),
        _ => None,
    });
    let (source, channel, ratio, offset) = driver.expect("patella.L has no driver constraint: {con:#?}");
    // Source bone is the thigh (leg chain index 0).
    match source {
        bw_ir::DriverSource::Bone { bone, channel: sc, .. } => {
            assert_eq!(sk.bones[*bone as usize].name, "thigh.L");
            assert_eq!(sc, channel);
        }
        other => panic!("driver source is not a bone: {other:?}"),
    }
    assert_eq!(*channel, bw_ir::Channel::RotateX);
    assert!((*ratio - 0.5).abs() < 1e-9, "patella ratio should be 0.5, got {ratio}");
    assert!(offset.abs() < 1e-9);
}

// ---- Section 5: chest_volume helper -----------------------------------------

#[test]
fn chest_volume_hangs_from_t4_pointing_forward() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    assert!(has(sk, "chest_volume"), "missing chest_volume");
    assert_eq!(parent_name(sk, "chest_volume"), "T4");
    let (t4h, t4t) = head_tail(&s, sk, "T4");
    let (h, t) = head_tail(&s, sk, "chest_volume");
    // Head at the T4 tail (attach at segment tail).
    assert!(near(h, t4t), "chest_volume head {h:?} not at T4 tail {t4t:?}");
    // Tail in front of the chest: the model faces -z.
    assert!(t[2] < h[2], "chest_volume tail {t:?} should be in front (lower z) of head {h:?}");
    assert!((t[2] - h[2] + 0.08).abs() < 1e-6, "chest_volume length should be 0.08 m");
}

// ---- Section 6: heel pivot control ------------------------------------------

#[test]
fn heel_pivot_sits_behind_the_ankle_at_floor_level() {
    let (s, _) = anat();
    let sk = skeleton(&s, 0);
    for n in ["heel_pivot.L", "heel_pivot.R"] {
        assert!(has(sk, n), "missing {n}");
        assert_eq!(parent_name(sk, n), if n.ends_with(".L") { "foot.L" } else { "foot.R" }, "{n} is not parented to the foot");
    }
    // The pivot hangs from the ankle (the foot's head) and points back to
    // the heel: tail behind the head (the model faces -z, so behind = +z)
    // and at the heel's height.
    let (ah, _) = head_tail(&s, sk, "foot.L");
    let (h, t) = head_tail(&s, sk, "heel_pivot.L");
    assert!(near(h, ah), "heel_pivot head {h:?} not at the ankle {ah:?}");
    assert!(t[2] > h[2], "heel_pivot tail {t:?} should be behind the ankle {h:?} (+z)");
    assert!(t[1] <= h[1], "heel_pivot tail {t:?} should not rise above the ankle {h:?} (floor level)");
}