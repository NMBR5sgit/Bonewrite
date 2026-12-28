//! Fit skeleton to model (ADR-0073): a biped template skeleton, bound to
//! the test humanoid and saved as `.bwskel`, fitted to other meshes.

use std::collections::BTreeMap;

use bw_autorig::Limits;
use bw_autorig::fit_skeleton::{
    FitOptions, Fitted, ScaleMode, SourceBoundsFrom, SourceFacingFrom, TargetFacingFrom, default_landmarks, fit_after, fit_skeleton, joint_positions, skeleton_forward,
    source_facing,
};
use bw_autorig::testmesh::{TriMesh, humanoid, scene_of};
use bw_autorig::weights::{WeightSettings, propose_weights};
use bw_core::History;
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrScene, SkeletonId};
use bw_math::{Quat, Trs, Vec3, length, mat4_transform_point, quat_from_axis_angle, sub};
use bw_rig_engine::retarget::{RetargetOptions, retarget_clip};
use bw_templates::{LandmarkPositions, ParamValues, Target, builtin, generate};

/// Biped landmarks for the test humanoid (T-pose, 1.8 tall, faces +Z).
fn biped_landmarks() -> LandmarkPositions {
    [
        ("pelvis", [0.0, 0.95, 0.0]),
        ("chest", [0.0, 1.40, 0.0]),
        ("head_base", [0.0, 1.58, 0.0]),
        ("head_top", [0.0, 1.78, 0.0]),
        ("shoulder", [0.22, 1.42, 0.0]),
        ("elbow", [0.5, 1.42, 0.0]),
        ("wrist", [0.74, 1.42, 0.0]),
        ("hand_tip", [0.79, 1.42, 0.0]),
        ("hip", [0.1, 0.9, 0.0]),
        ("knee", [0.1, 0.5, 0.0]),
        ("ankle", [0.1, 0.08, 0.0]),
        ("ball", [0.1, 0.05, 0.14]),
        ("toe", [0.1, 0.05, 0.24]),
    ]
    .into_iter()
    .map(|(n, p)| (n.to_string(), p))
    .collect()
}

/// The test humanoid with a fitted biped bound to it. Returns the scene
/// and the skeleton id.
fn source_scene() -> (IrScene, SkeletonId) {
    rigged(humanoid(3), &biped_landmarks())
}

/// `mesh` with a biped fitted to `landmarks` and bound to it.
fn rigged(mesh: TriMesh, landmarks: &LandmarkPositions) -> (IrScene, SkeletonId) {
    let mut scene = scene_of(vec![mesh]);
    let biped = builtin().find("biped").expect("built-in biped").clone();
    let g = generate(&scene, &biped, &ParamValues::default(), landmarks, Target::NewSkeleton { name: "biped".into() }).expect("generates");
    g.cmd.apply(&mut scene).expect("applies");
    let w = propose_weights(&scene, &WeightSettings { mesh: Some(1), skeleton: Some(g.skeleton), ..WeightSettings::default() }, &Limits::default())
        .expect("weights");
    w.cmd.apply(&mut scene).expect("binds");
    (scene, g.skeleton)
}

fn bwskel() -> Vec<u8> {
    let (scene, id) = source_scene();
    bw_project::save_skeleton(&scene, id).expect("saves").0
}

/// As Studio's Save skeleton writes it: with the source facing (1.3).
fn bwskel_with_facing() -> Vec<u8> {
    let (scene, id) = source_scene();
    let f = source_facing(&scene, id, &Limits::default()).expect("reads").expect("the biped's toes give its facing");
    let saved = bw_project::SavedFacing { forward: f.forward, from: f.from, confidence: f.confidence, evidence: f.evidence };
    bw_project::save_skeleton_with_facing(&scene, id, Some(saved)).expect("saves").0
}

/// The humanoid turned `degrees` about +Y.
fn turned_target(degrees: f64) -> (IrScene, bw_math::Mat4) {
    let m = Trs { t: [0.0; 3], r: quat_from_axis_angle([0.0, 1.0, 0.0], degrees.to_radians()), s: [1.0; 3] }.to_mat4();
    (scene_of(vec![humanoid(3).transformed(&m)]), m)
}

fn source_bounds(bytes: &[u8]) -> Option<(Vec3, Vec3)> {
    bw_project::skeleton_source_bounds(bytes).expect("reads").map(|b| (b.min, b.max))
}

fn affine(s: Vec3, t: Vec3) -> impl Fn(Vec3) -> Vec3 {
    move |p| [p[0] * s[0] + t[0], p[1] * s[1] + t[1], p[2] * s[2] + t[2]]
}

/// The humanoid transformed by per-axis scale `s` then translation `t`.
fn target_scene(s: Vec3, t: Vec3) -> IrScene {
    let m = Trs { t, r: bw_math::QUAT_IDENTITY, s }.to_mat4();
    scene_of(vec![TriMesh::transformed(&humanoid(3), &m)])
}

fn fit_file(target: &IrScene, bytes: &[u8], opts: &FitOptions) -> Fitted {
    let (cmd, _) = bw_project::load_skeleton(target, bytes).expect("loads");
    fit_after(target, cmd, source_bounds(bytes), opts, &Limits::default()).expect("fits")
}

fn applied(scene: &IrScene, f: &Fitted) -> IrScene {
    let mut s = scene.clone();
    f.cmd.clone().apply(&mut s).expect("applies");
    s
}

