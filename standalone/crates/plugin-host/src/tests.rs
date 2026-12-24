//! Host tests driven by a real plugin written against the SDK (`tri`).

use super::*;
use crate::scene_api::HostScene;
use bw_plugin_abi::sdk::cstr_owned;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::Ordering;

mod tri {
    use bw_plugin_abi::sdk::*;
    use bw_plugin_abi::*;
    use std::ffi::c_char;

    pub const MANIFEST: &str = r#"
id = "test.tri"
name = "TRI test format"
version = "0.1.0"
api_version = "1"
kinds = ["importer", "exporter"]
capabilities = ["read_files", "write_files"]
[importer]
extensions = ["tri"]
sniff_bytes = 4
[exporter]
extensions = ["tri"]
requires = ["skeleton"]
"#;
    static INFO: RigPluginInfo =
        RigPluginInfo { api_version: RIG_API_V1, plugin_id: c"test.tri".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

    extern "C" fn info() -> *const RigPluginInfo {
        &INFO
    }
    extern "C" fn init(_h: *mut RigHost) -> i32 {
        RIG_OK
    }
    extern "C" fn shutdown() {}

    fn magic(head: *const u8, n: usize) -> bool {
        // SAFETY: host passes `n` readable bytes.
        n >= 4 && unsafe { std::slice::from_raw_parts(head, 4) } == b"TRI1"
    }
    extern "C" fn can_read(head: *const u8, n: usize, _ext: *const c_char) -> i32 {
        guard(|| magic(head, n) as i32)
    }
    extern "C" fn probe(_p: *const c_char, head: *const u8, n: usize) -> i32 {
        guard(|| if magic(head, n) { 90 } else { 0 })
    }
    extern "C" fn import_schema() -> *const c_char {
        c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"scale\":{\"type\":\"number\",\"minimum\":0.001,\"default\":1.0}}}".as_ptr()
    }
    extern "C" fn export_schema() -> *const c_char {
        c"{\"type\":\"object\",\"properties\":{\"fail\":{\"type\":\"boolean\"},\"escape\":{\"type\":\"string\"},\"mutate\":{\"type\":\"boolean\"}}}".as_ptr()
    }

    fn opts(p: *const RigImportOptions) -> serde_json::Value {
        // SAFETY: host-provided options.
        serde_json::from_str(unsafe { options_json(p) }).unwrap_or_default()
    }

    extern "C" fn read(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
        guard(|| match read_impl(h, path, opt, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        })
    }

    fn read_impl(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> Result<(), i32> {
        // SAFETY: host-provided.
        let host = unsafe { Host::from_raw(h) }.ok_or(RIG_ERR_INVALID)?;
        let path = unsafe { cstr_arg(path) }.ok_or(RIG_ERR_INVALID)?;
        let scale = opts(opt)["scale"].as_f64().unwrap_or(1.0) as f32;
        let text = String::from_utf8_lossy(&host.read_file(path)?).into_owned();
        let mut w = SceneWriter::new(host, scene);
        if !text.starts_with("TRI1") {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "TRI_MAGIC", "not a TRI1 file");
            return Err(RIG_ERR_FORMAT);
        }
        if text.contains("PANIC") {
            panic!("plugin bug");
        }
        if let Some(other) = text.lines().find_map(|l| l.strip_prefix("OUTSIDE ")) {
            let rc = host.read_file(other.trim()).err().unwrap_or(RIG_OK);
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "TRI_OUTSIDE", &format!("rc {rc}"));
            // A successful read here would be a host bug.
            return Err(if rc == RIG_OK { RIG_ERR_INTERNAL } else { rc });
        }
        if text.contains("CANCEL") {
            host.checkpoint(0.5, "half")?;
        }
        host.progress(0.1, "start");
        host.log(RIG_LOG_WARN, "test warning");
        host.log(RIG_LOG_DEBUG, "debug only");
        let s = scale;
        let mesh = w.add_mesh("tri", &[[0.0, 0.0, 0.0], [s, 0.0, 0.0], [0.0, s, 0.0]], &[0, 1, 2])?;
        w.set_vertex_attr(mesh, RIG_ATTR_NORMAL, 0, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0])?;
        w.set_vertex_attr(mesh, RIG_ATTR_UV, 0, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0])?;
        let mat = w.add_material("m", [1.0; 4], 0.0, 0.5)?;
        w.add_submesh(mesh, 0, 3, mat)?;
        w.add_morph(mesh, "up", &[[0.0, 0.0, 0.1]; 3], None, 0.0)?;
        let sk = w.add_skeleton("rig")?;
        let id = RigTrs::IDENTITY;
        let tip = RigTrs { t: [0.0, 1.0, 0.0], r: [0.0, 0.0, 0.0, 2.0], s: [1.0; 3] };
        let bone = |bid, parent, name, t, role| BoneArgs {
            id: bid,
            parent_index: parent,
            name,
            rest_local: t,
            bind_local: t,
            length: 1.0,
            roll: 0.0,
            deform: true,
            role,
        };
        w.add_bone(sk, &bone(0, -1, "root", id, 1))?;
        w.add_bone(sk, &bone(1, 0, "tip", tip, 99))?;
        w.set_skin(mesh, sk, &[1, 2, 1], &[0, 0, 1, 1], &[1.0, 0.5, 0.5, 1.0], &[])?;
        w.add_node("tri", -1, id, mesh, sk)?;
        w.set_extension("test:note", r#"{"a":1}"#)?;
        w.set_metadata("format", "\"tri\"")?;
        w.set_metadata("source_up_axis", "\"z\"")?;
        w.report(RIG_CAT_CONVERTED, RIG_SEV_LOW, "TRI_AXIS", "converted");
        host.progress(1.0, "done");
        Ok(())
    }

    extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
        guard(|| {
            // SAFETY: host-provided.
            let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
            let r = SceneReader::new(host, scene);
            for i in 0..r.extension_count() {
                if let Some((k, _)) = r.extension(i)
                    && k.starts_with("drop:")
                {
                    host.report_add(report, RIG_CAT_DROPPED, RIG_SEV_HIGH, "TRI_EXT_DROPPED", &k);
                }
            }
            RIG_OK
        })
    }

    extern "C" fn write(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
        guard(|| {
            // SAFETY: host-provided.
            let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
            let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
            let o = opts(opt as *const RigImportOptions);
            let r = SceneReader::new(host, scene);
            if o["mutate"] == true {
                let rc = (host.raw().scene_add_skeleton)(scene as *mut RigScene, c"x".as_ptr());
                (host.raw().scene_report)(scene as *mut RigScene, RIG_CAT_WARNING, RIG_SEV_LOW, c"MUTATE_RC".as_ptr(), c_string(&rc.to_string()).as_ptr());
            }
            if let Some(esc) = o["escape"].as_str() {
                return host.write_file(esc, b"x").err().unwrap_or(RIG_OK);
            }
            if o["fail"] == true {
                (host.raw().scene_report)(scene as *mut RigScene, RIG_CAT_ERROR, RIG_SEV_HIGH, c"TRI_FAIL".as_ptr(), c"asked to fail".as_ptr());
                return RIG_ERR_FORMAT;
            }
            let mut out = String::new();
            for mi in 0..r.mesh_count() {
                let m = r.mesh(mi).unwrap();
                let normals = r.vertex_attr(mi, RIG_ATTR_NORMAL, 0).map_or(0, |v| v.len());
                let uv1 = r.vertex_attr(mi, RIG_ATTR_UV, 1).is_none();
                let (_, _, mat) = r.submesh(mi, 0).unwrap_or((0, 0, -9));
                let morph = r.morph(mi, 0).map(|m| m.name).unwrap_or_default();
                let skin = r.skin(mi).map(|s| (s.counts.len(), s.bones.len(), s.inverse_bind_matrices.len()));
                out += &format!(
                    "mesh {} v={} i={} n={normals} uv1_absent={uv1} mat={mat} morph={morph} skin={skin:?} skel={}\n",
                    r.mesh_name(mi).unwrap(),
                    m.positions.len(),
                    m.indices.len(),
                    m.skin_skeleton
                );
            }
            for si in 0..r.skeleton_count() {
                let (name, n) = r.skeleton(si).unwrap();
                let bones: Vec<String> = (0..n).map(|b| r.bone(si, b).unwrap()).map(|b| format!("{}:{}:{}", b.name, b.parent_index, b.role)).collect();
                out += &format!("skel {name} {}\n", bones.join(","));
            }
            for ni in 0..r.node_count() {
                let n = r.node(ni).unwrap();
                out += &format!("node {} mesh={} skel={}\n", n.name, n.mesh, n.skeleton);
            }
            for ei in 0..r.extension_count() {
                let (k, v) = r.extension(ei).unwrap();
                out += &format!("ext {k}={v}\n");
            }
            out += &format!("material {}\n", r.material(0).map(|m| m.name).unwrap_or_default());
            out += &format!("format {}\n", r.metadata("format").unwrap_or_default());
            if host.is_cancelled() {
                return RIG_ERR_CANCELLED;
            }
            host.write_file(path, out.as_bytes()).err().unwrap_or(RIG_OK)
        })
    }

    static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read, options_schema_json: import_schema };
    static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write, options_schema_json: export_schema };
    extern "C" fn get_importer() -> *const RigImporterV1 {
        &IMPORTER
    }
    extern "C" fn get_exporter() -> *const RigExporterV1 {
        &EXPORTER
    }

    pub const ENTRY: PluginEntry = PluginEntry {
        info,
        init,
        shutdown,
        get_importer: Some(get_importer),
        get_exporter: Some(get_exporter),
        manifest_toml: MANIFEST,
    };
}

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_host_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn file(&self, name: &str, content: &str) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn registry() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(tri::ENTRY).unwrap();
    r
}

