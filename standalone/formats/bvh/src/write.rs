//! IR → BVH text. The same [`build`] runs for `validate` (issues only,
//! default options, since the ABI passes no options to `validate`) and
//! `write` (actual options; issues that differ from the default plan are
//! added to the report then), so the pre-flight shows what gets written.
//!
//! Layout written:
//! * One skeleton (option `skeleton`, default 0); others are reported.
//! * Joints in depth-first order (children in bone order); BVH joint
//!   frames are world-aligned, so `OFFSET` = rest head minus parent rest
//!   head in world space, and rest rotations/scales are folded into the
//!   motion (reported as Approximated).
//! * CHANNELS: roots `Xposition Yposition Zposition Zrotation Xrotation
//!   Yrotation`; other joints `Zrotation Xrotation Yrotation`, plus the
//!   three position channels first when their local position changes
//!   during the clip (so translation keys are never lost).
//! * Leaves get an `End Site`: the offset recorded in `bvh:joints` at
//!   import, else the bone tail (`length` along the bone's +Y).
//! * MOTION: the clip `clip` (default 0) of `bvh:animation`, sampled at
//!   its keys when they are evenly spaced, else (or with `frame_rate` > 0)
//!   resampled; no clip gives one rest-pose frame.
//! * Numbers: fixed 6 decimals, trailing zeros trimmed, `-0` → `0`
//!   (deterministic on every platform); `Frame Time` uses the shortest
//!   round-trip representation so frame timing does not drift.

use crate::clip::{self, ANIMATION_KEY, Clip, JOINTS_KEY};
use crate::parse::{MAX_DEPTH, MAX_JOINTS, MAX_VALUES};
use crate::read::Space;
use crate::rot;
use bw_math::{Mat4, Quat, Trs, mat4_mul, quat_conj, quat_mul, quat_normalize, quat_rotate, sub};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportOptions {
    pub skeleton: usize,
    /// Clip index in `bvh:animation`; negative = rest frame only.
    pub clip: i64,
    /// Frames per second; 0 = the clip's own keys.
    pub frame_rate: f64,
    /// Metres per BVH unit.
    pub scale: f64,
    pub z_up: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { skeleton: 0, clip: 0, frame_rate: 0.0, scale: crate::DEFAULT_SCALE, z_up: false }
    }
}

impl ExportOptions {
    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        Self {
            skeleton: v.get("skeleton").and_then(Value::as_u64).and_then(|s| usize::try_from(s).ok()).unwrap_or(d.skeleton),
            clip: v.get("clip").and_then(Value::as_i64).unwrap_or(d.clip),
            frame_rate: v.get("frame_rate").and_then(Value::as_f64).filter(|f| f.is_finite() && *f >= 0.0).unwrap_or(d.frame_rate),
            scale: v.get("scale").and_then(Value::as_f64).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(d.scale),
            z_up: v.get("up_axis").and_then(Value::as_str) == Some("z"),
        }
    }
}

