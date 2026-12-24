//! Texture support through the real plugin host: the `TextureFile` comment
//! with vertex UVs, missing images, untrusted paths, export of the comment,
//! UVs and image file, round trip, determinism and the exporter's own
//! dropped-data reports.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{AlphaMode, IrAnimationClip, IrImage, IrMaterial, IrMesh, IrNode, IrSampler, IrScene, IrTextureRef, Submesh, WrapMode};
use bw_math::Trs;
use bw_plugin_host::{OpOptions, Registry};
use std::path::{Path, PathBuf};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-bytes";
const JPG: &[u8] = b"\xFF\xD8\xFF\xE0fake-jpeg-bytes";

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_plyt_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&p, data).unwrap();
        p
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

fn ply(comment: &str, uv: (&str, &str)) -> String {
    format!(
        "ply\nformat ascii 1.0\n{comment}element vertex 3\nproperty float x\nproperty float y\nproperty float z\nproperty float {}\nproperty float {}\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0 0 0\n1 0 0 1 0\n1 1 0 1 1\n3 0 1 2\n",
        uv.0, uv.1
    )
}

fn import(p: &Path) -> bw_plugin_host::ImportOutcome {
    reg().import(p, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn texture_file_comment_with_uvs_imports_a_base_colour_texture() {
    for (names, uv) in [("s t", ("s", "t")), ("u v", ("u", "v")), ("texture_u texture_v", ("texture_u", "texture_v"))] {
        let t = Tmp::new("imp");
        t.write("m.ply", ply("comment TextureFile tex/body.png\n", uv));
        t.write("tex/body.png", PNG);
        let out = import(&t.0.join("m.ply"));
        let (s, r) = (&out.scene, &out.report);
        assert!(!r.has_errors(), "{names}: {}", r.to_text());
        assert_eq!(s.images.len(), 1, "{names}");
        assert_eq!((s.images[0].name.as_str(), s.images[0].mime_type.as_str(), s.images[0].data.as_slice()), ("body.png", "image/png", PNG));
        assert_eq!(s.images[0].uri.as_deref(), Some("tex/body.png"));
        assert_eq!(s.materials.len(), 1);
        assert_eq!(s.materials[0].base_color_texture.map(|t| (t.image, t.uv_set)), Some((0, 0)));
        assert_eq!(s.meshes[0].submeshes[0].material, Some(0));
        // v is flipped to the top-left origin.
        assert_eq!(s.meshes[0].uvs[0][2], [1.0, 0.0], "{names}");
        assert_eq!(entry(r, "PLY_IMAGE_READ").category, Category::Read);
        assert_eq!(entry(r, "PLY_TEXTURE_READ").category, Category::Read);
        assert!(!has(r, "PLY_IMAGE_MISSING") && !has(r, "PLY_TEXTURE_WITHOUT_UVS"));
    }
}

#[test]
fn no_comment_means_no_material() {
    let t = Tmp::new("none");
    t.write("m.ply", ply("", ("s", "t")));
    let out = import(&t.0.join("m.ply"));
    assert!(out.scene.materials.is_empty() && out.scene.images.is_empty());
}

#[test]
fn texture_without_uvs_is_kept_and_warned() {
    let t = Tmp::new("nouv");
    t.write(
        "m.ply",
        "ply\nformat ascii 1.0\ncomment TextureFile a.png\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n1 1 0\n3 0 1 2\n",
    );
    t.write("a.png", PNG);
    let out = import(&t.0.join("m.ply"));
    assert_eq!(out.scene.images.len(), 1);
    assert_eq!(entry(&out.report, "PLY_TEXTURE_WITHOUT_UVS").category, Category::Warning);
}

#[test]
fn missing_image_is_kept_without_pixels_and_reported() {
    let t = Tmp::new("miss");
    t.write("m.ply", ply("comment TextureFile nowhere.png\n", ("s", "t")));
    let out = import(&t.0.join("m.ply"));
    let s = &out.scene;
    assert_eq!(s.images.len(), 1);
    assert!(s.images[0].data.is_empty());
    assert_eq!(s.images[0].uri.as_deref(), Some("nowhere.png"));
    assert_eq!(s.materials[0].base_color_texture.map(|t| t.image), Some(0));
    let e = entry(&out.report, "PLY_IMAGE_MISSING");
    assert_eq!(e.category, Category::Dropped);
    assert!(e.message.contains("nowhere.png"));
}

#[test]
fn untrusted_image_paths_are_rejected_and_never_read() {
    for bad in ["../secret.png", "/etc/passwd", "http://example.com/x.png", "C:\\x\\y.png", "sub\\..\\..\\secret.png"] {
        let t = Tmp::new("esc");
        t.write("secret.png", PNG);
        t.write("m/m.ply", ply(&format!("comment TextureFile {bad}\n"), ("s", "t")));
        let out = import(&t.0.join("m/m.ply"));
        assert!(out.scene.images.is_empty() && out.scene.materials.is_empty(), "{bad}");
        let e = entry(&out.report, "PLY_IMAGE_PATH_REJECTED");
        assert_eq!(e.category, Category::Dropped, "{bad}");
        assert!(e.message.contains(bad.split('\\').next().unwrap_or(bad)), "{bad}: {}", e.message);
    }
}

#[test]
fn further_texture_file_comments_are_reported() {
    let t = Tmp::new("two");
    t.write("m.ply", ply("comment TextureFile a.png\ncomment TextureFile b.png\n", ("s", "t")));
    t.write("a.png", PNG);
    t.write("b.png", JPG);
    let out = import(&t.0.join("m.ply"));
    assert_eq!(out.scene.images.len(), 1);
    assert_eq!(entry(&out.report, "PLY_TEXTUREFILE_EXTRA").category, Category::Dropped);
}

fn quad() -> IrMesh {
    IrMesh {
        id: 0,
        name: "Quad".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]],
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![Submesh { start: 0, count: 6, material: Some(0) }],
        ..Default::default()
    }
}

