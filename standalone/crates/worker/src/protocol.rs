//! Wire protocol between the editor and `bonewrite-worker` (ADR-0029).
//!
//! Both directions use the same frame:
//!
//! ```text
//! "BWF1" | header_len: u32 LE | body_len: u32 LE | header (JSON) | body (bytes)
//! ```
//!
//! The header is a [`Request`] (editor → worker) or an [`Event`] (worker →
//! editor). The body carries bulk data that would be expensive to embed in
//! JSON: the scene JSON of an export request or an import result, and the
//! sniffed head bytes of `can_read` / `probe`. Keeping the header separate
//! means a report always arrives even when the scene cannot be decoded.
//!
//! Bytes outside frames (a plugin writing to stdout) are not protocol data:
//! the reader skips to the next magic and keeps them as [`Noise`], which the
//! editor reports. A frame with a valid magic but an impossible length or
//! an undecodable header is a protocol error.
//!
//! ADR-0066 slice 2 added `suggest` / `suggested` and the `has_suggester` /
//! `suggest_schema` fields of `info` without bumping [`PROTOCOL_VERSION`]:
//! the change is additive. The new `info` fields default when absent, an
//! older editor ignores them, and an older worker answers `suggest` with a
//! `failed` event of kind `request` (the header does not decode).

use std::io::{BufRead, Write};
use std::path::PathBuf;

use bw_core::FidelityReport;
use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change; the worker announces it in `Ready`.
pub const PROTOCOL_VERSION: u32 = 1;
pub const MAGIC: [u8; 4] = *b"BWF1";
/// Largest accepted header (reports can be long, but not this long).
pub const MAX_HEADER: u32 = 64 << 20;
/// Largest accepted body (2 GiB, the host's own file-read limit).
pub const MAX_BODY: u32 = 1 << 31;
/// Stray stdout bytes kept for the report (the total is counted).
pub const NOISE_KEEP: usize = 4096;

/// Capability grants of one operation (mirror of `bw_plugin_host::Granted`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireGranted {
    pub read_files: bool,
    pub write_files: bool,
}

impl From<&bw_plugin_host::Granted> for WireGranted {
    fn from(g: &bw_plugin_host::Granted) -> Self {
        Self { read_files: g.read_files, write_files: g.write_files }
    }
}

impl From<WireGranted> for bw_plugin_host::Granted {
    fn from(g: WireGranted) -> Self {
        Self { read_files: g.read_files, write_files: g.write_files }
    }
}

/// Editor → worker. Every operation carries an `id`, echoed by the events
/// it produces; `cancel` names the operation it cancels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Info { id: u64 },
    /// Body: the sniffed head bytes.
    CanRead { id: u64, ext: String },
    /// Body: the sniffed head bytes.
    Probe { id: u64, path: PathBuf },
    Import { id: u64, path: PathBuf, options_json: String, granted: WireGranted, read_roots: Vec<PathBuf>, write_roots: Vec<PathBuf> },
    /// Body: the scene as JSON.
    Export {
        id: u64,
        path: PathBuf,
        options_json: String,
        force: bool,
        granted: WireGranted,
        read_roots: Vec<PathBuf>,
        write_roots: Vec<PathBuf>,
    },
    /// v4 suggester (ADR-0066 slice 2). Body: the scene as JSON. `mesh` is
    /// the ABI mesh handle; `read_roots` are the directories of the
    /// manifest's `path_options` files.
    Suggest { id: u64, mesh: i32, options_json: String, granted: WireGranted, read_roots: Vec<PathBuf> },
    Cancel { id: u64 },
    Shutdown,
}

impl Request {
    pub fn id(&self) -> Option<u64> {
        match self {
            Self::Info { id }
            | Self::CanRead { id, .. }
            | Self::Probe { id, .. }
            | Self::Import { id, .. }
            | Self::Export { id, .. }
            | Self::Suggest { id, .. }
            | Self::Cancel { id } => Some(*id),
            Self::Shutdown => None,
        }
    }
}

/// Why an operation failed inside the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailKind {
    /// The plugin returned a negative code; `report` holds what it said.
    Plugin,
    Cancelled,
    /// Validation errors and `force` was not set.
    Blocked,
    /// The worker's host refused the operation (I/O, options, ...).
    Host,
    /// The request itself could not be served (undecodable scene, roots or
    /// grants the worker cannot honour).
    Request,
}

