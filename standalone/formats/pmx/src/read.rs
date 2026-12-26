//! PMX / PMD model → IR (ADR-0061, Decision).
//!
//! MMD space is left-handed, Y-up, in MMD units. A point or direction maps
//! to `(x, y, -z)` (times `scale` for points), a rotation quaternion to
//! `(-x, -y, z, w)` and triangle winding is reversed (indices 0 and 2
//! swapped), as three.js `MMDParser` does. Bones get an orientation `A`
//! that turns +Y to the tail direction (the parent's when the tail is
//! empty); rest locals are `A_p⁻¹ A_i` and `A_p⁻¹ (p_i - p_p)`, so a VMD
//! rotation `q` becomes the local rotation `A_p⁻¹ q A_i` ([`crate::motion`]).

use crate::bin::{sjis_bytes, sjis_truncate};
use crate::model::*;
use bw_math::{Mat4, QUAT_IDENTITY, Quat, Trs, Vec3, dot, length, mat4_inverse, normalize, quat_conj, quat_from_to, quat_mul, quat_rotate, scale, sub};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Reporting with per-code counts, flushed once at the end.
#[derive(Default)]
pub(crate) struct Tally {
    entries: BTreeMap<(&'static str, String), (u32, u32, usize)>,
}

impl Tally {
    pub fn add(&mut self, cat: u32, sev: u32, code: &'static str, msg: impl Into<String>) {
        self.entries.entry((code, msg.into())).or_insert((cat, sev, 0)).2 += 1;
    }
    pub fn flush(&self, w: &mut SceneWriter) {
        for ((code, msg), (cat, sev, n)) in &self.entries {
            let m = if *n > 1 { format!("{msg} ({n}x)") } else { msg.clone() };
            w.report(*cat, *sev, code, &m);
        }
    }
}

/// Import options.
#[derive(Debug, Clone, PartialEq)]
pub struct Opts {
    /// Metres per MMD unit.
    pub scale: f64,
    /// VMD import: the model the motion is applied to, relative to the
    /// VMD's folder.
    pub model: Option<String>,
}

pub const DEFAULT_SCALE: f64 = 0.08;

impl Default for Opts {
    fn default() -> Self {
        Self { scale: DEFAULT_SCALE, model: None }
    }
}

pub fn parse_opts(json: &str) -> Result<Opts, String> {
    let v: J = serde_json::from_str(json).map_err(|e| format!("options are not JSON: {e}"))?;
    let o = v.as_object().ok_or("options must be a JSON object")?;
    let mut out = Opts::default();
    for (k, v) in o {
        match k.as_str() {
            "scale" => {
                let s = v.as_f64().filter(|s| s.is_finite() && *s > 0.0).ok_or("scale must be a positive number (metres per MMD unit)")?;
                out.scale = s;
            }
            "model" => match v {
                J::Null => {}
                J::String(s) if s.trim().is_empty() => {}
                J::String(s) => out.model = Some(s.clone()),
                _ => return Err("model must be a string (a .pmx or .pmd path relative to the .vmd file)".into()),
            },
            other => return Err(format!("unknown option '{other}' (known: scale, model)")),
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ paths

fn sep_of(base: &str) -> char {
    if base.contains('\\') { '\\' } else { '/' }
}

/// Lexical normalisation: `.` removed, `..` applied, one separator.
pub(crate) fn normalize_path(p: &str, sep: char) -> String {
    let p = p.replace(['/', '\\'], &sep.to_string());
    let lead = if p.starts_with(sep) { sep.to_string() } else { String::new() };
    let mut parts: Vec<&str> = vec![];
    for s in p.split(sep) {
        match s {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != ".." && !l.ends_with(':')) => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("{lead}{}", parts.join(&sep.to_string()))
}

fn is_absolute(p: &str) -> bool {
    p.starts_with('/') || p.starts_with('\\') || (p.len() > 2 && p.as_bytes()[1] == b':')
}

/// `rel` (MMD paths use `\`) resolved against `dir`.
pub(crate) fn join(dir: &str, rel: &str) -> String {
    let sep = sep_of(dir);
    if is_absolute(rel) {
        return normalize_path(rel, sep);
    }
    normalize_path(&format!("{dir}{sep}{rel}"), sep)
}

pub(crate) fn parent_dir(p: &str) -> Option<&str> {
    let i = p.rfind(['/', '\\'])?;
    Some(&p[..i])
}

pub(crate) fn last_component(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

pub(crate) fn inside(path: &str, dir: &str) -> bool {
    let (p, d) = (path.to_ascii_lowercase(), dir.to_ascii_lowercase());
    p.starts_with(&d) && p[d.len()..].starts_with(['/', '\\'])
}

fn mime_of(name: &str, data: &[u8]) -> String {
    if data.starts_with(b"\x89PNG") {
        return "image/png".into();
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".into();
    }
    if data.starts_with(b"BM") {
        return "image/bmp".into();
    }
    if data.starts_with(b"DDS ") {
        return "image/vnd-ms.dds".into();
    }
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "tga" => "image/x-tga",
        "bmp" | "sph" | "spa" => "image/bmp",
        "dds" => "image/vnd-ms.dds",
        _ => "",
    }
    .into()
}

// ------------------------------------------------------------------ space

/// MMD direction → IR direction (unscaled).
pub(crate) fn cdir(p: [f32; 3]) -> Vec3 {
    [f64::from(p[0]), f64::from(p[1]), -f64::from(p[2])]
}
/// MMD point → IR point in metres.
pub(crate) fn cpos(p: [f32; 3], s: f64) -> Vec3 {
    scale(cdir(p), s)
}
/// MMD quaternion (x, y, z, w) → IR quaternion.
pub(crate) fn cquat(q: [f32; 4]) -> Quat {
    bw_math::quat_normalize([-f64::from(q[0]), -f64::from(q[1]), f64::from(q[2]), f64::from(q[3])]).unwrap_or(QUAT_IDENTITY)
}

fn v3f(v: Vec3) -> [f32; 3] {
    v.map(|c| c as f32)
}

pub(crate) fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

pub(crate) fn same_rot(a: Quat, b: Quat) -> bool {
    (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs() > 1.0 - 1e-9
}

/// Principal canonical axis of a vector: (index, sign).
pub(crate) fn principal(a: Vec3) -> Option<(usize, f64)> {
    let i = (0..3).find(|&i| (a[i].abs() - 1.0).abs() < 1e-6)?;
    (0..3).filter(|&k| k != i).all(|k| a[k].abs() < 1e-6).then(|| (i, a[i].signum()))
}

/// Unique names: the first keeps its name, later ones get `_2`, `_3`, ...
/// Empty names become `<fallback>_<index>`.
pub(crate) fn unique_names(names: &[String], fallback: &str) -> (Vec<String>, bool) {
    let mut seen = BTreeSet::new();
    let mut changed = false;
    let mut out = Vec::with_capacity(names.len());
    for (i, n) in names.iter().enumerate() {
        let base = if n.is_empty() {
            changed = true;
            format!("{fallback}_{i}")
        } else {
            n.clone()
        };
        let mut name = base.clone();
        let mut k = 2;
        while !seen.insert(name.clone()) {
            changed = true;
            name = format!("{base}_{k}");
            k += 1;
        }
        out.push(name);
    }
    (out, changed)
}

pub(crate) const ROT: [&str; 3] = ["rotate_x", "rotate_y", "rotate_z"];
pub(crate) const MOVE: [&str; 3] = ["translate_x", "translate_y", "translate_z"];

// ------------------------------------------------------------------ bones

/// The skeleton in IR bone order (parents first).
#[derive(Debug, Clone, Default)]
pub(crate) struct Skel {
    /// IR index → source index.
    pub old: Vec<usize>,
    /// Source index → IR index.
    pub new: Vec<usize>,
    /// IR parent index, -1 for roots.
    pub parent: Vec<i32>,
    /// World head (metres) and orientation per IR index.
    pub head: Vec<Vec3>,
    pub a: Vec<Quat>,
    pub rest_t: Vec<Vec3>,
    pub rest_r: Vec<Quat>,
    pub length: Vec<f64>,
    /// IR bone names (unique) and the source names (VMD matching).
    pub names: Vec<String>,
    pub src_names: Vec<String>,
}

impl Skel {
    pub fn parent_a(&self, i: usize) -> Quat {
        usize::try_from(self.parent[i]).map_or(QUAT_IDENTITY, |p| self.a[p])
    }
    pub fn ibm(&self, i: usize) -> Mat4 {
        let m = Trs { t: self.head[i], r: self.a[i], s: [1.0; 3] }.to_mat4();
        mat4_inverse(&m).unwrap_or(bw_math::IDENTITY)
    }
}

fn valid(i: i32, n: usize) -> Option<usize> {
    usize::try_from(i).ok().filter(|&i| i < n)
}

/// Topological order (a bone after its parent, otherwise source order),
/// orientations, rest locals and lengths.
pub(crate) fn build_skel(m: &Model, s: f64, t: &mut Tally) -> Skel {
    let n = m.bones.len();
    let mut parent: Vec<Option<usize>> = m.bones.iter().enumerate().map(|(i, b)| valid(b.parent, n).filter(|&p| p != i)).collect();
    for (i, b) in m.bones.iter().enumerate() {
        if b.parent >= 0 && parent[i].is_none() {
            t.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "PMX_BONE_PARENT_INVALID",
                format!("bone '{}' names parent {} that does not exist; it is a root", b.name, b.parent),
            );
        }
    }
    // Kahn-style passes in source order; a cycle is broken at its first bone.
    let mut placed = vec![false; n];
    let mut old = Vec::with_capacity(n);
    while old.len() < n {
        let before = old.len();
        for i in 0..n {
            if !placed[i] && parent[i].is_none_or(|p| placed[p]) {
                placed[i] = true;
                old.push(i);
            }
        }
        if old.len() == before {
            let i = (0..n).find(|&i| !placed[i]).unwrap_or(0);
            t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "PMX_BONE_PARENT_INVALID", format!("bone '{}' is in a parent cycle; it is made a root", m.bones[i].name));
            parent[i] = None;
        }
    }
    if old.iter().enumerate().any(|(k, &o)| k != o) {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "PMX_BONES_REORDERED",
            "bones reordered so that every parent precedes its children (skin weights and references remapped)",
        );
    }
    let mut new = vec![0usize; n];
    for (k, &o) in old.iter().enumerate() {
        new[o] = k;
    }
    let (names, changed) = unique_names(&old.iter().map(|&o| m.bones[o].name.clone()).collect::<Vec<_>>(), "bone");
    if changed {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_NAME_UNIQUIFIED", "empty or repeated bone names made unique (VMD keys still match the source names)");
    }
    let mut sk = Skel { old: old.clone(), new: new.clone(), names, ..Default::default() };
    for &o in &old {
        let b = &m.bones[o];
        let head = cpos(b.pos, s);
        let p = parent[o].map(|p| new[p]);
        let tail_vec = match b.tail {
            Tail::Offset(v) => cpos(v, s),
            Tail::Bone(j) => match valid(j, n).filter(|&j| j != o) {
                Some(j) => sub(cpos(m.bones[j].pos, s), head),
                None => [0.0; 3],
            },
        };
        let len = length(tail_vec);
        let pa = p.map_or(QUAT_IDENTITY, |p| sk.a[p]);
        let (a, len) = if len > 1e-9 {
            (quat_from_to([0.0, 1.0, 0.0], tail_vec), len)
        } else {
            t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "PMX_BONE_LENGTH_DEFAULTED",
                format!(
                    "bone(s) without a tail get the parent's orientation and a length of one MMD unit ({s} m); the raw tail is in the bone extension pmx:bone"
                ),
            );
            (pa, s)
        };
        let (rest_t, rest_r) = match p {
            Some(p) => (quat_rotate(quat_conj(pa), sub(head, sk.head[p])), quat_mul(quat_conj(pa), a)),
            None => (head, a),
        };
        sk.parent.push(p.map_or(-1, |p| p as i32));
        sk.head.push(head);
        sk.a.push(a);
        sk.rest_t.push(rest_t);
        sk.rest_r.push(rest_r);
        sk.length.push(len);
        sk.src_names.push(b.name.clone());
    }
    sk
}

/// The `pmx:bone` extension: every source field, in source space.
fn bone_json(m: &Model, i: usize) -> J {
    let b = &m.bones[i];
    let mut o = Map::new();
    o.insert("index".into(), J::from(i));
    o.insert("parent".into(), m.bone_ref(b.parent));
    o.insert("position".into(), fv(&b.pos));
    o.insert("layer".into(), J::from(b.layer));
    o.insert("flags".into(), J::from(b.flags));
    o.insert("flag_names".into(), J::Array(FLAG_NAMES.iter().filter(|(f, _)| b.flags & f != 0).map(|(_, n)| J::from(*n)).collect()));
    o.insert(
        "tail".into(),
        match b.tail {
            Tail::Offset(v) => json!({ "offset": fv(&v) }),
            Tail::Bone(j) => json!({ "bone": m.bone_ref(j) }),
        },
    );
    if let Some((src, ratio)) = b.append {
        o.insert("append".into(), json!({ "bone": m.bone_ref(src), "ratio": f(ratio) }));
    }
    if let Some(a) = b.fixed_axis {
        o.insert("fixed_axis".into(), fv(&a));
    }
    if let Some((x, z)) = b.local_axis {
        o.insert("local_axis".into(), json!({ "x": fv(&x), "z": fv(&z) }));
    }
    if let Some(k) = b.external_parent {
        o.insert("external_parent_key".into(), J::from(k));
    }
    if let Some(ik) = &b.ik {
        let links: Vec<J> = ik
            .links
            .iter()
            .map(|l| {
                let mut e = Map::new();
                e.insert("bone".into(), m.bone_ref(l.bone));
                if let Some((lo, hi)) = l.limits {
                    e.insert("lower".into(), fv(&lo));
                    e.insert("upper".into(), fv(&hi));
                }
                J::Object(e)
            })
            .collect();
        o.insert("ik".into(), json!({ "target": m.bone_ref(ik.target), "loops": ik.loops, "limit_angle": f(ik.limit_angle), "links": links }));
    }
    if let Some((kind, ikp)) = b.pmd {
        o.insert("pmd".into(), json!({ "type": kind, "ik_parent": m.bone_ref(ikp) }));
    }
    J::Object(o)
}

/// IK limits in IR terms (ADR-0061, Constraints): ranges about the IR world axes,
/// then expressed in the link's local frame.
pub(crate) fn ik_limit(lo: [f32; 3], hi: [f32; 3], a: Quat) -> Result<J, String> {
    let (lo, hi) = (lo.map(f64::from), hi.map(f64::from));
    // Handedness: X and Y angles change sign, Z keeps it.
    let world: [(f64, f64); 3] = [(-hi[0], -lo[0]), (-hi[1], -lo[1]), (lo[2], hi[2])];
    let ai = quat_conj(a);
    let axes: Vec<Vec3> = (0..3).map(|k| quat_rotate(ai, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]][k])).collect();
    let perm: Vec<Option<(usize, f64)>> = axes.iter().map(|v| principal(*v)).collect();
    if perm.iter().all(Option::is_some) {
        let mut out = [J::Null, J::Null, J::Null];
        for (k, p) in perm.iter().enumerate() {
            let (j, sg) = p.unwrap_or((k, 1.0));
            let (a, b) = world[k];
            let (mn, mx) = if sg > 0.0 { (a, b) } else { (-b, -a) };
            out[j] = json!({ "min": mn.min(mx), "max": mx.max(mn) });
        }
        return Ok(json!({ "type": "limit_rotation", "axes": out }));
    }
    let free: Vec<usize> = (0..3).filter(|&k| (world[k].1 - world[k].0).abs() > 1e-9 || world[k].0.abs() > 1e-9).collect();
    if free.len() == 1 {
        let k = free[0];
        let (mn, mx) = world[k];
        return Ok(json!({ "type": "hinge", "axis": axes[k], "limits": { "min": mn.min(mx), "max": mx.max(mn) } }));
    }
    Err("the link's bone frame is not axis-aligned with the source axes and more than one axis is limited".into())
}

