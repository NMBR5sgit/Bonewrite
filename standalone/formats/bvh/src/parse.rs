//! BVH text → [`Document`]. Pure (no ABI types), iterative (no recursion
//! on file nesting), bounded by [`MAX_JOINTS`], [`MAX_DEPTH`],
//! [`MAX_FRAMES`] and [`MAX_VALUES`], and never panics on any input.
//!
//! Grammar accepted (keywords case-insensitive):
//!
//! ```text
//! HIERARCHY
//! ROOT <name>   { OFFSET x y z  CHANNELS n <ch>...  (JOINT <name> {...} | End Site { OFFSET x y z })* }
//! (ROOT ...)*                       // several ROOTs = a multi-root skeleton
//! MOTION
//! Frames: <n>
//! Frame Time: <seconds>
//! <n * total-channel-count numbers>
//! ```
//!
//! Joint names are the rest of the `ROOT`/`JOINT` line (they may contain
//! spaces); a trailing `{` on that line is accepted. OFFSET and CHANNELS
//! may come in either order but before any child. Motion values are read
//! as one whitespace-separated stream (line breaks are not significant);
//! a short stream keeps only complete frames and records what is missing.

/// Joints (ROOT + JOINT) per file.
pub const MAX_JOINTS: usize = 65_536;
/// Nesting depth of `{ }` blocks.
pub const MAX_DEPTH: usize = 1_024;
/// Declared `Frames:`.
pub const MAX_FRAMES: u64 = 10_000_000;
/// Declared frames × channels (bounds memory: 8 M values = 64 MB).
pub const MAX_VALUES: u64 = 8_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Pos(usize),
    Rot(usize),
    Scale(usize),
}

impl Channel {
    pub fn parse(s: &str) -> Option<Channel> {
        let l = s.to_ascii_lowercase();
        let (axis, kind) = l.split_at_checked(1)?;
        let a = match axis {
            "x" => 0,
            "y" => 1,
            "z" => 2,
            _ => return None,
        };
        match kind {
            "position" => Some(Channel::Pos(a)),
            "rotation" => Some(Channel::Rot(a)),
            "scale" => Some(Channel::Scale(a)),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        const P: [&str; 3] = ["Xposition", "Yposition", "Zposition"];
        const R: [&str; 3] = ["Xrotation", "Yrotation", "Zrotation"];
        const S: [&str; 3] = ["Xscale", "Yscale", "Zscale"];
        match self {
            Channel::Pos(a) => P[a],
            Channel::Rot(a) => R[a],
            Channel::Scale(a) => S[a],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Joint {
    pub name: String,
    pub parent: Option<usize>,
    /// In file units.
    pub offset: [f64; 3],
    pub channels: Vec<Channel>,
    /// Index of this joint's first value within a frame.
    pub first_value: usize,
    /// First End Site offset (file units).
    pub end_site: Option<[f64; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    pub frames_declared: u64,
    pub frame_time: f64,
    /// Complete frames only, `frames * channel_count` values.
    pub values: Vec<f64>,
    pub frames: usize,
    /// Values of an incomplete last frame (not kept).
    pub partial_values: usize,
    /// Tokens after the declared frames (not read).
    pub extra_tokens: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub joints: Vec<Joint>,
    pub channel_count: usize,
    pub motion: Option<Motion>,
    /// End Sites after the first one of a joint (offsets not kept).
    pub extra_end_sites: usize,
    /// Joints whose name was empty and was generated.
    pub generated_names: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub code: &'static str,
    pub message: String,
}

fn fail<T>(code: &'static str, message: String) -> Result<T, ParseError> {
    Err(ParseError { code, message })
}

/// Line number of a byte position, computed only when formatted (error
/// messages), so scanning stays linear.
#[derive(Clone, Copy)]
struct Ln<'a>(&'a str, usize);

impl std::fmt::Display for Ln<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = 1 + self.0.as_bytes()[..self.1.min(self.0.len())].iter().filter(|&&b| b == b'\n').count();
        write!(f, "{n}")
    }
}

/// Byte cursor with line tracking.
struct Cur<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Cur<'a> {
    fn line(&self) -> Ln<'a> {
        Ln(self.s, self.pos)
    }
    fn skip_ws(&mut self) {
        let b = self.s.as_bytes();
        while self.pos < b.len() && b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn next(&mut self) -> Option<&'a str> {
        self.skip_ws();
        let b = self.s.as_bytes();
        let start = self.pos;
        while self.pos < b.len() && !b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        // Token boundaries are ASCII whitespace, so they are char boundaries.
        (self.pos > start).then(|| &self.s[start..self.pos])
    }

