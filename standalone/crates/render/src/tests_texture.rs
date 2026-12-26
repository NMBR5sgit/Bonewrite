//! Textured materials: decoding, limits, mip chain, UV transform, sampler
//! mapping, the decode cache and headless renders of a textured quad.

use super::texture::*;
use super::*;
use glam::{Mat4, Vec2, Vec3};
use std::io::Cursor;

const W: u32 = 64;
const H: u32 = 48;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

// ------------------------------------------------------------------- helpers

fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    image::RgbaImage::from_raw(w, h, rgba.to_vec()).unwrap().write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

fn jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let data: Vec<u8> = (0..w * h).flat_map(|_| rgb).collect();
    let mut out = Vec::new();
    image::RgbImage::from_raw(w, h, data).unwrap().write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg).unwrap();
    out
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// 2x2 image: top-left red, top-right green, bottom-left blue, bottom-right white.
fn quadrants(tl: [u8; 4]) -> Vec<u8> {
    png(2, 2, &[tl, GREEN, BLUE, WHITE].concat())
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// A real PNG whose header claims `w` x `h` (with a valid header CRC).
fn png_claiming(w: u32, h: u32) -> Vec<u8> {
    let mut p = quadrants(RED);
    p[16..20].copy_from_slice(&w.to_be_bytes());
    p[20..24].copy_from_slice(&h.to_be_bytes());
    let crc = crc32(&p[12..29]);
    p[29..33].copy_from_slice(&crc.to_be_bytes());
    p
}

fn input<'a>(name: &'a str, data: &'a [u8]) -> ImageInput<'a> {
    ImageInput { name, data }
}

// ------------------------------------------------------------------ decoding

#[test]
fn png_decodes_exactly() {
    let px: Vec<u8> = vec![10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let d = decode_image(&png(3, 2, &px), 4096).unwrap();
    assert_eq!((d.width, d.height, d.downscaled_from), (3, 2, None));
    assert_eq!(d.rgba, px);
}

#[test]
fn jpeg_decodes_to_opaque_rgba() {
    let d = decode_image(&jpeg(16, 8, [200, 40, 40]), 4096).unwrap();
    assert_eq!((d.width, d.height), (16, 8));
    assert_eq!(d.rgba.len(), 16 * 8 * 4);
    for p in d.rgba.as_chunks::<4>().0 {
        assert!(p[0].abs_diff(200) < 12 && p[1].abs_diff(40) < 12 && p[2].abs_diff(40) < 12 && p[3] == 255, "{p:?}");
    }
}

#[test]
fn corrupt_and_foreign_data_is_an_error_not_a_panic() {
    assert_eq!(decode_image(&[], 4096), Err(TextureError::Empty));
    assert_eq!(decode_image(b"definitely not an image at all", 4096), Err(TextureError::Unsupported));
    assert_eq!(decode_image(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;", 4096), Err(TextureError::Unsupported));
    let good = png(8, 8, &[200; 8 * 8 * 4]);
    // Truncated mid-stream.
    assert!(matches!(decode_image(&good[..good.len() / 2], 4096), Err(TextureError::Corrupt(_))));
    // Signature only.
    assert!(decode_image(&good[..8], 4096).is_err());
    // Every prefix and a damaged copy: whatever happens, no panic.
    let mut damaged = good.clone();
    for b in damaged.iter_mut().skip(40).step_by(3) {
        *b ^= 0xA5;
    }
    let _ = decode_image(&damaged, 4096);
    for n in 0..good.len() {
        let _ = decode_image(&good[..n], 4096);
    }
    let j = jpeg(16, 16, [10, 200, 90]);
    for n in 0..j.len() {
        let _ = decode_image(&j[..n], 4096);
    }
    let mut jd = j.clone();
    for b in jd.iter_mut().skip(100).step_by(7) {
        *b = !*b;
    }
    let _ = decode_image(&jd, 4096);
    // The messages are meant for the user.
    assert!(TextureError::Corrupt("x".into()).to_string().contains("cannot be decoded"));
}

#[test]
fn oversize_headers_are_refused_before_decoding() {
    // Over the side limit.
    assert_eq!(decode_image(&png_claiming(MAX_SIDE + 1, 1), 4096), Err(TextureError::Oversize { width: MAX_SIDE + 1, height: 1 }));
    assert_eq!(probe_dimensions(&png_claiming(20_000, 20_000)), Err(TextureError::Oversize { width: 20_000, height: 20_000 }));
    // Within the side limit but over 256 megapixels.
    assert_eq!(probe_dimensions(&png_claiming(MAX_SIDE, MAX_SIDE)), Err(TextureError::Oversize { width: MAX_SIDE, height: MAX_SIDE }));
    // A header of exactly the limit passes the probe (it is not decoded here).
    assert_eq!(probe_dimensions(&png_claiming(16_000, 16_000)), Ok((16_000, 16_000)));
    assert_eq!(probe_dimensions(&png_claiming(MAX_SIDE, 1)), Ok((MAX_SIDE, 1)));
    // Zero size.
    assert!(matches!(probe_dimensions(&png_claiming(0, 4)), Err(TextureError::Corrupt(_)) | Err(TextureError::Oversize { .. })));
}

#[test]
fn large_images_are_downscaled_to_the_gpu_limit() {
    let src = png(16, 8, &[128; 16 * 8 * 4]);
    let d = decode_image(&src, 4).unwrap();
    assert_eq!((d.width, d.height, d.downscaled_from), (4, 2, Some((16, 8))));
    assert_eq!(d.rgba.len(), 4 * 2 * 4);
    assert!(d.rgba.as_chunks::<4>().0.iter().all(|p| p.iter().all(|&c| c.abs_diff(128) <= 1)), "flat colour survives the filter");
    // A limit of 0 is clamped to 1.
    let d = decode_image(&src, 0).unwrap();
    assert_eq!((d.width, d.height), (1, 1));
    // Not downscaled when it fits.
    assert_eq!(decode_image(&src, 16).unwrap().downscaled_from, None);
}

// ----------------------------------------------------------------------- mips

#[test]
fn mip_chain_sizes_and_linear_averaging() {
    assert_eq!(mip_level_count(1, 1), 1);
    assert_eq!(mip_level_count(5, 3), 3);
    assert_eq!(mip_level_count(256, 64), 9);
    assert_eq!(mip_size(5, 3, 1), (2, 1));
    assert_eq!(mip_size(5, 3, 2), (1, 1));
    let p = prepare(&png(5, 3, &[77; 5 * 3 * 4]), 4096).unwrap();
    assert_eq!(p.levels.len(), 3);
    assert_eq!(p.levels[1].len(), 2 * 4);
    assert_eq!(p.levels[2].len(), 4);
    // Black and white average to 0.5 in linear light, which is 188 in sRGB.
    let bw = [0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255];
    let chain = mip_chain(2, 2, &bw);
    assert_eq!(chain.len(), 1);
    assert!(chain[0][0].abs_diff(188) <= 1 && chain[0][1].abs_diff(188) <= 1 && chain[0][2].abs_diff(188) <= 1, "{:?}", chain[0]);
    assert_eq!(chain[0][3], 255);
    // 1x1 has no further levels.
    assert!(mip_chain(1, 1, &[1, 2, 3, 4]).is_empty());
}

#[test]
fn fingerprint_depends_on_content_and_length() {
    let a = fingerprint(b"abcdefghij");
    assert_eq!(a, fingerprint(b"abcdefghij"));
    assert_ne!(a, fingerprint(b"abcdefghik"));
    assert_ne!(a, fingerprint(b"abcdefghi"));
    assert_ne!(fingerprint(b""), fingerprint(b"\0"));
}

// ------------------------------------------------------------ UV and samplers

fn near(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5
}

#[test]
fn uv_transform_matrix_is_translate_rotate_scale() {
    let id = UvTransform::default();
    assert_eq!(id.rows(), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
    assert!(near(id.apply([0.3, 0.7]), [0.3, 0.7]));
    // glTF: R = [cos sin; -sin cos], so a quarter turn takes (1,0) to (0,-1).
    let quarter = UvTransform { rotation: std::f32::consts::FRAC_PI_2, ..id };
    assert!(near(quarter.apply([1.0, 0.0]), [0.0, -1.0]));
    assert!(near(quarter.apply([0.0, 1.0]), [1.0, 0.0]));
    // Scale first, then rotate, then translate.
    let t = UvTransform { offset: [0.5, 0.25], rotation: std::f32::consts::FRAC_PI_2, scale: [2.0, 3.0] };
    assert!(near(t.apply([1.0, 0.0]), [0.5, 0.25 - 2.0]), "{:?}", t.apply([1.0, 0.0]));
    assert!(near(t.apply([0.0, 1.0]), [0.5 + 3.0, 0.25]), "{:?}", t.apply([0.0, 1.0]));
    // Rows are exactly the matrix product T * R * S.
    let (s, c) = t.rotation.sin_cos();
    assert_eq!(t.rows(), [[c * 2.0, s * 3.0, 0.5], [-s * 2.0, c * 3.0, 0.25]]);
    // Pure offset and scale.
    let os = UvTransform { offset: [0.1, 0.2], rotation: 0.0, scale: [4.0, 0.5] };
    assert!(near(os.apply([0.5, 0.5]), [2.1, 0.45]));
}

#[test]
fn sampler_maps_wrap_and_filters() {
    let d = SamplerDesc::default().to_wgpu();
    assert_eq!((d.address_mode_u, d.address_mode_v), (wgpu::AddressMode::Repeat, wgpu::AddressMode::Repeat));
    assert_eq!((d.mag_filter, d.min_filter, d.mipmap_filter), (wgpu::FilterMode::Linear, wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear), "unset filters are linear, with mipmaps");
    assert_eq!(d.lod_max_clamp, 32.0);
    assert!(SamplerDesc::default().uses_mipmaps());

    let s = SamplerDesc { wrap_u: Wrap::ClampToEdge, wrap_v: Wrap::MirroredRepeat, mag_filter: Some(MagFilter::Nearest), min_filter: Some(MinFilter::Nearest) };
    let d = s.to_wgpu();
    assert_eq!((d.address_mode_u, d.address_mode_v), (wgpu::AddressMode::ClampToEdge, wgpu::AddressMode::MirrorRepeat));
    assert_eq!((d.mag_filter, d.min_filter), (wgpu::FilterMode::Nearest, wgpu::FilterMode::Nearest));
    assert_eq!(d.lod_max_clamp, 0.0, "no mipmaps: base level only");
    assert!(!s.uses_mipmaps());

    let cases = [
        (MinFilter::Linear, wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest, false),
        (MinFilter::NearestMipmapNearest, wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest, true),
        (MinFilter::LinearMipmapNearest, wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest, true),
        (MinFilter::NearestMipmapLinear, wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Linear, true),
        (MinFilter::LinearMipmapLinear, wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear, true),
    ];
    for (min, f, m, mips) in cases {
        let s = SamplerDesc { min_filter: Some(min), ..Default::default() };
        let d = s.to_wgpu();
        assert_eq!((d.min_filter, d.mipmap_filter, s.uses_mipmaps()), (f, m, mips), "{min:?}");
    }
}

#[test]
fn material_uniform_and_uv_set_fallback() {
    assert_eq!(effective_uv_set(0), (0, false));
    assert_eq!(effective_uv_set(1), (1, false));
    assert_eq!(effective_uv_set(2), (0, true));
    assert_eq!(effective_uv_set(7), (0, true));

    let mut m = MaterialDesc::colored([0.5, 0.25, 1.0, 0.75]);
    assert!(!m.culls_back_faces(), "plain colour materials keep today's two-sided look");
    m.base_texture = Some(TextureBinding { uv_set: 1, transform: Some(UvTransform { offset: [0.5, 0.0], ..Default::default() }), ..TextureBinding::new(3) });
    m.alpha_mode = AlphaMode::Mask;
    m.alpha_cutoff = 0.3;
    assert!(m.culls_back_faces());
    m.double_sided = true;
    assert!(!m.culls_back_faces());
    let u = MaterialUniform::new(&m, true, false);
    assert_eq!(u.factor, [0.5, 0.25, 1.0, 0.75]);
    assert_eq!(u.params, [1.0, 0.3, 1.0, 0.0]);
    assert_eq!(u.flags, [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(u.base_row0, [1.0, 0.0, 0.5, 0.0]);
    assert_eq!(u.base_row1, [0.0, 1.0, 0.0, 0.0]);
    assert_eq!(MaterialUniform::new(&m, false, false).flags[0], 0.0, "an image that is not ready is not bound");
    let mut far = m.clone();
    far.base_texture = Some(TextureBinding { uv_set: 5, ..TextureBinding::new(0) });
    assert_eq!(MaterialUniform::new(&far, true, false).params[2], 0.0);
    assert_eq!(size_of::<MaterialUniform>() % 16, 0);
}

// ---------------------------------------------------------------------- cache

#[test]
fn cache_decodes_once_and_invalidates_on_change() {
    let (a, b, c) = (quadrants(RED), quadrants(GREEN), png(2, 2, &[9; 16]));
    let mut cache = TextureCache::new();
    assert!(cache.sync(&[input("a", &a), input("b", &b)], 4096));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.pending(), 2);
    cache.wait_idle();
    assert_eq!((cache.pending(), cache.is_ready(0), cache.is_ready(1)), (0, true, true));
    let g = cache.generation();

    // Same images: nothing is queued and the generation holds.
    assert!(!cache.sync(&[input("a", &a), input("b", &b)], 4096));
    assert_eq!((cache.pending(), cache.generation()), (0, g));
    assert!(cache.is_ready(0) && cache.is_ready(1));

    // Take the decoded data once.
    let taken = cache.take_decoded();
    assert_eq!(taken.iter().map(|t| t.0).collect::<Vec<_>>(), vec![0, 1]);
    assert_eq!(taken[0].2.levels[0][..4], RED);
    assert!(cache.take_decoded().is_empty());
    assert!(cache.is_ready(0), "taking the data keeps the image usable");

    // Image 1 changes: only it is decoded again.
    let fp_a = cache.fingerprint_of(0);
    assert!(cache.sync(&[input("a", &a), input("b", &c)], 4096));
    assert_eq!((cache.pending(), cache.is_ready(0), cache.is_ready(1)), (1, true, false));
    assert_eq!(cache.fingerprint_of(0), fp_a);
    assert_ne!(cache.fingerprint_of(1), Some(fingerprint(&b)));
    cache.wait_idle();
    assert!(cache.generation() > g);
    let again = cache.take_decoded();
    assert_eq!(again.len(), 1, "the unchanged image is not handed over again");
    assert_eq!((again[0].0, again[0].2.levels[0][0]), (1, 9));

    // Fewer images drop the rest.
    assert!(cache.sync(&[input("a", &a)], 4096));
    assert_eq!(cache.len(), 1);
    assert!(cache.sync(&[], 4096));
    assert!(cache.is_empty());
}

#[test]
fn cache_ignores_the_result_of_replaced_content() {
    let (old, new) = (quadrants(RED), png(2, 2, &[33; 16]));
    let mut cache = TextureCache::new();
    cache.sync(&[input("t", &old)], 4096);
    cache.sync(&[input("t", &new)], 4096); // before the first decode is collected
    cache.wait_idle();
    let got = cache.take_decoded();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].1, fingerprint(&new));
    assert_eq!(got[0].2.levels[0][0], 33, "the new content won");
    assert_eq!(cache.pending(), 0);
}

#[test]
fn cache_reports_failures_and_downscales() {
    let good = quadrants(RED);
    let big = png(8, 8, &[100; 8 * 8 * 4]);
    let mut cache = TextureCache::new();
    cache.sync(&[input("good", &good), input("bad", b"garbage bytes"), input("empty", &[]), input("", &png_claiming(20_000, 20_000)), input("big", &big)], 4);
    cache.wait_idle();
    assert!(cache.is_ready(0) && !cache.is_ready(1) && !cache.is_ready(2) && !cache.is_ready(3) && cache.is_ready(4));
    let w = cache.warnings();
    assert_eq!(w.len(), 4, "{w:?}");
    assert!(w[0].starts_with("Image 1 'bad':") && w[0].contains("not a PNG or JPEG") && w[0].contains("material colour"), "{}", w[0]);
    assert!(w[1].starts_with("Image 2 'empty':") && w[1].contains("no data"), "{}", w[1]);
    assert!(w[2].starts_with("Image 3:") && w[2].contains("over the limit"), "{}", w[2]);
    assert!(w[3].contains("downscaled from 8x8"), "{}", w[3]);
    // Dropping the cache joins the worker.
    drop(cache);
}

// --------------------------------------------------------------- GPU renders

fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
    // No debug labels: old Mesa lavapipe (the CI container) advertises
    // VK_EXT_debug_utils but cannot load its command functions, and wgpu-hal
    // panics on the first labelled render pass.
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.flags.remove(wgpu::InstanceFlags::DEBUG);
    let instance = wgpu::Instance::new(desc);
    let adapter = [false, true].into_iter().find_map(|fallback| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { force_fallback_adapter: fallback, ..Default::default() })).ok()
    });
    let Some(adapter) = adapter else {
        eprintln!("SKIPPED: no wgpu adapter available");
        return None;
    };
    match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() })) {
        Ok(dq) => Some(dq),
        Err(e) => {
            eprintln!("SKIPPED: no wgpu device: {e}");
            None
        }
    }
}

