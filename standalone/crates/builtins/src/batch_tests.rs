//! Batch export core (ADR-0069) over real fixtures and the real registry.

use super::*;
use bw_plugin_host::Trust;
use serde_json::json;

fn reg() -> Registry {
    let (reg, failed) = crate::registry(Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    reg
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_batch_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn targets(list: &[(&str, Option<&str>)]) -> Vec<ResolvedTarget> {
    let t: Vec<Target> = list.iter().map(|(f, p)| Target::new(f, *p)).collect();
    resolve_targets(&t, None)
}

#[test]
fn patterns_expand_and_reject_unsafe_or_ambiguous_names() {
    assert_eq!(expand_pattern(DEFAULT_PATTERN, "hero", "unity", "fbx").unwrap(), PathBuf::from("hero_unity.fbx"));
    assert_eq!(expand_pattern("{profile}/{name}.{ext}", "hero", "web", "glb").unwrap(), PathBuf::from("web").join("hero.glb"));
    assert_eq!(expand_pattern("{name}.GLB", "a", "none", "glb").unwrap(), PathBuf::from("a.GLB"), "extension case is free");
    for (bad, why) in [
        ("{name}.{format}", "unknown placeholder"),
        ("{name.{ext}", "without"),
        ("name}.{ext}", "without"),
        ("../{name}.{ext}", "inside the output folder"),
        ("/abs/{name}.{ext}", "inside the output folder"),
        ("{name}.fbx", "must end with .{ext}"),
        ("{name}", "must end with .{ext}"),
        ("a:b.{ext}", "not allowed"),
        ("", "empty"),
    ] {
        let e = expand_pattern(bad, "hero", "unity", "glb").unwrap_err();
        assert!(e.contains(why), "{bad}: {e}");
    }
}

#[test]
fn glob_matches_file_names_only() {
    assert!(glob_match("*.glb", "chain_3bone.glb"));
    assert!(glob_match("*.GLB", "chain_3bone.glb"));
    assert!(glob_match("c?ain*.glb", "chain_3bone.glb"));
    assert!(!glob_match("*.glb", "chain_3bone.fbx"));
    assert!(!glob_match("chain", "chain_3bone.glb"));
}

#[test]
fn target_lists_keep_unknown_fields_and_refuse_newer_schemas() {
    let v = json!({
        "schema": TARGETS_SCHEMA, "pattern": "{name}.{ext}", "output_dir": "out", "future": [1, 2],
        "targets": [{ "format": "glb", "profile": "web", "lod": 2 }, { "format": "fbx", "export_options": { "a": 1 } }]
    });
    let (list, notes) = TargetList::from_value(&v).unwrap();
    assert_eq!(list.targets.len(), 2);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes.iter().any(|n| n.contains("'future'")) && notes.iter().any(|n| n.contains("target 1 field 'lod'")));
    assert_eq!(list.to_value(), v, "written back unchanged, unknown fields included");
    let e = TargetList::from_value(&json!({ "schema": "bonewrite.export-targets/2", "targets": [] })).unwrap_err();
    assert!(e.contains("newer"), "{e}");
    assert!(TargetList::from_value(&json!({ "schema": "x/1" })).is_err());
    let e = TargetList::from_value(&json!({ "schema": TARGETS_SCHEMA, "targets": [{ "format": ".glb" }] })).unwrap_err();
    assert!(e.contains("target 1"), "{e}");
    let e = TargetList::from_value(&json!({ "schema": TARGETS_SCHEMA, "pattern": "{name}.{oops}" })).unwrap_err();
    assert!(e.contains("unknown placeholder"), "{e}");
    let defaults = TargetList::from_value(&json!({ "schema": TARGETS_SCHEMA })).unwrap().0;
    assert_eq!(defaults, TargetList::default());
}

#[test]
fn a_list_stored_in_the_scene_round_trips_through_a_project_file() {
    let tmp = Tmp::new("project");
    let list = TargetList { targets: vec![Target::new("glb", Some("godot")), Target::new("FBX", None)], ..Default::default() };
    let mut scene = IrScene::default();
    list.store_cmd().apply(&mut scene).unwrap();
    let file = tmp.0.join("p.bonewrite");
    bw_project::save(&scene, &file).unwrap();
    let (back, report) = bw_project::load(&file).unwrap();
    assert_eq!(report.prominent().count(), 0, "{}", report.to_text());
    let (got, notes) = TargetList::from_scene(&back).unwrap().unwrap();
    assert_eq!((got, notes.len()), (list.clone(), 0));
    assert_eq!(list.targets[1].format, "fbx", "formats are stored lower case without the dot");
    assert_eq!(resolve_list(&file.to_string_lossy(), None).unwrap().0, list);
}

#[test]
fn presets_save_list_and_resolve() {
    let tmp = Tmp::new("presets");
    let dir = tmp.0.join(PRESET_DIR);
    let mut list = TargetList::default();
    list.targets.push(Target::new("glb", Some("web")));
    let p = save_preset(&dir, "engines", &list).unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().ends_with("}\n"));
    assert!(save_preset(&dir, "bad name", &list).is_err());
    std::fs::write(dir.join("broken.json"), "{").unwrap();
    let (ok, failed) = list_presets(&dir);
    assert_eq!(ok.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["engines"]);
    assert_eq!(failed.len(), 1);
    assert_eq!(resolve_list("engines", Some(&dir)).unwrap().0, list);
    assert_eq!(resolve_list(&p.to_string_lossy(), None).unwrap().0, list);
    assert!(resolve_list("nothing", Some(&dir)).unwrap_err().contains("known: engines"));
}

