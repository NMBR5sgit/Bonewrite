//! Template validation: every problem is reported with its path.

use std::collections::BTreeSet;

use bw_math::length;

use crate::error::TemplateIssue;
use crate::model::{Angle, ConstraintSpec, FORMAT, ModuleKind, ParamDecl, ParamKind, PathPoint, SegSel, Template};
use crate::params::Num;
use crate::params::{Cond, ParamValue};

/// Constraint types a module may emit.
pub const MODULE_CONSTRAINTS: [&str; 7] = ["limit_rotation", "hinge", "ball", "slider", "aim", "fixed", "driver"];

/// Names every template can read besides its own parameters.
pub const IMPLICIT_PARAMS: [&str; 2] = ["size", "naming"];

/// Largest number of segments / repeats a template may ask for.
pub const MAX_COUNT: i64 = 512;

/// Which bone of an attach module a module hangs from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachSel {
    Nearest,
    First,
    Last,
    /// 0-based.
    Index(usize),
}

/// Parses `"module"`, `"module@sel"` or `"module@sel@t"` where `t` is a
/// fraction in 0..=1 along the selected bone (0 = head, 1 = tail; the tail
/// is the default). Returns (module id, bone selector, optional fraction).
pub(crate) fn parse_attach(spec: &str) -> Result<(&str, AttachSel, Option<f64>), String> {
    let (id, sel) = match spec.split_once('@') {
        Some((id, sel)) => (id, Some(sel)),
        None => (spec, None),
    };
    let (sel_str, t_str) = match sel {
        Some(s) => match s.split_once('@') {
            Some((s, t)) => (s, Some(t)),
            None => (s, None),
        },
        None => ("nearest", None),
    };
    let sel = match sel_str {
        "nearest" => AttachSel::Nearest,
        "first" => AttachSel::First,
        "last" => AttachSel::Last,
        n => match n.parse::<usize>() {
            Ok(k) if k >= 1 => AttachSel::Index(k - 1),
            _ => return Err(format!("'{n}' is not first, last, nearest or a 1-based index")),
        },
    };
    let t = match t_str {
        Some(t) => {
            let v: f64 = t.parse().map_err(|_| format!("'{t}' is not a fraction in 0..=1"))?;
            if !(0.0..=1.0).contains(&v) {
                return Err(format!("'{t}' is not a fraction in 0..=1"));
            }
            Some(v)
        }
        None => None,
    };
    if id.is_empty() {
        return Err("attach names no module".to_string());
    }
    Ok((id, sel, t))
}

fn valid_id(s: &str, extra: &[char]) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || extra.contains(&c))
}

const TOKENS: [&str; 7] = ["name", "seg", "n", "n2", "i", "i2", "side"];

/// Checks a name pattern's `{token}`s.
pub(crate) fn check_pattern(p: &str) -> Result<(), String> {
    let mut rest = p;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { return Err(format!("pattern '{p}' has an unclosed '{{'")) };
        let tok = &rest[open + 1..open + close];
        if !TOKENS.contains(&tok) {
            return Err(format!("pattern '{p}' has unknown token '{{{tok}}}' (use {})", TOKENS.map(|t| format!("{{{t}}}")).join(", ")));
        }
        rest = &rest[open + close + 1..];
    }
    if rest.contains('}') {
        return Err(format!("pattern '{p}' has an unmatched '}}'"));
    }
    if p.trim().is_empty() {
        return Err("pattern is empty".to_string());
    }
    Ok(())
}

struct Ctx<'a> {
    t: &'a Template,
    issues: Vec<TemplateIssue>,
    landmarks: BTreeSet<String>,
}

