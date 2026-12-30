use bw_ir::IrScene;
use bw_plugin_host::{OpOptions, Trust};

fn dump(tag: &str, sc: &IrScene) {
    let sk = &sc.skeletons[0];
    let bw = sk.world_bind_matrices();
    println!("== {tag}: {} bones", sk.bones.len());
    for (i, b) in sk.bones.iter().enumerate().take(4) {
        println!(
            "  BONE {i} {} parent={} rest.r={:?} bind.r={:?} bind.t={:?} bw[12..15]={:?}",
            b.name,
            b.parent_index,
            b.rest_local.r,
            b.bind_local.r,
            b.bind_local.t,
            [bw[i][12], bw[i][13], bw[i][14]]
        );
    }
    if let Some(skin) = sc.meshes.iter().find_map(|m| m.skin.as_ref()) {
        for (i, m) in skin.inverse_bind_matrices.iter().enumerate().take(4) {
            println!("  IBM {i} {:?}", m);
        }
    }
}

#[test]
fn dbg_snake_usda() {
    let (r, failed) = bw_builtins::registry(Trust::default(), &[] as &[&std::path::Path]);
    assert!(failed.is_empty(), "{failed:?}");
    let src = std::path::Path::new(r"H:\Hermes-Workspace\Hermes-Workspace\bonewrite-git\standalone\assets\fixtures\snake_16bone.glb");
    let a: IrScene = r.import(src, OpOptions::default()).unwrap().scene;
    dump("A glb-import", &a);
    let out = std::path::Path::new(r"H:\Temp\bw_rar\dbg_snake.usda");
    let rep = r.export(&a, out, OpOptions { force: true, ..Default::default() }).unwrap();
    println!("EXPORT: {}", rep.report.to_text());
    let b: IrScene = r.import(out, OpOptions::default()).unwrap().scene;
    dump("B usda-import", &b);
}