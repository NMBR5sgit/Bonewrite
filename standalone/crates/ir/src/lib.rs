//! Canonical scene IR — the contract (spec §9.3, `docs/DATA_MODEL.md`).
//!
//! Canonical space UISG: right-handed, Y-up, 1 unit = 1 m, forward -Z.
//! Importers convert into it; exporters convert out of it.
//!
//! Rules (canonical-scene contract):
//! 1. Names are display-only; bones are referenced by `IrBone::id` / index.
//! 2. Multiple roots are allowed (`root_count` may exceed 1).
//! 3. No humanoid assumption; roles/tags are advisory.
//! 4. `IrExtensionBag` is preserved across import/export; drops are reported.
//! 5. Bind transforms are separate from rest transforms.

use std::collections::BTreeMap;

use bw_math::{Mat4, Trs, UpAxis};
use serde::{Deserialize, Serialize};

mod anim;
pub mod b64;
mod material;
mod rig;
mod validate;
pub use anim::*;
pub use material::*;
pub use rig::*;
pub use validate::{validate, Issue, IssueLevel};

/// 1.1 (M2): typed rig constraints, bone display/extensions, attributes,
/// selection sets, symmetry settings (ADR-0018).
///
/// 1.2: bone envelopes. 1.3 (M5): `rig.expressions` (facial expression sets,
/// additive: older files load unchanged).
///
/// 1.4: images, textured PBR materials and typed animation channels
/// (ADR-0049). Additive except clip channels, which were opaque and never
/// written by any 1.3 producer; the project loader migrates leftovers.
///
/// 1.5: secondary motion (ADR-0078): the `spring` constraint kind, then
/// pose drivers, soft bodies and vertex maps. Additive; 1.4 files load
/// unchanged (the migration only bumps the version).
pub const SCHEMA_VERSION: &str = "1.5";

pub type NodeId = u32;
pub type MeshId = u32;
pub type SkeletonId = u32;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrScene {
    pub schema_version: String,
    pub up_axis: UpAxis,
    pub unit_scale_meters: f64,
    pub source_right_handed: bool,
    #[serde(default)]
    pub source_metadata: SourceMetadata,
    #[serde(default)]
    pub nodes: Vec<IrNode>,
    #[serde(default)]
    pub meshes: Vec<IrMesh>,
    #[serde(default)]
    pub skeletons: Vec<IrSkeleton>,
    #[serde(default)]
    pub materials: Vec<IrMaterial>,
    /// Encoded texture images, referenced by `IrTextureRef::image` (1.4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<IrImage>,
    #[serde(default)]
    pub animations: Vec<IrAnimationClip>,
    #[serde(default)]
    pub rig: IrRig,
    #[serde(default)]
    pub extensions: IrExtensionBag,
    #[serde(default)]
    pub diagnostics: Vec<IrDiagnostic>,
}

impl Default for IrScene {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION.to_string(),
            up_axis: UpAxis::Y,
            unit_scale_meters: 1.0,
            source_right_handed: true,
            source_metadata: SourceMetadata::default(),
            nodes: Vec::new(),
            meshes: Vec::new(),
            skeletons: Vec::new(),
            materials: Vec::new(),
            images: Vec::new(),
            animations: Vec::new(),
            rig: IrRig::default(),
            extensions: IrExtensionBag::default(),
            diagnostics: Vec::new(),
        }
    }
}

impl IrScene {
    pub fn next_node_id(&self) -> NodeId {
        self.nodes.iter().map(|n| n.id + 1).max().unwrap_or(0)
    }
    pub fn next_mesh_id(&self) -> MeshId {
        self.meshes.iter().map(|m| m.id + 1).max().unwrap_or(0)
    }
    pub fn next_skeleton_id(&self) -> SkeletonId {
        self.skeletons.iter().map(|s| s.id + 1).max().unwrap_or(0)
    }
    pub fn skeleton(&self, id: SkeletonId) -> Option<&IrSkeleton> {
        self.skeletons.iter().find(|s| s.id == id)
    }
    pub fn skeleton_mut(&mut self, id: SkeletonId) -> Option<&mut IrSkeleton> {
        self.skeletons.iter_mut().find(|s| s.id == id)
    }
    pub fn mesh(&self, id: MeshId) -> Option<&IrMesh> {
        self.meshes.iter().find(|m| m.id == id)
    }
    pub fn mesh_mut(&mut self, id: MeshId) -> Option<&mut IrMesh> {
        self.meshes.iter_mut().find(|m| m.id == id)
    }
}

