//! Texture decoding, mip generation, sampler and UV-transform mapping, and
//! the per-image decode cache (ADR-0050).
//!
//! Everything here except [`upload_image`] is plain CPU code, so it is unit
//! tested without a GPU. Images arrive encoded (PNG or JPEG), are decoded on
//! one worker thread (never the UI thread) and are bounded: more than
//! [`MAX_SIDE`] pixels per side or [`MAX_PIXELS`] in total is refused, and
//! anything above the GPU's texture limit is downscaled. A bad image never
//! panics: it becomes a warning and the material falls back to its factor
//! colour.

use crate::wgpu;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;

/// Largest accepted image side, in pixels.
pub const MAX_SIDE: u32 = 16384;
/// Largest accepted image area (256 megapixels).
pub const MAX_PIXELS: u64 = 256_000_000;
/// Allocation budget handed to the decoders (an RGBA8 image of
/// [`MAX_PIXELS`] is about 1.02 GB).
const MAX_ALLOC: u64 = 2 << 30;

/// Why an image could not be turned into a texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureError {
    /// The image has no bytes (its source could not be read).
    Empty,
    /// Not a PNG or JPEG file.
    Unsupported,
    /// The header declares more than [`MAX_SIDE`] per side or [`MAX_PIXELS`].
    Oversize { width: u32, height: u32 },
    /// The data is damaged or exceeds the decoder's limits.
    Corrupt(String),
}

impl std::fmt::Display for TextureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "the image has no data"),
            Self::Unsupported => write!(f, "not a PNG or JPEG image"),
            Self::Oversize { width, height } => write!(f, "{width}x{height} pixels is over the limit ({MAX_SIDE} per side, {} megapixels)", MAX_PIXELS / 1_000_000),
            Self::Corrupt(m) => write!(f, "cannot be decoded ({m})"),
        }
    }
}

impl std::error::Error for TextureError {}

/// A decoded image: tightly packed RGBA8, sRGB-encoded colour, straight alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Size in the file when it was downscaled to fit the GPU.
    pub downscaled_from: Option<(u32, u32)>,
}

fn reader(data: &[u8]) -> Result<image::ImageReader<Cursor<&[u8]>>, TextureError> {
    image::ImageReader::new(Cursor::new(data)).with_guessed_format().map_err(|e| TextureError::Corrupt(e.to_string()))
}

/// Size declared in the header of a PNG or JPEG, checked against the limits,
/// without decoding any pixels.
pub fn probe_dimensions(data: &[u8]) -> Result<(u32, u32), TextureError> {
    if data.is_empty() {
        return Err(TextureError::Empty);
    }
    let r = reader(data)?;
    if !matches!(r.format(), Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)) {
        return Err(TextureError::Unsupported);
    }
    let (width, height) = r.into_dimensions().map_err(|e| TextureError::Corrupt(e.to_string()))?;
    if width == 0 || height == 0 {
        return Err(TextureError::Corrupt("zero size".into()));
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(TextureError::Oversize { width, height });
    }
    Ok((width, height))
}

/// Decode a PNG or JPEG into RGBA8, downscaling so no side exceeds
/// `max_dimension` (the GPU's `max_texture_dimension_2d`).
pub fn decode_image(data: &[u8], max_dimension: u32) -> Result<DecodedImage, TextureError> {
    probe_dimensions(data)?;
    let mut r = reader(data)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    r.limits(limits);
    let mut rgba = r.decode().map_err(|e| TextureError::Corrupt(e.to_string()))?.into_rgba8();
    let (w, h) = rgba.dimensions();
    let max = max_dimension.clamp(1, MAX_SIDE);
    let mut downscaled_from = None;
    if w > max || h > max {
        let scale = f64::from(max) / f64::from(w.max(h));
        let nw = ((f64::from(w) * scale).round() as u32).clamp(1, max);
        let nh = ((f64::from(h) * scale).round() as u32).clamp(1, max);
        rgba = image::imageops::resize(&rgba, nw, nh, image::imageops::FilterType::Triangle);
        downscaled_from = Some((w, h));
    }
    let (width, height) = rgba.dimensions();
    Ok(DecodedImage { width, height, rgba: rgba.into_raw(), downscaled_from })
}

fn srgb_to_linear_table() -> [f32; 256] {
    let mut t = [0.0; 256];
    for (i, v) in t.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    }
    t
}

