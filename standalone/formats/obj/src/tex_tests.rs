//! Texture support through the real plugin host: MTL texture import, missing
//! images, untrusted paths, export of maps and image files, round trips,
//! determinism and the exporter's own dropped-data reports.

use super::*;
use bw_core::{Category, FidelityReport};
use bw_ir::{
    AlphaMode, IrAnimationClip, IrImage, IrMaterial, IrMesh, IrNode, IrSampler, IrScene, IrTextureRef, IrUvTransform,
    Submesh, WrapMode,
};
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
        let p = std::env::temp_dir().join(format!("bw_objt_{tag}_{}_{n}", std::process::id()));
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

const OBJ: &str = "mtllib t.mtl\no Quad\nv 0 0 0\nv 1 0 0\nv 1 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nusemtl m\nf 1/1 2/2 3/3\n";

fn import(obj: &Path) -> bw_plugin_host::ImportOutcome {
    reg().import(obj, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn textured_mtl_imports_every_slot() {
    let t = Tmp::new("imp");
    t.write("t.obj", OBJ);
    t.write(
        "t.mtl",
        "newmtl m\nKd 1 1 1\nKe 0.5 0.25 0\nmap_Kd -o 0.25 0.25 -s 2 2 -clamp on tex/color.png\nmap_d -o 0.25 0.25 -s 2 2 -clamp on tex/color.png\nmap_Bump -bm 0.5 normal.jpg\nmap_Ke glow.png\nmap_Pr orm.png\nmap_Pm orm.png\nmap_Ka ao.png\n",
    );
    t.write("tex/color.png", PNG);
    t.write("normal.jpg", JPG);
    t.write("glow.png", PNG);
    t.write("orm.png", [PNG, b"orm"].concat());
    let out = import(&t.0.join("t.obj"));
    let (s, r) = (&out.scene, &out.report);
    assert!(!r.has_errors(), "{}", r.to_text());
    assert_eq!(s.images.len(), 4, "{}", r.to_text());
    let names: Vec<(&str, &str, &[u8])> = s.images.iter().map(|i| (i.name.as_str(), i.mime_type.as_str(), i.data.as_slice())).collect();
    assert_eq!(names[0], ("color.png", "image/png", PNG));
    assert_eq!(names[1], ("normal.jpg", "image/jpeg", JPG));
    assert_eq!(s.images[0].uri.as_deref(), Some("tex/color.png"));
    let m = &s.materials[0];
    let base = m.base_color_texture.unwrap();
    assert_eq!(base.image, 0);
    assert_eq!((base.sampler.wrap_u, base.sampler.wrap_v), (WrapMode::ClampToEdge, WrapMode::ClampToEdge));
    // -o 0.25 0.25 -s 2 2 on bottom-left coordinates: v offset = 1 - 2 - 0.25.
    assert_eq!(base.transform, Some(IrUvTransform { offset: [0.25, -1.25], rotation: 0.0, scale: [2.0, 2.0] }));
    assert_eq!(m.normal_texture.unwrap().image, 1);
    assert_eq!(m.normal_scale, 0.5);
    assert_eq!(m.emissive_texture.unwrap().image, 2);
    assert_eq!(m.emissive_factor, [0.5, 0.25, 0.0]);
    assert_eq!(m.metallic_roughness_texture.unwrap().image, 3);
    assert_eq!(m.alpha_mode, AlphaMode::Blend);
    assert!(m.occlusion_texture.is_none());
    for (code, cat) in [
        ("OBJ_IMAGES_READ", Category::Read),
        ("OBJ_TEXTURES_READ", Category::Read),
        ("OBJ_ALPHA_MODE_BLEND", Category::Converted),
        ("OBJ_UV_TRANSFORM_CONVERTED", Category::Converted),
        ("OBJ_BUMP_ASSUMED_NORMAL", Category::Approximated),
        ("OBJ_MR_PACKED_ASSUMED", Category::Approximated),
        ("OBJ_TEXTURES_DROPPED", Category::Dropped),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}");
    }
    assert!(entry(r, "OBJ_TEXTURES_DROPPED").message.contains("map_Ka"));
    assert!(!has(r, "OBJ_IMAGE_MISSING"));
}

#[test]
fn missing_image_is_kept_without_pixels_and_reported() {
    let t = Tmp::new("miss");
    t.write("t.obj", OBJ);
    t.write("t.mtl", "newmtl m\nmap_Kd nowhere.png\nmap_Bump nowhere.png\n");
    let out = import(&t.0.join("t.obj"));
    let s = &out.scene;
    assert_eq!(s.images.len(), 1, "one image per path");
    assert!(s.images[0].data.is_empty());
    assert_eq!(s.images[0].uri.as_deref(), Some("nowhere.png"));
    assert_eq!(s.images[0].mime_type, "image/png");
    assert_eq!(s.materials[0].base_color_texture.unwrap().image, 0);
    assert_eq!(s.materials[0].normal_texture.unwrap().image, 0);
    let e = entry(&out.report, "OBJ_IMAGE_MISSING");
    assert_eq!(e.category, Category::Dropped);
    assert!(e.message.contains("nowhere.png"));
}

#[test]
fn untrusted_image_paths_are_rejected_and_never_read() {
    let t = Tmp::new("esc");
    // A real file outside the model directory must not be read through `..`.
    t.write("secret.png", PNG);
    t.write("m/t.obj", OBJ);
    t.write(
        "m/t.mtl",
        "newmtl m\nmap_Kd ../secret.png\nmap_Bump /etc/passwd\nmap_Ke http://example.com/x.png\nmap_d C:\\x\\y.png\nmap_Pr sub\\..\\..\\secret.png\n",
    );
    let out = import(&t.0.join("m/t.obj"));
    let s = &out.scene;
    assert!(s.images.is_empty(), "nothing read: {:?}", s.images.iter().map(|i| &i.name).collect::<Vec<_>>());
    assert!(s.materials[0].base_color_texture.is_none() && s.materials[0].normal_texture.is_none());
    let e = entry(&out.report, "OBJ_IMAGE_PATH_REJECTED");
    assert_eq!(e.category, Category::Dropped);
    for p in ["../secret.png", "/etc/passwd", "http://example.com/x.png"] {
        assert!(e.message.contains(p), "{p}: {}", e.message);
    }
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
        nodes: vec![IrNode {
            id: 0,
            name: "Quad".into(),
            parent: None,
            local: Trs::IDENTITY,
            mesh: Some(0),
            skeleton: None,
            tags: vec![],
            visible: true,
        }],
        materials: vec![m],
        images,
        ..Default::default()
    }
}

