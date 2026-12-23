//! Deterministic synthetic evaluation corpus (spec §11.4 "automated
//! regression tests compare generated skeleton structure and deformation
//! quality").
//!
//! Every [`CorpusItem`] is a mesh-only [`IrScene`] plus the [`ReferenceRig`]
//! it was built from. The reference joints, chains and landmarks come from
//! the *same parameters* that build the mesh, so they are exact, not fitted.
//!
//! # Mesh construction
//!
//! * **Organic creatures** (humanoids, quadruped, snake, spider, bird, blob)
//!   are an implicit union of [`Shape`]s (tapered capsules, spheres,
//!   ellipsoids, boxes, cylinders) polygonised by marching tetrahedra on a
//!   regular grid ([`polygonize`]). The result is one closed, two-manifold
//!   surface per connected blob: overlapping parts are welded into a single
//!   island, with no interior faces.
//! * **Mechanical items** (robot arm, wheeled vehicle) are explicit closed
//!   shells ([`MeshBuilder`]), one island per part. Parts may touch or
//!   interpenetrate (a piston rod inside its cylinder); that is intended and
//!   is what the rigid analyser has to sort out.
//!
//! Conventions: metres, +Y up, forward is -Z, +X is the character's left
//! (as in the built-in templates). Joint names use `_l` / `_r`; landmark
//! names follow the built-in template where one exists (the biped's are
//! `shoulder` for the left side and `shoulder_r` for the right side).
//!
//! Everything is deterministic: no randomness, fixed iteration orders.

use crate::proposal::{PreviewBone, PreviewPlane, ProposalKind};
use bw_ir::{IrMesh, IrScene, MeshId};
use bw_math::{Vec3, add, cross, dot, length, normalize, scale, sub};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Mesh id used by every corpus scene.
pub const CORPUS_MESH: MeshId = 0;

/// Names of all items, in [`corpus`] order.
pub const NAMES: [&str; 9] = ["humanoid_t", "humanoid_a", "quadruped", "snake", "spider", "bird", "robot_arm", "vehicle", "blob"];

// ---------------------------------------------------------------------------
// Implicit shapes
// ---------------------------------------------------------------------------

/// A solid primitive for [`polygonize`]. Distances are exact for spheres,
/// boxes, capsules and cylinders and a close approximation for tapered
/// capsules and ellipsoids (only the zero set matters here).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Shape {
    /// Capsule from `a` (radius `ra`) to `b` (radius `rb`).
    Capsule { a: Vec3, b: Vec3, ra: f64, rb: f64 },
    Sphere { c: Vec3, r: f64 },
    /// Axis-aligned ellipsoid.
    Ellipsoid { c: Vec3, radii: Vec3 },
    /// Axis-aligned box with rounded edges (`round` <= every half size).
    Box { c: Vec3, half: Vec3, round: f64 },
    /// Flat-capped cylinder from `a` to `b`.
    Cylinder { a: Vec3, b: Vec3, r: f64 },
}

fn vmax(a: Vec3, b: Vec3) -> Vec3 {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

fn vmin(a: Vec3, b: Vec3) -> Vec3 {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])]
}

impl Shape {
    /// Half the thinnest cross-section (a tapered capsule counts its mean
    /// radius): what the polygoniser grid must resolve.
    pub fn thickness(&self) -> f64 {
        match *self {
            Shape::Capsule { ra, rb, .. } => 0.5 * (ra + rb),
            Shape::Sphere { r, .. } | Shape::Cylinder { r, .. } => r,
            Shape::Ellipsoid { radii, .. } => radii[0].min(radii[1]).min(radii[2]),
            Shape::Box { half, .. } => half[0].min(half[1]).min(half[2]),
        }
    }

    /// Signed distance (negative inside).
    pub fn sdf(&self, p: Vec3) -> f64 {
        match *self {
            Shape::Capsule { a, b, ra, rb } => {
                let ab = sub(b, a);
                let l2 = dot(ab, ab);
                let t = if l2 > 1e-300 { (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
                length(sub(p, add(a, scale(ab, t)))) - (ra + (rb - ra) * t)
            }
            Shape::Sphere { c, r } => length(sub(p, c)) - r,
            Shape::Ellipsoid { c, radii } => {
                let d = sub(p, c);
                let k0 = length([d[0] / radii[0], d[1] / radii[1], d[2] / radii[2]]);
                let k1 = length([d[0] / (radii[0] * radii[0]), d[1] / (radii[1] * radii[1]), d[2] / (radii[2] * radii[2])]);
                if k1 <= 1e-300 { -radii[0].min(radii[1]).min(radii[2]) } else { k0 * (k0 - 1.0) / k1 }
            }
            Shape::Box { c, half, round } => {
                let d = sub(p, c);
                let q = [d[0].abs() - half[0] + round, d[1].abs() - half[1] + round, d[2].abs() - half[2] + round];
                length(vmax(q, [0.0; 3])) + q[0].max(q[1]).max(q[2]).min(0.0) - round
            }
            Shape::Cylinder { a, b, r } => {
                let ba = sub(b, a);
                let pa = sub(p, a);
                let baba = dot(ba, ba);
                if baba <= 1e-300 {
                    return length(pa) - r;
                }
                let paba = dot(pa, ba);
                let x = length(sub(scale(pa, baba), scale(ba, paba))) - r * baba;
                let y = (paba - baba * 0.5).abs() - baba * 0.5;
                let (x2, y2) = (x * x, y * y * baba);
                let d = if x.max(y) < 0.0 { -x2.min(y2) } else { (if x > 0.0 { x2 } else { 0.0 }) + (if y > 0.0 { y2 } else { 0.0 }) };
                d.signum() * d.abs().sqrt() / baba
            }
        }
    }

    /// Axis-aligned bounds `(lo, hi)`.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        match *self {
            Shape::Capsule { a, b, ra, rb } => {
                let r = ra.max(rb);
                (sub(vmin(a, b), [r; 3]), add(vmax(a, b), [r; 3]))
            }
            Shape::Sphere { c, r } => (sub(c, [r; 3]), add(c, [r; 3])),
            Shape::Ellipsoid { c, radii } => (sub(c, radii), add(c, radii)),
            Shape::Box { c, half, .. } => (sub(c, half), add(c, half)),
            Shape::Cylinder { a, b, r } => (sub(vmin(a, b), [r; 3]), add(vmax(a, b), [r; 3])),
        }
    }
}

