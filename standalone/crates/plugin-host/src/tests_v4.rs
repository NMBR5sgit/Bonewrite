//! Plugin ABI v4 (ADR-0066 slice 2): the suggester kind. The native
//! suggest path (options, file roots, the plugin-memory ownership rule,
//! failures), the ABI handle -> IR id mapping, the in-process refusal and
//! v3 compatibility.

use super::*;
use crate::native::{Fns, NativeAdapter};
use bw_ir::{IrMesh, IrScene};
use serde_json::{Value, json};

/// A suggester stub driven by its `mode` option.
mod sg {
    use bw_plugin_abi::sdk::*;
    use bw_plugin_abi::*;
    use std::ffi::c_char;

    pub const MANIFEST: &str = "id = \"test.sg\"\nname = \"SG\"\nversion = \"0.1.0\"\napi_version = \"4\"\nkinds = [\"suggester\"]\ncapabilities = [\"read_files\"]\n[suggester]\nmodel_licence = \"none\"\npath_options = [\"file\"]\n";
    static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V4, plugin_id: c"test.sg".as_ptr(), kinds: RIG_KIND_SUGGESTER };
    static OUT: SuggestionSlot = SuggestionSlot::new();

    pub extern "C" fn info() -> *const RigPluginInfo {
        &INFO
    }
    pub extern "C" fn init(_h: *mut RigHost) -> i32 {
        RIG_OK
    }
    pub extern "C" fn shutdown() {}
    extern "C" fn schema() -> *const c_char {
        c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"mode\":{\"type\":\"string\",\"enum\":[\"echo\",\"read\",\"fail\",\"nothing\",\"nomesh\",\"badhandle\",\"cancel\"],\"default\":\"echo\"},\"file\":{\"type\":\"string\",\"default\":\"\"}}}".as_ptr()
    }

    fn doc(mesh: Option<i32>) -> String {
        let m = mesh.map(|m| format!("\"mesh\":{m},")).unwrap_or_default();
        format!("{{\"schema\":\"{RIG_SUGGESTION_SCHEMA}\",{m}\"space\":\"world\",\"joints\":[{{\"position\":[0.0,0.0,0.0]}}]}}")
    }

    extern "C" fn suggest(h: *mut RigHost, scene: *const RigScene, mesh: i32, opts: *const c_char, out: *mut *const c_char) -> i32 {
        guard(|| {
            // SAFETY: host-provided pointers.
            let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
            // SAFETY: as above.
            let opts: serde_json::Value = serde_json::from_str(unsafe { cstr_arg(opts) }.unwrap_or("{}")).unwrap_or_default();
            let s = |k: &str| opts.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let vertices = SceneReader::new(host, scene).mesh(mesh as usize).map_or(0, |m| m.positions.len());
            host.log(RIG_LOG_WARN, &format!("sg: mesh {mesh} has {vertices} vertices"));
            // SAFETY: `out` is the host's out_suggestion_json argument.
            let give = |text: &str| unsafe { OUT.hand_out(text, out) };
            match s("mode").as_str() {
                "echo" => give(&doc(Some(mesh))),
                "read" => match host.read_file(&s("file")) {
                    Ok(b) => give(&String::from_utf8_lossy(&b)),
                    Err(e) => e,
                },
                "fail" => {
                    let (c, m) = (c_string("SG_FAILED"), c_string("asked to fail"));
                    (host.raw().scene_report)(scene as *mut RigScene, RIG_CAT_ERROR, RIG_SEV_HIGH, c.as_ptr(), m.as_ptr());
                    RIG_ERR_FORMAT
                }
                "nothing" => RIG_OK,
                "nomesh" => give(&doc(None)),
                "badhandle" => give(&doc(Some(99))),
                "cancel" => RIG_ERR_CANCELLED,
                _ => RIG_ERR_INVALID,
            }
        })
    }
    static SUGGESTER: RigSuggesterV1 = RigSuggesterV1 { suggest, options_schema_json: schema };
    pub extern "C" fn get_suggester() -> *const RigSuggesterV1 {
        &SUGGESTER
    }
}

