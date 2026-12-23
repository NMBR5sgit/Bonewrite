//! Bone poses and node world transforms.

use bw_ir::{IrScene, IrSkeleton};
use bw_math::{IDENTITY, Mat4, Trs, mat4_mul};
use std::collections::HashMap;

/// Local transform per bone, in bone order (parents before children).
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    pub locals: Vec<Trs>,
}

impl Pose {
    pub fn rest(sk: &IrSkeleton) -> Self {
        Self { locals: sk.bones.iter().map(|b| b.rest_local).collect() }
    }

    pub fn bind(sk: &IrSkeleton) -> Self {
        Self { locals: sk.bones.iter().map(|b| b.bind_local).collect() }
    }

    /// World (skeleton-space) matrices. A missing local falls back to the
    /// rest transform. A parent index that is not earlier in the list (which
    /// IR validation rejects) is treated as a root rather than panicking.
    pub fn world(&self, sk: &IrSkeleton) -> Vec<Mat4> {
        let mut out: Vec<Mat4> = Vec::with_capacity(sk.bones.len());
        for (i, b) in sk.bones.iter().enumerate() {
            let local = self.locals.get(i).unwrap_or(&b.rest_local).to_mat4();
            let w = match usize::try_from(b.parent_index).ok().filter(|&p| p < i) {
                Some(p) => mat4_mul(&out[p], &local),
                None => local,
            };
            out.push(w);
        }
        out
    }
}

/// One pose per skeleton, in `IrScene::skeletons` order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScenePose {
    pub skeletons: Vec<Pose>,
}

impl ScenePose {
    pub fn rest(scene: &IrScene) -> Self {
        Self { skeletons: scene.skeletons.iter().map(Pose::rest).collect() }
    }
}

/// World matrix of every node, in `IrScene::nodes` order. `parent` refers to
/// a node id. Unknown parents and cycles are cut, so the node is treated as
/// a root at the point where the chain breaks.
pub fn node_world_matrices(scene: &IrScene) -> Vec<Mat4> {
    let n = scene.nodes.len();
    let index: HashMap<u32, usize> = scene.nodes.iter().enumerate().map(|(i, x)| (x.id, i)).collect();
    let parent: Vec<Option<usize>> = scene.nodes.iter().map(|x| x.parent.and_then(|p| index.get(&p).copied())).collect();
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    for start in 0..n {
        // Walk up to the first resolved ancestor, then resolve back down.
        let mut chain = vec![start];
        let mut cur = start;
        while world[cur].is_none() {
            match parent[cur] {
                Some(p) if world[p].is_none() && !chain.contains(&p) => {
                    chain.push(p);
                    cur = p;
                }
                _ => break,
            }
        }
        for &c in chain.iter().rev() {
            if world[c].is_some() {
                continue;
            }
            let local = scene.nodes[c].local.to_mat4();
            let pw = parent[c].and_then(|p| world[p]);
            world[c] = Some(pw.map_or(local, |p| mat4_mul(&p, &local)));
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}
