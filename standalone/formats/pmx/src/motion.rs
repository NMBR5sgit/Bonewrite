//! VMD motion → IR animation clip (ADR-0061, VMD).
//!
//! Bone keys are matched to the model's bones by Japanese name (on the
//! Shift-JIS bytes, which VMD cuts to 15). A key's rotation `q` and offset
//! `d` (MMD space, relative to the bone's rest) become the absolute local
//! rotation `A_p⁻¹ q A_i` and translation `rest.t + A_p⁻¹ d` of the IR bone
//! (see [`crate::read`]). Each segment uses the Bezier curves stored with
//! its later key (MMDAgent, three.js); a non-linear curve is resampled at
//! every whole frame between the keys into linear keys. Morph keys become
//! one linear weights channel per mesh; group morphs expand onto their
//! vertex-morph members.

use crate::bin::sjis_truncate;
use crate::model::*;
use crate::read::{Built, Skel, Tally, cpos, cquat, dot4, flatten_group, name_index, unique_names};
use crate::vmd::{self, BoneKey, Motion};
use bw_math::{QUAT_IDENTITY, Quat, add, quat_conj, quat_mul, quat_rotate, quat_slerp};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

pub const FPS: f64 = 30.0;

/// Resolve a VMD name to a source index: exact decoded name first, then
/// the 15-byte Shift-JIS prefix. Returns (index, ambiguous).
fn lookup(names: &[String], index: &std::collections::HashMap<Vec<u8>, Vec<usize>>, name: &str, bytes: &[u8]) -> Option<(usize, bool)> {
    if let Some(i) = names.iter().position(|n| n == name) {
        return Some((i, false));
    }
    let c = index.get(bytes)?;
    c.first().map(|&i| (i, c.len() > 1))
}

fn bone_key_json(k: &BoneKey) -> J {
    json!({ "name": k.name, "frame": k.frame, "position": fv(&k.pos), "rotation": fv(&k.rot), "interpolation": k.interp.to_vec() })
}

/// One bone's keys as (frame, MMD offset, MMD rotation), resampled where
/// a curve is not linear. Returns the samples and whether resampling
/// happened.
fn sample_bone(keys: &[&BoneKey], with_translation: bool) -> (Vec<(f64, [f64; 3], Quat)>, bool) {
    let q_of = |k: &BoneKey| {
        let q = k.rot.map(f64::from);
        bw_math::quat_normalize(q).unwrap_or(QUAT_IDENTITY)
    };
    let p_of = |k: &BoneKey| k.pos.map(f64::from);
    let mut out = vec![(f64::from(keys[0].frame), p_of(keys[0]), q_of(keys[0]))];
    let mut resampled = false;
    for w in keys.windows(2) {
        let (k0, k1) = (w[0], w[1]);
        let (f0, f1) = (k0.frame, k1.frame);
        let curves: Vec<[f64; 4]> = (0..4).map(|c| vmd::bone_curve(&k1.interp, c)).collect();
        let nonlinear = !vmd::is_linear(&curves[3]) || (with_translation && curves[..3].iter().any(|c| !vmd::is_linear(c)));
        if nonlinear && f1 > f0 + 1 {
            resampled = true;
            let (p0, p1, q0, q1) = (p_of(k0), p_of(k1), q_of(k0), q_of(k1));
            for fr in f0 + 1..f1 {
                let s = f64::from(fr - f0) / f64::from(f1 - f0);
                let ev = |c: &[f64; 4]| vmd::bezier_eval(c[0], c[1], c[2], c[3], s);
                let q = quat_slerp(q0, q1, ev(&curves[3]));
                let p = [0, 1, 2].map(|c| p0[c] + (p1[c] - p0[c]) * ev(&curves[c]));
                out.push((f64::from(fr), p, q));
            }
        }
        out.push((f64::from(f1), p_of(k1), q_of(k1)));
    }
    (out, resampled)
}

/// Piecewise-linear value of sorted `(frame, value)` keys, clamped.
fn sample_linear(keys: &[(u32, f32)], fr: u32) -> f64 {
    match keys.iter().position(|k| k.0 >= fr) {
        None => f64::from(keys.last().map_or(0.0, |k| k.1)),
        Some(0) => f64::from(keys[0].1),
        Some(i) => {
            let (a, b) = (keys[i - 1], keys[i]);
            let s = f64::from(fr - a.0) / f64::from(b.0 - a.0);
            f64::from(a.1) + (f64::from(b.1) - f64::from(a.1)) * s
        }
    }
}

