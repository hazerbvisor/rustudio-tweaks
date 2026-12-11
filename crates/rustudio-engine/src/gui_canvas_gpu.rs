//! GPU offscreen compositing for `CanvasGroup`.
//!
//! Each ScreenGui `CanvasGroup` owns a persistent `Rgba8Unorm` render target
//! registered as an egui native texture (`TextureId::User`). During
//! `egui_wgpu::Renderer::update_buffers`, `GpuCanvasBatch::prepare_with_textures`
//! renders every dirty or dynamic (containing a `ViewportFrame` / `VideoFrame`)
//! `CanvasGroup` bottom-up into its offscreen target using egui's already-uploaded
//! texture bind groups, applying an exact per-pixel anti-aliased `UICorner` SDF
//! mask in the same render pass. The main egui render pass then draws each
//! `CanvasGroup` as a single textured quad modulated by `GroupColor3`,
//! `GroupTransparency`, and optional `UIGradient`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui::epaint::Mesh;
use egui_wgpu::wgpu;

const CANVAS_WGSL: &str = r#"
struct CanvasUniform {
    rect_min: vec2<f32>,
    rect_size: vec2<f32>,
    radii: vec4<f32>,
    // extra.x = px_per_pt, extra.y = 1.0 / target_w, extra.z = 1.0 / target_h
    extra: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: CanvasUniform;
@group(1) @binding(0) var r_tex: texture_2d<f32>;
@group(1) @binding(1) var r_samp: sampler;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

fn unpack_color(c: u32) -> vec4<f32> {
    return vec4<f32>(
        f32(c & 255u),
        f32((c >> 8u) & 255u),
        f32((c >> 16u) & 255u),
        f32((c >> 24u) & 255u),
    ) / 255.0;
}

@vertex
fn vs_mesh(
    @location(0) a_pos: vec2<f32>,
    @location(1) a_uv: vec2<f32>,
    @location(2) a_color: u32,
) -> VsOut {
    let local = (a_pos - u.rect_min) / max(u.rect_size, vec2<f32>(1e-4, 1e-4));
    var out: VsOut;
    out.position = vec4<f32>(local.x * 2.0 - 1.0, 1.0 - local.y * 2.0, 0.0, 1.0);
    out.uv = a_uv;
    out.color = unpack_color(a_color);
    return out;
}

@fragment
fn fs_mesh(in: VsOut) -> @location(0) vec4<f32> {
    return in.color * textureSample(r_tex, r_samp, in.uv);
}

@vertex
fn vs_mask(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_mask(@builtin(position) frag_coord: vec4<f32>) -> @location(0) vec4<f32> {
    let p_pt = frag_coord.xy * u.extra.yz * u.rect_size;
    let half = u.rect_size * 0.5;
    let rel = p_pt - half;
    let rad = select(
        select(u.radii.w, u.radii.z, rel.x >= 0.0),
        select(u.radii.x, u.radii.y, rel.x >= 0.0),
        rel.y < 0.0,
    );
    let q = abs(rel) - (half - vec2<f32>(rad, rad));
    let sdf = length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - rad;
    let cov = clamp(0.5 - sdf * u.extra.x, 0.0, 1.0);
    return vec4<f32>(0.0, 0.0, 0.0, cov);
}
"#;

const UNIFORM_BYTES: usize = 48;

pub(crate) struct GpuCanvasJob {
    pub(crate) tex_id: egui::TextureId,
    pub(crate) view: wgpu::TextureView,
    pub(crate) size: [u32; 2],
    pub(crate) rect: egui::Rect,
    pub(crate) radii: [f32; 4],
    pub(crate) meshes: Vec<Arc<Mesh>>,
    pub(crate) dynamic: bool,
    pub(crate) dirty: AtomicBool,
}

pub(crate) struct GpuCanvasTarget {
    pub(crate) tex_id: egui::TextureId,
    _texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    pub(crate) size: [u32; 2],
    pub(crate) job: Arc<GpuCanvasJob>,
    renderer: Arc<egui::mutex::RwLock<egui_wgpu::Renderer>>,
}

impl Drop for GpuCanvasTarget {
    fn drop(&mut self) {
        self.renderer.write().free_texture(&self.tex_id);
    }
}

impl GpuCanvasTarget {
    pub(crate) fn new(
        rs: &egui_wgpu::RenderState,
        size: [u32; 2],
        rect: egui::Rect,
        radii: [f32; 4],
        meshes: Vec<Arc<Mesh>>,
        dynamic: bool,
    ) -> Self {
        let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas_group_offscreen"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let tex_id = rs.renderer.write().register_native_texture(
            &rs.device,
            &view,
            wgpu::FilterMode::Linear,
        );
        let job = Arc::new(GpuCanvasJob {
            tex_id,
            view: view.clone(),
            size,
            rect,
            radii,
            meshes,
            dynamic,
            dirty: AtomicBool::new(true),
        });
        Self {
            tex_id,
            _texture: texture,
            view,
            size,
            job,
            renderer: rs.renderer.clone(),
        }
    }

    pub(crate) fn update_job(
        &mut self,
        rect: egui::Rect,
        radii: [f32; 4],
        meshes: Vec<Arc<Mesh>>,
        dynamic: bool,
    ) {
        self.job = Arc::new(GpuCanvasJob {
            tex_id: self.tex_id,
            view: self.view.clone(),
            size: self.size,
            rect,
            radii,
            meshes,
            dynamic,
            dirty: AtomicBool::new(true),
        });
    }

    /// Scales font-atlas V coordinates when egui's font atlas grows vertically.
    pub(crate) fn rescale_font_uvs(&mut self, s: f32) {
        let has_font = self
            .job
            .meshes
            .iter()
            .any(|m| m.texture_id == egui::TextureId::default());
        if !has_font {
            return;
        }
        let mut meshes = self.job.meshes.clone();
        for m in &mut meshes {
            if m.texture_id == egui::TextureId::default() {
                for v in &mut Arc::make_mut(m).vertices {
                    v.uv.y *= s;
                }
            }
        }
        self.job = Arc::new(GpuCanvasJob {
            tex_id: self.tex_id,
            view: self.view.clone(),
            size: self.size,
            rect: self.job.rect,
            radii: self.job.radii,
            meshes,
            dynamic: self.job.dynamic,
            dirty: AtomicBool::new(true),
        });
    }
}

pub(crate) struct GpuCanvasBatch {
    pub(crate) passes: Vec<Arc<GpuCanvasJob>>,
}

struct GpuCanvasPipeline {
    mesh_pipeline: wgpu::RenderPipeline,
    mask_pipeline: wgpu::RenderPipeline,
    uniform_layout: wgpu::BindGroupLayout,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    uniform_cap: u64,
    vertex_buf: wgpu::Buffer,
    vertex_cap: u64,
    index_buf: wgpu::Buffer,
    index_cap: u64,
}

impl GpuCanvasPipeline {
    fn new(device: &wgpu::Device, texture_layout: &wgpu::BindGroupLayout) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("canvas_group_gpu"),
            source: wgpu::ShaderSource::Wgsl(CANVAS_WGSL.into()),
        });
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("canvas_group_uniform_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(UNIFORM_BYTES as u64),
                },
                count: None,
            }],
        });
        let mesh_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas_group_mesh_layout"),
            bind_group_layouts: &[Some(&uniform_layout), Some(texture_layout)],
            immediate_size: 0,
        });
        let mesh_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("canvas_group_mesh"),
            layout: Some(&mesh_pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_mesh"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 20,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Uint32],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_mesh"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let mask_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas_group_mask_layout"),
            bind_group_layouts: &[Some(&uniform_layout)],
            immediate_size: 0,
        });
        let mask_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("canvas_group_mask"),
            layout: Some(&mask_pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_mask"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_mask"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Zero,
                            dst_factor: wgpu::BlendFactor::SrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Zero,
                            dst_factor: wgpu::BlendFactor::SrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let align = device.limits().min_uniform_buffer_offset_alignment.max(256) as u64;
        let uniform_cap = align * 8;
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("canvas_group_uniforms"),
            size: uniform_cap,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bg = Self::make_uniform_bg(device, &uniform_layout, &uniform_buf);
        let vertex_cap = 20 * 1024;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("canvas_group_vertices"),
            size: vertex_cap,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let index_cap = 4 * 3072;
        let index_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("canvas_group_indices"),
            size: index_cap,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            mesh_pipeline,
            mask_pipeline,
            uniform_layout,
            uniform_buf,
            uniform_bg,
            uniform_cap,
            vertex_buf,
            vertex_cap,
            index_buf,
            index_cap,
        }
    }

    fn make_uniform_bg(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        buf: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("canvas_group_uniform_bg"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(UNIFORM_BYTES as u64),
                }),
            }],
        })
    }
}

