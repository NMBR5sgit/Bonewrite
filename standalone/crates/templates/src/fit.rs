//! Landmark fitting.
//!
//! Every template landmark has an authored default (scaled by
//! `size / reference_size`). The user may place any subset; the others stay
//! at their defaults. Two landmarks linked by `mirror` follow each other:
//! when only one is placed, the other is its reflection through the
//! symmetry plane.
//!
//! The *effective* landmark positions then drive the joints:
//!
//! * a landmark path point sits exactly on its effective landmark;
//! * an offset path point sits at the module origin (the tail of the bone
//!   it attaches to) plus the offset, so it follows whatever it hangs from;
//! * a free point `{ at = [..] }` is displaced by Shepard inverse-distance
//!   weighting of the landmark displacements `d_i = placed_i - default_i`:
//!   `q = q0 + sum(w_i d_i) / sum(w_i)` with `w_i = 1 / (|q0 - default_i|^2 + eps)`.
//!   It equals the full displacement of a landmark it coincides with and
//!   blends smoothly between landmarks;
//! * resampled paths (`segments`) are equal-length divisions of the fitted
//!   polyline.

use std::collections::BTreeMap;

use bw_math::{Vec3, add, dot, length, normalize, quat_from_axis_angle, quat_rotate, scale, sub};

use crate::error::TemplateError;
use crate::model::Template;

/// User-placed landmark positions (skeleton space, metres) by name.
pub type LandmarkPositions = BTreeMap<String, Vec3>;

/// Rigid placement of a template's default geometry: a shift followed by a
/// rotation about `pivot`. Used when a module group is dropped on a bone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub shift: Vec3,
    pub axis: Vec3,
    pub angle: f64,
    pub pivot: Vec3,
}

impl Frame {
    pub const IDENTITY: Self = Self { shift: [0.0; 3], axis: [0.0, 1.0, 0.0], angle: 0.0, pivot: [0.0; 3] };

    pub fn vector(&self, v: Vec3) -> Vec3 {
        if self.angle == 0.0 {
            return v;
        }
        match normalize(self.axis) {
            Some(a) => quat_rotate(quat_from_axis_angle(a, self.angle), v),
            None => v,
        }
    }

    pub fn point(&self, p: Vec3) -> Vec3 {
        let p = add(p, self.shift);
        if self.angle == 0.0 { p } else { add(self.pivot, self.vector(sub(p, self.pivot))) }
    }
}

/// Reflection through the plane `dot(normal, p) = offset`.
pub(crate) fn reflect(normal: Vec3, offset: f64, p: Vec3) -> Vec3 {
    sub(p, scale(normal, 2.0 * (dot(normal, p) - offset)))
}

/// Effective landmark positions and the displacements behind them.
#[derive(Debug, Clone)]
pub struct Fit {
    effective: BTreeMap<String, Vec3>,
    default: BTreeMap<String, Vec3>,
    pub notes: Vec<String>,
}

impl Fit {
    /// `k` is the size factor (`size / reference_size`); `frame` places the
    /// *default* positions; `placed` positions are absolute.
    pub fn new(t: &Template, k: f64, placed: &LandmarkPositions, plane: (Vec3, f64), frame: &Frame) -> Result<Self, TemplateError> {
        let (n, off) = plane;
        let mut default = BTreeMap::new();
        let mut partner: BTreeMap<&str, &str> = BTreeMap::new();
        for l in &t.landmarks {
            let p = frame.point(scale(l.pos, k));
            default.insert(l.name.clone(), p);
            if let Some(m) = &l.mirror {
                default.insert(m.clone(), reflect(n, off, p));
                partner.insert(&l.name, m);
                partner.insert(m, &l.name);
            }
        }
        for (name, p) in placed {
            if !default.contains_key(name) {
                let known: Vec<&str> = default.keys().map(String::as_str).collect();
                return Err(TemplateError::Landmark { name: name.clone(), message: format!("not a landmark of template '{}' (known: {})", t.id, known.join(", ")) });
            }
            if p.iter().any(|v| !v.is_finite()) {
                return Err(TemplateError::Landmark { name: name.clone(), message: "position must be finite".to_string() });
            }
        }
        let mut effective = BTreeMap::new();
        let mut notes = Vec::new();
        for (name, d) in &default {
            let p = match (placed.get(name), partner.get(name.as_str()).and_then(|p| placed.get(*p))) {
                (Some(p), _) => *p,
                (None, Some(q)) => reflect(n, off, *q),
                (None, None) => *d,
            };
            effective.insert(name.clone(), p);
        }
        for l in &t.landmarks {
            if let Some(m) = &l.mirror
                && let (Some(a), Some(b)) = (placed.get(&l.name), placed.get(m))
                && length(sub(reflect(n, off, *a), *b)) > 1e-6
            {
                notes.push(format!("landmarks '{}' and '{m}' were both placed and are not mirror images; mirrored modules follow '{}'", l.name, l.name));
            }
        }
        Ok(Self { effective, default, notes })
    }

    /// The effective position of landmark `name`.
    pub fn get(&self, name: &str) -> Option<Vec3> {
        self.effective.get(name).copied()
    }

    /// The default (unplaced) position of landmark `name`.
    pub fn default_of(&self, name: &str) -> Option<Vec3> {
        self.default.get(name).copied()
    }

    /// Shepard inverse-distance displacement of the authored point `q0`
    /// (already scaled and framed) from the landmarks in `names` (all when
    /// empty).
    pub fn displaced(&self, q0: Vec3, names: &[String]) -> Vec3 {
        let (mut wsum, mut dsum) = (0.0, [0.0; 3]);
        for (name, def) in &self.default {
            if !names.is_empty() && !names.contains(name) {
                continue;
            }
            let Some(eff) = self.effective.get(name) else { continue };
            // Unmoved landmarks (d = 0) still anchor the blend.
            let d = sub(*eff, *def);
            let r = sub(q0, *def);
            let w = 1.0 / (dot(r, r) + 1e-9);
            wsum += w;
            dsum = add(dsum, scale(d, w));
        }
        if wsum > 0.0 { add(q0, scale(dsum, 1.0 / wsum)) } else { q0 }
    }
}
