//! Wire types of `bonewrite-wasm/1`, shared by the guest SDK and the host
//! (`bw_plugin_wasm`), so both sides always agree.
//!
//! Every result is JSON except the export result, which is framed so the
//! output bytes need no encoding: `u32 LE header length N`, `N` bytes of
//! JSON [`StatusEnvelope`], then the raw file content.

use bw_core::{Category, Cmd, Severity};
use bw_ir::IrScene;
use serde::{Deserialize, Serialize};

/// `bw_info` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    /// Must be [`crate::ABI`].
    pub abi: String,
    /// Must equal the manifest id.
    pub plugin_id: String,
    /// Code kinds the module implements ("importer", "exporter", "script");
    /// checked against the manifest's kinds.
    pub kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_schema: Option<String>,
}

/// One fidelity-report entry crossing the boundary. `severity` defaults
/// per category exactly like the `FidelityReport` helpers (read = info,
/// converted = low, approximated/warning = medium, dropped/error = high).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEntry {
    pub category: Category,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    pub code: String,
    pub message: String,
}

impl WireEntry {
    pub fn effective_severity(&self) -> Severity {
        self.severity.unwrap_or(match self.category {
            Category::Read => Severity::Info,
            Category::Converted => Severity::Low,
            Category::Approximated | Category::Warning => Severity::Medium,
            Category::Dropped | Category::Error => Severity::High,
        })
    }
}

/// `bw_import` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportEnvelope {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<IrScene>,
    #[serde(default)]
    pub entries: Vec<WireEntry>,
    /// Negative `RIG_ERR_*` code when `ok` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `bw_validate` result and the header of the `bw_export` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEnvelope {
    pub ok: bool,
    #[serde(default)]
    pub entries: Vec<WireEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `bw_run_script` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptEnvelope {
    pub ok: bool,
    #[serde(default)]
    pub cmds: Vec<Cmd>,
    #[serde(default)]
    pub entries: Vec<WireEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Pack a guest buffer into the `i64` result form.
pub fn pack(ptr: u32, len: u32) -> i64 {
    (((ptr as u64) << 32) | len as u64) as i64
}

/// The decoded form of a packed `i64` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packed {
    /// A `RIG_ERR_*` code (`-255..=-1`).
    Code(i32),
    /// `(ptr, len)`; `(0, 0)` is the empty buffer.
    Buffer(u32, u32),
}

pub fn unpack(v: i64) -> Packed {
    if (-255..=-1).contains(&v) {
        return Packed::Code(v as i32);
    }
    let u = v as u64;
    Packed::Buffer((u >> 32) as u32, u as u32)
}

/// Frame an export result: header JSON then the raw output bytes.
pub fn frame_export(header: &StatusEnvelope, data: &[u8]) -> Vec<u8> {
    let json = serde_json::to_vec(header).unwrap_or_else(|_| b"{\"ok\":false,\"code\":-7}".to_vec());
    let mut out = Vec::with_capacity(4 + json.len() + data.len());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(data);
    out
}

/// Split a framed export result into header and output bytes.
pub fn unframe_export(blob: &[u8]) -> Result<(StatusEnvelope, &[u8]), String> {
    let Some(len) = blob.get(..4) else { return Err(format!("export result is {} bytes, shorter than its 4-byte header length", blob.len())) };
    let n = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
    let Some(json) = blob.get(4..4usize.saturating_add(n)) else {
        return Err(format!("export header length {n} exceeds the {}-byte result", blob.len()));
    };
    let header: StatusEnvelope = serde_json::from_slice(json).map_err(|e| format!("export header is not a valid envelope: {e}"))?;
    Ok((header, &blob[4 + n..]))
}
