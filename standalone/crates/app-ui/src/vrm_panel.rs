//! VRM panel: edits the VRM 1.0 meta stored in `vrm:VRMC_vrm` (ADR-0054)
//! and shows what a `.vrm` export still needs. Text fields apply on Enter or
//! focus loss, combo boxes and checkboxes at once; each change is one undo
//! step (see `document_vrm`). Bonewrite never fills in names or licence
//! terms: the licence suggestion is only applied when its button is pressed.

use super::Studio;
use crate::document_vrm::{self as vrm, META_BOOLS, META_ENUMS};
use eframe::egui;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Text being typed, by meta field, until the field loses focus.
#[derive(Default)]
pub struct VrmUi {
    pub(crate) buffers: HashMap<&'static str, String>,
}

/// A change the user committed this frame.
type Change = (&'static str, Option<Value>);

fn text_of(meta: &Map<String, Value>, field: &str) -> String {
    meta.get(field).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn lines_of(meta: &Map<String, Value>, field: &str) -> String {
    let items: Vec<&str> = meta.get(field).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    items.join("\n")
}

/// A trimmed single string; empty removes the field.
fn string_value(text: &str) -> Option<Value> {
    let t = text.trim();
    (!t.is_empty()).then(|| Value::String(t.to_string()))
}

/// One entry per non-empty line; no entries removes the field.
fn list_value(text: &str) -> Option<Value> {
    let items: Vec<Value> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| Value::String(l.to_string())).collect();
    (!items.is_empty()).then_some(Value::Array(items))
}

impl VrmUi {
    /// A labelled text field. Returns the text once it is committed (Enter
    /// or focus loss) and differs from `current`.
    fn text_field(&mut self, ui: &mut egui::Ui, field: &'static str, label: &str, multiline: bool, current: &str) -> Option<String> {
        let mut text = self.buffers.get(field).cloned().unwrap_or_else(|| current.to_string());
        ui.label(label);
        let r = if multiline {
            ui.add(egui::TextEdit::multiline(&mut text).desired_rows(3).desired_width(f32::INFINITY))
        } else {
            ui.add(egui::TextEdit::singleline(&mut text).desired_width(f32::INFINITY))
        };
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, label));
        if r.lost_focus() {
            self.buffers.remove(field);
            return (text != current).then_some(text);
        }
        if r.changed() {
            self.buffers.insert(field, text);
        } else if !r.has_focus() {
            self.buffers.remove(field);
        }
        None
    }
}

impl Studio {
    pub(crate) fn vrm_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("VRM");
        ui.small("Meta for .vrm export (VRM 1.0). Bonewrite never guesses names or licence terms: you enter them here.");
        let meta = vrm::meta_of(&self.doc.scene);
        let mut changes: Vec<Change> = Vec::new();

        if vrm::has_legacy_vrm(&self.doc.scene) && meta.is_empty() {
            self.legacy_notice(ui);
        }

        egui::CollapsingHeader::new("Required meta").default_open(true).show(ui, |ui| {
            let name = self.vrm.text_field(ui, "name", "Name", false, &text_of(&meta, "name"));
            changes.extend(name.map(|t| ("name", string_value(&t))));
            let authors = self.vrm.text_field(ui, "authors", "Authors (one per line)", true, &lines_of(&meta, "authors"));
            changes.extend(authors.map(|t| ("authors", list_value(&t))));
            let url = self.vrm.text_field(ui, "licenseUrl", "Licence URL", false, &text_of(&meta, "licenseUrl"));
            changes.extend(url.map(|t| ("licenseUrl", string_value(&t))));
            let button = ui.button("Use VRM Public License 1.0").on_hover_text(format!("Fills the licence URL with {}. Nothing is filled in until you press this.", vrm::VRM_PUBLIC_LICENSE_1_0));
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Use VRM Public License 1.0"));
            if button.clicked() {
                self.vrm.buffers.remove("licenseUrl");
                changes.push(("licenseUrl", Some(Value::String(vrm::VRM_PUBLIC_LICENSE_1_0.into()))));
            }
        });

