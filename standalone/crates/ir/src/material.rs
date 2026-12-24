//! Materials, textures and images (schema 1.4, ADR-0049).
//!
//! The model follows glTF 2.0 metallic-roughness PBR, the most widely
//! shared material model: importers map their material model onto it and
//! report what they approximate; exporters map it back out.
//!
//! Images are stored encoded (PNG, JPEG, ...), exactly as the source had
//! them, so a texture is never re-compressed by passing through Bonewrite.

use serde::{Deserialize, Serialize};

pub type ImageId = u32;

/// An encoded image. `data` holds the file bytes; it is empty only when the
/// source referenced an image that could not be read (`uri` then names it,
/// and the importer reported it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrImage {
    pub name: String,
    /// IANA media type, e.g. `image/png`; empty when unknown.
    #[serde(default)]
    pub mime_type: String,
    /// Encoded bytes. Base64 in JSON; the project stores them as a buffer.
    #[serde(default, with = "crate::b64", skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<u8>,
    /// Where the image came from (relative path or URI), informational.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

impl IrImage {
    /// Media type from the leading bytes (PNG, JPEG, WebP, GIF, BMP, TGA is
    /// not sniffable and returns `None`).
    pub fn sniff_mime(data: &[u8]) -> Option<&'static str> {
        if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("image/png")
        } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some("image/jpeg")
        } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
            Some("image/webp")
        } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
            Some("image/gif")
        } else if data.starts_with(b"BM") {
            Some("image/bmp")
        } else {
            None
        }
    }
    /// Media type from a file extension (case-insensitive).
    pub fn mime_from_extension(ext: &str) -> Option<&'static str> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            "tga" => "image/x-tga",
            "tif" | "tiff" => "image/tiff",
            "dds" => "image/vnd-ms.dds",
            "ktx2" => "image/ktx2",
            _ => return None,
        })
    }
    /// File extension for the media type (`bin` when unknown).
    pub fn extension(&self) -> &'static str {
        match self.mime_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            "image/x-tga" => "tga",
            "image/tiff" => "tif",
            "image/vnd-ms.dds" => "dds",
            "image/ktx2" => "ktx2",
            _ => "bin",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WrapMode {
    #[default]
    Repeat,
    ClampToEdge,
    MirroredRepeat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MagFilter {
    Nearest,
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MinFilter {
    Nearest,
    Linear,
    NearestMipmapNearest,
    LinearMipmapNearest,
    NearestMipmapLinear,
    LinearMipmapLinear,
}

/// Texture sampling. `None` filters mean "not specified" (glTF), so a file
/// that leaves them out round-trips unchanged; renderers use linear.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrSampler {
    #[serde(default)]
    pub wrap_u: WrapMode,
    #[serde(default)]
    pub wrap_v: WrapMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mag_filter: Option<MagFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_filter: Option<MinFilter>,
}

/// UV transform (KHR_texture_transform): `uv' = T(offset) R(rotation) S(scale) uv`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IrUvTransform {
    pub offset: [f32; 2],
    /// Radians, counter-clockwise.
    pub rotation: f32,
    pub scale: [f32; 2],
}

impl Default for IrUvTransform {
    fn default() -> Self {
        Self { offset: [0.0; 2], rotation: 0.0, scale: [1.0; 2] }
    }
}

/// A material's use of an image.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IrTextureRef {
    /// Index into `IrScene::images`.
    pub image: ImageId,
    /// Which mesh UV set (`IrMesh::uvs[uv_set]`).
    #[serde(default)]
    pub uv_set: u32,
    #[serde(default)]
    pub sampler: IrSampler,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<IrUvTransform>,
}

