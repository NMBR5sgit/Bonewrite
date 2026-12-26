//! Test-only synthetic CC0 sample content committed under
//! `crates/conformance/tests/samples/pmx/`, written with the production
//! encoders of [`crate::encode`] (re-exported here for the tests).
//!
//! The encoders follow the layouts the readers implement (ADR-0061,
//! Sources), so `parse(write(x)) == x` checks both sides against the same
//! field list; the samples are cross-checked against three.js `MMDParser`
//! separately (ADR-0061, Validation).

pub use crate::encode::{W, linear_interp, pmx, vmd};

use crate::bin::sjis_bytes;
use crate::model::*;
use crate::vmd::{BoneKey, CameraKey, IkKey, LightKey, MorphKey, Motion, ShadowKey};
use serde_json::json;

// ------------------------------------------------------------------ PNG

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// A valid 1x1 RGBA PNG (stored zlib block).
pub fn png_1x1(rgba: [u8; 4]) -> Vec<u8> {
    let chunk = |out: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend(&c);
        out.extend(crc32(&c).to_be_bytes());
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = vec![];
    ihdr.extend(1u32.to_be_bytes());
    ihdr.extend(1u32.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    let raw = [0u8, rgba[0], rgba[1], rgba[2], rgba[3]];
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    let mut z = vec![0x78, 0x01, 0x01];
    z.extend((raw.len() as u16).to_le_bytes());
    z.extend((!(raw.len() as u16)).to_le_bytes());
    z.extend(raw);
    z.extend(((b << 16) | a).to_be_bytes());
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

// ------------------------------------------------------------------ samples

fn bone(name: &str, en: &str, pos: [f32; 3], parent: i32, flags: u16, tail: Tail) -> Bone {
    Bone {
        name: name.into(),
        name_en: en.into(),
        pos,
        parent,
        layer: 0,
        flags: flags | FLAG_ROTATE | FLAG_VISIBLE | FLAG_CONTROL | if matches!(tail, Tail::Bone(_)) { FLAG_TAIL_IS_BONE } else { 0 },
        tail,
        append: None,
        fixed_axis: None,
        local_axis: None,
        external_parent: None,
        ik: None,
        pmd: None,
    }
}

fn vert(pos: [f32; 3], uv: [f32; 2], deform: Deform, edge: f32) -> Vertex {
    Vertex { pos, normal: [0.0, 0.0, -1.0], uv, add_uv: vec![[uv[0], uv[1], 0.25, 1.0]], deform, edge }
}

pub const MODEL_NAME: &str = "テストモデル";
/// 18 Shift-JIS bytes: a VMD key holds its first 15, splitting a character.
pub const LONG_BONE: &str = "左腕捩れ補助ボーン";

/// `rig.pmx`: PMX 2.1, UTF-16LE, mixed index sizes, every record type.
pub fn sample_pmx() -> Model {
    let half_pi = std::f32::consts::FRAC_PI_2;
    let mut bones = vec![
        bone("センター", "center", [0.0, 8.0, 0.0], -1, FLAG_TRANSLATE, Tail::Offset([0.0, 1.0, 0.0])),
        bone("左足", "leg_L", [1.0, 8.0, 0.0], 0, 0, Tail::Bone(2)),
        bone("左ひざ", "knee_L", [1.0, 4.0, 0.0], 1, 0, Tail::Bone(3)),
        bone("左足首", "ankle_L", [1.0, 0.5, 0.0], 2, 0, Tail::Offset([0.0, 0.0, -1.0])),
        bone("左足ＩＫ", "leg IK_L", [1.0, 0.5, 0.0], -1, FLAG_TRANSLATE | FLAG_IK, Tail::Offset([0.0, 0.0, 1.0])),
        bone("上半身", "upper body", [0.0, 10.0, 0.0], 0, 0, Tail::Offset([0.0, 2.0, 0.0])),
        bone("左腕", "arm_L", [2.0, 14.0, 0.0], 5, 0, Tail::Bone(7)),
        bone("左ひじ", "elbow_L", [6.0, 13.0, 0.0], 6, FLAG_LOCAL_AXIS, Tail::Offset([4.0, 0.0, 0.0])),
        bone(LONG_BONE, "arm twist_L", [4.0, 13.5, 0.0], 6, FLAG_FIXED_AXIS, Tail::Offset([0.0, 0.0, 0.0])),
        bone("左腕+", "arm append_L", [2.0, 14.0, 0.0], 5, FLAG_APPEND_ROTATE, Tail::Offset([4.0, -1.0, 0.0])),
        bone("左目", "eye_L", [0.5, 18.0, -0.5], 5, FLAG_APPEND_ROTATE, Tail::Offset([0.0, 0.0, 0.0])),
        bone("両目", "eyes", [0.0, 19.0, -1.0], 5, 0, Tail::Offset([0.0, 0.0, 0.0])),
        bone("ダミー", "dummy", [0.0, 21.0, 0.0], 13, FLAG_EXTERNAL_PARENT, Tail::Offset([0.0, 1.0, 0.0])),
        bone("親", "parent", [0.0, 20.0, 0.0], 5, FLAG_AFTER_PHYSICS | FLAG_APPEND_ROTATE | FLAG_APPEND_LOCAL, Tail::Bone(-1)),
    ];
    bones[4].ik = Some(Ik {
        target: 3,
        loops: 40,
        limit_angle: 2.0,
        links: vec![IkLink { bone: 2, limits: Some(([-std::f32::consts::PI, 0.0, 0.0], [-0.008_726_646, 0.0, 0.0])) }, IkLink { bone: 1, limits: None }],
    });
    bones[7].local_axis = Some(([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]));
    bones[8].fixed_axis = Some([4.0, -1.0, 0.0]);
    bones[9].append = Some((6, 0.5));
    bones[10].append = Some((11, 1.0));
    bones[12].external_parent = Some(7);
    bones[13].append = Some((11, 0.25));
    bones[13].layer = 1;
    let vertices = vec![
        vert([-1.0, 0.0, 0.0], [0.0, 1.0], Deform::Bdef1(3), 1.0),
        vert([1.0, 0.0, 0.0], [1.0, 1.0], Deform::Bdef2([3, 2], 0.75), 1.0),
        vert([-1.0, 6.0, 0.0], [0.0, 0.5], Deform::Bdef4([2, 1, 0, -1], [0.5, 0.25, 0.25, 0.0]), 0.5),
        vert([1.0, 6.0, 0.0], [1.0, 0.5], Deform::Sdef { bones: [2, 1], w: 0.6, c: [1.0, 6.0, 0.0], r0: [1.0, 5.0, 0.0], r1: [1.0, 7.0, 0.0] }, 1.0),
        vert([2.0, 14.0, 0.0], [0.0, 0.0], Deform::Qdef([6, 7, 5, 0], [0.5, 0.5, 0.0, 0.0]), 1.0),
        vert([6.0, 13.0, 0.0], [1.0, 0.0], Deform::Bdef2([7, 7], 0.3), 1.0),
        vert([6.0, 15.0, 0.0], [1.0, 0.25], Deform::Bdef4([6, 7, 99, 5], [2.0, 2.0, 1.0, 0.0]), 1.0),
        vert([0.0, 18.0, -0.5], [0.5, 0.0], Deform::Bdef1(10), 2.0),
    ];
    let mat = |name: &str, diffuse: [f32; 4], flags: u8, texture: i32, sphere: i32, toon: Toon, count: u32| Material {
        name: name.into(),
        name_en: format!("{name}_en"),
        diffuse,
        specular: [0.1, 0.1, 0.1],
        specular_power: 5.0,
        ambient: [0.5, 0.5, 0.5],
        flags,
        edge_color: [0.0, 0.0, 0.0, 1.0],
        edge_size: 1.0,
        texture,
        sphere,
        sphere_mode: if sphere >= 0 { 1 } else { 0 },
        toon,
        memo: "CC0 synthetic sample".into(),
        index_count: count,
        pmd_texture_field: None,
    };
    let morph = |name: &str, panel: u8, kind: u8, data: MorphData| Morph { name: name.into(), name_en: String::new(), panel, kind, data };
    // 30 degrees about MMD +Z.
    let rotz = [0.0f32, 0.0, (half_pi / 6.0).sin(), (half_pi / 6.0).cos()];
    Model {
        format: Format::Pmx,
        version: 2.1,
        encoding: "utf-16le",
        additional_uv: 1,
        index_sizes: [2, 1, 1, 2, 1, 1],
        name: MODEL_NAME.into(),
        name_en: "Test model".into(),
        comment: "合成テスト用モデル (CC0)".into(),
        comment_en: "Synthetic test model, CC0-1.0".into(),
        vertices,
        indices: vec![0, 1, 2, 2, 1, 3, 4, 5, 6, 6, 5, 7],
        textures: vec!["tex\\skin.png".into(), "tex\\env.sph".into(), "toon\\ramp.bmp".into()],
        materials: vec![
            mat("肌", [1.0, 0.8, 0.6, 1.0], 0x01 | 0x10, 0, 1, Toon::Shared(3), 6),
            mat("服", [0.2, 0.4, 0.8, 0.5], 0x02, -1, -1, Toon::Texture(2), 6),
        ],
        bones,
        morphs: vec![
            morph("あ", 3, 1, MorphData::Vertex(vec![(7, [0.0, -0.5, 0.0]), (5, [0.0, 0.0, 0.25])])),
            morph("まばたき", 2, 1, MorphData::Vertex(vec![(7, [0.0, 0.0, -0.25])])),
            morph("笑い", 4, 0, MorphData::Group(vec![(0, 0.5), (1, 1.0), (3, 1.0), (4, 1.0)])),
            morph("腕上げ", 4, 2, MorphData::Bone(vec![(6, [0.0, 0.5, 0.0], rotz)])),
            morph("UV", 4, 3, MorphData::Uv(0, vec![(0, [0.1, 0.0, 0.0, 0.0])])),
            morph(
                "材質",
                4,
                8,
                MorphData::Material(vec![MaterialOffset {
                    material: -1,
                    op: 0,
                    diffuse: [1.0, 1.0, 1.0, 0.0],
                    specular: [0.0; 3],
                    specular_power: 1.0,
                    ambient: [1.0; 3],
                    edge_color: [1.0; 4],
                    edge_size: 1.0,
                    texture: [1.0; 4],
                    sphere: [1.0; 4],
                    toon: [1.0; 4],
                }]),
            ),
            morph("フリップ", 4, 9, MorphData::Flip(vec![(0, 1.0)])),
            morph("インパルス", 4, 10, MorphData::Impulse(vec![(0, 1, [0.0, 1.0, 0.0], [0.0, 0.0, 0.0])])),
            morph("追加UV1", 4, 4, MorphData::Uv(1, vec![(1, [0.0, 0.0, 0.5, 0.0])])),
        ],
        display_frames: vec![
            json!({ "name": "Root", "name_en": "Root", "special": 1, "items": [{ "bone": { "index": 0, "name": "センター" } }] }),
            json!({ "name": "表情", "name_en": "Exp", "special": 1, "items": [{ "morph": { "index": 0, "name": "あ" } }, { "morph": { "index": 2, "name": "笑い" } }] }),
            json!({ "name": "足", "name_en": "Legs", "special": 0, "items": [{ "bone": { "index": 4, "name": "左足ＩＫ" } }] }),
        ],
        rigid_bodies: vec![json!({
            "name": "左足首剛体", "name_en": "ankle body", "bone": { "index": 3, "name": "左足首" },
            "group": 1, "no_collision_mask": 65534, "shape": 2,
            "size": [0.5, 1.0, 0.0], "position": [1.0, 0.5, 0.0], "rotation": [0.0, 0.0, 0.0],
            "mass": 1.0, "linear_damping": 0.5, "angular_damping": 0.5, "restitution": 0.0, "friction": 0.5, "mode": 0,
        })],
        joints: vec![json!({
            "name": "関節", "name_en": "joint", "type": 0, "rigid_body_a": 0, "rigid_body_b": -1,
            "position": [1.0, 1.0, 0.0], "rotation": [0.0, 0.0, 0.0],
            "translation_min": [0.0, 0.0, 0.0], "translation_max": [0.0, 0.0, 0.0],
            "rotation_min": [-0.5, -0.5, -0.5], "rotation_max": [0.5, 0.5, 0.5],
            "spring_translation": [0.0, 0.0, 0.0], "spring_rotation": [0.0, 0.0, 0.0],
        })],
        soft_bodies: vec![json!({
            "name": "布", "name_en": "cloth", "shape": 0, "material": 1, "group": 2, "no_collision_mask": 65535,
            "flags": 1, "blink_distance": 2, "clusters": 0, "total_mass": 1.0, "collision_margin": f(0.05), "aero_model": 1,
            "config": {
                "VCF": 1.0, "DP": 0.0, "DG": 0.0, "LF": 0.0, "PR": 0.0, "VC": 0.0, "DF": f(0.2), "MT": 0.0,
                "CHR": 1.0, "KHR": f(0.1), "SHR": 1.0, "AHR": f(0.7), "SRHR_CL": f(0.1), "SKHR_CL": 1.0, "SSHR_CL": 0.5,
                "SR_SPLT_CL": 0.5, "SK_SPLT_CL": 0.5, "SS_SPLT_CL": 0.5, "V_IT": 0, "P_IT": 1, "D_IT": 0, "C_IT": 4,
                "LST": { "f32": f(f32::from_le_bytes(1i32.to_le_bytes())), "i32": 1 },
                "AST": { "f32": f(f32::from_le_bytes(1i32.to_le_bytes())), "i32": 1 },
                "VST": { "f32": f(f32::from_le_bytes(1i32.to_le_bytes())), "i32": 1 },
            },
            "anchors": [{ "rigid_body": 0, "vertex": 0, "near_mode": 0 }],
            "pinned_vertices": [1],
        })],
        pmd_extra: None,
        lossy_text: false,
        trailing_bytes: 0,
    }
}

/// `legacy.pmd`: every required PMD section plus the optional English,
/// toon, rigid body and joint blocks.
pub fn sample_pmd() -> Vec<u8> {
    let mut w = W::default();
    w.b.extend(b"Pmd");
    w.f32(1.0);
    w.sjis("旧モデル", 20);
    w.sjis("PMD 合成サンプル (CC0)", 256);
    // (position, uv, bones, weight of bone 0 in %, edge flag)
    type PmdVertex = ([f32; 3], [f32; 2], [u16; 2], u8, u8);
    let verts: [PmdVertex; 4] = [
        ([-1.0, 0.0, 0.0], [0.0, 1.0], [3, 2], 100, 0),
        ([1.0, 0.0, 0.0], [1.0, 1.0], [3, 2], 50, 0),
        ([-1.0, 6.0, 0.0], [0.0, 0.0], [2, 1], 80, 1),
        ([1.0, 6.0, 0.0], [1.0, 0.0], [2, 0xFFFF], 100, 0),
    ];
    w.u32(verts.len() as u32);
    for (p, uv, b, wt, edge) in verts {
        w.fs(&p);
        w.fs(&[0.0, 0.0, -1.0]);
        w.fs(&uv);
        w.u16(b[0]);
        w.u16(b[1]);
        w.u8(wt);
        w.u8(edge);
    }
    let idx = [0u16, 1, 2, 2, 1, 3];
    w.u32(idx.len() as u32);
    for i in idx {
        w.u16(i);
    }
    w.u32(1);
    w.fs(&[1.0, 0.8, 0.6]);
    w.f32(1.0);
    w.f32(5.0);
    w.fs(&[0.1, 0.1, 0.1]);
    w.fs(&[0.5, 0.5, 0.5]);
    w.u8(2);
    w.u8(1);
    w.u32(6);
    w.sjis("tex\\skin.png*e.spa", 20);
    // bones: name, parent, tail, type, ik parent, position
    type PmdBone<'a> = (&'a str, u16, u16, u8, u16, [f32; 3]);
    let bones: [PmdBone<'_>; 6] = [
        ("センター", 0xFFFF, 1, 1, 0, [0.0, 8.0, 0.0]),
        ("左足", 0, 2, 0, 0, [1.0, 8.0, 0.0]),
        ("左ひざ", 1, 3, 0, 0, [1.0, 4.0, 0.0]),
        ("左足首", 2, 0, 0, 0, [1.0, 0.5, 0.0]),
        ("左足ＩＫ", 0xFFFF, 3, 2, 0, [1.0, 0.5, 0.0]),
        ("左腕捩", 1, 0xFFFF, 8, 0, [1.0, 6.0, 0.0]),
    ];
    w.u16(bones.len() as u16);
    for (n, p, t, k, ikp, pos) in bones {
        w.sjis(n, 20);
        w.u16(p);
        w.u16(t);
        w.u8(k);
        w.u16(ikp);
        w.fs(&pos);
    }
    w.u16(1);
    w.u16(4);
    w.u16(3);
    w.u8(2);
    w.u16(15);
    w.f32(1.0);
    w.u16(2);
    w.u16(1);
    // morphs: base, then "あ" indexing the base list
    w.u16(2);
    w.sjis("base", 20);
    w.u32(2);
    w.u8(0);
    for (i, p) in [(2u32, [-1.0f32, 6.0, 0.0]), (3, [1.0, 6.0, 0.0])] {
        w.u32(i);
        w.fs(&p);
    }
    w.sjis("あ", 20);
    w.u32(2);
    w.u8(3);
    for (i, p) in [(0u32, [0.0f32, 0.5, 0.0]), (1, [0.0, 0.0, 0.25])] {
        w.u32(i);
        w.fs(&p);
    }
    w.u8(1);
    w.u16(1);
    w.u8(1);
    w.sjis("足\n", 50);
    w.u32(2);
    w.u16(1);
    w.u8(1);
    w.u16(4);
    w.u8(1);
    // English block
    w.u8(1);
    w.sjis("Legacy model", 20);
    w.sjis("Synthetic PMD sample, CC0-1.0", 256);
    for n in ["center", "leg_L", "knee_L", "ankle_L", "leg IK_L", "twist"] {
        w.sjis(n, 20);
    }
    w.sjis("a", 20);
    w.sjis("Legs", 50);
    for k in 1..=10 {
        w.sjis(&format!("toon{k:02}.bmp"), 100);
    }
    // one rigid body (83 bytes) and one joint (124 bytes)
    w.u32(1);
    w.sjis("剛体", 20);
    w.u16(3);
    w.u8(1);
    w.u16(0xFFFE);
    w.u8(0);
    w.fs(&[0.5, 0.0, 0.0, 1.0, 0.5, 0.0, 0.0, 0.0, 0.0]);
    w.fs(&[1.0, 0.5, 0.5, 0.0, 0.5]);
    w.u8(0);
    w.u32(1);
    w.sjis("関節", 20);
    w.u32(0);
    w.u32(0);
    w.fs(&[1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    w.fs(&[0.0; 6]);
    w.fs(&[-0.5, -0.5, -0.5, 0.5, 0.5, 0.5]);
    w.fs(&[0.0; 6]);
    w.b
}

/// An ease-in-out rotation curve on the linear block.
pub fn eased_interp() -> [u8; 64] {
    let mut b = linear_interp();
    b[3] = 90;
    b[7] = 10;
    b[11] = 37;
    b[15] = 117;
    b
}

fn key(name: &str, frame: u32, pos: [f32; 3], rot: [f32; 4], interp: [u8; 64]) -> BoneKey {
    let mut nb = sjis_bytes(name);
    nb.truncate(15);
    let name = crate::bin::Rd::new(&{
        let mut x = nb.clone();
        x.resize(15, 0);
        x
    })
    .sjis(15, "")
    .map(|s| s.0)
    .unwrap_or_default();
    BoneKey { name, name_bytes: nb, frame, pos, rot, interp }
}

fn mkey(name: &str, frame: u32, weight: f32) -> MorphKey {
    let mut nb = sjis_bytes(name);
    nb.truncate(15);
    MorphKey { name: name.into(), name_bytes: nb, frame, weight }
}

/// `walk.vmd`: bone keys (linear and eased, an unmatched name, a
/// duplicate frame, a 15-byte cut name), morph keys (vertex, group, bone,
/// unmatched) and one key of each other section.
pub fn sample_vmd() -> Motion {
    let s = (std::f32::consts::FRAC_PI_4 / 2.0).sin();
    let c = (std::f32::consts::FRAC_PI_4 / 2.0).cos();
    let id = [0.0, 0.0, 0.0, 1.0];
    Motion {
        model_name: MODEL_NAME.into(),
        bones: vec![
            key("センター", 0, [0.0, -1.0, 0.0], id, linear_interp()),
            key("左足ＩＫ", 0, [0.0, 0.0, 0.0], id, linear_interp()),
            key("左足ＩＫ", 30, [0.0, 2.0, -1.0], id, linear_interp()),
            key("左腕", 0, [0.0, 0.0, 0.0], id, linear_interp()),
            key("左腕", 10, [0.0, 0.0, 0.0], [0.0, 0.0, s, c], eased_interp()),
            key("左腕", 30, [0.0, 0.0, 0.0], [0.0, 0.0, -s, c], linear_interp()),
            key("左腕", 30, [0.0, 0.0, 0.0], id, linear_interp()),
            key(LONG_BONE, 0, [0.0, 0.0, 0.0], [s, 0.0, 0.0, c], linear_interp()),
            key("存在しない骨", 0, [0.0, 0.0, 0.0], id, linear_interp()),
        ],
        morphs: vec![mkey("あ", 0, 0.0), mkey("あ", 10, 1.0), mkey("笑い", 20, 1.0), mkey("腕上げ", 0, 1.0), mkey("無い", 5, 0.5)],
        cameras: vec![CameraKey { frame: 0, distance: -45.0, pos: [0.0, 10.0, 0.0], rot: [0.0, 0.0, 0.0], interp: [20; 24], fov: 30, perspective: 0 }],
        lights: vec![LightKey { frame: 0, color: [0.6, 0.6, 0.6], pos: [-0.5, -1.0, 0.5] }],
        shadows: vec![ShadowKey { frame: 0, mode: 1, distance: 0.0088 }],
        iks: vec![IkKey { frame: 0, show: 1, iks: vec![("左足ＩＫ".into(), 1)] }],
        lossy_text: false,
        trailing_bytes: 0,
    }
}
