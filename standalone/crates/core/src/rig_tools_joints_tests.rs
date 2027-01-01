//! Joint tests (ADR-0083): which bone ends form a joint, and moving a
//! joint moves all of them and nothing else, at several sizes.

use super::*;

const SK: SkeletonId = 1;

fn empty() -> IrScene {
    IrScene { skeletons: vec![IrSkeleton { id: SK, name: "rig".into(), bones: vec![], root_count: 0 }], ..Default::default() }
}

/// Apply, check the inverse restores the scene exactly, re-apply.
fn run(s: &mut IrScene, out: Result<ToolOutput, CmdError>) -> ToolOutput {
    let out = out.unwrap_or_else(|e| panic!("{e}"));
    let before = s.clone();
    let inv = out.cmd.clone().apply(s).unwrap();
    let after = s.clone();
    inv.apply(s).unwrap();
    assert_eq!(*s, before, "undo restores exactly");
    out.cmd.clone().apply(s).unwrap();
    assert_eq!(*s, after);
    out
}

fn id(s: &IrScene, name: &str) -> u32 {
    s.skeleton(SK).unwrap().bones.iter().find(|b| b.name == name).unwrap_or_else(|| panic!("no {name}")).id
}
fn ends(s: &IrScene, name: &str) -> (Vec3, Vec3) {
    let b = id(s, name);
    (end_position(s, SK, BoneEnd::head(b)).unwrap(), end_position(s, SK, BoneEnd::tail(b)).unwrap())
}
fn parent(s: &IrScene, name: &str) -> Option<String> {
    let sk = s.skeleton(SK).unwrap();
    let b = &sk.bones[sk.index_of(id(s, name)).unwrap()];
    usize::try_from(b.parent_index).ok().map(|p| sk.bones[p].name.clone())
}
fn near(a: Vec3, b: Vec3, k: f64) -> bool {
    length(sub(a, b)) <= 1e-9 * k.max(1.0)
}
fn sc(p: Vec3, k: f64) -> Vec3 {
    scale(p, k)
}

/// Spine with a neck and two clavicles starting at its tail, a left arm
/// chain, a bone hanging off mid-spine, and an unrelated root bone whose
/// head sits exactly on the left elbow. All sizes × `k`.
fn body(k: f64) -> IrScene {
    let mut s = empty();
    let add = |s: &mut IrScene, p: Option<&str>, n: &str, h: Vec3, t: Vec3| {
        let pid = p.map(|p| id(s, p));
        let out = add_bone(s, SK, pid, n, sc(h, k), sc(t, k));
        run(s, out);
    };
    add(&mut s, None, "spine", [0.0; 3], [0.0, 1.0, 0.0]);
    add(&mut s, Some("spine"), "neck", [0.0, 1.0, 0.0], [0.0, 1.2, 0.0]);
    add(&mut s, Some("spine"), "clav_l", [0.0, 1.0, 0.0], [0.2, 1.0, 0.0]);
    add(&mut s, Some("spine"), "clav_r", [0.0, 1.0, 0.0], [-0.2, 1.0, 0.0]);
    add(&mut s, Some("spine"), "belly", [0.0, 0.5, 0.0], [0.0, 0.5, 0.2]);
    add(&mut s, Some("clav_l"), "upper_l", [0.2, 1.0, 0.0], [0.5, 1.0, 0.0]);
    add(&mut s, Some("upper_l"), "fore_l", [0.5, 1.0, 0.0], [0.8, 1.0, 0.1]);
    add(&mut s, Some("fore_l"), "hand_l", [0.8, 1.0, 0.1], [0.9, 1.0, 0.1]);
    add(&mut s, None, "pec", [0.5, 1.0, 0.0], [0.5, 0.9, 0.0]);
    s
}

const NAMES: [&str; 9] = ["spine", "neck", "clav_l", "clav_r", "belly", "upper_l", "fore_l", "hand_l", "pec"];

fn snapshot(s: &IrScene) -> Vec<(Vec3, Vec3, Option<String>)> {
    NAMES.iter().map(|n| (ends(s, n).0, ends(s, n).1, parent(s, n))).collect()
}