/// Worker → editor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum Event {
    /// First frame after start: the package is loaded.
    Ready { protocol: u32, plugin_id: String, version: String },
    /// The package could not be loaded; the worker exits after this frame.
    LoadFailed { message: String },
    Progress { id: u64, fraction: f32, message: String },
    /// A plugin log line (sent before the operation's final event).
    Log { id: u64, level: i32, message: String },
    Info {
        id: u64,
        has_importer: bool,
        has_exporter: bool,
        import_schema: Option<String>,
        export_schema: Option<String>,
        /// v4 suggester vtable present (absent from older workers: false).
        #[serde(default)]
        has_suggester: bool,
        #[serde(default)]
        suggest_schema: Option<String>,
    },
    CanRead { id: u64, value: bool },
    Probe { id: u64, value: u32 },
    /// Body: the scene as JSON. The report has no `bw_ir::validate`
    /// entries: the editor's registry adds them.
    Imported { id: u64, report: FidelityReport },
    Exported { id: u64, report: FidelityReport },
    /// Body: the suggester's `bonewrite.suggestion/1` text, unchanged (its
    /// `mesh` is still the ABI handle; the editor's registry maps it).
    Suggested { id: u64, report: FidelityReport },
    Failed { id: u64, kind: FailKind, code: i32, message: String, report: Option<FidelityReport> },
}

impl Event {
    /// The operation this event belongs to (`None` for start-up events).
    pub fn id(&self) -> Option<u64> {
        match self {
            Self::Ready { .. } | Self::LoadFailed { .. } => None,
            Self::Progress { id, .. }
            | Self::Log { id, .. }
            | Self::Info { id, .. }
            | Self::CanRead { id, .. }
            | Self::Probe { id, .. }
            | Self::Imported { id, .. }
            | Self::Exported { id, .. }
            | Self::Suggested { id, .. }
            | Self::Failed { id, .. } => Some(*id),
        }
    }
    /// True for the event that ends an operation.
    pub fn is_final(&self) -> bool {
        !matches!(self, Self::Progress { .. } | Self::Log { .. } | Self::Ready { .. } | Self::LoadFailed { .. })
    }
}

/// One decoded frame: raw header JSON and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub header: Vec<u8>,
    pub body: Vec<u8>,
}

/// Bytes seen outside frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Noise {
    /// The first [`NOISE_KEEP`] bytes.
    pub kept: Vec<u8>,
    pub total: u64,
}

impl Noise {
    pub fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let room = NOISE_KEEP.saturating_sub(self.kept.len());
        self.kept.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }
    /// Append `other` (its dropped bytes still count).
    pub fn merge(&mut self, other: &Noise) {
        let unseen = other.total - other.kept.len() as u64;
        self.push(&other.kept);
        self.total += unseen;
    }
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
    /// Lossy text of the kept bytes.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.kept).into_owned()
    }
}

/// Encode one frame. Fails when the header or body exceeds the limits.
pub fn encode<T: Serialize>(header: &T, body: &[u8]) -> Result<Vec<u8>, String> {
    let h = serde_json::to_vec(header).map_err(|e| format!("cannot encode frame header: {e}"))?;
    if h.len() as u64 > MAX_HEADER as u64 {
        return Err(format!("frame header of {} bytes exceeds the {MAX_HEADER}-byte limit", h.len()));
    }
    if body.len() as u64 > MAX_BODY as u64 {
        return Err(format!("frame body of {} bytes exceeds the {MAX_BODY}-byte limit", body.len()));
    }
    let mut out = Vec::with_capacity(12 + h.len() + body.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&(h.len() as u32).to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(body);
    Ok(out)
}

/// Encode and write one frame in a single `write_all`, then flush.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, header: &T, body: &[u8]) -> std::io::Result<()> {
    let bytes = encode(header, body).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    w.write_all(&bytes)?;
    w.flush()
}