/// Most grid points [`polygonize`] samples; a finer `cell` is coarsened to
/// stay below it (deterministically).
pub const MAX_GRID_POINTS: usize = 4_000_000;

/// Kuhn split of a cube into six tetrahedra along the 0→7 diagonal
/// (corner bit 1 = +X, 2 = +Y, 4 = +Z). The split is conforming between
/// neighbouring cubes, so the extracted surface is closed and manifold.
const KUHN: [[usize; 4]; 6] = [[0, 1, 3, 7], [0, 3, 2, 7], [0, 2, 6, 7], [0, 6, 4, 7], [0, 4, 5, 7], [0, 5, 1, 7]];

/// Triangulate the boundary of the union of `shapes` with cells of size
/// `cell` (marching tetrahedra). Returns positions and a triangle list
/// wound counter-clockwise seen from outside. Grid values are never exactly
/// zero and edge crossings are kept 2 % away from grid points, so no two
/// output vertices coincide and no triangle is degenerate in practice.
pub fn polygonize(shapes: &[Shape], cell: f64) -> (Vec<[f32; 3]>, Vec<u32>) {
    if shapes.is_empty() || !(cell > 0.0 && cell.is_finite()) {
        return (Vec::new(), Vec::new());
    }
    let (mut lo, mut hi) = shapes[0].bounds();
    for s in &shapes[1..] {
        let (a, b) = s.bounds();
        lo = vmin(lo, a);
        hi = vmax(hi, b);
    }
    let mut cell = cell;
    let dims = |cell: f64| -> [usize; 3] { [0, 1, 2].map(|k| (((hi[k] - lo[k]) / cell).ceil() as usize) + 5) };
    while dims(cell).iter().product::<usize>() > MAX_GRID_POINTS {
        cell *= 1.25;
    }
    let [nx, ny, nz] = dims(cell);
    // Two padding cells below the bounds; the grid runs past `hi` too.
    let origin = sub(lo, [2.0 * cell; 3]);
    let point = |i: usize, j: usize, k: usize| -> Vec3 { [origin[0] + i as f64 * cell, origin[1] + j as f64 * cell, origin[2] + k as f64 * cell] };
    let id = |i: usize, j: usize, k: usize| -> usize { i + nx * (j + ny * k) };
    let mut values = vec![0.0f64; nx * ny * nz];
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let p = point(i, j, k);
                let mut v = f64::INFINITY;
                for s in shapes {
                    v = v.min(s.sdf(p));
                }
                if v.abs() < 1e-12 {
                    v = 1e-12;
                }
                values[id(i, j, k)] = v;
            }
        }
    }
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    // Looked up only, never iterated: deterministic.
    let mut edge_vertex: HashMap<(usize, usize), u32> = HashMap::new();
    let pos_of = |g: usize| -> Vec3 {
        let i = g % nx;
        let j = (g / nx) % ny;
        let k = g / (nx * ny);
        point(i, j, k)
    };
    let mut vertex = |a: usize, b: usize, positions: &mut Vec<[f32; 3]>| -> u32 {
        let key = (a.min(b), a.max(b));
        *edge_vertex.entry(key).or_insert_with(|| {
            let (p, q) = (key.0, key.1);
            let (vp, vq) = (values[p], values[q]);
            let t = (vp / (vp - vq)).clamp(0.02, 0.98);
            let x = add(pos_of(p), scale(sub(pos_of(q), pos_of(p)), t));
            positions.push([x[0] as f32, x[1] as f32, x[2] as f32]);
            positions.len() as u32 - 1
        })
    };
    for k in 0..nz - 1 {
        for j in 0..ny - 1 {
            for i in 0..nx - 1 {
                let corner = |bit: usize| id(i + (bit & 1), j + ((bit >> 1) & 1), k + ((bit >> 2) & 1));
                let c: [usize; 8] = std::array::from_fn(corner);
                if c.iter().all(|&g| values[g] > 0.0) || c.iter().all(|&g| values[g] < 0.0) {
                    continue;
                }
                for tet in KUHN {
                    let g = tet.map(|t| c[t]);
                    let inside: Vec<usize> = g.iter().copied().filter(|&x| values[x] < 0.0).collect();
                    let outside: Vec<usize> = g.iter().copied().filter(|&x| values[x] > 0.0).collect();
                    let tris: Vec<[u32; 3]> = match inside.len() {
                        1 => vec![[vertex(inside[0], outside[0], &mut positions), vertex(inside[0], outside[1], &mut positions), vertex(inside[0], outside[2], &mut positions)]],
                        3 => vec![[vertex(outside[0], inside[0], &mut positions), vertex(outside[0], inside[1], &mut positions), vertex(outside[0], inside[2], &mut positions)]],
                        2 => {
                            let a = vertex(inside[0], outside[0], &mut positions);
                            let b = vertex(inside[0], outside[1], &mut positions);
                            let cc = vertex(inside[1], outside[1], &mut positions);
                            let d = vertex(inside[1], outside[0], &mut positions);
                            vec![[a, b, cc], [a, cc, d]]
                        }
                        _ => Vec::new(),
                    };
                    if tris.is_empty() {
                        continue;
                    }
                    let centre = |set: &[usize]| -> Vec3 { scale(set.iter().fold([0.0; 3], |acc, &x| add(acc, pos_of(x))), 1.0 / set.len() as f64) };
                    let out_dir = sub(centre(&outside), centre(&inside));
                    for mut t in tris {
                        let p = t.map(|v| {
                            let q = positions[v as usize];
                            [f64::from(q[0]), f64::from(q[1]), f64::from(q[2])]
                        });
                        if dot(cross(sub(p[1], p[0]), sub(p[2], p[0])), out_dir) < 0.0 {
                            t.swap(1, 2);
                        }
                        indices.extend_from_slice(&t);
                    }
                }
            }
        }
    }
    (positions, indices)
}