fn joints(scene: &IrScene, id: SkeletonId) -> BTreeMap<String, Vec3> {
    joint_positions(scene, id).into_iter().collect()
}

#[test]
fn bwskel_carries_the_source_mesh_box() {
    let bytes = bwskel();
    let (lo, hi) = source_bounds(&bytes).expect("1.2 file has bounds");
    let mesh = humanoid(3);
    let b = bw_autorig::analysis::Bounds::of(mesh.positions.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]));
    assert!(length(sub(lo, b.min)) < 1e-6 && length(sub(hi, b.max)) < 1e-6, "{lo:?} {hi:?} vs {b:?}");
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["version"], "1.3");
    assert!(v.get("source_facing").is_none(), "plain save_skeleton stores no facing");
}

#[test]
fn source_facing_is_read_from_the_toes_and_saved() {
    let (scene, id) = source_scene();
    // The biped is generated with its toes at +Z, like the humanoid.
    let (f, how) = skeleton_forward(scene.skeleton(id).unwrap()).expect("toes");
    assert!(length(sub(f, [0.0, 0.0, 1.0])) < 1e-6, "{f:?} ({how})");
    let bytes = bwskel_with_facing();
    let saved = bw_project::skeleton_source_facing(&bytes).unwrap().expect("1.3 facing");
    assert!(length(sub(saved.forward, [0.0, 0.0, 1.0])) < 1e-6 && saved.from == "bones", "{saved:?}");
    // Not turned on an unturned copy.
    let f = fit_file(&target_scene([1.0; 3], [0.0; 3]), &bytes, &FitOptions { source_forward: Some(saved.forward), ..FitOptions::default() });
    assert_eq!(f.report.facing.source_from, SourceFacingFrom::File);
    assert_eq!(f.report.facing.target_from, TargetFacingFrom::Mesh);
    assert!(!f.report.facing.turned && f.report.turn_degrees.abs() < 1e-9, "{}", f.report.facing_summary());
}

/// Max joint distance of the fit of `bytes` onto the humanoid turned by
/// `degrees`, from the source joints turned the same way.
fn turned_error(bytes: &[u8], degrees: f64, opts: &FitOptions) -> (f64, Fitted) {
    let (target, m) = turned_target(degrees);
    let f = fit_file(&target, bytes, opts);
    let j = joints(&applied(&target, &f), f.report.skeleton);
    let (src, sid) = source_scene();
    let worst = joints(&src, sid).iter().map(|(n, p)| length(sub(j[n], mat4_transform_point(&m, *p)))).fold(0.0, f64::max);
    (worst, f)
}

#[test]
fn turned_copies_are_detected_without_forward() {
    let bytes = bwskel_with_facing();
    let saved = bw_project::skeleton_source_facing(&bytes).unwrap().map(|f| f.forward);
    for degrees in [90.0, 180.0, 270.0] {
        // With the saved facing (as Studio and the CLI pass it) and, for an
        // older file, from the bones alone.
        for (opts, from) in [
            (FitOptions { source_forward: saved, ..FitOptions::default() }, SourceFacingFrom::File),
            (FitOptions::default(), SourceFacingFrom::Bones),
        ] {
            let (worst, f) = turned_error(&bytes, degrees, &opts);
            let r = &f.report;
            eprintln!("turned {degrees}° ({from:?}): max joint error {worst:.3e} m; {}", r.facing_summary());
            assert!(worst < 1e-4, "{degrees}°: {worst}");
            assert_eq!(r.facing.source_from, from);
            assert_eq!(r.facing.target_from, TargetFacingFrom::Mesh);
            assert!(r.facing.turned && r.facing.confidence >= bw_autorig::facing::FACING_CONFIDENT, "{}", r.facing_summary());
            let d = (r.turn_degrees - degrees).rem_euclid(360.0);
            assert!(d.min(360.0 - d) < 1e-6, "{degrees}° turned {}", r.turn_degrees);
            assert!(r.projected.is_empty() && r.outside.is_empty(), "{:?} {:?}", r.projected, r.outside);
        }
    }
}

#[test]
fn unclear_facing_is_reported_and_not_turned() {
    let bytes = bwskel_with_facing();
    let saved = bw_project::skeleton_source_facing(&bytes).unwrap().map(|f| f.forward);
    let opts = FitOptions { source_forward: saved, ..FitOptions::default() };
    // Chiral clutter (no mirror plane) and an upright cylinder (mirrored
    // about every vertical plane): neither tells a front.
    for (name, mesh) in [("asymmetric", bw_autorig::testmesh::asymmetric()), ("cylinder", TriMesh::tube([0.0; 3], [0.0, 1.8, 0.0], 0.3, 12, 24))] {
        let target = scene_of(vec![mesh]);
        let f = fit_file(&target, &bytes, &opts);
        let r = &f.report;
        eprintln!("{name}: {}; {:?}", r.facing_summary(), r.assumptions);
        assert!(r.facing.confidence < bw_autorig::facing::FACING_CONFIDENT, "{name}: {}", r.facing.confidence);
        assert_eq!(r.facing.target_from, TargetFacingFrom::Unclear);
        assert!(!r.facing.turned && r.turn_degrees == 0.0, "{name}");
        assert!(r.assumptions.iter().any(|a| a.contains("facing is unclear")), "{name}: {:?}", r.assumptions);
    }
}

