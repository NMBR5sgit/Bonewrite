//! `bonewrite plugin <command>`: the plugin store on the command line
//! (spec §9.9 plugin manager and `rigplugin pack`, ADR-0026).
//!
//! Store commands work on the same per-user plugins directory the studio
//! loads (`<user data>/plugins`), or on `--plugins-root <dir>`. Each one
//! builds the registry the way a conversion run does (built-ins, then the
//! enabled store packages), so installs are checked against built-in ids
//! and a package that fails to load is rolled back before the command ends.

use std::io::Write;
use std::path::{Path, PathBuf};

use bw_core::naming::{CLI_BINARY, PLUGIN_BUNDLE_EXTENSION};
use bw_plugin_host::store::{InstallOutcome, InstallPreview, PackReport, PluginStore, StoreChange, StoreError};
use bw_plugin_host::{Registry, Trust};
use serde_json::{Value, json};

use crate::{EXIT_CONFORMANCE, EXIT_OK, EXIT_PLUGIN_LOAD, EXIT_STORE, EXIT_USAGE, ReportFormat};

pub fn plugin_usage() -> String {
    format!(
        "USAGE:
    {CLI_BINARY} plugin list
    {CLI_BINARY} plugin inspect <dir|file.{PLUGIN_BUNDLE_EXTENSION}>
    {CLI_BINARY} plugin install <dir|file.{PLUGIN_BUNDLE_EXTENSION}> [--approve <capability>]... [--approve-all]
    {CLI_BINARY} plugin uninstall <plugin-id>
    {CLI_BINARY} plugin enable <plugin-id>
    {CLI_BINARY} plugin disable <plugin-id>
    {CLI_BINARY} plugin rollback <plugin-id> [--to <version>]
    {CLI_BINARY} plugin approve <plugin-id> <capability>
    {CLI_BINARY} plugin revoke <plugin-id> <capability>
    {CLI_BINARY} plugin pack <package-dir> <out.{PLUGIN_BUNDLE_EXTENSION}>
    {CLI_BINARY} plugin test <package-dir> [--samples <dir>] [--bless]

OPTIONS:
    --plugins-root <dir>   Plugin store directory (default: <user data>/plugins, the studio's)
    --approve <capability> Approve a capability the manifest declares; repeatable
    --approve-all          Approve every capability the manifest declares
    --to <version>         Roll back to this archived version
    --samples <dir>        plugin test: sample files (default <package-dir>/samples)
    --bless                plugin test: rewrite the samples' .expected.json goldens
    --report text|json     Output format (default text)
    -h, --help             Show this help

Changes take effect without restarting: disable unloads, enable loads,
an update that fails to load is rolled back automatically. Uninstall and
update archive the previous version so `rollback` can restore it.

`test` runs the conformance suite (ADR-0028) on a package folder without
installing it: manifest, load, option schemas, every sample (import,
golden, determinism, export round trip, truncated input), empty and random
input, cancellation, templates. It loads the package on its own (no
built-ins), so it may share a built-in's id. The package's declared
capabilities are approved for the run. BW_BLESS=1 works like --bless.

EXIT CODES:
    0 success, 2 usage error, 5 the plugin failed to load (the store rolled
    back; the message says to what), 8 the store refused or failed the
    command (invalid package, conflict, not installed, i/o), 9 a
    conformance check failed
"
    )
}

#[derive(Debug, Default, PartialEq)]
pub struct PluginArgs {
    pub command: String,
    pub positional: Vec<String>,
    pub approve: Vec<String>,
    pub approve_all: bool,
    pub to: Option<String>,
    pub samples: Option<PathBuf>,
    pub bless: bool,
    pub root: Option<PathBuf>,
    pub report: ReportFormat,
    pub help: bool,
}

const COMMANDS: &[(&str, usize, &str)] = &[
    ("list", 0, ""),
    ("inspect", 1, "<dir|bundle>"),
    ("install", 1, "<dir|bundle>"),
    ("uninstall", 1, "<plugin-id>"),
    ("enable", 1, "<plugin-id>"),
    ("disable", 1, "<plugin-id>"),
    ("rollback", 1, "<plugin-id>"),
    ("approve", 2, "<plugin-id> <capability>"),
    ("revoke", 2, "<plugin-id> <capability>"),
    ("pack", 2, "<package-dir> <out-file>"),
    ("test", 1, "<package-dir>"),
];

/// Parse the arguments after `plugin`.
pub fn parse_plugin_args<I: IntoIterator<Item = String>>(args: I) -> Result<PluginArgs, String> {
    let mut a = PluginArgs::default();
    let mut it = args.into_iter();
    fn value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
        match it.next() {
            Some(v) if !v.starts_with("--") => Ok(v),
            _ => Err(format!("{flag} needs a value")),
        }
    }
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => a.help = true,
            "--approve" => a.approve.push(value(&mut it, &arg)?),
            "--approve-all" => a.approve_all = true,
            "--to" => a.to = Some(value(&mut it, &arg)?),
            "--samples" => a.samples = Some(value(&mut it, &arg)?.into()),
            "--bless" => a.bless = true,
            "--plugins-root" => a.root = Some(value(&mut it, &arg)?.into()),
            "--report" => {
                a.report = match value(&mut it, &arg)?.as_str() {
                    "text" => ReportFormat::Text,
                    "json" => ReportFormat::Json,
                    other => return Err(format!("--report must be text or json, got '{other}'")),
                }
            }
            s if s.starts_with("--") => return Err(format!("unknown argument '{s}' (see {CLI_BINARY} plugin --help)")),
            _ if a.command.is_empty() => a.command = arg,
            _ => a.positional.push(arg),
        }
    }
    if a.help {
        return Ok(a);
    }
    if a.command.is_empty() {
        return Err("plugin needs a command (list, inspect, install, uninstall, enable, disable, rollback, approve, revoke, pack, test)".into());
    }
    let Some(&(_, n, shape)) = COMMANDS.iter().find(|c| c.0 == a.command) else {
        return Err(format!("unknown plugin command '{}'", a.command));
    };
    if a.positional.len() != n {
        return Err(format!("plugin {} expects {} argument(s): {shape}", a.command, n));
    }
    if (!a.approve.is_empty() || a.approve_all) && a.command != "install" {
        return Err("--approve/--approve-all only apply to plugin install".into());
    }
    if a.to.is_some() && a.command != "rollback" {
        return Err("--to only applies to plugin rollback".into());
    }
    if (a.samples.is_some() || a.bless) && a.command != "test" {
        return Err("--samples/--bless only apply to plugin test".into());
    }
    Ok(a)
}