fn scene(m: IrMaterial, images: Vec<IrImage>) -> IrScene {
    IrScene {
        meshes: vec![quad()],
        nodes: vec![IrNode { id: 0, name: "Quad".into(), parent: None, local: Trs::IDENTITY, mesh: Some(0), skeleton: None, tags: vec![], visible: true }],
        materials: vec![m],
        images,
        ..Default::default()
    }
}

fn img(name: &str, mime: &str, data: &[u8]) -> IrImage {
    IrImage { name: name.into(), mime_type: mime.into(), data: data.to_vec(), uri: None }
}

fn textured() -> IrScene {
    let mut m = IrMaterial::basic("mat", [1.0; 4], 0.0, 0.5);
    m.base_color_texture = Some(IrTextureRef::new(0));
    scene(m, vec![img("Body Color.png", "image/png", PNG)])
}

fn export_into(s: &IrScene, dir: &Tmp, format: &str) -> (PathBuf, bw_plugin_host::ExportOutcome) {
    let p = dir.0.join("m.ply");
    let opts = OpOptions { options_json: Some(format!("{{\"format\":\"{format}\"}}")), ..OpOptions::default() };
    let out = reg().export(s, &p, opts).unwrap_or_else(|e| panic!("{e:?}"));
    (p, out)
}

fn listing(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap())
        })
        .collect();
    v.sort();
    v
}

