mod common;

use bw_core::History;
use bw_ir::IrScene;
use bw_templates::{LandmarkPositions, builtin};
use common::*;

const FAMILIES: [&str; 13] = ["biped", "quadruped", "bird", "dragon", "arachnid", "snake", "fish", "tentacle", "mech_arm", "vehicle", "robot", "face", "generic_limbs"];

#[test]
fn all_required_builtins_load() {
    let r = builtin();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    for id in FAMILIES {
        assert!(r.find(id).is_some(), "missing {id}");
    }
}

#[test]
fn every_builtin_generates_validates_and_undoes_exactly() {
    for t in builtin().templates {
        let scene = IrScene::default();
        let g = gen_new(&t, &common::params(&[]), &LandmarkPositions::new());
        assert!(!g.created.is_empty(), "{} made no bones", t.id);
        let mut s = scene.clone();
        let mut h = History::new();
        let before = scene_json(&s);
        h.execute(&mut s, g.cmd.clone()).unwrap_or_else(|e| panic!("{}: {e:?}", t.id));
        let errs = errors(&s);
        assert!(errs.is_empty(), "{}: {errs:?}", t.id);
        assert_eq!(skeleton(&s, g.skeleton).bones.len(), g.created.len(), "{}", t.id);
        let after = scene_json(&s);
        assert!(h.undo(&mut s).expect("undo"));
        assert_eq!(scene_json(&s), before, "{} undo is not exact", t.id);
        assert!(h.redo(&mut s).expect("redo"));
        assert_eq!(scene_json(&s), after, "{} redo differs", t.id);
        assert!(h.undo(&mut s).expect("undo again"), "{} must be a single step", t.id);
        assert!(!h.undo(&mut s).expect("nothing left"), "{} produced more than one undo step", t.id);
    }
}

#[test]
fn builtin_generation_is_deterministic() {
    for t in builtin().templates {
        let a = json(&gen_new(&t, &common::params(&[]), &LandmarkPositions::new()).cmd);
        let b = json(&gen_new(&t, &common::params(&[]), &LandmarkPositions::new()).cmd);
        assert_eq!(a, b, "{}", t.id);
    }
}

#[test]
fn builtin_notes_are_not_errors_but_are_reported() {
    // Notes exist as data; they must never be dropped silently.
    let t = template("biped");
    let g = gen_new(&t, &common::params(&[]), &LandmarkPositions::new());
    assert_eq!(g.modules.len(), t.modules.len());
}
