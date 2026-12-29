//! The generator: template + parameters + landmarks → one `Cmd::Batch`.
//!
//! Everything is built with the existing rig tools
//! ([`bw_core::rig_tools::chain_through_points`], `add_bone`,
//! `new_constraint`, `duplicate_subtree`) on a working copy of the scene;
//! the commands are recorded in order and returned as a single batch, so
//! the whole template is one undo step. The generator adds no mutation
//! path of its own: it only fills in the properties of the `AddBone` and
//! `AddConstraint` commands the tools produced and links symmetry partners
//! with `SetBoneProps`.
//!
//! Output is deterministic: same inputs give byte-identical command JSON.

use std::collections::{BTreeMap, BTreeSet};

use bw_core::rig_tools::{self, Placement, ToolOutput, head_of, tail_of};
use bw_core::{BoneProps, Cmd, CmdError};
use bw_ir::{BoneDisplay, BoneRole, BoneShape, BoneSide, Channel, ConstraintKind, DriverSource, IrBone, IrScene, IrSkeleton, Range, SelectionSet, SkeletonId};
use bw_math::{IDENTITY, Mat4, Vec3, add, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, scale, sub};

use crate::error::{TemplateError, module_err};
use crate::fit::{Fit, Frame, LandmarkPositions};
use crate::model::{Angle, ConstraintSpec, IkKind, IkTarget, Module, PathPoint, SegSel, SideSpec, Template};
use crate::params::Cond;
use crate::resolve::Resolved;
use crate::validate::{AttachSel, MAX_COUNT, parse_attach};

/// Where the generated bones go.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A new skeleton named `name`.
    NewSkeleton { name: String },
    /// Under an existing bone. The group's first root module is moved so
    /// its first point sits on the bone's tail.
    Attach { skeleton: SkeletonId, bone: u32 },
}

/// What happened to one module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleReport {
    pub module: String,
    /// Bones this module produced (all instances, controls included).
    pub bones: usize,
    /// Why nothing was produced, if so.
    pub skipped: Option<String>,
}

/// Result of a generation. `cmd` is one `Cmd::Batch`: apply it through the
/// history and the whole template is a single undo step.
#[derive(Debug, Clone, PartialEq)]
pub struct Generated {
    pub cmd: Cmd,
    pub skeleton: SkeletonId,
    /// Bones created, in creation order.
    pub created: Vec<u32>,
    /// Approximations, renames and skipped modules the user should see.
    pub notes: Vec<String>,
    pub modules: Vec<ModuleReport>,
}

impl Generated {
    pub fn into_tool_output(self) -> ToolOutput {
        ToolOutput { cmd: self.cmd, created: self.created, notes: self.notes }
    }
}

impl From<Generated> for ToolOutput {
    fn from(g: Generated) -> Self {
        g.into_tool_output()
    }
}

/// Options for dropping a module (or a group of modules) on a bone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttachOptions {
    /// Appended to the `{name}` of every bone (`arm` → `arm_upper`), so the
    /// same module can be attached many times.
    pub label: Option<String>,
    /// Override `repeat.mirror` of the group's root modules.
    pub mirror: Option<bool>,
    /// Override `repeat.count` of the group's root modules.
    pub count: Option<u32>,
    /// Attach at the bone's head instead of its tail.
    pub from_head: bool,
    /// Extra shift of the group's default geometry (skeleton space).
    pub shift: Vec3,
    /// Rotate the group about the attach point: axis and degrees.
    pub rotation: Option<(Vec3, f64)>,
    /// Absolute landmark positions (applied after the shift).
    pub landmarks: LandmarkPositions,
}

fn cerr(module: &str, e: CmdError) -> TemplateError {
    module_err(module, format!("{} ({})", e.message, e.code))
}

fn flip(side: BoneSide) -> BoneSide {
    match side {
        BoneSide::Left => BoneSide::Right,
        BoneSide::Right => BoneSide::Left,
        s => s,
    }
}

type Inst = Vec<(String, usize)>;

/// A copied instance: new root bone, new control bones, (original, copy) pairs.
type Copied = (u32, Vec<u32>, Vec<(u32, u32)>);

#[derive(Debug, Clone)]
struct Info {
    module: String,
    /// 1-based segment; 0 for control bones.
    n: usize,
    segments: usize,
    side: BoneSide,
    /// Repeat indices (module id, 0-based) of this and ancestor modules.
    inst: Inst,
}

#[derive(Debug, Clone)]
struct ModState {
    active: bool,
    chain: Vec<u32>,
    parent: Option<u32>,
    origin: Vec3,
    inst: Inst,
    mirror_under: bool,
}

fn xform_vec(m: &Mat4, v: Vec3) -> Vec3 {
    sub(mat4_transform_point(m, v), mat4_transform_point(m, [0.0; 3]))
}

fn range_deg(r: [f64; 2]) -> Range {
    Range { min: r[0].to_radians(), max: r[1].to_radians() }
}

struct Gen<'a> {
    t: &'a Template,
    res: &'a Resolved,
    opts: &'a AttachOptions,
    group: Vec<usize>,
    fit: Fit,
    frame: Frame,
    k: f64,
    plane: (Vec3, f64),
    work: IrScene,
    sk: SkeletonId,
    root_parent: Option<u32>,
    origin: Vec3,
    cmds: Vec<Cmd>,
    created: Vec<u32>,
    notes: Vec<String>,
    states: BTreeMap<String, ModState>,
    info: BTreeMap<u32, Info>,
    extras: Vec<(u32, String)>,
    names: BTreeSet<String>,
    cnames: BTreeSet<String>,
    renamed: Vec<(String, String)>,
    reports: BTreeMap<String, ModuleReport>,
}

