//! Plugin ABI v2 (ADR-0049): images, texture slots, material extras and
//! animation clips through the SDK, the v1 compatibility gate, and the
//! version-aware export drop report.

use super::*;
use crate::scene_api::{HostScene, host_table};
use bw_ir::*;
use bw_plugin_abi::sdk::{ChannelInfo, Host, ImageInfo, SceneReader, SceneWriter};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot-really-a-png";

fn rigged_scene(host: Host<'_>, hs: &mut HostScene) {
    let mut w = SceneWriter::new(host, hs.as_raw());
    let m = w.add_mesh("quad", &[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], &[0, 1, 2]).unwrap();
    w.set_vertex_attr(m, RIG_ATTR_UV, 0, &[0.0; 6]).unwrap();
    w.add_morph(m, "smile", &[[0.0; 3]; 3], None, 0.0).unwrap();
    w.add_morph(m, "frown", &[[0.0; 3]; 3], None, 0.0).unwrap();
    let sk = w.add_skeleton("rig").unwrap();
    for (id, parent) in [(10, -1), (20, 0)] {
        let b = bw_plugin_abi::sdk::BoneArgs {
            id,
            parent_index: parent,
            name: "b",
            rest_local: RigTrs::IDENTITY,
            bind_local: RigTrs::IDENTITY,
            length: 1.0,
            roll: 0.0,
            deform: true,
            role: 0,
        };
        w.add_bone(sk, &b).unwrap();
    }
    w.add_node("n", -1, RigTrs::IDENTITY, m, sk).unwrap();
    w.add_material("skin", [1.0; 4], 0.0, 0.5).unwrap();
}

#[test]
fn v2_round_trips_images_textures_extras_and_clips() {
    let table = host_table(RIG_API_V2);
    // SAFETY: valid table for this scope.
    let host = unsafe { Host::from_raw(&table) }.unwrap();
    assert_eq!(host.version(), 2);
    let mut hs = HostScene::new(IrScene::default(), true, FidelityReport::default());
    rigged_scene(host, &mut hs);
    let mut w = SceneWriter::new(host, hs.as_raw());

    // Images: the media type is sniffed when the plugin leaves it empty.
    let img = w.add_image(&ImageInfo { name: "albedo".into(), mime_type: String::new(), data: PNG, uri: Some("tex/albedo.png".into()) }).unwrap();
    assert_eq!(img, 0);
    let tex = RigTextureDesc {
        uv_set: 0,
        wrap_u: RIG_WRAP_CLAMP_TO_EDGE,
        mag_filter: RIG_FILTER_NEAREST,
        min_filter: RIG_FILTER_LINEAR_MIPMAP_LINEAR,
        has_transform: 1,
        offset: [0.5, 0.25],
        rotation: 0.1,
        scale: [2.0, 3.0],
        ..RigTextureDesc::new(img)
    };
    w.set_material_texture(0, RIG_TEX_BASE_COLOR, &tex).unwrap();
    w.set_material_texture(0, RIG_TEX_NORMAL, &RigTextureDesc::new(img)).unwrap();
    let ext = RigMaterialExt { emissive_factor: [0.5, 0.0, 0.0], normal_scale: 0.7, occlusion_strength: 0.3, alpha_mode: RIG_ALPHA_MASK, alpha_cutoff: 0.4, double_sided: 1 };
    w.set_material_ext(0, &ext).unwrap();

    // Clip: a bone rotation (by index -> stable id) and morph weights.
    let clip = w.add_animation("wave").unwrap();
    let q = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.382_683_43, 0.923_879_5];
    let rot = ChannelInfo { target_kind: RIG_ANIM_TARGET_BONE, target: 0, bone: 1, path: RIG_ANIM_PATH_ROTATION, interpolation: RIG_INTERP_LINEAR, times: &[0.0, 1.0], values: &q };
    assert_eq!(w.add_anim_channel(clip, &rot), Ok(0));
    let wts = ChannelInfo { target_kind: RIG_ANIM_TARGET_MORPH, target: 0, bone: -1, path: RIG_ANIM_PATH_WEIGHTS, interpolation: RIG_INTERP_STEP, times: &[0.0, 0.5], values: &[0.0, 1.0, 1.0, 0.0] };
    assert_eq!(w.add_anim_channel(clip, &wts), Ok(1));

    let sc = &hs.scene;
    assert_eq!(sc.images[0].mime_type, "image/png");
    assert_eq!(sc.images[0].data, PNG);
    let m = &sc.materials[0];
    let bc = m.base_color_texture.unwrap();
    assert_eq!(bc.sampler, IrSampler { wrap_u: WrapMode::ClampToEdge, wrap_v: WrapMode::Repeat, mag_filter: Some(MagFilter::Nearest), min_filter: Some(MinFilter::LinearMipmapLinear) });
    assert_eq!(bc.transform, Some(IrUvTransform { offset: [0.5, 0.25], rotation: 0.1, scale: [2.0, 3.0] }));
    assert_eq!(m.normal_texture, Some(IrTextureRef::new(0)));
    assert_eq!((m.alpha_mode, m.double_sided, m.normal_scale), (AlphaMode::Mask, true, 0.7));
    assert_eq!(sc.animations[0].channels[0].target, AnimTarget::Bone { skeleton: 0, bone_id: 20 });
    assert_eq!(sc.animations[0].channels[1].target, AnimTarget::Morph { mesh: 0 });
    assert!(bw_ir::validate(sc).iter().all(|i| i.level != IssueLevel::Error), "{:?}", bw_ir::validate(sc));

    // Read back through the SDK: exactly what was written.
    let r = SceneReader::new(host, hs.as_raw());
    assert_eq!(r.image_count(), 1);
    let back = r.image(0).unwrap();
    assert_eq!((back.name.as_str(), back.mime_type.as_str(), back.data, back.uri.as_deref()), ("albedo", "image/png", PNG, Some("tex/albedo.png")));
    assert_eq!(r.material_texture(0, RIG_TEX_BASE_COLOR), Some(tex));
    assert_eq!(r.material_texture(0, RIG_TEX_EMISSIVE), None, "empty slot");
    assert_eq!(r.material_ext(0), Some(ext));
    assert_eq!(r.animation_count(), 1);
    assert_eq!(r.animation(0), Some(("wave".to_string(), 2)));
    assert_eq!(r.anim_channel(0, 0), Some(rot));
    assert_eq!(r.anim_channel(0, 1), Some(wts));
    assert_eq!(r.anim_channel(0, 2), None);
}

