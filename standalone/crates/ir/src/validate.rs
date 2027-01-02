//! IR invariants (DATA_MODEL.md "Invariants"). Every issue has a stable code.

use serde::{Deserialize, Serialize};

use crate::{BoneKey, ConstraintKind, DriverSource, IrExtensionBag, IrScene, Range, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub code: &'static str,
    pub level: IssueLevel,
    pub message: String,
}

fn err(out: &mut Vec<Issue>, code: &'static str, message: String) {
    out.push(Issue { code, level: IssueLevel::Error, message });
}
fn warn(out: &mut Vec<Issue>, code: &'static str, message: String) {
    out.push(Issue { code, level: IssueLevel::Warning, message });
}

pub const WEIGHT_SUM_TOL: f32 = 1e-4;

/// Validate the scene. Deterministic order: skeletons, meshes, nodes, bag.
pub fn validate(scene: &IrScene) -> Vec<Issue> {
    let mut out = Vec::new();

    for sk in &scene.skeletons {
        let mut ids = std::collections::BTreeSet::new();
        let mut roots = 0u32;
        for (i, b) in sk.bones.iter().enumerate() {
            if !ids.insert(b.id) {
                err(&mut out, "BONE_ID_DUPLICATE", format!("skeleton {} bone id {} duplicated", sk.id, b.id));
            }
            if b.parent_index < 0 {
                roots += 1;
            } else if b.parent_index as usize >= i {
                err(&mut out, "BONE_PARENT_ORDER",
                    format!("skeleton {} bone {} parent_index {} not before itself (topological order / cycle)", sk.id, b.id, b.parent_index));
            }
            for trs in [&b.rest_local, &b.bind_local] {
                let ql = trs.r.iter().map(|v| v * v).sum::<f64>().sqrt();
                if (ql - 1.0).abs() > 1e-6 {
                    err(&mut out, "BONE_QUAT_NOT_UNIT", format!("skeleton {} bone {} quaternion length {ql}", sk.id, b.id));
                }
                if trs.s.iter().any(|s| s.abs() < 1e-12) {
                    warn(&mut out, "BONE_ZERO_SCALE", format!("skeleton {} bone {} has zero scale", sk.id, b.id));
                }
                if trs.t.iter().chain(trs.r.iter()).chain(trs.s.iter()).any(|v| !v.is_finite()) {
                    err(&mut out, "BONE_NON_FINITE", format!("skeleton {} bone {} has non-finite transform", sk.id, b.id));
                }
            }
            if b.length <= 0.0 {
                warn(&mut out, "BONE_ZERO_LENGTH", format!("skeleton {} bone {} '{}' has length {}", sk.id, b.id, b.name, b.length));
            }
        }
        if roots != sk.root_count {
            err(&mut out, "ROOT_COUNT_MISMATCH", format!("skeleton {} root_count {} but {} roots", sk.id, sk.root_count, roots));
        }
        if !sk.bones.is_empty() && roots == 0 {
            err(&mut out, "NO_ROOT", format!("skeleton {} has no root", sk.id));
        }
    }

    for m in &scene.meshes {
        let n = m.positions.len();
        if m.indices.len() % 3 != 0 {
            err(&mut out, "MESH_INDICES_NOT_TRIANGLES", format!("mesh {} index count {}", m.id, m.indices.len()));
        }
        if let Some(bad) = m.indices.iter().find(|&&i| i as usize >= n) {
            err(&mut out, "MESH_INDEX_OOB", format!("mesh {} index {} >= vertex count {}", m.id, bad, n));
        }
        if !m.normals.is_empty() && m.normals.len() != n {
            err(&mut out, "MESH_NORMAL_COUNT", format!("mesh {} normals {} != positions {}", m.id, m.normals.len(), n));
        }
        for (k, uv) in m.uvs.iter().enumerate() {
            if uv.len() != n {
                err(&mut out, "MESH_UV_COUNT", format!("mesh {} uv set {} has {} != {}", m.id, k, uv.len(), n));
            }
        }
        if m.positions.iter().flatten().any(|v| !v.is_finite()) {
            err(&mut out, "MESH_NON_FINITE", format!("mesh {} has non-finite positions", m.id));
        }
        for bs in &m.blend_shapes {
            if bs.position_deltas.len() != n {
                err(&mut out, "MORPH_COUNT", format!("mesh {} morph '{}' deltas {} != {}", m.id, bs.name, bs.position_deltas.len(), n));
            }
        }
        if let Some(skin) = &m.skin {
            match scene.skeleton(skin.skeleton) {
                None => err(&mut out, "SKIN_SKELETON_MISSING", format!("mesh {} skin references skeleton {}", m.id, skin.skeleton)),
                Some(sk) => {
                    if skin.inverse_bind_matrices.len() != sk.bones.len() {
                        err(&mut out, "SKIN_IBM_COUNT",
                            format!("mesh {} has {} inverse bind matrices for {} bones", m.id, skin.inverse_bind_matrices.len(), sk.bones.len()));
                    }
                    if skin.influences_per_vertex.len() != n {
                        err(&mut out, "SKIN_VERTEX_COUNT",
                            format!("mesh {} influences for {} vertices, mesh has {}", m.id, skin.influences_per_vertex.len(), n));
                    }
                    let mut unweighted = 0usize;
                    let mut bad_sum = 0usize;
                    for infl in &skin.influences_per_vertex {
                        if infl.is_empty() {
                            unweighted += 1;
                            continue;
                        }
                        let mut sum = 0.0f32;
                        for i in infl {
                            if i.bone_index as usize >= sk.bones.len() {
                                err(&mut out, "SKIN_BONE_OOB", format!("mesh {} influence bone {} out of range", m.id, i.bone_index));
                            }
                            if !i.weight.is_finite() || i.weight < 0.0 {
                                err(&mut out, "SKIN_WEIGHT_INVALID", format!("mesh {} weight {}", m.id, i.weight));
                            }
                            sum += i.weight;
                        }
                        if (sum - 1.0).abs() > WEIGHT_SUM_TOL {
                            bad_sum += 1;
                        }
                    }
                    if unweighted > 0 {
                        err(&mut out, "SKIN_UNWEIGHTED_VERTICES", format!("mesh {} has {} unweighted vertices", m.id, unweighted));
                    }
                    if bad_sum > 0 {
                        warn(&mut out, "SKIN_WEIGHTS_NOT_NORMALIZED", format!("mesh {} has {} vertices whose weights do not sum to 1", m.id, bad_sum));
                    }
                }
            }
        }
    }

    let node_ids: std::collections::BTreeSet<_> = scene.nodes.iter().map(|n| n.id).collect();
    if node_ids.len() != scene.nodes.len() {
        err(&mut out, "NODE_ID_DUPLICATE", "duplicate node ids".into());
    }
    for n in &scene.nodes {
        if let Some(p) = n.parent
            && !node_ids.contains(&p)
        {
            err(&mut out, "NODE_PARENT_MISSING", format!("node {} parent {} missing", n.id, p));
        }
        if let Some(mid) = n.mesh
            && scene.mesh(mid).is_none()
        {
            err(&mut out, "NODE_MESH_MISSING", format!("node {} references mesh {}", n.id, mid));
        }
    }
    // node cycles
    for n in &scene.nodes {
        let mut cur = n.parent;
        let mut steps = 0usize;
        while let Some(p) = cur {
            steps += 1;
            if p == n.id || steps > scene.nodes.len() {
                err(&mut out, "NODE_CYCLE", format!("node {} is in a parent cycle", n.id));
                break;
            }
            cur = scene.nodes.iter().find(|x| x.id == p).and_then(|x| x.parent);
        }
    }

    for k in scene.extensions.data.keys() {
        if !IrExtensionBag::is_valid_key(k) {
            err(&mut out, "EXT_KEY_INVALID", format!("extension key '{k}' is not 'namespace:key'"));
        }
    }
    validate_materials(scene, &mut out);
    validate_animations(scene, &mut out);
    validate_rig(scene, &mut out);
    out
}