fn camera() -> OrbitCamera {
    OrbitCamera { target: Vec3::ZERO, distance: 3.0, yaw: 0.0, pitch: 0.0, ..Default::default() }
}

/// Unit quad at z = 0 facing +Z. UV0 puts v = 0 at the top (image space);
/// UV1 is the constant (0.25, 0.25), the top-left texel of a 2x2 image.
fn quad() -> (Vec<MeshVertex>, Vec<u32>) {
    let pos = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.5, 0.5, 0.0], [-0.5, 0.5, 0.0]];
    let uv0 = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    let v = pos.iter().zip(uv0).map(|(p, uv0)| MeshVertex { uv0, uv1: [0.25, 0.25], ..MeshVertex::new(*p, [0.0, 0.0, 1.0]) }).collect();
    (v, vec![0, 1, 2, 0, 2, 3])
}

struct Shot {
    img: Vec<u8>,
    warnings: Vec<String>,
}

impl Shot {
    /// Pixel under the quad point at (`x`, `y`) quarter-units from its centre.
    fn at(&self, x: f32, y: f32) -> [u8; 4] {
        let (s, _) = camera().project(Vec3::new(x * 0.25, y * 0.25, 0.0), Vec2::new(W as f32, H as f32)).unwrap();
        let i = ((s.y as u32 * W + s.x as u32) * 4) as usize;
        [self.img[i], self.img[i + 1], self.img[i + 2], self.img[i + 3]]
    }
    fn tl(&self) -> [u8; 4] {
        self.at(-1.0, 1.0)
    }
    fn tr(&self) -> [u8; 4] {
        self.at(1.0, 1.0)
    }
    fn bl(&self) -> [u8; 4] {
        self.at(-1.0, -1.0)
    }
    fn br(&self) -> [u8; 4] {
        self.at(1.0, -1.0)
    }
}