impl Gen<'_> {
    fn note(&mut self, n: impl Into<String>) {
        let n = n.into();
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    fn skeleton(&self) -> Result<&IrSkeleton, TemplateError> {
        self.work.skeleton(self.sk).ok_or_else(|| TemplateError::Target { message: format!("skeleton {} vanished", self.sk) })
    }

    fn world_of(&self, bone: u32) -> Result<Mat4, TemplateError> {
        let sk = self.skeleton()?;
        let i = sk.index_of(bone).ok_or_else(|| TemplateError::Target { message: format!("bone {bone} does not exist") })?;
        Ok(sk.world_rest_matrices()[i])
    }

    fn bone_ends(&self, bone: u32) -> Result<(Vec3, Vec3), TemplateError> {
        let w = self.world_of(bone)?;
        let len = self.skeleton()?.bones[self.skeleton()?.index_of(bone).unwrap_or(0)].length;
        Ok((head_of(&w), tail_of(&w, len)))
    }

    fn parent_of(&self, bone: u32) -> Option<u32> {
        let sk = self.skeleton().ok()?;
        let b = &sk.bones[sk.index_of(bone)?];
        usize::try_from(b.parent_index).ok().map(|p| sk.bones[p].id)
    }

    /// `root` and its descendants in skeleton order (parents first).
    fn subtree_ids(&self, root: u32) -> Vec<u32> {
        let Ok(sk) = self.skeleton() else { return Vec::new() };
        let Some(r) = sk.index_of(root) else { return Vec::new() };
        let mut inside = vec![false; sk.bones.len()];
        inside[r] = true;
        let mut out = vec![root];
        for (i, b) in sk.bones.iter().enumerate().skip(r + 1) {
            if usize::try_from(b.parent_index).is_ok_and(|p| inside[p]) {
                inside[i] = true;
                out.push(b.id);
            }
        }
        out
    }

    fn apply(&mut self, cmd: Cmd) -> Result<(), TemplateError> {
        if let Cmd::AddBone { bone, .. } = &cmd {
            self.created.push(bone.id);
        }
        cmd.clone().apply(&mut self.work).map_err(|e| TemplateError::Target { message: format!("{} ({})", e.message, e.code) })?;
        self.cmds.push(cmd);
        Ok(())
    }

    fn apply_all(&mut self, cmds: Vec<Cmd>) -> Result<(), TemplateError> {
        for c in cmds {
            self.apply(c)?;
        }
        Ok(())
    }

    fn lookup(&self) -> impl Fn(&str) -> Result<f64, String> + '_ {
        |n| self.res.number(n)
    }

    /// Reserve a unique bone name (inserting `_2`, `_3` ... before the side suffix).
    fn claim(&mut self, name: String, side: BoneSide) -> String {
        if self.names.insert(name.clone()) {
            return name;
        }
        let suffix = self.res.naming.suffix(side);
        let stem = if suffix.is_empty() { name.as_str() } else { name.strip_suffix(suffix).unwrap_or(&name) };
        let mut n = 2;
        loop {
            let candidate = format!("{stem}_{n}{suffix}");
            if self.names.insert(candidate.clone()) {
                self.renamed.push((name, candidate.clone()));
                return candidate;
            }
            n += 1;
        }
    }

    fn claim_constraint(&mut self, name: String) -> String {
        if self.cnames.insert(name.clone()) {
            return name;
        }
        let mut n = 2;
        loop {
            let candidate = format!("{name}_{n}");
            if self.cnames.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    }

    /// The bone name for `info` (before uniqueness).
    fn bone_name(&self, info: &Info) -> String {
        let Some(m) = self.t.module(&info.module) else { return info.module.clone() };
        let mut base = m.base_name().to_string();
        if let Some(l) = &self.opts.label {
            base = format!("{base}_{l}");
        }
        let own = info.inst.iter().find(|(id, _)| *id == m.id).map_or(0, |(_, i)| *i);
        let n2 = format!("{:02}", info.n);
        let default_seg = format!("{base}_{n2}");
        let pattern = if info.n == 0 {
            m.ik.as_ref().and_then(|i| i.pattern.clone()).unwrap_or_else(|| "{name}_ik".to_string())
        } else {
            m.pattern.clone().unwrap_or_else(|| if m.segment_names.is_empty() { "{name}_{n2}".to_string() } else { "{seg}".to_string() })
        };
        let seg = match info.n.checked_sub(1).and_then(|k| m.segment_names.get(k)) {
            Some(s) => match &self.opts.label {
                Some(l) => format!("{s}_{l}"),
                None => s.clone(),
            },
            None => default_seg,
        };
        let suffix = self.res.naming.suffix(info.side);
        let mut s = pattern
            .replace("{name}", &base)
            .replace("{seg}", &seg)
            .replace("{n2}", &n2)
            .replace("{n}", &info.n.to_string())
            .replace("{i2}", &format!("{:02}", own + 1))
            .replace("{i}", &(own + 1).to_string())
            .replace("{side}", suffix);
        let uses_i = pattern.contains("{i}") || pattern.contains("{i2}");
        let has_side = pattern.contains("{side}");
        for (id, idx) in &info.inst {
            if *id == m.id && uses_i {
                continue;
            }
            s.push_str(&format!("_{}", idx + 1));
        }
        if !has_side {
            s.push_str(suffix);
        }
        s
    }

    /// Fill the generated properties of `bone` from its module and `info`.
    fn describe(&self, bone: &mut IrBone, info: &Info) {
        let Some(m) = self.t.module(&info.module) else { return };
        let control = info.n == 0;
        bone.side = info.side;
        bone.role = if control { BoneRole::Free } else { m.role.unwrap_or_else(|| m.kind.default_role()) };
        bone.deform = !control && m.deform.unwrap_or_else(|| m.kind.default_deform());
        let mut tags = vec![m.kind.name().to_string()];
        if m.id != m.kind.name() {
            tags.push(m.id.clone());
        }
        tags.extend(m.tags.iter().cloned());
        if control {
            tags.push("control".to_string());
        }
        let mut seen = BTreeSet::new();
        tags.retain(|t| seen.insert(t.clone()));
        bone.semantic_tags = tags;
        let mut display = BoneDisplay { collections: vec![if control { format!("{}_controls", m.id) } else { m.id.clone() }], ..BoneDisplay::default() };
        if control {
            display.shape = m.ik.as_ref().and_then(|i| i.control_shape).unwrap_or(BoneShape::Box);
        }
        if let Some(d) = &m.display {
            if let Some(s) = d.shape {
                display.shape = s;
            }
            if let Some(s) = d.size {
                display.size = s;
            }
            display.color = d.color;
        }
        bone.display = display;
        if !control {
            for (standard, names) in &m.standard_map {
                if let Some(n) = info.n.checked_sub(1).and_then(|k| names.get(k)).filter(|n| !n.is_empty()) {
                    let (lo, hi) = match info.side {
                        BoneSide::Left => ("left", "Left"),
                        BoneSide::Right => ("right", "Right"),
                        _ => ("", ""),
                    };
                    bone.standard_map.insert(standard.clone(), n.replace("{side}", lo).replace("{Side}", hi));
                }
            }
        }
        let own = info.inst.iter().find(|(id, _)| *id == m.id).map(|(_, i)| *i);
        let mut ext = serde_json::json!({
            "template": self.t.id,
            "module": m.id,
            "kind": m.kind.name(),
            "segment": info.n,
            "segments": info.segments,
        });
        if let Some(i) = own {
            ext["instance"] = serde_json::json!(i + 1);
        }
        if let Some(w) = m.weighting {
            ext["weighting"] = serde_json::json!(w.name());
        }
        if control {
            ext["control"] = serde_json::json!(true);
        }
        if let Some(n) = self.t.export.max_influences {
            ext["max_influences"] = serde_json::json!(n);
        }
        bone.extensions.insert("bonewrite:template".to_string(), ext);
    }

    fn resolve_point(&self, module: &str, p: &PathPoint, origin: Vec3) -> Result<Vec3, TemplateError> {
        match p {
            PathPoint::Landmark(n) => self.fit.get(n).ok_or_else(|| module_err(module, format!("unknown landmark '{n}'"))),
            PathPoint::Offset(v) => Ok(add(origin, self.frame.vector(scale(*v, self.k)))),
            PathPoint::Free(f) => Ok(self.fit.displaced(self.frame.point(scale(f.at, self.k)), &f.fit)),
        }
    }

    fn skip(&mut self, id: &str, why: String) {
        self.states.insert(id.to_string(), ModState { active: false, chain: Vec::new(), parent: None, origin: [0.0; 3], inst: Vec::new(), mirror_under: false });
        self.note(format!("module '{id}' skipped: {why}"));
        self.reports.insert(id.to_string(), ModuleReport { module: id.to_string(), bones: 0, skipped: Some(why) });
    }

    fn count_of(&self, m: &Module) -> Result<(usize, bool), TemplateError> {
        let rep = m.repeat.as_ref();
        let mut count = match rep.and_then(|r| r.count.as_ref()) {
            Some(c) => c.eval_int(&self.lookup()).map_err(|e| module_err(&m.id, format!("repeat.count: {e}")))?,
            None => 1,
        };
        let mut mirror = rep.is_some_and(|r| r.mirror);
        if m.attach.is_none() {
            if let Some(c) = self.opts.count {
                count = i64::from(c);
            }
            if let Some(v) = self.opts.mirror {
                mirror = v;
            }
        }
        if !(0..=MAX_COUNT).contains(&count) {
            return Err(module_err(&m.id, format!("repeat.count {count} is outside 0..={MAX_COUNT}")));
        }
        Ok((count as usize, mirror))
    }

    fn gen_module(&mut self, mi: usize) -> Result<(), TemplateError> {
        let t = self.t;
        let m = &t.modules[mi];
        let id = m.id.as_str();
        if let Some(w) = &m.when {
            let cond = Cond::parse(w).map_err(|e| module_err(id, format!("when: {e}")))?;
            let v = self.res.values.get(cond.param()).ok_or_else(|| module_err(id, format!("when: parameter '{}' is not set", cond.param())))?;
            if !cond.eval(v).map_err(|e| module_err(id, format!("when: {e}")))? {
                self.skip(id, format!("condition '{w}' is false"));
                return Ok(());
            }
        }
        let mut parent_state = None;
        let mut sel = AttachSel::Nearest;
        let mut attach_t: Option<f64> = None;
        if let Some(a) = &m.attach {
            let (pid, s, t) = parse_attach(a).map_err(|e| module_err(id, format!("attach: {e}")))?;
            let ps = self.states.get(pid).ok_or_else(|| module_err(id, format!("attach: module '{pid}' is not part of this generation")))?;
            if !ps.active {
                self.skip(id, format!("the module '{pid}' it attaches to produced no bones"));
                return Ok(());
            }
            parent_state = Some(ps.clone());
            sel = s;
            attach_t = t;
        }
        let (count, mirror) = self.count_of(m)?;
        if count == 0 {
            self.skip(id, "repeat count is 0".to_string());
            return Ok(());
        }
        let mirror_under = mirror || parent_state.as_ref().is_some_and(|p| p.mirror_under);
        let segments = match &m.segments {
            Some(s) => {
                let n = s.eval_int(&self.lookup()).map_err(|e| module_err(id, format!("segments: {e}")))?;
                if !(1..=MAX_COUNT).contains(&n) {
                    return Err(module_err(id, format!("segments {n} is outside 1..={MAX_COUNT}")));
                }
                Some(n as usize)
            }
            None => None,
        };
        let lscale = match &m.length_scale {
            Some(s) => s.eval(&self.lookup()).map_err(|e| module_err(id, format!("length_scale: {e}")))?,
            None => 1.0,
        };
        if !(lscale.is_finite() && lscale > 0.0) {
            return Err(module_err(id, format!("length_scale {lscale} must be positive")));
        }
        if m.path.len() < 2 {
            return Err(module_err(id, "a chain needs at least two points"));
        }

        // The bone the module hangs from and the origin its offsets use.
        let (parent, origin, first) = match &parent_state {
            None => (self.root_parent, self.origin, None),
            Some(ps) => {
                let bone = match sel {
                    AttachSel::First => ps.chain.first().copied(),
                    AttachSel::Last => ps.chain.last().copied(),
                    AttachSel::Index(k) => ps.chain.get(k).copied(),
                    AttachSel::Nearest => None,
                };
                if sel == AttachSel::Nearest {
                    if matches!(m.path[0], PathPoint::Offset(_)) {
                        return Err(module_err(id, "attach to the nearest bone needs the first path point to be a landmark or a free point"));
                    }
                    let p0 = self.resolve_point(id, &m.path[0], self.origin)?;
                    let mut best: Option<(f64, u32)> = None;
                    for &b in &ps.chain {
                        let (h, tl) = self.bone_ends(b)?;
                        let d = point_segment(p0, h, tl);
                        if best.is_none_or(|(bd, _)| d < bd - 1e-12) {
                            best = Some((d, b));
                        }
                    }
                    let b = best.map(|(_, b)| b).ok_or_else(|| module_err(id, "the module it attaches to has no bones"))?;
                    (Some(b), self.bone_ends(b)?.1, Some(p0))
                } else {
                    let b = bone.ok_or_else(|| module_err(id, format!("attach: '{}' has only {} bone(s)", m.attach.as_deref().unwrap_or(""), ps.chain.len())))?;
                    let (h, tl) = self.bone_ends(b)?;
                    // Attach-at-fraction: t = 0 hangs from the bone head,
                    // t = 1 (the default) from the tail.
                    let origin = match attach_t {
                        Some(t) => add(h, scale(sub(tl, h), t)),
                        None => tl,
                    };
                    (Some(b), origin, None)
                }
            }
        };
        let mut pts = Vec::with_capacity(m.path.len());
        for (k, p) in m.path.iter().enumerate() {
            pts.push(if k == 0 && let Some(p0) = first { p0 } else { self.resolve_point(id, p, origin)? });
        }
        if (lscale - 1.0).abs() > 1e-12 {
            let p0 = pts[0];
            for p in pts.iter_mut().skip(1) {
                *p = add(p0, scale(sub(*p, p0), lscale));
            }
        }
        if let Some(n) = segments {
            pts = resample(&pts, n).map_err(|e| module_err(id, e))?;
        }

        let mut inst = parent_state.as_ref().map(|p| p.inst.clone()).unwrap_or_default();
        if count > 1 {
            inst.push((id.to_string(), 0));
        }
        let side = match (m.side, mirror_under) {
            (Some(s), _) => s.side(),
            (None, true) => BoneSide::Left,
            (None, false) => SideSpec::Center.side(),
        };
        let out = rig_tools::chain_through_points(&self.work, self.sk, parent, "chain", &pts).map_err(|e| cerr(id, e))?;
        let Cmd::Batch { cmds: mut batch, .. } = out.cmd else { return Err(module_err(id, "chain tool returned no batch")) };
        let nsegs = pts.len() - 1;
        let mut chain = Vec::new();
        let mut k = 0;
        for c in batch.iter_mut() {
            if let Cmd::AddBone { bone, .. } = c {
                k += 1;
                let info = Info { module: id.to_string(), n: k, segments: nsegs, side, inst: inst.clone() };
                self.describe(bone, &info);
                let name = self.bone_name(&info);
                bone.name = self.claim(name, side);
                chain.push(bone.id);
                self.info.insert(bone.id, info);
            }
        }
        for n in out.notes {
            self.note(n);
        }
        self.apply_all(batch)?;
        self.states.insert(id.to_string(), ModState { active: true, chain: chain.clone(), parent, origin, inst, mirror_under });
        if let Some(ik) = &m.ik {
            self.gen_ik(mi, ik, &chain)?;
        }
        for (ci, c) in m.constraints.iter().enumerate() {
            self.gen_constraint(m, ci, c, &chain)?;
        }
        Ok(())
    }

    fn add_constraint_cmd(&self, module: &str, owner: u32, ty: &str, target: Option<bw_ir::Target>) -> Result<(Cmd, Vec<String>), TemplateError> {
        let out = rig_tools::new_constraint(&self.work, bw_ir::BoneKey { skeleton: self.sk, bone: owner }, ty, target).map_err(|e| cerr(module, e))?;
        let Cmd::Batch { cmds, .. } = out.cmd else { return Err(module_err(module, "constraint tool returned no batch")) };
        let cmd = cmds.into_iter().find(|c| matches!(c, Cmd::AddConstraint { .. })).ok_or_else(|| module_err(module, "constraint tool added nothing"))?;
        Ok((cmd, out.notes))
    }

    fn gen_ik(&mut self, mi: usize, ik: &crate::model::IkSpec, chain: &[u32]) -> Result<(), TemplateError> {
        let m = &self.t.modules[mi];
        let id = m.id.as_str();
        let at = ik.at.map_or(chain.len(), |a| a as usize);
        if at == 0 || at > chain.len() {
            return Err(module_err(id, format!("ik.at {at} but the chain has {} bone(s)", chain.len())));
        }
        let (ty, chain_len) = match ik.kind {
            IkKind::TwoBone => {
                if at < 2 {
                    return Err(module_err(id, "a two-bone IK needs the owner to be segment 2 or later"));
                }
                ("two_bone_ik", 2)
            }
            IkKind::Fabrik => ("fabrik", ik.chain.map_or(at, |c| c as usize).min(at)),
            IkKind::Ccd => ("ccd", ik.chain.map_or(at, |c| c as usize).min(at)),
        };
        let owner = chain[at - 1];
        let (head, tail) = self.bone_ends(owner)?;
        let st = self.states[id].clone();
        let owner_len = length(sub(tail, head));
        let side = self.info[&owner].side;
        let target = match ik.target {
            IkTarget::Point => None,
            IkTarget::Control => {
                let len = (owner_len * 0.5).max(0.02 * self.res.size);
                let out = rig_tools::add_bone(&self.work, self.sk, None, "ctl", tail, add(tail, [0.0, len, 0.0])).map_err(|e| cerr(id, e))?;
                let Cmd::Batch { cmds: mut batch, .. } = out.cmd else { return Err(module_err(id, "add_bone returned no batch")) };
                let mut ctl = None;
                for c in batch.iter_mut() {
                    if let Cmd::AddBone { bone, .. } = c {
                        let info = Info { module: id.to_string(), n: 0, segments: chain.len(), side, inst: st.inst.clone() };
                        self.describe(bone, &info);
                        let name = self.bone_name(&info);
                        bone.name = self.claim(name, side);
                        ctl = Some(bone.id);
                        self.info.insert(bone.id, info);
                    }
                }
                self.apply_all(batch)?;
                let c = ctl.ok_or_else(|| module_err(id, "no control bone was created"))?;
                self.extras.push((c, id.to_string()));
                Some(bw_ir::Target::Bone { skeleton: self.sk, bone: c })
            }
        };
        let (mut cmd, notes) = self.add_constraint_cmd(id, owner, ty, target)?;
        if let Cmd::AddConstraint { constraint, .. } = &mut cmd {
            match &mut constraint.kind {
                ConstraintKind::TwoBoneIk { pole, .. } => {
                    if let Some(p) = ik.pole {
                        *pole = Some(bw_ir::Target::Point { position: add(head, self.frame.vector(scale(p, self.k))) });
                    }
                }
                ConstraintKind::Fabrik { chain_len: n, .. } | ConstraintKind::Ccd { chain_len: n, .. } => *n = chain_len as u32,
                _ => {}
            }
            constraint.name = self.claim_constraint(constraint.name.clone());
        }
        for n in notes {
            self.note(n);
        }
        self.apply(cmd)
    }

    fn select(&self, sel: &SegSel, n: usize) -> Vec<usize> {
        match sel {
            SegSel::Name(s) => match s.as_str() {
                "first" => vec![1],
                "last" => vec![n],
                "odd" => (1..=n).filter(|k| k % 2 == 1).collect(),
                "even" => (1..=n).filter(|k| k % 2 == 0).collect(),
                _ => (1..=n).collect(),
            },
            SegSel::One(k) => vec![*k as usize],
            SegSel::List(l) => l.iter().map(|k| *k as usize).collect(),
        }
    }

    /// Maps a template driver `channel` string to a `Channel` variant.
    fn driver_channel(id: &str, ci: usize, name: Option<&str>) -> Result<Channel, TemplateError> {
        let ch = match name.unwrap_or("rot_x") {
            "rot_x" => Channel::RotateX,
            "rot_y" => Channel::RotateY,
            "rot_z" => Channel::RotateZ,
            "trans_x" => Channel::TranslateX,
            "trans_y" => Channel::TranslateY,
            "trans_z" => Channel::TranslateZ,
            other => return Err(module_err(id, format!("constraints[{ci}]: channel '{other}' is not a rot/trans channel"))),
        };
        Ok(ch)
    }

    fn gen_constraint(&mut self, m: &Module, ci: usize, c: &ConstraintSpec, chain: &[u32]) -> Result<(), TemplateError> {
        let id = m.id.as_str();
        for seg in self.select(&c.on, chain.len()) {
            let Some(&owner) = seg.checked_sub(1).and_then(|k| chain.get(k)) else {
                self.note(format!("module '{id}' constraints[{ci}]: segment {seg} does not exist (the chain has {} bone(s)); skipped", chain.len()));
                continue;
            };
            let world = self.world_of(owner)?;
            let parent_world = match self.parent_of(owner) {
                Some(p) => self.world_of(p)?,
                None => IDENTITY,
            };
            let target = match (&c.target_landmark, c.kind.as_str()) {
                (Some(l), "aim") => Some(bw_ir::Target::Point { position: self.fit.get(l).ok_or_else(|| module_err(id, format!("constraints[{ci}]: unknown landmark '{l}'")))? }),
                (_, "driver") => {
                    // The driver's source bone: another module's chain bone,
                    // named `module@selector` (first/last/index).
                    let sa = c.source_attach.as_deref().ok_or_else(|| module_err(id, format!("constraints[{ci}]: a driver needs source_attach")))?;
                    let (pid, sel, _) = parse_attach(sa).map_err(|e| module_err(id, format!("constraints[{ci}]: source_attach: {e}")))?;
                    let ps = self.states.get(pid).cloned().ok_or_else(|| module_err(id, format!("constraints[{ci}]: source module '{pid}' is not part of this generation")))?;
                    let b = match sel {
                        AttachSel::First | AttachSel::Nearest => ps.chain.first().copied(),
                        AttachSel::Last => ps.chain.last().copied(),
                        AttachSel::Index(k) => ps.chain.get(k).copied(),
                    }
                    .ok_or_else(|| module_err(id, format!("constraints[{ci}]: source module '{pid}' has no bones")))?;
                    Some(bw_ir::Target::Bone { skeleton: self.sk, bone: b })
                }
                _ => None,
            };
            let (mut cmd, notes) = self.add_constraint_cmd(id, owner, &c.kind, target)?;
            if let Cmd::AddConstraint { constraint, .. } = &mut cmd {
                let local = |m: &Mat4, v: Vec3| -> Result<Vec3, TemplateError> {
                    let inv = mat4_inverse(m).ok_or_else(|| module_err(id, format!("constraints[{ci}]: bone frame is singular")))?;
                    normalize(xform_vec(&inv, v)).ok_or_else(|| module_err(id, format!("constraints[{ci}]: axis vanishes in the bone frame")))
                };
                match &mut constraint.kind {
                    ConstraintKind::LimitRotation { axes } => *axes = [c.x.map(range_deg), c.y.map(range_deg), c.z.map(range_deg)],
                    ConstraintKind::Hinge { axis, limits, spring, damping } => {
                        *axis = match (c.axis_local, c.axis) {
                            (Some(a), _) => normalize(a).ok_or_else(|| module_err(id, format!("constraints[{ci}]: zero axis")))?,
                            (None, Some(a)) => local(&world, a)?,
                            (None, None) => return Err(module_err(id, format!("constraints[{ci}]: a hinge needs axis or axis_local"))),
                        };
                        (*limits, *spring, *damping) = (c.limits.map(range_deg), c.spring, c.damping);
                    }
                    ConstraintKind::Ball { swing_limit, twist, spring, damping } => {
                        (*swing_limit, *twist, *spring, *damping) = (c.swing.map(f64::to_radians), c.twist.map(range_deg), c.spring, c.damping);
                    }
                    ConstraintKind::Slider { axis, limits, spring, damping } => {
                        let a = c.axis.ok_or_else(|| module_err(id, format!("constraints[{ci}]: a slider needs axis")))?;
                        *axis = local(&parent_world, a)?;
                        *limits = c.limits.map(|[a, b]| Range { min: a * self.k, max: b * self.k });
                        (*spring, *damping) = (c.spring, c.damping);
                    }
                    ConstraintKind::Driver { source, channel, ratio, offset, clamp: _ } => {
                        let ch = Self::driver_channel(id, ci, c.channel.as_deref())?;
                        *channel = ch;
                        if let DriverSource::Bone { channel: sc, .. } = source {
                            *sc = ch;
                        }
                        *ratio = c.ratio.unwrap_or(1.0);
                        *offset = c.offset.unwrap_or(0.0);
                    }
                    _ => {}
                }
                if let Some(i) = c.influence {
                    constraint.influence = i;
                }
                constraint.name = self.claim_constraint(constraint.name.clone());
            }
            for n in notes {
                self.note(n);
            }
            self.apply(cmd)?;
        }
        Ok(())
    }

    /// Modules (in the group) that hang below `mi`, directly or not.
    fn descendants(&self, mi: usize) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        set.insert(self.t.modules[mi].id.clone());
        for &gi in &self.group {
            if gi <= mi {
                continue;
            }
            let m = &self.t.modules[gi];
            if let Some((pid, _, _)) = m.attach.as_deref().and_then(|a| parse_attach(a).ok())
                && set.contains(pid)
            {
                set.insert(m.id.clone());
            }
        }
        set
    }

    fn link_partners(&mut self, pairs: &[(u32, u32)]) -> Result<(), TemplateError> {
        for &(a, b) in pairs {
            for (x, y) in [(a, b), (b, a)] {
                let sk = self.skeleton()?;
                let bone = &sk.bones[sk.index_of(x).ok_or_else(|| TemplateError::Target { message: format!("bone {x} vanished") })?];
                let mut props = BoneProps::of(bone);
                props.symmetry_partner = Some(y);
                self.apply(Cmd::SetBoneProps { skeleton: self.sk, bone_id: x, props })?;
            }
        }
        Ok(())
    }

    /// Copy one instance (bones, controls, constraints) with `place`.
    #[allow(clippy::too_many_arguments)]
    fn copy_instance(&mut self, mi: usize, root: u32, extras: &[u32], place: &Placement, parent: Option<u32>, own_index: Option<usize>, mirrored: bool) -> Result<Copied, TemplateError> {
        let id = self.t.modules[mi].id.clone();
        let mut map: BTreeMap<u32, u32> = BTreeMap::new();
        let mut pairs = Vec::new();
        let mut new_extras = Vec::new();
        let keep = |n: &str| n.to_string();
        let mut new_names: BTreeMap<u32, String> = BTreeMap::new();
        let restyle = |this: &mut Self, bone: &mut IrBone, orig: u32| -> Result<(u32, String), TemplateError> {
            let mut info = this.info.get(&orig).cloned().ok_or_else(|| module_err(&id, format!("bone {orig} has no generation record")))?;
            if let Some(j) = own_index
                && let Some(e) = info.inst.iter_mut().find(|(m, _)| *m == id)
            {
                e.1 = j;
            }
            if mirrored {
                info.side = flip(info.side);
            }
            this.describe(bone, &info);
            let name = this.bone_name(&info);
            bone.name = this.claim(name, info.side);
            this.info.insert(bone.id, info);
            Ok((bone.id, bone.name.clone()))
        };
        for &e in extras {
            let out = rig_tools::duplicate_subtree(&self.work, self.sk, e, place, self.parent_of(e), &keep).map_err(|er| cerr(&id, er))?;
            let Cmd::Batch { cmds: mut batch, .. } = out.cmd else { return Err(module_err(&id, "duplicate returned no batch")) };
            let mut n = 0;
            for c in batch.iter_mut() {
                if let Cmd::AddBone { bone, .. } = c {
                    n += 1;
                    if n > 1 {
                        return Err(module_err(&id, "a control bone has children"));
                    }
                    let (nb, _) = restyle(self, bone, e)?;
                    map.insert(e, nb);
                    pairs.push((e, nb));
                    new_extras.push(nb);
                    let owner_module = self.extras.iter().find(|(b, _)| *b == e).map(|(_, m)| m.clone()).unwrap_or_else(|| id.clone());
                    self.extras.push((nb, owner_module));
                }
            }
            self.apply_all(batch)?;
        }
        let list = self.subtree_ids(root);
        let out = rig_tools::duplicate_subtree(&self.work, self.sk, root, place, parent, &keep).map_err(|er| cerr(&id, er))?;
        for n in out.notes {
            // Targets outside the copy are re-pointed below.
            if !n.contains("still targets bone") {
                self.note(n);
            }
        }
        let Cmd::Batch { cmds: mut batch, .. } = out.cmd else { return Err(module_err(&id, "duplicate returned no batch")) };
        let mut k = 0;
        let mut back: BTreeMap<u32, u32> = BTreeMap::new();
        for c in batch.iter_mut() {
            if let Cmd::AddBone { bone, .. } = c {
                let orig = *list.get(k).ok_or_else(|| module_err(&id, "copy has more bones than the original"))?;
                k += 1;
                let (nb, name) = restyle(self, bone, orig)?;
                new_names.insert(nb, name);
                map.insert(orig, nb);
                back.insert(nb, orig);
                pairs.push((orig, nb));
            }
        }
        for c in batch.iter_mut() {
            if let Cmd::AddConstraint { constraint, .. } = c {
                retarget(&mut constraint.kind, &map, self.sk);
                if let Some(&o) = back.get(&constraint.owner.bone) {
                    let old = self.skeleton()?.bones.iter().find(|b| b.id == o).map(|b| b.name.clone());
                    let n = match (old, new_names.get(&constraint.owner.bone)) {
                        (Some(on), Some(nn)) if constraint.name.starts_with(&on) => format!("{nn}{}", &constraint.name[on.len()..]),
                        _ => constraint.name.clone(),
                    };
                    constraint.name = self.claim_constraint(n);
                }
            }
        }
        self.apply_all(batch)?;
        let new_root = *map.get(&root).ok_or_else(|| module_err(&id, "copy has no root"))?;
        Ok((new_root, new_extras, pairs))
    }

    fn repeat(&mut self, mi: usize) -> Result<(), TemplateError> {
        let t = self.t;
        let m = &t.modules[mi];
        let id = m.id.as_str();
        let Some(st) = self.states.get(id).cloned() else { return Ok(()) };
        if !st.active {
            return Ok(());
        }
        let (count, mirror) = self.count_of(m)?;
        if count <= 1 && !mirror {
            return Ok(());
        }
        let Some(&base_root) = st.chain.first() else { return Ok(()) };
        let rep = m.repeat.as_ref();
        let desc = self.descendants(mi);
        let base_extras: Vec<u32> = self.extras.iter().filter(|(_, mid)| desc.contains(mid)).map(|(b, _)| *b).collect();
        let center = match rep.and_then(|r| r.center.as_ref()) {
            Some(c) => self.resolve_point(id, c, st.origin)?,
            None => st.origin,
        };
        let axis = rep.and_then(|r| r.axis).map_or([0.0, 1.0, 0.0], |a| self.frame.vector(a));
        let step = rep.and_then(|r| r.step).map_or([0.0; 3], |s| self.frame.vector(scale(s, self.k)));
        let angle = match rep.and_then(|r| r.angle.as_ref()) {
            None => 0.0,
            Some(Angle::Degrees(d)) => d.to_radians(),
            Some(Angle::Even(_)) => std::f64::consts::TAU / count as f64,
        };
        if count > 1 && angle == 0.0 && length(step) == 0.0 {
            self.note(format!("module '{id}' repeats {count} times without a step or angle: the instances overlap"));
        }
        let mut instances: Vec<(u32, Vec<u32>)> = vec![(base_root, base_extras.clone())];
        for j in 1..count {
            let rot = Placement::rotation(axis, angle * j as f64, center).map_err(|e| cerr(id, e))?;
            let place = match (rot, Placement::translation(scale(step, j as f64))) {
                (Placement::Rigid(r), Placement::Rigid(tr)) => Placement::Rigid(mat4_mul(&tr, &r)),
                (r, _) => r,
            };
            let (root, extras, _) = self.copy_instance(mi, base_root, &base_extras, &place, st.parent, Some(j), false)?;
            instances.push((root, extras));
        }
        if mirror {
            let (n, off) = self.plane;
            let place = Placement::mirror(n, off).map_err(|e| cerr(id, e))?;
            let originals = instances.clone();
            for (root, extras) in originals {
                let parent = self.mirror_parent(st.parent);
                let (_, _, pairs) = self.copy_instance(mi, root, &extras, &place, parent, None, true)?;
                // Partner links for the whole copied subtree (and controls).
                self.link_partners(&pairs)?;
            }
        }
        Ok(())
    }

    /// Where a mirrored copy attaches: the partner of the original parent
    /// when it has one, else the parent itself (centre-line parents).
    fn mirror_parent(&self, parent: Option<u32>) -> Option<u32> {
        let p = parent?;
        let sk = self.skeleton().ok()?;
        sk.bones[sk.index_of(p)?].symmetry_partner.or(Some(p))
    }
}