#[test]
fn v2_rejects_bad_input_without_mutation() {
    let table = host_table(RIG_API_V2);
    // SAFETY: valid table for this scope.
    let host = unsafe { Host::from_raw(&table) }.unwrap();
    let mut hs = HostScene::new(IrScene::default(), true, FidelityReport::default());
    rigged_scene(host, &mut hs);
    let before = hs.scene.clone();
    let mut w = SceneWriter::new(host, hs.as_raw());
    let s = hs.as_raw();

    assert_eq!((table.scene_add_image)(s, std::ptr::null()), RIG_ERR_INVALID);
    let null_bytes = RigImageDesc { name: c"x".as_ptr(), mime_type: std::ptr::null(), data: std::ptr::null(), data_len: 4, uri: std::ptr::null() };
    assert_eq!((table.scene_add_image)(s, &null_bytes), RIG_ERR_INVALID);
    let huge = RigImageDesc { data: PNG.as_ptr(), data_len: scene_api::MAX_IMAGE_BYTES + 1, ..null_bytes };
    assert_eq!((table.scene_add_image)(s, &huge), RIG_ERR_INVALID);

    assert_eq!(w.set_material_texture(0, RIG_TEX_BASE_COLOR, &RigTextureDesc::new(0)), Err(RIG_ERR_NOT_FOUND), "no image yet");
    let img = w.add_image(&ImageInfo { name: "i".into(), mime_type: "image/png".into(), data: PNG, uri: None }).unwrap();
    let t = RigTextureDesc::new(img);
    assert_eq!(w.set_material_texture(3, RIG_TEX_BASE_COLOR, &t), Err(RIG_ERR_NOT_FOUND), "material");
    assert_eq!(w.set_material_texture(0, RIG_TEX_SLOT_COUNT, &t), Err(RIG_ERR_INVALID), "slot");
    assert_eq!(w.set_material_texture(0, 0, &RigTextureDesc { wrap_v: 9, ..t }), Err(RIG_ERR_INVALID), "wrap");
    assert_eq!(w.set_material_texture(0, 0, &RigTextureDesc { mag_filter: RIG_FILTER_LINEAR_MIPMAP_LINEAR, ..t }), Err(RIG_ERR_INVALID), "mag filter");
    assert_eq!(w.set_material_texture(0, 0, &RigTextureDesc { uv_set: 8, ..t }), Err(RIG_ERR_INVALID), "uv set");
    assert_eq!(w.set_material_texture(0, 0, &RigTextureDesc { has_transform: 1, rotation: f32::NAN, ..t }), Err(RIG_ERR_INVALID), "NaN");
    let ext = RigMaterialExt::default();
    assert_eq!(w.set_material_ext(0, &RigMaterialExt { alpha_mode: 3, ..ext }), Err(RIG_ERR_INVALID));
    assert_eq!(w.set_material_ext(0, &RigMaterialExt { normal_scale: f32::INFINITY, ..ext }), Err(RIG_ERR_INVALID));

    let clip = w.add_animation("c").unwrap();
    let ok = ChannelInfo { target_kind: RIG_ANIM_TARGET_NODE, target: 0, bone: -1, path: RIG_ANIM_PATH_SCALE, interpolation: RIG_INTERP_LINEAR, times: &[0.0, 1.0], values: &[1.0; 6] };
    for (why, bad) in [
        ("clip handle", None),
        ("target kind", Some(ChannelInfo { target_kind: 7, ..ok })),
        ("node handle", Some(ChannelInfo { target: 5, ..ok })),
        ("bone index", Some(ChannelInfo { target_kind: RIG_ANIM_TARGET_BONE, bone: 2, ..ok })),
        ("path", Some(ChannelInfo { path: 9, ..ok })),
        ("interpolation", Some(ChannelInfo { interpolation: 9, ..ok })),
        ("value count", Some(ChannelInfo { values: &[1.0; 5], ..ok })),
        ("cubic needs 3 groups", Some(ChannelInfo { interpolation: RIG_INTERP_CUBIC_SPLINE, ..ok })),
        ("time order", Some(ChannelInfo { times: &[1.0, 0.0], ..ok })),
        ("no keys", Some(ChannelInfo { times: &[], values: &[], ..ok })),
        ("weights on a node", Some(ChannelInfo { path: RIG_ANIM_PATH_WEIGHTS, values: &[0.0, 1.0], ..ok })),
        ("morph width", Some(ChannelInfo { target_kind: RIG_ANIM_TARGET_MORPH, path: RIG_ANIM_PATH_WEIGHTS, values: &[0.0, 1.0, 0.5], times: &[0.0, 1.0, 2.0], ..ok })),
        ("NaN", Some(ChannelInfo { values: &[1.0, 1.0, f32::NAN, 1.0, 1.0, 1.0], ..ok })),
    ] {
        let res = match bad {
            None => w.add_anim_channel(clip + 1, &ok),
            Some(b) => w.add_anim_channel(clip, &b),
        };
        assert!(res.is_err(), "{why}: {res:?}");
    }
    let reserved = RigAnimChannelDesc {
        target_kind: RIG_ANIM_TARGET_NODE,
        target: 0,
        bone: -1,
        path: RIG_ANIM_PATH_SCALE,
        interpolation: RIG_INTERP_LINEAR,
        reserved: 1,
        times: [0.0f32].as_ptr(),
        key_count: 1,
        values: [1.0f32; 3].as_ptr(),
        value_count: 3,
    };
    assert_eq!((table.scene_add_anim_channel)(s, clip, &reserved), RIG_ERR_INVALID, "reserved must be 0");
    assert_eq!(w.add_anim_channel(clip, &ok), Ok(0));

    // Only the image, the empty clip and its one good channel were added.
    let mut want = before;
    want.images.push(IrImage { name: "i".into(), mime_type: "image/png".into(), data: PNG.to_vec(), uri: None });
    let node_id = want.nodes[0].id;
    want.animations.push(IrAnimationClip {
        name: "c".into(),
        channels: vec![IrAnimChannel { target: AnimTarget::Node { node: node_id }, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![1.0; 6] }],
    });
    assert_eq!(hs.scene, want);

    // Read-only scenes refuse v2 writes too.
    let mut ro = HostScene::new(IrScene::default(), false, FidelityReport::default());
    let mut w = SceneWriter::new(host, ro.as_raw());
    assert_eq!(w.add_animation("x"), Err(RIG_ERR_PERMISSION));
    assert_eq!(w.add_image(&ImageInfo { name: "i".into(), mime_type: String::new(), data: PNG, uri: None }), Err(RIG_ERR_PERMISSION));
}