// ---------------------------------------------------------------------------
// Explicit shells (mechanical parts)
// ---------------------------------------------------------------------------

/// Closed triangle shells appended one after another; each call adds one
/// connected island (vertex order = call order, so island ids are the call
/// order too).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeshBuilder {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

fn f32v(p: Vec3) -> [f32; 3] {
    [p[0] as f32, p[1] as f32, p[2] as f32]
}

/// Two unit vectors perpendicular to `axis` and each other.
fn basis(axis: Vec3) -> (Vec3, Vec3) {
    let helper = if axis[1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] };
    let u = normalize(cross(helper, axis)).unwrap_or([1.0, 0.0, 0.0]);
    let v = cross(axis, u);
    (u, v)
}

impl MeshBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn base(&self) -> u32 {
        self.positions.len() as u32
    }

    /// Axis-aligned box, subdivided `div` times along each edge (so contact
    /// regions have vertices to find).
    pub fn cuboid(&mut self, c: Vec3, half: Vec3, div: usize) -> &mut Self {
        let n = div.max(1);
        // Six faces: (normal axis, sign); grid of (n+1)^2 vertices each,
        // faces kept separate then welded by the analysers' weld tolerance.
        // To stay a single closed island without relying on welding, the
        // shared edge vertices are deduplicated here by exact grid key.
        let mut key_of: HashMap<[i64; 3], u32> = HashMap::new();
        let base = self.base();
        let mut local: Vec<[f32; 3]> = Vec::new();
        let mut vid = |g: [i64; 3], local: &mut Vec<[f32; 3]>| -> u32 {
            *key_of.entry(g).or_insert_with(|| {
                let p = [0, 1, 2].map(|k| c[k] + half[k] * (2.0 * g[k] as f64 / n as f64 - 1.0));
                local.push(f32v(p));
                base + local.len() as u32 - 1
            })
        };
        let ni = n as i64;
        for axis in 0..3 {
            for side in [0i64, ni] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                for a in 0..ni {
                    for b in 0..ni {
                        let mk = |da: i64, db: i64| {
                            let mut g = [0i64; 3];
                            g[axis] = side;
                            g[u] = a + da;
                            g[v] = b + db;
                            g
                        };
                        let q = [vid(mk(0, 0), &mut local), vid(mk(1, 0), &mut local), vid(mk(1, 1), &mut local), vid(mk(0, 1), &mut local)];
                        // (u, v, axis) is right-handed: CCW about +axis.
                        if side == ni {
                            self.indices.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]]);
                        } else {
                            self.indices.extend_from_slice(&[q[0], q[2], q[1], q[0], q[3], q[2]]);
                        }
                    }
                }
            }
        }
        self.positions.extend(local);
        self
    }

    /// Capped cylinder from `a` to `b` with `sides` around and `rings`
    /// segments along the axis; caps are fans around a centre vertex.
    pub fn cylinder(&mut self, a: Vec3, b: Vec3, r: f64, sides: usize, rings: usize) -> &mut Self {
        let sides = sides.max(3) as u32;
        let rings = rings.max(1) as u32;
        let axis = normalize(sub(b, a)).unwrap_or([0.0, 1.0, 0.0]);
        let (u, v) = basis(axis);
        let base = self.base();
        for k in 0..=rings {
            let c = add(a, scale(sub(b, a), k as f64 / rings as f64));
            for j in 0..sides {
                let t = std::f64::consts::TAU * j as f64 / sides as f64;
                self.positions.push(f32v(add(c, add(scale(u, r * t.cos()), scale(v, r * t.sin())))));
            }
        }
        let ca = base + (rings + 1) * sides;
        self.positions.push(f32v(a));
        self.positions.push(f32v(b));
        let at = |k: u32, j: u32| base + k * sides + (j % sides);
        for k in 0..rings {
            for j in 0..sides {
                let (p, q, r2, s) = (at(k, j), at(k, j + 1), at(k + 1, j + 1), at(k + 1, j));
                // (u, v, axis) right-handed: ring runs CCW about the axis.
                self.indices.extend_from_slice(&[p, q, r2, p, r2, s]);
            }
        }
        for j in 0..sides {
            self.indices.extend_from_slice(&[ca, at(0, j + 1), at(0, j)]);
            self.indices.extend_from_slice(&[ca + 1, at(rings, j), at(rings, j + 1)]);
        }
        self
    }

    /// Append an already triangulated shell (e.g. from [`polygonize`]).
    pub fn shell(&mut self, positions: &[[f32; 3]], indices: &[u32]) -> &mut Self {
        let base = self.base();
        self.positions.extend_from_slice(positions);
        self.indices.extend(indices.iter().map(|i| i + base));
        self
    }

    pub fn into_mesh(self, id: MeshId, name: &str) -> IrMesh {
        IrMesh { id, name: name.into(), positions: self.positions, indices: self.indices, ..Default::default() }
    }
}

