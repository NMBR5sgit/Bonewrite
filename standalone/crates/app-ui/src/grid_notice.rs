//! Place on grid in the Studio (ADR-0067): Edit → Place on grid / Place on
//! ground, and the off-grid notice. After an imported model opens clearly
//! off the grid (see `bw_core::placement::off_grid`), a non-blocking
//! window says so ("This model sits 150 m below the grid.") and offers
//! "Place on grid" or "Leave as is". Nothing moves without a click; the
//! move is one undo step and a real edit (saved and exported). Projects
//! are not offered it: they were saved where they are on purpose. The
//! offer can be turned off in Settings.

use crate::studio::Studio;
use bw_core::placement::{self, PlaceOptions};
use eframe::egui;
use std::path::Path;

impl Studio {
    /// Offer placement when the document just opened from `path` is an
    /// imported model sitting clearly off the grid.
    pub(crate) fn offer_place_on_grid(&mut self, path: &Path) {
        self.grid_notice = None;
        if !self.settings.offer_place_on_grid || crate::document::is_project(path) {
            return;
        }
        let bounds = placement::drawn_bounds(&self.doc.scene).placement();
        self.grid_notice = bounds.as_ref().and_then(placement::off_grid).map(|o| o.message());
    }

    /// Move the whole scene onto the grid (one undo step) and frame it.
    pub fn place_on_grid(&mut self, opts: PlaceOptions) {
        self.grid_notice = None;
        self.doc.end_edit();
        match placement::place_on_grid(&self.doc.scene, opts) {
            Ok(p) if p.is_noop() => self.status = "Already on the grid: nothing moved".into(),
            Ok(p) => {
                let d = p.offset;
                let moved = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                match self.doc.run(p.output.cmd) {
                    Ok(()) => {
                        self.doc.notes = p.output.notes;
                        self.pending_frame_all = true;
                        self.status = format!(
                            "Placed on grid: moved {} (x {:+.3}, y {:+.3}, z {:+.3} m; Ctrl+Z to undo)",
                            placement::fmt_distance(moved),
                            d[0],
                            d[1],
                            d[2]
                        );
                    }
                    Err(m) => self.status = format!("Place on grid failed: {m}"),
                }
            }
            Err(e) => self.status = format!("Place on grid failed: {}", e.message),
        }
    }

    /// "Leave as is": hide the notice; the model stays where it is.
    pub fn leave_off_grid(&mut self) {
        self.grid_notice = None;
    }

    pub fn grid_window(&mut self, ctx: &egui::Context) {
        let Some(message) = self.grid_notice.clone() else { return };
        let mut act = 0u8; // 1 place, 2 leave
        egui::Window::new("Off the grid").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_TOP, [0.0, 48.0]).show(ctx, |ui| {
            ui.label(message);
            ui.label("Place on grid moves the whole scene so it stands on the grid, centred. It is one undo step and is saved and exported.");
            ui.horizontal(|ui| {
                if ui.button("Place on grid").clicked() {
                    act = 1;
                }
                if ui.button("Leave as is").clicked() {
                    act = 2;
                }
            });
        });
        match act {
            1 => self.place_on_grid(PlaceOptions::default()),
            2 => self.leave_off_grid(),
            _ => {}
        }
    }
}
