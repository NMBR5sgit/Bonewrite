#![allow(dead_code)]

use bw_core::{Cmd, History};
use bw_ir::{BoneSide, IrBone, IrScene, IrSkeleton, IssueLevel};
use bw_templates::{Generated, LandmarkPositions, ParamValue, ParamValues, Target, Template, builtin, generate};

pub fn template(id: &str) -> Template {
    let r = builtin();
    assert!(r.errors.is_empty(), "built-in errors: {:?}", r.errors);
    r.templates.into_iter().find(|t| t.id == id).unwrap_or_else(|| panic!("no built-in '{id}'"))
}

pub fn params(pairs: &[(&str, ParamValue)]) -> ParamValues {
    let mut p = ParamValues::new();
    for (k, v) in pairs {
        p.set(*k, v.clone());
    }
    p
}

pub fn gen_new(t: &Template, p: &ParamValues, lm: &LandmarkPositions) -> Generated {
    generate(&IrScene::default(), t, p, lm, Target::NewSkeleton { name: "Rig".into() }).unwrap_or_else(|e| panic!("{}: {e}", t.id))
}

/// Apply through the history and return the resulting scene.
pub fn applied(scene: &IrScene, g: &Generated) -> IrScene {
    let mut s = scene.clone();
    let mut h = History::new();
    h.execute(&mut s, g.cmd.clone()).expect("apply");
    s
}

pub fn skeleton(s: &IrScene, id: u32) -> &IrSkeleton {
    s.skeleton(id).expect("skeleton")
}

pub fn bone<'a>(sk: &'a IrSkeleton, name: &str) -> &'a IrBone {
    sk.bones.iter().find(|b| b.name == name).unwrap_or_else(|| panic!("no bone '{name}' in {:?}", sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>()))
}

pub fn has(sk: &IrSkeleton, name: &str) -> bool {
    sk.bones.iter().any(|b| b.name == name)
}

pub fn head_tail(s: &IrScene, sk: &IrSkeleton, name: &str) -> ([f64; 3], [f64; 3]) {
    let _ = s;
    let i = sk.bones.iter().position(|b| b.name == name).expect("bone");
    let w = sk.world_rest_matrices()[i];
    (bw_core::rig_tools::head_of(&w), bw_core::rig_tools::tail_of(&w, sk.bones[i].length))
}

pub fn errors(s: &IrScene) -> Vec<String> {
    bw_ir::validate(s).into_iter().filter(|i| i.level == IssueLevel::Error).map(|i| format!("{}: {}", i.code, i.message)).collect()
}

pub fn json(c: &Cmd) -> String {
    serde_json::to_string(c).expect("serialise")
}

pub fn scene_json(s: &IrScene) -> String {
    serde_json::to_string(s).expect("serialise")
}

pub fn side_count(sk: &IrSkeleton, side: BoneSide) -> usize {
    sk.bones.iter().filter(|b| b.side == side).count()
}
