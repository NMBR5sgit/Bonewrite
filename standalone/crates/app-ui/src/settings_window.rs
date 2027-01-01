//! The Settings window (spec §6.6.6, ADR-0037): theme, heatmap palette,
//! UI scale and reduced motion. Every control is keyboard-reachable (Tab,
//! Space/Enter, arrow keys on the slider) and carries an accessible name
//! that includes its group ("Theme: Dark"). Opened from View → Settings…
//! or Ctrl+, ; Esc or Close hides it. Changes apply at once and are saved.

use crate::settings::{self, HeatPalette, Settings, Theme};
use crate::studio::Studio;
use eframe::egui;

impl Studio {
    pub fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut s = self.settings.clone();
        let mut close = false;
        egui::Window::new("Settings").collapsible(false).resizable(false).show(ctx, |ui| {
            egui::Grid::new("settings-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label("Theme");
                ui.horizontal(|ui| {
                    for t in Theme::ALL {
                        let r = ui.radio_value(&mut s.theme, t, t.label());
                        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, s.theme == t, format!("Theme: {}", t.label())));
                    }
                });
                ui.end_row();

                ui.label("Heatmap palette");
                ui.vertical(|ui| {
                    for p in HeatPalette::ALL {
                        let r = ui.radio_value(&mut s.palette, p, p.label());
                        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, s.palette == p, format!("Heatmap palette: {}", p.label())));
                    }
                    ramp_preview(ui, s.palette);
                });
                ui.end_row();

                ui.label("UI scale");
                // While dragging, the zoom is not applied: rescaling the UI
                // under the pointer would move the slider away from it.
                let mut scale = self.scale_draft.unwrap_or(s.ui_scale);
                let r = ui.add(egui::Slider::new(&mut scale, settings::MIN_UI_SCALE..=settings::MAX_UI_SCALE).step_by(0.05).suffix("×").text("UI scale"));
                if r.dragged() {
                    self.scale_draft = Some(scale);
                } else if let Some(d) = self.scale_draft.take() {
                    s.ui_scale = d;
                } else if r.changed() {
                    s.ui_scale = scale; // keyboard (arrow keys) or typed value
                }
                ui.end_row();

                ui.label("Motion");
                ui.checkbox(&mut s.reduce_motion, "Reduce motion (no animations)");
                ui.end_row();

                ui.label("Viewport");
                ui.checkbox(&mut s.show_textures, "Textures (off: material colours only)");
                ui.end_row();

                ui.label("Import");
                ui.checkbox(&mut s.offer_place_on_grid, "Offer to place imported models on the grid")
                    .on_hover_text("After opening a model that sits clearly off the grid, ask whether to move it there (it never moves by itself)");
                ui.end_row();

                ui.label("Gizmo snap");
                ui.horizontal(|ui| {
                    let fields = [
                        (&mut s.gizmo_snap_distance, "", 0.01, "distance", "Move step in scene units (Ctrl+drag and Alt+arrow nudge)"),
                        (&mut s.gizmo_snap_degrees, "°", 0.5, "angle", "Rotate step in degrees"),
                        (&mut s.gizmo_snap_scale, "", 0.01, "scale", "Scale step as a factor"),
                    ];
                    for (v, suffix, speed, name, tip) in fields {
                        let r = ui.add(egui::DragValue::new(v).speed(speed).range(settings::GIZMO_STEP_RANGE).suffix(suffix).max_decimals(4)).on_hover_text(tip);
                        let value = *v;
                        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, format!("Gizmo snap {name}: {value}")));
                    }
                });
                ui.end_row();
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Reset to defaults").clicked() {
                    // The help startup choice is not an appearance setting.
                    s = Settings { show_getting_started: s.show_getting_started, ..Settings::default() };
                    self.scale_draft = None;
                }
                if ui.button("Close").on_hover_text("Esc").clicked() {
                    close = true;
                }
            });
            ui.label("Changes apply immediately and are saved.");
        });
        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_settings = false;
            self.scale_draft = None;
        }
        if s != self.settings {
            self.set_settings(s);
        }
    }
}

/// A strip of swatches with an accessible name, so the palette is
/// described in words as well as colour (spec §6.6.6).
fn ramp_preview(ui: &mut egui::Ui, palette: HeatPalette) {
    const N: usize = 16;
    let (rect, r) = ui.allocate_exact_size(egui::vec2(N as f32 * 12.0, 14.0), egui::Sense::hover());
    let w = rect.width() / N as f32;
    for i in 0..N {
        let c = settings::heat_color(palette, i as f32 / (N - 1) as f32);
        let x0 = rect.left() + i as f32 * w;
        let cell = egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x0 + w, rect.bottom()));
        ui.painter().rect_filled(cell, 0.0, egui::Rgba::from_rgb(c[0], c[1], c[2]));
    }
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, format!("Heatmap ramp preview, {}: weight 0 on the left, 1 on the right", palette.label())));
}