fn push_f32(dst: &mut Vec<u8>, v: f32) {
    dst.extend_from_slice(&v.to_le_bytes());
}

impl egui_wgpu::CallbackTrait for GpuCanvasBatch {
    fn prepare_with_textures(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
        textures: &egui_wgpu::TextureLookup<'_>,
    ) -> Vec<wgpu::CommandBuffer> {
        let mut rendered_ids: HashSet<egui::TextureId> = HashSet::new();
        let mut to_run: Vec<&Arc<GpuCanvasJob>> = Vec::new();
        for pass in &self.passes {
            let child_updated = pass
                .meshes
                .iter()
                .any(|m| rendered_ids.contains(&m.texture_id));
            if pass.dynamic || child_updated || pass.dirty.load(Ordering::Acquire) {
                rendered_ids.insert(pass.tex_id);
                to_run.push(pass);
            }
        }
        if to_run.is_empty() {
            return Vec::new();
        }

        if !callback_resources.contains::<GpuCanvasPipeline>() {
            let p = GpuCanvasPipeline::new(device, textures.layout());
            callback_resources.insert(p);
        }
        let pipeline = callback_resources.get_mut::<GpuCanvasPipeline>().unwrap();

        let align = device
            .limits()
            .min_uniform_buffer_offset_alignment
            .max(UNIFORM_BYTES as u32) as usize;
        let stride = UNIFORM_BYTES.next_multiple_of(align);

        let mut uniform_bytes: Vec<u8> = Vec::with_capacity(to_run.len() * stride);
        let mut vertex_bytes: Vec<u8> = Vec::new();
        let mut index_bytes: Vec<u8> = Vec::new();

        struct PassPlan<'a> {
            job: &'a Arc<GpuCanvasJob>,
            uniform_offset: u32,
            draws: Vec<(egui::TextureId, u32, u32)>,
        }
        let mut plans: Vec<PassPlan<'_>> = Vec::with_capacity(to_run.len());
        let mut vert_cursor: u32 = 0;
        let mut idx_cursor: u32 = 0;

