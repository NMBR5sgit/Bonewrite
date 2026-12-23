//! BVH text <-> joint list. No ABI types here, so it is unit-testable.
//!
//! Grammar handled: `HIERARCHY`, any number of `ROOT` blocks, nested
//! `JOINT` blocks with `OFFSET x y z`, `CHANNELS n <names>`, `End Site`
//! blocks, then an optional `MOTION` section (`Frames:`, `Frame Time:`,
//! `frames * channels` numbers). Tokens are whitespace separated; a joint
//! name is every token between the keyword and `{` (so names may contain
//! spaces).

pub const CHANNELS: [&str; 6] = ["Xposition", "Yposition", "Zposition", "Xrotation", "Yrotation", "Zrotation"];
pub const ROOT_CHANNELS: [&str; 6] = ["Xposition", "Yposition", "Zposition", "Zrotation", "Xrotation", "Yrotation"];
pub const JOINT_CHANNELS: [&str; 3] = ["Zrotation", "Xrotation", "Yrotation"];

/// Hard limits so a hostile file cannot exhaust memory or nest forever.
pub const MAX_JOINTS: usize = 65_536;
pub const MAX_DEPTH: usize = 1_024;

#[derive(Debug, Clone, PartialEq)]
pub struct Joint {
    pub name: String,
    /// Index of the parent joint (always smaller than the own index).
    pub parent: Option<usize>,
    pub offset: [f64; 3],
    pub channels: Vec<String>,
    pub end_site: Option<[f64; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    pub frames: usize,
    pub frame_time: f64,
    /// Every channel value of every frame is 0 (= the rest pose).
    pub all_zero: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bvh {
    pub joints: Vec<Joint>,
    pub motion: Option<Motion>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub code: &'static str,
    pub message: String,
}

fn err<T>(code: &'static str, line: usize, message: impl std::fmt::Display) -> Result<T, ParseError> {
    Err(ParseError { code, message: format!("line {line}: {message}") })
}

pub fn parse(text: &str) -> Result<Bvh, ParseError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut toks = text.lines().enumerate().flat_map(|(n, l)| l.split_ascii_whitespace().map(move |w| (n + 1, w))).peekable();
    let line = std::cell::Cell::new(1);
    let mut next = |what: &str| -> Result<(usize, &str), ParseError> {
        match toks.next() {
            Some((n, t)) => {
                line.set(n);
                Ok((n, t))
            }
            None => err("BVH_TRUNCATED", line.get(), format!("file ends where {what} was expected")),
        }
    };
    match next("HIERARCHY")? {
        (_, "HIERARCHY") => {}
        (n, t) => return err("BVH_NOT_BVH", n, format!("expected HIERARCHY, found '{}'", short(t))),
    }
    let number = |(n, t): (usize, &str)| -> Result<f64, ParseError> {
        match t.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(v),
            _ => err("BVH_BAD_NUMBER", n, format!("'{}' is not a finite number", short(t))),
        }
    };
    let mut joints: Vec<Joint> = Vec::new();
    // Open blocks: Some(joint) or None for an End Site.
    let mut stack: Vec<Option<usize>> = Vec::new();
    let mut motion = false;
    while let Ok((n, t)) = next("a keyword") {
        let top = stack.last().copied();
        match t {
            "ROOT" | "JOINT" => {
                let parent = match (t, top) {
                    ("ROOT", None) => None,
                    ("JOINT", Some(Some(p))) => Some(p),
                    _ => return err("BVH_STRUCTURE", n, format!("{t} is not allowed here")),
                };
                let mut name = Vec::new();
                loop {
                    match next("'{'")? {
                        (_, "{") => break,
                        (_, w) => name.push(w),
                    }
                }
                if joints.len() >= MAX_JOINTS || stack.len() >= MAX_DEPTH {
                    return err("BVH_TOO_LARGE", n, format!("more than {MAX_JOINTS} joints or deeper than {MAX_DEPTH}"));
                }
                joints.push(Joint { name: name.join(" "), parent, offset: [0.0; 3], channels: vec![], end_site: None });
                stack.push(Some(joints.len() - 1));
            }
            "End" => {
                let Some(Some(j)) = top else { return err("BVH_STRUCTURE", n, "End Site outside a joint") };
                if next("Site")?.1 != "Site" || next("'{'")?.1 != "{" || next("OFFSET")?.1 != "OFFSET" {
                    return err("BVH_STRUCTURE", n, "expected 'End Site { OFFSET x y z }'");
                }
                let o = [number(next("a number")?)?, number(next("a number")?)?, number(next("a number")?)?];
                if next("'}'")?.1 != "}" {
                    return err("BVH_STRUCTURE", n, "End Site holds only an OFFSET");
                }
                if joints[j].end_site.replace(o).is_some() {
                    return err("BVH_STRUCTURE", n, format!("joint '{}' has two End Sites", joints[j].name));
                }
            }
            "OFFSET" => {
                let Some(Some(j)) = top else { return err("BVH_STRUCTURE", n, "OFFSET outside a joint") };
                joints[j].offset = [number(next("a number")?)?, number(next("a number")?)?, number(next("a number")?)?];
            }
            "CHANNELS" => {
                let Some(Some(j)) = top else { return err("BVH_STRUCTURE", n, "CHANNELS outside a joint") };
                let (cn, ct) = next("a channel count")?;
                let count: usize = match ct.parse() {
                    Ok(c) if c <= 6 => c,
                    _ => return err("BVH_BAD_CHANNELS", cn, format!("channel count '{}' is not 0..=6", short(ct))),
                };
                let mut ch = Vec::with_capacity(count);
                for _ in 0..count {
                    let (cn, c) = next("a channel name")?;
                    if !CHANNELS.contains(&c) || ch.iter().any(|x| x == c) {
                        return err("BVH_BAD_CHANNELS", cn, format!("unknown or repeated channel '{}'", short(c)));
                    }
                    ch.push(c.to_string());
                }
                joints[j].channels = ch;
            }
            "}" => {
                if stack.pop().is_none() {
                    return err("BVH_STRUCTURE", n, "unbalanced '}'");
                }
            }
            "MOTION" if stack.is_empty() => {
                motion = true;
                break;
            }
            _ => return err("BVH_STRUCTURE", n, format!("unexpected '{}'", short(t))),
        }
    }
    if !stack.is_empty() {
        return err("BVH_TRUNCATED", line.get(), format!("{} block(s) not closed", stack.len()));
    }
    if joints.is_empty() {
        return err("BVH_NO_JOINTS", line.get(), "the hierarchy has no ROOT");
    }
    let motion = if motion { Some(parse_motion(&mut next, &joints)?) } else { None };
    Ok(Bvh { joints, motion })
}

