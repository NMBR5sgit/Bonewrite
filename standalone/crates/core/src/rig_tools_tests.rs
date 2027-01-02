//! Bone tool tests: geometry, bookkeeping and exact undo for every tool.

use super::*;
use bw_ir::{BoneShape, IrAttribute, IrMesh, IrSkinBinding, SymmetrySettings};

const SK: SkeletonId = 1;
const EPS: f64 = 1e-9;

fn near(a: Vec3, b: Vec3, eps: f64) -> bool {
    length(sub(a, b)) <= eps
}

fn empty() -> IrScene {
    IrScene { skeletons: vec![IrSkeleton { id: SK, name: "rig".into(), bones: vec![], root_count: 0 }], ..Default::default() }
}

/// Apply a tool and check its inverse restores the scene exactly, then
/// re-apply. Returns the output for inspection.
fn run(s: &mut IrScene, tool: impl FnOnce(&IrScene) -> Result<ToolOutput, CmdError>) -> ToolOutput {
    let out = tool(s).unwrap_or_else(|e| panic!("{e}"));
    let before = s.clone();
    let inv = out.cmd.clone().apply(s).unwrap_or_else(|e| panic!("{e}"));
    let after = s.clone();
    inv.apply(s).unwrap();
    assert_eq!(*s, before, "undo restores exactly");
    out.cmd.clone().apply(s).unwrap();
    assert_eq!(*s, after, "redo is deterministic");
    out
}

fn sk(s: &IrScene) -> &IrSkeleton {
    s.skeleton(SK).unwrap()
}
fn by_name(s: &IrScene, name: &str) -> u32 {
    sk(s).bones.iter().find(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}")).id
}
fn world(s: &IrScene, id: u32) -> Mat4 {
    sk(s).world_rest_matrices()[sk(s).index_of(id).unwrap()]
}
fn head(s: &IrScene, id: u32) -> Vec3 {
    head_of(&world(s, id))
}
fn tail(s: &IrScene, id: u32) -> Vec3 {
    tail_of(&world(s, id), sk(s).bones[sk(s).index_of(id).unwrap()].length)
}
fn bone(s: &IrScene, id: u32) -> &IrBone {
    &sk(s).bones[sk(s).index_of(id).unwrap()]
}

/// Root spine (0,0,0)→(0,1,0) and a left arm chain from (0.2,1,0).
fn torso() -> IrScene {
    let mut s = empty();
    run(&mut s, |s| add_bone(s, SK, None, "spine", [0.0; 3], [0.0, 1.0, 0.0]));
    let spine = by_name(&s, "spine");
    run(&mut s, |s| chain_through_points(s, SK, Some(spine), "arm.L", &[[0.2, 1.0, 0.0], [0.6, 1.0, -0.1], [1.0, 1.0, 0.0]]));
    for (from, to) in [("arm.L_01", "upperarm.L"), ("arm.L_02", "forearm.L")] {
        let id = by_name(&s, from);
        run(&mut s, |_| Ok(ToolOutput { cmd: Cmd::RenameBone { skeleton: SK, bone_id: id, name: to.into() }, created: vec![], notes: vec![] }));
    }
    s
}

#[test]
fn naming_rules() {
    for (a, b) in [
        ("arm.L", "arm.R"),
        ("arm.r", "arm.l"),
        ("hand_l", "hand_r"),
        ("leg-R", "leg-L"),
        ("L_eye", "R_eye"),
        ("mixamorig:LeftArm", "mixamorig:RightArm"),
        ("RIGHT_FOOT", "LEFT_FOOT"),
        ("left_wing", "right_wing"),
    ] {
        assert_eq!(mirror_name(a).as_deref(), Some(b), "{a}");
        assert_eq!(mirror_name(b).as_deref(), Some(a), "{b} back");
    }
    for none in ["spine", "bright", "Lamp", "l", "head.C", ""] {
        assert_eq!(mirror_name(none), None, "{none}");
    }
    assert_eq!(next_in_sequence("spine_01"), "spine_02");
    assert_eq!(next_in_sequence("spine_09"), "spine_10");
    assert_eq!(next_in_sequence("tail"), "tail_01");
    assert_eq!(next_in_sequence("x99999999999999999999999"), "x99999999999999999999999_01");
}

