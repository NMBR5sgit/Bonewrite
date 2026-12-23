//! Rigid flood-fill binding tests.

use super::*;
use bw_ir::{Channel, IrBone, IrMesh, IrNode, IrSkeleton};
use bw_math::{Quat, Trs, mat4_mul, mat4_transform_point, quat_from_axis_angle, quat_mul, quat_rotate};
use bw_rig_engine::{Deformed, ScenePose, apply_constraints, deform_mesh, read_channel};

type Geo = (Vec<[f32; 3]>, Vec<u32>);

const MESH: MeshId = 1;

fn boxed(c: [f32; 3], h: [f32; 3]) -> Geo {
    let mut p = Vec::new();
    for i in 0..8u32 {
        let s = |bit: u32, k: usize| if i & bit != 0 { c[k] + h[k] } else { c[k] - h[k] };
        p.push([s(1, 0), s(2, 1), s(4, 2)]);
    }
    let quads = [[0, 1, 3, 2], [4, 6, 7, 5], [0, 4, 5, 1], [2, 3, 7, 6], [0, 2, 6, 4], [1, 5, 7, 3]];
    let mut idx = Vec::new();
    for q in quads {
        idx.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]]);
    }
    (p, idx)
}

/// Closed capped cylinder about local Y, then axes permuted so the cylinder
/// runs along `axis` (0 = X, 1 = Y, 2 = Z).
fn cylinder(c: [f32; 3], r: f32, half: f32, axis: usize) -> Geo {
    let segs = 16u32;
    let mut p = Vec::new();
    for y in [-half, half] {
        for j in 0..segs {
            let a = std::f32::consts::TAU * j as f32 / segs as f32;
            p.push([r * a.cos(), y, r * a.sin()]);
        }
    }
    p.push([0.0, -half, 0.0]);
    p.push([0.0, half, 0.0]);
    let mut idx = Vec::new();
    for j in 0..segs {
        let (a, b) = (j, (j + 1) % segs);
        let (c0, d) = (a + segs, b + segs);
        idx.extend_from_slice(&[a, c0, b, b, c0, d]);
        idx.extend_from_slice(&[2 * segs, a, b]);
        idx.extend_from_slice(&[2 * segs + 1, d, c0]);
    }
    let p = p
        .into_iter()
        .map(|q| {
            let q = match axis {
                0 => [q[1], q[0], q[2]],
                2 => [q[0], q[2], q[1]],
                _ => q,
            };
            [q[0] + c[0], q[1] + c[1], q[2] + c[2]]
        })
        .collect();
    (p, idx)
}

fn merge(parts: Vec<Geo>) -> Geo {
    let mut p = Vec::new();
    let mut idx = Vec::new();
    for (pp, ii) in parts {
        let base = p.len() as u32;
        p.extend(pp);
        idx.extend(ii.into_iter().map(|i| i + base));
    }
    (p, idx)
}

/// Cube, tall box, Z cylinder, X disc: islands 0..4 in vertex order.
fn machine() -> Geo {
    merge(vec![boxed([-3.0, 0.0, 0.0], [1.0, 1.0, 1.0]), boxed([0.0, 0.0, 0.0], [0.5, 2.0, 0.5]), cylinder([3.0, 0.0, 0.0], 0.5, 1.5, 2), cylinder([6.0, 0.0, 0.0], 1.5, 0.2, 0)])
}

fn scene_of(g: &Geo) -> IrScene {
    let mut s = IrScene::default();
    s.meshes.push(IrMesh { id: MESH, name: "machine".into(), positions: g.0.clone(), indices: g.1.clone(), ..Default::default() });
    s
}

fn new_target() -> RigidTarget {
    RigidTarget::New { name: "rigid".into() }
}

fn f64v(p: [f32; 3]) -> Vec3 {
    [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]
}

fn near(a: Vec3, b: Vec3, eps: f64) -> bool {
    length(sub(a, b)) <= eps
}

