//! ADR-0066 slice 1 acceptance tests ("bring your own model"): a
//! `bonewrite.suggestion/1` JSON document becomes an editable, measured
//! `skeleton.learned` proposal. The suggestions are generated here from the
//! CC0 fixtures' own reference rigs (skeleton and skin stripped first), so
//! everything runs on CPU with no network and no ML dependency.
//!
//! Test 9 (no-suggestion regression) is `propose_golden.rs`; test 10 (CLI and
//! MCP parity) is `crates/mcp/tests/learned_parity.rs`.

use bw_autorig::corpus::ReferenceRig;
use bw_autorig::eval::{EvalSettings, score_scene_skeleton, score_weights};
use bw_autorig::learned::{self, DISCLAIMER, LearnedSettings, PROPOSAL_ID, PROVENANCE_KEY, SuggestionInput, WEIGHTS_ID, WEIGHTS_REJECTED, intake};
use bw_autorig::suite::{KINDS, propose_with};
use bw_autorig::{AutoError, Confidence, Limits, Proposal, ProposalKind};
use bw_cli::{EXIT_AUTOMATION, EXIT_OK, run};
use bw_ir::{IrRig, IrScene, MeshId};
use bw_plugin_host::{OpOptions, Trust};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const FIXTURES: [&str; 2] = ["quadruped_skeleton.glb", "snake_16bone.glb"];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

/// A joint of the reference rig, in world space.
#[derive(Clone)]
struct Joint {
    name: String,
    pos: [f64; 3],
    parent: Option<usize>,
}

/// A fixture with its skeleton, skin, clips and rig removed, plus what was
/// removed: the reference joints and the original sparse weights.
struct Stripped {
    scene: IrScene,
    mesh: MeshId,
    joints: Vec<Joint>,
    /// `(vertex, joint, w)` from the original skin.
    weights: Vec<(u32, usize, f32)>,
    diag: f64,
}

fn strip(name: &str) -> Stripped {
    let (reg, failed) = bw_builtins::registry(Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    let mut scene = reg.import(&fixture(name), OpOptions::default()).unwrap_or_else(|e| panic!("import {name}: {e}")).scene;
    let skinned = scene.meshes.iter().find(|m| m.skin.is_some() && m.indices.len() >= 3).expect("a skinned mesh");
    let mesh = skinned.id;
    let skin = skinned.skin.clone().unwrap();
    let sk = scene.skeleton(skin.skeleton).expect("the skin's skeleton").clone();
    let joints: Vec<Joint> = sk
        .bones
        .iter()
        .zip(sk.world_bind_matrices())
        .map(|(b, w)| Joint { name: b.name.clone(), pos: [w[12], w[13], w[14]], parent: usize::try_from(b.parent_index).ok() })
        .collect();
    let weights =
        skin.influences_per_vertex.iter().enumerate().flat_map(|(v, list)| list.iter().map(move |i| (v as u32, i.bone_index as usize, i.weight))).collect();
    scene.skeletons.clear();
    scene.animations.clear();
    scene.rig = IrRig::default();
    for m in &mut scene.meshes {
        m.skin = None;
    }
    for n in &mut scene.nodes {
        n.skeleton = None;
    }
    let m = scene.mesh(mesh).unwrap();
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    let world = scene.nodes.iter().find(|n| n.mesh == Some(mesh)).map_or(bw_math::IDENTITY, |n| bw_core::ops::node_world(&scene, n.id));
    for p in &m.positions {
        let q = bw_math::mat4_transform_point(&world, [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]);
        for k in 0..3 {
            lo[k] = lo[k].min(q[k]);
            hi[k] = hi[k].max(q[k]);
        }
    }
    let diag = bw_math::length(bw_math::sub(hi, lo));
    Stripped { scene, mesh, joints, weights, diag }
}

fn provenance() -> Value {
    json!({ "tool": "echo-rigger", "tool_version": "0.1", "model": "test-model-v1", "model_sha256": "ab12cd34", "model_licence": "CC0-1.0", "runtime": "cpu" })
}

fn suggestion(s: &Stripped, joints: &[Joint], weights: Option<Vec<Value>>) -> Value {
    let mut d = json!({
        "schema": learned::SCHEMA,
        "mesh": s.mesh,
        "space": "world",
        "joints": joints.iter().map(|j| json!({ "name": j.name, "position": j.pos, "parent": j.parent })).collect::<Vec<_>>(),
        "provenance": provenance(),
    });
    if let Some(w) = weights {
        d["weights"] = Value::Array(w);
    }
    d
}

fn reference(s: &Stripped, joints: &[Joint]) -> ReferenceRig {
    let chains = joints.iter().filter_map(|j| j.parent.map(|p| vec![joints[p].name.clone(), j.name.clone()])).collect();
    ReferenceRig {
        joints: joints.iter().map(|j| (j.name.clone(), j.pos)).collect(),
        chains,
        landmarks: vec![],
        symmetry: None,
        expected_kind: Some(ProposalKind::Skeleton),
        size: s.diag,
        mechanical: vec![],
    }
}

/// The reference joints without zero-length ones (merged into their parent).
fn kept_joints(s: &Stripped) -> Vec<Joint> {
    let merged: Vec<bool> = s.joints.iter().map(|j| j.parent.is_some_and(|q| bw_math::length(bw_math::sub(j.pos, s.joints[q].pos)) <= 1e-5 * s.diag)).collect();
    let mut index = vec![usize::MAX; s.joints.len()];
    let mut out = Vec::new();
    for (i, j) in s.joints.iter().enumerate().filter(|(i, _)| !merged[*i]) {
        index[i] = out.len();
        out.push(j.clone());
    }
    for j in &mut out {
        let mut q = j.parent;
        while let Some(i) = q.filter(|&i| merged[i]) {
            q = s.joints[i].parent;
        }
        j.parent = q.map(|i| index[i]);
    }
    out
}

fn settings() -> LearnedSettings {
    LearnedSettings::default()
}

fn input(doc: &Value, use_suggested_weights: bool) -> SuggestionInput {
    SuggestionInput { json: doc.to_string(), settings: LearnedSettings { use_suggested_weights, ..LearnedSettings::default() } }
}

fn apply(scene: &mut IrScene, p: &Proposal) -> bw_core::Cmd {
    p.cmd.clone().apply(scene).unwrap_or_else(|e| panic!("applying {}: {}: {}", p.id, e.code, e.message))
}

fn find<'a>(out: &'a bw_autorig::suite::SuiteOutput, id: &str) -> Option<&'a Proposal> {
    out.proposals.iter().find(|p| p.id == id)
}