/// Rig constraints in MMD evaluation order: by transform level, then bone
/// index; per bone the fixed-axis hinge, append drivers, then its IK
/// solver followed by the limits of its links.
pub(crate) fn constraints(m: &Model, sk: &Skel, t: &mut Tally) -> Vec<J> {
    let n = m.bones.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (m.bones[i].layer, i));
    let mut out: Vec<J> = vec![];
    let owner = |i: usize| json!({ "skeleton": 0, "bone": sk.new[i] });
    let mut push = |out: &mut Vec<J>, name: String, own: J, kind: J, props: Map<String, J>| {
        let mut c = json!({ "id": out.len(), "name": name, "owner": own, "kind": kind });
        if !props.is_empty() {
            c["properties"] = J::Object(props);
        }
        out.push(c);
    };
    for &i in &order {
        let b = &m.bones[i];
        let ni = sk.new[i];
        let bn = &sk.names[ni];
        if let Some(ax) = b.fixed_axis.filter(|_| b.flags & FLAG_FIXED_AXIS != 0) {
            match normalize(cdir(ax)) {
                Some(w) => {
                    let local = quat_rotate(quat_conj(sk.a[ni]), w);
                    push(&mut out, format!("{bn} fixed axis"), owner(i), json!({ "type": "hinge", "axis": local }), Map::new());
                    t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_FIXED_AXIS_HINGE", "fixed-axis bones are hinge constraints about that axis");
                    if b.flags & FLAG_TRANSLATE != 0 {
                        t.add(
                            RIG_CAT_APPROXIMATED,
                            RIG_SEV_LOW,
                            "PMX_FIXED_AXIS_HINGE",
                            format!("bone '{}' has a fixed axis and is translatable; the hinge holds its translation at rest", b.name),
                        );
                    }
                }
                None => {
                    t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "PMX_FIXED_AXIS_HINGE", format!("bone '{}' has a zero fixed axis; no hinge (kept in pmx:bone)", b.name))
                }
            }
        }
        if let Some((src, ratio)) = b.append.filter(|_| b.flags & (FLAG_APPEND_ROTATE | FLAG_APPEND_TRANSLATE) != 0) {
            let si = valid(src, n).filter(|&s| s != i);
            match si {
                None => t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "PMX_APPEND_UNSUPPORTED",
                    format!("bone '{}' appends from bone {src}, which does not exist; kept in pmx:bone", b.name),
                ),
                Some(_) if b.flags & FLAG_APPEND_LOCAL != 0 => t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "PMX_APPEND_LOCAL_UNSUPPORTED",
                    format!("bone '{}' uses local append (flag 0x80), which has no IR equivalent; kept in pmx:bone", b.name),
                ),
                Some(s) => {
                    let ns = sk.new[s];
                    let src_name = &sk.names[ns];
                    let mut kinds: Vec<(&str, [&str; 3], bool)> = vec![];
                    if b.flags & FLAG_APPEND_ROTATE != 0 {
                        kinds.push(("rotation", ROT, same_rot(sk.a[ni], sk.a[ns])));
                    }
                    if b.flags & FLAG_APPEND_TRANSLATE != 0 {
                        kinds.push(("translation", MOVE, same_rot(sk.parent_a(ni), sk.parent_a(ns))));
                    }
                    for (what, chans, ok) in kinds {
                        if !ok {
                            t.add(
                                RIG_CAT_DROPPED,
                                RIG_SEV_MEDIUM,
                                "PMX_APPEND_UNSUPPORTED",
                                format!(
                                    "bone '{}' appends the {what} of '{}', whose bone frame differs; no driver (kept in pmx:bone)",
                                    b.name, m.bones[s].name
                                ),
                            );
                            continue;
                        }
                        for ch in chans {
                            let mut props = Map::new();
                            props.insert("pmx:append".into(), J::from(what));
                            push(
                                &mut out,
                                format!("{bn} append {ch}"),
                                owner(i),
                                json!({ "type": "driver", "source": { "kind": "bone", "skeleton": 0, "bone": ns, "channel": ch }, "channel": ch, "ratio": f64::from(ratio) }),
                                props,
                            );
                        }
                        t.add(
                            RIG_CAT_APPROXIMATED,
                            RIG_SEV_MEDIUM,
                            "PMX_APPEND_APPROXIMATED",
                            format!(
                                "append {what} ('{}' from '{src_name}') is a driver per Euler channel: exact for single-axis motion; the owner's own keys on those channels are replaced, not added to",
                                b.name
                            ),
                        );
                    }
                }
            }
        }
        if b.flags & FLAG_EXTERNAL_PARENT != 0 {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "PMX_EXTERNAL_PARENT_DROPPED",
                format!("bone '{}' has an external parent (scene-level in MMD); kept in pmx:bone", b.name),
            );
        }
        if b.flags & FLAG_AFTER_PHYSICS != 0 {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_INFO,
                "PMX_AFTER_PHYSICS_IGNORED",
                "the 'deform after physics' flag has no meaning without physics; kept in pmx:bone",
            );
        }
        if let Some(ik) = &b.ik {
            ik_constraints(m, sk, t, i, ik, &mut out, &mut push);
        }
    }
    out
}