/// Apply, check the inverse restores the scene exactly, re-apply.
fn apply_checked(s: &mut IrScene, cmd: &Cmd) {
    let before = s.clone();
    let inv = cmd.clone().apply(s).unwrap_or_else(|e| panic!("{e}"));
    let after = s.clone();
    inv.apply(s).unwrap();
    assert_eq!(*s, before, "undo restores exactly");
    cmd.clone().apply(s).unwrap();
    assert_eq!(*s, after, "redo is deterministic");
}

/// [`apply_checked`] for scenes holding NaN (compared through `Debug`).
fn apply_checked_nan(s: &mut IrScene, cmd: &Cmd) {
    let before = format!("{s:?}");
    let inv = cmd.clone().apply(s).unwrap_or_else(|e| panic!("{e}"));
    let after = format!("{s:?}");
    inv.apply(s).unwrap();
    assert_eq!(format!("{s:?}"), before, "undo restores exactly");
    cmd.clone().apply(s).unwrap();
    assert_eq!(format!("{s:?}"), after, "redo is deterministic");
}

fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn y_axis(m: &Mat4) -> Vec3 {
    normalize([m[4], m[5], m[6]]).unwrap()
}

fn rigged() -> (IrScene, RigidOutput) {
    let g = machine();
    let mut s = scene_of(&g);
    let out = rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap();
    apply_checked(&mut s, &out.cmd);
    (s, out)
}

#[test]
fn parts_follow_island_order_with_exact_pivots_and_axes() {
    let g = machine();
    let s = scene_of(&g);
    let parts = rigid_parts(s.mesh(MESH).unwrap(), 1e-6);
    assert_eq!(parts.len(), 4);
    assert_eq!(parts.iter().map(|p| p.vertex_count).collect::<Vec<_>>(), [8, 8, 34, 34]);
    assert_eq!(parts.iter().map(|p| p.triangle_count).collect::<Vec<_>>(), [12, 12, 64, 64]);
    assert_eq!(parts[2].vertices, (16..50).collect::<Vec<u32>>());
    let centres = [[-3.0, 0.0, 0.0], [0.0; 3], [3.0, 0.0, 0.0], [6.0, 0.0, 0.0]];
    for (p, c) in parts.iter().zip(centres) {
        assert!(near(p.pivot_bbox_center, c, 1e-6), "{:?}", p.pivot_bbox_center);
        assert!(near(p.centroid, c, 1e-6), "symmetric parts: centroid = bbox centre");
        assert!(p.degenerate.is_none());
    }
    // Cube: compact, longest bbox axis (tie → Y). Tall box: Y. Cylinder: Z. Disc: its normal X.
    let axes = [[0.0, 1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]];
    for (p, a) in parts.iter().zip(axes) {
        assert!(near(p.axis, a, 1e-6), "island {}: {:?}", p.island, p.axis);
    }
    assert!((parts[2].axis_extent() - 3.0).abs() < 1e-6);
    assert!((parts[3].axis_extent() - 0.4).abs() < 1e-6);
    assert!(near(parts[3].extent, [0.4, 3.0, 3.0], 1e-6));
}

#[test]
fn axes_are_found_for_rotated_and_off_centre_parts() {
    // A rod along (1,1,0)/√2: the cylinder axis follows, whatever the vertex order.
    let (p, i) = cylinder([0.0; 3], 0.2, 2.0, 1);
    let (c, s) = (std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2);
    let rotated: Vec<[f32; 3]> = p.iter().map(|q| [q[0] * c + q[1] * s, -q[0] * s + q[1] * c, q[2]]).collect();
    let mesh = IrMesh { id: 1, positions: rotated, indices: i, ..Default::default() };
    let parts = rigid_parts(&mesh, 1e-6);
    assert_eq!(parts.len(), 1);
    assert!(near(parts[0].axis, [s as f64, c as f64, 0.0], 1e-5) || near(parts[0].axis, [-s as f64, -c as f64, 0.0], 1e-5), "{:?}", parts[0].axis);
    assert!(parts[0].axis.iter().cloned().fold(0.0f64, |m, v| if v.abs() > m.abs() { v } else { m }) > 0.0, "canonical sign");
}

