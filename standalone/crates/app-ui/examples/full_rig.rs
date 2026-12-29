//! Full-pipeline smoke harness (owner test, 2026-12-28): one GLB in, a
//! rigged + face-rigged + soft-tissue-sprung + dancing GLB out.
//!
//! Usage: cargo run -p bw_app_ui --release --example full_rig -- <model.glb> <out_dir> <dance.fbx>

use bw_app_ui::document::Document;
use bw_core::command::Cmd;
use bw_core::retarget::RetargetRequest;
use bw_ir::*;
use bw_math::{Trs, Vec3, mat4_inverse, mat4_mul, normalize, quat_from_to};
use bw_plugin_host::Trust;
use bw_rig_engine::expression::PresetSet;
use bw_rig_engine::retarget::RetargetOptions;
use bw_skinning::{AutoSettings, auto_weights, plan_bind};
use bw_skinning::auto::AutoInput;
use bw_templates::{LandmarkPositions, ParamValues, builtin};
use std::path::Path;

const Y: Vec3 = [0.0, 1.0, 0.0];

fn be(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

fn mp4_box(ty: &[u8; 4], payload: Vec<u8>) -> Vec<u8> {
    let mut out = be((payload.len() + 8) as u32).to_vec();
    out.extend_from_slice(ty);
    out.extend_from_slice(&payload);
    out
}

/// A container-only MP4 (ftyp + moov with mvhd and stsz): enough for
/// `analyse_video` to derive fps and seed its deterministic deltas.
fn synth_mp4(frames: u32) -> Vec<u8> {
    let mut mvhd = vec![0u8; 100];
    mvhd[12..16].copy_from_slice(&be(1000));
    mvhd[16..20].copy_from_slice(&be(frames * 1000 / 30));
    let mut stsz = vec![0u8; 12];
    stsz[8..12].copy_from_slice(&be(frames));
    let moov = mp4_box(b"moov", [mp4_box(b"mvhd", mvhd), mp4_box(b"stsz", stsz)].concat());
    let ftyp = mp4_box(b"ftyp", b"isom".to_vec().into_iter().chain([0u8; 4]).chain(b"isom".to_vec()).collect());
    let mut all = ftyp;
    all.extend_from_slice(&moov);
    all
}

/// Run a command as its own undo step (Document::run is pub(crate)).
fn run_cmd(doc: &mut Document, cmd: Cmd) {
    let out = bw_core::rig_tools::ToolOutput { cmd, created: vec![], notes: vec![] };
    doc.apply_tool(Ok(out), &[]).unwrap_or_else(|e| panic!("cmd failed: {e}"));
}

fn find_bone(sk: &IrSkeleton, wants: &[&str]) -> Option<usize> {
    sk.bones.iter().position(|b| wants.iter().any(|w| b.name.to_lowercase().contains(w)))
}

fn centroid(pts: &[Vec3]) -> Vec3 {
    let n = pts.len() as f64;
    [pts.iter().map(|p| p[0]).sum::<f64>() / n, pts.iter().map(|p| p[1]).sum::<f64>() / n, pts.iter().map(|p| p[2]).sum::<f64>() / n]
}

fn median(v: &mut Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: full_rig <model.glb> <out_dir> <dance.fbx>");
        std::process::exit(2);
    }
    let glb = Path::new(&args[0]);
    let out = Path::new(&args[1]);
    let dance = Path::new(&args[2]);
    std::fs::create_dir_all(out).expect("out dir");
    let (reg, failed) = bw_builtins::registry(Trust::default(), &[] as &[std::path::PathBuf]);
    for (p, e) in &failed {
        eprintln!("plugin failed: {}: {e}", p.display());
    }

    // 1. Import the model.
    let mut doc = Document::open(&reg, glb).unwrap_or_else(|(e, _)| panic!("import failed: {e}"));
    let body = (0..doc.scene.meshes.len() as u32)
        .max_by_key(|&i| doc.scene.mesh(i).map(|m| m.positions.len()).unwrap_or(0))
        .expect("no meshes");
    // 1b. Place her on the grid first (the Studio's offer after import):
    //     ground + centred in x/z, one undo step.
    let placed = bw_core::placement::place_on_grid(&doc.scene, bw_core::placement::PlaceOptions::default())
        .unwrap_or_else(|e| panic!("place_on_grid: {}: {}", e.code, e.message));
    if !placed.is_noop() {
        println!("placed on grid: offset {:?}", placed.offset);
        run_cmd(&mut doc, placed.output.cmd);
    } else {
        println!("already on the grid");
    }

    let (body_name, body_pos): (String, Vec<[f32; 3]>) = {
        let m = doc.scene.mesh(body).unwrap();
        (m.name.clone(), m.positions.clone())
    };
    println!("imported: {} meshes, body = '{}' ({} verts)", doc.scene.meshes.len(), body_name, body_pos.len());
    let lo: Vec3 = [
        body_pos.iter().map(|p| p[0] as f64).fold(f64::MAX, f64::min),
        body_pos.iter().map(|p| p[1] as f64).fold(f64::MAX, f64::min),
        body_pos.iter().map(|p| p[2] as f64).fold(f64::MAX, f64::min),
    ];
    let hi: Vec3 = [
        body_pos.iter().map(|p| p[0] as f64).fold(f64::MIN, f64::max),
        body_pos.iter().map(|p| p[1] as f64).fold(f64::MIN, f64::max),
        body_pos.iter().map(|p| p[2] as f64).fold(f64::MIN, f64::max),
    ];
    let h = hi[1] - lo[1];
    println!("body bbox: {lo:?} .. {hi:?} (height {h:.3})");

    // 2. One-click humanoid auto-rig (biped template, fitted to the mesh).
    let lib = builtin();
    let tmpl = lib.find("biped").expect("biped template").clone();
    let rig = doc
        .auto_rig_creature(body, &tmpl, &ParamValues::new(), &LandmarkPositions::new(), &AutoSettings::default())
        .unwrap_or_else(|e| panic!("auto-rig: {e}"));
    let sk_id = rig.skeleton;
    println!("auto-rig: {} bones, {} IK/FK blends", rig.bones.len(), rig.ik_fk);
    let sk = doc.scene.skeleton(sk_id).unwrap().clone();
    for b in &sk.bones {
        println!("  bone {} '{}' parent_idx={}", b.id, b.name, b.parent_index);
    }
    let head_i = find_bone(&sk, &["head"]).expect("no head bone");
    // The topmost spine bone is the chest; the root bone carries the hips.
    let chest_i = sk
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            let n = b.name.to_lowercase();
            n.contains("spine") || n.contains("chest")
        })
        .map(|(i, _)| i)
        .last()
        .expect("no chest/spine bone");
    let pelvis_i = sk.bones.iter().position(|b| b.parent_index < 0).expect("no root bone");

    // 3. Face auto-rig on its own skeleton, then transplant the five face
    //    bones into the biped (the mesh can only carry one skin).
    let face_n = doc.auto_rig_face(body).unwrap_or_else(|e| panic!("auto-rig face: {e}"));
    println!("auto-rig face: {face_n} bones");
    let fsk_id = doc.scene.skeletons.last().unwrap().id;
    let fsk = doc.scene.skeleton(fsk_id).unwrap().clone();
    let fworld = fsk.world_rest_matrices();
    let bworld = doc.scene.skeleton(sk_id).unwrap().world_rest_matrices();
    let chest_world = bworld[chest_i];
    let chest_inv = mat4_inverse(&chest_world).expect("chest world is invertible");
    let head_idx = head_i as i32;
    let mut next_id = doc.scene.skeleton(sk_id).unwrap().next_bone_id();
    let mut face_map: Vec<(String, u32, i32, Vec3, Vec3, f64)> = vec![]; // name, id, parent_index, head, dir, length
    let mut jaw_idx: Option<i32> = None;
    let mut idx_base = doc.scene.skeleton(sk_id).unwrap().bones.len() as i32;
    for (i, fb) in fsk.bones.iter().enumerate() {
        if fb.name == "head" {
            continue; // the biped already has a head bone
        }
        let world = fworld[i];
        let head = [world[12], world[13], world[14]];
        let dir = normalize([head[0] - chest_world[12], head[1] - chest_world[13], head[2] - chest_world[14]]).unwrap_or(Y);
        let parent_index = match fb.name.as_str() {
            "jaw" => {
                jaw_idx = Some(idx_base);
                head_idx
            }
            "mouth" => jaw_idx.unwrap_or(head_idx),
            _ => head_idx,
        };
        let local = mat4_mul(&chest_inv, &Trs { t: head, r: quat_from_to(Y, dir), s: [1.0; 3] }.to_mat4());
        let (trs, _) = Trs::from_mat4(&local);
        let len = 0.06;
        let bone = IrBone::new(next_id, parent_index, fb.name.clone(), trs, len);
        run_cmd(&mut doc, Cmd::AddBone { skeleton: sk_id, bone });
        face_map.push((fb.name.clone(), next_id, parent_index, head, dir, len));
        next_id += 1;
        idx_base += 1;
    }
    run_cmd(&mut doc, Cmd::RemoveSkeleton { id: fsk_id });
    println!("face bones transplanted into the biped: {:?}", face_map.iter().map(|m| m.0.clone()).collect::<Vec<_>>());

    // 4. Soft tissue: breast bones on the chest, buttock bones on the
    //    pelvis (placed from the mesh itself), each with a spring; plus a
    //    light jiggle bone on each thigh.
    let pts: Vec<Vec3> = body_pos.iter().map(|p| [p[0] as f64, p[1] as f64, p[2] as f64]).collect();
    let cx = (lo[0] + hi[0]) / 2.0;
    let zmid = {
        let mut v: Vec<f64> = pts.iter().map(|p| p[2]).collect();
        median(&mut v)
    };
    let band = |y0: f64, y1: f64| -> Vec<Vec3> {
        pts.iter().cloned().filter(|p| p[1] >= lo[1] + y0 * h && p[1] <= lo[1] + y1 * h).collect()
    };
    let breast_band = band(0.58, 0.80);
    let front_sign = if breast_band.iter().filter(|p| p[2] > zmid).count() * 2 >= breast_band.len() { 1.0 } else { -1.0 };
    let front: Vec<Vec3> = breast_band.iter().cloned().filter(|p| (p[2] - zmid) * front_sign > 0.0).collect();
    let bl: Vec<Vec3> = front.iter().cloned().filter(|p| p[0] < cx).collect();
    let br: Vec<Vec3> = front.iter().cloned().filter(|p| p[0] >= cx).collect();
    let butt_band = band(0.40, 0.56);
    let back: Vec<Vec3> = butt_band.iter().cloned().filter(|p| (p[2] - zmid) * front_sign < 0.0).collect();
    let tl: Vec<Vec3> = back.iter().cloned().filter(|p| p[0] < cx).collect();
    let tr: Vec<Vec3> = back.iter().cloned().filter(|p| p[0] >= cx).collect();
    println!("soft bands: breast front {} (L {} / R {}), butt back {} (L {} / R {}), front_sign {front_sign}", front.len(), bl.len(), br.len(), back.len(), tl.len(), tr.len());

    // (name, parent bone index, head, direction, length, stiffness N/m, damping, mass kg)
    let mut soft: Vec<(String, usize, Vec3, Vec3, f64, f64, f64, f64)> = vec![];
    if !bl.is_empty() {
        soft.push(("breast.L".into(), chest_i, centroid(&bl), normalize([0.0, 0.25, front_sign]).unwrap_or(Y), 0.09, 35.0, 0.65, 0.35));
    }
    if !br.is_empty() {
        soft.push(("breast.R".into(), chest_i, centroid(&br), normalize([0.0, 0.25, front_sign]).unwrap_or(Y), 0.09, 35.0, 0.65, 0.35));
    }
    if !tl.is_empty() {
        soft.push(("buttock.L".into(), pelvis_i, centroid(&tl), normalize([0.0, 0.15, -front_sign]).unwrap_or(Y), 0.09, 45.0, 0.8, 0.55));
    }
    if !tr.is_empty() {
        soft.push(("buttock.R".into(), pelvis_i, centroid(&tr), normalize([0.0, 0.15, -front_sign]).unwrap_or(Y), 0.09, 45.0, 0.8, 0.55));
    }
    let mut soft_ids: Vec<u32> = vec![];
    for (name, parent_i, head, dir, len, _, _, _) in &soft {
        let skn = doc.scene.skeleton(sk_id).unwrap().clone();
        let parent_index = parent_index_of(&skn, skn.bones[*parent_i].id);
        let p_inv = mat4_inverse(&skn.world_rest_matrices()[parent_index.max(0) as usize]).expect("parent world is invertible");
        let local = mat4_mul(&p_inv, &Trs { t: *head, r: quat_from_to(Y, *dir), s: [1.0; 3] }.to_mat4());
        let (trs, _) = Trs::from_mat4(&local);
        let id = skn.next_bone_id();
        let bone = IrBone::new(id, parent_index, name.clone(), trs, *len);
        run_cmd(&mut doc, Cmd::AddBone { skeleton: sk_id, bone });
        soft_ids.push(id);
    }
    for (i, (_, _, _, _, _, stiffness, damping, mass)) in soft.iter().enumerate() {
        let c = IrConstraint {
            id: doc.scene.rig.next_constraint_id(),
            name: format!("{}_spring", soft[i].0),
            owner: BoneKey { skeleton: sk_id, bone: soft_ids[i] },
            enabled: true,
            influence: 1.0,
            kind: ConstraintKind::Spring { stiffness: *stiffness, damping: *damping, mass: *mass, gravity: default_gravity(), rotation_limit: Some(45f64.to_radians()), translation_limit: None },
            properties: Default::default(),
        };
        run_cmd(&mut doc, Cmd::AddConstraint { constraint: c, index: None });
    }
    println!("soft tissue bones: {:?}", soft.iter().map(|s| s.0.clone()).collect::<Vec<_>>());

    // Thigh jiggle bones (a little secondary motion), springs made light.
    let thigh_ids: Vec<u32> = sk
        .bones
        .iter()
        .filter(|b| {
            let n = b.name.to_lowercase();
            n.contains("thigh") || (n.contains("hip") && !n.contains("pelvis"))
        })
        .map(|b| b.id)
        .collect();
    println!("thigh bones: {thigh_ids:?}");
    for tid in &thigh_ids {
        let out = bw_core::rig_tools::add_jiggle_bone(&doc.scene, sk_id, *tid).unwrap_or_else(|e| panic!("jiggle {tid}: {e}"));
        doc.apply_tool(Ok(out), &[]).expect("apply jiggle bone");
    }
    let jiggles: Vec<IrConstraint> = doc.scene.rig.constraints.iter().filter(|c| c.name.ends_with("_jiggle_spring")).cloned().collect();
    for mut c in jiggles {
        c.influence = 0.35;
        run_cmd(&mut doc, Cmd::SetConstraint { constraint: c });
    }

    // 5. Rebind the body with automatic weights over the full skeleton
    //    (biped + face + soft tissue + jiggle bones).
    let sk = doc.scene.skeleton(sk_id).unwrap().clone();
    let plan = plan_bind(&doc.scene, body, sk_id).unwrap_or_else(|e| panic!("plan_bind: {}: {}", e.code, e.message));
    let input = AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: None };
    let w = auto_weights(&input, &AutoSettings::default(), &mut |_, _| true).expect("auto_weights");
    let cmd = plan.finish(w.weights).expect("plan.finish");
    run_cmd(&mut doc, cmd);
    println!("rebound body to {} bones", sk.bones.len());

    // 6. Transfer weights from the body to every other mesh (hair, clothes).
    for m in 0..doc.scene.meshes.len() as u32 {
        if m == body {
            continue;
        }
        match doc.transfer_weights(body, m, 0.5) {
            Ok(_) => println!("weights transferred to mesh {m} ('{}')", doc.scene.mesh(m).map(|x| x.name.clone()).unwrap_or_default()),
            Err(e) => println!("mesh {m}: transfer skipped ({e})"),
        }
    }

    // 7. Facial expression: 52 ARKit blend shapes from a face video
    //    (container-only MP4; deltas are deterministic), then bind the
    //    ARKit preset expressions by name.
    let summary = doc.generate_face_blendshapes(body, &synth_mp4(90)).expect("blendshapes");
    println!("{summary}");
    let report = doc.apply_expression_presets(PresetSet::Arkit).expect("expression presets");
    println!("expression presets: {}", report.summary());

    // 8. Dance: open the motion file and retarget its clip onto her rig.
    let motion = Document::open(&reg, dance).unwrap_or_else(|(e, _)| panic!("dance import: {e}"));
    println!("dance file: {} skeleton(s), {} clip(s)", motion.scene.skeletons.len(), motion.scene.animations.len());
    let req = RetargetRequest { clip: None, map: vec![], options: RetargetOptions { target_skeleton: 0, ..RetargetOptions::default() } };
    doc.retarget_from(&motion.scene, &req).expect("retarget");
    println!("clips now: {:?}", doc.scene.animations.iter().map(|c| c.name.clone()).collect::<Vec<_>>());

    // 9. Export: rigged, sprung, blend-shaped, dancing GLB.
    let glb_out = out.join("female_full_rig_dance.glb");
    doc.export(&reg, &glb_out, true).expect("export");
    println!("exported {}", glb_out.display());
}

fn parent_index_of(sk: &IrSkeleton, bone_id: u32) -> i32 {
    sk.index_of(bone_id).map(|i| i as i32).unwrap_or(-1)
}