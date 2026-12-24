//! Texture support through the real plugin host: effect → sampler → surface →
//! image chains, texcoord binding, sampler modes, hex images, missing images,
//! untrusted paths and determinism. Fixtures are built in temp directories.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{MagFilter, MinFilter, WrapMode};
use bw_plugin_host::{ImportOutcome, OpOptions, Registry};
use std::path::PathBuf;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-bytes";
const JPG: &[u8] = b"\xFF\xD8\xFF\xE0fake-jpeg-bytes";

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_daet_{tag}_{}_{n}", std::process::id()));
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

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}
fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn import(files: &[(&str, &[u8])], dae: &str) -> ImportOutcome {
    let t = Tmp::new("t");
    for (n, d) in files {
        std::fs::write(t.0.join(n), d).unwrap();
    }
    let p = t.0.join("m.dae");
    std::fs::write(&p, dae).unwrap();
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    let out = r.import(&p, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    out
}

/// One triangle with UV sets 0 and 1, material `Mat` bound through
/// `bind` (extra `<bind_vertex_input>` elements) and effect `profile`.
fn doc(images: &str, profile: &str, bind: &str) -> String {
    format!(
        r##"<?xml version="1.0" encoding="utf-8"?>
<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema" version="1.4.1"><asset/>
<library_images>{images}</library_images>
<library_effects><effect id="Fx"><profile_COMMON>{profile}</profile_COMMON></effect></library_effects>
<library_materials><material id="Mat" name="Mat"><instance_effect url="#Fx"/></material></library_materials>
<library_geometries><geometry id="Tri" name="Tri"><mesh>
<source id="p"><float_array id="p-a" count="9">0 0 0 1 0 0 0 1 0</float_array><technique_common><accessor source="#p-a" count="3" stride="3"/></technique_common></source>
<source id="t0"><float_array id="t0-a" count="6">0 0 1 0 0 1</float_array><technique_common><accessor source="#t0-a" count="3" stride="2"/></technique_common></source>
<source id="t1"><float_array id="t1-a" count="6">0.5 0.5 0.25 0.5 0.5 0.25</float_array><technique_common><accessor source="#t1-a" count="3" stride="2"/></technique_common></source>
<vertices id="v"><input semantic="POSITION" source="#p"/></vertices>
<triangles material="m" count="1"><input semantic="VERTEX" source="#v" offset="0"/><input semantic="TEXCOORD" source="#t0" offset="0" set="0"/><input semantic="TEXCOORD" source="#t1" offset="0" set="1"/><p>0 1 2</p></triangles>
</mesh></geometry></library_geometries>
<library_visual_scenes><visual_scene id="S"><node id="N" name="N"><instance_geometry url="#Tri"><bind_material><technique_common><instance_material symbol="m" target="#Mat">{bind}</instance_material></technique_common></bind_material></instance_geometry></node></visual_scene></library_visual_scenes>
<scene><instance_visual_scene url="#S"/></scene></COLLADA>"##
    )
}

fn chain(image_ref_slot: &str, sampler_extra: &str) -> String {
    format!(
        r##"<newparam sid="surf"><surface type="2D"><init_from>img</init_from></surface></newparam><newparam sid="samp"><sampler2D><source>surf</source>{sampler_extra}</sampler2D></newparam><technique sid="c"><lambert>{image_ref_slot}</lambert></technique>"##
    )
}

const IMG: &str = r#"<image id="img" name="img"><init_from>textures/a.png</init_from></image>"#;

#[test]
fn diffuse_texture_chain_becomes_base_colour_texture_with_sampler_and_uv_set() {
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="CH1"/></diffuse>"#, "<wrap_s>MIRROR</wrap_s><wrap_t>CLAMP</wrap_t><minfilter>LINEAR_MIPMAP_LINEAR</minfilter><magfilter>NEAREST</magfilter>");
    let d = doc(IMG, &profile, r#"<bind_vertex_input semantic="CH1" input_semantic="TEXCOORD" input_set="1"/>"#);
    let t = Tmp::new("sub");
    std::fs::create_dir_all(t.0.join("textures")).unwrap();
    // Build in a directory with a textures/ subfolder.
    std::fs::write(t.0.join("textures").join("a.png"), PNG).unwrap();
    std::fs::write(t.0.join("m.dae"), &d).unwrap();
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    let out = r.import(&t.0.join("m.dae"), OpOptions::default()).unwrap();
    let (s, rep) = (&out.scene, &out.report);
    assert!(!rep.has_errors(), "{}", rep.to_text());
    assert_eq!(s.images.len(), 1);
    assert_eq!((s.images[0].name.as_str(), s.images[0].mime_type.as_str(), s.images[0].data.as_slice()), ("a.png", "image/png", PNG));
    assert_eq!(s.images[0].uri.as_deref(), Some("textures/a.png"));
    let tx = s.materials[0].base_color_texture.expect("base colour texture");
    assert_eq!((tx.image, tx.uv_set), (0, 1));
    assert_eq!((tx.sampler.wrap_u, tx.sampler.wrap_v), (WrapMode::MirroredRepeat, WrapMode::ClampToEdge));
    assert_eq!((tx.sampler.mag_filter, tx.sampler.min_filter), (Some(MagFilter::Nearest), Some(MinFilter::LinearMipmapLinear)));
    assert_eq!(s.meshes[0].uvs.len(), 2);
    assert_eq!(entry(rep, "DAE_IMAGES_READ").category, Category::Read);
    assert_eq!(entry(rep, "DAE_TEXTURES_READ").category, Category::Read);
    assert!(!has(rep, "DAE_TEXTURES_DROPPED") && !has(rep, "DAE_IMAGES_DROPPED") && !has(rep, "DAE_IMAGE_MISSING"));
}

fn bind_to(set: &str) -> String {
    format!(r#"<bind_vertex_input semantic="CH" input_semantic="TEXCOORD" input_set="{set}"/>"#)
}

fn sets_0_and_2(bind: &str) -> String {
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="CH"/></diffuse>"#, "");
    // The mesh's TEXCOORD sets are COLLADA 0 and 2: IR sets 0 and 1.
    doc(r#"<image id="img"><init_from>a.png</init_from></image>"#, &profile, bind).replace(r##"offset="0" set="1""##, r##"offset="0" set="2""##)
}

#[test]
fn non_contiguous_collada_sets_map_to_ir_set_indices() {
    for (collada_set, ir_set) in [("0", 0), ("2", 1)] {
        let out = import(&[("a.png", PNG)], &sets_0_and_2(&bind_to(collada_set)));
        let s = &out.scene;
        assert_eq!(s.meshes[0].uvs.len(), 2, "sets 0 and 2 become IR sets 0 and 1");
        assert_eq!(s.materials.len(), 1, "no copy for a single use");
        let t = s.materials[0].base_color_texture.expect("texture");
        assert_eq!(t.uv_set, ir_set, "COLLADA set {collada_set}");
        assert!(!has(&out.report, "DAE_TEXTURE_UV_SET"), "{}", out.report.to_text());
    }
    // The IR set really carries the coordinates of COLLADA set 2 (t1 data).
    let out = import(&[("a.png", PNG)], &sets_0_and_2(&bind_to("2")));
    let t = out.scene.materials[0].base_color_texture.unwrap();
    assert_eq!(out.scene.meshes[0].uvs[t.uv_set as usize][0], [0.5, 0.5]);
}

#[test]
fn texture_naming_a_set_the_mesh_lacks_reads_set_zero_and_is_reported() {
    // COLLADA set 1 does not exist on a mesh with sets 0 and 2.
    let out = import(&[("a.png", PNG)], &sets_0_and_2(&bind_to("1")));
    let t = out.scene.materials[0].base_color_texture.unwrap();
    assert_eq!(t.uv_set, 0);
    let e = entry(&out.report, "DAE_TEXTURE_UV_SET");
    assert_eq!(e.category, Category::Approximated);
    assert!(e.message.contains("set 1"), "{}", e.message);
}

#[test]
fn instances_binding_different_sets_get_their_own_material_copy() {
    let d = sets_0_and_2(&bind_to("0")).replace(
        "</visual_scene>",
        &format!(r##"<node id="N2" name="N2"><instance_geometry url="#Tri"><bind_material><technique_common><instance_material symbol="m" target="#Mat">{}</instance_material></technique_common></bind_material></instance_geometry></node></visual_scene>"##, bind_to("2")),
    );
    let out = import(&[("a.png", PNG)], &d);
    let s = &out.scene;
    assert_eq!(s.materials.len(), 2);
    let mut sets: Vec<u32> = s.materials.iter().map(|m| m.base_color_texture.unwrap().uv_set).collect();
    sets.sort_unstable();
    assert_eq!(sets, [0, 1]);
    assert_eq!(s.meshes.len(), 2);
    assert_ne!(s.meshes[0].submeshes[0].material, s.meshes[1].submeshes[0].material);
    assert_eq!(entry(&out.report, "DAE_MATERIAL_UV_VARIANT").category, Category::Converted);
}

#[test]
fn emission_and_bump_textures_and_extras() {
    let profile = format!(
        r#"{}<technique sid="c"><phong><emission><texture texture="img" texcoord="UV"/></emission><diffuse><color>1 1 1 1</color></diffuse><specular><texture texture="img" texcoord="UV"/></specular></phong><extra><technique profile="OpenCOLLADA"><bump><texture texture="img" texcoord="UV"/></bump><double_sided>1</double_sided></technique></extra></technique>"#,
        ""
    );
    let out = import(&[("a.png", PNG)], &doc(r#"<image id="img"><init_from>a.png</init_from></image>"#, &profile, ""));
    let (s, r) = (&out.scene, &out.report);
    let m = &s.materials[0];
    assert!(m.emissive_texture.is_some(), "emissive texture");
    assert_eq!(m.emissive_factor, [1.0, 1.0, 1.0]);
    assert!(m.normal_texture.is_some(), "bump -> normal");
    assert!(m.base_color_texture.is_none());
    assert!(m.double_sided);
    assert_eq!(entry(r, "DAE_BUMP_AS_NORMAL").category, Category::Approximated);
    // specular has no slot: dropped, with the slot named.
    let e = entry(r, "DAE_TEXTURES_DROPPED");
    assert_eq!(e.category, Category::Dropped);
    assert!(e.message.contains("Mat.specular"), "{}", e.message);
    // One image shared by three slots.
    assert_eq!(s.images.len(), 1);
}

#[test]
fn embedded_hex_image_is_kept_encoded() {
    let hex: String = PNG.iter().map(|b| format!("{b:02x}")).collect();
    let images = format!(r#"<image id="img" name="inline"><init_from><hex format="png">{hex}</hex></init_from></image>"#);
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="UV"/></diffuse>"#, "");
    let out = import(&[], &doc(&images, &profile, ""));
    let s = &out.scene;
    assert_eq!(s.images.len(), 1);
    assert_eq!((s.images[0].mime_type.as_str(), s.images[0].data.as_slice(), s.images[0].uri.as_deref()), ("image/png", PNG, None));
    assert_eq!(s.materials[0].base_color_texture.map(|t| t.image), Some(0));
}

#[test]
fn jpeg_is_sniffed_from_bytes() {
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="UV"/></diffuse>"#, "");
    let out = import(&[("a.png", JPG)], &doc(r#"<image id="img"><init_from>a.png</init_from></image>"#, &profile, ""));
    assert_eq!(out.scene.images[0].mime_type, "image/jpeg");
}

#[test]
fn missing_image_file_is_kept_without_pixels_and_reported() {
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="UV"/></diffuse>"#, "");
    let out = import(&[], &doc(r#"<image id="img"><init_from>gone.png</init_from></image>"#, &profile, ""));
    let s = &out.scene;
    assert_eq!(s.images.len(), 1);
    assert!(s.images[0].data.is_empty());
    assert_eq!(s.images[0].uri.as_deref(), Some("gone.png"));
    assert_eq!(s.materials[0].base_color_texture.map(|t| t.image), Some(0));
    let e = entry(&out.report, "DAE_IMAGE_MISSING");
    assert_eq!(e.category, Category::Dropped);
    assert!(e.message.contains("gone.png"), "{}", e.message);
}

#[test]
fn untrusted_image_paths_are_never_read() {
    for bad in ["../secret.png", "%2e%2e/secret.png", "/etc/secret.png", "C:/secret.png", "file:///secret.png", "http://example.com/x.png", "\\\\srv\\share\\x.png"] {
        let profile = chain(r#"<diffuse><texture texture="samp" texcoord="UV"/></diffuse>"#, "");
        let t = Tmp::new("esc");
        let inner = t.0.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        // The target exists next to the model directory, so a lookup would succeed.
        std::fs::write(t.0.join("secret.png"), PNG).unwrap();
        std::fs::write(inner.join("m.dae"), doc(&format!(r#"<image id="img"><init_from>{bad}</init_from></image>"#), &profile, "")).unwrap();
        let mut r = Registry::default();
        r.register_builtin(ENTRY).unwrap();
        let out = r.import(&inner.join("m.dae"), OpOptions::default()).unwrap();
        let s = &out.scene;
        assert!(s.images.is_empty(), "{bad}");
        assert!(s.materials[0].base_color_texture.is_none(), "{bad}");
        let e = entry(&out.report, "DAE_IMAGE_PATH_REJECTED");
        assert_eq!(e.category, Category::Dropped, "{bad}");
        assert!(has(&out.report, "DAE_TEXTURES_DROPPED"), "{bad}: the reference is reported too");
    }
}

#[test]
fn unused_images_are_still_reported_dropped() {
    let images = format!(r#"{IMG}<image id="spare" name="spare"><init_from>b.png</init_from></image>"#);
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="UV"/></diffuse>"#, "");
    let out = import(&[("textures_a.png", PNG)], &doc(&images, &profile, ""));
    let e = entry(&out.report, "DAE_IMAGES_DROPPED");
    assert!(e.message.contains("spare") && !e.message.contains("img"), "{}", e.message);
}

#[test]
fn texture_import_is_deterministic() {
    let profile = chain(r#"<diffuse><texture texture="samp" texcoord="UV"/></diffuse>"#, "");
    let d = doc(r#"<image id="img"><init_from>a.png</init_from></image>"#, &profile, "");
    let (a, b) = (import(&[("a.png", PNG)], &d), import(&[("a.png", PNG)], &d));
    assert_eq!(a.report, b.report);
    assert_eq!((a.scene.images, a.scene.materials, a.scene.meshes), (b.scene.images, b.scene.materials, b.scene.meshes));
}
