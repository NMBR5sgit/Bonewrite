//! IR animation clip → VMD motion (ADR-0064, VMD), the inverse of
//! [`crate::motion`].
//!
//! The clip (option `clip`) is written for the model the PMX exporter
//! would write from the same scene ([`crate::write::build`]): bone keys
//! carry that model's Japanese bone names, morph keys its morph names. A
//! bone key holds the MMD rotation `q = W_p · L · W_i⁻¹` and offset
//! `d = W_p (t − rest.t)` of the IR local pose `(L, t)`, in MMD axes and
//! units ([`crate::write::Plan::mmd_key`]). Every key has linear Bezier
//! handles: linear IR keys on whole frames are written as they are, a step
//! key gets a hold key one frame earlier, and cubic channels or keys
//! between frames are sampled at every frame (30 fps). Keys the importer
//! kept in `vmd:*` extensions (camera, light, self-shadow, IK switches,
//! unmatched bone and morph keys) are written back for the clip they came
//! with.

use crate::bin::sjis_bytes;
use crate::encode::linear_interp;
use crate::motion::FPS;
use crate::vmd::{BoneKey, CameraKey, IkKey, LightKey, MorphKey, Motion, ShadowKey};
use crate::write::{Issues, Opts, Snap, build};
use bw_math::{QUAT_IDENTITY, Quat, Vec3, quat_normalize, quat_slerp};
use bw_plugin_abi::sdk::ChannelInfo;
use bw_plugin_abi::*;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

/// Frames a resampled channel may span (about 9 hours at 30 fps).
const MAX_FRAMES: f64 = 1_000_000.0;
/// A key time is on a frame when `t · 30` is this close to a whole number.
const FRAME_TOL: f64 = 1e-4;

/// A channel prepared for sampling.
struct Ch<'a> {
    c: &'a ChannelInfo<'a>,
    width: usize,
    stride: usize,
    off: usize,
    rot: bool,
    /// Frames to write, and the exact key value on frames that carry one.
    frames: Vec<u32>,
    exact: BTreeMap<u32, usize>,
    resampled: bool,
}

impl<'a> Ch<'a> {
    /// `None` when the value array does not fit the keys.
    fn new(c: &'a ChannelInfo<'a>, width: usize, rot: bool, t: &mut Issues) -> Option<Self> {
        let n = c.times.len();
        let cubic = c.interpolation == RIG_INTERP_CUBIC_SPLINE;
        let stride = if cubic { 3 * width } else { width };
        if n == 0 || width == 0 || c.values.len() < n * stride || c.times.iter().any(|x| !x.is_finite()) {
            t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VMD_CHANNEL_INVALID", "animation channel(s) with no keys or too few values not written");
            return None;
        }
        let mut ch = Ch { c, width, stride, off: if cubic { width } else { 0 }, rot, frames: vec![], exact: BTreeMap::new(), resampled: false };
        let fr: Vec<f64> = c.times.iter().map(|&x| f64::from(x) * FPS).collect();
        let on_frames = fr.iter().all(|f| *f >= -FRAME_TOL && (f - f.round()).abs() <= FRAME_TOL);
        let rounded: Vec<u32> = fr.iter().map(|f| f.round().max(0.0) as u32).collect();
        let increasing = rounded.windows(2).all(|w| w[0] < w[1]);
        if !cubic && on_frames && increasing {
            for (k, &f) in rounded.iter().enumerate() {
                if c.interpolation == RIG_INTERP_STEP && k > 0 && f - 1 > rounded[k - 1] {
                    ch.exact.insert(f - 1, k - 1);
                }
                ch.exact.insert(f, k);
            }
            ch.frames = ch.exact.keys().copied().collect();
            return Some(ch);
        }
        let lo = fr[0].max(0.0).floor();
        let hi = fr[n - 1].max(0.0).ceil();
        if hi - lo > MAX_FRAMES {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "VMD_CHANNEL_TOO_LONG",
                format!("animation channel(s) spanning more than {MAX_FRAMES} frames not resampled; not written"),
            );
            return None;
        }
        if fr[0] < -FRAME_TOL {
            t.add(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "VMD_NEGATIVE_TIME", "keys before time 0 are cut: VMD frames start at 0");
        }
        ch.frames = (lo as u32..=hi as u32).collect();
        ch.resampled = true;
        Some(ch)
    }

    fn val(&self, k: usize) -> &[f32] {
        let at = k * self.stride + self.off;
        &self.c.values[at..at + self.width]
    }

    fn at(&self, frame: u32) -> Vec<f64> {
        let out = match self.exact.get(&frame) {
            Some(&k) => self.val(k).iter().map(|&v| f64::from(v)).collect(),
            None => self.eval(f64::from(frame) / FPS),
        };
        if self.rot { norm(&out).to_vec() } else { out }
    }

    fn eval(&self, time: f64) -> Vec<f64> {
        let ts = self.c.times;
        let n = ts.len();
        let v = |k: usize| -> Vec<f64> { self.val(k).iter().map(|&x| f64::from(x)).collect() };
        if time <= f64::from(ts[0]) {
            return v(0);
        }
        if time >= f64::from(ts[n - 1]) {
            return v(n - 1);
        }
        let i = ts.iter().rposition(|&x| f64::from(x) <= time).unwrap_or(0).min(n - 2);
        let (t0, t1) = (f64::from(ts[i]), f64::from(ts[i + 1]));
        let dt = t1 - t0;
        let s = if dt > 0.0 { (time - t0) / dt } else { 0.0 };
        match self.c.interpolation {
            RIG_INTERP_STEP => v(i),
            RIG_INTERP_CUBIC_SPLINE => {
                let (a, b) = (v(i), v(i + 1));
                let w = self.width;
                let out_t = &self.c.values[i * self.stride + 2 * w..i * self.stride + 3 * w];
                let in_t = &self.c.values[(i + 1) * self.stride..(i + 1) * self.stride + w];
                let (s2, s3) = (s * s, s * s * s);
                (0..w)
                    .map(|c| {
                        (2.0 * s3 - 3.0 * s2 + 1.0) * a[c]
                            + (s3 - 2.0 * s2 + s) * dt * f64::from(out_t[c])
                            + (-2.0 * s3 + 3.0 * s2) * b[c]
                            + (s3 - s2) * dt * f64::from(in_t[c])
                    })
                    .collect()
            }
            _ if self.rot => quat_slerp(norm(&v(i)), norm(&v(i + 1)), s).to_vec(),
            _ => {
                let (a, b) = (v(i), v(i + 1));
                a.iter().zip(&b).map(|(x, y)| x + (y - x) * s).collect()
            }
        }
    }
}