#[test]
fn inputs_from_folders_and_wildcards_are_sorted_and_filtered() {
    let tmp = Tmp::new("inputs");
    for f in ["quadruped_skeleton.glb", "chain_3bone.glb", "cylinder_2bone.fbx"] {
        std::fs::copy(fixture(f), tmp.0.join(f)).unwrap();
    }
    std::fs::write(tmp.0.join("notes.txt"), "not a model").unwrap();
    std::fs::create_dir_all(tmp.0.join("sub")).unwrap();
    std::fs::copy(fixture("snake_16bone.glb"), tmp.0.join("sub/snake_16bone.glb")).unwrap();
    let r = reg();
    let names = |v: Vec<PathBuf>| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(names(collect_inputs(&r, std::slice::from_ref(&tmp.0)).unwrap()), ["chain_3bone.glb", "cylinder_2bone.fbx", "quadruped_skeleton.glb"]);
    assert_eq!(names(collect_inputs(&r, &[tmp.0.join("*.glb")]).unwrap()), ["chain_3bone.glb", "quadruped_skeleton.glb"]);
    let both = collect_inputs(&r, &[tmp.0.join("quadruped_skeleton.glb"), tmp.0.join("*.glb"), tmp.0.join("sub")]).unwrap();
    assert_eq!(names(both), ["chain_3bone.glb", "quadruped_skeleton.glb", "snake_16bone.glb"], "sorted by path, duplicates once");
    assert!(collect_inputs(&r, &[tmp.0.join("*.usd")]).unwrap_err().contains("matches no file"));
    let empty = tmp.0.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(collect_inputs(&r, &[empty]).unwrap_err().contains("no file an importer reads"));
}

