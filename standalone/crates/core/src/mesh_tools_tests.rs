//! `merge_meshes` tests: geometry in world space, attribute intersection,
//! submesh offsets, error codes, node cleanup and exact undo.

use super::*;
use bw_ir::{BonePoseOffset, Influence, IrBlendShape, IrExpression, IrRigidAttachment, IrSkinBinding, IssueLevel, MorphBinding, validate};
use bw_math::{mat4_transform_point, quat_from_axis_angle, quat_rotate};

type V3 = [f64; 3];

const CUBE: [[f32; 3]; 8] = [
    [-0.5, -0.5, -0.5],
    [0.5, -0.5, -0.5],
    [0.5, 0.5, -0.5],
    [-0.5, 0.5, -0.5],
    [-0.5, -0.5, 0.5],
    [0.5, -0.5, 0.5],
    [0.5, 0.5, 0.5],
    [-0.5, 0.5, 0.5],
];

/// Outward, counter-clockwise triangles.
const CUBE_TRIS: [u32; 36] = [0, 3, 2, 0, 2, 1, 4, 5, 6, 4, 6, 7, 0, 4, 7, 0, 7, 3, 1, 2, 6, 1, 6, 5, 0, 1, 5, 0, 5, 4, 3, 7, 6, 3, 6, 2];

fn cube(id: MeshId, name: &str) -> IrMesh {
    let normals = CUBE.iter().map(|p| normalize(f64v(*p)).unwrap().map(|c| c as f32)).collect();
    IrMesh { id, name: name.into(), positions: CUBE.to_vec(), normals, indices: CUBE_TRIS.to_vec(), ..Default::default() }
}

fn with_uv(mut m: IrMesh) -> IrMesh {
    m.uvs = vec![CUBE.iter().map(|p| [p[0], p[1]]).collect()];
    m
}

fn node(id: NodeId, name: &str, parent: Option<NodeId>, local: Trs, mesh: Option<MeshId>) -> IrNode {
    IrNode { id, name: name.into(), parent, local, mesh, skeleton: None, tags: vec![], visible: true }
}

fn at(t: V3) -> Trs {
    Trs { t, ..Trs::IDENTITY }
}

fn two_cubes() -> IrScene {
    let mut s = IrScene::default();
    s.meshes.push(cube(1, "a"));
    s.meshes.push(cube(2, "b"));
    s.nodes.push(node(10, "A", None, at([3.0, 0.0, 0.0]), Some(1)));
    let mut rot = at([0.0, 2.0, 0.0]);
    rot.r = quat_from_axis_angle([0.0, 1.0, 0.0], 1.0);
    rot.s = [1.0, 2.0, 1.0];
    s.nodes.push(node(11, "B", None, rot, Some(2)));
    s
}

fn no_errors(s: &IrScene) {
    let errs: Vec<_> = validate(s).into_iter().filter(|i| i.level == IssueLevel::Error).collect();
    assert!(errs.is_empty(), "{errs:?}");
}

/// Run the tool, apply on a clone, check exact undo/redo, return the result.
fn run(s: &IrScene, meshes: Option<&[MeshId]>) -> (IrScene, ToolOutput) {
    let out = merge_meshes(s, meshes, "merged").unwrap_or_else(|e| panic!("{e}"));
    let mut t = s.clone();
    let inv = out.cmd.clone().apply(&mut t).expect("apply");
    no_errors(&t);
    let after = t.clone();
    let redo = inv.apply(&mut t).expect("undo");
    assert_eq!(&t, s, "undo must restore the scene exactly");
    redo.apply(&mut t).expect("redo");
    assert_eq!(t, after);
    (after, out)
}

fn merged(s: &IrScene) -> &IrMesh {
    s.meshes.iter().find(|m| m.name == "merged").expect("merged mesh")
}

fn volume(m: &IrMesh) -> f64 {
    m.indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let [a, b, c] = [0, 1, 2].map(|k| f64v(m.positions[t[k] as usize]));
            bw_math::dot(a, bw_math::cross(b, c)) / 6.0
        })
        .sum()
}

fn close(a: V3, b: V3) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-5)
}

fn has_note(out: &ToolOutput, needle: &str) -> bool {
    out.notes.iter().any(|n| n.contains(needle))
}

