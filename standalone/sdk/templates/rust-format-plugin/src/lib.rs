//! Template Bonewrite format plugin (importer + exporter) for a toy text format, `.bonelist`: a `bonelist 1`
//! header, then one bone per line, parents first: `name parent tx ty tz qx qy qz qw sx sy sz length` (rest
//! pose, UISG: Y-up, metres). Copy the crate, change the id / extension here and in `plugin.toml`, replace `parse`/`write`.
use bw_plugin_abi::{sdk::*, *};
use std::ffi::c_char;
// ABI v1: the host reports every image, texture and animation clip this
// exporter cannot write. A v2 plugin (RIG_API_V2) reads them through the v2
// SDK calls and must report what it drops itself.
static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V1, plugin_id: c"com.example.bonelist".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };
extern "C" fn info() -> *const RigPluginInfo { &INFO }
extern "C" fn init(_host: *mut RigHost) -> i32 { RIG_OK }
extern "C" fn shutdown() {}
extern "C" fn no_options() -> *const c_char { c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr() }
fn magic(p: *const u8, n: usize) -> bool {
    // SAFETY: the host passes `n` readable bytes at `p` (or null / 0).
    !p.is_null() && unsafe { std::slice::from_raw_parts(p, n) }.starts_with(b"bonelist 1")
}
extern "C" fn can_read(h: *const u8, n: usize, _ext: *const c_char) -> i32 { guard(|| magic(h, n) as i32) }
extern "C" fn probe(_path: *const c_char, h: *const u8, n: usize) -> i32 { guard(|| if magic(h, n) { 100 } else { 0 }) }
fn parse(text: &str) -> Result<Vec<(String, i32, [f64; 11])>, String> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("bonelist 1") { return Err("missing 'bonelist 1' header".into()) }
    let mut bones = Vec::new();
    for (i, line) in lines.enumerate() {
        let f: Vec<&str> = line.split_ascii_whitespace().collect();
        let (13, Some(Ok(parent))) = (f.len(), f.get(1).map(|p| p.parse::<i32>())) else { return Err(format!("bone {i}: expected 13 fields")) };
        if parent < -1 || parent >= i as i32 { return Err(format!("bone {i}: parent must be -1 or an earlier bone")) }
        let mut v = [0.0; 11];
        for (k, s) in f[2..].iter().enumerate() {
            v[k] = s.parse::<f64>().ok().filter(|x| x.is_finite()).ok_or(format!("bone {i}: '{s}' is not a number"))?;
        }
        bones.push((f[0].to_string(), parent, v));
    }
    if bones.is_empty() { Err("no bones".into()) } else { Ok(bones) }
}
fn read(host: Host<'_>, path: &str, scene: *mut RigScene) -> Result<(), i32> {
    host.checkpoint(0.0, "reading")?;
    let data = host.read_file(path)?;
    let mut w = SceneWriter::new(host, scene);
    let bones = parse(&String::from_utf8_lossy(&data)).map_err(|e| {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "BONELIST_SYNTAX", &e);
        RIG_ERR_FORMAT
    })?;
    let sk = w.add_skeleton("bonelist")?;
    for (i, (name, parent, v)) in bones.iter().enumerate() {
        let rest = RigTrs { t: [v[0], v[1], v[2]], r: [v[3], v[4], v[5], v[6]], s: [v[7], v[8], v[9]] };
        w.add_bone(sk, &BoneArgs { id: i as u32, parent_index: *parent, name, rest_local: rest, bind_local: rest, length: v[10], roll: 0.0, deform: true, role: 0 })?;
    }
    Ok(())
}
extern "C" fn import(h: *mut RigHost, path: *const c_char, _opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    // SAFETY: host pointers are valid for this call.
    let (Some(host), Some(path)) = (unsafe { Host::from_raw(h) }, unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
    guard(|| read(host, path, scene).map_or_else(|e| e, |()| RIG_OK))
}
fn bones(r: &SceneReader<'_>) -> Vec<BoneInfo> {
    (0..r.skeleton(0).map_or(0, |s| s.1)).filter_map(|i| r.bone(0, i)).collect()
}
/// Everything in the scene this format cannot hold: reported, never lost silently.
fn lost(r: &SceneReader<'_>, bones: &[BoneInfo]) -> Vec<&'static str> {
    let any = |f: &dyn Fn(usize, &BoneInfo) -> bool| bones.iter().enumerate().any(|(i, b)| f(i, b));
    [
        (r.mesh_count() + r.material_count() + r.node_count() + r.extension_count() > 0, "meshes, materials, nodes and extensions"),
        (r.skeleton_count() > 1 || r.skeleton(0).is_some_and(|s| s.0 != "bonelist"), "extra skeletons and the skeleton name"),
        (any(&|_, b| b.bind_local != b.rest_local || b.roll != 0.0 || !b.deform || b.role != 0), "bind poses, roll, deform flags and roles"),
        (any(&|i, b| b.id as usize != i || b.name.is_empty() || b.name.contains(char::is_whitespace)), "bone ids (renumbered) and whitespace in names ('_')"),
    ].into_iter().filter_map(|(hit, what)| hit.then_some(what)).collect()
}
extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    // SAFETY: host pointer is valid for this call.
    let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
    guard(|| {
        let r = SceneReader::new(host, scene);
        let bones = bones(&r);
        if bones.is_empty() { host.report_add(report, RIG_CAT_ERROR, RIG_SEV_HIGH, "BONELIST_NO_SKELETON", "the scene has no skeleton with bones") }
        for what in lost(&r, &bones) {
            host.report_add(report, RIG_CAT_DROPPED, RIG_SEV_HIGH, "BONELIST_DATA_DROPPED", &format!("not written: {what}"));
        }
        RIG_OK
    })
}
extern "C" fn write(h: *mut RigHost, scene: *const RigScene, path: *const c_char, _opt: *const RigExportOptions) -> i32 {
    // SAFETY: host pointers are valid for this call.
    let (Some(host), Some(path)) = (unsafe { Host::from_raw(h) }, unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
    guard(|| {
        let mut out = String::from("bonelist 1\n");
        for b in bones(&SceneReader::new(host, scene)) {
            let (t, q, s) = (b.rest_local.t, b.rest_local.r, b.rest_local.s);
            let nums: Vec<String> = t.iter().chain(&q).chain(&s).chain([&b.length]).map(|x| format!("{x}")).collect();
            let name = if b.name.is_empty() { "bone".to_string() } else { b.name.split_whitespace().collect::<Vec<_>>().join("_") };
            out += &format!("{name} {} {}\n", b.parent_index, nums.join(" "));
        }
        host.write_file(path, out.as_bytes()).map_or_else(|e| e, |()| RIG_OK)
    })
}
static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: no_options };
static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write, options_schema_json: no_options };
extern "C" fn get_importer() -> *const RigImporterV1 { &IMPORTER }
extern "C" fn get_exporter() -> *const RigExporterV1 { &EXPORTER }
const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: include_str!("../plugin.toml") };
bw_plugin_abi::export_plugin!(ENTRY);
