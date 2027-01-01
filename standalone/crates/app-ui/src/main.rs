//! `bonewrite-studio [FILE]`: opens the Studio window, optionally loading a
//! project or importable asset.

use bw_app_ui::{Studio, StudioApp};
use bw_core::naming::PRODUCT;
use bw_plugin_host::Trust;
use std::path::PathBuf;

fn main() -> std::process::ExitCode {
    let file = std::env::args_os().nth(1).map(PathBuf::from);
    let data = bw_platform::user_data_dir();
    // Built-ins first; then the per-user plugin store `<user data>/plugins`
    // (enabled packages with the approvals the user gave).
    let (registry, failed) = bw_builtins::registry(Trust::default(), &[] as &[PathBuf]);
    let mut studio = Studio::new(registry);
    studio.plugin_failures = failed;
    if let Some(root) = data.as_ref().map(|d| d.join("plugins")) {
        studio.plugin_dirs = vec![root.clone()];
        studio.attach_plugin_store(&root);
    }
    for (p, e) in &studio.plugin_failures {
        eprintln!("plugin load failed: {}: {e}", p.display());
    }
    if let Some(d) = &data {
        studio.enable_layout_file(&d.join("layout.json"));
        // Theme, palette, UI scale, reduced motion (ADR-0037).
        studio.enable_settings_file(&d.join(bw_app_ui::settings::SETTINGS_FILE));
        // User templates: Save as template, Workflows > Templates (ADR-0073).
        studio.enable_user_templates(&d.join(bw_templates::USER_TEMPLATE_DIR));
        // Motion library: the Retarget panel keeps loaded motions here (ADR-0084).
        studio.enable_motion_library(&d.join(bw_app_ui::motion_library::MOTION_LIBRARY_DIR));
    }
    match data {
        Some(d) => studio.enable_recovery(&d.join("recovery")),
        None => eprintln!("no user data directory: autosave and crash recovery are disabled"),
    }
    // Install the panic hook before the window opens: a panic while starting
    // up still lands a report.
    if let Some(crash) = bw_platform::crash_dir() {
        bw_crash::install(bw_core::naming::GUI_BINARY, env!("CARGO_PKG_VERSION"), &crash);
        studio.enable_crash(&crash);
    }
    if let Some(f) = &file
        && !studio.open_path(f)
    {
        eprintln!("{}", studio.status);
    }
    let mut viewport = eframe::egui::ViewportBuilder::default().with_inner_size([1280.0, 800.0]).with_title(format!("{PRODUCT} Studio"));
    // The branding icon; `window_icon` already warned if the PNG is bad, so
    // a failure just means no icon (never panic at start-up).
    if let Some(icon) = bw_app_ui::window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    match eframe::run_native(&format!("{PRODUCT} Studio"), options, Box::new(|_cc| Ok(Box::new(StudioApp { studio })))) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{PRODUCT} Studio failed to start: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