#[test]
fn add_extrude_and_chain() {
    let mut s = empty();
    let o = run(&mut s, |s| add_bone(s, SK, None, "root", [0.0; 3], [0.0, 0.0, 2.0]));
    let root = o.created[0];
    assert!(near(tail(&s, root), [0.0, 0.0, 2.0], EPS));
    let o = run(&mut s, |s| extrude(s, SK, root, Some(0.5)));
    let child = o.created[0];
    assert_eq!(bone(&s, child).name, "root_01");
    assert_eq!(bone(&s, child).parent_index, 0);
    assert!(near(head(&s, child), [0.0, 0.0, 2.0], EPS) && near(tail(&s, child), [0.0, 0.0, 2.5], EPS));
    // Sibling = same parent as the selection.
    run(&mut s, |s| add_bone(s, SK, Some(root), "sib", [1.0, 0.0, 2.0], [1.0, 1.0, 2.0]));
    assert_eq!(sk(&s).root_count, 1);

    let pts = [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0], [1.0, 1.0, 1.0]];
    let o = run(&mut s, |s| chain_through_points(s, SK, None, "tentacle", &pts));
    assert_eq!(o.created.len(), 3);
    for (k, &b) in o.created.iter().enumerate() {
        assert!(near(head(&s, b), pts[k], 1e-9) && near(tail(&s, b), pts[k + 1], 1e-9), "segment {k}");
        assert_eq!(bone(&s, b).name, format!("tentacle_{:02}", k + 1));
    }
    // Parallel transport: no twist about the first segment's axis.
    let z0 = column(&world(&s, o.created[0]), 2);
    let z1 = column(&world(&s, o.created[1]), 2);
    assert!(near(z0, z1, 1e-9), "bend about Z keeps Z: {z0:?} {z1:?}");

    assert_eq!(add_bone(&s, SK, None, "x", [1.0; 3], [1.0; 3]).unwrap_err().code, "BONE_ZERO_LENGTH");
    assert_eq!(chain_through_points(&s, SK, None, "x", &[[0.0; 3]]).unwrap_err().code, "TOOL_ARG_INVALID");
    assert_eq!(add_bone(&s, 99, None, "x", [0.0; 3], [1.0; 3]).unwrap_err().code, "SKELETON_MISSING");
    assert_eq!(extrude(&s, SK, root, Some(-1.0)).unwrap_err().code, "TOOL_ARG_INVALID");
}

#[test]
fn split_and_merge() {
    let mut s = torso();
    let up = by_name(&s, "upperarm.L");
    let fore = by_name(&s, "forearm.L");
    let (h, t, fh) = (head(&s, up), tail(&s, up), head(&s, fore));
    let o = run(&mut s, |s| split_bone(s, SK, up, 3));
    assert_eq!(o.created.len(), 2);
    assert!(near(head(&s, up), h, EPS));
    let last = *o.created.last().unwrap();
    assert!(near(tail(&s, last), t, 1e-9), "segments span the original");
    assert_eq!(bone(&s, fore).parent_index as usize, sk(&s).index_of(last).unwrap(), "children move to the last segment");
    assert!(near(head(&s, fore), fh, 1e-9), "child did not move");
    assert_eq!(bone(&s, last).name, "upperarm.L_3");
    assert_eq!(split_bone(&s, SK, up, 1).unwrap_err().code, "TOOL_ARG_INVALID");

    // Merge the forearm into its parent: the parent reaches the hand.
    let mut s = torso();
    let (up, fore) = (by_name(&s, "upperarm.L"), by_name(&s, "forearm.L"));
    let hand_tail = tail(&s, fore);
    run(&mut s, |s| merge_into_parent(s, SK, fore));
    assert!(sk(&s).index_of(fore).is_none());
    assert!(near(tail(&s, up), hand_tail, 1e-9));
    assert_eq!(merge_into_parent(&s, SK, by_name(&s, "spine")).unwrap_err().code, "BONE_NO_PARENT");
}

#[test]
fn pivot_tail_roll_and_align() {
    let mut s = torso();
    let (up, fore) = (by_name(&s, "upperarm.L"), by_name(&s, "forearm.L"));
    let (t, fw) = (tail(&s, up), world(&s, fore));
    run(&mut s, |s| move_head(s, SK, up, [0.3, 1.2, 0.1]));
    assert!(near(head(&s, up), [0.3, 1.2, 0.1], EPS) && near(tail(&s, up), t, 1e-9), "tail kept");
    assert!(world(&s, fore).iter().zip(&fw).all(|(a, b)| (a - b).abs() < 1e-9), "child world kept");
    assert_eq!(move_head(&s, SK, up, t).unwrap_err().code, "BONE_ZERO_LENGTH");

    run(&mut s, |s| move_tail(s, SK, up, [0.3, 2.2, 0.1]));
    assert!(near(tail(&s, up), [0.3, 2.2, 0.1], 1e-9) && (bone(&s, up).length - 1.0).abs() < 1e-9);
    assert!(world(&s, fore).iter().zip(&fw).all(|(a, b)| (a - b).abs() < 1e-9));

    run(&mut s, |s| align_to_children(s, SK, up));
    let dir = normalize(sub(tail(&s, up), head(&s, up))).unwrap();
    let want = normalize(sub(head(&s, fore), head(&s, up))).unwrap();
    assert!(near(dir, want, 1e-9));
    assert_eq!(align_to_children(&s, SK, fore).unwrap_err().code, "TOOL_ARG_INVALID");

    let (h, t) = (head(&s, up), tail(&s, up));
    run(&mut s, |s| roll_bone(s, SK, up, 0.7));
    assert!(near(head(&s, up), h, 1e-9) && near(tail(&s, up), t, 1e-9), "roll keeps the endpoints");
    run(&mut s, |s| align_roll(s, SK, up, [0.0, 0.0, 1.0]));
    let w = world(&s, up);
    let y = normalize(column(&w, 1)).unwrap();
    let z = normalize(column(&w, 2)).unwrap();
    let flat = normalize(sub([0.0, 0.0, 1.0], scale(y, y[2]))).unwrap();
    assert!(near(z, flat, 1e-9), "Z towards +Z: {z:?} vs {flat:?}");
    assert!(world(&s, fore).iter().zip(&fw).all(|(a, b)| (a - b).abs() < 1e-9), "children never moved");
    assert_eq!(align_roll(&s, SK, up, y).unwrap_err().code, "TOOL_ARG_INVALID");
}