fn parse_motion<'a>(next: &mut impl FnMut(&str) -> Result<(usize, &'a str), ParseError>, joints: &[Joint]) -> Result<Motion, ParseError> {
    let (n, t) = next("Frames:")?;
    if t != "Frames:" {
        return err("BVH_MOTION", n, "expected 'Frames:'");
    }
    let (n, t) = next("a frame count")?;
    let Ok(frames) = t.parse::<usize>() else { return err("BVH_MOTION", n, format!("bad frame count '{}'", short(t))) };
    let (n, a) = next("Frame Time:")?;
    if a != "Frame" || next("Time:")?.1 != "Time:" {
        return err("BVH_MOTION", n, "expected 'Frame Time:'");
    }
    let (n, t) = next("a frame time")?;
    let frame_time = match t.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => v,
        _ => return err("BVH_MOTION", n, format!("bad frame time '{}'", short(t))),
    };
    let per_frame: usize = joints.iter().map(|j| j.channels.len()).sum();
    let Some(total) = per_frame.checked_mul(frames) else { return err("BVH_MOTION", n, "frame count overflows") };
    let mut all_zero = true;
    for k in 0..total {
        let (n, t) = next("a channel value").map_err(|_| ParseError { code: "BVH_TRUNCATED", message: format!("MOTION holds {k} of {total} values") })?;
        match t.parse::<f64>() {
            Ok(v) if v.is_finite() => all_zero &= v == 0.0,
            _ => return err("BVH_BAD_NUMBER", n, format!("'{}' is not a finite number", short(t))),
        }
    }
    if let Ok((n, t)) = next("end of file") {
        return err("BVH_MOTION", n, format!("more values than {frames} frame(s) x {per_frame} channel(s) (found '{}')", short(t)));
    }
    Ok(Motion { frames, frame_time, all_zero })
}

fn short(t: &str) -> String {
    t.chars().take(24).collect()
}

/// Format a number: shortest round-trip form, `-0` printed as `0`.
pub fn num(x: f64) -> String {
    if x == 0.0 { "0".into() } else { format!("{x}") }
}

