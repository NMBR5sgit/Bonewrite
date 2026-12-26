//! Plugin manager (spec §9.9): list every plugin with its backend, kinds
//! and declared capabilities; install or update from a `.rigplugin` file
//! or a package folder (after reviewing what it asks for); enable/disable,
//! approve/revoke capabilities, uninstall and roll back — all without a
//! restart. Every change goes through `bw_plugin_host::store` and
//! refreshes what plugins contribute (formats, template packs).

use super::Studio;
use bw_core::naming::PLUGIN_BUNDLE_EXTENSION;
use bw_plugin_host::store::{InstallPreview, PluginStore, StoreChange};
use eframe::egui;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What the install review says about a suggester (ADR-0066 slice 2):
/// where it runs and its `[suggester]` model fields. Empty for other kinds.
pub fn suggester_lines(m: &bw_plugin_host::PluginManifest) -> Vec<String> {
    if !m.kinds.iter().any(|k| k == "suggester") {
        return Vec::new();
    }
    let s = m.suggester.as_ref();
    vec![
        if m.runs_suggester() {
            "Suggester: runs only in bonewrite-worker, never in the Studio process".to_string()
        } else {
            "Suggester: not used (needs plugin api_version 4)".to_string()
        },
        format!("model licence: {}", s.and_then(|s| s.model_licence.as_deref()).unwrap_or("not stated")),
        format!("model sha256: {}", s.and_then(|s| s.model_sha256.as_deref()).unwrap_or("not stated")),
    ]
}

/// A change chosen while drawing, applied after the grid is drawn.
type StudioAction = Box<dyn FnOnce(&mut Studio)>;

/// An install the user is reviewing: the source, what it contains and the
/// capabilities they chose to approve (none by default).
pub struct PendingInstall {
    pub source: PathBuf,
    pub preview: InstallPreview,
    pub approve: BTreeSet<String>,
}

impl Studio {
    /// Open the per-user store at `root` and load its enabled packages
    /// (with the approvals it records) into the registry.
    pub fn attach_plugin_store(&mut self, root: &Path) {
        match PluginStore::open(root) {
            Ok(store) => {
                for (p, r) in store.load_into(&mut self.registry) {
                    if let Err(e) = r {
                        self.plugin_failures.push((p, e.to_string()));
                    }
                }
                self.plugin_store = Some(store);
                self.plugins_changed();
            }
            Err(e) => self.plugin_failures.push((root.to_path_buf(), format!("plugin store unavailable: {e}"))),
        }
    }

    /// What plugins contribute changed: reload the template library.
    fn plugins_changed(&mut self) {
        self.workflow.load_library(&self.registry);
    }

    /// Step 1 of installing: inspect without changing anything.
    pub fn review_plugin_install(&mut self, source: &Path) {
        let Some(store) = &self.plugin_store else {
            self.status = "No plugin store (no user data directory)".into();
            return;
        };
        match store.inspect(source) {
            Ok(preview) => self.pending_install = Some(PendingInstall { source: source.to_path_buf(), preview, approve: BTreeSet::new() }),
            Err(e) => self.status = format!("Cannot install {}: {e}", source.display()),
        }
    }

    /// Step 2: install the reviewed package with the chosen approvals.
    pub fn confirm_plugin_install(&mut self) -> bool {
        let (Some(store), Some(p)) = (self.plugin_store.as_mut(), self.pending_install.take()) else { return false };
        let approve: Vec<&String> = p.approve.iter().collect();
        let ok = match store.install(&mut self.registry, &p.source, &approve) {
            Ok(o) => {
                let what = match &o.previous_version {
                    Some(old) => format!("Updated {} {old} → {}", o.id, o.version),
                    None => format!("Installed {} {}", o.id, o.version),
                };
                let notes = if o.notes.is_empty() { String::new() } else { format!(" ({})", o.notes.join("; ")) };
                self.status = format!("{what}{notes}");
                true
            }
            Err(e) => {
                self.status = format!("Install failed: {e}");
                false
            }
        };
        self.plugins_changed();
        ok
    }