#[test]
fn forward_and_landmarks_win_over_detection() {
    let bytes = bwskel_with_facing();
    let saved = bw_project::skeleton_source_facing(&bytes).unwrap().map(|f| f.forward);
    // The target turned 90° but forward says it faces -X: forward wins.
    let opts = FitOptions { source_forward: saved, forward: Some([-1.0, 0.0, 0.0]), ..FitOptions::default() };
    let (target, _) = turned_target(90.0);
    let f = fit_file(&target, &bytes, &opts);
    assert_eq!(f.report.facing.target_from, TargetFacingFrom::Forward);
    assert!((f.report.turn_degrees + 90.0).abs() < 1e-6, "{}", f.report.turn_degrees);
    // On a cylinder (unclear) placed landmarks tell the turn: 180°.
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let half = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::PI);
    let landmarks: BTreeMap<String, Vec3> =
        ["hand.L", "hand.R", "foot.L"].iter().map(|n| (n.to_string(), bw_math::quat_rotate(half, before[*n]))).collect();
    let target = scene_of(vec![humanoid(3).transformed(&Trs { t: [0.0; 3], r: half, s: [1.0; 3] }.to_mat4())]);
    let f = fit_file(&target, &bytes, &FitOptions { source_forward: saved, landmarks, ..FitOptions::default() });
    assert_eq!(f.report.facing.target_from, TargetFacingFrom::Landmarks, "{}", f.report.facing_summary());
    assert!((f.report.turn_degrees.abs() - 180.0).abs() < 1e-6, "{}", f.report.turn_degrees);
}

#[test]
fn scaled_copy_is_recovered_without_landmarks() {
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let bytes = bw_project::save_skeleton(&src, sid).unwrap().0;
    let (s, t) = ([1.3; 3], [2.0, 0.5, -1.0]);
    let target = target_scene(s, t);
    let f = fit_file(&target, &bytes, &FitOptions::default());
    assert_eq!(f.report.source_bounds_from, SourceBoundsFrom::File);
    assert!((f.report.scale[1] - 1.3).abs() < 1e-6, "{:?}", f.report.scale);
    let out = applied(&target, &f);
    let id = f.report.skeleton;
    let after = joints(&out, id);
    let map = affine(s, t);
    let mut worst: f64 = 0.0;
    for (name, p) in &before {
        worst = worst.max(length(sub(after[name], map(*p))));
    }
    eprintln!("scaled copy: max joint error {worst:.3e} m, projected {:?}", f.report.projected);
    assert!(worst < 1e-4, "max joint error {worst}");
    assert!(f.report.projected.is_empty() && f.report.outside.is_empty(), "{:?} {:?}", f.report.projected, f.report.outside);
    assert!(f.report.symmetric && f.report.symmetry_violations.is_empty(), "{:?}", f.report.symmetry_violations);
    // Names, hierarchy and constraints identical.
    let (a, b) = (src.skeleton(sid).unwrap(), out.skeleton(id).unwrap());
    let shape = |sk: &bw_ir::IrSkeleton| {
        sk.bones.iter().map(|x| (x.name.clone(), x.parent_index, x.role, x.side, x.deform, x.semantic_tags.clone())).collect::<Vec<_>>()
    };
    assert_eq!(shape(a), shape(b));
    let kinds = |sc: &IrScene, k: SkeletonId| {
        sc.rig.constraints.iter().filter(|c| c.owner.skeleton == k).map(|c| (c.name.clone(), std::mem::discriminant(&c.kind))).collect::<Vec<_>>()
    };
    assert_eq!(kinds(&src, sid), kinds(&out, id));
    // Lengths scale.
    for (x, y) in a.bones.iter().zip(&b.bones) {
        assert!((y.length - 1.3 * x.length).abs() < 1e-4, "{} {} {}", x.name, x.length, y.length);
    }
    // IK poles follow the rig.
    for (c0, c1) in src.rig.constraints.iter().filter(|c| c.owner.skeleton == sid).zip(out.rig.constraints.iter().filter(|c| c.owner.skeleton == id)) {
        if let (
            bw_ir::ConstraintKind::TwoBoneIk { pole: Some(bw_ir::Target::Point { position: p0 }), .. },
            bw_ir::ConstraintKind::TwoBoneIk { pole: Some(bw_ir::Target::Point { position: p1 }), .. },
        ) = (&c0.kind, &c1.kind)
        {
            assert!(length(sub(*p1, map(*p0))) < 1e-4, "{}", c0.name);
        }
    }
}