        for job in &to_run {
            let uniform_offset = uniform_bytes.len() as u32;
            let rw = job.rect.width().max(1e-3);
            let rh = job.rect.height().max(1e-3);
            let sx = job.size[0] as f32 / rw;
            let sy = job.size[1] as f32 / rh;
            let px_per_pt = sx.min(sy);
            push_f32(&mut uniform_bytes, job.rect.min.x);
            push_f32(&mut uniform_bytes, job.rect.min.y);
            push_f32(&mut uniform_bytes, rw);
            push_f32(&mut uniform_bytes, rh);
            for r in job.radii {
                push_f32(&mut uniform_bytes, r);
            }
            push_f32(&mut uniform_bytes, px_per_pt);
            push_f32(&mut uniform_bytes, 1.0 / job.size[0].max(1) as f32);
            push_f32(&mut uniform_bytes, 1.0 / job.size[1].max(1) as f32);
            push_f32(&mut uniform_bytes, 0.0);
            uniform_bytes.resize(uniform_offset as usize + stride, 0);

            let mut draws: Vec<(egui::TextureId, u32, u32)> = Vec::with_capacity(job.meshes.len());
            for m in &job.meshes {
                if m.indices.is_empty() || m.vertices.is_empty() {
                    continue;
                }
                let base = vert_cursor;
                for v in &m.vertices {
                    push_f32(&mut vertex_bytes, v.pos.x);
                    push_f32(&mut vertex_bytes, v.pos.y);
                    push_f32(&mut vertex_bytes, v.uv.x);
                    push_f32(&mut vertex_bytes, v.uv.y);
                    vertex_bytes.extend_from_slice(&v.color.to_array());
                }
                vert_cursor += m.vertices.len() as u32;

                let idx_start = idx_cursor;
                for &idx in &m.indices {
                    index_bytes.extend_from_slice(&(base + idx).to_le_bytes());
                }
                idx_cursor += m.indices.len() as u32;
                let idx_end = idx_cursor;

                if let Some(last) = draws.last_mut().filter(|d| d.0 == m.texture_id && d.2 == idx_start) {
                    last.2 = idx_end;
                } else {
                    draws.push((m.texture_id, idx_start, idx_end));
                }
            }
            plans.push(PassPlan {
                job,
                uniform_offset,
                draws,
            });
        }