#[test]
fn two_cubes_merge_into_world_space() {
    let s = two_cubes();
    let (after, out) = run(&s, None);
    let m = merged(&after);
    assert_eq!(after.meshes.len(), 1);
    assert_eq!(m.positions.len(), 16);
    assert_eq!(m.indices.len() / 3, 24);
    for (k, node_id) in [10u32, 11].into_iter().enumerate() {
        let w = ops::node_world(&s, node_id);
        for (i, p) in CUBE.iter().enumerate() {
            let want = mat4_transform_point(&w, f64v(*p));
            assert!(close(f64v(m.positions[k * 8 + i]), want), "node {node_id} vertex {i}");
        }
    }
    // Node B: rotation about Y with a non-uniform scale: normals use the
    // inverse transpose (stay perpendicular to the surface).
    let rot = quat_from_axis_angle([0.0, 1.0, 0.0], 1.0);
    for (i, p) in CUBE.iter().enumerate() {
        let n0 = normalize(f64v(*p)).unwrap();
        let want = normalize(quat_rotate(rot, [n0[0], n0[1] / 2.0, n0[2]])).unwrap();
        assert!(close(f64v(m.normals[8 + i]), want), "normal {i}");
        assert!(close(f64v(m.normals[i]), n0), "node A normal {i} is only translated");
    }
    assert!(out.created.is_empty());
    // Source nodes and meshes are gone; one new root with the merged mesh.
    assert_eq!(after.nodes.len(), 1);
    assert_eq!(after.nodes[0].name, "merged");
    assert_eq!(after.nodes[0].parent, None);
    assert_eq!(after.nodes[0].local, Trs::IDENTITY);
    assert_eq!(after.nodes[0].mesh, Some(m.id));
    assert_eq!(after.nodes[0].id, s.next_node_id());
    assert_eq!(m.id, s.next_mesh_id());
    assert_eq!(out.cmd.label(), "Merge meshes");
    assert!(volume(m) > 0.0);
}

#[test]
fn parent_transforms_compose() {
    let mut s = IrScene::default();
    s.meshes.push(cube(1, "a"));
    s.meshes.push(cube(2, "b"));
    let mut group = at([5.0, 0.0, 0.0]);
    group.s = [2.0; 3];
    s.nodes.push(node(1, "group", None, group, None));
    s.nodes.push(node(2, "a", Some(1), at([0.0, 1.0, 0.0]), Some(1)));
    s.nodes.push(node(3, "b", Some(1), at([0.0, -1.0, 0.0]), Some(2)));
    let (after, _) = run(&s, None);
    let m = merged(&after);
    // a's vertex 0 = group * local * (-0.5,-0.5,-0.5) = (5,0,0) + 2*((0,1,0)+p)
    assert!(close(f64v(m.positions[0]), [4.0, 1.0, -1.0]));
    assert!(close(f64v(m.positions[8]), [4.0, -3.0, -1.0]));
    // Empty group and both leaves are removed bottom-up.
    assert_eq!(after.nodes.len(), 1);
}

#[test]
fn instanced_mesh_contributes_one_copy_per_node() {
    let mut s = IrScene::default();
    s.meshes.push(cube(1, "a"));
    s.nodes.push(node(1, "x", None, at([0.0; 3]), Some(1)));
    s.nodes.push(node(2, "y", None, at([4.0, 0.0, 0.0]), Some(1)));
    let (after, out) = run(&s, None);
    let m = merged(&after);
    assert_eq!(m.positions.len(), 16);
    assert!(close(f64v(m.positions[8]), [3.5, -0.5, -0.5]));
    assert!(has_note(&out, "instanced by 2 nodes"));
    assert_eq!(after.meshes.len(), 1);
}

