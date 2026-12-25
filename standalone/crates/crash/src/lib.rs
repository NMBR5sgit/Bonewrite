//! Local crash reports for the Bonewrite binaries (ADR-0034, spec
//! "Telemetry: None by default; opt-in anonymous crash reports only").
//!
//! [`install`] sets a panic hook that writes one JSON report per panic into
//! a crash directory (`<user data>/crashes`) and then chains the previous
//! hook, so the usual stderr output still appears. [`pending`] lists the
//! reports that have not been acknowledged, [`acknowledge`] moves one to
//! `acknowledged/`, and at most [`MAX_REPORTS`] are kept. [`Session`] marks
//! a running process so an unclean exit (kill, abort — anything without a
//! panic) is noticed at the next start.
//!
//! Reports are anonymous: product, version, app, OS, arch, thread, panic
//! message, location, backtrace and a UTC timestamp. No user names, user
//! file paths (the home directory is replaced with `~`), hostnames or
//! environment variables. There is no network code at all; an opt-in upload
//! would need an endpoint and is out of scope (ADR-0034).

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// At most this many reports are kept in the crash directory; the oldest
/// beyond it are deleted.
pub const MAX_REPORTS: usize = 20;

/// One panic. Serialized as `<dir>/crash-<unix nanos>-<app>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrashReport {
    pub product: String,
    pub version: String,
    /// The binary that panicked (`bonewrite`, `bonewrite-studio`, …).
    pub app: String,
    pub os: String,
    pub arch: String,
    pub thread: String,
    pub message: String,
    /// `file:line:col`, home directory replaced with `~`.
    pub location: String,
    /// `std::backtrace::Backtrace`, home directory replaced with `~`.
    pub backtrace: String,
    /// File name in the crash directory; set by [`pending`], empty for a
    /// report that was just written.
    pub file: String,
    pub unix_secs: u64,
    /// `YYYY-MM-DD HH:MM:SS UTC`.
    pub time_utc: String,
}

/// The hook [`install`] replaced. Dropping it changes nothing; call
/// [`Installed::restore`] to put the previous hook back (tests).
pub struct Installed {
    // Shared with the installed hook; `restore` takes the hook out first
    // (dropping its reference), then unwraps the previous hook.
    chain: std::sync::Arc<Chain>,
}

struct Chain {
    prev: Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync>,
}

impl Chain {
    fn call(&self, info: &std::panic::PanicHookInfo<'_>) {
        (self.prev)(info);
    }
}

impl Installed {
    /// Restore the panic hook that was in place before [`install`].
    ///
    /// Call it while this crate's hook is the current one (tests install
    /// and restore in pairs). The current hook is taken out and dropped,
    /// which releases its share of the chain; if something else still
    /// shares it, the previous hook keeps running behind a forwarding hook
    /// instead of being lost.
    pub fn restore(self) {
        drop(std::panic::take_hook());
        match std::sync::Arc::try_unwrap(self.chain) {
            Ok(chain) => std::panic::set_hook(chain.prev),
            Err(chain) => std::panic::set_hook(Box::new(move |info| chain.call(info))),
        }
    }
}

/// Install the panic hook: on a panic it writes an anonymous JSON report to
/// `dir`, prints the report path to stderr, then calls the previous hook
/// (the default hook prints the panic message). `app` names the binary,
/// `version` the product version.
pub fn install(app: &str, version: &str, dir: &Path) -> Installed {
    let chain = std::sync::Arc::new(Chain { prev: std::panic::take_hook() });
    let hook_chain = std::sync::Arc::clone(&chain);
    let (app, version, dir) = (app.to_string(), version.to_string(), dir.to_path_buf());
    std::panic::set_hook(Box::new(move |info| {
        let report = build(&app, &version, info);
        if let Some(path) = write(&dir, &report) {
            eprintln!("crash report written to {}", path.display());
        }
        hook_chain.call(info);
    }));
    Installed { chain }
}

fn build(app: &str, version: &str, info: &std::panic::PanicHookInfo<'_>) -> CrashReport {
    let secs = now_secs();
    let message = info
        .payload_as_str()
        .map(str::to_string)
        .unwrap_or_else(|| "<non-string panic payload>".to_string());
    let location = info.location().map_or_else(String::new, |l| strip_home(&format!("{}:{}:{}", l.file(), l.line(), l.column()), home_dir()));
    let backtrace = strip_home(&std::backtrace::Backtrace::force_capture().to_string(), home_dir());
    CrashReport {
        product: bw_core::naming::PRODUCT.to_string(),
        version: version.to_string(),
        app: app.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        thread: std::thread::current().name().unwrap_or("main").to_string(),
        message,
        location,
        backtrace,
        file: String::new(),
        unix_secs: secs,
        time_utc: format_utc(secs),
    }
}

