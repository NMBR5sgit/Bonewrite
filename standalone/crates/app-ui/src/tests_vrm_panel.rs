//! The VRM panel and the VRM 1.0 meta edits behind it (ADR-0054): the
//! document commands (create, undo, redo, keep the rest of the bag), the
//! readiness lists, the panel through AccessKit and pointer input, and the
//! end to end path from a biped template to a `.vrm` file.

use crate::document::Document;
use crate::document_vrm::{self as vrm, REQUIRED_HUMANOID_BONES, VRM0_KEY, VRM1_KEY};
use crate::studio::{Studio, Tab};
use crate::tests::{registry, run_ui};
use bw_templates::Target;
use eframe::egui;
use serde_json::json;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_app_ui_{}_vrm_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A document holding the built-in biped template, which maps the humanoid
/// bone names.
fn biped() -> Document {
    let t = bw_templates::builtin().templates.into_iter().find(|t| t.id == "biped").expect("built-in biped");
    let mut d = Document::default();
    d.generate_template(&t, &Default::default(), &Default::default(), Target::NewSkeleton { name: "biped".into() }).unwrap();
    d
}

fn give_meta(d: &mut Document) {
    d.set_vrm_meta_field("name", Some(json!("Test avatar"))).unwrap();
    d.set_vrm_meta_field("authors", Some(json!(["Test author"]))).unwrap();
    d.set_vrm_meta_field("licenseUrl", Some(json!(vrm::VRM_PUBLIC_LICENSE_1_0))).unwrap();
}

fn has_code(d: &Document, code: &str) -> bool {
    d.reports.iter().any(|r| r.entries.iter().any(|e| e.code == code))
}

// ------------------------------------------------------------ document commands

#[test]
fn the_first_edit_creates_the_bag_entry_and_undo_removes_it() {
    let mut d = Document::default();
    assert!(!d.scene.extensions.data.contains_key(VRM1_KEY));
    assert!(d.set_vrm_meta_field("name", Some(json!("Ada"))).unwrap());
    assert_eq!(d.scene.extensions.data[VRM1_KEY], json!({ "meta": { "name": "Ada" } }), "only the meta, nothing else is made up");
    assert!(d.is_dirty());
    assert!(d.undo().unwrap());
    assert!(!d.scene.extensions.data.contains_key(VRM1_KEY), "undo restores the absence");
    assert!(d.redo().unwrap());
    assert_eq!(d.scene.extensions.data[VRM1_KEY], json!({ "meta": { "name": "Ada" } }));
    assert!(!d.redo().unwrap());
}

#[test]
fn each_field_is_one_undo_step_and_an_unchanged_value_is_none() {
    let mut d = Document::default();
    d.set_vrm_meta_field("name", Some(json!("Ada"))).unwrap();
    d.set_vrm_meta_field("authors", Some(json!(["A", "B"]))).unwrap();
    let steps = d.history.undo_labels().len();
    assert!(!d.set_vrm_meta_field("name", Some(json!("Ada"))).unwrap(), "same value");
    assert!(!d.set_vrm_meta_field("version", None).unwrap(), "removing a field that is not there");
    assert_eq!(d.history.undo_labels().len(), steps, "no undo step for a no-op");
    d.set_vrm_meta_field("modification", Some(json!("allowModification"))).unwrap();
    d.set_vrm_meta_field("allowRedistribution", Some(json!(true))).unwrap();
    assert_eq!(d.history.undo_labels().len(), steps + 2);
    d.undo().unwrap();
    let meta = vrm::meta_of(&d.scene);
    assert!(meta.get("allowRedistribution").is_none());
    assert_eq!(meta["modification"], json!("allowModification"));
    d.set_vrm_meta_field("modification", None).unwrap();
    assert!(vrm::meta_of(&d.scene).get("modification").is_none(), "None removes the field");
}

#[test]
fn every_other_part_of_the_extension_is_kept() {
    let mut d = Document::default();
    let stored = json!({
        "specVersion": "1.0",
        "humanoid": { "humanBones": { "hips": { "node": 0 } } },
        "lookAt": { "type": "bone" },
        "expressions": { "preset": { "happy": {} } },
        "meta": { "name": "Old", "thumbnailImage": { "$bw": "image", "index": 1 }, "futureMetaKey": [1, 2], "authors": ["X"] }
    });
    d.scene.extensions.data.insert(VRM1_KEY.into(), stored.clone());
    d.set_vrm_meta_field("name", Some(json!("New"))).unwrap();
    d.set_vrm_meta_field("licenseUrl", Some(json!("https://example.org/l"))).unwrap();
    let now = &d.scene.extensions.data[VRM1_KEY];
    for k in ["specVersion", "humanoid", "lookAt", "expressions"] {
        assert_eq!(now[k], stored[k], "{k} untouched");
    }
    let meta = &now["meta"];
    assert_eq!(meta["thumbnailImage"], stored["meta"]["thumbnailImage"]);
    assert_eq!(meta["futureMetaKey"], json!([1, 2]));
    assert_eq!(meta["authors"], json!(["X"]));
    assert_eq!((meta["name"].as_str(), meta["licenseUrl"].as_str()), (Some("New"), Some("https://example.org/l")));
    d.undo().unwrap();
    d.undo().unwrap();
    assert_eq!(d.scene.extensions.data[VRM1_KEY], stored, "two undos restore the imported value exactly");
}