impl Ctx<'_> {
    fn bad(&mut self, path: impl Into<String>, msg: impl Into<String>) {
        self.issues.push(TemplateIssue::new(path, msg));
    }

    fn param_kind(&self, name: &str) -> Option<ParamKind> {
        match name {
            "size" => Some(ParamKind::Float),
            "naming" => Some(ParamKind::Enum),
            _ => self.t.param(name).map(|p| p.kind),
        }
    }

    fn check_num(&mut self, path: &str, n: &Num, min: f64, max: f64, whole: bool) {
        match n.params() {
            Err(e) => self.bad(path, e),
            Ok(names) => {
                for name in names {
                    match self.param_kind(&name) {
                        None => self.bad(path, format!("unknown parameter '{name}'")),
                        Some(ParamKind::Int | ParamKind::Float) => {}
                        Some(_) => self.bad(path, format!("parameter '{name}' is not a number")),
                    }
                }
            }
        }
        if let Some(v) = n.literal() {
            if !(min..=max).contains(&v) {
                self.bad(path, format!("{v} is outside {min}..={max}"));
            } else if whole && v.fract() != 0.0 {
                self.bad(path, format!("{v} must be a whole number"));
            }
        }
    }

    fn check_point(&mut self, path: &str, p: &PathPoint) {
        match p {
            PathPoint::Landmark(n) => {
                if !self.landmarks.contains(n) {
                    self.bad(path, format!("unknown landmark '{n}'"));
                }
            }
            PathPoint::Offset(v) => self.finite(path, v),
            PathPoint::Free(f) => {
                self.finite(path, &f.at);
                for n in &f.fit {
                    if !self.landmarks.contains(n) {
                        self.bad(path, format!("fit names unknown landmark '{n}'"));
                    }
                }
            }
        }
    }

    fn finite(&mut self, path: &str, v: &[f64]) {
        if v.iter().any(|x| !x.is_finite()) {
            self.bad(path, "values must be finite numbers");
        }
    }

    fn range(&mut self, path: &str, r: [f64; 2]) {
        if !(r[0].is_finite() && r[1].is_finite() && r[0] <= r[1]) {
            self.bad(path, format!("range [{}, {}] must be finite with min <= max", r[0], r[1]));
        }
    }

    fn constraint(&mut self, path: &str, c: &ConstraintSpec) {
        if !MODULE_CONSTRAINTS.contains(&c.kind.as_str()) {
            self.bad(format!("{path}.type"), format!("unknown constraint type '{}' (use {})", c.kind, MODULE_CONSTRAINTS.join(", ")));
            return;
        }
        match &c.on {
            SegSel::Name(n) if !["all", "first", "last", "odd", "even"].contains(&n.as_str()) => self.bad(format!("{path}.on"), format!("'{n}' is not all, first, last, odd, even, a number or a list")),
            SegSel::One(0) => self.bad(format!("{path}.on"), "segments are 1-based"),
            SegSel::List(l) if l.is_empty() || l.contains(&0) => self.bad(format!("{path}.on"), "needs 1-based segment numbers"),
            _ => {}
        }
        for (key, axis) in [("axis", c.axis), ("axis_local", c.axis_local)] {
            if let Some(a) = axis
                && !(a.iter().all(|v| v.is_finite()) && length(a) > 1e-9)
            {
                self.bad(format!("{path}.{key}"), "axis must be a non-zero vector");
            }
        }
        for (key, r) in [("limits", c.limits), ("x", c.x), ("y", c.y), ("z", c.z), ("twist", c.twist)] {
            if let Some(r) = r {
                self.range(&format!("{path}.{key}"), r);
            }
        }
        if let Some(i) = c.influence
            && !(0.0..=1.0).contains(&i)
        {
            self.bad(format!("{path}.influence"), format!("{i} is outside 0..=1"));
        }
        if let Some(s) = c.swing
            && !(s.is_finite() && (0.0..=180.0).contains(&s))
        {
            self.bad(format!("{path}.swing"), format!("{s} is outside 0..=180 degrees"));
        }
        match c.kind.as_str() {
            "hinge" if c.axis.is_none() && c.axis_local.is_none() => self.bad(path, "a hinge needs axis or axis_local"),
            "slider" if c.axis.is_none() => self.bad(path, "a slider needs axis"),
            "aim" => match &c.target_landmark {
                None => self.bad(path, "an aim constraint needs target_landmark"),
                Some(n) if !self.landmarks.contains(n) => self.bad(format!("{path}.target_landmark"), format!("unknown landmark '{n}'")),
                _ => {}
            },
            "driver" => {
                match &c.source_attach {
                    None => self.bad(path, "a driver needs source_attach (module@selector)"),
                    Some(sa) => {
                        if let Err(e) = parse_attach(sa) {
                            self.bad(format!("{path}.source_attach"), e);
                        }
                    }
                }
                match c.channel.as_deref() {
                    None | Some("rot_x") | Some("rot_y") | Some("rot_z") | Some("trans_x") | Some("trans_y") | Some("trans_z") => {}
                    Some(o) => self.bad(format!("{path}.channel"), format!("'{o}' is not rot_x, rot_y, rot_z, trans_x, trans_y or trans_z")),
                }
                if let Some(r) = c.ratio
                    && !r.is_finite()
                {
                    self.bad(format!("{path}.ratio"), "must be finite");
                }
            }
            _ => {}
        }
    }
}

