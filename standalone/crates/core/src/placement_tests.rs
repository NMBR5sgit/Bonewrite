//! Place on grid tests (ADR-0067) on in-code scenes: one per kind of
//! element the offset touches, plus bounds, refusals, exact undo and the
//! off-grid rule. Fixture files are covered in `tests/placement_fixtures.rs`.

use super::*;
use bw_ir::{
    BoneKey, ConstraintKind, Influence, Interpolation, IrAnimChannel, IrAnimationClip, IrBlendShape, IrBone, IrConstraint, IrMesh, IrNode, IrSkeleton,
    IrSkinBinding, MeshId, Range, SkeletonId, Target,
};
use bw_math::{mat4_inverse, quat_from_axis_angle};
use bw_rig_engine::{apply_constraints, sample_clip};

const EPS: f64 = 1e-5;

const CUBE: [[f32; 3]; 8] =
    [[-0.5, -0.5, -0.5], [0.5, -0.5, -0.5], [0.5, 0.5, -0.5], [-0.5, 0.5, -0.5], [-0.5, -0.5, 0.5], [0.5, -0.5, 0.5], [0.5, 0.5, 0.5], [-0.5, 0.5, 0.5]];
const CUBE_TRIS: [u32; 36] = [0, 3, 2, 0, 2, 1, 4, 5, 6, 4, 6, 7, 0, 4, 7, 0, 7, 3, 1, 2, 6, 1, 6, 5, 0, 1, 5, 0, 5, 4, 3, 7, 6, 3, 6, 2];

fn cube(id: MeshId) -> IrMesh {
    IrMesh { id, name: format!("cube{id}"), positions: CUBE.to_vec(), indices: CUBE_TRIS.to_vec(), ..Default::default() }
}

fn node(id: NodeId, parent: Option<NodeId>, t: Vec3, mesh: Option<MeshId>) -> IrNode {
    IrNode { id, name: format!("n{id}"), parent, local: Trs { t, ..Trs::IDENTITY }, mesh, skeleton: None, tags: vec![], visible: true }
}

fn at(t: Vec3) -> Trs {
    Trs { t, ..Trs::IDENTITY }
}

/// Apply, check exact undo and redo, return the placed scene.
fn apply(s: &IrScene, out: &ToolOutput) -> IrScene {
    let mut t = s.clone();
    let inv = out.cmd.clone().apply(&mut t).unwrap_or_else(|e| panic!("{e}"));
    let after = t.clone();
    let redo = inv.apply(&mut t).expect("undo");
    assert_eq!(&t, s, "undo restores the scene exactly");
    redo.apply(&mut t).expect("redo");
    assert_eq!(t, after, "redo is deterministic");
    after
}

fn place(s: &IrScene, opts: PlaceOptions) -> (IrScene, Placed) {
    let p = place_on_grid(s, opts).unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(&p.output.cmd, Cmd::Batch { label, .. } if label == PLACE_LABEL));
    (apply(s, &p.output), p)
}

fn assert_shifted(before: &DrawnPoints, after: &DrawnPoints, d: Vec3, what: &str) {
    assert_eq!(before.meshes.len(), after.meshes.len(), "{what}: mesh points");
    assert_eq!(before.bones.len(), after.bones.len(), "{what}: bone points");
    for (a, b) in before.meshes.iter().zip(&after.meshes).chain(before.bones.iter().zip(&after.bones)) {
        for k in 0..3 {
            assert!((a[k] + d[k] - b[k]).abs() <= EPS, "{what}: {a:?} + {d:?} != {b:?}");
        }
    }
}

/// A sampled clip with constraints applied, as pose mode plays it.
fn posed(s: &IrScene, clip: &IrAnimationClip, t: f32) -> DrawnPoints {
    let mut c = sample_clip(s, clip, t);
    apply_constraints(s, &mut c.pose);
    drawn_points(s, Some(&c))
}

fn rest_with_constraints(s: &IrScene) -> DrawnPoints {
    let mut pose = ScenePose::rest(s);
    apply_constraints(s, &mut pose);
    drawn_points(s, Some(&ClipSample { pose, nodes: s.nodes.iter().map(|n| n.local).collect(), morph_weights: vec![None; s.meshes.len()], skipped: 0 }))
}