fn nearest() -> SamplerDesc {
    SamplerDesc { wrap_u: Wrap::ClampToEdge, wrap_v: Wrap::ClampToEdge, mag_filter: Some(MagFilter::Nearest), min_filter: Some(MinFilter::Nearest) }
}

fn textured(binding: TextureBinding) -> MaterialDesc {
    MaterialDesc { base_texture: Some(binding), ..MaterialDesc::colored([1.0; 4]) }
}

fn shoot(images: &[Vec<u8>], material: &MaterialDesc, model: Mat4, textures: bool) -> Option<Shot> {
    let _gpu = super::tests::gpu_lock();
    let (d, q) = device()?;
    let mut vp = Viewport::new(&d);
    let (v, i) = quad();
    let h = vp.upload_mesh(&d, &v, &i);
    let inputs: Vec<ImageInput<'_>> = images.iter().map(|b| input("t.png", b)).collect();
    vp.set_images(&d, &inputs);
    vp.set_materials(std::slice::from_ref(material));
    assert!(vp.set_mesh_parts(h, &[MeshPart { first_index: 0, index_count: 6, material: Some(0) }]));
    vp.set_textures_enabled(textures);
    vp.wait_for_textures(&d, &q);
    assert_eq!(vp.textures_pending(), 0);
    let inst = MeshInstance { materials: true, ..MeshInstance::new(h, model, [0.7, 0.7, 0.7, 1.0]) };
    let f = Frame { view_proj: camera().view_proj(W as f32 / H as f32), light_dir: Vec3::NEG_Z, clear: CLEAR, meshes: &[inst], lines: &[], overlay: &[] };
    vp.render(&d, &q, [W, H], &f);
    let img = read_rgba8(&d, &q, vp.color_texture().unwrap()).unwrap();
    Some(Shot { img, warnings: vp.texture_warnings() })
}

