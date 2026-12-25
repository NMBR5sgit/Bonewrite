//! M8 crash notice (ADR-0034): pending reports and an unclean previous
//! session show a non-blocking window with Open crash folder / Copy report /
//! Dismiss; dismissing acknowledges the reports. The crash dir is injected,
//! so the real user data dir is never touched.

use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use eframe::egui;
use std::path::Path;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_app_ui_{}_{name}", std::process::id()));
    // Process ids are reused: an earlier run's reports and marker must not
    // leak into this one.
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A crash report file as the panic hook would have written it.
fn write_report(dir: &Path, file: &str, message: &str) -> bw_crash::CrashReport {
    let r = bw_crash::CrashReport {
        product: "Bonewrite".into(),
        version: "0.0.1".into(),
        app: "bonewrite-studio".into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        thread: "main".into(),
        message: message.into(),
        location: "src/main.rs:1:1".into(),
        backtrace: "bt".into(),
        file: String::new(),
        unix_secs: 1_700_000_000,
        time_utc: bw_crash::format_utc(1_700_000_000),
    };
    std::fs::write(dir.join(file), serde_json::to_vec(&r).unwrap()).unwrap();
    r
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output
        .accesskit_update
        .as_ref()
        .expect("accesskit")
        .nodes
        .iter()
        .filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string))
        .collect()
}

#[test]
fn the_notice_renders_the_newest_report_and_dismisses_it() {
    let dir = tmp("crash_notice");
    let old = write_report(&dir, "crash-1-studio.json", "old boom");
    let new = write_report(&dir, "crash-2-studio.json", "new boom");
    let mut s = Studio::new(registry());
    s.enable_crash(&dir);
    assert_eq!(s.crash_reports.len(), 2, "both reports are pending");
    assert!(!s.crash_unclean, "a fresh marker is not unclean");

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    // The AccessKit tree is built over the first frames: run twice.
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let ls = labels(&out);
    assert!(ls.iter().any(|l| l == "Crash reports"), "{ls:?}");
    assert!(ls.iter().any(|l| l == "Open crash folder"), "{ls:?}");
    assert!(ls.iter().any(|l| l == "Copy report"), "{ls:?}");
    assert!(ls.iter().any(|l| l == "Dismiss"), "{ls:?}");
    assert!(ls.iter().any(|l| l.contains(&new.message)), "the newest report is shown: {ls:?}");
    assert!(!ls.iter().any(|l| l.contains(&old.message)), "only the newest report is shown");

    // Dismiss: acknowledged on disk, notice gone.
    s.dismiss_crash();
    assert!(s.crash_reports.is_empty() && s.crash_dismissed);
    assert!(dir.join("acknowledged").join("crash-2-studio.json").is_file());
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    assert!(!labels(&out).iter().any(|l| l == "Crash reports"), "the notice is dismissed");
}

#[test]
fn a_leftover_marker_reports_the_previous_session_as_unclean() {
    let dir = tmp("crash_unclean");
    let mut s1 = Studio::new(registry());
    s1.enable_crash(&dir);
    assert!(!s1.crash_unclean);
    // The session marker survives only until a clean exit; leaking the
    // Studio (instead of dropping it) simulates a kill.
    std::mem::forget(s1);
    let mut s2 = Studio::new(registry());
    s2.enable_crash(&dir);
    assert!(s2.crash_unclean, "the leftover marker means an unclean exit");
    assert!(s2.crash_reports.is_empty());

    // With a report and the marker, the notice says both.
    write_report(&dir, "crash-3-studio.json", "killed run");
    let mut s3 = Studio::new(registry());
    s3.enable_crash(&dir);
    assert!(s3.crash_unclean && s3.crash_reports.len() == 1);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s3, &ctx, vec![]);
    let out = run_ui(&mut s3, &ctx, vec![]);
    let ls = labels(&out);
    assert!(ls.iter().any(|l| l.contains("did not exit cleanly")), "{ls:?}");
    assert!(ls.iter().any(|l| l.contains("killed run")), "{ls:?}");
}