fn codes(r: &FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

#[test]
fn import_builds_scene_report_and_provenance() {
    let d = TempDir::new("imp");
    let f = d.file("a.tri", "TRI1\n");
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let s2 = seen.clone();
    let out = registry()
        .import(&f, OpOptions { progress: Some(Box::new(move |p, m| s2.lock().unwrap().push((p, m.to_string())))), ..Default::default() })
        .unwrap();
    let s = &out.scene;
    assert_eq!(out.plugin_id, "test.tri");
    let m = &s.meshes[0];
    assert_eq!((m.positions.len(), m.indices.len(), m.normals.len(), m.uvs.len()), (3, 3, 3, 1));
    assert_eq!(m.submeshes[0].material, Some(0));
    assert_eq!(m.blend_shapes[0].name, "up");
    let sk = &s.skeletons[0];
    assert_eq!(sk.bones.len(), 2);
    assert_eq!(sk.root_count, 1);
    assert_eq!(sk.bones[0].role, bw_ir::BoneRole::Root);
    assert_eq!(sk.bones[1].role, bw_ir::BoneRole::Free, "unknown role code → free");
    assert!((sk.bones[1].rest_local.r[3] - 1.0).abs() < 1e-12, "quaternion normalized");
    let skin = m.skin.as_ref().unwrap();
    assert!((skin.inverse_bind_matrices[1][13] + 1.0).abs() < 1e-12, "IBM derived from bind pose");
    assert_eq!(skin.influences_per_vertex[1].len(), 2);
    assert_eq!(s.nodes[0].mesh, Some(m.id));
    assert_eq!(s.extensions.data["test:note"], serde_json::json!({"a": 1}));
    let md = &s.source_metadata;
    assert_eq!(md.format.as_deref(), Some("tri"));
    assert_eq!(md.source_up_axis, Some(bw_math::UpAxis::Z));
    assert_eq!(md.adapter_id.as_deref(), Some("test.tri"));
    assert_eq!(md.adapter_version.as_deref(), Some("0.1.0"));
    assert_eq!(md.import_options["scale"], 1.0, "schema default recorded as provenance");
    let c = codes(&out.report);
    for want in ["TRI_AXIS", "IBM_FROM_BIND", "QUAT_NORMALIZED", "BONE_ROLE_UNKNOWN", "PLUGIN_LOG"] {
        assert!(c.contains(&want), "{want} missing: {}", out.report.to_text());
    }
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    assert_eq!(out.logs.len(), 2);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.first().unwrap().1, "start");
    assert_eq!(seen.last().unwrap().0, 1.0);
}

