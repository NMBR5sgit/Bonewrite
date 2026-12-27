//! Viewport GPU regressions: a document opened during a frame (File > Open,
//! Ctrl+O, drag and drop) must be drawn. Renders Studio's own viewport
//! offscreen through a real `RenderState` and counts covered pixels.
//!
//! `BW_VIEW_MODELS` (`;`-separated paths) adds the owner's models to
//! [`owner_models_render`]; `BW_VIEW_PNG` is a folder for the images.

use crate::studio::Studio;
use crate::tests::registry;
use eframe::egui;
use eframe::egui_wgpu::{self, RenderState, wgpu};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// GPU tests take turns (see `bw_render`'s tests).
pub(crate) fn gpu_lock() -> std::sync::MutexGuard<'static, ()> {
    static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GPU.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn render_state() -> Option<RenderState> {
    // No debug labels: old Mesa lavapipe (the CI container) advertises
    // VK_EXT_debug_utils but cannot load its command functions, and wgpu-hal
    // panics on the first labelled render pass.
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.flags.remove(wgpu::InstanceFlags::DEBUG);
    let instance = wgpu::Instance::new(desc);
    let adapter = [false, true].into_iter().find_map(|fallback| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { force_fallback_adapter: fallback, ..Default::default() })).ok()
    });
    let Some(adapter) = adapter else {
        eprintln!("SKIPPED: no wgpu adapter available");
        return None;
    };
    let (device, queue) = match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() }))
    {
        Ok(dq) => dq,
        Err(e) => {
            eprintln!("SKIPPED: no wgpu device: {e}");
            return None;
        }
    };
    eprintln!("viewport GPU test adapter: {:?}", adapter.get_info().name);
    let target_format = wgpu::TextureFormat::Rgba8Unorm;
    let renderer = egui_wgpu::Renderer::new(&device, target_format, egui_wgpu::RendererOptions::default());
    Some(RenderState {
        adapter,
        available_adapters: Vec::new(),
        instance,
        device,
        queue,
        target_format,
        renderer: Arc::new(egui::mutex::RwLock::new(renderer)),
    })
}

/// A file dropped on the window, as egui-winit hands it over.
#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn input(dropped: Vec<PathBuf>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
        dropped_files: dropped.into_iter().map(|p| Arc::new(Dropped(p)) as egui::DroppedFileHandle).collect(),
        ..Default::default()
    }
}

/// One Studio frame with the GPU viewport.
fn frame(s: &mut Studio, ctx: &egui::Context, rs: &RenderState, dropped: Vec<PathBuf>) {
    let mut out = ctx.run_ui(input(dropped), |ui| s.show(ui, Some(rs)));
    out.textures_delta.clear();
}