/// Sort by frame, keeping the last of keys sharing a frame.
fn dedupe<T: Clone>(mut v: Vec<(u32, usize, T)>) -> (Vec<(u32, T)>, usize) {
    v.sort_by_key(|e| (e.0, e.1));
    let mut out: Vec<(u32, T)> = vec![];
    let mut dups = 0;
    for (fr, _, x) in v {
        match out.last_mut() {
            Some(l) if l.0 == fr => {
                *l = (fr, x);
                dups += 1;
            }
            _ => out.push((fr, x)),
        }
    }
    (out, dups)
}

/// A skeleton with one root bone per bone track (no model given).
pub(crate) fn track_skel(v: &Motion, s: f64) -> Skel {
    let mut src: Vec<String> = vec![];
    for k in &v.bones {
        if !src.contains(&k.name) {
            src.push(k.name.clone());
        }
    }
    let n = src.len();
    let (names, _) = unique_names(&src, "bone");
    Skel {
        old: (0..n).collect(),
        new: (0..n).collect(),
        parent: vec![-1; n],
        head: vec![[0.0; 3]; n],
        a: vec![QUAT_IDENTITY; n],
        rest_t: vec![[0.0; 3]; n],
        rest_r: vec![QUAT_IDENTITY; n],
        length: vec![s; n],
        names,
        src_names: src,
    }
}

pub(crate) struct Target<'a> {
    pub skel: Option<(i32, &'a Skel)>,
    pub model: Option<(&'a Model, &'a Built)>,
}