type Push<'a> = dyn FnMut(&mut Vec<J>, String, J, J, Map<String, J>) + 'a;

fn ik_constraints(m: &Model, sk: &Skel, t: &mut Tally, i: usize, ik: &Ik, out: &mut Vec<J>, push: &mut Push<'_>) {
    let n = m.bones.len();
    let b = &m.bones[i];
    let links: Option<Vec<usize>> = ik.links.iter().map(|l| valid(l.bone, n)).collect();
    let why = match (&links, valid(ik.target, n)) {
        (_, None) => Some(format!("its target bone {} does not exist", ik.target)),
        (None, _) => Some("a link bone does not exist".to_string()),
        (Some(l), _) if l.is_empty() => Some("it has no links".to_string()),
        (Some(l), _) if l.contains(&i) => Some("the IK bone is one of its own links".to_string()),
        (Some(l), _) if l.windows(2).any(|w| valid(m.bones[w[0]].parent, n) != Some(w[1]) || sk.parent[sk.new[w[0]]] != sk.new[w[1]] as i32) => {
            Some("its links are not a parent chain (link k + 1 must be the parent of link k)".to_string())
        }
        _ => None,
    };
    let (Some(links), Some(target), None) = (links, valid(ik.target, n), &why) else {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "PMX_IK_CHAIN_UNSUPPORTED",
            format!("IK of bone '{}' is not mapped: {}; kept in pmx:bone", b.name, why.unwrap_or_default()),
        );
        return;
    };
    let owner = sk.new[links[0]];
    let mut props = Map::new();
    props.insert("pmx:limit_angle".into(), f(ik.limit_angle));
    props.insert("pmx:target".into(), J::from(sk.names[sk.new[target]].clone()));
    let iterations = ik.loops.clamp(1, 1000);
    push(
        out,
        format!("{} IK", sk.names[sk.new[i]]),
        json!({ "skeleton": 0, "bone": owner }),
        json!({ "type": "ccd", "target": { "kind": "bone", "skeleton": 0, "bone": sk.new[i] }, "chain_len": links.len(), "iterations": iterations }),
        props,
    );
    t.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "PMX_IK_CCD",
        "MMD IK is a CCD constraint: owner = first link, chain length = link count, target = the IK bone, iterations = loop count",
    );
    if ik.loops < 1 || ik.loops > 1000 {
        t.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "PMX_IK_CCD", format!("IK of bone '{}' loop count {} clamped to {iterations}", b.name, ik.loops));
    }
    t.add(
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "PMX_IK_ANGLE_LIMIT_DROPPED",
        "the per-iteration IK angle limit is not applied by the IR solver; kept in the constraint property pmx:limit_angle",
    );
    // The IR effector is the owner's tail; MMD's is the target bone's head.
    let tail = bw_math::add(sk.head[owner], quat_rotate(sk.a[owner], [0.0, sk.length[owner], 0.0]));
    let eff = sk.head[sk.new[target]];
    if length(sub(tail, eff)) > 1e-4 * sk.length[owner].max(1e-6) + 1e-6 {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "PMX_IK_EFFECTOR_APPROXIMATED",
            format!(
                "IK of bone '{}': the first link's tail is not at the target bone '{}', so the IR solver moves the tail instead",
                b.name, m.bones[target].name
            ),
        );
    }
    for (l, &lb) in ik.links.iter().zip(&links) {
        let Some((lo, hi)) = l.limits else { continue };
        let nb = sk.new[lb];
        match ik_limit(lo, hi, sk.a[nb]) {
            Ok(kind) => {
                let mut props = Map::new();
                props.insert("pmx:ik".into(), J::from(sk.names[sk.new[i]].clone()));
                let label = if kind["type"] == "hinge" { "IK hinge" } else { "IK limit" };
                push(out, format!("{} {label}", sk.names[nb]), json!({ "skeleton": 0, "bone": nb }), kind, props);
                t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_LOW,
                    "PMX_IK_LIMIT_APPROXIMATED",
                    "IK link limits are applied once after the solve (MMD clamps every iteration), as XYZ Euler ranges in the bone frame or a hinge",
                );
            }
            Err(why) => t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PMX_IK_LIMIT_DROPPED",
                format!("IK limit of link '{}' not mapped: {why}; kept in pmx:bone", m.bones[lb].name),
            ),
        }
    }
}

