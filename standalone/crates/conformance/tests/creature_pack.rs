//! The example template pack (plugins/examples/creature-pack): data only,
//! loads as a package, and every template generates a valid rig.

mod common;
use bw_conformance::{ConformanceOptions, run};
use bw_core::History;
use bw_ir::{IrScene, IssueLevel};
use bw_plugin_host::Registry;
use bw_templates::{LandmarkPositions, ParamValue, ParamValues, Target, generate, load_dir};
use common::*;
use std::collections::BTreeSet;

fn pack() -> std::path::PathBuf {
    root().join("plugins/examples/creature-pack")
}

fn build(t: &bw_templates::Template, p: &ParamValues) -> (IrScene, bw_templates::Generated) {
    let g = generate(&IrScene::default(), t, p, &LandmarkPositions::new(), Target::NewSkeleton { name: "Rig".into() }).unwrap_or_else(|e| panic!("{}: {e}", t.id));
    let mut s = IrScene::default();
    History::new().execute(&mut s, g.cmd.clone()).expect("apply");
    let errors: Vec<_> = bw_ir::validate(&s).into_iter().filter(|i| i.level == IssueLevel::Error).collect();
    assert!(errors.is_empty(), "{}: {errors:?}", t.id);
    (s, g)
}

#[test]
fn creature_pack_conforms() {
    let mut reg = Registry::default();
    let r = run(&mut reg, &pack(), &ConformanceOptions::default());
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.backend.as_deref(), Some("data"));
    assert_eq!(ids(&r), ["manifest", "load", "options.import", "options.export", "templates", "templates:bat.toml", "templates:centipede.toml"]);
    assert_skip(&r, "options.import");
    assert_skip(&r, "options.export");
    assert!(r.get("templates").unwrap().details[0].starts_with("2 template file(s), 2 loaded"));
    assert!(reg.get("com.example.creature-pack").is_none(), "unloaded after the run");
    assert_portable(&r, &[&pack()]);
}

#[test]
fn templates_generate_with_defaults() {
    let lr = load_dir(&pack().join("templates")).unwrap();
    assert!(lr.is_clean(), "{:?}", lr.errors);
    let ids: Vec<&str> = lr.templates.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["bat", "centipede"]);
    // No clash with the built-in library.
    let builtin = bw_templates::builtin();
    assert!(lr.templates.iter().all(|t| builtin.find(&t.id).is_none()));

    for t in &lr.templates {
        let (s, g) = build(t, &ParamValues::new());
        let sk = s.skeleton(g.skeleton).unwrap();
        assert_eq!(sk.bones.len(), g.created.len());
        let names: BTreeSet<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names.len(), sk.bones.len(), "{}: bone names are unique", t.id);
        assert!(g.modules.iter().all(|m| m.skipped.is_none()), "{}: {:?}", t.id, g.modules);
        assert_eq!(sk.root_count, 1, "{}", t.id);
    }
}

#[test]
fn centipede_scales_with_its_parameters() {
    let lr = load_dir(&pack().join("templates")).unwrap();
    let t = lr.find("centipede").unwrap();
    let count = |pairs: &[(&str, i64)]| {
        let mut p = ParamValues::new();
        for (k, v) in pairs {
            p.set(*k, ParamValue::Int(*v));
        }
        build(t, &p).1.created.len()
    };
    let base = count(&[]);
    // Each extra body segment is one bone; each leg pair is 2 x leg_segments.
    assert_eq!(count(&[("body_segments", 20)]), base + 8);
    assert_eq!(count(&[("leg_pairs", 12)]), base + 2 * 2 * 2);
    assert_eq!(count(&[("leg_pairs", 10), ("leg_segments", 3)]), base + 10 * 2);
    let mut no_antennae = ParamValues::new();
    no_antennae.set("antennae", ParamValue::Bool(false));
    assert_eq!(build(t, &no_antennae).1.created.len(), base - 4);

    let bat = lr.find("bat").unwrap();
    let mut p = ParamValues::new();
    p.set("finger_count", ParamValue::Int(5));
    let five = build(bat, &p).1.created.len();
    assert_eq!(five, build(bat, &ParamValues::new()).1.created.len() + 2 * 2 * 2, "two more fingers per wing, 2 segments each");
}
