//! Example third-party Bonewrite plugin: BVH (Biovision Hierarchy)
//! skeleton importer + exporter, built against `bw_plugin_abi` only.
//!
//! Mapping (see README.md for the full table):
//! * Each joint becomes one bone, in file order (parents first, ids 0..n).
//!   `rest_local = bind_local = translate(OFFSET * scale)`, no rotation, so
//!   joint frames stay world-aligned exactly as in BVH. A bone's length is
//!   the distance to its first child (or to its End Site).
//! * BVH has no units: the import option `scale` (metres per BVH unit,
//!   default 0.01 = centimetres) is applied and recorded. Axes are taken as
//!   Y-up right-handed (the BVH convention), i.e. unchanged.
//! * CHANNELS and End Sites have no IR field; they are kept in the scene
//!   extension `bvh:joints` (`[{name, channels, end_site}]`, end sites in
//!   metres), so export reproduces them.
//! * MOTION: plugin ABI v1 carries no animation. A non-rest MOTION section
//!   is reported as Dropped (`BVH_MOTION_DROPPED`), never silently.
//! * Export writes the first skeleton: OFFSETs are world-space differences
//!   of the rest heads (rest rotations/scales are baked and reported) and a
//!   single MOTION frame of zeros (the rest pose). Everything BVH cannot
//!   hold is reported in the pre-flight report.

mod bvh;
mod json;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

pub const PLUGIN_ID: &str = "com.example.bvh";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_VERSION, plugin_id: c"com.example.bvh".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

// ------------------------------------------------------------------ import

fn bytes<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: the host passes `n` readable bytes at `p`.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}

fn sniff(head: &[u8]) -> bool {
    head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head).trim_ascii_start().starts_with(b"HIERARCHY")
}
extern "C" fn can_read(h: *const u8, n: usize, _ext: *const c_char) -> i32 {
    guard(|| sniff(bytes(h, n)) as i32)
}
extern "C" fn probe(_path: *const c_char, h: *const u8, n: usize) -> i32 {
    guard(|| if sniff(bytes(h, n)) { 95 } else { 0 })
}
extern "C" fn import_schema() -> *const c_char {
    cr#"{"type":"object","additionalProperties":false,"properties":{"scale":{"type":"number","title":"Metres per BVH unit","minimum":1e-9,"maximum":1e9,"default":0.01}}}"#.as_ptr()
}

/// Number option `key` of an (already host-validated) options object.
fn option(opts: &str, key: &str, default: f64) -> Result<f64, i32> {
    match json::parse(opts).as_ref().and_then(|o| o.get(key)) {
        None => Ok(default),
        Some(v) => v.num().filter(|x| x.is_finite() && *x > 0.0).ok_or(RIG_ERR_INVALID),
    }
}

fn trs(t: [f64; 3]) -> RigTrs {
    RigTrs { t, ..RigTrs::IDENTITY }
}