#[test]
fn reverse_chain_swaps_ends_and_hierarchy() {
    let mut s = torso();
    let (spine, up, fore) = (by_name(&s, "spine"), by_name(&s, "upperarm.L"), by_name(&s, "forearm.L"));
    // An off-chain child of the upper arm must stay put.
    run(&mut s, |s| add_bone(s, SK, Some(up), "elbow_pad", [0.6, 1.1, -0.1], [0.6, 1.3, -0.1]));
    let pad = by_name(&s, "elbow_pad");
    let pad_w = world(&s, pad);
    let (uh, ut, fh, ft) = (head(&s, up), tail(&s, up), head(&s, fore), tail(&s, fore));
    run(&mut s, |s| reverse_chain(s, SK, up, fore));
    assert!(near(head(&s, fore), ft, 1e-9) && near(tail(&s, fore), fh, 1e-9));
    assert!(near(head(&s, up), ut, 1e-9) && near(tail(&s, up), uh, 1e-9));
    let parent_id = |b| sk(&s).bones.get(bone(&s, b).parent_index as usize).map(|p| p.id);
    assert_eq!(parent_id(fore), Some(spine));
    assert_eq!(parent_id(up), Some(fore));
    assert!(world(&s, pad).iter().zip(&pad_w).all(|(a, b)| (a - b).abs() < 1e-9), "off-chain child kept");
    assert_eq!(reverse_chain(&s, SK, pad, spine).unwrap_err().code, "TOOL_ARG_INVALID");
}

fn constraint(id: u32, owner: u32, kind: ConstraintKind) -> IrConstraint {
    IrConstraint { id, name: format!("{}.L", kind.type_name()), owner: BoneKey { skeleton: SK, bone: owner }, enabled: true, influence: 1.0, kind, properties: Default::default() }
}