impl IrTextureRef {
    pub fn new(image: ImageId) -> Self {
        Self { image, uv_set: 0, sampler: IrSampler::default(), transform: None }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

/// The texture slots of a material, in a fixed order (also the ABI v2 slot
/// codes `RIG_TEX_*`, 0-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureSlot {
    BaseColor,
    MetallicRoughness,
    Normal,
    Occlusion,
    Emissive,
}

impl TextureSlot {
    pub const ALL: [TextureSlot; 5] = [Self::BaseColor, Self::MetallicRoughness, Self::Normal, Self::Occlusion, Self::Emissive];
    pub fn code(self) -> u32 {
        self as u32
    }
    pub fn from_code(c: u32) -> Option<Self> {
        Self::ALL.get(c as usize).copied()
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::BaseColor => "base_color",
            Self::MetallicRoughness => "metallic_roughness",
            Self::Normal => "normal",
            Self::Occlusion => "occlusion",
            Self::Emissive => "emissive",
        }
    }
}

fn one() -> f32 {
    1.0
}
fn half() -> f32 {
    0.5
}
fn is_one(v: &f32) -> bool {
    *v == 1.0
}
fn is_half(v: &f32) -> bool {
    *v == 0.5
}
fn is_zero3(v: &[f32; 3]) -> bool {
    *v == [0.0; 3]
}
fn is_false(v: &bool) -> bool {
    !*v
}
fn is_opaque(v: &AlphaMode) -> bool {
    *v == AlphaMode::Opaque
}

/// Metallic-roughness PBR material. Fields added in schema 1.4 default to
/// the glTF defaults, so 1.3 files load unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrMaterial {
    pub name: String,
    /// Linear RGBA factor (multiplies the base colour texture).
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// sRGB colour texture (RGBA).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color_texture: Option<IrTextureRef>,
    /// Linear texture: G = roughness, B = metallic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic_roughness_texture: Option<IrTextureRef>,
    /// Tangent-space normal map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_texture: Option<IrTextureRef>,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub normal_scale: f32,
    /// Linear texture: R = ambient occlusion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occlusion_texture: Option<IrTextureRef>,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub occlusion_strength: f32,
    /// sRGB emissive texture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emissive_texture: Option<IrTextureRef>,
    /// Linear RGB.
    #[serde(default, skip_serializing_if = "is_zero3")]
    pub emissive_factor: [f32; 3],
    #[serde(default, skip_serializing_if = "is_opaque")]
    pub alpha_mode: AlphaMode,
    #[serde(default = "half", skip_serializing_if = "is_half")]
    pub alpha_cutoff: f32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub double_sided: bool,
}

impl Default for IrMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
            emissive_factor: [0.0; 3],
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
        }
    }
}

impl IrMaterial {
    /// A factor-only material (the schema 1.3 shape).
    pub fn basic(name: impl Into<String>, base_color: [f32; 4], metallic: f32, roughness: f32) -> Self {
        Self { name: name.into(), base_color, metallic, roughness, ..Self::default() }
    }
    pub fn texture(&self, slot: TextureSlot) -> Option<&IrTextureRef> {
        match slot {
            TextureSlot::BaseColor => self.base_color_texture.as_ref(),
            TextureSlot::MetallicRoughness => self.metallic_roughness_texture.as_ref(),
            TextureSlot::Normal => self.normal_texture.as_ref(),
            TextureSlot::Occlusion => self.occlusion_texture.as_ref(),
            TextureSlot::Emissive => self.emissive_texture.as_ref(),
        }
    }
    pub fn texture_mut(&mut self, slot: TextureSlot) -> &mut Option<IrTextureRef> {
        match slot {
            TextureSlot::BaseColor => &mut self.base_color_texture,
            TextureSlot::MetallicRoughness => &mut self.metallic_roughness_texture,
            TextureSlot::Normal => &mut self.normal_texture,
            TextureSlot::Occlusion => &mut self.occlusion_texture,
            TextureSlot::Emissive => &mut self.emissive_texture,
        }
    }
    /// Every texture the material uses, with its slot.
    pub fn textures(&self) -> impl Iterator<Item = (TextureSlot, &IrTextureRef)> {
        TextureSlot::ALL.into_iter().filter_map(|s| self.texture(s).map(|t| (s, t)))
    }
}