fn len(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn joints_json(doc: &bvh::Bvh, scale: f64) -> String {
    let items: Vec<String> = doc
        .joints
        .iter()
        .map(|j| {
            let ch: Vec<String> = j.channels.iter().map(|c| json::quote(c)).collect();
            let end = j.end_site.map_or("null".to_string(), |e| format!("[{}]", e.map(|x| json::num(x * scale)).join(",")));
            format!("{{\"name\":{},\"channels\":[{}],\"end_site\":{end}}}", json::quote(&j.name), ch.join(","))
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn read(host: Host<'_>, path: &str, opts: &str, scene: *mut RigScene) -> Result<(), i32> {
    host.checkpoint(0.0, "reading BVH")?;
    let scale = option(opts, "scale", 0.01)?;
    let data = host.read_file(path)?;
    let mut w = SceneWriter::new(host, scene);
    let text = String::from_utf8(data).unwrap_or_else(|e| {
        w.report(RIG_CAT_CONVERTED, RIG_SEV_LOW, "BVH_TEXT_LOSSY", "the file is not valid UTF-8; invalid bytes in names became U+FFFD");
        String::from_utf8_lossy(e.as_bytes()).into_owned()
    });
    let doc = bvh::parse(&text).map_err(|e| {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, e.code, &e.message);
        RIG_ERR_FORMAT
    })?;
    host.checkpoint(0.5, "building skeleton")?;
    w.set_metadata("format", "\"bvh\"")?;
    w.set_metadata("source_up_axis", "\"y\"")?;
    w.set_metadata("source_unit_scale_meters", &json::num(scale))?;
    let sk = w.add_skeleton(&doc.joints[0].name)?;
    for (i, j) in doc.joints.iter().enumerate() {
        let first_child = doc.joints.iter().find(|c| c.parent == Some(i));
        let length = first_child.map(|c| c.offset).or(j.end_site).map_or(0.0, len) * scale;
        let rest = trs(j.offset.map(|x| x * scale));
        let parent_index = j.parent.map_or(-1, |p| p as i32);
        let b = BoneArgs { id: i as u32, parent_index, name: &j.name, rest_local: rest, bind_local: rest, length, roll: 0.0, deform: true, role: 0 };
        w.add_bone(sk, &b)?;
    }
    w.set_extension("bvh:joints", &joints_json(&doc, scale))?;
    let msg = format!("BVH has no units: offsets x {} (option 'scale') = metres; Y-up right-handed assumed", json::num(scale));
    w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_UNITS_ASSUMED", &msg);
    match &doc.motion {
        None => w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_NO_MOTION", "the file has no MOTION section"),
        Some(m) if m.all_zero => w.report(RIG_CAT_READ, RIG_SEV_INFO, "BVH_MOTION_REST_ONLY", &format!("{} MOTION frame(s), all zero (the rest pose): nothing to keep", m.frames)),
        Some(m) => {
            let msg = format!("{} MOTION frame(s) at {} s/frame: plugin ABI v1 carries no animation", m.frames, json::num(m.frame_time));
            w.report(RIG_CAT_DROPPED, RIG_SEV_HIGH, "BVH_MOTION_DROPPED", &msg);
        }
    }
    host.progress(1.0, "done");
    Ok(())
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers, valid for this call.
        let (Some(host), Some(path)) = (unsafe { Host::from_raw(h) }, unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above.
        let opts = unsafe { options_json(opt) };
        read(host, path, opts, scene).map_or_else(|e| e, |()| RIG_OK)
    })
}

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };
extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}

// ------------------------------------------------------------------ export