#[test]
fn v1_tables_gate_v2_calls_in_the_sdk() {
    let table = host_table(RIG_API_V1);
    // SAFETY: valid table for this scope.
    let host = unsafe { Host::from_raw(&table) }.unwrap();
    assert_eq!(host.version(), 1);
    let mut scene = IrScene::default();
    scene.images.push(IrImage { name: "i".into(), mime_type: "image/png".into(), data: PNG.to_vec(), uri: None });
    scene.animations.push(IrAnimationClip { name: "c".into(), channels: vec![] });
    let mut hs = HostScene::new(scene, true, FidelityReport::default());
    let mut w = SceneWriter::new(host, hs.as_raw());
    assert_eq!(w.add_animation("x"), Err(RIG_ERR_UNSUPPORTED));
    assert_eq!(w.add_image(&ImageInfo { name: "i".into(), mime_type: String::new(), data: PNG, uri: None }), Err(RIG_ERR_UNSUPPORTED));
    let r = SceneReader::new(host, hs.as_raw());
    assert_eq!((r.image_count(), r.animation_count()), (0, 0), "a v1 plugin sees no v2 data");
    assert!(r.image(0).is_none() && r.material_ext(0).is_none() && r.anim_channel(0, 0).is_none());

    // Versions outside 1..=4 are refused by the SDK.
    for v in [0, 5] {
        let bad = RigHost { api_version: v, ..host_table(RIG_API_V2) };
        // SAFETY: valid table for this scope.
        assert!(unsafe { Host::from_raw(&bad) }.is_none(), "version {v}");
    }
}

