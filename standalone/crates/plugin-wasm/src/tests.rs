//! Adversarial and contract tests with hand-written WAT modules (the
//! `wat` feature of wasmtime is enabled for tests only).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use bonewrite_wasm_guest::envelope::{ImportEnvelope, Info, StatusEnvelope, WireEntry, frame_export};
use bw_core::Category;
use bw_ir::IrScene;
use bw_plugin_abi::*;
use bw_plugin_host::{HostError, OpOptions, Registry, Trust};

use super::*;

const ID: &str = "com.test.wat";

// ---------------------------------------------------------------- fixtures

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(tag: &str) -> Tmp {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("bw_wasm_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(std::fs::canonicalize(&p).unwrap())
}

fn esc(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("\\{b:02x}")).collect()
}

/// A WAT module with a bump allocator and static result envelopes.
struct Wat {
    id: String,
    kinds: Vec<&'static str>,
    info: Option<Vec<u8>>,
    imports: String,
    pages: u32,
    can_read: String,
    import_body: String,
    validate_entries: Vec<WireEntry>,
    export_body: String,
    extra: String,
    /// Strings placed from offset 20480 on, in order.
    strings: Vec<Vec<u8>>,
}

impl Wat {
    fn importer() -> Self {
        Self {
            id: ID.into(),
            kinds: vec!["importer"],
            info: None,
            imports: String::new(),
            pages: 2,
            can_read: "(i32.const 1)".into(),
            import_body: "$IMPORT_OK".into(),
            validate_entries: vec![],
            export_body: "$EXPORT_OK".into(),
            extra: String::new(),
            strings: vec![],
        }
    }
    fn exporter() -> Self {
        Self { kinds: vec!["importer", "exporter"], ..Self::importer() }
    }
    /// `(i32.const off) (i32.const len)` of string `i`.
    fn s(&self, i: usize) -> String {
        let off = 20480 + self.strings[..i].iter().map(|s| s.len()).sum::<usize>();
        format!("(i32.const {off}) (i32.const {})", self.strings[i].len())
    }

    fn text(&self) -> String {
        let info = self.info.clone().unwrap_or_else(|| {
            serde_json::to_vec(&Info {
                abi: ABI.into(),
                plugin_id: self.id.clone(),
                kinds: self.kinds.iter().map(|k| k.to_string()).collect(),
                import_schema: Some(String::new()),
                export_schema: None,
            })
            .unwrap()
        });
        let import_ok = serde_json::to_vec(&ImportEnvelope {
            ok: true,
            scene: Some(IrScene::default()),
            entries: vec![WireEntry { category: Category::Read, severity: None, code: "WAT_OK".into(), message: "static scene".into() }],
            code: None,
            error: None,
        })
        .unwrap();
        let status = serde_json::to_vec(&StatusEnvelope { ok: true, entries: self.validate_entries.clone(), code: None, error: None }).unwrap();
        let export = frame_export(&StatusEnvelope { ok: true, entries: vec![], code: None, error: None }, b"HELLO");
        assert!(info.len() < 3000 && import_ok.len() < 8000 && status.len() < 4000 && export.len() < 4000);
        let subst = |body: &str| {
            body.replace("$IMPORT_OK", &format!("(call $pack (i32.const 4096) (i32.const {}))", import_ok.len()))
                .replace("$EXPORT_OK", &format!("(call $pack (i32.const 16384) (i32.const {}))", export.len()))
        };
        let has = |k: &str| self.kinds.contains(&k);
        let mut w = format!(
            r#"(module
  {imports}
  (memory (export "memory") {pages})
  (global $heap (mut i32) (i32.const 65536))
  (global $calls (mut i32) (i32.const 0))
  (func $pack (param $p i32) (param $n i32) (result i64)
    (i64.or (i64.shl (i64.extend_i32_u (local.get $p)) (i64.const 32)) (i64.extend_i32_u (local.get $n))))
  (func (export "bw_alloc") (param $n i32) (result i32)
    (local $p i32) (local $need i32)
    (local.set $p (global.get $heap))
    (global.set $heap (i32.and (i32.add (i32.add (local.get $p) (local.get $n)) (i32.const 7)) (i32.const -8)))
    (local.set $need (i32.sub (global.get $heap) (i32.mul (memory.size) (i32.const 65536))))
    (if (i32.gt_s (local.get $need) (i32.const 0))
      (then (if (i32.eq (memory.grow (i32.add (i32.shr_u (local.get $need) (i32.const 16)) (i32.const 1))) (i32.const -1))
        (then (return (i32.const 0))))))
    (local.get $p))
  (func (export "bw_free") (param i32 i32))
  (func (export "bw_info") (result i64) (call $pack (i32.const 1024) (i32.const {info_len})))
"#,
            imports = self.imports,
            pages = self.pages,
            info_len = info.len()
        );
        if has("importer") {
            w += &format!(
                "  (func (export \"bw_can_read\") (param i32 i32 i32 i32) (result i32) {})\n  (func (export \"bw_probe\") (param i32 i32 i32 i32) (result i32) (i32.const 50))\n  (func (export \"bw_import\") (param $in i32) (param $inl i32) (param $op i32) (param $ol i32) (result i64) {})\n",
                self.can_read,
                subst(&self.import_body)
            );
        }
        if has("exporter") {
            w += &format!(
                "  (func (export \"bw_validate\") (param i32 i32) (result i64) (call $pack (i32.const 12288) (i32.const {})))\n  (func (export \"bw_export\") (param $sc i32) (param $scl i32) (param $op i32) (param $ol i32) (result i64) {})\n",
                status.len(),
                subst(&self.export_body)
            );
        }
        w += &self.extra;
        w += &format!("  (data (i32.const 1024) \"{}\")\n", esc(&info));
        w += &format!("  (data (i32.const 4096) \"{}\")\n", esc(&import_ok));
        w += &format!("  (data (i32.const 12288) \"{}\")\n", esc(&status));
        w += &format!("  (data (i32.const 16384) \"{}\")\n", esc(&export));
        let all: Vec<u8> = self.strings.concat();
        if !all.is_empty() {
            w += &format!("  (data (i32.const 20480) \"{}\")\n", esc(&all));
        }
        w + ")\n"
    }
}