fn linear_to_srgb8(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let c = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (c * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Number of levels of a full mip chain.
pub fn mip_level_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// Size of mip `level`.
pub fn mip_size(width: u32, height: u32, level: u32) -> (u32, u32) {
    ((width >> level).max(1), (height >> level).max(1))
}

/// Mip levels 1.. of an RGBA8 sRGB image (level 0 is `rgba` itself). Colour
/// is averaged in linear light with a 2x2 box filter, alpha as is.
pub fn mip_chain(width: u32, height: u32, rgba: &[u8]) -> Vec<Vec<u8>> {
    let lut = srgb_to_linear_table();
    let mut levels: Vec<Vec<u8>> = Vec::new();
    let (mut w, mut h) = (width, height);
    for _ in 1..mip_level_count(width, height) {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let src: &[u8] = levels.last().map_or(rgba, Vec::as_slice);
        let mut out = vec![0u8; nw as usize * nh as usize * 4];
        for y in 0..nh {
            for x in 0..nw {
                let mut acc = [0.0f32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(w - 1) as usize;
                    let sy = (y * 2 + dy).min(h - 1) as usize;
                    let p = &src[(sy * w as usize + sx) * 4..][..4];
                    acc[0] += lut[p[0] as usize];
                    acc[1] += lut[p[1] as usize];
                    acc[2] += lut[p[2] as usize];
                    acc[3] += f32::from(p[3]);
                }
                let o = &mut out[(y as usize * nw as usize + x as usize) * 4..][..4];
                o[0] = linear_to_srgb8(acc[0] / 4.0);
                o[1] = linear_to_srgb8(acc[1] / 4.0);
                o[2] = linear_to_srgb8(acc[2] / 4.0);
                o[3] = (acc[3] / 4.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        levels.push(out);
        (w, h) = (nw, nh);
    }
    levels
}

/// A decoded image with its mip chain (level 0 first), ready to upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub width: u32,
    pub height: u32,
    pub levels: Vec<Vec<u8>>,
    pub downscaled_from: Option<(u32, u32)>,
}

/// Decode and build the mip chain. This is what the worker thread runs.
pub fn prepare(data: &[u8], max_dimension: u32) -> Result<Prepared, TextureError> {
    let d = decode_image(data, max_dimension)?;
    let mut levels = mip_chain(d.width, d.height, &d.rgba);
    levels.insert(0, d.rgba);
    Ok(Prepared { width: d.width, height: d.height, levels, downscaled_from: d.downscaled_from })
}

/// Cheap deterministic content hash (cache key; not cryptographic).
pub fn fingerprint(data: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (data.len() as u64).wrapping_mul(K) ^ 0xCBF2_9CE4_8422_2325;
    let (chunks, rest) = data.as_chunks::<8>();
    for c in chunks {
        h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(K).rotate_left(29);
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(K).rotate_left(29);
    }
    h ^ (h >> 32)
}

// ------------------------------------------------------------------ sampling

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Wrap {
    #[default]
    Repeat,
    ClampToEdge,
    MirroredRepeat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MagFilter {
    Nearest,
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MinFilter {
    Nearest,
    Linear,
    NearestMipmapNearest,
    LinearMipmapNearest,
    NearestMipmapLinear,
    LinearMipmapLinear,
}

/// Texture sampling as glTF states it. `None` filters are "not specified"
/// and mean linear (with mipmaps for the minification filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SamplerDesc {
    pub wrap_u: Wrap,
    pub wrap_v: Wrap,
    pub mag_filter: Option<MagFilter>,
    pub min_filter: Option<MinFilter>,
}

impl SamplerDesc {
    /// True when the minification filter reads mip levels (unset counts).
    pub fn uses_mipmaps(&self) -> bool {
        !matches!(self.min_filter, Some(MinFilter::Nearest | MinFilter::Linear))
    }

    /// The wgpu sampler. Filters without mipmaps clamp the level of detail
    /// to the base level.
    pub fn to_wgpu(&self) -> wgpu::SamplerDescriptor<'static> {
        let address = |w: Wrap| match w {
            Wrap::Repeat => wgpu::AddressMode::Repeat,
            Wrap::ClampToEdge => wgpu::AddressMode::ClampToEdge,
            Wrap::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
        };
        let mag = match self.mag_filter {
            Some(MagFilter::Nearest) => wgpu::FilterMode::Nearest,
            Some(MagFilter::Linear) | None => wgpu::FilterMode::Linear,
        };
        let (min, mip) = match self.min_filter {
            Some(MinFilter::Nearest) | Some(MinFilter::NearestMipmapNearest) => (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest),
            Some(MinFilter::NearestMipmapLinear) => (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Linear),
            Some(MinFilter::LinearMipmapNearest) => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest),
            Some(MinFilter::Linear) => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest),
            Some(MinFilter::LinearMipmapLinear) | None => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear),
        };
        wgpu::SamplerDescriptor {
            label: Some("bw texture sampler"),
            address_mode_u: address(self.wrap_u),
            address_mode_v: address(self.wrap_v),
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: mag,
            min_filter: min,
            mipmap_filter: mip,
            lod_min_clamp: 0.0,
            lod_max_clamp: if self.uses_mipmaps() { 32.0 } else { 0.0 },
            ..Default::default()
        }
    }
}

/// KHR_texture_transform: `uv' = T(offset) * R(rotation) * S(scale) * uv`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UvTransform {
    pub offset: [f32; 2],
    /// Radians, counter-clockwise in UV space as glTF defines it.
    pub rotation: f32,
    pub scale: [f32; 2],
}