/// The studio's per-user plugins directory.
pub fn default_plugins_root() -> Option<PathBuf> {
    bw_platform::user_data_dir().map(|d| d.join("plugins"))
}

fn exit_for(e: &StoreError) -> i32 {
    match e {
        StoreError::LoadFailed { .. } => EXIT_PLUGIN_LOAD,
        _ => EXIT_STORE,
    }
}

fn notes_text(out: &mut dyn Write, notes: &[String]) {
    for n in notes {
        let _ = writeln!(out, "  note: {n}");
    }
}

fn preview_json(p: &InstallPreview) -> Value {
    json!({
        "id": p.manifest.id, "name": p.manifest.name, "version": p.manifest.version,
        "kinds": p.kinds, "capabilities": p.capabilities, "backend": p.backend.as_str(),
        "contents": p.contents, "installed_version": p.installed_version, "archived_versions": p.archived_versions,
        "files": p.files.iter().map(|(f, n)| json!({ "path": f, "size": n })).collect::<Vec<_>>(),
        "notes": p.notes,
        "suggester": p.manifest.suggester.as_ref().map(|s| json!({
            "model_licence": s.model_licence, "model_sha256": s.model_sha256, "path_options": s.path_options,
        })),
    })
}

/// The `[suggester]` lines shown before approval (ADR-0066 slice 2).
fn suggester_text(out: &mut dyn Write, m: &bw_plugin_host::PluginManifest) {
    if !m.kinds.iter().any(|k| k == "suggester") {
        return;
    }
    let s = m.suggester.as_ref();
    let _ = writeln!(out, "  suggester: runs only in bonewrite-worker{}", if m.runs_suggester() { "" } else { " (not used: needs api_version 4)" });
    let _ = writeln!(out, "  model licence: {}", s.and_then(|s| s.model_licence.as_deref()).unwrap_or("not stated"));
    let _ = writeln!(out, "  model sha256: {}", s.and_then(|s| s.model_sha256.as_deref()).unwrap_or("not stated"));
}