fn manifest_text(id: &str, kinds: &[&str], caps: &[&str]) -> String {
    let q = |v: &[&str]| v.iter().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(", ");
    let mut t = format!("id = \"{id}\"\nname = \"WAT test\"\nversion = \"1.0.0\"\napi_version = \"1\"\nkinds = [{}]\ncapabilities = [{}]\n", q(kinds), q(caps));
    if kinds.contains(&"importer") {
        t += "[importer]\nextensions = [\"wat1\"]\n";
    }
    if kinds.contains(&"exporter") {
        t += "[exporter]\nextensions = [\"wat1\"]\n";
    }
    t
}

fn manifest(kinds: &[&str]) -> PluginManifest {
    PluginManifest::parse(&manifest_text(ID, kinds, &[])).unwrap()
}

/// Write a package `<root>/pkg` and return its path.
fn package(root: &Path, kinds: &[&str], caps: &[&str], wat: &Wat) -> PathBuf {
    let pkg = root.join("pkg");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("plugin.toml"), manifest_text(ID, kinds, caps)).unwrap();
    std::fs::write(pkg.join(MODULE_FILE), wat.text()).unwrap();
    pkg
}

fn registry(trust: Trust, limits: WasmLimits) -> Registry {
    let mut r = Registry::new(trust);
    r.add_loader(Box::new(WasmLoader::with_limits(limits)));
    r
}

fn input(root: &Path) -> PathBuf {
    let dir = root.join("a");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("model.wat1");
    std::fs::write(&p, b"WAT model").unwrap();
    p
}

fn by_id() -> OpOptions {
    OpOptions { plugin_id: Some(ID.into()), ..Default::default() }
}

fn codes(report: &bw_core::FidelityReport) -> Vec<String> {
    report.entries.iter().map(|e| e.code.clone()).collect()
}

/// Import and expect `HostError::Plugin`; returns (code, report).
fn import_err(reg: &Registry, file: &Path) -> (i32, bw_core::FidelityReport) {
    match reg.import(file, by_id()) {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!("expected a plugin failure, got {other:?}"),
    }
}

fn small(fuel: Option<u64>) -> WasmLimits {
    WasmLimits { fuel, memory_bytes: 4 << 20, ..WasmLimits::default() }
}

// ---------------------------------------------------------------- loading