// ------------------------------------------------------------------ model

/// What the model mapping produced (the VMD mapping needs it).
pub(crate) struct Built {
    pub skel: Option<(i32, Skel)>,
    pub mesh: Option<i32>,
    /// Source morph index → blend shape index.
    pub shape_of: Vec<Option<usize>>,
    pub shape_count: usize,
    pub constraints: Vec<J>,
    pub expressions: Vec<J>,
    pub bones_json: Vec<J>,
}

fn tex_ref(m: &Model, i: i32) -> J {
    match valid(i, m.textures.len()) {
        Some(k) => json!({ "index": i, "path": m.textures[k] }),
        None => json!({ "index": i, "path": null }),
    }
}

fn material_json(m: &Model, mat: &Material) -> J {
    let mut o = json!({
        "name": mat.name, "name_en": mat.name_en, "diffuse": fv(&mat.diffuse), "specular": fv(&mat.specular),
        "specular_power": f(mat.specular_power), "ambient": fv(&mat.ambient), "flags": mat.flags,
        "edge_color": fv(&mat.edge_color), "edge_size": f(mat.edge_size), "texture": tex_ref(m, mat.texture),
        "sphere": tex_ref(m, mat.sphere), "sphere_mode": mat.sphere_mode,
        "toon": match mat.toon { Toon::Texture(i) => json!({ "texture": tex_ref(m, i) }), Toon::Shared(k) => json!({ "shared": k }) },
        "memo": mat.memo, "index_count": mat.index_count,
    });
    if let Some(field) = &mat.pmd_texture_field {
        o["pmd_texture_field"] = J::from(field.clone());
    }
    o
}