// ---------------------------------------------------------------------------
// Reference rigs
// ---------------------------------------------------------------------------

/// Expected joint of a mechanical part.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ExpectedJoint {
    /// The base: no parent.
    Root,
    /// Rotation about a world axis (sign free).
    Hinge { axis: Vec3 },
    /// Translation along a world axis (sign free).
    Slider { axis: Vec3 },
    /// Free rotation about the pivot.
    Ball,
}

/// One rigid part of a mechanical item: island `island` (vertex order).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MechPart {
    pub name: String,
    pub island: usize,
    /// Island of the parent part.
    pub parent: Option<usize>,
    /// Where the part rotates/slides relative to its parent.
    pub pivot: Vec3,
    pub joint: ExpectedJoint,
}

/// The known answer for a corpus item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceRig {
    /// Joints by unique name, world space.
    pub joints: Vec<(String, Vec3)>,
    /// Bone chains as joint-name paths, root first. Consecutive names are
    /// bones; a joint shared by several chains is a branch.
    pub chains: Vec<Vec<String>>,
    /// Named surface/anatomical points (template landmark names where a
    /// built-in template exists).
    pub landmarks: Vec<(String, Vec3)>,
    pub symmetry: Option<PreviewPlane>,
    /// What an analyser should propose; `None` for negative cases.
    pub expected_kind: Option<ProposalKind>,
    /// Normalisation length: standing height for upright characters, else
    /// the largest bounding-box extent (body length).
    pub size: f64,
    /// Rigid parts (mechanical items only).
    pub mechanical: Vec<MechPart>,
}

impl ReferenceRig {
    pub fn joint(&self, name: &str) -> Option<Vec3> {
        self.joints.iter().find(|(n, _)| n == name).map(|(_, p)| *p)
    }

    pub fn landmark(&self, name: &str) -> Option<Vec3> {
        self.landmarks.iter().find(|(n, _)| n == name).map(|(_, p)| *p)
    }

    /// Bones `(head joint, tail joint)` by joint index, each once, in chain
    /// order.
    pub fn bones(&self) -> Vec<(usize, usize)> {
        let index = |n: &str| self.joints.iter().position(|(m, _)| m == n);
        let mut out: Vec<(usize, usize)> = Vec::new();
        for c in &self.chains {
            for w in c.windows(2) {
                if let (Some(a), Some(b)) = (index(&w[0]), index(&w[1]))
                    && !out.contains(&(a, b))
                {
                    out.push((a, b));
                }
            }
        }
        out
    }

    /// The reference as preview bones (one per chain segment; parent = the
    /// bone ending where this one starts). Evaluating these against the
    /// reference gives a perfect score.
    pub fn preview_bones(&self) -> Vec<PreviewBone> {
        let bones = self.bones();
        bones
            .iter()
            .map(|&(a, b)| PreviewBone {
                name: format!("{}-{}", self.joints[a].0, self.joints[b].0),
                head: self.joints[a].1,
                tail: self.joints[b].1,
                parent: bones.iter().position(|&(_, t)| t == a),
            })
            .collect()
    }
}

/// One evaluation case.
#[derive(Debug, Clone, PartialEq)]
pub struct CorpusItem {
    pub name: String,
    /// Mesh only (id [`CORPUS_MESH`]), no nodes, no skeleton.
    pub scene: IrScene,
    pub reference: ReferenceRig,
    pub notes: String,
}

/// Tessellation density.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CorpusSettings {
    /// Least polygonisation cells per [`ReferenceRig::size`] for organic
    /// items; the grid is refined further until the thinnest part spans two
    /// cells, so every organic item is one island at any resolution.
    pub resolution: f64,
}

impl Default for CorpusSettings {
    fn default() -> Self {
        Self { resolution: 64.0 }
    }
}

/// Every item, in [`NAMES`] order.
pub fn corpus(settings: &CorpusSettings) -> Vec<CorpusItem> {
    NAMES.iter().filter_map(|n| item(n, settings)).collect()
}

/// One item by name.
pub fn item(name: &str, settings: &CorpusSettings) -> Option<CorpusItem> {
    let res = if settings.resolution.is_finite() && settings.resolution >= 8.0 { settings.resolution } else { 8.0 };
    Some(match name {
        "humanoid_t" => humanoid(name, false, res),
        "humanoid_a" => humanoid(name, true, res),
        "quadruped" => quadruped(res),
        "snake" => snake(res),
        "spider" => spider(res),
        "bird" => bird(res),
        "robot_arm" => robot_arm(),
        "vehicle" => vehicle(),
        "blob" => blob(res),
        _ => return None,
    })
}

/// Collects joints, chains, landmarks and shapes for organic items.
#[derive(Default)]
struct Creature {
    joints: Vec<(String, Vec3)>,
    chains: Vec<Vec<String>>,
    landmarks: Vec<(String, Vec3)>,
    shapes: Vec<Shape>,
}

impl Creature {
    fn j(&mut self, name: &str, p: Vec3) -> Vec3 {
        self.joints.push((name.into(), p));
        p
    }

    fn at(&self, name: &str) -> Vec3 {
        self.joints.iter().find(|(n, _)| n == name).map(|(_, p)| *p).unwrap_or_else(|| panic!("corpus bug: joint '{name}' used before it is defined"))
    }

    fn chain(&mut self, names: &[&str]) {
        self.chains.push(names.iter().map(|s| s.to_string()).collect());
    }

    fn limb(&mut self, a: &str, b: &str, ra: f64, rb: f64) {
        let (pa, pb) = (self.at(a), self.at(b));
        self.shapes.push(Shape::Capsule { a: pa, b: pb, ra, rb });
    }

    fn lm(&mut self, name: &str, p: Vec3) {
        self.landmarks.push((name.into(), p));
    }

