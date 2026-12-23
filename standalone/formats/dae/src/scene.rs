//! Visual-scene node expansion (`<node>` trees and `<instance_node>`) and
//! transform-element composition, in the file's space.

use crate::doc::{Doc, UrlErr, floats, mat_from_row_major};
use crate::tally::Tally;
use bw_math::{IDENTITY, Mat4, Trs, cross, mat4_mul, normalize, quat_from_axis_angle, sub};
use bw_plugin_abi::*;

/// Expanded scene nodes at most (instance_node can multiply a library).
pub(crate) const MAX_NODES: usize = 200_000;
/// Nesting depth of the expanded tree at most.
pub(crate) const MAX_NODE_DEPTH: usize = 1024;

/// One node of the expanded scene tree (an `<instance_node>` target is
/// expanded once per instance).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct XNode {
    pub elem: usize,
    pub parent: Option<usize>,
    /// Local transform in the file's space.
    pub local: Mat4,
    pub depth: usize,
    /// `type="JOINT"`.
    pub joint: bool,
}

/// Expand `roots` (`<node>` elements) depth-first in document order, so
/// every parent precedes its children.
pub(crate) fn expand(doc: &Doc, roots: &[usize], t: &mut Tally) -> Result<Vec<XNode>, String> {
    let d = &doc.dom;
    let mut out: Vec<XNode> = Vec::new();
    let mut stack: Vec<(usize, Option<usize>)> = roots.iter().rev().map(|&r| (r, None)).collect();
    while let Some((e, parent)) = stack.pop() {
        if out.len() >= MAX_NODES {
            return Err(format!("the scene expands to more than {MAX_NODES} nodes"));
        }
        let depth = parent.map_or(0, |p| out[p].depth + 1);
        if depth > MAX_NODE_DEPTH {
            return Err(format!(
                "the scene is nested deeper than {MAX_NODE_DEPTH} nodes"
            ));
        }
        let name = doc.label(e, || "node".into());
        let local = local_matrix(doc, e, &name, t)?;
        let joint = d.attr(e, "type").is_some_and(|v| v.trim() == "JOINT");
        let me = out.len();
        out.push(XNode {
            elem: e,
            parent,
            local,
            depth,
            joint,
        });
        let mut kids = Vec::new();
        for c in d.children(e) {
            match d.name(c) {
                "node" => kids.push(c),
                "instance_node" => {
                    let url = d.attr(c, "url").unwrap_or("");
                    match doc.url(url) {
                        Ok(target) if d.name(target) == "node" => {
                            // A target already on the path to the root would recurse forever.
                            let mut at = Some(me);
                            let mut cyclic = false;
                            while let Some(a) = at {
                                if out[a].elem == target {
                                    cyclic = true;
                                    break;
                                }
                                at = out[a].parent;
                            }
                            if cyclic {
                                t.name("DAE_INSTANCE_NODE_CYCLE", RIG_CAT_WARNING, RIG_SEV_HIGH, "<instance_node> that would instantiate one of its own ancestors skipped (cycle)", url);
                            } else {
                                kids.push(target);
                            }
                        }
                        Ok(_) => t.name(
                            "DAE_BAD_REFERENCE",
                            RIG_CAT_WARNING,
                            RIG_SEV_MEDIUM,
                            "reference to an element of the wrong kind ignored",
                            url,
                        ),
                        Err(UrlErr::External) => t.name(
                            "DAE_EXTERNAL_REFERENCE_DROPPED",
                            RIG_CAT_DROPPED,
                            RIG_SEV_MEDIUM,
                            "reference to another document not followed",
                            url,
                        ),
                        Err(UrlErr::Missing) => t.name(
                            "DAE_MISSING_REFERENCE",
                            RIG_CAT_WARNING,
                            RIG_SEV_MEDIUM,
                            "reference to an id that does not exist ignored",
                            url,
                        ),
                    }
                }
                _ => {}
            }
        }
        stack.extend(kids.into_iter().rev().map(|k| (k, Some(me))));
    }
    Ok(out)
}

fn values(doc: &Doc, e: usize, n: usize, what: &str, node: &str) -> Result<Vec<f64>, String> {
    let v = floats(doc.dom.text(e))?;
    if v.len() != n {
        return Err(format!(
            "node '{node}': <{what}> needs {n} numbers, has {}",
            v.len()
        ));
    }
    if v.iter().any(|x| !x.is_finite()) {
        return Err(format!("node '{node}': <{what}> has a non-finite value"));
    }
    Ok(v)
}