#[test]
fn flood_fill_picks_the_connected_element_and_seams_do_not_split_parts() {
    let g = machine();
    let eps = 1e-6;
    let topo = Topology::new(&g.0, &g.1, eps);
    assert_eq!(flood_fill(&topo, 0), Some(0));
    assert_eq!(flood_fill(&topo, 15), Some(1));
    assert_eq!(flood_fill(&topo, 49), Some(2));
    assert_eq!(flood_fill(&topo, 83), Some(3));
    assert_eq!(flood_fill(&topo, 84), None);
    for v in 16..50 {
        assert_eq!(flood_fill(&topo, v), Some(2), "vertex {v}");
    }
    // A quad whose two triangles use duplicated (seam) vertices is one part.
    let pos = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
    let mesh = IrMesh { id: 1, positions: pos, indices: vec![0, 1, 2, 3, 4, 5], ..Default::default() };
    let parts = rigid_parts(&mesh, 1e-6);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].vertex_count, 6);
}

#[test]
fn rig_makes_one_bone_per_island_at_the_pivot_with_full_weights() {
    let (s, out) = rigged();
    assert_eq!(out.created.len(), 4);
    assert_eq!(out.bone_of_part.iter().flatten().count(), 4);
    let sk = s.skeleton(out.skeleton).unwrap();
    assert_eq!(sk.name, "rigid");
    assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["part_01", "part_02", "part_03", "part_04"]);
    assert!(sk.bones.iter().all(|b| b.parent_index == -1 && b.deform));
    let worlds = sk.world_bind_matrices();
    assert_eq!(worlds, sk.world_rest_matrices());
    for (part, w) in out.parts.iter().zip(&worlds) {
        assert!(near(head_of(w), part.pivot_bbox_center, 1e-6), "pivot at the bounding-box centre");
        assert!(near(y_axis(w), part.axis, 1e-9), "bone runs along the part axis");
        let bone = &sk.bones[part.island];
        assert_eq!(bone.extensions[RIGID_PART_KEY]["island"], part.island);
    }
    let skin = s.mesh(MESH).unwrap().skin.as_ref().unwrap();
    assert_eq!(skin.skeleton, out.skeleton);
    assert_eq!(skin.inverse_bind_matrices.len(), 4);
    for (ibm, w) in skin.inverse_bind_matrices.iter().zip(&worlds) {
        assert!(bw_math::mat4_max_abs_diff(&mat4_mul(ibm, w), &IDENTITY) < 1e-9);
    }
    for part in &out.parts {
        for &v in &part.vertices {
            assert_eq!(skin.influences_per_vertex[v as usize], vec![Influence { bone_index: part.island as u32, weight: 1.0 }], "vertex {v}");
        }
    }
    assert_eq!(skin.influences_per_vertex.len(), s.mesh(MESH).unwrap().positions.len());
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert_eq!(bw_ir::validate(&s).into_iter().filter(|i| i.level == bw_ir::IssueLevel::Error).count(), 0);
}