    /// Rest of the current line (trimmed); the cursor moves past it.
    fn rest_of_line(&mut self) -> &'a str {
        let b = self.s.as_bytes();
        let start = self.pos;
        while self.pos < b.len() && b[self.pos] != b'\n' {
            self.pos += 1;
        }
        self.s[start..self.pos].trim()
    }
}

fn number(c: &mut Cur<'_>, what: &str) -> Result<f64, ParseError> {
    match c.next() {
        None => fail("BVH_TRUNCATED", format!("line {}: file ends where {what} was expected", c.line())),
        Some(t) => match t.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(v),
            _ => fail("BVH_BAD_NUMBER", format!("line {}: '{}' is not a finite number ({what})", c.line(), clip(t))),
        },
    }
}

fn clip(t: &str) -> String {
    t.chars().take(40).collect()
}

fn expect(c: &mut Cur<'_>, want: &str) -> Result<(), ParseError> {
    match c.next() {
        Some(t) if t.eq_ignore_ascii_case(want) => Ok(()),
        Some(t) => fail("BVH_STRUCTURE", format!("line {}: expected '{want}', found '{}'", c.line(), clip(t))),
        None => fail("BVH_TRUNCATED", format!("line {}: file ends where '{want}' was expected", c.line())),
    }
}

fn offset(c: &mut Cur<'_>) -> Result<[f64; 3], ParseError> {
    Ok([number(c, "OFFSET x")?, number(c, "OFFSET y")?, number(c, "OFFSET z")?])
}

/// A joint block being read: whether OFFSET/CHANNELS were seen and
/// whether a child has started.
struct Open {
    joint: Option<usize>,
    has_offset: bool,
    has_channels: bool,
    children: bool,
}

/// Name after ROOT/JOINT; `true` if the line also opened the block.
fn joint_name(c: &mut Cur<'_>, index: usize, generated: &mut usize) -> (String, bool) {
    let raw = c.rest_of_line();
    let (name, brace) = match raw.strip_suffix('{') {
        Some(n) => (n.trim(), true),
        None => (raw, false),
    };
    if name.is_empty() {
        *generated += 1;
        (format!("joint_{index}"), brace)
    } else {
        (name.to_string(), brace)
    }
}