#[test]
fn stretched_copy_with_landmarks_puts_them_exactly() {
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let bytes = bw_project::save_skeleton(&src, sid).unwrap().0;
    // Taller and slimmer: per-axis stretch the uniform scale cannot follow.
    let (s, t) = ([0.9, 1.25, 1.1], [0.0, 0.0, 0.0]);
    let target = target_scene(s, t);
    let map = affine(s, t);
    let names = default_landmarks(src.skeleton(sid).unwrap());
    assert!(names.len() >= 10, "{names:?}");
    // Place the left side only: the right side is mirrored.
    let landmarks: BTreeMap<String, Vec3> = names.iter().filter(|n| !n.ends_with(".R") && !n.contains(".R#")).map(|n| (n.clone(), map(before[n]))).collect();
    let opts = FitOptions { landmarks: landmarks.clone(), ..FitOptions::default() };
    let f = fit_file(&target, &bytes, &opts);
    let out = applied(&target, &f);
    let after = joints(&out, f.report.skeleton);
    eprintln!(
        "stretched: {} landmarks, {} mirrored, landmark error {:.3e}, projected {:?}, outside {:?}, straightened {}",
        landmarks.len(),
        f.report.mirrored_landmarks.len(),
        f.report.landmark_error,
        f.report.projected,
        f.report.outside,
        f.report.straightened
    );
    for (n, p) in &landmarks {
        assert!(length(sub(after[n], *p)) < 1e-9, "{n}: {:?} vs {p:?}", after[n]);
    }
    assert!(f.report.landmark_error < 1e-9);
    assert!(!f.report.mirrored_landmarks.is_empty(), "right side mirrored");
    // IK controls stay on the joints they drive.
    let fsk = out.skeleton(f.report.skeleton).unwrap();
    let ends = joint_positions(&out, f.report.skeleton);
    let mut iks = 0;
    for c in out.rig.constraints.iter().filter(|c| c.owner.skeleton == f.report.skeleton) {
        if let bw_ir::ConstraintKind::TwoBoneIk { target: bw_ir::Target::Bone { bone, .. }, .. } = c.kind {
            let owner = &fsk.bones[fsk.index_of(c.owner.bone).unwrap()];
            let ctl = &fsk.bones[fsk.index_of(bone).unwrap()];
            let tail = ends.iter().find(|(n, _)| *n == format!("{}#tail", owner.name)).map(|(_, p)| *p).unwrap_or_else(|| {
                let child = fsk.bones.iter().find(|b| b.parent_index == fsk.index_of(owner.id).unwrap() as i32).unwrap();
                after[&child.name]
            });
            assert!(length(sub(after[&ctl.name], tail)) < 1e-9, "{} drifted off {}", ctl.name, owner.name);
            iks += 1;
        }
    }
    assert!(iks >= 4, "{iks} IK constraints checked");
    assert!(f.report.symmetric && f.report.symmetry_violations.is_empty(), "{:?}", f.report.symmetry_violations);
    // Mirror pairs are exact mirror images about X = 0.
    for (n, p) in &after {
        if let Some(stem) = n.strip_suffix(".L") {
            let q = after[&format!("{stem}.R")];
            assert!(length(sub(*p, [-q[0], q[1], q[2]])) < 1e-6, "{n}");
        }
    }
    // Uniform scale + landmarks: the others follow by inverse-distance
    // weighting, close to the stretch.
    let (worst, at) = before.iter().map(|(n, p)| (length(sub(after[n], map(*p))), n.clone())).fold((0.0, String::new()), |a, b| if b.0 > a.0 { b } else { a });
    eprintln!("stretched, uniform + landmarks: max joint distance from the stretched source {worst:.3e} m ({at})");
    assert!(worst < 0.1, "{worst} at {at}");
    assert!(f.report.outside.is_empty(), "{:?}", f.report.outside);

    // Per-axis scale recovers the stretch exactly, landmarks or not.
    let f = fit_file(&target, &bytes, &FitOptions { scale: ScaleMode::PerAxis, ..opts });
    let after = joints(&applied(&target, &f), f.report.skeleton);
    let worst = before.iter().map(|(n, p)| length(sub(after[n], map(*p)))).fold(0.0, f64::max);
    eprintln!("stretched, per axis + landmarks: max joint error {worst:.3e} m");
    assert!(worst < 1e-4, "{worst}");
}

#[test]
fn retargeted_motion_plays_on_the_fitted_rig() {
    let (src, sid) = source_scene();
    let bytes = bw_project::save_skeleton(&src, sid).unwrap().0;
    let target = target_scene([0.8; 3], [0.0; 3]);
    let f = fit_file(&target, &bytes, &FitOptions { bind: true, ..FitOptions::default() });
    assert_eq!(f.report.bound, vec!["mesh1".to_string()]);
    let out = applied(&target, &f);
    let sk = src.skeleton(sid).unwrap();
    let id_of = |n: &str| sk.bones.iter().find(|b| b.name == n).unwrap_or_else(|| panic!("{n}")).id;
    let rot = |q: Quat| q.map(|x| x as f32).to_vec();
    let ch = |bone: u32, path, values: Vec<f32>| IrAnimChannel {
        target: AnimTarget::Bone { skeleton: sid, bone_id: bone },
        path,
        interpolation: Interpolation::Linear,
        times: vec![0.0, 1.0],
        values,
    };
    let arm = id_of("upperarm.L");
    let thigh = id_of("thigh.L");
    let hips = sk.bones.iter().find(|b| b.parent_index < 0 && b.deform).unwrap();
    let clip = IrAnimationClip {
        name: "wave".into(),
        channels: vec![
            ch(arm, AnimPath::Rotation, [rot(sk.bones[sk.index_of(arm).unwrap()].rest_local.r), rot(quat_from_axis_angle([0.0, 0.0, 1.0], 0.6))].concat()),
            ch(thigh, AnimPath::Rotation, [rot(sk.bones[sk.index_of(thigh).unwrap()].rest_local.r), rot(quat_from_axis_angle([1.0, 0.0, 0.0], 0.4))].concat()),
            ch(
                hips.id,
                AnimPath::Translation,
                [hips.rest_local.t, bw_math::add(hips.rest_local.t, [0.0, 0.0, 0.5])].concat().into_iter().map(|x| x as f32).collect(),
            ),
        ],
    };
    let mut source = src.clone();
    source.animations.push(clip.clone());
    let ti = out.skeletons.iter().position(|s| s.id == f.report.skeleton).unwrap();
    let r = retarget_clip(&source, &clip, &out, &RetargetOptions { target_skeleton: ti, ..RetargetOptions::default() }).expect("retargets");
    assert!(r.report.unmapped_animated_sources.is_empty(), "RETARGET_SOURCE_UNMAPPED: {:?}", r.report.unmapped_animated_sources);
    assert!(!r.clip.channels.is_empty());
    let mut played = out.clone();
    played.animations.push(r.clip.clone());
    let sample = bw_rig_engine::sample_clip(&played, &r.clip, 1.0);
    assert!(sample.pose.skeletons.iter().all(|p| p.locals.iter().all(|t| t.t.iter().chain(&t.r).all(|v| v.is_finite()))));
}

