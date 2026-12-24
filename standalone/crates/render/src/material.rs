//! Viewport materials: what the renderer needs of an IR material, with no
//! dependency on the IR itself (the application converts).

use crate::texture::{SamplerDesc, UvTransform};
use bytemuck::{Pod, Zeroable};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    /// Alpha is ignored.
    #[default]
    Opaque,
    /// Fragments below the cutoff are discarded.
    Mask,
    /// Alpha blended, drawn after all opaque and masked geometry.
    Blend,
}

/// A texture used by a material slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureBinding {
    /// Index into the images given to [`crate::Viewport::set_images`].
    pub image: usize,
    /// Mesh UV set. 0 and 1 are supported; others fall back to 0.
    pub uv_set: u32,
    pub sampler: SamplerDesc,
    pub transform: Option<UvTransform>,
}

impl TextureBinding {
    pub fn new(image: usize) -> Self {
        Self { image, uv_set: 0, sampler: SamplerDesc::default(), transform: None }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialDesc {
    pub name: String,
    /// Linear RGBA factor; multiplies the base colour texture.
    pub base_color: [f32; 4],
    /// sRGB colour texture.
    pub base_texture: Option<TextureBinding>,
    /// Linear RGB, added after lighting.
    pub emissive_factor: [f32; 3],
    /// sRGB colour texture; multiplies the emissive factor.
    pub emissive_texture: Option<TextureBinding>,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
}

impl MaterialDesc {
    /// A plain factor colour (opaque, no textures).
    pub fn colored(base_color: [f32; 4]) -> Self {
        Self {
            name: String::new(),
            base_color,
            base_texture: None,
            emissive_factor: [0.0; 3],
            emissive_texture: None,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
        }
    }

    /// Back faces are culled for single-sided materials that carry a texture
    /// or a non-opaque alpha mode. Plain colour materials are drawn two-sided
    /// as before textures existed, so meshes with inconsistent winding do not
    /// vanish.
    pub fn culls_back_faces(&self) -> bool {
        !self.double_sided && (self.base_texture.is_some() || self.emissive_texture.is_some() || self.alpha_mode != AlphaMode::Opaque)
    }
}

/// A run of a mesh's index buffer drawn with one material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeshPart {
    /// First index (a multiple of 3).
    pub first_index: u32,
    /// Number of indices (a multiple of 3).
    pub index_count: u32,
    /// Index into the materials given to [`crate::Viewport::set_materials`].
    pub material: Option<usize>,
}

/// The material uniform block (`Material` in `viewport.wgsl`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct MaterialUniform {
    pub factor: [f32; 4],
    pub emissive: [f32; 4],
    pub base_row0: [f32; 4],
    pub base_row1: [f32; 4],
    pub emissive_row0: [f32; 4],
    pub emissive_row1: [f32; 4],
    /// alpha mode (0 opaque, 1 mask, 2 blend), cutoff, base UV set, emissive UV set.
    pub params: [f32; 4],
    /// base texture bound, emissive texture bound.
    pub flags: [f32; 4],
}

/// The UV set the shader reads for a requested set, and whether it is a
/// fallback (only sets 0 and 1 are carried by the vertex format).
pub fn effective_uv_set(requested: u32) -> (u32, bool) {
    if requested <= 1 { (requested, false) } else { (0, true) }
}

fn rows(t: Option<&UvTransform>) -> ([f32; 4], [f32; 4]) {
    let [a, b] = t.copied().unwrap_or_default().rows();
    ([a[0], a[1], a[2], 0.0], [b[0], b[1], b[2], 0.0])
}

impl MaterialUniform {
    /// Uniform for `desc`. A texture counts as bound only when its image is
    /// ready (`*_ready`); otherwise the material colour is used alone.
    pub fn new(desc: &MaterialDesc, base_ready: bool, emissive_ready: bool) -> Self {
        let (base_row0, base_row1) = rows(desc.base_texture.and_then(|b| b.transform).as_ref());
        let (emissive_row0, emissive_row1) = rows(desc.emissive_texture.and_then(|b| b.transform).as_ref());
        let mode = match desc.alpha_mode {
            AlphaMode::Opaque => 0.0,
            AlphaMode::Mask => 1.0,
            AlphaMode::Blend => 2.0,
        };
        let uv = |b: Option<TextureBinding>| b.map_or(0.0, |b| effective_uv_set(b.uv_set).0 as f32);
        Self {
            factor: desc.base_color,
            emissive: [desc.emissive_factor[0], desc.emissive_factor[1], desc.emissive_factor[2], 0.0],
            base_row0,
            base_row1,
            emissive_row0,
            emissive_row1,
            params: [mode, desc.alpha_cutoff, uv(desc.base_texture), uv(desc.emissive_texture)],
            flags: [f32::from(u8::from(base_ready)), f32::from(u8::from(emissive_ready)), 0.0, 0.0],
        }
    }

    /// The material of a draw without one: white, opaque, no textures.
    pub fn plain() -> Self {
        Self::new(&MaterialDesc::colored([1.0; 4]), false, false)
    }
}