fn grounded(s: &IrScene, center: bool) {
    let (lo, hi) = drawn_bounds(s).placement().expect("bounds");
    assert!(lo[1].abs() <= EPS, "min y {} is on the grid", lo[1]);
    if center {
        assert!(((lo[0] + hi[0]) * 0.5).abs() <= EPS && ((lo[2] + hi[2]) * 0.5).abs() <= EPS, "centred: {lo:?} {hi:?}");
    }
}

fn mesh_150_below() -> IrScene {
    IrScene { meshes: vec![cube(1)], nodes: vec![node(10, None, [12.0, -150.0, -7.0], Some(1))], ..Default::default() }
}

#[test]
fn a_mesh_150_m_below_is_grounded_and_centred() {
    let s = mesh_150_below();
    let before = drawn_points(&s, None);
    let (after, p) = place(&s, PlaceOptions::default());
    assert_eq!(p.offset, [-12.0, 150.5, 7.0]);
    assert_shifted(&before, &drawn_points(&after, None), p.offset, "rest");
    grounded(&after, true);
    assert!(p.output.notes[0].starts_with("moved everything by"), "{:?}", p.output.notes);
    // Vertices stay in node space: only the node moved.
    assert_eq!(after.meshes, s.meshes);
    assert_eq!(after.nodes[0].local.t, [0.0, 0.5, 0.0]);
}

#[test]
fn ground_only_keeps_x_and_z() {
    let s = mesh_150_below();
    let (after, p) = place(&s, PlaceOptions::GROUND);
    assert_eq!(p.offset, [0.0, 150.5, 0.0]);
    grounded(&after, false);
    assert_eq!(after.nodes[0].local.t, [12.0, 0.5, -7.0]);
}

#[test]
fn already_on_the_grid_is_a_no_op() {
    let s = IrScene { meshes: vec![cube(1)], nodes: vec![node(10, None, [0.0, 0.5, 0.0], Some(1))], ..Default::default() };
    let p = place_on_grid(&s, PlaceOptions::default()).unwrap();
    assert!(p.is_noop(), "{:?}", p.output.cmd);
    assert_eq!(off_grid(&drawn_bounds(&s).placement().unwrap()), None);
}

#[test]
fn only_root_nodes_change_and_children_follow() {
    let mut s = IrScene { meshes: vec![cube(1), cube(2)], ..Default::default() };
    let mut root = node(1, None, [3.0, -40.0, 2.0], None);
    root.local.r = quat_from_axis_angle([0.0, 0.0, 1.0], 0.7);
    root.local.s = [2.0, 0.5, 1.5];
    s.nodes.push(root);
    s.nodes.push(node(2, Some(1), [1.0, 2.0, 0.0], Some(1)));
    s.nodes.push(node(3, Some(2), [0.0, 1.0, 1.0], Some(2)));
    // A node whose parent does not exist is a root as well.
    s.nodes.push(node(4, Some(99), [5.0, -38.0, 0.0], Some(2)));
    let before = drawn_points(&s, None);
    let (after, p) = place(&s, PlaceOptions::default());
    assert_shifted(&before, &drawn_points(&after, None), p.offset, "rest");
    grounded(&after, true);
    assert_eq!(after.nodes[1], s.nodes[1]);
    assert_eq!(after.nodes[2], s.nodes[2]);
    assert_eq!(after.nodes[0].local.r, s.nodes[0].local.r);
    assert_eq!(after.nodes[0].local.s, s.nodes[0].local.s);
    assert_eq!(after.nodes[3].local.t, add(s.nodes[3].local.t, p.offset));
}