/// Write the report and prune the directory; returns the file written.
fn write(dir: &Path, report: &CrashReport) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let name = format!("crash-{nanos}-{}.json", report.app);
    let path = dir.join(&name);
    std::fs::write(&path, serde_json::to_vec_pretty(report).ok()?).ok()?;
    prune(dir);
    Some(path)
}

/// The home directory whose prefix is stripped from reports (anonymous).
fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME");
    home.filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Replace every occurrence of the home directory with `~`.
fn strip_home(s: &str, home: Option<PathBuf>) -> String {
    match home.filter(|h| !h.as_os_str().is_empty()) {
        Some(h) => s.replace(h.to_string_lossy().as_ref(), "~"),
        None => s.to_string(),
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `YYYY-MM-DD HH:MM:SS UTC` for a Unix time (proleptic Gregorian, Howard
/// Hinnant's civil_from_days).
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The report files of `dir`, oldest first, newest last; the directory is
/// pruned to [`MAX_REPORTS`] first. Corrupt files are left in place and not
/// reported.
pub fn pending(dir: &Path) -> Vec<CrashReport> {
    prune(dir);
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in entries.filter_map(|e| e.ok()) {
        let path = e.path();
        if !path.is_file() || !is_report(&path) {
            continue;
        }
        let Some(bytes) = std::fs::read(&path).ok() else { continue };
        let Ok(mut r) = serde_json::from_slice::<CrashReport>(&bytes) else { continue };
        r.file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        out.push(r);
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    out
}

/// Move an acknowledged report to `<dir>/acknowledged/`.
pub fn acknowledge(dir: &Path, report: &CrashReport) -> io::Result<()> {
    if report.file.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the report has no file name (it was not loaded with `pending`)"));
    }
    let ack = dir.join("acknowledged");
    std::fs::create_dir_all(&ack)?;
    std::fs::rename(dir.join(&report.file), ack.join(&report.file))
}

/// Keep at most [`MAX_REPORTS`] reports, deleting the oldest.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<String> = entries.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file() && is_report(p)).filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
    if names.len() <= MAX_REPORTS {
        return;
    }
    names.sort();
    for old in &names[..names.len() - MAX_REPORTS] {
        let _ = std::fs::remove_file(dir.join(old));
    }
}

fn is_report(p: &Path) -> bool {
    p.file_name().is_some_and(|n| {
        let n = n.to_string_lossy();
        n.starts_with("crash-") && n.ends_with(".json")
    })
}

/// A running session, for noticing unclean exits that wrote no panic report
/// (kill, abort). The marker is removed on a clean drop ([`Session::end`]
/// does the same explicitly).
///
/// Limitation (no process-liveness check, ADR-0034): a marker from another
/// pid found at [`Session::start`] counts as an unclean previous session.
/// Two instances started at the same time therefore each see the other's
/// marker and report the previous session as unclean at startup.
pub struct Session {
    marker: PathBuf,
}

impl Session {
    /// Start a session under `dir`: returns the session and whether a
    /// previous one left its marker behind (did not exit cleanly). Older
    /// markers are removed; this process's marker is written.
    pub fn start(dir: &Path) -> io::Result<(Self, bool)> {
        std::fs::create_dir_all(dir)?;
        let mut unclean = false;
        for e in std::fs::read_dir(dir)?.filter_map(|e| e.ok()) {
            let path = e.path();
            if path.is_file() && is_marker(&path) {
                unclean = true;
                let _ = std::fs::remove_file(path);
            }
        }
        let marker = dir.join(format!("session-{}.marker", std::process::id()));
        std::fs::write(&marker, format!("{}\n", std::process::id()))?;
        Ok((Self { marker }, unclean))
    }

    /// Clean exit: remove the marker. Drop removes it too.
    pub fn end(self) {
        let _ = std::fs::remove_file(&self.marker);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.marker);
    }
}

fn is_marker(p: &Path) -> bool {
    p.file_name().is_some_and(|n| {
        let n = n.to_string_lossy();
        n.starts_with("session-") && n.ends_with(".marker")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Panic hooks are global in the test process: serialize the hook tests.
    static HOOK_LOCK: Mutex<()> = Mutex::new(());

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bw_crash_{}_{name}", std::process::id()));
        // Process ids are reused: an earlier run's reports must not leak in.
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn report(app: &str, file: &str) -> CrashReport {
        CrashReport {
            product: bw_core::naming::PRODUCT.into(),
            version: "0.0.1".into(),
            app: app.into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            thread: "main".into(),
            message: format!("boom in {app}"),
            location: "src/main.rs:1:1".into(),
            backtrace: "bt".into(),
            file: file.into(),
            unix_secs: 1_700_000_000,
            time_utc: format_utc(1_700_000_000),
        }
    }

    #[test]
    fn civil_from_days_formats_utc() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(1_000_000_000), "2001-09-09 01:46:40 UTC");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(format_utc(2_147_483_647), "2038-01-19 03:14:07 UTC");
    }

    #[test]
    fn strip_home_replaces_every_occurrence() {
        let home = PathBuf::from("/home/tester");
        assert_eq!(strip_home("/home/tester/x /home/tester/y", Some(home.clone())), "~/x ~/y");
        assert_eq!(strip_home("no home here", Some(home)), "no home here");
        assert_eq!(strip_home("kept as is", None), "kept as is");
    }

    #[test]
    fn a_panic_writes_an_anonymous_report_and_chains_the_hook() {
        let _g = HOOK_LOCK.lock().unwrap();
        let dir = tmp("hook");
        let installed = install("test-app", "9.9.9", &dir);
        // The panic happens in a spawned thread so `catch_unwind` here sees
        // the joined result; the hook runs inside the thread.
        let joined = std::thread::spawn(|| panic!("boom in thread"));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || joined.join()));
        assert!(matches!(r, Ok(Err(_))), "the thread panicked: {r:?}");
        installed.restore();

        let reports = pending(&dir);
        assert_eq!(reports.len(), 1, "{:?}", reports);
        let rep = &reports[0];
        assert_eq!(rep.product, bw_core::naming::PRODUCT);
        assert_eq!(rep.version, "9.9.9");
        assert_eq!(rep.app, "test-app");
        assert_eq!(rep.message, "boom in thread");
        assert_eq!(rep.thread, "main", "an unnamed spawned thread");
        assert!(!rep.os.is_empty() && !rep.arch.is_empty());
        assert!(rep.location.contains("crash"), "location points at this crate: {}", rep.location);
        assert!(!rep.backtrace.is_empty());
        assert!(rep.time_utc.ends_with("UTC"));
        assert!(!rep.file.is_empty());
        // Anonymous: the home directory is replaced, not spelled out.
        if let Some(home) = home_dir() {
            assert!(!rep.location.contains(home.to_string_lossy().as_ref()), "home leaked: {}", rep.location);
            assert!(!rep.backtrace.contains(home.to_string_lossy().as_ref()));
        }
    }

    #[test]
    fn pending_lists_oldest_first_and_acknowledge_moves_the_file() {
        let dir = tmp("pending");
        for (i, name) in ["crash-2-app.json", "crash-1-app.json"].iter().enumerate() {
            let mut r = report("app", name);
            r.message = format!("m{i}");
            std::fs::write(dir.join(name), serde_json::to_vec(&r).unwrap()).unwrap();
        }
        let reports = pending(&dir);
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].message, "m1", "crash-1 sorts first");
        assert_eq!(reports[1].file, "crash-2-app.json");

        acknowledge(&dir, &reports[0]).unwrap();
        assert!(dir.join("acknowledged").join("crash-1-app.json").is_file());
        assert_eq!(pending(&dir).len(), 1);
        // A report that was not loaded with `pending` cannot be acknowledged.
        assert!(acknowledge(&dir, &report("app", "")).is_err());
    }

    #[test]
    fn retention_keeps_the_newest_reports() {
        let _g = HOOK_LOCK.lock().unwrap(); // installs a hook: serialize
        let dir = tmp("retain");
        let base = 1_700_000_000_000_000_000u64;
        for i in 0..(MAX_REPORTS as u64 + 5) {
            let name = format!("crash-{:020}-app.json", base + i);
            std::fs::write(dir.join(&name), serde_json::to_vec(&report("app", &name)).unwrap()).unwrap();
        }
        let reports = pending(&dir);
        assert_eq!(reports.len(), MAX_REPORTS);
        assert!(reports.iter().all(|r| !r.file.contains(&format!("{:020}", base))), "the oldest was pruned");
        // Writing one more report (the hook path) pushes the oldest out.
        let installed = install("app", "0", &dir);
        let joined = std::thread::spawn(|| panic!("prune me"));
        let j = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || joined.join())).unwrap();
        assert!(j.is_err());
        installed.restore();
        let reports = pending(&dir);
        assert_eq!(reports.len(), MAX_REPORTS, "the new report pushed the oldest out");
        assert!(reports.last().unwrap().message.contains("prune me"));
        assert!(!reports[0].file.contains(&format!("{:020}", base + 5)), "base+5 was pushed out by the new report");
    }

    #[test]
    fn session_markers_notice_unclean_exits() {
        let dir = tmp("session");
        // First start: no marker, clean.
        let (s1, unclean) = Session::start(&dir).unwrap();
        assert!(!unclean);
        // A killed process leaves the marker behind (simulated by leaking
        // the session instead of dropping it).
        std::mem::forget(s1);
        let (_s2, unclean) = Session::start(&dir).unwrap();
        assert!(unclean, "a leftover marker means the previous session died");
        // Two at once: the second sees the first's marker (documented limit).
        let s2 = Session::start(&dir).unwrap().0;
        let (s3, unclean) = Session::start(&dir).unwrap();
        assert!(unclean);
        // Dropping removes the marker; `end` does the same on a clean exit.
        drop(s3);
        s2.end();
        assert!(!dir.join(format!("session-{}.marker", std::process::id())).exists());
    }
}