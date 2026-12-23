//! M6 Studio integration: plugins contribute to the Studio without a
//! rebuild (spec §9.4 template packs, §9.9 plugin manager).

use crate::studio::Studio;
use crate::tests::registry;
use std::path::{Path, PathBuf};

pub(crate) struct Tmp(pub PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn tmp(tag: &str) -> Tmp {
    let p = std::env::temp_dir().join(format!("bw_m6_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

fn builtin_template(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/templates").join(format!("{name}.toml"))).unwrap()
}

/// A data-only `template_pack` package with these template files.
pub(crate) fn template_pack(root: &Path, id: &str, files: &[(&str, String)]) -> PathBuf {
    let pkg = root.join(id);
    std::fs::create_dir_all(pkg.join("templates")).unwrap();
    std::fs::write(pkg.join("plugin.toml"), format!("id = \"{id}\"\nname = \"Pack\"\nversion = \"1.0.0\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n")).unwrap();
    for (name, text) in files {
        std::fs::write(pkg.join("templates").join(name), text).unwrap();
    }
    pkg
}

fn squid(version_tag: &str) -> String {
    builtin_template("tentacle").replace("id = \"tentacle\"", "id = \"squid\"").replace("name = \"Tentacle / plant\"", &format!("name = \"Squid {version_tag}\""))
}

#[test]
fn plugin_manager_installs_updates_disables_uninstalls_and_rolls_back_without_restart() {
    let d = tmp("manager");
    let src = d.0.join("src");
    let pkg = template_pack(&src, "com.example.sea", &[("squid.toml", squid("v1"))]);
    let manifest = std::fs::read_to_string(pkg.join("plugin.toml")).unwrap();
    std::fs::write(pkg.join("plugin.toml"), format!("{manifest}capabilities = [\"read_files\"]\n")).unwrap();
    let root = d.0.join("store");
    let mut s = Studio::new(registry());
    s.attach_plugin_store(&root);
    assert!(s.plugin_store.is_some() && s.plugin_failures.is_empty(), "{:?}", s.plugin_failures);
    let name = |s: &Studio| s.workflow.library.find("squid").map(|t| t.name.clone());

    // Review first: nothing changes, and no capability is pre-approved.
    s.review_plugin_install(&pkg);
    let p = s.pending_install.as_ref().expect("preview");
    assert_eq!(p.preview.manifest.id, "com.example.sea");
    assert_eq!(p.preview.capabilities, vec!["read_files".to_string()]);
    assert!(p.approve.is_empty() && p.preview.installed_version.is_none());
    assert!(name(&s).is_none() && !root.join("com.example.sea").exists(), "inspect has no side effects");
    s.pending_install.as_mut().unwrap().approve.insert("read_files".into());
    assert!(s.confirm_plugin_install(), "{}", s.status);
    assert_eq!(name(&s).as_deref(), Some("Squid v1"), "usable at once: {}", s.status);
    assert!(s.registry.get("com.example.sea").unwrap().granted.read_files, "approved capability granted");

    // Update to 2.0.0: the old version is archived.
    std::fs::write(pkg.join("plugin.toml"), std::fs::read_to_string(pkg.join("plugin.toml")).unwrap().replace("1.0.0", "2.0.0")).unwrap();
    std::fs::write(pkg.join("templates/squid.toml"), squid("v2")).unwrap();
    s.review_plugin_install(&pkg);
    assert_eq!(s.pending_install.as_ref().unwrap().preview.installed_version.as_deref(), Some("1.0.0"));
    s.pending_install.as_mut().unwrap().approve.insert("read_files".into());
    assert!(s.confirm_plugin_install(), "{}", s.status);
    assert_eq!(name(&s).as_deref(), Some("Squid v2"));

    // Revoke, disable, enable.
    assert!(s.set_plugin_approval("com.example.sea", "read_files", false), "{}", s.status);
    assert!(!s.registry.get("com.example.sea").unwrap().granted.read_files);
    assert!(s.set_plugin_enabled("com.example.sea", false), "{}", s.status);
    assert!(name(&s).is_none() && s.registry.get("com.example.sea").is_none());
    assert!(s.set_plugin_enabled("com.example.sea", true), "{}", s.status);
    assert_eq!(name(&s).as_deref(), Some("Squid v2"));

    // Roll back to 1.0.0, uninstall, roll back again (reinstall).
    assert!(s.rollback_plugin("com.example.sea"), "{}", s.status);
    assert_eq!(name(&s).as_deref(), Some("Squid v1"));
    assert!(s.uninstall_plugin("com.example.sea"), "{}", s.status);
    assert!(name(&s).is_none());
    assert!(s.rollback_plugin("com.example.sea"), "{}", s.status);
    assert!(name(&s).is_some());

    // A broken source is refused with a message; nothing is pending.
    s.review_plugin_install(&d.0.join("nothing-here"));
    assert!(s.pending_install.is_none() && s.status.starts_with("Cannot install"), "{}", s.status);

    // State persists: a new Studio on the same store sees the plugin.
    let mut s2 = Studio::new(registry());
    s2.attach_plugin_store(&root);
    assert!(s2.workflow.library.find("squid").is_some());
}

#[test]
fn plugin_manager_window_draws_headless() {
    let d = tmp("window");
    let pkg = template_pack(&d.0.join("src"), "com.example.sea", &[("squid.toml", squid("v1"))]);
    let mut s = Studio::new(registry());
    s.attach_plugin_store(&d.0.join("store"));
    s.review_plugin_install(&pkg);
    s.show_plugins = true;
    let ctx = eframe::egui::Context::default();
    crate::tests::run_ui(&mut s, &ctx, vec![]);
    assert!(s.show_plugins && s.pending_install.is_some(), "the review dialog stays until decided");
}

/// Build the example mirror-names WASM script (shares the guest target dir
/// with `bw_plugin_wasm`'s tests) and lay it out as a package source.
fn mirror_script_package(root: &Path) -> PathBuf {
    let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let exe = std::env::current_exe().unwrap();
    let target = exe.parent().unwrap().parent().unwrap().parent().unwrap().join("wasm-guests");
    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet", "--release", "--target", "wasm32-unknown-unknown", "-p", "bw_example_wasm_mirror_names", "--target-dir"])
        .arg(&target)
        .current_dir(&ws)
        .status()
        .expect("run cargo build");
    assert!(status.success(), "building the WASM example script failed (is the wasm32-unknown-unknown target installed?)");
    let pkg = root.join("com.bonewrite.example.wasm-mirror-names");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::copy(ws.join("plugins/examples/wasm-mirror-names/plugin.toml"), pkg.join("plugin.toml")).unwrap();
    std::fs::copy(target.join("wasm32-unknown-unknown/release/bw_example_wasm_mirror_names.wasm"), pkg.join(bw_plugin_wasm::MODULE_FILE)).unwrap();
    pkg
}

#[test]
fn installed_wasm_scripts_run_as_one_undo_step() {
    use bw_ir::{IrBone, IrSkeleton};
    use bw_math::Trs;
    let d = tmp("script");
    let pkg = mirror_script_package(&d.0.join("src"));
    let mut s = Studio::new(registry());
    assert!(s.scripts().is_empty());
    s.attach_plugin_store(&d.0.join("store"));
    s.review_plugin_install(&pkg);
    assert!(s.pending_install.is_some(), "{}", s.status);
    assert!(s.confirm_plugin_install(), "{}", s.status);
    let scripts = s.scripts();
    assert_eq!(scripts.len(), 1, "the Scripts menu lists it");
    let id = scripts[0].0.clone();

    let bones = vec![IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0), IrBone::new(1, 0, "hand.L", Trs::IDENTITY, 0.5), IrBone::new(2, 0, "hand.R", Trs::IDENTITY, 0.5)];
    s.doc.scene.skeletons.push(IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 1 });
    let before = s.doc.scene.clone();
    let reports = s.doc.reports.len();
    assert!(s.run_script(&id, "{}"), "{}", s.status);
    let names: Vec<&str> = s.doc.scene.skeletons[0].bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["root", "hand.R", "hand.L"]);
    assert_eq!(s.doc.reports.len(), reports + 1, "the script's report is kept");
    assert!(s.doc.undo().unwrap());
    assert_eq!(s.doc.scene, before, "one undo step restores the scene");

    // A failing script changes nothing and its report is shown.
    assert!(!s.run_script(&id, r#"{"skeleton": 9}"#));
    assert_eq!(s.doc.scene, before);
    assert!(s.show_report && s.status.contains("MIRROR_SKELETON_MISSING"), "{}", s.status);
    assert!(!s.run_script("no.such.script", "{}"));

    // Disabling the plugin removes it from the menu immediately.
    assert!(s.set_plugin_enabled(&id, false), "{}", s.status);
    assert!(s.scripts().is_empty());
}

#[test]
fn the_example_creature_pack_installs_and_generates_in_the_studio() {
    let d = tmp("creatures");
    let pkg = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/creature-pack");
    let mut s = Studio::new(registry());
    s.attach_plugin_store(&d.0.join("store"));
    s.review_plugin_install(&pkg);
    assert!(s.confirm_plugin_install(), "{}", s.status);
    assert!(s.workflow.library.errors.is_empty(), "{:?}", s.workflow.library.errors);
    for id in ["centipede", "bat"] {
        let t = s.workflow.library.find(id).unwrap_or_else(|| panic!("{id} listed")).clone();
        s.doc.generate_template(&t, &Default::default(), &Default::default(), bw_templates::Target::NewSkeleton { name: id.into() }).unwrap();
    }
    assert_eq!(s.doc.scene.skeletons.len(), 2);
    assert!(s.doc.scene.skeletons.iter().all(|k| k.bones.len() > 10), "full creature rigs");
}

#[test]
fn template_packs_from_plugins_join_the_template_library() {
    let d = tmp("pack");
    let squid = builtin_template("tentacle").replace("id = \"tentacle\"", "id = \"squid\"").replace("name = \"Tentacle / plant\"", "name = \"Squid\"");
    assert!(squid.contains("id = \"squid\""), "fixture rewrite");
    let clash = builtin_template("snake");
    let pkg = template_pack(&d.0, "com.example.sea", &[("squid.toml", squid), ("snake.toml", clash), ("broken.toml", "format = 1".into())]);
    let mut reg = registry();
    reg.load_package(&pkg).unwrap();
    let builtin_count = bw_templates::builtin().templates.len();

    let mut s = Studio::new(reg);
    let lib = &s.workflow.library;
    assert_eq!(lib.templates.len(), builtin_count + 1, "the new template joins; the clashing one does not");
    let squid = lib.find("squid").expect("pack template listed");
    assert_eq!(squid.name, "Squid");
    assert!(lib.errors.iter().any(|e| e.error.to_string().contains("already defined")), "the id clash is reported");
    assert!(lib.errors.iter().any(|e| e.file.contains("broken")), "the broken file is reported: {:?}", lib.errors);

    // Generating the pack template works like a built-in one.
    let i = lib.templates.iter().position(|t| t.id == "squid").unwrap();
    s.workflow.template = i;
    let t = s.workflow.current_template().unwrap().clone();
    s.doc.generate_template(&t, &Default::default(), &Default::default(), bw_templates::Target::NewSkeleton { name: "squid".into() }).unwrap();
    assert!(!s.doc.scene.skeletons[0].bones.is_empty());

    // Unloading the plugin and reloading the library removes it; the
    // selection falls back to a template that still exists.
    assert!(s.registry.unload("com.example.sea"));
    s.workflow.load_library(&s.registry);
    assert!(s.workflow.library.find("squid").is_none());
    assert!(s.workflow.current_template().is_some());
}