impl Default for UvTransform {
    fn default() -> Self {
        Self { offset: [0.0; 2], rotation: 0.0, scale: [1.0; 2] }
    }
}

impl UvTransform {
    /// The two rows of the 3x3 matrix `T * R * S` (the third row is
    /// `0 0 1`). With `R = [cos sin; -sin cos]` exactly as in the glTF
    /// extension: `uv'.x = row0 . (u, v, 1)`, `uv'.y = row1 . (u, v, 1)`.
    pub fn rows(&self) -> [[f32; 3]; 2] {
        let (s, c) = self.rotation.sin_cos();
        [[c * self.scale[0], s * self.scale[1], self.offset[0]], [-s * self.scale[0], c * self.scale[1], self.offset[1]]]
    }

    pub fn apply(&self, uv: [f32; 2]) -> [f32; 2] {
        let [r0, r1] = self.rows();
        [r0[0] * uv[0] + r0[1] * uv[1] + r0[2], r1[0] * uv[0] + r1[1] * uv[1] + r1[2]]
    }
}

// --------------------------------------------------------------------- cache

struct Job {
    index: usize,
    fingerprint: u64,
    data: Vec<u8>,
    max_dimension: u32,
}

struct Done {
    index: usize,
    fingerprint: u64,
    result: Result<Prepared, TextureError>,
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    Pending,
    /// Decoded, waiting for the renderer to take it ([`TextureCache::take_decoded`]).
    Decoded(Prepared),
    /// Taken for upload.
    Ready { downscaled_from: Option<(u32, u32)> },
    Failed(TextureError),
}

struct Slot {
    name: String,
    fingerprint: u64,
    state: State,
}

/// One entry of the images to decode.
#[derive(Debug, Clone, Copy)]
pub struct ImageInput<'a> {
    pub name: &'a str,
    /// Encoded PNG or JPEG bytes.
    pub data: &'a [u8],
}

/// Decodes images on a worker thread and remembers the result per image
/// index. An image whose content hash is unchanged is never decoded again;
/// a changed one is decoded anew and a stale result of the old content is
/// ignored.
pub struct TextureCache {
    slots: Vec<Slot>,
    jobs: Option<mpsc::Sender<Job>>,
    results: mpsc::Receiver<Done>,
    worker: Option<std::thread::JoinHandle<()>>,
    generation: u64,
}