/// Fixed 6 decimals, trailing zeros trimmed, no negative zero.
pub fn num(x: f64) -> String {
    let s = format!("{x:.6}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

pub(crate) fn plan_issues(r: &SceneReader, o: &ExportOptions) -> Vec<Issue> {
    build(r, o).1
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, o: &ExportOptions) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building BVH");
    let (out, issues) = build(&r, o);
    // `validate` already reported the default-options plan; add whatever
    // the actual options change.
    let pre = if *o == ExportOptions::default() { issues.clone() } else { build(&r, &ExportOptions::default()).1 };
    for i in issues.iter().filter(|i| !pre.contains(i)) {
        let (c, m) = (c_string(i.code), c_string(&i.message));
        (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
    }
    let Some(text) = out else {
        let option = issues.iter().any(|i| i.category == RIG_CAT_ERROR && i.code.ends_with("_OPTION"));
        return Err(if option { RIG_ERR_INVALID } else { RIG_ERR_FORMAT });
    };
    host.checkpoint(0.8, "writing")?;
    host.write_file(path, text.as_bytes())?;
    host.progress(1.0, "BVH written");
    Ok(())
}

// ------------------------------------------------------------------ helpers

fn trs(t: &RigTrs) -> Trs {
    Trs { t: t.t, r: t.r, s: t.s }
}

fn worlds(parent: &[Option<usize>], local: impl Fn(usize) -> Mat4) -> Vec<Mat4> {
    let mut w: Vec<Mat4> = Vec::with_capacity(parent.len());
    for (i, p) in parent.iter().enumerate() {
        let l = local(i);
        let m = match p {
            Some(p) => mat4_mul(&w[*p], &l),
            None => l,
        };
        w.push(m);
    }
    w
}

/// World position and rotation of a world matrix, and whether it shears.
fn pose(m: &Mat4) -> ([f64; 3], Quat, bool) {
    let (t, err) = Trs::from_mat4(m);
    let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10].iter().map(|&i| m[i].abs()).fold(1.0, f64::max);
    (t.t, t.r, err > 1e-6 * mag)
}

fn finite(t: &RigTrs) -> bool {
    t.t.iter().chain(&t.r).chain(&t.s).all(|x| x.is_finite())
}

fn sanitize(name: &str, i: usize) -> String {
    let s: String = name.chars().map(|c| if c.is_whitespace() || c == '{' || c == '}' || c.is_control() { '_' } else { c }).collect();
    if s.is_empty() { format!("joint_{i}") } else { s }
}

/// Inverse of [`Space`]: IR → file units/axes.
struct Out {
    space: Space,
}

impl Out {
    fn point(&self, v: [f64; 3]) -> [f64; 3] {
        quat_rotate(quat_conj(self.space.q), v).map(|x| x / self.space.scale)
    }
    fn rotation(&self, q: Quat) -> Quat {
        quat_mul(quat_mul(quat_conj(self.space.q), q), self.space.q)
    }
}

/// Times to sample, the frame time, and notes about the choice.
fn timeline(c: Option<&Clip>, o: &ExportOptions, note: &mut dyn FnMut(u32, u32, &'static str, String)) -> (Vec<f64>, f64) {
    let rate_ft = (o.frame_rate > 0.0).then(|| 1.0 / o.frame_rate);
    let Some(c) = c.filter(|c| !c.times.is_empty()) else {
        let ft = rate_ft.unwrap_or(crate::DEFAULT_FRAME_TIME);
        note(RIG_CAT_READ, RIG_SEV_INFO, "BVH_REST_FRAME_ONLY", "no animation clip selected: one MOTION frame with the rest pose".into());
        return (vec![0.0], ft);
    };
    let (t0, t1) = (c.times[0], c.times[c.times.len() - 1]);
    if t0 != 0.0 {
        note(RIG_CAT_CONVERTED, RIG_SEV_LOW, "BVH_CLIP_TIME_SHIFTED", format!("clip '{}' starts at {} s; BVH frames start at 0", c.name, t0));
    }
    let n = c.times.len();
    let dt = if n > 1 { (t1 - t0) / (n - 1) as f64 } else { 0.0 };
    let uniform = n == 1 || (dt > 0.0 && c.times.iter().enumerate().all(|(i, t)| (t - (t0 + i as f64 * dt)).abs() <= 1e-6 * dt));
    let resample = |ft: f64| -> Vec<f64> {
        let frames = (((t1 - t0) / ft + 1e-9).floor() as u64).saturating_add(1).min(crate::parse::MAX_FRAMES + 1);
        (0..frames).map(|f| t0 + f as f64 * ft).collect()
    };
    if let Some(ft) = rate_ft {
        let same = uniform && n > 1 && (ft - dt).abs() <= 1e-9 * dt.max(1e-9);
        if same || n == 1 {
            return (c.times.clone(), ft);
        }
        note(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "BVH_RESAMPLED", format!("clip '{}' ({n} keys) resampled at {} frame(s)/s (option 'frame_rate')", c.name, o.frame_rate));
        return (resample(ft), ft);
    }
    if n == 1 {
        return (c.times.clone(), c.frame_time.unwrap_or(crate::DEFAULT_FRAME_TIME));
    }
    if uniform {
        let ft = c.frame_time.filter(|f| (f - dt).abs() <= 1e-6 * dt).unwrap_or(dt);
        return (c.times.clone(), ft);
    }
    let min_dt = c.times.windows(2).map(|w| w[1] - w[0]).filter(|d| *d > 1e-9).fold(f64::INFINITY, f64::min);
    let ft = if min_dt.is_finite() { min_dt.max(1.0 / 1000.0) } else { crate::DEFAULT_FRAME_TIME };
    note(
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "BVH_RESAMPLED",
        format!("clip '{}' keys are not evenly spaced: resampled every {} s (BVH frames are uniform)", c.name, num(ft)),
    );
    (resample(ft), ft)
}

// ------------------------------------------------------------------ build

type Built = (Option<String>, Vec<Issue>);

pub(crate) fn build(r: &SceneReader, o: &ExportOptions) -> Built {
    let mut issues: Vec<Issue> = Vec::new();
    let text = plan(r, o, &mut |category, severity, code, message| issues.push(Issue { category, severity, code, message }));
    (text, issues)
}

fn plan(r: &SceneReader, o: &ExportOptions, note: &mut dyn FnMut(u32, u32, &'static str, String)) -> Option<String> {
    let sc = r.skeleton_count();
    if sc == 0 {
        note(RIG_CAT_ERROR, RIG_SEV_HIGH, "BVH_NO_SKELETON", "BVH holds a skeleton; the scene has none".into());
        return None;
    }
    if o.skeleton >= sc {
        note(RIG_CAT_ERROR, RIG_SEV_HIGH, "BVH_SKELETON_OPTION", format!("option 'skeleton' = {} but the scene has {sc} skeleton(s)", o.skeleton));
        return None;
    }
    let (sk_name, n) = r.skeleton(o.skeleton).unwrap_or_default();
    let bones: Vec<BoneInfo> = (0..n).filter_map(|i| r.bone(o.skeleton, i)).collect();
    if bones.is_empty() || bones.len() != n {
        note(RIG_CAT_ERROR, RIG_SEV_HIGH, "BVH_EMPTY_SKELETON", format!("skeleton '{sk_name}' has no readable bones"));
        return None;
    }
    if bones.iter().any(|b| !finite(&b.rest_local)) {
        note(RIG_CAT_ERROR, RIG_SEV_HIGH, "BVH_NON_FINITE", format!("skeleton '{sk_name}' has non-finite rest transforms"));
        return None;
    }
    if sc > 1 {
        let others: Vec<String> = (0..sc).filter(|&i| i != o.skeleton).filter_map(|i| r.skeleton(i)).map(|(n, _)| format!("'{n}'")).collect();
        note(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "BVH_EXTRA_SKELETONS_DROPPED",
            format!("{} other skeleton(s) not written ({}): one hierarchy per file (option 'skeleton' selects)", sc - 1, others.join(", ")),
        );
    }
    let nb = bones.len();
    let mut bad_parent = 0;
    let parent: Vec<Option<usize>> = bones
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let p = usize::try_from(b.parent_index).ok().filter(|&p| p < i);
            bad_parent += usize::from(p.is_none() && b.parent_index != -1);
            p
        })
        .collect();
    if bad_parent > 0 {
        note(RIG_CAT_CONVERTED, RIG_SEV_MEDIUM, "BVH_PARENT_INVALID", format!("{bad_parent} bone(s) whose parent is not an earlier bone: written as ROOTs"));
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (i, p) in parent.iter().enumerate() {
        if let Some(p) = p {
            children[*p].push(i);
        }
    }

    // Rest pose in world space.
    let rest: Vec<Trs> = bones.iter().map(|b| trs(&b.rest_local)).collect();
    let rest_w = worlds(&parent, |i| rest[i].to_mat4());
    let mut shear = 0usize;
    let rest_pose: Vec<([f64; 3], Quat)> = rest_w
        .iter()
        .map(|m| {
            let (p, q, s) = pose(m);
            shear += usize::from(s);
            (p, q)
        })
        .collect();

    // Extensions.
    let mut joints_rec: Option<Value> = None;
    let mut clips: Vec<Clip> = Vec::new();
    let mut other_ext: Vec<String> = Vec::new();
    for i in 0..r.extension_count() {
        let Some((k, v)) = r.extension(i) else { continue };
        match k.as_str() {
            JOINTS_KEY => joints_rec = serde_json::from_str(&v).ok(),
            ANIMATION_KEY => {
                let parsed = serde_json::from_str::<Value>(&v).ok();
                let (c, rej) = parsed.as_ref().map(clip::from_json).unwrap_or_else(|| (Vec::new(), clip::Rejected { clips: 1, ..Default::default() }));
                clips = c;
                if rej.clips + rej.tracks > 0 {
                    note(
                        RIG_CAT_DROPPED,
                        RIG_SEV_HIGH,
                        "BVH_TRACKS_INVALID",
                        format!("'{ANIMATION_KEY}': {} malformed clip(s) and {} malformed track(s) not written", rej.clips, rej.tracks),
                    );
                }
                if rej.other_channels > 0 {
                    note(
                        RIG_CAT_DROPPED,
                        RIG_SEV_HIGH,
                        "BVH_SCALE_KEYS_DROPPED",
                        format!("{} track channel(s) other than translation/rotation (e.g. scale): BVH files written here carry no scale channels", rej.other_channels),
                    );
                }
            }
            _ => other_ext.push(k),
        }
    }
    if !other_ext.is_empty() {
        note(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BVH_EXTENSIONS_DROPPED", format!("scene extension(s) {}: BVH has no place for them", other_ext.join(", ")));
    }

    // Clip selection.
    let chosen: Option<&Clip> = if o.clip < 0 || clips.is_empty() {
        None
    } else {
        match usize::try_from(o.clip).ok().and_then(|c| clips.get(c)) {
            Some(c) => Some(c),
            None => {
                note(RIG_CAT_ERROR, RIG_SEV_HIGH, "BVH_CLIP_OPTION", format!("option 'clip' = {} but '{ANIMATION_KEY}' has {} clip(s)", o.clip, clips.len()));
                return None;
            }
        }
    };
    let dropped_clips = clips.len() - usize::from(chosen.is_some());
    if dropped_clips > 0 {
        let names: Vec<String> = clips.iter().filter(|c| chosen.is_none_or(|x| !std::ptr::eq(*c, x))).map(|c| format!("'{}'", c.name)).collect();
        note(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "BVH_EXTRA_CLIPS_DROPPED",
            format!("{dropped_clips} animation clip(s) not written ({}): one MOTION per file (option 'clip' selects)", names.join(", ")),
        );
    }

    // Tracks → bone index.
    let by_id: BTreeMap<u32, usize> = bones.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let mut tr_track: Vec<Option<&[[f64; 3]]>> = vec![None; nb];
    let mut ro_track: Vec<Option<&[[f64; 4]]>> = vec![None; nb];
    let (mut unmatched, mut dup) = (0usize, 0usize);
    if let Some(c) = chosen {
        for t in &c.tracks {
            let Some(&i) = by_id.get(&t.bone_id) else {
                unmatched += 1;
                continue;
            };
            if tr_track[i].is_some() || ro_track[i].is_some() {
                dup += 1;
                continue;
            }
            tr_track[i] = t.translation.as_deref();
            ro_track[i] = t.rotation.as_deref();
        }
    }
    if unmatched > 0 {
        note(RIG_CAT_DROPPED, RIG_SEV_HIGH, "BVH_TRACKS_UNMATCHED", format!("{unmatched} track(s) reference bone ids not in skeleton '{sk_name}'"));
    }
    if dup > 0 {
        note(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BVH_TRACKS_DUPLICATE", format!("{dup} additional track(s) for bones that already have one"));
    }

    let (times, frame_time) = timeline(chosen, o, note);
    let out = Out { space: Space::new(o.z_up, o.scale) };

    // Per-frame BVH-space local offsets and rotations.
    let nf = times.len();
    let mut offs: Vec<[f64; 3]> = Vec::with_capacity(nf * nb);
    let mut rots: Vec<Quat> = Vec::with_capacity(nf * nb);
    let key_times = chosen.map_or(&[][..], |c| c.times.as_slice());
    for &t in &times {
        let local: Vec<Trs> = (0..nb)
            .map(|i| {
                let tt = tr_track[i].and_then(|v| clip::sample_vec(key_times, v, t)).unwrap_or(rest[i].t);
                let rr = ro_track[i].and_then(|v| clip::sample_quat(key_times, v, t)).and_then(quat_normalize).unwrap_or(rest[i].r);
                Trs { t: tt, r: rr, s: rest[i].s }
            })
            .collect();
        let w = worlds(&parent, |i| local[i].to_mat4());
        let p: Vec<([f64; 3], Quat)> = w.iter().map(pose).map(|(p, q, _)| (p, q)).collect();
        // BVH world rotation: the posed world rotation relative to rest.
        let b: Vec<Quat> = (0..nb).map(|i| quat_mul(p[i].1, quat_conj(rest_pose[i].1))).collect();
        for i in 0..nb {
            let (lo, lr) = match parent[i] {
                Some(q) => (quat_rotate(quat_conj(b[q]), sub(p[i].0, p[q].0)), quat_mul(quat_conj(b[q]), b[i])),
                None => (p[i].0, b[i]),
            };
            offs.push(out.point(lo));
            rots.push(out.rotation(lr));
        }
    }

    // Hierarchy offsets (rest, world-aligned) in file units.
    let offset: Vec<[f64; 3]> = (0..nb).map(|i| out.point(parent[i].map_or(rest_pose[i].0, |q| sub(rest_pose[i].0, rest_pose[q].0)))).collect();
    let tol = 1e-6 / o.scale;
    let pos_ch: Vec<bool> = (0..nb)
        .map(|i| parent[i].is_none() || (0..nf).any(|f| (0..3).any(|k| (offs[f * nb + i][k] - offset[i][k]).abs() > tol)))
        .collect();
    let joint_pos = (0..nb).filter(|&i| parent[i].is_some() && pos_ch[i]).count();
    if joint_pos > 0 {
        note(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "BVH_JOINT_POSITION_CHANNELS",
            format!("{joint_pos} non-root joint(s) with animated position get Xposition/Yposition/Zposition channels"),
        );
    }

    // Names, End Sites, layout records.
    let rec = |i: usize, name: &str| -> Option<&Value> {
        joints_rec.as_ref().and_then(Value::as_array).and_then(|a| a.get(i)).filter(|e| e.get("name").and_then(Value::as_str) == Some(name))
    };
    let mut names: Vec<String> = Vec::with_capacity(nb);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut renamed = 0usize;
    for (i, b) in bones.iter().enumerate() {
        let mut s = sanitize(&b.name, i);
        if let Some(k) = seen.get_mut(&s) {
            *k += 1;
            s = format!("{s}_{k}");
        }
        while seen.contains_key(&s) {
            s.push('_');
        }
        seen.insert(s.clone(), 1);
        renamed += usize::from(s != b.name);
        names.push(s);
    }
    if renamed > 0 {
        note(RIG_CAT_CONVERTED, RIG_SEV_LOW, "BVH_NAMES_SANITIZED", format!("{renamed} bone name(s) empty, duplicate or containing whitespace/braces: renamed"));
    }
    let (mut end_from_rec, mut end_dropped, mut normalized) = (0usize, 0usize, 0usize);
    let end_site: Vec<Option<[f64; 3]>> = (0..nb)
        .map(|i| {
            let recorded = rec(i, &bones[i].name)
                .and_then(|e| e.get("end_site"))
                .and_then(Value::as_array)
                .filter(|a| a.len() == 3)
                .and_then(|a| a.iter().map(|x| x.as_f64().filter(|x| x.is_finite())).collect::<Option<Vec<f64>>>());
            let aligned = bw_math::quat_angle(rest_pose[i].1) < 1e-9;
            if !children[i].is_empty() {
                end_dropped += usize::from(recorded.is_some());
                return None;
            }
            match recorded.filter(|_| aligned) {
                Some(v) => {
                    end_from_rec += 1;
                    Some(out.point([v[0], v[1], v[2]]))
                }
                None => Some(out.point(quat_rotate(rest_pose[i].1, [0.0, bones[i].length, 0.0]))),
            }
        })
        .collect();
    let channel_names = |i: usize| -> Vec<&'static str> {
        let mut c = Vec::with_capacity(6);
        if pos_ch[i] {
            c.extend(["Xposition", "Yposition", "Zposition"]);
        }
        c.extend(["Zrotation", "Xrotation", "Yrotation"]);
        c
    };
    for (i, b) in bones.iter().enumerate() {
        if let Some(a) = rec(i, &b.name).and_then(|e| e.get("channels")).and_then(Value::as_array) {
            let was: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            normalized += usize::from(was != channel_names(i));
        }
    }
    if normalized > 0 {
        note(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "BVH_CHANNELS_NORMALIZED",
            format!("{normalized} joint(s) imported with another CHANNELS layout: written as [XYZ position] + Zrotation Xrotation Yrotation"),
        );
    }
    if end_dropped > 0 {
        note(RIG_CAT_DROPPED, RIG_SEV_LOW, "BVH_END_SITE_DROPPED", format!("{end_dropped} recorded End Site(s) of joints that now have children"));
    }
    let leaves = (0..nb).filter(|&i| children[i].is_empty()).count();
    if leaves > end_from_rec {
        note(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "BVH_END_SITES_FROM_LENGTH",
            format!("{} leaf bone(s) get an End Site at the bone tail (length along +Y)", leaves - end_from_rec),
        );
    }

    // Lengths re-import derives (first child with a non-zero offset, else End Site).
    let mut len_changed = 0usize;
    for i in 0..nb {
        let child = children[i].iter().map(|&c| bw_math::length(offset[c])).find(|l| *l > 1e-9);
        let derived = child.or(end_site[i].map(bw_math::length).filter(|l| *l > 1e-9)).map(|l| l * o.scale);
        if derived.is_none_or(|d| (d - bones[i].length).abs() > 1e-6 * bones[i].length.abs().max(1.0)) {
            len_changed += 1;
        }
    }
    if len_changed > 0 {
        note(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "BVH_BONE_LENGTH_DERIVED", format!("{len_changed} bone length(s) not stored: BVH lengths follow the child joint or End Site"));
    }

    // Everything else BVH cannot hold.
    let count = |f: &dyn Fn(&BoneInfo) -> bool| bones.iter().filter(|b| f(b)).count();
    let rest_rot = count(&|b| bw_math::quat_angle(b.rest_local.r) > 1e-9);
    let rest_scale = count(&|b| b.rest_local.s.iter().any(|s| (s - 1.0).abs() > 1e-12));
    let mut items: Vec<(usize, u32, u32, &'static str, &str)> = vec![
        (rest_rot, RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "BVH_REST_ROTATIONS_BAKED", "bone(s) with a rest rotation: BVH joint frames are world-aligned, so the rotation moves into the motion (posed world transforms kept; re-import has identity rest rotations)"),
        (rest_scale, RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "BVH_SCALE_BAKED", "bone(s) with a rest scale: baked into offsets; BVH has no scale channels"),
        (shear, RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "BVH_SHEAR", "bone world transform(s) with shear (non-uniform scale under rotation): decomposed"),
        (count(&|b| b.bind_local != b.rest_local), RIG_CAT_DROPPED, RIG_SEV_HIGH, "BVH_BIND_POSE_DROPPED", "bone(s) whose bind pose differs from the rest pose (BVH has one pose)"),
        (count(&|b| b.roll != 0.0), RIG_CAT_DROPPED, RIG_SEV_LOW, "BVH_BONE_ROLL_DROPPED", "bone(s) with roll"),
        (count(&|b| !b.deform), RIG_CAT_DROPPED, RIG_SEV_LOW, "BVH_DEFORM_FLAG_DROPPED", "non-deforming bone(s) (BVH has no deform flag)"),
        (count(&|b| b.role != 0), RIG_CAT_DROPPED, RIG_SEV_LOW, "BVH_BONE_ROLE_DROPPED", "bone role(s)"),
    ];
    let mut order: Vec<usize> = Vec::with_capacity(nb);
    let mut depth = vec![0usize; nb];
    {
        let mut stack: Vec<usize> = (0..nb).filter(|&i| parent[i].is_none()).rev().collect();
        while let Some(i) = stack.pop() {
            order.push(i);
            for &c in children[i].iter().rev() {
                depth[c] = depth[i] + 1;
                stack.push(c);
            }
        }
    }
    let renumbered = order.iter().enumerate().filter(|(k, i)| bones[**i].id as usize != *k).count();
    items.push((renumbered, RIG_CAT_CONVERTED, RIG_SEV_LOW, "BVH_BONE_IDS_RENUMBERED", "bone(s) get new ids on re-import (file order, depth first)"));
    let meshes = r.mesh_count();
    let skinned = (0..meshes).filter(|&m| r.mesh(m).is_some_and(|x| x.skin_skeleton >= 0)).count();
    let morphs: usize = (0..meshes).filter_map(|m| r.mesh(m)).map(|x| x.morph_count).sum();
    items.extend([
        (meshes, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BVH_MESHES_DROPPED", "mesh(es): BVH holds a skeleton and motion only"),
        (skinned, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BVH_SKIN_DROPPED", "skin binding(s) with weights and inverse bind matrices"),
        (morphs, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BVH_MORPHS_DROPPED", "morph target(s)"),
        (r.material_count(), RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BVH_MATERIALS_DROPPED", "material(s)"),
        (r.node_count(), RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BVH_NODES_DROPPED", "scene node(s) and their transforms"),
    ]);
    for (n, cat, sev, code, what) in items {
        if n > 0 {
            note(cat, sev, code, format!("{n} {what}"));
        }
    }
    let first_root = order.first().map(|&i| names[i].as_str()).unwrap_or_default();
    if sk_name != first_root {
        note(RIG_CAT_DROPPED, RIG_SEV_LOW, "BVH_SKELETON_NAME_DROPPED", format!("skeleton name '{sk_name}' (re-import names it after the first ROOT '{first_root}')"));
    }
    let max_depth = depth.iter().copied().max().unwrap_or(0);
    if nb > MAX_JOINTS || max_depth + 1 >= MAX_DEPTH {
        note(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "BVH_IMPORT_LIMITS", format!("{nb} joints, depth {}: beyond what BVH readers (including this one) accept", max_depth + 1));
    }
    let channels: usize = (0..nb).map(|i| channel_names(i).len()).sum();
    if (nf as u64).saturating_mul(channels as u64) > MAX_VALUES || nf as u64 > crate::parse::MAX_FRAMES {
        note(RIG_CAT_ERROR, RIG_SEV_HIGH, "BVH_TOO_LARGE", format!("{nf} frame(s) x {channels} channel(s) exceeds {MAX_VALUES} values"));
        return None;
    }
    if o.z_up {
        note(RIG_CAT_CONVERTED, RIG_SEV_INFO, "BVH_SPACE_CONVERTED", "written Z-up (option 'up_axis'): (x, y, z) -> (x, -z, y)".into());
    }
    note(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "BVH_UNITS_WRITTEN",
        format!("offsets and positions in metres / {} (option 'scale'); {} frame(s) at {} s", num(o.scale), nf, Value::from(frame_time)),
    );

    // Text.
    let mut s = String::with_capacity(256 + nb * 96 + nf * channels * 10);
    s.push_str("HIERARCHY\n");
    let tabs = |s: &mut String, d: usize| s.extend(std::iter::repeat_n('\t', d));
    let v3 = |v: [f64; 3]| format!("{} {} {}", num(v[0]), num(v[1]), num(v[2]));
    let mut stack: Vec<(usize, bool)> = (0..nb).filter(|&i| parent[i].is_none()).rev().map(|i| (i, false)).collect();
    while let Some((i, closing)) = stack.pop() {
        let d = depth[i];
        if closing {
            if let Some(e) = end_site[i] {
                tabs(&mut s, d + 1);
                s.push_str("End Site\n");
                tabs(&mut s, d + 1);
                s.push_str("{\n");
                tabs(&mut s, d + 2);
                let _ = writeln!(s, "OFFSET {}", v3(e));
                tabs(&mut s, d + 1);
                s.push_str("}\n");
            }
            tabs(&mut s, d);
            s.push_str("}\n");
            continue;
        }
        tabs(&mut s, d);
        let _ = writeln!(s, "{} {}", if parent[i].is_none() { "ROOT" } else { "JOINT" }, names[i]);
        tabs(&mut s, d);
        s.push_str("{\n");
        tabs(&mut s, d + 1);
        let _ = writeln!(s, "OFFSET {}", v3(offset[i]));
        tabs(&mut s, d + 1);
        let ch = channel_names(i);
        let _ = writeln!(s, "CHANNELS {} {}", ch.len(), ch.join(" "));
        stack.push((i, true));
        for &c in children[i].iter().rev() {
            stack.push((c, false));
        }
    }
    s.push_str("MOTION\n");
    let _ = writeln!(s, "Frames: {nf}");
    let _ = writeln!(s, "Frame Time: {}", Value::from(frame_time));
    let mut prev: Vec<[f64; 3]> = vec![[0.0; 3]; nb];
    for f in 0..nf {
        let mut first = true;
        let mut put = |s: &mut String, x: f64| {
            if !first {
                s.push(' ');
            }
            first = false;
            s.push_str(&num(x));
        };
        for &i in &order {
            if pos_ch[i] {
                for x in offs[f * nb + i] {
                    put(&mut s, x);
                }
            }
            let mut e = rot::euler_zxy_deg(rots[f * nb + i]);
            if f > 0 {
                for k in 0..3 {
                    e[k] = rot::unwrap_deg(e[k], prev[i][k]);
                }
            }
            prev[i] = e;
            for x in e {
                put(&mut s, x);
            }
        }
        s.push('\n');
    }
    Some(s)
}