#[test]
fn invalid_values_and_foreign_fields_are_refused_without_a_step() {
    let mut d = Document::default();
    for (f, v) in [
        ("name", json!("")),
        ("name", json!(3)),
        ("authors", json!([])),
        ("authors", json!(["ok", ""])),
        ("avatarPermission", json!("nobody")),
        ("allowRedistribution", json!("yes")),
        ("thumbnailImage", json!(2)),
        ("humanoid", json!({})),
    ] {
        assert!(d.set_vrm_meta_field(f, Some(v.clone())).is_err(), "{f} = {v}");
    }
    assert!(d.set_vrm_meta_field("thumbnailImage", None).is_err(), "thumbnailImage is not edited");
    assert!(!d.is_dirty());
    assert!(!d.scene.extensions.data.contains_key(VRM1_KEY));
    d.scene.extensions.data.insert(VRM1_KEY.into(), json!("not an object"));
    assert!(d.set_vrm_meta_field("name", Some(json!("x"))).is_err());
    assert_eq!(d.scene.extensions.data[VRM1_KEY], json!("not an object"), "a malformed entry is not overwritten");
}

#[test]
fn readiness_lists_the_missing_required_fields() {
    let mut d = Document::default();
    assert_eq!(vrm::missing_meta_fields(&vrm::meta_of(&d.scene)), ["name", "authors", "licenseUrl"]);
    d.set_vrm_meta_field("name", Some(json!("Ada"))).unwrap();
    assert_eq!(vrm::missing_meta_fields(&vrm::meta_of(&d.scene)), ["authors", "licenseUrl"]);
    d.set_vrm_meta_field("authors", Some(json!(["A"]))).unwrap();
    d.set_vrm_meta_field("licenseUrl", Some(json!(vrm::VRM_PUBLIC_LICENSE_1_0))).unwrap();
    assert!(vrm::missing_meta_fields(&vrm::meta_of(&d.scene)).is_empty());
    // An empty author is as good as none, like the exporter's check.
    let meta = json!({ "name": "n", "authors": [""], "licenseUrl": "u" });
    assert_eq!(vrm::missing_meta_fields(meta.as_object().unwrap()), ["authors"]);
}

#[test]
fn humanoid_status_follows_the_bone_mapping() {
    let mut d = biped();
    let h = vrm::humanoid_status(&d.scene);
    assert!(h.unmapped.is_empty(), "the biped template maps every required bone: {:?}", h.unmapped);
    assert!(h.mapped_total >= REQUIRED_HUMANOID_BONES.len());
    assert_eq!(h.required_mapped(), 15);
    for b in &mut d.scene.skeletons[0].bones {
        if b.standard_map.get("humanoid").is_some_and(|n| n == "leftHand") {
            b.standard_map.clear();
        }
    }
    assert_eq!(vrm::humanoid_status(&d.scene).unmapped, ["leftHand"]);
    let none = vrm::humanoid_status(&Document::default().scene);
    assert_eq!(none.unmapped.len(), 15);
    assert_eq!(none.mapped_total, 0);
}

// ------------------------------------------------------------ end to end

#[test]
fn a_biped_with_meta_exports_to_vrm_and_without_meta_it_fails() {
    let reg = registry();
    let dir = tmp("export");
    let out = dir.join("avatar.vrm");

    let mut d = biped();
    assert!(d.export(&reg, &out, false).is_err(), "no meta: the export must fail");
    assert!(has_code(&d, "VRM_META_REQUIRED"), "{:?}", d.reports.last().map(|r| r.to_text()));
    assert!(!out.exists(), "nothing is written when the export fails");

    // Meta edits through the command are what the exporter reads.
    d.set_vrm_meta_field("name", Some(json!("Test avatar"))).unwrap();
    assert!(d.export(&reg, &out, false).is_err(), "name alone is not enough");
    give_meta(&mut d);
    d.export(&reg, &out, false).unwrap_or_else(|e| panic!("{e}: {:?}", d.reports.last().map(|r| r.to_text())));
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[..4], b"glTF");
    let text = String::from_utf8_lossy(&bytes);
    for want in ["VRMC_vrm", "Test avatar", "Test author", "https://vrm.dev/licenses/1.0/"] {
        assert!(text.contains(want), "the file holds {want:?}");
    }

    // Undoing the meta edits makes the export fail again.
    for _ in 0..3 {
        d.undo().unwrap();
    }
    assert!(d.export(&reg, &dir.join("again.vrm"), false).is_err());
}