#[test]
fn mirror_copies_bones_and_constraints() {
    let mut s = torso();
    let (spine, up, fore) = (by_name(&s, "spine"), by_name(&s, "upperarm.L"), by_name(&s, "forearm.L"));
    // A separate IK control root (mirrored too) and assorted constraints.
    run(&mut s, |s| add_bone(s, SK, None, "ik_hand.L", [1.0, 1.0, 0.0], [1.0, 1.2, 0.0]));
    let ctl = by_name(&s, "ik_hand.L");
    let cs = [
        constraint(0, fore, ConstraintKind::TwoBoneIk { target: Target::Bone { skeleton: SK, bone: ctl }, pole: Some(Target::Point { position: [0.6, 1.0, -1.0] }) }),
        constraint(1, fore, ConstraintKind::Hinge { axis: [0.0, 0.0, 1.0], limits: Some(Range { min: 0.0, max: 2.5 }), spring: None, damping: None }),
        constraint(2, up, ConstraintKind::LimitRotation { axes: [Some(Range { min: -0.5, max: 0.5 }), Some(Range { min: -0.2, max: 0.8 }), None] }),
        constraint(3, up, ConstraintKind::Driver { source: DriverSource::Attribute { name: "lift".into() }, channel: Channel::RotateZ, ratio: 2.0, offset: 0.1, clamp: Some(Range { min: 0.0, max: 1.0 }) }),
        constraint(4, up, ConstraintKind::Aim { target: Target::Point { position: [2.0, 1.0, 0.0] }, aim_axis: [1.0, 0.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None }),
        constraint(5, fore, ConstraintKind::ChildOf { spaces: vec![Target::Bone { skeleton: SK, bone: spine }], offsets: vec![Trs::IDENTITY], active: 0 }),
    ];
    s.rig.attributes.push(IrAttribute { name: "lift".into(), value: 0.0, default: 0.0, range: None });
    for c in cs {
        run(&mut s, |_| Ok(ToolOutput { cmd: Cmd::AddConstraint { constraint: c, index: None }, created: vec![], notes: vec![] }));
    }
    let o = run(&mut s, |s| mirror_bones(s, SK, &[up, ctl, fore]));
    assert_eq!(o.created.len(), 3, "fore is inside up's subtree: {:?}", o.notes);
    let (up_r, fore_r, ctl_r) = (by_name(&s, "upperarm.R"), by_name(&s, "forearm.R"), by_name(&s, "ik_hand.R"));
    let m = |p: Vec3| [-p[0], p[1], p[2]];
    for (l, r) in [(up, up_r), (fore, fore_r), (ctl, ctl_r)] {
        assert!(near(head(&s, r), m(head(&s, l)), 1e-9) && near(tail(&s, r), m(tail(&s, l)), 1e-9), "{}", bone(&s, r).name);
        assert_eq!(bone(&s, l).symmetry_partner, Some(r));
        assert_eq!(bone(&s, r).symmetry_partner, Some(l));
        assert_eq!((bone(&s, l).side, bone(&s, r).side), (BoneSide::Left, BoneSide::Right));
        let w = world(&s, r);
        let det = dot(cross(column(&w, 0), column(&w, 1)), column(&w, 2));
        assert!(det > 0.0, "right-handed frame");
        // Bone-local X flips, Y and Z reflect.
        assert!(near(column(&w, 0), scale(m(column(&world(&s, l), 0)), -1.0), 1e-9));
    }
    assert_eq!(sk(&s).bones[sk(&s).index_of(up_r).unwrap()].parent_index as usize, sk(&s).index_of(spine).unwrap(), "attached to the centre spine");

    let copies: Vec<&IrConstraint> = s.rig.constraints.iter().filter(|c| c.owner.bone == up_r || c.owner.bone == fore_r).collect();
    assert_eq!(copies.len(), 6);
    assert!(copies.iter().all(|c| c.name.ends_with(".R")), "renamed");
    let find = |ty: &str| copies.iter().find(|c| c.kind.type_name() == ty).unwrap().kind.clone();
    let ConstraintKind::TwoBoneIk { target, pole } = find("two_bone_ik") else { unreachable!() };
    assert_eq!(target, Target::Bone { skeleton: SK, bone: ctl_r }, "retargeted to the mirrored control");
    assert_eq!(pole, Some(Target::Point { position: [-0.6, 1.0, -1.0] }));
    // Rotation about local Z: axial → (x, -y, -z) in the mirrored frame.
    let ConstraintKind::Hinge { axis, limits, .. } = find("hinge") else { unreachable!() };
    assert!(near(axis, [0.0, 0.0, -1.0], 1e-9), "{axis:?}");
    assert_eq!(limits, Some(Range { min: 0.0, max: 2.5 }));
    let ConstraintKind::LimitRotation { axes } = find("limit_rotation") else { unreachable!() };
    assert_eq!(axes[0], Some(Range { min: -0.5, max: 0.5 }));
    let y = axes[1].unwrap();
    assert!((y.min + 0.8).abs() < 1e-12 && (y.max - 0.2).abs() < 1e-12, "Y range negated: {y:?}");
    let ConstraintKind::Driver { ratio, offset, clamp, .. } = find("driver") else { unreachable!() };
    assert_eq!((ratio, offset), (-2.0, -0.1));
    assert_eq!(clamp, Some(Range { min: -1.0, max: 0.0 }));
    let ConstraintKind::Aim { target, aim_axis, .. } = find("aim") else { unreachable!() };
    assert_eq!(target, Target::Point { position: [-2.0, 1.0, 0.0] });
    assert!(near(aim_axis, [-1.0, 0.0, 0.0], 1e-9));
    let ConstraintKind::ChildOf { offsets, .. } = find("child_of") else { unreachable!() };
    let back = mat4_mul(&world(&s, spine), &offsets[0].to_mat4());
    assert!(back.iter().zip(&world(&s, fore_r)).all(|(a, b)| (a - b).abs() < 1e-9), "offset re-captured at rest");
    assert!(bw_ir::validate(&s).iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{:?}", bw_ir::validate(&s));

    // Mirroring again skips paired bones; auto-pairing finds the same pairs.
    let again = mirror_bones(&s, SK, &[up]).unwrap();
    assert!(again.created.is_empty() && !again.notes.is_empty());
    let mut unpaired = s.clone();
    for b in unpaired.skeletons[0].bones.iter_mut() {
        (b.symmetry_partner, b.side) = (None, BoneSide::None);
    }
    run(&mut unpaired, |unpaired| auto_pair_symmetry(unpaired, SK));
    for b in &sk(&s).bones {
        let u = &unpaired.skeletons[0].bones[sk(&s).index_of(b.id).unwrap()];
        assert_eq!(u.symmetry_partner, b.symmetry_partner, "{}", b.name);
    }
    assert_eq!(bone(&unpaired, spine).side, BoneSide::Center);
}

#[test]
fn mirror_on_other_planes_and_unnamed_bones() {
    let mut s = empty();
    s.rig.symmetry = SymmetrySettings { normal: [0.0, 0.0, 2.0], offset: 1.0, tolerance: 1e-3, linked: false };
    run(&mut s, |s| add_bone(s, SK, None, "fin", [0.0, 0.0, 2.0], [0.0, 1.0, 3.0]));
    let fin = by_name(&s, "fin");
    let o = run(&mut s, |s| mirror_bones(s, SK, &[fin]));
    let copy = o.created[0];
    assert_eq!(bone(&s, copy).name, "fin_mirror");
    assert!(o.notes.iter().any(|n| n.contains("_mirror")));
    assert!(near(head(&s, copy), [0.0, 0.0, 0.0], 1e-9) && near(tail(&s, copy), [0.0, 1.0, -1.0], 1e-9));
    s.rig.symmetry.normal = [0.0; 3];
    assert_eq!(mirror_bones(&s, SK, &[fin]).unwrap_err().code, "SYMMETRY_INVALID");
}

#[test]
fn radial_array_and_linked_edits() {
    let mut s = empty();
    run(&mut s, |s| add_bone(s, SK, None, "body", [0.0; 3], [0.0, 0.5, 0.0]));
    let body = by_name(&s, "body");
    run(&mut s, |s| chain_through_points(s, SK, Some(body), "leg", &[[0.5, 0.0, 0.0], [1.0, 0.5, 0.0], [1.5, -0.5, 0.0]]));
    let leg = by_name(&s, "leg_01");
    let o = run(&mut s, |s| radial_array(s, SK, leg, 4, [0.0, 1.0, 0.0], [0.0; 3]));
    assert_eq!(o.created.len(), 6, "3 copies × 2 bones");
    let quarter = by_name(&s, "leg_01_2");
    assert!(near(head(&s, quarter), [0.0, 0.0, -0.5], 1e-9), "{:?}", head(&s, quarter));
    assert!(near(tail(&s, by_name(&s, "leg_02_3")), [-1.5, -0.5, 0.0], 1e-9));
    assert_eq!(bone(&s, by_name(&s, "leg_01_4")).extensions[RADIAL_KEY]["source"], leg);
    assert_eq!(sk(&s).bones[sk(&s).index_of(quarter).unwrap()].parent_index, 0, "attached to the body");

    // Edit the original: copies follow.
    let mut w = world(&s, leg);
    w[13] += 0.25;
    let local = Trs::from_mat4(&mat4_mul(&mat4_inverse(&world(&s, body)).unwrap(), &w)).0;
    Cmd::SetBoneLocals { skeleton: SK, bone_id: leg, rest_local: local, bind_local: local }.apply(&mut s).unwrap();
    let o = run(&mut s, |s| linked_edits(s, SK, leg).map(|o| o.expect("copies follow")));
    assert_eq!(o.cmd.label(), "linked_edit");
    assert!(near(head(&s, quarter), [0.0, 0.25, -0.5], 1e-9), "{:?}", head(&s, quarter));
    assert!(linked_edits(&s, SK, body).unwrap().is_none());
    assert_eq!(radial_array(&s, SK, leg, 1, [0.0, 1.0, 0.0], [0.0; 3]).unwrap_err().code, "TOOL_ARG_INVALID");

    // Linked mirror editing follows the partner only when enabled.
    let mut s = torso();
    let up = by_name(&s, "upperarm.L");
    run(&mut s, |s| mirror_bones(s, SK, &[up]));
    let up_r = by_name(&s, "upperarm.R");
    run(&mut s, |s| move_tail(s, SK, up, [0.6, 1.5, 0.0]));
    assert!(linked_edits(&s, SK, up).unwrap().is_none(), "not linked");
    s.rig.symmetry.linked = true;
    run(&mut s, |s| linked_edits(s, SK, up).map(|o| o.unwrap()));
    assert!(near(tail(&s, up_r), [-0.6, 1.5, 0.0], 1e-9), "{:?}", tail(&s, up_r));
}

#[test]
fn delete_cleans_references() {
    let mut s = torso();
    let (up, fore) = (by_name(&s, "upperarm.L"), by_name(&s, "forearm.L"));
    run(&mut s, |s| mirror_bones(s, SK, &[up]));
    s.rig.constraints.push(constraint(50, fore, ConstraintKind::Fixed));
    s.rig.constraints.push(constraint(51, by_name(&s, "spine"), ConstraintKind::CopyTransform { source: Target::Bone { skeleton: SK, bone: fore }, location: true, rotation: true, scale: false }));
    s.rig.selection_sets.push(SelectionSet { name: "arm".into(), bones: vec![BoneKey { skeleton: SK, bone: up }, BoneKey { skeleton: SK, bone: fore }] });
    let driver = |id: u32, bone: u32| bw_ir::IrPoseDriver { id, name: format!("d{id}"), bone: BoneKey { skeleton: SK, bone }, enabled: true, mode: Default::default(), radius: None, poses: Vec::new() };
    s.rig.pose_drivers.push(driver(60, fore));
    let mut d61 = driver(61, up);
    d61.poses.push(bw_ir::DriverPose { rotation: bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 1.0), morphs: Vec::new(), bones: vec![bw_ir::BoneScaleBinding { bone: BoneKey { skeleton: SK, bone: fore }, scale: [2.0, 1.0, 1.0], weight: 1.0 }] });
    s.rig.pose_drivers.push(d61);
    let fore_r = by_name(&s, "forearm.R");
    let before = s.clone();
    let o = delete_bones(&s, SK, &[fore]).unwrap();
    let inv = o.cmd.clone().apply(&mut s).unwrap();
    assert_eq!(s.rig.pose_drivers.iter().map(|d| d.id).collect::<Vec<_>>(), [61], "the deleted bone's pose driver goes, the other stays");
    assert!(o.notes.iter().any(|n| n.contains("removed pose driver 'd60'")), "{:?}", o.notes);
    assert!(s.rig.pose_drivers[0].poses[0].bones.is_empty(), "the other driver stops scaling the deleted bone");
    assert!(o.notes.iter().any(|n| n.contains("'d61' no longer scales")), "{:?}", o.notes);
    let mut back = s.clone();
    inv.apply(&mut back).unwrap();
    assert_eq!(back.rig.pose_drivers, before.rig.pose_drivers, "undo restores it in place");
    assert!(s.rig.constraint(50).is_none(), "owned constraint removed");
    assert!(s.rig.constraint(51).is_some(), "constraint targeting it kept");
    assert!(o.notes.iter().any(|n| n.contains("targets a deleted bone")), "{:?}", o.notes);
    assert!(o.notes.iter().any(|n| n.contains("removed constraint")));
    assert_eq!(bone(&s, fore_r).symmetry_partner, None);
    assert_eq!(s.rig.selection_sets[0].bones, [BoneKey { skeleton: SK, bone: up }]);
    assert_eq!(delete_bones(&s, SK, &[fore]).unwrap_err().code, "BONE_MISSING");
}

#[test]
fn rename_in_batch() {
    let mut s = torso();
    let ids: Vec<u32> = sk(&s).bones.iter().map(|b| b.id).collect();
    s.skeletons[0].bones[1].side = BoneSide::Left;
    let rule = RenameRule { find: ".L".into(), replace: String::new(), template: "{side}_{name}_{n2}".into() };
    run(&mut s, |s| batch_rename(s, SK, &ids, &rule));
    let names: Vec<&str> = sk(&s).bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["_spine_01", "L_upperarm_02", "_forearm_03"]);
    let bad = RenameRule { template: " ".into(), ..Default::default() };
    assert_eq!(batch_rename(&s, SK, &ids, &bad).unwrap_err().code, "TOOL_ARG_INVALID");
    // Same names: an empty batch.
    let o = batch_rename(&s, SK, &ids, &RenameRule::default()).unwrap();
    assert_eq!(o.cmd, Cmd::Batch { label: "batch_rename".into(), cmds: vec![] });
}