#[test]
fn every_input_goes_to_every_target_and_failures_do_not_stop_the_rest() {
    let tmp = Tmp::new("run");
    let broken = tmp.0.join("broken.glb");
    std::fs::write(&broken, b"glTF but not really").unwrap();
    let r = reg();
    let sources = vec![Source::File(fixture("chain_3bone.glb")), Source::File(broken.clone()), Source::File(fixture("cylinder_2bone.glb"))];
    let t = targets(&[("glb", None), ("fbx", Some("unity")), ("xyz", None), ("usda", Some("no-such-profile"))]);
    let out = tmp.0.join("out");
    let report = BatchRun::new(sources, t, &out, DEFAULT_PATTERN, BatchOptions::default()).run_to_end(&r);
    assert_eq!(report.inputs.len(), 3);
    assert!(report.inputs[0].ok && !report.inputs[1].ok && report.inputs[2].ok);
    assert!(report.inputs[1].outputs.iter().all(|o| o.status == Status::Skipped), "an input that fails to import skips its outputs");
    for i in [0, 2] {
        let o = &report.inputs[i].outputs;
        assert_eq!(
            o.iter().map(|o| o.status).collect::<Vec<_>>(),
            [Status::Written, Status::Written, Status::Failed, Status::Failed],
            "{:?}",
            o.iter().map(|o| &o.error).collect::<Vec<_>>()
        );
        assert!(o[2].error.as_deref().unwrap().contains("xyz"), "{:?}", o[2].error);
        assert!(o[3].error.as_deref().unwrap().contains("PROFILE_NOT_FOUND"), "{:?}", o[3].error);
        assert_eq!(o[1].profile, "unity");
        let step = o[1].profile_step.as_ref().expect("the unity profile ran");
        assert_eq!(step.report.operation, "export_profile");
        assert_eq!(o[1].counts.read, step.report.count(Category::Read) + o[1].report.as_ref().unwrap().count(Category::Read));
        for w in &o[..2] {
            let p = w.path.as_ref().unwrap();
            assert!(p.is_file(), "{}", p.display());
            let back = r.import(p, OpOptions::default()).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert!(!back.scene.skeletons.is_empty(), "the rig survives: {}", p.display());
        }
    }
    assert_eq!(report.inputs[0].outputs[0].path.as_deref(), Some(out.join("chain_3bone_none.glb").as_path()));
    assert_eq!(report.summary, Summary { inputs: 3, inputs_failed: 1, targets: 4, outputs: 12, written: 4, failed: 8, cancelled: 0 });
    let v = serde_json::to_value(&report).unwrap();
    assert_eq!(v["schema"], REPORT_SCHEMA);
    assert_eq!(v["inputs"][0]["outputs"][1]["status"], "written");
    assert_eq!(v["inputs"][1]["outputs"][0]["status"], "skipped");
}

#[test]
fn existing_outputs_are_refused_unless_overwriting_is_allowed() {
    let tmp = Tmp::new("overwrite");
    let r = reg();
    let run = |overwrite: bool| {
        let opts = BatchOptions { overwrite, ..Default::default() };
        BatchRun::new(vec![Source::File(fixture("chain_3bone.glb"))], targets(&[("glb", Some("web"))]), &tmp.0, "{name}.{ext}", opts).run_to_end(&r)
    };
    assert_eq!(run(false).inputs[0].outputs[0].status, Status::Written);
    let file = tmp.0.join("chain_3bone.glb");
    std::fs::write(&file, b"keep me").unwrap();
    let again = run(false);
    let o = &again.inputs[0].outputs[0];
    assert_eq!(o.status, Status::Exists);
    assert!(o.error.as_deref().unwrap().contains("already exists"));
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me", "untouched");
    assert_eq!(run(true).inputs[0].outputs[0].status, Status::Written);
    assert_ne!(std::fs::read(&file).unwrap(), b"keep me");
}

#[test]
fn colliding_outputs_fail_the_later_target_only() {
    let tmp = Tmp::new("collide");
    let r = reg();
    let run = BatchRun::new(
        vec![Source::File(fixture("chain_3bone.glb"))],
        targets(&[("glb", Some("web")), ("glb", Some("godot"))]),
        &tmp.0,
        "{name}.{ext}",
        BatchOptions::default(),
    );
    assert!(run.planned(0, 0).unwrap().is_ok());
    assert!(run.planned(0, 1).unwrap().as_ref().unwrap_err().contains("also the output of 'chain_3bone' target 1"));
    let report = run.run_to_end(&r);
    assert_eq!(report.inputs[0].outputs.iter().map(|o| o.status).collect::<Vec<_>>(), [Status::Written, Status::Failed]);
}