    fn store_op(&mut self, verb: &str, op: impl FnOnce(&mut PluginStore, &mut bw_plugin_host::Registry) -> Result<StoreChange, bw_plugin_host::store::StoreError>) -> bool {
        let Some(store) = self.plugin_store.as_mut() else {
            self.status = "No plugin store".into();
            return false;
        };
        let ok = match op(store, &mut self.registry) {
            Ok(c) => {
                let v = c.version.map(|v| format!(" {v}")).unwrap_or_default();
                let notes = if c.notes.is_empty() { String::new() } else { format!(" ({})", c.notes.join("; ")) };
                self.status = format!("{verb} {}{v}{notes}", c.id);
                true
            }
            Err(e) => {
                self.status = format!("{verb} failed: {e}");
                false
            }
        };
        self.plugins_changed();
        ok
    }

    pub fn set_plugin_enabled(&mut self, id: &str, enabled: bool) -> bool {
        if enabled { self.store_op("Enabled", |s, r| s.enable(r, id)) } else { self.store_op("Disabled", |s, r| s.disable(r, id)) }
    }

    pub fn uninstall_plugin(&mut self, id: &str) -> bool {
        self.store_op("Uninstalled", |s, r| s.uninstall(r, id))
    }

    pub fn rollback_plugin(&mut self, id: &str) -> bool {
        self.store_op("Rolled back", |s, r| s.rollback(r, id))
    }

    pub fn set_plugin_approval(&mut self, id: &str, capability: &str, approved: bool) -> bool {
        let verb = if approved { "Approved" } else { "Revoked" };
        self.store_op(verb, |s, r| s.set_approval(r, id, capability, approved))
    }

    /// Loaded `script` plugins (spec §9.4, §9.11): id and display name.
    pub fn scripts(&self) -> Vec<(String, String)> {
        self.registry.plugins().iter().filter(|p| p.has_kind("script") && p.backend() == "wasm").map(|p| (p.id().to_string(), p.manifest.name.clone())).collect()
    }

    /// Run a sandboxed WASM script on the document (ADR-0027). It gets the
    /// scene and `args_json` and no file access; the commands it returns
    /// apply as one undo step. Its report is kept with the document's
    /// reports. A failing script changes nothing.
    pub fn run_script(&mut self, id: &str, args_json: &str) -> bool {
        let Some(pkg) = self.registry.get(id).filter(|p| p.has_kind("script")).and_then(|p| p.package.clone()) else {
            self.status = format!("No script plugin '{id}'");
            return false;
        };
        let name = self.registry.get(id).map_or_else(|| id.to_string(), |p| p.manifest.name.clone());
        let script = match bw_plugin_wasm::WasmScript::load(&pkg) {
            Ok(s) => s,
            Err(e) => {
                self.status = format!("Script {name} cannot load: {e}");
                return false;
            }
        };
        match script.run(&self.doc.scene, args_json, bw_plugin_wasm::ScriptRun::default()) {
            Ok(out) => {
                let n = out.cmds.len();
                let report = out.report.clone();
                let ok = if n == 0 {
                    self.status = format!("Script {name}: nothing to change");
                    true
                } else {
                    match self.doc.run(out.into_batch(format!("Script: {name}"))) {
                        Ok(()) => {
                            self.status = format!("Script {name}: {n} change(s) (one undo step)");
                            true
                        }
                        Err(e) => {
                            self.status = format!("Script {name}: its changes were refused: {e}");
                            false
                        }
                    }
                };
                if !report.entries.is_empty() {
                    self.doc.reports.push(report);
                }
                ok
            }
            Err(bw_plugin_wasm::ScriptError::Failed { report, .. }) => {
                self.status = format!("Script {name} failed: {}", report.entries.last().map_or_else(|| "no details".to_string(), |e| format!("{}: {}", e.code, e.message)));
                self.doc.reports.push(report);
                self.show_report = true;
                false
            }
            Err(e) => {
                self.status = format!("Script {name}: {e:?}");
                false
            }
        }
    }