/// The bones whose ends `moved` lists changed; every other end and every
/// parent link is unchanged.
fn only_moved(before: &[(Vec3, Vec3, Option<String>)], s: &IrScene, moved: &[(&str, End)], k: f64) {
    for (i, n) in NAMES.iter().enumerate() {
        let (h, t) = ends(s, n);
        assert_eq!(parent(s, n), before[i].2, "{n}: hierarchy unchanged");
        if !moved.contains(&(n, End::Head)) {
            assert!(near(h, before[i].0, k), "{n} head moved: {:?} -> {h:?}", before[i].0);
        }
        if !moved.contains(&(n, End::Tail)) {
            assert!(near(t, before[i].1, k), "{n} tail moved: {:?} -> {t:?}", before[i].1);
        }
    }
}

#[test]
fn an_elbow_is_the_upper_arm_tail_and_the_forearm_head_only() {
    for k in [0.01, 1.0, 100.0] {
        let mut s = body(k);
        let (up, fore) = (id(&s, "upper_l"), id(&s, "fore_l"));
        let m = joint_members(&s, SK, BoneEnd::tail(up)).unwrap();
        assert_eq!(m, vec![BoneEnd::tail(up), BoneEnd::head(fore)], "k {k}: the unrelated 'pec' on the elbow does not join");
        // The same joint, found from the other end.
        assert_eq!(joint_members(&s, SK, BoneEnd::head(fore)).unwrap(), m);
        let before = snapshot(&s);
        let to = sc([0.5, 1.0, -0.2], k);
        let out = move_joint(&s, SK, BoneEnd::head(fore), to);
        run(&mut s, out);
        assert!(near(ends(&s, "upper_l").1, to, k) && near(ends(&s, "fore_l").0, to, k), "k {k}: both ends follow");
        only_moved(&before, &s, &[("upper_l", End::Tail), ("fore_l", End::Head)], k);
        // Lengths re-measured: still exactly head-to-tail.
        let sk = s.skeleton(SK).unwrap();
        for n in ["upper_l", "fore_l"] {
            let (h, t) = ends(&s, n);
            let b = &sk.bones[sk.index_of(id(&s, n)).unwrap()];
            assert!((b.length - length(sub(t, h))).abs() < 1e-9 * k.max(1.0), "{n} length {}", b.length);
        }
    }
}

#[test]
fn a_branching_joint_moves_every_bone_that_starts_or_ends_there() {
    for k in [0.05, 1.0, 20.0] {
        let mut s = body(k);
        let m = joint_members(&s, SK, BoneEnd::head(id(&s, "clav_r"))).unwrap();
        let mut want = vec![BoneEnd::tail(id(&s, "spine")), BoneEnd::head(id(&s, "neck")), BoneEnd::head(id(&s, "clav_l")), BoneEnd::head(id(&s, "clav_r"))];
        want.sort();
        assert_eq!(m, want, "k {k}: the mid-spine 'belly' is not part of the chest joint");
        let before = snapshot(&s);
        let to = sc([0.02, 1.05, 0.04], k);
        let out = move_joint(&s, SK, BoneEnd::tail(id(&s, "spine")), to);
        run(&mut s, out);
        for (n, end) in [("spine", End::Tail), ("neck", End::Head), ("clav_l", End::Head), ("clav_r", End::Head)] {
            let p = if end == End::Head { ends(&s, n).0 } else { ends(&s, n).1 };
            assert!(near(p, to, k), "k {k}: {n} {end:?} at {p:?}");
        }
        only_moved(&before, &s, &[("spine", End::Tail), ("neck", End::Head), ("clav_l", End::Head), ("clav_r", End::Head)], k);
    }
}

#[test]
fn ends_a_little_apart_are_separate_joints() {
    for k in [0.01, 1.0, 100.0] {
        let mut s = body(k);
        let up = id(&s, "upper_l");
        let hand = id(&s, "hand_l");
        // 1 % of the forearm off: no longer the wrist joint.
        let out = move_head(&s, SK, hand, sc([0.803, 1.0, 0.1], k));
        run(&mut s, out);
        assert_eq!(joint_members(&s, SK, BoneEnd::head(hand)).unwrap(), vec![BoneEnd::head(hand)], "k {k}");
        // 0.01 % off still joins (float noise from imports).
        let out = move_head(&s, SK, hand, sc([0.80003, 1.0, 0.1], k));
        run(&mut s, out);
        assert_eq!(joint_members(&s, SK, BoneEnd::head(hand)).unwrap().len(), 2, "k {k}");
        assert_eq!(joint_members(&s, SK, BoneEnd::head(up)).unwrap().len(), 2, "k {k}: shoulder = clavicle tail + upper arm head");
    }
}