/// Add the clip `clip_name` for motion `v`.
pub(crate) fn build_motion(w: &mut SceneWriter<'_>, t: &mut Tally, v: &Motion, tgt: &Target<'_>, s: f64, clip_name: &str) -> Result<(), i32> {
    if v.lossy_text {
        t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "PMX_TEXT_LOSSY", "some VMD names were not valid Shift-JIS; decoded with replacement characters");
    }
    if v.trailing_bytes > 0 {
        t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "PMX_TRAILING_BYTES", format!("{} byte(s) after the last known VMD section were ignored", v.trailing_bytes));
    }
    if let Some((m, _)) = tgt.model
        && !v.model_name.is_empty()
        && sjis_truncate(&crate::bin::sjis_bytes(&m.name), 20) != sjis_truncate(&crate::bin::sjis_bytes(&v.model_name), 20)
    {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_INFO,
            "VMD_MODEL_NAME_MISMATCH",
            format!("the motion was made for '{}', the model is '{}'; keys are matched by bone name", v.model_name, m.name),
        );
    }
    let clip = w.add_animation(clip_name)?;
    let mut channels = 0usize;

    // ---- bone keys
    let mut unmatched_bone_keys = vec![];
    let mut unmatched_names = BTreeSet::new();
    if let Some((sh, sk)) = tgt.skel {
        let index = name_index(&sk.src_names);
        let mut per: BTreeMap<usize, Vec<(u32, usize, &BoneKey)>> = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for (n, k) in v.bones.iter().enumerate() {
            match lookup(&sk.src_names, &index, &k.name, &k.name_bytes) {
                Some((b, amb)) => {
                    if amb {
                        ambiguous.insert(k.name.clone());
                    }
                    per.entry(b).or_default().push((k.frame, n, k));
                }
                None => {
                    unmatched_names.insert(k.name.clone());
                    unmatched_bone_keys.push(bone_key_json(k));
                }
            }
        }
        if !ambiguous.is_empty() {
            t.add(
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "VMD_NAME_AMBIGUOUS",
                format!(
                    "VMD name(s) {} match several bones after the 15-byte cut; the first bone takes the keys",
                    ambiguous.into_iter().collect::<Vec<_>>().join(", ")
                ),
            );
        }
        let (mut dups, mut resampled) = (0usize, false);
        for (b, keys) in per {
            let (keys, d) = dedupe(keys);
            dups += d;
            let keys: Vec<&BoneKey> = keys.into_iter().map(|k| k.1).collect();
            let with_t = keys.iter().any(|k| k.pos.iter().any(|c| *c != 0.0));
            let (samples, rs) = sample_bone(&keys, with_t);
            resampled |= rs;
            let ap = sk.parent_a(b);
            let api = quat_conj(ap);
            let times: Vec<f32> = samples.iter().map(|x| (x.0 / FPS) as f32).collect();
            let mut prev: Option<Quat> = None;
            let mut rot = Vec::with_capacity(samples.len() * 4);
            let mut tr = Vec::with_capacity(samples.len() * 3);
            for (_, p, q) in &samples {
                let qi = cquat([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]);
                let mut l = quat_mul(api, quat_mul(qi, sk.a[b]));
                if let Some(pq) = prev
                    && dot4(pq, l) < 0.0
                {
                    l = l.map(|c| -c);
                }
                prev = Some(l);
                rot.extend(l.map(|c| c as f32));
                let d = cpos([p[0] as f32, p[1] as f32, p[2] as f32], s);
                tr.extend(add(sk.rest_t[b], quat_rotate(api, d)).map(|c| c as f32));
            }
            let mut ch = ChannelInfo {
                target_kind: RIG_ANIM_TARGET_BONE,
                target: sh,
                bone: b as i32,
                path: RIG_ANIM_PATH_ROTATION,
                interpolation: RIG_INTERP_LINEAR,
                times: &times,
                values: &rot,
            };
            w.add_anim_channel(clip, &ch)?;
            channels += 1;
            if with_t {
                ch.path = RIG_ANIM_PATH_TRANSLATION;
                ch.values = &tr;
                w.add_anim_channel(clip, &ch)?;
                channels += 1;
            }
        }
        if dups > 0 {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "VMD_DUPLICATE_KEY",
                format!("{dups} key(s) repeat a frame of the same track; the last one in the file is used"),
            );
        }
        if resampled {
            t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "VMD_BEZIER_RESAMPLED",
                "bone segments with a non-linear Bezier curve resampled at every frame (30 fps) into linear keys; the curve of the later key governs a segment",
            );
        }
        if !unmatched_names.is_empty() {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "VMD_BONE_UNMATCHED",
                format!(
                    "{} bone key(s) for {} name(s) not in the model ({}); kept in vmd:unmatched_bone_keys",
                    unmatched_bone_keys.len(),
                    unmatched_names.len(),
                    unmatched_names.iter().cloned().collect::<Vec<_>>().join(", ")
                ),
            );
        }
    } else {
        unmatched_bone_keys = v.bones.iter().map(bone_key_json).collect();
    }

    // ---- morph keys
    let mut unmatched_morph_keys = vec![];
    let mut unmatched = BTreeSet::new();
    let mut unsupported = BTreeSet::new();
    match tgt.model {
        Some((m, b)) if b.mesh.is_some() && b.shape_count > 0 => {
            let names: Vec<String> = m.morphs.iter().map(|x| x.name.clone()).collect();
            let index = name_index(&names);
            let mut per: BTreeMap<usize, Vec<(u32, usize, f32)>> = BTreeMap::new();
            for (n, k) in v.morphs.iter().enumerate() {
                match lookup(&names, &index, &k.name, &k.name_bytes) {
                    Some((i, _)) => per.entry(i).or_default().push((k.frame, n, k.weight)),
                    None => {
                        unmatched.insert(k.name.clone());
                        unmatched_morph_keys.push(json!({ "name": k.name, "frame": k.frame, "weight": f(k.weight) }));
                    }
                }
            }
            // Tracks: (blend shape, multiplier, keys as (frame, weight)).
            type Track = (usize, f32, Vec<(u32, f32)>);
            let mut tracks: Vec<Track> = vec![];
            let mut dups = 0;
            for (i, keys) in per {
                let (keys, d) = dedupe(keys);
                dups += d;
                let mut targets: Vec<(usize, f32)> = vec![];
                match &m.morphs[i].data {
                    MorphData::Vertex(_) => targets.extend(b.shape_of[i].map(|sh| (sh, 1.0))),
                    MorphData::Group(_) => {
                        let mut flat = vec![];
                        let mut bad = 0;
                        flatten_group(m, i, &mut flat, 1.0, &mut vec![], &mut bad);
                        for (k, wk) in flat {
                            match b.shape_of[k] {
                                Some(sh) => targets.push((sh, wk)),
                                None => {
                                    unsupported.insert(m.morphs[k].name.clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if targets.is_empty() {
                    unsupported.insert(m.morphs[i].name.clone());
                    for (fr, x) in &keys {
                        unmatched_morph_keys.push(json!({ "name": m.morphs[i].name, "frame": fr, "weight": f(*x) }));
                    }
                    continue;
                }
                for (sh, mul) in targets {
                    tracks.push((sh, mul, keys.clone()));
                }
            }
            if dups > 0 {
                t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "VMD_DUPLICATE_KEY",
                    format!("{dups} key(s) repeat a frame of the same track; the last one in the file is used"),
                );
            }
            if !tracks.is_empty() {
                let frames: BTreeSet<u32> = tracks.iter().flat_map(|x| x.2.iter().map(|k| k.0)).collect();
                let n = b.shape_count;
                let mut values = vec![0.0f64; frames.len() * n];
                for (sh, mul, keys) in &tracks {
                    for (ti, fr) in frames.iter().enumerate() {
                        values[ti * n + sh] += f64::from(*mul) * sample_linear(keys, *fr);
                    }
                }
                let times: Vec<f32> = frames.iter().map(|&fr| (f64::from(fr) / FPS) as f32).collect();
                let values: Vec<f32> = values.into_iter().map(|x| x as f32).collect();
                let mesh = b.mesh.unwrap_or(-1);
                w.add_anim_channel(
                    clip,
                    &ChannelInfo {
                        target_kind: RIG_ANIM_TARGET_MORPH,
                        target: mesh,
                        bone: -1,
                        path: RIG_ANIM_PATH_WEIGHTS,
                        interpolation: RIG_INTERP_LINEAR,
                        times: &times,
                        values: &values,
                    },
                )?;
                channels += 1;
            }
        }
        _ => {
            for k in &v.morphs {
                unmatched.insert(k.name.clone());
                unmatched_morph_keys.push(json!({ "name": k.name, "frame": k.frame, "weight": f(k.weight) }));
            }
        }
    }
    if !unmatched.is_empty() && tgt.model.is_some() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "VMD_MORPH_UNMATCHED",
            format!(
                "morph key(s) for {} name(s) with no blend shape in the model ({}); kept in vmd:unmatched_morph_keys",
                unmatched.len(),
                unmatched.iter().cloned().collect::<Vec<_>>().join(", ")
            ),
        );
    }
    if !unsupported.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "VMD_MORPH_UNSUPPORTED",
            format!(
                "keys of morphs that are not vertex morphs (or group members that are not) are not animated: {}; kept in vmd:unmatched_morph_keys",
                unsupported.into_iter().collect::<Vec<_>>().join(", ")
            ),
        );
    }

    // ---- everything else
    if !unmatched_bone_keys.is_empty() {
        w.set_extension("vmd:unmatched_bone_keys", &J::Array(unmatched_bone_keys).to_string())?;
    }
    if !unmatched_morph_keys.is_empty() {
        w.set_extension("vmd:unmatched_morph_keys", &J::Array(unmatched_morph_keys).to_string())?;
    }
    let mut kept = vec![];
    if !v.cameras.is_empty() {
        let a: Vec<J> = v
            .cameras
            .iter()
            .map(|c| json!({ "frame": c.frame, "distance": f(c.distance), "position": fv(&c.pos), "rotation": fv(&c.rot), "interpolation": c.interp.to_vec(), "fov": c.fov, "perspective": c.perspective }))
            .collect();
        w.set_extension("vmd:camera", &J::Array(a).to_string())?;
        kept.push(format!("{} camera key(s) in vmd:camera", v.cameras.len()));
    }
    if !v.lights.is_empty() {
        let a: Vec<J> = v.lights.iter().map(|l| json!({ "frame": l.frame, "color": fv(&l.color), "position": fv(&l.pos) })).collect();
        w.set_extension("vmd:light", &J::Array(a).to_string())?;
        kept.push(format!("{} light key(s) in vmd:light", v.lights.len()));
    }
    if !v.shadows.is_empty() {
        let a: Vec<J> = v.shadows.iter().map(|x| json!({ "frame": x.frame, "mode": x.mode, "distance": f(x.distance) })).collect();
        w.set_extension("vmd:self_shadow", &J::Array(a).to_string())?;
        kept.push(format!("{} self-shadow key(s) in vmd:self_shadow", v.shadows.len()));
    }
    if !v.iks.is_empty() {
        let a: Vec<J> = v
            .iks
            .iter()
            .map(|k| json!({ "frame": k.frame, "show": k.show, "ik": k.iks.iter().map(|(n, e)| json!({ "name": n, "enabled": e })).collect::<Vec<_>>() }))
            .collect();
        w.set_extension("vmd:ik", &J::Array(a).to_string())?;
        kept.push(format!("{} IK on/off key(s) in vmd:ik", v.iks.len()));
    }
    if !kept.is_empty() {
        t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "VMD_KEYS_KEPT", format!("keys without an IR target are not animated; kept in source space: {}", kept.join(", ")));
    }
    w.set_extension(
        "vmd:motion",
        &json!({
            "model_name": v.model_name, "clip": clip_name, "fps": FPS, "scale": s,
            "bone_keys": v.bones.len(), "morph_keys": v.morphs.len(), "camera_keys": v.cameras.len(),
            "light_keys": v.lights.len(), "self_shadow_keys": v.shadows.len(), "ik_keys": v.iks.len(),
        })
        .to_string(),
    )?;
    if channels == 0 {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "VMD_EMPTY", format!("the clip '{clip_name}' has no animated channel"));
    }
    Ok(())
}