fn morph_offsets_json(m: &Model, d: &MorphData) -> J {
    match d {
        MorphData::Group(v) | MorphData::Flip(v) => J::Array(v.iter().map(|(i, w)| json!({ "morph": m.morph_ref(*i), "weight": f(*w) })).collect()),
        MorphData::Vertex(v) => J::Array(v.iter().map(|(i, d)| json!({ "vertex": i, "offset": fv(d) })).collect()),
        MorphData::Bone(v) => J::Array(v.iter().map(|(i, t, r)| json!({ "bone": m.bone_ref(*i), "translation": fv(t), "rotation": fv(r) })).collect()),
        MorphData::Uv(_, v) => J::Array(v.iter().map(|(i, d)| json!({ "vertex": i, "offset": fv(d) })).collect()),
        MorphData::Material(v) => J::Array(
            v.iter()
                .map(|o| {
                    json!({
                        "material": o.material, "operation": o.op, "diffuse": fv(&o.diffuse), "specular": fv(&o.specular),
                        "specular_power": f(o.specular_power), "ambient": fv(&o.ambient), "edge_color": fv(&o.edge_color),
                        "edge_size": f(o.edge_size), "texture": fv(&o.texture), "sphere": fv(&o.sphere), "toon": fv(&o.toon),
                    })
                })
                .collect(),
        ),
        MorphData::Impulse(v) => {
            J::Array(v.iter().map(|(rb, local, vel, tq)| json!({ "rigid_body": rb, "local": local, "velocity": fv(vel), "torque": fv(tq) })).collect())
        }
    }
}

const MORPH_KINDS: [&str; 11] =
    ["group", "vertex", "bone", "uv", "additional_uv1", "additional_uv2", "additional_uv3", "additional_uv4", "material", "flip", "impulse"];

struct Ctx<'a, 'h> {
    host: Host<'h>,
    w: &'a mut SceneWriter<'h>,
    t: &'a mut Tally,
    dir: String,
    images: HashMap<String, Option<i32>>,
}

impl Ctx<'_, '_> {
    fn image(&mut self, rel: &str) -> Option<i32> {
        let path = join(&self.dir, &rel.replace('\\', "/"));
        if let Some(h) = self.images.get(&path) {
            return *h;
        }
        let h = if !inside(&path, &self.dir) {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PMX_TEXTURE_UNRESOLVED",
                format!("texture '{rel}' lies outside the model's folder, where the host grants no reads; not imported"),
            );
            None
        } else {
            match self.host.read_file(&path) {
                Ok(bytes) => {
                    let name = last_component(&path).to_string();
                    let info = ImageInfo { mime_type: mime_of(&name, &bytes), name, data: &bytes, uri: Some(rel.to_string()) };
                    self.w.add_image(&info).ok()
                }
                Err(_) => {
                    self.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "PMX_TEXTURE_UNRESOLVED",
                        format!("texture '{rel}' could not be read below the model's folder; not imported"),
                    );
                    None
                }
            }
        };
        self.images.insert(path, h);
        h
    }
}

/// Vertex influences in IR bone indices, normalised.
fn influences(m: &Model, sk: Option<&Skel>, t: &mut Tally) -> (Vec<u32>, Vec<u32>, Vec<f32>) {
    let nb = m.bones.len();
    let (mut counts, mut bones, mut weights) = (Vec::with_capacity(m.vertices.len()), vec![], vec![]);
    let (mut sdef, mut qdef, mut bad, mut normalized, mut unweighted) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for v in &m.vertices {
        let raw: Vec<(i32, f32)> = match &v.deform {
            Deform::Bdef1(b) => vec![(*b, 1.0)],
            Deform::Bdef2(b, w) => vec![(b[0], *w), (b[1], 1.0 - *w)],
            Deform::Bdef4(b, w) => b.iter().zip(w).map(|(b, w)| (*b, *w)).collect(),
            Deform::Sdef { bones, w, .. } => {
                sdef += 1;
                vec![(bones[0], *w), (bones[1], 1.0 - *w)]
            }
            Deform::Qdef(b, w) => {
                qdef += 1;
                b.iter().zip(w).map(|(b, w)| (*b, *w)).collect()
            }
        };
        let mut acc: Vec<(u32, f32)> = vec![];
        for (b, w) in raw {
            if !w.is_finite() || w <= 0.0 {
                if w < 0.0 || !w.is_finite() {
                    normalized += 1;
                }
                continue;
            }
            let Some(b) = valid(b, nb) else {
                bad += 1;
                continue;
            };
            let nb = sk.map_or(b, |s| s.new[b]) as u32;
            match acc.iter_mut().find(|(k, _)| *k == nb) {
                Some(e) => e.1 += w,
                None => acc.push((nb, w)),
            }
        }
        let sum: f32 = acc.iter().map(|e| e.1).sum();
        if acc.is_empty() || sum <= 0.0 {
            unweighted += 1;
            counts.push(0);
            continue;
        }
        if (sum - 1.0).abs() > 1e-3 {
            normalized += 1;
        }
        counts.push(acc.len() as u32);
        for (b, w) in acc {
            bones.push(b);
            weights.push(w / sum);
        }
    }
    if sdef > 0 {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "PMX_SDEF_APPROXIMATED",
            format!("{sdef} SDEF vertex(es) skinned as BDEF2 (linear blend of the same two bones); C, R0 and R1 kept in the scene extension pmx:sdef"),
        );
    }
    if qdef > 0 {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "PMX_QDEF_APPROXIMATED",
            format!("{qdef} QDEF (dual quaternion) vertex(es) skinned as BDEF4 (linear blend); their indices are in the scene extension pmx:qdef"),
        );
    }
    if bad > 0 {
        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_WEIGHT_BONE_INVALID", format!("{bad} influence(s) name a bone that does not exist; dropped"));
    }
    if normalized > 0 {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "PMX_WEIGHTS_NORMALIZED",
            format!("{normalized} vertex(es) had weights not summing to 1 (or negative); normalised"),
        );
    }
    if unweighted > 0 {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "PMX_VERTEX_UNWEIGHTED", format!("{unweighted} vertex(es) have no valid influence; they follow no bone"));
    }
    (counts, bones, weights)
}

/// A submesh range: (first index, index count, material).
type Range = (u32, u32, usize);