    pub(crate) fn scripts_menu(&mut self, ui: &mut egui::Ui) {
        let scripts = self.scripts();
        ui.menu_button("Scripts", |ui| {
            if scripts.is_empty() {
                ui.label("No script plugins installed");
            }
            for (id, name) in scripts {
                if ui.button(&name).on_hover_text(format!("{id}: sandboxed; one undo step")).clicked() {
                    ui.close();
                    self.run_script(&id, "{}");
                }
            }
        });
    }

    pub(crate) fn plugins_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_plugins;
        egui::Window::new("Plugins").open(&mut open).default_width(720.0).show(ctx, |ui| {
            ui.label(format!("Isolation: {}", self.plugin_isolation));
            for d in &self.plugin_dirs {
                ui.label(format!("Plugin folder: {}", d.display()));
            }
            self.loaded_plugins(ui);
            ui.separator();
            self.store_section(ui);
            if !self.plugin_failures.is_empty() {
                ui.separator();
                ui.strong(format!("{} plugin(s) failed to load", self.plugin_failures.len()));
                for (p, e) in &self.plugin_failures {
                    ui.colored_label(ui.visuals().error_fg_color, format!("{}: {e}", p.display()));
                }
                if ui.small_button("Clear").clicked() {
                    self.plugin_failures.clear();
                }
            }
        });
        self.show_plugins = open;
        self.install_review(ctx);
    }

    fn loaded_plugins(&self, ui: &mut egui::Ui) {
        ui.strong("Loaded");
        egui::Grid::new("plugins").num_columns(6).striped(true).show(ui, |ui| {
            for h in ["Plugin", "Kinds", "Backend", "Origin", "Granted", ""] {
                ui.strong(h);
            }
            ui.end_row();
            for p in self.registry.plugins() {
                ui.label(p.adapter()).on_hover_text(p.manifest.description.as_deref().unwrap_or(&p.manifest.name));
                ui.label(p.manifest.kinds.join(", "));
                ui.label(p.backend()).on_hover_text(match p.backend() {
                    "native" => "Native code in this process: trusted code (it can bypass the capability gate)",
                    "worker" => "Native code in a separate worker process: a crash cannot take the editor down",
                    "wasm" => "Sandboxed WebAssembly: no file or network access beyond what you approve",
                    "data" => "Data only (templates, presets): no code",
                    _ => "",
                });
                ui.label(match &p.origin {
                    bw_plugin_host::Origin::Builtin => "built-in".to_string(),
                    bw_plugin_host::Origin::Dynamic(path) => path.display().to_string(),
                });
                let mut caps = Vec::new();
                if p.granted.read_files {
                    caps.push("read files");
                }
                if p.granted.write_files {
                    caps.push("write files");
                }
                ui.label(if caps.is_empty() { "none".to_string() } else { caps.join(", ") });
                ui.label("");
                ui.end_row();
                for n in &p.notes {
                    ui.label("");
                    ui.label(format!("note: {n}"));
                    ui.end_row();
                }
            }
        });
    }

    fn store_section(&mut self, ui: &mut egui::Ui) {
        let Some(store) = &self.plugin_store else {
            ui.label("No plugin store: plugins cannot be installed (no user data directory).");
            return;
        };
        ui.horizontal(|ui| {
            ui.strong("Installed");
            ui.label(format!("({})", store.root().display()));
        });
        let entries = store.list();
        let mut action: Option<StudioAction> = None;
        if entries.is_empty() {
            ui.label("No plugins installed.");
        }
        egui::Grid::new("store").num_columns(5).striped(true).show(ui, |ui| {
            for e in &entries {
                let id = e.id.clone();
                ui.label(format!("{} {}", e.id, e.version.as_deref().unwrap_or("(not installed)"))).on_hover_text(e.name.as_deref().unwrap_or(""));
                if e.installed {
                    let mut enabled = e.enabled;
                    if ui.checkbox(&mut enabled, "enabled").changed() {
                        let id = id.clone();
                        action = Some(Box::new(move |s| {
                            s.set_plugin_enabled(&id, enabled);
                        }));
                    }
                } else {
                    ui.label("uninstalled");
                }
                ui.horizontal(|ui| {
                    for cap in &e.capabilities {
                        let mut on = e.approved.contains(cap);
                        if ui.checkbox(&mut on, cap.as_str()).on_hover_text("Declared by the plugin; it only gets it when you approve").changed() {
                            let (id, cap) = (id.clone(), cap.clone());
                            action = Some(Box::new(move |s| {
                                s.set_plugin_approval(&id, &cap, on);
                            }));
                        }
                    }
                    if e.capabilities.is_empty() {
                        ui.label("no capabilities");
                    }
                });
                ui.horizontal(|ui| {
                    if e.installed && ui.small_button("Uninstall").clicked() {
                        let id = id.clone();
                        action = Some(Box::new(move |s| {
                            s.uninstall_plugin(&id);
                        }));
                    }
                    if !e.archived.is_empty() && ui.small_button("Roll back").on_hover_text(format!("Archived: {}", e.archived.join(", "))).clicked() {
                        let id = id.clone();
                        action = Some(Box::new(move |s| {
                            s.rollback_plugin(&id);
                        }));
                    }
                });
                match &e.error {
                    Some(err) => ui.colored_label(ui.visuals().error_fg_color, err),
                    None => ui.label(""),
                };
                ui.end_row();
            }
        });
        ui.horizontal(|ui| {
            if ui.button(format!("Install / update from .{PLUGIN_BUNDLE_EXTENSION}…")).clicked()
                && let Some(p) = rfd::FileDialog::new().add_filter("Bonewrite plugin", &[PLUGIN_BUNDLE_EXTENSION]).pick_file()
            {
                action = Some(Box::new(move |s| s.review_plugin_install(&p)));
            }
            if ui.button("Install from folder…").clicked()
                && let Some(p) = rfd::FileDialog::new().pick_folder()
            {
                action = Some(Box::new(move |s| s.review_plugin_install(&p)));
            }
        });
        if let Some(a) = action {
            a(self);
        }
    }

    /// The review dialog: what the package is, what it replaces and which
    /// capabilities it asks for (each off until the user ticks it).
    fn install_review(&mut self, ctx: &egui::Context) {
        let Some(p) = self.pending_install.as_mut() else { return };
        let mut decision = None;
        egui::Window::new("Install plugin").collapsible(false).show(ctx, |ui| {
            let m = &p.preview.manifest;
            ui.heading(format!("{} {}", m.name, m.version));
            ui.label(format!("id: {}", m.id));
            if let Some(d) = &m.description {
                ui.label(d);
            }
            ui.label(format!("kinds: {}", p.preview.kinds.join(", ")));
            ui.label(format!("code: {:?}", p.preview.backend));
            if let Some(l) = &m.license {
                ui.label(format!("license: {l}"));
            }
            for line in suggester_lines(m) {
                ui.label(line);
            }
            match &p.preview.installed_version {
                Some(v) => ui.label(format!("Updates the installed version {v} (it is archived and can be rolled back)")),
                None => ui.label("New plugin"),
            };
            if p.preview.capabilities.is_empty() {
                ui.label("Asks for no capabilities.");
            } else {
                ui.strong("Capabilities it asks for (approve each one you allow):");
                for c in &p.preview.capabilities {
                    let mut on = p.approve.contains(c);
                    if ui.checkbox(&mut on, c.as_str()).changed() {
                        if on {
                            p.approve.insert(c.clone());
                        } else {
                            p.approve.remove(c);
                        }
                    }
                }
            }
            for n in &p.preview.notes {
                ui.label(format!("note: {n}"));
            }
            ui.horizontal(|ui| {
                if ui.button("Install").clicked() {
                    decision = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    decision = Some(false);
                }
            });
        });
        match decision {
            Some(true) => {
                self.confirm_plugin_install();
            }
            Some(false) => {
                self.pending_install = None;
                self.status = "Install cancelled".into();
            }
            None => {}
        }
    }
}
