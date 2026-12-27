//! Reusable skeleton files (`.bwskel`, spec §6.2.3 "save/load skeleton
//! separately from mesh", ADR-0018).
//!
//! One skeleton plus the rig data that belongs to it, as deterministic
//! pretty JSON:
//!
//! * constraints owned by its bones,
//! * attributes those constraints' drivers read,
//! * selection sets, filtered to its bones,
//! * (file version 1.1) expressions that move its bones: only their bone
//!   offsets on this skeleton are saved. Morph bindings refer to meshes,
//!   which are not in the file, so they stay in the project; the save
//!   report says so. Files without the field (1.0) load unchanged.
//! * (file version 1.2) the box of the meshes skinned to the skeleton, in
//!   skeleton space, so Fit to model (ADR-0073) can map the source mesh
//!   onto another one. Older files have none and fit by their bones.
//! * (file version 1.3) the direction the source faces, in skeleton space
//!   (`source_facing`, from its bones or its skinned mesh, ADR-0073
//!   amendment), so the fit can turn it to face the target. Older files
//!   have none; the fit reads the facing from the bones then.
//!
//! Loading gives one undoable command that adds the skeleton under a fresh
//! id. Every reference to the saved skeleton is renumbered to that id, and
//! constraints get fresh ids. Nothing is dropped silently: references to
//! other skeletons or nodes, and attribute or selection-set name clashes,
//! are reported.

use std::collections::BTreeSet;

use bw_core::naming::SKELETON_FORMAT_ID;
use bw_core::{Cmd, FidelityReport};
use bw_ir::{BoneKey, ConstraintKind, DriverSource, IrAttribute, IrConstraint, IrExpression, IrScene, IrSkeleton, SelectionSet, SkeletonId, Target};
use serde::{Deserialize, Serialize};

use crate::ProjectError;

/// Major version this build reads; minor bumps add optional fields only.
pub const SKELETON_FILE_VERSION: &str = "1.3";

/// Axis-aligned box `(min, max)` of the source mesh, skeleton space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SourceBounds {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// Which way the source faces (file version 1.3): a horizontal unit
/// forward in skeleton space, what it was read from (`bones` or `mesh`)
/// and how sure that reading was (0..=1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedFacing {
    pub forward: [f64; 3],
    pub from: String,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub evidence: String,
}

