//! M10 (ADR-0039): the start-up recovery window also lists leftover sessions
//! whose autosave is damaged, with the reason, and deletes one only when
//! asked; recoverable sessions show their warnings.

use crate::recovery::SessionMeta;
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use bw_ir::IrScene;
use eframe::egui;
use std::path::{Path, PathBuf};

fn root(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_m10_recovery_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn session(root: &Path, name: &str, autosave: Option<&[u8]>, meta: &[u8]) -> PathBuf {
    let d = root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    match autosave {
        Some(bytes) => std::fs::write(d.join("autosave.bonewrite"), bytes).unwrap(),
        None => bw_project::save(&IrScene::default(), &d.join("autosave.bonewrite")).unwrap(),
    }
    std::fs::write(d.join("session.json"), meta).unwrap();
    d
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    let update = out.platform_output.accesskit_update.as_ref().expect("accesskit");
    update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

#[test]
fn damaged_sessions_are_listed_with_their_reason_and_deleted_only_on_request() {
    let r = root("window");
    let meta = serde_json::to_vec(&SessionMeta { title: "healthy doc".into(), saved_at: 1_700_000_000, ..SessionMeta::default() }).unwrap();
    session(&r, "good", None, &meta);
    session(&r, "bad_meta", None, b"{ not json");
    let broken = session(&r, "broken", Some(b"definitely not a zip"), &meta);

    let mut s = Studio::new(registry());
    s.enable_recovery(&r);
    assert_eq!(s.recoverable.len(), 2, "{:?}", s.recoverable);
    assert_eq!(s.recovery_broken.len(), 1, "{:?}", s.recovery_broken);
    assert!(s.recoverable.iter().any(|x| !x.warnings.is_empty()), "the damaged session.json is a warning");

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    let l = labels(&run_ui(&mut s, &ctx, vec![]));
    assert!(l.iter().any(|x| x.contains("cannot be recovered")), "{l:?}");
    assert!(l.iter().any(|x| x == &s.recovery_broken[0].reason), "reason shown: {l:?}");
    assert!(l.iter().any(|x| x == "Delete") && l.iter().any(|x| x == "Open folder"), "{l:?}");
    assert!(l.iter().any(|x| x.contains("session.json")), "warning shown: {l:?}");
    assert!(broken.join("autosave.bonewrite").exists(), "nothing deleted by showing it");

    // Deleting is the user's explicit choice (the button's action).
    let b = s.recovery_broken[0].clone();
    b.discard().unwrap();
    assert!(!broken.exists());
    drop(s);
    let _ = std::fs::remove_dir_all(&r);
}