const CLEAR_PX: [u8; 4] = [0, 0, 0, 255];

#[test]
fn textured_quad_shows_the_texture_with_the_right_orientation() {
    let m = textured(TextureBinding { sampler: nearest(), ..TextureBinding::new(0) });
    let Some(s) = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true) else { return };
    assert_eq!((s.tl(), s.tr(), s.bl(), s.br()), (RED, GREEN, BLUE, WHITE), "image top-left is the quad's top-left");
    assert_eq!(s.at(-3.0, 0.0), CLEAR_PX, "outside the quad is the clear colour");
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
}

#[test]
fn factor_multiplies_the_texture() {
    let m = MaterialDesc { base_color: [0.0, 1.0, 1.0, 1.0], ..textured(TextureBinding { sampler: nearest(), ..TextureBinding::new(0) }) };
    let Some(s) = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true) else { return };
    assert_eq!((s.tl(), s.tr(), s.bl(), s.br()), ([0, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [0, 255, 255, 255]));
}

#[test]
fn textures_toggle_off_keeps_the_factor_colour() {
    let m = MaterialDesc { base_color: [1.0, 0.0, 0.0, 1.0], ..textured(TextureBinding { sampler: nearest(), ..TextureBinding::new(0) }) };
    let Some(on) = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true) else { return };
    let off = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, false).unwrap();
    assert_eq!(on.tr(), [0, 0, 0, 255], "red factor x green texel is black");
    assert_eq!((off.tl(), off.tr(), off.bl(), off.br()), (RED, RED, RED, RED), "textures off: the factor colour alone");
}