/// Seeded jitter: every coordinate moves by up to `amount` (xorshift).
fn jitter(joints: &[Joint], amount: f64, seed: u64) -> Vec<Joint> {
    let mut x = seed;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    };
    joints.iter().map(|j| Joint { pos: [j.pos[0] + amount * next(), j.pos[1] + amount * next(), j.pos[2] + amount * next()], ..j.clone() }).collect()
}

fn learned_skeleton(scene: &IrScene) -> &bw_ir::IrSkeleton {
    scene.skeletons.iter().find(|k| k.bones.iter().any(|b| b.extensions.contains_key(PROVENANCE_KEY))).expect("the learned skeleton")
}

// 1. Round trip.
#[test]
fn t1_round_trip_reproduces_the_reference_rig() {
    for name in FIXTURES {
        let s = strip(name);
        let doc = suggestion(&s, &s.joints, None);
        let p = intake(&s.scene, None, &doc.to_string(), &settings(), &Limits::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        // A reference joint at its parent's position (a zero-length bone, as
        // the quadruped's tail has) is merged into the parent.
        let kept = kept_joints(&s);
        assert_eq!(p.metric("learned.merged_joints"), Some((s.joints.len() - kept.len()) as f64), "{name}: {:?}", p.warnings);
        // The reference rig itself measures well.
        assert_eq!(p.level(), Confidence::High, "{name}: {} {:?}", p.confidence, p.metrics);
        let mut scene = s.scene.clone();
        apply(&mut scene, &p);
        let sk = learned_skeleton(&scene);
        let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
        let want: Vec<&str> = kept.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, want, "{name}: names");
        let parents: Vec<Option<&str>> = sk.bones.iter().map(|b| usize::try_from(b.parent_index).ok().map(|i| sk.bones[i].name.as_str())).collect();
        let want: Vec<Option<&str>> = kept.iter().map(|j| j.parent.map(|q| kept[q].name.as_str())).collect();
        assert_eq!(parents, want, "{name}: structure");
        let score = score_scene_skeleton(&scene, sk.id, Some(s.mesh), &reference(&s, &kept)).unwrap();
        assert_eq!(score.matched, kept.len(), "{name}");
        assert!(score.mean_error <= 1e-5, "{name}: mean error {}", score.mean_error);
        // Classic weights on the proposed skeleton pass check_skin.
        let out = propose_with(&scene, Some(s.mesh), &["weights"], None, &Limits::default()).unwrap();
        let w = find(&out, "weights.auto").unwrap_or_else(|| panic!("{name}: no weights.auto: {:?}", out.failures));
        apply(&mut scene, w);
        let sk = learned_skeleton(&scene).id;
        let ws = score_weights(&scene, s.mesh, sk, &EvalSettings::default()).unwrap();
        assert_eq!(ws.check_errors, 0, "{name}: {ws:?}");
    }
}