/// A pre-flight finding: (category, code, message).
type Note = (u32, &'static str, String);

fn qmul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [aw * bx + ax * bw + ay * bz - az * by, aw * by - ax * bz + ay * bw + az * bx, aw * bz + ax * by - ay * bx + az * bw, aw * bw - ax * bx - ay * by - az * bz]
}
fn qrot(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let p = qmul(qmul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [p[0], p[1], p[2]]
}

/// The BVH document for the scene's first skeleton plus every way it
/// differs from the scene. `Err` = nothing exportable.
fn plan(r: &SceneReader<'_>, scale: f64) -> Result<(bvh::Bvh, Vec<Note>), Note> {
    let mut notes: Vec<Note> = Vec::new();
    let mut note = |cat, code, msg: String| notes.push((cat, code, msg));
    let Some((sk_name, n)) = r.skeleton(0) else { return Err((RIG_CAT_ERROR, "BVH_NO_SKELETON", "BVH holds a skeleton; the scene has none".into())) };
    let bones: Vec<BoneInfo> = (0..n).filter_map(|i| r.bone(0, i)).collect();
    if bones.is_empty() || bones.len() != n {
        return Err((RIG_CAT_ERROR, "BVH_EMPTY_SKELETON", format!("skeleton '{sk_name}' has no readable bones")));
    }
    let mut ext: Option<json::J> = None;
    let mut other_ext = Vec::new();
    for i in 0..r.extension_count() {
        match r.extension(i) {
            Some((k, v)) if k == "bvh:joints" => ext = json::parse(&v),
            Some((k, _)) => other_ext.push(k),
            None => {}
        }
    }
    let rec = |i: usize, name: &str| ext.as_ref().and_then(|e| e.arr()).and_then(|a| a.get(i)).filter(|e| e.get("name").and_then(json::J::str) == Some(name));
    // World rest heads/rotations/scales.
    let mut world: Vec<([f64; 3], [f64; 4], [f64; 3])> = Vec::with_capacity(bones.len());
    let (mut baked_rot, mut baked_scale, mut defaulted, mut renamed) = (0, 0, 0, 0);
    let mut joints = Vec::with_capacity(bones.len());
    for (i, b) in bones.iter().enumerate() {
        let l = &b.rest_local;
        let parent = usize::try_from(b.parent_index).ok().filter(|&p| p < i);
        let (pp, pq, ps) = parent.map_or(([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]), |p| world[p]);
        let t = qrot(pq, [l.t[0] * ps[0], l.t[1] * ps[1], l.t[2] * ps[2]]);
        world.push(([pp[0] + t[0], pp[1] + t[1], pp[2] + t[2]], qmul(pq, l.r), [ps[0] * l.s[0], ps[1] * l.s[1], ps[2] * l.s[2]]));
        baked_rot += (l.r[3].abs() < 1.0 - 1e-12) as usize;
        baked_scale += l.s.iter().any(|s| (s - 1.0).abs() > 1e-12) as usize;
        let mut name: String = b.name.split_ascii_whitespace().collect::<Vec<_>>().join("_");
        if name.is_empty() || name == "{" || name == "}" {
            name = format!("joint{i}");
        }
        renamed += (name != b.name) as usize;
        let recorded = rec(i, &b.name);
        let leaf = !bones.iter().any(|c| c.parent_index == i as i32);
        let channels: Vec<String> = match recorded.and_then(|e| e.get("channels")).and_then(json::J::arr) {
            Some(a) => a.iter().filter_map(json::J::str).filter(|c| bvh::CHANNELS.contains(c)).map(str::to_string).collect(),
            None => {
                defaulted += 1;
                let d: &[&str] = if parent.is_none() { &bvh::ROOT_CHANNELS } else { &bvh::JOINT_CHANNELS };
                d.iter().map(|c| c.to_string()).collect()
            }
        };
        let end_site = match recorded.map(|e| e.get("end_site")) {
            Some(Some(json::J::Arr(a))) if a.len() == 3 => Some([0, 1, 2].map(|k| a[k].num().unwrap_or(0.0) / scale)),
            Some(_) => None,
            None if leaf => Some(qrot(world[i].1, [0.0, b.length, 0.0]).map(|x| x / scale)),
            None => None,
        };
        if parent.is_none() && b.parent_index != -1 {
            note(RIG_CAT_CONVERTED, "BVH_PARENT_INVALID", format!("bone '{}' has parent {} (not an earlier bone): written as a ROOT", b.name, b.parent_index));
        }
        joints.push(bvh::Joint { name, parent, offset: [0.0; 3], channels, end_site });
    }
    for i in 0..joints.len() {
        let p = joints[i].parent.map_or([0.0; 3], |p| world[p].0);
        joints[i].offset = [0, 1, 2].map(|k| (world[i].0[k] - p[k]) / scale);
        let first_child = joints.iter().position(|c| c.parent == Some(i));
        let derived = first_child.map(|c| world[c].0).map(|c| len([0, 1, 2].map(|k| c[k] - world[i].0[k]))).or(joints[i].end_site.map(|e| len(e) * scale)).unwrap_or(0.0);
        if (derived - bones[i].length).abs() > 1e-9 * bones[i].length.abs().max(1.0) {
            note(RIG_CAT_APPROXIMATED, "BVH_BONE_LENGTH_DERIVED", format!("bone '{}' length {} becomes {} (BVH lengths follow the child joint)", bones[i].name, bones[i].length, derived));
        }
    }
    let count = |f: &dyn Fn(&BoneInfo) -> bool| bones.iter().filter(|b| f(b)).count();
    let items: [(usize, u32, &'static str, &str); 10] = [
        (baked_rot, RIG_CAT_APPROXIMATED, "BVH_REST_ROTATIONS_BAKED", "bone(s) with a rest rotation: joint positions kept, orientations dropped (BVH rest frames are world-aligned)"),
        (baked_scale, RIG_CAT_APPROXIMATED, "BVH_REST_SCALE_BAKED", "bone(s) with a rest scale: baked into the offsets"),
        (count(&|b| b.bind_local != b.rest_local), RIG_CAT_DROPPED, "BVH_BIND_POSE_DROPPED", "bone(s) whose bind pose differs from the rest pose (BVH has one pose)"),
        (count(&|b| b.roll != 0.0), RIG_CAT_DROPPED, "BVH_BONE_ROLL_DROPPED", "bone(s) with roll"),
        (count(&|b| !b.deform), RIG_CAT_DROPPED, "BVH_DEFORM_FLAG_DROPPED", "non-deforming bone(s) (BVH has no deform flag)"),
        (count(&|b| b.role != 0), RIG_CAT_DROPPED, "BVH_BONE_ROLE_DROPPED", "bone role(s)"),
        (bones.iter().enumerate().filter(|(i, b)| b.id as usize != *i).count(), RIG_CAT_CONVERTED, "BVH_BONE_IDS_RENUMBERED", "bone id(s) renumbered to file order"),
        (renamed, RIG_CAT_CONVERTED, "BVH_NAMES_SANITIZED", "bone name(s) with whitespace or empty: spaces became '_'"),
        (defaulted, RIG_CAT_CONVERTED, "BVH_LAYOUT_DEFAULTED", "joint(s) without a recorded `bvh:joints` layout: default CHANNELS written, End Sites placed at the bone tail"),
        (r.skeleton_count().saturating_sub(1), RIG_CAT_DROPPED, "BVH_EXTRA_SKELETONS_DROPPED", "skeleton(s) after the first (one hierarchy per file)"),
    ];
    for (n, cat, code, what) in items {
        if n > 0 {
            note(cat, code, format!("{n} {what}"));
        }
    }
    if sk_name != joints[0].name {
        note(RIG_CAT_DROPPED, "BVH_SKELETON_NAME_DROPPED", format!("skeleton name '{sk_name}' (BVH names nothing but joints; re-import names it after the first ROOT)"));
    }
    for (n, code, what) in [(r.mesh_count(), "BVH_MESHES_DROPPED", "mesh(es)"), (r.material_count(), "BVH_MATERIALS_DROPPED", "material(s)"), (r.node_count(), "BVH_NODES_DROPPED", "node(s) and their transforms")] {
        if n > 0 {
            note(RIG_CAT_DROPPED, code, format!("{n} {what}: BVH holds a skeleton only"));
        }
    }
    if !other_ext.is_empty() {
        note(RIG_CAT_DROPPED, "BVH_EXTENSIONS_DROPPED", format!("scene extension(s) {}", other_ext.join(", ")));
    }
    Ok((bvh::Bvh { joints, motion: None }, notes))
}

extern "C" fn export_schema() -> *const c_char {
    cr#"{"type":"object","additionalProperties":false,"properties":{"scale":{"type":"number","title":"Metres per BVH unit","minimum":1e-9,"maximum":1e9,"default":0.01},"frame_time":{"type":"number","title":"Frame time (s)","minimum":0.0001,"maximum":10,"default":0.0333333}}}"#.as_ptr()
}

extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointer.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // Pre-flight uses the default scale; offsets do not change which notes apply.
        let notes = match plan(&SceneReader::new(host, scene), 0.01) {
            Ok((_, notes)) => notes,
            Err(e) => vec![e],
        };
        for (cat, code, msg) in notes {
            let sev = match cat {
                RIG_CAT_ERROR | RIG_CAT_DROPPED => RIG_SEV_HIGH,
                RIG_CAT_APPROXIMATED => RIG_SEV_MEDIUM,
                _ => RIG_SEV_LOW,
            };
            host.report_add(report, cat, sev, code, &msg);
        }
        RIG_OK
    })
}