/// Materials and images (schema 1.4).
fn validate_materials(scene: &IrScene, out: &mut Vec<Issue>) {
    for (i, img) in scene.images.iter().enumerate() {
        if img.data.is_empty() {
            warn(out, "IMAGE_DATA_MISSING", format!("image {i} '{}' has no data (source {:?})", img.name, img.uri));
        }
    }
    for (mi, m) in scene.materials.iter().enumerate() {
        let factors = m.base_color.iter().chain(&m.emissive_factor).chain([&m.metallic, &m.roughness, &m.normal_scale, &m.occlusion_strength, &m.alpha_cutoff]);
        if factors.copied().any(|v| !v.is_finite()) {
            err(out, "MATERIAL_NON_FINITE", format!("material {mi} '{}' has a non-finite factor", m.name));
        }
        for (slot, t) in m.textures() {
            if t.image as usize >= scene.images.len() {
                err(out, "MATERIAL_IMAGE_MISSING", format!("material {mi} '{}' {} texture references image {} (scene has {})", m.name, slot.name(), t.image, scene.images.len()));
            }
            if let Some(tr) = &t.transform
                && tr.offset.iter().chain(&tr.scale).chain([&tr.rotation]).any(|v| !v.is_finite())
            {
                err(out, "MATERIAL_NON_FINITE", format!("material {mi} '{}' {} texture transform is non-finite", m.name, slot.name()));
            }
            for mesh in &scene.meshes {
                let uses = mesh.submeshes.iter().any(|s| s.material == Some(mi as u32));
                if uses && t.uv_set as usize >= mesh.uvs.len() {
                    warn(out, "MATERIAL_UV_SET_MISSING",
                        format!("mesh {} uses material {mi} whose {} texture reads UV set {}, but the mesh has {}", mesh.id, slot.name(), t.uv_set, mesh.uvs.len()));
                }
            }
        }
    }
}

/// Animation clips (schema 1.4).
fn validate_animations(scene: &IrScene, out: &mut Vec<Issue>) {
    for clip in &scene.animations {
        for (ci, c) in clip.channels.iter().enumerate() {
            if let Some(p) = c.problem() {
                err(out, "ANIM_CHANNEL_INVALID", format!("clip '{}' channel {ci} {p}", clip.name));
            }
            match c.target {
                crate::AnimTarget::Bone { skeleton, bone_id } => {
                    if scene.skeleton(skeleton).and_then(|s| s.index_of(bone_id)).is_none() {
                        err(out, "ANIM_TARGET_MISSING", format!("clip '{}' channel {ci} targets missing bone {bone_id} of skeleton {skeleton}", clip.name));
                    }
                }
                crate::AnimTarget::Node { node } => {
                    if !scene.nodes.iter().any(|n| n.id == node) {
                        err(out, "ANIM_TARGET_MISSING", format!("clip '{}' channel {ci} targets missing node {node}", clip.name));
                    }
                }
                crate::AnimTarget::Morph { mesh } => match scene.mesh(mesh) {
                    None => err(out, "ANIM_TARGET_MISSING", format!("clip '{}' channel {ci} targets missing mesh {mesh}", clip.name)),
                    Some(m) => {
                        if let Some(w) = c.width()
                            && c.path == crate::AnimPath::Weights
                            && w != m.blend_shapes.len()
                        {
                            err(out, "ANIM_MORPH_WIDTH", format!("clip '{}' channel {ci} keys {w} weights, mesh {mesh} has {} morphs", clip.name, m.blend_shapes.len()));
                        }
                    }
                },
            }
        }
    }
}