fn preview_text(out: &mut dyn Write, p: &InstallPreview) {
    let m = &p.manifest;
    let _ = writeln!(out, "{} {} — {}", m.id, m.version, m.name);
    let _ = writeln!(out, "  kinds: {}", p.kinds.join(", "));
    let _ = writeln!(out, "  backend here: {}", p.backend.as_str());
    let plats = if p.contents.platforms.is_empty() { "none".to_string() } else { p.contents.platforms.join(", ") };
    let _ = writeln!(out, "  native binaries: {plats}; module.wasm: {}", if p.contents.wasm { "yes" } else { "no" });
    let caps = if p.capabilities.is_empty() { "none".to_string() } else { p.capabilities.join(", ") };
    let _ = writeln!(out, "  capabilities (need your approval): {caps}");
    suggester_text(out, m);
    match &p.installed_version {
        Some(v) => {
            let _ = writeln!(out, "  installed: {v} (this would be an update)");
        }
        None => {
            let _ = writeln!(out, "  installed: no (fresh install)");
        }
    }
    let _ = writeln!(out, "  files: {} ({} bytes)", p.files.len(), p.files.iter().map(|f| f.1).sum::<u64>());
    notes_text(out, &p.notes);
}

fn install_json(o: &InstallOutcome) -> Value {
    json!({
        "id": o.id, "version": o.version, "previous_version": o.previous_version, "backend": o.backend.as_str(),
        "approved": o.approved, "unapproved": o.unapproved, "loaded": o.loaded, "notes": o.notes,
    })
}

fn change_json(c: &StoreChange) -> Value {
    json!({
        "id": c.id, "action": c.action, "version": c.version, "previous_version": c.previous_version,
        "loaded": c.loaded, "notes": c.notes,
    })
}

fn change_text(out: &mut dyn Write, verb: &str, c: &StoreChange) {
    let v = c.version.as_deref().map(|v| format!(" {v}")).unwrap_or_default();
    let from = c.previous_version.as_deref().map(|p| format!(" (was {p})")).unwrap_or_default();
    let _ = writeln!(out, "{verb} {}{v}{from}", c.id);
    notes_text(out, &c.notes);
}

fn pack_json(r: &PackReport) -> Value {
    json!({
        "id": r.id, "version": r.version, "out": r.out, "archive_bytes": r.archive_bytes, "contents": r.contents,
        "files": r.files.iter().map(|(f, n)| json!({ "path": f, "size": n })).collect::<Vec<_>>(),
        "skipped": r.skipped,
    })
}

/// Built-ins plus the enabled store packages, as a conversion run sees them.
fn registry(store: &PluginStore, err: &mut dyn Write) -> Registry {
    let (mut reg, failed) = bw_builtins::registry(Trust::default(), &[] as &[PathBuf]);
    for (p, m) in failed {
        let _ = writeln!(err, "warning: {} not loaded: {m}", p.display());
    }
    for (p, r) in store.load_into(&mut reg) {
        if let Err(e) = r {
            let _ = writeln!(err, "warning: plugin package {} not loaded: {e}", p.display());
        }
    }
    reg
}

fn list(store: &PluginStore, reg: &Registry, out: &mut dyn Write, text: bool) -> Value {
    let entries = store.list();
    if text && entries.is_empty() {
        let _ = writeln!(out, "no plugins installed in {}", store.root().display());
    }
    let mut items = Vec::new();
    for e in &entries {
        let loaded = reg.get(&e.id).is_some_and(|p| p.package.as_deref().is_some_and(|d| e.path.as_deref() == Some(d)));
        let backend = reg.get(&e.id).filter(|_| loaded).map(|p| p.backend());
        if text {
            let state = match (e.installed, e.enabled, loaded) {
                (false, _, _) => "uninstalled".to_string(),
                (true, false, _) => "disabled".to_string(),
                (true, true, true) => format!("enabled, loaded ({})", backend.unwrap_or("?")),
                (true, true, false) => "enabled, NOT loaded (see warnings)".to_string(),
            };
            let caps: Vec<String> =
                e.capabilities.iter().map(|c| if e.approved.contains(c) { format!("{c} (approved)") } else { format!("{c} (not approved)") }).collect();
            let _ = writeln!(out, "{}  {}  {state}", e.id, e.version.as_deref().unwrap_or("-"));
            if !caps.is_empty() {
                let _ = writeln!(out, "  capabilities: {}", caps.join(", "));
            }
            if !e.archived.is_empty() {
                let _ = writeln!(out, "  archived: {}", e.archived.join(", "));
            }
            if let Some(m) = &e.error {
                let _ = writeln!(out, "  error: {m}");
            }
        }
        items.push(json!({
            "id": e.id, "name": e.name, "version": e.version, "installed": e.installed, "enabled": e.enabled,
            "loaded": loaded, "backend": backend, "archived": e.archived, "path": e.path,
            "capabilities": e.capabilities, "approved": e.approved, "error": e.error,
        }));
    }
    json!({ "root": store.root(), "plugins": items })
}