/// A two-bone skeleton carried by an armature node far below the grid,
/// with a skinned mesh under it, a second mesh root and a clip moving both
/// roots (linear and cubic keys) and a bone. (The glTF layout, skinned
/// mesh on an identity root, is covered by the fixtures.)
fn skinned_and_animated() -> IrScene {
    const SK: SkeletonId = 7;
    let mut arm = node(1, None, [4.0, -20.0, 3.0], None);
    arm.local.r = quat_from_axis_angle([0.0, 1.0, 0.0], 0.4);
    arm.skeleton = Some(SK);
    let bones = vec![IrBone::new(0, -1, "root", at([0.0, 0.0, 0.0]), 1.0), IrBone::new(1, 0, "tip", at([0.0, 1.0, 0.0]), 0.0)];
    let mut sk = IrSkeleton { id: SK, name: "rig".into(), bones, root_count: 1 };
    sk.recount_roots();
    let ibm: Vec<Mat4> = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    let mut mesh = cube(1);
    mesh.positions.iter_mut().for_each(|p| p[1] += 1.0);
    let influences = mesh.positions.iter().map(|p| vec![Influence { bone_index: u32::from(p[1] > 1.0), weight: 1.0 }]).collect();
    mesh.skin = Some(IrSkinBinding { skeleton: SK, influences_per_vertex: influences, inverse_bind_matrices: ibm });
    let mut body = node(2, Some(1), [0.0; 3], Some(1));
    body.name = "body".into();
    // Linear translation keys on the armature root, cubic ones on a second
    // root node, and a bone rotation.
    let lin = IrAnimChannel {
        target: AnimTarget::Node { node: 1 },
        path: AnimPath::Translation,
        interpolation: Interpolation::Linear,
        times: vec![0.0, 1.0],
        values: vec![4.0, -20.0, 3.0, 6.0, -19.0, 1.0],
    };
    let cubic = IrAnimChannel {
        target: AnimTarget::Node { node: 3 },
        path: AnimPath::Translation,
        interpolation: Interpolation::CubicSpline,
        times: vec![0.0, 1.0],
        values: vec![0.0, 1.0, 0.0, 1.0, -18.0, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, -18.0, 2.0, 0.0, 0.0, 0.0],
    };
    let bend = IrAnimChannel {
        target: AnimTarget::Bone { skeleton: SK, bone_id: 1 },
        path: AnimPath::Rotation,
        interpolation: Interpolation::Linear,
        times: vec![0.0, 1.0],
        values: [quat_from_axis_angle([1.0, 0.0, 0.0], 0.0), quat_from_axis_angle([1.0, 0.0, 0.0], 1.2)].iter().flat_map(|q| q.map(|v| v as f32)).collect(),
    };
    let clip = IrAnimationClip { name: "walk".into(), channels: vec![lin, cubic, bend] };
    IrScene {
        meshes: vec![mesh, cube(2)],
        skeletons: vec![sk],
        nodes: vec![arm, body, node(3, None, [1.0, -18.0, 2.0], Some(2))],
        animations: vec![clip],
        ..Default::default()
    }
}

#[test]
fn skinned_meshes_and_root_translation_keys_move_at_rest_and_while_playing() {
    let s = skinned_and_animated();
    let (after, p) = place(&s, PlaceOptions::default());
    assert_shifted(&drawn_points(&s, None), &drawn_points(&after, None), p.offset, "rest");
    grounded(&after, true);
    let clip = &s.animations[0];
    for t in [0.0, 0.25, 0.5, 0.9, 1.0, 2.0] {
        assert_shifted(&posed(&s, clip, t), &posed(&after, &after.animations[0], t), p.offset, &format!("clip at {t}"));
    }
    // Skeleton, inverse binds and vertices are untouched: they live in the
    // armature's space, which moved.
    assert_eq!(after.skeletons, s.skeletons);
    assert_eq!(after.meshes, s.meshes);
    // Cubic tangents are rates: unchanged.
    let cubic = &after.animations[0].channels[1];
    assert_eq!(&cubic.values[0..3], &s.animations[0].channels[1].values[0..3]);
    assert_eq!(&cubic.values[6..9], &s.animations[0].channels[1].values[6..9]);
    assert_eq!(after.animations[0].channels[2], s.animations[0].channels[2], "bone rotation keys stay");
}

