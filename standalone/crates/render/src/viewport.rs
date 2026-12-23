//! Offscreen wgpu viewport: lit meshes, depth-tested lines (grid) and an
//! always-on-top line overlay (bones). It renders into its own sRGB color
//! and depth textures. The UI shows the color texture as an image, and tests
//! read it back.

use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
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
}

impl MeshVertex {
    pub const WHITE: [f32; 4] = [1.0; 4];

    pub fn new(position: [f32; 3], normal: [f32; 3]) -> Self {
        Self { position, normal, color: Self::WHITE }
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MeshHandle(usize);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshInstance {
    pub mesh: MeshHandle,
    pub model: Mat4,
    /// Linear RGBA.
    pub color: [f32; 4],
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
    mesh_pipeline: wgpu::RenderPipeline,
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

impl Viewport {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("viewport.wgsl"));
        let globals_layout = uniform_layout(device, "bw globals");
        let object_layout = uniform_layout(device, "bw object");
        let mesh_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bw mesh"),
            bind_group_layouts: &[Some(&globals_layout), Some(&object_layout)],
            immediate_size: 0,
        });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bw line"),
            bind_group_layouts: &[Some(&globals_layout)],
            immediate_size: 0,
        });
        let mesh_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4];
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
                        ds: wgpu::DepthStencilState| {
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
                primitive: wgpu::PrimitiveState { topology, cull_mode: None, ..Default::default() },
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
        let mesh_pipeline = pipeline(
            "bw mesh",
            &mesh_layout,
            "vs_mesh",
            "fs_mesh",
            size_of::<MeshVertex>(),
            &mesh_attrs,
            wgpu::PrimitiveTopology::TriangleList,
            depth(true, wgpu::CompareFunction::Less),
        );
        let line_pipeline = pipeline(
            "bw lines",
            &line_layout,
            "vs_line",
            "fs_line",
            size_of::<LineVertex>(),
            &line_attrs,
            wgpu::PrimitiveTopology::LineList,
            depth(false, wgpu::CompareFunction::LessEqual),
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
        );
        let globals = uniform_buffer(device, "bw globals", size_of::<Globals>() as u64);
        let globals_bind = bind(device, &globals_layout, &globals);
        Self {
            mesh_pipeline,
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
        let g = Globals { view_proj: frame.view_proj.to_cols_array(), light_dir: frame.light_dir.extend(0.0).to_array() };
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&g));

        let draws: Vec<(usize, &GpuMesh)> = frame
            .meshes
            .iter()
            .enumerate()
            .filter_map(|(i, inst)| self.meshes.get(inst.mesh.0).and_then(Option::as_ref).filter(|m| m.index_count > 0).map(|m| (i, m)))
            .collect();
        while self.objects.len() < draws.len() {
            let buf = uniform_buffer(device, "bw object", size_of::<Object>() as u64);
            let bg = bind(device, &self.object_layout, &buf);
            self.objects.push((buf, bg));
        }
        for (k, (i, _)) in draws.iter().enumerate() {
            let inst = &frame.meshes[*i];
            let o = Object { model: inst.model.to_cols_array(), color: inst.color };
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
            pass.set_pipeline(&self.mesh_pipeline);
            for (k, (_, m)) in draws.iter().enumerate() {
                pass.set_bind_group(1, &self.objects[k].1, &[]);
                pass.set_vertex_buffer(0, m.vertices.slice(..));
                pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..m.index_count, 0, 0..1);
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