fn bone_index(scene: &IrScene, k: BoneKey) -> Option<(&crate::IrSkeleton, usize)> {
    let sk = scene.skeleton(k.skeleton)?;
    Some((sk, sk.index_of(k.bone)?))
}

/// Bones, constraints, attributes, selection sets (ADR-0018).
fn validate_rig(scene: &IrScene, out: &mut Vec<Issue>) {
    for sk in &scene.skeletons {
        for b in &sk.bones {
            if let Some(p) = b.symmetry_partner
                && (p == b.id || sk.index_of(p).is_none())
            {
                warn(out, "BONE_PARTNER_INVALID", format!("skeleton {} bone {} symmetry partner {p} is itself or missing", sk.id, b.id));
            }
            for k in b.extensions.keys() {
                if !IrExtensionBag::is_valid_key(k) {
                    err(out, "EXT_KEY_INVALID", format!("skeleton {} bone {} property '{k}' is not 'namespace:key'", sk.id, b.id));
                }
            }
            if b.display.shape == crate::BoneShape::Custom && (b.display.custom.len() < 2 || b.display.custom.iter().flatten().any(|v| !v.is_finite())) {
                warn(out, "BONE_SHAPE_INVALID", format!("skeleton {} bone {} custom shape needs at least 2 finite points", sk.id, b.id));
            }
        }
    }

    let rig = &scene.rig;
    let mut ids = std::collections::BTreeSet::new();
    for c in &rig.constraints {
        let at = format!("constraint {} '{}'", c.id, c.name);
        if !ids.insert(c.id) {
            err(out, "CONSTRAINT_ID_DUPLICATE", format!("{at}: id duplicated"));
        }
        let Some((sk, idx)) = bone_index(scene, c.owner) else {
            err(out, "CONSTRAINT_OWNER_MISSING", format!("{at}: owner bone {}/{} missing", c.owner.skeleton, c.owner.bone));
            continue;
        };
        if !(0.0..=1.0).contains(&c.influence) {
            err(out, "CONSTRAINT_INFLUENCE", format!("{at}: influence {} outside 0..1", c.influence));
        }
        // Chain must fit above the owner.
        let need = c.kind.chain_len();
        let mut depth = 1u32;
        let mut i = idx;
        while sk.bones[i].parent_index >= 0 && depth < need {
            i = sk.bones[i].parent_index as usize;
            depth += 1;
        }
        if need == 0 || depth < need {
            err(out, "CONSTRAINT_CHAIN_TOO_LONG", format!("{at}: needs a chain of {need} bones, owner has {depth}"));
        }
        for t in c.kind.targets() {
            match t {
                Target::Bone { skeleton, bone } => {
                    if bone_index(scene, BoneKey { skeleton, bone }).is_none() {
                        err(out, "CONSTRAINT_TARGET_MISSING", format!("{at}: target bone {skeleton}/{bone} missing"));
                    } else if skeleton == c.owner.skeleton && bone == c.owner.bone {
                        err(out, "CONSTRAINT_TARGET_SELF", format!("{at}: targets its own owner"));
                    }
                }
                Target::Node { node } => {
                    if !scene.nodes.iter().any(|n| n.id == node) {
                        err(out, "CONSTRAINT_TARGET_MISSING", format!("{at}: target node {node} missing"));
                    }
                }
                Target::Point { position } => {
                    if position.iter().any(|v| !v.is_finite()) {
                        err(out, "CONSTRAINT_NON_FINITE", format!("{at}: non-finite target point"));
                    }
                }
            }
        }
        match &c.kind {
            ConstraintKind::Hinge { axis, .. } | ConstraintKind::Slider { axis, .. } | ConstraintKind::Aim { aim_axis: axis, .. } => {
                let l = axis.iter().map(|v| v * v).sum::<f64>().sqrt();
                if !l.is_finite() || l < 1e-9 {
                    err(out, "CONSTRAINT_AXIS_INVALID", format!("{at}: axis {axis:?} is zero or non-finite"));
                }
            }
            ConstraintKind::Path { points, .. } => {
                if points.len() < 2 || points.iter().flatten().any(|v| !v.is_finite()) {
                    err(out, "CONSTRAINT_PATH_INVALID", format!("{at}: path needs at least 2 finite points"));
                }
            }
            ConstraintKind::ChildOf { spaces, offsets, active } => {
                if spaces.is_empty() || spaces.len() != offsets.len() || *active as usize >= spaces.len() {
                    err(out, "CONSTRAINT_SPACES_INVALID", format!("{at}: {} spaces, {} offsets, active {active}", spaces.len(), offsets.len()));
                }
            }
            ConstraintKind::Driver { source: DriverSource::Attribute { name }, .. } if rig.attribute(name).is_none() => {
                err(out, "CONSTRAINT_ATTRIBUTE_MISSING", format!("{at}: attribute '{name}' missing"));
            }
            ConstraintKind::Spring { stiffness, damping, mass, gravity, rotation_limit, translation_limit } => {
                let positive = |v: f64| v.is_finite() && v > 0.0;
                let non_negative = |v: f64| v.is_finite() && v >= 0.0;
                let bad = [
                    (!positive(*stiffness)).then(|| format!("stiffness {stiffness} must be > 0")),
                    (!non_negative(*damping)).then(|| format!("damping {damping} must be >= 0")),
                    (!positive(*mass)).then(|| format!("mass {mass} must be > 0")),
                    gravity.iter().any(|g| !g.is_finite()).then(|| format!("gravity {gravity:?} is non-finite")),
                    rotation_limit.filter(|l| !non_negative(*l)).map(|l| format!("rotation_limit {l} must be >= 0")),
                    translation_limit.filter(|l| !non_negative(*l)).map(|l| format!("translation_limit {l} must be >= 0")),
                ];
                for m in bad.into_iter().flatten() {
                    err(out, "CONSTRAINT_SPRING_INVALID", format!("{at}: {m}"));
                }
                if rig.constraints.iter().take_while(|o| !std::ptr::eq(*o, c)).any(|o| o.enabled && o.owner == c.owner && o.kind.is_dynamic()) {
                    warn(out, "CONSTRAINT_SPRING_DUPLICATE", format!("{at}: the bone already has a spring; only the first is simulated"));
                }
            }
            _ => {}
        }
        for (lo_hi, what) in range_fields(&c.kind) {
            // NaN bounds are invalid too.
            if lo_hi.min.partial_cmp(&lo_hi.max).is_none_or(|o| o == std::cmp::Ordering::Greater) {
                err(out, "CONSTRAINT_RANGE_INVALID", format!("{at}: {what} min {} > max {}", lo_hi.min, lo_hi.max));
            }
        }
        for k in c.properties.keys() {
            if !IrExtensionBag::is_valid_key(k) {
                err(out, "EXT_KEY_INVALID", format!("{at}: property '{k}' is not 'namespace:key'"));
            }
        }
    }
    if !rig.opaque_constraints.is_empty() {
        warn(out, "CONSTRAINT_OPAQUE", format!("{} constraint record(s) are kept but not evaluated by this build", rig.opaque_constraints.len()));
    }
    let mut names = std::collections::BTreeSet::new();
    for a in &rig.attributes {
        if !names.insert(a.name.as_str()) {
            err(out, "ATTRIBUTE_DUPLICATE", format!("attribute '{}' duplicated", a.name));
        }
        if !a.value.is_finite() {
            err(out, "ATTRIBUTE_NON_FINITE", format!("attribute '{}' value {}", a.name, a.value));
        }
    }
    for s in &rig.selection_sets {
        let missing = s.bones.iter().filter(|k| bone_index(scene, **k).is_none()).count();
        if missing > 0 {
            warn(out, "SELECTION_SET_STALE", format!("selection set '{}' has {missing} missing bone(s)", s.name));
        }
    }
    validate_expressions(scene, out);
    validate_pose_drivers(scene, out);
}