        if uniform_bytes.len() as u64 > pipeline.uniform_cap {
            let new_cap = (uniform_bytes.len() as u64)
                .next_power_of_two()
                .max(pipeline.uniform_cap * 2);
            pipeline.uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("canvas_group_uniforms"),
                size: new_cap,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            pipeline.uniform_bg =
                GpuCanvasPipeline::make_uniform_bg(device, &pipeline.uniform_layout, &pipeline.uniform_buf);
            pipeline.uniform_cap = new_cap;
        }
        queue.write_buffer(&pipeline.uniform_buf, 0, &uniform_bytes);

        if !vertex_bytes.is_empty() {
            if vertex_bytes.len() as u64 > pipeline.vertex_cap {
                let new_cap = (vertex_bytes.len() as u64)
                    .next_power_of_two()
                    .max(pipeline.vertex_cap * 2);
                pipeline.vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("canvas_group_vertices"),
                    size: new_cap,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                pipeline.vertex_cap = new_cap;
            }
            queue.write_buffer(&pipeline.vertex_buf, 0, &vertex_bytes);
        }

        if !index_bytes.is_empty() {
            if index_bytes.len() as u64 > pipeline.index_cap {
                let new_cap = (index_bytes.len() as u64)
                    .next_power_of_two()
                    .max(pipeline.index_cap * 2);
                pipeline.index_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("canvas_group_indices"),
                    size: new_cap,
                    usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                pipeline.index_cap = new_cap;
            }
            queue.write_buffer(&pipeline.index_buf, 0, &index_bytes);
        }

