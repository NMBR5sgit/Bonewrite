//! Headless GPU tests: render offscreen and inspect pixels. A software
//! fallback adapter (WARP on Windows, lavapipe on Linux) is used when no
//! hardware GPU is available. With no adapter at all, the GPU checks are
//! reported as skipped rather than failing.

use super::*;
use glam::{Mat4, Vec2, Vec3};

/// GPU tests take turns. Each creates its own instance and device; run in
/// parallel, the drivers (seen with a hardware adapter on Windows) could
/// leave a test spinning forever. Hold the guard while a device is alive.
pub(crate) fn gpu_lock() -> std::sync::MutexGuard<'static, ()> {
    static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GPU.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    device_info().map(|(d, q, _)| (d, q))
}

/// Device, queue and whether the adapter is a software fallback.
fn device_info() -> Option<(wgpu::Device, wgpu::Queue, bool)> {
    // No debug labels: old Mesa lavapipe (the CI container) advertises
    // VK_EXT_debug_utils but cannot load its command functions, and wgpu-hal
    // panics on the first labelled render pass.
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.flags.remove(wgpu::InstanceFlags::DEBUG);
    let instance = wgpu::Instance::new(desc);
    let adapter = [false, true].into_iter().find_map(|fallback| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            force_fallback_adapter: fallback,
            ..Default::default()
        }))
        .ok()
    });
    let Some(adapter) = adapter else {
        eprintln!("SKIPPED: no wgpu adapter available");
        return None;
    };
    let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    eprintln!("adapter: {:?} ({:?})", adapter.get_info().name, adapter.get_info().backend);
    // The adapter's own limits: a software adapter (lavapipe, GL) may not
    // reach wgpu's default limits, and the device request would then fail.
    let (d, q) = match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() })) {
        Ok(dq) => dq,
        Err(e) => {
            eprintln!("SKIPPED: no wgpu device: {e}");
            return None;
        }
    };
    Some((d, q, software))
}

/// P0-5 GPU side of the frame budget: re-upload and draw a 100k-vertex mesh
/// every frame (as CPU skinning does). The 33 ms budget is enforced only on
/// a hardware adapter in an optimised build; elsewhere the time is reported.
#[test]
fn hundred_k_vertex_frames_fit_the_budget() {
    let _gpu = gpu_lock();
    let Some((d, q, software)) = device_info() else { return };
    let n = 317; // 317² ≈ 100k vertices
    let mut v = Vec::with_capacity(n * n);
    for y in 0..n {
        for x in 0..n {
            let p = [x as f32 / n as f32 - 0.5, y as f32 / n as f32 - 0.5, 0.0];
            v.push(MeshVertex::new(p, [0.0, 0.0, 1.0]));
        }
    }
    let mut idx = Vec::with_capacity((n - 1) * (n - 1) * 6);
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let i = (y * n + x) as u32;
            let n32 = n as u32;
            idx.extend_from_slice(&[i, i + 1, i + n32 + 1, i, i + n32 + 1, i + n32]);
        }
    }
    let mut vp = Viewport::new(&d);
    let h = vp.upload_mesh(&d, &v, &idx);
    let inst = [MeshInstance::new(h, Mat4::IDENTITY, [0.8; 4])];
    let grid = ground_grid(20, 0.1);
    let size = [1280, 720];
    let f = Frame { view_proj: camera().view_proj(16.0 / 9.0), light_dir: Vec3::NEG_Z, clear: CLEAR, meshes: &inst, lines: &grid, overlay: &[] };
    vp.render(&d, &q, size, &f); // warm-up: target creation, pipeline compilation
    d.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let frames = 20;
    let t = std::time::Instant::now();
    for k in 0..frames {
        v[0].position[2] = k as f32 * 1e-4;
        assert!(vp.update_vertices(&q, h, &v));
        vp.render(&d, &q, size, &f);
    }
    d.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let ms = t.elapsed().as_secs_f64() * 1e3 / f64::from(frames);
    eprintln!("100k-vertex upload+draw at 1280x720: {ms:.2} ms/frame (software adapter: {software})");
    if !software && !cfg!(debug_assertions) {
        assert!(ms < 33.0, "{ms:.2} ms/frame exceeds the 30 fps budget");
    }
}

