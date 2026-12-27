use super::*;
use crate::tools::summarise;
use bw_autorig::corpus::{CorpusSettings, item};
use bw_ir::{IrMesh, IrNode, IrScene};
use bw_math::Trs;

fn server() -> Server {
    // An empty plugin store, so a developer's installed plugins never
    // change the results.
    let root = temp_dir("store");
    Server::new(Config { plugins_root: Some(root), ..Default::default() })
}

fn temp_dir(name: &str) -> PathBuf {
    // Tests run in parallel and several share a name ("store"), so each call
    // gets its own directory; one test must never delete another's.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("bw_mcp_test_{name}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    plain_path(std::fs::canonicalize(&d).unwrap())
}

fn send(s: &mut Server, v: Value) -> Value {
    serde_json::from_str(&s.handle_line(&v.to_string()).expect("a response")).unwrap()
}

fn modern(method: &str, id: u64, params: Value) -> Value {
    let mut p = params;
    p["_meta"] = json!({ META_PROTOCOL_VERSION: MODERN_VERSIONS[0], "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" } });
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": p })
}

fn call(s: &mut Server, tool: &str, args: Value) -> Value {
    let r = send(s, modern("tools/call", 9, json!({ "name": tool, "arguments": args })));
    assert!(r.get("error").is_none(), "{r}");
    r["result"].clone()
}

fn cube(id: u32, name: &str) -> IrMesh {
    let mut positions = Vec::new();
    for i in 0..8u32 {
        positions.push([(i & 1) as f32 * 0.1, ((i >> 1) & 1) as f32 * 0.1, ((i >> 2) & 1) as f32 * 0.1]);
    }
    #[rustfmt::skip]
    let indices = vec![0, 2, 1, 1, 2, 3, 4, 5, 6, 5, 7, 6, 0, 1, 4, 1, 5, 4, 2, 6, 3, 3, 6, 7, 0, 4, 2, 2, 4, 6, 1, 3, 5, 3, 7, 5];
    IrMesh { id, name: name.into(), positions, indices, ..Default::default() }
}

fn node(id: u32, name: &str, mesh: u32, t: [f64; 3]) -> IrNode {
    IrNode { id, name: name.into(), parent: None, local: Trs { t, ..Trs::IDENTITY }, mesh: Some(mesh), skeleton: None, tags: vec![], visible: true }
}

/// Two separate cube meshes on two nodes, 5 mm apart (touching faces would
/// weld into one island): a model made of parts.
fn two_part_scene() -> IrScene {
    IrScene { meshes: vec![cube(0, "base"), cube(1, "arm")], nodes: vec![node(0, "base", 0, [0.0, 0.0, 0.0]), node(1, "arm", 1, [0.0, 0.105, 0.0])], ..Default::default() }
}