// 2. Noise.
#[test]
fn t2_jittered_joints_still_apply_with_bounded_error() {
    for name in FIXTURES {
        let s = strip(name);
        let noisy = jitter(&s.joints, 0.02 * s.diag / 3f64.sqrt(), 0x9e37_79b9_7f4a_7c15);
        let p = intake(&s.scene, None, &suggestion(&s, &noisy, None).to_string(), &settings(), &Limits::default()).unwrap();
        assert!(p.confidence >= 0.4, "{name}: confidence {} ({:?})", p.confidence, p.metrics);
        let mut scene = s.scene.clone();
        apply(&mut scene, &p);
        let score = score_scene_skeleton(&scene, learned_skeleton(&scene).id, Some(s.mesh), &reference(&s, &kept_joints(&s))).unwrap();
        assert!(score.mean_error <= 0.03, "{name}: mean error {}", score.mean_error);
    }
}

fn unsuitable(s: &Stripped, doc: &str, ls: &LearnedSettings) -> String {
    let before = s.scene.clone();
    let e = intake(&s.scene, None, doc, ls, &Limits::default()).expect_err("must be rejected");
    // Through the suite: recorded as a failure, every other analyser still runs.
    let out = propose_with(&s.scene, None, &KINDS, Some(&SuggestionInput { json: doc.to_string(), settings: ls.clone() }), &Limits::default()).unwrap();
    assert!(find(&out, PROPOSAL_ID).is_none());
    assert!(out.failures.iter().any(|(k, _)| k == "learned"), "{:?}", out.failures);
    assert!(find(&out, "skeleton.curve").is_some());
    assert_eq!(s.scene, before, "no scene change");
    match e {
        AutoError::Unsuitable(m) => m,
        other => panic!("expected Unsuitable, got {other:?}"),
    }
}

// 3. Hostile input.
#[test]
fn t3_hostile_input_is_rejected_with_the_json_path() {
    let s = strip("snake_16bone.glb");
    let good = suggestion(&s, &s.joints, None);
    let text = good.to_string();
    // NaN, as some JSON writers emit it.
    let nan = text.replacen(&format!("[{},", json!(s.joints[3].pos[0])), "[NaN,", 1);
    assert_ne!(nan, text);
    let m = unsuitable(&s, &nan, &settings());
    assert!(m.starts_with("$.joints[3].position[0]: not a finite number (NaN)"), "{m}");
    // Parent cycle.
    let mut d = good.clone();
    d["joints"][0]["parent"] = json!(2);
    let m = unsuitable(&s, &d.to_string(), &settings());
    assert!(m.starts_with("$.joints[0].parent: parent cycle"), "{m}");
    // Parent out of range.
    let mut d = good.clone();
    d["joints"][4]["parent"] = json!(999);
    let m = unsuitable(&s, &d.to_string(), &settings());
    assert!(m.starts_with("$.joints[4].parent: index 999 is out of range"), "{m}");
    // 0 joints.
    let mut d = good.clone();
    d["joints"] = json!([]);
    assert!(unsuitable(&s, &d.to_string(), &settings()).starts_with("$.joints: no joints"));
    // More than the joint limit.
    let small = LearnedSettings { max_suggested_joints: 4, ..settings() };
    let m = unsuitable(&s, &text, &small);
    assert!(m.starts_with("$.joints: ") && m.contains("exceed the limit of 4"), "{m}");
    // Unknown schema.
    let mut d = good.clone();
    d["schema"] = json!("bonewrite.suggestion/99");
    assert!(unsuitable(&s, &d.to_string(), &settings()).starts_with("$.schema: unknown schema"));
    // Duplicate names are not an error: made unique, with a warning.
    let mut dup = s.joints.clone();
    for j in &mut dup {
        j.name = "bone".into();
    }
    let p = intake(&s.scene, None, &suggestion(&s, &dup, None).to_string(), &settings(), &Limits::default()).unwrap();
    let names: Vec<&str> = p.preview.bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names[..3], ["bone", "bone_2", "bone_3"]);
    assert!(p.warnings.iter().any(|w| w.contains("duplicate joint name(s) made unique with _N suffixes")), "{:?}", p.warnings);
    // Unknown fields are warnings, never silent loss.
    let mut d = good.clone();
    d["extra"] = json!(1);
    d["joints"][0]["radius"] = json!(0.1);
    let p = intake(&s.scene, None, &d.to_string(), &settings(), &Limits::default()).unwrap();
    assert!(p.warnings.iter().any(|w| w.starts_with("$.extra: unknown field")), "{:?}", p.warnings);
    assert!(p.warnings.iter().any(|w| w.starts_with("$.joints[0].radius: unknown field")), "{:?}", p.warnings);
}