/// Triangles (winding reversed) and per-material ranges.
fn triangles(m: &Model, t: &mut Tally) -> (Vec<u32>, Vec<Range>, Option<(u32, u32)>) {
    let nv = m.vertices.len() as u32;
    let total = m.indices.len() / 3 * 3;
    if m.indices.len() != total {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "PMX_FACE_INVALID",
            format!("the face index count {} is not a multiple of 3; the last {} index(es) dropped", m.indices.len(), m.indices.len() - total),
        );
    }
    let mut out = Vec::with_capacity(total);
    let mut dropped = 0usize;
    let mut emit = |lo: usize, hi: usize, out: &mut Vec<u32>| {
        let start = out.len();
        let mut k = lo;
        while k + 3 <= hi {
            let tri = &m.indices[k..k + 3];
            if tri.iter().all(|&i| i < nv) {
                out.extend_from_slice(&[tri[2], tri[1], tri[0]]);
            } else {
                dropped += 1;
            }
            k += 3;
        }
        (start as u32, (out.len() - start) as u32)
    };
    let mut subs = vec![];
    let mut cursor = 0usize;
    let mut mismatch = false;
    for (mi, mat) in m.materials.iter().enumerate() {
        let cnt = mat.index_count as usize;
        if !cnt.is_multiple_of(3) || cursor + cnt > total {
            mismatch = true;
        }
        let hi = (cursor + cnt).min(total);
        let lo = cursor.min(hi);
        let lo3 = lo.div_ceil(3) * 3;
        let (s, c) = emit(lo3, hi, &mut out);
        if c > 0 {
            subs.push((s, c, mi));
        }
        cursor = hi;
    }
    let mut rest = None;
    if cursor < total {
        if !m.materials.is_empty() {
            mismatch = true;
        }
        let lo3 = cursor.div_ceil(3) * 3;
        let (s, c) = emit(lo3, total, &mut out);
        if c > 0 {
            rest = Some((s, c));
        }
    }
    if mismatch {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "PMX_MATERIAL_RANGE_MISMATCH",
            "the materials' face counts do not cover the faces exactly in whole triangles; ranges clamped and uncovered faces given no material",
        );
    }
    if dropped > 0 {
        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_FACE_INVALID", format!("{dropped} triangle(s) reference a vertex that does not exist; dropped"));
    }
    (out, subs, rest)
}

/// Group-morph members flattened to (morph index, weight), nested groups
/// multiplied out; cycles and bad references counted.
pub(crate) fn flatten_group(m: &Model, gi: usize, out: &mut Vec<(usize, f32)>, w: f32, stack: &mut Vec<usize>, bad: &mut usize) {
    let MorphData::Group(items) = &m.morphs[gi].data else { return };
    stack.push(gi);
    for (k, wk) in items {
        match valid(*k, m.morphs.len()) {
            Some(k) if stack.contains(&k) => *bad += 1,
            Some(k) if matches!(m.morphs[k].data, MorphData::Group(_)) => flatten_group(m, k, out, w * wk, stack, bad),
            Some(k) => out.push((k, w * wk)),
            None => *bad += 1,
        }
    }
    stack.pop();
}

fn bone_offset(m: &Model, sk: &Skel, s: f64, bi: i32, tr: [f32; 3], q: [f32; 4], w: f32) -> Option<J> {
    let b = valid(bi, m.bones.len())?;
    let nb = sk.new[b];
    let a = sk.a[nb];
    let mut r = quat_mul(quat_conj(a), quat_mul(cquat(q), a));
    let mut tt = quat_rotate(quat_conj(sk.parent_a(nb)), cpos(tr, s));
    if (w - 1.0).abs() > 1e-9 {
        r = bw_math::quat_slerp(QUAT_IDENTITY, r, f64::from(w));
        tt = scale(tt, f64::from(w));
    }
    Some(json!({ "skeleton": 0, "bone": nb, "offset": { "t": tt, "r": r, "s": [1.0, 1.0, 1.0] } }))
}

