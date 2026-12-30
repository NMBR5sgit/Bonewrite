use bw_ir::IrScene;
use bw_plugin_host::{OpOptions, Registry};

fn dump(tag: &str, sc: &IrScene) {
    let sk = &sc.skeletons[0];
    let bw = sk.world_bind_matrices();
    println!("== {tag}: {} bones", sk.bones.len());
    for (i, b) in sk.bones.iter().enumerate() {
        println!(
            "  BONE {i} {} parent={} rest_local.r={:?} s={:?} t={:?} bind_local.r={:?} s={:?} t={:?} bw={:?}",
            b.name, b.parent_index, b.rest_local.r, b.rest_local.s, b.rest_local.t, b.bind_local.r, b.bind_local.s, b.bind_local.t, bw[i]
        );
    }
    for (i, n) in sc.nodes.iter().enumerate() {
        println!(
            "  NODE {i} {} parent={:?} mesh={:?} skeleton={:?} local.r={:?} s={:?} t={:?}",
            n.name, n.parent, n.mesh, n.skeleton, n.local.r, n.local.s, n.local.t
        );
    }
    if let Some(skin) = sc.meshes.iter().find_map(|m| m.skin.as_ref()) {
        for (i, m) in skin.inverse_bind_matrices.iter().enumerate() {
            println!("  IBM {i} {:?}", m);
        }
    }
}

#[test]
fn dbg_chain3() {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    r.register_builtin(fmt_fbx::ENTRY).unwrap();
    let src = std::path::Path::new(r"H:\Hermes-Workspace\Hermes-Workspace\bonewrite-git\standalone\assets\fixtures\chain_3bone.fbx");
    let a: IrScene = r.import(src, OpOptions::default()).unwrap().scene;
    dump("A fbx-import", &a);
    let out = std::path::Path::new(r"H:\Temp\bw_rar\dbg_chain3.glb");
    let rep = r.export(&a, out, OpOptions { force: true, ..Default::default() }).unwrap();
    println!("EXPORT: {}", rep.report.to_text());
    let b: IrScene = r.import(out, OpOptions::default()).unwrap().scene;
    dump("B glb-import", &b);

    // Dump the GLB's JSON: nodes + skins.
    let bytes = std::fs::read(out).unwrap();
    let jlen = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let json: serde_json::Value = serde_json::from_slice(&bytes[20..20 + jlen]).unwrap();
    println!("NODES: {}", serde_json::to_string(&json["nodes"]).unwrap());
    println!("SKINS: {}", serde_json::to_string(&json["skins"]).unwrap());
    if let Some(acc) = json["accessors"].as_array() {
        for (i, a) in acc.iter().enumerate() {
            let bv = a["bufferView"].as_u64().unwrap_or(u64::MAX);
            println!("ACCESSOR {i} bufferView={bv} componentType={:?} type={:?}", a["componentType"], a["type"]);
        }
    }
    // Dump the IBM bufferView raw f32s.
    let bin_off = 28 + jlen;
    if let Some(bvs) = json["bufferViews"].as_array() {
        if let Some(accs) = json["accessors"].as_array() {
            for a in accs {
                if a["type"] == "MAT4" {
                    let bvi = a["bufferView"].as_u64().unwrap() as usize;
                    let bv = &bvs[bvi];
                    let off = bv["byteOffset"].as_u64().unwrap_or(0) as usize;
                    let len = bv["byteLength"].as_u64().unwrap() as usize;
                    let raw = &bytes[bin_off + off..bin_off + off + len];
                    let vals: Vec<f32> = raw.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
                    for (m, chunk) in vals.chunks_exact(16).enumerate() {
                        println!("FILE IBM {m} {:?}", chunk);
                    }
                }
            }
        }
    }
}