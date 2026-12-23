use super::*;
use crate::envelope::*;
use crate::rt::*;

struct Echo;
impl WasmImporter for Echo {
    fn import_options_schema() -> &'static str {
        r#"{"type":"object","properties":{"name":{"type":"string","default":"m"}}}"#
    }
    fn can_read(head: &[u8], _ext: &str) -> bool {
        head.starts_with(b"echo")
    }
    fn import(input: &[u8], options: &Value, report: &mut Report) -> Result<IrScene, PluginError> {
        if input.is_empty() {
            return Err(PluginError::format("ECHO_EMPTY", "empty input"));
        }
        let mut s = IrScene::default();
        s.meshes.push(bw_ir::IrMesh { id: 0, name: options["name"].as_str().unwrap_or("?").into(), ..Default::default() });
        report.read("ECHO_BYTES", format!("{} bytes", input.len()));
        Ok(s)
    }
}
impl WasmExporter for Echo {
    fn validate(scene: &IrScene, report: &mut Report) -> Result<(), PluginError> {
        if scene.meshes.is_empty() {
            report.error("ECHO_NO_MESH", "nothing to export");
        }
        Ok(())
    }
    fn export(scene: &IrScene, _options: &Value, report: &mut Report) -> Result<Vec<u8>, PluginError> {
        report.dropped("ECHO_ONLY_NAMES", "only mesh names are written");
        Ok(scene.meshes.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join("\n").into_bytes())
    }
}
impl WasmScriptPlugin for Echo {
    fn run(scene: &IrScene, args: &Value, _report: &mut Report) -> Result<Vec<Cmd>, PluginError> {
        if args.get("fail").is_some() {
            return Err(PluginError::unsupported("ECHO_FAIL", "asked to fail"));
        }
        Ok(scene.meshes.iter().map(|m| Cmd::RemoveMesh { id: m.id }).collect())
    }
}

#[test]
fn pack_unpack() {
    assert_eq!(unpack(pack(0, 0)), Packed::Buffer(0, 0));
    assert_eq!(unpack(pack(0x10, 5)), Packed::Buffer(0x10, 5));
    assert_eq!(unpack(pack(0xFFFF_FFF0, 0xFFFF)), Packed::Buffer(0xFFFF_FFF0, 0xFFFF));
    assert_eq!(unpack(codes::RIG_ERR_PERMISSION as i64), Packed::Code(codes::RIG_ERR_PERMISSION));
    assert_eq!(unpack(-255), Packed::Code(-255));
    assert!(matches!(unpack(-256), Packed::Buffer(..)));
}

#[test]
fn export_framing_roundtrip_and_errors() {
    let h = StatusEnvelope { ok: true, entries: vec![], code: None, error: None };
    let blob = frame_export(&h, b"\x00\x01binary");
    let (h2, data) = unframe_export(&blob).unwrap();
    assert_eq!(h2, h);
    assert_eq!(data, b"\x00\x01binary");
    assert!(unframe_export(&[1, 0]).is_err());
    assert!(unframe_export(&[200, 0, 0, 0, b'{']).is_err());
    assert!(unframe_export(&[1, 0, 0, 0, b'[']).is_err());
}

#[test]
fn info_lists_kinds_and_schemas() {
    let i: Info = serde_json::from_slice(&info_bytes("com.example.echo", &["importer", "exporter"], Some("{}"), None)).unwrap();
    assert_eq!(i.abi, ABI);
    assert_eq!(i.kinds, ["importer", "exporter"]);
    assert_eq!(i.import_schema.as_deref(), Some("{}"));
    assert!(i.export_schema.is_none());
}

#[test]
fn import_envelope_ok_and_error() {
    let env: ImportEnvelope = serde_json::from_slice(&import_bytes::<Echo>(b"echo!", br#"{"name":"cube"}"#)).unwrap();
    assert!(env.ok);
    assert_eq!(env.scene.unwrap().meshes[0].name, "cube");
    assert_eq!(env.entries[0].code, "ECHO_BYTES");
    assert_eq!(env.entries[0].effective_severity(), Severity::Info);

    let env: ImportEnvelope = serde_json::from_slice(&import_bytes::<Echo>(b"", b"")).unwrap();
    assert!(!env.ok && env.scene.is_none());
    assert_eq!(env.code, Some(codes::RIG_ERR_FORMAT));
    assert_eq!(env.entries.last().unwrap().category, Category::Error);

    let env: ImportEnvelope = serde_json::from_slice(&import_bytes::<Echo>(b"x", b"[1]")).unwrap();
    assert_eq!(env.code, Some(codes::RIG_ERR_INVALID));
    assert_eq!(env.entries[0].code, "OPTIONS_INVALID");
}

#[test]
fn validate_and_export_envelopes() {
    let mut scene = IrScene::default();
    let v: StatusEnvelope = serde_json::from_slice(&validate_bytes::<Echo>(&serde_json::to_vec(&scene).unwrap())).unwrap();
    assert!(v.ok && v.entries[0].code == "ECHO_NO_MESH");
    let v: StatusEnvelope = serde_json::from_slice(&validate_bytes::<Echo>(b"{not json")).unwrap();
    assert!(!v.ok && v.entries[0].code == "SCENE_INVALID");

    scene.meshes.push(bw_ir::IrMesh { id: 3, name: "a".into(), ..Default::default() });
    let blob = export_bytes::<Echo>(&serde_json::to_vec(&scene).unwrap(), b"");
    let (h, data) = unframe_export(&blob).unwrap();
    assert!(h.ok);
    assert_eq!(data, b"a");
    assert_eq!(h.entries[0].effective_severity(), Severity::High);
}

#[test]
fn script_envelope_carries_cmds() {
    let mut scene = IrScene::default();
    scene.meshes.push(bw_ir::IrMesh { id: 7, ..Default::default() });
    let s = serde_json::to_vec(&scene).unwrap();
    let env: ScriptEnvelope = serde_json::from_slice(&run_script_bytes::<Echo>(&s, b"{}")).unwrap();
    assert_eq!(env.cmds, [Cmd::RemoveMesh { id: 7 }]);
    let env: ScriptEnvelope = serde_json::from_slice(&run_script_bytes::<Echo>(&s, br#"{"fail":1}"#)).unwrap();
    assert!(!env.ok && env.code == Some(codes::RIG_ERR_UNSUPPORTED));
}

#[test]
fn native_host_shims() {
    host::log(codes::LOG_WARN, "hello");
    assert_eq!(host::native_logs(), [(codes::LOG_WARN, "hello".to_string())]);
    assert!(!host::is_cancelled() && check_cancelled().is_ok());
    assert_eq!(host::read_file("x"), Err(codes::RIG_ERR_UNSUPPORTED));
    assert_eq!(host::write_file("x", b""), Err(codes::RIG_ERR_UNSUPPORTED));
    assert_eq!(rt::alloc(16), 0, "pointer exports are inert natively");
}

#[test]
fn plugin_error_codes_are_negative() {
    assert_eq!(PluginError::new(5, "X", "m").code, codes::RIG_ERR_INTERNAL);
    assert_eq!(PluginError::cancelled().code, codes::RIG_ERR_CANCELLED);
}