const W: u32 = 64;
const H: u32 = 48;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn camera() -> OrbitCamera {
    OrbitCamera { target: Vec3::ZERO, distance: 3.0, yaw: 0.0, pitch: 0.0, ..Default::default() }
}

/// Unit quad at z = 0 facing +Z (towards the camera).
fn quad() -> (Vec<MeshVertex>, Vec<u32>) {
    let n = [0.0, 0.0, 1.0];
    let v = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.5, 0.5, 0.0], [-0.5, 0.5, 0.0]];
    (v.iter().map(|&position| MeshVertex::new(position, n)).collect(), vec![0, 1, 2, 0, 2, 3])
}

fn px(img: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2], img[i + 3]]
}

fn frame<'a>(meshes: &'a [MeshInstance], lines: &'a [LineVertex], overlay: &'a [LineVertex]) -> Frame<'a> {
    Frame {
        view_proj: camera().view_proj(W as f32 / H as f32),
        light_dir: Vec3::new(0.0, 0.0, -1.0),
        clear: CLEAR,
        meshes,
        lines,
        overlay,
    }
}

fn render(vp: &mut Viewport, d: &wgpu::Device, q: &wgpu::Queue, f: &Frame<'_>) -> Vec<u8> {
    vp.render(d, q, [W, H], f);
    read_rgba8(d, q, vp.color_texture().unwrap()).unwrap()
}

fn line(a: [f32; 3], b: [f32; 3], color: [f32; 4]) -> [LineVertex; 2] {
    [LineVertex { position: a, color }, LineVertex { position: b, color }]
}

/// Pixels of a 3×3 neighbourhood around where `p` projects.
fn around(img: &[u8], p: Vec3) -> Vec<[u8; 4]> {
    let (s, _) = camera().project(p, Vec2::new(W as f32, H as f32)).unwrap();
    let (cx, cy) = (s.x as i32, s.y as i32);
    let mut v = Vec::new();
    for y in cy - 1..=cy + 1 {
        for x in cx - 1..=cx + 1 {
            if (0..W as i32).contains(&x) && (0..H as i32).contains(&y) {
                v.push(px(img, x as u32, y as u32));
            }
        }
    }
    v
}

#[test]
fn lit_mesh_covers_the_centre_and_clear_elsewhere() {
    let _gpu = gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (v, i) = quad();
    let h = vp.upload_mesh(&d, &v, &i);
    let inst = [MeshInstance::new(h, Mat4::IDENTITY, [1.0, 0.0, 0.0, 1.0])];
    let img = render(&mut vp, &d, &q, &frame(&inst, &[], &[]));
    assert_eq!(img.len(), (W * H * 4) as usize);
    let c = px(&img, W / 2, H / 2);
    assert!(c[0] > 240 && c[1] < 10 && c[2] < 10, "centre {c:?}");
    assert_eq!(px(&img, 0, 0), [0, 0, 0, 255], "corner is the clear colour");

    // The model matrix moves it out of the view centre.
    let moved = [MeshInstance { model: Mat4::from_translation(Vec3::new(3.0, 0.0, 0.0)), ..inst[0] }];
    let img = render(&mut vp, &d, &q, &frame(&moved, &[], &[]));
    assert_eq!(px(&img, W / 2, H / 2), [0, 0, 0, 255]);
}