pub fn parse(text: &str) -> Result<Document, ParseError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut c = Cur { s: text, pos: 0 };
    match c.next() {
        Some(t) if t.eq_ignore_ascii_case("HIERARCHY") => {}
        _ => return fail("BVH_NOT_BVH", "the file does not start with HIERARCHY".into()),
    }
    let mut joints: Vec<Joint> = Vec::new();
    let mut stack: Vec<Open> = Vec::new();
    let mut channel_count = 0usize;
    let mut extra_end_sites = 0usize;
    let mut generated = 0usize;

    loop {
        c.skip_ws();
        let line = Ln(text, c.pos);
        let Some(tok) = c.next() else {
            if stack.is_empty() {
                break;
            }
            return fail("BVH_TRUNCATED", format!("line {}: file ends inside a joint block", c.line()));
        };
        let up = tok.to_ascii_uppercase();
        if stack.is_empty() {
            match up.as_str() {
                "ROOT" => {}
                "MOTION" => {
                    if joints.is_empty() {
                        return fail("BVH_NO_JOINTS", "HIERARCHY has no ROOT".into());
                    }
                    let motion = motion(&mut c, channel_count)?;
                    return Ok(Document { joints, channel_count, motion: Some(motion), extra_end_sites, generated_names: generated });
                }
                _ => return fail("BVH_STRUCTURE", format!("line {line}: expected ROOT or MOTION, found '{}'", clip(tok))),
            }
        }
        match up.as_str() {
            "ROOT" | "JOINT" => {
                if up == "ROOT" && !stack.is_empty() {
                    return fail("BVH_STRUCTURE", format!("line {line}: ROOT inside a joint block"));
                }
                if up == "JOINT" && stack.last().is_none_or(|o| o.joint.is_none()) {
                    return fail("BVH_STRUCTURE", format!("line {line}: JOINT outside a joint block"));
                }
                if joints.len() >= MAX_JOINTS {
                    return fail("BVH_TOO_LARGE", format!("more than {MAX_JOINTS} joints"));
                }
                if stack.len() >= MAX_DEPTH {
                    return fail("BVH_TOO_LARGE", format!("line {line}: nesting deeper than {MAX_DEPTH}"));
                }
                let parent = stack.last_mut().and_then(|o| {
                    o.children = true;
                    o.joint
                });
                if let Some(o) = stack.last()
                    && !o.has_offset
                {
                    return fail("BVH_STRUCTURE", format!("line {line}: joint has a child before its OFFSET"));
                }
                let (name, brace) = joint_name(&mut c, joints.len(), &mut generated);
                if !brace {
                    expect(&mut c, "{")?;
                }
                joints.push(Joint { name, parent, offset: [0.0; 3], channels: Vec::new(), first_value: channel_count, end_site: None });
                stack.push(Open { joint: Some(joints.len() - 1), has_offset: false, has_channels: false, children: false });
            }
            "END" => {
                let Some(o) = stack.last_mut().filter(|o| o.joint.is_some()) else {
                    return fail("BVH_STRUCTURE", format!("line {line}: End Site outside a joint block"));
                };
                if !o.has_offset {
                    return fail("BVH_STRUCTURE", format!("line {line}: End Site before the joint's OFFSET"));
                }
                o.children = true;
                let owner = o.joint;
                let rest = c.rest_of_line();
                let (site, brace) = match rest.strip_suffix('{') {
                    Some(r) => (r.trim(), true),
                    None => (rest, false),
                };
                if !site.eq_ignore_ascii_case("site") {
                    return fail("BVH_STRUCTURE", format!("line {line}: expected 'End Site', found 'End {}'", clip(site)));
                }
                if !brace {
                    expect(&mut c, "{")?;
                }
                if stack.len() >= MAX_DEPTH {
                    return fail("BVH_TOO_LARGE", format!("line {line}: nesting deeper than {MAX_DEPTH}"));
                }
                expect(&mut c, "OFFSET")?;
                let e = offset(&mut c)?;
                expect(&mut c, "}")?;
                if let Some(j) = owner.and_then(|j| joints.get_mut(j)) {
                    if j.end_site.is_none() {
                        j.end_site = Some(e);
                    } else {
                        extra_end_sites += 1;
                    }
                }
            }
            "OFFSET" => {
                let Some(o) = stack.last_mut() else { unreachable_structure(line)? };
                if o.has_offset || o.children {
                    return fail("BVH_STRUCTURE", format!("line {line}: duplicate or misplaced OFFSET"));
                }
                o.has_offset = true;
                let j = o.joint;
                let v = offset(&mut c)?;
                if let Some(j) = j.and_then(|j| joints.get_mut(j)) {
                    j.offset = v;
                }
            }
            "CHANNELS" => {
                let Some(o) = stack.last_mut() else { unreachable_structure(line)? };
                if o.has_channels || o.children {
                    return fail("BVH_STRUCTURE", format!("line {line}: duplicate or misplaced CHANNELS"));
                }
                o.has_channels = true;
                let j = o.joint;
                let n = match c.next().map(str::parse::<usize>) {
                    Some(Ok(n)) if n <= 9 => n,
                    Some(_) => return fail("BVH_BAD_CHANNELS", format!("line {line}: CHANNELS count must be 0..=9")),
                    None => return fail("BVH_TRUNCATED", format!("line {line}: file ends inside CHANNELS")),
                };
                let mut chans = Vec::with_capacity(n);
                for _ in 0..n {
                    let Some(t) = c.next() else { return fail("BVH_TRUNCATED", format!("line {line}: file ends inside CHANNELS")) };
                    let Some(ch) = Channel::parse(t) else {
                        return fail("BVH_BAD_CHANNELS", format!("line {line}: unknown channel '{}'", clip(t)));
                    };
                    if chans.contains(&ch) {
                        return fail("BVH_BAD_CHANNELS", format!("line {line}: channel {} listed twice", ch.name()));
                    }
                    chans.push(ch);
                }
                if let Some(j) = j.and_then(|j| joints.get_mut(j)) {
                    j.first_value = channel_count;
                    channel_count += chans.len();
                    j.channels = chans;
                }
            }
            "}" => {
                let o = stack.pop();
                if o.is_some_and(|o| !o.has_offset) {
                    return fail("BVH_STRUCTURE", format!("line {line}: joint block without OFFSET"));
                }
            }
            _ => return fail("BVH_STRUCTURE", format!("line {line}: unexpected '{}'", clip(tok))),
        }
    }
    if joints.is_empty() {
        return fail("BVH_NO_JOINTS", "HIERARCHY has no ROOT".into());
    }
    Ok(Document { joints, channel_count, motion: None, extra_end_sites, generated_names: generated })
}