fn norm(v: &[f64]) -> Quat {
    quat_normalize([v[0], v[1], v[2], v[3]]).unwrap_or(QUAT_IDENTITY)
}

/// VMD name bytes: Shift-JIS, cut to `n` bytes as MMD does (it may split
/// the last double-byte character; readers match on the bytes).
fn name_bytes(name: &str, n: usize, t: &mut Issues) -> Vec<u8> {
    let (b, _, unmappable) = encoding_rs::SHIFT_JIS.encode(name);
    if unmappable {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "VMD_NAME_NOT_SHIFT_JIS",
            format!("'{name}' has characters Shift-JIS cannot hold; written as numeric references, which MMD will not match"),
        );
    }
    let mut b = b.into_owned();
    if b.len() > n {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "VMD_NAME_TRUNCATED",
            format!("'{name}' is longer than the {n} Shift-JIS bytes a VMD name holds; cut at {n} bytes as MMD does (readers match the cut name)"),
        );
        b.truncate(n);
    }
    b
}

fn f3(v: &J) -> [f32; 3] {
    let a = v.as_array();
    [0, 1, 2].map(|k| a.and_then(|a| a.get(k)).and_then(J::as_f64).unwrap_or(0.0) as f32)
}
fn f4(v: &J) -> [f32; 4] {
    let a = v.as_array();
    [0, 1, 2, 3].map(|k| a.and_then(|a| a.get(k)).and_then(J::as_f64).unwrap_or(0.0) as f32)
}
fn bytes<const N: usize>(v: Option<&J>) -> Option<[u8; N]> {
    let a = v?.as_array().filter(|a| a.len() == N)?;
    let mut out = [0u8; N];
    for (o, x) in out.iter_mut().zip(a) {
        *o = u8::try_from(x.as_u64()?).ok()?;
    }
    Some(out)
}
fn u32_of(v: &J, k: &str) -> u32 {
    v.get(k).and_then(J::as_u64).and_then(|x| u32::try_from(x).ok()).unwrap_or(0)
}
fn list<'j>(snap: &'j Snap, k: &str) -> &'j [J] {
    snap.ext(k).and_then(J::as_array).map_or(&[], Vec::as_slice)
}