#[test]
fn loads_and_imports_through_registry() {
    let t = tmp("load");
    let pkg = package(&t.0, &["importer"], &[], &Wat::importer());
    let mut reg = registry(Trust::default(), WasmLimits::default());
    let p = reg.load_package(&pkg).unwrap();
    assert_eq!(p.backend(), "wasm");
    assert!(p.has_importer() && !p.has_exporter());
    assert!(p.notes.is_empty(), "{:?}", p.notes);
    let file = input(&t.0);
    // Selection runs the sandboxed can_read/probe.
    let out = reg.import(&file, OpOptions::default()).unwrap();
    assert_eq!(out.plugin_id, ID);
    assert_eq!(out.scene.source_metadata.adapter_id.as_deref(), Some(ID), "registry provenance");
    assert_eq!(out.scene.source_metadata.format.as_deref(), Some("wat1"));
    assert!(codes(&out.report).contains(&"WAT_OK".to_string()));
}

#[test]
fn manifest_binary_mismatch_is_refused() {
    let loader = WasmLoader::new();
    let compile = |m: &PluginManifest, w: &Wat| loader.compile(m, w.text().as_bytes()).err().map(|e| e.to_string()).unwrap_or_default();
    let e = compile(&manifest(&["importer"]), &Wat { id: "com.other.id".into(), ..Wat::importer() });
    assert!(e.contains("does not match manifest id"), "{e}");
    let e = compile(&manifest(&["importer"]), &Wat { kinds: vec!["importer", "exporter"], ..Wat::exporter() });
    assert!(e.contains("binary kinds"), "{e}");
    let mut w = Wat::importer();
    w.info = Some(br#"{"abi":"bonewrite-wasm/9","plugin_id":"com.test.wat","kinds":["importer"]}"#.to_vec());
    assert!(compile(&manifest(&["importer"]), &w).contains("ABI 'bonewrite-wasm/9'"));
    w.info = Some(b"not json".to_vec());
    assert!(compile(&manifest(&["importer"]), &w).contains("bw_info is not valid JSON"));
    w.info = Some(br#"{"abi":"bonewrite-wasm/1","plugin_id":"com.test.wat","kinds":["importer"],"import_schema":"{oops"}"#.to_vec());
    assert!(compile(&manifest(&["importer"]), &w).contains("options schema is not JSON"));
    // Manifest says exporter too, module lacks the exports.
    let e = compile(&manifest(&["importer", "exporter"]), &Wat::importer());
    assert!(e.contains("bw_validate is missing") && e.contains("bw_export is missing"), "{e}");
    let e = loader.compile(&manifest(&["importer"]), b"\0asm garbage").err().unwrap().to_string();
    assert!(e.contains("not a valid WASM module"), "{e}");
    // A kind the WASM tier does not implement.
    let m = PluginManifest::parse(&manifest_text(ID, &["validator"], &[])).unwrap();
    assert!(compile(&m, &Wat::importer()).contains("kind 'validator' is not supported"));
    // ADR-0066 slice 2: suggesters are native and worker-only, never WASM.
    let m = PluginManifest::parse(&manifest_text(ID, &["importer", "suggester"], &[]).replace("api_version = \"1\"", "api_version = \"4\"")).unwrap();
    let e = compile(&m, &Wat::importer());
    assert!(e.contains("kind 'suggester' is not supported by the WASM tier") && e.contains("bonewrite-worker"), "{e}");
}

#[test]
fn unknown_imports_are_refused_with_a_list() {
    let w = Wat {
        imports: r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
  (import "env" "now" (func (result f64)))
  (import "bw_host" "log" (func (param i32 i32)))"#
            .into(),
        ..Wat::importer()
    };
    let e = WasmLoader::new().compile(&manifest(&["importer"]), w.text().as_bytes()).err().unwrap().to_string();
    assert!(e.contains("3 item(s)"), "{e}");
    assert!(e.contains("wasi_snapshot_preview1.fd_write") && e.contains("env.now") && e.contains("bw_host.log (func(i32, i32)"), "{e}");
    assert!(e.contains("no WASI"), "{e}");
    // Non-function imports are refused too, even from `bw_host`.
    let w = Wat { imports: r#"(import "bw_host" "g" (global i32)) (import "bw_host" "t" (table 1 funcref))"#.into(), ..Wat::importer() };
    let e = WasmLoader::new().compile(&manifest(&["importer"]), w.text().as_bytes()).err().unwrap().to_string();
    assert!(e.contains("bw_host.g (global)") && e.contains("bw_host.t (table)"), "{e}");
    // A second (imported) memory is not even valid: multi-memory is off.
    let w = Wat { imports: r#"(import "bw_host" "mem" (memory 1))"#.into(), ..Wat::importer() };
    let e = WasmLoader::new().compile(&manifest(&["importer"]), w.text().as_bytes()).err().unwrap().to_string();
    assert!(e.contains("not a valid WASM module"), "{e}");
}

#[test]
fn package_loader_accepts_only_module_wasm() {
    let t = tmp("accept");
    let loader = WasmLoader::new();
    let m = manifest(&["importer"]);
    assert!(!loader.accepts(&t.0, &m));
    std::fs::write(t.0.join(MODULE_FILE), Wat::importer().text()).unwrap();
    assert!(loader.accepts(&t.0, &m));
    assert_eq!(loader.name(), "wasm");
    assert!(loader.load(&t.0, &m).is_ok());
}

#[test]
fn initial_memory_above_the_cap_fails_to_load() {
    let w = Wat { pages: 200, ..Wat::importer() };
    let e = WasmLoader::with_limits(small(None)).compile(&manifest(&["importer"]), w.text().as_bytes()).err().unwrap().to_string();
    assert!(e.contains("WASM_MEMORY_LIMIT"), "{e}");
}

// ---------------------------------------------------------------- capabilities

fn reader(path: &str) -> Wat {
    let mut w = Wat {
        imports: r#"(import "bw_host" "read_file" (func $read_file (param i32 i32) (result i64)))
  (import "bw_host" "log" (func $log (param i32 i32 i32)))"#
            .into(),
        strings: vec![path.as_bytes().to_vec()],
        ..Wat::importer()
    };
    w.import_body = format!(
        "(local $r i64)
    (local.set $r (call $read_file {}))
    (if (i64.lt_s (local.get $r) (i64.const 0)) (then (return (local.get $r))))
    (call $log (i32.const 2) (i32.wrap_i64 (i64.shr_u (local.get $r) (i64.const 32))) (i32.wrap_i64 (local.get $r)))
    $IMPORT_OK",
        w.s(0)
    );
    w
}

#[test]
fn read_file_requires_grant_and_root() {
    let t = tmp("read");
    let file = input(&t.0);
    std::fs::write(file.parent().unwrap().join("side.txt"), b"sidecar!").unwrap();
    std::fs::write(t.0.join("outside.txt"), b"secret").unwrap();

    // Declared but not approved: denied.
    let pkg = package(&t.0, &["importer"], &["read_files"], &reader("side.txt"));
    let reg = {
        let mut r = registry(Trust::default(), WasmLimits::default());
        let p = r.load_package(&pkg).unwrap();
        assert!(!p.granted.read_files);
        r
    };
    let (code, report) = import_err(&reg, &file);
    assert_eq!(code, RIG_ERR_PERMISSION);
    let denied: Vec<_> = report.entries.iter().filter(|e| e.code == "CAPABILITY_DENIED").collect();
    assert_eq!(denied.len(), 1);
    assert!(denied[0].message.contains("read_files not granted"), "{}", denied[0].message);
    assert_eq!(denied[0].category, Category::Error);

    let mut trust = Trust::default();
    trust.approve(ID, "read_files");
    // Granted, but outside the import file's directory.
    std::fs::write(pkg.join(MODULE_FILE), reader("../outside.txt").text()).unwrap();
    let mut reg = registry(trust.clone(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let (code, report) = import_err(&reg, &file);
    assert_eq!(code, RIG_ERR_PERMISSION);
    assert!(report.entries.iter().any(|e| e.code == "CAPABILITY_DENIED" && e.message.contains("outside allowed directories")));

    // Granted and inside: the module receives the bytes.
    std::fs::write(pkg.join(MODULE_FILE), reader("side.txt").text()).unwrap();
    let mut reg = registry(trust.clone(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let out = reg.import(&file, by_id()).unwrap();
    assert_eq!(out.logs, [(RIG_LOG_WARN, "sidecar!".to_string())]);
    assert!(out.report.entries.iter().any(|e| e.code == "PLUGIN_LOG" && e.message == "sidecar!"));
    assert!(!out.report.entries.iter().any(|e| e.code == "CAPABILITY_DENIED"));

    // Missing file: NOT_FOUND, not a denial.
    std::fs::write(pkg.join(MODULE_FILE), reader("nope.txt").text()).unwrap();
    let mut reg = registry(trust, WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let (code, report) = import_err(&reg, &file);
    assert_eq!(code, RIG_ERR_NOT_FOUND);
    assert!(!codes(&report).contains(&"CAPABILITY_DENIED".to_string()));
}

fn writer() -> Wat {
    let mut w = Wat {
        imports: r#"(import "bw_host" "write_file" (func $write_file (param i32 i32 i32 i32) (result i32)))
  (import "bw_host" "log" (func $log (param i32 i32 i32)))"#
            .into(),
        strings: vec![b"extra.txt".to_vec(), b"EXTRA".to_vec(), b"denied".to_vec()],
        ..Wat::exporter()
    };
    w.export_body = format!("(if (i32.lt_s (call $write_file {} {}) (i32.const 0)) (then (call $log (i32.const 2) {}))) $EXPORT_OK", w.s(0), w.s(1), w.s(2));
    w
}

#[test]
fn export_writes_target_and_gates_extra_files() {
    let t = tmp("write");
    let out_dir = t.0.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let target = out_dir.join("scene.wat1");
    let pkg = package(&t.0, &["importer", "exporter"], &["write_files"], &writer());

    // Not approved: the host still writes the target; the extra file is denied.
    let mut reg = registry(Trust::default(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let out = reg.export(&IrScene::default(), &target, by_id()).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"HELLO");
    assert!(!out_dir.join("extra.txt").exists());
    assert!(out.report.entries.iter().any(|e| e.code == "CAPABILITY_DENIED" && e.message.contains("write_files not granted")));

    let mut trust = Trust::default();
    trust.approve(ID, "write_files");
    let mut reg = registry(trust, WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let out = reg.export(&IrScene::default(), &target, by_id()).unwrap();
    assert_eq!(std::fs::read(out_dir.join("extra.txt")).unwrap(), b"EXTRA");
    assert!(!codes(&out.report).contains(&"CAPABILITY_DENIED".to_string()));
}

#[test]
fn validation_errors_block_export_unless_forced() {
    let t = tmp("block");
    let w = Wat {
        validate_entries: vec![WireEntry { category: Category::Error, severity: None, code: "WAT_CANNOT".into(), message: "cannot export this".into() }],
        ..Wat::exporter()
    };
    let pkg = package(&t.0, &["importer", "exporter"], &[], &w);
    let mut reg = registry(Trust::default(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let target = t.0.join("x.wat1");
    match reg.export(&IrScene::default(), &target, by_id()) {
        Err(HostError::ExportBlocked { report }) => assert!(codes(&report).contains(&"WAT_CANNOT".to_string())),
        other => panic!("{other:?}"),
    }
    assert!(!target.exists(), "blocked export writes nothing");
    let out = reg.export(&IrScene::default(), &target, OpOptions { force: true, ..by_id() }).unwrap();
    assert!(codes(&out.report).contains(&"WAT_CANNOT".to_string()));
    assert_eq!(std::fs::read(&target).unwrap(), b"HELLO");
}

// ---------------------------------------------------------------- limits

fn runaway() -> Wat {
    Wat { import_body: "(loop $l (br $l)) $IMPORT_OK".into(), ..Wat::importer() }
}

#[test]
fn infinite_loop_ends_by_fuel() {
    let t = tmp("fuel");
    let pkg = package(&t.0, &["importer"], &[], &runaway());
    let mut reg = registry(Trust::default(), small(Some(2_000_000)));
    reg.load_package(&pkg).unwrap();
    let (code, report) = import_err(&reg, &input(&t.0));
    assert_eq!(code, RIG_ERR_INTERNAL);
    let e = report.entries.iter().find(|e| e.code == "WASM_FUEL_EXHAUSTED").expect("fuel entry");
    assert_eq!(e.category, Category::Error);
}

#[test]
fn cancel_stops_a_runaway_module() {
    let t = tmp("cancel");
    let pkg = package(&t.0, &["importer"], &[], &runaway());
    let mut reg = registry(Trust::default(), small(None));
    reg.load_package(&pkg).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let start = Instant::now();
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        c2.store(true, Ordering::Relaxed);
    });
    let r = reg.import(&input(&t.0), OpOptions { cancel: Some(cancel), ..by_id() });
    h.join().unwrap();
    assert!(matches!(r, Err(HostError::Cancelled)), "{r:?}");
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn timeout_stops_a_runaway_module() {
    let t = tmp("timeout");
    let pkg = package(&t.0, &["importer"], &[], &runaway());
    let mut reg = registry(Trust::default(), WasmLimits { timeout: Some(Duration::from_millis(50)), ..small(None) });
    reg.load_package(&pkg).unwrap();
    let (code, report) = import_err(&reg, &input(&t.0));
    assert_eq!(code, RIG_ERR_INTERNAL);
    assert!(codes(&report).contains(&"WASM_TIMEOUT".to_string()));
}

#[test]
fn memory_growth_is_capped() {
    let t = tmp("mem");
    let w = Wat { import_body: "(drop (memory.grow (i32.const 1000))) $IMPORT_OK".into(), ..Wat::importer() };
    let pkg = package(&t.0, &["importer"], &[], &w);
    let mut reg = registry(Trust::default(), small(None));
    reg.load_package(&pkg).unwrap();
    let (code, report) = import_err(&reg, &input(&t.0));
    assert_eq!(code, RIG_ERR_INTERNAL);
    let e = report.entries.iter().find(|e| e.code == "WASM_MEMORY_LIMIT").expect("memory entry");
    assert!(e.message.contains("limit is 4194304 bytes"), "{}", e.message);
    // An input larger than the cap fails the same way.
    let big = t.0.join("a").join("big.wat1");
    std::fs::write(&big, vec![b'W'; 5 << 20]).unwrap();
    let mut reg = registry(Trust::default(), small(None));
    reg.load_package(&package(&t.0, &["importer"], &[], &Wat::importer())).unwrap();
    let (_, report) = import_err(&reg, &big);
    assert!(codes(&report).contains(&"WASM_MEMORY_LIMIT".to_string()));
}

#[test]
fn traps_are_reported_not_panics() {
    let t = tmp("trap");
    let w = Wat { import_body: "unreachable".into(), can_read: "unreachable".into(), ..Wat::importer() };
    let pkg = package(&t.0, &["importer"], &[], &w);
    let mut reg = registry(Trust::default(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let file = input(&t.0);
    // A trapping can_read is "no", and selection still works by extension.
    assert_eq!(reg.select_importer(&file).unwrap().id(), ID);
    let (code, report) = import_err(&reg, &file);
    assert_eq!(code, RIG_ERR_INTERNAL);
    let e = report.entries.iter().find(|e| e.code == "WASM_TRAP").unwrap();
    assert!(e.message.contains("unreachable"), "{}", e.message);
}

// ---------------------------------------------------------------- ABI violations

fn import_returning(body: &str) -> (i32, bw_core::FidelityReport) {
    let t = tmp("abi");
    let mut w = Wat { import_body: body.into(), strings: vec![b"not json at all".to_vec()], ..Wat::importer() };
    w.import_body = w.import_body.replace("$S0", &w.s(0));
    w.imports = r#"(import "bw_host" "log" (func $log (param i32 i32 i32)))"#.into();
    let pkg = package(&t.0, &["importer"], &[], &w);
    let mut reg = registry(Trust::default(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    import_err(&reg, &input(&t.0))
}

#[test]
fn malformed_envelopes_and_pointers_are_errors() {
    let (code, r) = import_returning("(call $pack $S0)");
    assert_eq!(code, RIG_ERR_INTERNAL);
    assert!(codes(&r).contains(&"WASM_ENVELOPE_INVALID".to_string()), "{r:?}");

    let (code, r) = import_returning("(call $pack (i32.const -65536) (i32.const 100))");
    assert_eq!(code, RIG_ERR_INTERNAL);
    let e = r.entries.iter().find(|e| e.code == "WASM_ABI_VIOLATION").unwrap();
    assert!(e.message.contains("outside linear memory"), "{}", e.message);

    let (code, r) = import_returning("(call $pack (i32.const 100) (i32.const -1))");
    assert_eq!(code, RIG_ERR_INTERNAL);
    assert!(codes(&r).contains(&"WASM_ABI_VIOLATION".to_string()));

    // A host call with an out-of-range buffer traps the module.
    let (code, r) = import_returning("(call $log (i32.const 2) (i32.const 131000) (i32.const 4096)) $IMPORT_OK");
    assert_eq!(code, RIG_ERR_INTERNAL);
    let e = r.entries.iter().find(|e| e.code == "WASM_ABI_VIOLATION").unwrap();
    assert!(e.message.contains("log"), "{}", e.message);

    // Empty result: not an envelope.
    let (_, r) = import_returning("(i64.const 0)");
    assert!(codes(&r).contains(&"WASM_ENVELOPE_INVALID".to_string()));

    // A bare code is the plugin's own failure code.
    let (code, r) = import_returning(&format!("(i64.const {RIG_ERR_FORMAT})"));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert!(codes(&r).contains(&"WASM_PLUGIN_FAILED".to_string()));
}

#[test]
fn guest_error_envelope_keeps_entries() {
    let env = ImportEnvelope {
        ok: false,
        scene: None,
        entries: vec![
            WireEntry { category: Category::Warning, severity: None, code: "W_FIRST".into(), message: "first".into() },
            WireEntry { category: Category::Error, severity: None, code: "W_BROKEN".into(), message: "broken".into() },
        ],
        code: Some(RIG_ERR_FORMAT),
        error: Some("broken".into()),
    };
    let json = serde_json::to_vec(&env).unwrap();
    let t = tmp("guesterr");
    let w = Wat { strings: vec![json], import_body: "(call $pack $S0)".into(), ..Wat::importer() };
    let w = Wat { import_body: w.import_body.replace("$S0", &w.s(0)), ..w };
    let pkg = package(&t.0, &["importer"], &[], &w);
    let mut reg = registry(Trust::default(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let (code, report) = import_err(&reg, &input(&t.0));
    assert_eq!(code, RIG_ERR_FORMAT);
    assert_eq!(codes(&report), ["W_FIRST", "W_BROKEN"]);
    assert_eq!(report.entries[0].severity, bw_core::Severity::Medium);
}

#[test]
fn every_operation_gets_a_fresh_instance() {
    let t = tmp("fresh");
    // Traps on the second call within one instance.
    let w = Wat {
        import_body: "(global.set $calls (i32.add (global.get $calls) (i32.const 1))) (if (i32.gt_u (global.get $calls) (i32.const 1)) (then unreachable)) $IMPORT_OK".into(),
        ..Wat::importer()
    };
    let pkg = package(&t.0, &["importer"], &[], &w);
    let mut reg = registry(Trust::default(), WasmLimits::default());
    reg.load_package(&pkg).unwrap();
    let file = input(&t.0);
    let a = reg.import(&file, by_id()).unwrap();
    let b = reg.import(&file, by_id()).unwrap();
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report, "deterministic");
}

#[test]
fn script_kind_registers_without_roles() {
    let t = tmp("scriptkind");
    let w = Wat {
        kinds: vec!["script"],
        extra: "  (func (export \"bw_run_script\") (param i32 i32 i32 i32) (result i64) (i64.const -7))\n".into(),
        ..Wat::importer()
    };
    let pkg = package(&t.0, &["script"], &[], &w);
    let mut reg = registry(Trust::default(), WasmLimits::default());
    let p = reg.load_package(&pkg).unwrap();
    assert_eq!(p.backend(), "wasm");
    assert!(!p.has_importer() && !p.has_exporter() && p.has_kind("script"));
    let s = WasmLoader::new().load_script(&pkg).unwrap();
    match s.run(&IrScene::default(), "", ScriptRun::default()) {
        Err(ScriptError::Failed { code, report, .. }) => {
            assert_eq!(code, RIG_ERR_INTERNAL);
            assert!(codes(&report).contains(&"WASM_PLUGIN_FAILED".to_string()));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(s.run(&IrScene::default(), "[1]", ScriptRun::default()), Err(ScriptError::Args(_))));
    // An importer package is not a script.
    let pkg2 = package(&tmp("notscript").0, &["importer"], &[], &Wat::importer());
    assert!(WasmLoader::new().load_script(&pkg2).is_err());
}
