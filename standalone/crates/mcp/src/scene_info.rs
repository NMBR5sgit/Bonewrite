//! A compact, JSON description of a scene for an agent: counts, world
//! bounds, skeletons and skins. Large lists are capped and say so.

use bw_core::FidelityReport;
use bw_core::ops::node_world;
use bw_ir::IrScene;
use bw_math::mat4_transform_point;
use serde_json::{Value, json};

/// Longest list of names returned per kind (meshes, bones, nodes).
pub const MAX_LISTED: usize = 100;

fn capped<T>(items: impl Iterator<Item = T>, total: usize) -> (Vec<T>, Option<String>) {
    let list: Vec<T> = items.take(MAX_LISTED).collect();
    let more = (total > MAX_LISTED).then(|| format!("{} more not listed", total - MAX_LISTED));
    (list, more)
}

/// Scene summary. Lengths are metres, +Y is up (the canonical space every
/// importer converts into).
pub fn summary(scene: &IrScene) -> Value {
    let vertices: usize = scene.meshes.iter().map(|m| m.positions.len()).sum();
    let triangles: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut instances = 0usize;
    for n in &scene.nodes {
        let Some(mesh) = n.mesh.and_then(|m| scene.mesh(m)) else { continue };
        instances += 1;
        let w = node_world(scene, n.id);
        for p in &mesh.positions {
            let q = mat4_transform_point(&w, [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]);
            for k in 0..3 {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
            }
        }
    }
    let bounds = if lo[0].is_finite() {
        json!({ "min": lo, "max": hi, "size": [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]] })
    } else {
        Value::Null
    };
    let (meshes, meshes_more) = capped(
        scene.meshes.iter().map(|m| {
            json!({
                "id": m.id,
                "name": m.name,
                "vertices": m.positions.len(),
                "triangles": m.indices.len() / 3,
                "skinned": m.skin.is_some(),
                "blend_shapes": m.blend_shapes.len(),
                "uv_sets": m.uvs.len(),
                "has_normals": !m.normals.is_empty(),
            })
        }),
        scene.meshes.len(),
    );
    let skeletons: Vec<Value> = scene
        .skeletons
        .iter()
        .map(|s| {
            let (bones, more) = capped(s.bones.iter().map(|b| b.name.clone()), s.bones.len());
            json!({ "id": s.id, "name": s.name, "bone_count": s.bones.len(), "roots": s.root_count, "bones": bones, "bones_not_listed": more })
        })
        .collect();
    json!({
        "space": "metres, right-handed, +Y up",
        "nodes": scene.nodes.len(),
        "mesh_instances": instances,
        "mesh_count": scene.meshes.len(),
        "vertices": vertices,
        "triangles": triangles,
        "bounds": bounds,
        "meshes": meshes,
        "meshes_not_listed": meshes_more,
        "skeletons": skeletons,
        "skinned_meshes": scene.meshes.iter().filter(|m| m.skin.is_some()).count(),
        "materials": scene.materials.len(),
        "animations": scene.animations.iter().map(|a| a.name.clone()).collect::<Vec<_>>(),
        "constraints": scene.rig.constraints.len(),
        "rigid_attachments": scene.rig.rigid.len(),
        "source": scene.source_metadata.format,
    })
}

/// Report as JSON plus per-category counts, so an agent can read the
/// outcome without walking every entry.
pub fn report_json(r: &FidelityReport) -> Value {
    let mut counts = serde_json::Map::new();
    for e in &r.entries {
        let k = serde_json::to_value(e.category).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| format!("{:?}", e.category));
        let n = counts.get(&k).and_then(Value::as_u64).unwrap_or(0) + 1;
        counts.insert(k, json!(n));
    }
    json!({ "ok": !r.has_errors(), "counts": counts, "report": r })
}