/// BVH text with one MOTION frame of zeros (the rest pose).
pub fn write(b: &Bvh, frame_time: f64) -> String {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); b.joints.len()];
    for (i, j) in b.joints.iter().enumerate() {
        if let Some(p) = j.parent {
            children[p].push(i);
        }
    }
    enum Step {
        Open(usize, usize),
        Close(usize, usize),
    }
    let mut out = String::from("HIERARCHY\n");
    let mut work: Vec<Step> = b.joints.iter().enumerate().rev().filter(|(_, j)| j.parent.is_none()).map(|(i, _)| Step::Open(i, 0)).collect();
    while let Some(step) = work.pop() {
        match step {
            Step::Open(i, d) => {
                let (j, pad) = (&b.joints[i], "\t".repeat(d));
                let kw = if j.parent.is_none() { "ROOT" } else { "JOINT" };
                let o = j.offset.map(num);
                out += &format!("{pad}{kw} {}\n{pad}{{\n{pad}\tOFFSET {} {} {}\n", j.name, o[0], o[1], o[2]);
                out += &format!("{pad}\tCHANNELS {}{}\n", j.channels.len(), j.channels.iter().map(|c| format!(" {c}")).collect::<String>());
                work.push(Step::Close(i, d));
                work.extend(children[i].iter().rev().map(|&c| Step::Open(c, d + 1)));
            }
            Step::Close(i, d) => {
                let pad = "\t".repeat(d);
                if let Some(e) = b.joints[i].end_site {
                    let e = e.map(num);
                    out += &format!("{pad}\tEnd Site\n{pad}\t{{\n{pad}\t\tOFFSET {} {} {}\n{pad}\t}}\n", e[0], e[1], e[2]);
                }
                out += &format!("{pad}}}\n");
            }
        }
    }
    let total: usize = b.joints.iter().map(|j| j.channels.len()).sum();
    out += &format!("MOTION\nFrames: 1\nFrame Time: {}\n{}\n", num(frame_time), vec!["0"; total].join(" "));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARM: &str = "HIERARCHY\nROOT Hips\n{\n OFFSET 0 90 0\n CHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation\n JOINT Left Arm\n {\n  OFFSET 10 0 0\n  CHANNELS 3 Zrotation Xrotation Yrotation\n  End Site\n  {\n   OFFSET 0 -20 0\n  }\n }\n}\nMOTION\nFrames: 2\nFrame Time: 0.04\n0 0 0 0 0 0 0 0 0\n1 2 3 4 5 6 7 8 9\n";

    #[test]
    fn parses_hierarchy_and_motion() {
        let b = parse(ARM).unwrap();
        assert_eq!(b.joints.len(), 2);
        assert_eq!(b.joints[1].name, "Left Arm");
        assert_eq!(b.joints[1].parent, Some(0));
        assert_eq!(b.joints[0].offset, [0.0, 90.0, 0.0]);
        assert_eq!(b.joints[1].end_site, Some([0.0, -20.0, 0.0]));
        assert_eq!(b.joints[0].channels, ROOT_CHANNELS);
        assert_eq!(b.motion, Some(Motion { frames: 2, frame_time: 0.04, all_zero: false }));
    }

    #[test]
    fn write_then_parse_is_identity_for_the_hierarchy() {
        let b = parse(ARM).unwrap();
        let again = parse(&write(&b, 0.04)).unwrap();
        assert_eq!(again.joints, b.joints);
        assert_eq!(again.motion, Some(Motion { frames: 1, frame_time: 0.04, all_zero: true }));
        assert_eq!(write(&again, 0.04), write(&b, 0.04), "deterministic");
    }

    #[test]
    fn rejects_broken_input_with_codes() {
        let cases = [
            ("", "BVH_TRUNCATED"),
            ("solid x", "BVH_NOT_BVH"),
            ("HIERARCHY\n", "BVH_NO_JOINTS"),
            ("HIERARCHY\nROOT a\n{\n OFFSET 0 0", "BVH_TRUNCATED"),
            ("HIERARCHY\nROOT a\n{\n OFFSET 0 nan 0\n}", "BVH_BAD_NUMBER"),
            ("HIERARCHY\nJOINT a\n{\n}", "BVH_STRUCTURE"),
            ("HIERARCHY\nROOT a\n{\n CHANNELS 1 Wrotation\n}", "BVH_BAD_CHANNELS"),
            ("HIERARCHY\nROOT a\n{\n CHANNELS 9\n}", "BVH_BAD_CHANNELS"),
            ("HIERARCHY\nROOT a\n{\n}\n}", "BVH_STRUCTURE"),
            ("HIERARCHY\nROOT a\n{\n CHANNELS 1 Xrotation\n}\nMOTION\nFrames: 2\nFrame Time: 0.1\n1", "BVH_TRUNCATED"),
            ("HIERARCHY\nROOT a\n{\n CHANNELS 1 Xrotation\n}\nMOTION\nFrames: 1\nFrame Time: 0.1\n1 2", "BVH_MOTION"),
            ("HIERARCHY\nROOT a\n{\n CHANNELS 1 Xrotation\n}\nMOTION\nFrames: 18446744073709551615\nFrame Time: 0.1\n", "BVH_TRUNCATED"),
        ];
        for (text, code) in cases {
            assert_eq!(parse(text).map(|_| ()).unwrap_err().code, code, "{text:?}");
        }
    }

    #[test]
    fn deep_nesting_is_bounded() {
        let mut t = String::from("HIERARCHY\nROOT r {\n");
        for i in 0..MAX_DEPTH + 5 {
            t += &format!("JOINT j{i} {{\n");
        }
        assert_eq!(parse(&t).unwrap_err().code, "BVH_TOO_LARGE");
    }
}
