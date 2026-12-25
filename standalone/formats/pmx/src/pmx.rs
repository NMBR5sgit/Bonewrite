//! PMX 2.0 / 2.1 reader (ADR-0061, Sources, cites every record).
//!
//! Layout: header (`"PMX "`, f32 version, globals count + globals), model
//! info (4 texts), vertices, faces, textures, materials, bones, morphs,
//! display frames, rigid bodies, joints and, in 2.1, soft bodies. Texts
//! are `i32 byte length + bytes` in UTF-16LE or UTF-8 (global 0). Index
//! fields take 1, 2 or 4 bytes (globals 2-7); vertex indices are unsigned
//! at 1 and 2 bytes, every other index is signed with -1 as "none".

use crate::bin::{R, Rd};
use crate::model::*;
use serde_json::{Value as J, json};

#[derive(Clone, Copy)]
struct Hd {
    utf8: bool,
    add_uv: u8,
    vertex: u8,
    texture: u8,
    material: u8,
    bone: u8,
    morph: u8,
    rigid: u8,
}

fn text(r: &mut Rd, h: &Hd, what: &str) -> R<String> {
    let at = r.p;
    let n = r.i32(what)?;
    if n < 0 {
        return Err(format!("{what}: negative text length {n} at byte {at}"));
    }
    let b = r.take(n as usize, what)?;
    if h.utf8 {
        match std::str::from_utf8(b) {
            Ok(s) => Ok(s.to_string()),
            Err(_) => {
                r.lossy_text = true;
                Ok(String::from_utf8_lossy(b).into_owned())
            }
        }
    } else {
        if b.len() % 2 != 0 {
            r.lossy_text = true;
        }
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        match String::from_utf16(&units) {
            Ok(s) => Ok(s),
            Err(_) => {
                r.lossy_text = true;
                Ok(String::from_utf16_lossy(&units))
            }
        }
    }
}

/// Signed index of `size` bytes (bone, texture, material, morph, rigid body).
fn sidx(r: &mut Rd, size: u8, what: &str) -> R<i32> {
    Ok(match size {
        1 => i32::from(r.i8(what)?),
        2 => i32::from(r.i16(what)?),
        _ => r.i32(what)?,
    })
}

/// Vertex index: unsigned at 1 and 2 bytes, signed 32-bit at 4.
fn vidx(r: &mut Rd, size: u8, what: &str) -> R<i64> {
    Ok(match size {
        1 => i64::from(r.u8(what)?),
        2 => i64::from(r.u16(what)?),
        _ => i64::from(r.i32(what)?),
    })
}

fn vidx_u32(r: &mut Rd, size: u8, what: &str) -> R<u32> {
    let at = r.p;
    let v = vidx(r, size, what)?;
    u32::try_from(v).map_err(|_| format!("{what}: negative vertex index {v} at byte {at}"))
}