#[test]
fn old_file_without_bounds_loads_and_fits_by_its_bones() {
    let bytes = bwskel();
    let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    v.as_object_mut().unwrap().remove("source_bounds");
    v["version"] = "1.1".into();
    let old = serde_json::to_vec_pretty(&v).unwrap();
    assert!(source_bounds(&old).is_none());
    let target = target_scene([1.0; 3], [0.0; 3]);
    let f = fit_file(&target, &old, &FitOptions::default());
    assert_eq!(f.report.source_bounds_from, SourceBoundsFrom::Bones);
    assert!(f.report.assumptions.iter().any(|a| a.contains("older file")), "{:?}", f.report.assumptions);
    // Joints sit inside the mesh, so the bone box is smaller: scale >= 1.
    assert!(f.report.scale[1] >= 1.0 && f.report.scale[1] < 1.2, "{:?}", f.report.scale);
    let out = applied(&target, &f);
    assert!(out.skeleton(f.report.skeleton).is_some());
}

#[test]
fn fit_is_one_undo_step_and_deterministic() {
    let bytes = bwskel();
    let target = target_scene([1.1; 3], [0.3, 0.0, 0.0]);
    let opts = FitOptions { bind: true, ..FitOptions::default() };
    let a = fit_file(&target, &bytes, &opts);
    let b = fit_file(&target, &bytes, &opts);
    assert_eq!(serde_json::to_string(&a.report).unwrap(), serde_json::to_string(&b.report).unwrap());
    assert_eq!(format!("{:?}", a.cmd), format!("{:?}", b.cmd), "same commands");
    let mut h = History::new();
    let mut scene = target.clone();
    h.execute(&mut scene, a.cmd.clone()).expect("runs");
    let done = scene.clone();
    assert_eq!(done.skeletons.len(), 1);
    assert!(done.meshes[0].skin.is_some());
    assert_eq!(h.undo_labels().len(), 1, "one undo step");
    assert!(h.undo(&mut scene).unwrap());
    assert_eq!(scene.skeletons.len(), 0);
    assert!(scene.meshes[0].skin.is_none());
    assert_eq!(serde_json::to_string(&scene).unwrap(), serde_json::to_string(&target).unwrap());
    assert!(h.redo(&mut scene).unwrap());
    assert_eq!(serde_json::to_string(&scene).unwrap(), serde_json::to_string(&done).unwrap());
}

#[test]
fn in_scene_skeleton_fits_in_place_and_bound_ones_are_refused() {
    let (src, sid) = source_scene();
    // Bound: refused with a clear message.
    let e = fit_skeleton(&src, sid, None, &FitOptions::default(), &Limits::default()).unwrap_err();
    assert!(e.to_string().contains("bound"), "{e}");
    // Unbound copy in a scene with a second, larger model.
    let mut s = src.clone();
    s.meshes[0].skin = None;
    let mut big = humanoid(3).transformed(&Trs { t: [3.0, 0.0, 0.0], r: bw_math::QUAT_IDENTITY, s: [1.5; 3] }.to_mat4()).to_mesh(2, "big");
    big.name = "big".into();
    s.meshes.push(big);
    s.nodes.push(bw_ir::IrNode { id: 2, name: "big".into(), parent: None, local: Trs::IDENTITY, mesh: Some(2), skeleton: None, tags: vec![], visible: true });
    let f = fit_skeleton(&s, sid, None, &FitOptions { meshes: vec![2], scale: ScaleMode::Uniform, ..FitOptions::default() }, &Limits::default()).expect("fits");
    assert_eq!(f.report.targets, vec!["big".to_string()]);
    assert!((f.report.scale[1] - 1.5).abs() < 0.2, "{:?}", f.report.scale);
    let out = applied(&s, &f);
    // The big model spans x 1.8 .. 4.2; the original one x -0.8 .. 0.8.
    let all = joints(&out, sid);
    assert!(all.values().all(|p| p[0] > 1.7), "moved onto the big model: {all:?}");
}

#[test]
fn bad_landmarks_are_rejected() {
    let bytes = bwskel();
    let target = target_scene([1.0; 3], [0.0; 3]);
    let (cmd, _) = bw_project::load_skeleton(&target, &bytes).unwrap();
    let opts = FitOptions { landmarks: [("nope".to_string(), [0.0; 3])].into(), ..FitOptions::default() };
    let e = fit_after(&target, cmd.clone(), None, &opts, &Limits::default()).unwrap_err();
    assert!(e.to_string().contains("nope"), "{e}");
    let opts = FitOptions { landmarks: [("hand.L".to_string(), [f64::NAN, 0.0, 0.0])].into(), ..FitOptions::default() };
    assert!(fit_after(&target, cmd, None, &opts, &Limits::default()).is_err());
}