/// Two skeletons no node carries (as a template generates them), one with
/// two roots, root translation keys and skeleton-space bone extensions.
fn orphans() -> IrScene {
    let mut a = IrSkeleton {
        id: 1,
        name: "biped".into(),
        bones: vec![
            IrBone::new(0, -1, "hips", at([0.5, -60.0, 2.0]), 0.5),
            IrBone::new(1, 0, "spine", at([0.0, 0.5, 0.0]), 0.5),
            IrBone::new(2, -1, "prop", at([2.0, -61.0, 2.0]), 0.0),
        ],
        root_count: 2,
    };
    a.bones[1]
        .extensions
        .insert(RADIAL_KEY.into(), serde_json::json!({ "source": 0, "index": 1, "count": 4, "axis": [0.0, 1.0, 0.0], "center": [0.5, -60.0, 2.0] }));
    a.bones[2].extensions.insert(RIGID_JOINT_KEY.into(), serde_json::json!({ "joint": "hinge", "pivot": [2.0, -61.0, 2.0], "contact_distance": 0.01 }));
    let b = IrSkeleton { id: 2, name: "tail".into(), bones: vec![IrBone::new(0, -1, "t0", at([0.0, -59.0, 0.0]), 1.0)], root_count: 1 };
    let keys = IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 1, bone_id: 0 },
        path: AnimPath::Translation,
        interpolation: Interpolation::Step,
        times: vec![0.0, 0.5],
        values: vec![0.5, -60.0, 2.0, 0.5, -59.5, 2.5],
    };
    let child = IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 1, bone_id: 1 },
        path: AnimPath::Translation,
        interpolation: Interpolation::Linear,
        times: vec![0.0, 1.0],
        values: vec![0.0, 0.5, 0.0, 0.0, 0.7, 0.0],
    };
    let mut s = IrScene { skeletons: vec![a, b], animations: vec![IrAnimationClip { name: "bob".into(), channels: vec![keys, child] }], ..Default::default() };
    s.rig.symmetry = SymmetrySettings { normal: [2.0, 0.0, 0.0], offset: 0.5, ..Default::default() };
    s
}

#[test]
fn skeletons_no_node_carries_move_their_root_bones_keys_and_points() {
    let s = orphans();
    let (after, p) = place(&s, PlaceOptions::default());
    let d = p.offset;
    assert_shifted(&drawn_points(&s, None), &drawn_points(&after, None), d, "rest");
    grounded(&after, true);
    for t in [0.0, 0.3, 0.5, 1.0] {
        assert_shifted(&posed(&s, &s.animations[0], t), &posed(&after, &after.animations[0], t), d, &format!("clip at {t}"));
    }
    for (sb, ab) in s.skeletons.iter().flat_map(|k| &k.bones).zip(after.skeletons.iter().flat_map(|k| &k.bones)) {
        if sb.parent_index < 0 {
            assert_eq!(ab.rest_local.t, add(sb.rest_local.t, d));
            assert_eq!(ab.bind_local.t, add(sb.bind_local.t, d));
        } else {
            assert_eq!(ab.rest_local, sb.rest_local, "child bones keep their locals");
        }
    }
    let b = &after.skeletons[0].bones;
    let near = |v: &serde_json::Value, want: Vec3| (0..3).all(|k| (v[k].as_f64().unwrap() - want[k]).abs() < 1e-12);
    assert!(near(&b[1].extensions[RADIAL_KEY]["center"], add([0.5, -60.0, 2.0], d)));
    assert!(near(&b[2].extensions[RIGID_JOINT_KEY]["pivot"], add([2.0, -61.0, 2.0], d)));
    assert_eq!(b[1].extensions[RADIAL_KEY]["axis"], serde_json::json!([0.0, 1.0, 0.0]), "directions stay");
    // The plane follows the skeletons: offset along the normalised normal.
    assert!((after.rig.symmetry.offset - (0.5 + d[0])).abs() < 1e-12);
    assert_eq!(after.rig.symmetry.normal, [2.0, 0.0, 0.0]);
    // The child channel is relative to its parent: unchanged.
    assert_eq!(after.animations[0].channels[1], s.animations[0].channels[1]);
}

