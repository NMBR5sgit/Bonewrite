//! The PMX 2.0 / 2.1 and VMD encoders (ADR-0061 layouts, ADR-0064).
//!
//! `pmx` serialises a [`Model`] and `vmd` a [`Motion`], field for field
//! the inverse of `pmx::parse` and `vmd::parse`; the exporter
//! ([`crate::write`], [`crate::write_vmd`]) builds those values from the
//! IR and the tests check `parse(encode(x)) == x`. Text is UTF-16LE or
//! UTF-8 as `Model::encoding` says; VMD names are Shift-JIS bytes.

use crate::bin::sjis_bytes;
use crate::model::*;
use crate::vmd::Motion;
use serde_json::Value as J;

#[derive(Default)]
pub struct W {
    pub b: Vec<u8>,
    pub utf8: bool,
}

impl W {
    pub fn u8(&mut self, v: u8) {
        self.b.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.b.extend(v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.b.extend(v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.b.extend(v.to_le_bytes());
    }
    pub fn f32(&mut self, v: f32) {
        self.b.extend(v.to_le_bytes());
    }
    pub fn fs(&mut self, v: &[f32]) {
        for x in v {
            self.f32(*x);
        }
    }
    pub fn text(&mut self, s: &str) {
        let bytes: Vec<u8> = if self.utf8 { s.as_bytes().to_vec() } else { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        self.i32(bytes.len() as i32);
        self.b.extend(bytes);
    }
    /// Signed index of 1, 2 or 4 bytes.
    pub fn idx(&mut self, size: u8, v: i32) {
        match size {
            1 => self.b.push(v as i8 as u8),
            2 => self.b.extend((v as i16).to_le_bytes()),
            _ => self.i32(v),
        }
    }
    /// Vertex index: unsigned at 1 and 2 bytes.
    pub fn vidx(&mut self, size: u8, v: u32) {
        match size {
            1 => self.b.push(v as u8),
            2 => self.b.extend((v as u16).to_le_bytes()),
            _ => self.i32(v as i32),
        }
    }
    /// Fixed-size NUL-padded Shift-JIS field, cut at the byte (as MMD does).
    pub fn sjis(&mut self, s: &str, n: usize) {
        let mut b = sjis_bytes(s);
        b.truncate(n);
        b.resize(n, 0);
        self.b.extend(b);
    }
}

fn jf(v: &J) -> f32 {
    v.as_f64().unwrap_or(0.0) as f32
}
fn jv(v: &J) -> Vec<f32> {
    v.as_array().map(|a| a.iter().map(jf).collect()).unwrap_or_default()
}
fn ji(v: &J) -> i32 {
    v.as_i64().unwrap_or(-1) as i32
}

/// Serialise a PMX model (the inverse of `pmx::parse`).
pub fn pmx(m: &Model) -> Vec<u8> {
    let [sv, st, sm, sb, smo, sr] = m.index_sizes;
    let mut w = W { b: vec![], utf8: m.encoding == "utf-8" };
    w.b.extend(b"PMX ");
    w.f32(m.version);
    w.u8(8);
    w.b.extend([u8::from(w.utf8), m.additional_uv, sv, st, sm, sb, smo, sr]);
    for s in [&m.name, &m.name_en, &m.comment, &m.comment_en] {
        w.text(s);
    }
    w.i32(m.vertices.len() as i32);
    for v in &m.vertices {
        w.fs(&v.pos);
        w.fs(&v.normal);
        w.fs(&v.uv);
        for a in &v.add_uv {
            w.fs(a);
        }
        match &v.deform {
            Deform::Bdef1(b) => {
                w.u8(0);
                w.idx(sb, *b);
            }
            Deform::Bdef2(b, x) => {
                w.u8(1);
                w.idx(sb, b[0]);
                w.idx(sb, b[1]);
                w.f32(*x);
            }
            Deform::Bdef4(b, x) => {
                w.u8(2);
                for i in b {
                    w.idx(sb, *i);
                }
                w.fs(x);
            }
            Deform::Sdef { bones, w: x, c, r0, r1 } => {
                w.u8(3);
                w.idx(sb, bones[0]);
                w.idx(sb, bones[1]);
                w.f32(*x);
                w.fs(c);
                w.fs(r0);
                w.fs(r1);
            }
            Deform::Qdef(b, x) => {
                w.u8(4);
                for i in b {
                    w.idx(sb, *i);
                }
                w.fs(x);
            }
        }
        w.f32(v.edge);
    }
    w.i32(m.indices.len() as i32);
    for i in &m.indices {
        w.vidx(sv, *i);
    }
    w.i32(m.textures.len() as i32);
    for t in &m.textures {
        w.text(t);
    }
    w.i32(m.materials.len() as i32);
    for x in &m.materials {
        w.text(&x.name);
        w.text(&x.name_en);
        w.fs(&x.diffuse);
        w.fs(&x.specular);
        w.f32(x.specular_power);
        w.fs(&x.ambient);
        w.u8(x.flags);
        w.fs(&x.edge_color);
        w.f32(x.edge_size);
        w.idx(st, x.texture);
        w.idx(st, x.sphere);
        w.u8(x.sphere_mode);
        match x.toon {
            Toon::Texture(i) => {
                w.u8(0);
                w.idx(st, i);
            }
            Toon::Shared(k) => {
                w.u8(1);
                w.u8(k);
            }
        }
        w.text(&x.memo);
        w.i32(x.index_count as i32);
    }
    w.i32(m.bones.len() as i32);
    for b in &m.bones {
        w.text(&b.name);
        w.text(&b.name_en);
        w.fs(&b.pos);
        w.idx(sb, b.parent);
        w.i32(b.layer);
        w.u16(b.flags);
        match b.tail {
            Tail::Bone(i) => w.idx(sb, i),
            Tail::Offset(o) => w.fs(&o),
        }
        if let Some((s, r)) = b.append {
            w.idx(sb, s);
            w.f32(r);
        }
        if let Some(a) = b.fixed_axis {
            w.fs(&a);
        }
        if let Some((x, z)) = b.local_axis {
            w.fs(&x);
            w.fs(&z);
        }
        if let Some(k) = b.external_parent {
            w.i32(k);
        }
        if let Some(ik) = &b.ik {
            w.idx(sb, ik.target);
            w.i32(ik.loops);
            w.f32(ik.limit_angle);
            w.i32(ik.links.len() as i32);
            for l in &ik.links {
                w.idx(sb, l.bone);
                match l.limits {
                    Some((lo, hi)) => {
                        w.u8(1);
                        w.fs(&lo);
                        w.fs(&hi);
                    }
                    None => w.u8(0),
                }
            }
        }
    }
    w.i32(m.morphs.len() as i32);
    for mo in &m.morphs {
        w.text(&mo.name);
        w.text(&mo.name_en);
        w.u8(mo.panel);
        w.u8(mo.kind);
        match &mo.data {
            MorphData::Group(v) | MorphData::Flip(v) => {
                w.i32(v.len() as i32);
                for (i, x) in v {
                    w.idx(smo, *i);
                    w.f32(*x);
                }
            }
            MorphData::Vertex(v) => {
                w.i32(v.len() as i32);
                for (i, d) in v {
                    w.vidx(sv, *i);
                    w.fs(d);
                }
            }
            MorphData::Bone(v) => {
                w.i32(v.len() as i32);
                for (i, t, r) in v {
                    w.idx(sb, *i);
                    w.fs(t);
                    w.fs(r);
                }
            }
            MorphData::Uv(_, v) => {
                w.i32(v.len() as i32);
                for (i, d) in v {
                    w.vidx(sv, *i);
                    w.fs(d);
                }
            }
            MorphData::Material(v) => {
                w.i32(v.len() as i32);
                for o in v {
                    w.idx(sm, o.material);
                    w.u8(o.op);
                    w.fs(&o.diffuse);
                    w.fs(&o.specular);
                    w.f32(o.specular_power);
                    w.fs(&o.ambient);
                    w.fs(&o.edge_color);
                    w.f32(o.edge_size);
                    w.fs(&o.texture);
                    w.fs(&o.sphere);
                    w.fs(&o.toon);
                }
            }
            MorphData::Impulse(v) => {
                w.i32(v.len() as i32);
                for (rb, local, vel, tq) in v {
                    w.idx(sr, *rb);
                    w.u8(*local);
                    w.fs(vel);
                    w.fs(tq);
                }
            }
        }
    }
    w.i32(m.display_frames.len() as i32);
    for d in &m.display_frames {
        w.text(d["name"].as_str().unwrap_or(""));
        w.text(d["name_en"].as_str().unwrap_or(""));
        w.u8(d["special"].as_u64().unwrap_or(0) as u8);
        let items = d["items"].as_array().cloned().unwrap_or_default();
        w.i32(items.len() as i32);
        for it in items {
            if let Some(b) = it.get("bone") {
                w.u8(0);
                w.idx(sb, ji(&b["index"]));
            } else {
                w.u8(1);
                w.idx(smo, ji(&it["morph"]["index"]));
            }
        }
    }
    w.i32(m.rigid_bodies.len() as i32);
    for r in &m.rigid_bodies {
        w.text(r["name"].as_str().unwrap_or(""));
        w.text(r["name_en"].as_str().unwrap_or(""));
        w.idx(sb, ji(&r["bone"]["index"]));
        w.u8(r["group"].as_u64().unwrap_or(0) as u8);
        w.u16(r["no_collision_mask"].as_u64().unwrap_or(0) as u16);
        w.u8(r["shape"].as_u64().unwrap_or(0) as u8);
        for k in ["size", "position", "rotation"] {
            w.fs(&jv(&r[k]));
        }
        for k in ["mass", "linear_damping", "angular_damping", "restitution", "friction"] {
            w.f32(jf(&r[k]));
        }
        w.u8(r["mode"].as_u64().unwrap_or(0) as u8);
    }
    w.i32(m.joints.len() as i32);
    for j in &m.joints {
        w.text(j["name"].as_str().unwrap_or(""));
        w.text(j["name_en"].as_str().unwrap_or(""));
        w.u8(j["type"].as_u64().unwrap_or(0) as u8);
        w.idx(sr, ji(&j["rigid_body_a"]));
        w.idx(sr, ji(&j["rigid_body_b"]));
        for k in ["position", "rotation", "translation_min", "translation_max", "rotation_min", "rotation_max", "spring_translation", "spring_rotation"] {
            w.fs(&jv(&j[k]));
        }
    }
    if m.version >= 2.1 {
        w.i32(m.soft_bodies.len() as i32);
        for s in &m.soft_bodies {
            w.text(s["name"].as_str().unwrap_or(""));
            w.text(s["name_en"].as_str().unwrap_or(""));
            w.u8(s["shape"].as_u64().unwrap_or(0) as u8);
            w.idx(sm, ji(&s["material"]));
            w.u8(s["group"].as_u64().unwrap_or(0) as u8);
            w.u16(s["no_collision_mask"].as_u64().unwrap_or(0) as u16);
            w.u8(s["flags"].as_u64().unwrap_or(0) as u8);
            w.i32(ji(&s["blink_distance"]));
            w.i32(ji(&s["clusters"]));
            w.f32(jf(&s["total_mass"]));
            w.f32(jf(&s["collision_margin"]));
            w.i32(ji(&s["aero_model"]));
            let c = &s["config"];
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
                w.f32(jf(&c[k]));
            }
            for k in ["V_IT", "P_IT", "D_IT", "C_IT"] {
                w.i32(ji(&c[k]));
            }
            for k in ["LST", "AST", "VST"] {
                w.i32(ji(&c[k]["i32"]));
            }
            let anchors = s["anchors"].as_array().cloned().unwrap_or_default();
            w.i32(anchors.len() as i32);
            for a in anchors {
                w.idx(sr, ji(&a["rigid_body"]));
                w.vidx(sv, a["vertex"].as_u64().unwrap_or(0) as u32);
                w.u8(a["near_mode"].as_u64().unwrap_or(0) as u8);
            }
            let pins = s["pinned_vertices"].as_array().cloned().unwrap_or_default();
            w.i32(pins.len() as i32);
            for p in pins {
                w.vidx(sv, p.as_u64().unwrap_or(0) as u32);
            }
        }
    }
    w.b
}

/// Serialise a VMD motion (the inverse of `vmd::parse`).
/// Linear interpolation block: control points (20, 20) and (107, 107)
/// for all four curves (X, Y, Z, rotation).
pub fn linear_interp() -> [u8; 64] {
    let mut b = [0u8; 64];
    for c in 0..4 {
        b[c] = 20;
        b[c + 4] = 20;
        b[c + 8] = 107;
        b[c + 12] = 107;
    }
    // MMD repeats the block shifted by one byte per row; the readers only
    // use the first row.
    for row in 1..4 {
        for i in 0..16 {
            b[row * 16 + i] = if i + row < 16 { b[i + row] } else { 0 };
        }
    }
    b
}

pub fn vmd(v: &Motion) -> Vec<u8> {
    let mut w = W::default();
    let mut magic = crate::vmd::MAGIC.to_vec();
    magic.resize(30, 0);
    w.b.extend(magic);
    w.sjis(&v.model_name, 20);
    w.u32(v.bones.len() as u32);
    for k in &v.bones {
        let mut n = k.name_bytes.clone();
        n.resize(15, 0);
        w.b.extend(n);
        w.u32(k.frame);
        w.fs(&k.pos);
        w.fs(&k.rot);
        w.b.extend(k.interp);
    }
    w.u32(v.morphs.len() as u32);
    for k in &v.morphs {
        let mut n = k.name_bytes.clone();
        n.resize(15, 0);
        w.b.extend(n);
        w.u32(k.frame);
        w.f32(k.weight);
    }
    w.u32(v.cameras.len() as u32);
    for c in &v.cameras {
        w.u32(c.frame);
        w.f32(c.distance);
        w.fs(&c.pos);
        w.fs(&c.rot);
        w.b.extend(c.interp);
        w.u32(c.fov);
        w.u8(c.perspective);
    }
    w.u32(v.lights.len() as u32);
    for l in &v.lights {
        w.u32(l.frame);
        w.fs(&l.color);
        w.fs(&l.pos);
    }
    w.u32(v.shadows.len() as u32);
    for s in &v.shadows {
        w.u32(s.frame);
        w.u8(s.mode);
        w.f32(s.distance);
    }
    w.u32(v.iks.len() as u32);
    for k in &v.iks {
        w.u32(k.frame);
        w.u8(k.show);
        w.u32(k.iks.len() as u32);
        for (n, e) in &k.iks {
            w.sjis(n, 20);
            w.u8(*e);
        }
    }
    w.b
}