fn decl_issues(ctx: &mut Ctx<'_>, i: usize, p: &ParamDecl) {
    let path = format!("parameters[{i}]");
    if !valid_id(&p.name, &[]) || p.name.starts_with(|c: char| c.is_ascii_digit()) {
        ctx.bad(format!("{path}.name"), format!("'{}' is not a valid parameter name", p.name));
    }
    if IMPLICIT_PARAMS.contains(&p.name.as_str()) {
        ctx.bad(format!("{path}.name"), format!("'{}' is reserved (it exists in every template)", p.name));
    }
    if ctx.t.parameters[..i].iter().any(|q| q.name == p.name) {
        ctx.bad(format!("{path}.name"), format!("duplicate parameter '{}'", p.name));
    }
    for (key, v) in [("min", p.min), ("max", p.max)] {
        if v.is_some_and(|v| !v.is_finite()) {
            ctx.bad(format!("{path}.{key}"), "must be finite");
        }
    }
    if let (Some(a), Some(b)) = (p.min, p.max)
        && a > b
    {
        ctx.bad(&path, format!("min {a} is above max {b}"));
    }
    match (p.kind, &p.default) {
        (ParamKind::Int, ParamValue::Int(v)) => {
            let v = *v as f64;
            if p.min.is_some_and(|m| v < m) || p.max.is_some_and(|m| v > m) {
                ctx.bad(format!("{path}.default"), format!("{v} is outside the declared range"));
            }
            if let Some(s) = p.step {
                if s < 1 {
                    ctx.bad(format!("{path}.step"), "step must be at least 1");
                } else if (v - p.min.unwrap_or(0.0)).rem_euclid(s as f64) != 0.0 {
                    ctx.bad(format!("{path}.default"), format!("{v} is not min + k*{s}"));
                }
            }
        }
        (ParamKind::Float, ParamValue::Int(_) | ParamValue::Float(_)) => {
            let v = p.default.as_f64().unwrap_or(f64::NAN);
            if !v.is_finite() || p.min.is_some_and(|m| v < m) || p.max.is_some_and(|m| v > m) {
                ctx.bad(format!("{path}.default"), format!("{v} is not a finite number inside the declared range"));
            }
        }
        (ParamKind::Bool, ParamValue::Bool(_)) => {}
        (ParamKind::Enum, ParamValue::Str(s)) => {
            if !p.options.contains(s) {
                ctx.bad(format!("{path}.default"), format!("'{s}' is not one of the options"));
            }
        }
        (kind, v) => ctx.bad(format!("{path}.default"), format!("a {} default is {:?}, not {kind:?}", v.type_name(), v)),
    }
    if p.kind == ParamKind::Enum && p.options.is_empty() {
        ctx.bad(format!("{path}.options"), "an enum needs options");
    }
    if p.kind != ParamKind::Enum && !p.options.is_empty() {
        ctx.bad(format!("{path}.options"), "options only apply to enum parameters");
    }
    if p.kind != ParamKind::Int && p.step.is_some() {
        ctx.bad(format!("{path}.step"), "step only applies to int parameters");
    }
    if matches!(p.kind, ParamKind::Bool | ParamKind::Enum) && (p.min.is_some() || p.max.is_some()) {
        ctx.bad(&path, "min/max only apply to numbers");
    }
}