    fn finish(self, name: &str, res: f64, size_override: Option<f64>, symmetry: Option<PreviewPlane>, kind: Option<ProposalKind>, notes: &str) -> CorpusItem {
        let (mut lo, mut hi) = self.shapes[0].bounds();
        for s in &self.shapes[1..] {
            let (a, b) = s.bounds();
            lo = vmin(lo, a);
            hi = vmax(hi, b);
        }
        let ext = sub(hi, lo);
        let size = size_override.unwrap_or(ext[0].max(ext[1]).max(ext[2]));
        // At least es cells per size, and fine enough that the thinnest
        // part spans at least two cells: thinner parts would break off into
        // separate islands.
        let thinnest = self.shapes.iter().map(Shape::thickness).fold(f64::INFINITY, f64::min);
        let (positions, indices) = polygonize(&self.shapes, (size / res).min(thinnest));
        let mut scene = IrScene::default();
        scene.meshes.push(IrMesh { id: CORPUS_MESH, name: name.into(), positions, indices, ..Default::default() });
        CorpusItem {
            name: name.into(),
            scene,
            reference: ReferenceRig { joints: self.joints, chains: self.chains, landmarks: self.landmarks, symmetry, expected_kind: kind, size, mechanical: Vec::new() },
            notes: notes.into(),
        }
    }
}

const X_PLANE: PreviewPlane = PreviewPlane { normal: [1.0, 0.0, 0.0], offset: 0.0 };

fn mirror_x(p: Vec3) -> Vec3 {
    [-p[0], p[1], p[2]]
}

fn humanoid(name: &str, a_pose: bool, res: f64) -> CorpusItem {
    let mut c = Creature::default();
    let pelvis = c.j("pelvis", [0.0, 0.95, 0.0]);
    c.j("spine", [0.0, 1.18, 0.0]);
    let chest = c.j("chest", [0.0, 1.40, 0.0]);
    let neck = c.j("neck", [0.0, 1.55, 0.0]);
    let head = c.j("head", [0.0, 1.62, 0.0]);
    let head_top = c.j("head_top", [0.0, 1.82, 0.0]);
    c.chain(&["pelvis", "spine", "chest", "neck", "head", "head_top"]);
    // Arm: shoulder, then upper arm 0.28, forearm 0.26, hand 0.11 along
    // the arm direction (horizontal for T, 45° down for A).
    let dir = if a_pose { [std::f64::consts::FRAC_1_SQRT_2, -std::f64::consts::FRAC_1_SQRT_2, 0.0] } else { [1.0, 0.0, 0.0] };
    let shoulder = [0.18, 1.42, 0.0];
    let elbow = add(shoulder, scale(dir, 0.28));
    let wrist = add(elbow, scale(dir, 0.26));
    let hand = add(wrist, scale(dir, 0.11));
    let hip = [0.10, 0.92, 0.0];
    let knee = [0.11, 0.50, 0.0];
    let ankle = [0.10, 0.09, 0.0];
    let toe = [0.10, 0.03, -0.17];
    let ball = [0.10, 0.03, -0.11];
    for (sfx, m) in [("l", false), ("r", true)] {
        let f = |p: Vec3| if m { mirror_x(p) } else { p };
        c.j(&format!("shoulder_{sfx}"), f(shoulder));
        c.j(&format!("elbow_{sfx}"), f(elbow));
        c.j(&format!("wrist_{sfx}"), f(wrist));
        c.j(&format!("hand_{sfx}"), f(hand));
        c.j(&format!("hip_{sfx}"), f(hip));
        c.j(&format!("knee_{sfx}"), f(knee));
        c.j(&format!("ankle_{sfx}"), f(ankle));
        c.j(&format!("toe_{sfx}"), f(toe));
        let n = |s: &str| format!("{s}_{sfx}");
        c.chains.push(vec!["chest".into(), n("shoulder"), n("elbow"), n("wrist"), n("hand")]);
        c.chains.push(vec!["pelvis".into(), n("hip"), n("knee"), n("ankle"), n("toe")]);
        c.limb(&n("shoulder"), &n("elbow"), 0.050, 0.042);
        c.limb(&n("elbow"), &n("wrist"), 0.042, 0.032);
        c.limb(&n("wrist"), &n("hand"), 0.034, 0.026);
        c.limb(&n("hip"), &n("knee"), 0.078, 0.056);
        c.limb(&n("knee"), &n("ankle"), 0.056, 0.040);
        c.limb(&n("ankle"), &n("toe"), 0.042, 0.030);
        // Template landmark names: left unsuffixed, right `_r`.
        let t = |s: &str| if m { format!("{s}_r") } else { s.to_string() };
        c.lm(&t("shoulder"), f(shoulder));
        c.lm(&t("elbow"), f(elbow));
        c.lm(&t("wrist"), f(wrist));
        c.lm(&t("hand_tip"), f(hand));
        c.lm(&t("hip"), f(hip));
        c.lm(&t("knee"), f(knee));
        c.lm(&t("ankle"), f(ankle));
        c.lm(&t("ball"), f(ball));
        c.lm(&t("toe"), f(toe));
    }
    c.lm("pelvis", pelvis);
    c.lm("chest", chest);
    c.lm("head_base", [0.0, 1.60, 0.0]);
    c.lm("head_top", head_top);
    // Body.
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 1.24, 0.0], radii: [0.17, 0.27, 0.11] });
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 0.97, 0.0], radii: [0.17, 0.11, 0.10] });
    c.shapes.push(Shape::Capsule { a: [-0.18, 1.42, 0.0], b: [0.18, 1.42, 0.0], ra: 0.055, rb: 0.055 });
    c.shapes.push(Shape::Capsule { a: neck, b: head, ra: 0.05, rb: 0.05 });
    c.shapes.push(Shape::Sphere { c: [0.0, 1.715, 0.0], r: 0.105 });
    let pose = if a_pose { "A-pose (arms 45° down)" } else { "T-pose (arms horizontal)" };
    c.finish(name, res, Some(1.82), Some(X_PLANE), Some(ProposalKind::Humanoid), &format!("Humanoid, 1.82 m, {pose}; one welded surface; landmarks use the biped template names"))
}