fn write(host: Host<'_>, scene: *const RigScene, path: &str, opts: &str) -> Result<(), i32> {
    host.checkpoint(0.0, "writing BVH")?;
    let (scale, frame_time) = (option(opts, "scale", 0.01)?, option(opts, "frame_time", 0.0333333)?);
    let (doc, _) = plan(&SceneReader::new(host, scene), scale).map_err(|(_, code, msg)| {
        host.log(RIG_LOG_ERROR, &format!("{code}: {msg}"));
        RIG_ERR_INVALID
    })?;
    host.write_file(path, bvh::write(&doc, frame_time).as_bytes())
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers, valid for this call.
        let (Some(host), Some(path)) = (unsafe { Host::from_raw(h) }, unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // SAFETY: RigExportOptions has the same layout as RigImportOptions.
        let opts = unsafe { options_json(opt as *const RigImportOptions) };
        write(host, scene, path, opts).map_or_else(|e| e, |()| RIG_OK)
    })
}

static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write: export, options_schema_json: export_schema };
extern "C" fn get_exporter() -> *const RigExporterV1 {
    &EXPORTER
}

/// Entry points; `export_plugin!` emits the `rig_*` C symbols from them.
pub const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: include_str!("../plugin.toml") };

bw_plugin_abi::export_plugin!(ENTRY);