/// `REQUIRED_HUMANOID_BONES` is a copy of the exporter's list. Keeping only
/// these 15 mappings must pass its humanoid check, and dropping any one of
/// them must fail it, so the list can neither miss a required bone nor name
/// one that is optional.
#[test]
fn required_bones_match_the_exporter() {
    let reg = registry();
    let dir = tmp("sync");
    let mut base = biped();
    give_meta(&mut base);
    for b in &mut base.scene.skeletons[0].bones {
        if b.standard_map.get("humanoid").is_some_and(|n| !REQUIRED_HUMANOID_BONES.contains(&n.as_str())) {
            b.standard_map.remove("humanoid");
        }
    }
    let ok = dir.join("all.vrm");
    base.export(&reg, &ok, false).unwrap_or_else(|e| panic!("{e}: {:?}", base.reports.last().map(|r| r.to_text())));
    for name in REQUIRED_HUMANOID_BONES {
        let mut d = Document::from_scene(base.scene.clone(), None);
        for b in &mut d.scene.skeletons[0].bones {
            if b.standard_map.get("humanoid").is_some_and(|n| n == name) {
                b.standard_map.remove("humanoid");
            }
        }
        assert!(d.export(&reg, &dir.join(format!("{name}.vrm")), false).is_err(), "{name} is required by the exporter");
        assert!(has_code(&d, "VRM_HUMANOID_REQUIRED"), "{name}");
    }
}

// ------------------------------------------------------------ the panel