fn quadruped(res: f64) -> CorpusItem {
    let mut c = Creature::default();
    c.j("hips", [0.0, 0.60, 0.35]);
    c.j("spine", [0.0, 0.62, 0.0]);
    c.j("chest", [0.0, 0.62, -0.30]);
    c.j("neck", [0.0, 0.75, -0.42]);
    c.j("head", [0.0, 0.82, -0.52]);
    c.j("snout", [0.0, 0.78, -0.70]);
    c.j("tail_1", [0.0, 0.62, 0.55]);
    c.j("tail_tip", [0.0, 0.55, 0.85]);
    c.chain(&["hips", "spine", "chest", "neck", "head", "snout"]);
    c.chain(&["hips", "tail_1", "tail_tip"]);
    for (sfx, m) in [("l", false), ("r", true)] {
        let f = |p: Vec3| if m { mirror_x(p) } else { p };
        let n = |s: &str| format!("{s}_{sfx}");
        c.j(&n("shoulder"), f([0.12, 0.55, -0.30]));
        c.j(&n("elbow"), f([0.12, 0.33, -0.27]));
        c.j(&n("wrist"), f([0.12, 0.10, -0.30]));
        c.j(&n("fpaw"), f([0.12, 0.03, -0.37]));
        c.j(&n("hip"), f([0.12, 0.55, 0.35]));
        c.j(&n("knee"), f([0.12, 0.33, 0.29]));
        c.j(&n("hock"), f([0.12, 0.13, 0.39]));
        c.j(&n("hpaw"), f([0.12, 0.03, 0.33]));
        c.chains.push(vec!["chest".into(), n("shoulder"), n("elbow"), n("wrist"), n("fpaw")]);
        c.chains.push(vec!["hips".into(), n("hip"), n("knee"), n("hock"), n("hpaw")]);
        c.limb(&n("shoulder"), &n("elbow"), 0.055, 0.042);
        c.limb(&n("elbow"), &n("wrist"), 0.042, 0.032);
        c.limb(&n("wrist"), &n("fpaw"), 0.032, 0.03);
        c.limb(&n("hip"), &n("knee"), 0.065, 0.045);
        c.limb(&n("knee"), &n("hock"), 0.045, 0.032);
        c.limb(&n("hock"), &n("hpaw"), 0.032, 0.03);
        let t = |s: &str| if m { format!("{s}_r") } else { s.to_string() };
        let fp = c.at(&n("fpaw"));
        let hp = c.at(&n("hpaw"));
        c.lm(&t("front_paw"), fp);
        c.lm(&t("hind_paw"), hp);
    }
    let snout = c.at("snout");
    let tail = c.at("tail_tip");
    c.lm("snout", snout);
    c.lm("tail_tip", tail);
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 0.61, 0.02], radii: [0.15, 0.14, 0.44] });
    c.limb("chest", "neck", 0.09, 0.07);
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 0.80, -0.56], radii: [0.08, 0.08, 0.14] });
    c.limb("hips", "tail_1", 0.05, 0.035);
    c.limb("tail_1", "tail_tip", 0.035, 0.022);
    c.finish("quadruped", res, None, Some(X_PLANE), Some(ProposalKind::Skeleton), "Four-legged animal, forward -Z, 1.7 m long, with tail")
}

fn snake(res: f64) -> CorpusItem {
    let mut c = Creature::default();
    let n = 12usize;
    let mut names = Vec::new();
    for k in 0..n {
        let t = k as f64 / (n - 1) as f64;
        let p = [0.15 * (t * std::f64::consts::TAU * 1.25).sin(), 0.07, -1.0 + 2.0 * t];
        let name = format!("seg_{:02}", k + 1);
        c.j(&name, p);
        names.push(name);
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    c.chain(&refs);
    for k in 0..n - 1 {
        let r = |i: usize| 0.065 - 0.045 * (i as f64 / (n - 1) as f64);
        c.limb(&names[k], &names[k + 1], r(k), r(k + 1));
    }
    let head = c.at("seg_01");
    let tip = c.at(&names[n - 1]);
    c.shapes.push(Shape::Ellipsoid { c: add(head, [0.0, 0.0, -0.04]), radii: [0.07, 0.055, 0.1] });
    c.lm("head", head);
    c.lm("tail_tip", tip);
    c.finish("snake", res, None, None, Some(ProposalKind::Skeleton), "Snake along a sine wave on the ground (no mirror symmetry), head at -Z")
}

fn spider(res: f64) -> CorpusItem {
    let mut c = Creature::default();
    c.j("body", [0.0, 0.25, -0.08]);
    c.j("abdomen", [0.0, 0.28, 0.22]);
    c.chain(&["body", "abdomen"]);
    c.shapes.push(Shape::Sphere { c: [0.0, 0.25, -0.08], r: 0.12 });
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 0.28, 0.20], radii: [0.13, 0.12, 0.17] });
    // Four legs per side, fanned from front (-Z) to back.
    let angles = [-55.0f64, -20.0, 15.0, 50.0];
    for (sfx, m) in [("l", false), ("r", true)] {
        for (i, a) in angles.iter().enumerate() {
            let (s, co) = a.to_radians().sin_cos();
            let d = [co, 0.0, s]; // outwards (+X), fanned in Z
            let base = add([0.0, 0.25, -0.08], scale(d, 0.10));
            let knee = add([0.0, 0.42, -0.08], scale(d, 0.32));
            let foot = add([0.0, 0.0, -0.08], scale(d, 0.58));
            let f = |p: Vec3| if m { mirror_x(p) } else { p };
            let n = |k: u32| format!("leg{}_{sfx}_{k}", i + 1);
            c.j(&n(1), f(base));
            c.j(&n(2), f(knee));
            c.j(&n(3), f(foot));
            c.chains.push(vec!["body".into(), n(1), n(2), n(3)]);
            c.limb(&n(1), &n(2), 0.028, 0.02);
            c.limb(&n(2), &n(3), 0.024, 0.018);
            let t = if m { format!("foot{}_r", i + 1) } else { format!("foot{}", i + 1) };
            c.lm(&t, f(foot));
        }
    }
    c.finish("spider", res, None, Some(X_PLANE), Some(ProposalKind::Skeleton), "Eight-legged arachnid: cephalothorax, abdomen, 4 legs per side with raised knees")
}

