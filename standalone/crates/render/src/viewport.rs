//! Offscreen wgpu viewport: lit meshes, depth-tested lines (grid) and an
//! always-on-top line overlay (bones). It renders into its own sRGB color
//! and depth textures. The UI shows the color texture as an image, and tests
//! read it back.

use crate::material::{AlphaMode, MaterialDesc, MaterialUniform, MeshPart, effective_uv_set};
use crate::texture::{ImageInput, SamplerDesc, TextureCache, upload_image};
use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use wgpu::util::DeviceExt;

pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct MeshVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    /// Linear RGBA multiplied with the instance colour (white = plain;
    /// the weight-paint heatmap writes per-vertex colours).
    pub color: [f32; 4],
    /// UV sets 0 and 1 (the sets a material's texture can read).
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
}

impl MeshVertex {
    pub const WHITE: [f32; 4] = [1.0; 4];

    pub fn new(position: [f32; 3], normal: [f32; 3]) -> Self {
        Self { position, normal, color: Self::WHITE, uv0: [0.0; 2], uv1: [0.0; 2] }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct LineVertex {
    pub position: [f32; 3],
    /// Linear RGBA.
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    view_proj: [f32; 16],
    light_dir: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Object {
    model: [f32; 16],
    color: [f32; 4],
    highlight: [f32; 4],
    params: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MeshHandle(usize);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshInstance {
    pub mesh: MeshHandle,
    pub model: Mat4,
    /// Linear RGBA. The colour of the whole mesh, or of the parts without a
    /// material when `materials` is on.
    pub color: [f32; 4],
    /// RGB colour the result moves towards by A (selection tint); A = 0
    /// leaves it unchanged.
    pub highlight: [f32; 4],
    /// Draw the mesh's parts with their materials (see
    /// [`Viewport::set_mesh_parts`]). Off: one draw in `color`, as for the
    /// weight-paint heatmap.
    pub materials: bool,
}

impl MeshInstance {
    /// One plain colour for the whole mesh, no highlight.
    pub fn new(mesh: MeshHandle, model: Mat4, color: [f32; 4]) -> Self {
        Self { mesh, model, color, highlight: [0.0; 4], materials: false }
    }
}

pub struct Frame<'a> {
    pub view_proj: Mat4,
    /// Direction the light travels, world space.
    pub light_dir: Vec3,
    /// Linear RGBA.
    pub clear: [f32; 4],
    pub meshes: &'a [MeshInstance],
    /// Depth-tested lines (grid, axes). Pairs of vertices.
    pub lines: &'a [LineVertex],
    /// Lines drawn on top of everything (bones, selection). Pairs of vertices.
    pub overlay: &'a [LineVertex],
}

struct GpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    vertex_count: usize,
    index_count: u32,
    parts: Vec<MeshPart>,
}

struct Target {
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    size: [u32; 2],
}

struct LineBuf {
    buf: wgpu::Buffer,
    capacity: u64,
}

pub struct Viewport {
    /// `[blend * 3 + cull]`, cull: 0 none, 1 back faces, 2 front faces.
    mesh_pipelines: Vec<wgpu::RenderPipeline>,
    material_layout: wgpu::BindGroupLayout,
    white: wgpu::TextureView,
    white_texture: wgpu::Texture,
    white_written: bool,
    default_material: wgpu::BindGroup,
    samplers: HashMap<SamplerDesc, wgpu::Sampler>,
    material_descs: Vec<MaterialDesc>,
    material_binds: Vec<wgpu::BindGroup>,
    material_notes: Vec<String>,
    materials_dirty: bool,
    images: TextureCache,
    /// Uploaded textures by image index, with the content hash they hold.
    gpu_images: Vec<Option<(u64, wgpu::TextureView)>>,
    textures_enabled: bool,
    line_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    globals: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    object_layout: wgpu::BindGroupLayout,
    objects: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    meshes: Vec<Option<GpuMesh>>,
    lines: Option<LineBuf>,
    overlay: Option<LineBuf>,
    target: Option<Target>,
    generation: u64,
}

fn uniform_layout(device: &wgpu::Device, label: &str) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }],
    })
}

fn uniform_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, buf: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
    })
}

fn material_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let texture = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
        count: None,
    };
    let sampler = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("bw material"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
            texture(1),
            sampler(2),
            texture(3),
            sampler(4),
        ],
    })
}