/// Pose drivers (schema 1.5, ADR-0078). Bad numbers are errors; references
/// to missing bones, meshes or shapes, and poses too close to tell apart,
/// are warnings (evaluation skips the driver or the binding).
fn validate_pose_drivers(scene: &IrScene, out: &mut Vec<Issue>) {
    let mut ids = std::collections::BTreeSet::new();
    for d in &scene.rig.pose_drivers {
        let at = format!("pose driver {} '{}'", d.id, d.name);
        if !ids.insert(d.id) {
            err(out, "POSE_DRIVER_ID_DUPLICATE", format!("{at}: id duplicated"));
        }
        if let Some(r) = d.radius
            && !(r.is_finite() && r > 0.0)
        {
            err(out, "POSE_DRIVER_INVALID", format!("{at}: radius {r} must be a positive number of radians"));
        }
        if d.poses.len() > crate::MAX_DRIVER_POSES {
            err(out, "POSE_DRIVER_INVALID", format!("{at}: {} poses, at most {} are allowed", d.poses.len(), crate::MAX_DRIVER_POSES));
        }
        if bone_index(scene, d.bone).is_none() {
            warn(out, "POSE_DRIVER_STALE", format!("{at}: bone {}/{} does not exist; the driver does nothing", d.bone.skeleton, d.bone.bone));
        }
        let mut stale = 0usize;
        let mut stale_bones = 0usize;
        let mut scales: Vec<(crate::BoneKey, [f64; 3])> = Vec::new();
        let mut seen: Vec<[f64; 4]> = vec![[0.0, 0.0, 0.0, 1.0]];
        for (i, p) in d.poses.iter().enumerate() {
            let q = p.rotation;
            let len = q.iter().map(|v| v * v).sum::<f64>().sqrt();
            if q.iter().any(|v| !v.is_finite()) || (len - 1.0).abs() > 1e-6 {
                err(out, "POSE_DRIVER_INVALID", format!("{at}: pose {i} rotation is not a unit quaternion (length {len})"));
                continue;
            }
            let near = seen.iter().any(|s| 2.0 * s.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>().abs().min(1.0).acos() < 1e-3);
            if near {
                warn(out, "POSE_DRIVER_POSE_DUPLICATE", format!("{at}: pose {i} is within 0.001 rad of the rest pose or an earlier pose; the two cannot be told apart"));
            }
            seen.push(q);
            for m in &p.morphs {
                if !m.weight.is_finite() {
                    err(out, "POSE_DRIVER_INVALID", format!("{at}: pose {i} shape '{}' has a non-finite weight", m.shape));
                }
                if !scene.mesh(m.mesh).is_some_and(|mesh| mesh.blend_shapes.iter().any(|b| b.name == m.shape)) {
                    stale += 1;
                }
            }
            for b in &p.bones {
                if !b.weight.is_finite() || !b.scale.iter().all(|s| s.is_finite() && *s > 0.0) {
                    err(out, "POSE_DRIVER_INVALID", format!("{at}: pose {i} bone {}/{} needs a finite weight and positive scales", b.bone.skeleton, b.bone.bone));
                }
                if bone_index(scene, b.bone).is_none() {
                    stale_bones += 1;
                }
                match scales.iter().find(|(k, _)| *k == b.bone) {
                    Some((_, s)) if *s != b.scale => err(out, "POSE_DRIVER_INVALID", format!("{at}: bone {}/{} is given two different scales", b.bone.skeleton, b.bone.bone)),
                    Some(_) => {}
                    None => scales.push((b.bone, b.scale)),
                }
            }
        }
        if stale > 0 {
            warn(out, "POSE_DRIVER_STALE", format!("{at}: {stale} shape binding(s) refer to a mesh or blend shape that does not exist"));
        }
        if stale_bones > 0 {
            warn(out, "POSE_DRIVER_STALE", format!("{at}: {stale_bones} bone scale binding(s) refer to a bone that does not exist"));
        }
    }
}