/// Map a parsed model into the scene. `name` labels the node.
pub(crate) fn build_model(host: Host<'_>, w: &mut SceneWriter<'_>, t: &mut Tally, m: &Model, path: &str, s: f64) -> Result<Built, i32> {
    let dir = parent_dir(path).unwrap_or(".").to_string();
    let tag = if m.format == Format::Pmx { "PMX" } else { "PMD" };
    if m.lossy_text {
        t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "PMX_TEXT_LOSSY", format!("some {tag} text was not valid {}; decoded with replacement characters", m.encoding));
    }
    if m.trailing_bytes > 0 {
        t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "PMX_TRAILING_BYTES", format!("{} byte(s) after the last known {tag} section were ignored", m.trailing_bytes));
    }
    let model_name = if m.name.is_empty() { last_component(path).to_string() } else { m.name.clone() };

    // ---- skeleton
    let skel = if m.bones.is_empty() {
        t.add(RIG_CAT_READ, RIG_SEV_INFO, "PMX_NO_BONES", "the model has no bones; the mesh is not skinned");
        None
    } else {
        let sk = build_skel(m, s, t);
        let h = w.add_skeleton(&model_name)?;
        for k in 0..sk.old.len() {
            let rest = RigTrs { t: sk.rest_t[k], r: sk.rest_r[k], s: [1.0; 3] };
            w.add_bone(
                h,
                &BoneArgs {
                    id: k as u32,
                    parent_index: sk.parent[k],
                    name: &sk.names[k],
                    rest_local: rest,
                    bind_local: rest,
                    length: sk.length[k],
                    roll: 0.0,
                    deform: true,
                    role: 0,
                },
            )?;
        }
        Some((h, sk))
    };
    host.checkpoint(0.3, "building the mesh")?;

    // ---- materials
    let mut mat_handles = Vec::with_capacity(m.materials.len());
    let (mat_names, _) = unique_names(&m.materials.iter().map(|x| x.name.clone()).collect::<Vec<_>>(), "material");
    let mut ctx = Ctx { host: w.host(), w, t, dir, images: HashMap::new() };
    let mut shading = false;
    for (mat, name) in m.materials.iter().zip(&mat_names) {
        let d = mat.diffuse;
        let base = [srgb_to_linear(d[0]), srgb_to_linear(d[1]), srgb_to_linear(d[2]), d[3].clamp(0.0, 1.0)];
        let h = ctx.w.add_material(name, base, 0.0, 1.0)?;
        let double = match m.format {
            Format::Pmx => mat.flags & 0x01 != 0,
            Format::Pmd => d[3] < 1.0,
        };
        let ext =
            RigMaterialExt { alpha_mode: if d[3] < 1.0 { RIG_ALPHA_BLEND } else { RIG_ALPHA_OPAQUE }, double_sided: u32::from(double), ..Default::default() };
        let _ = ctx.w.set_material_ext(h, &ext);
        if let Some(k) = valid(mat.texture, m.textures.len())
            && let Some(img) = ctx.image(&m.textures[k])
        {
            let _ = ctx.w.set_material_texture(h, RIG_TEX_BASE_COLOR, &RigTextureDesc::new(img));
        }
        if mat.sphere >= 0 || matches!(mat.toon, Toon::Texture(i) if i >= 0) || matches!(mat.toon, Toon::Shared(_)) || mat.flags & 0x10 != 0 {
            shading = true;
        }
        mat_handles.push(h);
    }
    let Ctx { w, t, .. } = ctx;
    if !m.materials.is_empty() {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "PMX_MATERIAL_APPROXIMATED",
            "materials are base colour (diffuse, sRGB → linear) plus the main texture, metallic 0, roughness 1; specular, ambient and edge, plus any sphere / toon textures, are in the scene extension pmx:materials",
        );
        if shading {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "PMX_MATERIAL_APPROXIMATED",
                "sphere maps, toon ramps and edge (outline) settings are not rendered; kept in pmx:materials",
            );
        }
    }

    // ---- mesh
    let mut mesh = None;
    let mut shape_of = vec![None; m.morphs.len()];
    let mut shape_count = 0usize;
    if m.vertices.is_empty() {
        t.add(RIG_CAT_READ, RIG_SEV_INFO, "PMX_NO_MESH", "the model has no vertices; no mesh");
    } else {
        let positions: Vec<[f32; 3]> = m.vertices.iter().map(|v| v3f(cpos(v.pos, s))).collect();
        let (idx, subs, rest) = triangles(m, t);
        let mh = w.add_mesh(&model_name, &positions, &idx)?;
        let normals: Vec<f32> = m.vertices.iter().flat_map(|v| v3f(normalize(cdir(v.normal)).unwrap_or([0.0, 1.0, 0.0]))).collect();
        w.set_vertex_attr(mh, RIG_ATTR_NORMAL, 0, &normals)?;
        let uvs: Vec<f32> = m.vertices.iter().flat_map(|v| v.uv).collect();
        w.set_vertex_attr(mh, RIG_ATTR_UV, 0, &uvs)?;
        for (st, c, mi) in subs {
            w.add_submesh(mh, st, c, mat_handles[mi])?;
        }
        if let Some((st, c)) = rest {
            w.add_submesh(mh, st, c, -1)?;
        }
        if let Some((sh, sk)) = &skel {
            let (counts, bones, weights) = influences(m, Some(sk), t);
            let ibm: Vec<[f64; 16]> = (0..sk.old.len()).map(|k| sk.ibm(k)).collect();
            w.set_skin(mh, *sh, &counts, &bones, &weights, &ibm)?;
        }
        // Vertex morphs → blend shapes.
        let nv = m.vertices.len();
        let vm: Vec<usize> = (0..m.morphs.len()).filter(|&i| matches!(m.morphs[i].data, MorphData::Vertex(_))).collect();
        let (names, changed) = unique_names(&vm.iter().map(|&i| m.morphs[i].name.clone()).collect::<Vec<_>>(), "morph");
        if changed {
            t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_NAME_UNIQUIFIED", "empty or repeated morph names made unique for the blend shapes");
        }
        let mut bad = 0usize;
        for (&i, name) in vm.iter().zip(&names) {
            let MorphData::Vertex(v) = &m.morphs[i].data else { continue };
            let mut d = vec![[0.0f32; 3]; nv];
            for (vi, off) in v {
                match d.get_mut(*vi as usize) {
                    Some(e) => {
                        let c = cpos(*off, s);
                        for k in 0..3 {
                            e[k] += c[k] as f32;
                        }
                    }
                    None => bad += 1,
                }
            }
            w.add_morph(mh, name, &d, None, 0.0)?;
            shape_of[i] = Some(shape_count);
            shape_count += 1;
        }
        if bad > 0 {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PMX_MORPH_VERTEX_INVALID",
                format!("{bad} vertex morph offset(s) name a vertex that does not exist; dropped"),
            );
        }
        mesh = Some(mh);
    }
    let node_skel = skel.as_ref().map_or(-1, |(h, _)| *h);
    w.add_node(&model_name, -1, RigTrs::IDENTITY, mesh.unwrap_or(-1), node_skel)?;

    // ---- per-vertex data without an IR field
    let sdef: Vec<J> = m
        .vertices
        .iter()
        .enumerate()
        .filter_map(|(i, v)| match &v.deform {
            Deform::Sdef { c, r0, r1, .. } => Some(json!({ "vertex": i, "c": fv(c), "r0": fv(r0), "r1": fv(r1) })),
            _ => None,
        })
        .collect();
    if !sdef.is_empty() {
        w.set_extension("pmx:sdef", &J::Array(sdef).to_string())?;
    }
    let qdef: Vec<usize> = m.vertices.iter().enumerate().filter(|(_, v)| matches!(v.deform, Deform::Qdef(..))).map(|(i, _)| i).collect();
    if !qdef.is_empty() {
        w.set_extension("pmx:qdef", &json!(qdef).to_string())?;
    }
    let edge_default = if m.format == Format::Pmx { 1.0 } else { 0.0 };
    if m.vertices.iter().any(|v| v.edge != edge_default) {
        let key = if m.format == Format::Pmx { "pmx:edge_scale" } else { "pmx:pmd_edge_flag" };
        w.set_extension(key, &J::Array(m.vertices.iter().map(|v| f(v.edge)).collect()).to_string())?;
        t.add(RIG_CAT_READ, RIG_SEV_INFO, "PMX_EDGE_KEPT", format!("per-vertex edge (outline) values kept in the scene extension {key}"));
    }
    if m.additional_uv > 0 {
        let sets: Vec<J> = (0..m.additional_uv as usize).map(|k| J::Array(m.vertices.iter().map(|v| fv(&v.add_uv[k])).collect())).collect();
        w.set_extension("pmx:additional_uv", &J::Array(sets).to_string())?;
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "PMX_ADDITIONAL_UV_KEPT",
            format!("{} additional vec4 per vertex (shader data) kept in the scene extension pmx:additional_uv, not as UV sets", m.additional_uv),
        );
    }
    host.checkpoint(0.6, "mapping rig data")?;

    // ---- morph records, expressions
    let mut expressions: Vec<J> = vec![];
    let mut morph_records = vec![];
    let mut unmapped: BTreeMap<&str, usize> = BTreeMap::new();
    let mut members_dropped = 0usize;
    let expr_ids: Vec<usize> = (0..m.morphs.len()).filter(|&i| matches!(m.morphs[i].data, MorphData::Group(_) | MorphData::Bone(_))).collect();
    let (expr_names, _) = unique_names(&expr_ids.iter().map(|&i| m.morphs[i].name.clone()).collect::<Vec<_>>(), "expression");
    for (i, mo) in m.morphs.iter().enumerate() {
        let kind = MORPH_KINDS.get(mo.kind as usize).copied().unwrap_or("unknown");
        let mut rec = json!({ "index": i, "name": mo.name, "name_en": mo.name_en, "panel": mo.panel, "type": kind });
        if let Some(k) = shape_of[i] {
            rec["blend_shape"] = J::from(k);
        } else if let Some(e) = expr_ids.iter().position(|&x| x == i) {
            let (mut morphs, mut bones) = (vec![], vec![]);
            match &mo.data {
                MorphData::Group(_) => {
                    let mut flat = vec![];
                    let mut bad = 0usize;
                    flatten_group(m, i, &mut flat, 1.0, &mut vec![], &mut bad);
                    members_dropped += bad;
                    for (k, wk) in flat {
                        match (&m.morphs[k].data, shape_of[k], &skel, mesh) {
                            (MorphData::Vertex(_), Some(sh), _, Some(mh)) => morphs.push(json!({ "mesh": mh, "morph": sh, "weight": f64::from(wk) })),
                            (MorphData::Bone(v), _, Some((_, sk)), _) => {
                                for (b, tr, q) in v {
                                    match bone_offset(m, sk, s, *b, *tr, *q, wk) {
                                        Some(o) => bones.push(o),
                                        None => members_dropped += 1,
                                    }
                                }
                            }
                            _ => members_dropped += 1,
                        }
                    }
                }
                MorphData::Bone(v) => {
                    if let Some((_, sk)) = &skel {
                        for (b, tr, q) in v {
                            match bone_offset(m, sk, s, *b, *tr, *q, 1.0) {
                                Some(o) => bones.push(o),
                                None => members_dropped += 1,
                            }
                        }
                    }
                }
                _ => {}
            }
            rec["expression"] = J::from(expressions.len());
            rec["offsets"] = morph_offsets_json(m, &mo.data);
            expressions.push(json!({
                "id": expressions.len(), "name": expr_names[e], "category": "custom", "is_binary": false,
                "override_blink": "none", "override_look_at": "none", "override_mouth": "none",
                "morphs": morphs, "bones": bones, "preset": null,
            }));
        } else {
            *unmapped.entry(kind).or_default() += 1;
            rec["offsets"] = morph_offsets_json(m, &mo.data);
        }
        morph_records.push(rec);
    }
    if !m.morphs.is_empty() {
        w.set_extension("pmx:morphs", &J::Array(morph_records).to_string())?;
    }
    if !expressions.is_empty() {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "PMX_MORPH_EXPRESSION",
            "group and bone morphs are rig expressions (vertex morphs are blend shapes); every morph is listed in pmx:morphs",
        );
    }
    if !unmapped.is_empty() {
        let list: Vec<String> = unmapped.iter().map(|(k, n)| format!("{n} {k}")).collect();
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "PMX_MORPH_KEPT",
            format!("morphs without an IR equivalent ({}) are not evaluated; kept with their offsets in pmx:morphs", list.join(", ")),
        );
    }
    if members_dropped > 0 {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "PMX_GROUP_MORPH_MEMBER_DROPPED",
            format!("{members_dropped} group/bone morph member(s) are not vertex or bone morphs, dangle, or form a cycle; left out of the expressions (kept in pmx:morphs)"),
        );
    }

    // ---- bag records
    let mats: Vec<J> = m.materials.iter().map(|x| material_json(m, x)).collect();
    if !mats.is_empty() {
        w.set_extension("pmx:materials", &J::Array(mats).to_string())?;
    }
    if !m.display_frames.is_empty() {
        w.set_extension("pmx:display_frames", &J::Array(m.display_frames.clone()).to_string())?;
        t.add(RIG_CAT_READ, RIG_SEV_INFO, "PMX_DISPLAY_FRAMES_KEPT", "display frames (MMD UI groups) kept in the scene extension pmx:display_frames");
    }
    let mut physics = vec![];
    for (key, list, what) in
        [("pmx:rigid_bodies", &m.rigid_bodies, "rigid bodies"), ("pmx:joints", &m.joints, "joints"), ("pmx:soft_bodies", &m.soft_bodies, "soft bodies")]
    {
        if !list.is_empty() {
            w.set_extension(key, &J::Array(list.clone()).to_string())?;
            physics.push(format!("{} {what} in {key}", list.len()));
        }
    }
    if !physics.is_empty() {
        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_PHYSICS_KEPT", format!("physics is not simulated; kept in source space: {}", physics.join(", ")));
    }
    let mut model_rec = json!({
        "format": if m.format == Format::Pmx { "pmx" } else { "pmd" }, "version": f(m.version), "encoding": m.encoding,
        "additional_uv": m.additional_uv, "index_sizes": m.index_sizes, "name": m.name, "name_en": m.name_en,
        "comment": m.comment, "comment_en": m.comment_en, "textures": m.textures, "scale": s,
    });
    if let Some(x) = &m.pmd_extra {
        model_rec["pmd"] = x.clone();
        if x["extra_ik"].as_array().is_some_and(|a| !a.is_empty()) {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PMD_IK_DUPLICATE",
                "IK records naming a missing bone or a bone that already has IK are not mapped; kept in pmx:model.pmd.extra_ik",
            );
        }
        if x["bad_base_refs"].as_u64().is_some_and(|n| n > 0) {
            t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMD_MORPH_BASE_INVALID", "PMD morph entries that index past the base morph were dropped");
        }
    }
    w.set_extension("pmx:model", &model_rec.to_string())?;

    // ---- bone records and constraints
    let (mut bones_json, mut cons) = (vec![], vec![]);
    if let Some((sh, sk)) = &skel {
        for (k, &o) in sk.old.iter().enumerate() {
            let mut ext = Map::new();
            ext.insert("pmx:bone".into(), bone_json(m, o));
            if !m.bones[o].name_en.is_empty() {
                ext.insert("pmx:name_en".into(), J::from(m.bones[o].name_en.clone()));
            }
            bones_json.push(json!({ "skeleton": sh, "bone": k, "extensions": ext }));
        }
        cons = constraints(m, sk, t);
        if m.format == Format::Pmd {
            let knees = m.bones.iter().filter(|b| b.name.contains("ひざ")).count();
            if knees > 0 {
                t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "PMD_KNEE_LIMIT_NOT_APPLIED",
                    "PMD has no IK limits; MMD (and three.js) restrict bones named 'ひざ' (knee) to the X axis implicitly, which is not applied",
                );
            }
            let special: Vec<&str> = m.bones.iter().filter(|b| matches!(b.pmd, Some((5 | 8 | 9, _)))).map(|b| b.name.as_str()).collect();
            if !special.is_empty() {
                t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "PMD_BONE_TYPE_UNSUPPORTED",
                    format!(
                        "{} PMD bone(s) of type 5 (rotation influenced), 8 (twist) or 9 (rotation follow) behave as plain bones; type kept in pmx:bone",
                        special.len()
                    ),
                );
            }
        }
    }
    Ok(Built { skel, mesh, shape_of, shape_count, constraints: cons, expressions, bones_json })
}

/// The name index for VMD keys: each source name's Shift-JIS bytes cut to
/// the 15-byte VMD field, both at the raw byte (as MMD writes, possibly
/// splitting a double-byte character) and at the last whole character.
pub(crate) fn name_index(names: &[String]) -> HashMap<Vec<u8>, Vec<usize>> {
    let mut map: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
    for (i, n) in names.iter().enumerate() {
        let b = sjis_bytes(n);
        let raw = b[..b.len().min(15)].to_vec();
        let whole = sjis_truncate(&b, 15).to_vec();
        if whole != raw {
            map.entry(whole).or_default().push(i);
        }
        map.entry(raw).or_default().push(i);
    }
    map
}

pub(crate) fn dot4(a: Quat, b: Quat) -> f64 {
    dot([a[0], a[1], a[2]], [b[0], b[1], b[2]]) + a[3] * b[3]
}
