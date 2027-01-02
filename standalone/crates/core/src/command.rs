//! Serializable scene mutations (ADR-0008).
//!
//! `Cmd::apply` validates first and mutates only on success, so a failed
//! command leaves the scene untouched. It returns the exact inverse command.
//! Structural edits (remove/reparent) use a snapshot inverse
//! (`RestoreSkeleton`) because they renumber bone indices in every skin.

use bw_ir::{
    BoneDisplay, BoneKey, BoneRole, BoneSide, Influence, IrAnimationClip, IrAttribute, IrBone, IrConstraint, IrExpression, IrImage, IrMaterial, IrMesh, IrNode, IrTextureRef, IrScene, IrSkeleton, IrSkinBinding, JointLimits, MeshId, NodeId, SelectionSet,
    SkeletonId, SymmetrySettings,
};
use bw_math::{mat4_inverse, mat4_mul, Trs};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::ops;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for CmdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for CmdError {}

fn e(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError { code, message: message.into() }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Cmd {
    AddSkeleton { skeleton: IrSkeleton },
    RemoveSkeleton { id: SkeletonId },
    /// Append a bone (parent must already exist). New IBMs are appended to
    /// every skin bound to the skeleton (computed from the bind pose).
    AddBone { skeleton: SkeletonId, bone: IrBone },
    /// Remove a bone; children are re-parented to its parent keeping their
    /// world transforms; its influences transfer to the parent (or are
    /// dropped when it is a root).
    RemoveBone { skeleton: SkeletonId, bone_id: u32 },
    /// Change parent (None = make root). `keep_world` preserves the world
    /// rest/bind transforms by recomputing locals.
    ReparentBone { skeleton: SkeletonId, bone_id: u32, new_parent: Option<u32>, keep_world: bool },
    RenameBone { skeleton: SkeletonId, bone_id: u32, name: String },
    SetRestTransform { skeleton: SkeletonId, bone_id: u32, rest_local: Trs },
    /// Replace the influence lists of the given vertices (one weight stroke).
    SetInfluences { mesh: MeshId, vertices: Vec<(u32, Vec<Influence>)> },
    /// Create or replace the skin binding of a mesh.
    SetSkin { mesh: MeshId, skin: Option<IrSkinBinding> },
    SetExtension { key: String, value: Option<serde_json::Value> },
    AddMesh { mesh: IrMesh },
    RemoveMesh { id: MeshId },
    AddNode { node: IrNode },
    RemoveNode { id: NodeId },
    SetNodeTransform { id: NodeId, local: Trs },
    RenameNode { id: NodeId, name: String },
    SetNodeVisible { id: NodeId, visible: bool },
    /// Set (or clear) the mesh a node references. `NODE_MISSING` for an
    /// unknown node, `MESH_MISSING` when `mesh` names no mesh.
    SetNodeMesh { id: NodeId, mesh: Option<MeshId> },
    /// Change a node's parent (None = scene root). `keep_world` recomputes
    /// `local` so the node does not move; parenting under itself or a
    /// descendant is `NODE_CYCLE`.
    ReparentNode { id: NodeId, new_parent: Option<NodeId>, keep_world: bool },
    /// Snapshot restore used as inverse of structural edits.
    RestoreSkeleton {
        id: SkeletonId,
        index: usize,
        skeleton: Option<IrSkeleton>,
        skins: Vec<(MeshId, Option<IrSkinBinding>)>,
    },
    RestoreMesh { index: usize, mesh: IrMesh },
    /// Replace a mesh (same id) wholesale, e.g. when binding bakes its
    /// node transform into the vertices (ADR-0019).
    ReplaceMesh { mesh: IrMesh },
    RestoreNode { index: usize, node: IrNode },
    /// Set a bone's rest and bind locals together. Changing the bind of a
    /// skeleton that a skin is bound to is `BONE_BIND_LOCKED` (rebinding is
    /// a skinning operation).
    SetBoneLocals { skeleton: SkeletonId, bone_id: u32, rest_local: Trs, bind_local: Trs },
    /// Replace a bone's non-structural properties.
    SetBoneProps { skeleton: SkeletonId, bone_id: u32, props: BoneProps },
    /// Insert a constraint at `index` (end when `None` or past the end).
    AddConstraint { constraint: IrConstraint, index: Option<usize> },
    RemoveConstraint { id: u32 },
    /// Replace the constraint with the same id.
    SetConstraint { constraint: IrConstraint },
    /// Create, replace (`Some`) or remove (`None`) the attribute `name`.
    /// New entries go to `index` (end when `None`).
    SetAttribute { name: String, attribute: Option<IrAttribute>, index: Option<usize> },
    /// Create, replace or remove the selection set `name` (as `SetAttribute`).
    SetSelectionSet { name: String, set: Option<SelectionSet>, index: Option<usize> },
    SetSymmetry { settings: SymmetrySettings },
    /// Create, replace (`Some`) or remove (`None`) the expression `id`
    /// (as `SetAttribute`; replacing keeps the list position). Morph and
    /// bone references must exist when the expression is written.
    SetExpression { id: u32, expression: Option<IrExpression>, index: Option<usize> },
    /// Create, replace (`Some`) or remove (`None`) the pose driver `id`
    /// (ADR-0078; as `SetExpression`). Its bone and every shape it sets
    /// must exist; rotations must be unit quaternions.
    SetPoseDriver { id: u32, driver: Option<bw_ir::IrPoseDriver>, index: Option<usize> },
    /// Set (`Some(blend)`) or clear (`None`) the IK/FK blend of a two-bone
    /// chain (roadmap feature 2): `upper` the chain root, `lower` its tip and
    /// the owner of the two-bone IK to blend. blend 0 = FK, 1 = IK; an entry
    /// is keyed by the (upper, lower) pair. Both bones must exist.
    SetIkFk { upper: BoneKey, lower: BoneKey, blend: Option<f32> },
    /// Set (`Some(stretch)`) or clear (`None`) the stretch-to-length of a
    /// two-bone chain (roadmap feature 14), keyed by the (upper, lower) pair.
    /// `max` is clamped to 1.0..=3.0; both bones must exist.
    SetStretch { upper: BoneKey, lower: BoneKey, stretch: Option<bw_ir::IrStretch> },
    /// Create, replace (`Some`) or remove (`None`) an NLA track (roadmap
    /// feature 16), keyed by name; a replacement keeps its list position, a
    /// removal remembers it. The track's name must equal `name` and be
    /// non-empty; strip starts and fades must be >= 0 and scales > 0.
    SetNlaTrack { name: String, track: Option<bw_ir::IrNlaTrack>, index: Option<usize> },
    /// Create, replace (`Some`) or remove (`None`) a saved pose of the pose
    /// library (roadmap feature 4), keyed by id; a replacement keeps its list
    /// position, a removal remembers it. The pose's id must equal `id`, its
    /// name non-empty and unique, and every bone it covers must exist.
    SetLibraryPose { id: u32, pose: Option<bw_ir::IrLibraryPose>, index: Option<usize> },
    /// Create, replace (`Some`) or remove (`None`) the animation clip
    /// `name` (as `SetAttribute`; replacing keeps the list position, a
    /// removal remembers it). The clip's own name must equal `name` and
    /// be non-empty; channel contents are not judged here (imported clips
    /// may carry channels the sampler skips).
    SetClip { name: String, clip: Option<IrAnimationClip>, index: Option<usize> },
    /// Install a whole skeleton set (skeletons, skins, node skeletons, rig,
    /// clips, extension bag) and return the one it replaced. Skeleton
    /// merging (ADR-0072) and its undo are this command.
    ReplaceSkeletonSet { set: Box<crate::skeleton_merge::SkeletonSet> },
    /// Replace image `index` (`Some`, `index` < count), append one
    /// (`Some`, `index` == count) or remove the last (`None`, `index` ==
    /// count - 1, and no material uses it). Other removals would shift the
    /// materials' image references, so they are refused.
    SetImage { index: usize, image: Option<IrImage> },
    /// Replace material `index`; its texture references must name images
    /// that exist.
    SetMaterial { index: usize, material: IrMaterial },
    Batch { label: String, cmds: Vec<Cmd> },
}

/// The texture references of a material, in [`bw_ir::TextureSlot`] order.
fn texture_refs(m: &IrMaterial) -> impl Iterator<Item = &IrTextureRef> {
    [&m.base_color_texture, &m.metallic_roughness_texture, &m.normal_texture, &m.occlusion_texture, &m.emissive_texture].into_iter().flatten()
}

/// The editable, non-structural part of an [`IrBone`] (everything except
/// id, parent, name and transforms, which have their own commands).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoneProps {
    pub length: f64,
    pub roll: f64,
    pub role: BoneRole,
    pub side: BoneSide,
    pub deform: bool,
    pub semantic_tags: Vec<String>,
    pub limits: Option<JointLimits>,
    pub symmetry_partner: Option<u32>,
    pub standard_map: BTreeMap<String, String>,
    pub display: BoneDisplay,
    #[serde(default)]
    pub envelope: Option<bw_ir::Envelope>,
    pub extensions: BTreeMap<String, serde_json::Value>,
}

impl BoneProps {
    pub fn of(b: &IrBone) -> Self {
        Self {
            length: b.length,
            roll: b.roll,
            role: b.role,
            side: b.side,
            deform: b.deform,
            semantic_tags: b.semantic_tags.clone(),
            limits: b.limits,
            symmetry_partner: b.symmetry_partner,
            standard_map: b.standard_map.clone(),
            display: b.display.clone(),
            envelope: b.envelope,
            extensions: b.extensions.clone(),
        }
    }

    pub fn write_to(self, b: &mut IrBone) {
        b.length = self.length;
        b.roll = self.roll;
        b.role = self.role;
        b.side = self.side;
        b.deform = self.deform;
        b.semantic_tags = self.semantic_tags;
        b.limits = self.limits;
        b.symmetry_partner = self.symmetry_partner;
        b.standard_map = self.standard_map;
        b.display = self.display;
        b.envelope = self.envelope;
        b.extensions = self.extensions;
    }
}

impl Cmd {
    pub fn label(&self) -> String {
        match self {
            Cmd::Batch { label, .. } => label.clone(),
            other => {
                let v = serde_json::to_value(other).unwrap_or_default();
                v.get("op").and_then(|o| o.as_str()).unwrap_or("cmd").to_string()
            }
        }
    }

