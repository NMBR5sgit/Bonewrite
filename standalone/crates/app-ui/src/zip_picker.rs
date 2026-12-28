//! "Open from archive" (ADR-0070): opening a `.zip` that holds more than
//! one model file (File → Open, a drop, the command line) lists them, with
//! the archive rule's choice preselected, and opens the one picked. One
//! model opens directly; none, or a refused archive, shows the report.

use crate::studio::Studio;
use bw_builtins::archive::{self, Limits, Listing};
use eframe::egui;
use std::path::{Path, PathBuf};

/// An archive waiting for the user's choice.
#[derive(Debug, Clone)]
pub struct ZipPick {
    pub path: PathBuf,
    pub listing: Listing,
    /// Index into `listing.candidates` (0 = the rule's choice).
    pub selected: usize,
}

impl ZipPick {
    pub fn entry(&self) -> Option<&str> {
        self.listing.candidates.get(self.selected).map(|c| c.entry.as_str())
    }
}

fn size(bytes: u64) -> String {
    if bytes < 1 << 20 { format!("{:.1} KiB", bytes as f64 / 1024.0) } else { format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20)) }
}

impl Studio {
    /// List the archive's models; with more than one, show the picker and
    /// return true (nothing opens yet). Otherwise return false: the caller
    /// opens it (the one model, or the error report).
    pub(crate) fn pick_from_archive(&mut self, path: &Path) -> bool {
        self.zip_pick = None;
        let listing = if path.is_dir() { bw_builtins::folder::list(&self.registry, path).ok() } else { archive::list(&self.registry, path, &Limits::default()).ok() };
        match listing {
            Some(l) if l.candidates.len() > 1 => {
                self.status = format!("{}: {} model files; choose one to open", path.display(), l.candidates.len());
                self.zip_pick = Some(ZipPick { path: path.to_path_buf(), listing: l, selected: 0 });
                true
            }
            _ => false,
        }
    }

    /// Open the picked model.
    pub fn open_picked(&mut self) -> bool {
        let Some(p) = self.zip_pick.take() else { return false };
        let entry = p.entry().map(str::to_string);
        self.open_entry(&p.path, entry.as_deref())
    }

    pub fn cancel_pick(&mut self) {
        if let Some(p) = self.zip_pick.take() {
            self.status = format!("Nothing opened from {}", p.path.display());
        }
    }

    pub fn zip_window(&mut self, ctx: &egui::Context) {
        let Some(pick) = &mut self.zip_pick else { return };
        let mut act = 0u8; // 1 open, 2 cancel
        let title = pick.path.file_name().map_or_else(|| pick.path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let heading = if pick.path.is_dir() { "Open from folder" } else { "Open from archive" };
        egui::Window::new(heading).collapsible(false).resizable(true).default_width(520.0).anchor(egui::Align2::CENTER_TOP, [0.0, 48.0]).show(ctx, |ui| {
            ui.label(format!("{title} holds {} model files. Choose the one to open:", pick.listing.candidates.len()));
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (i, c) in pick.listing.candidates.iter().enumerate() {
                    let tag = if i == 0 { "  (suggested)" } else { "" };
                    let r = ui.radio_value(&mut pick.selected, i, format!("{}  [{}, {}]{tag}", c.entry, c.format, size(c.size)));
                    if r.double_clicked() {
                        pick.selected = i;
                        act = 1;
                    }
                }
            });
            ui.label("Suggested: the richest rig format (glTF/GLB, VRM, FBX, Blender, ...), then the shallowest folder, then a file named scene.*. Textures and other files beside it are used by the model you open.");
            if !pick.listing.skipped.is_empty() {
                ui.label(format!("{} entries are skipped (listed in the fidelity report after opening).", pick.listing.skipped.len()));
            }
            ui.horizontal(|ui| {
                if ui.button("Open").clicked() {
                    act = 1;
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    act = 2;
                }
            });
        });
        match act {
            1 => {
                self.open_picked();
            }
            2 => self.cancel_pick(),
            _ => {}
        }
    }
}