#[test]
fn uv_transform_is_applied() {
    // Scale 0.5 keeps only the top-left texel on the whole quad.
    let t = UvTransform { scale: [0.5, 0.5], ..Default::default() };
    let m = textured(TextureBinding { sampler: nearest(), transform: Some(t), ..TextureBinding::new(0) });
    let Some(s) = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true) else { return };
    assert_eq!((s.tl(), s.tr(), s.bl(), s.br()), (RED, RED, RED, RED));
    // Offset 0.5 in u moves the right column over the left.
    let t = UvTransform { offset: [0.5, 0.0], scale: [0.5, 1.0], ..Default::default() };
    let m = textured(TextureBinding { sampler: nearest(), transform: Some(t), ..TextureBinding::new(0) });
    let s = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true).unwrap();
    assert_eq!((s.tl(), s.tr(), s.bl(), s.br()), (GREEN, GREEN, WHITE, WHITE));
}

#[test]
fn uv_set_one_is_read_and_higher_sets_fall_back_with_a_note() {
    let m = textured(TextureBinding { sampler: nearest(), uv_set: 1, ..TextureBinding::new(0) });
    let Some(s) = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true) else { return };
    assert_eq!((s.tl(), s.br()), (RED, RED), "UV1 is the constant top-left texel");
    assert!(s.warnings.is_empty());
    let m = textured(TextureBinding { sampler: nearest(), uv_set: 3, ..TextureBinding::new(0) });
    let s = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true).unwrap();
    assert_eq!((s.tl(), s.br()), (RED, WHITE), "UV0 is used");
    assert!(s.warnings.iter().any(|w| w.contains("UV set 3") && w.contains("UV0")), "{:?}", s.warnings);
}