fn accesskit_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn rect_of(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> egui::Rect {
    let (_, n) = nodes(out).iter().find(|(_, n)| n.role() == role && n.label() == Some(label)).unwrap_or_else(|| panic!("no {role:?} {label:?} in {:?}", labels(out)));
    let b = n.bounds().expect("bounds");
    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

fn click_at(s: &mut Studio, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    run_ui(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_ui(s, ctx, vec![press(pos, true)]);
    run_ui(s, ctx, vec![press(pos, false)])
}

fn panel_studio() -> (Studio, egui::Context) {
    let mut s = Studio::new(registry());
    s.doc = biped();
    s.open_tab(Tab::Vrm);
    (s, accesskit_ctx())
}

fn settle(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_ui(s, ctx, Vec::new());
    run_ui(s, ctx, Vec::new())
}

#[test]
fn the_panel_is_a_registered_tab_with_a_help_topic() {
    let spec = Tab::Vrm.spec().expect("registered");
    assert_eq!((spec.title, spec.closeable, spec.help), ("VRM", true, "VRM avatars"));
    assert!(crate::help::topic_for_tab(Tab::Vrm) != crate::help::topic_for_tab(Tab::Viewport));
    let s = Studio::new(registry());
    assert!(s.tab_open(Tab::Vrm), "open in the default layout");
}

#[test]
fn every_widget_has_an_accessible_name_and_readiness_is_listed() {
    let (mut s, ctx) = panel_studio();
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    for want in ["VRM", "Name", "Authors (one per line)", "Licence URL", "Use VRM Public License 1.0", "Version", "Contact", "References (one per line)", "Who may use the avatar", "Commercial use", "Credit notation", "Modification"] {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    for b in &vrm::META_BOOLS {
        assert!(l.iter().any(|x| x.starts_with(b.label)), "checkbox {:?}", b.label);
    }
    assert!(l.iter().any(|x| x.starts_with("Required meta missing: name, authors, licenseUrl")), "{l:?}");
    assert!(l.iter().any(|x| x.starts_with("Humanoid: all 15 required bones are mapped")), "{l:?}");
    // The schema defaults are shown for choices that are not set.
    assert!(l.iter().any(|x| x.contains("Not set (default: onlyAuthor)")), "{l:?}");

    // A scene without humanoid names says which are missing and where to get them.
    s.doc = Document::default();
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    assert!(l.iter().any(|x| x.starts_with("Humanoid: 0 of 15 required bones are mapped. Not mapped: hips, spine, head")), "{l:?}");
    assert!(l.iter().any(|x| x.contains("Workflows > Templates > Biped")), "{l:?}");
}

#[test]
fn the_licence_suggestion_is_only_applied_when_clicked() {
    let (mut s, ctx) = panel_studio();
    let out = settle(&mut s, &ctx);
    assert!(vrm::meta_of(&s.doc.scene).is_empty(), "opening the panel changes nothing");
    let steps = s.doc.history.undo_labels().len();
    let button = rect_of(&out, egui::accesskit::Role::Button, "Use VRM Public License 1.0");
    click_at(&mut s, &ctx, button.center());
    assert_eq!(vrm::meta_of(&s.doc.scene)["licenseUrl"], json!("https://vrm.dev/licenses/1.0/"));
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1);
    s.doc.undo().unwrap();
    assert!(vrm::meta_of(&s.doc.scene).is_empty());
}

#[test]
fn typing_a_name_commits_once_on_focus_loss() {
    let (mut s, ctx) = panel_studio();
    let out = settle(&mut s, &ctx);
    let steps = s.doc.history.undo_labels().len();
    let field = rect_of(&out, egui::accesskit::Role::TextInput, "Name");
    click_at(&mut s, &ctx, field.center());
    run_ui(&mut s, &ctx, vec![egui::Event::Text("Ada".into())]);
    run_ui(&mut s, &ctx, vec![egui::Event::Text("m".into())]);
    assert!(vrm::meta_of(&s.doc.scene).is_empty(), "no undo step while typing");
    assert_eq!(s.doc.history.undo_labels().len(), steps);
    run_ui(&mut s, &ctx, vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
    run_ui(&mut s, &ctx, Vec::new());
    assert_eq!(vrm::meta_of(&s.doc.scene)["name"], json!("Adam"));
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1, "one undo step for the whole edit");
    s.doc.undo().unwrap();
    assert!(!s.doc.scene.extensions.data.contains_key(VRM1_KEY));
}

/// Like `run_ui` with a window tall enough for the whole panel.
fn run_tall(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 2400.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn click_tall(s: &mut Studio, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    run_tall(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_tall(s, ctx, vec![press(pos, true)]);
    run_tall(s, ctx, vec![press(pos, false)])
}

#[test]
fn a_combo_box_edit_is_immediate() {
    let (mut s, ctx) = panel_studio();
    run_tall(&mut s, &ctx, Vec::new());
    let out = run_tall(&mut s, &ctx, Vec::new());
    // The combo box is named through its label widget (`labelled_by`).
    let (_, combo) = nodes(&out).iter().find(|(_, n)| n.role() == egui::accesskit::Role::ComboBox && n.value() == Some("Not set (default: prohibited)")).expect("the Modification combo box");
    assert!(!combo.labelled_by().is_empty(), "the combo box is labelled by its caption");
    let b = combo.bounds().unwrap();
    let opened = click_tall(&mut s, &ctx, egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32));
    // AccessKit updates only carry what changed, so look at each frame.
    let find = |out: &egui::FullOutput| nodes(out).iter().find(|(_, n)| n.label() == Some("allowModification")).map(|(_, n)| n.bounds().unwrap());
    let item = find(&opened).or_else(|| (0..3).find_map(|_| find(&run_tall(&mut s, &ctx, Vec::new())))).expect("the choices are listed");
    let pos = egui::pos2(((item.x0 + item.x1) / 2.0) as f32, ((item.y0 + item.y1) / 2.0) as f32);
    click_tall(&mut s, &ctx, pos);
    assert_eq!(vrm::meta_of(&s.doc.scene)["modification"], json!("allowModification"));
}

#[test]
fn the_legacy_notice_shows_the_old_meta_and_converts_nothing() {
    let (mut s, ctx) = panel_studio();
    s.doc.scene.extensions.data.insert(VRM0_KEY.into(), json!({ "meta": { "title": "Old Title", "author": "Old Author", "licenseName": "CC_BY", "texture": { "$bw": "texture" } }, "exporterVersion": "x" }));
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    for want in ["This model has VRM 0.x meta", "title: Old Title", "author: Old Author", "licenseName: CC_BY"] {
        assert!(l.iter().any(|x| x == want), "missing {want:?} in {l:?}");
    }
    assert!(vrm::meta_of(&s.doc.scene).is_empty(), "the 0.x licence is not converted");
    // Once 1.0 meta exists, the notice goes away.
    s.doc.set_vrm_meta_field("name", Some(json!("Ada"))).unwrap();
    let l = labels(&settle(&mut s, &ctx));
    assert!(!l.iter().any(|x| x == "This model has VRM 0.x meta"), "{l:?}");
    // A scene without 0.x data never shows it.
    assert!(!vrm::has_legacy_vrm(&Document::default().scene));
}
