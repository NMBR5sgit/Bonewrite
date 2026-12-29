//! Bone-based facial auto-rig (roadmap feature 21): a one-click face rig
//! from geometry alone. [`face_rig`] places five face bones — head (root),
//! jaw, both eyes and mouth — on the mesh's bounding box, weights every
//! vertex to its nearest face bone, and answers the two proposals through
//! the learned intake: `skeleton.learned` ("Face rig") and, once the
//! skeleton is applied, `weights.learned`. The layout is the same
//! bounding-box heuristic the face-tracker suggester plugin uses, so the
//! video path and this one agree; the result is an ordinary skeleton the
//! rig tools edit.
//!
//! Deterministic: the same mesh gives the same proposals. No model runs.

use bw_ir::{IrScene, MeshId};
use serde_json::{json, Value};

use crate::learned::{self, LearnedSettings, SuggestionInput};
use crate::proposal::{AutoError, Limits, Proposal, ProposalKind};

/// The five face bones in creation order: (name, parent joint index).
pub const FACE_BONES: [(&str, Option<usize>); 5] =
    [("head", None), ("jaw", Some(0)), ("eye_left", Some(0)), ("eye_right", Some(0)), ("mouth", Some(1))];

/// The face-rig suggestion for `mesh`: five joints on the bounding box and
/// every vertex weighted to its nearest joint. Positions are in the mesh's
/// own vertex space.
pub fn face_suggestion(mesh: MeshId, positions: &[[f32; 3]]) -> Value {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for &p in positions {
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    let h = (hi[1] - lo[1]).max(1e-6);
    let w = (hi[0] - lo[0]).max(1e-6);
    let d = (hi[2] - lo[2]).max(1e-6);
    let cx = (lo[0] + hi[0]) / 2.0;
    let cz = (lo[2] + hi[2]) / 2.0;
    let joints: Vec<[f32; 3]> = vec![
        [cx, hi[1], cz],
        [cx, hi[1] - 0.12 * h, cz + 0.05 * d],
        [cx - 0.09 * w, hi[1] - 0.22 * h, cz],
        [cx + 0.09 * w, hi[1] - 0.22 * h, cz],
        [cx, hi[1] - 0.32 * h, cz + 0.05 * d],
    ];
    let joint_json: Vec<Value> = FACE_BONES
        .iter()
        .enumerate()
        .map(|(i, (name, parent))| {
            let p = joints[i];
            json!({ "name": name, "position": [p[0] as f64, p[1] as f64, p[2] as f64], "parent": parent.map(Value::from).unwrap_or(Value::Null) })
        })
        .collect();
    let weight_json: Vec<Value> = positions
        .iter()
        .enumerate()
        .map(|(v, &p)| {
            let best = joints
                .iter()
                .enumerate()
                .map(|(j, jp)| {
                    let dist = ((p[0] - jp[0]) as f64).powi(2) + ((p[1] - jp[1]) as f64).powi(2) + ((p[2] - jp[2]) as f64).powi(2);
                    (j, dist)
                })
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
                .map(|(j, _)| j)
                .unwrap_or(0);
            json!({ "vertex": v, "joint": best, "w": 1.0 })
        })
        .collect();
    json!({
        "schema": "bonewrite.suggestion/1",
        "mesh": mesh,
        "space": "mesh",
        "joints": joint_json,
        "weights": weight_json,
        "provenance": {
            "tool": "bonewrite-face-rig",
            "tool_version": "0.1.0",
            "model": "bounding-box heuristic (no model)",
            "runtime": "bonewrite",
            "settings": { "vertices": positions.len() },
        },
    })
}

/// What [`face_rig`] produced: the skeleton proposal and, given the skeleton
/// is applied first, the weights proposal. Apply `skeleton.cmd`, then
/// `weights.cmd` (both are single undo steps; the caller usually groups them).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceRig {
    pub skeleton: Proposal,
    pub weights: Proposal,
}

/// The face rig for `mesh` as learned proposals. Errors say why (no such
/// mesh, no vertices, intake rejection).
pub fn face_rig(scene: &IrScene, mesh: MeshId, limits: &Limits) -> Result<FaceRig, AutoError> {
    let m = scene.mesh(mesh).ok_or_else(|| AutoError::Unsuitable(format!("mesh {mesh} is not in the scene")))?;
    if m.positions.is_empty() {
        return Err(AutoError::Unsuitable("the mesh has no vertices".into()));
    }
    let text = face_suggestion(mesh, &m.positions).to_string();
    let settings = LearnedSettings { use_suggested_weights: true, skeleton_name: "Face rig".to_string(), ..Default::default() };
    let skeleton = learned::intake(scene, Some(mesh), &text, &settings, limits)?;
    // The weights proposal needs the skeleton in the scene, so ask on a copy
    // with the skeleton applied — exactly what the caller does next.
    let mut work = scene.clone();
    skeleton
        .cmd
        .clone()
        .apply(&mut work)
        .map_err(|e| AutoError::Unsuitable(format!("{}: {}", e.code, e.message)))?;
    let run = learned::run(&work, Some(mesh), &SuggestionInput { json: text, settings }, limits)?;
    let weights = run
        .proposals
        .into_iter()
        .find(|p| p.kind == ProposalKind::Weights)
        .ok_or_else(|| AutoError::Unsuitable(run.failure.unwrap_or_else(|| "no weights proposal".into())))?;
    Ok(FaceRig { skeleton, weights })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::{TriMesh, scene_of};

    fn head() -> IrScene {
        // A head-shaped tube: tall enough for the five joints to separate.
        // scene_of numbers its meshes from 1.
        scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.4, 12, 16)])
    }

    #[test]
    fn the_face_rig_is_five_bones_with_full_weights_and_is_deterministic() {
        let s = head();
        let a = face_rig(&s, 1, &Limits::default()).unwrap();
        let b = face_rig(&s, 1, &Limits::default()).unwrap();
        assert_eq!(a, b, "deterministic");
        assert_eq!(a.skeleton.preview.bones.len(), 5);
        let names: Vec<&str> = a.skeleton.preview.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["head", "jaw", "eye_left", "eye_right", "mouth"]);

        let mut t = s.clone();
        a.skeleton.cmd.clone().apply(&mut t).unwrap();
        let sk = t.skeletons.first().unwrap();
        assert_eq!(sk.name, "Face rig");
        assert_eq!(sk.bones.len(), 5);
        // The jaw hangs below the head, the mouth below the jaw (world heads).
        let ys: Vec<f64> = a.skeleton.preview.bones.iter().map(|b| b.head[1]).collect();
        assert!(ys[1] < ys[0] && ys[4] < ys[1], "{ys:?}");

        let mut t2 = t.clone();
        a.weights.cmd.clone().apply(&mut t2).unwrap();
        let skin = t2.meshes[0].skin.as_ref().expect("the mesh is skinned");
        assert_eq!(skin.influences_per_vertex.len(), t2.meshes[0].positions.len());
        assert!(skin.influences_per_vertex.iter().all(|w| !w.is_empty()), "every vertex has a bone");
    }

    #[test]
    fn a_mesh_that_is_not_there_says_so() {
        let s = head();
        let e = face_rig(&s, 99, &Limits::default()).unwrap_err();
        assert!(e.to_string().contains("99"), "{e}");
    }
}