#[test]
fn overlay_draws_through_meshes_but_grid_lines_do_not() {
    let _gpu = gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (v, i) = quad();
    let h = vp.upload_mesh(&d, &v, &i);
    let inst = [MeshInstance::new(h, Mat4::IDENTITY, [1.0, 0.0, 0.0, 1.0])];
    let (green, blue) = ([0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    let hidden = line([-2.0, 0.2, -1.0], [2.0, 0.2, -1.0], blue);
    let shown = line([-2.0, -0.2, -1.0], [2.0, -0.2, -1.0], green);
    let img = render(&mut vp, &d, &q, &frame(&inst, &hidden, &shown));
    assert!(around(&img, Vec3::new(0.0, -0.2 / 4.0 * 3.0, 0.0)).iter().any(|p| p[1] > 200 && p[0] < 50), "overlay line visible over the quad");
    assert!(around(&img, Vec3::new(0.0, 0.2 / 4.0 * 3.0, 0.0)).iter().all(|p| p[2] < 50), "depth-tested line hidden behind the quad");
    // Without the quad, the grid line shows.
    let img = render(&mut vp, &d, &q, &frame(&[], &hidden, &[]));
    assert!(around(&img, Vec3::new(0.0, 0.2 / 4.0 * 3.0, 0.0)).iter().any(|p| p[2] > 200));
}

#[test]
fn vertex_colours_tint_the_instance_colour() {
    let _gpu = gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (mut v, i) = quad();
    v.iter_mut().for_each(|x| x.color = [0.0, 1.0, 0.0, 1.0]);
    let h = vp.upload_mesh(&d, &v, &i);
    let inst = [MeshInstance::new(h, Mat4::IDENTITY, [1.0; 4])];
    let c = px(&render(&mut vp, &d, &q, &frame(&inst, &[], &[])), W / 2, H / 2);
    assert!(c[1] > 240 && c[0] < 10 && c[2] < 10, "vertex colour shows: {c:?}");
    // Instance colour multiplies: red × green = black.
    let red = [MeshInstance { color: [1.0, 0.0, 0.0, 1.0], ..inst[0] }];
    let c = px(&render(&mut vp, &d, &q, &frame(&red, &[], &[])), W / 2, H / 2);
    assert!(c[0] < 10 && c[1] < 10 && c[2] < 10, "{c:?}");
}

#[test]
fn missing_normals_still_shade() {
    let _gpu = gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (mut v, i) = quad();
    v.iter_mut().for_each(|x| x.normal = [0.0; 3]);
    let h = vp.upload_mesh(&d, &v, &i);
    let inst = [MeshInstance::new(h, Mat4::IDENTITY, [1.0, 1.0, 1.0, 1.0])];
    let c = px(&render(&mut vp, &d, &q, &frame(&inst, &[], &[])), W / 2, H / 2);
    assert!(c[0] > 240 && c[0] == c[1] && c[1] == c[2], "flat-shaded, facing the light: {c:?}");
}

#[test]
fn vertex_updates_resizes_and_handles() {
    let _gpu = gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (v, i) = quad();
    let a = vp.upload_mesh(&d, &v, &i);
    assert!(vp.update_vertices(&q, a, &v));
    assert!(!vp.update_vertices(&q, a, &v[..3]), "vertex count must match");
    vp.remove_mesh(a);
    assert!(!vp.update_vertices(&q, a, &v), "stale handle");
    assert_eq!(vp.mesh_count(), 0);
    let b = vp.upload_mesh(&d, &v, &i);
    assert_eq!(b, a, "freed slot reused");
    let e = vp.upload_mesh(&d, &[], &[]);
    assert_eq!(vp.mesh_count(), 2);

    // Shrink the quad to nothing via an update: the centre becomes clear.
    let inst = [MeshInstance::new(b, Mat4::IDENTITY, [1.0; 4]), MeshInstance::new(e, Mat4::IDENTITY, [1.0; 4])];
    let flat: Vec<MeshVertex> = v.iter().map(|x| MeshVertex { position: [0.0; 3], ..*x }).collect();
    assert!(vp.update_vertices(&q, b, &flat));
    assert_eq!(px(&render(&mut vp, &d, &q, &frame(&inst, &[], &[])), W / 2, H / 2), [0, 0, 0, 255]);

    let g = vp.generation();
    vp.render(&d, &q, [W, H], &frame(&[], &[], &[]));
    assert_eq!(vp.generation(), g, "same size keeps the texture");
    vp.render(&d, &q, [W + 1, 0], &frame(&[], &[], &[]));
    assert_eq!(vp.generation(), g + 1);
    let t = vp.color_texture().unwrap();
    assert_eq!((t.width(), t.height()), (W + 1, 1), "zero size clamps to 1");
    vp.clear_meshes();
    assert_eq!(vp.mesh_count(), 0);
}

#[test]
fn grid_is_line_pairs_with_tinted_axes() {
    let g = ground_grid(2, 0.5);
    assert_eq!(g.len(), 5 * 4);
    assert!(g.iter().all(|v| v.position[1] == 0.0));
    let x_axis = g.iter().find(|v| v.position == [-1.0, 0.0, 0.0]).unwrap();
    assert_eq!(x_axis.color, [0.8, 0.2, 0.2, 1.0]);
}