        for plan in &plans {
            let mut rpass = egui_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("canvas_group_offscreen"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &plan.job.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !plan.draws.is_empty() {
                rpass.set_pipeline(&pipeline.mesh_pipeline);
                rpass.set_bind_group(0, &pipeline.uniform_bg, &[plan.uniform_offset]);
                rpass.set_vertex_buffer(0, pipeline.vertex_buf.slice(..));
                rpass.set_index_buffer(pipeline.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                for &(tex_id, start, end) in &plan.draws {
                    let Some(bg) = textures.bind_group(&tex_id) else {
                        continue;
                    };
                    rpass.set_bind_group(1, bg, &[]);
                    rpass.draw_indexed(start..end, 0, 0..1);
                }
            }
            if plan.job.radii.iter().any(|&r| r >= 0.5) {
                rpass.set_pipeline(&pipeline.mask_pipeline);
                rpass.set_bind_group(0, &pipeline.uniform_bg, &[plan.uniform_offset]);
                rpass.draw(0..3, 0..1);
            }
            plan.job.dirty.store(false, Ordering::Release);
        }

        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        _render_pass: &mut wgpu::RenderPass<'static>,
        _callback_resources: &egui_wgpu::CallbackResources,
    ) {
        // Offscreen targets are rendered during `prepare_with_textures`; the
        // CanvasGroup's textured quad is drawn by egui's normal mesh pass.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Pos2, Rect};
    use egui::epaint::Vertex;

    fn readback_rgba(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture, w: u32, h: u32) -> Vec<u8> {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let row_bytes = (w * 4).next_multiple_of(align);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cg_readback"),
            size: (row_bytes * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let start = y * row_bytes as usize;
            out.extend_from_slice(&data[start..start + (w as usize) * 4]);
        }
        drop(data);
        buf.unmap();
        out
    }

    fn quad(r: Rect, tex: egui::TextureId, color: Color32) -> Arc<Mesh> {
        let mut m = Mesh::with_texture(tex);
        m.vertices = vec![
            Vertex { pos: r.left_top(), uv: Pos2::new(0.0, 0.0), color },
            Vertex { pos: r.right_top(), uv: Pos2::new(1.0, 0.0), color },
            Vertex { pos: r.right_bottom(), uv: Pos2::new(1.0, 1.0), color },
            Vertex { pos: r.left_bottom(), uv: Pos2::new(0.0, 1.0), color },
        ];
        m.indices = vec![0, 1, 2, 0, 2, 3];
        Arc::new(m)
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
        fn noop(_: *const ()) {}
        fn clone(p: *const ()) -> RawWaker { RawWaker::new(p, &VTABLE) }
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn gpu_canvas_group_composites_user_texture_and_uicorner_sdf() {
        let instance = wgpu::Instance::default();
        let Some(adapter) = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok() else {
            return;
        };
        let Ok((device, queue)) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
            return;
        };
        let mut renderer = egui_wgpu::Renderer::new(
            &device,
            wgpu::TextureFormat::Rgba8Unorm,
            egui_wgpu::RendererOptions::default(),
        );
        // Simulate a ViewportFrame texture (TextureId::User): left half transparent, right half opaque red.
        let vf_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vf_sim"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut vf_px = vec![0u8; 64 * 64 * 4];
        for y in 0..64 {
            for x in 32..64 {
                let i = (y * 64 + x) * 4;
                vf_px[i] = 255;
                vf_px[i + 3] = 255;
            }
        }
        queue.write_texture(
            vf_tex.as_image_copy(),
            &vf_px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(64 * 4), rows_per_image: Some(64) },
            wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        );
        let vf_view = vf_tex.create_view(&Default::default());
        let vf_id = renderer.register_native_texture(&device, &vf_view, wgpu::FilterMode::Nearest);

        // Offscreen target with COPY_SRC so we can read back pixels.
        let cg_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cg_test"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let cg_view = cg_tex.create_view(&Default::default());
        let cg_id = renderer.register_native_texture(&device, &cg_view, wgpu::FilterMode::Linear);

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(64.0, 64.0));
        // Black silhouette vertex color on ViewportFrame (just like Aquarius bell/radio!) + 16px UICorner.
        let job = Arc::new(GpuCanvasJob {
            tex_id: cg_id,
            view: cg_view.clone(),
            size: [64, 64],
            rect,
            radii: [16.0; 4],
            meshes: vec![quad(rect, vf_id, Color32::from_rgba_premultiplied(0, 0, 0, 255))],
            dynamic: true,
            dirty: AtomicBool::new(true),
        });
        let cb = egui_wgpu::Callback::new_paint_callback(rect, GpuCanvasBatch { passes: vec![job] });
        let prims = vec![egui::ClippedPrimitive {
            clip_rect: rect,
            primitive: egui::epaint::Primitive::Callback(cb),
        }];
        let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: [64, 64], pixels_per_point: 1.0 };
        let mut enc = device.create_command_encoder(&Default::default());
        let extra = renderer.update_buffers(&device, &queue, &mut enc, &prims, &sd);
        queue.submit(extra.into_iter().chain([enc.finish()]));

