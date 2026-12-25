//! PMD (Polygon Model Data, MMD's original model format) reader into the
//! shared [`Model`] (ADR-0061, Sources, cites every record).
//!
//! Fixed-size records, Shift-JIS names in NUL-padded fields. Required:
//! header, vertices (38 bytes), face indices (u16), materials (70 bytes),
//! bones (39 bytes), IK records, morphs ("skins": the first is the base
//! whose entries index model vertices; the others index the base), morph
//! and bone display lists. Optional, in this order, each only when bytes
//! remain: the English block, ten 100-byte toon texture names, rigid
//! bodies (83 bytes) and joints (124 bytes).

use crate::bin::{R, Rd};
use crate::model::*;
use serde_json::{Value as J, json};

fn none16(v: u16) -> i32 {
    if v == 0xFFFF { -1 } else { i32::from(v) }
}

pub fn parse(bytes: &[u8]) -> R<Model> {
    let mut r = Rd::new(bytes);
    if r.take(3, "the PMD signature")? != b"Pmd" {
        return Err("not a PMD file (no \"Pmd\" signature)".into());
    }
    let version = r.f32("the PMD version")?;
    if version != 1.0 {
        return Err(format!("PMD version {version} is not supported (1.0 is)"));
    }
    let (name, _) = r.sjis(20, "the model name")?;
    let (comment, _) = r.sjis(256, "the comment")?;

    let nv = r.count_u32("the vertex count", 38)?;
    let mut vertices = Vec::with_capacity(nv);
    for _ in 0..nv {
        let w = "a vertex";
        let pos = r.v3(w)?;
        let normal = r.v3(w)?;
        let uv = r.v2(w)?;
        let b = [none16(r.u16(w)?), none16(r.u16(w)?)];
        let weight = f32::from(r.u8(w)?) / 100.0;
        let edge = f32::from(r.u8(w)?);
        vertices.push(Vertex { pos, normal, uv, add_uv: vec![], deform: Deform::Bdef2(b, weight), edge });
    }

    let ni = r.count_u32("the face index count", 2)?;
    let indices = (0..ni).map(|_| r.u16("a face index").map(u32::from)).collect::<R<Vec<_>>>()?;

    let nm = r.count_u32("the material count", 70)?;
    let mut textures: Vec<String> = vec![];
    let tex_index = |p: &str, textures: &mut Vec<String>| -> i32 {
        if p.is_empty() {
            return -1;
        }
        match textures.iter().position(|t| t == p) {
            Some(i) => i as i32,
            None => {
                textures.push(p.to_string());
                (textures.len() - 1) as i32
            }
        }
    };
    let mut materials = Vec::with_capacity(nm);
    let mut pmd_materials = Vec::with_capacity(nm);
    for i in 0..nm {
        let w = "a material";
        let rgb = r.v3(w)?;
        let alpha = r.f32(w)?;
        let specular_power = r.f32(w)?;
        let specular = r.v3(w)?;
        let ambient = r.v3(w)?;
        let toon_index = r.u8(w)?;
        let edge_flag = r.u8(w)?;
        let index_count = r.u32(w)?;
        let (field, _) = r.sjis(20, w)?;
        // three.js MMDLoader: "<texture>*<sphere>", sphere mode from the
        // second name's extension (.sph multiply, otherwise add).
        let mut parts = field.splitn(2, '*');
        let main = parts.next().unwrap_or("").to_string();
        let sph = parts.next().map(str::to_string);
        let texture = tex_index(&main, &mut textures);
        let (sphere, sphere_mode) = match &sph {
            Some(s) if !s.is_empty() => (tex_index(s, &mut textures), if s.to_ascii_lowercase().ends_with(".sph") { 1 } else { 2 }),
            _ => (-1, 0),
        };
        pmd_materials.push(json!({ "toon_index": toon_index, "edge_flag": edge_flag, "texture_field": field }));
        materials.push(Material {
            name: format!("material_{i}"),
            name_en: String::new(),
            diffuse: [rgb[0], rgb[1], rgb[2], alpha],
            specular,
            specular_power,
            ambient,
            flags: if edge_flag == 1 { 0x10 } else { 0 },
            edge_color: [0.0, 0.0, 0.0, 1.0],
            edge_size: 1.0,
            texture,
            sphere,
            sphere_mode,
            toon: if toon_index == 0xFF { Toon::Texture(-1) } else { Toon::Shared(toon_index) },
            memo: String::new(),
            index_count,
            pmd_texture_field: Some(field),
        });
    }

    let nb = r.u16("the bone count")? as usize;
    r.check_count(nb, "the bone count", 39, r.p)?;
    let mut bones = Vec::with_capacity(nb);
    for _ in 0..nb {
        let w = "a bone";
        let (name, _) = r.sjis(20, w)?;
        let parent = none16(r.u16(w)?);
        let tail = none16(r.u16(w)?);
        let kind = r.u8(w)?;
        let ik_parent = none16(r.u16(w)?);
        let pos = r.v3(w)?;
        // PMD has no flag word: the tail is always a bone index; type 1
        // (rotate + move) and 2 (IK) bones translate (ADR-0061, Sources: [saba], [three] PMD bones).
        let mut flags = FLAG_TAIL_IS_BONE | FLAG_ROTATE;
        if matches!(kind, 1 | 2) {
            flags |= FLAG_TRANSLATE;
        }
        bones.push(Bone {
            name,
            name_en: String::new(),
            pos,
            parent,
            layer: 0,
            flags,
            tail: Tail::Bone(tail),
            append: None,
            fixed_axis: None,
            local_axis: None,
            external_parent: None,
            ik: None,
            pmd: Some((kind, ik_parent)),
        });
    }

    let nik = r.u16("the IK count")? as usize;
    r.check_count(nik, "the IK count", 11, r.p)?;
    let mut extra_ik = vec![];
    for _ in 0..nik {
        let w = "an IK record";
        let node = i32::from(r.u16(w)?);
        let target = i32::from(r.u16(w)?);
        let n = r.u8(w)? as usize;
        let loops = i32::from(r.u16(w)?);
        let limit_angle = r.f32(w)?;
        let links = (0..n).map(|_| Ok(IkLink { bone: i32::from(r.u16(w)?), limits: None })).collect::<R<Vec<_>>>()?;
        let ik = Ik { target, loops, limit_angle, links };
        match usize::try_from(node).ok().and_then(|i| bones.get_mut(i)) {
            Some(b) if b.ik.is_none() => {
                b.ik = Some(ik);
                b.flags |= FLAG_IK;
            }
            _ => extra_ik.push(json!({ "ik_bone": node, "target": target, "loops": loops, "limit_angle": f(limit_angle), "links": ik.links.iter().map(|l| l.bone).collect::<Vec<_>>() })),
        }
    }

    let nmo = r.u16("the morph count")? as usize;
    r.check_count(nmo, "the morph count", 25, r.p)?;
    // (name, kind, (vertex or base index, offset) entries).
    type RawMorph = (String, u8, Vec<(u32, [f32; 3])>);
    let mut raw_morphs: Vec<RawMorph> = Vec::with_capacity(nmo);
    for _ in 0..nmo {
        let w = "a morph";
        let (name, _) = r.sjis(20, w)?;
        let n = r.count_u32("a morph vertex count", 1 + 16)?;
        let kind = r.u8(w)?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push((r.u32(w)?, r.v3(w)?));
        }
        raw_morphs.push((name, kind, v));
    }

    let nmd = r.u8("the morph display count")? as usize;
    let morph_display = (0..nmd).map(|_| r.u16("a morph display entry")).collect::<R<Vec<_>>>()?;
    let nbdn = r.u8("the bone display name count")? as usize;
    let bone_display_names = (0..nbdn).map(|_| r.sjis(50, "a bone display name").map(|s| s.0)).collect::<R<Vec<_>>>()?;
    let nbd = r.count_u32("the bone display count", 3)?;
    let bone_display = (0..nbd).map(|_| Ok((r.u16("a bone display entry")?, r.u8("a bone display entry")?))).collect::<R<Vec<_>>>()?;

    // ---- optional blocks
    let mut name_en = String::new();
    let mut comment_en = String::new();
    let mut morph_names_en: Vec<String> = vec![];
    let mut display_names_en: Vec<String> = vec![];
    let mut has_english = false;
    if !r.at_end() && r.u8("the English flag")? != 0 {
        has_english = true;
        name_en = r.sjis(20, "the English model name")?.0;
        comment_en = r.sjis(256, "the English comment")?.0;
        for b in &mut bones {
            b.name_en = r.sjis(20, "an English bone name")?.0;
        }
        for _ in 1..raw_morphs.len() {
            morph_names_en.push(r.sjis(20, "an English morph name")?.0);
        }
        for _ in 0..bone_display_names.len() {
            display_names_en.push(r.sjis(50, "an English bone display name")?.0);
        }
    }
    let mut toon_names = vec![];
    if !r.at_end() {
        for _ in 0..10 {
            toon_names.push(r.sjis(100, "a toon texture name")?.0);
        }
    }

    // Morphs: the base morph (type 0) carries the model vertex index of
    // every morphed vertex; the other morphs index the base list.
    let mut morphs = vec![];
    let mut base: Vec<(u32, [f32; 3])> = vec![];
    let mut bad_base_refs = 0usize;
    for (i, (name, kind, v)) in raw_morphs.iter().enumerate() {
        if i == 0 && *kind == 0 {
            base = v.clone();
            continue;
        }
        let mut out = Vec::with_capacity(v.len());
        for (k, d) in v {
            match base.get(*k as usize) {
                Some((vi, _)) => out.push((*vi, *d)),
                None => bad_base_refs += 1,
            }
        }
        let en = if i >= 1 { morph_names_en.get(i - 1).cloned().unwrap_or_default() } else { String::new() };
        morphs.push(Morph { name: name.clone(), name_en: en, panel: *kind, kind: 1, data: MorphData::Vertex(out) });
    }
    let has_base = raw_morphs.first().is_some_and(|m| m.1 == 0);

    let mut m = Model {
        format: Format::Pmd,
        version,
        encoding: "shift_jis",
        additional_uv: 0,
        index_sizes: [2, 1, 1, 2, 2, 2],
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

    // Display frames in PMX shape: the morph list, then one frame per bone
    // display name (frame 0 is MMD's implicit centre frame).
    let morph_shift = i32::from(has_base);
    let items: Vec<J> = morph_display.iter().map(|&i| json!({ "morph": m.morph_ref(i32::from(i) - morph_shift) })).collect();
    m.display_frames.push(json!({ "name": "表情", "name_en": "Exp", "special": 1, "items": items }));
    for (k, n) in bone_display_names.iter().enumerate() {
        let items: Vec<J> = bone_display.iter().filter(|(_, fr)| usize::from(*fr) == k + 1).map(|(b, _)| json!({ "bone": m.bone_ref(none16(*b)) })).collect();
        m.display_frames.push(
            json!({ "name": n.trim_end_matches(['\n', '\r']), "name_en": display_names_en.get(k).cloned().unwrap_or_default(), "special": 0, "items": items }),
        );
    }
    let centre: Vec<J> = bone_display.iter().filter(|(_, fr)| *fr == 0).map(|(b, _)| json!({ "bone": m.bone_ref(none16(*b)) })).collect();
    if !centre.is_empty() {
        m.display_frames.insert(0, json!({ "name": "Root", "name_en": "Root", "special": 1, "items": centre }));
    }

    if !r.at_end() {
        let n = r.count_u32("the rigid body count", 83)?;
        for _ in 0..n {
            let w = "a rigid body";
            let (name, _) = r.sjis(20, w)?;
            let bone = none16(r.u16(w)?);
            let rec = json!({
                "name": name, "name_en": "", "bone": m.bone_ref(bone),
                "group": r.u8(w)?, "no_collision_mask": r.u16(w)?, "shape": r.u8(w)?,
                "size": fv(&r.v3(w)?), "position": fv(&r.v3(w)?), "rotation": fv(&r.v3(w)?),
                "mass": f(r.f32(w)?), "linear_damping": f(r.f32(w)?), "angular_damping": f(r.f32(w)?),
                "restitution": f(r.f32(w)?), "friction": f(r.f32(w)?), "mode": r.u8(w)?,
            });
            m.rigid_bodies.push(rec);
        }
    }
    if !r.at_end() {
        let n = r.count_u32("the joint count", 124)?;
        for _ in 0..n {
            let w = "a joint";
            let (name, _) = r.sjis(20, w)?;
            let rec = json!({
                "name": name, "name_en": "", "type": 0,
                "rigid_body_a": r.u32(w)?, "rigid_body_b": r.u32(w)?,
                "position": fv(&r.v3(w)?), "rotation": fv(&r.v3(w)?),
                "translation_min": fv(&r.v3(w)?), "translation_max": fv(&r.v3(w)?),
                "rotation_min": fv(&r.v3(w)?), "rotation_max": fv(&r.v3(w)?),
                "spring_translation": fv(&r.v3(w)?), "spring_rotation": fv(&r.v3(w)?),
            });
            m.joints.push(rec);
        }
    }
    m.pmd_extra = Some(json!({
        "has_english": has_english,
        "base_morph": { "name": raw_morphs.first().filter(|_| has_base).map(|b| b.0.clone()), "vertices": base.len() },
        "bad_base_refs": bad_base_refs,
        "materials": pmd_materials,
        "toon_textures": toon_names,
        "extra_ik": extra_ik,
        "bone_display_names": bone_display_names,
    }));
    m.trailing_bytes = r.remaining();
    m.lossy_text = r.lossy_text;
    Ok(m)
}
