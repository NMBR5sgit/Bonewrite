//! COLLADA `<library_animations>` / `<library_animation_clips>` → IR
//! animation clips (ADR-0060). A child module of `read`.
//!
//! Supported channel targets (COLLADA 1.4.1 "Address Syntax"):
//! * `nodeId/sid` naming the node's `<matrix>` when that is the node's only
//!   transform element (a whole-matrix target, as Bonewrite and most DCC
//!   exporters write it): the `float4x4` samples are brought to canonical
//!   space, retargeted to the IR local of the joint or node and decomposed
//!   into translation / rotation / scale channels; components that stay at
//!   the rest value are not emitted.
//! * `arrayId(i)` naming entry `i` of a morph controller's MORPH_WEIGHT
//!   array: the weights of one controller are merged into one `weights`
//!   channel per IR mesh.
//!
//! Every other target (single components, `<translate>`/`<rotate>` stacks,
//! materials, cameras, ...) is reported Dropped. LINEAR and STEP keys map
//! directly; BEZIER/HERMITE/CARDINAL/BSPLINE keys become LINEAR
//! (Approximated). Key times stay absolute; `<animation_clip>` groups
//! animations into clips, animations no clip names form one clip named
//! `animation`.

use super::*;

/// A channel value within this of the rest value counts as unchanged.
const REST_TOL: f64 = 1e-6;

/// (name, channel elements, declared start, declared end).
type Clip = (String, Vec<usize>, Option<f64>, Option<f64>);

/// (target kind, target, bone, path) → (times, values, step) per clip.
type Keys = BTreeMap<(u32, i32, i32, u32), (Vec<f32>, Vec<f32>, bool)>;

const TARGET_DROPPED: &str = "animation channels whose target was not imported dropped (a skinned instance node, which becomes an identity root; a node outside the instanced visual scene; a dropped morph target)";

struct Sampled {
    times: Vec<f32>,
    /// `float4x4` per key (matrix targets) or one float per key.
    mats: Vec<Mat4>,
    floats: Vec<f64>,
    step: bool,
}

enum Target {
    /// Expanded scene nodes of the targeted `<node>`.
    Matrix(Vec<usize>),
    /// (morph controller, MORPH_WEIGHT index)
    Weight(usize, usize),
}

/// Ancestor-or-self `<animation>` elements of `e`.
fn anim_chain(d: &xml::Dom, e: usize) -> Vec<usize> {
    std::iter::successors(Some(e), |&p| d.parent(p)).filter(|&a| d.name(a) == "animation").collect()
}

fn same(a: &[f64], b: &[f64]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= REST_TOL * x.abs().max(y.abs()).max(1.0))
}

/// Step or linear sample of a scalar key list at `t` (clamped).
fn sample1(times: &[f32], vals: &[f64], step: bool, t: f32) -> f64 {
    let n = times.len();
    if t <= times[0] {
        return vals[0];
    }
    if t >= times[n - 1] {
        return vals[n - 1];
    }
    let i = times.partition_point(|&x| x <= t) - 1;
    if times[i] == t || step {
        return vals[i];
    }
    let s = (f64::from(t) - f64::from(times[i])) / (f64::from(times[i + 1]) - f64::from(times[i]));
    vals[i] + (vals[i + 1] - vals[i]) * s
}