/// Mesh ids differ from their handles (indices): handle 0 is id 5, 1 is id 2.
fn scene() -> IrScene {
    let tri = vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let mut s = IrScene::default();
    s.meshes.push(IrMesh { id: 5, name: "body".into(), positions: tri.clone(), indices: vec![0, 1, 2], ..Default::default() });
    s.meshes.push(IrMesh { id: 2, name: "head".into(), positions: tri, indices: vec![0, 1, 2], ..Default::default() });
    s
}

fn fns(get_suggester: Option<FnGetSuggester>) -> Fns {
    Fns { info: sg::info, init: sg::init, shutdown: sg::shutdown, get_importer: None, get_exporter: None, get_suggester }
}

fn registry(approve_read: bool) -> Registry {
    let mut t = Trust::default();
    if approve_read {
        t.approve("test.sg", "read_files");
    }
    let mut r = Registry::new(t);
    let m = PluginManifest::parse(sg::MANIFEST).unwrap();
    let a = NativeAdapter::new(&m, fns(Some(sg::get_suggester)), None).unwrap();
    r.register_adapter(m, Origin::Builtin, None, Some(Box::new(a)));
    r
}

fn op(options: Value) -> OpOptions {
    OpOptions { plugin_id: Some("test.sg".into()), options_json: Some(options.to_string()), ..Default::default() }
}

fn codes(r: &FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(tag: &str) -> Tmp {
    let p = std::env::temp_dir().join(format!("bw_v4_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

#[test]
fn suggest_maps_the_abi_handle_to_the_ir_mesh_id() {
    let r = registry(true);
    let p = r.get("test.sg").unwrap();
    assert!(p.has_suggester() && p.has_kind("suggester") && !p.has_importer());
    assert!(p.suggest_schema().unwrap().contains("\"mode\""));
    let s = scene();
    // IR mesh 2 is handle 1; the plugin answers with handle 1, the host maps it back.
    let o = r.suggest(&s, 2, op(json!({}))).unwrap();
    let v: Value = serde_json::from_str(&o.json).unwrap();
    assert_eq!(v["mesh"], json!(2));
    assert_eq!(v["joints"][0]["position"], json!([0.0, 0.0, 0.0]));
    assert_eq!(o.plugin_id, "test.sg");
    assert_eq!(o.report.operation, "suggest");
    // The warning log is kept as a report entry.
    assert!(o.report.entries.iter().any(|e| e.code == "PLUGIN_LOG" && e.message.contains("mesh 1 has 3 vertices")), "{:?}", o.report.entries);
    // `run_suggester` (the worker's entry) returns the plugin text unchanged.
    let raw = r.run_suggester(&s, 1, op(json!({}))).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&raw.json).unwrap()["mesh"], json!(1));
}

#[test]
fn missing_and_invalid_handles() {
    let r = registry(true);
    let s = scene();
    let o = r.suggest(&s, 5, op(json!({"mode": "nomesh"}))).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&o.json).unwrap()["mesh"], json!(5));
    assert!(codes(&o.report).contains(&"SUGGESTION_MESH_SET"));
    match r.suggest(&s, 5, op(json!({"mode": "badhandle"}))) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_INVALID);
            assert!(codes(&report).contains(&"SUGGESTION_MESH_INVALID"), "{:?}", report.entries);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(r.suggest(&s, 77, op(json!({}))), Err(HostError::Options(m)) if m.contains("no mesh has id 77")));
    assert!(matches!(r.run_suggester(&s, 2, op(json!({}))), Err(HostError::Options(m)) if m.contains("out of range")));
}