impl Default for TextureCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TextureCache {
    pub fn new() -> Self {
        let (jobs, rx) = mpsc::channel::<Job>();
        let (tx, results) = mpsc::channel::<Done>();
        let worker = std::thread::Builder::new()
            .name("bw-texture-decode".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = catch_unwind(AssertUnwindSafe(|| prepare(&job.data, job.max_dimension))).unwrap_or_else(|_| Err(TextureError::Corrupt("the decoder failed".into())));
                    if tx.send(Done { index: job.index, fingerprint: job.fingerprint, result }).is_err() {
                        break;
                    }
                }
            })
            .ok();
        Self { slots: Vec::new(), jobs: worker.is_some().then_some(jobs), results, worker, generation: 0 }
    }

    /// Bumped whenever the set of usable images changes (a decode finished
    /// or the images were replaced).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Number of images still being decoded.
    pub fn pending(&self) -> usize {
        self.slots.iter().filter(|s| s.state == State::Pending).count()
    }

    /// True when image `index` decoded successfully (and was not replaced).
    pub fn is_ready(&self, index: usize) -> bool {
        self.slots.get(index).is_some_and(|s| matches!(s.state, State::Decoded(_) | State::Ready { .. }))
    }

    /// Content hash recorded for image `index`.
    pub fn fingerprint_of(&self, index: usize) -> Option<u64> {
        self.slots.get(index).map(|s| s.fingerprint)
    }

    /// Declare the scene's images. Unchanged ones (same index, same content)
    /// keep their result; new or changed ones are queued for decoding.
    /// Returns true when anything changed.
    pub fn sync(&mut self, images: &[ImageInput<'_>], max_dimension: u32) -> bool {
        let mut old = std::mem::take(&mut self.slots);
        let changed = old.len() != images.len();
        let mut any = changed;
        for (index, img) in images.iter().enumerate() {
            let fp = fingerprint(img.data);
            if let Some(slot) = old.get_mut(index).filter(|s| s.fingerprint == fp && s.name == img.name) {
                self.slots.push(Slot { name: std::mem::take(&mut slot.name), fingerprint: fp, state: std::mem::replace(&mut slot.state, State::Pending) });
                continue;
            }
            any = true;
            let state = if img.data.is_empty() {
                State::Failed(TextureError::Empty)
            } else {
                match self.jobs.as_ref().map(|j| j.send(Job { index, fingerprint: fp, data: img.data.to_vec(), max_dimension })) {
                    Some(Ok(())) => State::Pending,
                    _ => State::Failed(TextureError::Corrupt("the decoder thread is not running".into())),
                }
            };
            self.slots.push(Slot { name: img.name.to_string(), fingerprint: fp, state });
        }
        if any {
            self.generation += 1;
        }
        any
    }

    fn accept(&mut self, done: Done) {
        let Some(slot) = self.slots.get_mut(done.index) else { return };
        if slot.fingerprint != done.fingerprint || slot.state != State::Pending {
            return; // the image was replaced while it decoded
        }
        slot.state = match done.result {
            Ok(p) => State::Decoded(p),
            Err(e) => State::Failed(e),
        };
        self.generation += 1;
    }

    /// Collect finished decodes without blocking.
    pub fn poll(&mut self) {
        while let Ok(done) = self.results.try_recv() {
            self.accept(done);
        }
    }

    /// Block until every queued image is decoded (tests, screenshots).
    pub fn wait_idle(&mut self) {
        self.poll();
        while self.pending() > 0 {
            match self.results.recv() {
                Ok(done) => self.accept(done),
                Err(_) => {
                    for s in self.slots.iter_mut().filter(|s| s.state == State::Pending) {
                        s.state = State::Failed(TextureError::Corrupt("the decoder thread stopped".into()));
                    }
                    self.generation += 1;
                }
            }
        }
    }

    /// Hand the decoded images over for GPU upload: `(index, fingerprint,
    /// data)`. Each is returned once.
    pub fn take_decoded(&mut self) -> Vec<(usize, u64, Prepared)> {
        let mut out = Vec::new();
        for (i, s) in self.slots.iter_mut().enumerate() {
            if let State::Decoded(p) = &s.state {
                let downscaled_from = p.downscaled_from;
                let State::Decoded(p) = std::mem::replace(&mut s.state, State::Ready { downscaled_from }) else { continue };
                out.push((i, s.fingerprint, p));
            }
        }
        out
    }

    /// One line per image that failed, was refused or was downscaled, in
    /// image order.
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        for (i, s) in self.slots.iter().enumerate() {
            let label = if s.name.is_empty() { format!("Image {i}") } else { format!("Image {i} '{}'", s.name) };
            match &s.state {
                State::Failed(e) => w.push(format!("{label}: {e}; the material colour is used instead")),
                State::Ready { downscaled_from: Some((x, y)) } => w.push(format!("{label}: downscaled from {x}x{y} to fit the GPU")),
                State::Decoded(Prepared { downscaled_from: Some((x, y)), .. }) => w.push(format!("{label}: downscaled from {x}x{y} to fit the GPU")),
                _ => {}
            }
        }
        w
    }
}

impl Drop for TextureCache {
    fn drop(&mut self) {
        self.jobs = None; // ends the worker's loop
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

// ----------------------------------------------------------------------- GPU

/// Upload a prepared image as an `Rgba8UnormSrgb` texture with its mip chain.
pub fn upload_image(device: &wgpu::Device, queue: &wgpu::Queue, p: &Prepared) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("bw image"),
        size: wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 },
        mip_level_count: p.levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, data) in p.levels.iter().enumerate() {
        let (w, h) = mip_size(p.width, p.height, level as u32);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}