fn execute(a: &PluginArgs, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> Result<Value, StoreError> {
    if a.command == "pack" {
        let r = bw_plugin_host::store::pack(Path::new(&a.positional[0]), Path::new(&a.positional[1]))?;
        if text {
            let _ = writeln!(out, "packed {} {} -> {} ({} files, {} bytes)", r.id, r.version, r.out.display(), r.files.len(), r.archive_bytes);
            let plats = if r.contents.platforms.is_empty() { "none".to_string() } else { r.contents.platforms.join(", ") };
            let _ = writeln!(out, "  native binaries: {plats}; module.wasm: {}; data-only: {}", r.contents.wasm, r.contents.data_only);
            for s in &r.skipped {
                let _ = writeln!(out, "  note: hidden entry '{s}' left out");
            }
        }
        return Ok(pack_json(&r));
    }
    let root = a.root.clone().or_else(default_plugins_root).ok_or_else(|| StoreError::Invalid("no per-user data directory on this system; pass --plugins-root <dir>".into()))?;
    let mut store = PluginStore::open(&root)?;
    if a.command == "inspect" {
        let p = store.inspect(Path::new(&a.positional[0]))?;
        if text {
            preview_text(out, &p);
        }
        return Ok(preview_json(&p));
    }
    let mut reg = registry(&store, err);
    let arg = |i: usize| a.positional[i].as_str();
    let change = match a.command.as_str() {
        "list" => return Ok(list(&store, &reg, out, text)),
        "install" => {
            let src = Path::new(arg(0));
            let mut caps = a.approve.clone();
            if a.approve_all {
                caps.extend(store.inspect(src)?.capabilities);
            }
            let o = store.install(&mut reg, src, &caps)?;
            if text {
                match &o.previous_version {
                    Some(p) => {
                        let _ = writeln!(out, "updated {} {p} -> {} ({})", o.id, o.version, o.backend.as_str());
                    }
                    None => {
                        let _ = writeln!(out, "installed {} {} ({})", o.id, o.version, o.backend.as_str());
                    }
                }
                if !o.approved.is_empty() {
                    let _ = writeln!(out, "  approved: {}", o.approved.join(", "));
                }
                if !o.unapproved.is_empty() {
                    let _ = writeln!(out, "  NOT approved: {} (use `{CLI_BINARY} plugin approve {} <capability>`)", o.unapproved.join(", "), o.id);
                }
                notes_text(out, &o.notes);
            }
            return Ok(install_json(&o));
        }
        "uninstall" => ("uninstalled", store.uninstall(&mut reg, arg(0))?),
        "enable" => ("enabled", store.enable(&mut reg, arg(0))?),
        "disable" => ("disabled", store.disable(&mut reg, arg(0))?),
        "rollback" => {
            let c = match &a.to {
                Some(v) => store.rollback_to(&mut reg, arg(0), v)?,
                None => store.rollback(&mut reg, arg(0))?,
            };
            ("rolled back", c)
        }
        "approve" => ("approved", store.set_approval(&mut reg, arg(0), arg(1), true)?),
        "revoke" => ("revoked", store.set_approval(&mut reg, arg(0), arg(1), false)?),
        other => return Err(StoreError::Invalid(format!("unknown plugin command '{other}'"))),
    };
    let (verb, c) = change;
    if text {
        let what = match verb {
            "approved" | "revoked" => format!("{verb} {} on", a.positional[1]),
            v => v.to_string(),
        };
        change_text(out, &what, &c);
    }
    Ok(change_json(&c))
}

/// `plugin test`: the conformance suite on one package folder, in a
/// registry with the package loaders but no built-ins (ADR-0028).
fn conformance(a: &PluginArgs, out: &mut dyn Write, text: bool) -> i32 {
    let mut reg = Registry::new(Trust::default());
    let _ = bw_builtins::add_loaders(&mut reg);
    let mut opts = bw_conformance::ConformanceOptions::from_env();
    opts.bless |= a.bless;
    opts.samples_dir = a.samples.clone();
    let report = bw_conformance::run(&mut reg, Path::new(&a.positional[0]), &opts);
    let code = if report.is_pass() { EXIT_OK } else { EXIT_CONFORMANCE };
    if text {
        let _ = write!(out, "{}", report.to_text());
    } else {
        let doc = json!({ "tool": CLI_BINARY, "command": "plugin test", "exit_code": code, "ok": report.is_pass(), "result": report.to_json() });
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    }
    code
}

/// Run `plugin ...` (arguments after `plugin`). Returns the exit code.
pub fn run_plugin(args: Vec<String>, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let a = match parse_plugin_args(args) {
        Ok(a) => a,
        Err(m) => {
            let _ = writeln!(err, "error: {m}\n\n{}", plugin_usage());
            return EXIT_USAGE;
        }
    };
    if a.help {
        let _ = write!(out, "{}", plugin_usage());
        return EXIT_OK;
    }
    let text = a.report == ReportFormat::Text;
    if a.command == "test" {
        return conformance(&a, out, text);
    }
    let (code, mut doc) = match execute(&a, out, err, text) {
        Ok(v) => (EXIT_OK, json!({ "ok": true, "result": v })),
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            (exit_for(&e), json!({ "ok": false, "error": e.to_string() }))
        }
    };
    if !text {
        doc["tool"] = json!(CLI_BINARY);
        doc["command"] = json!(format!("plugin {}", a.command));
        doc["exit_code"] = json!(code);
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<PluginArgs, String> {
        parse_plugin_args(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn commands_parse_with_their_arguments() {
        let a = p(&["install", "x.rigplugin", "--approve", "read_files", "--approve-all", "--plugins-root", "r", "--report", "json"]).unwrap();
        assert_eq!(a.command, "install");
        assert_eq!(a.positional, ["x.rigplugin"]);
        assert_eq!(a.approve, ["read_files"]);
        assert!(a.approve_all);
        assert_eq!(a.root.as_deref(), Some(Path::new("r")));
        assert_eq!(a.report, ReportFormat::Json);
        assert_eq!(p(&["rollback", "a.b", "--to", "1.0.0"]).unwrap().to.as_deref(), Some("1.0.0"));
        assert_eq!(p(&["approve", "a.b", "read_files"]).unwrap().positional, ["a.b", "read_files"]);
        assert_eq!(p(&["list"]).unwrap().positional.len(), 0);
        assert!(p(&["--help"]).unwrap().help);
    }

    #[test]
    fn plugin_usage_errors() {
        assert!(p(&[]).unwrap_err().contains("needs a command"));
        assert!(p(&["frobnicate"]).unwrap_err().contains("unknown plugin command"));
        assert!(p(&["install"]).unwrap_err().contains("expects 1 argument"));
        assert!(p(&["pack", "only-one"]).unwrap_err().contains("expects 2 argument"));
        assert!(p(&["list", "extra"]).unwrap_err().contains("expects 0"));
        assert!(p(&["enable", "a.b", "--approve", "x"]).unwrap_err().contains("only apply to plugin install"));
        assert!(p(&["enable", "a.b", "--to", "1"]).unwrap_err().contains("only applies to plugin rollback"));
        assert!(p(&["list", "--plugins-root"]).unwrap_err().contains("needs a value"));
        assert!(p(&["list", "--bogus"]).unwrap_err().contains("unknown argument"));
        assert!(p(&["list", "--report", "xml"]).unwrap_err().contains("text or json"));
    }

    #[test]
    fn usage_documents_every_command_and_exit_code() {
        let u = plugin_usage();
        for (c, _, _) in COMMANDS {
            assert!(u.contains(&format!("plugin {c}")), "{c}");
        }
        assert!(u.contains("--plugins-root") && u.contains("8 the store refused"));
    }

    #[test]
    fn store_errors_map_to_exit_codes() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let root = std::env::temp_dir().join(format!("bw_cli_plugin_unit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let r = root.to_string_lossy().into_owned();
        let code = run_plugin(vec!["uninstall".into(), "test.none".into(), "--plugins-root".into(), r.clone()], &mut out, &mut err);
        assert_eq!(code, EXIT_STORE);
        assert!(String::from_utf8_lossy(&err).contains("is not installed"));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_plugin(vec!["list".into(), "--plugins-root".into(), r, "--report".into(), "json".into()], &mut out, &mut err);
        assert_eq!(code, EXIT_OK, "{}", String::from_utf8_lossy(&err));
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["result"]["plugins"], json!([]));
        assert!(!root.exists(), "list must not create the store");
        assert_eq!(exit_for(&StoreError::LoadFailed { id: "a.b".into(), message: "m".into(), recovery: "r".into() }), EXIT_PLUGIN_LOAD);
    }
}