#[test]
fn turning_to_a_forward_direction() {
    let bytes = bwskel();
    // The humanoid faces +Z; a copy turned to face +X.
    let r = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    let target = scene_of(vec![humanoid(3).transformed(&Trs { t: [0.0; 3], r, s: [1.0; 3] }.to_mat4())]);
    let f = fit_file(&target, &bytes, &FitOptions { forward: Some([1.0, 0.0, 0.0]), ..FitOptions::default() });
    assert!((f.report.turn_degrees - 90.0).abs() < 1.0, "{}", f.report.turn_degrees);
    let out = applied(&target, &f);
    let j = joints(&out, f.report.skeleton);
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let worst = before.iter().map(|(n, p)| length(sub(j[n], mat4_transform_point(&Trs { t: [0.0; 3], r, s: [1.0; 3] }.to_mat4(), *p)))).fold(0.0, f64::max);
    eprintln!("turned: max joint error {worst:.3e} m");
    assert!(worst < 1e-3, "{worst}");
}

// ---- arm pose matching (A-pose against T-pose) and the snap limit

/// A point of the T-pose rig's arm lowered `degrees` about its shoulder
/// (negative = down); other points stay.
fn armed(p: Vec3, degrees: f64) -> Vec3 {
    if p[0].abs() <= 0.25 || p[1] <= 1.3 {
        return p;
    }
    let s = p[0].signum();
    let (dx, dy) = ((p[0] - s * 0.22).abs(), p[1] - 1.42);
    let a = degrees.to_radians();
    [s * (0.22 + dx * a.cos() - dy * a.sin()), 1.42 + dx * a.sin() + dy * a.cos(), p[2]]
}

/// The test humanoid with its arms lowered `degrees` about the shoulders
/// (`arms` false: no arms at all).
fn posed_humanoid(degrees: f64, arms: bool) -> TriMesh {
    let (rings, segs) = (8, 12);
    let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, rings, segs);
    let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, rings, segs), tube([0.0, 1.68, 0.1], [0.0, 1.66, 0.17], 0.025)];
    for side in [-1.0, 1.0] {
        if arms {
            let a = degrees.to_radians();
            let tip = [side * 0.2 + side * 0.6 * a.cos(), 1.42 + 0.6 * a.sin(), 0.0];
            parts.push(tube([side * 0.2, 1.42, 0.0], tip, 0.05));
        }
        parts.push(tube([side * 0.1, 0.92, 0.0], [side * 0.1, 0.06, 0.0], 0.07));
        parts.push(tube([side * 0.1, 0.05, -0.04], [side * 0.1, 0.05, 0.26], 0.05));
    }
    TriMesh::union(&parts)
}

/// The biped landmarks with the arm lowered `degrees`.
fn lowered_landmarks(degrees: f64) -> LandmarkPositions {
    biped_landmarks().into_iter().map(|(n, p)| (n, armed(p, degrees))).collect()
}

fn arm_error(after: &BTreeMap<String, Vec3>, truth: impl Fn(Vec3) -> Vec3, before: &BTreeMap<String, Vec3>) -> (f64, String) {
    // The arm chain and what hangs on it (not the IK controls beside it).
    let arm = |n: &str| ["upperarm", "forearm", "hand"].iter().any(|k| n.starts_with(k));
    before.iter().filter(|(n, _)| arm(n)).map(|(n, p)| (length(sub(after[n], truth(*p))), n.clone())).fold((0.0, String::new()), |a, b| if b.0 > a.0 { b } else { a })
}

#[test]
fn a_pose_skeleton_on_a_t_pose_model_and_the_reverse_recover_the_arms() {
    let tol = 0.05;
    // T-pose skeleton onto an A-pose model: the arms lower by 45 degrees.
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let target = scene_of(vec![posed_humanoid(-45.0, true)]);
    let f = fit_file(&target, &bw_project::save_skeleton(&src, sid).unwrap().0, &FitOptions::default());
    let after = joints(&applied(&target, &f), f.report.skeleton);
    let (worst, at) = arm_error(&after, |p| armed(p, -45.0), &before);
    let r = &f.report;
    eprintln!("T skeleton on A model: worst {worst:.3} m ({at}); arms {:?}; outside {:?}", r.arms, r.outside);
    assert!(worst < tol, "{worst} at {at}");
    assert_eq!(r.arms.len(), 2);
    for a in &r.arms {
        assert!((a.rotated_degrees - 45.0).abs() < 5.0 && a.source_degrees.abs() < 3.0 && (a.target_degrees + 45.0).abs() < 5.0, "{a:?}");
    }
    assert!(r.outside.is_empty() && r.projected.is_empty(), "{:?} {:?}", r.outside, r.projected);
    assert!(r.assumptions.iter().any(|a| a.contains("arm was turned")), "{:?}", r.assumptions);
    assert!(r.limbs.is_empty(), "a humanoid's legs are not matched: {:?}", r.limbs);

    // A-pose skeleton (bound to the A-pose model) onto the T-pose model.
    let (asrc, aid) = rigged(posed_humanoid(-45.0, true), &lowered_landmarks(-45.0));
    let bytes = bw_project::save_skeleton(&asrc, aid).unwrap().0;
    let target = scene_of(vec![humanoid(3)]);
    let f = fit_file(&target, &bytes, &FitOptions::default());
    let after = joints(&applied(&target, &f), f.report.skeleton);
    let (worst, at) = arm_error(&after, |p| p, &before);
    let r = &f.report;
    eprintln!("A skeleton on T model: worst {worst:.3} m ({at}); arms {:?}; outside {:?}", r.arms, r.outside);
    assert!(worst < tol, "{worst} at {at}");
    assert_eq!(r.arms.len(), 2);
    for a in &r.arms {
        assert!((a.rotated_degrees - 45.0).abs() < 5.0 && (a.source_degrees + 45.0).abs() < 3.0 && a.target_degrees.abs() < 5.0, "{a:?}");
    }
    assert!(r.outside.is_empty() && r.projected.is_empty(), "{:?} {:?}", r.outside, r.projected);
}

