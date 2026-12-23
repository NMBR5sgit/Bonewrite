//! BVH → IR (ADR draft "BVH mapping").
//!
//! * Every ROOT/JOINT is one bone, in file order (parents first, ids
//!   0..n). Several ROOTs give one multi-root skeleton named after the
//!   first ROOT.
//! * `rest_local = bind_local = T(OFFSET · scale)`, no rotation, unit
//!   scale: BVH joint frames are world-aligned at rest.
//! * End Sites are not bones: an End Site gives its joint's length (when
//!   it has no child) and its offset is kept in `bvh:joints`.
//! * Length = distance to the first child with a non-zero offset, else to
//!   the End Site, else the parent's length (else 0.1 m), reported.
//! * MOTION becomes one clip in the `bvh:animation` extension (see
//!   [`crate::clip`]): per joint with rotation channels a rotation track,
//!   per joint with position channels a translation track. Position values
//!   replace the OFFSET component on their axis (absolute local position).
//! * BVH has no units or axes: offsets × option `scale` (default 0.01,
//!   centimetres) are metres; Y-up is assumed unless option `up_axis` is
//!   `"z"`, which converts (x, y, z) → (x, z, -y).

use crate::clip::{self, ANIMATION_KEY, Clip, JOINTS_KEY, Track};
use crate::parse::{self, Channel, Document};
use crate::rot;
use bw_math::{Quat, quat_conj, quat_mul, quat_rotate};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Value, json};

type R<T> = Result<T, i32>;

/// Import options (validated by the host against the schema in `lib.rs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImportOptions {
    /// Metres per BVH unit.
    pub scale: f64,
    pub z_up: bool,
}

impl ImportOptions {
    pub fn from_json(v: &Value) -> Self {
        let scale = v.get("scale").and_then(Value::as_f64).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(crate::DEFAULT_SCALE);
        let z_up = v.get("up_axis").and_then(Value::as_str) == Some("z");
        Self { scale, z_up }
    }
}

/// File space → IR space (Y-up): identity, or (x, y, z)_zup → (x, z, -y).
#[derive(Debug, Clone, Copy)]
pub struct Space {
    pub q: Quat,
    pub scale: f64,
}

impl Space {
    pub fn new(z_up: bool, scale: f64) -> Self {
        let q = if z_up { rot::axis_quat(0, -90.0) } else { bw_math::QUAT_IDENTITY };
        Self { q, scale }
    }
    pub fn point(&self, v: [f64; 3]) -> [f64; 3] {
        quat_rotate(self.q, v).map(|x| x * self.scale)
    }
    pub fn rotation(&self, r: Quat) -> Quat {
        quat_mul(quat_mul(self.q, r), quat_conj(self.q))
    }
}

fn len(v: [f64; 3]) -> f64 {
    bw_math::length(v)
}

/// Bone lengths (IR metres): see the module docs. Returns the lengths and
/// how many were derived from children, End Sites, or defaulted.
pub fn lengths(doc: &Document, scale: f64) -> (Vec<f64>, [usize; 3]) {
    let n = doc.joints.len();
    let mut first_child: Vec<Option<usize>> = vec![None; n];
    for (i, j) in doc.joints.iter().enumerate() {
        if let Some(p) = j.parent
            && first_child[p].is_none()
            && len(j.offset) > 1e-9
        {
            first_child[p] = Some(i);
        }
    }
    let mut counts = [0usize; 3];
    let mut out = vec![0.0; n];
    for (i, j) in doc.joints.iter().enumerate() {
        out[i] = if let Some(c) = first_child[i] {
            counts[0] += 1;
            len(doc.joints[c].offset) * scale
        } else if let Some(e) = j.end_site.filter(|e| len(*e) > 1e-9) {
            counts[1] += 1;
            len(e) * scale
        } else {
            counts[2] += 1;
            j.parent.map(|p| out[p]).filter(|l| *l > 0.0).unwrap_or(0.1)
        };
    }
    (out, counts)
}

/// Local translation (file units) of joint `j` in `frame`: the OFFSET with
/// each position channel's axis replaced by the channel value.
pub fn frame_translation(j: &parse::Joint, values: &[f64]) -> [f64; 3] {
    let mut t = j.offset;
    for (k, ch) in j.channels.iter().enumerate() {
        if let (Channel::Pos(a), Some(v)) = (ch, values.get(j.first_value + k)) {
            t[*a] = *v;
        }
    }
    t
}

/// Local rotation of joint `j` in `frame` (rotation channels in order).
pub fn frame_rotation(j: &parse::Joint, values: &[f64]) -> Quat {
    rot::compose(j.channels.iter().enumerate().filter_map(|(k, ch)| match ch {
        Channel::Rot(a) => values.get(j.first_value + k).map(|v| (*a, *v)),
        _ => None,
    }))
}

