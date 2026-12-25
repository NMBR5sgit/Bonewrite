//! The parsed model, shared by PMX and PMD, in source MMD space
//! (left-handed, Y-up, MMD units). Conversion happens in `read`.
//!
//! Records the IR has no place for (rigid bodies, joints, soft bodies,
//! display frames, PMD extras) are kept as JSON values in source space,
//! with bone / morph / rigid-body references as `{"index", "name"}` where a
//! name exists.

use serde_json::Value as J;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Pmx,
    Pmd,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Deform {
    Bdef1(i32),
    Bdef2([i32; 2], f32),
    Bdef4([i32; 4], [f32; 4]),
    Sdef { bones: [i32; 2], w: f32, c: [f32; 3], r0: [f32; 3], r1: [f32; 3] },
    Qdef([i32; 4], [f32; 4]),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub add_uv: Vec<[f32; 4]>,
    pub deform: Deform,
    /// PMX edge scale; PMD edge flag (0 / 1) as a float.
    pub edge: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Toon {
    /// Index into the texture table (-1 none).
    Texture(i32),
    /// Shared toon 0-9 (toon01.bmp .. toon10.bmp).
    Shared(u8),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub name: String,
    pub name_en: String,
    pub diffuse: [f32; 4],
    pub specular: [f32; 3],
    pub specular_power: f32,
    pub ambient: [f32; 3],
    pub flags: u8,
    pub edge_color: [f32; 4],
    pub edge_size: f32,
    pub texture: i32,
    pub sphere: i32,
    pub sphere_mode: u8,
    pub toon: Toon,
    pub memo: String,
    /// Number of indices (3 per triangle).
    pub index_count: u32,
    /// PMD only: the raw 20-byte texture field (`tex*sphere`).
    pub pmd_texture_field: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tail {
    Offset([f32; 3]),
    Bone(i32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct IkLink {
    pub bone: i32,
    /// (lower, upper) Euler limits in radians, source space.
    pub limits: Option<([f32; 3], [f32; 3])>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ik {
    /// The effector bone whose head should reach this bone.
    pub target: i32,
    pub loops: i32,
    pub limit_angle: f32,
    pub links: Vec<IkLink>,
}

pub const FLAG_TAIL_IS_BONE: u16 = 0x0001;
pub const FLAG_ROTATE: u16 = 0x0002;
pub const FLAG_TRANSLATE: u16 = 0x0004;
pub const FLAG_VISIBLE: u16 = 0x0008;
pub const FLAG_CONTROL: u16 = 0x0010;
pub const FLAG_IK: u16 = 0x0020;
pub const FLAG_APPEND_LOCAL: u16 = 0x0080;
pub const FLAG_APPEND_ROTATE: u16 = 0x0100;
pub const FLAG_APPEND_TRANSLATE: u16 = 0x0200;
pub const FLAG_FIXED_AXIS: u16 = 0x0400;
pub const FLAG_LOCAL_AXIS: u16 = 0x0800;
pub const FLAG_AFTER_PHYSICS: u16 = 0x1000;
pub const FLAG_EXTERNAL_PARENT: u16 = 0x2000;

pub const FLAG_NAMES: [(u16, &str); 13] = [
    (FLAG_TAIL_IS_BONE, "tail_is_bone"),
    (FLAG_ROTATE, "rotatable"),
    (FLAG_TRANSLATE, "translatable"),
    (FLAG_VISIBLE, "visible"),
    (FLAG_CONTROL, "operable"),
    (FLAG_IK, "ik"),
    (FLAG_APPEND_LOCAL, "append_local"),
    (FLAG_APPEND_ROTATE, "append_rotate"),
    (FLAG_APPEND_TRANSLATE, "append_translate"),
    (FLAG_FIXED_AXIS, "fixed_axis"),
    (FLAG_LOCAL_AXIS, "local_axis"),
    (FLAG_AFTER_PHYSICS, "deform_after_physics"),
    (FLAG_EXTERNAL_PARENT, "external_parent"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    pub name: String,
    pub name_en: String,
    pub pos: [f32; 3],
    pub parent: i32,
    pub layer: i32,
    pub flags: u16,
    pub tail: Tail,
    pub append: Option<(i32, f32)>,
    pub fixed_axis: Option<[f32; 3]>,
    pub local_axis: Option<([f32; 3], [f32; 3])>,
    pub external_parent: Option<i32>,
    pub ik: Option<Ik>,
    /// PMD bone type (0-9) and its "IK parent" field.
    pub pmd: Option<(u8, i32)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialOffset {
    pub material: i32,
    pub op: u8,
    pub diffuse: [f32; 4],
    pub specular: [f32; 3],
    pub specular_power: f32,
    pub ambient: [f32; 3],
    pub edge_color: [f32; 4],
    pub edge_size: f32,
    pub texture: [f32; 4],
    pub sphere: [f32; 4],
    pub toon: [f32; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub enum MorphData {
    Group(Vec<(i32, f32)>),
    Vertex(Vec<(u32, [f32; 3])>),
    Bone(Vec<(i32, [f32; 3], [f32; 4])>),
    /// UV set (0 = main UV, 1-4 = additional vec4 1-4) and offsets.
    Uv(u8, Vec<(u32, [f32; 4])>),
    Material(Vec<MaterialOffset>),
    Flip(Vec<(i32, f32)>),
    Impulse(Vec<(i32, u8, [f32; 3], [f32; 3])>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Morph {
    pub name: String,
    pub name_en: String,
    pub panel: u8,
    /// PMX morph type byte (0-10).
    pub kind: u8,
    pub data: MorphData,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub format: Format,
    pub version: f32,
    /// "utf-16le", "utf-8" or "shift_jis".
    pub encoding: &'static str,
    pub additional_uv: u8,
    /// PMX header index sizes (vertex, texture, material, bone, morph,
    /// rigid body); PMD: the fixed sizes.
    pub index_sizes: [u8; 6],
    pub name: String,
    pub name_en: String,
    pub comment: String,
    pub comment_en: String,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub textures: Vec<String>,
    pub materials: Vec<Material>,
    pub bones: Vec<Bone>,
    pub morphs: Vec<Morph>,
    pub display_frames: Vec<J>,
    pub rigid_bodies: Vec<J>,
    pub joints: Vec<J>,
    pub soft_bodies: Vec<J>,
    /// PMD records without a PMX equivalent (base morph, toon names, ...).
    pub pmd_extra: Option<J>,
    pub lossy_text: bool,
    /// Bytes after the last section the parser knows.
    pub trailing_bytes: usize,
}

impl Model {
    pub fn bone_ref(&self, i: i32) -> J {
        let name = usize::try_from(i).ok().and_then(|i| self.bones.get(i)).map(|b| J::from(b.name.clone())).unwrap_or(J::Null);
        serde_json::json!({ "index": i, "name": name })
    }
    pub fn morph_ref(&self, i: i32) -> J {
        let name = usize::try_from(i).ok().and_then(|i| self.morphs.get(i)).map(|m| J::from(m.name.clone())).unwrap_or(J::Null);
        serde_json::json!({ "index": i, "name": name })
    }
}

/// Finite f32 as JSON (non-finite as null: JSON has no NaN).
pub fn f(x: f32) -> J {
    if x.is_finite() { J::from(f64::from(x)) } else { J::Null }
}
pub fn fv(v: &[f32]) -> J {
    J::Array(v.iter().map(|&x| f(x)).collect())
}
