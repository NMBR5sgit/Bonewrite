//! `bonewrite-mcp`: a Model Context Protocol server over stdio (ADR-0044).
//!
//! AI agents (Claude Desktop, Claude Code, OpenCode, any MCP client) call
//! Bonewrite's import, automation and export services as typed tools. The
//! tools are thin wrappers over the same libraries the `bonewrite` command
//! line uses (`bw_cli::registry`, `bw_autorig::suite`, `bw_project`), so an
//! agent gets the same fidelity reports and the same proposals a person
//! gets in the Studio.
//!
//! # Protocol
//!
//! Dual-era, as the 2026-07-28 revision describes
//! (`basic/versioning`, "Backward Compatibility"):
//!
//! * **Modern** (`2026-07-28`): every request carries
//!   `_meta["io.modelcontextprotocol/protocolVersion"]`; there is no
//!   handshake. `server/discover` answers with the supported versions. An
//!   unsupported version is `UnsupportedProtocolVersionError` (-32022) with
//!   `data: { supported, requested }`. Results carry `resultType`.
//! * **Legacy** (`2025-11-25` and earlier): `initialize` selects the
//!   version for the rest of the process (stdio scope), the client then
//!   sends `notifications/initialized`.
//!
//! Framing (stdio binding): one JSON-RPC message per line on stdin and
//! stdout; nothing else is ever written to stdout; logs go to stderr. The
//! server exits when stdin closes. Requests are served one at a time, so a
//! `notifications/cancelled` always arrives after its request finished and
//! is ignored. JSON-RPC batches (arrays) were removed in 2025-06-18 and
//! are rejected with -32600.
//!
//! # State
//!
//! None between calls. Every tool takes file paths; a multi-step workflow
//! keeps its state in files the agent names (a `.bonewrite` project is a
//! lossless intermediate). This follows the modern revision's rule that a
//! server must not rely on earlier requests on the connection.
//!
//! # Safety
//!
//! Paths must be absolute. With `--allow-dir`, every path read or written
//! must lie inside one of those directories (after resolving `..` and
//! links). Tools that write never overwrite an existing file unless the
//! call says `overwrite: true`. Tool annotations mark which tools only
//! read. Input files are untrusted: they go through the same importers,
//! limits and capability gate as in the Studio.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub mod scene_info;
pub mod tools;

/// Executable name (also in `bw_core::naming::MCP_BINARY`).
pub const SERVER_NAME: &str = bw_core::naming::MCP_BINARY;

/// Modern (per-request metadata) revisions, newest first.
pub const MODERN_VERSIONS: [&str; 1] = ["2026-07-28"];
/// Legacy (`initialize` handshake) revisions, newest first.
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC error codes.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
/// `UnsupportedProtocolVersionError` (2026-07-28 schema).
pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// Longest accepted message line (bytes). A longer line is answered with a
/// parse error and skipped, so a hostile client cannot make the server
/// buffer without bound.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

pub const INSTRUCTIONS: &str = "Bonewrite rigs and converts 3D models. Paths must be absolute. \
Typical flow: list_formats -> inspect_model (what is in the file) -> analyse_model (ranked rig \
proposals with confidence, evidence and warnings; changes nothing) -> rig_model (applies the best \
proposal, or the ids you pass, and writes the rigged result) -> check the returned fidelity report. \
Models made of many separate meshes (CAD, 3D-print kits) are merged into one mesh first so each \
part becomes a rigid part. Writing tools never overwrite unless overwrite is true. Save to a \
.bonewrite project for a lossless intermediate file; export .glb or .fbx for other tools.";

/// Server configuration (command-line flags of `bonewrite-mcp`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    /// When non-empty, every path must lie inside one of these.
    pub allow_dirs: Vec<PathBuf>,
    /// Extra plugin package directories (as `bonewrite --plugin-dir`).
    pub plugin_dirs: Vec<PathBuf>,
    /// Plugin store root (as `bonewrite --plugins-root`).
    pub plugins_root: Option<PathBuf>,
}