/// Fuzz-style: every truncation of a valid document is rejected or accepted
/// without a panic, and the same prefix always gives the same answer.
#[test]
fn t3_truncated_documents_never_panic() {
    let s = strip("snake_16bone.glb");
    let text = suggestion(&s, &s.joints, Some(vec![json!({ "vertex": 0, "joint": 0, "w": 1.0 })])).to_string();
    let ls = settings();
    let step = (text.len() / 300).max(1);
    for cut in (0..text.len()).step_by(step).chain([text.len() - 1]) {
        let Some(prefix) = text.get(..cut) else { continue };
        let a = learned::parse(prefix, &ls).map(|x| x.fingerprint);
        let b = learned::parse(prefix, &ls).map(|x| x.fingerprint);
        assert_eq!(a, b, "cut {cut}");
        if let Err(AutoError::Unsuitable(m)) = &a {
            assert!(m.starts_with('$'), "cut {cut}: {m}");
        }
    }
    for junk in
        ["", "null", "[]", "\"x\"", "{", "{\"schema\":", "\u{feff}{}", "{\"schema\":\"bonewrite.suggestion/1\",\"joints\":[{\"position\":[1e999,0,0]}]}"]
    {
        assert!(learned::parse(junk, &ls).is_err(), "{junk}");
    }
}

// 4. Lying model.
#[test]
fn t4_a_confident_model_cannot_outrank_a_better_skeleton() {
    for name in FIXTURES {
        let s = strip(name);
        let lying: Vec<Joint> = s
            .joints
            .iter()
            .enumerate()
            .map(|(i, j)| if i % 2 == 1 { Joint { pos: [j.pos[0] + 2.0 * s.diag, j.pos[1] + 2.0 * s.diag, j.pos[2]], ..j.clone() } } else { j.clone() })
            .collect();
        let mut doc = suggestion(&s, &lying, None);
        for j in doc["joints"].as_array_mut().unwrap() {
            j["confidence"] = json!(1.0);
        }
        let out = propose_with(&s.scene, None, &KINDS, Some(&input(&doc, false)), &Limits::default()).unwrap();
        let p = find(&out, PROPOSAL_ID).expect("still proposed");
        assert!(p.confidence < 0.4 && p.level() == Confidence::Low, "{name}: {} {:?}", p.confidence, p.metrics);
        assert_eq!(p.metric("learned.model_confidence"), Some(1.0));
        assert!(p.warnings.iter().any(|w| w.contains("joints_inside")), "{name}: {:?}", p.warnings);
        let pos = |id: &str| out.proposals.iter().position(|p| p.id == id).unwrap_or_else(|| panic!("{name}: no {id}"));
        assert!(pos("skeleton.curve") < pos(PROPOSAL_ID), "{name}: ranks above the curve skeleton");
    }
}

