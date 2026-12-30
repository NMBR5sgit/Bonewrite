use bw_ir::IrScene;
use bw_math::mat4_transform_point;
use bw_plugin_host::{OpOptions, Registry};

#[test]
fn deform_all_run14() {
    let mut r = Registry::default();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    let p = std::path::Path::new(r"H:\Temp\bw_rar\full_rig_out\run14\female_full_rig_dance.glb");
    let scene: IrScene = r.import(p, OpOptions::default()).unwrap().scene;
    let sk = &scene.skeletons[0];
    let worlds = sk.world_rest_matrices();

    // Which bones exist, and the bone index of key names.
    let mut idx = std::collections::HashMap::new();
    for (i, b) in sk.bones.iter().enumerate() {
        idx.insert(b.name.clone(), i as u32);
    }
    for nm in ["pelvis", "spine", "spine_01", "thigh.L", "shin.L", "foot.L", "toe.L", "head"] {
        println!("BONEIDX {nm} {:?}", idx.get(nm));
    }

    let skin = scene.meshes.iter().find_map(|m| m.skin.as_ref()).unwrap();
    let pal = bw_rig_engine::palette(sk, &worlds, &skin.inverse_bind_matrices);
    for (mi, m) in scene.meshes.iter().enumerate() {
        let cache = bw_rig_engine::SkinCache::new(skin, m.positions.len(), sk.bones.len());
        let mut op = Vec::new();
        let mut on = Vec::new();
        cache.deform_threads(&pal, &m.positions, &m.normals, &mut op, &mut on, 1);
        // max deviation and where
        let mut worst = 0.0f64;
        let mut worst_at = [0.0f64; 3];
        let mut n_big = 0usize;
        for (raw, def) in m.positions.iter().zip(op.iter()) {
            let d = ((raw[0] - def[0]) as f64).powi(2) + ((raw[1] - def[1]) as f64).powi(2) + ((raw[2] - def[2]) as f64).powi(2);
            let d = d.sqrt();
            if d > 0.02 { n_big += 1; }
            if d > worst { worst = d; worst_at = [raw[0] as f64, raw[1] as f64, raw[2] as f64]; }
        }
        println!(
            "MESH {mi} n={} unweighted={} stats_unw={} worst_dev={:.3} at ({:.2},{:.2},{:.2}) n>2cm={}",
            m.positions.len(), cache.stats.unweighted, cache.stats.unweighted, worst, worst_at[0], worst_at[1], worst_at[2], n_big
        );
        // per-region deviation for this mesh: belly y1.05-1.35, left leg x>0.1 y0.2-0.9
        for (region, fy) in [("belly", (1.05f32, 1.35f32)), ("lleg", (0.2f32, 0.9f32)), ("rleg", (0.2f32, 0.9f32))] {
            let mut mx = 0.0f64;
            let mut cnt = 0;
            for (raw, def) in m.positions.iter().zip(op.iter()) {
                let in_y = raw[1] >= fy.0 && raw[1] <= fy.1;
                let in_x = if region == "lleg" { raw[0] > 0.1 } else if region == "rleg" { raw[0] < -0.1 } else { true };
                if in_y && in_x {
                    cnt += 1;
                    let d = ((raw[0] - def[0]) as f64).powi(2) + ((raw[1] - def[1]) as f64).powi(2) + ((raw[2] - def[2]) as f64).powi(2);
                    mx = mx.max(d.sqrt());
                }
            }
            if cnt > 0 { println!("  REGION {region} n={cnt} max_dev={mx:.3}"); }
        }
    }
    // foot bone draw positions (bone_segments replica)
    let parent = bw_rig_engine::skeleton_node_world(&scene, 0, &bw_rig_engine::node_world_matrices(&scene));
    for (b, w) in sk.bones.iter().zip(&worlds) {
        let nm = b.name.as_str();
        if nm != "foot.L" && nm != "foot.R" && nm != "toe.L" && nm != "toe.R" { continue; }
        let wm = bw_math::mat4_mul(&parent, w);
        let head = mat4_transform_point(&wm, [0.0, 0.0, 0.0]);
        let tail = mat4_transform_point(&wm, [0.0, b.length, 0.0]);
        println!("DRAW {nm} head=({:.3},{:.3},{:.3}) tail=({:.3},{:.3},{:.3})", head[0], head[1], head[2], tail[0], tail[1], tail[2]);
    }
    println!("DONE");
}