/// The MOTION section as a clip in IR space at t s/frame (None\n/// without motion).
pub fn to_clip(doc: &Document, space: &Space, name: &str, ft: f64) -> Option<Clip> {
    let m = doc.motion.as_ref()?;
    let times: Vec<f64> = (0..m.frames).map(|f| f as f64 * ft).collect();
    let mut tracks = Vec::new();
    for (i, j) in doc.joints.iter().enumerate() {
        let has_pos = j.channels.iter().any(|c| matches!(c, Channel::Pos(_)));
        let has_rot = j.channels.iter().any(|c| matches!(c, Channel::Rot(_)));
        if !has_pos && !has_rot {
            continue;
        }
        let frames = (0..m.frames).filter_map(|f| doc.frame(f));
        let translation = has_pos.then(|| frames.clone().map(|v| space.point(frame_translation(j, v))).collect());
        let rotation = has_rot.then(|| frames.map(|v| space.rotation(frame_rotation(j, v))).collect());
        tracks.push(Track { bone_id: i as u32, bone: j.name.clone(), translation, rotation });
    }
    Some(Clip { name: name.to_string(), skeleton: Some(0), frame_time: Some(ft), times, tracks })
}

/// `bvh:joints`: per joint its name, CHANNELS and End Site (IR metres).
pub fn joints_json(doc: &Document, space: &Space) -> Value {
    Value::Array(
        doc.joints
            .iter()
            .map(|j| {
                let ch: Vec<&str> = j.channels.iter().map(|c| c.name()).collect();
                json!({"name": j.name, "channels": ch, "end_site": j.end_site.map(|e| space.point(e))})
            })
            .collect(),
    )
}

fn num(x: f64) -> String {
    Value::from(x).to_string()
}


pub fn import(host: Host<'_>, path: &str, opts: &Value, scene: *mut RigScene) -> R<()> {
    let o = ImportOptions::from_json(opts);
    host.checkpoint(0.0, "reading BVH")?;
    let data = host.read_file(path)?;
    let mut w = SceneWriter::new(host, scene);
    let text = match String::from_utf8(data) {
        Ok(t) => t,
        Err(e) => {
            w.report(RIG_CAT_CONVERTED, RIG_SEV_LOW, "BVH_TEXT_LOSSY", "the file is not valid UTF-8; invalid bytes in names became U+FFFD");
            String::from_utf8_lossy(e.as_bytes()).into_owned()
        }
    };
    host.checkpoint(0.1, "parsing BVH")?;
    let doc = match parse::parse(&text) {
        Ok(d) => d,
        Err(e) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, e.code, &e.message);
            return Err(RIG_ERR_FORMAT);
        }
    };
    host.checkpoint(0.5, "building skeleton")?;
    build(&mut w, &doc, &o)?;
    host.progress(1.0, "BVH imported");
    Ok(())
}

