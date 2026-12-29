//! Full-pipeline smoke harness (owner test, 2026-12-28): one GLB in, a
//! rigged + face-rigged + soft-tissue-sprung + dancing GLB out.
//!
//! Usage: cargo run -p bw_app_ui --release --example full_rig -- <model.glb> <out_dir> <dance.fbx>

use bw_app_ui::document::Document;
use bw_core::command::{BoneProps, Cmd};
use bw_core::retarget::RetargetRequest;
use bw_ir::*;
use bw_math::{Mat4, Trs, Vec3, mat4_inverse, mat4_mul, mat4_transform_point, normalize, quat_from_to};
use bw_plugin_host::Trust;
use bw_rig_engine::expression::PresetSet;
use bw_rig_engine::retarget::RetargetOptions;
use bw_skinning::{AutoSettings, auto_weights, plan_bind};
use bw_skinning::auto::AutoInput;
use bw_templates::{LandmarkPositions, ParamValues, Target, builtin, generate};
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
    // The meshes are region/material chunks of ONE character (each ~65k verts,
    // overlapping bboxes); the single largest chunk need not reach the feet.
    // Fit, landmarks and soft-tissue bands all use the union of every mesh, in
    // WORLD space: place_on_grid moves the mesh NODES, so raw vertex positions
    // are mesh-local and would build the skeleton a metre below the mesh.
    let all_pos: Vec<Vec3> = doc
        .scene
        .meshes
        .iter()
        .enumerate()
        .flat_map(|(mi, m)| {
            let world = doc
                .scene
                .nodes
                .iter()
                .find(|n| n.mesh == Some(mi as u32))
                .map(|n| bw_core::ops::node_world(&doc.scene, n.id))
                .unwrap_or(bw_math::IDENTITY);
            m.positions.iter().map(move |p| mat4_transform_point(&world, [p[0] as f64, p[1] as f64, p[2] as f64]))
        })
        .collect();
    let lo: Vec3 = [
        all_pos.iter().map(|p| p[0]).fold(f64::MAX, f64::min),
        all_pos.iter().map(|p| p[1]).fold(f64::MAX, f64::min),
        all_pos.iter().map(|p| p[2]).fold(f64::MAX, f64::min),
    ];
    let hi: Vec3 = [
        all_pos.iter().map(|p| p[0]).fold(f64::MIN, f64::max),
        all_pos.iter().map(|p| p[1]).fold(f64::MIN, f64::max),
        all_pos.iter().map(|p| p[2]).fold(f64::MIN, f64::max),
    ];
    let h = hi[1] - lo[1];
    println!("imported: {} meshes, body = '{}' ({} verts), union bbox {lo:?} .. {hi:?} (height {h:.3})", doc.scene.meshes.len(), body_name, body_pos.len());

    // 2. One-click humanoid auto-rig (biped template, fitted to the mesh).
    //    Landmarks from the mesh so the generated skeleton is built at her
    //    real proportions (template names, absolute world positions); the fit
    //    then only fine-tunes. k scales the 1.8 m template to her height.
    let lib = builtin();
    let tmpl = lib.find("anatomical").expect("anatomical template").clone();
    let k = h / 1.8;
    let cx = (lo[0] + hi[0]) / 2.0;
    let cz = (lo[2] + hi[2]) / 2.0;
    let tl = |tx: f64, ty: f64, tz: f64| -> Vec3 { [cx + tx * k, lo[1] + ty * k, cz + tz * k] };
    // Feet: the lowest 10 % of vertices, split left/right by the x median.
    let feet: Vec<Vec3> = all_pos.iter().cloned().filter(|p| p[1] <= lo[1] + 0.10 * h).collect();
    let mut fx: Vec<f64> = feet.iter().map(|p| p[0]).collect();
    let fx_med = if fx.is_empty() { cx } else { median(&mut fx) };
    let foot_l: Vec<Vec3> = feet.iter().cloned().filter(|p| p[0] < fx_med).collect();
    let foot_r: Vec<Vec3> = feet.iter().cloned().filter(|p| p[0] >= fx_med).collect();
    // Per-foot frame from the ACTUAL ground-band vertices: she faces -z, so
    // the heel is the max-z end and the toe the min-z end. The feet need not
    // be symmetric (stride stances put one foot far behind the other), so
    // each side gets its own ankle/ball/toe instead of mirrored offsets.
    let foot_frame = |cluster: &[Vec3]| -> ([f64; 3], [f64; 3], [f64; 3], [f64; 3]) {
        let ground: Vec<Vec3> = cluster.iter().cloned().filter(|p| p[1] <= lo[1] + 0.06 * h).collect();
        let src: &[Vec3] = if ground.is_empty() { cluster } else { &ground };
        let c = centroid(src);
        let heel_z = src.iter().map(|p| p[2]).fold(f64::MIN, f64::max);
        let toe_z = src.iter().map(|p| p[2]).fold(f64::MAX, f64::min);
        let len = (heel_z - toe_z).max(0.05);
        // Reverse-foot pivots from the anthropometric reference: the ankle
        // sits ~24 % of foot length forward of the heel at ~4 % of stature;
        // the ball at ~79 %; the toe just inside the tip. A flat foot: the
        // heel end sits low, not angled up like a heel. The heel pivot sits
        // at the very back of the foot (0 % of foot length) at floor level.
        (
            [c[0], lo[1] + 0.040 * h, heel_z - 0.24 * len],
            [c[0], lo[1] + 0.015 * h, heel_z - 0.79 * len],
            [c[0], lo[1] + 0.012 * h, toe_z + 0.015 * k],
            [c[0], lo[1], heel_z],
        )
    };
    // Place EVERY template landmark through the rigid map tl(), so the
    // Shepard displacement is a uniform shift and nothing is under-constrained
    // (an unplaced chest/head_base/ball/toe otherwise gets pulled around by
    // the T-pose arms and stretches the spine). Mirrors reflect automatically.
    let shoulder_y = tl(0.0, 1.42, 0.0)[1];
    let mut landmarks = LandmarkPositions::new();
    landmarks.insert("chest".into(), tl(0.0, 1.40, 0.0));
    landmarks.insert("head_top".into(), tl(0.0, 1.82, -0.02));
    // Anatomical spine landmarks: base of the skull down to the tailbone,
    // with the region boundaries (C7/T1, T12/L1, L5/S1) and the sacrum/coccyx
    // split points. Template proportions; tl() scales them to her height.
    landmarks.insert("skull_base".into(), tl(0.0, 1.60, 0.01));
    landmarks.insert("neck_base".into(), tl(0.0, 1.475, 0.012));
    landmarks.insert("mid_back".into(), tl(0.0, 1.182, 0.018));
    landmarks.insert("sacrum_top".into(), tl(0.0, 1.014, 0.02));
    landmarks.insert("sacrum_bottom".into(), tl(0.0, 0.9, 0.035));
    landmarks.insert("coccyx".into(), tl(0.0, 0.875, 0.048));
    landmarks.insert("jaw_back".into(), tl(0.0, 1.685, 0.015));
    landmarks.insert("jaw_front".into(), tl(0.0, 1.655, -0.125));
    landmarks.insert("hip".into(), tl(0.10, 0.92, 0.0));
    landmarks.insert("knee".into(), tl(0.11, 0.50, -0.03));
    // T-pose arms: elbow/wrist/hand at shoulder height, spread in x.
    landmarks.insert("shoulder".into(), tl(0.20, 1.42, 0.0));
    landmarks.insert("elbow".into(), [cx + 0.46 * k, shoulder_y, cz + 0.03 * k]);
    landmarks.insert("wrist".into(), [cx + 0.70 * k, shoulder_y, cz - 0.02 * k]);
    landmarks.insert("hand_tip".into(), [cx + 0.78 * k, shoulder_y, cz - 0.03 * k]);
    // Feet from the mesh: per-side ankle/ball/toe from each foot's own ground
    // band. The template mirrors "ankle"/"ball"/"toe" onto .L (the +x side,
    // where hip.L/knee live) and the "_r" landmarks onto .R, so the primary
    // landmarks come from the +x cluster and the _r overrides from the -x one.
    if !foot_r.is_empty() {
        let (ankle, ball, toe, heel) = foot_frame(&foot_r);
        landmarks.insert("ankle".into(), ankle);
        landmarks.insert("ball".into(), ball);
        landmarks.insert("toe".into(), toe);
        landmarks.insert("heel".into(), heel);
    }
    if !foot_l.is_empty() {
        let (ankle, ball, toe, heel) = foot_frame(&foot_l);
        landmarks.insert("ankle_r".into(), ankle);
        landmarks.insert("ball_r".into(), ball);
        landmarks.insert("toe_r".into(), toe);
        landmarks.insert("heel_r".into(), heel);
    }
    println!("landmarks (k={k:.3}): {:?}", landmarks.iter().map(|(n, p)| (n.clone(), [p[0], p[1], p[2]])).collect::<Vec<_>>());
    // Generate the skeleton at the landmark positions and bind directly.
    // fit_skeleton is skipped on purpose: it rescales the joint-HEADS extent
    // to the full mesh extent (~1.2x over-stretch) and re-anchors, which
    // double-transforms the landmark placement and mangles the legs. The
    // landmarks already put the skeleton at her real proportions.
    let mut params = ParamValues::new();
    params.set("fingers", true); // the template's optional digit module (3 bones per finger)
    let g = generate(&doc.scene, &tmpl, &params, &landmarks, Target::NewSkeleton { name: tmpl.id.clone() })
        .unwrap_or_else(|e| panic!("generate: {e}"));
    let sk_id = g.skeleton;
    let rig_bones = g.created.clone();
    run_cmd(&mut doc, g.cmd.clone());
    // Per-finger phalangeal ratios from the anthropometric reference
    // (bonewrite_skeleton_proportions.md 3.3): thumb 58.8/41.2 (its distal
    // share split over the 3-bone chain), index 51.7/28.1/20.2, middle
    // 50.9/30.1/18.9, ring 49.9/29.8/20.3, pinky 49.1/27.9/23.0 (a
    // proportionally larger tip). Whole digits scale relative to the middle
    // finger; the pinky is ~75 % of it.
    {
        let ratios: [(f64, [f64; 3]); 5] = [
            (0.72, [0.588, 0.247, 0.165]),
            (0.90, [0.517, 0.281, 0.202]),
            (1.00, [0.509, 0.301, 0.189]),
            (0.93, [0.499, 0.298, 0.203]),
            (0.75, [0.491, 0.279, 0.230]),
        ];
        let skn = doc.scene.skeleton(sk_id).unwrap().clone();
        let bworld = skn.world_rest_matrices();
        let mut edits: Vec<(u32, usize, Trs, f64)> = vec![]; // bone_id, bone_index, rest_local, length
        for (d, (rel, ph)) in ratios.iter().enumerate() {
            for side in [".L", ".R"] {
                let prefix = format!("finger{}_", d + 1);
                let mut chain: Vec<usize> = (0..skn.bones.len())
                    .filter(|&i| {
                        let n = &skn.bones[i].name;
                        n.starts_with(&prefix) && n.ends_with(side)
                    })
                    .collect();
                if chain.is_empty() {
                    continue;
                }
                chain.sort_by_key(|&i| skn.bones[i].name.clone());
                let head0 = {
                    let w = &bworld[chain[0]];
                    [w[12], w[13], w[14]]
                };
                let last = *chain.last().unwrap();
                let tail_last = {
                    let w = &bworld[last];
                    let l = skn.bones[last].length;
                    [w[12] + w[4] * l, w[13] + w[5] * l, w[14] + w[6] * l]
                };
                let dir = normalize([tail_last[0] - head0[0], tail_last[1] - head0[1], tail_last[2] - head0[2]]).unwrap_or(Y);
                let total: f64 = chain.iter().map(|&i| skn.bones[i].length).sum();
                let new_total = total * rel;
                let n_seg = chain.len();
                let mut head = head0;
                let mut parent_world = bworld[skn.bones[chain[0]].parent_index.max(0) as usize];
                for (s, &bi) in chain.iter().enumerate() {
                    let frac = if n_seg == 3 { ph[s] } else { 1.0 / n_seg as f64 };
                    let len = new_total * frac;
                    let rot = quat_from_to(Y, dir);
                    let local = mat4_mul(
                        &mat4_inverse(&parent_world).expect("parent world invertible"),
                        &Trs { t: head, r: rot, s: [1.0; 3] }.to_mat4(),
                    );
                    let (trs, _) = Trs::from_mat4(&local);
                    edits.push((skn.bones[bi].id, bi, trs, len));
                    parent_world = Trs { t: head, r: rot, s: [1.0; 3] }.to_mat4();
                    head = [head[0] + dir[0] * len, head[1] + dir[1] * len, head[2] + dir[2] * len];
                }
            }
        }
        for (bone_id, bi, trs, len) in &edits {
            run_cmd(&mut doc, Cmd::SetBoneLocals { skeleton: sk_id, bone_id: *bone_id, rest_local: *trs, bind_local: *trs });
            let mut props = BoneProps::of(&skn.bones[*bi]);
            props.length = *len;
            run_cmd(&mut doc, Cmd::SetBoneProps { skeleton: sk_id, bone_id: *bone_id, props });
        }
        println!("fingers rescaled to phalangeal ratios: {} bones", edits.len());
    }
    let plan0 = plan_bind(&doc.scene, body, sk_id).unwrap_or_else(|e| panic!("plan_bind: {}: {}", e.code, e.message));
    let sk0 = doc.scene.skeleton(sk_id).unwrap().clone();
    let input0 = AutoInput { positions: &plan0.positions, indices: &plan0.indices, skeleton: &sk0, existing: None };
    let w0 = auto_weights(&input0, &AutoSettings::default(), &mut |_, _| true).expect("auto_weights");
    run_cmd(&mut doc, plan0.finish(w0.weights).expect("plan.finish"));
    // One pure-IK blend entry per two-bone IK chain.
    let mut ik_fk = 0usize;
    let chains: Vec<IrConstraint> = doc
        .scene
        .rig
        .constraints
        .iter()
        .filter(|c| c.owner.skeleton == sk_id && matches!(c.kind, ConstraintKind::TwoBoneIk { .. }))
        .cloned()
        .collect();
    for c in &chains {
        let sk = doc.scene.skeleton(sk_id).unwrap().clone();
        let lower = sk.index_of(c.owner.bone).expect("ik owner bone");
        let upper_id = sk.bones[sk.bones[lower].parent_index.max(0) as usize].id;
        let lower_id = sk.bones[lower].id;
        run_cmd(&mut doc, Cmd::SetIkFk { upper: BoneKey { skeleton: sk_id, bone: upper_id }, lower: BoneKey { skeleton: sk_id, bone: lower_id }, blend: Some(1.0) });
        ik_fk += 1;
    }
    println!("auto-rig: {} bones, {} IK/FK blends", rig_bones.len(), ik_fk);
    dump_bones(&doc, sk_id, "auto-rig + IK/FK");
    for n in &doc.notes {
        println!("  note: {n}");
    }
    // Arm elevation of every arm bone: 0 deg = T-pose, negative = A-pose.
    {
        let skn = doc.scene.skeleton(sk_id).unwrap();
        let w = skn.world_rest_matrices();
        for (i, b) in skn.bones.iter().enumerate() {
            if !b.name.contains("arm") && !b.name.contains("forearm") && !b.name.contains("clavicle") {
                continue;
            }
            let m = &w[i];
            let head = [m[12], m[13], m[14]];
            let tail = [m[12] + m[4] * b.length, m[13] + m[5] * b.length, m[14] + m[6] * b.length];
            let dir = normalize([tail[0] - head[0], tail[1] - head[1], tail[2] - head[2]]).unwrap_or(Y);
            println!("  arm {} elevation {:.1} deg (head {head:?})", b.name, dir[1].asin().to_degrees());
        }
    }
    let sk = doc.scene.skeleton(sk_id).unwrap().clone();
    for b in &sk.bones {
        println!("  bone {} '{}' parent_idx={}", b.id, b.name, b.parent_index);
    }
    let head_i = find_bone(&sk, &["head"]).expect("no head bone");
    // The breast band sits at ~70-84 % of stature: the mid-thoracic vertebrae
    // (T3/T4) carry it. The buttock bones hang from the sacrum (the pelvis of
    // the top-down anatomical spine, whose root is C1 at the skull base).
    let chest_i = sk
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            let n = b.name.to_lowercase();
            n.starts_with('t') && n.len() <= 3
        })
        .map(|(i, _)| i)
        .nth(2)
        .or_else(|| {
            sk.bones
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    let n = b.name.to_lowercase();
                    n.contains("spine") || n.contains("chest")
                })
                .map(|(i, _)| i)
                .last()
        })
        .expect("no thoracic/chest bone");
    let pelvis_i = find_bone(&sk, &["sacrum"])
        .or_else(|| find_bone(&sk, &["s1"]))
        .unwrap_or_else(|| sk.bones.iter().position(|b| b.parent_index < 0).expect("no sacrum/root bone"));

    // 3. Face auto-rig on its own skeleton, then transplant the five face
    //    bones into the biped (the mesh can only carry one skin).
    let face_n = doc.auto_rig_face(body).unwrap_or_else(|e| panic!("auto-rig face: {e}"));
    println!("auto-rig face: {face_n} bones");
    let fsk_id = doc.scene.skeletons.last().unwrap().id;
    let fsk = doc.scene.skeleton(fsk_id).unwrap().clone();
    let fworld = fsk.world_rest_matrices();
    let bworld = doc.scene.skeleton(sk_id).unwrap().world_rest_matrices();
    let chest_world = bworld[chest_i];
    let head_idx = head_i as i32;
    // The face rig anchors on the whole-body chunk's bbox top (~1.89), far above
    // the biped's head (~0.74..0.97). Re-anchor to head_01 and scale the spread
    // to the head bone's length so the features sit on the actual head.
    let fh = head_i;
    let fm = fworld[0]; // the face rig's own head joint sits at its bbox top
    let face_anchor = [fm[12], fm[13], fm[14]];
    let bh = &bworld[fh];
    let b_len = sk.bones[fh].length;
    // Anchor the face rig's head joint (its bbox top) onto the top of the
    // biped's head (head_01's tail) and scale the feature spread to the head.
    let face_anchor_world = [bh[12], bh[13] + bh[5] * b_len, bh[14]];
    let fs = b_len * 0.85 / 0.459; // face rig spread is 0.459 below its head joint
    let head_world = bworld[head_i];
    let mut jaw_world: Option<Mat4> = None;
    let mut next_id = doc.scene.skeleton(sk_id).unwrap().next_bone_id();
    let mut face_map: Vec<(String, u32, i32, Vec3, Vec3, f64)> = vec![]; // name, id, parent_index, head, dir, length
    let mut jaw_idx: Option<i32> = None;
    let mut idx_base = doc.scene.skeleton(sk_id).unwrap().bones.len() as i32;
    for (i, fb) in fsk.bones.iter().enumerate() {
        if fb.name == "head" {
            continue; // the biped already has a head bone
        }
        let world = fworld[i];
        let rel = [world[12] - face_anchor[0], world[13] - face_anchor[1], world[14] - face_anchor[2]];
        let head = [face_anchor_world[0] + rel[0] * fs, face_anchor_world[1] + rel[1] * fs, face_anchor_world[2] + rel[2] * fs];
        let dir = normalize([head[0] - chest_world[12], head[1] - chest_world[13], head[2] - chest_world[14]]).unwrap_or(Y);
        // Local transform against the bone's ACTUAL parent world, so the
        // world head lands exactly on `head` (chest_inv previously added a
        // stray head_world*chest_inv transform; mouth got it twice).
        let parent_index = match fb.name.as_str() {
            "jaw" => {
                jaw_idx = Some(idx_base);
                head_idx
            }
            "mouth" => jaw_idx.unwrap_or(head_idx),
            _ => head_idx,
        };
        let parent_world = if fb.name == "mouth" { jaw_world.unwrap_or(head_world) } else { head_world };
        let pw_inv = mat4_inverse(&parent_world).expect("parent world is invertible");
        let local = mat4_mul(&pw_inv, &Trs { t: head, r: quat_from_to(Y, dir), s: [1.0; 3] }.to_mat4());
        let (trs, _) = Trs::from_mat4(&local);
        let len = 0.06;
        let bone = IrBone::new(next_id, parent_index, fb.name.clone(), trs, len);
        run_cmd(&mut doc, Cmd::AddBone { skeleton: sk_id, bone });
        if fb.name == "jaw" {
            jaw_world = Some(Trs { t: head, r: quat_from_to(Y, dir), s: [1.0; 3] }.to_mat4());
        }
        face_map.push((fb.name.clone(), next_id, parent_index, head, dir, len));
        next_id += 1;
        idx_base += 1;
    }
    run_cmd(&mut doc, Cmd::RemoveSkeleton { id: fsk_id });
    println!("face bones transplanted into the biped: {:?}", face_map.iter().map(|m| m.0.clone()).collect::<Vec<_>>());
    dump_bones(&doc, sk_id, "face transplant");

    // 4. Soft tissue: breast bones on the chest, buttock bones on the
    //    pelvis (placed from the mesh itself), each with a spring; plus a
    //    light jiggle bone on each thigh.
    // Bands over the union of all meshes (cx/cz/lo/hi/h are the union, from
    // the landmark block). Chest sits at ~70-84 % of a standing figure's
    // height, buttocks at ~40-56 %.
    let pts = all_pos.clone();
    let zmid = {
        let mut v: Vec<f64> = pts.iter().map(|p| p[2]).collect();
        median(&mut v)
    };
    let band = |y0: f64, y1: f64| -> Vec<Vec3> {
        pts.iter().cloned().filter(|p| p[1] >= lo[1] + y0 * h && p[1] <= lo[1] + y1 * h).collect()
    };
    let breast_band = band(0.70, 0.84);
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
    dump_bones(&doc, sk_id, "soft tissue + jiggle");

    // 5. Rebind the body with automatic weights over the full skeleton
    //    (biped + face + soft tissue + jiggle bones).
    let sk = doc.scene.skeleton(sk_id).unwrap().clone();
    let plan = plan_bind(&doc.scene, body, sk_id).unwrap_or_else(|e| panic!("plan_bind: {}: {}", e.code, e.message));
    let input = AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: None };
    let w = auto_weights(&input, &AutoSettings::default(), &mut |_, _| true).expect("auto_weights");
    let cmd = plan.finish(w.weights).expect("plan.finish");
    run_cmd(&mut doc, cmd);
    println!("rebound body to {} bones", sk.bones.len());
    dump_bones(&doc, sk_id, "rebound");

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
    // Bake the springs into every clip so the jiggle is part of the exported
    // animation (the bake keys the spring bones and removes the constraints).
    let bakes = bw_dynamics::bake_springs(&mut doc.scene, 30.0).expect("bake springs");
    for (b, name) in bakes.iter().zip(doc.scene.animations.iter().map(|c| c.name.clone())) {
        println!("baked springs into '{name}': {} bones, {} keys (looped {})", b.bones, b.keys, b.looped);
    }
    dump_bones(&doc, sk_id, "retarget");

    // 9. Export: rigged, sprung, blend-shaped, dancing GLB.
    let glb_out = out.join("female_full_rig_dance.glb");
    doc.export(&reg, &glb_out, true).expect("export");
    println!("exported {}", glb_out.display());
}

fn parent_index_of(sk: &IrSkeleton, bone_id: u32) -> i32 {
    sk.index_of(bone_id).map(|i| i as i32).unwrap_or(-1)
}

/// Dump every bone's head/tail (GLB coords) to bisect which stage moves them.
fn dump_bones(doc: &Document, sk_id: u32, label: &str) {
    let sk = doc.scene.skeleton(sk_id).unwrap();
    let w = sk.world_rest_matrices();
    println!("--- bones after {label} ---");
    for (i, b) in sk.bones.iter().enumerate() {
        let m = &w[i];
        let head = [m[12], m[13], m[14]];
        let tail = [head[0] + m[4] * b.length, head[1] + m[5] * b.length, head[2] + m[6] * b.length];
        println!("  {:<16} head=({:7.3},{:7.3},{:7.3}) tail=({:7.3},{:7.3},{:7.3}) len={:.3}", b.name, head[0], head[1], head[2], tail[0], tail[1], tail[2], b.length);
    }
}