#[test]
fn bound_skeletons_keep_their_bind_pose() {
    let mut s = torso();
    let ibm: Vec<Mat4> = sk(&s).world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    s.meshes.push(IrMesh {
        id: 4,
        name: "m".into(),
        positions: vec![[0.0; 3]],
        indices: vec![],
        skin: Some(IrSkinBinding { skeleton: SK, inverse_bind_matrices: ibm, influences_per_vertex: vec![vec![]] }),
        ..Default::default()
    });
    let up = by_name(&s, "upperarm.L");
    let bind: Vec<Trs> = sk(&s).bones.iter().map(|b| b.bind_local).collect();
    let o = run(&mut s, |s| move_head(s, SK, up, [0.3, 1.2, 0.0]));
    assert_eq!(sk(&s).bones.iter().map(|b| b.bind_local).collect::<Vec<_>>(), bind, "bind untouched");
    assert!(o.notes.is_empty());
    let o = run(&mut s, |s| split_bone(s, SK, up, 2));
    assert!(o.notes.iter().any(|n| n.contains("weights")));
    assert_eq!(s.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices.len(), sk(&s).bones.len(), "IBM per bone");
    let b = &sk(&s).bones[0];
    let moved = Trs { t: [5.0, 0.0, 0.0], ..b.bind_local };
    let err = Cmd::SetBoneLocals { skeleton: SK, bone_id: b.id, rest_local: b.rest_local, bind_local: moved }.apply(&mut s.clone()).unwrap_err();
    assert_eq!(err.code, "BONE_BIND_LOCKED");
}