#[test]
fn mesh_mapping_never_guesses() {
    let s = scene();
    let mut rep = FidelityReport::default();
    // A name is kept; text that is not an object is passed on for the intake to reject.
    let named = json!({"mesh": "head"}).to_string();
    assert_eq!(map_suggestion_mesh(&named, &s, 0, &mut rep).unwrap(), named);
    assert_eq!(map_suggestion_mesh("not json", &s, 0, &mut rep).unwrap(), "not json");
    assert_eq!(map_suggestion_mesh("[1]", &s, 0, &mut rep).unwrap(), "[1]");
    assert!(rep.entries.is_empty());
    assert!(map_suggestion_mesh(&json!({"mesh": -1}).to_string(), &s, 0, &mut rep).is_none());
    assert!(map_suggestion_mesh(&json!({"mesh": 1.5}).to_string(), &s, 0, &mut rep).is_none());
    assert_eq!(codes(&rep), ["SUGGESTION_MESH_INVALID", "SUGGESTION_MESH_INVALID"]);
    // Every other field survives the rewrite.
    let full = json!({"schema": "bonewrite.suggestion/1", "mesh": 0, "space": "mesh", "units_per_meter": 100.0, "joints": [{"position": [0.1, 0.25, 1e-7]}], "extra": {"k": [1, 2]}});
    let out: Value = serde_json::from_str(&map_suggestion_mesh(&full.to_string(), &s, 0, &mut rep).unwrap()).unwrap();
    let mut want = full.clone();
    want["mesh"] = json!(5);
    assert_eq!(out, want);
}

#[test]
fn file_options_become_read_roots_and_need_approval() {
    let d = tmp("roots");
    let f = d.0.join("rec.json");
    std::fs::write(&f, json!({"schema": "bonewrite.suggestion/1", "mesh": 0}).to_string()).unwrap();
    let r = registry(true);
    let (opts, roots) = r.suggest_inputs("test.sg", Some(&json!({"mode": "read", "file": f}).to_string())).unwrap();
    let canon = std::fs::canonicalize(&f).unwrap();
    assert_eq!(roots, [canon.parent().unwrap().to_path_buf()]);
    assert_eq!(serde_json::from_str::<Value>(&opts).unwrap()["file"], json!(display_path(&canon).to_string_lossy()));
    let o = r.suggest(&scene(), 5, op(json!({"mode": "read", "file": f}))).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&o.json).unwrap()["mesh"], json!(5));
    // A missing file is a host error before the plugin runs.
    assert!(
        matches!(r.suggest_inputs("test.sg", Some(&json!({"file": d.0.join("nope.json")}).to_string())), Err(HostError::Io(m)) if m.contains("option 'file'"))
    );
    assert!(matches!(r.suggest_inputs("test.sg", Some(&json!({"file": d.0}).to_string())), Err(HostError::Io(m)) if m.contains("is not a file")));
    // Unknown options are refused by the schema.
    assert!(matches!(r.suggest_inputs("test.sg", Some("{\"model\":1}")), Err(HostError::Options(_))));
    // Without the approval the host refuses the read and says why.
    let denied = registry(false);
    assert!(denied.get("test.sg").unwrap().notes.iter().any(|n| n.contains("'read_files' declared but not approved")));
    match denied.suggest(&scene(), 5, op(json!({"mode": "read", "file": f}))) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_PERMISSION);
            assert!(codes(&report).contains(&"CAPABILITY_DENIED"), "{:?}", report.entries);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn failures_keep_the_report() {
    let r = registry(true);
    let s = scene();
    match r.suggest(&s, 5, op(json!({"mode": "fail"}))) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_FORMAT);
            assert!(codes(&report).contains(&"SG_FAILED") && codes(&report).contains(&"PLUGIN_LOG"), "{:?}", report.entries);
        }
        other => panic!("{other:?}"),
    }
    match r.suggest(&s, 5, op(json!({"mode": "nothing"}))) {
        Err(HostError::Plugin { code, report, .. }) => assert!(code == RIG_ERR_INVALID && codes(&report).contains(&"SUGGESTION_MISSING")),
        other => panic!("{other:?}"),
    }
    assert!(matches!(r.suggest(&s, 5, op(json!({"mode": "cancel"}))), Err(HostError::Cancelled)));
    let e = r.suggest(&s, 5, OpOptions::default()).unwrap_err();
    assert!(matches!(&e, HostError::NoSuggester(m) if m.contains("no plugin id")), "{e:?}");
    let e = r.suggest(&s, 5, OpOptions { plugin_id: Some("nobody.here".into()), ..Default::default() }).unwrap_err();
    assert!(e.to_string().contains("not registered"), "{e}");
}

