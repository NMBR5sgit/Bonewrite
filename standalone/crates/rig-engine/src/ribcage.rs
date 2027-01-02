//! A ribcage for skeletons whose body mesh carries the bones but whose rig
//! has none (the human-muscle-rig: rib, cartilage and sternum geometry all
//! weighted to `spine_03..05`).
//!
//! Why: without rib bones, a body transplanted onto the rig has nothing near
//! its chest and upper back that stays with the spine, so the automatic
//! weights give that skin to the collarbones and trapezius helpers, which
//! swing with the arm (owner report, v1.11.4: the upper body bulks out when
//! the arms leave the T-pose; spine bones owned 17 % of her upper body,
//! against the author's 52 %).
//!
//! [`add_ribcage`] reads the anatomy from the skinned mesh itself:
//! * every connected piece dominated by a spine bone is measured against the
//!   spine (the polyline through the spine bones' heads, up to the neck);
//! * a **rib** is a piece off the midline that starts at the spine (its
//!   nearest vertex within `RIB_NEAR` of it) and reaches out (`RIB_FAR`):
//!   a chain of `RIB_SEGMENTS` bones per rib (`rib_01_l`, `rib_01_mid_l`,
//!   `rib_01_end_l`) along the rib's curve (split by the angle around the
//!   spine, joints at the rib's centre there) to its farthest vertex,
//!   the chain parented to the spine bone the author weighted the rib to, numbered
//!   top-down per side (`rib_01_l` …);
//! * the **sternum** is the midline pieces standing in front of the spine:
//!   one bone from its top to its bottom;
//! * **costal cartilage** (lateral pieces that do not start at the spine)
//!   rides with the nearest rib.
//!
//! Those pieces are then weighted rigidly to their new bone, and the
//! collarbone roots (spine children whose branch holds a `clavicle`) are
//! hung on the sternum, the joint they pivot about, with every clip's keys
//! converted so the animation is unchanged. All thresholds are fractions of
//! the mesh height: any model size works.

use bw_ir::{AnimPath, AnimTarget, Influence, IrBone, IrScene, SkeletonId};
use bw_math::{Mat4, Trs, Vec3, mat4_inverse, mat4_mul, mat4_transform_point};

/// A rib piece's nearest vertex must be this close to the spine (fraction of
/// the mesh height). Measured on the muscle rig: ribs 0.009–0.020, costal
/// cartilage 0.035 and more.
pub const RIB_NEAR: f64 = 0.027;
/// Bones per rib, spine to tip (split by the angle around the spine).
pub const RIB_SEGMENTS: usize = 3;
/// … and its farthest at least this far.
pub const RIB_FAR: f64 = 0.035;
/// Off the midline: centroid this far to the side of the spine.
pub const LATERAL: f64 = 0.012;
/// A sternum piece's centroid stands at least this far in front of the spine.
pub const STERNUM_OFF: f64 = 0.045;
/// Cartilage farther than this from every rib stays as it was.
pub const CARTILAGE_REACH: f64 = 0.05;
/// Pieces with fewer vertices are ignored (stray triangles).
const MIN_VERTICES: usize = 8;

/// One generated rib.
#[derive(Debug, Clone, PartialEq)]
pub struct Rib {
    pub name: String,
    pub parent: String,
    /// Skeleton-space rest head and tail.
    pub head: Vec3,
    pub tail: Vec3,
    /// Vertices now weighted to its segments (rib + cartilage).
    pub vertices: usize,
    /// The chain from the spine to the tip: `rib_NN_s`, `rib_NN_mid_s`,
    /// `rib_NN_end_s` (one bone when the rib is too short to split).
    pub segments: Vec<String>,
}

/// What [`add_ribcage`] built.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RibcageReport {
    pub ribs: Vec<Rib>,
    /// `Some((parent, head, tail, vertices))` when a sternum was found.
    pub sternum: Option<(String, Vec3, Vec3, usize)>,
    /// Bones hung on the sternum (the collarbone roots).
    pub reparented: Vec<String>,
    /// Clip channels rewritten for the reparenting.
    pub channels_converted: usize,
    /// Cartilage vertices moved onto a rib.
    pub cartilage_vertices: usize,
    /// The mesh height every threshold was scaled by.
    pub height: f64,
}

/// Why [`add_ribcage`] could not build one.
#[derive(Debug, Clone, PartialEq)]
pub enum RibcageError {
    NoSkeleton,
    /// No mesh is skinned to the skeleton.
    NoSkin,
    /// No bone named `spine*` / `chest*`.
    NoSpine,
    /// The skeleton already has `rib_*` bones.
    AlreadyHasRibs,
    /// No rib-shaped piece hangs off the spine.
    NoRibs,
}

impl std::fmt::Display for RibcageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoSkeleton => "no such skeleton",
            Self::NoSkin => "no mesh is skinned to the skeleton (the ribs are read from the body's bone geometry)",
            Self::NoSpine => "no spine bones (names containing 'spine' or 'chest')",
            Self::AlreadyHasRibs => "the skeleton already has rib bones",
            Self::NoRibs => "no rib pieces found: the mesh has no separate rib geometry next to the spine",
        })
    }
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    bw_math::sub(a, b)
}
fn len(a: Vec3) -> f64 {
    bw_math::length(a)
}

