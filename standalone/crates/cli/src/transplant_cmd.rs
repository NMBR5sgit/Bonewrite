//! `--transplant <file>`: replace the scene's skeleton with a foreign one
//! fitted onto the meshes (human-muscle-rig style: 118 joints incl. muscle
//! and ease bones), rebind every mesh with auto weights, and carry the
//! source's clips and attribution over. The fit auto-detects a +Z-facing
//! source and flips it onto the canonical -Z facing (run-15).

use std::io::Write;
use std::path::Path;

use bw_ir::{IrScene, IrSkinBinding};
use bw_plugin_host::Registry;
use serde_json::{Value, json};

use crate::batch;

/// Import `source` and transplant its first skeleton onto `scene`; returns
/// the JSON record and success.
pub fn run_transplant(
    reg: &Registry,
    scene: &mut IrScene,
    source: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
    text: bool,
) -> (Value, bool) {
    let (src, import_report, plugin) = match batch::import_one(reg, source, None, None) {
        Ok(v) => v,
        Err((msg, report)) => {
            let _ = writeln!(err, "error: --transplant: cannot read {}: {msg}", source.display());
            if text && let Some(r) = &report {
                let _ = write!(out, "{}", r.to_text());
            }
            return (json!({ "source": source, "ok": false, "error": msg, "import_report": report }), false);
        }
    };
    let (v, ok) = transplant(scene, &src, out, err, text);
    (v, ok)
}

/// The transplant itself, on already-imported scenes.
fn transplant(scene: &mut IrScene, src: &IrScene, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    let Some(src_sk) = src.skeletons.first() else {
        let _ = writeln!(err, "error: --transplant: the source has no skeleton");
        return (json!({ "ok": false, "error": "the source has no skeleton" }), false);
    };
    // Anchor: the first skinned mesh decides which skeleton is replaced.
    let Some((anchor, sk_id)) = scene
        .meshes
        .iter()
        .position(|m| m.skin.is_some())
        .map(|i| (i as u32, scene.meshes[i].skin.as_ref().expect("checked").skeleton))
    else {
        let _ = writeln!(err, "error: --transplant: the imported scene has no skinned mesh to transplant onto");
        return (json!({ "ok": false, "error": "the imported scene has no skinned mesh" }), false);
    };
    let Some(sk_idx) = scene.skeletons.iter().position(|s| s.id == sk_id) else {
        let _ = writeln!(err, "error: --transplant: skeleton {sk_id} is missing from the scene");
        return (json!({ "ok": false, "error": format!("skeleton {sk_id} is missing") }), false);
    };

    // Union bounds over every mesh (the harness convention: mesh-local
    // positions; node transforms are baked at bind time).
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for m in &scene.meshes {
        for p in &m.positions {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i] as f64);
                hi[i] = hi[i].max(p[i] as f64);
            }
        }
    }
    let opts = bw_rig_engine::TransplantOptions { mesh_bounds: (lo, hi), ..Default::default() };
    let fitted = match bw_rig_engine::transplant_scene(scene, anchor, src_sk, &opts) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "error: --transplant: {e}");
            return (json!({ "ok": false, "error": e.to_string() }), false);
        }
    };

    // Rebind every mesh to the new skeleton (the fit cleared the anchor's
    // influences; the other meshes still point at the replaced skeleton).
    use bw_skinning::auto::{AutoInput, AutoSettings, auto_weights};
    let mut unweighted = 0usize;
    for mi in 0..scene.meshes.len() {
        let plan = match bw_skinning::plan_bind(scene, mi as u32, sk_id) {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(err, "error: --transplant: mesh {mi} could not be bound: {}", e.message);
                return (json!({ "ok": false, "error": format!("mesh {mi}: {}", e.message) }), false);
            }
        };
        let sk = scene.skeleton(sk_id).expect("kept");
        let weights = match auto_weights(
            &AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: sk, existing: plan.existing.as_deref() },
            &AutoSettings::default(),
            &mut |_, _| true,
        ) {
            Ok(w) => w.weights,
            Err(e) => {
                let _ = writeln!(err, "error: --transplant: mesh {mi} weights failed: {e}");
                return (json!({ "ok": false, "error": format!("mesh {mi} weights: {e}") }), false);
            }
        };
        unweighted += weights.iter().filter(|v| v.is_empty()).count();
        scene.meshes[mi].skin = Some(IrSkinBinding { skeleton: sk_id, influences_per_vertex: weights, inverse_bind_matrices: sk.world_bind_matrices() });
    }

    // Carry the source's clips over: the fit preserves bone ids, so the
    // retarget map is the identity and root motion is rescaled.
    let overrides: std::collections::BTreeMap<u32, Option<u32>> = src_sk.bones.iter().map(|b| (b.id, Some(b.id))).collect();
    let mut clips: Vec<Value> = Vec::new();
    for a in &src.animations {
        let ret = match bw_rig_engine::retarget_clip(
            src,
            a,
            scene,
            &bw_rig_engine::RetargetOptions { target_skeleton: sk_idx, overrides: overrides.clone(), name: a.name.clone(), ..Default::default() },
        ) {
            Ok(r) => r,
            Err(e) => {
                if text {
                    let _ = writeln!(err, "warning: --transplant: clip '{}' was skipped: {e}", a.name);
                }
                clips.push(json!({ "name": a.name, "ok": false, "error": e.to_string() }));
                continue;
            }
        };
        if text {
            let _ = writeln!(out, "transplant: clip '{}' retargeted ({} channels, {:.2} s)", ret.clip.name, ret.clip.channels.len(), ret.clip.duration());
        }
        scene.animations.push(ret.clip);
        clips.push(json!({ "name": a.name, "ok": true, "channels": a.channels.len() }));
    }

    // Carry the source's attribution (CC-BY credits) into the export.
    if let Some(v) = src.extensions.data.get("gltf:asset") {
        scene.extensions.data.insert("gltf:asset".into(), v.clone());
    }

    let sk = scene.skeleton(sk_id).expect("kept");
    if text {
        let _ = writeln!(
            out,
            "transplanted: '{}' {} bones ({} muscle, {} ease), scale {:.4}, flipped {}",
            sk.name,
            sk.bones.len(),
            fitted.muscle_bones,
            fitted.ease_bones,
            fitted.scale,
            fitted.flipped
        );
        let _ = writeln!(out, "rebound {} mesh(es), {unweighted} unweighted vertex/vertices", scene.meshes.len());
    }
    (
        json!({
            "ok": true,
            "skeleton": sk.name,
            "bones": sk.bones.len(),
            "muscle_bones": fitted.muscle_bones,
            "ease_bones": fitted.ease_bones,
            "scale": fitted.scale,
            "flipped": fitted.flipped,
            "meshes_rebound": scene.meshes.len(),
            "unweighted_vertices": unweighted,
            "clips": clips,
        }),
        true,
    )
}