//! Pelvic soft tissue: the opening between the legs parts a little when the
//! thighs spread (ADR-0089).
//!
//! On a body whose legs close at the midline, the weights of the opening's
//! walls are split between the two thighs (the owner's model: each wall
//! about half its own thigh, half the other), so when the legs spread both
//! walls follow the average of the thighs and the opening stays shut.
//!
//! Each side gets a blend shape that moves that side's walls, and the skin
//! around them, outward, fading to nothing over a fraction of the hip width.
//! The shape is applied before skinning, so the weights, and how the skin
//! follows the legs, do not change. A pose driver (ADR-0078) on each thigh
//! sets its side's weight from where the thigh points relative to the pelvis:
//! 0 with the legs together or walking, full when spread to the side or in a
//! squat with the knees out. Exports bake the weights to morph keys.
//!
//! Poses are given as thigh directions relative to the pelvis, not as
//! rotations from the bind pose: the owner's bind pose has the right thigh
//! turned 14 degrees in and back and the left straight down, and from the
//! bind pose the same spread would have opened one side long before the
//! other.
//!
//! Everything is measured relative to her own hip width: no absolute
//! distances.

use crate::soft_tissue::{BodyFrame, body_frame};
use bw_ir::{AnimPath, AnimTarget, BoneKey, DriverPose, Influence, IrBlendShape, IrPoseDriver, IrScene, MorphBinding, PoseDriverMode, SkeletonId};
use bw_math::{Mat4, Quat, Vec3, add, cross, dot, length, mat4_inverse, normalize, scale, sub};

/// Name of each side's blend shape (left, right) and of its pose driver.
pub const SHAPES: [&str; 2] = ["pelvic_open_l", "pelvic_open_r"];

#[derive(Debug, Clone, PartialEq)]
pub struct PelvicOptions {
    /// How far each side moves out at full weight, as a fraction of her hip
    /// half-width (the distance from the midline to a hip joint). 0.03 is
    /// about 2.5 mm a side on the owner's model, a gap of about 5 mm.
    pub opening: f64,
    /// How far the shape fades out around the walls, as a fraction of the
    /// hip half-width.
    pub reach: f64,
    /// Driver poses: (degrees out to the side, degrees forward, weight).
    /// 0, 0 is the thigh straight down, in line with the trunk; out is the
    /// angle of the knee from her sagittal plane, forward the angle within
    /// that plane.
    pub poses: Vec<(f64, f64, f32)>,
}

/// Legs together, walking and kicking: shut. Spread to the side: open from
/// about 15 degrees, full at 45. Sitting: a little; a squat with the knees
/// out: nearly full.
pub const POSES: [(f64, f64, f32); 11] = [
    (0.0, 0.0, 0.0),
    (-15.0, 0.0, 0.0),
    (10.0, 0.0, 0.0),
    (25.0, 0.0, 0.6),
    (45.0, 0.0, 1.0),
    (70.0, 0.0, 1.0),
    (0.0, 45.0, 0.0),
    (0.0, -25.0, 0.0),
    (20.0, 45.0, 0.5),
    (0.0, 90.0, 0.25),
    (30.0, 90.0, 0.9),
];

impl Default for PelvicOptions {
    fn default() -> Self {
        Self { opening: 0.03, reach: 0.3, poses: POSES.to_vec() }
    }
}