#[test]
fn posing_a_part_bone_moves_only_that_part_rigidly() {
    let (s, out) = rigged();
    let mesh = s.mesh(MESH).unwrap();
    let pivot = out.parts[2].pivot_bbox_center;
    let angle = 0.7;
    let mut pose = ScenePose::rest(&s);
    let rest = s.skeletons[0].bones[2].rest_local;
    pose.skeletons[0].locals[2].r = quat_mul(rest.r, quat_from_axis_angle([0.0, 1.0, 0.0], angle));
    pose.skeletons[0].locals[2].t = [rest.t[0], rest.t[1] + 0.25, rest.t[2]];
    let mut deformed = Deformed::default();
    deform_mesh(&s, 0, &pose, None, None, &mut deformed).unwrap();
    let rot = quat_from_axis_angle(out.parts[2].axis, angle);
    for (v, (rest_p, new_p)) in mesh.positions.iter().zip(&deformed.positions).enumerate() {
        let (rp, np) = (f64v(*rest_p), f64v(*new_p));
        if out.parts[2].vertices.contains(&(v as u32)) {
            let want = add3(add3(pivot, quat_rotate(rot, sub(rp, pivot))), [0.0, 0.25, 0.0]);
            assert!(near(np, want, 1e-5), "vertex {v}: {np:?} vs {want:?}");
        } else {
            assert!(near(np, rp, 1e-6), "vertex {v} must not move");
        }
    }
    // Pairwise distances inside the moved part are preserved.
    let p = &out.parts[2].vertices;
    let (a, b) = (p[0] as usize, p[20] as usize);
    let d0 = length(sub(f64v(mesh.positions[a]), f64v(mesh.positions[b])));
    let d1 = length(sub(f64v(deformed.positions[a]), f64v(deformed.positions[b])));
    assert!((d0 - d1).abs() < 1e-5);
}

fn add3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[test]
fn pivot_options_place_the_head() {
    let g = machine();
    let s = scene_of(&g);
    let heads = |pivot| {
        let out = rigid_rig(&s, MESH, &new_target(), &RigidOptions { pivot, ..Default::default() }).unwrap();
        let mut t = s.clone();
        out.cmd.apply(&mut t).unwrap();
        let sk = t.skeleton(out.skeleton).unwrap().clone();
        (sk.world_rest_matrices(), sk.bones.iter().map(|b| b.length).collect::<Vec<_>>())
    };
    let (w, len) = heads(RigidPivot::CylinderAxisEnd);
    // Z cylinder from z = −1.5 to 1.5 at x = 3: hinge at the bottom end.
    assert!(near(head_of(&w[2]), [3.0, 0.0, -1.5], 1e-6), "{:?}", head_of(&w[2]));
    assert!((len[2] - 3.0).abs() < 1e-6, "bone spans the part");
    // Tall box: Y from −2 to 2.
    assert!(near(head_of(&w[1]), [0.0, -2.0, 0.0], 1e-6));
    let (w, len) = heads(RigidPivot::BBoxCenter);
    assert!(near(head_of(&w[2]), [3.0, 0.0, 0.0], 1e-6));
    assert!((len[2] - 1.5).abs() < 1e-6);
    let (w, _) = heads(RigidPivot::Centroid);
    assert!(near(head_of(&w[3]), [6.0, 0.0, 0.0], 1e-6));

    // An asymmetric part: centroid and bbox centre differ.
    let wedge: Geo = (vec![[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], vec![0, 1, 2, 0, 2, 3, 0, 3, 1, 1, 3, 2]);
    let w = scene_of(&wedge);
    let part = &rigid_parts(w.mesh(MESH).unwrap(), 1e-6)[0];
    assert!(near(part.pivot_bbox_center, [2.0, 0.5, 0.5], 1e-6));
    assert!(near(part.centroid, [1.0, 0.25, 0.25], 1e-6));
}

fn existing_scene() -> IrScene {
    let g = machine();
    let mut s = scene_of(&g);
    let mut sk = IrSkeleton { id: 5, name: "chassis".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "root", Trs { t: [0.0, 1.0, 0.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.4), s: [1.0; 3] }, 1.0));
    sk.recount_roots();
    s.skeletons.push(sk);
    s
}