pub(super) fn import(im: &mut Imp<'_>, doc: &Doc, g: &Graph, skels: &Skels, cache: &Cache, at: &[Option<(i32, Mat4)>]) -> R<()> {
    let d = &doc.dom;
    let top: Vec<usize> = d.children_named(ROOT, "library_animations").flat_map(|l| d.children_named(l, "animation").collect::<Vec<_>>()).collect();
    let all_clips: Vec<usize> =
        d.children_named(ROOT, "library_animation_clips").flat_map(|l| d.children_named(l, "animation_clip").collect::<Vec<_>>()).collect();
    if top.is_empty() {
        for c in all_clips {
            im.t.name(
                "DAE_ANIMATION_CLIPS_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "animation clips without animations dropped",
                &doc.label(c, || "animation_clip".into()),
            );
        }
        return Ok(());
    }
    let channels: Vec<usize> = top.iter().flat_map(|&a| d.descendants(a)).filter(|&e| d.name(e) == "channel").collect();

    // Clips: (name, channels, declared start, end).
    let mut clips: Vec<Clip> = Vec::new();
    let mut clipped: BTreeSet<usize> = BTreeSet::new();
    for c in all_clips {
        let name = doc.label(c, || "animation_clip".into());
        let mut members = BTreeSet::new();
        for ia in d.children_named(c, "instance_animation") {
            let url = d.attr(ia, "url").unwrap_or("");
            match doc.url(url) {
                Ok(a) if d.name(a) == "animation" => {
                    members.insert(a);
                }
                _ => im.t.name("DAE_MISSING_REFERENCE", RIG_CAT_WARNING, RIG_SEV_MEDIUM, "reference to an id that does not exist ignored", url),
            }
        }
        clipped.extend(members.iter().copied());
        let chans: Vec<usize> = channels.iter().copied().filter(|&ch| anim_chain(d, ch).iter().any(|a| members.contains(a))).collect();
        let num = |k: &str| d.attr(c, k).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
        if chans.is_empty() {
            im.t.name("DAE_ANIMATION_CLIPS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "animation clips without animation channels dropped", &name);
            continue;
        }
        clips.push((name, chans, num("start"), num("end")));
    }
    let loose: Vec<usize> = channels.iter().copied().filter(|&ch| !anim_chain(d, ch).iter().any(|a| clipped.contains(a))).collect();
    if !loose.is_empty() {
        if !clips.is_empty() {
            im.t.add(
                "DAE_ANIMATIONS_UNCLIPPED",
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "animation channels no <animation_clip> names imported into a clip named 'animation'",
                loose.len(),
            );
        }
        clips.push(("animation".into(), loose, None, None));
    }

    // Expanded nodes per <node> element.
    let mut by_elem: HashMap<usize, Vec<usize>> = HashMap::new();
    for x in 0..g.n() {
        by_elem.entry(g.x[x].elem).or_default().push(x);
    }
    let mut targeted: BTreeSet<usize> = BTreeSet::new();
    let mut parsed: HashMap<usize, Option<(Target, Sampled)>> = HashMap::new();
    for (_, chans, _, _) in &clips {
        for &ch in chans {
            if let Entry::Vacant(slot) = parsed.entry(ch) {
                let p = parse_channel(im, doc, &by_elem, ch);
                if let Some((Target::Matrix(xs), _)) = &p {
                    targeted.extend(xs.iter().copied());
                }
                slot.insert(p);
            }
        }
    }

    let (mut n_clips, mut n_channels) = (0usize, 0usize);
    for (name, chans, start, end) in clips {
        let mut out: Keys = BTreeMap::new();
        // Morph controller → MORPH_WEIGHT index → samples.
        let mut weights: BTreeMap<usize, BTreeMap<usize, &Sampled>> = BTreeMap::new();
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for ch in &chans {
            let Some(Some((tg, s))) = parsed.get(ch) else { continue };
            lo = lo.min(s.times[0]);
            hi = hi.max(s.times[s.times.len() - 1]);
            let label = d.attr(*ch, "target").unwrap_or("").to_string();
            match tg {
                Target::Weight(mc, k) => {
                    if weights.entry(*mc).or_default().insert(*k, s).is_some() {
                        im.t.name(
                            "DAE_ANIMATION_DUPLICATE_TARGET",
                            RIG_CAT_DROPPED,
                            RIG_SEV_MEDIUM,
                            "a second channel for the same target in one clip dropped",
                            &label,
                        );
                    }
                }
                Target::Matrix(xs) => {
                    let mut used = false;
                    for &x in xs {
                        let bone = skels
                            .slot
                            .get(&BoneRef::Node(x))
                            .and_then(|&(sk, b)| skels.anim_pre.get(&x).map(|p| (RIG_ANIM_TARGET_BONE, skels.list[sk].handle, b as i32, *p)));
                        let node = at[x].map(|(h, p)| (RIG_ANIM_TARGET_NODE, h, -1, p));
                        for (kind, target, b, pre) in bone.into_iter().chain(node) {
                            used = true;
                            // Moving document ancestors are not followed by a retargeted (re-rooted) local.
                            if pre != IDENTITY && std::iter::successors(g.x[x].parent, |&p| g.x[p].parent).any(|p| targeted.contains(&p)) {
                                im.t.name(
                                    "DAE_ANIMATION_PARENT_STATIC",
                                    RIG_CAT_APPROXIMATED,
                                    RIG_SEV_MEDIUM,
                                    "animated joint or node re-rooted under an animated ancestor: retargeted with the ancestor at rest",
                                    &label,
                                );
                            }
                            let rest = decompose(&mat4_mul(&pre, &g.local[x]), SHEAR_TOL).0;
                            let mut tv = Vec::with_capacity(s.times.len() * 3);
                            let mut rv = Vec::with_capacity(s.times.len() * 4);
                            let mut sv = Vec::with_capacity(s.times.len() * 3);
                            let mut prev: Option<[f64; 4]> = None;
                            let mut sheared = false;
                            for m in &s.mats {
                                let (trs, sh) = decompose(&mat4_mul(&pre, &im.conj(m)), SHEAR_TOL);
                                sheared |= sh;
                                let mut q = trs.r;
                                // Hemisphere continuity (first key: the rest's).
                                let refq = prev.unwrap_or(rest.r);
                                if q.iter().zip(refq).map(|(a, b)| a * b).sum::<f64>() < 0.0 {
                                    q = q.map(|v| -v);
                                }
                                prev = Some(q);
                                tv.extend(trs.t);
                                rv.extend(q);
                                sv.extend(trs.s);
                            }
                            if sheared {
                                im.t.name(
                                    "DAE_ANIMATION_SHEAR",
                                    RIG_CAT_APPROXIMATED,
                                    RIG_SEV_MEDIUM,
                                    "sheared animated matrices decomposed to translation / rotation / scale",
                                    &label,
                                );
                            }
                            let keys = s.times.len();
                            for (path, vals, restv, w) in [
                                (RIG_ANIM_PATH_TRANSLATION, tv, rest.t.to_vec(), 3),
                                (RIG_ANIM_PATH_ROTATION, rv, rest.r.to_vec(), 4),
                                (RIG_ANIM_PATH_SCALE, sv, rest.s.to_vec(), 3),
                            ] {
                                let unchanged = (0..keys).all(|k| {
                                    let v = &vals[k * w..k * w + w];
                                    same(v, &restv) || (path == RIG_ANIM_PATH_ROTATION && same(&v.iter().map(|x| -x).collect::<Vec<_>>(), &restv))
                                });
                                if unchanged {
                                    continue;
                                }
                                let key = (kind, target, b, path);
                                if out.contains_key(&key) {
                                    im.t.name(
                                        "DAE_ANIMATION_DUPLICATE_TARGET",
                                        RIG_CAT_DROPPED,
                                        RIG_SEV_MEDIUM,
                                        "a second channel for the same target in one clip dropped",
                                        &label,
                                    );
                                    continue;
                                }
                                out.insert(key, (s.times.clone(), vals.iter().map(|&v| v as f32).collect(), s.step));
                            }
                        }
                    }
                    if !used {
                        im.t.name("DAE_ANIMATION_TARGET_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, TARGET_DROPPED, &label);
                    }
                }
            }
        }
        // Morph weights: one channel per IR mesh of the controller.
        for (mc, per) in &weights {
            let Some(Some(md)) = cache.morphs.get(mc) else { continue };
            let defaults: HashMap<usize, f32> = md.src.iter().zip(&md.targets).map(|(&k, t)| (k, t.1)).collect();
            for (h, slots) in cache.morph_meshes.get(mc).map(Vec::as_slice).unwrap_or_default() {
                let irn = slots.iter().flatten().count();
                for (&k, _) in per.iter().filter(|(k, _)| slots.get(**k).copied().flatten().is_none()) {
                    im.t.name(
                        "DAE_ANIMATION_TARGET_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        TARGET_DROPPED,
                        &format!("{}({k})", doc.label(*mc, || "controller".into())),
                    );
                }
                if irn == 0 {
                    continue;
                }
                let live: Vec<(usize, &Sampled)> = per.iter().filter_map(|(&k, s)| slots.get(k).copied().flatten().map(|i| (i, *s))).collect();
                if live.is_empty() {
                    continue;
                }
                let mut times: Vec<f32> = live.iter().flat_map(|(_, s)| s.times.iter().copied()).collect();
                times.sort_by(f32::total_cmp);
                times.dedup();
                let step = live.iter().all(|(_, s)| s.step);
                if live.len() < irn || live.iter().any(|(_, s)| s.times != times || s.step != step) {
                    im.t.name(
                        "DAE_MORPH_WEIGHTS_RESAMPLED",
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_LOW,
                        "morph weight channels with different keys (or targets without a channel) merged at the union of their key times",
                        &doc.label(*mc, || "controller".into()),
                    );
                }
                let mut vals = Vec::with_capacity(times.len() * irn);
                for &t in &times {
                    for i in 0..irn {
                        let k = slots.iter().position(|s| *s == Some(i)).unwrap_or(0);
                        vals.push(match live.iter().find(|(j, _)| *j == i) {
                            Some((_, s)) => sample1(&s.times, &s.floats, s.step, t) as f32,
                            None => defaults.get(&k).copied().unwrap_or(0.0),
                        });
                    }
                }
                out.insert((RIG_ANIM_TARGET_MORPH, *h, -1, RIG_ANIM_PATH_WEIGHTS), (times, vals, step));
            }
        }
        if start.is_some_and(|s| s > f64::from(lo) + 1e-6) || end.is_some_and(|e| e < f64::from(hi) - 1e-6) {
            im.t.name(
                "DAE_ANIMATION_CLIP_RANGE_IGNORED",
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "<animation_clip> start/end narrower than its keys: every key kept (absolute times)",
                &name,
            );
        }
        if out.is_empty() {
            continue;
        }
        let clip = im.w.add_animation(&name)?;
        n_clips += 1;
        for ((kind, target, bone, path), (times, values, step)) in &out {
            let info = ChannelInfo {
                target_kind: *kind,
                target: *target,
                bone: *bone,
                path: *path,
                interpolation: if *step { RIG_INTERP_STEP } else { RIG_INTERP_LINEAR },
                times,
                values,
            };
            im.w.add_anim_channel(clip, &info)?;
            n_channels += 1;
        }
    }
    if n_clips > 0 {
        im.w.report(RIG_CAT_READ, RIG_SEV_INFO, "DAE_ANIMATIONS_READ", &format!("{n_clips} animation clip(s), {n_channels} channel(s)"));
    }
    Ok(())
}

/// The target and samples of one `<channel>`; `None` (reported) when it
/// cannot be imported.
fn parse_channel(im: &mut Imp<'_>, doc: &Doc, by_elem: &HashMap<usize, Vec<usize>>, ch: usize) -> Option<(Target, Sampled)> {
    let d = &doc.dom;
    let target = d.attr(ch, "target").unwrap_or("").trim().to_string();
    let unsupported = |im: &mut Imp<'_>| {
        im.t.name("DAE_ANIMATION_TARGET_UNSUPPORTED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation channels dropped: only a whole <matrix> that is its node's only transform element and morph weights are imported (not components, transform stacks, materials or cameras)", &target);
    };
    let invalid = |im: &mut Imp<'_>, why: String| {
        im.t.name("DAE_ANIMATION_INVALID", RIG_CAT_DROPPED, RIG_SEV_HIGH, "malformed animation channels dropped", &format!("{target}: {why}"));
    };

    // Target.
    let tg = if let Some((id, sid)) = target.split_once('/') {
        let node = doc.by_id(id).filter(|&e| d.name(e) == "node");
        let Some(node) = node else {
            unsupported(im);
            return None;
        };
        const XF: [&str; 6] = ["matrix", "translate", "rotate", "scale", "lookat", "skew"];
        let xf: Vec<usize> = d.children(node).filter(|&c| XF.contains(&d.name(c))).collect();
        match xf.as_slice() {
            [m] if d.name(*m) == "matrix" && d.attr(*m, "sid") == Some(sid) => {}
            _ => {
                unsupported(im);
                return None;
            }
        }
        let xs = by_elem.get(&node).cloned().unwrap_or_default();
        if xs.is_empty() {
            im.t.name("DAE_ANIMATION_TARGET_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, TARGET_DROPPED, &target);
            return None;
        }
        Target::Matrix(xs)
    } else if let Some((id, rest)) = target.split_once('(') {
        let k = rest.strip_suffix(')').and_then(|v| v.trim().parse::<usize>().ok());
        let arr = doc.by_id(id);
        // The array, or the source holding it.
        let src = arr.and_then(|a| if d.name(a) == "source" { Some(a) } else { d.parent(a).filter(|&p| d.name(p) == "source") });
        let ctrl = src.and_then(|s| std::iter::successors(Some(s), |&p| d.parent(p)).find(|&p| d.name(p) == "controller"));
        let morph = ctrl.and_then(|c| d.child(c, "morph"));
        let is_weight = match (morph, src) {
            (Some(m), Some(s)) => d.child(m, "targets").and_then(|t| inputs(d, t).ok()).is_some_and(|ins| {
                let sid = d.attr(s, "id").unwrap_or("");
                ins.iter().any(|i| i.semantic == "MORPH_WEIGHT" && i.source.strip_prefix('#') == Some(sid))
            }),
            _ => false,
        };
        match (is_weight, ctrl, k) {
            (true, Some(c), Some(k)) => Target::Weight(c, k),
            _ => {
                unsupported(im);
                return None;
            }
        }
    } else {
        unsupported(im);
        return None;
    };

    // Sampler.
    let sampler = match d.attr(ch, "source").map(|u| doc.url(u)) {
        Some(Ok(s)) if d.name(s) == "sampler" => s,
        _ => {
            invalid(im, "channel source is not a <sampler>".into());
            return None;
        }
    };
    let ins = match inputs(d, sampler) {
        Ok(i) => i,
        Err(e) => {
            invalid(im, e);
            return None;
        }
    };
    let load = |sem: &str| -> Option<Result<Source, String>> {
        let i = ins.iter().find(|i| i.semantic == sem)?;
        Some(match doc.url(&i.source) {
            Ok(e) if d.name(e) == "source" => Source::load(doc, e),
            _ => Err(format!("{sem} source '{}' does not name a <source>", i.source)),
        })
    };
    let (input, output) = match (load("INPUT"), load("OUTPUT")) {
        (Some(Ok(i)), Some(Ok(o))) => (i, o),
        (Some(Err(e)), _) | (_, Some(Err(e))) => {
            invalid(im, e);
            return None;
        }
        _ => {
            invalid(im, "sampler without INPUT or OUTPUT".into());
            return None;
        }
    };
    let keys = input.count;
    let times: Vec<f32> = (0..keys).map(|k| input.float(k, 0) as f32).collect();
    if keys == 0 || !input.is_float() || !times.iter().all(|t| t.is_finite()) || !times.windows(2).all(|w| w[0] < w[1]) {
        invalid(im, "key times are empty or not strictly increasing".into());
        return None;
    }
    if output.count < keys || !output.is_float() {
        invalid(im, format!("OUTPUT has {} value(s) for {keys} key(s)", output.count));
        return None;
    }
    let interp: Vec<String> = match load("INTERPOLATION") {
        Some(Ok(s)) => (0..keys).map(|k| s.name(k).unwrap_or("LINEAR").trim().to_string()).collect(),
        Some(Err(e)) => {
            invalid(im, e);
            return None;
        }
        None => vec!["LINEAR".into(); keys],
    };
    let step = interp.iter().all(|i| i == "STEP");
    if !step && interp.iter().any(|i| i != "LINEAR") {
        let mut kinds: Vec<&str> = interp.iter().map(String::as_str).filter(|i| *i != "LINEAR").collect();
        kinds.sort_unstable();
        kinds.dedup();
        im.t.name(
            "DAE_ANIMATION_INTERPOLATION_APPROXIMATED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "animation keys with other interpolations imported as linear",
            &format!("{target} ({})", kinds.join(", ")),
        );
    }
    let mut s = Sampled { times, mats: Vec::new(), floats: Vec::new(), step };
    match tg {
        Target::Matrix(_) => {
            if !output.matrix {
                invalid(im, "a <matrix> target needs a float4x4 OUTPUT".into());
                return None;
            }
            for k in 0..keys {
                match output.matrix(k) {
                    Some(m) => s.mats.push(m),
                    None => {
                        invalid(im, "OUTPUT matrix out of range".into());
                        return None;
                    }
                }
            }
        }
        Target::Weight(..) => {
            if output.comps() != 1 {
                invalid(im, "a morph weight target needs one float per key".into());
                return None;
            }
            s.floats = (0..keys).map(|k| output.float(k, 0)).collect();
        }
    }
    Some((tg, s))
}
