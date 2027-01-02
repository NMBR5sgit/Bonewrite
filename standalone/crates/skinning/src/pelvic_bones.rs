//! The pelvic opening driven by two bones the rigger drew (ADR-0090).
//!
//! ADR-0089 parts the opening with a blend shape per side. This replaces the
//! shapes with two bones placed by hand at the opening: each bone scales
//! along its local X (her left-right axis) about its head, so skin weighted
//! to it moves outward on both sides of the bone. The thighs drive the scale
//! with the same poses as the shapes (each thigh gives half, so one leg out
//! opens it half way and both legs fully).
//!
//! The weights come from the shapes' own moves: a vertex the shape moved by
//! `d` at lateral distance `x` from the nearer bone gets `w = d / (x (S-1))`
//! of that bone (capped), taken from its hips weight only. The bones hang
//! from the hips and skin exactly as the hips do at scale 1, so in any pose
//! nothing moves but the scaling. `S` is read from her own proportions: the median strong
//! wall vertex gets `target` of the bone.
//!
//! The bones keep their heads and directions (the rigger placed them); each
//! is rolled so its local X is her left, and a tail that leaves the body is
//! shortened to end inside it. A head drawn outside the skin, its bone
//! looking out into empty space, slides back along the bone to just inside.

use crate::pelvic::{PelvicOptions, SHAPES, add_pelvic_soft_tissue};
use crate::soft_tissue::body_frame;
use bw_ir::{AnimPath, AnimTarget, BoneKey, BoneScaleBinding, DriverPose, Influence, IrPoseDriver, IrScene, SkeletonId};
use bw_math::{Mat4, Trs, Vec3, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, scale, sub};

/// Names of the thigh drivers (left, right).
pub const DRIVERS: [&str; 2] = ["pelvic_bones_l", "pelvic_bones_r"];

#[derive(Debug, Clone, PartialEq)]
pub struct PelvicBonesOptions {
    /// The opening itself (how far, how wide a fade, the thigh poses).
    pub opening: PelvicOptions,
    /// The share of a bone the median strong wall vertex gets (or all its
    /// hips weight, when less); sets `S`.
    pub target: f32,
    /// No vertex gets more of a bone than this (near a bone's plane the
    /// exact share would grow without bound).
    pub cap: f32,
    /// A tail that leaves the body ends this fraction of the way from the
    /// head to the surface.
    pub inside: f64,
    /// A head outside the body (its bone looking out into empty space)
    /// slides back along the bone to the surface and this fraction of the
    /// body's thickness there past it.
    pub depth: f64,
    /// Influences a vertex may end with (or what it had, when more). 4 keeps
    /// engine profiles from trimming; on her file it costs a fifth of the
    /// opening (Overhead Squat 2.0 mm instead of 2.5).
    pub limit: usize,
}