#[test]
fn alpha_modes() {
    let transparent_red = [255, 0, 0, 0];
    let half_red = [255, 0, 0, 128];
    let b = TextureBinding { sampler: nearest(), ..TextureBinding::new(0) };
    // Opaque ignores alpha.
    let Some(s) = shoot(&[quadrants(transparent_red)], &textured(b), Mat4::IDENTITY, true) else { return };
    assert_eq!(s.tl(), RED);
    // Mask discards below the cutoff only.
    let mask = MaterialDesc { alpha_mode: AlphaMode::Mask, alpha_cutoff: 0.5, ..textured(b) };
    let s = shoot(&[quadrants(transparent_red)], &mask, Mat4::IDENTITY, true).unwrap();
    assert_eq!((s.tl(), s.tr()), (CLEAR_PX, GREEN));
    let s = shoot(&[quadrants(half_red)], &MaterialDesc { alpha_cutoff: 0.4, ..mask.clone() }, Mat4::IDENTITY, true).unwrap();
    assert_eq!(s.tl(), RED, "alpha 0.5 is above a 0.4 cutoff");
    let s = shoot(&[quadrants(half_red)], &MaterialDesc { alpha_cutoff: 0.6, ..mask }, Mat4::IDENTITY, true).unwrap();
    assert_eq!(s.tl(), CLEAR_PX, "alpha 0.5 is below a 0.6 cutoff");
    // Blend mixes with what is behind.
    let blend = MaterialDesc { alpha_mode: AlphaMode::Blend, ..textured(b) };
    let s = shoot(&[quadrants(half_red)], &blend, Mat4::IDENTITY, true).unwrap();
    let c = s.tl();
    assert!(c[0] > 150 && c[0] < 230 && c[1] < 5 && c[2] < 5, "half-transparent red over black: {c:?}");
    assert_eq!(s.tr(), GREEN);
}

