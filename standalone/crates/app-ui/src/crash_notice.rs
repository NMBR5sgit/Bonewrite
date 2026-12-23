//! Crash-report notice (ADR-0034): a non-blocking window shown at start-up
//! when previous runs left crash reports behind or did not exit cleanly.
//! "Open crash folder" opens `<user data>/crashes`, "Copy report" puts the
//! newest report on the clipboard, "Dismiss" acknowledges the reports (they
//! move to `acknowledged/`) and hides the notice.

use crate::studio::Studio;
use bw_core::naming::PRODUCT;
use eframe::egui;

impl Studio {
    /// Acknowledge every pending crash report and hide the notice.
    pub fn dismiss_crash(&mut self) {
        let Some(dir) = self.crash_dir.clone() else { return };
        let mut failed = None;
        for r in &self.crash_reports {
            if let Err(e) = bw_crash::acknowledge(&dir, r) {
                failed.get_or_insert(format!("Crash report dismiss failed: {e}"));
            }
        }
        if let Some(m) = failed {
            self.status = m;
            return;
        }
        self.crash_reports.clear();
        self.crash_unclean = false;
        self.crash_dismissed = true;
    }

    pub fn crash_window(&mut self, ctx: &egui::Context) {
        if self.crash_dismissed || (self.crash_reports.is_empty() && !self.crash_unclean) {
            return;
        }
        let dir = self.crash_dir.clone();
        let mut text = String::new();
        let mut act = 0u8; // 1 open folder, 2 copy, 3 dismiss
        egui::Window::new("Crash reports")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if self.crash_unclean {
                    ui.label(format!("{PRODUCT} did not exit cleanly the last time (killed or aborted; no panic report was written)."));
                }
                if let Some(r) = self.crash_reports.last() {
                    ui.label(format!("{} panicked ({} {}):", r.time_utc, r.app, r.version));
                    ui.label(format!("message: {}", r.message));
                    ui.label(format!("at {}", r.location));
                    text = crash_text(r);
                }
                ui.horizontal(|ui| {
                    if ui.button("Open crash folder").clicked() {
                        act = 1;
                    }
                    if ui.button("Copy report").clicked() {
                        act = 2;
                    }
                    if ui.button("Dismiss").clicked() {
                        act = 3;
                    }
                });
            });
        match act {
            1 => {
                if let Some(d) = dir
                    && let Err(e) = bw_platform::open_folder(&d)
                {
                    self.status = format!("Open crash folder failed: {e}");
                }
            }
            2 => ctx.copy_text(text),
            3 => self.dismiss_crash(),
            _ => {}
        }
    }
}

/// The clipboard text for one report: the same fields the JSON holds.
fn crash_text(r: &bw_crash::CrashReport) -> String {
    format!(
        "{} {} {}\napp: {}\nos: {} {}\nthread: {}\nmessage: {}\nat {}\nbacktrace:\n{}",
        r.product,
        r.version,
        r.time_utc,
        r.app,
        r.os,
        r.arch,
        r.thread,
        r.message,
        r.location,
        r.backtrace
    )
}