#[test]
fn options_are_validated_against_plugin_schema() {
    let d = TempDir::new("opt");
    let f = d.file("a.tri", "TRI1\n");
    let r = registry();
    let o = |j: &str| OpOptions { options_json: Some(j.into()), ..Default::default() };
    let out = r.import(&f, o(r#"{"scale":2.5}"#)).unwrap();
    assert_eq!(out.scene.meshes[0].positions[1][0], 2.5);
    assert!(matches!(r.import(&f, o(r#"{"scale":0}"#)), Err(HostError::Options(_))));
    assert!(matches!(r.import(&f, o(r#"{"bogus":1}"#)), Err(HostError::Options(_))));
    assert!(matches!(r.import(&f, o("[]")), Err(HostError::Options(_))));
}

#[test]
fn selection_magic_first_then_extension() {
    let d = TempDir::new("sel");
    let r = registry();
    // Magic wins over a foreign extension.
    let by_magic = d.file("x.dat", "TRI1\n");
    assert_eq!(r.import(&by_magic, OpOptions::default()).unwrap().plugin_id, "test.tri");
    // Extension match with bad magic still reaches the plugin → format error with details kept.
    let bad = d.file("bad.tri", "NOPE");
    match r.import(&bad, OpOptions::default()) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_FORMAT);
            assert!(codes(&report).contains(&"TRI_MAGIC"));
        }
        other => panic!("{other:?}"),
    }
    let unknown = d.file("x.zzz", "hello");
    assert!(matches!(r.import(&unknown, OpOptions::default()), Err(HostError::NoImporter(_))));
    assert!(matches!(r.import(&d.0.join("missing.tri"), OpOptions::default()), Err(HostError::Io(_))));
    assert!(matches!(r.import(&d.0, OpOptions::default()), Err(HostError::Io(_))), "directory");
    let empty = d.file("empty.tri", "");
    assert!(matches!(r.import(&empty, OpOptions::default()), Err(HostError::Plugin { code: RIG_ERR_FORMAT, .. })));
}

#[test]
fn plugin_panic_is_contained() {
    let d = TempDir::new("panic");
    let f = d.file("p.tri", "TRI1 PANIC");
    match registry().import(&f, OpOptions::default()) {
        Err(HostError::Plugin { code, .. }) => assert_eq!(code, RIG_ERR_INTERNAL),
        other => panic!("{other:?}"),
    }
}

#[test]
fn reads_outside_the_import_directory_are_denied() {
    let d = TempDir::new("in");
    let other = TempDir::new("secret");
    let secret = other.file("secret.txt", "s");
    let f = d.file("o.tri", &format!("TRI1\nOUTSIDE {}\n", secret.display()));
    match registry().import(&f, OpOptions::default()) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_PERMISSION);
            assert!(codes(&report).contains(&"CAPABILITY_DENIED"), "{}", report.to_text());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn unapproved_capabilities_are_not_granted() {
    let d = TempDir::new("untrusted");
    let f = d.file("a.tri", "TRI1\n");
    let mut r = Registry::default();
    let p = r.register_static(tri::ENTRY, false).unwrap();
    assert!(!p.granted.read_files);
    assert!(p.notes.iter().any(|n| n.contains("'read_files' declared but not approved")));
    assert!(matches!(r.import(&f, OpOptions::default()), Err(HostError::Plugin { code: RIG_ERR_PERMISSION, .. })));

    let mut trust = Trust::default();
    trust.approve("test.tri", "read_files");
    let mut r = Registry::new(trust);
    r.register_static(tri::ENTRY, false).unwrap();
    assert!(r.import(&f, OpOptions::default()).is_ok());
}

#[test]
fn cancellation_is_honoured() {
    let d = TempDir::new("cancel");
    let f = d.file("c.tri", "TRI1 CANCEL");
    let flag = Arc::new(AtomicBool::new(true));
    let r = registry().import(&f, OpOptions { cancel: Some(flag), ..Default::default() });
    assert!(matches!(r, Err(HostError::Cancelled)), "{r:?}");
}

fn imported() -> (TempDir, IrScene) {
    let d = TempDir::new("exp");
    let f = d.file("a.tri", "TRI1\n");
    let s = registry().import(&f, OpOptions::default()).unwrap().scene;
    (d, s)
}

#[test]
fn export_reads_scene_through_iterators() {
    let (d, mut s) = imported();
    s.extensions.data.insert("drop:thing".into(), serde_json::json!(1));
    let out_path = d.0.join("out.tri");
    let out = registry().export(&s, &out_path, OpOptions::default()).unwrap();
    assert!(codes(&out.report).contains(&"TRI_EXT_DROPPED"));
    assert_eq!(out.report.prominent().count(), 1);
    let text = std::fs::read_to_string(&out_path).unwrap();
    assert!(text.contains("mesh tri v=3 i=3 n=9 uv1_absent=true mat=0 morph=up skin=Some((3, 4, 2)) skel=0"), "{text}");
    assert!(text.contains("skel rig root:-1:1,tip:0:0"), "{text}");
    assert!(text.contains("node tri mesh=0 skel=0"), "{text}");
    assert!(text.contains("ext test:note={\"a\":1}"), "{text}");
    assert!(text.contains("material m"), "{text}");
    assert!(text.contains("format \"tri\""), "{text}");
}

#[test]
fn export_preflight_blocks_unless_forced() {
    let d = TempDir::new("block");
    let s = IrScene::default();
    let p = d.0.join("o.tri");
    match registry().export(&s, &p, OpOptions::default()) {
        Err(HostError::ExportBlocked { report }) => assert!(codes(&report).contains(&"EXPORT_REQUIREMENT")),
        other => panic!("{other:?}"),
    }
    assert!(!p.exists());
    registry().export(&s, &p, OpOptions { force: true, ..Default::default() }).unwrap();
    assert!(p.exists());
}

#[test]
fn export_failures_keep_reports() {
    let (d, s) = imported();
    let r = registry();
    let p = d.0.join("o.tri");
    let o = |j: &str| OpOptions { options_json: Some(j.into()), ..Default::default() };
    match r.export(&s, &p, o(r#"{"fail":true}"#)) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_FORMAT);
            assert!(codes(&report).contains(&"TRI_FAIL"));
        }
        other => panic!("{other:?}"),
    }
    let other = TempDir::new("elsewhere");
    let esc = other.0.join("evil.bin");
    match r.export(&s, &p, o(&serde_json::json!({ "escape": esc.to_string_lossy() }).to_string())) {
        Err(HostError::Plugin { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_PERMISSION);
            assert!(codes(&report).contains(&"CAPABILITY_DENIED"));
        }
        other => panic!("{other:?}"),
    }
    assert!(!esc.exists());
    // Export scenes are read-only for plugins.
    let out = r.export(&s, &p, o(r#"{"mutate":true}"#)).unwrap();
    let e = out.report.entries.iter().find(|e| e.code == "MUTATE_RC").unwrap();
    assert_eq!(e.message, RIG_ERR_PERMISSION.to_string());
    assert!(matches!(r.export(&s, &d.0.join("o.unknown"), OpOptions::default()), Err(HostError::NoExporter(_))));
    assert!(matches!(r.export(&s, &d.0.join("nodir").join("o.tri"), OpOptions::default()), Err(HostError::Io(_))));
}

// ------------------------------------------------------------ registration

extern "C" fn other_info() -> *const RigPluginInfo {
    static I: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V1, plugin_id: c"test.other".as_ptr(), kinds: RIG_KIND_IMPORTER };
    &I
}
extern "C" fn v2_info() -> *const RigPluginInfo {
    static I: RigPluginInfo = RigPluginInfo { api_version: 2, plugin_id: c"test.tri".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };
    &I
}
extern "C" fn v3_info() -> *const RigPluginInfo {
    static I: RigPluginInfo = RigPluginInfo { api_version: 3, plugin_id: c"test.tri".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };
    &I
}
extern "C" fn null_info() -> *const RigPluginInfo {
    std::ptr::null()
}
extern "C" fn failing_init(_h: *mut RigHost) -> i32 {
    RIG_ERR_INTERNAL
}
extern "C" fn null_exporter() -> *const RigExporterV1 {
    std::ptr::null()
}

#[test]
fn registration_validates_binary_against_manifest() {
    let mut r = registry();
    assert!(matches!(r.register_builtin(tri::ENTRY), Err(HostError::Duplicate(_))));

    let cases = [
        PluginEntry { info: other_info, ..tri::ENTRY },
        PluginEntry { info: v2_info, ..tri::ENTRY }, // binary v2, manifest v1
        PluginEntry { info: v3_info, ..tri::ENTRY }, // newer than the host
        PluginEntry { info: null_info, ..tri::ENTRY },
        PluginEntry { init: failing_init, ..tri::ENTRY },
        PluginEntry { get_exporter: Some(null_exporter), ..tri::ENTRY },
        PluginEntry { get_exporter: None, ..tri::ENTRY },
    ];
    for (i, e) in cases.into_iter().enumerate() {
        let mut r = Registry::default();
        let res = r.register_builtin(e);
        assert!(matches!(res, Err(HostError::Abi(_))), "case {i}: {:?}", res.err());
        assert!(r.plugins().is_empty());
    }
    let mut r = Registry::default();
    let bad = PluginEntry { manifest_toml: "id = 3", ..tri::ENTRY };
    assert!(matches!(r.register_builtin(bad), Err(HostError::Manifest(_))));
    let v2 = PluginEntry { manifest_toml: &*Box::leak(tri::MANIFEST.replace("api_version = \"1\"", "api_version = \"2\"").into_boxed_str()), ..tri::ENTRY };
    assert!(matches!(r.register_builtin(v2), Err(HostError::Abi(_))));
}

#[test]
fn load_dir_reports_each_package() {
    let mut r = Registry::default();
    assert!(r.load_dir(Path::new("definitely/not/here")).is_empty());
    let d = TempDir::new("pkgs");
    std::fs::create_dir_all(d.0.join("a_bad")).unwrap();
    std::fs::write(d.0.join("a_bad/plugin.toml"), "garbage = [").unwrap();
    std::fs::create_dir_all(d.0.join("b_nolib")).unwrap();
    std::fs::write(d.0.join("b_nolib/plugin.toml"), tri::MANIFEST.replace("test.tri", "test.nolib")).unwrap();
    std::fs::create_dir_all(d.0.join("c_not_a_package")).unwrap();
    let res = r.load_dir(&d.0);
    assert_eq!(res.len(), 2);
    assert!(matches!(res[0].1, Err(HostError::Manifest(_))));
    assert!(matches!(res[1].1, Err(HostError::Load { .. })));
}

// ------------------------------------------------------------ backend seam (ADR-0025)

const PACK_MANIFEST: &str = r#"
id = "test.pack"
name = "Test pack"
version = "1.0.0"
api_version = "1"
kinds = ["template_pack", "export_preset"]
"#;

#[test]
fn data_only_packages_load_without_code() {
    let d = TempDir::new("data");
    let pkg = d.0.join("test.pack");
    std::fs::create_dir_all(pkg.join("templates")).unwrap();
    std::fs::write(pkg.join("plugin.toml"), PACK_MANIFEST).unwrap();
    let mut r = Registry::default();
    let p = r.load_package(&pkg).unwrap();
    assert_eq!(p.backend(), "data");
    assert!(p.has_kind("template_pack") && p.has_kind("export_preset") && !p.has_kind("importer"));
    assert!(!p.has_importer() && !p.has_exporter() && p.import_schema().is_none());
    assert_eq!(p.package.as_deref(), Some(pkg.as_path()));
    assert_eq!(p.origin, Origin::Dynamic(pkg.clone()));
    // A data package never takes part in import selection.
    let f = d.file("x.tri", "TRI1\n");
    assert!(matches!(r.import(&f, OpOptions::default()), Err(HostError::NoImporter(_))));
    // A code kind without code for this platform is refused, saying why.
    let code = d.0.join("test.code");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::write(code.join("plugin.toml"), tri::MANIFEST.replace("test.tri", "test.code")).unwrap();
    match r.load_package(&code) {
        Err(HostError::Load { message, .. }) => assert!(message.contains("no code for this platform"), "{message}"),
        other => panic!("{:?}", other.map(|p| p.id().to_string())),
    }
}

#[test]
fn unload_and_reload_without_restart() {
    let d = TempDir::new("reload");
    let pkg = d.0.join("test.pack");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("plugin.toml"), PACK_MANIFEST).unwrap();
    let mut r = registry();
    r.load_package(&pkg).unwrap();
    assert!(r.unload("test.tri"), "built-ins unload too");
    assert!(r.get("test.tri").is_none() && !r.unload("test.tri"));
    let f = d.file("a.tri", "TRI1\n");
    assert!(r.import(&f, OpOptions::default()).is_err());
    // Re-registering after unload works (shutdown ran, nothing left behind).
    r.register_builtin(tri::ENTRY).unwrap();
    assert!(r.import(&f, OpOptions::default()).is_ok());
    // reload re-reads the package directory (here: a new version).
    std::fs::write(pkg.join("plugin.toml"), PACK_MANIFEST.replace("1.0.0", "1.1.0")).unwrap();
    assert_eq!(r.reload("test.pack").unwrap().manifest.version, "1.1.0");
    assert!(r.reload("test.tri").is_err(), "a built-in has no package to reload from");
    // Approval changes take effect on reload.
    let mut t = Trust::default();
    t.approve("test.pack", "read_files");
    r.set_trust(t.clone());
    assert_eq!(r.trust(), &t);
}

/// A backend that is not the C ABI: checks that the registry gives it
/// validated options and canonical paths and post-processes its scene.
struct FakeAdapter {
    seen: Arc<StdMutex<Vec<String>>>,
}

impl Adapter for FakeAdapter {
    fn backend(&self) -> &'static str {
        "fake"
    }
    fn has_importer(&self) -> bool {
        true
    }
    fn has_exporter(&self) -> bool {
        true
    }
    fn import_schema(&self) -> Option<String> {
        Some(r#"{"type":"object","properties":{"k":{"type":"integer","default":7}},"additionalProperties":false}"#.into())
    }
    fn export_schema(&self) -> Option<String> {
        None
    }
    fn can_read(&self, head: &[u8], _ext: &str) -> bool {
        head.starts_with(b"FAKE")
    }
    fn probe(&self, _path: &Path, _head: &[u8]) -> u32 {
        250
    }
    fn import(&self, call: ImportCall<'_>) -> Result<Done<IrScene>, Failure> {
        self.seen.lock().unwrap().push(format!("import {} {}", call.options_json, call.path.is_absolute()));
        let mut report = call.report;
        if std::fs::read(call.path).unwrap_or_default().ends_with(b"FAIL") {
            report.error("FAKE_FAILED", "asked to fail");
            return Err(Failure::Plugin { code: RIG_ERR_FORMAT, report });
        }
        report.read("FAKE_READ", "ok");
        let mut scene = IrScene::default();
        scene.nodes.push(bw_ir::IrNode { id: 1, name: "n".into(), parent: Some(99), local: bw_math::Trs::IDENTITY, mesh: None, skeleton: None, tags: vec![], visible: true });
        Ok(Done { value: scene, report, logs: vec![(RIG_LOG_INFO, "hi".into())] })
    }
    fn export(&self, _scene: &IrScene, call: ExportCall<'_>) -> Result<Done<()>, Failure> {
        let codes: Vec<String> = call.report.entries.iter().map(|e| e.code.clone()).collect();
        self.seen.lock().unwrap().push(format!("export force={} {codes:?}", call.force));
        if call.report.has_errors() && !call.force {
            return Err(Failure::Blocked { report: call.report });
        }
        Ok(Done { value: (), report: call.report, logs: vec![] })
    }
}

struct FakeLoader {
    seen: Arc<StdMutex<Vec<String>>>,
}

impl PackageLoader for FakeLoader {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn accepts(&self, pkg: &Path, _manifest: &PluginManifest) -> bool {
        pkg.join("module.fake").is_file()
    }
    fn load(&self, _pkg: &Path, _manifest: &PluginManifest) -> Result<Box<dyn Adapter>, HostError> {
        Ok(Box::new(FakeAdapter { seen: self.seen.clone() }))
    }
}

#[test]
fn added_loaders_run_other_backends_through_the_same_pipeline() {
    let d = TempDir::new("fake");
    let pkg = d.0.join("test.fake");
    std::fs::create_dir_all(&pkg).unwrap();
    let manifest = tri::MANIFEST.replace("test.tri", "test.fake").replace("\"tri\"", "\"fake\"");
    std::fs::write(pkg.join("plugin.toml"), &manifest).unwrap();
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let mut r = registry();
    r.add_loader(Box::new(FakeLoader { seen: seen.clone() }));
    // Not accepted without its module file, and no native bin either.
    assert!(matches!(r.load_package(&pkg), Err(HostError::Load { .. })));
    std::fs::write(pkg.join("module.fake"), "").unwrap();
    let p = r.load_package(&pkg).unwrap();
    assert_eq!(p.backend(), "fake");
    assert!(p.has_importer() && p.has_exporter());

    let f = d.file("a.fake", "FAKE data");
    let out = r.import(&f, OpOptions::default()).unwrap();
    assert_eq!(out.plugin_id, "test.fake");
    assert_eq!(out.logs.len(), 1);
    assert_eq!(seen.lock().unwrap()[0], r#"import {"k":7} true"#, "validated options with defaults, canonical path");
    let md = &out.scene.source_metadata;
    assert_eq!((md.adapter_id.as_deref(), md.format.as_deref()), (Some("test.fake"), Some("fake")));
    assert_eq!(md.import_options["k"], 7);
    let c = codes(&out.report);
    assert!(c.contains(&"FAKE_READ"));
    assert!(out.report.has_errors(), "the host validates what any backend returns (dangling parent): {}", out.report.to_text());
    assert!(matches!(r.import(&f, OpOptions { options_json: Some(r#"{"k":"x"}"#.into()), ..Default::default() }), Err(HostError::Options(_))));

    let bad = d.file("b.fake", "FAKE FAIL");
    match r.import(&bad, OpOptions::default()) {
        Err(HostError::Plugin { plugin_id, code, report }) => {
            assert_eq!((plugin_id.as_str(), code), ("test.fake", RIG_ERR_FORMAT));
            assert!(codes(&report).contains(&"FAKE_FAILED"), "the report survives the failure");
        }
        other => panic!("{other:?}"),
    }

    // Export: the adapter receives the host pre-flight report (here the
    // manifest's `requires = ["skeleton"]` fails) and the force flag.
    let mut scene = IrScene::default();
    scene.rig.attributes.push(bw_ir::IrAttribute { name: "a".into(), value: 0.0, default: 0.0, range: None });
    let out = d.0.join("o.fake");
    match r.export(&scene, &out, OpOptions::default()) {
        Err(HostError::ExportBlocked { report }) => assert!(codes(&report).contains(&"EXPORT_REQUIREMENT")),
        other => panic!("{other:?}"),
    }
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert!(last.contains("force=false") && last.contains("EXPORT_REQUIREMENT") && last.contains("EXPORT_ATTRIBUTES_DROPPED"), "{last}");
    r.export(&scene, &out, OpOptions { force: true, ..Default::default() }).unwrap();
    assert!(seen.lock().unwrap().last().unwrap().contains("force=true"));
}

// ------------------------------------------------------------ raw host API edges

#[test]
fn host_api_rejects_bad_input_without_mutation() {
    let host = scene_api::host_table(RIG_API_V2);
    let mut hs = HostScene::new(IrScene::default(), true, FidelityReport::default());
    let s = hs.as_raw();
    let pos = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mesh = |idx: &[u32], p: &[f32]| RigMeshDesc {
        name: c"m".as_ptr(),
        positions: p.as_ptr(),
        vertex_count: p.len() / 3,
        indices: idx.as_ptr(),
        index_count: idx.len(),
    };
    assert_eq!((host.scene_add_mesh)(s, &mesh(&[0, 1, 3], &pos)), RIG_ERR_INVALID, "index OOB");
    assert_eq!((host.scene_add_mesh)(s, &mesh(&[0, 1], &pos)), RIG_ERR_INVALID, "not triangles");
    let nan = [f32::NAN, 0.0, 0.0];
    assert_eq!((host.scene_add_mesh)(s, &mesh(&[], &nan)), RIG_ERR_INVALID, "NaN");
    let nullpos = RigMeshDesc { positions: std::ptr::null(), vertex_count: 3, ..mesh(&[], &pos) };
    assert_eq!((host.scene_add_mesh)(s, &nullpos), RIG_ERR_INVALID, "null buffer");
    assert_eq!((host.scene_add_mesh)(s, std::ptr::null()), RIG_ERR_INVALID);
    assert_eq!((host.scene_add_mesh)(std::ptr::null_mut(), &mesh(&[0, 1, 2], &pos)), RIG_ERR_INVALID);
    let mut foreign = [0u64; 64];
    assert_eq!((host.scene_add_mesh)(foreign.as_mut_ptr() as *mut RigScene, &mesh(&[0, 1, 2], &pos)), RIG_ERR_INVALID, "magic check");
    assert_eq!((host.scene_node_count)(foreign.as_ptr() as *const RigScene), 0);
    assert!(hs.scene.meshes.is_empty());

    let s = hs.as_raw();
    assert_eq!((host.scene_add_mesh)(s, &mesh(&[0, 1, 2], &pos)), 0);
    let uv = [0.0f32; 6];
    assert_eq!((host.scene_set_vertex_attr)(s, 0, RIG_ATTR_UV, 1, uv.as_ptr(), 3), RIG_ERR_INVALID, "UV set gap");
    assert_eq!((host.scene_set_vertex_attr)(s, 0, RIG_ATTR_UV, 0, uv.as_ptr(), 2), RIG_ERR_INVALID, "count mismatch");
    assert_eq!((host.scene_set_vertex_attr)(s, 0, 77, 0, uv.as_ptr(), 3), RIG_ERR_INVALID, "unknown kind");
    assert_eq!((host.scene_set_vertex_attr)(s, 5, RIG_ATTR_UV, 0, uv.as_ptr(), 3), RIG_ERR_NOT_FOUND, "bad mesh handle");
    assert_eq!((host.scene_set_vertex_attr)(s, 0, RIG_ATTR_NORMAL, 1, pos.as_ptr(), 3), RIG_ERR_INVALID, "normal set 1");
    assert_eq!((host.scene_add_submesh)(s, 0, 0, 6, -1), RIG_ERR_INVALID, "past end");
    assert_eq!((host.scene_add_submesh)(s, 0, 1, 3, -1), RIG_ERR_INVALID, "unaligned");
    assert_eq!((host.scene_add_submesh)(s, 0, 0, 3, 0), RIG_ERR_NOT_FOUND, "no such material");
    let d = [0.0f32; 9];
    assert_eq!((host.scene_add_morph_target)(s, 0, c"m".as_ptr(), d.as_ptr(), std::ptr::null(), 2, 0.0), RIG_ERR_INVALID);
    assert_eq!((host.scene_add_morph_target)(s, 0, c"m".as_ptr(), d.as_ptr(), std::ptr::null(), 3, f32::INFINITY), RIG_ERR_INVALID);

    assert_eq!((host.scene_add_skeleton)(s, c"rig".as_ptr()), 0);
    let bone = |id: u32, parent: i32| RigBoneDesc {
        id,
        parent_index: parent,
        name: c"b".as_ptr(),
        rest_local: RigTrs::IDENTITY,
        bind_local: RigTrs::IDENTITY,
        length: 1.0,
        roll: 0.0,
        deform: 1,
        role: 0,
    };
    assert_eq!((host.scene_add_bone)(s, 0, &bone(0, 0)), RIG_ERR_INVALID, "parent must precede");
    assert_eq!((host.scene_add_bone)(s, 0, &bone(0, -2)), RIG_ERR_INVALID);
    assert_eq!((host.scene_add_bone)(s, 0, &bone(0, -1)), 0);
    assert_eq!((host.scene_add_bone)(s, 0, &bone(0, -1)), RIG_ERR_INVALID, "duplicate id");
    let zero_q = RigBoneDesc { rest_local: RigTrs { r: [0.0; 4], ..RigTrs::IDENTITY }, ..bone(5, 0) };
    assert_eq!((host.scene_add_bone)(s, 0, &zero_q), RIG_ERR_INVALID, "zero quaternion");
    assert_eq!((host.scene_add_bone)(s, 3, &bone(9, -1)), RIG_ERR_NOT_FOUND);

    let counts = [1u32, 1, 1];
    let skin = |bones: &[u32], weights: &[f32], total: usize, ibm: usize| RigSkinDesc {
        counts: counts.as_ptr(),
        vertex_count: 3,
        bones: bones.as_ptr(),
        weights: weights.as_ptr(),
        total,
        inverse_bind_matrices: bw_math::IDENTITY.as_ptr(),
        ibm_count: ibm,
    };
    assert_eq!((host.scene_set_skin_weights)(s, 0, 0, &skin(&[0, 0, 0], &[1.0; 3], 2, 0)), RIG_ERR_INVALID, "total mismatch");
    assert_eq!((host.scene_set_skin_weights)(s, 0, 0, &skin(&[0, 1, 0], &[1.0; 3], 3, 0)), RIG_ERR_INVALID, "bone OOB");
    assert_eq!((host.scene_set_skin_weights)(s, 0, 0, &skin(&[0, 0, 0], &[1.0, -1.0, 1.0], 3, 0)), RIG_ERR_INVALID, "negative weight");
    assert_eq!((host.scene_set_skin_weights)(s, 0, 0, &skin(&[0, 0, 0], &[1.0; 3], 3, 2)), RIG_ERR_INVALID, "ibm count");
    assert_eq!((host.scene_set_skin_weights)(s, 0, 0, &skin(&[0, 0, 0], &[1.0; 3], 3, 1)), RIG_OK);

    assert_eq!((host.scene_set_extension)(s, c"nonamespace".as_ptr(), c"1".as_ptr()), RIG_ERR_INVALID);
    assert_eq!((host.scene_set_extension)(s, c"ns:k".as_ptr(), c"{bad".as_ptr()), RIG_ERR_INVALID);
    assert_eq!((host.scene_set_metadata)(s, c"source_up_axis".as_ptr(), c"\"w\"".as_ptr()), RIG_ERR_INVALID);
    assert_eq!((host.scene_set_metadata)(s, c"source_unit_scale_meters".as_ptr(), c"-1".as_ptr()), RIG_ERR_INVALID);
    assert_eq!((host.scene_set_metadata)(s, c"whatever".as_ptr(), c"1".as_ptr()), RIG_ERR_UNSUPPORTED);
    assert_eq!((host.scene_set_metadata)(s, c"import_option.".as_ptr(), c"1".as_ptr()), RIG_ERR_UNSUPPORTED);
    let node = RigNode { name: c"n".as_ptr(), parent: 4, local: RigTrs::IDENTITY, mesh: -1, skeleton: -1 };
    assert_eq!((host.scene_add_node)(s, &node), RIG_ERR_NOT_FOUND);
    let nan_node = RigNode { parent: -1, local: RigTrs { t: [f64::NAN, 0.0, 0.0], ..RigTrs::IDENTITY }, ..node };
    assert_eq!((host.scene_add_node)(s, &nan_node), RIG_ERR_INVALID);
    (host.scene_report)(s, 42, 0, c"X".as_ptr(), c"y".as_ptr());
    assert_eq!(hs.report.entries[0].code, "PLUGIN_REPORT_INVALID");

    // Only the successful calls changed the scene.
    let sc = &hs.scene;
    assert_eq!((sc.meshes.len(), sc.skeletons[0].bones.len(), sc.nodes.len()), (1, 1, 0));
    assert!(sc.meshes[0].uvs.is_empty() && sc.meshes[0].submeshes.is_empty() && sc.meshes[0].blend_shapes.is_empty());
    assert!(sc.extensions.data.is_empty());
    assert!(sc.meshes[0].skin.is_some());

    // Read API edges.
    let s = hs.as_raw() as *const RigScene;
    let (mut p, mut n) = (std::ptr::null(), 0usize);
    assert_eq!((host.scene_get_vertex_attr)(s, 0, RIG_ATTR_NORMAL, 0, &mut p, &mut n), RIG_ERR_NOT_FOUND);
    assert_eq!((host.scene_get_vertex_attr)(s, 0, 77, 0, &mut p, &mut n), RIG_ERR_INVALID);
    assert_eq!((host.scene_get_node)(s, 0, std::ptr::null_mut()), RIG_ERR_NOT_FOUND);
    let mut sv = RigSkeletonView { name: std::ptr::null(), bone_count: 0 };
    assert_eq!((host.scene_get_skeleton)(s, 0, std::ptr::null_mut()), RIG_ERR_INVALID);
    assert_eq!((host.scene_get_skeleton)(s, 0, &mut sv), RIG_OK);
    assert_eq!(sv.bone_count, 1);
    let mut j = std::ptr::null();
    assert_eq!((host.scene_get_metadata)(s, c"source_right_handed".as_ptr(), &mut j), RIG_OK);
    // SAFETY: host string valid during this scope.
    assert_eq!(unsafe { cstr_owned(j) }, "true");
    assert_eq!((host.scene_get_metadata)(s, c"format".as_ptr(), &mut j), RIG_ERR_NOT_FOUND);
}

#[test]
fn export_reports_dropped_expressions() {
    let mut s = bw_ir::IrScene::default();
    let mut r = FidelityReport::new("export", "x");
    report_unexposed(&s, &mut r);
    assert!(r.entries.is_empty());
    s.rig.expressions.push(bw_ir::IrExpression::new(0, "happy"));
    s.rig.expressions.push(bw_ir::IrExpression::new(1, "aa"));
    report_unexposed(&s, &mut r);
    assert_eq!(r.entries.len(), 1);
    assert_eq!(r.entries[0].code, "EXPORT_EXPRESSIONS_DROPPED");
    assert_eq!(r.entries[0].category, bw_core::Category::Dropped);
    assert!(r.entries[0].message.starts_with("2 expression(s)"), "{}", r.entries[0].message);
}

#[test]
fn export_reports_rig_data_the_abi_cannot_carry() {
    use bw_ir::*;
    let mut s = IrScene::default();
    let mut r = FidelityReport::new("export", "x");
    report_unexposed(&s, &mut r);
    assert!(r.entries.is_empty(), "plain scenes report nothing");
    let mut sk = IrSkeleton { id: 0, name: "k".into(), bones: vec![IrBone::new(0, -1, "a", bw_math::Trs::IDENTITY, 1.0)], root_count: 1 };
    sk.bones[0].side = BoneSide::Left;
    sk.bones[0].display.shape = BoneShape::Circle;
    s.skeletons.push(sk);
    s.rig.constraints.push(IrConstraint { id: 0, name: "f".into(), owner: BoneKey { skeleton: 0, bone: 0 }, enabled: true, influence: 1.0, kind: ConstraintKind::Fixed, properties: Default::default() });
    report_unexposed(&s, &mut r);
    let codes: Vec<_> = r.entries.iter().map(|e| (e.code.as_str(), e.category)).collect();
    assert_eq!(codes, [("EXPORT_CONSTRAINTS_DROPPED", bw_core::Category::Dropped), ("EXPORT_BONE_SIDE_DROPPED", bw_core::Category::Dropped), ("EXPORT_BONE_DISPLAY_DROPPED", bw_core::Category::Dropped)]);

    // Scene data outside the rig: nothing is lost without an entry.
    let mut s = IrScene::default();
    let mut sk = IrSkeleton { id: 0, name: "k".into(), bones: vec![IrBone::new(0, -1, "a", bw_math::Trs::IDENTITY, 1.0)], root_count: 1 };
    sk.bones[0].envelope = Some(Envelope::for_length(1.0));
    s.skeletons.push(sk);
    s.nodes.push(IrNode { id: 0, name: "n".into(), parent: None, local: bw_math::Trs::IDENTITY, mesh: None, skeleton: None, tags: vec!["prop".into()], visible: false });
    s.rig.symmetry.offset = 0.5;
    let mut r = FidelityReport::new("export", "x");
    report_unexposed(&s, &mut r);
    let codes: Vec<_> = r.entries.iter().map(|e| e.code.as_str()).collect();
    assert_eq!(codes, ["EXPORT_NODE_TAGS_DROPPED", "EXPORT_NODE_VISIBILITY_DROPPED", "EXPORT_BONE_ENVELOPES_DROPPED", "EXPORT_SYMMETRY_DROPPED"]);
    assert!(r.entries.iter().all(|e| e.category == bw_core::Category::Dropped));
}
