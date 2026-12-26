//! MikuMikuDance adapter for Bonewrite (RIG_API_VERSION 3): import
//! (ADR-0061) and export (ADR-0064).
//!
//! Reads PMX 2.0 / 2.1 models ([`pmx`]), PMD models ([`pmd`], Shift-JIS
//! text through `encoding_rs`) and VMD motion ([`vmd`]). Models map to one
//! mesh with a submesh per material, one skeleton (bones reordered parents
//! first), BDEF1/2/4 skin weights (SDEF and QDEF approximated), vertex
//! morphs as blend shapes, group and bone morphs as rig expressions, IK as
//! CCD constraints with their link limits, fixed axes as hinges and append
//! bones as drivers ([`read`]). A VMD becomes an animation clip on the
//! model named by the `model` import option, or on a skeleton with one
//! bone per track when none is given ([`motion`]). MMD's left-handed space
//! is converted to right-handed Y-up metres (`scale`, default 0.08 m per
//! unit). Everything without an IR equivalent stays in scene, bone and
//! constraint extensions and is reported.
//!
//! Export writes a `.pmx` (PMX 2.0, or 2.1 when option `allow_pmx21` is
//! set and the scene needs it; [`write`]) or, by the output extension, a
//! `.vmd` of one animation clip ([`write_vmd`]), both through the
//! encoders of [`encode`]. This rlib exposes [`ENTRY`] for
//! built-in registration; `formats/pmx/plugin` is the cdylib twin.

mod bin;
mod encode;
mod model;
mod motion;
mod pmd;
mod pmx;
mod read;
mod vmd;
mod write;
mod write_vmd;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_export;
#[cfg(test)]
mod writer;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Value as J, json};
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.pmx";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.pmx".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pmx,
    Pmd,
    Vmd,
}

fn kind_of(head: &[u8]) -> Option<Kind> {
    if head.starts_with(b"PMX ") {
        Some(Kind::Pmx)
    } else if head.len() >= 7 && head.starts_with(b"Pmd") && f32::from_le_bytes([head[3], head[4], head[5], head[6]]) == 1.0 {
        Some(Kind::Pmd)
    } else if vmd::is_vmd(head) {
        Some(Kind::Vmd)
    } else {
        None
    }
}

fn sniff(head: &[u8]) -> i32 {
    if kind_of(head).is_some() { 100 } else { 0 }
}

fn head<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: the host passes `n` readable bytes at `p`.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}

extern "C" fn can_read(h: *const u8, n: usize, _ext: *const c_char) -> i32 {
    guard(|| (sniff(head(h, n)) > 0) as i32)
}
extern "C" fn probe(_path: *const c_char, h: *const u8, n: usize) -> i32 {
    guard(|| sniff(head(h, n)))
}

extern "C" fn import_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"scale\":{\"type\":\"number\",\"exclusiveMinimum\":0,\"default\":0.08,\"description\":\"Metres per MMD unit (MMD models are about 20 units tall; 0.08 makes that 1.6 m)\"},\"model\":{\"type\":\"string\",\"default\":\"\",\"description\":\"VMD import only: the .pmx or .pmd model the motion animates, relative to the .vmd file; it must lie below that file's folder (the host only grants reads there). Without it, the motion gets a skeleton with one bone per track\"}}}".as_ptr()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        let options = unsafe { options_json(opt) };
        match run_import(host, path, options, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };

extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}

extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"scale\":{\"type\":\"number\",\"exclusiveMinimum\":0,\"default\":0.08,\"description\":\"Metres per MMD unit (0.08 makes a 1.6 m figure 20 units tall)\"},\"encoding\":{\"type\":\"string\",\"enum\":[\"utf-16le\",\"utf-8\"],\"default\":\"utf-16le\",\"description\":\"PMX text encoding (MMD reads both; UTF-16LE is what PMX Editor writes)\"},\"allow_pmx21\":{\"type\":\"boolean\",\"default\":false,\"description\":\"Write PMX 2.1 when the scene has 2.1 data (QDEF, flip / impulse morphs, soft bodies); MMD and most readers load 2.0 only\"},\"skeleton\":{\"type\":\"integer\",\"minimum\":-1,\"default\":-1,\"description\":\"Skeleton to write (a PMX model has one); -1 picks the first skeleton that skins a mesh\"},\"clip\":{\"type\":\"integer\",\"minimum\":0,\"default\":0,\"description\":\"VMD export only: the animation clip to write (0-based)\"}}}".as_ptr()
}