        let px = readback_rgba(&device, &queue, &cg_tex, 64, 64);
        let at = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 64 + x) * 4;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        // Left half of ViewportFrame was transparent -> must stay completely transparent!
        assert_eq!(at(16, 32), [0, 0, 0, 0], "transparent half of ViewportFrame must stay transparent");
        // Right half center was opaque red * black silhouette -> pure opaque black!
        assert_eq!(at(48, 32), [0, 0, 0, 255], "opaque silhouette pixel must be black");
        // Top-right extreme corner (63, 0) is outside 16px UICorner radius -> masked to transparent!
        assert_eq!(at(63, 0), [0, 0, 0, 0], "UICorner SDF must mask corner outside radius");
    }

    #[test]
    fn gpu_canvas_group_nested_bottom_up_and_dirty_skip() {
        let instance = wgpu::Instance::default();
        let Some(adapter) = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok() else {
            return;
        };
        let Ok((device, queue)) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
            return;
        };
        let mut renderer = egui_wgpu::Renderer::new(
            &device,
            wgpu::TextureFormat::Rgba8Unorm,
            egui_wgpu::RendererOptions::default(),
        );
        // Solid white 1x1 managed texture (simulates font atlas WHITE_UV).
        let white_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("white_1x1"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            white_tex.as_image_copy(),
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let white_view = white_tex.create_view(&Default::default());
        let white_id = renderer.register_native_texture(&device, &white_view, wgpu::FilterMode::Nearest);

        let make_target = |label: &str, r: &mut egui_wgpu::Renderer| {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let v = t.create_view(&Default::default());
            let id = r.register_native_texture(&device, &v, wgpu::FilterMode::Linear);
            (t, v, id)
        };
        let (_inner_tex, inner_view, inner_id) = make_target("cg_inner", &mut renderer);
        let (outer_tex, outer_view, outer_id) = make_target("cg_outer", &mut renderer);

        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(32.0, 32.0));
        // Inner CanvasGroup: opaque green background + opaque red box overlapping (tests Porter-Duff OVER).
        let inner_job = Arc::new(GpuCanvasJob {
            tex_id: inner_id,
            view: inner_view,
            size: [32, 32],
            rect,
            radii: [0.0; 4],
            meshes: vec![
                quad(rect, white_id, Color32::from_rgba_premultiplied(0, 200, 0, 255)),
                quad(Rect::from_min_size(Pos2::new(8.0, 8.0), egui::vec2(16.0, 16.0)), white_id, Color32::from_rgba_premultiplied(200, 0, 0, 255)),
            ],
            dynamic: false,
            dirty: AtomicBool::new(true),
        });
        // Outer CanvasGroup: composites inner at 50% GroupTransparency (premultiplied alpha 128).
        let outer_job = Arc::new(GpuCanvasJob {
            tex_id: outer_id,
            view: outer_view,
            size: [32, 32],
            rect,
            radii: [0.0; 4],
            meshes: vec![quad(rect, inner_id, Color32::from_rgba_premultiplied(128, 128, 128, 128))],
            dynamic: false,
            dirty: AtomicBool::new(false), // must still run because inner_job rendered!
        });
        let cb = egui_wgpu::Callback::new_paint_callback(
            rect,
            GpuCanvasBatch { passes: vec![inner_job.clone(), outer_job.clone()] },
        );
        let prims = vec![egui::ClippedPrimitive {
            clip_rect: rect,
            primitive: egui::epaint::Primitive::Callback(cb),
        }];
        let sd = egui_wgpu::ScreenDescriptor { size_in_pixels: [32, 32], pixels_per_point: 1.0 };
        let mut enc = device.create_command_encoder(&Default::default());
        let extra = renderer.update_buffers(&device, &queue, &mut enc, &prims, &sd);
        queue.submit(extra.into_iter().chain([enc.finish()]));

        // Both static jobs cleared dirty after rendering once.
        assert!(!inner_job.dirty.load(Ordering::Relaxed));
        assert!(!outer_job.dirty.load(Ordering::Relaxed));

        let px = readback_rgba(&device, &queue, &outer_tex, 32, 32);
        let at = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 32 + x) * 4;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        // Center (16, 16): inner was opaque red (200, 0, 0, 255) -> at 50% group alpha: ~(100, 0, 0, 128) (NO green bleed-through!).
        let center = at(16, 16);
        assert!((center[0] as i32 - 100).abs() <= 2 && center[1] == 0 && (center[3] as i32 - 128).abs() <= 2, "center={center:?}");
        // Border (2, 2): inner was opaque green (0, 200, 0, 255) -> at 50% group alpha: ~(0, 100, 0, 128).
        let border = at(2, 2);
        assert!(border[0] == 0 && (border[1] as i32 - 100).abs() <= 2 && (border[3] as i32 - 128).abs() <= 2, "border={border:?}");
    }
}