thread_local! {
    /// Draw the template landmark markers (owner-view images only).
    static LANDMARKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn studio() -> Studio {
    let mut s = Studio::new(registry());
    // Template landmark markers are drawn whatever is loaded; count only
    // the grid and the meshes.
    s.workflow.show_landmarks = LANDMARKS.get();
    s
}

/// Pixels that differ from the viewport's clear colour.
fn covered(px: &[u8]) -> usize {
    // Clear colour [0.06, 0.065, 0.075] linear in an sRGB target.
    let clear = [69i32, 72, 77];
    px.as_chunks::<4>().0.iter().filter(|p| (0..3).any(|c| (i32::from(p[c]) - clear[c]).abs() > 8)).count()
}

fn save(px: &[u8], w: u32, h: u32, name: &str) {
    let Some(dir) = std::env::var_os("BW_VIEW_PNG") else { return };
    let path = Path::new(&dir).join(format!("{name}.png"));
    match image::RgbaImage::from_raw(w, h, px.to_vec()) {
        Some(img) => match img.save(&path) {
            Ok(()) => eprintln!("wrote {}", path.display()),
            Err(e) => eprintln!("could not write {}: {e}", path.display()),
        },
        None => eprintln!("bad image size for {name}"),
    }
}

const PX: [u32; 2] = [640, 400];

/// How the document arrives.
#[derive(Debug, Clone, Copy)]
enum Path_ {
    /// Before the first frame (`bonewrite-studio FILE`).
    Startup,
    /// Inside a frame after the scene was evaluated, before the viewport
    /// draws: what File > Open and Ctrl+O do (the menu and shortcuts run
    /// between `evaluate()` and `dock_ui()` in `Studio::show`).
    MidFrame,
    /// Dropped on the window (`RawInput::dropped_files`).
    Drop,
}

/// (covered pixels of the empty scene, covered pixels with the model,
/// image) after a few frames.
fn render_after_open(rs: &RenderState, model: &Path, how: Path_, name: &str) -> (usize, usize, Vec<u8>) {
    let ctx = egui::Context::default();
    let mut s = studio();
    frame(&mut s, &ctx, rs, Vec::new());
    let empty = covered(&s.viewport_pixels(rs).expect("viewport rendered"));
    match how {
        Path_::Startup => {
            let mut fresh = studio();
            assert!(fresh.open_path(model), "{}", fresh.status);
            s = fresh;
        }
        Path_::MidFrame => {
            assert!(s.open_path(model), "{}", s.status);
            s.render_viewport_pixels(rs, PX).expect("viewport rendered");
        }
        Path_::Drop => frame(&mut s, &ctx, rs, vec![model.to_path_buf()]),
    }
    for _ in 0..3 {
        frame(&mut s, &ctx, rs, Vec::new());
    }
    let px = s.render_viewport_pixels(rs, PX).expect("viewport rendered");
    let n = covered(&px);
    eprintln!("{name}: {how:?}: title {:?}, {} meshes, empty {empty} px, loaded {n} px of {}", s.doc.title(), s.doc.scene.meshes.len(), PX[0] * PX[1]);
    let m = s.workflow.landmark_markers();
    eprintln!(
        "  bounds {:?}, camera target {} distance {}, template size {}, {} landmark markers: {:?}",
        s.view.bounds(),
        s.camera.target,
        s.camera.distance,
        s.workflow.template_size(),
        m.len(),
        m.iter().map(|(n, p, _)| format!("{n}@{:.2},{:.2},{:.2}", p[0], p[1], p[2])).collect::<Vec<_>>()
    );
    let tag = if LANDMARKS.get() { "_landmarks" } else { "" };
    save(&px, PX[0], PX[1], &format!("{name}_{how:?}{tag}"));
    (empty, n, px)
}

/// A fixture with meshes (every fixture GLB has some).
fn mesh_fixture() -> PathBuf {
    crate::tests::rigged_fixture()
}

#[test]
fn a_document_opened_mid_frame_or_dropped_is_drawn() {
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    let model = mesh_fixture();
    // Start-up opening draws the model (the path that always worked); the
    // same document opened inside a frame or dropped must look the same:
    // same framing, grid and meshes.
    let (empty, startup, reference) = render_after_open(&rs, &model, Path_::Startup, "fixture");
    for how in [Path_::MidFrame, Path_::Drop] {
        let (_, n, px) = render_after_open(&rs, &model, how, "fixture");
        let differing = px.as_chunks::<4>().0.iter().zip(reference.as_chunks::<4>().0).filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > 8)).count();
        assert!(
            differing * 100 <= px.len() / 4,
            "{how:?}: the view differs from the start-up view in {differing} pixels ({n} px covered vs {startup} at start-up, empty scene {empty})"
        );
    }
}

#[test]
fn deleting_a_mesh_node_and_undoing_it_redraws_without_panicking() {
    // The GPU mesh handles were rebuilt only for a new document, so an
    // edit that removed a mesh (Delete on a mesh node, Merge meshes, or
    // their undo) left one handle too many and the vertex update indexed
    // past the scene's meshes ("index out of bounds: the len is 29 but the
    // index is 29", studio.rs, 1.2.0).
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    let mut s = studio();
    assert!(s.open_path(&mesh_fixture()), "{}", s.status);
    let before = covered(&s.render_viewport_pixels(&rs, PX).expect("viewport rendered"));
    let meshes = s.doc.scene.meshes.len();
    assert!(meshes >= 1 && before > 0);
    // The node of the first mesh: deleting it shifts every later mesh down
    // one slot as well as shortening the list.
    let first = s.doc.scene.meshes[0].id;
    let node = s.doc.scene.nodes.iter().find(|n| n.mesh == Some(first)).map(|n| n.id).expect("a mesh node");
    s.doc.delete_node(node).unwrap();
    assert_eq!(s.doc.scene.meshes.len(), meshes - 1);
    s.render_viewport_pixels(&rs, PX).expect("viewport rendered after the delete");
    assert!(s.doc.undo().unwrap());
    assert_eq!(s.doc.scene.meshes.len(), meshes);
    let undone = covered(&s.render_viewport_pixels(&rs, PX).expect("viewport rendered after the undo"));
    assert_eq!(undone, before, "the undone scene draws as before");
    assert!(s.doc.redo().unwrap());
    s.render_viewport_pixels(&rs, PX).expect("viewport rendered after the redo");
}

#[test]
fn owner_models_render() {
    let Some(list) = std::env::var_os("BW_VIEW_MODELS") else { return };
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    for p in std::env::split_paths(&list) {
        let name = p.file_stem().map_or_else(|| "model".into(), |s| s.to_string_lossy().replace(' ', "_"));
        for landmarks in [false, true] {
            LANDMARKS.set(landmarks);
            for how in [Path_::Startup, Path_::MidFrame, Path_::Drop] {
                render_after_open(&rs, &p, how, &name);
            }
        }
        LANDMARKS.set(false);
    }
}
