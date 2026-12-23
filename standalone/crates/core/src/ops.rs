//! Structural skeleton helpers shared by commands and the rig engine.
//!
//! Skeletons are flat, topologically ordered arrays; skins refer to bones by
//! index. Any structural edit (reparent, remove) may reorder bones, so the
//! permutation must be applied to every skin binding that targets the
//! skeleton (influence indices and inverse bind matrices).

use bw_ir::{IrScene, IrSkeleton, NodeId, SkeletonId};
use bw_math::{IDENTITY, Mat4, mat4_mul};

/// `id` and then each ancestor up to the root. Stops after `nodes.len()`
/// steps, so a (invalid) cyclic hierarchy cannot loop forever.
pub fn node_ancestors(scene: &IrScene, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let index: std::collections::HashMap<NodeId, usize> = scene.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut cur = Some(id);
    let mut left = scene.nodes.len() + 1;
    std::iter::from_fn(move || {
        let c = cur?;
        if left == 0 {
            return None;
        }
        left -= 1;
        cur = index.get(&c).and_then(|&i| scene.nodes[i].parent);
        Some(c)
    })
}

/// World matrix of one node (product of locals along its ancestor chain).
/// Missing ids contribute identity.
pub fn node_world(scene: &IrScene, id: NodeId) -> Mat4 {
    let index: std::collections::HashMap<NodeId, usize> = scene.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let chain: Vec<NodeId> = node_ancestors(scene, id).collect();
    chain.iter().rev().fold(IDENTITY, |acc, c| match index.get(c) {
        Some(&i) => mat4_mul(&acc, &scene.nodes[i].local.to_mat4()),
        None => acc,
    })
}

/// World matrix a skeleton lives under: the first node that references it
/// directly or through its mesh's skin, else identity.
pub fn skeleton_world(scene: &IrScene, id: SkeletonId) -> Mat4 {
    scene
        .nodes
        .iter()
        .find(|n| n.skeleton == Some(id) || n.mesh.and_then(|m| scene.mesh(m)).and_then(|m| m.skin.as_ref()).is_some_and(|k| k.skeleton == id))
        .map_or(IDENTITY, |n| node_world(scene, n.id))
}

/// Compute a stable topological order: parents before children, and among
/// siblings/roots the original index order is kept (deterministic).
/// `parents[i]` is the parent index of bone i in the *current* array
/// (may be > i). Returns `None` if there is a cycle.
pub fn topo_order(parents: &[i32]) -> Option<Vec<usize>> {
    let n = parents.len();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for (i, &p) in parents.iter().enumerate() {
        if p < 0 {
            roots.push(i);
        } else if (p as usize) < n {
            children[p as usize].push(i);
        } else {
            return None;
        }
    }
    let mut order = Vec::with_capacity(n);
    // Pre-order DFS with explicit stack; children visited in index order.
    for r in roots {
        let mut stack = vec![r];
        while let Some(i) = stack.pop() {
            order.push(i);
            for &c in children[i].iter().rev() {
                stack.push(c);
            }
        }
    }
    if order.len() == n { Some(order) } else { None }
}

/// Reorder `skeleton` into topological order given (possibly invalid-order)
/// parent indices, and remap every skin in `scene` that targets it.
/// Returns false (and changes nothing) on a cycle.
pub fn reorder_skeleton(scene: &mut IrScene, skeleton: SkeletonId, parents: &[i32]) -> bool {
    let Some(order) = topo_order(parents) else { return false };
    let Some(sk) = scene.skeleton_mut(skeleton) else { return false };
    // old index -> new index
    let mut new_of_old = vec![0usize; order.len()];
    for (new_i, &old_i) in order.iter().enumerate() {
        new_of_old[old_i] = new_i;
    }
    let old_bones = std::mem::take(&mut sk.bones);
    let mut bones = Vec::with_capacity(old_bones.len());
    for &old_i in &order {
        let mut b = old_bones[old_i].clone();
        b.parent_index = if parents[old_i] < 0 { -1 } else { new_of_old[parents[old_i] as usize] as i32 };
        bones.push(b);
    }
    sk.bones = bones;
    sk.recount_roots();
    remap_skins(scene, skeleton, &new_of_old);
    true
}

/// Apply an old→new bone index map to all skins of `skeleton`.
/// `usize::MAX` in the map means "bone removed": its influences are dropped
/// (caller is responsible for renormalising / reporting).
pub fn remap_skins(scene: &mut IrScene, skeleton: SkeletonId, new_of_old: &[usize]) {
    let new_len = new_of_old.iter().filter(|&&v| v != usize::MAX).count();
    for m in scene.meshes.iter_mut() {
        let Some(skin) = m.skin.as_mut() else { continue };
        if skin.skeleton != skeleton {
            continue;
        }
        for infl in skin.influences_per_vertex.iter_mut() {
            infl.retain(|i| new_of_old.get(i.bone_index as usize).is_some_and(|&n| n != usize::MAX));
            for i in infl.iter_mut() {
                i.bone_index = new_of_old[i.bone_index as usize] as u32;
            }
        }
        if skin.inverse_bind_matrices.len() == new_of_old.len() {
            let mut ibm = vec![bw_math::IDENTITY; new_len];
            for (old_i, &n) in new_of_old.iter().enumerate() {
                if n != usize::MAX {
                    ibm[n] = skin.inverse_bind_matrices[old_i];
                }
            }
            skin.inverse_bind_matrices = ibm;
        }
    }
}

/// True if `candidate` is `bone` or one of its descendants.
pub fn is_descendant(sk: &IrSkeleton, bone: usize, candidate: usize) -> bool {
    let mut cur = candidate as i32;
    let mut steps = 0;
    while cur >= 0 && steps <= sk.bones.len() {
        if cur as usize == bone {
            return true;
        }
        cur = sk.bones[cur as usize].parent_index;
        steps += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topo_basic_and_cycle() {
        // 0 <- 2 <- 1  (1's parent is 2 which comes later)
        assert_eq!(topo_order(&[-1, 2, 0]).unwrap(), vec![0, 2, 1]);
        assert!(topo_order(&[1, 0]).is_none());
        assert!(topo_order(&[-1, 5]).is_none());
        assert_eq!(topo_order(&[]).unwrap(), Vec::<usize>::new());
        // two roots keep original order
        assert_eq!(topo_order(&[-1, -1, 0, 1]).unwrap(), vec![0, 2, 1, 3]);
    }
}