#[test]
fn parent_include_mask_and_existing_skeleton() {
    let mut s = existing_scene();
    let opts = RigidOptions { parent: Some(0), include: Some(vec![true, false, true, true]), prefix: "link_".into(), ..Default::default() };
    let out = rigid_rig(&s, MESH, &RigidTarget::Existing(5), &opts).unwrap();
    apply_checked(&mut s, &out.cmd);
    let sk = s.skeleton(5).unwrap();
    assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["root", "link_01", "link_03", "link_04"]);
    assert!(sk.bones[1..].iter().all(|b| b.parent_index == 0));
    assert_eq!(out.bone_of_part, [Some(1), None, Some(2), Some(3)]);
    let worlds = sk.world_rest_matrices();
    for (bi, part) in [(1usize, 0usize), (2, 2), (3, 3)] {
        assert!(near(head_of(&worlds[bi]), out.parts[part].pivot_bbox_center, 1e-6), "world pivot survives the parent frame");
        assert!(near(y_axis(&worlds[bi]), out.parts[part].axis, 1e-9));
    }
    let skin = s.mesh(MESH).unwrap().skin.as_ref().unwrap();
    assert_eq!(skin.inverse_bind_matrices.len(), 4);
    // The excluded island rides on the parent at 100 %; the others on their bones.
    for &v in &out.parts[1].vertices {
        assert_eq!(skin.influences_per_vertex[v as usize], vec![Influence { bone_index: 0, weight: 1.0 }]);
    }
    for &v in &out.parts[3].vertices {
        assert_eq!(skin.influences_per_vertex[v as usize], vec![Influence { bone_index: 3, weight: 1.0 }]);
    }
    assert!(out.notes.iter().any(|n| n.code == "RIGID_ISLAND_EXCLUDED"));
    // Posing the parent moves everything, posing a part bone only that part.
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[0].t[0] += 1.0;
    let mut d = Deformed::default();
    deform_mesh(&s, 0, &pose, None, None, &mut d).unwrap();
    let mesh = s.mesh(MESH).unwrap();
    assert!(mesh.positions.iter().zip(&d.positions).all(|(a, b)| (b[0] - a[0] - 1.0).abs() < 1e-5 && (b[1] - a[1]).abs() < 1e-5));
    assert_eq!(s.skeleton(5).unwrap().bones[0].name, "root", "existing bones untouched");

    // Without a mask for an island the mask excludes it.
    let short = RigidOptions { include: Some(vec![true]), ..Default::default() };
    let out = rigid_rig(&existing_scene(), MESH, &RigidTarget::Existing(5), &short).unwrap();
    assert_eq!(out.created.len(), 1);
    assert_eq!(out.notes.iter().filter(|n| n.code == "RIGID_ISLAND_EXCLUDED").count(), 3);
    assert!(out.notes.iter().any(|n| n.code == "RIGID_VERTICES_UNWEIGHTED"), "no parent: excluded vertices stay unweighted, reported");
}

#[test]
fn name_collisions_get_a_suffix() {
    let mut s = existing_scene();
    s.skeletons[0].bones.push(IrBone::new(1, 0, "part_01", Trs::IDENTITY, 0.5));
    let out = rigid_rig(&s, MESH, &RigidTarget::Existing(5), &RigidOptions { parent: Some(0), ..Default::default() }).unwrap();
    s = {
        let mut t = s.clone();
        out.cmd.apply(&mut t).unwrap();
        t
    };
    let names: Vec<&str> = s.skeleton(5).unwrap().bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["root", "part_01", "part_01_2", "part_02", "part_03", "part_04"]);
}

fn constraint_of(s: &IrScene, owner: u32) -> &IrConstraint {
    s.rig.constraints.iter().find(|c| c.owner.bone == owner).unwrap()
}