pub fn usage() -> String {
    format!(
        "{SERVER_NAME} {version}: Bonewrite MCP server (stdio)

USAGE:
    {SERVER_NAME} [--allow-dir <dir> ...] [--plugin-dir <dir> ...] [--plugins-root <dir>]

An MCP client starts this program and talks JSON-RPC on stdin/stdout.
Logs go to stderr. The server exits when stdin closes.

OPTIONS:
    --allow-dir <dir>      Only read and write files inside <dir>; repeatable.
                           Without it, any absolute path is allowed.
    --plugin-dir <dir>     Load plugin packages from <dir>; repeatable
    --plugins-root <dir>   Plugin store whose enabled packages load
                           (default: <user data>/plugins)
    -h, --help             Show this help
    -V, --version          Show the version

PROTOCOL:
    Model Context Protocol {modern} (stateless) and {legacy} (initialize).
",
        version = env!("CARGO_PKG_VERSION"),
        modern = MODERN_VERSIONS.join(", "),
        legacy = LEGACY_VERSIONS.join(", "),
    )
}

/// What `main` should do.
#[derive(Debug, Clone, PartialEq)]
pub enum Launch {
    Serve(Config),
    Help,
    Version,
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Launch, String> {
    let mut c = Config::default();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = |flag: &str| match it.next() {
            Some(v) if !v.starts_with("--") => Ok(PathBuf::from(v)),
            _ => Err(format!("{flag} needs a value")),
        };
        match a.as_str() {
            "-h" | "--help" => return Ok(Launch::Help),
            "-V" | "--version" => return Ok(Launch::Version),
            "--allow-dir" => {
                let d = value(&a)?;
                let canon = std::fs::canonicalize(&d).map_err(|e| format!("--allow-dir {}: {e}", d.display()))?;
                if !canon.is_dir() {
                    return Err(format!("--allow-dir {}: not a directory", d.display()));
                }
                c.allow_dirs.push(plain_path(canon));
            }
            "--plugin-dir" => c.plugin_dirs.push(value(&a)?),
            "--plugins-root" => c.plugins_root = Some(value(&a)?),
            other => return Err(format!("unknown argument '{other}' (see --help)")),
        }
    }
    Ok(Launch::Serve(c))
}

/// One JSON-RPC error.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }
}

/// Which protocol era a request is served in.
#[derive(Debug, Clone, PartialEq)]
enum Era {
    Modern(String),
    Legacy(String),
}

/// The server: configuration, the loaded plugin registry and the legacy
/// handshake state (the only per-process state; modern requests ignore it).
pub struct Server {
    pub tools: tools::Tools,
    legacy_version: Option<String>,
}

impl Server {
    pub fn new(config: Config) -> Self {
        Self { tools: tools::Tools::new(config), legacy_version: None }
    }