/// Read the next frame. `Ok(None)` is a clean end of stream between
/// frames; bytes before a magic go to `noise`. A truncated frame, an
/// over-limit length or an I/O error is `Err`.
pub fn read_frame<R: BufRead>(r: &mut R, noise: &mut Noise) -> Result<Option<Frame>, String> {
    let mut matched = 0usize;
    while matched < MAGIC.len() {
        let buf = r.fill_buf().map_err(|e| format!("read failed: {e}"))?;
        if buf.is_empty() {
            noise.push(&MAGIC[..matched]);
            return Ok(None);
        }
        // Scan the buffered bytes in bulk: everything before a possible
        // magic start is noise.
        let mut used = 0;
        for &b in buf {
            used += 1;
            if b == MAGIC[matched] {
                matched += 1;
                if matched == MAGIC.len() {
                    break;
                }
            } else {
                // MAGIC has no repeated prefix, so a mismatch restarts at 0
                // (or 1 when this byte starts a new magic).
                noise.push(&MAGIC[..matched]);
                if b == MAGIC[0] {
                    matched = 1;
                } else {
                    noise.push(&[b]);
                    matched = 0;
                }
            }
        }
        r.consume(used);
    }
    let mut lens = [0u8; 8];
    r.read_exact(&mut lens).map_err(|e| format!("truncated frame length: {e}"))?;
    let hl = u32::from_le_bytes(lens[..4].try_into().expect("4 bytes"));
    let bl = u32::from_le_bytes(lens[4..].try_into().expect("4 bytes"));
    if hl > MAX_HEADER || bl > MAX_BODY {
        return Err(format!("frame lengths out of range (header {hl}, body {bl} bytes)"));
    }
    let mut header = vec![0u8; hl as usize];
    r.read_exact(&mut header).map_err(|e| format!("truncated frame header: {e}"))?;
    let mut body = vec![0u8; bl as usize];
    r.read_exact(&mut body).map_err(|e| format!("truncated frame body: {e}"))?;
    Ok(Some(Frame { header, body }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame(h: &Event, body: &[u8]) -> Vec<u8> {
        encode(h, body).unwrap()
    }

    #[test]
    fn frames_round_trip_with_body() {
        let ev = Event::CanRead { id: 7, value: true };
        let mut bytes = frame(&ev, b"\x00\x01BWF1binary");
        bytes.extend(frame(&Event::Probe { id: 8, value: 42 }, b""));
        let mut r = Cursor::new(bytes);
        let mut noise = Noise::default();
        let f = read_frame(&mut r, &mut noise).unwrap().unwrap();
        assert_eq!(serde_json::from_slice::<Event>(&f.header).unwrap(), ev);
        assert_eq!(f.body, b"\x00\x01BWF1binary");
        let f = read_frame(&mut r, &mut noise).unwrap().unwrap();
        assert_eq!(serde_json::from_slice::<Event>(&f.header).unwrap(), Event::Probe { id: 8, value: 42 });
        assert!(read_frame(&mut r, &mut noise).unwrap().is_none());
        assert!(noise.is_empty());
    }

    #[test]
    fn bytes_outside_frames_are_noise() {
        let mut bytes = b"hello BW BWF stdout\n".to_vec();
        bytes.extend(frame(&Event::CanRead { id: 1, value: false }, b""));
        bytes.extend(b"BBW");
        let mut r = std::io::BufReader::with_capacity(3, Cursor::new(bytes));
        let mut noise = Noise::default();
        let f = read_frame(&mut r, &mut noise).unwrap().unwrap();
        assert_eq!(serde_json::from_slice::<Event>(&f.header).unwrap(), Event::CanRead { id: 1, value: false });
        assert_eq!(noise.text(), "hello BW BWF stdout\n");
        assert!(read_frame(&mut r, &mut noise).unwrap().is_none());
        assert_eq!(noise.text(), "hello BW BWF stdout\nBBW");
        assert_eq!(noise.total, 23);
    }

    #[test]
    fn noise_is_capped_but_counted() {
        let mut noise = Noise::default();
        noise.push(&vec![b'x'; NOISE_KEEP + 10]);
        assert_eq!(noise.kept.len(), NOISE_KEEP);
        assert_eq!(noise.total, NOISE_KEEP as u64 + 10);
    }

    #[test]
    fn impossible_lengths_and_truncation_are_errors() {
        let mut bad = MAGIC.to_vec();
        bad.extend(u32::MAX.to_le_bytes());
        bad.extend(0u32.to_le_bytes());
        assert!(read_frame(&mut Cursor::new(bad), &mut Noise::default()).unwrap_err().contains("out of range"));

        let full = frame(&Event::CanRead { id: 1, value: true }, b"abc");
        for cut in [5, 12, full.len() - 1] {
            let err = read_frame(&mut Cursor::new(full[..cut].to_vec()), &mut Noise::default()).unwrap_err();
            assert!(err.contains("truncated"), "{cut}: {err}");
        }
    }

    #[test]
    fn requests_serialise_with_tags() {
        let r = Request::Import {
            id: 3,
            path: PathBuf::from("a.tri"),
            options_json: "{}".into(),
            granted: WireGranted { read_files: true, write_files: false },
            read_roots: vec![PathBuf::from(".")],
            write_roots: vec![],
        };
        let j = serde_json::to_string(&r).unwrap();
        assert!(j.starts_with("{\"op\":\"import\""), "{j}");
        assert_eq!(serde_json::from_str::<Request>(&j).unwrap(), r);
        assert_eq!(r.id(), Some(3));
        assert_eq!(Request::Shutdown.id(), None);
        assert!(Event::Imported { id: 1, report: FidelityReport::default() }.is_final());
        assert!(!Event::Progress { id: 1, fraction: 0.5, message: String::new() }.is_final());
    }

    #[test]
    fn suggest_is_an_additive_change() {
        let r = Request::Suggest { id: 9, mesh: 2, options_json: "{}".into(), granted: WireGranted::default(), read_roots: vec![] };
        let j = serde_json::to_string(&r).unwrap();
        assert!(j.starts_with("{\"op\":\"suggest\""), "{j}");
        assert_eq!(serde_json::from_str::<Request>(&j).unwrap(), r);
        assert_eq!(r.id(), Some(9));
        assert!(Event::Suggested { id: 9, report: FidelityReport::default() }.is_final());
        // An info event from a slice-1 worker (no suggester fields) still decodes.
        let old = r#"{"ev":"info","id":1,"has_importer":true,"has_exporter":false,"import_schema":null,"export_schema":null}"#;
        match serde_json::from_str::<Event>(old).unwrap() {
            Event::Info { has_suggester, suggest_schema, .. } => assert!(!has_suggester && suggest_schema.is_none()),
            e => panic!("{e:?}"),
        }
    }
}