/// Keys the importer kept for clip `clip` (MMD units of the import scale,
/// rescaled by `k`).
fn restore_kept(snap: &Snap, m: &mut Motion, k: f64, t: &mut Issues) {
    let kf = k as f32;
    let sc = |p: [f32; 3]| p.map(|c| c * kf);
    let mut n = 0usize;
    for b in list(snap, "vmd:unmatched_bone_keys") {
        let name = b.get("name").and_then(J::as_str).unwrap_or("").to_string();
        let name_bytes = name_bytes(&name, 15, t);
        let interp = bytes::<64>(b.get("interpolation")).unwrap_or_else(linear_interp);
        m.bones.push(BoneKey { name, name_bytes, frame: u32_of(b, "frame"), pos: sc(f3(&b["position"])), rot: f4(&b["rotation"]), interp });
        n += 1;
    }
    for x in list(snap, "vmd:unmatched_morph_keys") {
        let name = x.get("name").and_then(J::as_str).unwrap_or("").to_string();
        let name_bytes = name_bytes(&name, 15, t);
        m.morphs.push(MorphKey { name, name_bytes, frame: u32_of(x, "frame"), weight: x.get("weight").and_then(J::as_f64).unwrap_or(0.0) as f32 });
        n += 1;
    }
    for c in list(snap, "vmd:camera") {
        m.cameras.push(CameraKey {
            frame: u32_of(c, "frame"),
            distance: c.get("distance").and_then(J::as_f64).unwrap_or(0.0) as f32 * kf,
            pos: sc(f3(&c["position"])),
            rot: f3(&c["rotation"]),
            interp: bytes::<24>(c.get("interpolation"))
                .unwrap_or([20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107, 20, 107]),
            fov: u32_of(c, "fov"),
            perspective: u32_of(c, "perspective") as u8,
        });
        n += 1;
    }
    for l in list(snap, "vmd:light") {
        m.lights.push(LightKey { frame: u32_of(l, "frame"), color: f3(&l["color"]), pos: f3(&l["position"]) });
        n += 1;
    }
    for s in list(snap, "vmd:self_shadow") {
        m.shadows.push(ShadowKey {
            frame: u32_of(s, "frame"),
            mode: u32_of(s, "mode") as u8,
            distance: s.get("distance").and_then(J::as_f64).unwrap_or(0.0) as f32,
        });
        n += 1;
    }
    for x in list(snap, "vmd:ik") {
        let iks = x
            .get("ik")
            .and_then(J::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|e| (e.get("name").and_then(J::as_str).unwrap_or("").to_string(), u32_of(e, "enabled") as u8))
            .collect();
        m.iks.push(IkKey { frame: u32_of(x, "frame"), show: u32_of(x, "show") as u8, iks });
        n += 1;
    }
    let what = if (k - 1.0).abs() > 1e-12 { "; bone offsets and camera positions rescaled to the export scale" } else { "" };
    t.count(
        n,
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "VMD_KEYS_RESTORED",
        &format!("{{n}} camera, light, self-shadow, IK and unmatched bone / morph key(s) kept in vmd:* extensions written back{what}"),
    );
}