fn bird(res: f64) -> CorpusItem {
    let mut c = Creature::default();
    c.j("pelvis", [0.0, 0.42, 0.10]);
    c.j("chest", [0.0, 0.48, -0.06]);
    c.j("neck", [0.0, 0.60, -0.16]);
    c.j("head", [0.0, 0.68, -0.20]);
    c.j("beak", [0.0, 0.67, -0.32]);
    c.j("tail", [0.0, 0.44, 0.40]);
    c.chain(&["pelvis", "chest", "neck", "head", "beak"]);
    c.chain(&["pelvis", "tail"]);
    for (sfx, m) in [("l", false), ("r", true)] {
        let f = |p: Vec3| if m { mirror_x(p) } else { p };
        let n = |s: &str| format!("{s}_{sfx}");
        c.j(&n("shoulder"), f([0.09, 0.52, -0.06]));
        c.j(&n("elbow"), f([0.34, 0.54, -0.04]));
        c.j(&n("wrist"), f([0.60, 0.52, -0.02]));
        c.j(&n("wingtip"), f([0.88, 0.50, 0.04]));
        c.j(&n("hip"), f([0.06, 0.38, 0.08]));
        c.j(&n("knee"), f([0.07, 0.22, 0.10]));
        c.j(&n("foot"), f([0.07, 0.02, 0.04]));
        c.chains.push(vec!["chest".into(), n("shoulder"), n("elbow"), n("wrist"), n("wingtip")]);
        c.chains.push(vec!["pelvis".into(), n("hip"), n("knee"), n("foot")]);
        c.limb(&n("shoulder"), &n("elbow"), 0.035, 0.028);
        c.limb(&n("elbow"), &n("wrist"), 0.028, 0.02);
        c.limb(&n("wrist"), &n("wingtip"), 0.024, 0.016);
        // Feather membrane: a flat ellipsoid behind the wing bones.
        let (e, w) = (c.at(&n("elbow")), c.at(&n("wrist")));
        c.shapes.push(Shape::Ellipsoid { c: add(scale(add(e, w), 0.5), [0.0, -0.01, 0.07]), radii: [0.36, 0.022, 0.10] });
        c.limb(&n("hip"), &n("knee"), 0.035, 0.02);
        c.limb(&n("knee"), &n("foot"), 0.024, 0.018);
        let t = |s: &str| if m { format!("{s}_r") } else { s.to_string() };
        let tip = c.at(&n("wingtip"));
        let foot = c.at(&n("foot"));
        c.lm(&t("wing_tip"), tip);
        c.lm(&t("foot"), foot);
    }
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 0.46, 0.03], radii: [0.11, 0.11, 0.2] });
    c.limb("chest", "neck", 0.06, 0.045);
    c.shapes.push(Shape::Sphere { c: [0.0, 0.68, -0.21], r: 0.06 });
    c.limb("head", "beak", 0.03, 0.014);
    c.shapes.push(Shape::Ellipsoid { c: [0.0, 0.44, 0.32], radii: [0.09, 0.022, 0.12] });
    let beak = c.at("beak");
    c.lm("beak", beak);
    c.finish("bird", res, None, Some(X_PLANE), Some(ProposalKind::Skeleton), "Bird with spread wings along ±X (flat membranes), two legs, short tail")
}

fn blob(res: f64) -> CorpusItem {
    let mut c = Creature::default();
    c.j("center", [0.05, 0.33, 0.02]);
    c.shapes.push(Shape::Sphere { c: [0.0, 0.3, 0.0], r: 0.3 });
    c.shapes.push(Shape::Sphere { c: [0.28, 0.42, 0.1], r: 0.17 });
    c.shapes.push(Shape::Ellipsoid { c: [-0.12, 0.2, -0.22], radii: [0.2, 0.12, 0.15] });
    c.shapes.push(Shape::Sphere { c: [0.1, 0.55, -0.12], r: 0.12 });
    c.finish("blob", res, None, None, None, "Negative case: lumpy asymmetric blob without limbs; no proposal should be confident")
}