        egui::CollapsingHeader::new("Other meta").default_open(true).show(ui, |ui| {
            for (field, label) in [("version", "Version"), ("copyrightInformation", "Copyright"), ("contactInformation", "Contact"), ("otherLicenseUrl", "Other licence URL"), ("thirdPartyLicenses", "Third-party licences")] {
                let new = self.vrm.text_field(ui, field, label, false, &text_of(&meta, field));
                changes.extend(new.map(|t| (field, string_value(&t))));
            }
            let refs = self.vrm.text_field(ui, "references", "References (one per line)", true, &lines_of(&meta, "references"));
            changes.extend(refs.map(|t| ("references", list_value(&t))));
        });

        egui::CollapsingHeader::new("Licence terms").default_open(true).show(ui, |ui| {
            ui.small("A choice left as \"Not set\" uses the VRM 1.0 default shown.");
            for e in &META_ENUMS {
                let current = meta.get(e.field).and_then(Value::as_str);
                let unset = format!("Not set (default: {})", e.default);
                let mut pick = current.map(str::to_string);
                egui::ComboBox::from_label(e.label).selected_text(current.map_or(unset.clone(), str::to_string)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut pick, None, unset);
                    for v in e.values {
                        ui.selectable_value(&mut pick, Some((*v).to_string()), *v);
                    }
                });
                if pick.as_deref() != current {
                    changes.push((e.field, pick.map(Value::String)));
                }
            }
            for b in &META_BOOLS {
                let mut on = meta.get(b.field).and_then(Value::as_bool).unwrap_or(false);
                if ui.checkbox(&mut on, format!("{} (default: no)", b.label)).changed() {
                    changes.push((b.field, Some(Value::Bool(on))));
                }
            }
        });

        egui::CollapsingHeader::new("Export readiness").default_open(true).show(ui, |ui| self.vrm_readiness(ui, &meta));

        for (field, value) in changes {
            match self.doc.set_vrm_meta_field(field, value) {
                Ok(true) => self.status = format!("VRM meta: {field} changed (one undo step)"),
                Ok(false) => {}
                Err(e) => self.edit(Err(e)),
            }
        }
    }

    /// The 0.x licence is shown for reference only: its terms do not map
    /// onto the 1.0 fields, so nothing is converted.
    fn legacy_notice(&self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong("This model has VRM 0.x meta");
            ui.label("The 0.x licence cannot be converted to VRM 1.0 automatically. Read it below and fill in the VRM 1.0 fields yourself.");
            if let Some(old) = vrm::legacy_meta_of(&self.doc.scene) {
                egui::CollapsingHeader::new("VRM 0.x meta (read only)").default_open(true).show(ui, |ui| {
                    for (k, v) in old.iter().filter(|(_, v)| !v.is_object() && !v.is_array()) {
                        let shown = match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        let text = format!("{k}: {shown}");
                        let r = ui.label(&text);
                        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
                    }
                });
            }
        });
    }

    fn vrm_readiness(&self, ui: &mut egui::Ui, meta: &Map<String, Value>) {
        let warn = ui.visuals().warn_fg_color;
        let missing = vrm::missing_meta_fields(meta);
        if missing.is_empty() {
            ui.label("Required meta: complete.");
        } else {
            ui.colored_label(warn, format!("Required meta missing: {}. A .vrm export fails (VRM_META_REQUIRED) until they are filled in.", missing.join(", ")));
        }
        let h = vrm::humanoid_status(&self.doc.scene);
        let total = vrm::REQUIRED_HUMANOID_BONES.len();
        if h.unmapped.is_empty() {
            ui.label(format!("Humanoid: all {total} required bones are mapped ({} humanoid bones in all).", h.mapped_total));
        } else {
            ui.colored_label(warn, format!("Humanoid: {} of {total} required bones are mapped. Not mapped: {}. A .vrm export fails (VRM_HUMANOID_REQUIRED).", h.required_mapped(), h.unmapped.join(", ")));
            ui.small("Workflows > Templates > Biped > Generate new skeleton maps the humanoid names (hips, spine, head, arms, legs). Other skeletons keep their own mapping.");
        }
        ui.small("Then choose File > Export and a name ending in .vrm.");
    }
}