/// Nothing to check without the output path and options (the target, PMX
/// or VMD, follows the extension): `export` reports every entry.
extern "C" fn validate(h: *mut RigHost, _scene: *const RigScene, _report: *mut RigReport) -> i32 {
    guard(|| if h.is_null() { RIG_ERR_INVALID } else { RIG_OK })
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // SAFETY: null or a valid options struct with a NUL-terminated string.
        let options = unsafe { opt.as_ref().and_then(|o| cstr_arg(o.options_json)) }.filter(|s| !s.trim().is_empty()).unwrap_or("{}");
        match write::export(host, scene, path, options) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write: export, options_schema_json: export_schema };

extern "C" fn get_exporter() -> *const RigExporterV1 {
    &EXPORTER
}

/// Entry points for static registration and for `export_plugin!`.
pub const ENTRY: PluginEntry =
    PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: MANIFEST };
fn parse_model(kind: Kind, bytes: &[u8]) -> Result<model::Model, (&'static str, String)> {
    match kind {
        Kind::Pmx => pmx::parse(bytes).map_err(|e| ("PMX_INVALID", e)),
        Kind::Pmd => pmd::parse(bytes).map_err(|e| ("PMD_INVALID", e)),
        Kind::Vmd => Err(("PMX_MODEL_OPTION_INVALID", "the 'model' option names a VMD file, not a PMX or PMD model".into())),
    }
}

fn stem(path: &str) -> String {
    let name = read::last_component(path);
    name.rsplit_once('.').map_or(name, |(s, _)| s).to_string()
}

fn send_rig(w: &mut SceneWriter<'_>, t: &mut read::Tally, b: &read::Built) -> Result<(), i32> {
    if b.bones_json.is_empty() && b.constraints.is_empty() && b.expressions.is_empty() {
        return Ok(());
    }
    let rig = json!({ "schema": RIG_DATA_SCHEMA, "bones": b.bones_json, "rig": { "constraints": b.constraints, "expressions": b.expressions } });
    match w.set_rig_json(&rig.to_string()) {
        Ok(()) | Err(RIG_ERR_INVALID) => Ok(()),
        Err(e) => {
            t.flush(w);
            Err(e)
        }
    }
}