/// Island order: base, turntable, tube, rod, gripper.
fn robot_arm() -> CorpusItem {
    let mut b = MeshBuilder::new();
    // Odd cuboid divisions (no face-centre vertex) and a 5 mm gap under the
    // tube keep every cap centre off its neighbour's vertices, so welding
    // cannot merge touching parts: one island per part.
    b.cuboid([0.0, 0.1, 0.0], [0.25, 0.1, 0.25], 5);
    b.cylinder([0.0, 0.20, 0.0], [0.0, 0.26, 0.0], 0.18, 24, 1);
    b.cylinder([0.0, 0.265, 0.0], [0.0, 0.86, 0.0], 0.06, 16, 12);
    b.cylinder([0.0, 0.50, 0.0], [0.0, 1.20, 0.0], 0.025, 12, 14);
    b.cuboid([0.0, 1.25, 0.0], [0.08, 0.05, 0.04], 3);
    let mut scene = IrScene::default();
    scene.meshes.push(b.into_mesh(CORPUS_MESH, "robot_arm"));
    let y = [0.0, 1.0, 0.0];
    let mech = vec![
        MechPart { name: "base".into(), island: 0, parent: None, pivot: [0.0, 0.1, 0.0], joint: ExpectedJoint::Root },
        MechPart { name: "turntable".into(), island: 1, parent: Some(0), pivot: [0.0, 0.20, 0.0], joint: ExpectedJoint::Hinge { axis: y } },
        MechPart { name: "tube".into(), island: 2, parent: Some(1), pivot: [0.0, 0.26, 0.0], joint: ExpectedJoint::Ball },
        MechPart { name: "rod".into(), island: 3, parent: Some(2), pivot: [0.0, 0.86, 0.0], joint: ExpectedJoint::Slider { axis: y } },
        MechPart { name: "gripper".into(), island: 4, parent: Some(3), pivot: [0.0, 1.20, 0.0], joint: ExpectedJoint::Ball },
    ];
    let joints = mech.iter().map(|m| (m.name.clone(), m.pivot)).collect();
    CorpusItem {
        name: "robot_arm".into(),
        scene,
        reference: ReferenceRig {
            joints,
            chains: vec![vec!["base".into(), "turntable".into(), "tube".into(), "rod".into(), "gripper".into()]],
            landmarks: vec![("gripper_tip".into(), [0.0, 1.30, 0.0])],
            symmetry: Some(X_PLANE),
            expected_kind: Some(ProposalKind::Rigid),
            size: 1.30,
            mechanical: mech,
        },
        notes: "Robot arm of 5 separate islands: base box, turntable disc (hinge Y), tube, piston rod nested in the tube (slider Y), gripper".into(),
    }
}

/// Island order: body, then wheels front-left, front-right, rear-left,
/// rear-right.
fn vehicle() -> CorpusItem {
    let mut b = MeshBuilder::new();
    b.cuboid([0.0, 0.45, 0.0], [0.5, 0.2, 1.0], 4);
    let x = [1.0, 0.0, 0.0];
    let mut mech = vec![MechPart { name: "body".into(), island: 0, parent: None, pivot: [0.0, 0.45, 0.0], joint: ExpectedJoint::Root }];
    let wheels = [("wheel_fl", 0.5, -0.65), ("wheel_fr", -0.5, -0.65), ("wheel_rl", 0.5, 0.65), ("wheel_rr", -0.5, 0.65)];
    for (i, (name, side, z)) in wheels.iter().enumerate() {
        let s = f64::signum(*side);
        // Inner face flush with the body side, 0.16 wide.
        b.cylinder([*side, 0.3, *z], [side + s * 0.16, 0.3, *z], 0.3, 24, 1);
        mech.push(MechPart { name: (*name).into(), island: i + 1, parent: Some(0), pivot: [*side, 0.3, *z], joint: ExpectedJoint::Hinge { axis: x } });
    }
    let mut scene = IrScene::default();
    scene.meshes.push(b.into_mesh(CORPUS_MESH, "vehicle"));
    let joints = mech.iter().map(|m| (m.name.clone(), m.pivot)).collect();
    let chains = mech[1..].iter().map(|m| vec!["body".to_string(), m.name.clone()]).collect();
    CorpusItem {
        name: "vehicle".into(),
        scene,
        reference: ReferenceRig {
            joints,
            chains,
            landmarks: Vec::new(),
            symmetry: Some(X_PLANE),
            expected_kind: Some(ProposalKind::Rigid),
            size: 2.0,
            mechanical: mech,
        },
        notes: "Box body with four wheel islands touching its sides; wheels hinge about the lateral (X) axle".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_skinning::topology::{Topology, default_weld_eps};

    fn topo(item: &CorpusItem) -> Topology {
        let m = &item.scene.meshes[0];
        Topology::new(&m.positions, &m.indices, default_weld_eps(&m.positions))
    }

    #[test]
    fn every_item_is_clean_and_one_island_per_part() {
        for res in [16.0, 32.0] {
            let items = corpus(&CorpusSettings { resolution: res });
            assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), NAMES);
            for item in &items {
                let t = topo(item);
                assert!(t.stats.is_clean(), "{} at {res}: {:?}", item.name, t.stats);
                let parts = item.reference.mechanical.len().max(1);
                assert_eq!(t.island_count, parts, "{} at {res}", item.name);
                assert!(item.reference.joints.iter().all(|(_, p)| p.iter().all(|x| x.is_finite())));
            }
        }
    }

    #[test]
    fn reference_rigs_are_consistent() {
        for item in corpus(&CorpusSettings { resolution: 16.0 }) {
            let r = &item.reference;
            for chain in &r.chains {
                for n in chain {
                    assert!(r.joint(n).is_some(), "{}: chain joint {n} is undefined", item.name);
                }
            }
            for m in &r.mechanical {
                assert!(m.parent.is_none_or(|p| p < r.mechanical.len()), "{}", item.name);
            }
            assert!(r.size > 0.0);
        }
        assert!(item("nope", &CorpusSettings::default()).is_none());
        assert_eq!(item("blob", &CorpusSettings::default()).unwrap().reference.expected_kind, None);
    }

    #[test]
    fn corpus_is_deterministic() {
        let s = CorpusSettings { resolution: 16.0 };
        assert_eq!(corpus(&s), corpus(&s));
    }
}
