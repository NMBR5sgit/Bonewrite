//! Bonewrite viewport renderer (spec §9.2 layer 4, ADR-0002).
//!
//! * [`camera`]: orbit camera, projection and picking helpers (pure math).
//! * [`viewport`]: offscreen wgpu renderer for lit meshes, a depth-tested
//!   grid and an always-on-top bone overlay.
//! * [`material`] and [`texture`]: textured materials (PNG/JPEG decoded off
//!   the UI thread, sRGB textures, mipmaps, KHR_texture_transform, alpha
//!   modes; ADR-0050).
//!
//! wgpu comes through `egui_wgpu::wgpu`, so this crate always uses the same
//! wgpu version as the UI shell. The renderer knows nothing about the IR or
//! formats: the application converts the scene into meshes and lines.

pub use egui_wgpu::wgpu;

pub mod camera;
pub mod material;
pub mod texture;
pub mod viewport;

pub use camera::{OrbitCamera, point_segment_distance};
pub use material::{AlphaMode, MaterialDesc, MaterialUniform, MeshPart, TextureBinding, effective_uv_set};
pub use texture::{DecodedImage, ImageInput, MAX_PIXELS, MAX_SIDE, SamplerDesc, TextureCache, TextureError, UvTransform};
pub use viewport::{COLOR_FORMAT, DEPTH_FORMAT, Frame, LineVertex, MeshHandle, MeshInstance, MeshVertex, Viewport, read_rgba8};

/// Regular grid on the XZ plane (Y-up ground) with `half` lines on each side
/// of the origin, `step` apart. The X and Z axes are tinted red and blue.
pub fn ground_grid(half: i32, step: f32) -> Vec<LineVertex> {
    let mut v = Vec::new();
    let e = half as f32 * step;
    for i in -half..=half {
        let x = i as f32 * step;
        // The line along Z at x = 0 is the Z axis (blue); along X at z = 0, the X axis (red).
        let grey = [0.25, 0.25, 0.25, 1.0];
        let (cx, cz) = if i == 0 { ([0.2, 0.2, 0.8, 1.0], [0.8, 0.2, 0.2, 1.0]) } else { (grey, grey) };
        v.push(LineVertex { position: [x, 0.0, -e], color: cx });
        v.push(LineVertex { position: [x, 0.0, e], color: cx });
        v.push(LineVertex { position: [-e, 0.0, x], color: cz });
        v.push(LineVertex { position: [e, 0.0, x], color: cz });
    }
    v
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_texture;