/// Expressions (schema 1.3, spec §6.4.3). Duplicates and non-finite data
/// are errors; references to meshes, shapes or bones that no longer exist
/// are warnings (evaluation skips them, like stale selection sets).
fn validate_expressions(scene: &IrScene, out: &mut Vec<Issue>) {
    let mut ids = std::collections::BTreeSet::new();
    let mut names = std::collections::BTreeSet::new();
    for x in &scene.rig.expressions {
        let at = format!("expression {} '{}'", x.id, x.name);
        if !ids.insert(x.id) {
            err(out, "EXPRESSION_ID_DUPLICATE", format!("{at}: id duplicated"));
        }
        if x.name.is_empty() {
            err(out, "EXPRESSION_NAME_EMPTY", format!("{at}: name is empty"));
        } else if !names.insert(x.name.as_str()) {
            err(out, "EXPRESSION_NAME_DUPLICATE", format!("{at}: name duplicated"));
        }
        if let Some(p) = &x.preset
            && !p.split_once(':').is_some_and(|(ns, key)| !ns.is_empty() && !key.is_empty())
        {
            warn(out, "EXPRESSION_PRESET_INVALID", format!("{at}: preset '{p}' is not 'namespace:name'"));
        }
        let (mut stale_meshes, mut stale_shapes, mut stale_bones) = (0usize, 0usize, 0usize);
        for m in &x.morphs {
            if !m.weight.is_finite() {
                err(out, "EXPRESSION_NON_FINITE", format!("{at}: morph '{}' has a non-finite weight", m.shape));
            }
            match scene.mesh(m.mesh) {
                None => stale_meshes += 1,
                Some(mesh) if !mesh.blend_shapes.iter().any(|b| b.name == m.shape) => stale_shapes += 1,
                Some(_) => {}
            }
        }
        for b in &x.bones {
            let t = &b.offset;
            if t.t.iter().chain(t.r.iter()).chain(t.s.iter()).any(|v| !v.is_finite()) {
                err(out, "EXPRESSION_NON_FINITE", format!("{at}: bone {}/{} offset is non-finite", b.skeleton, b.bone));
            } else {
                let ql = t.r.iter().map(|v| v * v).sum::<f64>().sqrt();
                if (ql - 1.0).abs() > 1e-6 {
                    err(out, "EXPRESSION_QUAT_NOT_UNIT", format!("{at}: bone {}/{} offset quaternion length {ql}", b.skeleton, b.bone));
                }
            }
            if bone_index(scene, b.key()).is_none() {
                stale_bones += 1;
            }
        }
        if stale_meshes > 0 {
            warn(out, "EXPRESSION_MESH_MISSING", format!("{at}: {stale_meshes} morph binding(s) refer to a missing mesh"));
        }
        if stale_shapes > 0 {
            warn(out, "EXPRESSION_SHAPE_MISSING", format!("{at}: {stale_shapes} morph binding(s) refer to a blend shape the mesh does not have"));
        }
        if stale_bones > 0 {
            warn(out, "EXPRESSION_BONE_MISSING", format!("{at}: {stale_bones} bone offset(s) refer to a missing bone"));
        }
    }
}