#[test]
fn a_skin_on_a_skeleton_no_node_shows_is_refused() {
    let mut s = orphans();
    let mut m = cube(1);
    m.skin = Some(IrSkinBinding {
        skeleton: 2,
        influences_per_vertex: vec![vec![Influence { bone_index: 0, weight: 1.0 }]; 8],
        inverse_bind_matrices: vec![bw_math::IDENTITY],
    });
    s.meshes.push(m);
    let err = place_on_grid(&s, PlaceOptions::default()).unwrap_err();
    assert_eq!(err.code, "PLACE_UNSHOWN_SKIN", "{err}");
    assert!(err.message.contains("cube1") && err.message.contains("tail"), "{err}");
}

#[test]
fn symmetry_stays_for_carried_skeletons_and_by_default() {
    // Default plane: unchanged (it is the world YZ plane, not a placed object).
    let s = orphans();
    let mut d = s.clone();
    d.rig.symmetry = SymmetrySettings::default();
    let (after, _) = place(&d, PlaceOptions::default());
    assert_eq!(after.rig.symmetry, SymmetrySettings::default());
    // Only carried skeletons: the plane is in skeleton space, which moved.
    let mut c = skinned_and_animated();
    c.rig.symmetry = SymmetrySettings { offset: 0.25, ..Default::default() };
    let (after, p) = place(&c, PlaceOptions::default());
    assert_eq!(after.rig.symmetry, c.rig.symmetry);
    assert!(!p.output.notes.iter().any(|n| n.contains("symmetry")), "{:?}", p.output.notes);
    // Both kinds: kept, and said so.
    let mut both = c.clone();
    both.skeletons.push(IrSkeleton { id: 99, name: "loose".into(), bones: vec![IrBone::new(0, -1, "x", at([0.0, -20.0, 0.0]), 1.0)], root_count: 1 });
    let (after, p) = place(&both, PlaceOptions::default());
    assert_eq!(after.rig.symmetry, both.rig.symmetry);
    assert!(p.output.notes.iter().any(|n| n.contains("symmetry plane")), "{:?}", p.output.notes);
}

#[test]
fn world_space_constraint_targets_poles_and_paths_move() {
    let mut s = skinned_and_animated();
    let sk = 7;
    s.skeletons[0].bones.push(IrBone::new(2, 1, "end", at([0.0, 0.0, 1.0]), 0.5));
    s.skeletons[0].bones[1].length = 1.0;
    s.skeletons[0].recount_roots();
    let ibm: Vec<Mat4> = s.skeletons[0].world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    s.meshes[0].skin.as_mut().unwrap().inverse_bind_matrices = ibm;
    let c = |id: u32, owner: u32, kind: ConstraintKind| IrConstraint {
        id,
        name: format!("c{id}"),
        owner: BoneKey { skeleton: sk, bone: owner },
        enabled: true,
        influence: 1.0,
        kind,
        properties: Default::default(),
    };
    let p = |v: Vec3| Target::Point { position: v };
    s.rig.constraints = vec![
        c(1, 2, ConstraintKind::TwoBoneIk { target: p([5.0, -18.6, 3.5]), pole: Some(p([5.0, -19.0, 6.0])) }),
        c(2, 0, ConstraintKind::Distance { target: p([4.0, -20.0, 2.0]), range: Range { min: 0.0, max: 0.5 } }),
        c(
            3,
            0,
            ConstraintKind::Aim { target: p([8.0, -20.0, 3.0]), aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: Some(p([4.0, -15.0, 3.0])) },
        ),
        c(4, 2, ConstraintKind::Path { points: vec![[4.0, -18.0, 3.0], [5.0, -18.0, 4.0]], closed: false, offset: 0.4, follow: true }),
        c(
            5,
            1,
            ConstraintKind::ChildOf { spaces: vec![Target::Node { node: 3 }, p([1.0, -18.0, 2.0])], offsets: vec![Trs::IDENTITY, Trs::IDENTITY], active: 1 },
        ),
        c(6, 1, ConstraintKind::LimitRotation { axes: [Some(Range { min: -0.5, max: 0.5 }), None, None] }),
    ];
    let (after, out) = place(&s, PlaceOptions::default());
    let d = out.offset;
    assert_shifted(&rest_with_constraints(&s), &rest_with_constraints(&after), d, "rest with constraints");
    for t in [0.0, 0.5, 1.0] {
        assert_shifted(&posed(&s, &s.animations[0], t), &posed(&after, &after.animations[0], t), d, &format!("clip at {t}"));
    }
    let ac = &after.rig.constraints;
    assert!(matches!(ac[0].kind, ConstraintKind::TwoBoneIk { target: Target::Point { position }, pole: Some(Target::Point { position: pole }) }
        if position == add([5.0, -18.6, 3.5], d) && pole == add([5.0, -19.0, 6.0], d)));
    assert!(matches!(&ac[3].kind, ConstraintKind::Path { points, .. } if points[1] == add([5.0, -18.0, 4.0], d)));
    assert!(matches!(&ac[4].kind, ConstraintKind::ChildOf { spaces, offsets, .. } if spaces[0] == Target::Node { node: 3 } && offsets[0] == Trs::IDENTITY));
    assert_eq!(ac[5], s.rig.constraints[5], "rotation limits stay");
}

