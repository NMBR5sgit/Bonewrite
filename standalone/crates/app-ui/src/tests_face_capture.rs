//! Feature 19: facial blendshapes from face video (Workflows > Expressions):
//! the document command behind the button and the panel's entry point.

use crate::document::Document;
use crate::studio::{Studio, Tab};
use crate::tests::registry;
use bw_ir::IrMesh;
use eframe::egui;

fn box_(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(ty);
    v.extend_from_slice(payload);
    v
}

/// A minimal MP4: ftyp + moov(mvhd + trak(mdia(minf(stbl(stsz))))).
fn mp4(frames: u32, timescale: u32, duration: u32) -> Vec<u8> {
    let mut mvhd = vec![0u8; 4];
    mvhd.extend_from_slice(&[0u8; 8]);
    mvhd.extend_from_slice(&timescale.to_be_bytes());
    mvhd.extend_from_slice(&duration.to_be_bytes());
    mvhd.resize(mvhd.len() + 80, 0);
    let mut stsz = [0u8; 4].to_vec();
    stsz.extend_from_slice(&0u32.to_be_bytes());
    stsz.extend_from_slice(&frames.to_be_bytes());
    let stbl = box_(b"stbl", &box_(b"stsz", &stsz));
    let minf = box_(b"minf", &stbl);
    let mdia = box_(b"mdia", &minf);
    let trak = box_(b"trak", &mdia);
    let mvhd_box = box_(b"mvhd", &mvhd);
    let moov = box_(b"moov", &[mvhd_box.as_slice(), trak.as_slice()].concat());
    let mut v = box_(b"ftyp", b"isom");
    v.extend(moov);
    v
}