// 5. Weights opt-in.
#[test]
fn t5_suggested_weights_are_used_only_when_valid() {
    let s = strip("snake_16bone.glb");
    let sparse: Vec<Value> = s.weights.iter().map(|(v, j, w)| json!({ "vertex": v, "joint": j, "w": w })).collect();
    let doc = suggestion(&s, &s.joints, Some(sparse.clone()));
    let inp = input(&doc, true);
    let out = propose_with(&s.scene, None, &KINDS, Some(&inp), &Limits::default()).unwrap();
    let mut scene = s.scene.clone();
    apply(&mut scene, find(&out, PROPOSAL_ID).unwrap());
    let out = propose_with(&scene, Some(s.mesh), &KINDS, Some(&inp), &Limits::default()).unwrap();
    assert!(find(&out, PROPOSAL_ID).is_none(), "an applied suggestion is not proposed again");
    let w = find(&out, WEIGHTS_ID).unwrap_or_else(|| panic!("no {WEIGHTS_ID}: {:?}", out.failures));
    assert_eq!(w.kind, ProposalKind::Weights);
    assert_eq!(w.warnings[0], DISCLAIMER);
    assert!(find(&out, "weights.auto").is_some(), "the classic weights stay available");
    apply(&mut scene, w);
    let ws = score_weights(&scene, s.mesh, learned_skeleton(&scene).id, &EvalSettings::default()).unwrap();
    assert_eq!(ws.check_errors, 0, "{ws:?}");

    // Weights for a different vertex count: rejected, classic solver, the
    // skeleton is still proposed.
    let n = s.scene.mesh(s.mesh).unwrap().positions.len() as u64;
    let mut wrong = sparse;
    wrong.push(json!({ "vertex": n + 10, "joint": 0, "w": 1.0 }));
    let inp = input(&suggestion(&s, &s.joints, Some(wrong)), true);
    let out = propose_with(&s.scene, None, &KINDS, Some(&inp), &Limits::default()).unwrap();
    let p = find(&out, PROPOSAL_ID).expect("skeleton still proposed");
    assert!(p.warnings.iter().any(|w| w.starts_with(WEIGHTS_REJECTED) && w.contains("different mesh")), "{:?}", p.warnings);
    let mut scene = s.scene.clone();
    apply(&mut scene, p);
    let out = propose_with(&scene, Some(s.mesh), &KINDS, Some(&inp), &Limits::default()).unwrap();
    assert!(find(&out, WEIGHTS_ID).is_none());
    let classic = find(&out, "weights.auto").expect("classic weights");
    assert!(classic.warnings.iter().any(|w| w.starts_with(WEIGHTS_REJECTED)), "{:?}", classic.warnings);
    assert!(out.failures.iter().any(|(k, why)| k == "learned" && why.contains(WEIGHTS_REJECTED)), "{:?}", out.failures);

    // Weights leaving more than 1 % of the vertices empty are rejected too.
    let half: Vec<Value> = s.weights.iter().filter(|(v, _, _)| v % 2 == 0).map(|(v, j, w)| json!({ "vertex": v, "joint": j, "w": w })).collect();
    let inp = input(&suggestion(&s, &s.joints, Some(half)), true);
    let mut scene = s.scene.clone();
    apply(&mut scene, find(&propose_with(&s.scene, None, &KINDS, Some(&inp), &Limits::default()).unwrap(), PROPOSAL_ID).unwrap());
    let out = propose_with(&scene, Some(s.mesh), &KINDS, Some(&inp), &Limits::default()).unwrap();
    assert!(find(&out, WEIGHTS_ID).is_none());
    assert!(find(&out, "weights.auto").unwrap().warnings.iter().any(|w| w.contains("more than 1 %")));
}

// 6. Determinism.
#[test]
fn t6_same_json_and_reordered_fields_give_identical_proposals() {
    let s = strip("quadruped_skeleton.glb");
    let doc = suggestion(&s, &s.joints, None);
    let ser = |text: &str| serde_json::to_string(&intake(&s.scene, None, text, &settings(), &Limits::default()).unwrap()).unwrap();
    let a = ser(&doc.to_string());
    assert_eq!(a, ser(&doc.to_string()));
    // The same document written by hand with every object's keys reversed
    // and extra whitespace.
    let joints: Vec<String> =
        s.joints.iter().map(|j| format!("{{ \"parent\" : {}, \"position\": {}, \"name\": {} }}", json!(j.parent), json!(j.pos), json!(j.name))).collect();
    let p = provenance();
    let prov: Vec<String> =
        ["runtime", "model_licence", "model_sha256", "model", "tool_version", "tool"].iter().map(|k| format!("\"{k}\": {}", p[*k])).collect();
    let reordered = format!(
        "{{\n  \"provenance\": {{ {} }},\n  \"joints\": [{}],\n  \"space\": \"world\",\n  \"mesh\": {},\n  \"schema\": \"{}\"\n}}",
        prov.join(", "),
        joints.join(",\n"),
        s.mesh,
        learned::SCHEMA
    );
    assert_eq!(a, ser(&reordered));
}

