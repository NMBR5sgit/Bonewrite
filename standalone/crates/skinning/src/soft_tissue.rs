//! Soft-tissue jiggle bones for a bound humanoid (ADR-0082).
//!
//! A skeleton moves skin rigidly with the bones; breasts, buttocks and a
//! belly also lag, overshoot and settle when the body accelerates. Each soft
//! mass gets a short bone inside it with a `spring` constraint (ADR-0078),
//! child of the trunk bone that carries the skin there, and a smooth share of
//! that skin's trunk weight. The spring is simulated by `bw_dynamics` and
//! baked to keys on export, so any player shows the motion.
//!
//! Everything is measured on the mesh relative to her own proportions
//! (trunk height, hip and shoulder width, leg length): no absolute
//! distances. Only trunk core weight is handed over: the limbs (squats,
//! raised arms) and the muscle helpers keep theirs, so the skin still
//! follows the thigh and the pectoral as before.

use crate::ops;
use bw_ir::{BoneKey, BoneSide, ConstraintKind, Influence, IrBone, IrConstraint, IrScene, SkeletonId};
use bw_math::{Mat4, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, normalize, scale, sub};

/// One soft mass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftPart {
    /// Highest share of a vertex's trunk weight the jiggle bone takes (at
    /// the apex; fading to 0 at the rim and at the bone's head).
    pub strength: f32,
    /// Spring settings (mass 1 kg: ω = √stiffness rad/s).
    pub stiffness: f64,
    pub damping: f64,
    /// Radians the bone may swing from where the animation puts it.
    pub rotation_limit: f64,
    /// The falloff radius across the body (sideways), over the mass's
    /// measured outline. Wider spreads the same motion over more skin: how
    /// sharply it fades, not how far it moves, creases her scanned skin at
    /// the rim. Only the sideways radius is scaled: widening the vertical one
    /// too moved the fold of her bikini band and creased the top of the
    /// cleft even at 9 degrees (run 18).
    pub reach: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftTissueOptions {
    pub breasts: Option<SoftPart>,
    pub glutes: Option<SoftPart>,
    pub belly: Option<SoftPart>,
}

/// About 4.5 bounces a second (ω 28), ζ 0.3. Well above the 2 Hz a
/// jumping jack drives at: at 2.6 Hz (k 260, ζ 0.2) her breasts resonated
/// and sat on the rotation limit most of the clip (run 18), which moves
/// them as stiffly as no spring. The limit is only a backstop.
pub const BREAST: SoftPart = SoftPart { strength: 0.85, stiffness: 800.0, damping: 0.3, rotation_limit: 0.5, reach: 1.0 };
/// About 4.2 a second, ζ 0.3, all of the trunk's share in its core. At
/// 5.5 Hz and 0.7 her buttocks moved 1 cm, too little to see (run 18). The
/// thighs' share of that skin stays on the thighs, so it follows the leg.
pub const GLUTE: SoftPart = SoftPart { strength: 1.0, stiffness: 1300.0, damping: 0.3, rotation_limit: 0.5, reach: 1.5 };
/// About 4.2 a second, ζ 0.35. At half strength (5 Hz) the belly moved
/// under 1 cm and too few vertices to see. A wider reach (1.4) or a
/// stiffer spring (k 2000, 10.6 degrees) did not remove the faint lighter
/// patches her upper belly shows mid-swing, so the reach stays 1.0.
pub const BELLY: SoftPart = SoftPart { strength: 0.8, stiffness: 1400.0, damping: 0.35, rotation_limit: 0.4, reach: 1.0 };

impl Default for SoftTissueOptions {
    fn default() -> Self {
        Self { breasts: Some(BREAST), glutes: Some(GLUTE), belly: Some(BELLY) }
    }
}

/// Tag on every bone [`add_soft_tissue`] creates (and on its spring).
pub const SOFT_TISSUE_TAG: &str = "soft_tissue";