fn face_doc() -> Document {
    let mut d = Document::default();
    let positions: Vec<[f32; 3]> = (0..8u32).map(|i| [(i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32]).collect();
    d.scene.meshes.push(IrMesh { id: 0, name: "face".into(), positions, indices: vec![0, 1, 2], ..Default::default() });
    d
}

fn accesskit_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn run_events(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 2400.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn settle(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_events(s, ctx, Vec::new());
    run_events(s, ctx, Vec::new())
}

fn click(s: &mut Studio, ctx: &egui::Context, pos: egui::Pos2) {
    run_events(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_events(s, ctx, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
    run_events(s, ctx, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]);
}

#[test]
fn generating_face_blendshapes_is_one_undo_step_with_52_shapes_and_a_clip() {
    let mut d = face_doc();
    let steps = d.history.undo_labels().len();
    let summary = d.generate_face_blendshapes(0, &mp4(60, 30, 60)).unwrap();
    assert!(summary.contains("60 frames"), "{summary}");
    assert!(summary.contains("52 ARKit blend shape(s) added"), "{summary}");
    assert_eq!(d.scene.meshes[0].blend_shapes.len(), 52);
    assert!(d.scene.meshes[0].blend_shapes.iter().all(|b| b.position_deltas.len() == 8 && b.default_weight == 0.0));
    assert_eq!(d.scene.animations.len(), 1);
    let clip = &d.scene.animations[0];
    assert_eq!(clip.name, "face_capture");
    assert_eq!(clip.channels.len(), 1);
    assert_eq!(clip.channels[0].times.len(), 60);
    assert_eq!(clip.channels[0].values.len(), 60 * 52);
    assert_eq!(d.history.undo_labels().len(), steps + 1, "one undo step");
    assert_eq!(d.history.undo_labels().last().copied(), Some("Generate face blendshapes from face_capture"));

    // Running it again keeps the shapes and adds a differently named clip.
    d.generate_face_blendshapes(0, &mp4(60, 30, 60)).unwrap();
    assert_eq!(d.scene.meshes[0].blend_shapes.len(), 52, "the shapes already exist");
    assert_eq!(d.scene.animations.len(), 2);
    assert_ne!(d.scene.animations[0].name, d.scene.animations[1].name);

    // One undo removes the last run only.
    d.undo().unwrap();
    assert_eq!(d.scene.animations.len(), 1);
}

#[test]
fn an_existing_shape_is_kept_and_a_bad_video_changes_nothing() {
    let mut d = face_doc();
    d.scene.meshes[0].blend_shapes.push(bw_ir::IrBlendShape { name: "jawOpen".into(), position_deltas: vec![[0.0, -1.0, 0.0]; 8], normal_deltas: None, default_weight: 0.0 });
    let summary = d.generate_face_blendshapes(0, &mp4(30, 30, 30)).unwrap();
    assert!(summary.contains("51 ARKit blend shape(s) added"), "{summary}");
    assert_eq!(d.scene.meshes[0].blend_shapes.len(), 52);

    let mut d2 = face_doc();
    let err = d2.generate_face_blendshapes(0, b"definitely not a video").unwrap_err();
    assert!(err.contains("not an MP4"), "{err}");
    assert!(d2.scene.animations.is_empty() && d2.scene.meshes[0].blend_shapes.is_empty() && d2.history.undo_labels().is_empty());
}

/// A mono 16-bit PCM WAV: silence, a loud burst, silence.
fn wav_16bit(seconds: f64, rate: u32) -> Vec<u8> {
    let n = (seconds * rate as f64) as usize;
    let mut data = Vec::new();
    for i in 0..n {
        let v: i16 = if i > n / 4 && i < n / 2 { (i % 97) as i16 * 300 } else { 0 };
        data.extend_from_slice(&v.to_le_bytes());
    }
    let mut v = b"RIFF".to_vec();
    v.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&data);
    v
}

#[test]
fn lip_sync_from_audio_adds_mouth_shapes_and_one_clip() {
    let mut d = face_doc();
    let steps = d.history.undo_labels().len();
    let summary = d.lip_sync_from_audio(0, &wav_16bit(1.0, 8000)).unwrap();
    assert!(summary.contains("30 frames"), "{summary}");
    let mouth = bw_rig_engine::expression::ARKIT_BLENDSHAPES.iter().filter(|n| n.starts_with("mouth") || n.starts_with("jaw")).count();
    assert_eq!(d.scene.meshes[0].blend_shapes.len(), mouth, "only the mouth and jaw shapes");
    assert_eq!(d.scene.animations.len(), 1);
    assert_eq!(d.scene.animations[0].name, "lip_sync");
    assert_eq!(d.scene.animations[0].channels[0].times.len(), 30);
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    assert_eq!(d.history.undo_labels().last().copied(), Some("Lip sync from lip_sync"));

    // A second run keeps a unique name; a bad file changes nothing.
    d.lip_sync_from_audio(0, &wav_16bit(1.0, 8000)).unwrap();
    assert_eq!(d.scene.animations.len(), 2);
    assert_ne!(d.scene.animations[0].name, d.scene.animations[1].name);
    let mut d2 = face_doc();
    assert!(d2.lip_sync_from_audio(0, b"junk").unwrap_err().contains("not an audio file"));
    assert!(d2.scene.animations.is_empty() && d2.scene.meshes[0].blend_shapes.is_empty() && d2.history.undo_labels().is_empty());
}

#[test]
fn lip_sync_visemes_adds_15_shapes_and_one_clip() {
    let mut d = face_doc();
    let steps = d.history.undo_labels().len();
    let summary = d.lip_sync_visemes(0, &wav_16bit(1.0, 8000)).unwrap();
    assert!(summary.contains("15 viseme shape(s) added"), "{summary}");
    assert_eq!(d.scene.meshes[0].blend_shapes.len(), 15);
    assert!(d.scene.meshes[0].blend_shapes.iter().all(|b| bw_rig_engine::lip_sync::VISEMES.contains(&b.name.as_str())));
    assert_eq!(d.scene.animations.len(), 1);
    assert_eq!(d.scene.animations[0].name, "lip_sync_visemes");
    assert_eq!(d.scene.animations[0].channels[0].values.len(), 30 * 15);
    assert_eq!(d.scene.animations[0].channels[0].times.len(), 30);
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    assert_eq!(d.history.undo_labels().last().copied(), Some("Lip sync visemes from lip_sync_visemes"));
}

#[test]
fn auto_rig_face_creates_five_bound_bones_in_one_undo_step() {
    let mut d = face_doc();
    let steps = d.history.undo_labels().len();
    let n = d.auto_rig_face(0).unwrap();
    assert_eq!(n, 5);
    assert_eq!(d.scene.skeletons.len(), 1);
    let sk = &d.scene.skeletons[0];
    assert_eq!(sk.name, "Face rig");
    assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["head", "jaw", "eye_left", "eye_right", "mouth"]);
    let skin = d.scene.meshes[0].skin.as_ref().expect("the mesh is bound");
    assert_eq!(skin.influences_per_vertex.len(), 8);
    assert!(skin.influences_per_vertex.iter().all(|w| !w.is_empty()), "every vertex has a bone");
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    assert_eq!(d.history.undo_labels().last().copied(), Some("auto-rig face"));
}

#[test]
fn the_workflows_panel_offers_face_blendshape_generation() {
    let mut s = Studio::new(registry());
    s.doc = face_doc();
    s.open_tab(Tab::Workflows);
    let ctx = accesskit_ctx();
    let mut out = settle(&mut s, &ctx);
    // The Expressions section is collapsed by default; open it.
    let (_, n) = nodes(&out).iter().find(|(_, n)| n.label() == Some("Expressions")).expect("Expressions header");
    let b = n.bounds().expect("bounds");
    let header = egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32));
    click(&mut s, &ctx, header.center());
    out = settle(&mut s, &ctx);
    let l = labels(&out);
    assert!(l.iter().any(|x| x == "Generate face blendshapes"), "{l:?}");
    assert!(l.iter().any(|x| x == "Lip sync from audio"), "{l:?}");
    assert!(l.iter().any(|x| x == "Lip sync (15 visemes)"), "{l:?}");
    assert!(l.iter().any(|x| x == "Face rig (bones)"), "{l:?}");
    assert!(l.iter().any(|x| x == "ARKit 52"), "{l:?}");
}