#[test]
fn rig_commands_validate_and_invert() {
    let mut s = torso();
    let up = by_name(&s, "upperarm.L");
    let key = BoneKey { skeleton: SK, bone: up };
    let undo = |s: &mut IrScene, c: Cmd| {
        let before = s.clone();
        let inv = c.apply(s).unwrap();
        let after = s.clone();
        inv.apply(s).unwrap();
        assert_eq!(*s, before);
        after
    };
    let c = constraint(7, up, ConstraintKind::Fixed);
    s = undo(&mut s, Cmd::AddConstraint { constraint: c.clone(), index: None });
    assert_eq!(Cmd::AddConstraint { constraint: c.clone(), index: None }.apply(&mut s.clone()).unwrap_err().code, "CONSTRAINT_EXISTS");
    s = undo(&mut s, Cmd::AddConstraint { constraint: IrConstraint { id: 8, ..c.clone() }, index: Some(0) });
    assert_eq!(s.rig.constraints[0].id, 8, "inserted at the index");
    undo(&mut s, Cmd::RemoveConstraint { id: 8 });
    s = undo(&mut s, Cmd::SetConstraint { constraint: IrConstraint { influence: 0.5, ..c.clone() } });
    assert_eq!(s.rig.constraint(7).unwrap().influence, 0.5);
    let bad = |c: IrConstraint| Cmd::SetConstraint { constraint: c }.apply(&mut s.clone()).unwrap_err().code;
    assert_eq!(bad(IrConstraint { influence: 2.0, ..c.clone() }), "CONSTRAINT_INFLUENCE");
    assert_eq!(bad(IrConstraint { owner: BoneKey { skeleton: SK, bone: 99 }, ..c.clone() }), "CONSTRAINT_OWNER_MISSING");
    assert_eq!(bad(IrConstraint { id: 99, ..c.clone() }), "CONSTRAINT_MISSING");
    assert_eq!(Cmd::RemoveConstraint { id: 99 }.apply(&mut s.clone()).unwrap_err().code, "CONSTRAINT_MISSING");

    let attr = IrAttribute { name: "open".into(), value: 0.2, default: 0.0, range: Some(Range { min: 0.0, max: 1.0 }) };
    s = undo(&mut s, Cmd::SetAttribute { name: "open".into(), attribute: Some(attr.clone()), index: None });
    s = undo(&mut s, Cmd::SetAttribute { name: "open".into(), attribute: Some(IrAttribute { value: 0.9, ..attr.clone() }), index: None });
    assert_eq!(s.rig.attributes[0].value, 0.9);
    undo(&mut s, Cmd::SetAttribute { name: "open".into(), attribute: None, index: None });
    let attr_err = |a: Option<IrAttribute>, name: &str| Cmd::SetAttribute { name: name.into(), attribute: a, index: None }.apply(&mut s.clone()).unwrap_err().code;
    assert_eq!(attr_err(None, "nope"), "ATTRIBUTE_MISSING");
    assert_eq!(attr_err(Some(attr.clone()), "other"), "ATTRIBUTE_NAME_MISMATCH");
    assert_eq!(attr_err(Some(IrAttribute { value: f64::NAN, ..attr.clone() }), "open"), "ATTRIBUTE_NON_FINITE");
    assert_eq!(attr_err(Some(IrAttribute { range: Some(Range { min: 1.0, max: 0.0 }), ..attr.clone() }), "open"), "RANGE_INVALID");

    let set = SelectionSet { name: "arms".into(), bones: vec![key] };
    s = undo(&mut s, Cmd::SetSelectionSet { name: "arms".into(), set: Some(set.clone()), index: None });
    undo(&mut s, Cmd::SetSelectionSet { name: "arms".into(), set: None, index: None });
    assert_eq!(Cmd::SetSelectionSet { name: "x".into(), set: Some(set), index: None }.apply(&mut s.clone()).unwrap_err().code, "SELECTION_SET_NAME_MISMATCH");

    s = undo(&mut s, Cmd::SetSymmetry { settings: SymmetrySettings { linked: true, ..Default::default() } });
    assert!(s.rig.symmetry.linked);
    let sym_err = Cmd::SetSymmetry { settings: SymmetrySettings { tolerance: -1.0, ..Default::default() } }.apply(&mut s.clone()).unwrap_err();
    assert_eq!(sym_err.code, "SYMMETRY_INVALID");

    let mut p = BoneProps::of(bone(&s, up));
    p.display.shape = BoneShape::Circle;
    p.deform = false;
    s = undo(&mut s, Cmd::SetBoneProps { skeleton: SK, bone_id: up, props: p.clone() });
    assert!(!bone(&s, up).deform);
    let props_err = |f: &dyn Fn(&mut BoneProps)| {
        let mut q = p.clone();
        f(&mut q);
        Cmd::SetBoneProps { skeleton: SK, bone_id: up, props: q }.apply(&mut s.clone()).unwrap_err().code
    };
    assert_eq!(props_err(&|q| q.symmetry_partner = Some(up)), "BONE_PARTNER_INVALID");
    assert_eq!(props_err(&|q| q.symmetry_partner = Some(999)), "BONE_PARTNER_INVALID");
    assert_eq!(props_err(&|q| q.length = f64::INFINITY), "BONE_PROPS_INVALID");
    assert_eq!(props_err(&|q| q.display.size = 0.0), "BONE_PROPS_INVALID");
    assert_eq!(props_err(&|q| q.limits = Some(bw_ir::JointLimits { lower: 1.0, upper: 0.0 })), "BONE_PROPS_INVALID");
    assert_eq!(
        props_err(&|q| {
            q.extensions.insert("bad".into(), serde_json::json!(1));
        }),
        "EXT_KEY_INVALID"
    );
    // Commands survive the journal's JSON round trip.
    let c = Cmd::SetBoneProps { skeleton: SK, bone_id: up, props: p };
    let back: Cmd = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
    assert_eq!(back, c);
}