fn media_scene() -> IrScene {
    let mut s = IrScene::default();
    s.images.push(IrImage { name: "i".into(), mime_type: "image/png".into(), data: PNG.to_vec(), uri: None });
    let mut m = IrMaterial::basic("m", [1.0; 4], 0.0, 1.0);
    m.base_color_texture = Some(IrTextureRef::new(0));
    m.double_sided = true;
    s.materials.push(m);
    s.materials.push(IrMaterial::basic("plain", [1.0; 4], 0.0, 1.0));
    s.animations.push(IrAnimationClip { name: "c".into(), channels: vec![] });
    s
}

#[test]
fn export_drop_report_depends_on_the_exporter_version() {
    let s = media_scene();
    let mut r = FidelityReport::new("export", "x");
    report_unexposed_for(&s, RIG_API_V1, &mut r);
    let codes: Vec<_> = r.entries.iter().map(|e| e.code.as_str()).collect();
    assert_eq!(codes, ["EXPORT_ANIMATIONS_DROPPED", "EXPORT_IMAGES_DROPPED", "EXPORT_TEXTURES_DROPPED", "EXPORT_MATERIAL_EXTRAS_DROPPED"]);
    assert!(r.entries.iter().all(|e| e.category == bw_core::Category::Dropped && e.message.starts_with('1')), "{}", r.to_text());
    let mut r = FidelityReport::new("export", "x");
    report_unexposed_for(&s, RIG_API_V2, &mut r);
    assert!(r.entries.is_empty(), "a v2 exporter receives all of it: {}", r.to_text());
}

#[test]
fn registry_loads_v1_to_v4_manifests() {
    let pack = |v: &str| format!("id = \"test.pack{v}\"\nname = \"P\"\nversion = \"1.0.0\"\napi_version = \"{v}\"\nkinds = [\"template_pack\"]\n");
    for (v, ok) in [("1", true), ("2", true), ("3", true), ("4", true), ("5", false), ("0", false)] {
        let d = std::env::temp_dir().join(format!("bw_v2_pack_{}_{v}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("plugin.toml"), pack(v)).unwrap();
        let mut r = Registry::default();
        let res = r.load_package(&d).map(|_| ());
        assert_eq!(res.is_ok(), ok, "api_version {v}: {res:?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