/// The `.vmd` bytes, or `None` after an error entry.
pub(crate) fn build_vmd(snap: &Snap, o: &Opts, t: &mut Issues) -> Option<Vec<u8>> {
    // The model the PMX exporter would write: its names and bone frames.
    let mut scratch = Issues::default();
    let built = build(snap, o, &mut scratch);
    t.take_codes(scratch, &["PMX_SKELETON_OPTION", "PMX_SKELETON_DROPPED", "PMX_NODE_TRANSFORM_APPROXIMATED", "PMX_BONE_SCALE_DROPPED"]);
    let plan = &built.plan;
    // A .vmd holds motion only: the model the PMX build made is not written.
    let (nv, nm, nb) = (built.model.vertices.len(), built.model.materials.len(), built.model.bones.len());
    if nv + nm + built.model.rigid_bodies.len() > 0 {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_INFO,
            "VMD_MODEL_DROPPED",
            format!("a .vmd holds motion only: {nv} vertex(es), {nm} material(s), {nb} bone rest pose(s) and the physics are not written (export a .pmx for the model)"),
        );
    }
    let kept = snap.ext("vmd:motion");
    let mut m = Motion {
        model_name: String::new(),
        bones: vec![],
        morphs: vec![],
        cameras: vec![],
        lights: vec![],
        shadows: vec![],
        iks: vec![],
        lossy_text: false,
        trailing_bytes: 0,
    };
    if snap.anims.is_empty() {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "VMD_EMPTY", "the scene has no animation clip: the .vmd has no keys");
    } else if o.clip >= snap.anims.len() {
        t.add(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "VMD_CLIP_OPTION",
            format!("option 'clip' = {} but the scene has {} animation clip(s) (0-based)", o.clip, snap.anims.len()),
        );
        return None;
    }
    let clip = snap.anims.get(o.clip);
    let clip_name = clip.map_or("", |c| c.0.as_str());
    let same_clip = kept.and_then(|k| k.get("clip")).and_then(J::as_str).is_some_and(|c| c == clip_name) && clip.is_some();
    m.model_name = kept
        .filter(|_| same_clip)
        .and_then(|k| k.get("model_name"))
        .and_then(J::as_str)
        .filter(|n| !n.is_empty())
        .map_or_else(|| plan.model_name.clone(), str::to_string);
    if sjis_bytes(&m.model_name).len() > 20 {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "VMD_NAME_TRUNCATED", format!("model name '{}' cut to the 20 Shift-JIS bytes VMD holds", m.model_name));
    }
    if snap.anims.len() > 1 {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "VMD_CLIP_DROPPED",
            format!("a .vmd holds one motion: clip {} '{}' written, {} other clip(s) not (option 'clip' selects)", o.clip, clip_name, snap.anims.len() - 1),
        );
    }
    let Some((_, chans)) = clip else { return Some(crate::encode::vmd(&m)) };

    // ---- sort channels
    let mut bone_ch: BTreeMap<usize, (Option<Ch>, Option<Ch>)> = BTreeMap::new();
    let mut morph_ch: Vec<Ch> = vec![];
    let (mut other_skel, mut nodes, mut scales, mut dup, mut bad_bone, mut bad_mesh) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for c in chans {
        match c.target_kind {
            RIG_ANIM_TARGET_BONE => {
                let Some(k) = plan.skel.filter(|&k| c.target == k as i32) else {
                    other_skel += 1;
                    continue;
                };
                let Some(b) = usize::try_from(c.bone).ok().filter(|&b| b < snap.skels[k].bones.len()) else {
                    bad_bone += 1;
                    continue;
                };
                let slot = bone_ch.entry(b).or_insert((None, None));
                let (dst, width, rot) = match c.path {
                    RIG_ANIM_PATH_ROTATION => (&mut slot.0, 4, true),
                    RIG_ANIM_PATH_TRANSLATION => (&mut slot.1, 3, false),
                    _ => {
                        scales += 1;
                        continue;
                    }
                };
                if dst.is_some() {
                    dup += 1;
                    continue;
                }
                *dst = Ch::new(c, width, rot, t);
            }
            RIG_ANIM_TARGET_MORPH => {
                let mesh = usize::try_from(c.target).ok().filter(|&i| i < snap.meshes.len() && c.path == RIG_ANIM_PATH_WEIGHTS);
                match mesh.filter(|&i| !snap.meshes[i].morphs.is_empty() && plan.shape_morph.contains_key(&(i, 0))) {
                    Some(i) => morph_ch.extend(Ch::new(c, snap.meshes[i].morphs.len(), false, t)),
                    None => bad_mesh += 1,
                }
            }
            _ => nodes += 1,
        }
    }
    t.count(
        other_skel,
        RIG_CAT_DROPPED,
        RIG_SEV_HIGH,
        "VMD_CHANNEL_DROPPED",
        "{n} channel(s) animate a skeleton that is not written (option 'skeleton' selects)",
    );
    t.count(nodes, RIG_CAT_DROPPED, RIG_SEV_HIGH, "VMD_CHANNEL_DROPPED", "{n} node channel(s): VMD animates bones and morphs only");
    t.count(scales, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VMD_SCALE_DROPPED", "{n} bone scale channel(s): MMD bones have no scale");
    t.count(dup, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VMD_CHANNEL_DROPPED", "{n} second channel(s) for the same bone and path; the first is written");
    t.count(bad_bone, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VMD_CHANNEL_DROPPED", "{n} channel(s) name a bone that does not exist");
    t.count(bad_mesh, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VMD_CHANNEL_DROPPED", "{n} morph channel(s) on a mesh without written morphs");

    // ---- bone keys
    let mut resampled = false;
    let mut stepped = false;
    let mut empty_names = 0usize;
    let mut cut: BTreeMap<Vec<u8>, BTreeSet<String>> = BTreeMap::new();
    if let Some(k) = plan.skel {
        let sk = &snap.skels[k];
        let mut rows: Vec<(usize, BoneKey)> = vec![];
        for (b, (r, tr)) in &bone_ch {
            if r.is_none() && tr.is_none() {
                continue;
            }
            let x = plan.of_ir[*b];
            let name = plan.bones[x].b.name.clone();
            if name.is_empty() {
                empty_names += 1;
                continue;
            }
            let nb = name_bytes(&name, 15, t);
            cut.entry(nb.clone()).or_default().insert(name.clone());
            let frames: BTreeSet<u32> = r.iter().chain(tr.iter()).flat_map(|c| c.frames.iter().copied()).collect();
            for c in r.iter().chain(tr.iter()) {
                resampled |= c.resampled;
                stepped |= c.c.interpolation == RIG_INTERP_STEP;
            }
            let rest = &sk.bones[*b].rest_local;
            for f in frames {
                let l = r.as_ref().map_or(rest.r, |c| norm(&c.at(f)));
                let tt: Vec3 = tr.as_ref().map_or(rest.t, |c| {
                    let v = c.at(f);
                    [v[0], v[1], v[2]]
                });
                let (pos, rot) = plan.mmd_key(sk, *b, l, tt);
                rows.push((x, BoneKey { name: name.clone(), name_bytes: nb.clone(), frame: f, pos, rot, interp: linear_interp() }));
            }
        }
        rows.sort_by_key(|(x, key)| (*x, key.frame));
        m.bones.extend(rows.into_iter().map(|r| r.1));
    }

    // ---- morph keys
    let mut tracks: BTreeMap<usize, BTreeMap<u32, f32>> = BTreeMap::new();
    let mut conflicts = 0usize;
    for c in &morph_ch {
        let mesh = c.c.target as usize;
        resampled |= c.resampled;
        stepped |= c.c.interpolation == RIG_INTERP_STEP;
        let values: Vec<Vec<f64>> = c.frames.iter().map(|&f| c.at(f)).collect();
        for k in 0..c.width {
            let Some(&mi) = plan.shape_morph.get(&(mesh, k)) else { continue };
            if values.iter().all(|v| v[k] == 0.0) {
                continue;
            }
            let tr = tracks.entry(mi).or_default();
            for (f, v) in c.frames.iter().zip(&values) {
                let w = v[k] as f32;
                match tr.get(f) {
                    Some(&old) if old != w => conflicts += 1,
                    Some(_) => {}
                    None => {
                        tr.insert(*f, w);
                    }
                }
            }
        }
    }
    for (mi, keys) in tracks {
        let name = plan.morph_names.get(mi).cloned().unwrap_or_default();
        if name.is_empty() {
            empty_names += 1;
            continue;
        }
        let nb = name_bytes(&name, 15, t);
        cut.entry(nb.clone()).or_default().insert(name.clone());
        for (frame, weight) in keys {
            m.morphs.push(MorphKey { name: name.clone(), name_bytes: nb.clone(), frame, weight });
        }
    }
    t.count(
        empty_names,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "VMD_NAME_EMPTY",
        "{n} animated bone(s) or morph(s) without a name: VMD keys match by name; not written",
    );
    t.count(
        conflicts,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_MEDIUM,
        "VMD_MORPH_MERGED",
        "{n} morph key(s) of blend shapes merged into one PMX morph disagree with another mesh's; the first mesh's weight is written",
    );
    let clashes: Vec<String> = cut.values().filter(|n| n.len() > 1).map(|n| n.iter().cloned().collect::<Vec<_>>().join(" / ")).collect();
    if !clashes.is_empty() {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_HIGH,
            "VMD_NAME_COLLISION",
            format!("names that are equal after the 15-byte cut: {}; MMD gives all their keys to the first match", clashes.join(", ")),
        );
    }
    if resampled {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "VMD_RESAMPLED", "cubic channels and keys between frames sampled at every frame (30 fps) into linear keys");
    }
    if stepped {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "VMD_STEP_CONVERTED", "step keys written as linear keys with a hold key one frame before each change");
    }
    if same_clip {
        let k = kept.and_then(|v| v.get("scale")).and_then(J::as_f64).map_or(1.0, |bs| bs / o.scale);
        restore_kept(snap, &mut m, k, t);
    }
    if m.bones.is_empty() && m.morphs.is_empty() && m.cameras.is_empty() && m.lights.is_empty() && m.shadows.is_empty() && m.iks.is_empty() {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "VMD_EMPTY", format!("clip '{clip_name}' has no channel a VMD can hold: the .vmd has no keys"));
    }
    t.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "VMD_AXES_CONVERTED",
        "bone poses written relative to the PMX rest pose in left-handed MMD space ((x, y, z) → (x, y, -z), quaternions (x, y, z, w) → (-x, -y, z, w))",
    );
    t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "VMD_UNITS_SCALED", format!("bone offsets in metres divided by {} m per MMD unit (export option 'scale')", o.scale));
    Some(crate::encode::vmd(&m))
}