/// The stack is non-empty whenever these keywords are reached (top level
/// only accepts ROOT/MOTION); kept as an error instead of a panic.
fn unreachable_structure<T>(line: Ln<'_>) -> Result<T, ParseError> {
    fail("BVH_STRUCTURE", format!("line {line}: keyword outside a joint block"))
}

/// `Frames:` / `Frame Time:` value: the text after the colon of `tok`, or
/// the next token.
fn header_value<'a>(c: &mut Cur<'a>, tok: &'a str) -> Option<&'a str> {
    let after = tok.split_once(':').map_or("", |(_, r)| r);
    if after.is_empty() { c.next() } else { Some(after) }
}

fn motion(c: &mut Cur<'_>, channel_count: usize) -> Result<Motion, ParseError> {
    let line = c.line();
    let tok = c.next().unwrap_or_default();
    if !tok.to_ascii_lowercase().starts_with("frames:") {
        return fail("BVH_MOTION", format!("line {line}: expected 'Frames:' after MOTION"));
    }
    let frames_declared = match header_value(c, tok).map(str::parse::<u64>) {
        Some(Ok(n)) => n,
        _ => return fail("BVH_MOTION", format!("line {line}: 'Frames:' needs a non-negative integer")),
    };
    let line = c.line();
    let ok = c.next().is_some_and(|t| t.eq_ignore_ascii_case("frame"));
    let tok = c.next().unwrap_or_default();
    if !ok || !tok.to_ascii_lowercase().starts_with("time:") {
        return fail("BVH_MOTION", format!("line {line}: expected 'Frame Time:'"));
    }
    let frame_time = match header_value(c, tok).map(str::parse::<f64>) {
        Some(Ok(t)) if t.is_finite() => t,
        _ => return fail("BVH_MOTION", format!("line {line}: 'Frame Time:' needs a finite number")),
    };
    if frames_declared > MAX_FRAMES {
        return fail("BVH_TOO_LARGE", format!("{frames_declared} frames declared (limit {MAX_FRAMES})"));
    }
    let total = frames_declared.checked_mul(channel_count as u64).filter(|&t| t <= MAX_VALUES);
    let Some(total) = total else {
        return fail("BVH_TOO_LARGE", format!("{frames_declared} frames x {channel_count} channels exceeds {MAX_VALUES} values"));
    };
    let total = total as usize;
    let mut values = Vec::new();
    while values.len() < total {
        let Some(t) = c.next() else { break };
        match t.parse::<f64>() {
            Ok(v) if v.is_finite() => values.push(v),
            _ => return fail("BVH_BAD_NUMBER", format!("line {}: motion value '{}' is not a finite number", c.line(), clip(t))),
        }
    }
    let mut extra_tokens = 0usize;
    while c.next().is_some() {
        extra_tokens += 1;
    }
    let (frames, partial_values) = match (values.len().checked_div(channel_count), values.len().checked_rem(channel_count)) {
        (Some(f), Some(p)) => (f, p),
        _ => (frames_declared as usize, 0),
    };
    values.truncate(frames * channel_count);
    Ok(Motion { frames_declared, frame_time, values, frames, partial_values, extra_tokens })
}

impl Document {
    /// Values of `frame` (`channel_count` long), if the frame exists.
    pub fn frame(&self, frame: usize) -> Option<&[f64]> {
        let m = self.motion.as_ref()?;
        let s = frame.checked_mul(self.channel_count)?;
        m.values.get(s..s + self.channel_count)
    }

}