#[test]
fn a_root_head_moves_alone_and_keeps_its_tail_and_children() {
    let mut s = body(1.0);
    let spine = id(&s, "spine");
    assert_eq!(joint_members(&s, SK, BoneEnd::head(spine)).unwrap(), vec![BoneEnd::head(spine)]);
    let before = snapshot(&s);
    let out = move_joint(&s, SK, BoneEnd::head(spine), [0.0, 0.1, 0.05]);
    run(&mut s, out);
    assert!(near(ends(&s, "spine").0, [0.0, 0.1, 0.05], 1.0));
    only_moved(&before, &s, &[("spine", End::Head)], 1.0);
    // A head dragged onto its own tail is refused, the scene untouched.
    let err = move_joint(&s, SK, BoneEnd::head(id(&s, "hand_l")), ends(&s, "hand_l").1).unwrap_err();
    assert_eq!(err.code, "BONE_ZERO_LENGTH");
    assert!(move_joint(&s, SK, BoneEnd::head(spine), [f64::NAN, 0.0, 0.0]).is_err());
}

#[test]
fn a_drawn_bone_ending_on_a_root_adopts_it() {
    let mut s = body(1.0);
    let before = snapshot(&s);
    let fore = id(&s, "fore_l");
    // From the elbow's unrelated neighbour 'pec' is a root: drawing from the
    // hand's tail to pec's head connects them.
    let (_, hand_tail) = ends(&s, "hand_l");
    let pec_head = ends(&s, "pec").0;
    let out = draw_bone(&s, SK, Some(id(&s, "hand_l")), "link", hand_tail, pec_head, Some(id(&s, "pec")));
    let out = run(&mut s, out);
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert_eq!(parent(&s, "link").as_deref(), Some("hand_l"));
    assert_eq!(parent(&s, "pec").as_deref(), Some("link"));
    assert!(near(ends(&s, "pec").0, before[8].0, 1.0) && near(ends(&s, "pec").1, before[8].1, 1.0), "pec kept in place");
    let link = id(&s, "link");
    let mut want = vec![BoneEnd::tail(link), BoneEnd::head(id(&s, "pec"))];
    want.sort();
    assert_eq!(joint_members(&s, SK, BoneEnd::tail(link)).unwrap(), want);
    // Ending on a bone that already has a parent only places the tail.
    let out = draw_bone(&s, SK, None, "free", [1.0, 0.0, 0.0], ends(&s, "fore_l").0, Some(fore));
    let out = run(&mut s, out);
    assert_eq!(parent(&s, "fore_l").as_deref(), Some("upper_l"));
    assert!(out.notes.iter().any(|n| n.contains("already has a parent")), "{:?}", out.notes);
    // Ending on an ancestor would make a loop: refused with a note.
    let spine = id(&s, "spine");
    let out = draw_bone(&s, SK, Some(id(&s, "neck")), "loop", [0.0, 1.2, 0.0], [0.0, 0.0, 0.0], Some(spine));
    let out = run(&mut s, out);
    assert_eq!(parent(&s, "spine"), None);
    assert!(out.notes.iter().any(|n| n.contains("above the new bone")), "{:?}", out.notes);
}

#[test]
fn a_stroke_resamples_to_equal_bones() {
    let path = [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.5], [0.0, 1.0, 1.0]];
    let p = resample_path(&path, 4).unwrap();
    let want = [[0.0, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.5], [0.0, 1.0, 1.0]];
    assert_eq!(p.len(), 5);
    for (a, b) in p.iter().zip(want) {
        assert!(near(*a, b, 1.0), "{a:?} vs {b:?}");
    }
    let p = resample_path(&path, 3).unwrap();
    for w in p.windows(2) {
        // Arc length 2 / 3 each; the chord is shorter only across the corner.
        assert!(length(sub(w[1], w[0])) <= 2.0 / 3.0 + 1e-9);
    }
    assert!(near(p[3], [0.0, 1.0, 1.0], 1.0));
    assert!(resample_path(&path, 0).is_err());
    assert!(resample_path(&path[..1], 2).is_err());
    assert!(resample_path(&[[1.0; 3], [1.0; 3]], 2).is_err());
}
