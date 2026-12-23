//! Binding a mesh to a skeleton (spec §6.3.1), in the skinning space of
//! ADR-0012: a skinned mesh's positions are in skeleton space and
//! `IBM[b] = inverse(world_bind[b])`.
//!
//! Skeleton space is the world matrix `S` of the first node referencing
//! the skeleton (`bw_core::ops::skeleton_world`). When the mesh's node has
//! a different world matrix `N`, binding bakes `inverse(S)·N` into the
//! vertices and moves the node to world `S` (its child nodes are
//! compensated), so neither the mesh nor the bones move on screen and the
//! binding stays valid whichever node ends up carrying the skeleton. The
//! whole bind is one undoable `Cmd::Batch`.

use crate::Note;
use crate::ops::{Weights, canonical, name_bone_map};
use bw_core::ops::{node_world, skeleton_world};
use bw_core::{Category, Cmd, CmdError};
use bw_ir::{Influence, IrMesh, IrScene, IrSkinBinding, MeshId, NodeId, SkeletonId};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_max_abs_diff, mat4_mul};

fn err(code: &'static str, m: impl Into<String>) -> CmdError {
    CmdError { code, message: m.into() }
}

/// Matrix tolerance for "same transform" and TRS decomposition.
const TOL: f64 = 1e-9;

/// The first half of a bind: geometry in skeleton space, ready for weight
/// generation; [`BindPlan::finish`] turns it into the command.
#[derive(Debug, Clone)]
pub struct BindPlan {
    pub mesh: MeshId,
    pub skeleton: SkeletonId,
    /// Mesh positions in skeleton space (what the weights are computed on).
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// Influences the mesh already had, remapped to this skeleton, when
    /// they are usable (spec §6.3.1 "preserve imported skin weights").
    pub existing: Option<Weights>,
    pub notes: Vec<Note>,
    prefix: Vec<Cmd>,
    ibms: Vec<Mat4>,
}

/// Inverse-transpose of the linear 3×3 part (for normals).
fn normal_matrix(m: &Mat4) -> Mat4 {
    let mut lin = *m;
    lin[12] = 0.0;
    lin[13] = 0.0;
    lin[14] = 0.0;
    let inv = mat4_inverse(&lin).unwrap_or(IDENTITY);
    let mut t = IDENTITY;
    for r in 0..3 {
        for c in 0..3 {
            t[c * 4 + r] = inv[r * 4 + c];
        }
    }
    t
}

fn apply_vec(m: &Mat4, v: [f32; 3]) -> [f64; 3] {
    let (x, y, z) = (v[0] as f64, v[1] as f64, v[2] as f64);
    [m[0] * x + m[4] * y + m[8] * z, m[1] * x + m[5] * y + m[9] * z, m[2] * x + m[6] * y + m[10] * z]
}

fn det3(m: &Mat4) -> f64 {
    m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2]) + m[8] * (m[1] * m[6] - m[5] * m[2])
}

fn f32v(v: [f64; 3]) -> [f32; 3] {
    [v[0] as f32, v[1] as f32, v[2] as f32]
}

fn unit(v: [f64; 3]) -> [f32; 3] {
    bw_math::normalize(v).map_or([0.0, 0.0, 0.0], f32v)
}

/// Bake an affine matrix into a mesh's geometry. Mirroring matrices flip
/// the winding so faces keep facing outwards.
pub fn bake_mesh(mesh: &mut IrMesh, m: &Mat4) {
    let nm = normal_matrix(m);
    for p in mesh.positions.iter_mut() {
        *p = f32v(bw_math::mat4_transform_point(m, [p[0] as f64, p[1] as f64, p[2] as f64]));
    }
    for n in mesh.normals.iter_mut() {
        *n = unit(apply_vec(&nm, *n));
    }
    let flip = det3(m) < 0.0;
    for t in mesh.tangents.iter_mut() {
        let v = unit(apply_vec(m, [t[0], t[1], t[2]]));
        *t = [v[0], v[1], v[2], if flip { -t[3] } else { t[3] }];
    }
    for b in mesh.blend_shapes.iter_mut() {
        for d in b.position_deltas.iter_mut() {
            *d = f32v(apply_vec(m, *d));
        }
        if let Some(nd) = b.normal_deltas.as_mut() {
            for d in nd.iter_mut() {
                *d = f32v(apply_vec(&nm, *d));
            }
        }
    }
    if flip {
        for t in mesh.indices.as_chunks_mut::<3>().0 {
            t.swap(1, 2);
        }
    }
}