#[test]
fn legacy_handshake_then_tools() {
    let mut s = server();
    let r = send(&mut s, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "c", "version": "1" } } }));
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(r["result"]["serverInfo"]["name"], SERVER_NAME);
    assert!(r["result"]["capabilities"]["tools"].is_object());
    assert!(s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    let t = send(&mut s, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let names: Vec<&str> = t["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["list_formats", "list_profiles", "inspect_model", "analyse_model", "rig_model", "animate_model", "retarget", "convert_model", "batch_export", "check_round_trip"]);
    assert!(t["result"].get("resultType").is_none(), "legacy results have no resultType");
    // Unknown legacy version: the newest legacy one is offered.
    let r = send(&mut s, json!({ "jsonrpc": "2.0", "id": 3, "method": "initialize", "params": { "protocolVersion": "1999-01-01" } }));
    assert_eq!(r["result"]["protocolVersion"], LEGACY_VERSIONS[0]);
}

#[test]
fn modern_requests_are_stateless() {
    let mut s = server();
    let d = send(&mut s, modern("server/discover", 1, json!({})));
    assert_eq!(d["result"]["resultType"], "complete");
    assert_eq!(d["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(d["result"]["_meta"][META_SERVER_INFO]["name"], SERVER_NAME);
    let t = send(&mut s, modern("tools/list", 2, json!({})));
    assert_eq!(t["result"]["resultType"], "complete");
    for tool in t["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert!(tool["annotations"]["readOnlyHint"].is_boolean());
    }
    // Deterministic order.
    assert_eq!(t, send(&mut s, modern("tools/list", 2, json!({}))));
    let bad = send(&mut s, json!({ "jsonrpc": "2.0", "id": "x", "method": "tools/list", "params": { "_meta": { META_PROTOCOL_VERSION: "1900-01-01" } } }));
    assert_eq!(bad["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
    assert_eq!(bad["error"]["data"]["requested"], "1900-01-01");
    assert!(bad["error"]["data"]["supported"].as_array().unwrap().contains(&json!("2026-07-28")));
    assert_eq!(bad["id"], "x");
}

#[test]
fn protocol_errors() {
    let mut s = server();
    let none = send(&mut s, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
    assert_eq!(none["error"]["code"], INVALID_REQUEST, "no version and no initialize");
    assert_eq!(send(&mut s, json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))["result"], json!({}));
    let parse: Value = serde_json::from_str(&s.handle_line("{nope").unwrap()).unwrap();
    assert_eq!(parse["error"]["code"], PARSE_ERROR);
    assert_eq!(parse["id"], Value::Null);
    let batch: Value = serde_json::from_str(&s.handle_line("[]").unwrap()).unwrap();
    assert_eq!(batch["error"]["code"], INVALID_REQUEST);
    assert_eq!(send(&mut s, modern("resources/list", 2, json!({})))["error"]["code"], METHOD_NOT_FOUND);
    assert_eq!(send(&mut s, modern("tools/call", 3, json!({ "name": "rm_rf" })))["error"]["code"], INVALID_PARAMS);
    assert_eq!(send(&mut s, modern("tools/call", 4, json!({ "name": "list_formats", "arguments": [] })))["error"]["code"], INVALID_PARAMS);
    assert_eq!(send(&mut s, json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": 7 }))["error"]["code"], INVALID_PARAMS);
    assert_eq!(send(&mut s, json!({ "jsonrpc": "2.0", "id": 1.5, "method": "ping" }))["error"]["code"], INVALID_REQUEST);
    // Client responses and blank lines get no answer.
    assert!(s.handle_line(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
    assert!(s.handle_line("   ").is_none());
}

#[test]
fn tool_mistakes_are_tool_errors() {
    let mut s = server();
    let r = call(&mut s, "inspect_model", json!({ "path": "relative/file.glb" }));
    assert_eq!(r["isError"], true);
    assert!(r["content"][0]["text"].as_str().unwrap().contains("not an absolute path"));
    let r = call(&mut s, "inspect_model", json!({ "path": "/x", "colour": 1 }));
    assert_eq!(r["isError"], true);
    assert!(r["structuredContent"]["error"].as_str().unwrap().contains("unknown argument 'colour'"));
    let r = call(&mut s, "analyse_model", json!({}));
    assert!(r["structuredContent"]["error"].as_str().unwrap().contains("'path' is required"));
    let dir = temp_dir("mistakes");
    let missing = dir.join("missing.glb");
    let r = call(&mut s, "inspect_model", json!({ "path": missing }));
    assert_eq!(r["isError"], true);
    let p = dir.join("v.bonewrite");
    bw_project::save(&two_part_scene(), &p).unwrap();
    let r = call(&mut s, "analyse_model", json!({ "path": p, "analysers": ["bones"] }));
    assert!(r["structuredContent"]["error"].as_str().unwrap().contains("unknown analyser 'bones'"));
    let r = call(&mut s, "analyse_model", json!({ "path": p, "merge_meshes": "sometimes" }));
    assert_eq!(r["isError"], true);
}

#[test]
fn list_formats_has_the_builtins_and_projects() {
    let mut s = server();
    let r = call(&mut s, "list_formats", json!({}));
    assert_eq!(r["isError"], false);
    let ids: Vec<&str> = r["structuredContent"]["formats"].as_array().unwrap().iter().map(|f| f["id"].as_str().unwrap()).collect();
    for id in ["bonewrite.gltf", "bonewrite.fbx", PROJECT_FORMAT_ID_FOR_TEST] {
        assert!(ids.contains(&id), "{ids:?}");
    }
    assert!(r["content"][0]["text"].as_str().unwrap().starts_with("Import: "));
}

const PROJECT_FORMAT_ID_FOR_TEST: &str = bw_core::naming::PROJECT_FORMAT_ID;

#[test]
fn rig_the_vehicle_corpus_to_glb() {
    let mut s = server();
    let dir = temp_dir("vehicle");
    let input = dir.join("vehicle.bonewrite");
    bw_project::save(&item("vehicle", &CorpusSettings::default()).unwrap().scene, &input).unwrap();
    let a = call(&mut s, "analyse_model", json!({ "path": input }));
    assert_eq!(a["isError"], false, "{a}");
    let ids: Vec<&str> = a["structuredContent"]["analysis"]["proposals"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"rigid.parts"), "{ids:?}");
    assert!(a["structuredContent"]["analysis"]["proposals"][0].get("cmd").is_none());
    assert!(a["structuredContent"]["analysis"]["proposals"][0].get("preview").is_none());

    let out = dir.join("vehicle.glb");
    let r = call(&mut s, "rig_model", json!({ "input": input, "output": out }));
    assert_eq!(r["isError"], false, "{r}");
    let sc = &r["structuredContent"];
    assert_eq!(sc["applied"][0]["id"], "rigid.parts");
    assert_eq!(sc["scene"]["skinned_meshes"], 1);
    assert!(sc["scene"]["skeletons"][0]["bone_count"].as_u64().unwrap() >= 5);
    assert!(out.is_file());
    // The written file opens and keeps the rig.
    let i = call(&mut s, "inspect_model", json!({ "path": out }));
    assert_eq!(i["structuredContent"]["scene"]["skinned_meshes"], 1, "{i}");
    // No silent overwrite.
    let again = call(&mut s, "rig_model", json!({ "input": input, "output": out }));
    assert_eq!(again["isError"], true);
    assert!(again["structuredContent"]["error"].as_str().unwrap().contains("overwrite"));
    let forced = call(&mut s, "rig_model", json!({ "input": input, "output": out, "overwrite": true, "proposals": ["rigid.parts"] }));
    assert_eq!(forced["isError"], false, "{forced}");
    // Explicit plan with an id that does not exist names the ones that do.
    let bad = call(&mut s, "rig_model", json!({ "input": input, "output": dir.join("x.glb"), "proposals": ["humanoid.biped"] }));
    assert_eq!(bad["isError"], true);
    assert!(bad["structuredContent"]["error"].as_str().unwrap().contains("available now"));
    assert!(!dir.join("x.glb").exists());
}

#[test]
fn separate_meshes_are_merged_into_parts() {
    let mut s = server();
    let dir = temp_dir("parts");
    let input = dir.join("parts.bonewrite");
    bw_project::save(&two_part_scene(), &input).unwrap();
    let a = call(&mut s, "analyse_model", json!({ "path": input, "analysers": ["rigid"] }));
    assert_eq!(a["isError"], false, "{a}");
    let sc = &a["structuredContent"];
    assert_eq!(sc["analysis"]["mesh"], 2, "the merged mesh gets the next id: {sc}");
    assert!(sc["merge_notes"][0].as_str().unwrap().starts_with("merged 2 node(s)"), "{sc}");
    assert_eq!(sc["analysis"]["proposals"][0]["id"], "rigid.parts");
    // never: the first mesh alone has one island.
    let n = call(&mut s, "analyse_model", json!({ "path": input, "analysers": ["rigid"], "merge_meshes": "never" }));
    assert_eq!(n["structuredContent"]["analysis"]["mesh"], 0);
    assert!(n["structuredContent"]["merge_notes"].as_array().unwrap().is_empty());

    let out = dir.join("parts_rigged.bonewrite");
    let r = call(&mut s, "rig_model", json!({ "input": input, "output": out, "proposals": ["rigid.parts"] }));
    assert_eq!(r["isError"], false, "{r}");
    let (scene, _) = bw_project::load(&out).unwrap();
    assert_eq!(scene.meshes.len(), 1);
    assert!(scene.meshes[0].skin.is_some());
    assert_eq!(scene.skeletons[0].bones.len(), 2, "{:?} applied {}", scene.skeletons[0].bones.iter().map(|b| &b.name).collect::<Vec<_>>(), r["structuredContent"]["applied"]);
}

#[test]
fn allow_dirs_confine_reads_and_writes() {
    let inside = temp_dir("allow_in");
    let outside = temp_dir("allow_out");
    let mut s = Server::new(Config { allow_dirs: vec![inside.clone()], plugins_root: Some(temp_dir("allow_store")), ..Default::default() });
    let p_out = outside.join("p.bonewrite");
    bw_project::save(&two_part_scene(), &p_out).unwrap();
    let r = call(&mut s, "inspect_model", json!({ "path": p_out }));
    assert_eq!(r["isError"], true);
    assert!(r["structuredContent"]["error"].as_str().unwrap().contains("outside the allowed directories"));
    let p_in = inside.join("p.bonewrite");
    bw_project::save(&two_part_scene(), &p_in).unwrap();
    assert_eq!(call(&mut s, "inspect_model", json!({ "path": p_in }))["isError"], false);
    let w = call(&mut s, "convert_model", json!({ "input": p_in, "output": outside.join("o.glb") }));
    assert_eq!(w["isError"], true);
    assert!(!outside.join("o.glb").exists());
    // `..` cannot climb out.
    let sneaky = format!("{}{}..{}{}", inside.display(), std::path::MAIN_SEPARATOR, std::path::MAIN_SEPARATOR, outside.file_name().unwrap().to_string_lossy());
    let w = call(&mut s, "convert_model", json!({ "input": p_in, "output": format!("{sneaky}{}o.glb", std::path::MAIN_SEPARATOR) }));
    assert_eq!(w["isError"], true);
}

#[test]
fn convert_and_round_trip() {
    let mut s = server();
    let dir = temp_dir("convert");
    let input = dir.join("v.bonewrite");
    bw_project::save(&item("vehicle", &CorpusSettings::default()).unwrap().scene, &input).unwrap();
    let r = call(&mut s, "convert_model", json!({ "input": input, "output": dir.join("v.glb") }));
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["export"]["plugin"], "bonewrite.gltf");
    let rt = call(&mut s, "check_round_trip", json!({ "path": input, "extension": "bonewrite" }));
    assert_eq!(rt["isError"], false, "{rt}");
    assert_eq!(rt["structuredContent"]["round_trip"]["lossless"], true);
    let bad = call(&mut s, "check_round_trip", json!({ "path": input, "extension": "../x" }));
    assert_eq!(bad["isError"], true);
}

/// A chain of six deform bones plus a non-deform root control, and a cube
/// skinned to the chain whose vertex 0 has six influences.
fn skinned_scene() -> IrScene {
    use bw_ir::{Influence, IrBone, IrSkeleton, IrSkinBinding};
    let mut bones: Vec<IrBone> = (0..6).map(|i| IrBone::new(i, i as i32 - 1, format!("b{i}"), Trs { t: [0.0, 0.1, 0.0], ..Trs::IDENTITY }, 0.1)).collect();
    let mut ctrl = IrBone::new(6, -1, "ctrl", Trs { t: [0.3, 0.0, 0.0], ..Trs::IDENTITY }, 0.1);
    ctrl.deform = false;
    bones.push(ctrl);
    let mut sk = IrSkeleton { id: 0, name: "Rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    let ibm = sk.world_bind_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    let mut infl: Vec<Vec<Influence>> = (0..8u32).map(|v| vec![Influence { bone_index: v % 6, weight: 1.0 }]).collect();
    infl[0] = [0.3, 0.2, 0.15, 0.15, 0.1, 0.1].iter().enumerate().map(|(b, &w)| Influence { bone_index: b as u32, weight: w }).collect();
    let mut mesh = cube(0, "body");
    mesh.skin = Some(IrSkinBinding { skeleton: 0, influences_per_vertex: infl, inverse_bind_matrices: ibm });
    let rig = IrNode { id: 1, name: "Rig".into(), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: Some(0), tags: vec![], visible: true };
    IrScene { meshes: vec![mesh], skeletons: vec![sk], nodes: vec![node(0, "body", 0, [0.0; 3]), rig], ..Default::default() }
}

#[test]
fn export_profiles_list_and_convert() {
    let mut s = server();
    let l = call(&mut s, "list_profiles", json!({}));
    assert_eq!(l["isError"], false, "{l}");
    let names: Vec<&str> = l["structuredContent"]["profiles"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(names[..5], ["generic", "unity", "unreal", "godot", "web"]);
    assert!(l["structuredContent"]["profiles"][2]["rules"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("single root")));

    let dir = temp_dir("profile");
    let input = dir.join("c.bonewrite");
    bw_project::save(&skinned_scene(), &input).unwrap();
    let r = call(&mut s, "convert_model", json!({ "input": input, "output": dir.join("c.glb"), "profile": "web" }));
    assert_eq!(r["isError"], false, "{r}");
    let p = &r["structuredContent"]["export"]["profile"];
    assert_eq!(p["name"], "web");
    assert_eq!(p["changes"]["removed_bones"][0]["bone"], "ctrl");
    assert_eq!(p["changes"]["trimmed_vertices"], 1);
    assert!(r["content"][0]["text"].as_str().unwrap().contains("with profile 'web' (1 bone(s) removed"), "{}", r["content"][0]["text"]);
    let codes: Vec<&str> = p["fidelity"]["report"]["entries"].as_array().unwrap().iter().filter_map(|e| e["code"].as_str()).collect();
    assert!(codes.contains(&"PROFILE_BONE_REMOVED") && codes.contains(&"PROFILE_INFLUENCES_TRIMMED"), "{codes:?}");
    let back = bw_project::load(&input).unwrap().0;
    assert_eq!(back.skeletons[0].bones.len(), 7, "the input is never changed");

    let bad = call(&mut s, "convert_model", json!({ "input": input, "output": dir.join("x.glb"), "profile": "cryengine" }));
    assert_eq!(bad["isError"], true);
    assert!(bad["structuredContent"]["error"].as_str().unwrap().contains("PROFILE_NOT_FOUND"));
    assert!(!dir.join("x.glb").exists());

    let strict = dir.join("strict.json");
    std::fs::write(&strict, r#"{"name":"strict","engine":"unreal","single_root":"require"}"#).unwrap();
    let blocked = call(&mut s, "convert_model", json!({ "input": input, "output": dir.join("s.fbx"), "profile": strict }));
    assert_eq!(blocked["isError"], true, "{blocked}");
    assert!(blocked["structuredContent"]["error"].as_str().unwrap().contains("nothing was written"));
    assert!(!dir.join("s.fbx").exists());
    let forced = call(&mut s, "convert_model", json!({ "input": input, "output": dir.join("s.fbx"), "profile": strict, "force": true }));
    assert_eq!(forced["isError"], false, "{forced}");
}

#[test]
fn profile_files_obey_allow_dirs() {
    let inside = temp_dir("prof_in");
    let outside = temp_dir("prof_out");
    let mut s = Server::new(Config { allow_dirs: vec![inside.clone()], plugins_root: Some(temp_dir("prof_store")), ..Default::default() });
    let input = inside.join("c.bonewrite");
    bw_project::save(&skinned_scene(), &input).unwrap();
    let preset = outside.join("mine.json");
    std::fs::write(&preset, r#"{"name":"mine"}"#).unwrap();
    let r = call(&mut s, "convert_model", json!({ "input": input, "output": inside.join("o.glb"), "profile": preset }));
    assert_eq!(r["isError"], true);
    assert!(r["structuredContent"]["error"].as_str().unwrap().contains("outside the allowed directories"), "{r}");
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

#[test]
fn batch_export_writes_every_input_to_every_target() {
    let mut s = server();
    let dir = temp_dir("batch");
    let (inputs, out) = (dir.join("in"), dir.join("out"));
    std::fs::create_dir_all(&inputs).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    for f in ["chain_3bone.glb", "cylinder_2bone.glb"] {
        std::fs::copy(fixture(f), inputs.join(f)).unwrap();
    }
    let project = dir.join("c.bonewrite");
    bw_project::save(&skinned_scene(), &project).unwrap();
    let targets = json!([{ "format": "glb", "profile": "godot" }, { "format": "fbx", "profile": "unity" }]);
    let args = json!({ "inputs": [inputs, project], "targets": targets, "output_dir": out });
    let r = call(&mut s, "batch_export", args.clone());
    assert_eq!(r["isError"], false, "{r}");
    let b = &r["structuredContent"];
    assert_eq!(b["schema"], "bonewrite.batch-report/1");
    assert_eq!(b["summary"]["written"], 6);
    assert!(r["content"][0]["text"].as_str().unwrap().contains("6 written, 0 not written"));
    assert_eq!(b["inputs"][2]["outputs"][1]["profile_step"]["name"], "unity");
    assert!(out.join("chain_3bone_godot.glb").is_file() && out.join("c_unity.fbx").is_file());

    // Nothing is replaced without overwrite; the report says which and why.
    let again = call(&mut s, "batch_export", args.clone());
    assert_eq!(again["isError"], true);
    assert_eq!(again["structuredContent"]["detail"]["summary"]["failed"], 6);
    assert_eq!(again["structuredContent"]["detail"]["inputs"][0]["outputs"][0]["status"], "exists");
    let mut forced = args.clone();
    forced["overwrite"] = json!(true);
    assert_eq!(call(&mut s, "batch_export", forced)["isError"], false);

    // One bad target fails alone.
    let mixed = json!({ "inputs": [project], "targets": [{ "format": "xyz" }, { "format": "bonewrite" }], "output_dir": out, "pattern": "{name}-copy.{ext}" });
    let m = call(&mut s, "batch_export", mixed);
    assert_eq!(m["isError"], true);
    let st: Vec<&str> = m["structuredContent"]["detail"]["inputs"][0]["outputs"].as_array().unwrap().iter().map(|o| o["status"].as_str().unwrap()).collect();
    assert_eq!(st, ["failed", "written"]);
    assert!(out.join("c-copy.bonewrite").is_file());

    for (bad, why) in [
        (json!({ "inputs": [], "targets": targets, "output_dir": out }), "at least one"),
        (json!({ "inputs": [project], "targets": [], "output_dir": out }), "non-empty array"),
        (json!({ "inputs": [project], "targets": [{ "format": "glb", "lod": 1 }], "output_dir": out }), "unknown field"),
        (json!({ "inputs": [project], "targets": targets, "output_dir": out, "pattern": "sub/{name}.{ext}" }), "file name"),
        (json!({ "inputs": [project], "targets": targets, "output_dir": project }), "not a folder"),
        (json!({ "inputs": [inputs.join("*.glb")], "targets": targets, "output_dir": out }), "wildcards"),
        (json!({ "inputs": [project], "targets": [{ "format": "glb", "profile": "cryengine" }], "output_dir": out }), "PROFILE_NOT_FOUND"),
    ] {
        let e = call(&mut s, "batch_export", bad);
        assert_eq!(e["isError"], true);
        assert!(e["structuredContent"]["error"].as_str().unwrap().contains(why), "{why}: {e}");
    }
}

#[test]
fn batch_export_obeys_allow_dirs() {
    let inside = temp_dir("batch_in");
    let outside = temp_dir("batch_out");
    let mut s = Server::new(Config { allow_dirs: vec![inside.clone()], plugins_root: Some(temp_dir("batch_store")), ..Default::default() });
    let input = inside.join("c.bonewrite");
    bw_project::save(&skinned_scene(), &input).unwrap();
    let foreign = outside.join("f.bonewrite");
    bw_project::save(&skinned_scene(), &foreign).unwrap();
    let preset = outside.join("mine.json");
    std::fs::write(&preset, r#"{"name":"mine"}"#).unwrap();
    let t = json!([{ "format": "glb" }]);
    for args in [
        json!({ "inputs": [input], "targets": t, "output_dir": outside }),
        json!({ "inputs": [foreign], "targets": t, "output_dir": inside }),
        json!({ "inputs": [outside], "targets": t, "output_dir": inside }),
        json!({ "inputs": [input], "targets": [{ "format": "glb", "profile": preset }], "output_dir": inside }),
    ] {
        let r = call(&mut s, "batch_export", args);
        assert_eq!(r["isError"], true);
        assert!(r["structuredContent"]["error"].as_str().unwrap().contains("outside the allowed directories"), "{r}");
    }
    assert!(!outside.join("c_none.glb").exists() && !inside.join("f_none.glb").exists(), "nothing was written");
    assert_eq!(call(&mut s, "batch_export", json!({ "inputs": [input], "targets": t, "output_dir": inside }))["isError"], false);
}

#[test]
fn long_lines_are_rejected_not_buffered() {
    let mut s = server();
    let mut input = Vec::new();
    input.extend(std::iter::repeat_n(b'x', MAX_LINE_BYTES + 10));
    input.push(b'\n');
    input.extend_from_slice(modern("ping", 7, json!({})).to_string().as_bytes());
    input.push(b'\n');
    let mut out = Vec::new();
    serve(&mut s, &mut std::io::Cursor::new(input), &mut out).unwrap();
    let lines: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["error"]["code"], PARSE_ERROR);
    assert_eq!(lines[1]["id"], 7);
    assert_eq!(lines[1]["result"]["resultType"], "complete");
}

#[test]
fn summaries_cut_long_lists_and_say_so() {
    let mut v = json!({ "a": [1, 2, 3, 4, 5], "b": { "c": [[1, 2, 3], [4]] }, "d": "x" });
    let mut omitted = Vec::new();
    summarise(&mut v, "$", 2, &mut omitted);
    assert_eq!(v, json!({ "a": [1, 2], "b": { "c": [[1, 2], [4]] }, "d": "x" }));
    assert_eq!(omitted, vec![json!({ "path": "$.a", "kept": 2, "total": 5 }), json!({ "path": "$.b.c[0]", "kept": 2, "total": 3 })]);
    let mut s = server();
    let dir = temp_dir("detail");
    let input = dir.join("parts.bonewrite");
    bw_project::save(&two_part_scene(), &input).unwrap();
    let summary = call(&mut s, "analyse_model", json!({ "path": input }));
    assert!(summary["structuredContent"]["omitted"].is_array(), "{summary}");
    let full = call(&mut s, "analyse_model", json!({ "path": input, "detail": "full" }));
    assert!(full["structuredContent"].get("omitted").is_none());
    assert_eq!(call(&mut s, "analyse_model", json!({ "path": input, "detail": "all" }))["isError"], true);
}

#[test]
fn args_and_paths() {
    assert_eq!(parse_args(vec!["--help".to_string()]).unwrap(), Launch::Help);
    assert!(parse_args(vec!["--allow-dir".to_string()]).is_err());
    assert!(parse_args(vec!["--bogus".to_string()]).is_err());
    let d = temp_dir("args");
    let Launch::Serve(c) = parse_args(vec!["--allow-dir".to_string(), d.display().to_string()]).unwrap() else { panic!() };
    assert_eq!(c.allow_dirs, vec![d.clone()]);
    assert!(resolve_path(&c, &d.join("new.glb").display().to_string(), true).is_ok());
    assert!(resolve_path(&c, &d.display().to_string(), true).unwrap_err().contains("is a directory"));
    #[cfg(windows)]
    assert_eq!(plain_path(PathBuf::from(r"\\?\C:\a\b")), PathBuf::from(r"C:\a\b"));
}

#[test]
fn rig_then_animate_the_humanoid_corpus() {
    let mut s = server();
    let dir = temp_dir("animate");
    let input = dir.join("human.bonewrite");
    bw_project::save(&item("humanoid_a", &CorpusSettings::default()).unwrap().scene, &input).unwrap();
    let rigged = dir.join("human.glb");
    let r = call(&mut s, "rig_model", json!({ "input": input, "output": rigged }));
    assert_eq!(r["isError"], false, "{r}");

    let out = dir.join("walk.glb");
    let a = call(&mut s, "animate_model", json!({ "input": rigged, "output": out, "fps": 24, "loops": 2 }));
    assert_eq!(a["isError"], false, "{a}");
    let sc = &a["structuredContent"];
    assert_eq!(sc["clips"][0]["name"], "Walk", "auto picks walk for a biped: {sc}");
    assert!(sc["clips"][0]["channels"].as_u64().unwrap() > 4);
    assert_eq!(sc["export"]["fidelity"]["ok"], true);
    assert!(!a["content"][0]["text"].as_str().unwrap().contains("mentions animation"), "{a}");
    // The written GLB carries the clip back.
    let i = call(&mut s, "inspect_model", json!({ "path": out }));
    assert_eq!(i["structuredContent"]["scene"]["animations"].as_array().map(Vec::len).unwrap_or(0), 1, "{i}");

    // Several motions, a bad id, and a clip name with two motions.
    let two = call(&mut s, "animate_model", json!({ "input": out, "output": dir.join("two.glb"), "motions": ["walk", "idle"] }));
    assert_eq!(two["isError"], false, "{two}");
    assert!(two["structuredContent"]["clips"][0]["notes"].to_string().contains("replaced"), "walk replaced in place");
    let bad = call(&mut s, "animate_model", json!({ "input": rigged, "output": dir.join("x.glb"), "motions": ["moonwalk"] }));
    assert!(bad["structuredContent"]["error"].as_str().unwrap().contains("unknown motion"), "{bad}");
    let named = call(&mut s, "animate_model", json!({ "input": rigged, "output": dir.join("x.glb"), "motions": ["walk", "idle"], "clip_name": "a" }));
    assert_eq!(named["isError"], true);
    let fps = call(&mut s, "animate_model", json!({ "input": rigged, "output": dir.join("x.glb"), "fps": 1000 }));
    assert!(fps["structuredContent"]["error"].as_str().unwrap().contains("between"), "{fps}");
    assert!(!dir.join("x.glb").exists());
    // An unrigged model is refused with the next step to take.
    let raw = call(&mut s, "animate_model", json!({ "input": input, "output": dir.join("x.glb") }));
    assert!(raw["structuredContent"]["error"].as_str().unwrap().contains("rig it first"), "{raw}");
}

#[test]
fn retarget_a_bvh_walk_onto_the_rigged_humanoid_corpus() {
    let mut s = server();
    let dir = temp_dir("retarget");
    let input = dir.join("human.bonewrite");
    bw_project::save(&item("humanoid_a", &CorpusSettings::default()).unwrap().scene, &input).unwrap();
    let rigged = dir.join("human.glb");
    assert_eq!(call(&mut s, "rig_model", json!({ "input": input, "output": rigged }))["isError"], false);
    let motion = dir.join("walk.bvh");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/walk_cycle.bvh"), &motion).unwrap();

    let out = dir.join("walked.glb");
    let r = call(&mut s, "retarget", json!({ "input": rigged, "motion": motion, "output": out, "options": { "fps": 30, "name": "bvh_walk" }, "resample_fps": 15 }));
    assert_eq!(r["isError"], false, "{r}");
    let sc = &r["structuredContent"];
    assert_eq!(sc["retarget"]["clip"], "bvh_walk");
    assert!(sc["retarget"]["mapped"].as_u64().unwrap() >= 10, "{}", sc["retarget"]["map"]);
    assert_eq!(sc["retarget"]["root"]["source"], "Hips", "{}", sc["retarget"]["map"]);
    let codes = sc["fidelity"].to_string();
    assert!(codes.contains("RETARGET_MAPPED") && codes.contains("RETARGET_NO_CONTACT_SOLVE"), "{codes}");
    assert_eq!(sc["resample"][0]["clip"], "bvh_walk");
    assert_eq!(sc["export"]["fidelity"]["ok"], true);
    let i = call(&mut s, "inspect_model", json!({ "path": out }));
    assert_eq!(i["structuredContent"]["scene"]["animations"].as_array().map(Vec::len).unwrap_or(0), 1, "{i}");
    assert_eq!(sc["retarget"]["foot_lock"], Value::Null, "off by default");

    // Foot locking (ADR-0071) reports per effector.
    let locked = dir.join("locked.glb");
    let r = call(&mut s, "retarget", json!({ "input": rigged, "motion": motion, "output": locked, "options": { "foot_lock": { "blend_frames": 2 } } }));
    assert_eq!(r["isError"], false, "{r}");
    let fl = &r["structuredContent"]["retarget"]["foot_lock"];
    assert_eq!(fl["effectors"].as_array().map(Vec::len), Some(2), "{fl}");
    assert_eq!(fl["effectors"][0]["effector"], "left_foot", "{fl}");
    assert!(fl["effectors"][0]["skipped"].is_null(), "{fl}");
    assert!(r["structuredContent"]["fidelity"].to_string().contains("RETARGET_FOOT_LOCKED"), "{}", r["structuredContent"]["fidelity"]);
    let bad = call(&mut s, "retarget", json!({ "input": rigged, "motion": motion, "output": dir.join("x.glb"), "options": { "foot_lock": { "height": 0 } } }));
    assert!(bad["structuredContent"]["error"].as_str().unwrap().contains("RETARGET_OPTION_INVALID"), "{bad}");

    // Mistakes come back as actionable errors and write nothing.
    let x = dir.join("x.glb");
    let bad = call(&mut s, "retarget", json!({ "input": rigged, "motion": motion, "output": x, "options": { "fsp": 30 } }));
    assert!(bad["structuredContent"]["error"].as_str().unwrap().contains("RETARGET_OPTION_INVALID"), "{bad}");
    let map = call(&mut s, "retarget", json!({ "input": rigged, "motion": motion, "output": x, "options": { "map": { "no_such_bone": "Hips" } } }));
    assert!(map["structuredContent"]["error"].as_str().unwrap().contains("RETARGET_MAP_NAME_UNKNOWN"), "{map}");
    let unrigged = call(&mut s, "retarget", json!({ "input": input, "motion": motion, "output": x }));
    assert_eq!(unrigged["isError"], true, "{unrigged}");
    assert!(!x.exists());
}