/// One side's shape and driver.
#[derive(Debug, Clone, PartialEq)]
pub struct PelvicSide {
    pub shape: String,
    /// The thigh whose direction drives it.
    pub thigh: String,
    /// `Swing` when the thigh bone runs along its local +Y or -Y (a twist of the
    /// thigh then does not count), else `Rotation`.
    pub mode: PoseDriverMode,
    /// Vertices the shape moves, over all meshes, and how many meshes.
    pub vertices: usize,
    pub meshes: usize,
    /// Largest move, metres.
    pub max_delta: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PelvicReport {
    /// The opening's wall vertices found (both sides).
    pub walls: usize,
    /// The opening's extent in her body frame (metres from the hips joint):
    /// heights (bottom, top), depths (back, front) and the walls' half-width.
    pub heights: (f64, f64),
    pub depths: (f64, f64),
    pub half_width: f64,
    /// Left, right.
    pub sides: [PelvicSide; 2],
    /// Clips whose morph weight channels were widened with zeros for the
    /// new shapes.
    pub widened_clips: Vec<String>,
}

fn smoothstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

/// The shortest rotation taking unit `a` to unit `b`, `[x, y, z, w]`.
fn from_to(a: Vec3, b: Vec3) -> Quat {
    let c = dot(a, b);
    if c < -1.0 + 1e-9 {
        // Opposite: half a turn about any axis square to `a`.
        let t = if a[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        let ax = normalize(cross(a, t)).unwrap_or([0.0, 0.0, 1.0]);
        return [ax[0], ax[1], ax[2], 0.0];
    }
    let x = cross(a, b);
    let q = [x[0], x[1], x[2], 1.0 + c];
    let n = (q.iter().map(|v| v * v).sum::<f64>()).sqrt();
    q.map(|v| v / n)
}

/// `q` (a rotation in world axes) seen in the axes of a bone whose world
/// rotation is `r` (columns of `m`): `r⁻¹ q r`.
fn to_local(m: &Mat4, q: Quat) -> Quat {
    let axis = [q[0], q[1], q[2]];
    let cols = [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]].map(|c| normalize(c).unwrap_or([0.0; 3]));
    let a = [dot(cols[0], axis), dot(cols[1], axis), dot(cols[2], axis)];
    [a[0], a[1], a[2], q[3]]
}

/// Add the opening's blend shapes and pose drivers to the meshes skinned to
/// skeleton `sk_id`. `Err` when the skeleton lacks the humanoid bones, a
/// mesh already has the shapes, or no opening is found between the legs.
pub fn add_pelvic_soft_tissue(scene: &mut IrScene, sk_id: SkeletonId, opts: &PelvicOptions) -> Result<PelvicReport, String> {
    let sk = scene.skeleton(sk_id).ok_or_else(|| format!("skeleton {sk_id} is missing"))?.clone();
    let nb = sk.bones.len();
    let bound: Vec<usize> = (0..scene.meshes.len()).filter(|&i| scene.meshes[i].skin.as_ref().is_some_and(|s| s.skeleton == sk_id)).collect();
    if bound.is_empty() {
        return Err("no mesh is bound to the skeleton".into());
    }
    if bound.iter().any(|&i| scene.meshes[i].blend_shapes.iter().any(|b| SHAPES.contains(&b.name.as_str()))) || scene.rig.pose_drivers.iter().any(|d| SHAPES.contains(&d.name.as_str())) {
        return Err("the body already has the pelvic opening".into());
    }
    let bf: BodyFrame = body_frame(scene, sk_id)?;
    let (_, up, left, fwd) = bf.axes();
    let world = &bf.world;
    let hd = |i: usize| head_of(&world[i]);
    let (ul, ur) = bf.upper_legs;
    let (ll, lr) = bf.lower_legs;
    let hip_w = dot(sub(hd(ul), hd(ur)), left).abs() * 0.5;
    if hip_w <= 0.0 {
        return Err("degenerate humanoid proportions".into());
    }
    let thigh_h = 0.5 * (bf.at(hd(ul)).1 + bf.at(hd(ur)).1);
    let limb = crate::transplant_bind::limb_pairs(&sk);
    let under = |i: usize, top: usize| {
        let mut j = i;
        loop {
            if j == top {
                return true;
            }
            match usize::try_from(sk.bones[j].parent_index) {
                Ok(p) if p < nb => j = p,
                _ => return false,
            }
        }
    };
    let leg_of: Vec<f64> = (0..nb).map(|i| if under(i, ul) { 1.0 } else if under(i, ur) { -1.0 } else { 0.0 }).collect();

    // Every bound vertex in the bind frame, with its weights and normal.
    struct V {
        c: (f64, f64, f64),
        n: Vec3,
        arm: f32,
        own: f64,
    }
    let mut verts: Vec<V> = Vec::new();
    // Bind frame -> mesh local, linear part, per mesh.
    let mut to_mesh: Vec<Option<[[f64; 3]; 3]>> = vec![None; scene.meshes.len()];
    for &mi in &bound {
        let m = &scene.meshes[mi];
        let skin = m.skin.as_ref().expect("bound");
        let plan = crate::plan_bind(scene, m.id, sk_id).map_err(|e| format!("mesh {mi}: {}", e.message))?;
        if plan.positions.len() != m.positions.len() || skin.influences_per_vertex.len() != m.positions.len() {
            return Err(format!("mesh {mi}: {} positions, {} bind positions, {} weighted vertices", m.positions.len(), plan.positions.len(), skin.influences_per_vertex.len()));
        }
        to_mesh[mi] = Some(local_of_bind(&m.positions, &plan.positions).ok_or_else(|| format!("mesh {mi}: its bind frame is degenerate"))?);
        // Without stored normals: area-weighted face normals, in the bind frame.
        let face_normals = (m.normals.len() != m.positions.len()).then(|| {
            let mut acc = vec![[0.0f64; 3]; plan.positions.len()];
            for t in plan.indices.chunks_exact(3) {
                let [a, b, c] = [t[0], t[1], t[2]].map(|x| crate::topology::to_f64(plan.positions[x as usize]));
                let fnrm = cross(sub(b, a), sub(c, a));
                for &x in t {
                    acc[x as usize] = add(acc[x as usize], fnrm);
                }
            }
            acc
        });
        for (i, p) in plan.positions.iter().enumerate() {
            let inf: &[Influence] = &skin.influences_per_vertex[i];
            let c = bf.at(crate::topology::to_f64(*p));
            let s = if c.0 >= 0.0 { 1.0 } else { -1.0 };
            let n = match &face_normals {
                Some(acc) => normalize(acc[i]).unwrap_or([0.0; 3]),
                None => {
                    // Normals go by the inverse transpose: Aᵀ⁻¹ = (A⁻¹)ᵀ.
                    let nl = crate::topology::to_f64(m.normals[i]);
                    let tm = to_mesh[mi].expect("just set");
                    normalize([0, 1, 2].map(|c| (0..3).map(|r| tm[r][c] * nl[r]).sum::<f64>())).unwrap_or([0.0; 3])
                }
            };
            let arm = inf.iter().filter(|x| limb.get(x.bone_index as usize).copied().flatten() == Some(1)).map(|x| x.weight).sum();
            let own = inf.iter().filter(|x| leg_of.get(x.bone_index as usize).copied().unwrap_or(0.0) == s).map(|x| x.weight as f64).sum();
            verts.push(V { c, n, arm, own });
        }
    }

    // The walls: skin close to the midline, below the hip joints and no
    // further back than just behind them, facing the midline, that is not
    // thigh skin (the inner thighs touch at the midline too, but carry 0.7
    // and more of their own leg; the opening's walls about half). Behind is
    // the buttock cleft, which must not move.
    let walls: Vec<usize> = (0..verts.len())
        .filter(|&i| {
            let v = &verts[i];
            let (u, h, f) = v.c;
            let s = if u >= 0.0 { 1.0 } else { -1.0 };
            u.abs() <= 0.1 * hip_w
                && (thigh_h - 1.3 * hip_w..=thigh_h - 0.2 * hip_w).contains(&h)
                && (-0.25 * hip_w..=hip_w).contains(&f)
                && dot(v.n, left) * s < -0.5
                && v.own < 0.65
                && v.arm < 0.5
        })
        .collect();
    let min_walls = 12;
    let per_side = |s: f64| walls.iter().filter(|&&i| verts[i].c.0 * s > 0.0).count();
    if walls.len() < min_walls || per_side(1.0) < min_walls / 2 || per_side(-1.0) < min_walls / 2 {
        return Err(format!("no opening found between the legs ({} wall vertices)", walls.len()));
    }
    let fold = |init: f64, g: &dyn Fn(f64, (f64, f64, f64)) -> f64| walls.iter().fold(init, |a, &i| g(a, verts[i].c));
    let (h_bot, h_top) = (fold(f64::MAX, &|a, c| a.min(c.1)), fold(f64::MIN, &|a, c| a.max(c.1)));
    let (f_back, f_front) = (fold(f64::MAX, &|a, c| a.min(c.2)), fold(f64::MIN, &|a, c| a.max(c.2)));
    let u_w = fold(0.0, &|a, c| a.max(c.0.abs())).max(0.02 * hip_w);

    // The shapes: each side's walls move out by `opening`, fading over
    // `reach` across and along the body; nothing crosses the midline (the
    // opening's floor stays, and is what shows when the sides part) and the
    // thighs' own skin stays.
    let reach = opts.reach * hip_w;
    let m_out = opts.opening * hip_w;
    let falloff = |v: &V, s: f64| -> f64 {
        let (u, h, f) = v.c;
        let a = u * s;
        if a <= 0.0 || v.arm >= 0.5 {
            return 0.0;
        }
        let lat = smoothstep(0.0, 0.5 * u_w, a) * (1.0 - smoothstep(u_w, u_w + reach, a));
        let dh = (h_bot - h).max(h - h_top).max(0.0);
        let df = (f_back - f).max(f - f_front).max(0.0);
        let along = 1.0 - smoothstep(0.0, reach, (dh * dh + df * df).sqrt());
        let thigh = 1.0 - smoothstep(0.65, 0.85, v.own);
        lat * along * thigh
    };
    let mut deltas: Vec<[Vec<[f32; 3]>; 2]> = scene.meshes.iter().map(|m| [vec![[0.0f32; 3]; m.positions.len()], vec![[0.0f32; 3]; m.positions.len()]]).collect();
    let mut counts = [0usize; 2];
    let mut meshes_of = [std::collections::BTreeSet::new(), std::collections::BTreeSet::new()];
    let mut max_d = [0.0f64; 2];
    let mut start = 0usize;
    for &mi in &bound {
        let n = scene.meshes[mi].positions.len();
        let tm = to_mesh[mi].expect("bound");
        for i in 0..n {
            let v = &verts[start + i];
            for (k, s) in [(0usize, 1.0f64), (1, -1.0)] {
                let phi = falloff(v, s);
                if phi < 1e-4 {
                    continue;
                }
                let d = scale(left, s * m_out * phi);
                let dl = [dot(tm[0], d), dot(tm[1], d), dot(tm[2], d)];
                deltas[mi][k][i] = dl.map(|x| x as f32);
                counts[k] += 1;
                meshes_of[k].insert(mi);
                max_d[k] = max_d[k].max(length(d));
            }
        }
        start += n;
    }

    // Pose drivers: each pose is a thigh direction relative to the pelvis;
    // its rotation is the shortest turn from the thigh's bind direction,
    // seen in the thigh's own axes.
    let mut sides: Vec<PelvicSide> = Vec::new();
    let mut next_id = scene.rig.pose_drivers.iter().map(|d| d.id + 1).max().unwrap_or(0);
    let mut drivers = Vec::new();
    for (k, (thigh, knee, s)) in [(ul, ll, 1.0f64), (ur, lr, -1.0)].into_iter().enumerate() {
        let rest_dir = normalize(sub(hd(knee), hd(thigh))).ok_or("a thigh has no length")?;
        let y = normalize([world[thigh][4], world[thigh][5], world[thigh][6]]).unwrap_or([0.0, 1.0, 0.0]);
        // Twist about the bone is the same along +Y or -Y.
        let mode = if dot(y, rest_dir).abs() > 0.95 { PoseDriverMode::Swing } else { PoseDriverMode::Rotation };
        let outputs: Vec<usize> = meshes_of[k].iter().copied().collect();
        let poses: Vec<DriverPose> = opts
            .poses
            .iter()
            .map(|&(out, fw, wgt)| {
                let (o, f) = (out.to_radians(), fw.to_radians());
                // Out: the angle from her sagittal plane; forward: the angle
                // within it from straight down. A squat with the knees out is
                // then (30, 90), apart from sitting (0, 90).
                let dir = add(scale(left, s * o.sin()), scale(add(scale(up, -f.cos()), scale(fwd, f.sin())), o.cos()));
                let q = to_local(&world[thigh], from_to(rest_dir, dir));
                DriverPose { rotation: q, morphs: outputs.iter().map(|&mi| MorphBinding { mesh: scene.meshes[mi].id, shape: SHAPES[k].to_string(), weight: wgt }).collect(), bones: Vec::new() }
            })
            .collect();
        drivers.push(IrPoseDriver { id: next_id, name: SHAPES[k].to_string(), bone: BoneKey { skeleton: sk_id, bone: sk.bones[thigh].id }, enabled: true, mode, radius: None, poses });
        next_id += 1;
        sides.push(PelvicSide { shape: SHAPES[k].to_string(), thigh: sk.bones[thigh].name.clone(), mode, vertices: counts[k], meshes: outputs.len(), max_delta: max_d[k] });
    }

    // Write back: shapes on the meshes that move, morph channels widened,
    // drivers.
    let mut widened = Vec::new();
    for &mi in &bound {
        let mut added = 0usize;
        let old = scene.meshes[mi].blend_shapes.len();
        for k in 0..2 {
            if meshes_of[k].contains(&mi) {
                let d = std::mem::take(&mut deltas[mi][k]);
                scene.meshes[mi].blend_shapes.push(IrBlendShape { name: SHAPES[k].to_string(), position_deltas: d, normal_deltas: None, default_weight: 0.0 });
                added += 1;
            }
        }
        if added == 0 {
            continue;
        }
        let id = scene.meshes[mi].id;
        for clip in &mut scene.animations {
            let mut touched = false;
            for ch in clip.channels.iter_mut().filter(|c| c.target == AnimTarget::Morph { mesh: id } && c.path == AnimPath::Weights) {
                let keys = ch.times.len();
                if keys == 0 || ch.values.len() != keys * old {
                    continue;
                }
                let mut v = Vec::with_capacity(keys * (old + added));
                for key in ch.values.chunks(old.max(1)).take(keys) {
                    v.extend_from_slice(if old == 0 { &[] } else { key });
                    v.extend(std::iter::repeat_n(0.0, added));
                }
                ch.values = v;
                touched = true;
            }
            if touched && !widened.contains(&clip.name) {
                widened.push(clip.name.clone());
            }
        }
    }
    scene.rig.pose_drivers.extend(drivers);
    Ok(PelvicReport { walls: walls.len(), heights: (h_bot, h_top), depths: (f_back, f_front), half_width: u_w, sides: [sides[0].clone(), sides[1].clone()], widened_clips: widened })
}

/// The linear map from bind-frame offsets to mesh-local offsets, fitted on
/// the vertices (`bind[i] = A local[i] + b`; returns the rows of `A⁻¹`).
pub(crate) fn local_of_bind(local: &[[f32; 3]], bind: &[[f32; 3]]) -> Option<[[f64; 3]; 3]> {
    let n = local.len().min(bind.len());
    if n < 4 {
        return Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    }
    let mean = |p: &[[f32; 3]]| {
        let mut m = [0.0f64; 3];
        for x in &p[..n] {
            for k in 0..3 {
                m[k] += x[k] as f64;
            }
        }
        m.map(|v| v / n as f64)
    };
    let (ml, mb) = (mean(local), mean(bind));
    // S = Σ l lᵀ, C = Σ b lᵀ (centred); A = C S⁻¹, A⁻¹ = S C⁻¹.
    let (mut s, mut c) = ([0.0f64; 16], [0.0f64; 16]);
    s[15] = 1.0;
    c[15] = 1.0;
    for i in 0..n {
        let l = [local[i][0] as f64 - ml[0], local[i][1] as f64 - ml[1], local[i][2] as f64 - ml[2]];
        let b = [bind[i][0] as f64 - mb[0], bind[i][1] as f64 - mb[1], bind[i][2] as f64 - mb[2]];
        for r in 0..3 {
            for k in 0..3 {
                // Column-major: element (row r, col k) at k * 4 + r.
                s[k * 4 + r] += l[r] * l[k];
                c[k * 4 + r] += b[r] * l[k];
            }
        }
    }
    let inv = bw_math::mat4_mul(&s, &mat4_inverse(&c)?);
    Some([0, 1, 2].map(|r| [inv[r], inv[4 + r], inv[8 + r]]))
}