impl Default for PelvicBonesOptions {
    fn default() -> Self {
        Self { opening: PelvicOptions::default(), target: 0.25, cap: 0.4, inside: 0.8, depth: 0.05, limit: 4 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PelvicBone {
    pub name: String,
    /// Vertices given some of it, over all meshes.
    pub vertices: usize,
    /// World length before and after (metres).
    pub length_before: f64,
    pub length_after: f64,
    /// How far its head slid back along the bone to get inside the body
    /// (metres; 0 when it was inside).
    pub head_moved: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PelvicBonesReport {
    /// The opening's wall vertices found.
    pub walls: usize,
    /// Local X scale at full opening.
    pub scale: f64,
    pub bones: [PelvicBone; 2],
    /// Thighs (left, right) whose drivers scale the bones.
    pub thighs: [String; 2],
    /// Bones besides the hips that moved as the hips and gave weight.
    pub donors: Vec<String>,
    /// Vertices the shapes moved that no bone can move outward (on the
    /// wrong side of both bones' planes, or with no hips weight to give).
    pub skipped: usize,
    /// Largest share of a bone given.
    pub max_weight: f32,
    /// Vertices left without a bone because their other bones already fill
    /// `limit` influences.
    pub limited: usize,
    /// ADR-0089 shapes removed (mesh count) and drivers removed.
    pub removed_shapes: usize,
    pub removed_drivers: Vec<String>,
    /// Clips whose morph weight channels lost the removed shapes' columns.
    pub narrowed_clips: Vec<String>,
}

/// Drop blend shapes named in `names` from every mesh, and their columns
/// from the clips' morph weight channels. Returns (meshes changed, clips
/// changed).
pub fn remove_shapes(scene: &mut IrScene, names: &[&str]) -> (usize, Vec<String>) {
    let mut meshes = 0;
    let mut clips: Vec<String> = Vec::new();
    for mi in 0..scene.meshes.len() {
        let keep: Vec<bool> = scene.meshes[mi].blend_shapes.iter().map(|b| !names.contains(&b.name.as_str())).collect();
        if keep.iter().all(|k| *k) {
            continue;
        }
        let old = keep.len();
        let mut it = keep.iter();
        scene.meshes[mi].blend_shapes.retain(|_| *it.next().expect("one per shape"));
        meshes += 1;
        let id = scene.meshes[mi].id;
        for clip in &mut scene.animations {
            let mut touched = false;
            for ch in clip.channels.iter_mut().filter(|c| c.target == AnimTarget::Morph { mesh: id } && c.path == AnimPath::Weights) {
                let keys = ch.times.len();
                if keys == 0 || ch.values.len() != keys * old {
                    continue;
                }
                ch.values = ch.values.chunks(old).flat_map(|k| k.iter().zip(&keep).filter(|(_, k)| **k).map(|(v, _)| *v)).collect();
                touched = true;
            }
            if touched && !clips.contains(&clip.name) {
                clips.push(clip.name.clone());
            }
        }
    }
    (meshes, clips)
}

fn col(m: &Mat4, c: usize) -> Vec3 {
    [m[4 * c], m[4 * c + 1], m[4 * c + 2]]
}

/// Distances along the ray `o + t d` (unit `d`) to every triangle it
/// crosses, over all of `plans` (a body split into several meshes is one
/// surface), nearest first.
fn ray_hits(o: Vec3, d: Vec3, plans: &[crate::bind::BindPlan]) -> Vec<f64> {
    let mut all: Vec<f64> = Vec::new();
    for p in plans {
        ray_into(o, d, &p.positions, &p.indices, &mut all);
    }
    all.sort_by(f64::total_cmp);
    all
}

fn ray_into(o: Vec3, d: Vec3, positions: &[[f32; 3]], indices: &[u32], out: &mut Vec<f64>) {
    for t in indices.chunks_exact(3) {
        let [a, b, c] = [t[0], t[1], t[2]].map(|i| crate::topology::to_f64(positions[i as usize]));
        let (e1, e2) = (sub(b, a), sub(c, a));
        let p = cross(d, e2);
        let det = dot(e1, p);
        if det.abs() < 1e-14 {
            continue;
        }
        let s = sub(o, a);
        let u = dot(s, p) / det;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        let q = cross(s, e1);
        let v = dot(d, q) / det;
        if v < 0.0 || u + v > 1.0 {
            continue;
        }
        let h = dot(e2, q) / det;
        if h > 1e-6 {
            out.push(h);
        }
    }
}

/// Per bone of skeleton `si`: true for `hips` and for the bones under it
/// whose skin matrix equals the hips' at rest on every mesh in `bound`, when
/// neither they nor a bone between them and the hips has a humanoid role
/// (a limb, which poses and retargeted clips turn), a clip key, a
/// constraint or a driven scale.

fn rigid_with(scene: &IrScene, si: usize, hips: usize, bound: &[usize]) -> Vec<bool> {
    let sk = &scene.skeletons[si];
    let moved = |i: usize| {
        let key = BoneKey { skeleton: sk.id, bone: sk.bones[i].id };
        scene.animations.iter().any(|c| c.channels.iter().any(|ch| ch.target == AnimTarget::Bone { skeleton: sk.id, bone_id: key.bone } && !ch.times.is_empty()))
            || scene.rig.constraints.iter().any(|c| c.owner == key)
            || scene.rig.pose_drivers.iter().any(|d| d.poses.iter().any(|p| p.bones.iter().any(|b| b.bone == key)))
    };
    let rest = sk.world_rest_matrices();
    let same = |i: usize| {
        bound.iter().all(|&mi| {
            let ibm = &scene.meshes[mi].skin.as_ref().expect("bound").inverse_bind_matrices;
            let (a, b) = (mat4_mul(&rest[i], &ibm[i]), mat4_mul(&rest[hips], &ibm[hips]));
            bw_math::mat4_max_abs_diff(&a, &b) < 1e-6
        })
    };
    let mut out = vec![false; sk.bones.len()];
    out[hips] = true;
    // Parents come before children.
    for i in 0..sk.bones.len() {
        if let Ok(p) = usize::try_from(sk.bones[i].parent_index)
            && p < i
            && out[p]
            && bw_rig_engine::humanoid_of(&sk.bones[i]).is_none()
            && !moved(i)
            && same(i)
        {
            out[i] = true;
        }
    }
    out
}

/// Distance from `p` to the segment `a`-`b`.
fn to_segment(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    let t = if l2 > 0.0 { (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
    length(sub(p, bw_math::add(a, scale(ab, t))))
}

fn invert3(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let mut x = bw_math::IDENTITY;
    for r in 0..3 {
        for c in 0..3 {
            x[c * 4 + r] = m[r][c];
        }
    }
    let inv = mat4_inverse(&x)?;
    Some([0, 1, 2].map(|r| [inv[r], inv[4 + r], inv[8 + r]]))
}

/// Make bones `bones` (ids, in skeleton `sk_id`) open the pelvic opening,
/// replacing the ADR-0089 shapes and drivers if the body has them. `Err`
/// leaves the scene unchanged: no such bones, the same bone twice, a bone
/// with children or one of the humanoid bones, drivers already added, or no
/// opening found.
pub fn drive_pelvic_bones(scene: &mut IrScene, sk_id: SkeletonId, bones: [u32; 2], opts: &PelvicBonesOptions) -> Result<PelvicBonesReport, String> {
    if bones[0] == bones[1] {
        return Err("pick two different bones".into());
    }
    if scene.rig.pose_drivers.iter().any(|d| DRIVERS.contains(&d.name.as_str())) {
        return Err("the pelvic bones are already driven".into());
    }
    let mut work = scene.clone();
    let sk = work.skeleton(sk_id).ok_or_else(|| format!("skeleton {sk_id} is missing"))?.clone();
    let idx: Vec<usize> = bones.iter().map(|&b| sk.index_of(b).ok_or_else(|| format!("bone {b} is missing"))).collect::<Result<_, _>>()?;
    let si = work.skeletons.iter().position(|s| s.id == sk_id).expect("found");

    // Without the shapes: they are replaced, and the opening is read afresh.
    let removed_drivers: Vec<String> = work.rig.pose_drivers.iter().filter(|d| SHAPES.contains(&d.name.as_str())).map(|d| d.name.clone()).collect();
    work.rig.pose_drivers.retain(|d| !SHAPES.contains(&d.name.as_str()));
    let (removed_shapes, narrowed_clips) = remove_shapes(&mut work, &SHAPES);

    let bf = body_frame(&work, sk_id)?;
    let hips = bf.hips;
    for &i in &idx {
        if sk.bones.iter().any(|b| b.parent_index == i as i32) {
            return Err(format!("bone '{}' has children; a scaled bone would scale them too", sk.bones[i].name));
        }
        if i == hips || [bf.upper_legs.0, bf.upper_legs.1, bf.lower_legs.0, bf.lower_legs.1].contains(&i) {
            return Err(format!("bone '{}' is one of the body's own bones", sk.bones[i].name));
        }
    }
    let mut shaped = work.clone();
    let rep = add_pelvic_soft_tissue(&mut shaped, sk_id, &opts.opening)?;
    let (_, _, left, _) = bf.axes();
    let bound: Vec<usize> = (0..work.meshes.len()).filter(|&i| work.meshes[i].skin.as_ref().is_some_and(|s| s.skeleton == sk_id)).collect();
    let plans: Vec<crate::bind::BindPlan> = bound.iter().map(|&mi| crate::plan_bind(&work, work.meshes[mi].id, sk_id).map_err(|e| format!("mesh {mi}: {}", e.message))).collect::<Result<_, _>>()?;

    // Place the bones: under the hips, heads and directions kept, local X
    // her left, bind = rest.
    let rest_w = sk.world_rest_matrices();
    let hips_rest = rest_w[hips];
    let hips_bind = bf.world[hips];
    let inv_hr = mat4_inverse(&hips_rest).ok_or("the hips' rest matrix is singular")?;
    let hb_cols = [0, 1, 2].map(|c| normalize(col(&hips_bind, c)).unwrap_or([0.0; 3]));
    let left_h = normalize(hb_cols.map(|c| dot(c, left))).ok_or("degenerate hips frame")?;
    let inv_hb = mat4_inverse(&hips_bind).ok_or("the hips' bind matrix is singular")?;
    let mut placed: Vec<(Mat4, f64, f64, f64)> = Vec::new(); // (local, length before, after, head moved)
    for &i in &idx {
        let b = &sk.bones[i];
        let w = rest_w[i];
        let local = mat4_mul(&inv_hr, &w);
        let y = normalize(col(&local, 1)).ok_or_else(|| format!("bone '{}' has no direction", b.name))?;
        let x = normalize(sub(left_h, scale(y, dot(left_h, y)))).ok_or_else(|| format!("bone '{}' points across her body; it cannot widen sideways", b.name))?;
        let z = cross(x, y);
        let t = col(&local, 3);
        let mut m: Mat4 = [x[0], x[1], x[2], 0.0, y[0], y[1], y[2], 0.0, z[0], z[1], z[2], 0.0, t[0], t[1], t[2], 1.0];
        let len = b.length * length(col(&w, 1));
        // In the bind frame, against her bind-pose surface. Crossing it an
        // even number of times ahead (none: looking out into empty space),
        // the head is outside: it slides back along the bone to just inside.
        let bw = mat4_mul(&hips_bind, &m);
        let (mut head, dir) = (col(&bw, 3), normalize(col(&bw, 1)).expect("unit"));
        let mut moved = 0.0;
        if ray_hits(head, dir, &plans).len() % 2 == 0 {
            let back = ray_hits(head, scale(dir, -1.0), &plans);
            if let Some(&entry) = back.first() {
                let thick = back.get(1).map_or(len, |&exit| exit - entry);
                moved = entry + opts.depth * thick;
                head = sub(head, scale(dir, moved));
                let tl = mat4_transform_point(&inv_hb, head);
                m[12..15].copy_from_slice(&tl);
            }
        }
        // The tail: ends inside.
        let hit = ray_hits(head, dir, &plans).first().copied().unwrap_or(f64::INFINITY);
        let after = if hit.is_finite() && hit * opts.inside < len { hit * opts.inside } else { len };
        placed.push((m, len, after, moved));
    }
    {
        let s = &mut work.skeletons[si];
        for (&i, (m, _, after, _)) in idx.iter().zip(&placed) {
            let (trs, _) = Trs::from_mat4(m);
            let b = &mut s.bones[i];
            b.parent_index = hips as i32;
            b.rest_local = Trs { s: [1.0; 3], ..trs };
            b.bind_local = b.rest_local;
            b.length = *after;
            b.roll = 0.0;
            b.deform = true;
        }
        s.recount_roots();
    }
    let linv: Vec<Mat4> = placed.iter().map(|(m, ..)| mat4_inverse(m).expect("orthonormal")).collect();
    for &mi in &bound {
        let skin = work.meshes[mi].skin.as_mut().expect("bound");
        if skin.inverse_bind_matrices.len() != sk.bones.len() {
            return Err(format!("mesh {mi}: {} inverse bind matrices for {} bones", skin.inverse_bind_matrices.len(), sk.bones.len()));
        }
        let ih = skin.inverse_bind_matrices[hips];
        for (&i, li) in idx.iter().zip(&linv) {
            skin.inverse_bind_matrices[i] = mat4_mul(li, &ih);
        }
    }

    // The bones in the bind frame: head, tail, lateral axis.
    let frames: Vec<(Vec3, Vec3, Vec3)> = placed
        .iter()
        .map(|(m, _, after, _)| {
            let bw = mat4_mul(&hips_bind, m);
            (col(&bw, 3), mat4_transform_point(&bw, [0.0, *after, 0.0]), normalize(col(&bw, 0)).expect("unit"))
        })
        .collect();

    // Bones that move exactly as the hips do: the hips, and bones under
    // them that skin as the hips at rest, with no humanoid role, clip key or
    // constraint on them or on a bone between them and the hips (her
    // hip-socket bones).
    // Weight taken from these leaves every pose as it was.
    let mut donors = rigid_with(&work, si, hips, &bound);
    for &i in &idx {
        donors[i] = false;
    }
    let donor_names: Vec<String> = (0..sk.bones.len()).filter(|&i| donors[i] && i != hips).map(|i| sk.bones[i].name.clone()).collect();

    // Each vertex's wanted outward move (bind frame, from the shapes) and
    // its nearer bone that can give it.
    struct Want {
        mi: usize,
        vi: usize,
        bone: usize,
        ratio: f64,
        /// The vertex's weight on bones moving as the hips: all a bone may
        /// take (see below).
        hips: f32,
    }
    let mut wants: Vec<Want> = Vec::new();
    let mut skipped = 0usize;
    let mut strong: Vec<f64> = Vec::new();
    let max_d = rep.sides[0].max_delta.max(rep.sides[1].max_delta);
    for (pi, &mi) in bound.iter().enumerate() {
        let shapes: Vec<&bw_ir::IrBlendShape> = shaped.meshes[mi].blend_shapes.iter().filter(|b| SHAPES.contains(&b.name.as_str())).collect();
        if shapes.is_empty() {
            continue;
        }
        let to_bind = invert3(crate::pelvic::local_of_bind(&work.meshes[mi].positions, &plans[pi].positions).ok_or_else(|| format!("mesh {mi}: its bind frame is degenerate"))?).ok_or_else(|| format!("mesh {mi}: its bind frame is degenerate"))?;
        for vi in 0..work.meshes[mi].positions.len() {
            let dl = shapes.iter().fold([0.0f64; 3], |a, s| bw_math::add(a, crate::topology::to_f64(s.position_deltas[vi])));
            if length(dl) < 1e-9 {
                continue;
            }
            let d = to_bind.map(|r| dot(r, dl));
            let along = dot(d, left);
            let p = crate::topology::to_f64(plans[pi].positions[vi]);
            let hw: f32 = work.meshes[mi].skin.as_ref().expect("bound").influences_per_vertex[vi].iter().filter(|x| donors.get(x.bone_index as usize).copied().unwrap_or(false)).map(|x| x.weight).sum();
            if hw <= 0.0 {
                skipped += 1;
                continue;
            }
            let best = frames
                .iter()
                .enumerate()
                .filter_map(|(k, (h, t, x))| {
                    let xk = dot(sub(p, *h), *x);
                    let want = along * dot(*x, left);
                    (xk.abs() > 1e-9 && want / xk > 0.0).then(|| (to_segment(p, *h, *t), k, want / xk))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            match best {
                Some((_, k, ratio)) => {
                    if length(d) > 0.5 * max_d {
                        strong.push(ratio / f64::from(hw.min(opts.target)));
                    }
                    wants.push(Want { mi, vi, bone: k, ratio, hips: hw });
                }
                None => skipped += 1,
            }
        }
    }
    if strong.is_empty() {
        return Err("neither bone can move the opening's walls outward; place them between the walls".into());
    }
    strong.sort_by(f64::total_cmp);
    // The median strong vertex gets what it needs with `target` of the bone,
    // or all its hips weight when it has less.
    let s_full = 1.0 + strong[strong.len() / 2];
    let mut counts = [0usize; 2];
    let mut max_weight = 0f32;
    let mut limited = 0usize;
    for wt in &wants {
        let w = ((wt.ratio / (s_full - 1.0)) as f32).min(opts.cap).min(wt.hips);
        if w < 1e-4 {
            continue;
        }
        let skin = work.meshes[wt.mi].skin.as_mut().expect("bound");
        let v = &mut skin.influences_per_vertex[wt.vi];
        let bi = idx[wt.bone] as u32;
        let is_donor = |x: &Influence| donors.get(x.bone_index as usize).copied().unwrap_or(false);
        // Over 4 influences an engine profile trims the smallest, at one
        // vertex and not its neighbour (the soft tissue's 11x tear). The
        // donors move as one, so they take one slot (below); a vertex whose
        // other bones already fill the limit is left as it is.
        let others = v.iter().filter(|x| x.weight > 0.0 && !is_donor(x) && x.bone_index != bi).count();
        if others + 2 > opts.limit.max(v.iter().filter(|x| x.weight > 0.0).count()) {
            limited += 1;
            continue;
        }
        // Only from bones moving as the hips, in proportion: the bone hangs
        // from the hips and skins as they do at scale 1, so no pose moves the
        // vertex but the scaling. Taking it from the thighs too pulled the
        // walls toward the pelvis and tore them at each bone's plane (her
        // file: 43,793 to 165,272 edges stretched over 2x, worst 152x).
        let keep = 1.0 - w / wt.hips;
        for x in v.iter_mut().filter(|x| donors.get(x.bone_index as usize).copied().unwrap_or(false)) {
            x.weight *= keep;
        }
        v.retain(|x| x.weight > 1e-7);
        // The donors move as one: their weights merge onto the largest one
        // without changing any pose.
        if v.len() + usize::from(!v.iter().any(|x| x.bone_index == bi)) > 4 && v.iter().filter(|x| is_donor(x)).count() > 1 {
            let total: f32 = v.iter().filter(|x| is_donor(x)).map(|x| x.weight).sum();
            let main = v.iter().filter(|x| is_donor(x)).max_by(|a, b| a.weight.total_cmp(&b.weight)).expect("two").bone_index;
            v.retain(|x| !is_donor(x) || x.bone_index == main);
            v.iter_mut().find(|x| x.bone_index == main).expect("kept").weight = total;
        }
        match v.iter_mut().find(|x| x.bone_index == bi) {
            Some(x) => x.weight += w,
            None => v.push(Influence { bone_index: bi, weight: w }),
        }

        counts[wt.bone] += 1;
        max_weight = max_weight.max(w);
    }

    // Drivers: the shapes' thigh poses, each thigh half of both bones.
    let mut next_id = work.rig.pose_drivers.iter().map(|d| d.id + 1).max().unwrap_or(0);
    let mut thighs: Vec<String> = Vec::new();
    for (k, name) in SHAPES.iter().enumerate() {
        let src = shaped.rig.pose_drivers.iter().find(|d| d.name == *name).ok_or("the opening's drivers are missing")?;
        let poses = src
            .poses
            .iter()
            .map(|p| {
                let wgt = p.morphs.first().map_or(0.0, |m| m.weight);
                let bones = bones.iter().map(|&b| BoneScaleBinding { bone: BoneKey { skeleton: sk_id, bone: b }, scale: [s_full, 1.0, 1.0], weight: 0.5 * wgt }).collect();
                DriverPose { rotation: p.rotation, morphs: Vec::new(), bones }
            })
            .collect();
        thighs.push(sk.bones.iter().find(|b| b.id == src.bone.bone).map_or_else(String::new, |b| b.name.clone()));
        work.rig.pose_drivers.push(IrPoseDriver { id: next_id, name: DRIVERS[k].to_string(), bone: src.bone, enabled: true, mode: src.mode, radius: src.radius, poses });
        next_id += 1;
    }
    let bone_rep = |k: usize| PelvicBone { name: sk.bones[idx[k]].name.clone(), vertices: counts[k], length_before: placed[k].1, length_after: placed[k].2, head_moved: placed[k].3 };
    let report = PelvicBonesReport {
        walls: rep.walls,
        scale: s_full,
        bones: [bone_rep(0), bone_rep(1)],
        thighs: [thighs[0].clone(), thighs[1].clone()],
        donors: donor_names,
        skipped,
        max_weight,
        limited,
        removed_shapes,
        removed_drivers,
        narrowed_clips,
    };
    *scene = work;
    Ok(report)
}