/// Where the data came from (spec §9.8 step 9, §10.1 provenance).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceMetadata {
    pub format: Option<String>,
    pub adapter_id: Option<String>,
    pub adapter_version: Option<String>,
    pub source_path: Option<String>,
    pub source_up_axis: Option<UpAxis>,
    pub source_unit_scale_meters: Option<f64>,
    #[serde(default)]
    pub import_options: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrNode {
    pub id: NodeId,
    pub name: String,
    pub parent: Option<NodeId>,
    pub local: Trs,
    pub mesh: Option<MeshId>,
    pub skeleton: Option<SkeletonId>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "yes")]
    pub visible: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submesh {
    pub start: u32,
    pub count: u32,
    pub material: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IrMesh {
    pub id: MeshId,
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    #[serde(default)]
    pub normals: Vec<[f32; 3]>,
    #[serde(default)]
    pub tangents: Vec<[f32; 4]>,
    /// Multiple UV sets (contract: up to 8).
    #[serde(default)]
    pub uvs: Vec<Vec<[f32; 2]>>,
    #[serde(default)]
    pub colors: Vec<Vec<[f32; 4]>>,
    /// Triangle list.
    pub indices: Vec<u32>,
    #[serde(default)]
    pub submeshes: Vec<Submesh>,
    #[serde(default)]
    pub blend_shapes: Vec<IrBlendShape>,
    #[serde(default)]
    pub skin: Option<IrSkinBinding>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IrBlendShape {
    pub name: String,
    pub position_deltas: Vec<[f32; 3]>,
    #[serde(default)]
    pub normal_deltas: Option<Vec<[f32; 3]>>,
    #[serde(default)]
    pub default_weight: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IrSkeleton {
    pub id: SkeletonId,
    pub name: String,
    /// Flat, topologically ordered (parents before children). A forest:
    /// multi-parent behaviour is a constraint (ISSUE-002).
    pub bones: Vec<IrBone>,
    pub root_count: u32,
}

impl IrSkeleton {
    pub fn recount_roots(&mut self) {
        self.root_count = self.bones.iter().filter(|b| b.parent_index < 0).count() as u32;
    }
    pub fn index_of(&self, bone_id: u32) -> Option<usize> {
        self.bones.iter().position(|b| b.id == bone_id)
    }
    pub fn next_bone_id(&self) -> u32 {
        self.bones.iter().map(|b| b.id + 1).max().unwrap_or(0)
    }
    /// World bind matrices (derived cache; not serialized).
    pub fn world_bind_matrices(&self) -> Vec<Mat4> {
        let mut out: Vec<Mat4> = Vec::with_capacity(self.bones.len());
        for b in &self.bones {
            let local = b.bind_local.to_mat4();
            let w = if b.parent_index >= 0 {
                bw_math::mat4_mul(&out[b.parent_index as usize], &local)
            } else {
                local
            };
            out.push(w);
        }
        out
    }
    /// World rest matrices (derived cache).
    pub fn world_rest_matrices(&self) -> Vec<Mat4> {
        let mut out: Vec<Mat4> = Vec::with_capacity(self.bones.len());
        for b in &self.bones {
            let local = b.rest_local.to_mat4();
            let w = if b.parent_index >= 0 {
                bw_math::mat4_mul(&out[b.parent_index as usize], &local)
            } else {
                local
            };
            out.push(w);
        }
        out
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoneRole {
    #[default]
    Free,
    Root,
    Spine,
    Limb,
    Digit,
    Tail,
    Wing,
    Jaw,
    Eye,
    Wheel,
    Piston,
    Hinge,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoneSide {
    #[default]
    None,
    Left,
    Right,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct JointLimits {
    pub lower: f64,
    pub upper: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrBone {
    pub id: u32,
    pub parent_index: i32,
    pub name: String,
    pub rest_local: Trs,
    pub bind_local: Trs,
    pub length: f64,
    #[serde(default)]
    pub roll: f64,
    #[serde(default)]
    pub role: BoneRole,
    #[serde(default)]
    pub side: BoneSide,
    #[serde(default = "yes")]
    pub deform: bool,
    #[serde(default)]
    pub semantic_tags: Vec<String>,
    #[serde(default)]
    pub limits: Option<JointLimits>,
    #[serde(default)]
    pub symmetry_partner: Option<u32>,
    /// External standard mapping: "humanoid" -> "leftHand", ...
    #[serde(default)]
    pub standard_map: BTreeMap<String, String>,
    #[serde(default)]
    pub display: BoneDisplay,
    /// Envelope capsule (schema 1.2); `None` = derived from the length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<Envelope>,
    /// Plugin-defined properties under namespaced `ns:key` keys.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

impl IrBone {
    pub fn new(id: u32, parent_index: i32, name: impl Into<String>, local: Trs, length: f64) -> Self {
        Self {
            id,
            parent_index,
            name: name.into(),
            rest_local: local,
            bind_local: local,
            length,
            roll: 0.0,
            role: BoneRole::Free,
            side: BoneSide::None,
            deform: true,
            semantic_tags: Vec::new(),
            limits: None,
            symmetry_partner: None,
            standard_map: BTreeMap::new(),
            display: BoneDisplay::default(),
            envelope: None,
            extensions: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Influence {
    pub bone_index: u32,
    pub weight: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrSkinBinding {
    pub skeleton: SkeletonId,
    /// Unbounded per vertex internally; clamped only at export (reported).
    pub influences_per_vertex: Vec<Vec<Influence>>,
    /// One per bone, in bone order.
    pub inverse_bind_matrices: Vec<Mat4>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrRigidAttachment {
    pub mesh: MeshId,
    /// `None` = whole mesh; `Some(i)` = connected island `i`.
    pub island: Option<u32>,
    pub skeleton: SkeletonId,
    pub bone_id: u32,
}

/// Namespaced `ns:key` → JSON (spec §9.3). BTreeMap for determinism.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IrExtensionBag {
    pub data: BTreeMap<String, serde_json::Value>,
}

impl IrExtensionBag {
    pub fn is_valid_key(key: &str) -> bool {
        match key.split_once(':') {
            Some((ns, rest)) => {
                !ns.is_empty()
                    && !rest.is_empty()
                    && ns.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_.-".contains(c))
                    && !rest.chars().any(char::is_whitespace)
            }
            None => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrDiagnostic {
    pub code: String,
    pub level: IssueLevel,
    pub message: String,
}