// 7. Undo.
#[test]
fn t7_apply_then_undo_restores_the_scene_exactly() {
    for name in FIXTURES {
        let s = strip(name);
        let p = intake(&s.scene, None, &suggestion(&s, &s.joints, None).to_string(), &settings(), &Limits::default()).unwrap();
        let mut scene = s.scene.clone();
        let inverse = apply(&mut scene, &p);
        assert_ne!(scene, s.scene);
        inverse.apply(&mut scene).unwrap();
        assert_eq!(scene, s.scene, "{name}");
    }
}

// 8. Provenance.
#[test]
fn t8_provenance_is_in_the_evidence_and_survives_the_project() {
    let s = strip("quadruped_skeleton.glb");
    let p = intake(&s.scene, None, &suggestion(&s, &s.joints, None).to_string(), &settings(), &Limits::default()).unwrap();
    for want in ["tool: echo-rigger", "model: test-model-v1", "model sha256: ab12cd34", "model licence (as declared by the tool): CC0-1.0"] {
        assert!(p.evidence.iter().any(|e| e == want), "{want}: {:?}", p.evidence);
    }
    assert_eq!(p.warnings[0], DISCLAIMER);
    let mut scene = s.scene.clone();
    apply(&mut scene, &p);
    let bytes = bw_project::save_to_bytes(&scene).unwrap();
    let (back, _) = bw_project::load_from_bytes(&bytes).unwrap();
    let sk = learned_skeleton(&back);
    let root = sk.bones.iter().find(|b| b.parent_index < 0).unwrap();
    let v = &root.extensions[PROVENANCE_KEY];
    assert_eq!(
        (v["tool"].as_str(), v["model"].as_str(), v["model_sha256"].as_str(), v["model_licence"].as_str()),
        (Some("echo-rigger"), Some("test-model-v1"), Some("ab12cd34"), Some("CC0-1.0"))
    );
    assert_eq!(v["schema"], learned::SCHEMA);
    assert!(sk.bones.iter().all(|b| b.semantic_tags.iter().any(|t| t == learned::TAG)));
}

/// The CLI surface: `--suggest` implies `--propose all`, `--apply
/// skeleton.learned` works, and a bad file is a reported automation error.
#[test]
fn cli_suggest_flag_proposes_and_applies() {
    let s = strip("snake_16bone.glb");
    let dir = std::env::temp_dir().join(format!("bw_cli_learned_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let project = dir.join("snake.bonewrite");
    bw_project::save(&s.scene, &project).unwrap();
    let file = dir.join("s.json");
    std::fs::write(&file, suggestion(&s, &s.joints, None).to_string()).unwrap();
    let store = dir.join("store");
    let call = |extra: &[&str]| {
        let mut args: Vec<String> =
            ["--import", &project.to_string_lossy(), "--report", "json", "--plugins-root", &store.to_string_lossy()].iter().map(|x| x.to_string()).collect();
        args.extend(extra.iter().map(|x| x.to_string()));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(args, &mut out, &mut err);
        (code, serde_json::from_slice::<Value>(&out).unwrap_or(Value::Null), String::from_utf8_lossy(&err).into_owned())
    };
    let f = file.to_string_lossy().into_owned();
    let (code, rep, err) = call(&["--suggest", &f, "--apply", PROPOSAL_ID]);
    assert_eq!(code, EXIT_OK, "{err}");
    let ids: Vec<&str> = rep["automation"]["runs"][0]["proposals"].as_array().unwrap().iter().filter_map(|p| p["id"].as_str()).collect();
    assert!(ids.contains(&PROPOSAL_ID) && ids.contains(&"skeleton.curve"), "{ids:?}");
    assert_eq!(rep["automation"]["applied"][0]["id"], PROPOSAL_ID);
    let missing = dir.join("missing.json").to_string_lossy().into_owned();
    let (code, _, err) = call(&["--suggest", &missing]);
    assert_eq!(code, EXIT_AUTOMATION, "{err}");
    assert!(err.contains("--suggest: cannot read"), "{err}");
    let (code, _, err) = call(&["--use-suggested-weights"]);
    assert_ne!(code, EXIT_OK);
    assert!(err.contains("--use-suggested-weights needs --suggest"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