fn point_segment(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    let t = if l2 > 0.0 { (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
    length(sub(p, add(a, scale(ab, t))))
}

/// `n` equal-length segments along the polyline `pts`.
fn resample(pts: &[Vec3], n: usize) -> Result<Vec<Vec3>, String> {
    let lens: Vec<f64> = pts.windows(2).map(|w| length(sub(w[1], w[0]))).collect();
    let total: f64 = lens.iter().sum();
    if !(total > 1e-9 && total.is_finite()) {
        return Err("the path has no length".to_string());
    }
    let mut out = vec![pts[0]];
    let (mut edge, mut done) = (0, 0.0);
    for j in 1..n {
        let want = total * j as f64 / n as f64;
        while edge + 1 < lens.len() && done + lens[edge] < want {
            done += lens[edge];
            edge += 1;
        }
        let t = if lens[edge] > 0.0 { ((want - done) / lens[edge]).clamp(0.0, 1.0) } else { 0.0 };
        out.push(add(pts[edge], scale(sub(pts[edge + 1], pts[edge]), t)));
    }
    out.push(pts[pts.len() - 1]);
    Ok(out)
}

/// Re-point bone targets through `map` (original → copy).
fn retarget(kind: &mut ConstraintKind, map: &BTreeMap<u32, u32>, sk: SkeletonId) {
    let fix = |t: &mut bw_ir::Target| {
        if let bw_ir::Target::Bone { skeleton, bone } = t
            && *skeleton == sk
            && let Some(&n) = map.get(bone)
        {
            *bone = n;
        }
    };
    match kind {
        ConstraintKind::TwoBoneIk { target, pole } => {
            fix(target);
            if let Some(p) = pole {
                fix(p);
            }
        }
        ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => fix(target),
        ConstraintKind::Aim { target, up_target, .. } => {
            fix(target);
            if let Some(u) = up_target {
                fix(u);
            }
        }
        ConstraintKind::CopyTransform { source, .. } => fix(source),
        ConstraintKind::ChildOf { spaces, .. } => spaces.iter_mut().for_each(fix),
        _ => {}
    }
}

fn plane_of(scene: &IrScene) -> Result<(Vec3, f64), TemplateError> {
    let s = &scene.rig.symmetry;
    let n = normalize(s.normal).ok_or_else(|| TemplateError::Target { message: "the scene's symmetry normal is zero".to_string() })?;
    Ok((n, s.offset))
}

/// Generate `modules` (indices into `t.modules`, ascending) onto `target`.
fn run(scene: &IrScene, t: &Template, res: &Resolved, landmarks: &LandmarkPositions, target: &Target, group: Vec<usize>, opts: &AttachOptions) -> Result<Generated, TemplateError> {
    let plane = plane_of(scene)?;
    let k = res.size / t.reference_size;
    let mut work = scene.clone();
    let mut pre = Vec::new();
    let (sk, root_parent, origin) = match target {
        Target::NewSkeleton { name } => {
            if name.trim().is_empty() {
                return Err(TemplateError::Target { message: "the new skeleton needs a name".to_string() });
            }
            let id = work.next_skeleton_id();
            let skeleton = IrSkeleton { id, name: name.clone(), bones: Vec::new(), root_count: 0 };
            let cmd = Cmd::AddSkeleton { skeleton };
            cmd.clone().apply(&mut work).map_err(|e| TemplateError::Target { message: e.to_string() })?;
            pre.push(cmd);
            (id, None, [0.0; 3])
        }
        Target::Attach { skeleton, bone } => {
            let sk = work.skeleton(*skeleton).ok_or_else(|| TemplateError::Target { message: format!("skeleton {skeleton} does not exist") })?;
            let i = sk.index_of(*bone).ok_or_else(|| TemplateError::Target { message: format!("bone {bone} does not exist in skeleton {skeleton}") })?;
            let w = sk.world_rest_matrices()[i];
            let origin = if opts.from_head { head_of(&w) } else { tail_of(&w, sk.bones[i].length) };
            (*skeleton, Some(*bone), origin)
        }
    };
    // A module whose parent is not in the group becomes a root of the
    // group: it hangs from the chosen bone instead.
    let ids: BTreeSet<&str> = group.iter().map(|&i| t.modules[i].id.as_str()).collect();
    let mut detached = Vec::new();
    for &i in &group {
        let m = &t.modules[i];
        if let Some(a) = &m.attach {
            let (pid, _, _) = parse_attach(a).map_err(|e| module_err(&m.id, format!("attach: {e}")))?;
            if !ids.contains(pid) {
                detached.push(i);
            }
        }
    }
    let owned;
    let mut detach_notes = Vec::new();
    let t = if detached.is_empty() {
        t
    } else {
        let mut c = t.clone();
        for &i in &detached {
            detach_notes.push(format!("module '{}' normally attaches to '{}'; it was attached to the chosen bone instead", c.modules[i].id, c.modules[i].attach.as_deref().unwrap_or("")));
            c.modules[i].attach = None;
        }
        owned = c;
        &owned
    };
    let frame = match target {
        Target::NewSkeleton { .. } => Frame::IDENTITY,
        Target::Attach { .. } => {
            let identity_fit = Fit::new(t, k, &LandmarkPositions::new(), plane, &Frame::IDENTITY)?;
            let root = group.iter().map(|&i| &t.modules[i]).find(|m| m.attach.is_none());
            let anchor = match root.and_then(|m| m.path.first()) {
                Some(PathPoint::Landmark(n)) => identity_fit.default_of(n).unwrap_or(origin),
                Some(PathPoint::Free(f)) => scale(f.at, k),
                _ => origin,
            };
            let (axis, deg) = opts.rotation.unwrap_or(([0.0, 1.0, 0.0], 0.0));
            Frame { shift: add(sub(origin, anchor), opts.shift), axis, angle: deg.to_radians(), pivot: origin }
        }
    };
    // Placed landmarks given through the options are absolute too.
    let mut merged = landmarks.clone();
    merged.extend(opts.landmarks.iter().map(|(n, p)| (n.clone(), *p)));
    let fit = Fit::new(t, k, &merged, plane, &frame)?;
    let names: BTreeSet<String> = work.skeleton(sk).map(|s| s.bones.iter().map(|b| b.name.clone()).collect()).unwrap_or_default();
    let cnames: BTreeSet<String> = work.rig.constraints.iter().map(|c| c.name.clone()).collect();
    let mut g = Gen {
        t,
        res,
        opts,
        group: group.clone(),
        notes: fit.notes.iter().cloned().chain(detach_notes).collect(),
        fit,
        frame,
        k,
        plane,
        work,
        sk,
        root_parent,
        origin,
        cmds: Vec::new(),
        created: Vec::new(),
        states: BTreeMap::new(),
        info: BTreeMap::new(),
        extras: Vec::new(),
        names,
        cnames,
        renamed: Vec::new(),
        reports: BTreeMap::new(),
    };
    for c in pre {
        g.cmds.push(c);
    }
    for &mi in &group {
        g.gen_module(mi)?;
    }
    for &mi in group.iter().rev() {
        g.repeat(mi)?;
    }
    if t.selection_sets {
        g.selection_sets();
    }
    if !g.renamed.is_empty() {
        let (a, b) = g.renamed[0].clone();
        let n = g.renamed.len();
        g.note(format!("{n} bone name(s) already existed and were made unique (e.g. '{a}' became '{b}')"));
    }
    let mut modules = Vec::new();
    for &mi in &group {
        let id = &t.modules[mi].id;
        let mut r = g.reports.remove(id).unwrap_or_else(|| ModuleReport { module: id.clone(), bones: 0, skipped: None });
        r.bones = g.info.values().filter(|i| i.module == *id).count();
        modules.push(r);
    }
    let label = match target {
        Target::NewSkeleton { .. } => format!("template:{}", t.id),
        Target::Attach { .. } => format!("attach:{}", t.id),
    };
    Ok(Generated { cmd: Cmd::Batch { label, cmds: g.cmds }, skeleton: sk, created: g.created, notes: g.notes, modules })
}

impl Gen<'_> {
    /// One selection set per module; a name that already exists is left alone.
    fn selection_sets(&mut self) {
        let mut by_module: BTreeMap<String, Vec<bw_ir::BoneKey>> = BTreeMap::new();
        for (&b, info) in &self.info {
            by_module.entry(info.module.clone()).or_default().push(bw_ir::BoneKey { skeleton: self.sk, bone: b });
        }
        for (module, bones) in by_module {
            let name = match &self.opts.label {
                Some(l) => format!("{module}_{l}"),
                None => module,
            };
            if self.work.rig.selection_sets.iter().any(|s| s.name == name) {
                self.note(format!("selection set '{name}' already exists and was left unchanged"));
                continue;
            }
            let cmd = Cmd::SetSelectionSet { name: name.clone(), set: Some(SelectionSet { name, bones }), index: None };
            if let Err(e) = self.apply(cmd) {
                self.note(format!("selection set not created: {e}"));
            }
        }
    }
}

/// Generate a whole template.
///
/// `params` are checked against the template's declarations; `landmarks`
/// are the positions the user placed (all others stay at their defaults).
pub fn generate(scene: &IrScene, template: &Template, params: &crate::params::ParamValues, landmarks: &LandmarkPositions, target: Target) -> Result<Generated, TemplateError> {
    let issues = template.validate();
    if !issues.is_empty() {
        return Err(TemplateError::Invalid { source: template.id.clone(), issues });
    }
    let res = template.resolve_params(params)?;
    run(scene, template, &res, landmarks, &target, (0..template.modules.len()).collect(), &AttachOptions::default())
}

/// Drop the modules `module_ids` of `template` (and nothing else) onto
/// `bone`. Modules without an `attach` hang from `bone`; the others attach
/// to modules of the group. See [`AttachOptions`].
pub fn attach_group(scene: &IrScene, skeleton: SkeletonId, bone: u32, template: &Template, module_ids: &[&str], params: &crate::params::ParamValues, opts: &AttachOptions) -> Result<Generated, TemplateError> {
    let issues = template.validate();
    if !issues.is_empty() {
        return Err(TemplateError::Invalid { source: template.id.clone(), issues });
    }
    let mut group = Vec::new();
    for id in module_ids {
        let i = template.modules.iter().position(|m| m.id == *id).ok_or_else(|| TemplateError::Module { module: (*id).to_string(), message: format!("template '{}' has no such module", template.id) })?;
        if !group.contains(&i) {
            group.push(i);
        }
    }
    if group.is_empty() {
        return Err(TemplateError::Target { message: "no modules to attach".to_string() });
    }
    group.sort_unstable();
    let res = template.resolve_params(params)?;
    run(scene, template, &res, &opts.landmarks, &Target::Attach { skeleton, bone }, group, opts)
}

/// Drop one module on `bone`. The module's parameters come from `params`
/// as they are (a lone module has no declarations), `size` defaulting to
/// 1 m; its path should use offsets from the attach point, or landmarks
/// given in `opts.landmarks`.
pub fn attach_module(scene: &IrScene, skeleton: SkeletonId, bone: u32, module: &Module, params: &crate::params::ParamValues, opts: &AttachOptions) -> Result<Generated, TemplateError> {
    let mut m = module.clone();
    m.attach = None;
    let res = Resolved::raw(params)?;
    let landmarks: Vec<crate::model::LandmarkDecl> = opts.landmarks.keys().map(|n| crate::model::LandmarkDecl { name: n.clone(), pos: opts.landmarks[n], mirror: None, label: String::new() }).collect();
    let t = Template {
        format: crate::model::FORMAT.to_string(),
        id: format!("module-{}", m.id),
        name: m.id.clone(),
        family: "module".to_string(),
        description: String::new(),
        reference_size: 1.0,
        naming: res.naming,
        selection_sets: true,
        parameters: Vec::new(),
        landmarks,
        modules: vec![m],
        export: Default::default(),
    };
    // Landmarks given in the options are authored defaults here, already
    // absolute: no shift, no scale.
    let opts2 = AttachOptions { landmarks: LandmarkPositions::new(), ..opts.clone() };
    let res = Resolved { size: res.size, ..res };
    let t = Template { reference_size: res.size, ..t };
    run(scene, &t, &res, &LandmarkPositions::new(), &Target::Attach { skeleton, bone }, vec![0], &opts2)
}