/// The T-pose test humanoid with its arms `dy` higher than the rig's
/// shoulders (1.42).
fn raised_arms_humanoid(dy: f64) -> TriMesh {
    let (rings, segs) = (8, 12);
    let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, rings, segs);
    let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, rings, segs), tube([0.0, 1.68, 0.1], [0.0, 1.66, 0.17], 0.025)];
    for side in [-1.0, 1.0] {
        parts.push(tube([side * 0.2, 1.42 + dy, 0.0], [side * 0.8, 1.42 + dy, 0.0], 0.05));
        parts.push(tube([side * 0.1, 0.92, 0.0], [side * 0.1, 0.06, 0.0], 0.07));
        parts.push(tube([side * 0.1, 0.05, -0.04], [side * 0.1, 0.05, 0.26], 0.05));
    }
    TriMesh::union(&parts)
}

#[test]
fn an_arm_beside_the_rigs_shoulder_is_moved_onto_the_models_arm() {
    // Same arm direction (no turn), but the model's arms sit 6 cm higher
    // than the rig's: the whole arm chain moves up onto the arm axis.
    let dy = 0.06;
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let target = scene_of(vec![raised_arms_humanoid(dy)]);
    let f = fit_file(&target, &bw_project::save_skeleton(&src, sid).unwrap().0, &FitOptions::default());
    let r = &f.report;
    let after = joints(&applied(&target, &f), r.skeleton);
    // Every joint of the arm chain (upper-arm head included) moves up.
    let (worst, at) = arm_error(&after, |p| [p[0], p[1] + dy, p[2]], &before);
    eprintln!("raised arms: worst {worst:.4} m ({at}); arms {:?}", r.arms);
    assert!(worst < 0.01, "{worst} at {at}");
    assert_eq!(r.arms.len(), 2, "{:?}", r.arms);
    for a in &r.arms {
        assert_eq!(a.rotated_degrees, 0.0, "{a:?}");
        assert!((a.shoulder_offset - dy).abs() < 0.01, "{a:?}");
    }
    assert!(r.assumptions.iter().any(|a| a.contains("shoulder was moved")), "{:?}", r.assumptions);
    // The bone lengths are kept: the chain moves, it does not stretch.
    let out = applied(&target, &f);
    let (a, b) = (src.skeleton(sid).unwrap(), out.skeleton(r.skeleton).unwrap());
    for (x, y) in a.bones.iter().zip(&b.bones).filter(|(x, _)| ["forearm", "hand"].iter().any(|k| x.name.starts_with(k))) {
        assert!((y.length - x.length).abs() < 1e-4, "{} {} {}", x.name, x.length, y.length);
    }
}

/// The test humanoid with its arms hanging `degrees` below the horizontal
/// from `[±0.26, 1.42, 0]`, clear of the torso (radius 0.18).
fn hanging_arms_humanoid(degrees: f64) -> TriMesh {
    let (rings, segs) = (8, 12);
    let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, rings, segs);
    let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, rings, segs), tube([0.0, 1.68, 0.1], [0.0, 1.66, 0.17], 0.025)];
    let a = degrees.to_radians();
    for side in [-1.0, 1.0] {
        parts.push(tube([side * 0.26, 1.42, 0.0], [side * (0.26 + 0.6 * a.cos()), 1.42 - 0.6 * a.sin(), 0.0], 0.05));
        parts.push(tube([side * 0.1, 0.92, 0.0], [side * 0.1, 0.06, 0.0], 0.07));
        parts.push(tube([side * 0.1, 0.05, -0.04], [side * 0.1, 0.05, 0.26], 0.05));
    }
    TriMesh::union(&parts)
}