fn range_fields(k: &ConstraintKind) -> Vec<(Range, &'static str)> {
    match k {
        ConstraintKind::LimitRotation { axes } => axes.iter().zip(["x", "y", "z"]).filter_map(|(r, n)| r.map(|r| (r, n))).collect(),
        ConstraintKind::Distance { range, .. } => vec![(*range, "distance")],
        ConstraintKind::Hinge { limits: Some(r), .. } | ConstraintKind::Slider { limits: Some(r), .. } => vec![(*r, "limits")],
        ConstraintKind::Ball { twist: Some(r), .. } => vec![(*r, "twist")],
        ConstraintKind::Driver { clamp: Some(r), .. } => vec![(*r, "clamp")],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;
    use bw_math::Trs;

    fn two_bone() -> IrScene {
        let mut s = IrScene::default();
        let mut sk = IrSkeleton { id: 0, name: "rig".into(), bones: vec![], root_count: 0 };
        sk.bones.push(IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0));
        sk.bones.push(IrBone::new(1, 0, "tip", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 1.0));
        sk.recount_roots();
        s.skeletons.push(sk);
        s
    }

    #[test]
    fn clean_scene_has_no_errors() {
        assert!(validate(&two_bone()).is_empty());
    }

    #[test]
    fn detects_bad_parent_order_and_root_count() {
        let mut s = two_bone();
        s.skeletons[0].bones[0].parent_index = 1;
        let codes: Vec<_> = validate(&s).iter().map(|i| i.code).collect();
        assert!(codes.contains(&"BONE_PARENT_ORDER"));
        assert!(codes.contains(&"ROOT_COUNT_MISMATCH"));
    }

    #[test]
    fn multi_root_is_valid() {
        let mut s = two_bone();
        s.skeletons[0].bones.push(IrBone::new(2, -1, "root_b", Trs::IDENTITY, 0.5));
        s.skeletons[0].recount_roots();
        assert_eq!(s.skeletons[0].root_count, 2);
        assert!(validate(&s).is_empty());
    }

    fn codes(s: &IrScene) -> Vec<&'static str> {
        validate(s).iter().map(|i| i.code).collect()
    }

    fn con(id: u32, bone: u32, kind: ConstraintKind) -> IrConstraint {
        IrConstraint { id, name: format!("c{id}"), owner: BoneKey { skeleton: 0, bone }, enabled: true, influence: 1.0, kind, properties: Default::default() }
    }

    #[test]
    fn rig_references_are_checked() {
        let p = Target::Point { position: [0.0, 1.0, 0.0] };
        let mut s = two_bone();
        s.rig.constraints.push(con(0, 1, ConstraintKind::TwoBoneIk { target: p, pole: None }));
        s.rig.constraints.push(con(1, 1, ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: -1.0, max: 1.0 }), spring: None, damping: None }));
        assert!(validate(&s).is_empty(), "{:?}", validate(&s));

        let mut bad = s.clone();
        bad.rig.constraints.push(con(1, 7, ConstraintKind::Fixed));
        bad.rig.constraints.push(con(2, 0, ConstraintKind::TwoBoneIk { target: p, pole: None }));
        bad.rig.constraints.push(con(3, 0, ConstraintKind::Fabrik { target: Target::Bone { skeleton: 0, bone: 9 }, chain_len: 0, iterations: 4, tolerance: 0.0 }));
        bad.rig.constraints.push(con(4, 1, ConstraintKind::Aim { target: Target::Bone { skeleton: 0, bone: 1 }, aim_axis: [0.0; 3], up_axis: [0.0, 0.0, 1.0], up_target: None }));
        bad.rig.constraints.push(con(5, 1, ConstraintKind::Distance { target: Target::Node { node: 42 }, range: Range { min: 2.0, max: 1.0 } }));
        bad.rig.constraints.push(con(6, 1, ConstraintKind::Path { points: vec![[0.0; 3]], closed: false, offset: 0.0, follow: false }));
        bad.rig.constraints.push(con(7, 1, ConstraintKind::ChildOf { spaces: vec![p], offsets: vec![], active: 0 }));
        bad.rig.constraints.push(con(8, 1, ConstraintKind::Driver { source: DriverSource::Attribute { name: "nope".into() }, channel: Channel::RotateX, ratio: 1.0, offset: 0.0, clamp: None }));
        let mut c = con(9, 1, ConstraintKind::Fixed);
        c.influence = 1.5;
        c.properties.insert("Bad Key".into(), serde_json::json!(1));
        bad.rig.constraints.push(c);
        bad.rig.opaque_constraints.push(serde_json::json!({"x": 1}));
        bad.rig.attributes = vec![
            IrAttribute { name: "a".into(), value: f64::NAN, default: 0.0, range: None },
            IrAttribute { name: "a".into(), value: 0.0, default: 0.0, range: None },
        ];
        bad.rig.selection_sets.push(SelectionSet { name: "s".into(), bones: vec![BoneKey { skeleton: 0, bone: 99 }] });
        bad.skeletons[0].bones[0].symmetry_partner = Some(0);
        bad.skeletons[0].bones[1].display.shape = BoneShape::Custom;
        let got = codes(&bad);
        for want in [
            "CONSTRAINT_ID_DUPLICATE",
            "CONSTRAINT_OWNER_MISSING",
            "CONSTRAINT_CHAIN_TOO_LONG",
            "CONSTRAINT_TARGET_MISSING",
            "CONSTRAINT_TARGET_SELF",
            "CONSTRAINT_AXIS_INVALID",
            "CONSTRAINT_RANGE_INVALID",
            "CONSTRAINT_PATH_INVALID",
            "CONSTRAINT_SPACES_INVALID",
            "CONSTRAINT_ATTRIBUTE_MISSING",
            "CONSTRAINT_INFLUENCE",
            "EXT_KEY_INVALID",
            "CONSTRAINT_OPAQUE",
            "ATTRIBUTE_DUPLICATE",
            "ATTRIBUTE_NON_FINITE",
            "SELECTION_SET_STALE",
            "BONE_PARTNER_INVALID",
            "BONE_SHAPE_INVALID",
        ] {
            assert!(got.contains(&want), "{want} missing from {got:?}");
        }
    }

    fn face_scene() -> IrScene {
        let mut s = two_bone();
        s.meshes.push(IrMesh {
            id: 5,
            name: "face".into(),
            positions: vec![[0.0; 3]; 3],
            indices: vec![0, 1, 2],
            blend_shapes: vec![IrBlendShape { name: "jawOpen".into(), position_deltas: vec![[0.0, -1.0, 0.0]; 3], normal_deltas: None, default_weight: 0.0 }],
            ..Default::default()
        });
        let mut x = IrExpression::new(0, "aa");
        x.category = ExpressionCategory::LipSync;
        x.morphs.push(MorphBinding { mesh: 5, shape: "jawOpen".into(), weight: 1.0 });
        x.bones.push(BonePoseOffset { skeleton: 0, bone: 1, offset: Trs { t: [0.0, -0.01, 0.0], ..Trs::IDENTITY } });
        s.rig.expressions.push(x);
        s
    }

    #[test]
    fn expressions_validate_and_roundtrip() {
        let s = face_scene();
        assert!(validate(&s).is_empty(), "{:?}", validate(&s));
        let j = serde_json::to_string(&s).unwrap();
        let back: IrScene = serde_json::from_str(&j).unwrap();
        assert_eq!(back, s);
        assert!(j.contains(r#""category":"lip_sync""#));
        // Empty list stays out of the file, so older-shaped files are unchanged.
        let plain = serde_json::to_value(two_bone()).unwrap();
        assert!(plain["rig"].get("expressions").is_none());
        // A 1.2 rig without the field loads with no expressions.
        let mut v = plain;
        v["schema_version"] = "1.2".into();
        let old: IrScene = serde_json::from_value(v).unwrap();
        assert!(old.rig.expressions.is_empty());
        // Minimal expression record: every optional field defaults.
        let x: IrExpression = serde_json::from_str(r#"{"id":3,"name":"x"}"#).unwrap();
        assert_eq!(x, IrExpression::new(3, "x"));
    }

    /// ADR-0090: bone scale bindings of a pose driver.
    #[test]
    fn pose_driver_bone_scales_validate_roundtrip_and_stay_out_of_old_files() {
        let mut s = face_scene();
        let bind = |scale: [f64; 3]| BoneScaleBinding { bone: BoneKey { skeleton: 0, bone: 1 }, scale, weight: 1.0 };
        let pose = |angle: f64, bones| DriverPose { rotation: [(angle / 2.0).sin(), 0.0, 0.0, (angle / 2.0).cos()], morphs: Vec::new(), bones };
        s.rig.pose_drivers.push(IrPoseDriver { id: 0, name: "d".into(), bone: BoneKey { skeleton: 0, bone: 0 }, enabled: true, mode: PoseDriverMode::Swing, radius: None, poses: vec![pose(1.0, vec![bind([2.0, 1.0, 1.0])])] });
        assert!(validate(&s).is_empty(), "{:?}", validate(&s));
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<IrScene>(&j).unwrap(), s);
        // No bindings: no key, so files without them are byte-identical.
        let mut plain = s.clone();
        plain.rig.pose_drivers[0].poses[0].bones.clear();
        assert!(!serde_json::to_string(&plain).unwrap().contains("\"bones\":[]") && !serde_json::to_string(&plain.rig.pose_drivers).unwrap().contains("bones"));
        let codes = |s: &IrScene| validate(s).into_iter().map(|i| (i.code, i.level)).collect::<Vec<_>>();
        let mut bad = s.clone();
        bad.rig.pose_drivers[0].poses[0].bones[0].scale[1] = -1.0;
        assert!(codes(&bad).contains(&("POSE_DRIVER_INVALID", IssueLevel::Error)));
        let mut bad = s.clone();
        bad.rig.pose_drivers[0].poses.push(pose(-1.0, vec![bind([3.0, 1.0, 1.0])]));
        assert!(codes(&bad).contains(&("POSE_DRIVER_INVALID", IssueLevel::Error)), "two scales for one bone");
        let mut stale = s;
        stale.rig.pose_drivers[0].poses[0].bones[0].bone.bone = 99;
        assert_eq!(codes(&stale), [("POSE_DRIVER_STALE", IssueLevel::Warning)]);
    }

    #[test]
    fn expression_problems_are_classified() {
        let level = |s: &IrScene, code: &str| validate(s).into_iter().find(|i| i.code == code).map(|i| i.level);
        let mut s = face_scene();
        let mut dup = s.rig.expressions[0].clone();
        dup.morphs.clear();
        s.rig.expressions.push(dup);
        assert_eq!(level(&s, "EXPRESSION_ID_DUPLICATE"), Some(IssueLevel::Error));
        assert_eq!(level(&s, "EXPRESSION_NAME_DUPLICATE"), Some(IssueLevel::Error));

        let mut s = face_scene();
        s.rig.expressions[0].name.clear();
        s.rig.expressions[0].morphs[0].weight = f32::NAN;
        s.rig.expressions[0].bones[0].offset.t[0] = f64::INFINITY;
        assert_eq!(level(&s, "EXPRESSION_NAME_EMPTY"), Some(IssueLevel::Error));
        assert_eq!(level(&s, "EXPRESSION_NON_FINITE"), Some(IssueLevel::Error));

        let mut s = face_scene();
        s.rig.expressions[0].bones[0].offset.r = [0.0, 0.0, 0.0, 2.0];
        assert_eq!(level(&s, "EXPRESSION_QUAT_NOT_UNIT"), Some(IssueLevel::Error));

        let mut s = face_scene();
        s.rig.expressions[0].morphs.push(MorphBinding { mesh: 99, shape: "x".into(), weight: 1.0 });
        s.rig.expressions[0].morphs.push(MorphBinding { mesh: 5, shape: "nope".into(), weight: 1.0 });
        s.rig.expressions[0].bones.push(BonePoseOffset { skeleton: 0, bone: 77, offset: Trs::IDENTITY });
        s.rig.expressions[0].preset = Some("nocolon".into());
        for c in ["EXPRESSION_MESH_MISSING", "EXPRESSION_SHAPE_MISSING", "EXPRESSION_BONE_MISSING", "EXPRESSION_PRESET_INVALID"] {
            assert_eq!(level(&s, c), Some(IssueLevel::Warning), "{c}");
        }
        assert!(validate(&s).iter().all(|i| i.level != IssueLevel::Error));
    }

    fn textured() -> IrScene {
        let mut s = two_bone();
        s.images.push(IrImage { name: "albedo".into(), mime_type: "image/png".into(), data: vec![0x89, b'P'], uri: None });
        let mut m = IrMaterial::basic("skin", [1.0; 4], 0.0, 0.5);
        m.base_color_texture = Some(IrTextureRef::new(0));
        s.materials.push(m);
        s.meshes.push(IrMesh {
            id: 0,
            name: "quad".into(),
            positions: vec![[0.0; 3]; 3],
            uvs: vec![vec![[0.0; 2]; 3]],
            indices: vec![0, 1, 2],
            submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }],
            ..IrMesh::default()
        });
        s
    }

    #[test]
    fn materials_and_images_validate() {
        let s = textured();
        assert!(validate(&s).is_empty(), "{:?}", validate(&s));
        let mut b = s.clone();
        b.materials[0].base_color_texture.as_mut().unwrap().image = 3;
        b.materials[0].normal_texture = Some(IrTextureRef { uv_set: 1, ..IrTextureRef::new(0) });
        b.materials[0].roughness = f32::NAN;
        b.images[0].data.clear();
        let c = codes(&b);
        for code in ["MATERIAL_IMAGE_MISSING", "MATERIAL_UV_SET_MISSING", "MATERIAL_NON_FINITE", "IMAGE_DATA_MISSING"] {
            assert!(c.contains(&code), "{code} in {c:?}");
        }
        // JSON round trip keeps image bytes (base64) and texture slots.
        let back: IrScene = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn materials_from_schema_1_3_load_with_defaults() {
        let m: IrMaterial = serde_json::from_str(r#"{"name":"a","base_color":[1,0,0,1],"metallic":0,"roughness":0.5}"#).unwrap();
        assert_eq!(m, IrMaterial::basic("a", [1.0, 0.0, 0.0, 1.0], 0.0, 0.5));
        assert_eq!(serde_json::to_value(&m).unwrap().as_object().unwrap().len(), 4, "defaults are not written");
    }

    #[test]
    fn animations_validate() {
        let mut s = textured();
        s.meshes[0].blend_shapes.push(IrBlendShape { name: "a".into(), position_deltas: vec![[0.0; 3]; 3], ..IrBlendShape::default() });
        let bone = |bone_id| AnimTarget::Bone { skeleton: 0, bone_id };
        let ch = |target, path, values: Vec<f32>| IrAnimChannel { target, path, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values };
        s.animations.push(IrAnimationClip {
            name: "ok".into(),
            channels: vec![
                ch(bone(1), AnimPath::Rotation, vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
                ch(AnimTarget::Morph { mesh: 0 }, AnimPath::Weights, vec![0.0, 1.0]),
            ],
        });
        assert!(validate(&s).is_empty(), "{:?}", validate(&s));
        s.animations.push(IrAnimationClip {
            name: "bad".into(),
            channels: vec![
                ch(bone(9), AnimPath::Scale, vec![1.0; 6]),
                ch(AnimTarget::Node { node: 4 }, AnimPath::Scale, vec![1.0; 6]),
                ch(AnimTarget::Morph { mesh: 0 }, AnimPath::Weights, vec![0.0; 4]),
                ch(bone(0), AnimPath::Scale, vec![1.0; 5]),
            ],
        });
        let c = codes(&s);
        assert_eq!(c.iter().filter(|x| **x == "ANIM_TARGET_MISSING").count(), 2, "{c:?}");
        assert!(c.contains(&"ANIM_MORPH_WIDTH"), "{c:?}");
        assert!(c.contains(&"ANIM_CHANNEL_INVALID"), "{c:?}");
        let back: IrScene = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn ext_keys() {
        assert!(IrExtensionBag::is_valid_key("vrm:springBone:0"));
        assert!(!IrExtensionBag::is_valid_key("nokey"));
        assert!(!IrExtensionBag::is_valid_key("Bad:x"));
    }
}