    pub fn apply(self, scene: &mut IrScene) -> Result<Cmd, CmdError> {
        match self {
            Cmd::AddSkeleton { mut skeleton } => {
                if scene.skeleton(skeleton.id).is_some() {
                    return Err(e("SKELETON_EXISTS", format!("skeleton {} exists", skeleton.id)));
                }
                check_skeleton(&skeleton)?;
                skeleton.recount_roots();
                let id = skeleton.id;
                scene.skeletons.push(skeleton);
                Ok(Cmd::RemoveSkeleton { id })
            }
            Cmd::RemoveSkeleton { id } => {
                let snap = snapshot(scene, id)?;
                let idx = scene.skeletons.iter().position(|s| s.id == id).expect("snapshot checked");
                scene.skeletons.remove(idx);
                for m in scene.meshes.iter_mut() {
                    if m.skin.as_ref().is_some_and(|s| s.skeleton == id) {
                        m.skin = None;
                    }
                }
                Ok(snap)
            }
            Cmd::AddBone { skeleton, bone } => {
                let sk = scene.skeleton(skeleton).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {skeleton}")))?;
                if sk.index_of(bone.id).is_some() {
                    return Err(e("BONE_ID_EXISTS", format!("bone id {} exists", bone.id)));
                }
                if bone.parent_index >= sk.bones.len() as i32 {
                    return Err(e("BONE_PARENT_MISSING", format!("parent index {} out of range", bone.parent_index)));
                }
                check_trs(&bone.rest_local)?;
                check_trs(&bone.bind_local)?;
                let worlds = sk.world_bind_matrices();
                let local = bone.bind_local.to_mat4();
                let world = if bone.parent_index >= 0 { mat4_mul(&worlds[bone.parent_index as usize], &local) } else { local };
                let ibm = mat4_inverse(&world).ok_or_else(|| e("BONE_BIND_SINGULAR", "bind transform is singular"))?;
                let id = bone.id;
                let sk = scene.skeleton_mut(skeleton).expect("checked");
                sk.bones.push(bone);
                sk.recount_roots();
                for m in scene.meshes.iter_mut() {
                    if let Some(skin) = m.skin.as_mut().filter(|s| s.skeleton == skeleton) {
                        skin.inverse_bind_matrices.push(ibm);
                    }
                }
                Ok(Cmd::RemoveBone { skeleton, bone_id: id })
            }
            Cmd::RemoveBone { skeleton, bone_id } => {
                let snap = snapshot(scene, skeleton)?;
                let sk = scene.skeleton(skeleton).expect("snapshot checked");
                let idx = sk.index_of(bone_id).ok_or_else(|| e("BONE_MISSING", format!("bone {bone_id}")))?;
                let parent = sk.bones[idx].parent_index;
                let removed_local_rest = sk.bones[idx].rest_local.to_mat4();
                let removed_local_bind = sk.bones[idx].bind_local.to_mat4();
                // Transfer influences to the parent before renumbering.
                for m in scene.meshes.iter_mut() {
                    let Some(skin) = m.skin.as_mut().filter(|s| s.skeleton == skeleton) else { continue };
                    for infl in skin.influences_per_vertex.iter_mut() {
                        transfer_influence(infl, idx as u32, parent);
                    }
                }
                let sk = scene.skeleton_mut(skeleton).expect("checked");
                // Re-parent children (keep world: child_local = removed_local * child_local).
                for b in sk.bones.iter_mut() {
                    if b.parent_index == idx as i32 {
                        b.parent_index = parent;
                        b.rest_local = compose(&removed_local_rest, &b.rest_local);
                        b.bind_local = compose(&removed_local_bind, &b.bind_local);
                    }
                }
                sk.bones.remove(idx);
                for b in sk.bones.iter_mut() {
                    if b.parent_index > idx as i32 {
                        b.parent_index -= 1;
                    }
                }
                sk.recount_roots();
                let n_old = sk.bones.len() + 1;
                let map: Vec<usize> = (0..n_old)
                    .map(|i| match i.cmp(&idx) {
                        std::cmp::Ordering::Less => i,
                        std::cmp::Ordering::Equal => usize::MAX,
                        std::cmp::Ordering::Greater => i - 1,
                    })
                    .collect();
                ops::remap_skins(scene, skeleton, &map);
                Ok(snap)
            }
            Cmd::ReparentBone { skeleton, bone_id, new_parent, keep_world } => {
                let snap = snapshot(scene, skeleton)?;
                let sk = scene.skeleton(skeleton).expect("snapshot checked");
                let idx = sk.index_of(bone_id).ok_or_else(|| e("BONE_MISSING", format!("bone {bone_id}")))?;
                let new_p = match new_parent {
                    None => -1i32,
                    Some(pid) => {
                        let p = sk.index_of(pid).ok_or_else(|| e("BONE_PARENT_MISSING", format!("bone {pid}")))?;
                        if ops::is_descendant(sk, idx, p) {
                            return Err(e("BONE_CYCLE", format!("bone {pid} is {bone_id} or its descendant")));
                        }
                        p as i32
                    }
                };
                let (rest_w, bind_w) = (sk.world_rest_matrices(), sk.world_bind_matrices());
                let mut parents: Vec<i32> = sk.bones.iter().map(|b| b.parent_index).collect();
                parents[idx] = new_p;
                let sk = scene.skeleton_mut(skeleton).expect("checked");
                if keep_world {
                    let rel = |worlds: &[bw_math::Mat4]| -> Result<Trs, CmdError> {
                        let m = if new_p >= 0 {
                            let inv = mat4_inverse(&worlds[new_p as usize]).ok_or_else(|| e("BONE_PARENT_SINGULAR", "parent transform singular"))?;
                            mat4_mul(&inv, &worlds[idx])
                        } else {
                            worlds[idx]
                        };
                        Ok(Trs::from_mat4(&m).0)
                    };
                    sk.bones[idx].rest_local = rel(&rest_w)?;
                    sk.bones[idx].bind_local = rel(&bind_w)?;
                }
                sk.bones[idx].parent_index = new_p;
                if !ops::reorder_skeleton(scene, skeleton, &parents) {
                    // Unreachable given the descendant check; restore defensively.
                    snap.apply(scene)?;
                    return Err(e("BONE_CYCLE", "reparent would create a cycle"));
                }
                Ok(snap)
            }
            Cmd::RenameBone { skeleton, bone_id, name } => {
                let b = bone_mut(scene, skeleton, bone_id)?;
                let old = std::mem::replace(&mut b.name, name);
                Ok(Cmd::RenameBone { skeleton, bone_id, name: old })
            }
            Cmd::SetRestTransform { skeleton, bone_id, rest_local } => {
                check_trs(&rest_local)?;
                let b = bone_mut(scene, skeleton, bone_id)?;
                let old = std::mem::replace(&mut b.rest_local, rest_local);
                Ok(Cmd::SetRestTransform { skeleton, bone_id, rest_local: old })
            }
            Cmd::SetInfluences { mesh, vertices } => {
                let m = scene.mesh(mesh).ok_or_else(|| e("MESH_MISSING", format!("mesh {mesh}")))?;
                let skin = m.skin.as_ref().ok_or_else(|| e("MESH_NOT_SKINNED", format!("mesh {mesh} has no skin")))?;
                let nb = scene.skeleton(skin.skeleton).map(|s| s.bones.len()).unwrap_or(0);
                for (v, infl) in &vertices {
                    if *v as usize >= skin.influences_per_vertex.len() {
                        return Err(e("VERTEX_OOB", format!("vertex {v}")));
                    }
                    for i in infl {
                        if i.bone_index as usize >= nb {
                            return Err(e("BONE_INDEX_OOB", format!("bone index {}", i.bone_index)));
                        }
                        if !i.weight.is_finite() || i.weight < 0.0 {
                            return Err(e("WEIGHT_INVALID", format!("weight {}", i.weight)));
                        }
                    }
                }
                let skin = scene.mesh_mut(mesh).and_then(|m| m.skin.as_mut()).expect("checked");
                let mut old = Vec::with_capacity(vertices.len());
                for (v, infl) in vertices {
                    old.push((v, std::mem::replace(&mut skin.influences_per_vertex[v as usize], infl)));
                }
                old.reverse(); // so duplicate vertex entries restore correctly
                Ok(Cmd::SetInfluences { mesh, vertices: old })
            }
            Cmd::SetSkin { mesh, skin } => {
                if let Some(s) = &skin {
                    let sk = scene.skeleton(s.skeleton).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {}", s.skeleton)))?;
                    let m = scene.mesh(mesh).ok_or_else(|| e("MESH_MISSING", format!("mesh {mesh}")))?;
                    if s.inverse_bind_matrices.len() != sk.bones.len() || s.influences_per_vertex.len() != m.positions.len() {
                        return Err(e("SKIN_SHAPE", "skin arrays do not match skeleton/mesh sizes"));
                    }
                }
                let m = scene.mesh_mut(mesh).ok_or_else(|| e("MESH_MISSING", format!("mesh {mesh}")))?;
                let old = std::mem::replace(&mut m.skin, skin);
                Ok(Cmd::SetSkin { mesh, skin: old })
            }
            Cmd::SetExtension { key, value } => {
                if !bw_ir::IrExtensionBag::is_valid_key(&key) {
                    return Err(e("EXT_KEY_INVALID", format!("'{key}' is not 'namespace:key'")));
                }
                let old = match value {
                    Some(v) => scene.extensions.data.insert(key.clone(), v),
                    None => scene.extensions.data.remove(&key),
                };
                Ok(Cmd::SetExtension { key, value: old })
            }
            Cmd::AddMesh { mesh } => {
                if scene.mesh(mesh.id).is_some() {
                    return Err(e("MESH_EXISTS", format!("mesh {}", mesh.id)));
                }
                let id = mesh.id;
                scene.meshes.push(mesh);
                Ok(Cmd::RemoveMesh { id })
            }
            Cmd::RemoveMesh { id } => {
                let index = scene.meshes.iter().position(|m| m.id == id).ok_or_else(|| e("MESH_MISSING", format!("mesh {id}")))?;
                if scene.nodes.iter().any(|n| n.mesh == Some(id)) {
                    return Err(e("MESH_IN_USE", format!("mesh {id} is referenced by a node")));
                }
                let mesh = scene.meshes.remove(index);
                Ok(Cmd::RestoreMesh { index, mesh })
            }
            Cmd::RestoreMesh { index, mesh } => {
                let id = mesh.id;
                let index = index.min(scene.meshes.len());
                scene.meshes.insert(index, mesh);
                Ok(Cmd::RemoveMesh { id })
            }
            Cmd::ReplaceMesh { mesh } => {
                check_mesh_shape(&mesh)?;
                let id = mesh.id;
                let m = scene.mesh_mut(id).ok_or_else(|| e("MESH_MISSING", format!("mesh {id}")))?;
                Ok(Cmd::ReplaceMesh { mesh: std::mem::replace(m, mesh) })
            }
            Cmd::AddNode { node } => {
                if scene.nodes.iter().any(|n| n.id == node.id) {
                    return Err(e("NODE_EXISTS", format!("node {}", node.id)));
                }
                if let Some(p) = node.parent
                    && !scene.nodes.iter().any(|n| n.id == p)
                {
                    return Err(e("NODE_PARENT_MISSING", format!("node {p}")));
                }
                let id = node.id;
                scene.nodes.push(node);
                Ok(Cmd::RemoveNode { id })
            }
            Cmd::RemoveNode { id } => {
                let index = scene.nodes.iter().position(|n| n.id == id).ok_or_else(|| e("NODE_MISSING", format!("node {id}")))?;
                if scene.nodes.iter().any(|n| n.parent == Some(id)) {
                    return Err(e("NODE_HAS_CHILDREN", format!("node {id} has children")));
                }
                let node = scene.nodes.remove(index);
                Ok(Cmd::RestoreNode { index, node })
            }
            Cmd::SetNodeTransform { id, local } => {
                check_trs(&local)?;
                let n = node_mut(scene, id)?;
                let old = std::mem::replace(&mut n.local, local);
                Ok(Cmd::SetNodeTransform { id, local: old })
            }
            Cmd::RenameNode { id, name } => {
                let n = node_mut(scene, id)?;
                let old = std::mem::replace(&mut n.name, name);
                Ok(Cmd::RenameNode { id, name: old })
            }
            Cmd::SetNodeVisible { id, visible } => {
                let n = node_mut(scene, id)?;
                let old = std::mem::replace(&mut n.visible, visible);
                Ok(Cmd::SetNodeVisible { id, visible: old })
            }
            Cmd::SetNodeMesh { id, mesh } => {
                if let Some(m) = mesh
                    && scene.mesh(m).is_none()
                {
                    // Report a missing node first, as every other node command does.
                    node_mut(scene, id)?;
                    return Err(e("MESH_MISSING", format!("mesh {m}")));
                }
                let n = node_mut(scene, id)?;
                let old = std::mem::replace(&mut n.mesh, mesh);
                Ok(Cmd::SetNodeMesh { id, mesh: old })
            }
            Cmd::ReparentNode { id, new_parent, keep_world } => {
                let idx = scene.nodes.iter().position(|n| n.id == id).ok_or_else(|| e("NODE_MISSING", format!("node {id}")))?;
                if let Some(p) = new_parent {
                    if !scene.nodes.iter().any(|n| n.id == p) {
                        return Err(e("NODE_PARENT_MISSING", format!("node {p}")));
                    }
                    if ops::node_ancestors(scene, p).any(|a| a == id) {
                        return Err(e("NODE_CYCLE", format!("node {p} is {id} or its descendant")));
                    }
                }
                let (old_parent, old_local) = (scene.nodes[idx].parent, scene.nodes[idx].local);
                let local = if keep_world {
                    let world = ops::node_world(scene, id);
                    let m = match new_parent {
                        Some(p) => {
                            let inv = mat4_inverse(&ops::node_world(scene, p)).ok_or_else(|| e("NODE_PARENT_SINGULAR", "parent transform singular"))?;
                            mat4_mul(&inv, &world)
                        }
                        None => world,
                    };
                    let (trs, _exact) = Trs::from_mat4(&m);
                    check_trs(&trs)?;
                    trs
                } else {
                    old_local
                };
                let n = &mut scene.nodes[idx];
                n.parent = new_parent;
                n.local = local;
                Ok(Cmd::Batch {
                    label: "reparent_node".into(),
                    cmds: vec![Cmd::ReparentNode { id, new_parent: old_parent, keep_world: false }, Cmd::SetNodeTransform { id, local: old_local }],
                })
            }
            Cmd::RestoreNode { index, node } => {
                let id = node.id;
                let index = index.min(scene.nodes.len());
                scene.nodes.insert(index, node);
                Ok(Cmd::RemoveNode { id })
            }
            Cmd::RestoreSkeleton { id, index, skeleton, skins } => {
                // Capture current state as the inverse first.
                let inverse = match snapshot(scene, id) {
                    Ok(s) => s,
                    Err(_) => Cmd::RestoreSkeleton {
                        id,
                        index,
                        skeleton: None,
                        skins: skins.iter().map(|(mid, _)| (*mid, scene.mesh(*mid).and_then(|m| m.skin.clone()))).collect(),
                    },
                };
                scene.skeletons.retain(|s| s.id != id);
                if let Some(sk) = skeleton {
                    let index = index.min(scene.skeletons.len());
                    scene.skeletons.insert(index, sk);
                }
                for (mid, skin) in skins {
                    if let Some(m) = scene.mesh_mut(mid) {
                        m.skin = skin;
                    }
                }
                Ok(inverse)
            }
            Cmd::ReplaceSkeletonSet { set } => {
                let previous = set.install(scene)?;
                Ok(Cmd::ReplaceSkeletonSet { set: Box::new(previous) })
            }
            Cmd::SetBoneLocals { skeleton, bone_id, rest_local, bind_local } => {
                check_trs(&rest_local)?;
                check_trs(&bind_local)?;
                let bound = scene.meshes.iter().any(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton));
                let b = bone_mut(scene, skeleton, bone_id)?;
                if bound && b.bind_local != bind_local {
                    return Err(e("BONE_BIND_LOCKED", format!("skeleton {skeleton} is bound to a skin; its bind pose cannot be edited")));
                }
                let old_rest = std::mem::replace(&mut b.rest_local, rest_local);
                let old_bind = std::mem::replace(&mut b.bind_local, bind_local);
                Ok(Cmd::SetBoneLocals { skeleton, bone_id, rest_local: old_rest, bind_local: old_bind })
            }
            Cmd::SetBoneProps { skeleton, bone_id, props } => {
                check_props(scene, skeleton, bone_id, &props)?;
                let b = bone_mut(scene, skeleton, bone_id)?;
                let old = BoneProps::of(b);
                props.write_to(b);
                Ok(Cmd::SetBoneProps { skeleton, bone_id, props: old })
            }
            Cmd::AddConstraint { constraint, index } => {
                if scene.rig.constraint(constraint.id).is_some() {
                    return Err(e("CONSTRAINT_EXISTS", format!("constraint {}", constraint.id)));
                }
                check_constraint(scene, &constraint)?;
                let id = constraint.id;
                let list = &mut scene.rig.constraints;
                list.insert(index.unwrap_or(list.len()).min(list.len()), constraint);
                Ok(Cmd::RemoveConstraint { id })
            }
            Cmd::RemoveConstraint { id } => {
                let i = scene.rig.constraints.iter().position(|c| c.id == id).ok_or_else(|| e("CONSTRAINT_MISSING", format!("constraint {id}")))?;
                let constraint = scene.rig.constraints.remove(i);
                Ok(Cmd::AddConstraint { constraint, index: Some(i) })
            }
            Cmd::SetConstraint { constraint } => {
                let i = scene.rig.constraints.iter().position(|c| c.id == constraint.id).ok_or_else(|| e("CONSTRAINT_MISSING", format!("constraint {}", constraint.id)))?;
                check_constraint(scene, &constraint)?;
                let old = std::mem::replace(&mut scene.rig.constraints[i], constraint);
                Ok(Cmd::SetConstraint { constraint: old })
            }
            Cmd::SetAttribute { name, attribute, index } => {
                if let Some(a) = &attribute {
                    if a.name != name {
                        return Err(e("ATTRIBUTE_NAME_MISMATCH", format!("'{}' stored under '{name}'", a.name)));
                    }
                    if !a.value.is_finite() || !a.default.is_finite() {
                        return Err(e("ATTRIBUTE_NON_FINITE", format!("attribute '{name}'")));
                    }
                    if let Some(r) = &a.range {
                        check_range(r)?;
                    }
                }
                let (old, at) = upsert(&mut scene.rig.attributes, |a| a.name == name, attribute, index).map_err(|_| e("ATTRIBUTE_MISSING", format!("attribute '{name}'")))?;
                Ok(Cmd::SetAttribute { name, attribute: old, index: at })
            }
            Cmd::SetSelectionSet { name, set, index } => {
                if let Some(s) = &set
                    && s.name != name
                {
                    return Err(e("SELECTION_SET_NAME_MISMATCH", format!("'{}' stored under '{name}'", s.name)));
                }
                let (old, at) = upsert(&mut scene.rig.selection_sets, |s| s.name == name, set, index).map_err(|_| e("SELECTION_SET_MISSING", format!("selection set '{name}'")))?;
                Ok(Cmd::SetSelectionSet { name, set: old, index: at })
            }
            Cmd::SetSymmetry { settings } => {
                let n = settings.normal;
                if !n.iter().chain([&settings.offset, &settings.tolerance]).all(|v| v.is_finite()) || bw_math::length(n) < 1e-9 || settings.tolerance < 0.0 {
                    return Err(e("SYMMETRY_INVALID", "symmetry plane needs a finite non-zero normal and tolerance >= 0"));
                }
                let old = std::mem::replace(&mut scene.rig.symmetry, settings);
                Ok(Cmd::SetSymmetry { settings: old })
            }
            Cmd::SetExpression { id, expression, index } => {
                if let Some(x) = &expression {
                    if x.id != id {
                        return Err(e("EXPRESSION_ID_MISMATCH", format!("expression {} stored under id {id}", x.id)));
                    }
                    check_expression(scene, x)?;
                }
                let (old, at) = upsert(&mut scene.rig.expressions, |x| x.id == id, expression, index).map_err(|_| e("EXPRESSION_MISSING", format!("expression {id}")))?;
                Ok(Cmd::SetExpression { id, expression: old, index: at })
            }
            Cmd::SetPoseDriver { id, driver, index } => {
                if let Some(d) = &driver {
                    if d.id != id {
                        return Err(e("POSE_DRIVER_ID_MISMATCH", format!("pose driver {} stored under id {id}", d.id)));
                    }
                    check_pose_driver(scene, d)?;
                }
                let (old, at) = upsert(&mut scene.rig.pose_drivers, |d| d.id == id, driver, index).map_err(|_| e("POSE_DRIVER_MISSING", format!("pose driver {id}")))?;
                Ok(Cmd::SetPoseDriver { id, driver: old, index: at })
            }
            Cmd::SetIkFk { upper, lower, blend } => {
                for k in [upper, lower] {
                    if !scene.skeleton(k.skeleton).is_some_and(|s| s.index_of(k.bone).is_some()) {
                        return Err(e("BONE_MISSING", format!("bone {} of skeleton {}", k.bone, k.skeleton)));
                    }
                }
                let pred = |x: &bw_ir::IrIkFk| x.upper == upper && x.lower == lower;
                match blend {
                    Some(b) => {
                        let new = bw_ir::IrIkFk { upper, lower, blend: b.clamp(0.0, 1.0) };
                        let old = match scene.rig.ik_fk.iter().position(pred) {
                            Some(i) => Some(std::mem::replace(&mut scene.rig.ik_fk[i], new)),
                            None => {
                                scene.rig.ik_fk.push(new);
                                None
                            }
                        };
                        Ok(Cmd::SetIkFk { upper, lower, blend: old.map(|o| o.blend) })
                    }
                    None => {
                        let at = scene.rig.ik_fk.iter().position(pred).ok_or_else(|| e("IKFK_MISSING", "no IK/FK entry for this chain"))?;
                        let old = scene.rig.ik_fk.remove(at);
                        Ok(Cmd::SetIkFk { upper, lower, blend: Some(old.blend) })
                    }
                }
            }
            Cmd::SetStretch { upper, lower, stretch } => {
                for k in [upper, lower] {
                    if !scene.skeleton(k.skeleton).is_some_and(|s| s.index_of(k.bone).is_some()) {
                        return Err(e("BONE_MISSING", format!("bone {} of skeleton {}", k.bone, k.skeleton)));
                    }
                }
                let pred = |x: &bw_ir::IrStretch| x.upper == upper && x.lower == lower;
                match stretch {
                    Some(mut st) => {
                        st.max = st.max.clamp(1.0, 3.0);
                        let old = match scene.rig.stretch.iter().position(pred) {
                            Some(i) => Some(std::mem::replace(&mut scene.rig.stretch[i], st)),
                            None => {
                                scene.rig.stretch.push(st);
                                None
                            }
                        };
                        Ok(Cmd::SetStretch { upper, lower, stretch: old })
                    }
                    None => {
                        let at = scene.rig.stretch.iter().position(pred).ok_or_else(|| e("STRETCH_MISSING", "no stretch entry for this chain"))?;
                        let old = scene.rig.stretch.remove(at);
                        Ok(Cmd::SetStretch { upper, lower, stretch: Some(old) })
                    }
                }
            }
            Cmd::SetNlaTrack { name, track, index } => {
                if let Some(t) = &track {
                    if t.name != name {
                        return Err(e("NLA_TRACK_NAME_MISMATCH", format!("track '{}' stored under '{name}'", t.name)));
                    }
                    if name.trim().is_empty() {
                        return Err(e("NLA_TRACK_NAME_INVALID", "a track needs a name"));
                    }
                    for s in &t.strips {
                        if !(s.start.is_finite() && s.start >= 0.0) || !(s.scale.is_finite() && s.scale > 0.0) || !(s.fade_in.is_finite() && s.fade_in >= 0.0) || !(s.fade_out.is_finite() && s.fade_out >= 0.0) {
                            return Err(e("NLA_TRACK_INVALID", format!("strip '{}' of track '{name}' has a bad start, scale or fade", s.clip)));
                        }
                    }
                }
                let (old, at) = upsert(&mut scene.rig.nla_tracks, |t| t.name == name, track, index).map_err(|_| e("NLA_TRACK_MISSING", format!("NLA track '{name}'")))?;
                Ok(Cmd::SetNlaTrack { name, track: old, index: at })
            }
            Cmd::SetLibraryPose { id, pose, index } => {
                if let Some(p) = &pose {
                    if p.id != id {
                        return Err(e("LIBRARY_POSE_ID_MISMATCH", format!("pose {} stored under id {id}", p.id)));
                    }
                    if p.name.trim().is_empty() {
                        return Err(e("LIBRARY_POSE_NAME_EMPTY", format!("pose {id} has no name")));
                    }
                    let clash = scene.rig.pose_library.iter().any(|o| o.id != id && o.name == p.name);
                    if clash {
                        return Err(e("LIBRARY_POSE_NAME_TAKEN", format!("a pose is already named '{}'", p.name)));
                    }
                    for b in &p.bones {
                        if !scene.skeleton(b.skeleton).is_some_and(|s| s.index_of(b.bone).is_some()) {
                            return Err(e("BONE_MISSING", format!("bone {} of skeleton {}", b.bone, b.skeleton)));
                        }
                    }
                }
                let (old, at) = upsert(&mut scene.rig.pose_library, |p| p.id == id, pose, index).map_err(|_| e("LIBRARY_POSE_MISSING", format!("pose {id}")))?;
                Ok(Cmd::SetLibraryPose { id, pose: old, index: at })
            }
            Cmd::SetClip { name, clip, index } => {
                if let Some(c) = &clip {
                    if c.name != name {
                        return Err(e("CLIP_NAME_MISMATCH", format!("clip '{}' stored under '{name}'", c.name)));
                    }
                    if name.trim().is_empty() {
                        return Err(e("CLIP_NAME_INVALID", "a clip needs a name"));
                    }
                }
                let (old, at) = upsert(&mut scene.animations, |c| c.name == name, clip, index).map_err(|_| e("CLIP_MISSING", format!("clip '{name}'")))?;
                Ok(Cmd::SetClip { name, clip: old, index: at })
            }
            Cmd::SetImage { index, image } => {
                let n = scene.images.len();
                match image {
                    Some(img) if index < n => Ok(Cmd::SetImage { index, image: Some(std::mem::replace(&mut scene.images[index], img)) }),
                    Some(img) if index == n => {
                        scene.images.push(img);
                        Ok(Cmd::SetImage { index, image: None })
                    }
                    None if index + 1 == n => {
                        if let Some(m) = scene.materials.iter().find(|m| texture_refs(m).any(|r| r.image as usize == index)) {
                            return Err(e("IMAGE_IN_USE", format!("image {index} is used by material '{}'", m.name)));
                        }
                        let old = scene.images.pop().expect("one image");
                        Ok(Cmd::SetImage { index, image: Some(old) })
                    }
                    _ => Err(e("IMAGE_INDEX", format!("image {index} (the scene has {n}; only the last can be removed)"))),
                }
            }
            Cmd::SetMaterial { index, material } => {
                if index >= scene.materials.len() {
                    return Err(e("MATERIAL_MISSING", format!("material {index} (the scene has {})", scene.materials.len())));
                }
                if let Some(r) = texture_refs(&material).find(|r| r.image as usize >= scene.images.len()) {
                    return Err(e("MATERIAL_IMAGE_MISSING", format!("material '{}' uses image {} (the scene has {})", material.name, r.image, scene.images.len())));
                }
                Ok(Cmd::SetMaterial { index, material: std::mem::replace(&mut scene.materials[index], material) })
            }
            Cmd::Batch { label, cmds } => {
                let mut inverses = Vec::with_capacity(cmds.len());
                for c in cmds {
                    match c.apply(scene) {
                        Ok(inv) => inverses.push(inv),
                        Err(err) => {
                            for inv in inverses.into_iter().rev() {
                                inv.apply(scene).expect("inverse of a just-applied command must apply");
                            }
                            return Err(err);
                        }
                    }
                }
                inverses.reverse();
                Ok(Cmd::Batch { label, cmds: inverses })
            }
        }
    }
}

