//! Test-only native plugin for the worker isolation tests (ADR-0029).
//!
//! `.tri` files start with `TRI`; every other line is a `#` comment, a
//! `!` directive or whitespace-separated floats (9 per triangle). The
//! importer applies the `scale` option. Directives run when reached:
//!
//! * `!CRASH` — print to stderr, then `abort()`.
//! * `!HANG` — sleep forever, ignoring cancellation.
//! * `!SLOW` — report progress for ~30 s, stopping when cancelled.
//! * `!NOISE` — print a line to stdout (outside the worker protocol).
//! * `!GARBAGE` — write a frame magic with impossible lengths to stdout.
//! * `!PANIC` — panic (caught by the SDK guard: `RIG_ERR_INTERNAL`).
//! * `!FAIL` — report an error entry and return `RIG_ERR_FORMAT`.
//! * `!LOG` — log a warning and an info line, report 50 % progress.
//! * `!STDERR <text>` — print `<text>` to stderr.
//!
//! `can_read` aborts when the head contains `CANREAD_CRASH`. The exporter
//! aborts in `validate` for a mesh named `CRASH` and in `write` for a mesh
//! named `CRASH_WRITE`.

use std::ffi::c_char;
use std::io::Write;
use std::time::Duration;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;

static INFO: RigPluginInfo =
    RigPluginInfo { api_version: RIG_API_VERSION, plugin_id: c"bonewrite.test.crashy".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

fn head<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: the host passes `n` readable bytes at `p`.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}

extern "C" fn can_read(h: *const u8, n: usize, _ext: *const c_char) -> i32 {
    let head = head(h, n);
    if head.windows(13).any(|w| w == b"CANREAD_CRASH") {
        eprintln!("crashy: aborting in can_read");
        std::process::abort();
    }
    guard(|| head.starts_with(b"TRI") as i32)
}

extern "C" fn probe(_path: *const c_char, h: *const u8, n: usize) -> i32 {
    guard(|| if head(h, n).starts_with(b"TRI") { 80 } else { 0 })
}

extern "C" fn import_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"scale\":{\"type\":\"number\",\"default\":1.0}}}".as_ptr()
}

fn read(host: Host<'_>, path: &str, opts: &str, scene: *mut RigScene) -> Result<(), i32> {
    let scale = serde_json::from_str::<serde_json::Value>(opts).ok().and_then(|v| v.get("scale")?.as_f64()).unwrap_or(1.0) as f32;
    let bytes = host.read_file(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut w = SceneWriter::new(host, scene);
    let mut floats: Vec<f32> = Vec::new();
    for line in text.lines().skip(1) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(d) = line.strip_prefix('!') {
            let (cmd, rest) = d.split_once(' ').unwrap_or((d, ""));
            match cmd {
                "CRASH" => {
                    eprintln!("crashy: aborting on request");
                    std::process::abort();
                }
                "HANG" => loop {
                    std::thread::sleep(Duration::from_millis(50));
                },
                "SLOW" => {
                    for i in 0..3000 {
                        host.checkpoint(i as f32 / 3000.0, "slow")?;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                "NOISE" => {
                    let mut o = std::io::stdout();
                    let _ = o.write_all(b"plugin chatter on stdout\n");
                    let _ = o.flush();
                }
                "GARBAGE" => {
                    let mut o = std::io::stdout();
                    let _ = o.write_all(b"BWF1\xff\xff\xff\xff\xff\xff\xff\xff");
                    let _ = o.flush();
                    std::thread::sleep(Duration::from_secs(10));
                }
                "PANIC" => panic!("crashy panic on request"),
                "FAIL" => {
                    w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "TRI_FAIL", "failure requested by the file");
                    return Err(RIG_ERR_FORMAT);
                }
                "LOG" => {
                    host.log(RIG_LOG_WARN, "tri: warning from the plugin");
                    host.log(RIG_LOG_INFO, "tri: info from the plugin");
                    host.progress(0.5, "half");
                }
                "STDERR" => eprintln!("{rest}"),
                _ => {
                    w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "TRI_UNKNOWN_DIRECTIVE", &format!("unknown directive '{cmd}'"));
                }
            }
            continue;
        }
        for tok in line.split_whitespace() {
            floats.push(tok.parse::<f32>().map_err(|_| RIG_ERR_FORMAT)? * scale);
        }
    }
    if !floats.len().is_multiple_of(9) {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "TRI_COUNT", "the number of floats is not a multiple of 9");
        return Err(RIG_ERR_FORMAT);
    }
    let positions: Vec<[f32; 3]> = floats.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
    let indices: Vec<u32> = (0..positions.len() as u32).collect();
    let mesh = w.add_mesh("tri", &positions, &indices)?;
    w.add_node("tri", -1, RigTrs::IDENTITY, mesh, -1)?;
    w.report(RIG_CAT_READ, RIG_SEV_INFO, "TRI_READ", &format!("{} triangle(s)", positions.len() / 3));
    host.progress(1.0, "read");
    Ok(())
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above.
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above.
        let opts = unsafe { options_json(opt) };
        match read(host, path, opts, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };

extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}

extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointer.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let r = SceneReader::new(host, scene);
        if r.mesh_name(0).as_deref() == Some("CRASH") {
            eprintln!("crashy: aborting in validate");
            std::process::abort();
        }
        if r.mesh_count() == 0 {
            host.report_add(report, RIG_CAT_ERROR, RIG_SEV_HIGH, "TRI_EMPTY", "nothing to write");
        } else {
            host.report_add(report, RIG_CAT_READ, RIG_SEV_INFO, "TRI_VALIDATED", &format!("{} mesh(es)", r.mesh_count()));
        }
        RIG_OK
    })
}

extern "C" fn write(h: *mut RigHost, scene: *const RigScene, path: *const c_char, _opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above.
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        let r = SceneReader::new(host, scene);
        let mut out = String::from("TRI\n");
        let mut tris = 0;
        for i in 0..r.mesh_count() {
            if r.mesh_name(i).as_deref() == Some("CRASH_WRITE") {
                eprintln!("crashy: aborting in write");
                std::process::abort();
            }
            let Some(m) = r.mesh(i) else { continue };
            for t in m.indices.as_chunks::<3>().0 {
                let v: Vec<String> = t.iter().flat_map(|&k| m.positions[k as usize]).map(|f| f.to_string()).collect();
                out.push_str(&v.join(" "));
                out.push('\n');
                tris += 1;
            }
        }
        host.progress(0.5, "encoded");
        if let Err(e) = host.write_file(path, out.as_bytes()) {
            return e;
        }
        host.log(RIG_LOG_WARN, &format!("tri: wrote {tris} triangle(s)"));
        host.progress(1.0, "written");
        RIG_OK
    })
}

extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
}

static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write, options_schema_json: export_schema };

extern "C" fn get_exporter() -> *const RigExporterV1 {
    &EXPORTER
}

const ENTRY: PluginEntry = PluginEntry {
    info,
    init,
    shutdown,
    get_importer: Some(get_importer),
    get_exporter: Some(get_exporter),
    manifest_toml: include_str!("../plugin.toml"),
};

bw_plugin_abi::export_plugin!(ENTRY);
