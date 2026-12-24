//! Texture support through the real plugin host: texture2d / texture2dgroup /
//! tex2coord with per-corner coordinates, sampler mapping, missing images,
//! untrusted part names and determinism. Packages are built in memory.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{MagFilter, MinFilter, WrapMode};
use bw_plugin_host::{OpOptions, Registry};
use std::io::Write;
use std::path::PathBuf;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-bytes";
const JPG: &[u8] = b"\xFF\xD8\xFF\xE0fake-jpeg-bytes";
const NS: &str = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02";
const NS_M: &str = "http://schemas.microsoft.com/3dmanufacturing/material/2015/02";
const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/><Default Extension="png" ContentType="image/png"/><Default Extension="jpg" ContentType="image/jpeg"/></Types>"#;
const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

struct Tmp(PathBuf);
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

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).last_modified_time(zip::DateTime::default());
    for (name, data) in entries {
        w.start_file(*name, o).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn package(model: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let mut e: Vec<(&str, &[u8])> = vec![("[Content_Types].xml", CONTENT_TYPES.as_bytes()), ("_rels/.rels", RELS.as_bytes()), ("3D/3dmodel.model", model.as_bytes())];
    e.extend_from_slice(extra);
    zip_of(&e)
}

fn import_bytes(tag: &str, bytes: &[u8]) -> bw_plugin_host::ImportOutcome {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bw_3mft_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let t = Tmp(dir);
    let p = t.0.join("m.3mf");
    std::fs::write(&p, bytes).unwrap();
    reg().import(&p, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

/// Two triangles of one quad; triangle attributes are given by the caller.
fn quad(t0: &str, t1: &str, obj_attrs: &str) -> String {
    format!(
        r#"<object id="1" name="quad" type="model"{obj_attrs}><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="1" y="1" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"{t0}/><triangle v1="0" v2="2" v3="3"{t1}/></triangles></mesh></object>"#
    )
}

fn model(required: &str, resources: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter" xmlns="{NS}" xmlns:m="{NS_M}"{required}><resources>{resources}</resources><build><item objectid="1"/></build></model>"#
    )
}

const COORDS: &str = r#"<m:tex2coord u="0" v="0"/><m:tex2coord u="1" v="0"/><m:tex2coord u="1" v="1"/><m:tex2coord u="0" v="1"/>"#;

fn tex(id: u32, path: &str, ct: &str, extra: &str) -> String {
    format!(r#"<m:texture2d id="{id}" path="{path}" contenttype="{ct}"{extra}/>"#)
}
fn group(id: u32, texid: u32) -> String {
    format!(r#"<m:texture2dgroup id="{id}" texid="{texid}">{COORDS}</m:texture2dgroup>"#)
}

#[test]
fn textured_triangles_become_split_uv_vertices_and_a_material() {
    // Triangle 1 gives vertex 0 a different coordinate than triangle 0 does.
    let res = [tex(1, "/3D/Textures/a.png", "image/png", r#" tilestyleu="mirror" tilestylev="clamp" filter="nearest""#), group(2, 1), quad(r#" pid="2" p1="0" p2="1" p3="2""#, r#" pid="2" p1="1" p2="2" p3="3""#, "")].concat();
    let out = import_bytes("split", &package(&model(r#" requiredextensions="m""#, &res), &[("3D/Textures/a.png", PNG)]));
    let (s, r) = (&out.scene, &out.report);
    assert!(!r.has_errors(), "{}", r.to_text());
    assert_eq!(s.images.len(), 1);
    assert_eq!((s.images[0].name.as_str(), s.images[0].mime_type.as_str(), s.images[0].data.as_slice()), ("a.png", "image/png", PNG));
    assert_eq!(s.images[0].uri.as_deref(), Some("3D/Textures/a.png"));
    assert_eq!(s.materials.len(), 1);
    let t = s.materials[0].base_color_texture.expect("base colour texture");
    assert_eq!((t.image, t.uv_set), (0, 0));
    assert_eq!((t.sampler.wrap_u, t.sampler.wrap_v), (WrapMode::MirroredRepeat, WrapMode::ClampToEdge));
    assert_eq!((t.sampler.mag_filter, t.sampler.min_filter), (Some(MagFilter::Nearest), Some(MinFilter::Nearest)));
    let m = &s.meshes[0];
    assert_eq!(m.positions.len(), 5, "vertex 0 is split in two");
    assert_eq!(m.uvs[0].len(), 5);
    assert_eq!(m.indices.len(), 6);
    assert_eq!(m.submeshes.len(), 1);
    assert_eq!(m.submeshes[0].material, Some(0));
    // The top-right corner (1, 1) in 3MF is (1, 0) in the IR.
    let corner = |tri: usize, c: usize| m.uvs[0][m.indices[tri * 3 + c] as usize];
    assert_eq!(corner(0, 2), [1.0, 0.0]);
    assert_eq!(corner(0, 0), [0.0, 1.0]);
    assert_eq!(corner(1, 0), [1.0, 1.0]);
    for (code, cat) in [
        ("3MF_IMAGES_READ", Category::Read),
        ("3MF_TEXTURES_READ", Category::Read),
        ("3MF_UV_FLIPPED", Category::Converted),
        ("3MF_VERTICES_SPLIT", Category::Converted),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}");
    }
    assert!(!has(r, "3MF_TEXTURES_DROPPED") && !has(r, "3MF_MATERIALS_DROPPED") && !has(r, "3MF_REQUIRED_EXTENSION"));
}

#[test]
fn object_default_property_and_two_textures() {
    // Object default: every triangle takes group 2 / index 0 unless it names its own.
    let res = [
        tex(1, "/3D/Textures/a.png", "image/png", ""),
        tex(3, "/3D/Textures/b.jpg", "image/jpeg", ""),
        group(2, 1),
        group(4, 3),
        quad("", r#" pid="4" p1="2" p2="2" p3="2""#, r#" pid="2" pindex="0""#),
    ]
    .concat();
    let out = import_bytes("two", &package(&model("", &res), &[("3D/Textures/a.png", PNG), ("3D/Textures/b.jpg", JPG)]));
    let (s, r) = (&out.scene, &out.report);
    assert_eq!(s.images.len(), 2);
    assert_eq!(s.images[1].mime_type, "image/jpeg");
    assert_eq!(s.materials.len(), 2);
    let m = &s.meshes[0];
    assert_eq!(m.submeshes.iter().map(|x| (x.start, x.count, x.material)).collect::<Vec<_>>(), [(0, 3, Some(0)), (3, 3, Some(1))]);
    // Triangle 0: one coordinate for all corners; triangle 1: another, so every corner splits as needed.
    assert!(m.uvs[0].iter().all(|uv| *uv == [0.0, 1.0] || *uv == [1.0, 0.0]), "{:?}", m.uvs[0]);
    assert!(!has(r, "3MF_MATERIALS_DROPPED"), "{}", r.to_text());
}

#[test]
fn missing_image_part_is_kept_without_pixels_and_reported() {
    let res = [tex(1, "/3D/Textures/gone.png", "image/png", ""), group(2, 1), quad(r#" pid="2" p1="0" p2="1" p3="2""#, "", "")].concat();
    let out = import_bytes("miss", &package(&model("", &res), &[]));
    let s = &out.scene;
    assert_eq!(s.images.len(), 1);
    assert!(s.images[0].data.is_empty());
    assert_eq!(s.images[0].uri.as_deref(), Some("3D/Textures/gone.png"));
    assert_eq!(s.materials[0].base_color_texture.map(|t| t.image), Some(0));
    let e = entry(&out.report, "3MF_IMAGE_MISSING");
    assert_eq!(e.category, Category::Dropped);
    assert!(e.message.contains("3D/Textures/gone.png"));
}

#[test]
fn untrusted_texture_paths_are_never_looked_up() {
    for bad in ["../secret.png", "/3D/../secret.png", "http://example.com/x.png", "C:/x/y.png", "//srv/share/x.png"] {
        // The target exists in the package, so a lookup would succeed.
        let res = [tex(1, bad, "image/png", ""), group(2, 1), quad(r#" pid="2" p1="0" p2="1" p3="2""#, "", "")].concat();
        let out = import_bytes("esc", &package(&model("", &res), &[("secret.png", PNG), ("3D/secret.png", PNG)]));
        let s = &out.scene;
        assert!(s.images.is_empty() && s.materials.is_empty(), "{bad}");
        assert_eq!(s.meshes[0].positions.len(), 4, "{bad}: untextured mesh is not split");
        let e = entry(&out.report, "3MF_IMAGE_PATH_REJECTED");
        assert_eq!(e.category, Category::Dropped, "{bad}");
        assert!(e.message.contains(bad), "{bad}: {}", e.message);
    }
}

#[test]
fn unresolvable_property_references_are_still_reported() {
    // pid 9 names no texture group; the colour group is dropped by the materials rule.
    let res = [
        r##"<m:colorgroup id="5"><m:color color="#00FF00"/></m:colorgroup>"##.to_string(),
        quad(r#" pid="5" p1="0" p2="0" p3="0""#, r#" pid="2" p1="7" p2="7" p3="7""#, r#" pid="5" pindex="0""#),
        tex(1, "/3D/Textures/a.png", "image/png", ""),
        group(2, 1),
    ]
    .concat();
    let out = import_bytes("unres", &package(&model("", &res), &[("3D/Textures/a.png", PNG)]));
    let r = &out.report;
    assert_eq!(entry(r, "3MF_TRIANGLE_PROPERTIES_DROPPED").category, Category::Dropped);
    assert_eq!(entry(r, "3MF_MATERIALS_DROPPED").category, Category::Dropped);
    assert!(entry(r, "3MF_MATERIALS_DROPPED").message.contains("m:colorgroup"));
    // Nothing textured: a plain single-submesh mesh.
    assert_eq!(out.scene.meshes[0].positions.len(), 4);
    assert!(out.scene.materials.is_empty());
}

#[test]
fn texture_import_is_deterministic() {
    let res = [tex(1, "/3D/Textures/a.png", "image/png", ""), group(2, 1), quad(r#" pid="2" p1="0" p2="1" p3="2""#, r#" pid="2" p1="1" p2="2" p3="3""#, "")].concat();
    let bytes = package(&model("", &res), &[("3D/Textures/a.png", PNG)]);
    let (a, b) = (import_bytes("da", &bytes), import_bytes("db", &bytes));
    assert_eq!(a.report, b.report);
    assert_eq!((a.scene.images, a.scene.materials, a.scene.meshes), (b.scene.images, b.scene.materials, b.scene.meshes));
}