fn compose(parent_local: &bw_math::Mat4, child: &Trs) -> Trs {
    Trs::from_mat4(&mat4_mul(parent_local, &child.to_mat4())).0
}

fn transfer_influence(infl: &mut Vec<Influence>, removed: u32, parent: i32) {
    let Some(pos) = infl.iter().position(|i| i.bone_index == removed) else { return };
    let w = infl.remove(pos).weight;
    if parent >= 0 {
        match infl.iter_mut().find(|i| i.bone_index == parent as u32) {
            Some(p) => p.weight += w,
            None => infl.push(Influence { bone_index: parent as u32, weight: w }),
        }
    }
}

fn bone_mut(scene: &mut IrScene, skeleton: SkeletonId, bone_id: u32) -> Result<&mut IrBone, CmdError> {
    let sk = scene.skeleton_mut(skeleton).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {skeleton}")))?;
    let idx = sk.index_of(bone_id).ok_or_else(|| e("BONE_MISSING", format!("bone {bone_id}")))?;
    Ok(&mut sk.bones[idx])
}

fn node_mut(scene: &mut IrScene, id: NodeId) -> Result<&mut IrNode, CmdError> {
    scene.nodes.iter_mut().find(|n| n.id == id).ok_or_else(|| e("NODE_MISSING", format!("node {id}")))
}