#[test]
fn a_t_pose_skeleton_on_a_model_with_hanging_arms_reads_them_from_cross_sections() {
    let degrees = 88.0;
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let target = scene_of(vec![hanging_arms_humanoid(degrees)]);
    let f = fit_file(&target, &bw_project::save_skeleton(&src, sid).unwrap().0, &FitOptions::default());
    let r = &f.report;
    let after = joints(&applied(&target, &f), r.skeleton);
    eprintln!("hanging arms: arms {:?}; outside {:?}", r.arms, r.outside);
    assert_eq!(r.arms.len(), 2, "{:?} {:?}", r.arms, r.assumptions);
    for a in &r.arms {
        assert_eq!(a.reader, "hanging", "{a:?}");
        assert!((a.rotated_degrees - degrees).abs() < 4.0 && (a.target_degrees + degrees).abs() < 4.0, "{a:?}");
    }
    assert!(r.assumptions.iter().any(|a| a.contains("hanging at the side")), "{:?}", r.assumptions);
    assert!(r.limbs.is_empty(), "{:?}", r.limbs);
    // Every arm joint lies on its side's arm axis.
    let a = degrees.to_radians();
    let mut worst = (0.0f64, String::new());
    for n in before.keys().filter(|n| ["upperarm", "forearm", "hand"].iter().any(|k| n.starts_with(k)) && !n.contains('#')) {
        let p = after[n];
        let s = if before[n][0] < 0.0 { -1.0 } else { 1.0 };
        let (o, d) = ([s * 0.26, 1.42, 0.0], [s * a.cos(), -a.sin(), 0.0]);
        let q = sub(p, o);
        let off = length(sub(q, [d[0] * (q[0] * d[0] + q[1] * d[1]), d[1] * (q[0] * d[0] + q[1] * d[1]), 0.0]));
        if off > worst.0 {
            worst = (off, n.clone());
        }
    }
    eprintln!("hanging arms: worst joint {:.4} m off the arm axis ({})", worst.0, worst.1);
    assert!(worst.0 < 0.02, "{} is {} off the arm axis", worst.1, worst.0);
}

#[test]
fn matching_arms_keeps_frames_so_retargeting_still_works() {
    // The fitted frames are the old ones turned, not rebuilt: the arm bones
    // keep their roll, lengths and the facing turn.
    let (src, sid) = source_scene();
    let target = scene_of(vec![posed_humanoid(-45.0, true)]);
    let f = fit_file(&target, &bw_project::save_skeleton(&src, sid).unwrap().0, &FitOptions::default());
    let out = applied(&target, &f);
    let (a, b) = (src.skeleton(sid).unwrap(), out.skeleton(f.report.skeleton).unwrap());
    for (x, y) in a.bones.iter().zip(&b.bones) {
        assert!((y.length - x.length).abs() < 1e-4, "{} {} {}", x.name, x.length, y.length);
        assert_eq!((x.name.as_str(), x.parent_index), (y.name.as_str(), y.parent_index));
    }
}

#[test]
fn placed_wrists_and_elbows_win_and_do_not_drag_the_body() {
    // The arms are matched first, so a wrist and an elbow placed on the
    // model's arm (the right ones are mirrored) displace the matched joints
    // by millimetres: the inverse-distance follow leaves the rest of the
    // body where it was instead of dragging it by the A-to-T displacement.
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let target = scene_of(vec![posed_humanoid(-45.0, true)]);
    let landmarks: BTreeMap<String, Vec3> = ["hand.L", "forearm.L"].iter().map(|n| (n.to_string(), armed(before[*n], -45.0))).collect();
    let opts = FitOptions { landmarks: landmarks.clone(), ..FitOptions::default() };
    let f = fit_file(&target, &bw_project::save_skeleton(&src, sid).unwrap().0, &opts);
    let r = &f.report;
    assert_eq!(r.arms.len(), 2, "{:?}", r.arms);
    let after = joints(&applied(&target, &f), r.skeleton);
    for (n, p) in &landmarks {
        assert!(length(sub(after[n], *p)) < 1e-9, "{n}");
    }
    let (worst, at) = before
        .iter()
        .filter(|(n, _)| !["upperarm", "forearm", "hand", "ik_"].iter().any(|k| n.starts_with(k)))
        .map(|(n, p)| (length(sub(after[n], *p)), n.clone()))
        .fold((0.0, String::new()), |a, b| if b.0 > a.0 { b } else { a });
    eprintln!("landmarks on a matched arm: the rest of the body moved at most {worst:.4} m ({at})");
    assert!(worst < 0.03, "{worst} at {at}");
}

#[test]
fn joints_far_from_the_model_stay_put_and_are_reported() {
    // An armless target: no arm direction to read, and the nearest wall to
    // the arm joints is the torso 0.3-0.6 m away (over 15 % of the height).
    let (src, sid) = source_scene();
    let before = joints(&src, sid);
    let target = scene_of(vec![posed_humanoid(0.0, false)]);
    let f = fit_file(&target, &bw_project::save_skeleton(&src, sid).unwrap().0, &FitOptions::default());
    let r = &f.report;
    let after = joints(&applied(&target, &f), r.skeleton);
    assert!(r.arms.is_empty() && r.assumptions.iter().any(|a| a.contains("arm direction is not clear")), "{:?} {:?}", r.arms, r.assumptions);
    let max_move = bw_autorig::fit_skeleton::SNAP_MAX * 1.8;
    for (n, p) in &before {
        assert!(length(sub(after[n], *p)) <= max_move + 1e-6, "{n} moved {}", length(sub(after[n], *p)));
    }
    let far: Vec<&String> = before.iter().filter(|(n, p)| p[0].abs() > 0.45 && p[1] > 1.3 && !n.contains('#') && ["forearm", "hand"].iter().any(|k| n.starts_with(k))).map(|(n, _)| n).collect();
    assert!(!far.is_empty());
    for n in far {
        assert!(length(sub(after[n], before[n])) < 1e-6, "{n} was moved");
        assert!(r.outside.iter().any(|o| o == n) && !r.projected.iter().any(|o| o == n), "{n}: {:?} {:?}", r.outside, r.projected);
    }
    assert!(r.warnings.iter().any(|w| w.contains("left where they are") && w.contains("place landmarks")), "{:?}", r.warnings);
}