#[test]
fn profile_errors_block_that_target_until_forced() {
    let tmp = Tmp::new("blocked");
    let presets = tmp.0.join("presets");
    std::fs::create_dir_all(&presets).unwrap();
    // multiroot_skeleton.glb has several root bones; this preset requires one.
    std::fs::write(presets.join("strict.json"), r#"{"name":"strict","engine":"unreal","single_root":"require"}"#).unwrap();
    let list = [Target::new("fbx", Some("strict")), Target::new("glb", None)];
    let r = reg();
    let run = |force| {
        let t = resolve_targets(&list, Some(&presets));
        BatchRun::new(
            vec![Source::File(fixture("multiroot_skeleton.glb"))],
            t,
            &tmp.0.join(if force { "forced" } else { "plain" }),
            DEFAULT_PATTERN,
            BatchOptions { force, ..Default::default() },
        )
        .run_to_end(&r)
    };
    let plain = run(false);
    let o = &plain.inputs[0].outputs;
    assert_eq!(o[0].status, Status::Blocked, "{:?}", o[0].profile_step.as_ref().map(|p| p.report.to_text()));
    assert!(o[0].counts.error > 0 && o[0].report.is_none() && !o[0].path.as_ref().unwrap().exists());
    assert_eq!(o[1].status, Status::Written, "the other target still runs");
    let forced = run(true);
    assert_eq!(forced.inputs[0].outputs[0].status, Status::Written);
}

#[test]
fn cancelling_reports_what_was_not_done() {
    let tmp = Tmp::new("cancel");
    let r = reg();
    let sources = vec![Source::File(fixture("chain_3bone.glb")), Source::File(fixture("cylinder_2bone.glb"))];
    let mut run = BatchRun::new(sources, targets(&[("glb", None), ("fbx", None)]), &tmp.0, DEFAULT_PATTERN, BatchOptions::default());
    assert_eq!(run.progress(), (0, 6));
    assert_eq!(run.step(&r), Event::Imported(0));
    assert!(run.scene_mut().is_some());
    run.set_steps(json!({ "note": "front-end steps" }), true);
    assert_eq!(run.step(&r), Event::Exported(0, 0));
    assert_eq!(run.progress(), (2, 6));
    run.cancel();
    assert_eq!(run.step(&r), Event::Done);
    let report = run.finish();
    assert!(report.cancelled);
    assert_eq!(report.inputs[0].steps, Some(json!({ "note": "front-end steps" })));
    let statuses: Vec<Status> = report.outputs().map(|(_, o)| o.status).collect();
    assert_eq!(statuses, [Status::Written, Status::Cancelled, Status::Cancelled, Status::Cancelled]);
    assert_eq!(report.summary.cancelled, 3);
    assert!(!tmp.0.join("cylinder_2bone_none.glb").exists());
}

#[test]
fn an_open_scene_is_a_source_and_its_target_list_stays_in_the_project() {
    let tmp = Tmp::new("scene");
    let r = reg();
    let (mut scene, _, _) = import_one(&r, &fixture("chain_3bone.glb"), None, None).unwrap();
    let list = TargetList { targets: vec![Target::new("glb", None), Target::new("bonewrite", None)], ..Default::default() };
    list.store_cmd().apply(&mut scene).unwrap();
    let t = resolve_targets(&list.targets, None);
    let report =
        BatchRun::new(vec![Source::Scene { name: "hero".into(), scene: Box::new(scene) }], t, &tmp.0, "{name}.{ext}", BatchOptions::default()).run_to_end(&r);
    let o = &report.inputs[0].outputs;
    assert!(report.inputs[0].path.is_none() && report.inputs[0].import_report.is_none());
    assert_eq!(o.iter().map(|o| o.status).collect::<Vec<_>>(), [Status::Written, Status::Written]);
    let glb = o[0].report.as_ref().unwrap();
    assert!(glb.entries.iter().any(|e| e.code == TARGETS_NOT_WRITTEN && e.category == Category::Dropped), "{}", glb.to_text());
    let back = r.import(&tmp.0.join("hero.glb"), OpOptions::default()).unwrap().scene;
    assert!(!back.extensions.data.contains_key(TARGETS_KEY), "not written into the glTF");
    let (project, _) = bw_project::load(&tmp.0.join("hero.bonewrite")).unwrap();
    assert_eq!(TargetList::from_scene(&project).unwrap().unwrap().0, list, "kept in a project copy");
}
