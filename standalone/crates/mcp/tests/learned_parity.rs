//! ADR-0066 slice 1 acceptance test 10: the CLI
//! (`--suggest f.json --propose all --apply skeleton.learned --export out.glb`)
//! and the MCP `rig_model` tool with the same `suggestion_json` write
//! identical GLB bytes.

use bw_ir::IrRig;
use bw_mcp::Config;
use bw_mcp::tools::Tools;
use bw_plugin_host::OpOptions;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn cli_and_mcp_write_identical_glb_bytes() {
    let tmp = Tmp(bw_mcp::plain_path(std::env::temp_dir().join(format!("bw_mcp_learned_parity_{}", std::process::id()))));
    let _ = std::fs::remove_dir_all(&tmp.0);
    std::fs::create_dir_all(&tmp.0).unwrap();
    let dir = bw_mcp::plain_path(std::fs::canonicalize(&tmp.0).unwrap());
    let store = dir.join("store");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/snake_16bone.glb");

    // The fixture without its rig, saved as a project, and a suggestion made
    // from the rig that was removed.
    let args = bw_cli::parse_args(["--import".to_string(), s(&fixture), "--plugins-root".to_string(), s(&store)]).unwrap();
    let (reg, failed) = bw_cli::registry(&args);
    assert!(failed.is_empty(), "{failed:?}");
    let mut scene = reg.import(&fixture, OpOptions::default()).unwrap().scene;
    let mesh = scene.meshes.iter().find(|m| m.skin.is_some()).unwrap().id;
    let sk = scene.skeletons[0].clone();
    let joints: Vec<Value> = sk
        .bones
        .iter()
        .zip(sk.world_bind_matrices())
        .map(|(b, w)| json!({ "name": b.name, "position": [w[12], w[13], w[14]], "parent": usize::try_from(b.parent_index).ok() }))
        .collect();
    scene.skeletons.clear();
    scene.animations.clear();
    scene.rig = IrRig::default();
    for m in &mut scene.meshes {
        m.skin = None;
    }
    for n in &mut scene.nodes {
        n.skeleton = None;
    }
    let project = dir.join("snake.bonewrite");
    bw_project::save(&scene, &project).unwrap();
    let doc = json!({ "schema": "bonewrite.suggestion/1", "mesh": mesh, "space": "world", "joints": joints, "provenance": { "tool": "echo-rigger", "model": "m", "model_sha256": "00ff", "model_licence": "CC0-1.0" } });
    let file = dir.join("suggestion.json");
    std::fs::write(&file, doc.to_string()).unwrap();

    let cli_out = dir.join("cli.glb");
    let argv = [
        "--import",
        &s(&project),
        "--suggest",
        &s(&file),
        "--propose",
        "all",
        "--apply",
        "skeleton.learned",
        "--export",
        &s(&cli_out),
        "--plugins-root",
        &s(&store),
    ];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = bw_cli::run(argv.iter().map(|a| a.to_string()), &mut out, &mut err);
    assert_eq!(code, bw_cli::EXIT_OK, "{}", String::from_utf8_lossy(&err));

    let mcp_out = dir.join("mcp.glb");
    let tools = Tools::new(Config { plugins_root: Some(store.clone()), ..Default::default() });
    let r = tools.call("rig_model", &json!({ "input": project, "output": mcp_out, "suggestion_json": doc, "proposals": ["skeleton.learned"] }));
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["applied"][0]["id"], "skeleton.learned");

    let (a, b) = (std::fs::read(&cli_out).unwrap(), std::fs::read(&mcp_out).unwrap());
    assert!(!a.is_empty());
    assert!(a == b, "CLI and MCP GLB bytes differ ({} vs {} bytes)", a.len(), b.len());

    // The suggestion as text gives the same result as the inline object.
    let text_out = dir.join("mcp_text.glb");
    let r = tools.call("rig_model", &json!({ "input": project, "output": text_out, "suggestion_json": doc.to_string(), "proposals": ["skeleton.learned"] }));
    assert_eq!(r["isError"], false, "{r}");
    assert!(std::fs::read(&text_out).unwrap() == a);

    // A bad suggestion is reported in not_proposed and the rest still runs.
    let r = tools.call("analyse_model", &json!({ "path": project, "suggestion_json": { "schema": "nope" }, "detail": "full" }));
    assert_eq!(r["isError"], false, "{r}");
    let failures = r["structuredContent"]["analysis"].to_string();
    assert!(failures.contains("learned") && failures.contains("$.schema"), "{failures}");
    let r = tools.call("analyse_model", &json!({ "path": project, "use_suggested_weights": true }));
    assert_eq!(r["isError"], true, "{r}");
}