    /// Handle one input line. Returns the response line, or `None` for
    /// notifications, client responses and blank lines.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return Some(error_line(&Value::Null, &RpcError::new(PARSE_ERROR, format!("parse error: {e}")))),
        };
        let response = self.handle_message(msg)?;
        Some(serde_json::to_string(&response).unwrap_or_else(|e| error_line(&Value::Null, &RpcError::new(INTERNAL_ERROR, e.to_string()))))
    }

    fn handle_message(&mut self, msg: Value) -> Option<Value> {
        let Value::Object(obj) = msg else {
            let why = if msg.is_array() { "JSON-RPC batches are not supported" } else { "a message must be a JSON object" };
            return Some(error_value(&Value::Null, &RpcError::new(INVALID_REQUEST, why)));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response from the client (result/error) or garbage without
            // a method. Responses need no answer; anything with an id but
            // no method is an invalid request.
            if obj.contains_key("result") || obj.contains_key("error") {
                return None;
            }
            return Some(error_value(&id.unwrap_or(Value::Null), &RpcError::new(INVALID_REQUEST, "missing method")));
        };
        let Some(id) = id else {
            // Notification: initialized, cancelled, progress... no reply.
            return None;
        };
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Some(error_value(&Value::Null, &RpcError::new(INVALID_REQUEST, "id must be a string or an integer")));
        }
        let params = obj.get("params").cloned().unwrap_or(Value::Object(Map::new()));
        if !params.is_object() {
            return Some(error_value(&id, &RpcError::new(INVALID_PARAMS, "params must be an object")));
        }
        Some(match self.dispatch(method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(e) => error_value(&id, &e),
        })
    }

    fn era(&self, method: &str, params: &Value) -> Result<Era, RpcError> {
        let requested = params.get("_meta").and_then(|m| m.get(META_PROTOCOL_VERSION));
        match requested {
            Some(Value::String(v)) if MODERN_VERSIONS.contains(&v.as_str()) => Ok(Era::Modern(v.clone())),
            Some(v) => {
                let requested = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                Err(RpcError {
                    code: UNSUPPORTED_PROTOCOL_VERSION,
                    message: "Unsupported protocol version".into(),
                    data: Some(json!({ "supported": supported_versions(), "requested": requested })),
                })
            }
            None => match &self.legacy_version {
                Some(v) => Ok(Era::Legacy(v.clone())),
                None => Err(RpcError::new(
                    INVALID_REQUEST,
                    format!(
                        "{method}: no protocol version. Send _meta[\"{META_PROTOCOL_VERSION}\"] (supported: {}) or call initialize first (supported: {})",
                        MODERN_VERSIONS.join(", "),
                        LEGACY_VERSIONS.join(", ")
                    ),
                )),
            },
        }
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        if method == "initialize" {
            return Ok(self.initialize(params));
        }
        if method == "ping" && params.get("_meta").and_then(|m| m.get(META_PROTOCOL_VERSION)).is_none() {
            // Legacy ping may come before initialize completes.
            return Ok(json!({}));
        }
        let era = self.era(method, params)?;
        let mut result = match method {
            "ping" => json!({}),
            "server/discover" => json!({
                "supportedVersions": supported_versions(),
                "capabilities": capabilities(),
                "_meta": { META_SERVER_INFO: server_info() },
                "instructions": INSTRUCTIONS,
            }),
            "tools/list" => json!({ "tools": tools::definitions() }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(|| RpcError::new(INVALID_PARAMS, "tools/call needs a string 'name'"))?;
                let args = match params.get("arguments") {
                    None | Some(Value::Null) => Value::Object(Map::new()),
                    Some(a @ Value::Object(_)) => a.clone(),
                    Some(_) => return Err(RpcError::new(INVALID_PARAMS, "tools/call 'arguments' must be an object")),
                };
                if !tools::definitions().iter().any(|t| t["name"] == name) {
                    return Err(RpcError::new(INVALID_PARAMS, format!("Unknown tool: {name}")));
                }
                self.tools.call(name, &args)
            }
            _ => return Err(RpcError::new(METHOD_NOT_FOUND, format!("method not found: {method}"))),
        };
        if let (Era::Modern(_), Value::Object(m)) = (&era, &mut result) {
            m.insert("resultType".into(), json!("complete"));
        }
        Ok(result)
    }

    /// Legacy handshake. Answers with the requested version when it is a
    /// legacy one this server speaks, otherwise with the newest legacy one
    /// (the client disconnects if it cannot use it).
    fn initialize(&mut self, params: &Value) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
        let version = if LEGACY_VERSIONS.contains(&requested) { requested } else { LEGACY_VERSIONS[0] };
        self.legacy_version = Some(version.to_string());
        json!({
            "protocolVersion": version,
            "capabilities": capabilities(),
            "serverInfo": server_info(),
            "instructions": INSTRUCTIONS,
        })
    }
}

