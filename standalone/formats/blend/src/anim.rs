//! Actions and F-curves (ADR-0068).
//!
//! An ID's `AnimData.action` points at a `bAction`. Before Blender 4.4 the
//! action's F-curves are the `curves` list. Layered actions (4.4+) store
//! `layer_array` -> `ActionLayer.strip_array` -> `ActionStrip.data_index`
//! into `strip_keyframe_data_array` -> `channelbag_array`, one channel bag
//! per slot; `AnimData.slot_handle` selects the bag. An F-curve has an RNA
//! path, an array index and `BezTriple` keys (`vec[3][2..3]`: left handle,
//! key, right handle as (frame, value)) or baked `FPoint` samples. Key
//! interpolation (`BezTriple.ipo`) seen in files: 0 constant, 1 linear,
//! 2 Bezier; higher values are easing presets. `FCurve.extend` 0 holds the
//! end values, 1 extrapolates linearly.

use crate::view::{Blend, S};

pub const IPO_CONSTANT: u8 = 0;
pub const IPO_LINEAR: u8 = 1;
pub const IPO_BEZIER: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Key {
    pub left: [f64; 2],
    pub co: [f64; 2],
    pub right: [f64; 2],
    pub ipo: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Curve {
    pub path: String,
    pub index: usize,
    pub keys: Vec<Key>,
    /// Baked samples (frame, value).
    pub samples: Vec<[f64; 2]>,
    pub extrapolate: bool,
    pub modifiers: usize,
}

impl Curve {
    pub fn read(b: &Blend, fc: &S) -> Curve {
        let n = (fc.i("totvert").max(0) as usize).min(1 << 20);
        let mut keys: Vec<Key> = b
            .array(fc.ptr("bezt"), "BezTriple", n)
            .iter()
            .filter_map(|k| {
                let v = k.fs::<9>("vec")?;
                Some(Key { left: [v[0], v[1]], co: [v[3], v[4]], right: [v[6], v[7]], ipo: k.i("ipo").clamp(0, 255) as u8 })
            })
            .filter(|k| k.co.iter().chain(&k.left).chain(&k.right).all(|x| x.is_finite()))
            .collect();
        keys.sort_by(|a, b| a.co[0].total_cmp(&b.co[0]));
        let samples = if keys.is_empty() {
            b.array(fc.ptr("fpt"), "FPoint", n).iter().filter_map(|p| p.fs::<2>("vec")).filter(|v| v.iter().all(|x| x.is_finite())).collect()
        } else {
            Vec::new()
        };
        Curve {
            path: b.cstr(fc.ptr("rna_path")).unwrap_or_default(),
            index: fc.i("array_index").max(0) as usize,
            keys,
            samples,
            extrapolate: fc.i("extend") == 1,
            modifiers: fc.list("modifiers", "FModifier").len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.samples.is_empty()
    }

    /// Key (or sample) frames.
    pub fn frames(&self) -> Vec<f64> {
        if self.keys.is_empty() { self.samples.iter().map(|s| s[0]).collect() } else { self.keys.iter().map(|k| k.co[0]).collect() }
    }

    /// Whether every segment is constant (stepped).
    pub fn all_constant(&self) -> bool {
        !self.keys.is_empty() && self.keys.iter().all(|k| k.ipo == IPO_CONSTANT)
    }
    /// Whether every segment is linear or constant (exact at the keys with
    /// linear interpolation between them).
    pub fn piecewise_linear(&self) -> bool {
        self.keys.is_empty() || self.keys[..self.keys.len() - 1].iter().all(|k| k.ipo <= IPO_LINEAR)
    }
    pub fn has_easing(&self) -> bool {
        self.keys.iter().any(|k| k.ipo > IPO_BEZIER)
    }

    pub fn eval(&self, f: f64) -> f64 {
        if self.keys.is_empty() {
            return eval_samples(&self.samples, f, self.extrapolate);
        }
        let k = &self.keys;
        let (first, last) = (&k[0], &k[k.len() - 1]);
        if f <= first.co[0] {
            if !self.extrapolate || k.len() == 1 && first.ipo != IPO_BEZIER {
                return first.co[1];
            }
            let slope = if first.ipo == IPO_BEZIER && (first.co[0] - first.left[0]).abs() > 1e-12 {
                (first.co[1] - first.left[1]) / (first.co[0] - first.left[0])
            } else if k.len() > 1 && first.ipo != IPO_CONSTANT {
                (k[1].co[1] - first.co[1]) / (k[1].co[0] - first.co[0]).max(1e-12)
            } else {
                0.0
            };
            return first.co[1] + slope * (f - first.co[0]);
        }
        if f >= last.co[0] {
            if !self.extrapolate || k.len() == 1 && last.ipo != IPO_BEZIER {
                return last.co[1];
            }
            let prev = &k[k.len().saturating_sub(2)];
            let slope = if last.ipo == IPO_BEZIER && (last.right[0] - last.co[0]).abs() > 1e-12 {
                (last.right[1] - last.co[1]) / (last.right[0] - last.co[0])
            } else if k.len() > 1 && prev.ipo != IPO_CONSTANT {
                (last.co[1] - prev.co[1]) / (last.co[0] - prev.co[0]).max(1e-12)
            } else {
                0.0
            };
            return last.co[1] + slope * (f - last.co[0]);
        }
        let i = k.partition_point(|x| x.co[0] <= f).saturating_sub(1).min(k.len() - 2);
        let (a, b) = (&k[i], &k[i + 1]);
        let h = b.co[0] - a.co[0];
        if h <= 1e-12 {
            return b.co[1];
        }
        match a.ipo {
            IPO_CONSTANT => a.co[1],
            IPO_BEZIER => bezier(a, b, f),
            // Linear, and easing presets (reported, approximated as linear).
            _ => a.co[1] + (b.co[1] - a.co[1]) * (f - a.co[0]) / h,
        }
    }
}

fn eval_samples(s: &[[f64; 2]], f: f64, extrapolate: bool) -> f64 {
    match s {
        [] => 0.0,
        [one] => one[1],
        _ => {
            let n = s.len();
            if f <= s[0][0] || f >= s[n - 1][0] {
                let (a, b) = if f <= s[0][0] { (s[0], s[1]) } else { (s[n - 2], s[n - 1]) };
                let end = if f <= s[0][0] { a } else { b };
                if !extrapolate {
                    return end[1];
                }
                let slope = (b[1] - a[1]) / (b[0] - a[0]).max(1e-12);
                return end[1] + slope * (f - end[0]);
            }
            let i = s.partition_point(|x| x[0] <= f).saturating_sub(1).min(n - 2);
            let (a, b) = (s[i], s[i + 1]);
            a[1] + (b[1] - a[1]) * (f - a[0]) / (b[0] - a[0]).max(1e-12)
        }
    }
}

/// Cubic Bezier segment from key `a` to key `b` evaluated at frame `f`.
/// Handles that reach past the other key in time are shortened in
/// proportion so the curve stays a function of time (the curve Blender
/// draws); the frame is then solved for the curve parameter.
fn bezier(a: &Key, b: &Key, f: f64) -> f64 {
    let (x0, y0) = (a.co[0], a.co[1]);
    let (x3, y3) = (b.co[0], b.co[1]);
    let h = x3 - x0;
    let (mut x1, mut y1) = (a.right[0], a.right[1]);
    let (mut x2, mut y2) = (b.left[0], b.left[1]);
    let l1 = (x1 - x0).max(0.0);
    let l2 = (x3 - x2).max(0.0);
    if x1 < x0 {
        x1 = x0;
    }
    if x2 > x3 {
        x2 = x3;
    }
    if l1 + l2 > h {
        let s = h / (l1 + l2);
        let (dx1, dy1) = (a.right[0] - x0, a.right[1] - y0);
        let (dx2, dy2) = (b.left[0] - x3, b.left[1] - y3);
        x1 = x0 + dx1 * s;
        y1 = y0 + dy1 * s;
        x2 = x3 + dx2 * s;
        y2 = y3 + dy2 * s;
    }
    let cub = |p0: f64, p1: f64, p2: f64, p3: f64, t: f64| {
        let u = 1.0 - t;
        u * u * u * p0 + 3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t * p3
    };
    // x(t) is monotonic after the correction: bisection, then Newton polish.
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    let mut t = (f - x0) / h;
    for _ in 0..60 {
        let x = cub(x0, x1, x2, x3, t);
        if (x - f).abs() < 1e-12 {
            break;
        }
        if x < f {
            lo = t;
        } else {
            hi = t;
        }
        t = 0.5 * (lo + hi);
    }
    cub(y0, y1, y2, y3, t)
}

/// F-curves of the action `act` for the slot `slot` (layered actions), and
/// notes about parts not read (extra layers).
pub fn action_curves(b: &Blend, act: &S, slot: i64, notes: &mut Vec<String>) -> Vec<Curve> {
    let layers_n = (act.i("layer_array_num").max(0) as usize).min(4096);
    if act.has("layer_array") && layers_n > 0 {
        let kd_n = (act.i("strip_keyframe_data_array_num").max(0) as usize).min(1 << 16);
        let kd = b.ptr_array(act.ptr("strip_keyframe_data_array"), kd_n);
        let bag_struct = if b.sdna.index("ActionChannelBag").is_some() { "ActionChannelBag" } else { "ActionChannelbag" };
        let mut out = Vec::new();
        for (li, lp) in b.ptr_array(act.ptr("layer_array"), layers_n).into_iter().enumerate() {
            let Some(layer) = b.deref(lp, "ActionLayer") else { continue };
            if li > 0 {
                notes.push(format!("layer '{}' of action '{}' not read (only the first layer is)", layer.str("name"), act.id_name()));
                continue;
            }
            let sn = (layer.i("strip_array_num").max(0) as usize).min(4096);
            for sp in b.ptr_array(layer.ptr("strip_array"), sn) {
                let Some(strip) = b.deref(sp, "ActionStrip") else { continue };
                let di = strip.i("data_index");
                let Some(&kp) = usize::try_from(di).ok().and_then(|i| kd.get(i)) else { continue };
                let Some(k) = b.deref(kp, "ActionStripKeyframeData") else { continue };
                let bn = (k.i("channelbag_array_num").max(0) as usize).min(1 << 16);
                for bp in b.ptr_array(k.ptr("channelbag_array"), bn) {
                    let Some(bag) = b.deref(bp, bag_struct) else { continue };
                    if bag.i("slot_handle") != slot {
                        continue;
                    }
                    let fnum = (bag.i("fcurve_array_num").max(0) as usize).min(1 << 20);
                    for fp in b.ptr_array(bag.ptr("fcurve_array"), fnum) {
                        if let Some(fc) = b.deref(fp, "FCurve") {
                            out.push(Curve::read(b, &fc));
                        }
                    }
                }
            }
        }
        return out;
    }
    act.list("curves", "FCurve").iter().map(|fc| Curve::read(b, fc)).collect()
}

/// Split `pose.bones["Name"].prop` into (`Name`, `prop`), unescaping `\"`
/// and `\\`.
pub fn bone_path(path: &str) -> Option<(String, &str)> {
    keyed_path(path, "pose.bones[\"")
}

/// Split `key_blocks["Name"].value`.
pub fn key_block_path(path: &str) -> Option<(String, &str)> {
    keyed_path(path, "key_blocks[\"")
}

fn keyed_path<'p>(path: &'p str, prefix: &str) -> Option<(String, &'p str)> {
    let rest = path.strip_prefix(prefix)?;
    let mut name = String::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                if let Some((_, n)) = chars.next() {
                    name.push(n);
                }
            }
            '"' => {
                let tail = rest[i + 1..].strip_prefix("].")?;
                return Some((name, tail));
            }
            c => name.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(f: f64, v: f64, ipo: u8) -> Key {
        Key { left: [f - 1.0, v], co: [f, v], right: [f + 1.0, v], ipo }
    }

    #[test]
    fn paths() {
        assert_eq!(bone_path(r#"pose.bones["Arm.L"].rotation_quaternion"#), Some(("Arm.L".into(), "rotation_quaternion")));
        assert_eq!(bone_path(r#"pose.bones["a\"b\\c"].location"#), Some(("a\"b\\c".into(), "location")));
        assert_eq!(key_block_path(r#"key_blocks["Bump"].value"#), Some(("Bump".into(), "value")));
        assert_eq!(bone_path("location"), None);
        assert_eq!(bone_path(r#"pose.bones["x"#), None);
    }

    #[test]
    fn interpolation() {
        let c = Curve {
            path: String::new(),
            index: 0,
            keys: vec![key(1.0, 0.0, IPO_LINEAR), key(3.0, 2.0, IPO_CONSTANT), key(5.0, 4.0, IPO_BEZIER)],
            samples: vec![],
            extrapolate: false,
            modifiers: 0,
        };
        assert_eq!(c.eval(0.0), 0.0);
        assert!((c.eval(2.0) - 1.0).abs() < 1e-12);
        assert_eq!(c.eval(4.0), 2.0);
        assert_eq!(c.eval(9.0), 4.0);
        // Flat handles: a smooth step, symmetric about the middle.
        let s = Curve {
            path: String::new(),
            index: 0,
            keys: vec![key(0.0, 0.0, IPO_BEZIER), key(10.0, 1.0, IPO_BEZIER)],
            samples: vec![],
            extrapolate: false,
            modifiers: 0,
        };
        assert!((s.eval(5.0) - 0.5).abs() < 1e-9);
        assert!(s.eval(1.0) < 0.1 && s.eval(9.0) > 0.9);
        assert!((s.eval(2.5) + s.eval(7.5) - 1.0).abs() < 1e-9);
        // Linear extrapolation from the end handles.
        let mut e = c.clone();
        e.keys = vec![
            Key { left: [0.0, -1.0], co: [1.0, 0.0], right: [2.0, 1.0], ipo: IPO_BEZIER },
            Key { left: [2.0, 1.0], co: [3.0, 2.0], right: [4.0, 3.0], ipo: IPO_BEZIER },
        ];
        e.extrapolate = true;
        assert!((e.eval(-1.0) + 2.0).abs() < 1e-9);
        assert!((e.eval(5.0) - 4.0).abs() < 1e-9);
        let p = Curve { path: String::new(), index: 0, keys: vec![], samples: vec![[0.0, 0.0], [2.0, 4.0]], extrapolate: false, modifiers: 0 };
        assert_eq!(p.eval(1.0), 2.0);
        assert_eq!(p.eval(3.0), 4.0);
    }
}
