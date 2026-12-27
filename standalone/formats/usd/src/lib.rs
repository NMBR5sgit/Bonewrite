//! USD (UsdSkel) adapter for Bonewrite (RIG_API_VERSION 3, ADR-0058).
//!
//! Reading: an in-house USDA text parser ([`usda`]) and a small composer
//! ([`compose`]) for sublayers, references, payloads, selected variants,
//! inherits and specializes whose layers are local files (read through
//! `RigHost.read_file`, so the capability gate applies) or entries of the
//! same `.usdz` package. Binary USDC ("Crate") layers are recognised by
//! their `PXR-USDC` magic and read by the in-house [`usdc`] reader into
//! the same [`usda::Layer`] model (ADR-0075), so composition and scene
//! building are shared. Writing is an in-house deterministic USDA writer
//! ([`write`]), the [`usdc`] encoder for `.usdc` output, and a USDZ packer ([`usdz`]: stored entries, 64-byte
//! aligned, layer first). The OpenUSD library and the `openusd` crate are
//! not used (licence and dependency audit in ADR-0058). This rlib exposes
//! [`ENTRY`] for built-in registration; `formats/usd/plugin` is the cdylib
//! twin.

mod compose;
mod read;
pub mod usda;
pub mod usdc;
pub mod usdz;
mod write;

#[cfg(test)]
mod tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.usd";

/// Magic bytes of a binary USDC (crate) layer.
pub const USDC_MAGIC: &[u8; 8] = b"PXR-USDC";

pub use write::{GENERATOR, half_round};

/// One layer read from USDA text or a binary USDC (Crate) file.
pub(crate) struct LayerRead {
    pub layer: usda::Layer,
    /// Crate version when the layer was binary.
    pub crate_version: Option<(u8, u8, u8)>,
    /// Crate data that was not read (one line per kind).
    pub notes: Vec<String>,
}

/// Why a layer could not be read: `unsupported` marks a well-formed file
/// of an unsupported Crate version.
pub(crate) struct LayerError {
    pub unsupported: bool,
    pub message: String,
}

/// Parse a USD layer, dispatching on the `PXR-USDC` magic (ADR-0075), so
/// both encodings produce the same [`usda::Layer`] model.
pub(crate) fn parse_layer(bytes: &[u8]) -> Result<LayerRead, LayerError> {
    if bytes.starts_with(USDC_MAGIC) {
        let p = usdc::parse(bytes).map_err(|e| LayerError { unsupported: e.unsupported, message: format!("binary USDC: {}", e.message) })?;
        return Ok(LayerRead { layer: p.layer, crate_version: Some(p.version), notes: p.notes });
    }
    let layer = usda::parse(bytes).map_err(|message| LayerError { unsupported: false, message })?;
    Ok(LayerRead { layer, crate_version: None, notes: vec![] })
}

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.usd".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// `#usda` text, USDC magic (claimed so the importer can explain it), or a
/// zip whose first entry is a USD layer.
fn sniff(head: &[u8]) -> i32 {
    if usda::is_usda(head) || head.starts_with(USDC_MAGIC) {
        return 100;
    }
    if head.starts_with(usdz::ZIP_MAGIC) && head.len() >= 30 {
        let n = usize::from(u16::from_le_bytes([head[26], head[27]]));
        if let Some(name) = head.get(30..30 + n) {
            let name = String::from_utf8_lossy(name).to_ascii_lowercase();
            if name.ends_with(".usda") || name.ends_with(".usdc") || name.ends_with(".usd") {
                return 90;
            }
        }
    }
    0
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
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
}
extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, _opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        match read::import(host, path, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let reader = SceneReader::new(host, scene);
        for i in write::plan_issues(&reader) {
            host.report_add(report, i.category, i.severity, i.code, &i.message);
        }
        RIG_OK
    })
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, _opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        match write::export(host, scene, path) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };
static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write: export, options_schema_json: export_schema };

extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}
extern "C" fn get_exporter() -> *const RigExporterV1 {
    &EXPORTER
}

/// Entry points for static registration and for `export_plugin!`.
pub const ENTRY: PluginEntry =
    PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: MANIFEST };