pub fn build(w: &mut SceneWriter<'_>, doc: &Document, o: &ImportOptions) -> R<()> {
    let space = Space::new(o.z_up, o.scale);
    w.set_metadata("format", "\"bvh\"")?;
    w.set_metadata("source_up_axis", if o.z_up { "\"z\"" } else { "\"y\"" })?;
    w.set_metadata("source_unit_scale_meters", &num(o.scale))?;
    w.set_metadata("source_right_handed", "true")?;

    let first = &doc.joints[0].name;
    let sk = w.add_skeleton(first)?;
    let (lengths, counts) = lengths(doc, o.scale);
    for (i, j) in doc.joints.iter().enumerate() {
        let rest = RigTrs { t: space.point(j.offset), ..RigTrs::IDENTITY };
        let b = BoneArgs {
            id: i as u32,
            parent_index: j.parent.map_or(-1, |p| p as i32),
            name: &j.name,
            rest_local: rest,
            bind_local: rest,
            length: lengths[i],
            roll: 0.0,
            deform: true,
            role: 0,
        };
        w.add_bone(sk, &b)?;
    }
    w.set_extension(JOINTS_KEY, &joints_json(doc, &space).to_string())?;

    let roots = doc.joints.iter().filter(|j| j.parent.is_none()).count();
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "BVH_SKELETON_READ",
        &format!("{} joint(s), {roots} root(s), {} channel(s) per frame", doc.joints.len(), doc.channel_count),
    );
    let axis = if o.z_up { "Z-up (option 'up_axis'), converted to Y-up" } else { "Y-up right-handed assumed (option 'up_axis')" };
    w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_UNITS_ASSUMED", &format!("BVH has no units or axes: offsets x {} (option 'scale') = metres; {axis}", num(o.scale)));
    if o.z_up {
        w.report(RIG_CAT_CONVERTED, RIG_SEV_INFO, "BVH_SPACE_CONVERTED", "converted from Z-up to Y-up: (x, y, z) -> (x, z, -y)");
    }
    let ends = doc.joints.iter().filter(|j| j.end_site.is_some()).count();
    if ends > 0 {
        w.report(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "BVH_END_SITES_AS_LENGTH",
            &format!("{ends} End Site(s) are not bones: they set the length of childless joints; offsets kept in '{JOINTS_KEY}'"),
        );
    }
    if doc.extra_end_sites > 0 {
        w.report(RIG_CAT_DROPPED, RIG_SEV_LOW, "BVH_EXTRA_END_SITES_DROPPED", &format!("{} additional End Site(s) of joints that already had one", doc.extra_end_sites));
    }
    if counts[0] > 0 {
        w.report(RIG_CAT_CONVERTED, RIG_SEV_INFO, "BVH_BONE_LENGTH_DERIVED", &format!("{} bone length(s) from the first child joint's offset", counts[0]));
    }
    if counts[2] > 0 {
        w.report(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "BVH_BONE_LENGTH_DEFAULTED",
            &format!("{} joint(s) with no child offset or End Site: length = parent's length (or 0.1 m)", counts[2]),
        );
    }
    if doc.generated_names > 0 {
        w.report(RIG_CAT_CONVERTED, RIG_SEV_LOW, "BVH_NAME_GENERATED", &format!("{} unnamed joint(s) named joint_<index>", doc.generated_names));
    }
    let mut names: Vec<&str> = doc.joints.iter().map(|j| j.name.as_str()).collect();
    names.sort_unstable();
    let dups = names.windows(2).filter(|w| w[0] == w[1]).count();
    if dups > 0 {
        w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "BVH_DUPLICATE_NAMES", &format!("{dups} duplicate joint name(s); bones are distinguished by id"));
    }
    let scale_ch = doc.joints.iter().flat_map(|j| &j.channels).filter(|c| matches!(c, Channel::Scale(_))).count();

    match &doc.motion {
        None => w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_NO_MOTION", "the file has no MOTION section"),
        Some(m) => {
            if scale_ch > 0 && m.frames > 0 {
                w.report(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "BVH_SCALE_CHANNELS_DROPPED",
                    &format!("{scale_ch} scale channel(s) x {} frame(s): bones carry no animated scale", m.frames),
                );
            }
            let missing = m.frames_declared.saturating_sub(m.frames as u64);
            if missing > 0 {
                w.report(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "BVH_MOTION_TRUNCATED",
                    &format!(
                        "{} frame(s) declared, {} complete in the file: {missing} frame(s) missing ({} value(s) of an incomplete frame not used)",
                        m.frames_declared, m.frames, m.partial_values
                    ),
                );
            }
            if m.extra_tokens > 0 {
                w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BVH_MOTION_EXTRA_DATA", &format!("{} value(s) after the declared {} frame(s) not read", m.extra_tokens, m.frames_declared));
            }
            let mut ft = m.frame_time;
            if ft <= 0.0 && m.frames > 1 {
                ft = crate::DEFAULT_FRAME_TIME;
                w.report(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "BVH_FRAME_TIME_DEFAULTED",
                    &format!("'Frame Time: {}' is not positive; {} s used", num(m.frame_time), num(ft)),
                );
            } else if ft <= 0.0 {
                ft = crate::DEFAULT_FRAME_TIME;
            }
            if m.frames == 0 {
                w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_NO_FRAMES", "MOTION has no complete frame: no clip");
            } else {
                if let Some(c) = to_clip(doc, &space, first, ft) {
                    let msg = format!(
                        "{} frame(s) at {} s/frame ({} track(s)) stored as clip '{}' in scene extension '{ANIMATION_KEY}': plugin ABI v1 has no animation API, so the scene's animation list stays empty",
                        m.frames,
                        num(ft),
                        c.tracks.len(),
                        c.name
                    );
                    w.set_extension(ANIMATION_KEY, &clip::to_json(std::slice::from_ref(&c)).to_string())?;
                    w.report(RIG_CAT_CONVERTED, RIG_SEV_MEDIUM, "BVH_MOTION_AS_EXTENSION", &msg);
                }
            }
        }
    }
    if scale_ch > 0 && doc.motion.as_ref().is_none_or(|m| m.frames == 0) {
        w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_SCALE_CHANNELS_UNUSED", &format!("{scale_ch} scale channel(s) declared, no frame data"));
    }
    Ok(())
}