#[test]
fn a_declared_suggester_must_export_its_vtable() {
    let m = PluginManifest::parse(sg::MANIFEST).unwrap();
    let e = NativeAdapter::new(&m, fns(None), None).err().unwrap().to_string();
    assert!(e.contains("rig_get_suggester is missing"), "{e}");
    // Statically linked plugins have no suggester entry, so a v4 suggester
    // cannot be registered in-process that way either.
    let entry = PluginEntry { info: sg::info, init: sg::init, shutdown: sg::shutdown, get_importer: None, get_exporter: None, manifest_toml: sg::MANIFEST };
    assert!(matches!(Registry::default().register_builtin(entry), Err(HostError::Abi(_))));
}

#[test]
fn editor_registries_refuse_suggester_packages_without_the_worker() {
    let d = tmp("refuse");
    let pkg = d.0.join("sg");
    std::fs::create_dir_all(pkg.join("bin").join(manifest::platform_dir())).unwrap();
    std::fs::write(pkg.join("plugin.toml"), sg::MANIFEST).unwrap();
    let e = Registry::default().load_package(&pkg).err().unwrap().to_string();
    assert!(e.contains("suggesters run only in bonewrite-worker"), "{e}");
    // With in-process suggesters allowed (worker / conformance) the refusal
    // is gone and the library itself is looked for.
    let mut r = Registry::default();
    r.allow_in_process_suggesters();
    let e = r.load_package(&pkg).err().unwrap().to_string();
    assert!(!e.contains("bonewrite-worker"), "{e}");
}

/// v3 compatibility: a v3 plugin that lists the kind (accepted since v1,
/// with no entry points) loads unchanged; its suggester is simply not used.
mod v3 {
    use bw_plugin_abi::*;
    pub const MANIFEST: &str = "id = \"test.sg3\"\nname = \"SG3\"\nversion = \"0.1.0\"\napi_version = \"3\"\nkinds = [\"suggester\", \"validator\"]\n";
    static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"test.sg3".as_ptr(), kinds: RIG_KIND_SUGGESTER | RIG_KIND_VALIDATOR };
    extern "C" fn info() -> *const RigPluginInfo {
        &INFO
    }
    extern "C" fn init(h: *mut RigHost) -> i32 {
        // A v3 plugin sees a v3 host table.
        // SAFETY: the host passes its table.
        if unsafe { (*h).api_version } == RIG_API_V3 { RIG_OK } else { RIG_ERR_INVALID }
    }
    extern "C" fn shutdown() {}
    pub const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: None, get_exporter: None, manifest_toml: MANIFEST };
}

#[test]
fn v3_plugins_listing_the_kind_load_unchanged() {
    let mut r = Registry::default();
    let p = r.register_builtin(v3::ENTRY).unwrap();
    assert!(!p.has_suggester());
    assert!(p.notes.iter().any(|n| n.contains("kind 'suggester' needs api_version 4")), "{:?}", p.notes);
    let e = r.suggest(&scene(), 5, OpOptions { plugin_id: Some("test.sg3".into()), ..Default::default() }).unwrap_err();
    assert!(matches!(&e, HostError::NoSuggester(m) if m.contains("declares api_version 3")), "{e:?}");
    // A v3 manifest listing the kind is not refused by the isolation gate.
    assert!(!PluginManifest::parse(v3::MANIFEST).unwrap().runs_suggester());
}

#[test]
fn hosts_reject_newer_api_versions_cleanly() {
    // What a v3 host did with a v4 manifest is what this host does with v5.
    let e = Registry::default()
        .register_builtin(PluginEntry {
            manifest_toml: "id = \"test.v5\"\nname = \"V5\"\nversion = \"1\"\napi_version = \"5\"\nkinds = [\"suggester\"]\n",
            ..v3::ENTRY
        })
        .err()
        .unwrap();
    assert!(e.to_string().contains("manifest api_version 5, host supports 1 to 4"), "{e}");
}
