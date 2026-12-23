//! The real binary over real pipes: a legacy client and a modern client,
//! newline framing, nothing but JSON on stdout, exit when stdin closes.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn stdio_session_legacy_and_modern() {
    let store = std::env::temp_dir().join(format!("bw_mcp_stdio_store_{}", std::process::id()));
    std::fs::create_dir_all(&store).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_bonewrite-mcp"))
        .arg("--plugins-root")
        .arg(&store)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |v: Value| -> Value {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout must hold JSON only: {e}: {line:?}"))
    };
    let meta = json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" });
    let d = ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": { "_meta": meta } }));
    assert_eq!(d["result"]["supportedVersions"][0], "2026-07-28");
    let i = ask(json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } }));
    assert_eq!(i["result"]["protocolVersion"], "2025-11-25");
    let l = ask(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "list_formats", "arguments": {} } }));
    assert_eq!(l["result"]["isError"], false);
    assert!(l["result"]["content"][0]["text"].as_str().unwrap().contains("glb"));
    drop(ask);
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "exits cleanly when stdin closes");
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stdout, &mut rest).unwrap();
    assert!(rest.is_empty(), "nothing after the last response: {rest:?}");
}

#[test]
fn version_and_bad_args() {
    let out = Command::new(env!("CARGO_BIN_EXE_bonewrite-mcp")).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("bonewrite-mcp "));
    let out = Command::new(env!("CARGO_BIN_EXE_bonewrite-mcp")).arg("--nope").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}