/// Plan binding `mesh` to `skeleton`.
pub fn plan_bind(scene: &IrScene, mesh: MeshId, skeleton: SkeletonId) -> Result<BindPlan, CmdError> {
    let m = scene.mesh(mesh).ok_or_else(|| err("MESH_MISSING", format!("mesh {mesh}")))?;
    let sk = scene.skeleton(skeleton).ok_or_else(|| err("SKELETON_MISSING", format!("skeleton {skeleton}")))?;
    if sk.bones.is_empty() {
        return Err(err("BIND_NO_BONES", format!("skeleton '{}' has no bones", sk.name)));
    }
    if !sk.bones.iter().any(|b| b.deform) {
        return Err(err("BIND_NO_DEFORM_BONES", format!("skeleton '{}' has no deform bones", sk.name)));
    }
    let mut notes = Vec::new();
    let users: Vec<NodeId> = scene.nodes.iter().filter(|n| n.mesh == Some(mesh)).map(|n| n.id).collect();
    // Current world of the geometry: a skinned mesh is already in its
    // skeleton's space (deformation uses the carrier's world, ADR-0012).
    let geometry_world = |id: NodeId| node_world(scene, id);
    let worlds: Vec<Mat4> = users.iter().map(|&u| geometry_world(u)).collect();
    if worlds.windows(2).any(|w| mat4_max_abs_diff(&w[0], &w[1]) > TOL) {
        return Err(err("BIND_MESH_INSTANCED", format!("mesh '{}' is used by {} nodes with different transforms; give each its own mesh first", m.name, users.len())));
    }
    // Skeleton space as it is now. When this mesh's node already carries
    // the skeleton (re-bind, glTF import) it is `N` itself: nothing to bake.
    let s_world = skeleton_world(scene, skeleton);
    let s_inv = mat4_inverse(&s_world).ok_or_else(|| err("BIND_SKELETON_SINGULAR", "the skeleton's node transform is not invertible"))?;
    let n_world = worlds.first().copied().unwrap_or(s_world);
    let bake = mat4_mul(&s_inv, &n_world);
    let mut prefix = Vec::new();
    let mut geom = m.clone();
    geom.skin = None;
    if mat4_max_abs_diff(&bake, &IDENTITY) > TOL {
        if mat4_inverse(&bake).is_none() {
            return Err(err("BIND_NODE_SINGULAR", format!("mesh '{}' has a singular node transform", m.name)));
        }
        bake_mesh(&mut geom, &bake);
        let mut baked = m.clone();
        bake_mesh(&mut baked, &bake);
        prefix.push(Cmd::ReplaceMesh { mesh: baked });
        notes.push(Note::new(Category::Converted, "BIND_MESH_BAKED", format!("mesh '{}' moved into the skeleton's space (node transform baked into the vertices; nothing moves on screen)", m.name)));
        for &u in &users {
            let node = scene.nodes.iter().find(|n| n.id == u).expect("listed");
            let parent_world = node.parent.map_or(IDENTITY, |p| node_world(scene, p));
            let pinv = mat4_inverse(&parent_world).ok_or_else(|| err("BIND_NODE_SINGULAR", format!("parent of node '{}' is singular", node.name)))?;
            let (local, e) = Trs::from_mat4(&mat4_mul(&pinv, &s_world));
            if e > 1e-6 {
                return Err(err("BIND_NODE_SHEAR", format!("node '{}' cannot take the skeleton's transform without shear", node.name)));
            }
            prefix.push(Cmd::SetNodeTransform { id: u, local });
            // Children keep their world transform.
            for c in scene.nodes.iter().filter(|c| c.parent == Some(u)) {
                let child_world = mat4_mul(&n_world, &c.local.to_mat4());
                let (cl, ce) = Trs::from_mat4(&mat4_mul(&s_inv, &child_world));
                if ce > 1e-6 {
                    notes.push(Note::new(Category::Approximated, "BIND_CHILD_SHEAR", format!("child node '{}' needed shear to stay in place; closest TRS used", c.name)));
                }
                prefix.push(Cmd::SetNodeTransform { id: c.id, local: cl });
            }
        }
    }
    let ibms: Vec<Mat4> = sk.world_bind_matrices().iter().map(|w| mat4_inverse(w).unwrap_or(IDENTITY)).collect();
    if sk.world_bind_matrices().iter().any(|w| mat4_inverse(w).is_none()) {
        notes.push(Note::new(Category::Warning, "BIND_BONE_SINGULAR", "a bone's bind matrix is singular; identity inverse bind used"));
    }
    let existing = existing_weights(scene, m, skeleton, &mut notes);
    Ok(BindPlan { mesh, skeleton, positions: geom.positions, indices: geom.indices, existing, notes, prefix, ibms })
}