pub fn supported_versions() -> Vec<&'static str> {
    MODERN_VERSIONS.iter().chain(LEGACY_VERSIONS.iter()).copied().collect()
}

fn capabilities() -> Value {
    json!({ "tools": {} })
}

fn server_info() -> Value {
    json!({
        "name": SERVER_NAME,
        "title": "Bonewrite",
        "version": env!("CARGO_PKG_VERSION"),
        "websiteUrl": "https://bonewrite.com/",
    })
}

fn error_value(id: &Value, e: &RpcError) -> Value {
    let mut err = json!({ "code": e.code, "message": e.message });
    if let Some(d) = &e.data {
        err["data"] = d.clone();
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": err })
}

fn error_line(id: &Value, e: &RpcError) -> String {
    error_value(id, e).to_string()
}

/// Serve until stdin closes. Each line is one message; a line longer than
/// [`MAX_LINE_BYTES`] is answered with a parse error and discarded.
pub fn serve(server: &mut Server, input: &mut dyn std::io::BufRead, output: &mut dyn std::io::Write) -> std::io::Result<()> {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let (n, overflow) = read_line_capped(input, &mut buf, MAX_LINE_BYTES)?;
        if n == 0 {
            return Ok(());
        }
        let reply = if overflow {
            Some(error_line(&Value::Null, &RpcError::new(PARSE_ERROR, format!("message longer than {MAX_LINE_BYTES} bytes"))))
        } else {
            match std::str::from_utf8(&buf) {
                Ok(s) => server.handle_line(s),
                Err(_) => Some(error_line(&Value::Null, &RpcError::new(PARSE_ERROR, "message is not UTF-8"))),
            }
        };
        if let Some(r) = reply {
            output.write_all(r.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

/// Read up to and including `\n`, keeping at most `cap` bytes in `buf`.
/// Returns (bytes consumed, whether the line was longer than `cap`).
fn read_line_capped(input: &mut dyn std::io::BufRead, buf: &mut Vec<u8>, cap: usize) -> std::io::Result<(usize, bool)> {
    let mut consumed = 0;
    let mut overflow = false;
    loop {
        let chunk = match input.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok((consumed, overflow));
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        if !overflow {
            if buf.len() + take > cap {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        input.consume(take);
        consumed += take;
        if done {
            return Ok((consumed, overflow));
        }
    }
}

/// Resolve a path argument under the server's path policy. `write`: the
/// file may not exist yet, so its parent directory is resolved instead.
pub fn resolve_path(config: &Config, raw: &str, write: bool) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    if raw.is_empty() || !p.is_absolute() {
        return Err(format!("'{raw}' is not an absolute path (the server's working directory is not the caller's)"));
    }
    let resolved = if write {
        let name = p.file_name().ok_or_else(|| format!("'{raw}' has no file name"))?;
        let parent = p.parent().ok_or_else(|| format!("'{raw}' has no parent directory"))?;
        let parent = std::fs::canonicalize(parent).map_err(|e| format!("output directory {}: {e}", parent.display()))?;
        parent.join(name)
    } else {
        std::fs::canonicalize(p).map_err(|e| format!("{raw}: {e}"))?
    };
    let resolved = plain_path(resolved);
    if !config.allow_dirs.is_empty() && !config.allow_dirs.iter().any(|d| resolved.starts_with(d)) {
        return Err(format!(
            "{} is outside the allowed directories ({})",
            resolved.display(),
            config.allow_dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    if write && resolved.is_dir() {
        return Err(format!("{} is a directory", resolved.display()));
    }
    Ok(resolved)
}

/// `canonicalize` on Windows returns verbatim paths (`\\?\C:\...`). Strip
/// the prefix for drive paths so messages and reports show normal paths;
/// UNC and other verbatim forms stay as they are.
pub fn plain_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            return PathBuf::from(rest);
        }
    }
    p
}

#[cfg(test)]
mod tests;