#[test]
fn back_faces_follow_double_sided() {
    let b = TextureBinding { sampler: nearest(), ..TextureBinding::new(0) };
    let flipped = Mat4::from_rotation_y(std::f32::consts::PI);
    let Some(front) = shoot(&[quadrants(RED)], &textured(b), Mat4::IDENTITY, true) else { return };
    assert_eq!(front.tr().len(), 4);
    let single = shoot(&[quadrants(RED)], &textured(b), flipped, true).unwrap();
    assert_eq!(single.at(0.0, 0.0), CLEAR_PX, "the back of a single-sided textured material is culled");
    let both = shoot(&[quadrants(RED)], &MaterialDesc { double_sided: true, ..textured(b) }, flipped, true).unwrap();
    assert_ne!(both.at(0.0, 0.0), CLEAR_PX, "double-sided shows the back");
    // A mirrored model flips the winding but still shows its front.
    let mirrored = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let m = shoot(&[quadrants(RED)], &textured(b), mirrored, true).unwrap();
    assert_ne!(m.at(0.0, 0.0), CLEAR_PX, "mirrored front face is not culled");
    // Plain colour materials are never culled (today's look).
    let plain = shoot(&[], &MaterialDesc::colored([1.0, 0.0, 0.0, 1.0]), flipped, true).unwrap();
    assert_eq!(plain.at(0.0, 0.0), RED);
}

#[test]
fn unreadable_images_fall_back_to_the_factor_colour_and_warn() {
    let m = MaterialDesc { base_color: [0.0, 0.0, 1.0, 1.0], ..textured(TextureBinding { sampler: nearest(), ..TextureBinding::new(0) }) };
    let Some(s) = shoot(&[b"not an image".to_vec()], &m, Mat4::IDENTITY, true) else { return };
    assert_eq!((s.tl(), s.br()), (BLUE, BLUE));
    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    assert!(s.warnings[0].contains("Image 0 't.png'") && s.warnings[0].contains("material colour"));
    // A binding to an image that does not exist behaves the same.
    let missing = MaterialDesc { base_texture: Some(TextureBinding::new(9)), ..m };
    let s = shoot(&[], &missing, Mat4::IDENTITY, true).unwrap();
    assert_eq!(s.tl(), BLUE);
}

#[test]
fn emissive_factor_is_added_after_lighting() {
    let m = MaterialDesc { base_color: [0.0, 0.0, 0.0, 1.0], emissive_factor: [0.0, 0.5, 0.0], ..MaterialDesc::colored([0.0, 0.0, 0.0, 1.0]) };
    let Some(s) = shoot(&[], &m, Mat4::IDENTITY, true) else { return };
    let c = s.at(0.0, 0.0);
    assert!(c[0] < 3 && c[2] < 3 && c[1].abs_diff(188) <= 2, "0.5 linear green is 188 in sRGB: {c:?}");
    // The emissive texture multiplies the factor.
    let m = MaterialDesc { emissive_factor: [1.0; 3], emissive_texture: Some(TextureBinding { sampler: nearest(), ..TextureBinding::new(0) }), ..m };
    let s = shoot(&[quadrants(RED)], &m, Mat4::IDENTITY, true).unwrap();
    assert_eq!((s.tl(), s.tr()), (RED, GREEN));
}