#[test]
fn new_constraints_have_usable_defaults() {
    let mut s = torso();
    let fore = by_name(&s, "forearm.L");
    let spine = by_name(&s, "spine");
    let owner = BoneKey { skeleton: SK, bone: fore };
    for ty in CONSTRAINT_TYPES {
        let target = (ty != "two_bone_ik").then_some(Target::Bone { skeleton: SK, bone: spine });
        let out = run(&mut s, |s| new_constraint(s, owner, ty, target));
        assert!(out.created.is_empty());
        let c = s.rig.constraints.last().unwrap();
        assert_eq!(c.kind.type_name(), ty);
        assert_eq!(c.owner, owner);
    }
    assert_eq!(s.rig.constraints.len(), CONSTRAINT_TYPES.len());
    let names: std::collections::BTreeSet<_> = s.rig.constraints.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names.len(), CONSTRAINT_TYPES.len(), "unique names");
    // The default IK target is the owner's own tail.
    let ConstraintKind::TwoBoneIk { target: Target::Point { position }, .. } = s.rig.constraints[0].kind else { panic!() };
    assert!(near(position, tail(&s, fore), 1e-9));
    // Child-of captures the rest offset: space world × offset = owner world.
    let child_of = s.rig.constraints.iter().find(|c| c.kind.type_name() == "child_of").expect("child_of");
    let ConstraintKind::ChildOf { offsets, .. } = &child_of.kind else { panic!() };
    let m = mat4_mul(&world(&s, spine), &offsets[0].to_mat4());
    assert!(m.iter().zip(world(&s, fore).iter()).all(|(a, b)| (a - b).abs() < 1e-9));
    // A second constraint of the same type gets a fresh name.
    run(&mut s, |s| new_constraint(s, owner, "aim", None));
    assert_eq!(s.rig.constraints.last().unwrap().name, "forearm.L_aim_2");
    // Errors.
    assert_eq!(new_constraint(&s, owner, "nope", None).unwrap_err().code, "TOOL_ARG_INVALID");
    assert_eq!(new_constraint(&s, owner, "driver", None).unwrap_err().code, "TOOL_ARG_INVALID", "no source");
    s.rig.attributes.push(IrAttribute { name: "open".into(), value: 0.0, default: 0.0, range: None });
    let out = new_constraint(&s, owner, "driver", None).unwrap();
    let Cmd::Batch { cmds, .. } = &out.cmd else { panic!() };
    let Cmd::AddConstraint { constraint, .. } = &cmds[0] else { panic!() };
    assert!(matches!(&constraint.kind, ConstraintKind::Driver { source: DriverSource::Attribute { name }, .. } if name == "open"));
    assert!(new_constraint(&s, BoneKey { skeleton: SK, bone: 999 }, "aim", None).is_err());
}
#[test]
fn duplicate_subtree_places_renames_and_copies_constraints() {
    let mut s = torso();
    let (up, fore) = (by_name(&s, "upperarm.L"), by_name(&s, "forearm.L"));
    run(&mut s, |s| add_bone(s, SK, None, "ik_hand.L", [1.0, 1.0, 0.0], [1.0, 1.2, 0.0]));
    let ctl = by_name(&s, "ik_hand.L");
    let ik = constraint(0, fore, ConstraintKind::TwoBoneIk { target: Target::Bone { skeleton: SK, bone: ctl }, pole: Some(Target::Point { position: [0.6, 1.0, -1.0] }) });
    run(&mut s, |_| Ok(ToolOutput { cmd: Cmd::AddConstraint { constraint: ik, index: None }, created: vec![], notes: vec![] }));

    // Rigid translation: names via the closure, constraint moves with the copy.
    let place = Placement::translation([0.0, 0.0, 2.0]);
    let o = run(&mut s, |s| duplicate_subtree(s, SK, up, &place, None, &|n| format!("{n}_dup")));
    assert_eq!(o.created.len(), 2, "upper arm and forearm");
    let (up2, fore2) = (by_name(&s, "upperarm.L_dup"), by_name(&s, "forearm.L_dup"));
    assert_eq!(o.created, vec![up2, fore2], "created follows the subtree order");
    assert!(near(head(&s, up2), [0.2, 1.0, 2.0], EPS) && near(tail(&s, fore2), [1.0, 1.0, 2.0], EPS));
    assert_eq!(sk(&s).bones[sk(&s).index_of(up2).unwrap()].parent_index, -1, "no attach: a new root");
    let copy = s.rig.constraints.iter().find(|c| c.owner.bone == fore2).expect("constraint copied");
    assert_eq!(copy.name, "two_bone_ik.L_dup");
    let ConstraintKind::TwoBoneIk { target, pole } = &copy.kind else { panic!() };
    assert_eq!(*target, Target::Bone { skeleton: SK, bone: ctl }, "outside target kept");
    assert_eq!(*pole, Some(Target::Point { position: [0.6, 1.0, 1.0] }), "points follow the copy");
    assert!(o.notes.is_empty(), "{:?}", o.notes);

    // Mirror attaches under the given bone and flips the side.
    let spine = by_name(&s, "spine");
    let mirror = Placement::mirror([1.0, 0.0, 0.0], 0.0).unwrap();
    let o = run(&mut s, |s| duplicate_subtree(s, SK, up, &mirror, Some(spine), &|n| mirror_name(n).unwrap_or_else(|| n.to_string())));
    let up_r = by_name(&s, "upperarm.R");
    assert_eq!(o.created.len(), 2);
    assert_eq!(bone(&s, up_r).side, BoneSide::None, "side None has no opposite");
    assert!(near(head(&s, up_r), [-0.2, 1.0, 0.0], EPS));
    assert_eq!(bone(&s, up_r).symmetry_partner, None, "partners are not linked");
    assert_eq!(sk(&s).bones[sk(&s).index_of(up_r).unwrap()].parent_index as usize, sk(&s).index_of(spine).unwrap());

    // Errors: missing root/attach, attach inside the copied subtree.
    assert_eq!(duplicate_subtree(&s, SK, 999, &place, None, &|n| n.into()).unwrap_err().code, "BONE_MISSING");
    assert_eq!(duplicate_subtree(&s, SK, up, &place, Some(999), &|n| n.into()).unwrap_err().code, "BONE_MISSING");
    assert_eq!(duplicate_subtree(&s, SK, up, &place, Some(fore), &|n| n.into()).unwrap_err().code, "TOOL_ARG_INVALID");
}

#[test]
fn eyes_component_adds_an_eye_look_at_constraint() {
    let mut s = torso();
    let spine = by_name(&s, "spine");
    let key = BoneKey { skeleton: SK, bone: spine };
    run(&mut s, |s| new_component(s, key, "eyes", None));
    let c = s.rig.constraints.iter().find(|c| c.name == "spine_eyes").expect("the eyes constraint");
    assert!(matches!(c.kind, ConstraintKind::EyeLookAt { cone, .. } if (cone - 0.5).abs() < EPS), "{:?}", c.kind);
    // The same component as a plain constraint type, with a point target.
    run(&mut s, |s| new_constraint(s, key, "eye_look_at", Some(Target::Point { position: [0.0, 1.0, 2.0] })));
    let c = s.rig.constraints.iter().find(|c| c.name == "spine_eye_look_at").expect("the constraint");
    assert!(matches!(c.kind, ConstraintKind::EyeLookAt { target: Target::Point { position: [0.0, 1.0, 2.0] }, .. }), "{:?}", c.kind);
}