impl SavedFacing {
    /// A usable facing: finite, with a horizontal part.
    fn usable(&self) -> bool {
        self.forward.iter().all(|c| c.is_finite()) && self.forward[0].hypot(self.forward[2]) > 1e-9
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SkeletonFile {
    format: String,
    version: String,
    skeleton: IrSkeleton,
    #[serde(default)]
    constraints: Vec<IrConstraint>,
    #[serde(default)]
    attributes: Vec<IrAttribute>,
    #[serde(default)]
    selection_sets: Vec<SelectionSet>,
    /// Version 1.1: bone-pose parts of expressions (no morph bindings).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    expressions: Vec<IrExpression>,
    /// Version 1.2: the skinned meshes' box when saved (bind pose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_bounds: Option<SourceBounds>,
    /// Version 1.3: which way the source faces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_facing: Option<SavedFacing>,
    /// Top-level fields from newer minor versions: reported, not kept.
    #[serde(flatten, skip_serializing)]
    unknown: std::collections::BTreeMap<String, serde_json::Value>,
}

fn foreign_refs(c: &IrConstraint, own: SkeletonId) -> usize {
    c.kind.targets().iter().filter(|t| !matches!(t, Target::Bone { skeleton, .. } if *skeleton == own) && !matches!(t, Target::Point { .. })).count()
}

/// Serialize skeleton `id` and its rig data, without a facing (see
/// [`save_skeleton_with_facing`]). The report lists references that will
/// not resolve when the file is loaded elsewhere.
pub fn save_skeleton(scene: &IrScene, id: SkeletonId) -> Result<(Vec<u8>, FidelityReport), ProjectError> {
    save_skeleton_with_facing(scene, id, None)
}

/// [`save_skeleton`], also storing which way the source faces (measured by
/// the caller, e.g. `bw_autorig::fit_skeleton::source_facing`). An
/// unusable facing (not finite, or vertical) is not stored and reported.
pub fn save_skeleton_with_facing(scene: &IrScene, id: SkeletonId, facing: Option<SavedFacing>) -> Result<(Vec<u8>, FidelityReport), ProjectError> {
    let skeleton = scene.skeleton(id).ok_or_else(|| ProjectError::Format(format!("skeleton {id} does not exist")))?.clone();
    let mut report = FidelityReport::new("export", SKELETON_FORMAT_ID);
    let constraints: Vec<IrConstraint> = scene.rig.constraints.iter().filter(|c| c.owner.skeleton == id).cloned().collect();
    let foreign: usize = constraints.iter().map(|c| foreign_refs(c, id)).sum();
    if foreign > 0 {
        report.warning("SKELETON_EXTERNAL_TARGET", format!("{foreign} constraint target(s) refer to nodes or other skeletons and will not resolve in another scene"));
    }
    let wanted: BTreeSet<&str> = constraints
        .iter()
        .filter_map(|c| match &c.kind {
            ConstraintKind::Driver { source: DriverSource::Attribute { name }, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let attributes: Vec<IrAttribute> = scene.rig.attributes.iter().filter(|a| wanted.contains(a.name.as_str())).cloned().collect();
    let selection_sets: Vec<SelectionSet> = scene
        .rig
        .selection_sets
        .iter()
        .filter_map(|s| {
            let bones: Vec<BoneKey> = s.bones.iter().copied().filter(|k| k.skeleton == id).collect();
            (!bones.is_empty()).then(|| SelectionSet { name: s.name.clone(), bones })
        })
        .collect();
    if !scene.rig.opaque_constraints.is_empty() {
        report.warning("SKELETON_OPAQUE_NOT_SAVED", format!("{} uninterpreted constraint record(s) stay in the project only", scene.rig.opaque_constraints.len()));
    }
    // Expressions travel only through their bone offsets on this skeleton;
    // morph bindings refer to meshes, which are not part of the file.
    let mut expressions: Vec<IrExpression> = Vec::new();
    let (mut unsaved, mut partial) = (0usize, 0usize);
    for x in &scene.rig.expressions {
        let mut c = x.clone();
        c.bones.retain(|b| b.skeleton == id);
        if c.bones.is_empty() {
            unsaved += 1;
            continue;
        }
        if !c.morphs.is_empty() || c.bones.len() != x.bones.len() {
            partial += 1;
        }
        c.morphs.clear();
        expressions.push(c);
    }
    if unsaved > 0 {
        report.warning("SKELETON_EXPRESSIONS_NOT_SAVED", format!("{unsaved} expression(s) have no bone offsets on this skeleton and stay in the project only"));
    }
    if partial > 0 {
        report.warning("SKELETON_EXPRESSION_PARTIAL", format!("{partial} expression(s) saved with their bone offsets only (morph bindings and other skeletons' bones stay in the project)"));
    }
    let source_bounds = skinned_bounds(scene, id);
    if source_bounds.is_none() {
        report.read("SKELETON_NO_SOURCE_MESH", "no mesh is skinned to this skeleton: the file carries no source-mesh box, so Fit to model will scale by the bones");
    }
    let source_facing = match facing {
        Some(f) if f.usable() => {
            report.read("SKELETON_FACING_SAVED", format!("faces ({:.3}, {:.3}, {:.3}) in skeleton space, read from its {}", f.forward[0], f.forward[1], f.forward[2], f.from));
            Some(f)
        }
        Some(f) => {
            report.dropped("SKELETON_FACING_INVALID", format!("the facing ({:?}) is not a horizontal direction and was not saved", f.forward));
            None
        }
        None => {
            report.read("SKELETON_NO_FACING", "no facing is saved: Fit to model reads it from the bones (toes) when it can");
            None
        }
    };
    report.read(
        "SKELETON_SAVED",
        format!("{} bones, {} constraints, {} attributes, {} selection sets, {} expressions", skeleton.bones.len(), constraints.len(), attributes.len(), selection_sets.len(), expressions.len()),
    );
    let file = SkeletonFile {
        format: SKELETON_FORMAT_ID.into(),
        version: SKELETON_FILE_VERSION.into(),
        skeleton,
        constraints,
        attributes,
        selection_sets,
        expressions,
        source_bounds,
        source_facing,
        unknown: Default::default(),
    };
    let bytes = serde_json::to_vec_pretty(&file).map_err(|e| ProjectError::Json(e.to_string()))?;
    Ok((bytes, report))
}

/// Box of the bind-pose vertices of every mesh skinned to skeleton `id`
/// (skinned geometry lives in skeleton space, ADR-0012).
fn skinned_bounds(scene: &IrScene, id: SkeletonId) -> Option<SourceBounds> {
    let mut b: Option<SourceBounds> = None;
    for m in scene.meshes.iter().filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == id)) {
        for p in &m.positions {
            let p = [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])];
            if !p.iter().all(|c| c.is_finite()) {
                continue;
            }
            let x = b.get_or_insert(SourceBounds { min: p, max: p });
            for (k, c) in p.iter().enumerate() {
                x.min[k] = x.min[k].min(*c);
                x.max[k] = x.max[k].max(*c);
            }
        }
    }
    b
}

/// The source-mesh box a skeleton file carries (version 1.2+), if any.
pub fn skeleton_source_bounds(bytes: &[u8]) -> Result<Option<SourceBounds>, ProjectError> {
    let file: SkeletonFile = serde_json::from_slice(bytes).map_err(|e| ProjectError::Json(e.to_string()))?;
    if file.format != SKELETON_FORMAT_ID {
        return Err(ProjectError::Format(format!("not a skeleton file (format '{}')", file.format)));
    }
    Ok(file.source_bounds)
}

/// The source facing a skeleton file carries (version 1.3+), if any and
/// usable.
pub fn skeleton_source_facing(bytes: &[u8]) -> Result<Option<SavedFacing>, ProjectError> {
    let file: SkeletonFile = serde_json::from_slice(bytes).map_err(|e| ProjectError::Json(e.to_string()))?;
    if file.format != SKELETON_FORMAT_ID {
        return Err(ProjectError::Format(format!("not a skeleton file (format '{}')", file.format)));
    }
    Ok(file.source_facing.filter(SavedFacing::usable))
}

fn remap_target(t: &mut Target, from: SkeletonId, to: SkeletonId) {
    if let Target::Bone { skeleton, .. } = t
        && *skeleton == from
    {
        *skeleton = to;
    }
}

fn remap_constraint(c: &mut IrConstraint, from: SkeletonId, to: SkeletonId) {
    c.owner.skeleton = to;
    match &mut c.kind {
        ConstraintKind::TwoBoneIk { target, pole } => {
            remap_target(target, from, to);
            if let Some(p) = pole {
                remap_target(p, from, to);
            }
        }
        ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => remap_target(target, from, to),
        ConstraintKind::Aim { target, up_target, .. } => {
            remap_target(target, from, to);
            if let Some(u) = up_target {
                remap_target(u, from, to);
            }
        }
        ConstraintKind::CopyTransform { source, .. } => remap_target(source, from, to),
        ConstraintKind::ChildOf { spaces, .. } => spaces.iter_mut().for_each(|s| remap_target(s, from, to)),
        ConstraintKind::Driver { source: DriverSource::Bone { skeleton, .. }, .. } if *skeleton == from => *skeleton = to,
        _ => {}
    }
}

/// Parse a skeleton file into one undoable command that adds it to
/// `scene` (new skeleton id, fresh constraint ids). The skeleton is not
/// placed under any node and not bound to any mesh.
pub fn load_skeleton(scene: &IrScene, bytes: &[u8]) -> Result<(Cmd, FidelityReport), ProjectError> {
    let file: SkeletonFile = serde_json::from_slice(bytes).map_err(|e| ProjectError::Json(e.to_string()))?;
    if file.format != SKELETON_FORMAT_ID {
        return Err(ProjectError::Format(format!("not a skeleton file (format '{}')", file.format)));
    }
    let major = |v: &str| v.split('.').next().map(str::to_owned);
    if major(&file.version) != major(SKELETON_FILE_VERSION) {
        return Err(ProjectError::UnsupportedVersion(file.version));
    }
    let mut report = FidelityReport::new("import", SKELETON_FORMAT_ID);
    for k in file.unknown.keys() {
        report.dropped("SKELETON_UNKNOWN_FIELD", format!("field '{k}' is not understood by this build"));
    }
    let from = file.skeleton.id;
    let to = scene
        .skeletons
        .iter()
        .try_fold(0u32, |acc, s| s.id.checked_add(1).map(|n| acc.max(n)))
        .ok_or_else(|| ProjectError::Format("scene skeleton ids are exhausted; cannot assign a new id".into()))?;
    let mut skeleton = file.skeleton;
    skeleton.id = to;
    let name = skeleton.name.clone();
    let bones: BTreeSet<u32> = skeleton.bones.iter().map(|b| b.id).collect();
    let mut cmds = vec![Cmd::AddSkeleton { skeleton }];

    let mut next_id = scene.rig.next_constraint_id();
    for mut c in file.constraints {
        if c.owner.skeleton != from || !bones.contains(&c.owner.bone) {
            report.dropped("SKELETON_CONSTRAINT_ORPHAN", format!("constraint '{}' is owned by a bone not in the file", c.name));
            continue;
        }
        remap_constraint(&mut c, from, to);
        c.id = next_id;
        next_id = next_id.checked_add(1).ok_or_else(|| ProjectError::Format("constraint ids are exhausted".into()))?;
        if foreign_refs(&c, to) > 0 {
            report.warning("SKELETON_EXTERNAL_TARGET", format!("constraint '{}' refers to a node or another skeleton; check its targets", c.name));
        }
        cmds.push(Cmd::AddConstraint { constraint: c, index: None });
    }
    for a in file.attributes {
        if scene.rig.attribute(&a.name).is_some() {
            report.converted("SKELETON_ATTRIBUTE_SHARED", format!("attribute '{}' already exists; the scene's value is used", a.name));
        } else {
            cmds.push(Cmd::SetAttribute { name: a.name.clone(), attribute: Some(a), index: None });
        }
    }
    for mut s in file.selection_sets {
        s.bones.retain(|k| k.skeleton == from && bones.contains(&k.bone));
        s.bones.iter_mut().for_each(|k| k.skeleton = to);
        if scene.rig.selection_sets.iter().any(|x| x.name == s.name) {
            let renamed = (2..).map(|n| format!("{} ({n})", s.name)).find(|n| !scene.rig.selection_sets.iter().any(|x| &x.name == n)).expect("unbounded");
            report.converted("SKELETON_SET_RENAMED", format!("selection set '{}' renamed to '{renamed}'", s.name));
            s.name = renamed;
        }
        cmds.push(Cmd::SetSelectionSet { name: s.name.clone(), set: Some(s), index: None });
    }
    let mut next_expr = scene.rig.next_expression_id();
    let mut taken: BTreeSet<String> = scene.rig.expressions.iter().map(|x| x.name.clone()).collect();
    for mut x in file.expressions {
        if !x.morphs.is_empty() {
            report.dropped("SKELETON_EXPRESSION_MORPHS", format!("expression '{}': {} morph binding(s) refer to meshes outside the file and were not loaded", x.name, x.morphs.len()));
            x.morphs.clear();
        }
        let before = x.bones.len();
        x.bones.retain(|b| b.skeleton == from && bones.contains(&b.bone));
        if x.bones.len() != before {
            report.dropped("SKELETON_EXPRESSION_ORPHAN", format!("expression '{}': {} bone offset(s) refer to bones not in the file", x.name, before - x.bones.len()));
        }
        if x.bones.is_empty() {
            report.dropped("SKELETON_EXPRESSION_EMPTY", format!("expression '{}' has no bone offsets left and was not loaded", x.name));
            continue;
        }
        x.bones.iter_mut().for_each(|b| b.skeleton = to);
        if x.name.is_empty() || taken.contains(&x.name) {
            let base = if x.name.is_empty() { "expression".to_string() } else { x.name.clone() };
            let renamed = (2..).map(|n| format!("{base} ({n})")).find(|n| !taken.contains(n)).expect("unbounded");
            report.converted("SKELETON_EXPRESSION_RENAMED", format!("expression '{}' renamed to '{renamed}'", x.name));
            x.name = renamed;
        }
        taken.insert(x.name.clone());
        x.id = next_expr;
        next_expr = next_expr.checked_add(1).ok_or_else(|| ProjectError::Format("expression ids are exhausted".into()))?;
        cmds.push(Cmd::SetExpression { id: x.id, expression: Some(x), index: None });
    }
    report.read("SKELETON_LOADED", format!("skeleton '{name}' added as id {to}"));
    Ok((Cmd::Batch { label: "load_skeleton".into(), cmds }, report))
}