fn static_segments(m: &crate::model::Module) -> Option<usize> {
    match &m.segments {
        None => Some(m.path.len().saturating_sub(1)),
        Some(n) => n.literal().map(|v| v as usize),
    }
}

impl Template {
    /// Every rule violation in the template, in file order. Empty = valid.
    pub fn validate(&self) -> Vec<TemplateIssue> {
        let mut landmarks = BTreeSet::new();
        let mut ctx = Ctx { t: self, issues: Vec::new(), landmarks: BTreeSet::new() };
        if self.format != FORMAT {
            ctx.bad("format", format!("'{}' is not '{FORMAT}'", self.format));
        }
        if !valid_id(&self.id, &['-']) || self.id.chars().any(|c| c.is_ascii_uppercase()) {
            ctx.bad("id", format!("'{}' must be lowercase letters, digits, '_' or '-'", self.id));
        }
        if self.name.trim().is_empty() {
            ctx.bad("name", "must not be empty");
        }
        if self.family.trim().is_empty() {
            ctx.bad("family", "must not be empty");
        }
        if !(self.reference_size.is_finite() && self.reference_size > 0.0) {
            ctx.bad("reference_size", format!("{} must be a positive number", self.reference_size));
        }
        for (i, p) in self.parameters.iter().enumerate() {
            decl_issues(&mut ctx, i, p);
        }

        for (i, l) in self.landmarks.iter().enumerate() {
            let path = format!("landmarks[{i}]");
            if !valid_id(&l.name, &['.', '-']) {
                ctx.bad(format!("{path}.name"), format!("'{}' is not a valid landmark name", l.name));
            }
            if !landmarks.insert(l.name.clone()) {
                ctx.bad(format!("{path}.name"), format!("duplicate landmark '{}'", l.name));
            }
            if l.pos.iter().any(|v| !v.is_finite()) {
                ctx.bad(format!("{path}.pos"), "values must be finite numbers");
            }
            if let Some(m) = &l.mirror {
                if *m == l.name {
                    ctx.bad(format!("{path}.mirror"), "a landmark cannot mirror itself");
                } else if !landmarks.insert(m.clone()) {
                    ctx.bad(format!("{path}.mirror"), format!("duplicate landmark '{m}'"));
                }
            }
        }
        ctx.landmarks = landmarks;

        if self.modules.is_empty() {
            ctx.bad("modules", "a template needs at least one module");
        }
        let mut seen: Vec<&str> = Vec::new();
        for (i, m) in self.modules.iter().enumerate() {
            let path = format!("modules[{i}]");
            if !valid_id(&m.id, &[]) {
                ctx.bad(format!("{path}.id"), format!("'{}' is not a valid module id (letters, digits, '_')", m.id));
            }
            if seen.contains(&m.id.as_str()) {
                ctx.bad(format!("{path}.id"), format!("duplicate module id '{}'", m.id));
            }
            if m.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
                ctx.bad(format!("{path}.name"), "must not be empty");
            }
            if let Some(w) = &m.when {
                match Cond::parse(w) {
                    Err(e) => ctx.bad(format!("{path}.when"), e),
                    Ok(c) => match (ctx.param_kind(c.param()), self.param(c.param())) {
                        (None, _) => ctx.bad(format!("{path}.when"), format!("unknown parameter '{}'", c.param())),
                        (Some(_), decl) => {
                            let probe = decl.map_or_else(|| ParamValue::Float(1.0), |d| d.default.clone());
                            if let Err(e) = c.eval(&probe) {
                                ctx.bad(format!("{path}.when"), e);
                            }
                        }
                    },
                }
            }
            let mut attach_nearest = false;
            let mut mirrored_ancestor = None;
            if let Some(a) = &m.attach {
                match parse_attach(a) {
                    Err(e) => ctx.bad(format!("{path}.attach"), e),
                    Ok((id, sel, _)) => {
                        attach_nearest = sel == AttachSel::Nearest;
                        if id == m.id {
                            ctx.bad(format!("{path}.attach"), format!("module '{id}' attaches to itself"));
                        } else if let Some(parent) = seen.iter().position(|s| *s == id) {
                            mirrored_ancestor = ancestor_mirror(self, parent);
                            if let (AttachSel::Index(k), Some(n)) = (sel, static_segments(&self.modules[parent]))
                                && k >= n
                            {
                                ctx.bad(format!("{path}.attach"), format!("module '{id}' has only {n} bone(s) per instance, not {}", k + 1));
                            }
                        } else if self.module(id).is_some() {
                            ctx.bad(format!("{path}.attach"), format!("module '{id}' is declared after '{}'; a module can only attach to an earlier one", m.id));
                        } else {
                            ctx.bad(format!("{path}.attach"), format!("unknown module '{id}'"));
                        }
                    }
                }
            }
            if m.path.len() < 2 {
                ctx.bad(format!("{path}.path"), "a chain needs at least two points");
            }
            for (k, p) in m.path.iter().enumerate() {
                ctx.check_point(&format!("{path}.path[{k}]"), p);
            }
            if attach_nearest && matches!(m.path.first(), Some(PathPoint::Offset(_))) {
                ctx.bad(format!("{path}.path[0]"), "attaching to the nearest bone needs the first point to be a landmark or a free point (an offset has no position before the attach bone is known); use @first, @last or @N");
            }
            if let Some(s) = &m.segments {
                ctx.check_num(&format!("{path}.segments"), s, 1.0, MAX_COUNT as f64, true);
            }
            if let Some(s) = &m.length_scale {
                ctx.check_num(&format!("{path}.length_scale"), s, 1e-3, 1e3, false);
            }
            if let (Some(n), true) = (static_segments(m), !m.segment_names.is_empty())
                && m.segment_names.len() > n
            {
                ctx.bad(format!("{path}.segment_names"), format!("{} names for {n} segment(s)", m.segment_names.len()));
            }
            if m.segment_names.iter().any(|s| s.trim().is_empty()) {
                ctx.bad(format!("{path}.segment_names"), "names must not be empty");
            }
            if let Some(p) = &m.pattern
                && let Err(e) = check_pattern(p)
            {
                ctx.bad(format!("{path}.pattern"), e);
            }
            if m.tags.iter().any(|t| t.trim().is_empty()) {
                ctx.bad(format!("{path}.tags"), "tags must not be empty");
            }
            if let Some(d) = &m.display
                && d.size.is_some_and(|s| !(s.is_finite() && s > 0.0))
            {
                ctx.bad(format!("{path}.display.size"), "must be a positive number");
            }
            if let Some(r) = &m.repeat {
                let rp = format!("{path}.repeat");
                if let Some(c) = &r.count {
                    ctx.check_num(&format!("{rp}.count"), c, 0.0, MAX_COUNT as f64, true);
                }
                if let Some(s) = r.step {
                    ctx.finite(&format!("{rp}.step"), &s);
                }
                if let Some(a) = r.axis
                    && !(a.iter().all(|v| v.is_finite()) && length(a) > 1e-9)
                {
                    ctx.bad(format!("{rp}.axis"), "axis must be a non-zero vector");
                }
                match &r.angle {
                    Some(Angle::Even(s)) if s != "even" => ctx.bad(format!("{rp}.angle"), format!("'{s}' is not a number of degrees or \"even\"")),
                    Some(Angle::Degrees(d)) if !d.is_finite() => ctx.bad(format!("{rp}.angle"), "must be finite"),
                    _ => {}
                }
                if let Some(c) = &r.center {
                    ctx.check_point(&format!("{rp}.center"), c);
                }
                if r.mirror
                    && let Some(anc) = mirrored_ancestor
                {
                    ctx.bad(format!("{rp}.mirror"), format!("ancestor module '{anc}' is already mirrored; mirroring again would double the copies"));
                }
            }
            if let Some(ik) = &m.ik {
                let ip = format!("{path}.ik");
                let n = static_segments(m);
                if ik.at == Some(0) || ik.chain == Some(0) {
                    ctx.bad(&ip, "segment numbers are 1-based");
                }
                if let (Some(at), Some(n)) = (ik.at, n)
                    && at as usize > n
                {
                    ctx.bad(format!("{ip}.at"), format!("segment {at} of {n}"));
                }
                if ik.kind == crate::model::IkKind::TwoBone {
                    if ik.at.is_some_and(|a| a < 2) || (ik.at.is_none() && n.is_some_and(|n| n < 2)) {
                        ctx.bad(&ip, "a two-bone IK needs the owner to be segment 2 or later");
                    }
                } else if ik.pole.is_some() {
                    ctx.bad(format!("{ip}.pole"), "only a two-bone IK has a pole");
                }
                if let Some(p) = ik.pole {
                    ctx.finite(&format!("{ip}.pole"), &p);
                }
                if let Some(p) = &ik.pattern
                    && let Err(e) = check_pattern(p)
                {
                    ctx.bad(format!("{ip}.pattern"), e);
                }
            }
            for (k, c) in m.constraints.iter().enumerate() {
                ctx.constraint(&format!("{path}.constraints[{k}]"), c);
            }
            for (std, names) in &m.standard_map {
                if !self.export.standards.contains(std) {
                    ctx.bad(format!("{path}.standard_map.{std}"), format!("'{std}' is not listed in export.standards"));
                }
                if names.is_empty() {
                    ctx.bad(format!("{path}.standard_map.{std}"), "needs at least one name");
                }
            }
            if m.kind == ModuleKind::Control && m.deform == Some(true) {
                ctx.bad(format!("{path}.deform"), "control modules never deform");
            }
            seen.push(&m.id);
        }
        ctx.issues
    }
}