/// Compose the node's transform elements in document order.
pub(crate) fn local_matrix(doc: &Doc, e: usize, node: &str, t: &mut Tally) -> Result<Mat4, String> {
    let d = &doc.dom;
    let mut m = IDENTITY;
    for c in d.children(e) {
        let step = match d.name(c) {
            "matrix" => mat_from_row_major(&values(doc, c, 16, "matrix", node)?),
            "translate" => {
                let v = values(doc, c, 3, "translate", node)?;
                Trs {
                    t: [v[0], v[1], v[2]],
                    ..Trs::IDENTITY
                }
                .to_mat4()
            }
            "scale" => {
                let v = values(doc, c, 3, "scale", node)?;
                Trs {
                    s: [v[0], v[1], v[2]],
                    ..Trs::IDENTITY
                }
                .to_mat4()
            }
            "rotate" => {
                let v = values(doc, c, 4, "rotate", node)?;
                match normalize([v[0], v[1], v[2]]) {
                    Some(axis) => Trs {
                        r: quat_from_axis_angle(axis, v[3].to_radians()),
                        ..Trs::IDENTITY
                    }
                    .to_mat4(),
                    None => {
                        t.name(
                            "DAE_ROTATE_ZERO_AXIS",
                            RIG_CAT_WARNING,
                            RIG_SEV_LOW,
                            "<rotate> with a zero axis ignored",
                            node,
                        );
                        IDENTITY
                    }
                }
            }
            "lookat" => {
                let v = values(doc, c, 9, "lookat", node)?;
                t.name(
                    "DAE_LOOKAT_CONVERTED",
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "<lookat> converted to a transform (-Z toward the interest point)",
                    node,
                );
                lookat([v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]])
                    .ok_or_else(|| format!("node '{node}': degenerate <lookat>"))?
            }
            "skew" => {
                let v = values(doc, c, 7, "skew", node)?;
                t.name(
                    "DAE_SKEW_CONVERTED",
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "<skew> composed into the node matrix (RenderMan skew)",
                    node,
                );
                skew(v[0], [v[1], v[2], v[3]], [v[4], v[5], v[6]])
                    .ok_or_else(|| format!("node '{node}': degenerate <skew>"))?
            }
            _ => continue,
        };
        m = mat4_mul(&m, &step);
    }
    Ok(m)
}

/// Placement of an object at `eye` looking at `at` (its -Z axis), `up`
/// fixing the roll: the inverse of a view matrix.
pub(crate) fn lookat(eye: [f64; 3], at: [f64; 3], up: [f64; 3]) -> Option<Mat4> {
    let f = normalize(sub(at, eye))?;
    let s = normalize(cross(f, up))?;
    let u = cross(s, f);
    Some([
        s[0], s[1], s[2], 0.0, u[0], u[1], u[2], 0.0, -f[0], -f[1], -f[2], 0.0, eye[0], eye[1],
        eye[2], 1.0,
    ])
}

/// RenderMan skew: points move parallel to `trans`; the direction `rot`
/// turns by `angle_deg` toward `trans`. `M = I + k·b·nᵀ` with `b` the unit
/// translation axis and `n` the unit part of `rot` perpendicular to it.
pub(crate) fn skew(angle_deg: f64, rot: [f64; 3], trans: [f64; 3]) -> Option<Mat4> {
    let b = normalize(trans)?;
    let a = normalize(rot)?;
    let a1 = bw_math::dot(a, b);
    let n = normalize(sub(a, bw_math::scale(b, a1)))?;
    let a2 = bw_math::dot(a, n);
    let phi = a1.atan2(a2) + angle_deg.to_radians();
    if phi.abs() >= std::f64::consts::FRAC_PI_2 {
        return None;
    }
    let k = phi.tan() - a1 / a2;
    let mut m = IDENTITY;
    for col in 0..3 {
        for row in 0..3 {
            m[col * 4 + row] += k * b[row] * n[col];
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_math::mat4_transform_point;

    #[test]
    fn lookat_points_minus_z_at_target() {
        let m = lookat([0.0, 0.0, 5.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap();
        let p = mat4_transform_point(&m, [0.0, 0.0, -1.0]);
        assert!((p[2] - 4.0).abs() < 1e-12 && p[0].abs() < 1e-12);
        assert!(lookat([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0]).is_none());
    }

    #[test]
    fn skew_maps_rotation_axis_by_angle() {
        // Shear along X by y: the Y axis tilts 45° toward X.
        let m = skew(45.0, [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]).unwrap();
        let p = mat4_transform_point(&m, [0.0, 1.0, 0.0]);
        assert!(
            (p[0] - 1.0).abs() < 1e-12 && (p[1] - 1.0).abs() < 1e-12,
            "{p:?}"
        );
        assert!(skew(90.0, [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]).is_none());
    }
}