#[test]
fn hidden_nodes_hidden_bones_and_stub_bones_are_counted_as_drawn() {
    let mut s = mesh_150_below();
    let mut deep = node(11, None, [0.0, -500.0, 0.0], None);
    deep.visible = false;
    s.nodes.push(deep);
    s.nodes.push(node(12, Some(11), [0.0, 0.0, 0.0], Some(1)));
    let b = drawn_bounds(&s);
    assert_eq!(b.meshes.unwrap().0[1], -150.5, "hidden subtrees are not drawn");
    assert_eq!(b.bones, None);
    // Skeleton-only: a zero-length bone is drawn as a stub; hidden bones are not.
    let mut sk = IrSkeleton {
        id: 1,
        name: "s".into(),
        bones: vec![IrBone::new(0, -1, "a", at([0.0, -3.0, 0.0]), 0.0), IrBone::new(1, -1, "b", at([0.0, -9.0, 0.0]), 1.0)],
        root_count: 2,
    };
    sk.bones[1].display.hidden = true;
    let s = IrScene { skeletons: vec![sk], ..Default::default() };
    let b = drawn_bounds(&s);
    assert_eq!(b.meshes, None);
    let (lo, hi) = b.bones.unwrap();
    assert!((lo[1] + 3.0).abs() < 1e-12 && (hi[1] - (-3.0 + BONE_STUB_LENGTH)).abs() < 1e-12, "{lo:?} {hi:?}");
    assert_eq!(b.placement(), b.bones, "skeleton-only scenes are placed by their bones");
    let (after, p) = place(&s, PlaceOptions::default());
    assert_eq!(p.offset, [0.0, 3.0, 0.0]);
    grounded(&after, true);
}

#[test]
fn bounds_use_the_rest_pose_and_default_morph_weights() {
    let mut s = mesh_150_below();
    let mut deltas = vec![[0.0f32; 3]; 8];
    deltas[0] = [0.0, -2.0, 0.0];
    s.meshes[0].blend_shapes.push(IrBlendShape { name: "drop".into(), position_deltas: deltas, normal_deltas: None, default_weight: 0.5 });
    assert_eq!(drawn_bounds(&s).meshes.unwrap().0[1], -151.5);
    // The rest pose, not the bind pose, of a skinned mesh.
    let mut k = skinned_and_animated();
    k.skeletons[0].bones[0].rest_local.t = [0.0, -1.0, 0.0];
    let lo = drawn_bounds(&k).meshes.unwrap().0[1];
    assert!((lo - (-20.0 - 1.0 + 0.5)).abs() < 1e-5, "{lo}");
}