fn snapshot(scene: &IrScene, id: SkeletonId) -> Result<Cmd, CmdError> {
    let index = scene.skeletons.iter().position(|s| s.id == id).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {id}")))?;
    let skins = scene
        .meshes
        .iter()
        .filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == id))
        .map(|m| (m.id, m.skin.clone()))
        .collect();
    Ok(Cmd::RestoreSkeleton { id, index, skeleton: Some(scene.skeletons[index].clone()), skins })
}

fn check_trs(t: &Trs) -> Result<(), CmdError> {
    if t.t.iter().chain(t.r.iter()).chain(t.s.iter()).any(|v| !v.is_finite()) {
        return Err(e("TRANSFORM_NON_FINITE", "transform has non-finite values"));
    }
    let ql = t.r.iter().map(|v| v * v).sum::<f64>().sqrt();
    if (ql - 1.0).abs() > 1e-6 {
        return Err(e("QUAT_NOT_UNIT", format!("quaternion length {ql}")));
    }
    Ok(())
}

/// Insert/replace (`value = Some`) or remove (`None`) the entry matching
/// `is`. Returns what the inverse needs: the previous value and, when an
/// entry was removed, where it was. `Err` when removing a missing entry.
fn upsert<T>(list: &mut Vec<T>, is: impl Fn(&T) -> bool, value: Option<T>, index: Option<usize>) -> Result<(Option<T>, Option<usize>), ()> {
    let at = list.iter().position(is);
    match (value, at) {
        (Some(v), Some(i)) => Ok((Some(std::mem::replace(&mut list[i], v)), None)),
        (Some(v), None) => {
            list.insert(index.unwrap_or(list.len()).min(list.len()), v);
            Ok((None, None))
        }
        (None, Some(i)) => Ok((Some(list.remove(i)), Some(i))),
        (None, None) => Err(()),
    }
}

fn check_range(r: &bw_ir::Range) -> Result<(), CmdError> {
    if !(r.min.is_finite() && r.max.is_finite()) || r.min > r.max {
        return Err(e("RANGE_INVALID", format!("range [{}, {}]", r.min, r.max)));
    }
    Ok(())
}

fn check_props(scene: &IrScene, skeleton: SkeletonId, bone_id: u32, p: &BoneProps) -> Result<(), CmdError> {
    let sk = scene.skeleton(skeleton).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {skeleton}")))?;
    if !p.length.is_finite() || p.length < 0.0 || !p.roll.is_finite() {
        return Err(e("BONE_PROPS_INVALID", format!("length {} / roll {}", p.length, p.roll)));
    }
    if !p.display.size.is_finite() || p.display.size <= 0.0 {
        return Err(e("BONE_PROPS_INVALID", format!("display size {}", p.display.size)));
    }
    if let Some(l) = p.limits
        && !(l.lower.is_finite() && l.upper.is_finite() && l.lower <= l.upper)
    {
        return Err(e("BONE_PROPS_INVALID", format!("limits [{}, {}]", l.lower, l.upper)));
    }
    if let Some(env) = p.envelope
        && !env.is_valid()
    {
        return Err(e("BONE_PROPS_INVALID", format!("envelope {env:?}")));
    }
    if let Some(partner) = p.symmetry_partner
        && (partner == bone_id || sk.index_of(partner).is_none())
    {
        return Err(e("BONE_PARTNER_INVALID", format!("partner {partner}")));
    }
    if let Some(k) = p.extensions.keys().find(|k| !bw_ir::IrExtensionBag::is_valid_key(k)) {
        return Err(e("EXT_KEY_INVALID", format!("'{k}' is not 'namespace:key'")));
    }
    Ok(())
}

/// Per-vertex arrays agree with the position count and indices are in range.
fn check_mesh_shape(m: &IrMesh) -> Result<(), CmdError> {
    let n = m.positions.len();
    let bad = |what: &str| Err(e("MESH_SHAPE", format!("mesh {}: {what} does not match {n} vertices", m.id)));
    if !m.normals.is_empty() && m.normals.len() != n {
        return bad("normals");
    }
    if !m.tangents.is_empty() && m.tangents.len() != n {
        return bad("tangents");
    }
    if m.uvs.iter().any(|u| u.len() != n) || m.colors.iter().any(|c| c.len() != n) {
        return bad("uv/colour set");
    }
    if m.blend_shapes.iter().any(|b| b.position_deltas.len() != n || b.normal_deltas.as_ref().is_some_and(|d| d.len() != n)) {
        return bad("blend shape");
    }
    if m.skin.as_ref().is_some_and(|s| s.influences_per_vertex.len() != n) {
        return bad("skin");
    }
    if !m.indices.len().is_multiple_of(3) || m.indices.iter().any(|&i| i as usize >= n) {
        return Err(e("MESH_SHAPE", format!("mesh {}: index buffer invalid", m.id)));
    }
    Ok(())
}

