//! `--transplant <file>`: replace the scene's skeleton with a foreign one
//! fitted onto the meshes (human-muscle-rig style: 118 joints incl. muscle
//! and ease bones), rebind every mesh with auto weights, and carry the
//! source's clips and attribution over. The fit auto-detects a +Z-facing
//! source and flips it onto the canonical -Z facing (run-15).

use std::io::Write;
use std::path::Path;

use bw_ir::IrScene;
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
    let (src, _, _) = match batch::import_one(reg, source, None, None) {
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
    if src.skeletons.is_empty() {
        let _ = writeln!(err, "error: --transplant: the source has no skeleton");
        return (json!({ "ok": false, "error": "the source has no skeleton" }), false);
    }
    // Bones the source's own skin never weights (motion root, girdles) do
    // not deform here either.
    let (src_sk, non_deform) = bw_rig_engine::source_deform_skeleton(src, 0);
    let src_sk = &src_sk;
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
    let Some(_sk_idx) = scene.skeletons.iter().position(|s| s.id == sk_id) else {
        let _ = writeln!(err, "error: --transplant: skeleton {sk_id} is missing from the scene");
        return (json!({ "ok": false, "error": format!("skeleton {sk_id} is missing") }), false);
    };

    // Union bounds over every mesh (transplant_scene's convention: mesh-local
    // positions; node transforms are baked at bind time).
    let Some(bounds) = bw_rig_engine::scene_mesh_bounds(scene) else {
        let _ = writeln!(err, "error: --transplant: the meshes have no vertices");
        return (json!({ "ok": false, "error": "the meshes have no vertices" }), false);
    };
    let opts = bw_rig_engine::TransplantOptions { mesh_bounds: bounds, ..Default::default() };
    let fitted = match bw_rig_engine::transplant_scene(scene, anchor, src_sk, &opts) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "error: --transplant: {e}");
            return (json!({ "ok": false, "error": e.to_string() }), false);
        }
    };

    // Rebind every mesh to the new skeleton (the fit cleared the anchor's
    // influences; the other meshes still point at the replaced skeleton):
    // automatic weights, with the source author's muscle/ease helper weights
    // transferred from the source body laid onto the fitted joints. Every
    // distance is relative to the target's size.
    let src_skin = bw_skinning::transplant_bind::SourceSkin { scene: src, skeleton_index: 0, scale: fitted.scale, mirror_z: fitted.flipped, reach: bw_skinning::transplant_bind::DEFAULT_REACH };
    let rb = match bw_skinning::transplant_bind::rebind_transplanted(scene, sk_id, Some(&src_skin)) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "error: --transplant: {e}");
            return (json!({ "ok": false, "error": e }), false);
        }
    };
    let unweighted = rb.unweighted;
    let scene_clips: Vec<Value> = fitted
        .scene_clips
        .iter()
        .map(|f| {
            if text {
                let what = if f.dropped {
                    "dropped".to_string()
                } else {
                    format!("{} bone channel(s) retargeted, {} other kept", f.retargeted_channels, f.kept_channels)
                };
                let _ = writeln!(out, "transplant: existing clip '{}': {what}", f.name);
                if let Some(e) = &f.error {
                    let _ = writeln!(out, "  warning: its bone channels did not transfer: {e}");
                }
            }
            json!({ "name": f.name, "retargeted_channels": f.retargeted_channels, "kept_channels": f.kept_channels, "dropped": f.dropped, "error": f.error })
        })
        .collect();

    // Carry the source's clips over: the fit preserves bone ids, names and
    // hierarchy, so the channels stay valid; carry_clip scales translations,
    // fixes the root's keys for the facing flip, turns the keys into the
    // aligned bone frames and rewrites the skeleton id to the kept one.
    let mut clips: Vec<Value> = Vec::new();
    for a in &src.animations {
        let clip = fitted.carry_clip(src_sk, a, sk_id);
        if text {
            let _ = writeln!(out, "transplant: clip '{}' carried ({} channels, {:.2} s)", clip.name, clip.channels.len(), clip.duration());
        }
        scene.animations.push(clip);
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
        if let Some(f) = &fitted.facing {
            let _ = writeln!(out, "target faces {} (from the {})", if f.sign > 0.0 { "+Z" } else { "-Z" }, f.evidence);
        }
        let _ = writeln!(
            out,
            "conformed to the replaced rig: {} joint(s) pinned, {} placed between them, feet snapped {}",
            fitted.conform.pinned.len(),
            fitted.conform.filled,
            fitted.feet_snapped
        );
        for t in fitted.hand_twist.iter().filter(|t| t.degrees != 0.0) {
            let _ = writeln!(
                out,
                "hand: {} rolled {:.0}° into the mesh's hand, {} finger bone(s) laid flat (finger joints {:.4} -> {:.4} from the mesh)",
                t.bone, t.degrees, t.fingers_flattened, t.before, t.after
            );
        }
        let _ = writeln!(out, "rebound {} mesh(es), {unweighted} unweighted vertex/vertices", scene.meshes.len());
        if rb.transferred > 0 {
            let _ = writeln!(
                out,
                "helper weights from the source skin: {} of {} vertices in reach ({} beyond), mean helper share {:.1} %, {} smoothing pass(es) at size {:.3}",
                rb.transferred,
                rb.vertices,
                rb.out_of_reach,
                rb.helper_share * 100.0,
                rb.smoothing_iterations,
                rb.model_size
            );
        }
        if !non_deform.is_empty() {
            let _ = writeln!(out, "not deforming (the source's skin never weights them): {}", non_deform.join(", "));
        }
        let h = &fitted.humanoid;
        let _ = writeln!(out, "VRM humanoid: {} bone(s) mapped, {} written", h.mapped.len(), h.written);
        if !h.missing_required.is_empty() {
            let _ = writeln!(out, "  warning: required humanoid bone(s) not found: {}", h.missing_required.join(", "));
        }
        for n in &fitted.rig_notes {
            let _ = writeln!(out, "rig: {n}");
        }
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
            "facing": fitted.facing.as_ref().map(|f| json!({ "sign": f.sign, "evidence": f.evidence, "foot_reach_pz_nz": f.foot_reach, "replaced_rig_sign": f.rig_sign })),
            "hands": fitted.hand_twist.iter().map(|t| json!({ "bone": t.bone, "degrees": t.degrees, "fingers_flattened": t.fingers_flattened, "before": t.before, "after": t.after })).collect::<Vec<_>>(),
            "meshes_rebound": scene.meshes.len(),
            "unweighted_vertices": unweighted,
            "rebind": { "vertices": rb.vertices, "transferred": rb.transferred, "out_of_reach": rb.out_of_reach, "side_reduced": rb.side_reverted, "helper_share": rb.helper_share, "smoothing_iterations": rb.smoothing_iterations, "model_size": rb.model_size },
            "clips": clips,
            "conform": {
                "pinned": fitted.conform.pinned.iter().map(|(h, s, g)| json!({ "joint": h, "bone": s, "guide": g })).collect::<Vec<_>>(),
                "filled": fitted.conform.filled,
                "max_move": fitted.conform.max_move,
            },
            "feet_snapped": fitted.feet_snapped,
            "scene_clips": scene_clips,
            "non_deform": non_deform,
            "humanoid": { "mapped": fitted.humanoid.mapped, "written": fitted.humanoid.written, "missing_required": fitted.humanoid.missing_required },
            "rig_notes": fitted.rig_notes,
        }),
        true,
    )
}