#[test]
fn mirrored_node_flips_winding_and_keeps_faces_outward() {
    let mut s = two_cubes();
    s.nodes[0].local.s = [-1.0, 1.0, 1.0];
    s.nodes[0].local.t = [10.0, 0.0, 0.0];
    s.meshes[0].tangents = vec![[1.0, 0.0, 0.0, 1.0]; 8];
    s.meshes[1].tangents = vec![[1.0, 0.0, 0.0, 1.0]; 8];
    let (after, out) = run(&s, None);
    let m = merged(&after);
    assert!(has_note(&out, "mirrored node(s) 'A'"));
    // Geometric normal of every triangle of the mirrored cube points away from its centre.
    for t in m.indices[..36].as_chunks::<3>().0 {
        let [a, b, c] = [0, 1, 2].map(|k| f64v(m.positions[t[k] as usize]));
        let n = bw_math::cross(bw_math::sub(b, a), bw_math::sub(c, a));
        let centroid = bw_math::scale(bw_math::add(bw_math::add(a, b), c), 1.0 / 3.0);
        assert!(bw_math::dot(n, bw_math::sub(centroid, [10.0, 0.0, 0.0])) > 0.0);
    }
    assert!(volume(m) > 0.0);
    // Transformed vertex normals agree with the (flipped) geometry too.
    for (i, n) in m.normals[..8].iter().enumerate() {
        let out_dir = bw_math::sub(f64v(m.positions[i]), [10.0, 0.0, 0.0]);
        assert!(bw_math::dot(f64v(*n), out_dir) > 0.0, "normal {i}");
    }
    // Tangent w flips for the mirrored node only, xyz follows the linear part.
    assert_eq!(m.tangents[0], [-1.0, 0.0, 0.0, -1.0]);
    assert_eq!(m.tangents[8][3], 1.0);
}

#[test]
fn only_attributes_present_on_every_source_are_kept() {
    let mut s = two_cubes();
    s.meshes[0] = with_uv(s.meshes[0].clone());
    s.meshes[0].colors = vec![vec![[1.0; 4]; 8], vec![[0.5; 4]; 8]];
    s.meshes[1].colors = vec![vec![[0.0; 4]; 8]];
    let (after, out) = run(&s, None);
    let m = merged(&after);
    assert!(m.uvs.is_empty(), "one source has no UVs");
    assert_eq!(m.colors.len(), 1);
    assert_eq!(m.colors[0].len(), 16);
    assert_eq!(m.colors[0][0], [1.0; 4]);
    assert_eq!(m.colors[0][8], [0.0; 4]);
    assert!(has_note(&out, "dropped UV set 0: mesh 'b'"));
    assert!(has_note(&out, "dropped colour set 1: mesh 'b'"));
    assert_eq!(m.normals.len(), 16);

    // One source without normals drops them (and says so).
    let mut s = two_cubes();
    s.meshes[1].normals.clear();
    let (after, out) = run(&s, None);
    assert!(merged(&after).normals.is_empty());
    assert!(has_note(&out, "dropped normals: mesh 'b'"));
    // Nobody has tangents: no note.
    assert!(!has_note(&out, "tangents"));
}

#[test]
fn submeshes_keep_materials_and_shift_by_index_offset() {
    let mut s = two_cubes();
    s.meshes[0].submeshes = vec![Submesh { start: 0, count: 18, material: Some(0) }, Submesh { start: 18, count: 18, material: Some(1) }];
    let (after, _) = run(&s, None);
    let m = merged(&after);
    assert_eq!(
        m.submeshes,
        vec![
            Submesh { start: 0, count: 18, material: Some(0) },
            Submesh { start: 18, count: 18, material: Some(1) },
            Submesh { start: 36, count: 36, material: None },
        ]
    );
    // Second source has submeshes too: offsets stack.
    let mut s = two_cubes();
    s.meshes[0].submeshes = vec![Submesh { start: 0, count: 36, material: Some(3) }];
    s.meshes[1].submeshes = vec![Submesh { start: 6, count: 30, material: Some(4) }];
    let (after, _) = run(&s, None);
    assert_eq!(merged(&after).submeshes, vec![Submesh { start: 0, count: 36, material: Some(3) }, Submesh { start: 42, count: 30, material: Some(4) }]);
    // No source with submeshes: none created.
    let (after, _) = run(&two_cubes(), None);
    assert!(merged(&after).submeshes.is_empty());
}