/// Cheap structural checks; full semantic validation is `bw_ir::validate`.
fn check_constraint(scene: &IrScene, c: &IrConstraint) -> Result<(), CmdError> {
    if !scene.skeleton(c.owner.skeleton).is_some_and(|s| s.index_of(c.owner.bone).is_some()) {
        return Err(e("CONSTRAINT_OWNER_MISSING", format!("constraint {} owner {:?}", c.id, c.owner)));
    }
    if !c.influence.is_finite() || !(0.0..=1.0).contains(&c.influence) {
        return Err(e("CONSTRAINT_INFLUENCE", format!("influence {}", c.influence)));
    }
    if let Some(k) = c.properties.keys().find(|k| !bw_ir::IrExtensionBag::is_valid_key(k)) {
        return Err(e("EXT_KEY_INVALID", format!("'{k}' is not 'namespace:key'")));
    }
    Ok(())
}

/// Structural checks for an expression about to be written: unique
/// non-empty name, finite data, and references that resolve now.
fn check_pose_driver(scene: &IrScene, d: &bw_ir::IrPoseDriver) -> Result<(), CmdError> {
    let bad = |m: String| e("POSE_DRIVER_INVALID", format!("pose driver '{}': {m}", d.name));
    if d.name.is_empty() {
        return Err(bad("the name is empty".into()));
    }
    if !scene.skeleton(d.bone.skeleton).is_some_and(|s| s.index_of(d.bone.bone).is_some()) {
        return Err(e("POSE_DRIVER_BONE_MISSING", format!("pose driver '{}' bone {}/{}", d.name, d.bone.skeleton, d.bone.bone)));
    }
    if let Some(r) = d.radius
        && !(r.is_finite() && r > 0.0)
    {
        return Err(bad(format!("radius {r} must be a positive number of radians")));
    }
    if d.poses.len() > bw_ir::MAX_DRIVER_POSES {
        return Err(bad(format!("{} poses, at most {}", d.poses.len(), bw_ir::MAX_DRIVER_POSES)));
    }
    for (i, p) in d.poses.iter().enumerate() {
        let len = p.rotation.iter().map(|v| v * v).sum::<f64>().sqrt();
        if p.rotation.iter().any(|v| !v.is_finite()) || (len - 1.0).abs() > 1e-6 {
            return Err(bad(format!("pose {i} rotation is not a unit quaternion")));
        }
        for m in &p.morphs {
            if !m.weight.is_finite() {
                return Err(bad(format!("pose {i} shape '{}' weight is not finite", m.shape)));
            }
            if !scene.mesh(m.mesh).is_some_and(|mesh| mesh.blend_shapes.iter().any(|b| b.name == m.shape)) {
                return Err(e("POSE_DRIVER_SHAPE_MISSING", format!("pose driver '{}': mesh {} has no blend shape '{}'", d.name, m.mesh, m.shape)));
            }
        }
        for b in &p.bones {
            if !b.weight.is_finite() || !b.scale.iter().all(|s| s.is_finite() && *s > 0.0) {
                return Err(bad(format!("pose {i} bone {}/{} needs a finite weight and positive scales", b.bone.skeleton, b.bone.bone)));
            }
            if !scene.skeleton(b.bone.skeleton).is_some_and(|s| s.index_of(b.bone.bone).is_some()) {
                return Err(e("POSE_DRIVER_BONE_MISSING", format!("pose driver '{}' scales bone {}/{}, which does not exist", d.name, b.bone.skeleton, b.bone.bone)));
            }
        }
    }
    let mut scales: Vec<(bw_ir::BoneKey, [f64; 3])> = Vec::new();
    for b in d.poses.iter().flat_map(|p| &p.bones) {
        match scales.iter().find(|(k, _)| *k == b.bone) {
            Some((_, s)) if *s != b.scale => return Err(bad(format!("bone {}/{} is given two different scales", b.bone.skeleton, b.bone.bone))),
            Some(_) => {}
            None => scales.push((b.bone, b.scale)),
        }
    }
    Ok(())
}

fn check_expression(scene: &IrScene, x: &IrExpression) -> Result<(), CmdError> {
    if x.name.is_empty() {
        return Err(e("EXPRESSION_NAME_INVALID", format!("expression {} has an empty name", x.id)));
    }
    if scene.rig.expressions.iter().any(|o| o.id != x.id && o.name == x.name) {
        return Err(e("EXPRESSION_NAME_EXISTS", format!("another expression is already named '{}'", x.name)));
    }
    for m in &x.morphs {
        if !m.weight.is_finite() {
            return Err(e("EXPRESSION_NON_FINITE", format!("expression '{}' morph '{}' weight", x.name, m.shape)));
        }
        let mesh = scene.mesh(m.mesh).ok_or_else(|| e("EXPRESSION_MESH_MISSING", format!("expression '{}' mesh {}", x.name, m.mesh)))?;
        if !mesh.blend_shapes.iter().any(|b| b.name == m.shape) {
            return Err(e("EXPRESSION_SHAPE_MISSING", format!("expression '{}': mesh {} has no blend shape '{}'", x.name, m.mesh, m.shape)));
        }
    }
    for b in &x.bones {
        check_trs(&b.offset).map_err(|c| e(if c.code == "QUAT_NOT_UNIT" { "EXPRESSION_QUAT_NOT_UNIT" } else { "EXPRESSION_NON_FINITE" }, format!("expression '{}' bone {}/{}: {}", x.name, b.skeleton, b.bone, c.message)))?;
        if !scene.skeleton(b.skeleton).is_some_and(|s| s.index_of(b.bone).is_some()) {
            return Err(e("EXPRESSION_BONE_MISSING", format!("expression '{}' bone {}/{}", x.name, b.skeleton, b.bone)));
        }
    }
    if let Some(p) = &x.preset
        && !p.split_once(':').is_some_and(|(ns, key)| !ns.is_empty() && !key.is_empty())
    {
        return Err(e("EXPRESSION_PRESET_INVALID", format!("preset '{p}' is not 'namespace:name'")));
    }
    Ok(())
}

