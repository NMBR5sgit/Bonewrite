//! Echo suggester: the SDK example of the ABI v4 `suggester` kind
//! (ADR-0066 slice 2) and the plugin the conformance and isolation tests
//! run. It runs no model. `suggest` reads the recorded
//! `bonewrite.suggestion/1` file named by the `file` option (through the
//! host, so the `read_files` capability and the read root the host derives
//! from `[suggester] path_options` apply) and returns its text unchanged.
//!
//! A real suggester would read the mesh through `SceneReader`, run its
//! model and write the joints as `bonewrite.suggestion/1` JSON. The echo
//! only checks that the mesh handle exists and logs its size.
//!
//! Test directives (first line of the file, for the isolation tests):
//! `!CRASH` aborts the process, `!PANIC` panics (caught by the SDK guard:
//! `RIG_ERR_INTERNAL`), `!HANG` sleeps until cancelled, `!FAIL` reports an
//! error and returns `RIG_ERR_FORMAT`.

use std::ffi::c_char;
use std::time::Duration;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V4, plugin_id: c"bonewrite.example.echo-suggester".as_ptr(), kinds: RIG_KIND_SUGGESTER };

/// Keeps the returned text alive until the next call (ABI v4 ownership).
static OUT: SuggestionSlot = SuggestionSlot::new();

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {
    OUT.clear();
}

extern "C" fn options_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"required\":[\"file\"],\"properties\":{\"file\":{\"type\":\"string\",\"description\":\"Recorded bonewrite.suggestion/1 file to return\"}}}"
        .as_ptr()
}

fn run(host: Host<'_>, scene: *const RigScene, mesh: i32, opts: &str) -> Result<String, i32> {
    let r = SceneReader::new(host, scene);
    let index = usize::try_from(mesh).map_err(|_| RIG_ERR_INVALID)?;
    let Some(m) = r.mesh(index) else {
        host.log(RIG_LOG_ERROR, &format!("echo: mesh handle {mesh} does not exist ({} mesh(es))", r.mesh_count()));
        return Err(RIG_ERR_INVALID);
    };
    host.log(RIG_LOG_INFO, &format!("echo: mesh {mesh} has {} vertices", m.positions.len()));
    let file = serde_json::from_str::<serde_json::Value>(opts).ok().and_then(|v| v.get("file")?.as_str().map(str::to_owned)).ok_or(RIG_ERR_INVALID)?;
    let bytes = host.read_file(&file)?;
    let text = String::from_utf8(bytes).map_err(|_| {
        host.log(RIG_LOG_ERROR, "echo: the file is not UTF-8");
        RIG_ERR_FORMAT
    })?;
    match text.lines().next().map(str::trim) {
        Some("!CRASH") => {
            eprintln!("echo: aborting on request");
            std::process::abort();
        }
        Some("!PANIC") => panic!("echo: panic on request"),
        Some("!HANG") => loop {
            host.checkpoint(0.5, "hanging on request")?;
            std::thread::sleep(Duration::from_millis(20));
        },
        Some("!FAIL") => {
            host.log(RIG_LOG_ERROR, "echo: failure requested by the file");
            return Err(RIG_ERR_FORMAT);
        }
        _ => {}
    }
    host.progress(1.0, "echoed");
    Ok(text)
}

extern "C" fn suggest(h: *mut RigHost, scene: *const RigScene, mesh: i32, options_json: *const c_char, out: *mut *const c_char) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above; never null per the ABI ("{}" when empty).
        let opts = unsafe { cstr_arg(options_json) }.unwrap_or("{}");
        match run(host, scene, mesh, opts) {
            // SAFETY: `out` is the host's out_suggestion_json argument.
            Ok(text) => unsafe { OUT.hand_out(&text, out) },
            Err(e) => e,
        }
    })
}

static SUGGESTER: RigSuggesterV1 = RigSuggesterV1 { suggest, options_schema_json: options_schema };

extern "C" fn get_suggester() -> *const RigSuggesterV1 {
    &SUGGESTER
}

const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: None, get_exporter: None, manifest_toml: include_str!("../plugin.toml") };

bw_plugin_abi::export_plugin!(ENTRY);
bw_plugin_abi::export_suggester!(get_suggester);