/// The mesh's current influences mapped onto `skeleton`: as they are for
/// the same skeleton, by bone name for another one. `None` when the mesh
/// has no skin or nothing maps.
fn existing_weights(scene: &IrScene, m: &IrMesh, skeleton: SkeletonId, notes: &mut Vec<Note>) -> Option<Weights> {
    let skin = m.skin.as_ref()?;
    let dst = scene.skeleton(skeleton)?;
    let nb = dst.bones.len();
    if skin.skeleton == skeleton {
        return Some(skin.influences_per_vertex.iter().map(|v| canonical(v, nb)).collect());
    }
    let src = scene.skeleton(skin.skeleton)?;
    let map = name_bone_map(src, dst);
    let mut lost = 0usize;
    let w: Weights = skin
        .influences_per_vertex
        .iter()
        .map(|v| {
            let mapped: Vec<Influence> = v.iter().filter_map(|i| map.get(i.bone_index as usize).copied().flatten().map(|b| Influence { bone_index: b, weight: i.weight })).collect();
            lost += v.len() - mapped.len();
            canonical(&mapped, nb)
        })
        .collect();
    if w.iter().all(Vec::is_empty) {
        return None;
    }
    if lost > 0 {
        notes.push(Note::new(Category::Dropped, "BIND_WEIGHTS_UNMAPPED", format!("{lost} influence(s) of '{}' name no bone in '{}'", src.name, dst.name)));
    }
    Some(w)
}

impl BindPlan {
    /// The bind command with the given influences (one list per vertex).
    pub fn finish(self, weights: Weights) -> Result<Cmd, CmdError> {
        if weights.len() != self.positions.len() {
            return Err(err("SKIN_SHAPE", format!("{} weight lists for {} vertices", weights.len(), self.positions.len())));
        }
        let mut cmds = self.prefix;
        cmds.push(Cmd::SetSkin { mesh: self.mesh, skin: Some(IrSkinBinding { skeleton: self.skeleton, influences_per_vertex: weights, inverse_bind_matrices: self.ibms }) });
        Ok(Cmd::Batch { label: "bind".into(), cmds })
    }
}

/// Remove the skin (the mesh keeps its skeleton-space geometry).
pub fn unbind(mesh: MeshId) -> Cmd {
    Cmd::SetSkin { mesh, skin: None }
}

/// Re-capture inverse bind matrices from the current bind pose, keeping
/// the weights (after bind-pose edits of an unbound-then-rebound rig).
pub fn rebind_matrices(scene: &IrScene, mesh: MeshId) -> Result<Cmd, CmdError> {
    let m = scene.mesh(mesh).ok_or_else(|| err("MESH_MISSING", format!("mesh {mesh}")))?;
    let skin = m.skin.as_ref().ok_or_else(|| err("MESH_NOT_SKINNED", format!("mesh {mesh} has no skin")))?;
    let sk = scene.skeleton(skin.skeleton).ok_or_else(|| err("SKELETON_MISSING", format!("skeleton {}", skin.skeleton)))?;
    let mut s = skin.clone();
    s.inverse_bind_matrices = sk.world_bind_matrices().iter().map(|w| mat4_inverse(w).unwrap_or(IDENTITY)).collect();
    Ok(Cmd::SetSkin { mesh, skin: Some(s) })
}