fn run_import(host: Host<'_>, path: &str, options: &str, scene: *mut RigScene) -> Result<(), i32> {
    let mut w = SceneWriter::new(host, scene);
    host.checkpoint(0.0, "reading MMD file")?;
    let opts = match read::parse_opts(options) {
        Ok(o) => o,
        Err(e) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "PMX_OPTIONS_INVALID", &e);
            return Err(RIG_ERR_INVALID);
        }
    };
    let bytes = host.read_file(path)?;
    let Some(kind) = kind_of(&bytes) else {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "PMX_INVALID", "not a PMX, PMD or VMD (Vocaloid Motion Data 0002) file");
        return Err(RIG_ERR_FORMAT);
    };
    let s = opts.scale;
    let mut t = read::Tally::default();
    let fmt = match kind {
        Kind::Pmx => "pmx",
        Kind::Pmd => "pmd",
        Kind::Vmd => "vmd",
    };
    w.set_metadata("format", &J::from(fmt).to_string())?;
    w.set_metadata("source_up_axis", "\"y\"")?;
    w.set_metadata("source_unit_scale_meters", &J::from(s).to_string())?;
    w.set_metadata("source_right_handed", "false")?;
    w.set_metadata("import_option.scale", &J::from(s).to_string())?;
    t.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "PMX_AXES_CONVERTED",
        "left-handed MMD space converted to right-handed Y-up: (x, y, z) → (x, y, -z), quaternions (x, y, z, w) → (-x, -y, z, w), triangle winding reversed",
    );
    t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_UNITS_SCALED", format!("MMD units scaled by {s} m (import option 'scale')"));

    match kind {
        Kind::Pmx | Kind::Pmd => {
            if opts.model.is_some() {
                t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "PMX_OPTION_IGNORED", "the 'model' option applies to VMD imports only; ignored");
            }
            let m = match parse_model(kind, &bytes) {
                Ok(m) => m,
                Err((code, e)) => {
                    t.flush(&mut w);
                    w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, &e);
                    return Err(RIG_ERR_FORMAT);
                }
            };
            let b = match read::build_model(host, &mut w, &mut t, &m, path, s) {
                Ok(b) => b,
                Err(e) => {
                    t.flush(&mut w);
                    return Err(e);
                }
            };
            send_rig(&mut w, &mut t, &b)?;
        }
        Kind::Vmd => {
            let v = match vmd::parse(&bytes) {
                Ok(v) => v,
                Err(e) => {
                    t.flush(&mut w);
                    w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "VMD_INVALID", &e);
                    return Err(RIG_ERR_FORMAT);
                }
            };
            let clip = stem(path);
            let result = match &opts.model {
                Some(rel) => {
                    let dir = read::parent_dir(path).unwrap_or(".").to_string();
                    let mp = read::join(&dir, rel);
                    let fail = |w: &mut SceneWriter<'_>, t: &read::Tally, msg: String| {
                        t.flush(w);
                        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "PMX_MODEL_OPTION_INVALID", &msg);
                        Err(RIG_ERR_INVALID)
                    };
                    if !read::inside(&mp, &dir) {
                        return fail(&mut w, &t, format!("model '{rel}' does not lie below the folder of the .vmd file, where the host grants reads"));
                    }
                    let mb = match host.read_file(&mp) {
                        Ok(b) => b,
                        Err(_) => return fail(&mut w, &t, format!("model '{rel}' could not be read")),
                    };
                    let Some(mk) = kind_of(&mb).filter(|k| *k != Kind::Vmd) else {
                        return fail(&mut w, &t, format!("model '{rel}' is not a PMX or PMD file"));
                    };
                    let m = match parse_model(mk, &mb) {
                        Ok(m) => m,
                        Err((code, e)) => {
                            t.flush(&mut w);
                            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, &format!("model '{rel}': {e}"));
                            return Err(RIG_ERR_FORMAT);
                        }
                    };
                    w.set_metadata("import_option.model", &J::from(rel.clone()).to_string())?;
                    read::build_model(host, &mut w, &mut t, &m, &mp, s).and_then(|b| {
                        host.checkpoint(0.8, "mapping motion")?;
                        let tgt = motion::Target { skel: b.skel.as_ref().map(|(h, sk)| (*h, sk)), model: Some((&m, &b)) };
                        motion::build_motion(&mut w, &mut t, &v, &tgt, s, &clip)?;
                        send_rig(&mut w, &mut t, &b)
                    })
                }
                None => {
                    t.add(
                        RIG_CAT_WARNING,
                        RIG_SEV_MEDIUM,
                        "VMD_NO_MODEL",
                        "no 'model' option: the motion drives a skeleton with one root bone per track at the origin (identity rest); retarget it by bone name onto a model",
                    );
                    let sk = motion::track_skel(&v, s);
                    let mut skel = None;
                    if !sk.names.is_empty() {
                        let name = if v.model_name.is_empty() { clip.clone() } else { v.model_name.clone() };
                        let h = w.add_skeleton(&name)?;
                        for k in 0..sk.names.len() {
                            w.add_bone(
                                h,
                                &BoneArgs {
                                    id: k as u32,
                                    parent_index: -1,
                                    name: &sk.names[k],
                                    rest_local: RigTrs::IDENTITY,
                                    bind_local: RigTrs::IDENTITY,
                                    length: s,
                                    roll: 0.0,
                                    deform: true,
                                    role: 0,
                                },
                            )?;
                        }
                        w.add_node(&name, -1, RigTrs::IDENTITY, -1, h)?;
                        skel = Some(h);
                    }
                    let tgt = motion::Target { skel: skel.map(|h| (h, &sk)), model: None };
                    motion::build_motion(&mut w, &mut t, &v, &tgt, s, &clip)
                }
            };
            if let Err(e) = result {
                t.flush(&mut w);
                return Err(e);
            }
        }
    }
    t.flush(&mut w);
    host.progress(1.0, "MMD file read");
    Ok(())
}