#[test]
fn joints_lock_axes() {
    let g = machine();
    let mut s = scene_of(&g);
    let mut opts = RigidOptions { joint: JointKind::Hinge { axis: None, limits: Some(Range { min: -1.0, max: 1.0 }) }, ..Default::default() };
    opts.part_joints.insert(2, JointKind::Slider { axis: None, limits: Some(Range { min: 0.0, max: 0.5 }) });
    opts.part_joints.insert(1, JointKind::Fixed);
    opts.part_joints.insert(3, JointKind::Hinge { axis: Some([0.0, 0.0, 1.0]), limits: None });
    let out = rigid_rig(&s, MESH, &new_target(), &opts).unwrap();
    apply_checked(&mut s, &out.cmd);
    assert_eq!(s.rig.constraints.len(), 4);
    assert_eq!(s.rig.constraints.iter().map(|c| c.kind.type_name()).collect::<Vec<_>>(), ["hinge", "fixed", "slider", "hinge"]);
    let bones = &s.skeleton(out.skeleton).unwrap().bones;
    let id = |i: usize| bones[i].id;

    // Part 0: hinge about its own axis (bone-local +Y), limited to ±1.
    assert!(matches!(&constraint_of(&s, id(0)).kind, ConstraintKind::Hinge { axis, .. } if *axis == [0.0, 1.0, 0.0]));
    let mut pose = ScenePose::rest(&s);
    let rest0 = bones[0].rest_local;
    pose.skeletons[0].locals[0].r = quat_mul(rest0.r, quat_mul(quat_from_axis_angle([0.0, 1.0, 0.0], 2.0), quat_from_axis_angle([1.0, 0.0, 0.0], 0.3)));
    apply_constraints(&s, &mut pose);
    let l = &pose.skeletons[0].locals[0];
    assert!((read_channel(l, &rest0, Channel::RotateY) - 1.0).abs() < 1e-9, "limited");
    assert!(read_channel(l, &rest0, Channel::RotateX).abs() < 1e-9 && read_channel(l, &rest0, Channel::RotateZ).abs() < 1e-9, "other axes locked");

    // Part 1: fixed.
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].t[0] = 9.0;
    apply_constraints(&s, &mut pose);
    assert_eq!(pose.skeletons[0].locals[1], bones[1].rest_local);

    // Part 2 (Z cylinder): slider along the part axis, 0..0.5.
    let mut pose = ScenePose::rest(&s);
    let rest2 = bones[2].rest_local;
    pose.skeletons[0].locals[2].t = add3(rest2.t, [0.3, 0.2, 2.0]);
    apply_constraints(&s, &mut pose);
    assert!(near(pose.skeletons[0].locals[2].t, add3(rest2.t, [0.0, 0.0, 0.5]), 1e-9), "{:?}", pose.skeletons[0].locals[2].t);

    // Part 3 (X disc): hinge about skeleton Z, expressed in the bone frame.
    let ConstraintKind::Hinge { axis, .. } = &constraint_of(&s, id(3)).kind else { panic!() };
    let world_axis = quat_rotate(Trs::from_mat4(&s.skeleton(out.skeleton).unwrap().world_rest_matrices()[3]).0.r, *axis);
    assert!(near(world_axis, [0.0, 0.0, 1.0], 1e-9), "{world_axis:?}");
}

#[test]
fn joint_arguments_are_validated() {
    let s = scene_of(&machine());
    let bad = |joint| rigid_rig(&s, MESH, &new_target(), &RigidOptions { joint, ..Default::default() }).unwrap_err().code;
    assert_eq!(bad(JointKind::Hinge { axis: Some([0.0; 3]), limits: None }), "TOOL_ARG_INVALID");
    assert_eq!(bad(JointKind::Slider { axis: Some([f64::NAN, 0.0, 1.0]), limits: None }), "TOOL_ARG_INVALID");
    assert_eq!(bad(JointKind::Hinge { axis: None, limits: Some(Range { min: 1.0, max: -1.0 }) }), "TOOL_ARG_INVALID");
    let with_parent = RigidOptions { parent: Some(0), ..Default::default() };
    assert_eq!(rigid_rig(&s, MESH, &new_target(), &with_parent).unwrap_err().code, "TOOL_ARG_INVALID");
    let e = existing_scene();
    let missing_parent = RigidOptions { parent: Some(42), ..Default::default() };
    assert_eq!(rigid_rig(&e, MESH, &RigidTarget::Existing(5), &missing_parent).unwrap_err().code, "BONE_MISSING");
    assert_eq!(rigid_rig(&e, MESH, &RigidTarget::Existing(9), &RigidOptions::default()).unwrap_err().code, "SKELETON_MISSING");
    assert_eq!(rigid_rig(&e, 77, &new_target(), &RigidOptions::default()).unwrap_err().code, "MESH_MISSING");
}