/// Nearest point on the polyline and its distance.
fn to_polyline(p: Vec3, line: &[Vec3]) -> (Vec3, f64) {
    let mut best = (line[0], len(sub(p, line[0])));
    for w in line.windows(2) {
        let d = sub(w[1], w[0]);
        let l2 = bw_math::dot(d, d);
        let s = if l2 > 1e-18 { (bw_math::dot(sub(p, w[0]), d) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let q = bw_math::add(w[0], bw_math::scale(d, s));
        let dist = len(sub(p, q));
        if dist < best.1 {
            best = (q, dist);
        }
    }
    best
}

/// Column-major frame from an origin and +Y / +Z hints (Z made orthogonal).
fn frame(head: Vec3, y: Vec3, z_hint: Vec3) -> Option<Mat4> {
    let y = bw_math::normalize(y)?;
    let z = bw_math::normalize(sub(z_hint, bw_math::scale(y, bw_math::dot(z_hint, y))))
        .or_else(|| {
            let a = if y[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] };
            bw_math::normalize(bw_math::cross(a, y))
        })?;
    let x = bw_math::cross(y, z);
    Some([x[0], x[1], x[2], 0.0, y[0], y[1], y[2], 0.0, z[0], z[1], z[2], 0.0, head[0], head[1], head[2], 1.0])
}

fn find(p: &mut [u32], mut i: u32) -> u32 {
    while p[i as usize] != i {
        p[i as usize] = p[p[i as usize] as usize];
        i = p[i as usize];
    }
    i
}

/// Connected pieces of a triangle mesh (vertices at the same position, e.g.
/// split at UV seams, are joined). Returns the piece id per vertex.
fn pieces(positions: &[[f32; 3]], indices: &[u32], weld: f64) -> Vec<u32> {
    let n = positions.len();
    let mut p: Vec<u32> = (0..n as u32).collect();
    let union = |p: &mut Vec<u32>, a: u32, b: u32| {
        let (ra, rb) = (find(p, a), find(p, b));
        if ra != rb {
            p[ra.max(rb) as usize] = ra.min(rb);
        }
    };
    for t in indices.chunks_exact(3) {
        if t.iter().all(|&i| (i as usize) < n) {
            union(&mut p, t[0], t[1]);
            union(&mut p, t[0], t[2]);
        }
    }
    let q = weld.max(1e-12);
    let mut at: std::collections::HashMap<[i64; 3], u32> = std::collections::HashMap::new();
    for (i, v) in positions.iter().enumerate() {
        let k = [(v[0] as f64 / q).round() as i64, (v[1] as f64 / q).round() as i64, (v[2] as f64 / q).round() as i64];
        match at.get(&k) {
            Some(&j) => union(&mut p, i as u32, j),
            None => {
                at.insert(k, i as u32);
            }
        }
    }
    (0..n as u32).map(|i| find(&mut p, i)).collect()
}

#[derive(Debug)]
struct Piece {
    verts: Vec<usize>,
    dominant: usize,
    /// Signed offset from the spine across the body (+ = the `_l` side).
    side: f64,
    near: f64,
    near_at: Vec3,
    centroid_off: f64,
}

/// Build the ribcage (see the module docs). The ribs come from the largest
/// mesh skinned to `sk_id`; every mesh skinned to it gets the new bones'
/// inverse bind matrices.
/// A bone [`add_ribcage`] made: tagged `ribcage` in memory, or (after a
/// glTF round trip, which drops tags) named `rib_NN_[mid_|end_]l/r` or
/// `sternum`.
pub fn is_ribcage_bone(b: &bw_ir::IrBone) -> bool {
    if b.semantic_tags.iter().any(|t| t == "ribcage") || b.name == "sternum" {
        return true;
    }
    let Some(rest) = b.name.strip_prefix("rib_") else { return false };
    let d = rest.as_bytes();
    if d.len() < 4 || !d[0].is_ascii_digit() || !d[1].is_ascii_digit() || d[2] != b'_' {
        return false;
    }
    matches!(&rest[3..], "l" | "r" | "mid_l" | "mid_r" | "end_l" | "end_r")
}

pub fn add_ribcage(scene: &mut IrScene, sk_id: SkeletonId) -> Result<RibcageReport, RibcageError> {
    let sk = scene.skeleton(sk_id).ok_or(RibcageError::NoSkeleton)?.clone();
    if sk.bones.iter().any(|b| b.name.to_ascii_lowercase().starts_with("rib_")) {
        return Err(RibcageError::AlreadyHasRibs);
    }
    let mesh_i = scene
        .meshes
        .iter()
        .enumerate()
        .filter(|(_, m)| m.skin.as_ref().is_some_and(|s| s.skeleton == sk_id && s.inverse_bind_matrices.len() == sk.bones.len()))
        .max_by_key(|(_, m)| m.positions.len())
        .map(|(i, _)| i)
        .ok_or(RibcageError::NoSkin)?;
    let n = sk.bones.len();
    let lname: Vec<String> = sk.bones.iter().map(|b| b.name.to_ascii_lowercase()).collect();
    let is_spine: Vec<bool> = lname.iter().map(|s| s.contains("spine") || s.contains("chest")).collect();
    if !is_spine.iter().any(|&s| s) {
        return Err(RibcageError::NoSpine);
    }
    let bind = sk.world_bind_matrices();
    let (positions, indices, ibm, infl) = {
        let m = &scene.meshes[mesh_i];
        let s = m.skin.as_ref().unwrap();
        (&m.positions, &m.indices, &s.inverse_bind_matrices, &s.influences_per_vertex)
    };
    // Bone heads in mesh space, and the mesh -> skeleton-space map.
    let head_mesh: Vec<Vec3> = ibm.iter().map(|m| mat4_inverse(m).map_or([0.0; 3], |w| [w[12], w[13], w[14]])).collect();
    let anchor = (0..n).find(|&i| is_spine[i]).unwrap();
    let mesh_to_sk = mat4_mul(&bind[anchor], &ibm[anchor]);

    let (lo, hi) = positions.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p[1] as f64), hi.max(p[1] as f64)));
    let height = (hi - lo).max(1e-9);

    // The spine polyline: spine heads in chain order, then the neck (or the
    // top spine bone's tail).
    let spine: Vec<usize> = (0..n).filter(|&i| is_spine[i]).collect();
    let mut line: Vec<Vec3> = spine.iter().map(|&i| head_mesh[i]).collect();
    let top = *spine.last().unwrap();
    let neck = (0..n).find(|&i| sk.bones[i].parent_index == top as i32 && lname[i].contains("neck"));
    line.push(match neck {
        Some(c) => head_mesh[c],
        None => mat4_transform_point(&mat4_inverse(&ibm[top]).unwrap_or(bw_math::IDENTITY), [0.0, sk.bones[top].length, 0.0]),
    });

    // Which way is left: the mean x of `_l` bones against `_r` bones.
    let mean_x = |suffix: &str| {
        let xs: Vec<f64> = (0..n).filter(|&i| lname[i].ends_with(suffix)).map(|i| head_mesh[i][0]).collect();
        (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
    };
    let left_sign = match (mean_x("_l"), mean_x("_r")) {
        (Some(l), Some(r)) if (l - r).abs() > 1e-9 => (l - r).signum(),
        _ => 1.0,
    };

    // Measure the pieces. When the body has a skeleton material ("bone…"),
    // only its triangles count: muscles hug the spine too.
    let bone_tris: Vec<u32> = {
        let m = &scene.meshes[mesh_i];
        let is_bone = |s: &bw_ir::Submesh| s.material.and_then(|k| scene.materials.get(k as usize)).is_some_and(|mat| mat.name.to_ascii_lowercase().starts_with("bone"));
        let subs: Vec<&bw_ir::Submesh> = m.submeshes.iter().filter(|s| is_bone(s)).collect();
        if subs.is_empty() {
            indices.clone()
        } else {
            subs.iter().flat_map(|s| indices.get(s.start as usize..(s.start + s.count) as usize).unwrap_or(&[]).iter().copied()).collect()
        }
    };
    let in_tris = {
        let mut used = vec![false; positions.len()];
        bone_tris.iter().for_each(|&i| if let Some(u) = used.get_mut(i as usize) { *u = true });
        used
    };
    let piece_of = pieces(positions, &bone_tris, height * 1e-6);
    let mut groups: std::collections::BTreeMap<u32, Vec<usize>> = std::collections::BTreeMap::new();
    for (v, &p) in piece_of.iter().enumerate() {
        if in_tris[v] {
            groups.entry(p).or_default().push(v);
        }
    }
    let pos = |v: usize| -> Vec3 { [positions[v][0] as f64, positions[v][1] as f64, positions[v][2] as f64] };
    let mut found: Vec<Piece> = Vec::new();
    for verts in groups.into_values() {
        if verts.len() < MIN_VERTICES {
            continue;
        }
        let mut wsum = vec![0.0f64; n];
        for &v in &verts {
            for x in infl.get(v).map_or(&[][..], |x| x.as_slice()) {
                if let Some(w) = wsum.get_mut(x.bone_index as usize) {
                    *w += x.weight as f64;
                }
            }
        }
        let dominant = (0..n).max_by(|&a, &b| wsum[a].total_cmp(&wsum[b])).unwrap();
        if wsum[dominant] <= 0.0 || !is_spine[dominant] {
            continue;
        }
        let c = verts.iter().fold([0.0; 3], |a, &v| bw_math::add(a, pos(v)));
        let centroid = bw_math::scale(c, 1.0 / verts.len() as f64);
        let (on, centroid_off) = to_polyline(centroid, &line);
        let (near_at, near) = verts.iter().map(|&v| (pos(v), to_polyline(pos(v), &line).1)).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        found.push(Piece { side: (centroid[0] - on[0]) * left_sign, verts, dominant, near, near_at, centroid_off });
    }

    // Ribs, per side, top-down.
    let lateral = |p: &Piece| p.side.abs() > LATERAL * height;
    let far_of = |p: &Piece| p.verts.iter().map(|&v| len(sub(pos(v), p.near_at))).fold(0.0, f64::max);
    let mut ribs: Vec<(&Piece, Vec3)> = Vec::new();
    let mut cartilage: Vec<&Piece> = Vec::new();
    for p in &found {
        if !lateral(p) {
            continue;
        }
        if p.near < RIB_NEAR * height && far_of(p) > RIB_FAR * height {
            let tail = p.verts.iter().map(|&v| pos(v)).max_by(|a, b| len(sub(*a, p.near_at)).total_cmp(&len(sub(*b, p.near_at)))).unwrap();
            ribs.push((p, tail));
        } else {
            cartilage.push(p);
        }
    }
    if ribs.is_empty() {
        return Err(RibcageError::NoRibs);
    }
    ribs.sort_by(|a, b| b.0.near_at[1].total_cmp(&a.0.near_at[1]));
    let sternum_pieces: Vec<&Piece> = found.iter().filter(|p| !lateral(p) && p.centroid_off > STERNUM_OFF * height).collect();

    // New bones: (name, parent index, mesh-space frame, length, side).
    struct NewBone {
        name: String,
        /// Parent: a skeleton bone, or (chain segments) an earlier new bone.
        parent: usize,
        parent_new: Option<usize>,
        frame: Mat4,
        length: f64,
        side: bw_ir::BoneSide,
        verts: Vec<usize>,
        head: Vec3,
        tail: Vec3,
        /// (rib ordinal in `ribs`, segment 0..RIB_SEGMENTS)
        rib: usize,
    }
    // The body's front: where the ribs' tips lie from their heads, across
    // both sides (the sideways parts cancel).
    let spine_up = bw_math::normalize(sub(*line.last().unwrap(), line[0])).unwrap_or([0.0, 1.0, 0.0]);
    let forward = {
        let s = ribs.iter().fold([0.0; 3], |a, (p, t)| bw_math::add(a, sub(*t, p.near_at)));
        let f = sub(s, bw_math::scale(spine_up, bw_math::dot(s, spine_up)));
        bw_math::normalize(f).unwrap_or([0.0, 0.0, 1.0])
    };
    let mut new_bones: Vec<NewBone> = Vec::new();
    let mut count = [0usize; 2];
    for (ri, (p, tail)) in ribs.iter().enumerate() {
        let left = p.side > 0.0;
        let k = &mut count[usize::from(!left)];
        *k += 1;
        let sfx = if left { "l" } else { "r" };
        let side = if left { bw_ir::BoneSide::Left } else { bw_ir::BoneSide::Right };
        // A rib curves from the spine out, back and round to the front: a
        // chain of segments split by the angle around the spine (0 = straight
        // back, pi = straight front), so each one lies along its part of the
        // rib (a single bone from the spine to the tip would cut through the
        // chest, and draws as a spike).
        let c = to_polyline(p.near_at, &line).0;
        let angle = |v: Vec3| {
            let d = sub(v, c);
            let a = bw_math::dot(d, forward);
            let b = sub(sub(d, bw_math::scale(forward, a)), bw_math::scale(spine_up, bw_math::dot(d, spine_up)));
            len(b).atan2(-a)
        };
        let th: Vec<f64> = p.verts.iter().map(|&v| angle(pos(v))).collect();
        let (t0, t1) = th.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &t| (a.min(t), b.max(t)));
        let span = t1 - t0;
        let band = |t: f64| -> usize { (((t - t0) / span.max(1e-12) * RIB_SEGMENTS as f64) as usize).min(RIB_SEGMENTS - 1) };
        // Joints: the centroid of the vertices at each split angle.
        let mut pts = vec![p.near_at];
        for j in 1..RIB_SEGMENTS {
            let at = t0 + span * j as f64 / RIB_SEGMENTS as f64;
            let near: Vec<Vec3> = p.verts.iter().zip(&th).filter(|(_, t)| (**t - at).abs() < span / (4.0 * RIB_SEGMENTS as f64)).map(|(&v, _)| pos(v)).collect();
            let q = if near.is_empty() {
                pos(p.verts[th.iter().enumerate().min_by(|a, b| (a.1 - at).abs().total_cmp(&(b.1 - at).abs())).unwrap().0])
            } else {
                bw_math::scale(near.iter().fold([0.0; 3], |a, v| bw_math::add(a, *v)), 1.0 / near.len() as f64)
            };
            pts.push(q);
        }
        pts.push(*tail);
        let chain_ok = span > 1e-6 && pts.windows(2).all(|w| len(sub(w[1], w[0])) > 1e-4 * height);
        let segs: Vec<(Vec3, Vec3, Vec<usize>)> = if chain_ok {
            (0..RIB_SEGMENTS).map(|s| (pts[s], pts[s + 1], p.verts.iter().zip(&th).filter(|(_, t)| band(**t) == s).map(|(&v, _)| v).collect())).collect()
        } else {
            vec![(p.near_at, *tail, p.verts.clone())]
        };
        let first = new_bones.len();
        for (s, (h, t, verts)) in segs.into_iter().enumerate() {
            let out = sub(bw_math::scale(bw_math::add(h, t), 0.5), c);
            let Some(f) = frame(h, sub(t, h), out) else { continue };
            let name = match s {
                0 => format!("rib_{:02}_{sfx}", *k),
                s if s + 1 == RIB_SEGMENTS => format!("rib_{:02}_end_{sfx}", *k),
                _ => format!("rib_{:02}_mid_{sfx}", *k),
            };
            let parent_new = (s > 0).then(|| new_bones.len() - 1).filter(|&i| i >= first);
            new_bones.push(NewBone { name, parent: p.dominant, parent_new, frame: f, length: len(sub(t, h)), side, verts, head: h, tail: t, rib: ri });
        }
    }
    // Cartilage onto the rib whose tail is nearest.
    let mut cartilage_vertices = 0;
    for c in &cartilage {
        let best = new_bones
            .iter()
            .enumerate()
            .map(|(i, b)| (i, c.verts.iter().map(|&v| len(sub(pos(v), b.tail))).fold(f64::INFINITY, f64::min)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((i, d)) = best
            && d < CARTILAGE_REACH * height
        {
            new_bones[i].verts.extend(&c.verts);
            cartilage_vertices += c.verts.len();
        }
    }
    let mut sternum = None;
    if !sternum_pieces.is_empty() {
        let verts: Vec<usize> = sternum_pieces.iter().flat_map(|p| p.verts.iter().copied()).collect();
        let top_v = verts.iter().map(|&v| pos(v)).max_by(|a, b| a[1].total_cmp(&b[1])).unwrap();
        let bot_v = verts.iter().map(|&v| pos(v)).min_by(|a, b| a[1].total_cmp(&b[1])).unwrap();
        // On the midline of the spine.
        let mid = |p: Vec3| [to_polyline(p, &line).0[0], p[1], p[2]];
        let (h, t) = (mid(top_v), mid(bot_v));
        let mut wsum = vec![0.0f64; n];
        for p in &sternum_pieces {
            wsum[p.dominant] += p.verts.len() as f64;
        }
        let parent = (0..n).max_by(|&a, &b| wsum[a].total_cmp(&wsum[b])).unwrap();
        let forward = sub(h, to_polyline(h, &line).0);
        if let Some(f) = frame(h, sub(t, h), forward) {
            sternum = Some(NewBone { name: "sternum".into(), parent, parent_new: None, frame: f, length: len(sub(t, h)), side: bw_ir::BoneSide::Center, verts, head: h, tail: t, rib: usize::MAX });
        }
    }

    // Collarbone roots: spine children whose branch holds a clavicle.
    let mut girdles: Vec<usize> = Vec::new();
    if sternum.is_some() {
        for i in 0..n {
            let p = sk.bones[i].parent_index;
            if p < 0 || !is_spine[p as usize] || is_spine[i] || neck == Some(i) {
                continue;
            }
            let holds = (0..n).any(|j| lname[j].contains("clavicle") && bw_rig_descendant(&sk, i, j));
            if holds {
                girdles.push(i);
            }
        }
    }

    // ---- Apply. Skeleton-space frames and locals.
    let to_local = |parent_bind: &Mat4, frame_mesh: &Mat4| -> (Mat4, Trs) {
        let world = mat4_mul(&mesh_to_sk, frame_mesh);
        let local = mat4_mul(&mat4_inverse(parent_bind).unwrap_or(bw_math::IDENTITY), &world);
        // Orthonormal frames: the scale is exactly 1, not a decomposition's
        // 0.9999999 (exported as such, and conform checks it).
        let mut t = Trs::from_mat4(&local).0;
        t.s = [1.0; 3];
        (world, t)
    };
    let mut report = RibcageReport { height, cartilage_vertices, ..RibcageReport::default() };
    let sk_world_of_mesh = |p: Vec3| mat4_transform_point(&mesh_to_sk, p);

    // Mesh -> skeleton map per skinned mesh (for the new IBMs).
    let skins: Vec<(usize, Mat4)> = scene
        .meshes
        .iter()
        .enumerate()
        .filter_map(|(mi, m)| {
            let s = m.skin.as_ref()?;
            (s.skeleton == sk_id && s.inverse_bind_matrices.len() == n).then(|| (mi, mat4_mul(&bind[anchor], &s.inverse_bind_matrices[anchor])))
        })
        .collect();

    let next_id = sk.next_bone_id();
    let mut sternum_index = None;
    {
        let skm = scene.skeleton_mut(sk_id).unwrap();
        // 1. The sternum, inserted before the first collarbone root so the
        //    bone order stays parents-first.
        if let Some(st) = &sternum {
            let at = girdles.iter().copied().min().unwrap_or(n).max(st.parent + 1);
            // A root listed before the sternum's parent cannot hang on it.
            girdles.retain(|&g| g >= at);
            let (world, local) = to_local(&bind[st.parent], &st.frame);
            let mut b = IrBone::new(next_id, st.parent as i32, st.name.clone(), local, st.length);
            b.side = st.side;
            b.semantic_tags.push("ribcage".into());
            skm.bones.insert(at, b);
            for bone in skm.bones.iter_mut() {
                if bone.parent_index >= at as i32 {
                    bone.parent_index += 1;
                }
            }
            sternum_index = Some((at, world, local));
        }
    }
    let shift = |i: usize| -> usize { if let Some((at, _, _)) = sternum_index { if i >= at { i + 1 } else { i } } else { i } };
    // Influences and IBMs follow the insertion.
    if let Some((at, world, _)) = sternum_index {
        for &(mi, map) in &skins {
            let s = scene.meshes[mi].skin.as_mut().unwrap();
            for vx in s.influences_per_vertex.iter_mut() {
                for x in vx.iter_mut() {
                    if x.bone_index as usize >= at {
                        x.bone_index += 1;
                    }
                }
            }
            let ibm = mat4_mul(&mat4_inverse(&world).unwrap_or(bw_math::IDENTITY), &map);
            s.inverse_bind_matrices.insert(at, ibm);
        }
    }
    // 2. Hang the collarbone roots on the sternum; convert their keys.
    if let Some((at, _, st_local)) = sternum_index {
        let qi = bw_math::quat_conj(st_local.r);
        let ids: Vec<u32> = girdles.iter().map(|&g| sk.bones[g].id).collect();
        {
            let skm = scene.skeleton_mut(sk_id).unwrap();
            for &g in &girdles {
                let b = &mut skm.bones[shift(g)];
                b.parent_index = at as i32;
                for l in [&mut b.rest_local, &mut b.bind_local] {
                    let s = l.s;
                    let m = mat4_mul(&mat4_inverse(&st_local.to_mat4()).unwrap_or(bw_math::IDENTITY), &l.to_mat4());
                    *l = Trs::from_mat4(&m).0;
                    l.s = s;
                }
                report.reparented.push(b.name.clone());
            }
        }
        for clip in scene.animations.iter_mut() {
            for ch in clip.channels.iter_mut() {
                let AnimTarget::Bone { skeleton, bone_id } = ch.target else { continue };
                if skeleton != sk_id || !ids.contains(&bone_id) {
                    continue;
                }
                let g = ch.interpolation.groups();
                let w = match ch.path {
                    AnimPath::Rotation => 4,
                    AnimPath::Translation => 3,
                    _ => continue,
                };
                for (k, chunk) in ch.values.chunks_exact_mut(w).enumerate() {
                    // Cubic spline: in-tangent, value, out-tangent per key;
                    // tangents take only the linear part.
                    let is_value = g == 1 || k % 3 == 1;
                    if w == 4 {
                        let q = [chunk[0] as f64, chunk[1] as f64, chunk[2] as f64, chunk[3] as f64];
                        let r = bw_math::quat_mul(qi, q);
                        chunk.iter_mut().zip(r).for_each(|(c, v)| *c = v as f32);
                    } else {
                        let t = [chunk[0] as f64, chunk[1] as f64, chunk[2] as f64];
                        let d = if is_value { sub(t, st_local.t) } else { t };
                        let r = bw_math::quat_rotate(qi, d);
                        chunk.iter_mut().zip(r).for_each(|(c, v)| *c = v as f32);
                    }
                }
                report.channels_converted += 1;
            }
        }
    }
    if let (Some(st), Some((_, world, _))) = (&sternum, sternum_index) {
        report.sternum = Some((sk.bones[st.parent].name.clone(), [world[12], world[13], world[14]], sk_world_of_mesh(st.tail), st.verts.len()));
    }
    // 3. Ribs, appended (their parents are spine bones, earlier).
    let skel_now = scene.skeleton(sk_id).unwrap().clone();
    let bind_now = skel_now.world_bind_matrices();
    let mut weights: Vec<(Vec<usize>, usize)> = Vec::new();
    let mut id = next_id + u32::from(sternum_index.is_some());
    // Skeleton index and bind world of each new bone, for chain children.
    let mut placed: Vec<(usize, Mat4)> = Vec::with_capacity(new_bones.len());
    for nb in &new_bones {
        let (parent, parent_world) = match nb.parent_new {
            Some(j) => placed[j],
            None => (shift(nb.parent), bind_now[shift(nb.parent)]),
        };
        let (world, local) = to_local(&parent_world, &nb.frame);
        let mut b = IrBone::new(id, parent as i32, nb.name.clone(), local, nb.length);
        id += 1;
        b.side = nb.side;
        b.semantic_tags.push("ribcage".into());
        let index = scene.skeleton(sk_id).unwrap().bones.len();
        scene.skeleton_mut(sk_id).unwrap().bones.push(b);
        for &(mi, map) in &skins {
            let ibm = mat4_mul(&mat4_inverse(&world).unwrap_or(bw_math::IDENTITY), &map);
            scene.meshes[mi].skin.as_mut().unwrap().inverse_bind_matrices.push(ibm);
        }
        weights.push((nb.verts.clone(), index));
        placed.push((index, world));
        // One report entry per rib: from the spine to the tip, all segments.
        match report.ribs.last_mut() {
            Some(r) if nb.parent_new.is_some() => {
                r.tail = sk_world_of_mesh(nb.tail);
                r.vertices += nb.verts.len();
                r.segments.push(nb.name.clone());
            }
            _ => report.ribs.push(Rib {
                name: nb.name.clone(),
                parent: sk.bones[nb.parent].name.clone(),
                head: sk_world_of_mesh(nb.head),
                tail: sk_world_of_mesh(nb.tail),
                vertices: nb.verts.len(),
                segments: vec![nb.name.clone()],
            }),
        }
    }
    debug_assert!(new_bones.iter().all(|b| b.rib < ribs.len()));
    if let (Some(st), Some((at, _, _))) = (&sternum, sternum_index) {
        weights.push((st.verts.clone(), at));
    }
    // 4. The pieces ride their bone rigidly.
    let s = scene.meshes[mesh_i].skin.as_mut().unwrap();
    for (verts, bone) in weights {
        for v in verts {
            s.influences_per_vertex[v] = vec![Influence { bone_index: bone as u32, weight: 1.0 }];
        }
    }
    // Symmetry partners between the sides.
    let skm = scene.skeleton_mut(sk_id).unwrap();
    skm.recount_roots();
    let by_name: std::collections::HashMap<String, u32> = skm.bones.iter().map(|b| (b.name.clone(), b.id)).collect();
    for b in skm.bones.iter_mut().filter(|b| b.name.starts_with("rib_")) {
        let other = if let Some(s) = b.name.strip_suffix("_l") { format!("{s}_r") } else { format!("{}_l", b.name.trim_end_matches("_r")) };
        b.symmetry_partner = by_name.get(&other).copied();
    }
    Ok(report)
}

fn bw_rig_descendant(sk: &bw_ir::IrSkeleton, ancestor: usize, mut j: usize) -> bool {
    for _ in 0..=sk.bones.len() {
        if j == ancestor {
            return true;
        }
        let p = sk.bones[j].parent_index;
        if p < 0 {
            return false;
        }
        j = p as usize;
    }
    false
}

/// Thoracic band: spine bones whose heads lie this far below the neck
/// (fraction of the mesh height; a ribcage is 15-18 % of the stature).
pub const THORAX_FRACTION: f64 = 0.16;
/// Rib joints sit this far in from the body surface (fraction of the
/// distance from the spine to the surface in that direction).
pub const SURFACE_INSET: f64 = 0.85;
/// Angles of the rib joints around the spine, from straight back (0) to
/// straight front (180): back, side, front.
pub const SURFACE_RIB_ANGLES: [f64; 3] = [65.0, 115.0, 160.0];

fn side_sign(b: &IrBone) -> f64 {
    match b.side {
        bw_ir::BoneSide::Left => return 1.0,
        bw_ir::BoneSide::Right => return -1.0,
        _ => {}
    }
    let n = b.name.to_ascii_lowercase();
    if n.starts_with("left") || n.ends_with("_l") || n.ends_with(".l") {
        1.0
    } else if n.starts_with("right") || n.ends_with("_r") || n.ends_with(".r") {
        -1.0
    } else {
        0.0
    }
}

/// A ribcage for a body without rib geometry (a scanned or generated
/// character, one skin over everything): rib chains read from the body's
/// cross-section at each thoracic spine bone.
///
/// Why: on such a body the automatic weights give the chest and upper back
/// to the shoulders (owner report, 1.12.7: her shoulders owned 5,968 of the
/// 11,157 front-chest vertices, which bulged 6 % of her height away from the
/// spine whenever the arms rose). [`add_ribcage`] needs rib pieces in the
/// mesh; this reads the surface instead.
///
/// For every spine bone whose head lies within [`THORAX_FRACTION`] of the
/// height below the neck, and each side: the nearest surface crossing from
/// the spine in the horizontal directions [`SURFACE_RIB_ANGLES`] around it
/// (back to front, facing from the left/right bones), and a chain of
/// [`RIB_SEGMENTS`] bones from the spine through points [`SURFACE_INSET`] of
/// the way out, tagged `ribcage` and named `rib_NN_[mid_|end_]l/r`
/// (top-down). The bones get inverse bind matrices on every mesh skinned to
/// the skeleton and no weight: bind afterwards (`rebind_transplanted` sums
/// rib weight onto the spine bone each chain hangs on).
pub fn add_surface_ribcage(scene: &mut IrScene, sk_id: SkeletonId) -> Result<RibcageReport, RibcageError> {
    let sk = scene.skeleton(sk_id).ok_or(RibcageError::NoSkeleton)?.clone();
    if sk.bones.iter().any(is_ribcage_bone) || sk.bones.iter().any(|b| b.name.to_ascii_lowercase().starts_with("rib_")) {
        return Err(RibcageError::AlreadyHasRibs);
    }
    let n = sk.bones.len();
    let bind = sk.world_bind_matrices();
    // Mesh -> skeleton space per skinned mesh (through any bone's bind).
    let skins: Vec<(usize, Mat4)> = scene
        .meshes
        .iter()
        .enumerate()
        .filter_map(|(mi, m)| {
            let s = m.skin.as_ref()?;
            (s.skeleton == sk_id && s.inverse_bind_matrices.len() == n && n > 0).then(|| (mi, mat4_mul(&bind[0], &s.inverse_bind_matrices[0])))
        })
        .collect();
    if skins.is_empty() {
        return Err(RibcageError::NoSkin);
    }
    let verts: Vec<Vec3> = skins.iter().flat_map(|&(mi, map)| scene.meshes[mi].positions.iter().map(move |p| mat4_transform_point(&map, [p[0] as f64, p[1] as f64, p[2] as f64]))).collect();
    let (lo, hi) = verts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p[1]), hi.max(p[1])));
    let height = (hi - lo).max(1e-9);
    let lname: Vec<String> = sk.bones.iter().map(|b| b.name.to_ascii_lowercase()).collect();
    let head = |i: usize| [bind[i][12], bind[i][13], bind[i][14]];
    let is_spine = |i: usize| (lname[i].contains("spine") || lname[i].contains("chest")) && side_sign(&sk.bones[i]) == 0.0;
    let neck = (0..n).find(|&i| lname[i].contains("neck") && side_sign(&sk.bones[i]) == 0.0).ok_or(RibcageError::NoSpine)?;
    let neck_y = head(neck)[1];
    let levels: Vec<usize> = (0..n).filter(|&i| is_spine(i) && head(i)[1] < neck_y && head(i)[1] >= neck_y - THORAX_FRACTION * height).collect();
    if levels.is_empty() {
        return Err(RibcageError::NoSpine);
    }
    // Facing from the sided bones: left minus right, horizontal.
    let mean = |s: f64| {
        let v: Vec<Vec3> = (0..n).filter(|&i| side_sign(&sk.bones[i]) == s).map(head).collect();
        (!v.is_empty()).then(|| bw_math::scale(v.iter().fold([0.0; 3], |a, p| bw_math::add(a, *p)), 1.0 / v.len() as f64))
    };
    let left = match (mean(1.0), mean(-1.0)) {
        (Some(l), Some(r)) => bw_math::normalize([l[0] - r[0], 0.0, l[2] - r[2]]).unwrap_or([1.0, 0.0, 0.0]),
        _ => [1.0, 0.0, 0.0],
    };
    let up = [0.0, 1.0, 0.0];
    let forward = bw_math::cross(left, up);
    let slab = 0.006 * height;
    let min_reach = 0.004 * height;
    let wedge = 8f64.to_radians().cos();
    // Levels top-down, so rib_01 is the highest.
    let mut order = levels.clone();
    order.sort_by(|&a, &b| head(b)[1].total_cmp(&head(a)[1]));
    struct Chain {
        parent: usize,
        pts: Vec<Vec3>,
        name: String,
        side: bw_ir::BoneSide,
        sfx: &'static str,
    }
    let mut chains: Vec<Chain> = Vec::new();
    let mut count = [0usize; 2];
    for &lb in &order {
        let s = head(lb);
        let sl: Vec<Vec3> = verts.iter().filter(|p| (p[1] - s[1]).abs() < slab).copied().collect();
        let hit = |u: Vec3| {
            sl.iter()
                .filter_map(|p| {
                    let v = [p[0] - s[0], 0.0, p[2] - s[2]];
                    let l = len(v);
                    (l > min_reach && bw_math::dot(v, u) / l > wedge).then_some(l)
                })
                .fold(f64::INFINITY, f64::min)
        };
        for (sign, sfx, side) in [(1.0f64, "l", bw_ir::BoneSide::Left), (-1.0, "r", bw_ir::BoneSide::Right)] {
            let dirs: Vec<Vec3> = SURFACE_RIB_ANGLES.iter().map(|th| bw_math::add(bw_math::scale(forward, -th.to_radians().cos()), bw_math::scale(left, sign * th.to_radians().sin()))).collect();
            let mut rs: Vec<f64> = dirs.iter().map(|&u| hit(u)).collect();
            let found: Vec<usize> = (0..rs.len()).filter(|&k| rs[k].is_finite()).collect();
            if found.is_empty() {
                continue;
            }
            // A direction with no crossing (a hole, an open mesh) takes the
            // nearest direction's distance.
            for k in 0..rs.len() {
                if !rs[k].is_finite() {
                    let j = *found.iter().min_by_key(|&&j| j.abs_diff(k)).unwrap();
                    rs[k] = rs[j];
                }
            }
            let mut pts = vec![s];
            pts.extend(dirs.iter().zip(&rs).map(|(&u, &r)| bw_math::add(s, bw_math::scale(u, SURFACE_INSET * r))));
            let k = &mut count[usize::from(sign < 0.0)];
            *k += 1;
            chains.push(Chain { parent: lb, pts, name: format!("rib_{:02}", *k), side, sfx });
        }
    }
    if chains.is_empty() {
        return Err(RibcageError::NoRibs);
    }
    let mut report = RibcageReport { height, ..RibcageReport::default() };
    let mut id = sk.next_bone_id();
    for c in &chains {
        let mut parent = c.parent;
        let mut parent_world = bind[c.parent];
        let mut rib = Rib { name: format!("{}_{}", c.name, c.sfx), parent: sk.bones[c.parent].name.clone(), head: c.pts[0], tail: *c.pts.last().unwrap(), vertices: 0, segments: Vec::new() };
        for s in 0..RIB_SEGMENTS.min(c.pts.len() - 1) {
            let (h, t) = (c.pts[s], c.pts[s + 1]);
            let out = sub(bw_math::scale(bw_math::add(h, t), 0.5), c.pts[0]);
            let Some(world) = frame(h, sub(t, h), out) else { break };
            let name = match s {
                0 => format!("{}_{}", c.name, c.sfx),
                s if s + 1 == RIB_SEGMENTS => format!("{}_end_{}", c.name, c.sfx),
                _ => format!("{}_mid_{}", c.name, c.sfx),
            };
            let local = mat4_mul(&mat4_inverse(&parent_world).unwrap_or(bw_math::IDENTITY), &world);
            let mut tl = Trs::from_mat4(&local).0;
            tl.s = [1.0; 3];
            let mut b = IrBone::new(id, parent as i32, name.clone(), tl, len(sub(t, h)));
            id += 1;
            b.side = c.side;
            b.semantic_tags.push("ribcage".into());
            let index = scene.skeleton(sk_id).unwrap().bones.len();
            scene.skeleton_mut(sk_id).unwrap().bones.push(b);
            for &(mi, map) in &skins {
                let ibm = mat4_mul(&mat4_inverse(&world).unwrap_or(bw_math::IDENTITY), &map);
                scene.meshes[mi].skin.as_mut().unwrap().inverse_bind_matrices.push(ibm);
            }
            rib.segments.push(name);
            (parent, parent_world) = (index, world);
        }
        report.ribs.push(rib);
    }
    let skm = scene.skeleton_mut(sk_id).unwrap();
    skm.recount_roots();
    let by_name: std::collections::HashMap<String, u32> = skm.bones.iter().map(|b| (b.name.clone(), b.id)).collect();
    for b in skm.bones.iter_mut().filter(|b| is_ribcage_bone(b)) {
        let other = if let Some(s) = b.name.strip_suffix("_l") { format!("{s}_r") } else { format!("{}_l", b.name.trim_end_matches("_r")) };
        b.symmetry_partner = by_name.get(&other).copied();
    }
    Ok(report)
}