fn material_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform: &MaterialUniform,
    base: (&wgpu::TextureView, &wgpu::Sampler),
    emissive: (&wgpu::TextureView, &wgpu::Sampler),
) -> wgpu::BindGroup {
    let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("bw material"),
        contents: bytemuck::bytes_of(uniform),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("bw material"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(base.0) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(base.1) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(emissive.0) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(emissive.1) },
        ],
    })
}

impl Viewport {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("viewport.wgsl"));
        let globals_layout = uniform_layout(device, "bw globals");
        let object_layout = uniform_layout(device, "bw object");
        let material_layout = material_layout(device);
        let mesh_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bw mesh"),
            bind_group_layouts: &[Some(&globals_layout), Some(&object_layout), Some(&material_layout)],
            immediate_size: 0,
        });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bw line"),
            bind_group_layouts: &[Some(&globals_layout)],
            immediate_size: 0,
        });
        let mesh_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32x2, 4 => Float32x2];
        let line_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];
        let color_target = [Some(wgpu::ColorTargetState {
            format: COLOR_FORMAT,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let depth = |write: bool, compare: wgpu::CompareFunction| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(write),
            depth_compare: Some(compare),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        };
        let pipeline = |label: &str,
                        layout: &wgpu::PipelineLayout,
                        vs: &str,
                        fs: &str,
                        stride: usize,
                        attrs: &[wgpu::VertexAttribute],
                        topology: wgpu::PrimitiveTopology,
                        ds: wgpu::DepthStencilState,
                        cull_mode: Option<wgpu::Face>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: stride as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: attrs,
                    })],
                },
                primitive: wgpu::PrimitiveState { topology, cull_mode, ..Default::default() },
                depth_stencil: Some(ds),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &color_target,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let mut mesh_pipelines = Vec::with_capacity(6);
        for blend in [false, true] {
            for cull in [None, Some(wgpu::Face::Back), Some(wgpu::Face::Front)] {
                mesh_pipelines.push(pipeline(
                    "bw mesh",
                    &mesh_layout,
                    "vs_mesh",
                    "fs_mesh",
                    size_of::<MeshVertex>(),
                    &mesh_attrs,
                    wgpu::PrimitiveTopology::TriangleList,
                    // Blended draws test depth but leave it alone.
                    depth(!blend, wgpu::CompareFunction::Less),
                    cull,
                ));
            }
        }
        let line_pipeline = pipeline(
            "bw lines",
            &line_layout,
            "vs_line",
            "fs_line",
            size_of::<LineVertex>(),
            &line_attrs,
            wgpu::PrimitiveTopology::LineList,
            depth(false, wgpu::CompareFunction::LessEqual),
            None,
        );
        let overlay_pipeline = pipeline(
            "bw overlay",
            &line_layout,
            "vs_line",
            "fs_line",
            size_of::<LineVertex>(),
            &line_attrs,
            wgpu::PrimitiveTopology::LineList,
            depth(false, wgpu::CompareFunction::Always),
            None,
        );
        let globals = uniform_buffer(device, "bw globals", size_of::<Globals>() as u64);
        let globals_bind = bind(device, &globals_layout, &globals);

        // A 1x1 white texture stands in wherever a material has no (usable)
        // texture; its texel is written by the first `render`.
        let white = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("bw white"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
        let white_tex = white.clone();
        let white = white.create_view(&wgpu::TextureViewDescriptor::default());
        let default_sampler = device.create_sampler(&SamplerDesc::default().to_wgpu());
        let default_material = material_bind(device, &material_layout, &MaterialUniform::plain(), (&white, &default_sampler), (&white, &default_sampler));
        let mut samplers = HashMap::new();
        samplers.insert(SamplerDesc::default(), default_sampler);
        Self {
            mesh_pipelines,
            material_layout,
            white,
            white_texture: white_tex,
            white_written: false,
            default_material,
            samplers,
            material_descs: Vec::new(),
            material_binds: Vec::new(),
            material_notes: Vec::new(),
            materials_dirty: false,
            images: TextureCache::new(),
            gpu_images: Vec::new(),
            textures_enabled: true,
            line_pipeline,
            overlay_pipeline,
            globals,
            globals_bind,
            object_layout,
            objects: Vec::new(),
            meshes: Vec::new(),
            lines: None,
            overlay: None,
            target: None,
            generation: 0,
        }
    }

    /// Upload a mesh. Vertices can later be replaced in place (skinning).
    pub fn upload_mesh(&mut self, device: &wgpu::Device, vertices: &[MeshVertex], indices: &[u32]) -> MeshHandle {
        // Zero-sized buffers are not portable: keep at least one element.
        let vb: &[u8] = if vertices.is_empty() { &[0; size_of::<MeshVertex>()] } else { bytemuck::cast_slice(vertices) };
        let ib: &[u8] = if indices.is_empty() { &[0; 4] } else { bytemuck::cast_slice(indices) };
        let m = GpuMesh {
            vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("bw mesh vertices"),
                contents: vb,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            }),
            indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("bw mesh indices"),
                contents: ib,
                usage: wgpu::BufferUsages::INDEX,
            }),
            vertex_count: vertices.len(),
            index_count: if vertices.is_empty() { 0 } else { indices.len() as u32 },
            parts: Vec::new(),
        };
        match self.meshes.iter().position(Option::is_none) {
            Some(i) => {
                self.meshes[i] = Some(m);
                MeshHandle(i)
            }
            None => {
                self.meshes.push(Some(m));
                MeshHandle(self.meshes.len() - 1)
            }
        }
    }

    /// Replace a mesh's vertices. Returns false (and changes nothing) when
    /// the handle is stale or the vertex count differs from the upload.
    pub fn update_vertices(&mut self, queue: &wgpu::Queue, h: MeshHandle, vertices: &[MeshVertex]) -> bool {
        match self.meshes.get(h.0).and_then(Option::as_ref) {
            Some(m) if m.vertex_count == vertices.len() && !vertices.is_empty() => {
                queue.write_buffer(&m.vertices, 0, bytemuck::cast_slice(vertices));
                true
            }
            _ => false,
        }
    }

    /// Split a mesh into runs drawn with their own materials (used by
    /// instances with `materials` on). Runs outside the index buffer or not
    /// made of whole triangles are dropped. Returns false for a stale handle.
    pub fn set_mesh_parts(&mut self, h: MeshHandle, parts: &[MeshPart]) -> bool {
        let Some(m) = self.meshes.get_mut(h.0).and_then(Option::as_mut) else { return false };
        m.parts = parts
            .iter()
            .copied()
            .filter(|p| p.index_count > 0 && p.index_count % 3 == 0 && p.first_index % 3 == 0 && p.first_index.checked_add(p.index_count).is_some_and(|end| end <= m.index_count))
            .collect();
        true
    }

    /// Declare the scene's encoded images (PNG or JPEG). They are decoded on
    /// a worker thread; an image whose bytes are unchanged keeps its texture.
    /// Returns true when anything changed.
    pub fn set_images(&mut self, device: &wgpu::Device, images: &[ImageInput<'_>]) -> bool {
        let changed = self.images.sync(images, device.limits().max_texture_dimension_2d);
        self.materials_dirty |= changed;
        changed
    }

    /// Images still being decoded; keep repainting while this is non-zero.
    pub fn textures_pending(&self) -> usize {
        self.images.pending()
    }

    /// Block until every image is decoded and uploaded (tests, screenshots).
    pub fn wait_for_textures(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.images.wait_idle();
        self.refresh_textures(device, queue);
    }

    /// Everything the user should know about textures: images that could not
    /// be decoded or were downscaled, and unsupported UV sets.
    pub fn texture_warnings(&self) -> Vec<String> {
        let mut w = self.images.warnings();
        w.extend(self.material_notes.iter().cloned());
        w
    }

    /// The "Textures" display toggle. Off: materials keep their colours but
    /// textures are not sampled.
    pub fn set_textures_enabled(&mut self, on: bool) {
        self.textures_enabled = on;
    }

    pub fn textures_enabled(&self) -> bool {
        self.textures_enabled
    }

    /// Replace the materials (indexed by `MeshPart::material`). Unchanged
    /// lists are ignored.
    pub fn set_materials(&mut self, descs: &[MaterialDesc]) {
        if self.material_descs == descs {
            return;
        }
        self.material_descs = descs.to_vec();
        self.material_notes = descs
            .iter()
            .enumerate()
            .flat_map(|(i, d)| {
                let name = if d.name.is_empty() { format!("Material {i}") } else { format!("Material {i} '{}'", d.name) };
                [d.base_texture, d.emissive_texture].into_iter().flatten().filter(|t| effective_uv_set(t.uv_set).1).map(move |t| format!("{name}: UV set {} is not supported; UV0 is used", t.uv_set))
            })
            .collect();
        self.materials_dirty = true;
    }

    fn sampler(&mut self, device: &wgpu::Device, d: SamplerDesc) -> wgpu::Sampler {
        self.samplers.entry(d).or_insert_with(|| device.create_sampler(&d.to_wgpu())).clone()
    }

    /// The uploaded texture of image `i`, when it decoded and is current.
    fn image_view(&self, i: usize) -> Option<wgpu::TextureView> {
        let (fp, view) = self.gpu_images.get(i)?.as_ref()?;
        (self.images.fingerprint_of(i) == Some(*fp) && self.images.is_ready(i)).then(|| view.clone())
    }

    /// Collect finished decodes, upload them, and rebuild the material bind
    /// groups when images or materials changed.
    fn refresh_textures(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if !self.white_written {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.white_texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &[255; 4],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            self.white_written = true;
        }
        self.images.poll();
        for (i, fp, p) in self.images.take_decoded() {
            if self.gpu_images.len() <= i {
                self.gpu_images.resize_with(i + 1, || None);
            }
            self.gpu_images[i] = Some((fp, upload_image(device, queue, &p)));
            self.materials_dirty = true;
        }
        self.gpu_images.truncate(self.images.len());
        if !self.materials_dirty {
            return;
        }
        self.materials_dirty = false;
        let descs = self.material_descs.clone();
        let mut binds = Vec::with_capacity(descs.len());
        for d in &descs {
            let mut slot = |b: Option<crate::material::TextureBinding>| {
                let view = b.and_then(|b| self.image_view(b.image));
                let sampler = self.sampler(device, b.map_or_else(SamplerDesc::default, |b| b.sampler));
                (view, sampler)
            };
            let (base_view, base_sampler) = slot(d.base_texture);
            let (emissive_view, emissive_sampler) = slot(d.emissive_texture);
            let uniform = MaterialUniform::new(d, base_view.is_some(), emissive_view.is_some());
            binds.push(material_bind(
                device,
                &self.material_layout,
                &uniform,
                (base_view.as_ref().unwrap_or(&self.white), &base_sampler),
                (emissive_view.as_ref().unwrap_or(&self.white), &emissive_sampler),
            ));
        }
        self.material_binds = binds;
    }

    pub fn remove_mesh(&mut self, h: MeshHandle) {
        if let Some(slot) = self.meshes.get_mut(h.0) {
            *slot = None;
        }
    }

    pub fn clear_meshes(&mut self) {
        self.meshes.clear();
    }

    pub fn mesh_count(&self) -> usize {
        self.meshes.iter().flatten().count()
    }

    /// Incremented whenever the color texture is recreated (resize), so a
    /// UI can re-register it.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn color_texture(&self) -> Option<&wgpu::Texture> {
        self.target.as_ref().map(|t| &t.color)
    }

    pub fn color_view(&self) -> Option<&wgpu::TextureView> {
        self.target.as_ref().map(|t| &t.color_view)
    }

    fn ensure_target(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        let size = [size[0].max(1), size[1].max(1)];
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let tex = |label, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let color = tex(
            "bw viewport color",
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let depth = tex("bw viewport depth", DEPTH_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT);
        self.target = Some(Target {
            color_view: color.create_view(&wgpu::TextureViewDescriptor::default()),
            depth_view: depth.create_view(&wgpu::TextureViewDescriptor::default()),
            color,
            size,
        });
        self.generation += 1;
    }

    fn write_lines(device: &wgpu::Device, queue: &wgpu::Queue, slot: &mut Option<LineBuf>, lines: &[LineVertex]) -> u32 {
        let n = lines.len() / 2 * 2;
        if n == 0 {
            return 0;
        }
        let bytes: &[u8] = bytemuck::cast_slice(&lines[..n]);
        let len = bytes.len() as u64;
        if slot.as_ref().is_none_or(|b| b.capacity < len) {
            let capacity = len.next_power_of_two();
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bw lines"),
                size: capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            *slot = Some(LineBuf { buf, capacity });
        }
        if let Some(b) = slot {
            queue.write_buffer(&b.buf, 0, bytes);
        }
        n as u32
    }

    /// Render a frame into the offscreen target of `size` pixels and submit it.
    pub fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: [u32; 2], frame: &Frame<'_>) {
        self.ensure_target(device, size);
        self.refresh_textures(device, queue);
        let g = Globals { view_proj: frame.view_proj.to_cols_array(), light_dir: frame.light_dir.extend(0.0).to_array() };
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&g));

        // One draw per mesh part. Opaque and masked parts come first, then
        // blended ones (in frame order; they are not depth sorted).
        struct Draw<'a> {
            mesh: &'a GpuMesh,
            first: u32,
            count: u32,
            /// Index into `material_binds`; `None`: the plain default material.
            material: Option<usize>,
            color: [f32; 4],
            pipeline: usize,
            instance: usize,
        }
        let mut opaque: Vec<Draw<'_>> = Vec::new();
        let mut blended: Vec<Draw<'_>> = Vec::new();
        for (i, inst) in frame.meshes.iter().enumerate() {
            let Some(m) = self.meshes.get(inst.mesh.0).and_then(Option::as_ref).filter(|m| m.index_count > 0) else { continue };
            let whole = [MeshPart { first_index: 0, index_count: m.index_count, material: None }];
            let parts: &[MeshPart] = if inst.materials && !m.parts.is_empty() { &m.parts } else { &whole };
            // A mirrored model flips the winding, so cull the other face.
            let mirrored = inst.model.determinant() < 0.0;
            for p in parts {
                let material = if inst.materials { p.material.filter(|k| *k < self.material_binds.len()) } else { None };
                let desc = material.and_then(|k| self.material_descs.get(k));
                let cull = match desc {
                    Some(d) if d.culls_back_faces() => 1 + usize::from(mirrored),
                    _ => 0,
                };
                let blend = desc.is_some_and(|d| d.alpha_mode == AlphaMode::Blend);
                let d = Draw {
                    mesh: m,
                    first: p.first_index,
                    count: p.index_count,
                    material,
                    color: if material.is_some() { [1.0; 4] } else { inst.color },
                    pipeline: usize::from(blend) * 3 + cull,
                    instance: i,
                };
                if blend { blended.push(d) } else { opaque.push(d) }
            }
        }
        let draws: Vec<Draw<'_>> = opaque.into_iter().chain(blended).collect();
        while self.objects.len() < draws.len() {
            let buf = uniform_buffer(device, "bw object", size_of::<Object>() as u64);
            let bg = bind(device, &self.object_layout, &buf);
            self.objects.push((buf, bg));
        }
        for (k, d) in draws.iter().enumerate() {
            let inst = &frame.meshes[d.instance];
            let o = Object { model: inst.model.to_cols_array(), color: d.color, highlight: inst.highlight, params: [f32::from(u8::from(self.textures_enabled)), 0.0, 0.0, 0.0] };
            queue.write_buffer(&self.objects[k].0, 0, bytemuck::bytes_of(&o));
        }
        let n_lines = Self::write_lines(device, queue, &mut self.lines, frame.lines);
        let n_overlay = Self::write_lines(device, queue, &mut self.overlay, frame.overlay);

        let Some(t) = &self.target else { return };
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("bw viewport") });
        {
            let [r, g, b, a] = frame.clear.map(f64::from);
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bw viewport"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.globals_bind, &[]);
            for (k, d) in draws.iter().enumerate() {
                pass.set_pipeline(&self.mesh_pipelines[d.pipeline]);
                pass.set_bind_group(1, &self.objects[k].1, &[]);
                pass.set_bind_group(2, d.material.map_or(&self.default_material, |m| &self.material_binds[m]), &[]);
                pass.set_vertex_buffer(0, d.mesh.vertices.slice(..));
                pass.set_index_buffer(d.mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(d.first..d.first + d.count, 0, 0..1);
            }
            for (pipe, buf, n) in [(&self.line_pipeline, &self.lines, n_lines), (&self.overlay_pipeline, &self.overlay, n_overlay)] {
                if let (Some(b), true) = (buf, n > 0) {
                    pass.set_pipeline(pipe);
                    pass.set_vertex_buffer(0, b.buf.slice(..));
                    pass.draw(0..n, 0..1);
                }
            }
        }
        queue.submit([enc.finish()]);
    }
}

/// Read an RGBA8 texture back to tightly packed rows (screenshots, tests).
pub fn read_rgba8(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Result<Vec<u8>, String> {
    let (w, h) = (texture.width(), texture.height());
    let row = w * 4;
    let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("bw readback"),
        size: u64::from(padded) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("bw readback") });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buf.map_async(wgpu::MapMode::Read, .., move |r| {
        let _ = tx.send(r);
    });
    device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| format!("poll: {e}"))?;
    rx.recv().map_err(|e| e.to_string())?.map_err(|e| format!("map: {e}"))?;
    let data = buf.slice(..).get_mapped_range().map_err(|e| format!("mapped range: {e}"))?;
    let mut out = Vec::with_capacity((row * h) as usize);
    for y in 0..h as usize {
        let s = y * padded as usize;
        out.extend_from_slice(&data[s..s + row as usize]);
    }
    drop(data);
    buf.unmap();
    Ok(out)
}