#[derive(Debug, Clone, PartialEq)]
pub struct SoftBone {
    pub name: String,
    pub parent: String,
    /// Head and tail in the bind frame (the meshes' frame).
    pub head: Vec3,
    pub tail: Vec3,
    /// Lateral and vertical radius of the weight falloff around the apex.
    pub radius: (f64, f64),
    /// Vertices given any weight.
    pub vertices: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SoftTissueReport {
    pub bones: Vec<SoftBone>,
}

/// Her body frame from the humanoid bones: origin at the hips joint, `up`
/// toward the neck, `left` toward her left hip, `fwd` the way she faces.
#[derive(Debug, Clone, Copy)]
struct Frame {
    o: Vec3,
    up: Vec3,
    left: Vec3,
    fwd: Vec3,
}

impl Frame {
    fn at(&self, p: Vec3) -> (f64, f64, f64) {
        let d = sub(p, self.o);
        (dot(d, self.left), dot(d, self.up), dot(d, self.fwd))
    }
    fn point(&self, u: f64, h: f64, f: f64) -> Vec3 {
        add(self.o, add(scale(self.left, u), add(scale(self.up, h), scale(self.fwd, f))))
    }
}

fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn smoothstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A soft mass found on the mesh.
#[derive(Debug, Clone, Copy)]
struct Region {
    /// Apex (mean of the outermost vertices) in frame coordinates.
    apex: (f64, f64, f64),
    /// +1: bulges forward, -1: backward.
    dir: f64,
    /// Depth of the bone's head along `dir` (frame f).
    head_f: f64,
    /// Lateral and vertical radius of the falloff.
    ru: f64,
    rh: f64,
    /// +1 / -1: a left / right mass, fading out at her midline (the cleft's
    /// inner walls are a deep fold: moved, they broke through each other
    /// along her bikini line; run 18); 0 central.
    side: f64,
}

impl Region {
    /// 0..1: how much of the soft mass's motion `p` (frame coords) follows.
    fn falloff(&self, (u, h, f): (f64, f64, f64)) -> f64 {
        let q = (((u - self.apex.0) / self.ru).powi(2) + ((h - self.apex.1) / self.rh).powi(2)).sqrt();
        let depth = (self.apex.2 - self.head_f) * self.dir;
        // Full from halfway out: the outer skin and the clothing on it (a few
        // mm further out) take the same share. A gate rising all the way to
        // the apex gave a bikini 0.08-0.1 more than the skin under it, and
        // the skin came through when the mass swung (run 18).
        let g = if depth > 1e-9 { smoothstep(0.0, 0.5, (f - self.head_f) * self.dir / depth) } else { 0.0 };
        // A pair never meets: at the cleft and the cleavage both sides'
        // bones together with the trunk and both thighs overflowed the
        // 4-influence limit, which then dropped the pelvis at one vertex and
        // not its neighbour (run 18: an 11x stretch in the squat).
        let mid = if self.side != 0.0 { smoothstep(0.0, 0.35 * self.ru, u * self.side) } else { 1.0 };
        (1.0 - smoothstep(0.15, 1.0, q)) * g * mid
    }
}

/// The soft mass's own size: how far from the apex its skin stays out past
/// half its depth (the outline a mass makes against the trunk), outward
/// (`out` the sign of the outward lateral direction, 0 both ways) and
/// downward (the fold under it). Falls back to `fallback` when nothing is
/// found, and stays within 0.5..2 of it.
fn extent(fc: &[(f64, f64, f64)], body: &[bool], r: &Region, out: f64, fallback: (f64, f64)) -> (f64, f64) {
    let depth = (r.apex.2 - r.head_f) * r.dir;
    let thr = r.head_f + r.dir * 0.5 * depth;
    let band = 0.15 * depth;
    let (mut ru, mut rh) = (0.0f64, 0.0f64);
    for (c, _) in fc.iter().zip(body).filter(|(c, b)| **b && (c.2 - thr) * r.dir > 0.0) {
        let (du, dh) = (c.0 - r.apex.0, c.1 - r.apex.1);
        if dh.abs() < band && (out == 0.0 || du * out > 0.0) {
            ru = ru.max(du.abs());
        }
        if du.abs() < band && dh < 0.0 {
            rh = rh.max(-dh);
        }
    }
    let fit = |m: f64, f: f64| if m > 0.0 { (m * 1.3).clamp(0.5 * f, 2.0 * f) } else { f };
    (fit(ru, fallback.0), fit(rh, fallback.1))
}

/// Mean frame position of the `n` candidates furthest along `dir`.
fn apex(cands: &mut [(f64, f64, f64)], dir: f64, n: usize) -> Option<(f64, f64, f64)> {
    if cands.is_empty() {
        return None;
    }
    cands.sort_by(|a, b| (b.2 * dir).total_cmp(&(a.2 * dir)));
    let top = &cands[..n.min(cands.len())];
    let k = top.len() as f64;
    Some((top.iter().map(|c| c.0).sum::<f64>() / k, top.iter().map(|c| c.1).sum::<f64>() / k, top.iter().map(|c| c.2).sum::<f64>() / k))
}

/// Add breast, glute and belly jiggle bones (as `opts` asks) to skeleton
/// `sk_id` of a scene whose meshes are already skinned to it, with springs,
/// and hand each a smooth share of the trunk weight over its soft mass.
/// The bones go inside the body (between the skin's apex and the trunk's
/// bone), pointing out of the mass. `Err` when the skeleton lacks the
/// humanoid hips, neck, upper legs, lower legs or upper arms, or a mesh is
/// not skinned to it. Running it again replaces nothing: call it once.
pub fn add_soft_tissue(scene: &mut IrScene, sk_id: SkeletonId, opts: &SoftTissueOptions) -> Result<SoftTissueReport, String> {
    let sk = scene.skeleton(sk_id).ok_or_else(|| format!("skeleton {sk_id} is missing"))?.clone();
    if sk.bones.iter().any(|b| b.semantic_tags.iter().any(|t| t == SOFT_TISSUE_TAG)) {
        return Err("the skeleton already has soft-tissue bones".into());
    }
    let BodyFrame { frame: fr, world, hips, neck, upper_legs: (ul, ur), lower_legs: (ll, lr), upper_arms: (al, ar), .. } = body_frame(scene, sk_id)?;
    let hd = |i: usize| head_of(&world[i]);
    let o = fr.o;
    let trunk_h = dot(sub(hd(neck), o), fr.up);
    let hip_w = dot(sub(hd(ul), hd(ur)), fr.left).abs() * 0.5;
    let sh_w = dot(sub(hd(al), hd(ar)), fr.left).abs() * 0.5;
    let leg = 0.5 * (length(sub(hd(ll), hd(ul))) + length(sub(hd(lr), hd(ur))));
    let thigh_h = 0.5 * (fr.at(hd(ul)).1 + fr.at(hd(ur)).1);
    if trunk_h <= 0.0 || hip_w <= 0.0 || sh_w <= 0.0 || leg <= 0.0 {
        return Err("degenerate humanoid proportions".into());
    }
    add_soft_tissue_in(scene, sk_id, &sk, opts, fr, &world, hips, neck, (trunk_h, hip_w, sh_w, leg, thigh_h))
}

/// Her body frame and the humanoid bones it was read from.
#[derive(Debug, Clone)]
pub struct BodyFrame {
    frame: Frame,
    /// Bind-pose world matrix of every bone.
    pub world: Vec<Mat4>,
    pub hips: usize,
    pub neck: usize,
    pub upper_legs: (usize, usize),
    pub lower_legs: (usize, usize),
    pub upper_arms: (usize, usize),
}

impl BodyFrame {
    /// Origin (hips joint), up, left and forward, in the bind frame.
    pub fn axes(&self) -> (Vec3, Vec3, Vec3, Vec3) {
        (self.frame.o, self.frame.up, self.frame.left, self.frame.fwd)
    }
    /// `p` as (left, up, forward) from the hips joint.
    pub fn at(&self, p: Vec3) -> (f64, f64, f64) {
        self.frame.at(p)
    }
    pub fn point(&self, u: f64, h: f64, f: f64) -> Vec3 {
        self.frame.point(u, h, f)
    }
}

/// Read her body frame from the humanoid bones of skeleton `sk_id`: origin
/// at the hips joint, `up` toward the neck, `left` toward her left side,
/// `fwd` the way her planted foot points.
pub fn body_frame(scene: &IrScene, sk_id: SkeletonId) -> Result<BodyFrame, String> {
    let sk = scene.skeleton(sk_id).ok_or_else(|| format!("skeleton {sk_id} is missing"))?;
    let nb = sk.bones.len();
    let ibms = bw_rig_engine::rebind_ibms(scene, sk_id);
    let world: Vec<Mat4> = ibms.iter().map(|m| mat4_inverse(m).unwrap_or(bw_math::IDENTITY)).collect();
    let hum: Vec<Option<String>> = sk.bones.iter().map(bw_rig_engine::humanoid_of).collect();
    let find = |name: &str| hum.iter().position(|h| h.as_deref() == Some(name));
    let need = |name: &str| find(name).ok_or_else(|| format!("no humanoid {name} bone"));
    let (hips, neck) = (need("hips")?, need("neck")?);
    let (ul, ur, ll, lr, al, ar) = (need("leftUpperLeg")?, need("rightUpperLeg")?, need("leftLowerLeg")?, need("rightLowerLeg")?, need("leftUpperArm")?, need("rightUpperArm")?);
    let hd = |i: usize| head_of(&world[i]);
    let o = hd(hips);
    let up = normalize(sub(hd(neck), o)).ok_or("the neck sits on the hips")?;
    let side = sub(add(hd(ul), hd(al)), add(hd(ur), hd(ar)));
    let left = normalize(sub(side, scale(up, dot(side, up)))).ok_or("left and right coincide")?;
    let mut fwd = cross(left, up);
    // Face the way her feet point (toe tips ahead of the ankles), whatever
    // the side labels say. The tip, not the toe joint: in a high-heeled shoe
    // rigged ankle -> heel -> shoe tip the toe joint is the heel, behind the
    // ankle (owner's model, 1.12.10: her breast bones landed on her back and
    // the glute bones on her front). The tip is the toe's first child, else
    // its tail, as the retarget reads it. Horizontal means along the ground
    // (canonical +Y up), not across her trunk (hers leans back 9 degrees).
    // Of the feet whose tip points clearly along the ground, the planted one
    // (lowest tip) decides: her bind pose has the left leg bent back, its
    // shoe pointing down and back. With none, the toe joints.
    let ground = [0.0, 1.0, 0.0];
    let flat_of = |v: Vec3| sub(v, scale(ground, dot(v, ground)));
    let feet: Vec<(usize, usize)> = [("leftFoot", "leftToes"), ("rightFoot", "rightToes")].iter().filter_map(|(f, t)| Some((find(f)?, find(t)?))).collect();
    let planted = feet
        .iter()
        .filter_map(|&(f, t)| {
            let tip = match (0..nb).find(|&c| sk.bones[c].parent_index == t as i32) {
                Some(c) => hd(c),
                None => (sk.bones[t].length > 1e-9).then(|| bw_math::mat4_transform_point(&world[t], [0.0, sk.bones[t].length, 0.0]))?,
            };
            let v = sub(tip, hd(f));
            let h = flat_of(v);
            (length(h) > 0.3 * length(v)).then_some((tip[1], h))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    let ahead: f64 = match planted {
        Some((_, h)) => dot(h, fwd),
        None => feet.iter().map(|&(f, t)| dot(flat_of(sub(hd(t), hd(f))), fwd)).sum(),
    };
    if ahead < 0.0 {
        fwd = scale(fwd, -1.0);
    }
    Ok(BodyFrame { frame: Frame { o, up, left, fwd }, world, hips, neck, upper_legs: (ul, ur), lower_legs: (ll, lr), upper_arms: (al, ar) })
}

#[allow(clippy::too_many_arguments)]
fn add_soft_tissue_in(
    scene: &mut IrScene,
    sk_id: SkeletonId,
    sk: &bw_ir::IrSkeleton,
    opts: &SoftTissueOptions,
    fr: Frame,
    world: &[Mat4],
    hips: usize,
    neck: usize,
    (trunk_h, hip_w, sh_w, leg, thigh_h): (f64, f64, f64, f64, f64),
) -> Result<SoftTissueReport, String> {
    let nb = sk.bones.len();
    let hd = |i: usize| head_of(&world[i]);

    // Which bones may hand skin over: trunk core bones below the neck.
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
    let headish: Vec<bool> = (0..nb).map(|i| under(i, neck)).collect();
    // Ribs and the sternum ride their spine bone and carry no skin of their
    // own (`transplant_bind`): never a parent or a pool bone.
    let pool: Vec<bool> = (0..nb)
        .map(|i| sk.bones[i].deform && !crate::transplant_bind::is_helper(&sk.bones[i]) && !bw_rig_engine::ribcage::is_ribcage_bone(&sk.bones[i]) && limb[i].is_none() && !headish[i])
        .collect();

    // Every vertex, all meshes, in the bind frame, with its weights.
    let mut pos: Vec<Vec3> = Vec::new();
    let mut w: ops::Weights = Vec::new();
    let mut offsets = vec![0usize];
    for mi in 0..scene.meshes.len() {
        let skin = scene.meshes[mi].skin.as_ref().filter(|s| s.skeleton == sk_id).ok_or_else(|| format!("mesh {mi} is not skinned to skeleton {sk_id}"))?;
        let plan = crate::plan_bind(scene, scene.meshes[mi].id, sk_id).map_err(|e| format!("mesh {mi}: {}", e.message))?;
        if plan.positions.len() != skin.influences_per_vertex.len() {
            return Err(format!("mesh {mi}: {} positions but {} weighted vertices", plan.positions.len(), skin.influences_per_vertex.len()));
        }
        pos.extend(plan.positions.iter().map(|p| crate::topology::to_f64(*p)));
        w.extend(skin.influences_per_vertex.iter().cloned());
        offsets.push(pos.len());
    }
    let share = |v: &[Influence], m: &dyn Fn(usize) -> bool| v.iter().filter(|x| m(x.bone_index as usize)).map(|x| x.weight).sum::<f32>();
    let fc: Vec<(f64, f64, f64)> = pos.iter().map(|p| fr.at(*p)).collect();
    // Candidates for an apex: skin not mostly on an arm or the head (hair,
    // hands).
    let body: Vec<bool> = w.iter().map(|v| share(v, &|b| limb.get(b).copied().flatten() == Some(1) || headish.get(b).copied().unwrap_or(false)) < 0.5).collect();
    let n_top = (pos.len() / 20_000).clamp(3, 40);
    let pick = |ok: &dyn Fn((f64, f64, f64)) -> bool| -> Vec<(f64, f64, f64)> { fc.iter().zip(&body).filter(|(c, b)| **b && ok(**c)).map(|(c, _)| *c).collect() };
    // The trunk's depth at a height: the trunk bone nearest there.
    let spine_f = |h: f64| -> (usize, f64) {
        (0..nb)
            .filter(|&i| pool[i])
            .map(|i| (i, fr.at(hd(i))))
            .min_by(|a, b| (a.1.1 - h).abs().total_cmp(&(b.1.1 - h).abs()))
            .map_or((hips, 0.0), |(i, c)| (i, c.2))
    };

    struct Plan {
        name: String,
        side: BoneSide,
        part: SoftPart,
        region: Region,
    }
    let mut plans: Vec<Plan> = Vec::new();
    let region = |plans: &mut Vec<Plan>, name: &str, s: BoneSide, part: SoftPart, mut cands: Vec<(f64, f64, f64)>, dir: f64, out: f64, fallback: (f64, f64)| {
        let Some(a) = apex(&mut cands, dir, n_top) else { return };
        let (_, core_f) = spine_f(a.1);
        // Halfway between the skin's apex and the trunk's bone: inside the
        // mass, in front of (behind) the trunk's bone.
        let head_f = core_f + (a.2 - core_f) * 0.5;
        if (a.2 - head_f) * dir <= 0.0 {
            return;
        }
        let mut reg = Region { apex: a, dir, head_f, ru: fallback.0, rh: fallback.1, side: out };
        (reg.ru, reg.rh) = extent(&fc, &body, &reg, out, fallback);
        reg.ru *= part.reach;
        if name == "belly" {
            // The belly ends at the groin: its fold goes no lower than the
            // hip joints.
            reg.rh = reg.rh.min((a.1 - thigh_h).max(0.5 * fallback.1));
        }
        plans.push(Plan { name: name.to_string(), side: s, part, region: reg });
    };
    if let Some(p) = opts.breasts {
        for (s, sg, n) in [(BoneSide::Left, 1.0, "breast_l"), (BoneSide::Right, -1.0, "breast_r")] {
            let c = pick(&|(u, h, _)| (0.4 * trunk_h..=0.9 * trunk_h).contains(&h) && (0.2 * sh_w..=0.9 * sh_w).contains(&(u * sg)));
            region(&mut plans, n, s, p, c, 1.0, sg, (0.42 * sh_w, 0.42 * sh_w));
        }
    }
    if let Some(p) = opts.glutes {
        for (s, sg, n) in [(BoneSide::Left, 1.0, "glute_l"), (BoneSide::Right, -1.0, "glute_r")] {
            let c = pick(&|(u, h, _)| (thigh_h - 0.35 * leg..=thigh_h + 0.1 * trunk_h).contains(&h) && (0.1 * hip_w..=2.0 * hip_w).contains(&(u * sg)));
            region(&mut plans, n, s, p, c, -1.0, sg, (1.15 * hip_w, 1.3 * hip_w));
        }
    }
    if let Some(p) = opts.belly {
        let c = pick(&|(u, h, _)| (0.0..=0.35 * trunk_h).contains(&h) && u.abs() <= 0.5 * hip_w);
        region(&mut plans, "belly", BoneSide::None, p, c, 1.0, 0.0, (1.3 * hip_w, 1.6 * hip_w));
    }
    if plans.is_empty() {
        return Ok(SoftTissueReport::default());
    }

    // Bones: head inside the mass, pointing out of it, 80 % of the way to
    // the skin; child of the trunk bone carrying the skin at the apex.
    let first_id = sk.bones.iter().map(|b| b.id).max().map_or(0, |m| m + 1);
    let mut new_bones: Vec<(IrBone, Mat4)> = Vec::new();
    let mut report = SoftTissueReport::default();
    for (next_id, p) in (first_id..).zip(&plans) {
        let r = &p.region;
        let (parent, _) = spine_f(r.apex.1);
        let head = fr.point(r.apex.0, r.apex.1, r.head_f);
        let len = (r.apex.2 - r.head_f).abs() * 0.8;
        let y = scale(fr.fwd, r.dir);
        let x = fr.left;
        let z = cross(x, y);
        let wm: Mat4 = [x[0], x[1], x[2], 0.0, y[0], y[1], y[2], 0.0, z[0], z[1], z[2], 0.0, head[0], head[1], head[2], 1.0];
        let local = mat4_mul(&mat4_inverse(&world[parent]).ok_or("singular parent bone")?, &wm);
        let (trs, _) = Trs::from_mat4(&local);
        let mut b = IrBone::new(next_id, parent as i32, p.name.clone(), trs, len);
        b.side = p.side;
        b.semantic_tags = vec![SOFT_TISSUE_TAG.to_string(), "jiggle".to_string()];
        report.bones.push(SoftBone { name: p.name.clone(), parent: sk.bones[parent].name.clone(), head, tail: add(head, scale(y, len)), radius: (r.ru, r.rh), vertices: 0 });
        new_bones.push((b, wm));
    }
    // Mirror partners.
    for (a, b) in [("breast_l", "breast_r"), ("glute_l", "glute_r")] {
        let ia = new_bones.iter().position(|x| x.0.name == a);
        let ib = new_bones.iter().position(|x| x.0.name == b);
        if let (Some(ia), Some(ib)) = (ia, ib) {
            let (ida, idb) = (new_bones[ia].0.id, new_bones[ib].0.id);
            new_bones[ia].0.symmetry_partner = Some(idb);
            new_bones[ib].0.symmetry_partner = Some(ida);
        }
    }

    // Weights: each part takes `strength · falloff` of the vertex's trunk
    // core weight; all parts together take at most the strongest strength.
    let total = nb + plans.len();
    let cap = plans.iter().map(|p| p.part.strength).fold(0.0f32, f32::max);
    let core_of = |v: &[Influence]| share(v, &|b| pool.get(b).copied().unwrap_or(false));
    let raw: Vec<Option<Vec<f32>>> = w
        .iter()
        .zip(&fc)
        .map(|(v, c)| {
            let mut s: Vec<f32> = plans.iter().map(|p| p.part.strength * p.region.falloff(*c) as f32).collect();
            let sum: f32 = s.iter().sum();
            if sum <= 0.0 {
                return None;
            }
            if sum > cap {
                s.iter_mut().for_each(|x| *x *= cap / sum);
            }
            let cw = core_of(v);
            Some(s.iter().map(|x| x * cw).collect())
        })
        .collect();
    // Smoothed over the skin of every mesh within 2 % of her trunk height
    // (about a centimetre): layers lying on each other (a bikini on her
    // skin, 1-5 mm apart) differed by up to 0.09 in their base weights'
    // trunk share and pulled apart when the mass swung (run 18: skin through
    // the bikini at her cleft). Smoothed, a point and the layer on it move
    // as one, and no neighbour jumps.
    let rho = 0.02 * trunk_h;
    let tree = crate::spatial::KdTree::new(pos.clone());
    let smooth: Vec<Option<Vec<f32>>> = (0..pos.len())
        .map(|i| {
            raw[i].as_ref()?;
            let near = tree.within(pos[i], rho);
            let mut acc = vec![0.0f32; plans.len()];
            for &j in &near {
                if let Some(r) = &raw[j as usize] {
                    acc.iter_mut().zip(r).for_each(|(a, x)| *a += x);
                }
            }
            let n = near.len().max(1) as f32;
            Some(acc.into_iter().map(|a| a / n).collect())
        })
        .collect();
    for (v, a) in w.iter_mut().zip(smooth) {
        let Some(mut a) = a else { continue };
        // Never more than her own trunk share (a limb's skin stays the
        // limb's), and no slivers (pruning them afterwards would
        // renormalise into the limbs).
        let cw = core_of(v);
        let t: f32 = a.iter().sum();
        if t > cap * cw {
            a.iter_mut().for_each(|x| *x *= cap * cw / t);
        }
        a.iter_mut().filter(|x| **x < 1e-3).for_each(|x| *x = 0.0);
        let t: f32 = a.iter().sum();
        if t <= 0.0 {
            continue;
        }
        // The core gives its share from its smallest bones first: every core
        // bone is lowered by the same `level`, none below zero. Continuous
        // over the skin, and in a mass's core it empties the small bones'
        // slots, so the jiggle bones fit in four influences (her buttocks
        // carry pelvis, spine_03 and both thighs everywhere).
        let want = t;
        let core: Vec<f32> = v.iter().filter(|x| pool[x.bone_index as usize]).map(|x| x.weight).collect();
        let (mut lo, mut hi) = (0.0f32, core.iter().copied().fold(0.0, f32::max));
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if core.iter().map(|w| w.min(mid)).sum::<f32>() < want { lo = mid } else { hi = mid }
        }
        let mut out: Vec<Influence> = v.iter().map(|x| Influence { bone_index: x.bone_index, weight: if pool[x.bone_index as usize] { (x.weight - hi).max(0.0) } else { x.weight } }).collect();
        for (k, sk_) in a.iter().enumerate() {
            if *sk_ > 0.0 {
                out.push(Influence { bone_index: (nb + k) as u32, weight: *sk_ });
            }
        }
        // A core bone lowered to (next to) nothing leaves no influence behind:
        // the level search stops within ~1e-7, under what exporters keep.
        out.retain(|x| x.weight > 1e-5);
        // Still over four: the smallest core bone merges into the largest
        // one (neighbouring trunk bones, moving nearly together), else the
        // smallest jiggle share goes back to the core. Never a limb bone:
        // letting the limiter drop one cost a cleft vertex its thigh and not
        // the next one (run 18: a 10x stretch in the squat), and handing a
        // big jiggle share back tore the skin under her bikini when it swung.
        while out.len() > 4 {
            let mut cores: Vec<usize> = (0..out.len()).filter(|&j| (out[j].bone_index as usize) < nb && pool[out[j].bone_index as usize]).collect();
            cores.sort_by(|&a, &b| out[a].weight.total_cmp(&out[b].weight));
            // Whichever is lighter goes, so the step to a neighbour that kept
            // it is never more than that weight: merging a 0.25 spine_03 into
            // the pelvis to make room for a 0.002 glute share showed as a
            // seam at her cleft once the spine bent.
            let soft_min = (0..out.len()).filter(|&j| out[j].bone_index as usize >= nb).min_by(|&a, &b| out[a].weight.total_cmp(&out[b].weight));
            let Some(&big) = cores.last() else { break };
            match soft_min {
                Some(j) if cores.len() < 2 || out[j].weight <= out[cores[0]].weight => {
                    // Back to the core bones, in proportion.
                    let back = out[j].weight;
                    let base: f32 = cores.iter().map(|&c| out[c].weight).sum();
                    cores.iter().for_each(|&c| out[c].weight *= (base + back) / base);
                    out.remove(j);
                }
                _ if cores.len() >= 2 => {
                    out[big].weight += out[cores[0]].weight;
                    out.remove(cores[0]);
                }
                _ => break,
            }
        }
        for x in out.iter().filter(|x| x.bone_index as usize >= nb && x.weight > 0.0) {
            report.bones[x.bone_index as usize - nb].vertices += 1;
        }
        *v = ops::canonical(&out, total);
    }
    ops::limit_continuous(&mut w, 4, None, &[], total);
    ops::normalize(&mut w, None, &[], total);

    // Write back: bones, inverse binds, weights, springs.
    let skm = scene.skeletons.iter_mut().find(|k| k.id == sk_id).expect("checked above");
    for (b, _) in &new_bones {
        skm.bones.push(b.clone());
    }
    let new_ibms: Vec<Mat4> = new_bones.iter().map(|(_, m)| mat4_inverse(m).unwrap_or(bw_math::IDENTITY)).collect();
    for mi in (0..scene.meshes.len()).rev() {
        let part = w.split_off(offsets[mi]);
        let skin = scene.meshes[mi].skin.as_mut().expect("checked above");
        skin.influences_per_vertex = part;
        skin.inverse_bind_matrices.truncate(nb);
        skin.inverse_bind_matrices.extend(new_ibms.iter().copied());
    }
    for ((b, _), p) in new_bones.iter().zip(&plans) {
        let id = scene.rig.next_constraint_id();
        scene.rig.constraints.push(IrConstraint {
            id,
            name: format!("{}_spring", b.name),
            owner: BoneKey { skeleton: sk_id, bone: b.id },
            enabled: true,
            influence: 1.0,
            // No gravity: her rest shape already hangs under it; the spring
            // adds only the lag of inertia.
            kind: ConstraintKind::Spring { stiffness: p.part.stiffness, damping: p.part.damping, mass: 1.0, gravity: [0.0; 3], rotation_limit: Some(p.part.rotation_limit), translation_limit: None },
            properties: [("bw:role".to_string(), serde_json::json!(SOFT_TISSUE_TAG))].into_iter().collect(),
        });
    }
    Ok(report)
}