#[test]
fn skinned_morphed_and_rigged_meshes_are_hard_errors() {
    let code = |s: &IrScene| merge_meshes(s, None, "merged").unwrap_err();

    let mut s = two_cubes();
    s.meshes[1].skin = Some(IrSkinBinding { skeleton: 0, influences_per_vertex: vec![vec![Influence { bone_index: 0, weight: 1.0 }]; 8], inverse_bind_matrices: vec![] });
    let err = code(&s);
    assert_eq!(err.code, "MERGE_SKINNED");
    assert!(err.message.contains("'b'"), "{}", err.message);

    let mut s = two_cubes();
    s.meshes[0].blend_shapes = vec![IrBlendShape { name: "smile".into(), position_deltas: vec![[0.0; 3]; 8], normal_deltas: None, default_weight: 0.0 }];
    let err = code(&s);
    assert_eq!(err.code, "MERGE_MORPHS");
    assert!(err.message.contains("'a'"));

    let mut s = two_cubes();
    s.rig.rigid.push(IrRigidAttachment { mesh: 2, island: None, skeleton: 0, bone_id: 0 });
    assert_eq!(code(&s).code, "MERGE_RIGGED");

    let mut s = two_cubes();
    let mut x = IrExpression::new(0, "x");
    x.morphs.push(MorphBinding { mesh: 1, shape: "s".into(), weight: 1.0 });
    x.bones.push(BonePoseOffset { skeleton: 0, bone: 0, offset: Trs::IDENTITY });
    s.rig.expressions.push(x);
    assert_eq!(code(&s).code, "MERGE_RIGGED");

    // A rig reference to a mesh outside the selection is fine.
    let mut s = two_cubes();
    s.meshes.push(cube(3, "c"));
    s.rig.rigid.push(IrRigidAttachment { mesh: 3, island: None, skeleton: 0, bone_id: 0 });
    s.nodes.push(node(12, "C", None, at([0.0; 3]), Some(3)));
    assert_eq!(code(&s).code, "MERGE_RIGGED");
    let out = merge_meshes(&s, Some(&[1, 2]), "merged").unwrap();
    let mut t = s.clone();
    out.cmd.apply(&mut t).unwrap();
    assert!(t.mesh(3).is_some() && t.nodes.iter().any(|n| n.id == 12));
}

#[test]
fn nothing_to_merge_and_bad_inputs() {
    let code = |s: &IrScene, sel: Option<&[MeshId]>| merge_meshes(s, sel, "m").unwrap_err().code;
    assert_eq!(code(&IrScene::default(), None), "MERGE_NOTHING");

    let mut s = IrScene::default();
    s.meshes.push(cube(1, "a"));
    s.nodes.push(node(1, "A", None, Trs::IDENTITY, Some(1)));
    assert_eq!(code(&s, None), "MERGE_NOTHING");

    // Selection that leaves a single instance.
    let two = two_cubes();
    assert_eq!(code(&two, Some(&[1])), "MERGE_NOTHING");
    assert_eq!(code(&two, Some(&[1, 99])), "MESH_MISSING");

    // Meshes without triangles do not count.
    let mut s = two_cubes();
    s.meshes[1].indices.clear();
    assert_eq!(code(&s, None), "MERGE_NOTHING");

    // Malformed source and degenerate transform.
    let mut s = two_cubes();
    s.meshes[1].indices[0] = 99;
    assert_eq!(code(&s, None), "MERGE_SHAPE");
    let mut s = two_cubes();
    s.nodes[0].local.s = [0.0, 1.0, 1.0];
    assert_eq!(code(&s, None), "MERGE_DEGENERATE_TRANSFORM");
}

#[test]
fn explicit_selection_skips_other_and_unreferenced_meshes() {
    let mut s = two_cubes();
    s.meshes.push(cube(3, "c"));
    s.meshes.push(cube(4, "orphan"));
    s.nodes.push(node(12, "C", None, at([0.0, 0.0, 9.0]), Some(3)));
    let (after, out) = run(&s, Some(&[1, 2, 4]));
    assert!(has_note(&out, "mesh 'orphan' (id 4) is referenced by no node; not merged"));
    assert!(after.mesh(4).is_some() && after.mesh(3).is_some());
    assert!(after.nodes.iter().any(|n| n.id == 12 && n.mesh == Some(3)));
    assert_eq!(merged(&after).positions.len(), 16);
    // The default selection takes every referenced mesh.
    let (after, _) = run(&s, None);
    assert_eq!(merged(&after).positions.len(), 24);
    assert!(after.mesh(4).is_some(), "an unreferenced mesh is left alone");
}