#[test]
fn bad_scenes_are_refused_and_nothing_changes() {
    assert_eq!(place_on_grid(&IrScene::default(), PlaceOptions::default()).unwrap_err().code, "PLACE_EMPTY");
    let mut s = mesh_150_below();
    s.nodes.push(node(20, Some(21), [0.0; 3], None));
    s.nodes.push(node(21, Some(20), [0.0; 3], None));
    assert_eq!(place_on_grid(&s, PlaceOptions::default()).unwrap_err().code, "PLACE_NODE_CYCLE");
    assert_eq!(offset_scene(&mesh_150_below(), [f64::NAN, 0.0, 0.0]).unwrap_err().code, "PLACE_OFFSET_INVALID");
    let mut dup = skinned_and_animated();
    dup.animations.push(dup.animations[0].clone());
    assert_eq!(place_on_grid(&dup, PlaceOptions::default()).unwrap_err().code, "PLACE_CLIP_NAME_DUPLICATE");
}

#[test]
fn what_cannot_be_read_is_kept_and_reported() {
    let mut s = skinned_and_animated();
    s.rig.opaque_constraints.push(serde_json::json!({ "type": "future", "point": [0.0, -20.0, 0.0] }));
    s.extensions.data.insert("vendor:thing".into(), serde_json::json!({ "pos": [1, 2, 3] }));
    s.extensions.data.insert(LEGACY_ANIMATION_KEY.into(), serde_json::json!([]));
    s.animations[0].channels.push(IrAnimChannel {
        target: AnimTarget::Node { node: 1 },
        path: AnimPath::Translation,
        interpolation: Interpolation::Linear,
        times: vec![0.0],
        values: vec![1.0],
    });
    let (after, p) = place(&s, PlaceOptions::default());
    let notes = p.output.notes.join("\n");
    for want in ["1 constraint record", "vendor:thing", LEGACY_ANIMATION_KEY, "unreadable"] {
        assert!(notes.contains(want), "{want} in {notes}");
    }
    assert_eq!(after.rig.opaque_constraints, s.rig.opaque_constraints);
    assert_eq!(after.extensions, s.extensions);
    assert_eq!(after.animations[0].channels[3], s.animations[0].channels[3], "an unreadable channel is not touched");
}

#[test]
fn the_off_grid_rule_and_its_message() {
    let b = |lo: Vec3, hi: Vec3| off_grid(&(lo, hi));
    // 150 m below, centred.
    let o = b([-0.5, -151.0, -0.5], [0.5, -150.0, 0.5]).unwrap();
    assert!(o.off_ground && !o.off_center);
    assert_eq!(o.message(), "This model sits 151 m below the grid.");
    // Grounded, or within 5 cm / 5 % of the height: not off.
    assert_eq!(b([-0.5, 0.0, -0.5], [0.5, 1.0, 0.5]), None);
    assert_eq!(b([-0.5, -0.04, -0.5], [0.5, 0.3, 0.5]), None);
    assert_eq!(b([-0.5, -0.09, -0.5], [0.5, 1.9, 0.5]), None, "under 5 % of a 2 m model");
    assert!(b([-0.5, -0.11, -0.5], [0.5, 1.9, 0.5]).is_some(), "over 5 % of a 2 m model");
    let o = b([-0.5, 2.5, -0.5], [0.5, 3.5, 0.5]).unwrap();
    assert_eq!(o.message(), "This model floats 2.5 m above the grid.");
    // Centre: only when the origin is well outside the footprint.
    assert_eq!(b([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]), None);
    let o = b([30.0, 0.0, 40.0], [31.0, 1.0, 41.0]).unwrap();
    assert!(!o.off_ground && o.off_center);
    assert_eq!(o.message(), "This model sits 51 m from the grid centre.");
    let o = b([30.0, -175.0, 40.0], [31.0, -51.0, 41.0]).unwrap();
    assert_eq!(o.message(), "This model sits 175 m below the grid, 51 m from the grid centre.");
    assert_eq!(fmt_distance(0.081), "0.08 m");
}

#[test]
fn placement_is_deterministic() {
    let s = skinned_and_animated();
    assert_eq!(place_on_grid(&s, PlaceOptions::default()).unwrap(), place_on_grid(&s, PlaceOptions::default()).unwrap());
}