/// The nearest ancestor of module `index` that repeats with mirror.
fn ancestor_mirror(t: &Template, index: usize) -> Option<String> {
    let mut cur = Some(index);
    while let Some(i) = cur {
        let m = &t.modules[i];
        if m.repeat.as_ref().is_some_and(|r| r.mirror) {
            return Some(m.id.clone());
        }
        cur = m.attach.as_deref().and_then(|a| parse_attach(a).ok()).and_then(|(id, _, _)| t.modules.iter().position(|x| x.id == id)).filter(|p| *p < i);
    }
    None
}

#[cfg(test)]
mod parse_attach_tests {
    use super::{AttachSel, parse_attach};

    #[test]
    fn bare_module_is_nearest_without_fraction() {
        assert_eq!(parse_attach("arm").unwrap(), ("arm", AttachSel::Nearest, None));
        assert_eq!(parse_attach("arm@nearest").unwrap(), ("arm", AttachSel::Nearest, None));
    }

    #[test]
    fn selectors() {
        assert_eq!(parse_attach("arm@first").unwrap(), ("arm", AttachSel::First, None));
        assert_eq!(parse_attach("arm@last").unwrap(), ("arm", AttachSel::Last, None));
        assert_eq!(parse_attach("arm@3").unwrap(), ("arm", AttachSel::Index(2), None));
    }

    #[test]
    fn fractions_attach_at_a_point_along_the_bone() {
        assert_eq!(parse_attach("arm@2@0.5").unwrap(), ("arm", AttachSel::Index(1), Some(0.5)));
        assert_eq!(parse_attach("arm@first@0").unwrap(), ("arm", AttachSel::First, Some(0.0)));
        assert_eq!(parse_attach("arm@last@1").unwrap(), ("arm", AttachSel::Last, Some(1.0)));
        assert_eq!(parse_attach("arm@nearest@0.5").unwrap(), ("arm", AttachSel::Nearest, Some(0.5)));
    }

    #[test]
    fn bad_fractions_and_selectors() {
        assert!(parse_attach("arm@2@1.5").is_err());
        assert!(parse_attach("arm@2@-0.1").is_err());
        assert!(parse_attach("arm@2@abc").is_err());
        assert!(parse_attach("arm@0").is_err());
        assert!(parse_attach("@first").is_err());
    }
}