#[test]
fn empty_parents_go_but_skeleton_and_child_bearing_nodes_stay() {
    let mut s = IrScene::default();
    for (id, n) in [(1, "a"), (2, "b"), (3, "c")] {
        s.meshes.push(cube(id, n));
    }
    s.skeletons.push(bw_ir::IrSkeleton { id: 0, name: "sk".into(), bones: vec![], root_count: 0 });
    s.nodes.push(node(1, "groupA", None, at([1.0, 0.0, 0.0]), None));
    s.nodes.push(node(2, "a", Some(1), at([0.0, 1.0, 0.0]), Some(1)));
    let mut keep = node(3, "rig", Some(1), Trs::IDENTITY, None);
    keep.skeleton = Some(0);
    s.nodes.push(keep);
    s.nodes.push(node(4, "groupB", None, Trs::IDENTITY, None));
    s.nodes.push(node(5, "inner", Some(4), Trs::IDENTITY, None));
    let mut tagged = node(6, "b", Some(5), at([0.0, 0.0, 2.0]), Some(2));
    tagged.tags = vec!["wheel".into()];
    s.nodes.push(tagged);
    s.nodes.push(node(7, "c", None, at([0.0, 5.0, 0.0]), Some(3)));
    s.nodes.push(node(8, "c_child", Some(7), at([0.0, 0.0, 1.0]), None));
    s.nodes.push(node(9, "lonely", None, Trs::IDENTITY, None));

    let (after, out) = run(&s, None);
    let ids: Vec<NodeId> = after.nodes.iter().map(|n| n.id).collect();
    // groupA (has the skeleton child), rig, c (has a child), c_child, lonely stay; new root last.
    assert_eq!(ids, vec![1, 3, 7, 8, 9, 10]);
    assert_eq!(after.nodes.iter().find(|n| n.id == 7).unwrap().mesh, None);
    assert!(has_note(&out, "node 'b' removed; its tags (wheel) are dropped"));
    assert!(has_note(&out, "removed 4 emptied node(s)"));
    assert!(has_note(&out, "kept node(s) 'c'"));
    // Child of c still lands where it was (its parent was not touched).
    assert!(close(ops::node_world(&after, 8)[12..15].try_into().unwrap(), [0.0, 5.0, 1.0]));
}

#[test]
fn hidden_nodes_and_animations_are_reported() {
    let mut s = two_cubes();
    s.nodes[1].visible = false;
    s.animations.push(bw_ir::IrAnimationClip { name: "clip".into(), channels: vec![] });
    let (_, out) = run(&s, None);
    assert!(has_note(&out, "node 'B' was hidden"));
    assert!(has_note(&out, "1 animation clip(s)"));
}

#[test]
fn merged_parts_extension_names_the_ranges() {
    let s = two_cubes();
    let (after, _) = run(&s, None);
    let v = after.extensions.data.get(MERGED_PARTS_KEY).expect("extension written");
    assert!(bw_ir::IrExtensionBag::is_valid_key(MERGED_PARTS_KEY));
    let id = merged(&after).id;
    assert_eq!(
        *v,
        json!([
            {"mesh": id, "node": "A", "first_vertex": 0, "vertex_count": 8, "first_index": 0, "index_count": 36},
            {"mesh": id, "node": "B", "first_vertex": 8, "vertex_count": 8, "first_index": 36, "index_count": 36},
        ])
    );

    // A later merge keeps entries of meshes that still exist, drops stale ones.
    let mut s = two_cubes();
    s.meshes.push(cube(5, "other"));
    s.extensions.data.insert(MERGED_PARTS_KEY.into(), json!([{"mesh": 5, "node": "p"}, {"mesh": 77, "node": "stale"}, {"mesh": 1, "node": "consumed"}]));
    let (after, _) = run(&s, Some(&[1, 2]));
    let list = after.extensions.data[MERGED_PARTS_KEY].as_array().unwrap().clone();
    let names: Vec<&str> = list.iter().map(|p| p["node"].as_str().unwrap()).collect();
    assert_eq!(names, ["p", "A", "B"]);

    // A foreign non-array value is never overwritten.
    let mut s = two_cubes();
    s.extensions.data.insert(MERGED_PARTS_KEY.into(), json!("x"));
    assert_eq!(merge_meshes(&s, None, "m").unwrap_err().code, "MERGE_EXTENSION_CONFLICT");
}

#[test]
fn deterministic_and_does_not_touch_the_input() {
    let s = two_cubes();
    let before = s.clone();
    let a = merge_meshes(&s, None, "merged").unwrap();
    let b = merge_meshes(&s, None, "merged").unwrap();
    assert_eq!(a, b);
    assert_eq!(s, before);
}