fn check_skeleton(sk: &IrSkeleton) -> Result<(), CmdError> {
    let mut ids = std::collections::BTreeSet::new();
    for (i, b) in sk.bones.iter().enumerate() {
        if !ids.insert(b.id) {
            return Err(e("BONE_ID_DUPLICATE", format!("bone id {}", b.id)));
        }
        if b.parent_index >= i as i32 {
            return Err(e("BONE_PARENT_ORDER", format!("bone {} parent {}", b.id, b.parent_index)));
        }
        check_trs(&b.rest_local)?;
        check_trs(&b.bind_local)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{validate, IssueLevel};

    fn chain_scene() -> IrScene {
        let mut s = IrScene::default();
        let up = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
        let mut sk = IrSkeleton { id: 7, name: "rig".into(), bones: vec![], root_count: 0 };
        sk.bones.push(IrBone::new(10, -1, "a", Trs::IDENTITY, 1.0));
        sk.bones.push(IrBone::new(11, 0, "b", up, 1.0));
        sk.bones.push(IrBone::new(12, 1, "c", up, 1.0));
        sk.recount_roots();
        let ibm: Vec<_> = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
        s.skeletons.push(sk);
        let positions = vec![[0.0, 0.5, 0.0], [0.0, 1.5, 0.0], [0.0, 2.5, 0.0]];
        let infl = vec![
            vec![Influence { bone_index: 0, weight: 1.0 }],
            vec![Influence { bone_index: 1, weight: 0.5 }, Influence { bone_index: 0, weight: 0.5 }],
            vec![Influence { bone_index: 2, weight: 1.0 }],
        ];
        s.meshes.push(IrMesh {
            id: 1,
            name: "m".into(),
            positions,
            indices: vec![0, 1, 2],
            skin: Some(IrSkinBinding { skeleton: 7, influences_per_vertex: infl, inverse_bind_matrices: ibm }),
            ..Default::default()
        });
        s
    }

    fn no_errors(s: &IrScene) {
        let errs: Vec<_> = validate(s).into_iter().filter(|i| i.level == IssueLevel::Error).collect();
        assert!(errs.is_empty(), "{errs:?}");
    }

    fn roundtrip(cmd: Cmd) -> (IrScene, IrScene) {
        let mut s = chain_scene();
        let before = s.clone();
        let inv = cmd.apply(&mut s).expect("apply");
        no_errors(&s);
        let after = s.clone();
        let redo = inv.apply(&mut s).expect("undo");
        assert_eq!(s, before, "undo must restore exactly");
        redo.apply(&mut s).expect("redo");
        assert_eq!(s, after, "redo must reapply exactly");
        (before, after)
    }

    #[test]
    fn add_bone_appends_ibm_and_undoes() {
        let bone = IrBone::new(13, 2, "d", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 1.0);
        let (_, after) = roundtrip(Cmd::AddBone { skeleton: 7, bone });
        let skin = after.meshes[0].skin.as_ref().unwrap();
        assert_eq!(skin.inverse_bind_matrices.len(), 4);
        // world of d = (0,3,0) → IBM translation (0,-3,0)
        assert!((skin.inverse_bind_matrices[3][13] + 3.0).abs() < 1e-12);
    }

    #[test]
    fn remove_middle_bone_reparents_and_transfers_weights() {
        let (_, after) = roundtrip(Cmd::RemoveBone { skeleton: 7, bone_id: 11 });
        let sk = &after.skeletons[0];
        assert_eq!(sk.bones.len(), 2);
        assert_eq!(sk.bones[1].id, 12);
        assert_eq!(sk.bones[1].parent_index, 0);
        // c keeps world position y=2
        assert!((sk.bones[1].rest_local.t[1] - 2.0).abs() < 1e-12);
        let infl = &after.meshes[0].skin.as_ref().unwrap().influences_per_vertex;
        assert_eq!(infl[1], vec![Influence { bone_index: 0, weight: 1.0 }]);
        assert_eq!(infl[2], vec![Influence { bone_index: 1, weight: 1.0 }]);
    }

    #[test]
    fn reparent_to_root_keeps_world_and_reorders() {
        let (before, after) = roundtrip(Cmd::ReparentBone { skeleton: 7, bone_id: 11, new_parent: None, keep_world: true });
        let sk = &after.skeletons[0];
        assert_eq!(sk.root_count, 2);
        // world positions preserved
        let wb = before.skeletons[0].world_rest_matrices();
        let wa = sk.world_rest_matrices();
        for (id, old_i) in [(10u32, 0usize), (11, 1), (12, 2)] {
            let new_i = sk.index_of(id).unwrap();
            assert!(bw_math::mat4_max_abs_diff(&wb[old_i], &wa[new_i]) < 1e-9);
        }
    }

    #[test]
    fn reparent_cycle_rejected_without_change() {
        let mut s = chain_scene();
        let before = s.clone();
        let err = Cmd::ReparentBone { skeleton: 7, bone_id: 10, new_parent: Some(12), keep_world: true }.apply(&mut s).unwrap_err();
        assert_eq!(err.code, "BONE_CYCLE");
        assert_eq!(s, before);
    }

    #[test]
    fn reparent_forward_parent_reorders_skin_indices() {
        // Make a new root bone "z" (index 3), then parent "a" (index 0) under it.
        let mut s = chain_scene();
        Cmd::AddBone { skeleton: 7, bone: IrBone::new(20, -1, "z", Trs { t: [5.0, 0.0, 0.0], ..Trs::IDENTITY }, 1.0) }
            .apply(&mut s)
            .unwrap();
        let before = s.clone();
        let inv = Cmd::ReparentBone { skeleton: 7, bone_id: 10, new_parent: Some(20), keep_world: true }.apply(&mut s).unwrap();
        no_errors(&s);
        let sk = &s.skeletons[0];
        assert_eq!(sk.bones[0].id, 20, "new root first");
        let a = sk.index_of(10).unwrap() as u32;
        let infl = &s.meshes[0].skin.as_ref().unwrap().influences_per_vertex;
        assert_eq!(infl[0][0].bone_index, a, "skin follows the reorder");
        inv.apply(&mut s).unwrap();
        assert_eq!(s, before);
    }

    #[test]
    fn set_influences_validates_and_undoes() {
        roundtrip(Cmd::SetInfluences { mesh: 1, vertices: vec![(0, vec![Influence { bone_index: 2, weight: 1.0 }])] });
        let mut s = chain_scene();
        let before = s.clone();
        let bad = Cmd::SetInfluences { mesh: 1, vertices: vec![(0, vec![Influence { bone_index: 9, weight: 1.0 }])] };
        assert_eq!(bad.apply(&mut s).unwrap_err().code, "BONE_INDEX_OOB");
        assert_eq!(s, before);
    }

    #[test]
    fn duplicate_vertex_in_stroke_restores_original() {
        let mut s = chain_scene();
        let before = s.clone();
        let w = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
        let inv = Cmd::SetInfluences { mesh: 1, vertices: vec![(0, w(1)), (0, w(2))] }.apply(&mut s).unwrap();
        inv.apply(&mut s).unwrap();
        assert_eq!(s, before);
    }

    #[test]
    fn batch_rolls_back_on_failure() {
        let mut s = chain_scene();
        let before = s.clone();
        let batch = Cmd::Batch {
            label: "t".into(),
            cmds: vec![
                Cmd::RenameBone { skeleton: 7, bone_id: 10, name: "renamed".into() },
                Cmd::RemoveBone { skeleton: 7, bone_id: 999 },
            ],
        };
        assert_eq!(batch.apply(&mut s).unwrap_err().code, "BONE_MISSING");
        assert_eq!(s, before);
    }

    #[test]
    fn remove_skeleton_and_extension_roundtrip() {
        roundtrip(Cmd::RemoveSkeleton { id: 7 });
        roundtrip(Cmd::SetExtension { key: "test:k".into(), value: Some(serde_json::json!({"a": 1})) });
        let mut s = chain_scene();
        assert_eq!(Cmd::SetExtension { key: "bad".into(), value: None }.apply(&mut s).unwrap_err().code, "EXT_KEY_INVALID");
    }

    #[test]
    fn non_unit_quat_rejected() {
        let mut s = chain_scene();
        let t = Trs { r: [0.0, 0.0, 0.0, 2.0], ..Trs::IDENTITY };
        assert_eq!(Cmd::SetRestTransform { skeleton: 7, bone_id: 10, rest_local: t }.apply(&mut s).unwrap_err().code, "QUAT_NOT_UNIT");
    }

    fn node(id: NodeId, parent: Option<NodeId>, t: [f64; 3]) -> IrNode {
        IrNode { id, name: format!("n{id}"), parent, local: Trs { t, ..Trs::IDENTITY }, mesh: None, skeleton: None, tags: vec![], visible: true }
    }

    /// root(1) at x=1 → child(2) at y=2 → leaf(3) rotated; other(4) root at z=5 scaled 2.
    fn node_scene() -> IrScene {
        let mut s = chain_scene();
        s.nodes.push(node(1, None, [1.0, 0.0, 0.0]));
        s.nodes.push(node(2, Some(1), [0.0, 2.0, 0.0]));
        let mut leaf = node(3, Some(2), [0.0, 0.0, 1.0]);
        leaf.local.r = bw_math::quat_from_axis_angle([0.0, 1.0, 0.0], 0.7);
        s.nodes.push(leaf);
        let mut other = node(4, None, [0.0, 0.0, 5.0]);
        other.local.s = [2.0; 3];
        other.local.r = bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 0.3);
        s.nodes.push(other);
        s
    }

    fn node_roundtrip(cmd: Cmd) -> (IrScene, IrScene) {
        let mut s = node_scene();
        let before = s.clone();
        let inv = cmd.apply(&mut s).expect("apply");
        no_errors(&s);
        let after = s.clone();
        let redo = inv.apply(&mut s).expect("undo");
        assert_eq!(s, before, "undo must restore exactly");
        redo.apply(&mut s).expect("redo");
        assert_eq!(s, after, "redo must reapply exactly");
        (before, after)
    }

    #[test]
    fn node_property_commands_undo() {
        let t = Trs { t: [3.0, 4.0, 5.0], ..Trs::IDENTITY };
        let (_, a) = node_roundtrip(Cmd::SetNodeTransform { id: 2, local: t });
        assert_eq!(a.nodes[1].local, t);
        let (_, a) = node_roundtrip(Cmd::RenameNode { id: 3, name: "leaf".into() });
        assert_eq!(a.nodes[2].name, "leaf");
        let (_, a) = node_roundtrip(Cmd::SetNodeVisible { id: 4, visible: false });
        assert!(!a.nodes[3].visible);
        let mut s = node_scene();
        assert_eq!(Cmd::RenameNode { id: 99, name: "x".into() }.apply(&mut s).unwrap_err().code, "NODE_MISSING");
        let bad = Trs { t: [f64::NAN, 0.0, 0.0], ..Trs::IDENTITY };
        assert_eq!(Cmd::SetNodeTransform { id: 1, local: bad }.apply(&mut s).unwrap_err().code, "TRANSFORM_NON_FINITE");
        assert_eq!(s, node_scene());
    }

    #[test]
    fn reparent_node_keeps_world_and_undoes() {
        for (id, parent) in [(3, Some(4)), (2, None), (3, Some(1)), (4, Some(3))] {
            let (before, after) = node_roundtrip(Cmd::ReparentNode { id, new_parent: parent, keep_world: true });
            let n = after.nodes.iter().find(|n| n.id == id).unwrap();
            assert_eq!(n.parent, parent);
            for k in 1..=4 {
                let d = bw_math::mat4_max_abs_diff(&ops::node_world(&before, k), &ops::node_world(&after, k));
                assert!(d < 1e-9, "node {k} moved by {d} after reparenting {id} under {parent:?}");
            }
        }
        // Without keep_world the local is kept and the world changes.
        let (before, after) = node_roundtrip(Cmd::ReparentNode { id: 2, new_parent: None, keep_world: false });
        assert_eq!(before.nodes[1].local, after.nodes[1].local);
        assert!(bw_math::mat4_max_abs_diff(&ops::node_world(&before, 2), &ops::node_world(&after, 2)) > 0.5);
    }

    #[test]
    fn reparent_node_rejects_cycles_and_missing() {
        let mut s = node_scene();
        let before = s.clone();
        for (id, p, code) in [(1, Some(3), "NODE_CYCLE"), (2, Some(2), "NODE_CYCLE"), (2, Some(77), "NODE_PARENT_MISSING"), (77, None, "NODE_MISSING")] {
            assert_eq!(Cmd::ReparentNode { id, new_parent: p, keep_world: true }.apply(&mut s).unwrap_err().code, code);
            assert_eq!(s, before);
        }
    }

    #[test]
    fn node_ancestors_survive_cycles_and_deep_chains() {
        let mut s = IrScene::default();
        s.nodes.push(node(0, Some(1), [0.0; 3]));
        s.nodes.push(node(1, Some(0), [0.0; 3]));
        assert!(ops::node_ancestors(&s, 0).count() <= 3, "bounded on invalid cycles");
        // 10k-deep chain: world is the sum of translations; linear time.
        let mut s = IrScene::default();
        for i in 0..10_000u32 {
            s.nodes.push(node(i, i.checked_sub(1), [0.0, 1.0, 0.0]));
        }
        let w = ops::node_world(&s, 9_999);
        assert!((w[13] - 10_000.0).abs() < 1e-6);
        let inv = Cmd::ReparentNode { id: 9_999, new_parent: Some(0), keep_world: true }.apply(&mut s).unwrap();
        assert!((s.nodes[9_999].local.t[1] - 9_999.0).abs() < 1e-6);
        inv.apply(&mut s).unwrap();
        assert_eq!(s.nodes[9_999].parent, Some(9_998));
    }

    fn face_scene() -> IrScene {
        let mut s = chain_scene();
        let n = s.meshes[0].positions.len();
        s.meshes[0].blend_shapes = ["jawOpen", "smile"]
            .iter()
            .map(|name| bw_ir::IrBlendShape { name: (*name).into(), position_deltas: vec![[0.0, 0.1, 0.0]; n], normal_deltas: None, default_weight: 0.0 })
            .collect();
        s
    }

    fn expr(id: u32, name: &str) -> IrExpression {
        let mut x = IrExpression::new(id, name);
        x.morphs.push(bw_ir::MorphBinding { mesh: 1, shape: "jawOpen".into(), weight: 0.8 });
        x.bones.push(bw_ir::BonePoseOffset { skeleton: 7, bone: 12, offset: Trs { t: [0.0, -0.02, 0.0], ..Trs::IDENTITY } });
        x.preset = Some("arkit:jawOpen".into());
        x
    }

    #[test]
    fn set_pose_driver_upserts_checks_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let pose = bw_ir::DriverPose { rotation: bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 1.0), morphs: vec![bw_ir::MorphBinding { mesh: 1, shape: "smile".into(), weight: 1.0 }], bones: Vec::new() };
        let d = bw_ir::IrPoseDriver { id: 3, name: "jaw".into(), bone: bw_ir::BoneKey { skeleton: 7, bone: 12 }, enabled: true, mode: Default::default(), radius: None, poses: vec![pose] };
        let inv = Cmd::SetPoseDriver { id: 3, driver: Some(d.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_drivers, vec![d.clone()]);
        let mut d2 = d.clone();
        d2.radius = Some(0.5);
        let inv2 = Cmd::SetPoseDriver { id: 3, driver: Some(d2.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_drivers, vec![d2]);
        inv2.apply(&mut s).unwrap();
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        let code = |d: bw_ir::IrPoseDriver, s: &mut IrScene| Cmd::SetPoseDriver { id: d.id, driver: Some(d), index: None }.apply(s).unwrap_err().code;
        let mut bad = d.clone();
        bad.bone.bone = 999;
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_BONE_MISSING");
        let mut bad = d.clone();
        bad.poses[0].morphs[0].shape = "gone".into();
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_SHAPE_MISSING");
        let mut bad = d.clone();
        bad.poses[0].rotation = [0.0, 0.0, 0.0, 2.0];
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_INVALID");
        let mut bad = d.clone();
        bad.radius = Some(f64::NAN);
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_INVALID");
        // ADR-0090 bone scale bindings: the bone must exist, scales be
        // positive, and one bone has one scale.
        let scale = |bone: u32, sc: [f64; 3]| bw_ir::BoneScaleBinding { bone: bw_ir::BoneKey { skeleton: 7, bone }, scale: sc, weight: 1.0 };
        let mut good = d.clone();
        good.poses[0].bones.push(scale(12, [2.0, 1.0, 1.0]));
        let inv = Cmd::SetPoseDriver { id: 3, driver: Some(good.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_drivers, vec![good.clone()]);
        inv.apply(&mut s).unwrap();
        let mut bad = good.clone();
        bad.poses[0].bones[0].bone.bone = 999;
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_BONE_MISSING");
        let mut bad = good.clone();
        bad.poses[0].bones[0].scale[0] = 0.0;
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_INVALID");
        let mut bad = good.clone();
        bad.poses[0].bones[0].weight = f32::INFINITY;
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_INVALID");
        let mut bad = good;
        bad.poses.push(bw_ir::DriverPose { rotation: bw_math::quat_from_axis_angle([0.0, 0.0, 1.0], 1.0), morphs: Vec::new(), bones: vec![scale(12, [3.0, 1.0, 1.0])] });
        assert_eq!(code(bad, &mut s), "POSE_DRIVER_INVALID", "two scales for one bone");
        assert_eq!(Cmd::SetPoseDriver { id: 42, driver: None, index: None }.apply(&mut s).unwrap_err().code, "POSE_DRIVER_MISSING");
        assert_eq!(s, s0);
    }

    #[test]
    fn set_ik_fk_upserts_clears_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let u = bw_ir::BoneKey { skeleton: 7, bone: 10 };
        let l = bw_ir::BoneKey { skeleton: 7, bone: 11 };
        let inv = Cmd::SetIkFk { upper: u, lower: l, blend: Some(0.5) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.ik_fk, vec![bw_ir::IrIkFk { upper: u, lower: l, blend: 0.5 }]);
        // A second set replaces the entry for the same chain.
        let inv2 = Cmd::SetIkFk { upper: u, lower: l, blend: Some(0.25) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.ik_fk, vec![bw_ir::IrIkFk { upper: u, lower: l, blend: 0.25 }]);
        inv2.apply(&mut s).unwrap();
        assert_eq!(s.rig.ik_fk, vec![bw_ir::IrIkFk { upper: u, lower: l, blend: 0.5 }]);
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Out-of-range blends clamp; a missing chain cannot be cleared.
        Cmd::SetIkFk { upper: u, lower: l, blend: Some(2.0) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.ik_fk[0].blend, 1.0);
        Cmd::SetIkFk { upper: u, lower: l, blend: None }.apply(&mut s).unwrap();
        assert!(s.rig.ik_fk.is_empty());
        assert_eq!(Cmd::SetIkFk { upper: u, lower: l, blend: None }.apply(&mut s).unwrap_err().code, "IKFK_MISSING");
        let mut bad = bw_ir::BoneKey { skeleton: 7, bone: 999 };
        assert_eq!(Cmd::SetIkFk { upper: u, lower: bad, blend: Some(0.5) }.apply(&mut s).unwrap_err().code, "BONE_MISSING");
        bad = u;
        let u2 = bw_ir::BoneKey { skeleton: 99, bone: 1 };
        assert_eq!(Cmd::SetIkFk { upper: u2, lower: bad, blend: Some(0.5) }.apply(&mut s).unwrap_err().code, "BONE_MISSING");
        assert_eq!(s, s0);
    }

    #[test]
    fn set_stretch_upserts_clears_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let u = bw_ir::BoneKey { skeleton: 7, bone: 10 };
        let l = bw_ir::BoneKey { skeleton: 7, bone: 11 };
        let st = |max: f32, squash: bool| bw_ir::IrStretch { upper: u, lower: l, max, squash };
        let inv = Cmd::SetStretch { upper: u, lower: l, stretch: Some(st(1.5, false)) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.stretch, vec![st(1.5, false)]);
        // A second set replaces the entry for the same chain.
        let inv2 = Cmd::SetStretch { upper: u, lower: l, stretch: Some(st(2.0, true)) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.stretch, vec![st(2.0, true)]);
        inv2.apply(&mut s).unwrap();
        assert_eq!(s.rig.stretch, vec![st(1.5, false)]);
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Out-of-range maxima clamp; a missing chain cannot be cleared.
        Cmd::SetStretch { upper: u, lower: l, stretch: Some(st(9.0, false)) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.stretch[0].max, 3.0);
        Cmd::SetStretch { upper: u, lower: l, stretch: Some(st(0.5, false)) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.stretch[0].max, 1.0);
        Cmd::SetStretch { upper: u, lower: l, stretch: None }.apply(&mut s).unwrap();
        assert!(s.rig.stretch.is_empty());
        assert_eq!(Cmd::SetStretch { upper: u, lower: l, stretch: None }.apply(&mut s).unwrap_err().code, "STRETCH_MISSING");
        let bad = bw_ir::BoneKey { skeleton: 7, bone: 999 };
        assert_eq!(Cmd::SetStretch { upper: u, lower: bad, stretch: Some(st(1.5, false)) }.apply(&mut s).unwrap_err().code, "BONE_MISSING");
        assert_eq!(s, s0);
    }

    #[test]
    fn set_nla_track_upserts_removes_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let track = |name: &str, strips: Vec<bw_ir::IrNlaStrip>| bw_ir::IrNlaTrack { name: name.into(), strips };
        let strip = bw_ir::IrNlaStrip { clip: "walk".into(), start: 0.5, scale: 1.0, blend: bw_ir::NlaBlend::Add, fade_in: 0.25, fade_out: 0.0 };
        let inv = Cmd::SetNlaTrack { name: "body".into(), track: Some(track("body", vec![strip.clone()])), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.nla_tracks, vec![track("body", vec![strip.clone()])]);
        // A second set replaces the track under the same name.
        let inv2 = Cmd::SetNlaTrack { name: "body".into(), track: Some(track("body", vec![])), index: None }.apply(&mut s).unwrap();
        assert!(s.rig.nla_tracks[0].strips.is_empty());
        inv2.apply(&mut s).unwrap();
        assert_eq!(s.rig.nla_tracks, vec![track("body", vec![strip.clone()])]);
        // Removal remembers the position.
        let inv3 = Cmd::SetNlaTrack { name: "body".into(), track: None, index: None }.apply(&mut s).unwrap();
        assert!(s.rig.nla_tracks.is_empty());
        inv3.apply(&mut s).unwrap();
        assert_eq!(s.rig.nla_tracks, vec![track("body", vec![strip.clone()])]);
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Validation: name mismatch, empty name, bad strip values, missing track.
        let bad = track("legs", vec![]);
        assert_eq!(Cmd::SetNlaTrack { name: "body".into(), track: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "NLA_TRACK_NAME_MISMATCH");
        let bad = track("  ", vec![]);
        assert_eq!(Cmd::SetNlaTrack { name: "  ".into(), track: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "NLA_TRACK_NAME_INVALID");
        let bad = track("body", vec![bw_ir::IrNlaStrip { clip: "walk".into(), start: -1.0, scale: 1.0, blend: bw_ir::NlaBlend::Add, fade_in: 0.0, fade_out: 0.0 }]);
        assert_eq!(Cmd::SetNlaTrack { name: "body".into(), track: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "NLA_TRACK_INVALID");
        assert_eq!(Cmd::SetNlaTrack { name: "nope".into(), track: None, index: None }.apply(&mut s).unwrap_err().code, "NLA_TRACK_MISSING");
        assert_eq!(s, s0);
    }

    #[test]
    fn set_library_pose_upserts_removes_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let p = bw_ir::IrLibraryPose {
            id: 1,
            name: "T-pose".into(),
            bones: vec![bw_ir::LibraryBonePose { skeleton: 7, bone: 10, pose: bw_math::Trs { t: [0.0, 0.1, 0.0], ..bw_math::Trs::IDENTITY } }],
        };
        let inv = Cmd::SetLibraryPose { id: 1, pose: Some(p.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_library, vec![p.clone()]);
        // A second set replaces the entry under the same id.
        let mut p2 = p.clone();
        p2.name = "reach".into();
        let inv2 = Cmd::SetLibraryPose { id: 1, pose: Some(p2.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_library, vec![p2.clone()]);
        inv2.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_library, vec![p.clone()]);
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Removal remembers the position.
        let inv = Cmd::SetLibraryPose { id: 1, pose: Some(p.clone()), index: None }.apply(&mut s).unwrap();
        let inv2 = Cmd::SetLibraryPose { id: 1, pose: None, index: None }.apply(&mut s).unwrap();
        assert!(s.rig.pose_library.is_empty());
        inv2.apply(&mut s).unwrap();
        assert_eq!(s.rig.pose_library, vec![p.clone()]);
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Validation: id mismatch, empty name, taken name, missing bone, missing pose.
        let mut bad = p.clone();
        bad.id = 2;
        assert_eq!(Cmd::SetLibraryPose { id: 1, pose: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "LIBRARY_POSE_ID_MISMATCH");
        let mut bad = p.clone();
        bad.name = "  ".into();
        assert_eq!(Cmd::SetLibraryPose { id: 1, pose: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "LIBRARY_POSE_NAME_EMPTY");
        Cmd::SetLibraryPose { id: 1, pose: Some(p.clone()), index: None }.apply(&mut s).unwrap();
        let mut bad = p.clone();
        bad.id = 2;
        bad.name = "T-pose".into();
        assert_eq!(Cmd::SetLibraryPose { id: 2, pose: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "LIBRARY_POSE_NAME_TAKEN");
        let mut bad = p.clone();
        bad.id = 3;
        bad.name = "wave".into();
        bad.bones[0].bone = 999;
        assert_eq!(Cmd::SetLibraryPose { id: 3, pose: Some(bad), index: None }.apply(&mut s).unwrap_err().code, "BONE_MISSING");
        assert_eq!(Cmd::SetLibraryPose { id: 42, pose: None, index: None }.apply(&mut s).unwrap_err().code, "LIBRARY_POSE_MISSING");
        assert_eq!(s.rig.pose_library.len(), 1);
    }

    #[test]
    fn set_expression_upserts_removes_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let a = expr(0, "a");
        let b = expr(1, "b");
        let inv_a = Cmd::SetExpression { id: 0, expression: Some(a.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(inv_a, Cmd::SetExpression { id: 0, expression: None, index: None });
        let inv_b = Cmd::SetExpression { id: 1, expression: Some(b.clone()), index: Some(0) }.apply(&mut s).unwrap();
        assert_eq!(s.rig.expressions, [b.clone(), a.clone()], "inserted at index");
        no_errors(&s);

        // Replace keeps the position; the inverse restores the old value.
        let mut a2 = a.clone();
        a2.morphs[0].weight = 0.25;
        let before = s.clone();
        let inv_r = Cmd::SetExpression { id: 0, expression: Some(a2.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.rig.expressions[1], a2);
        let redo = inv_r.clone().apply(&mut s).unwrap();
        assert_eq!(s, before);
        redo.apply(&mut s).unwrap();
        assert_eq!(s.rig.expressions[1], a2);
        inv_r.apply(&mut s).unwrap();
        assert_eq!(s, before);

        // Remove remembers the position, so undo is exact.
        let inv_rm = Cmd::SetExpression { id: 1, expression: None, index: None }.apply(&mut s).unwrap();
        assert_eq!(inv_rm, Cmd::SetExpression { id: 1, expression: Some(b), index: Some(0) });
        let removed = s.clone();
        inv_rm.apply(&mut s).unwrap();
        assert_eq!(s, before);
        Cmd::SetExpression { id: 1, expression: None, index: None }.apply(&mut s).unwrap();
        assert_eq!(s, removed);

        // Undo everything back to the start.
        inv_a.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        let _ = inv_b;
    }

    #[test]
    fn set_expression_validates_before_mutating() {
        let mut s = face_scene();
        Cmd::SetExpression { id: 0, expression: Some(expr(0, "a")), index: None }.apply(&mut s).unwrap();
        let before = s.clone();
        let mut run = |f: &dyn Fn(&mut IrExpression), expect: &str| {
            let mut x = expr(5, "new");
            f(&mut x);
            let code = Cmd::SetExpression { id: 5, expression: Some(x), index: None }.apply(&mut s).unwrap_err().code;
            assert_eq!(code, expect);
            assert_eq!(s, before, "{expect} must not mutate");
        };
        run(&|x| x.id = 6, "EXPRESSION_ID_MISMATCH");
        run(&|x| x.name.clear(), "EXPRESSION_NAME_INVALID");
        run(&|x| x.name = "a".into(), "EXPRESSION_NAME_EXISTS");
        run(&|x| x.morphs[0].weight = f32::NAN, "EXPRESSION_NON_FINITE");
        run(&|x| x.bones[0].offset.t[1] = f64::INFINITY, "EXPRESSION_NON_FINITE");
        run(&|x| x.bones[0].offset.r = [0.0, 0.0, 0.0, 3.0], "EXPRESSION_QUAT_NOT_UNIT");
        run(&|x| x.morphs[0].mesh = 99, "EXPRESSION_MESH_MISSING");
        run(&|x| x.morphs[0].shape = "nope".into(), "EXPRESSION_SHAPE_MISSING");
        run(&|x| x.bones[0].bone = 99, "EXPRESSION_BONE_MISSING");
        run(&|x| x.preset = Some("bad".into()), "EXPRESSION_PRESET_INVALID");
        assert_eq!(Cmd::SetExpression { id: 42, expression: None, index: None }.apply(&mut s).unwrap_err().code, "EXPRESSION_MISSING");
        // Replacing an expression keeping its own name is fine.
        Cmd::SetExpression { id: 0, expression: Some(expr(0, "a")), index: None }.apply(&mut s).unwrap();
    }

    #[test]
    fn set_expression_batch_is_one_undo_step() {
        let mut s = face_scene();
        let s0 = s.clone();
        let batch = Cmd::Batch {
            label: "expressions".into(),
            cmds: vec![
                Cmd::SetExpression { id: 0, expression: Some(expr(0, "a")), index: None },
                Cmd::SetExpression { id: 1, expression: Some(expr(1, "b")), index: None },
            ],
        };
        let inv = batch.apply(&mut s).unwrap();
        assert_eq!(s.rig.expressions.len(), 2);
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // A failing member rolls the whole batch back.
        let bad = Cmd::Batch {
            label: "expressions".into(),
            cmds: vec![
                Cmd::SetExpression { id: 0, expression: Some(expr(0, "a")), index: None },
                Cmd::SetExpression { id: 1, expression: Some(expr(1, "a")), index: None },
            ],
        };
        assert_eq!(bad.apply(&mut s).unwrap_err().code, "EXPRESSION_NAME_EXISTS");
        assert_eq!(s, s0);
        let c = Cmd::SetExpression { id: 0, expression: Some(expr(0, "a")), index: None };
        let j = serde_json::to_string(&c).unwrap();
        assert!(j.contains(r#""op":"set_expression""#));
        assert_eq!(serde_json::from_str::<Cmd>(&j).unwrap(), c);
    }

    #[test]
    fn commands_serialize_roundtrip() {
        let c = Cmd::Batch {
            label: "x".into(),
            cmds: vec![Cmd::RenameBone { skeleton: 1, bone_id: 2, name: "n".into() }, Cmd::RemoveMesh { id: 3 }],
        };
        let j = serde_json::to_string(&c).unwrap();
        assert!(j.contains(r#""op":"batch""#));
        let back: Cmd = serde_json::from_str(&j).unwrap();
        assert_eq!(back, c);
        assert_eq!(Cmd::RemoveMesh { id: 1 }.label(), "remove_mesh");
    }

    fn clip(name: &str, v: f32) -> bw_ir::IrAnimationClip {
        bw_ir::IrAnimationClip {
            name: name.into(),
            channels: vec![bw_ir::IrAnimChannel {
                target: bw_ir::AnimTarget::Bone { skeleton: 7, bone_id: 12 },
                path: bw_ir::AnimPath::Translation,
                interpolation: bw_ir::Interpolation::Linear,
                times: vec![0.0, 1.0],
                values: vec![0.0, 0.0, 0.0, v, 0.0, 0.0],
            }],
        }
    }

    #[test]
    fn set_clip_upserts_removes_and_undoes_exactly() {
        let mut s = face_scene();
        let s0 = s.clone();
        let (a, b) = (clip("a", 1.0), clip("b", 2.0));
        let inv_a = Cmd::SetClip { name: "a".into(), clip: Some(a.clone()), index: None }.apply(&mut s).unwrap();
        assert_eq!(inv_a, Cmd::SetClip { name: "a".into(), clip: None, index: None });
        Cmd::SetClip { name: "b".into(), clip: Some(b.clone()), index: Some(0) }.apply(&mut s).unwrap();
        assert_eq!(s.animations, [b.clone(), a.clone()]);
        // Replace keeps the position and is exactly undoable.
        let before = s.clone();
        let inv = Cmd::SetClip { name: "a".into(), clip: Some(clip("a", 9.0)), index: None }.apply(&mut s).unwrap();
        assert_eq!(s.animations[1], clip("a", 9.0));
        inv.apply(&mut s).unwrap();
        assert_eq!(s, before);
        // Remove remembers the position.
        let inv_rm = Cmd::SetClip { name: "b".into(), clip: None, index: None }.apply(&mut s).unwrap();
        assert_eq!(inv_rm, Cmd::SetClip { name: "b".into(), clip: Some(b), index: Some(0) });
        inv_rm.apply(&mut s).unwrap();
        assert_eq!(s, before);
        Cmd::SetClip { name: "b".into(), clip: None, index: None }.apply(&mut s).unwrap();
        inv_a.apply(&mut s).unwrap();
        assert_eq!(s, s0);
    }

    #[test]
    fn set_clip_validates_before_mutating() {
        let mut s = face_scene();
        Cmd::SetClip { name: "a".into(), clip: Some(clip("a", 1.0)), index: None }.apply(&mut s).unwrap();
        let before = s.clone();
        let code = |c: Cmd, s: &mut IrScene| c.apply(s).unwrap_err().code;
        assert_eq!(code(Cmd::SetClip { name: "x".into(), clip: Some(clip("y", 1.0)), index: None }, &mut s), "CLIP_NAME_MISMATCH");
        assert_eq!(code(Cmd::SetClip { name: " ".into(), clip: Some(clip(" ", 1.0)), index: None }, &mut s), "CLIP_NAME_INVALID");
        assert_eq!(code(Cmd::SetClip { name: "nope".into(), clip: None, index: None }, &mut s), "CLIP_MISSING");
        assert_eq!(s, before);
        let c = Cmd::SetClip { name: "a".into(), clip: Some(clip("a", 1.0)), index: None };
        let j = serde_json::to_string(&c).unwrap();
        assert!(j.contains(r#""op":"set_clip""#));
        assert_eq!(serde_json::from_str::<Cmd>(&j).unwrap(), c);
        let batch = Cmd::Batch { label: "clips".into(), cmds: vec![Cmd::SetClip { name: "b".into(), clip: Some(clip("b", 1.0)), index: None }, Cmd::SetClip { name: "zz".into(), clip: None, index: None }] };
        assert_eq!(batch.apply(&mut s).unwrap_err().code, "CLIP_MISSING");
        assert_eq!(s, before, "a failing batch rolls back");
    }

    #[test]
    fn set_image_and_material_give_a_texture_in_one_undoable_step() {
        let mut s = face_scene();
        s.materials = vec![IrMaterial { name: "skin".into(), ..Default::default() }];
        s.images = vec![IrImage { name: "old.png".into(), uri: Some("old.png".into()), ..Default::default() }];
        let s0 = s.clone();
        let png = IrImage { name: "skin.png".into(), mime_type: "image/png".into(), data: vec![1, 2, 3], uri: None };
        // Fill the missing image in place.
        let inv = Cmd::SetImage { index: 0, image: Some(png.clone()) }.apply(&mut s).unwrap();
        assert_eq!(s.images, std::slice::from_ref(&png));
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Add an image and point the material at it, as one batch.
        let textured = IrMaterial { base_color_texture: Some(IrTextureRef::new(1)), ..s.materials[0].clone() };
        let batch = Cmd::Batch {
            label: "texture".into(),
            cmds: vec![Cmd::SetImage { index: 1, image: Some(png.clone()) }, Cmd::SetMaterial { index: 0, material: textured.clone() }],
        };
        let inv = batch.apply(&mut s).unwrap();
        assert_eq!((s.images.len(), &s.materials[0]), (2, &textured));
        // The image in use cannot be removed; undo removes it after the material.
        assert_eq!(Cmd::SetImage { index: 1, image: None }.apply(&mut s.clone()).unwrap_err().code, "IMAGE_IN_USE");
        inv.apply(&mut s).unwrap();
        assert_eq!(s, s0);
        // Validation leaves the scene alone.
        let code = |c: Cmd, s: &mut IrScene| c.apply(s).unwrap_err().code;
        let mut two = s.clone();
        two.images.push(png.clone());
        assert_eq!(code(Cmd::SetImage { index: 0, image: None }, &mut two), "IMAGE_INDEX", "only the last image can be removed");
        assert_eq!(code(Cmd::SetImage { index: 5, image: Some(png) }, &mut s), "IMAGE_INDEX");
        assert_eq!(code(Cmd::SetMaterial { index: 3, material: textured.clone() }, &mut s), "MATERIAL_MISSING");
        assert_eq!(code(Cmd::SetMaterial { index: 0, material: textured.clone() }, &mut s), "MATERIAL_IMAGE_MISSING");
        assert_eq!(s, s0);
        let c = Cmd::SetMaterial { index: 0, material: textured };
        assert_eq!(serde_json::from_str::<Cmd>(&serde_json::to_string(&c).unwrap()).unwrap(), c);
    }

    #[test]
    fn set_node_mesh_roundtrips_and_validates() {
        let mut s = node_scene();
        s.nodes[0].mesh = Some(1);
        let before = s.clone();
        let inv = Cmd::SetNodeMesh { id: 1, mesh: None }.apply(&mut s).unwrap();
        assert_eq!(s.nodes[0].mesh, None);
        assert_eq!(inv, Cmd::SetNodeMesh { id: 1, mesh: Some(1) });
        let redo = inv.apply(&mut s).unwrap();
        assert_eq!(s, before);
        redo.apply(&mut s).unwrap();
        assert_eq!(s.nodes[0].mesh, None);

        let before = s.clone();
        assert_eq!(Cmd::SetNodeMesh { id: 99, mesh: Some(1) }.apply(&mut s).unwrap_err().code, "NODE_MISSING");
        assert_eq!(Cmd::SetNodeMesh { id: 99, mesh: None }.apply(&mut s).unwrap_err().code, "NODE_MISSING");
        assert_eq!(Cmd::SetNodeMesh { id: 2, mesh: Some(42) }.apply(&mut s).unwrap_err().code, "MESH_MISSING");
        assert_eq!(s, before);

        let c = Cmd::SetNodeMesh { id: 2, mesh: Some(1) };
        assert_eq!(c.label(), "set_node_mesh");
        let j = serde_json::to_string(&c).unwrap();
        assert!(j.contains(r#""op":"set_node_mesh""#));
        assert_eq!(serde_json::from_str::<Cmd>(&j).unwrap(), c);
    }
}