fn img(name: &str, mime: &str, data: &[u8]) -> IrImage {
    IrImage { name: name.into(), mime_type: mime.into(), data: data.to_vec(), uri: None }
}

fn clamp() -> IrSampler {
    IrSampler { wrap_u: WrapMode::ClampToEdge, wrap_v: WrapMode::ClampToEdge, ..Default::default() }
}

fn textured() -> IrScene {
    let mut m = IrMaterial::basic("mat", [1.0, 1.0, 1.0, 1.0], 0.0, 0.5);
    m.base_color_texture = Some(IrTextureRef {
        image: 0,
        uv_set: 0,
        sampler: clamp(),
        transform: Some(IrUvTransform { offset: [0.25, 0.125], rotation: 0.0, scale: [1.0, 0.5] }),
    });
    m.normal_texture = Some(IrTextureRef::new(1));
    m.normal_scale = 0.5;
    m.emissive_texture = Some(IrTextureRef::new(0));
    m.emissive_factor = [0.5, 0.0, 0.0];
    m.metallic_roughness_texture = Some(IrTextureRef::new(1));
    m.alpha_mode = AlphaMode::Blend;
    scene(m, vec![img("Body Color.png", "image/png", PNG), img("n.ormal", "", JPG)])
}

fn export_into(s: &IrScene, dir: &Tmp) -> (PathBuf, bw_plugin_host::ExportOutcome) {
    let p = dir.0.join("m.obj");
    let out = reg().export(s, &p, OpOptions::default()).unwrap_or_else(|e| panic!("{e:?}"));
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
fn export_writes_maps_and_image_files_and_round_trips() {
    let t = Tmp::new("rt");
    let s = textured();
    let (obj, out) = export_into(&s, &t);
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    let files: Vec<String> = listing(&t.0).into_iter().map(|f| f.0).collect();
    assert_eq!(files, ["m.mtl", "m.obj", "m_0_Body_Color.png", "m_1_n_ormal.jpg"]);
    assert_eq!(std::fs::read(t.0.join("m_0_Body_Color.png")).unwrap(), PNG);
    assert_eq!(std::fs::read(t.0.join("m_1_n_ormal.jpg")).unwrap(), JPG);
    let mtl = std::fs::read_to_string(t.0.join("m.mtl")).unwrap();
    for line in [
        "Ke 0.5 0 0\n",
        "map_Kd -o 0.25 0.375 -s 1 0.5 -clamp on m_0_Body_Color.png\n",
        "map_d -o 0.25 0.375 -s 1 0.5 -clamp on m_0_Body_Color.png\n",
        "map_Bump -bm 0.5 m_1_n_ormal.jpg\n",
        "map_Ke m_0_Body_Color.png\n",
        "map_Pr m_1_n_ormal.jpg\nmap_Pm m_1_n_ormal.jpg\n",
    ] {
        assert!(mtl.contains(line), "{line:?} missing from:\n{mtl}");
    }
    let r = &out.report;
    assert_eq!(entry(r, "OBJ_IMAGES_WRITTEN").category, Category::Converted);
    assert_eq!(entry(r, "OBJ_MR_TEXTURE_APPROXIMATED").category, Category::Approximated);
    for code in ["OBJ_TEXTURES_DROPPED", "OBJ_IMAGES_DROPPED", "OBJ_MATERIAL_EXTRAS_DROPPED", "OBJ_ANIMATIONS_DROPPED"] {
        assert!(!has(r, code), "{code}:\n{}", r.to_text());
    }

    let b = import(&obj).scene;
    assert_eq!(b.images.len(), 2);
    for (a, c) in s.images.iter().zip(&b.images) {
        assert_eq!((a.data.as_slice(), c.mime_type.as_str()), (c.data.as_slice(), if a.data == PNG { "image/png" } else { "image/jpeg" }));
    }
    let (m, n) = (&s.materials[0], &b.materials[0]);
    assert_eq!(n.base_color_texture, m.base_color_texture);
    assert_eq!(n.normal_texture, m.normal_texture);
    assert_eq!(n.emissive_texture, m.emissive_texture);
    assert_eq!(n.metallic_roughness_texture, m.metallic_roughness_texture);
    assert_eq!((n.normal_scale, n.emissive_factor, n.alpha_mode), (0.5, [0.5, 0.0, 0.0], AlphaMode::Blend));
    assert!(n.occlusion_texture.is_none());
}

#[test]
fn export_is_deterministic() {
    let (a, b) = (Tmp::new("da"), Tmp::new("db"));
    let s = textured();
    let (_, ra) = export_into(&s, &a);
    let (_, rb) = export_into(&s, &b);
    assert_eq!(listing(&a.0), listing(&b.0));
    assert_eq!(ra.report, rb.report);
}

#[test]
fn exporter_reports_what_it_cannot_write() {
    let t = Tmp::new("drop");
    let mut m = IrMaterial::basic("mat", [1.0; 4], 0.0, 0.5);
    m.occlusion_texture = Some(IrTextureRef::new(0));
    m.occlusion_strength = 0.5;
    m.double_sided = true;
    m.alpha_mode = AlphaMode::Mask;
    m.alpha_cutoff = 0.25;
    m.base_color_texture = Some(IrTextureRef { sampler: IrSampler { wrap_u: WrapMode::MirroredRepeat, ..Default::default() }, transform: Some(IrUvTransform { offset: [0.0; 2], rotation: 1.0, scale: [1.0; 2] }), ..IrTextureRef::new(0) });
    m.normal_texture = Some(IrTextureRef { uv_set: 1, ..IrTextureRef::new(0) });
    m.emissive_texture = Some(IrTextureRef::new(1)); // pixel-less image
    let mut s = scene(m, vec![img("a.png", "", PNG), IrImage { name: "gone".into(), uri: None, ..Default::default() }, img("unused", "image/png", PNG)]);
    s.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![] });
    let (_, out) = export_into(&s, &t);
    let r = &out.report;
    for (code, cat) in [
        ("OBJ_TEXTURES_DROPPED", Category::Dropped),
        ("OBJ_IMAGE_DATA_MISSING", Category::Dropped),
        ("OBJ_IMAGES_DROPPED", Category::Dropped),
        ("OBJ_UV_ROTATION_DROPPED", Category::Dropped),
        ("OBJ_SAMPLER_APPROXIMATED", Category::Approximated),
        ("OBJ_ALPHA_MODE_APPROXIMATED", Category::Approximated),
        ("OBJ_MATERIAL_EXTRAS_DROPPED", Category::Dropped),
        ("OBJ_ANIMATIONS_DROPPED", Category::Dropped),
    ] {
        assert_eq!(entry(r, code).category, cat, "{code}:\n{}", r.to_text());
    }
    let extras = &entry(r, "OBJ_MATERIAL_EXTRAS_DROPPED").message;
    for f in ["occlusion_strength", "double_sided", "alpha_cutoff"] {
        assert!(extras.contains(f), "{f}: {extras}");
    }
    // The only writable image is image 0 (base colour); the unused one is not written.
    let files: Vec<String> = listing(&t.0).into_iter().map(|f| f.0).collect();
    assert_eq!(files, ["m.mtl", "m.obj", "m_0_a.png"]);
}

#[test]
fn untextured_scenes_still_report_animations_themselves() {
    let t = Tmp::new("anim");
    let mut s = scene(IrMaterial::basic("mat", [1.0; 4], 0.0, 0.5), vec![]);
    s.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![] });
    let (_, out) = export_into(&s, &t);
    assert!(has(&out.report, "OBJ_ANIMATIONS_DROPPED"));
    assert!(!has(&out.report, "OBJ_IMAGES_WRITTEN"));
    assert_eq!(listing(&t.0).len(), 2);
}