#[test]
fn export_writes_comment_uvs_and_image_and_round_trips() {
    for format in ["ascii", "binary_little_endian", "binary_big_endian"] {
        let t = Tmp::new("rt");
        let s = textured();
        let (p, out) = export_into(&s, &t, format);
        assert!(!out.report.has_errors(), "{}", out.report.to_text());
        let files: Vec<String> = listing(&t.0).into_iter().map(|f| f.0).collect();
        assert_eq!(files, ["m.ply", "m_0_Body_Color.png"], "{format}");
        assert_eq!(std::fs::read(t.0.join("m_0_Body_Color.png")).unwrap(), PNG);
        let raw = std::fs::read(&p).unwrap();
        let head = String::from_utf8_lossy(&raw[..raw.len().min(400)]).into_owned();
        assert!(head.contains("comment TextureFile m_0_Body_Color.png\n"), "{head}");
        assert!(head.contains("property float s\nproperty float t"), "{head}");
        assert_eq!(entry(&out.report, "PLY_TEXTURE_WRITTEN").category, Category::Converted);
        for code in ["PLY_TEXTURES_DROPPED", "PLY_IMAGES_DROPPED", "PLY_MATERIAL_EXTRAS_DROPPED", "PLY_ANIMATIONS_DROPPED"] {
            assert!(!has(&out.report, code), "{code}:\n{}", out.report.to_text());
        }
        let b = import(&p).scene;
        assert_eq!(b.images.len(), 1);
        assert_eq!((b.images[0].data.as_slice(), b.images[0].mime_type.as_str()), (PNG, "image/png"));
        assert_eq!(b.materials[0].base_color_texture, s.materials[0].base_color_texture);
        assert_eq!(b.meshes[0].uvs[0], s.meshes[0].uvs[0]);
        assert_eq!(b.meshes[0].submeshes[0].material, Some(0));
    }
}

#[test]
fn export_is_deterministic() {
    let (a, b) = (Tmp::new("da"), Tmp::new("db"));
    let s = textured();
    let (_, ra) = export_into(&s, &a, "binary_little_endian");
    let (_, rb) = export_into(&s, &b, "binary_little_endian");
    assert_eq!(listing(&a.0), listing(&b.0));
    assert_eq!(ra.report, rb.report);
}

#[test]
fn exporter_reports_what_it_cannot_write() {
    let t = Tmp::new("drop");
    let mut m = IrMaterial::basic("mat", [1.0; 4], 0.0, 0.5);
    m.base_color_texture = Some(IrTextureRef { sampler: IrSampler { wrap_u: WrapMode::ClampToEdge, ..Default::default() }, ..IrTextureRef::new(0) });
    m.normal_texture = Some(IrTextureRef::new(1));
    m.emissive_factor = [1.0, 0.0, 0.0];
    m.double_sided = true;
    m.alpha_mode = AlphaMode::Blend;
    let mut s = scene(m, vec![img("a.png", "", PNG), img("n.jpg", "", JPG), img("unused", "", PNG)]);
    s.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![] });
    let (_, out) = export_into(&s, &t, "ascii");
    let r = &out.report;
    for (code, cat) in [
        ("PLY_TEXTURES_DROPPED", Category::Dropped),
        ("PLY_TEXTURE_SETTINGS_DROPPED", Category::Dropped),
        ("PLY_IMAGES_DROPPED", Category::Dropped),
        ("PLY_MATERIAL_EXTRAS_DROPPED", Category::Dropped),
        ("PLY_MATERIALS_DROPPED", Category::Dropped),
        ("PLY_ANIMATIONS_DROPPED", Category::Dropped),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}:\n{}", r.to_text());
    }
    // Only the base-colour image is written.
    let files: Vec<String> = listing(&t.0).into_iter().map(|f| f.0).collect();
    assert_eq!(files, ["m.ply", "m_0_a.png"]);
}

#[test]
fn untextured_scene_writes_no_image_and_no_comment() {
    let t = Tmp::new("plain");
    let mut s = scene(IrMaterial::basic("mat", [1.0; 4], 0.0, 0.5), vec![]);
    s.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![] });
    let (p, out) = export_into(&s, &t, "ascii");
    assert!(has(&out.report, "PLY_ANIMATIONS_DROPPED"));
    assert!(!has(&out.report, "PLY_TEXTURE_WRITTEN"));
    assert_eq!(listing(&t.0).len(), 1);
    assert!(!std::fs::read_to_string(p).unwrap().contains("TextureFile"));
}