#[test]
fn parts_use_their_own_materials_and_invalid_parts_are_dropped() {
    let _gpu = super::tests::gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (mut v, _) = quad();
    // Two quads side by side, one material each.
    let right: Vec<MeshVertex> = v.iter().map(|x| MeshVertex { position: [x.position[0] + 1.0, x.position[1], 0.0], ..*x }).collect();
    v.extend(right);
    let idx = vec![0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7];
    let h = vp.upload_mesh(&d, &v, &idx);
    vp.set_materials(&[MaterialDesc::colored([1.0, 0.0, 0.0, 1.0]), MaterialDesc::colored([0.0, 1.0, 0.0, 1.0])]);
    assert!(vp.set_mesh_parts(
        h,
        &[
            MeshPart { first_index: 0, index_count: 6, material: Some(0) },
            MeshPart { first_index: 6, index_count: 6, material: Some(1) },
            MeshPart { first_index: 9, index_count: 6, material: Some(1) }, // runs past the end
            MeshPart { first_index: 1, index_count: 3, material: Some(1) }, // not on a triangle boundary
        ]
    ));
    let gone = vp.upload_mesh(&d, &v, &idx);
    vp.remove_mesh(gone);
    assert!(!vp.set_mesh_parts(gone, &[]), "stale handle");
    let mut inst = MeshInstance::new(h, Mat4::from_translation(Vec3::new(-0.5, 0.0, 0.0)), [0.7; 4]);
    inst.materials = true;
    let f = Frame { view_proj: camera().view_proj(W as f32 / H as f32), light_dir: Vec3::NEG_Z, clear: CLEAR, meshes: &[inst], lines: &[], overlay: &[] };
    vp.render(&d, &q, [W, H], &f);
    let img = read_rgba8(&d, &q, vp.color_texture().unwrap()).unwrap();
    let at = |x: f32| {
        let (s, _) = camera().project(Vec3::new(x, 0.0, 0.0), Vec2::new(W as f32, H as f32)).unwrap();
        let i = ((s.y as u32 * W + s.x as u32) * 4) as usize;
        [img[i], img[i + 1], img[i + 2]]
    };
    assert_eq!(at(-0.5), [255, 0, 0], "first part, first material");
    assert_eq!(at(0.5), [0, 255, 0], "second part, second material");
    // Instances without `materials` ignore the parts and use their colour.
    let plain = MeshInstance::new(h, Mat4::from_translation(Vec3::new(-0.5, 0.0, 0.0)), [0.0, 0.0, 1.0, 1.0]);
    let f = Frame { meshes: &[plain], ..f };
    vp.render(&d, &q, [W, H], &f);
    let img = read_rgba8(&d, &q, vp.color_texture().unwrap()).unwrap();
    let i = {
        let (s, _) = camera().project(Vec3::new(0.5, 0.0, 0.0), Vec2::new(W as f32, H as f32)).unwrap();
        ((s.y as u32 * W + s.x as u32) * 4) as usize
    };
    assert_eq!(img[i..i + 3], [0, 0, 255]);
}

#[test]
fn highlight_moves_the_colour_towards_the_tint() {
    let _gpu = super::tests::gpu_lock();
    let Some((d, q)) = device() else { return };
    let mut vp = Viewport::new(&d);
    let (v, i) = quad();
    let h = vp.upload_mesh(&d, &v, &i);
    // Linear (0, 0, 1) half-way to (1, 0.6, 0) is (0.5, 0.3, 0.5).
    let inst = MeshInstance { highlight: [1.0, 0.6, 0.0, 0.5], ..MeshInstance::new(h, Mat4::IDENTITY, [0.0, 0.0, 1.0, 1.0]) };
    let f = Frame { view_proj: camera().view_proj(W as f32 / H as f32), light_dir: Vec3::NEG_Z, clear: CLEAR, meshes: &[inst], lines: &[], overlay: &[] };
    vp.render(&d, &q, [W, H], &f);
    let img = read_rgba8(&d, &q, vp.color_texture().unwrap()).unwrap();
    let (s, _) = camera().project(Vec3::ZERO, Vec2::new(W as f32, H as f32)).unwrap();
    let k = ((s.y as u32 * W + s.x as u32) * 4) as usize;
    let to_srgb = |l: f32| ((if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }) * 255.0).round() as u8;
    for (got, want) in img[k..k + 3].iter().zip([0.5, 0.3, 0.5].map(to_srgb)) {
        assert!(got.abs_diff(want) <= 2, "{:?} vs {want}", &img[k..k + 3]);
    }
}
