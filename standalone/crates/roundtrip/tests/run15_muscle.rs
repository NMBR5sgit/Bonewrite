//! Run 15: transplant the human-muscle-rig female skeleton (118 joints,
//! muscles + ease bones, 8 clips, CC-BY-4.0 attribution) onto the placed
//! run-14 female character, rebind, retarget the squat clip, export.
//! Numeric assertions only (the model cannot read images).

use bw_ir::{IrScene, IrSkinBinding};
use bw_plugin_host::{OpOptions, Registry};
use std::collections::BTreeMap;

const TARGET: &str = r"H:\Temp\bw_rar\full_rig_out\female_full_rig_dance.glb";
const MUSCLE: &str = r"H:\Temp\bw_rar\human_muscle_rig\female\human-muscle-rig-female-head-muscles-1.2.0\human-muscle-rig.female.complete.glb";
const OUT: &str = r"H:\Temp\bw_rar\full_rig_out\female_muscle_transplant.glb";

#[test]
fn muscle_transplant_run15() {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let mut scene: IrScene = r.import(std::path::Path::new(TARGET), OpOptions::default()).unwrap().scene;
    let src: IrScene = r.import(std::path::Path::new(MUSCLE), OpOptions::default()).unwrap().scene;
    assert!(!src.skeletons.is_empty(), "muscle rig has no skeleton");
    let src_sk = src.skeletons[0].clone();
    println!("SRC bones={} anims={}", src_sk.bones.len(), src.animations.len());
    for a in &src.animations {
        println!("SRC CLIP {} channels={} dur={:.2}", a.name, a.channels.len(), a.duration());
    }

    // Union mesh bounds (run-14 meshes sit at identity node worlds).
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
    println!("TARGET bounds lo=({:.3},{:.3},{:.3}) hi=({:.3},{:.3},{:.3}) meshes={}", lo[0], lo[1], lo[2], hi[0], hi[1], hi[2], scene.meshes.len());

    let opts = bw_rig_engine::TransplantOptions { mesh_bounds: (lo, hi), ..Default::default() };
    let t = bw_rig_engine::fit_skeleton(&src_sk, &opts).unwrap();
    assert!(t.flipped, "muscle rig (+Z toes) onto -Z target must flip");
    assert!(t.muscle_bones >= 30, "expected >=30 muscle bones, got {}", t.muscle_bones);
    assert!(t.ease_bones >= 8, "expected >=8 ease bones, got {}", t.ease_bones);
    println!("FIT scale={:.4} flipped={} muscles={} ease={}", t.scale, t.flipped, t.muscle_bones, t.ease_bones);

    // Facing check on the fitted skeleton: toe bones sit at -Z of their foot
    // (toe bone tails extend +Y per glTF convention, so compare heads).
    let w = t.skeleton.world_rest_matrices();
    let head_of = |name: &str| {
        let i = t.skeleton.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}"));
        (i, bw_math::mat4_transform_point(&w[i], [0.0; 3]))
    };
    let mut checked = 0;
    for side in ["_r", "_l"] {
        let (_, th) = head_of(&format!("foot{side}"));
        let (ti, tt) = head_of(&format!("toes{side}"));
        println!("TOE toes{side} head=({:.3},{:.3},{:.3}) foot_head=({:.3},{:.3},{:.3})", tt[0], tt[1], tt[2], th[0], th[1], th[2]);
        assert!(tt[2] < th[2], "toes{side} z {:.3} must be in front of foot{side} z {:.3} (-Z facing)", tt[2], th[2]);
        let _ = ti;
        checked += 1;
    }
    assert_eq!(checked, 2, "expected toes_r and toes_l");

    // Replace skeleton 0, keep its id so nodes/clips stay valid.
    let sk_id = scene.skeletons[0].id;
    let mut sk = t.skeleton.clone();
    sk.id = sk_id;
    scene.skeletons[0] = sk.clone();

    // Rebind every mesh to the new skeleton.
    use bw_skinning::auto::{AutoInput, AutoSettings, auto_weights};
    let mut total_unweighted = 0usize;
    for mi in 0..scene.meshes.len() {
        let plan = bw_skinning::plan_bind(&scene, mi as u32, sk_id).unwrap_or_else(|e| panic!("mesh {mi}: {e}"));
        let out = auto_weights(
            &AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: plan.existing.as_deref() },
            &AutoSettings::default(),
            &mut |_, _| true,
        )
        .unwrap_or_else(|e| panic!("mesh {mi} weights: {e}"));
        total_unweighted += out.weights.iter().filter(|v| v.is_empty()).count();
        scene.meshes[mi].skin = Some(IrSkinBinding {
            skeleton: sk_id,
            influences_per_vertex: out.weights,
            inverse_bind_matrices: sk.world_bind_matrices(),
        });
    }
    println!("REBIND meshes={} unweighted_vertices={}", scene.meshes.len(), total_unweighted);
    assert_eq!(total_unweighted, 0, "every vertex must get weights");

    // Retarget every source clip; bone ids are preserved by the fit, so the
    // map is the identity. The Studio Timeline can then play them all.
    let overrides: BTreeMap<u32, Option<u32>> = src_sk.bones.iter().map(|b| (b.id, Some(b.id))).collect();
    let mut carried = 0usize;
    for a in &src.animations {
        let ret = bw_rig_engine::retarget_clip(
            &src,
            a,
            &scene,
            &bw_rig_engine::RetargetOptions { target_skeleton: 0, overrides: overrides.clone(), name: a.name.clone(), ..Default::default() },
        )
        .unwrap_or_else(|e| panic!("retarget {}: {e}", a.name));
        assert!(!ret.clip.channels.is_empty(), "retargeted clip {} has no channels", a.name);
        assert!(ret.clip.duration() > 0.1, "clip {} too short: {}", a.name, ret.clip.duration());
        println!("CLIP {} channels={} dur={:.2}", a.name, ret.clip.channels.len(), ret.clip.duration());
        scene.animations.push(ret.clip);
        carried += 1;
    }
    assert!(carried >= 8, "expected the 8 muscle clips, carried {carried}");

    // Carry the muscle rig's attribution into the exported asset.
    if let Some(v) = src.extensions.data.get("gltf:asset") {
        scene.extensions.data.insert("gltf:asset".into(), v.clone());
    }

    let out_path = std::path::Path::new(OUT);
    let rep = r.export(&scene, out_path, OpOptions::default()).unwrap();
    println!("EXPORT {}", rep.report.to_text());
    let raw = String::from_utf8_lossy(&std::fs::read(out_path).unwrap()).to_string();
    assert!(raw.contains("Robin Neubauer"), "attribution missing from export");
    assert!(raw.contains("BodyParts3D"), "BodyParts3D credit missing from export");

    // Re-import: tags, clip and attribution must all survive.
    let back: IrScene = r.import(out_path, OpOptions::default()).unwrap().scene;
    let muscles = back.skeletons[0].bones.iter().filter(|b| b.semantic_tags.iter().any(|t| t == "muscle")).count();
    let ease = back.skeletons[0].bones.iter().filter(|b| b.semantic_tags.iter().any(|t| t == "ease")).count();
    println!("BACK bones={} muscle_tags={} ease_tags={} anims={}", back.skeletons[0].bones.len(), muscles, ease, back.animations.len());
    assert_eq!(muscles, 36, "muscle tags must survive export/import");
    assert_eq!(ease, 16, "ease tags must survive export/import");
    for want in ["crunch", "side_bend", "chin_up", "push_up", "handstand_push_up", "jumping_jack", "pike_push_up", "squat"] {
        assert!(back.animations.iter().any(|a| a.name == want && !a.channels.is_empty()), "clip {want} missing after re-import");
    }
    let att = back.extensions.data.get("gltf:asset").expect("attribution bag missing");
    assert!(att.to_string().contains("Robin Neubauer"), "attribution bag missing after re-import");
    println!("DONE size={}", std::fs::metadata(out_path).unwrap().len());
}