pub fn parse(bytes: &[u8]) -> R<Model> {
    let mut r = Rd::new(bytes);
    let magic = r.take(4, "the PMX signature")?;
    if magic != b"PMX " {
        return Err("not a PMX file (no \"PMX \" signature)".into());
    }
    let version = r.f32("the PMX version")?;
    if version != 2.0 && version != 2.1 {
        return Err(format!("PMX version {version} is not supported (2.0 and 2.1 are)"));
    }
    let n_globals = r.u8("the globals count")? as usize;
    if n_globals < 8 {
        return Err(format!("the PMX header declares {n_globals} globals; 8 are required"));
    }
    let g = r.take(n_globals, "the header globals")?.to_vec();
    if g[0] > 1 {
        return Err(format!("text encoding {} is not 0 (UTF-16LE) or 1 (UTF-8)", g[0]));
    }
    if g[1] > 4 {
        return Err(format!("{} additional vec4 per vertex declared; at most 4 are allowed", g[1]));
    }
    for (i, what) in [(2, "vertex"), (3, "texture"), (4, "material"), (5, "bone"), (6, "morph"), (7, "rigid body")] {
        if !matches!(g[i], 1 | 2 | 4) {
            return Err(format!("{what} index size {} is not 1, 2 or 4", g[i]));
        }
    }
    let h = Hd { utf8: g[0] == 1, add_uv: g[1], vertex: g[2], texture: g[3], material: g[4], bone: g[5], morph: g[6], rigid: g[7] };
    let name = text(&mut r, &h, "the model name")?;
    let name_en = text(&mut r, &h, "the English model name")?;
    let comment = text(&mut r, &h, "the comment")?;
    let comment_en = text(&mut r, &h, "the English comment")?;

    // ---- vertices
    let nv = r.count_i32("the vertex count", 33)?;
    let mut vertices = Vec::with_capacity(nv);
    for _ in 0..nv {
        let w = "a vertex";
        let pos = r.v3(w)?;
        let normal = r.v3(w)?;
        let uv = r.v2(w)?;
        let mut add_uv = Vec::with_capacity(h.add_uv as usize);
        for _ in 0..h.add_uv {
            add_uv.push(r.v4(w)?);
        }
        let at = r.p;
        let deform = match r.u8("a vertex deform type")? {
            0 => Deform::Bdef1(sidx(&mut r, h.bone, w)?),
            1 => {
                let b = [sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?];
                Deform::Bdef2(b, r.f32(w)?)
            }
            2 => {
                let b = [sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?];
                Deform::Bdef4(b, r.v4(w)?)
            }
            3 => {
                let bones = [sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?];
                let wt = r.f32(w)?;
                Deform::Sdef { bones, w: wt, c: r.v3(w)?, r0: r.v3(w)?, r1: r.v3(w)? }
            }
            4 if version >= 2.1 => {
                let b = [sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?, sidx(&mut r, h.bone, w)?];
                Deform::Qdef(b, r.v4(w)?)
            }
            t => return Err(format!("unknown vertex deform type {t} at byte {at} (PMX {version})")),
        };
        let edge = r.f32(w)?;
        vertices.push(Vertex { pos, normal, uv, add_uv, deform, edge });
    }

    // ---- faces (the count is of indices, three per triangle)
    let ni = r.count_i32("the face index count", h.vertex as usize)?;
    let mut indices = Vec::with_capacity(ni);
    for _ in 0..ni {
        indices.push(vidx_u32(&mut r, h.vertex, "a face index")?);
    }

    // ---- textures
    let nt = r.count_i32("the texture count", 4)?;
    let mut textures = Vec::with_capacity(nt);
    for _ in 0..nt {
        textures.push(text(&mut r, &h, "a texture path")?);
    }

    // ---- materials
    let nm = r.count_i32("the material count", 4 * 4 + 50)?;
    let mut materials = Vec::with_capacity(nm);
    for _ in 0..nm {
        let w = "a material";
        let name = text(&mut r, &h, w)?;
        let name_en = text(&mut r, &h, w)?;
        let diffuse = r.v4(w)?;
        let specular = r.v3(w)?;
        let specular_power = r.f32(w)?;
        let ambient = r.v3(w)?;
        let flags = r.u8(w)?;
        let edge_color = r.v4(w)?;
        let edge_size = r.f32(w)?;
        let texture = sidx(&mut r, h.texture, w)?;
        let sphere = sidx(&mut r, h.texture, w)?;
        let sphere_mode = r.u8(w)?;
        let at = r.p;
        let toon = match r.u8(w)? {
            0 => Toon::Texture(sidx(&mut r, h.texture, w)?),
            1 => Toon::Shared(r.u8(w)?),
            t => return Err(format!("unknown toon reference {t} at byte {at}")),
        };
        let memo = text(&mut r, &h, w)?;
        let at = r.p;
        let count = r.i32(w)?;
        let index_count = u32::try_from(count).map_err(|_| format!("negative material face count {count} at byte {at}"))?;
        materials.push(Material {
            name,
            name_en,
            diffuse,
            specular,
            specular_power,
            ambient,
            flags,
            edge_color,
            edge_size,
            texture,
            sphere,
            sphere_mode,
            toon,
            memo,
            index_count,
            pmd_texture_field: None,
        });
    }

    // ---- bones
    let nb = r.count_i32("the bone count", 8 + 12 + 4 + 2)?;
    let mut bones = Vec::with_capacity(nb);
    for _ in 0..nb {
        let w = "a bone";
        let name = text(&mut r, &h, w)?;
        let name_en = text(&mut r, &h, w)?;
        let pos = r.v3(w)?;
        let parent = sidx(&mut r, h.bone, w)?;
        let layer = r.i32(w)?;
        let flags = r.u16(w)?;
        let tail = if flags & FLAG_TAIL_IS_BONE != 0 { Tail::Bone(sidx(&mut r, h.bone, w)?) } else { Tail::Offset(r.v3(w)?) };
        let append = if flags & (FLAG_APPEND_ROTATE | FLAG_APPEND_TRANSLATE) != 0 { Some((sidx(&mut r, h.bone, w)?, r.f32(w)?)) } else { None };
        let fixed_axis = if flags & FLAG_FIXED_AXIS != 0 { Some(r.v3(w)?) } else { None };
        let local_axis = if flags & FLAG_LOCAL_AXIS != 0 { Some((r.v3(w)?, r.v3(w)?)) } else { None };
        let external_parent = if flags & FLAG_EXTERNAL_PARENT != 0 { Some(r.i32(w)?) } else { None };
        let ik = if flags & FLAG_IK != 0 {
            let target = sidx(&mut r, h.bone, w)?;
            let loops = r.i32(w)?;
            let limit_angle = r.f32(w)?;
            let nl = r.count_i32("an IK link count", h.bone as usize + 1)?;
            let mut links = Vec::with_capacity(nl);
            for _ in 0..nl {
                let bone = sidx(&mut r, h.bone, w)?;
                let limits = if r.u8(w)? != 0 { Some((r.v3(w)?, r.v3(w)?)) } else { None };
                links.push(IkLink { bone, limits });
            }
            Some(Ik { target, loops, limit_angle, links })
        } else {
            None
        };
        bones.push(Bone { name, name_en, pos, parent, layer, flags, tail, append, fixed_axis, local_axis, external_parent, ik, pmd: None });
    }

    // ---- morphs
    let nmo = r.count_i32("the morph count", 8 + 2 + 4)?;
    let mut morphs = Vec::with_capacity(nmo);
    for _ in 0..nmo {
        let w = "a morph";
        let name = text(&mut r, &h, w)?;
        let name_en = text(&mut r, &h, w)?;
        let panel = r.u8(w)?;
        let at = r.p;
        let kind = r.u8(w)?;
        let data = match kind {
            0 => {
                let n = r.count_i32("a group morph size", h.morph as usize + 4)?;
                MorphData::Group((0..n).map(|_| Ok((sidx(&mut r, h.morph, w)?, r.f32(w)?))).collect::<R<_>>()?)
            }
            1 => {
                let n = r.count_i32("a vertex morph size", h.vertex as usize + 12)?;
                MorphData::Vertex((0..n).map(|_| Ok((vidx_u32(&mut r, h.vertex, w)?, r.v3(w)?))).collect::<R<_>>()?)
            }
            2 => {
                let n = r.count_i32("a bone morph size", h.bone as usize + 28)?;
                MorphData::Bone((0..n).map(|_| Ok((sidx(&mut r, h.bone, w)?, r.v3(w)?, r.v4(w)?))).collect::<R<_>>()?)
            }
            3..=7 => {
                let n = r.count_i32("a UV morph size", h.vertex as usize + 16)?;
                MorphData::Uv(kind - 3, (0..n).map(|_| Ok((vidx_u32(&mut r, h.vertex, w)?, r.v4(w)?))).collect::<R<_>>()?)
            }
            8 => {
                let n = r.count_i32("a material morph size", h.material as usize + 113)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(MaterialOffset {
                        material: sidx(&mut r, h.material, w)?,
                        op: r.u8(w)?,
                        diffuse: r.v4(w)?,
                        specular: r.v3(w)?,
                        specular_power: r.f32(w)?,
                        ambient: r.v3(w)?,
                        edge_color: r.v4(w)?,
                        edge_size: r.f32(w)?,
                        texture: r.v4(w)?,
                        sphere: r.v4(w)?,
                        toon: r.v4(w)?,
                    });
                }
                MorphData::Material(v)
            }
            9 if version >= 2.1 => {
                let n = r.count_i32("a flip morph size", h.morph as usize + 4)?;
                MorphData::Flip((0..n).map(|_| Ok((sidx(&mut r, h.morph, w)?, r.f32(w)?))).collect::<R<_>>()?)
            }
            10 if version >= 2.1 => {
                let n = r.count_i32("an impulse morph size", h.rigid as usize + 25)?;
                MorphData::Impulse((0..n).map(|_| Ok((sidx(&mut r, h.rigid, w)?, r.u8(w)?, r.v3(w)?, r.v3(w)?))).collect::<R<_>>()?)
            }
            t => return Err(format!("unknown morph type {t} at byte {at} (PMX {version})")),
        };
        morphs.push(Morph { name, name_en, panel, kind, data });
    }

    // Bone / morph names are needed for references in the records below.
    let mut m = Model {
        format: Format::Pmx,
        version,
        encoding: if h.utf8 { "utf-8" } else { "utf-16le" },
        additional_uv: h.add_uv,
        index_sizes: [h.vertex, h.texture, h.material, h.bone, h.morph, h.rigid],
        name,
        name_en,
        comment,
        comment_en,
        vertices,
        indices,
        textures,
        materials,
        bones,
        morphs,
        display_frames: vec![],
        rigid_bodies: vec![],
        joints: vec![],
        soft_bodies: vec![],
        pmd_extra: None,
        lossy_text: false,
        trailing_bytes: 0,
    };

    // ---- display frames
    let nf = r.count_i32("the display frame count", 8 + 1 + 4)?;
    for _ in 0..nf {
        let w = "a display frame";
        let name = text(&mut r, &h, w)?;
        let name_en = text(&mut r, &h, w)?;
        let special = r.u8(w)?;
        let n = r.count_i32("a display frame size", 2)?;
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            let at = r.p;
            match r.u8(w)? {
                0 => {
                    let i = sidx(&mut r, h.bone, w)?;
                    items.push(json!({ "bone": m.bone_ref(i) }));
                }
                1 => {
                    let i = sidx(&mut r, h.morph, w)?;
                    items.push(json!({ "morph": m.morph_ref(i) }));
                }
                t => return Err(format!("unknown display frame element type {t} at byte {at}")),
            }
        }
        m.display_frames.push(json!({ "name": name, "name_en": name_en, "special": special, "items": items }));
    }

    // ---- rigid bodies
    let nr = r.count_i32("the rigid body count", 8 + 1 + 2 + 1 + 48 + 20 + 1)?;
    for _ in 0..nr {
        let w = "a rigid body";
        let name = text(&mut r, &h, w)?;
        let name_en = text(&mut r, &h, w)?;
        let bone = sidx(&mut r, h.bone, w)?;
        let rec = json!({
            "name": name, "name_en": name_en, "bone": m.bone_ref(bone),
            "group": r.u8(w)?, "no_collision_mask": r.u16(w)?, "shape": r.u8(w)?,
            "size": fv(&r.v3(w)?), "position": fv(&r.v3(w)?), "rotation": fv(&r.v3(w)?),
            "mass": f(r.f32(w)?), "linear_damping": f(r.f32(w)?), "angular_damping": f(r.f32(w)?),
            "restitution": f(r.f32(w)?), "friction": f(r.f32(w)?), "mode": r.u8(w)?,
        });
        m.rigid_bodies.push(rec);
    }

    // ---- joints
    let nj = r.count_i32("the joint count", 8 + 1 + 2 * h.rigid as usize + 96)?;
    for _ in 0..nj {
        let w = "a joint";
        let name = text(&mut r, &h, w)?;
        let name_en = text(&mut r, &h, w)?;
        let rec = json!({
            "name": name, "name_en": name_en, "type": r.u8(w)?,
            "rigid_body_a": sidx(&mut r, h.rigid, w)?, "rigid_body_b": sidx(&mut r, h.rigid, w)?,
            "position": fv(&r.v3(w)?), "rotation": fv(&r.v3(w)?),
            "translation_min": fv(&r.v3(w)?), "translation_max": fv(&r.v3(w)?),
            "rotation_min": fv(&r.v3(w)?), "rotation_max": fv(&r.v3(w)?),
            "spring_translation": fv(&r.v3(w)?), "spring_rotation": fv(&r.v3(w)?),
        });
        m.joints.push(rec);
    }

    // ---- soft bodies (2.1; saba reads them only when bytes remain)
    if version >= 2.1 && !r.at_end() {
        let ns = r.count_i32("the soft body count", 8 + 1 + h.material as usize + 3 + 1 + 8 + 12 + 72 + 16 + 12 + 8)?;
        for _ in 0..ns {
            let w = "a soft body";
            let name = text(&mut r, &h, w)?;
            let name_en = text(&mut r, &h, w)?;
            let shape = r.u8(w)?;
            let material = sidx(&mut r, h.material, w)?;
            let group = r.u8(w)?;
            let no_collision_mask = r.u16(w)?;
            let flags = r.u8(w)?;
            let blink_distance = r.i32(w)?;
            let clusters = r.i32(w)?;
            let total_mass = f(r.f32(w)?);
            let margin = f(r.f32(w)?);
            let aero_model = r.i32(w)?;
            let mut config = serde_json::Map::new();
            for k in [
                "VCF",
                "DP",
                "DG",
                "LF",
                "PR",
                "VC",
                "DF",
                "MT",
                "CHR",
                "KHR",
                "SHR",
                "AHR",
                "SRHR_CL",
                "SKHR_CL",
                "SSHR_CL",
                "SR_SPLT_CL",
                "SK_SPLT_CL",
                "SS_SPLT_CL",
            ] {
                config.insert(k.into(), f(r.f32(w)?));
            }
            for k in ["V_IT", "P_IT", "D_IT", "C_IT"] {
                config.insert(k.into(), J::from(r.i32(w)?));
            }
            // LST / AST / VST: float in saba, int in the felixjones notes;
            // the raw 4 bytes are kept as both readings (ADR-0061, Disagreements).
            for k in ["LST", "AST", "VST"] {
                let b = r.take(4, w)?;
                let bits = [b[0], b[1], b[2], b[3]];
                config.insert(k.into(), json!({ "f32": f(f32::from_le_bytes(bits)), "i32": i32::from_le_bytes(bits) }));
            }
            let na = r.count_i32("a soft body anchor count", h.rigid as usize + h.vertex as usize + 1)?;
            let mut anchors = Vec::with_capacity(na);
            for _ in 0..na {
                anchors.push(json!({ "rigid_body": sidx(&mut r, h.rigid, w)?, "vertex": vidx(&mut r, h.vertex, w)?, "near_mode": r.u8(w)? }));
            }
            let np = r.count_i32("a soft body pin count", h.vertex as usize)?;
            let mut pins = Vec::with_capacity(np);
            for _ in 0..np {
                pins.push(vidx(&mut r, h.vertex, w)?);
            }
            m.soft_bodies.push(json!({
                "name": name, "name_en": name_en, "shape": shape, "material": material, "group": group,
                "no_collision_mask": no_collision_mask, "flags": flags, "blink_distance": blink_distance,
                "clusters": clusters, "total_mass": total_mass, "collision_margin": margin, "aero_model": aero_model,
                "config": config, "anchors": anchors, "pinned_vertices": pins,
            }));
        }
    }
    m.trailing_bytes = r.remaining();
    m.lossy_text = r.lossy_text;
    Ok(m)
}