#[test]
fn degenerate_input_is_reported_not_fatal() {
    // Empty mesh.
    let s = scene_of(&(Vec::new(), Vec::new()));
    assert_eq!(rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap_err().code, "RIGID_EMPTY_MESH");
    assert!(rigid_parts(s.mesh(MESH).unwrap(), 1e-6).is_empty());

    // A single triangle is one valid part with a bone along its normal.
    let tri: Geo = (vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 1.0, 0.0]], vec![0, 1, 2]);
    let mut s = scene_of(&tri);
    let out = rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap();
    apply_checked(&mut s, &out.cmd);
    assert_eq!(out.created.len(), 1);
    assert!(near(out.parts[0].axis, [0.0, 0.0, 1.0], 1e-9), "{:?}", out.parts[0].axis);
    let skin = s.mesh(MESH).unwrap().skin.as_ref().unwrap();
    assert!(skin.influences_per_vertex.iter().all(|w| w.len() == 1 && w[0].weight == 1.0));

    // A lone vertex and coincident vertices have no triangles: nothing to rig.
    let lone: Geo = (vec![[1.0, 2.0, 3.0]], Vec::new());
    let r = rigid_rig(&scene_of(&lone), MESH, &new_target(), &RigidOptions::default());
    assert_eq!(r.unwrap_err().code, "RIGID_NO_PARTS");
    let same: Geo = (vec![[1.0; 3]; 3], vec![0, 1, 2]);
    assert_eq!(rigid_parts(scene_of(&same).mesh(MESH).unwrap(), 1e-6)[0].degenerate, Some(Degenerate::NoTriangles));
    assert_eq!(rigid_rig(&scene_of(&same), MESH, &new_target(), &RigidOptions::default()).unwrap_err().code, "RIGID_NO_PARTS");
    // Out-of-range and repeated indices do not panic.
    let junk: Geo = (vec![[0.0; 3], [1.0, 0.0, 0.0]], vec![0, 1, 9, 0, 0, 1]);
    assert_eq!(rigid_rig(&scene_of(&junk), MESH, &new_target(), &RigidOptions::default()).unwrap_err().code, "RIGID_NO_PARTS");
}

#[test]
fn stray_and_non_finite_vertices_are_noted_beside_good_parts() {
    let (mut p, mut i) = boxed([0.0; 3], [1.0; 3]);
    p.push([5.0, 5.0, 5.0]); // stray vertex, no triangle
    p.push([f32::NAN, 0.0, 0.0]);
    let tri_base = p.len() as u32;
    p.extend([[0.0, 0.0, 0.0], [9.0, 0.0, 0.0], [9.0, f32::INFINITY, 0.0]]);
    i.extend_from_slice(&[tri_base, tri_base + 1, tri_base + 2]);
    let mut s = scene_of(&(p, i));
    let out = rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap();
    apply_checked_nan(&mut s, &out.cmd);
    assert_eq!(out.created.len(), 1);
    assert_eq!(out.notes.iter().filter(|n| n.code == "RIGID_ISLAND_DEGENERATE").count(), 5, "stray, NaN and the three triangle corners: {:?}", out.notes);
    let w = s.mesh(MESH).unwrap().skin.as_ref().unwrap();
    assert!(w.influences_per_vertex[..8].iter().all(|x| x.len() == 1));
    assert!(w.influences_per_vertex[8..].iter().all(Vec::is_empty), "skipped vertices are unweighted and reported");
    assert!(out.notes.iter().any(|n| n.code == "RIGID_VERTICES_UNWEIGHTED"));
    // With a parent bone the stray vertices ride on it.
    let mut e = existing_scene();
    let (mut p2, mut i2) = boxed([0.0; 3], [1.0; 3]);
    p2.push([5.0, 5.0, 5.0]);
    i2.extend_from_slice(&[]);
    e.meshes[0] = IrMesh { id: MESH, name: "m".into(), positions: p2, indices: i2, ..Default::default() };
    let out = rigid_rig(&e, MESH, &RigidTarget::Existing(5), &RigidOptions { parent: Some(0), ..Default::default() }).unwrap();
    let mut t = e.clone();
    out.cmd.apply(&mut t).unwrap();
    assert_eq!(t.mesh(MESH).unwrap().skin.as_ref().unwrap().influences_per_vertex[8], vec![Influence { bone_index: 0, weight: 1.0 }]);
}

#[test]
fn rigging_is_deterministic_and_replaces_an_existing_skin() {
    let g = machine();
    let s = scene_of(&g);
    let a = rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap();
    let b = rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap();
    assert_eq!(a, b);
    // Rigging a second time over the first replaces the skin in one undoable step.
    let mut t = s.clone();
    a.cmd.clone().apply(&mut t).unwrap();
    let again = rigid_rig(&t, MESH, &RigidTarget::New { name: "rigid2".into() }, &RigidOptions::default()).unwrap();
    assert!(again.notes.iter().any(|n| n.code == "RIGID_SKIN_REPLACED"));
    assert_ne!(again.skeleton, a.skeleton);
    apply_checked(&mut t, &again.cmd);
    assert_eq!(t.mesh(MESH).unwrap().skin.as_ref().unwrap().skeleton, again.skeleton);
}

#[test]
fn node_transform_is_baked_into_skeleton_space() {
    let g = machine();
    let mut s = scene_of(&g);
    s.nodes.push(IrNode { id: 1, name: "n".into(), parent: None, local: Trs { t: [0.0, 10.0, 0.0], r: Quat::from([0.0, 0.0, 0.0, 1.0]), s: [1.0; 3] }, mesh: Some(MESH), skeleton: None, tags: vec![], visible: true });
    let out = rigid_rig(&s, MESH, &new_target(), &RigidOptions::default()).unwrap();
    assert!(out.notes.iter().any(|n| n.code == "BIND_MESH_BAKED"));
    apply_checked(&mut s, &out.cmd);
    let sk = s.skeleton(out.skeleton).unwrap();
    for part in &out.parts {
        let want = add3(rigid_rest_center(&g, part), [0.0, 10.0, 0.0]);
        assert!(near(head_of(&sk.world_rest_matrices()[part.island]), want, 1e-5), "{:?}", part.pivot_bbox_center);
    }
    // Rest pose reproduces the (baked) geometry.
    let mut d = Deformed::default();
    deform_mesh(&s, 0, &ScenePose::rest(&s), None, None, &mut d).unwrap();
    for (a, b) in s.mesh(MESH).unwrap().positions.iter().zip(&d.positions) {
        assert!(near(f64v(*a), f64v(*b), 1e-5));
    }
    assert!(near(mat4_transform_point(&bw_core::ops::node_world(&s, 1), [0.0; 3]), [0.0; 3], 1e-9), "the node moved to the skeleton's space");
}

fn rigid_rest_center(g: &Geo, part: &RigidPart) -> Vec3 {
    let pts: Vec<Vec3> = part.vertices.iter().map(|&v| f64v(g.0[v as usize])).collect();
    let (lo, hi) = bounds(pts.into_iter());
    [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0]
}
