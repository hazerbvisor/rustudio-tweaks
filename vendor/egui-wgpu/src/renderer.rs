use core::{num::NonZeroU64, ops::Range};
use std::borrow::Cow;

use ahash::HashMap;
use bytemuck::Zeroable as _;
use epaint::{PaintCallbackInfo, Primitive, Vertex, emath::NumExt as _};

use wgpu::util::DeviceExt as _;

// Only implements Send + Sync on wasm32 in order to allow storing wgpu resources on the type map.
#[cfg(not(all(
    target_arch = "wasm32",
    not(feature = "fragile-send-sync-non-atomic-wasm"),
)))]
/// You can use this for storage when implementing [`CallbackTrait`].
pub type CallbackResources = type_map::concurrent::TypeMap;
#[cfg(all(
    target_arch = "wasm32",
    not(feature = "fragile-send-sync-non-atomic-wasm"),
))]
/// You can use this for storage when implementing [`CallbackTrait`].
pub type CallbackResources = type_map::TypeMap;

/// You can use this to do custom [`wgpu`] rendering in an egui app.
///
/// Implement [`CallbackTrait`] and call [`Callback::new_paint_callback`].
///
/// This can be turned into a [`epaint::PaintCallback`] and [`epaint::Shape`].
pub struct Callback(Box<dyn CallbackTrait>);

impl Callback {
    /// Creates a new [`epaint::PaintCallback`] from a callback trait instance.
    pub fn new_paint_callback(
        rect: epaint::emath::Rect,
        callback: impl CallbackTrait + 'static,
    ) -> epaint::PaintCallback {
        epaint::PaintCallback {
            rect,
            callback: std::sync::Arc::new(Self(Box::new(callback))),
        }
    }
}

/// A callback trait that can be used to compose an [`epaint::PaintCallback`] via [`Callback`]
/// for custom WGPU rendering.
///
/// Callbacks in [`Renderer`] are done in three steps:
/// * [`CallbackTrait::prepare`]: called for all registered callbacks before the main egui render pass.
/// * [`CallbackTrait::finish_prepare`]: called for all registered callbacks after all callbacks finished calling prepare.
/// * [`CallbackTrait::paint`]: called for all registered callbacks during the main egui render pass.
///
/// Each callback has access to an instance of [`CallbackResources`] that is stored in the [`Renderer`].
/// This can be used to store wgpu resources that need to be accessed during the [`CallbackTrait::paint`] step.
///
/// The callbacks implementing [`CallbackTrait`] itself must always be Send + Sync, but resources stored in
/// [`Renderer::callback_resources`] are not required to implement Send + Sync when building for wasm.
/// (this is because wgpu stores references to the JS heap in most of its resources which can not be shared with other threads).
///
///
/// # Command submission
///
/// ## Command Encoder
///
/// The passed-in [`wgpu::CommandEncoder`] is egui's and can be used directly to register
/// wgpu commands for simple use cases.
/// This allows reusing the same [`wgpu::CommandEncoder`] for all callbacks and egui
/// rendering itself.
///
/// ## Command Buffers
///
/// For more complicated use cases, one can also return a list of arbitrary
/// [`wgpu::CommandBuffer`]s and have complete control over how they get created and fed.
/// In particular, this gives an opportunity to parallelize command registration and
/// prevents a faulty callback from poisoning the main wgpu pipeline.
///
/// When using eframe, the main egui command buffer, as well as all user-defined
/// command buffers returned by this function, are guaranteed to all be submitted
/// at once in a single call.
///
/// Command Buffers returned by [`CallbackTrait::finish_prepare`] will always be issued *after*
/// those returned by [`CallbackTrait::prepare`].
/// Order within command buffers returned by [`CallbackTrait::prepare`] is dependent
/// on the order the respective [`epaint::Shape::Callback`]s were submitted in.
///
/// Read-only view of egui-wgpu's uploaded texture bind groups during callback prepare.
pub struct TextureLookup<'a> {
    textures: &'a HashMap<epaint::TextureId, Texture>,
    layout: &'a wgpu::BindGroupLayout,
}

impl<'a> TextureLookup<'a> {
    #[inline]
    pub fn bind_group(&self, id: &epaint::TextureId) -> Option<&wgpu::BindGroup> {
        self.textures.get(id).map(|t| &t.bind_group)
    }

    #[inline]
    pub fn layout(&self) -> &wgpu::BindGroupLayout {
        self.layout
    }
}

/// # Example
///
/// See the [`custom3d_wgpu`](https://github.com/emilk/egui/blob/main/crates/egui_demo_app/src/apps/custom3d_wgpu.rs) demo source for a detailed usage example.
pub trait CallbackTrait: Send + Sync {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        _callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        Vec::new()
    }

    /// Like [`Self::prepare`], with read-only access to egui's uploaded texture bind groups.
    fn prepare_with_textures(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
        _textures: &TextureLookup<'_>,
    ) -> Vec<wgpu::CommandBuffer> {
        self.prepare(
            device,
            queue,
            screen_descriptor,
            egui_encoder,
            callback_resources,
        )
    }

    /// Called after all [`CallbackTrait::prepare`] calls are done.
    fn finish_prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _egui_encoder: &mut wgpu::CommandEncoder,
        _callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        Vec::new()
    }

    /// Called after all [`CallbackTrait::finish_prepare`] calls are done.
    ///
    /// It is given access to the [`wgpu::RenderPass`] so that it can issue draw commands
    /// into the same [`wgpu::RenderPass`] that is used for all other egui elements.
    fn paint(
        &self,
        info: PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    );
}

/// Information about the screen used for rendering.
pub struct ScreenDescriptor {
    /// Size of the window in physical pixels.
    pub size_in_pixels: [u32; 2],

    /// High-DPI scale factor (pixels per point).
    pub pixels_per_point: f32,
}

impl ScreenDescriptor {
    /// size in "logical" points
    fn screen_size_in_points(&self) -> [f32; 2] {
        [
            self.size_in_pixels[0] as f32 / self.pixels_per_point,
            self.size_in_pixels[1] as f32 / self.pixels_per_point,
        ]
    }
}

/// Uniform buffer used when rendering.
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct UniformBuffer {
    screen_size_in_points: [f32; 2],
    dithering: u32,

    /// 1 to do manual filtering for more predictable kittest snapshot images.
    ///
    /// See also <https://github.com/emilk/egui/issues/5295>.
    predictable_texture_filtering: u32,
}

struct SlicedBuffer {
    buffer: wgpu::Buffer,
    slices: Vec<Range<usize>>,
    capacity: wgpu::BufferAddress,
}

pub struct Texture {
    /// The texture may be None if the `TextureId` is just a handle to a user-provided bind-group.
    pub texture: Option<wgpu::Texture>,

    /// Bindgroup for the texture + sampler.
    pub bind_group: wgpu::BindGroup,

    /// Options describing the sampler used in the bind group. This may be None if the `TextureId`
    /// is just a handle to a user-provided bind-group.
    pub options: Option<epaint::textures::TextureOptions>,
}

/// Ways to configure [`Renderer`] during creation.
#[derive(Clone, Copy, Debug)]
pub struct RendererOptions {
    /// Set the level of the multisampling anti-aliasing (MSAA).
    ///
    /// Must be a power-of-two. Higher = more smooth 3D.
    ///
    /// A value of `0` or `1` turns it off (default).
    ///
    /// `egui` already performs anti-aliasing via "feathering"
    /// (controlled by [`egui::epaint::TessellationOptions`]),
    /// but if you are embedding 3D in egui you may want to turn on multisampling.
    pub msaa_samples: u32,

    /// What format to use for the depth and stencil buffers,
    /// e.g. [`wgpu::TextureFormat::Depth32FloatStencil8`].
    ///
    /// egui doesn't need depth/stencil, so the default value is `None` (no depth or stancil buffers).
    pub depth_stencil_format: Option<wgpu::TextureFormat>,

    /// Controls whether to apply dithering to minimize banding artifacts.
    ///
    /// Dithering assumes an sRGB output and thus will apply noise to any input value that lies between
    /// two 8bit values after applying the sRGB OETF function, i.e. if it's not a whole 8bit value in "gamma space".
    /// This means that only inputs from texture interpolation and vertex colors should be affected in practice.
    ///
    /// Defaults to true.
    pub dithering: bool,

    /// Perform texture filtering in software?
    ///
    /// This is useful when you want predictable rendering across
    /// different hardware, e.g. for kittest snapshots.
    ///
    /// Default is `false`.
    ///
    /// See also <https://github.com/emilk/egui/issues/5295>.
    pub predictable_texture_filtering: bool,
}

impl RendererOptions {
    /// Set options that produce the most predicatable output.
    ///
    /// Useful for image snapshot tests.
    pub const PREDICTABLE: Self = Self {
        msaa_samples: 1,
        depth_stencil_format: None,
        dithering: false,
        predictable_texture_filtering: true,
    };
}

impl Default for RendererOptions {
    fn default() -> Self {
        Self {
            msaa_samples: 0,
            depth_stencil_format: None,
            dithering: true,
            predictable_texture_filtering: false,
        }
    }
}

/// rustudio: a screen-space texture supplied by the rendered prefix of
/// the current frame. Ordinary paint callbacks run inside a render pass
/// and cannot sample its color attachment. Install in CallbackResources.
pub struct Backdrop {
    pub matches: fn(epaint::TextureId) -> bool,
    pub prepare: fn(
        &wgpu::Device, &mut wgpu::CommandEncoder, &wgpu::Texture,
        &wgpu::BindGroupLayout, &CallbackResources, epaint::TextureId, egui::Rect,
        &mut BackdropUsage,
    ) -> Option<wgpu::BindGroup>,
}

#[derive(Default)]
pub struct BackdropUsage {
    pub count: usize,
    pub area: f32,
}

fn backdrop_rect(job: &epaint::ClippedPrimitive, screen: &ScreenDescriptor, effect: &Backdrop) -> Option<egui::Rect> {
    let Primitive::Mesh(mesh) = &job.primitive else { return None };
    if !(effect.matches)(mesh.texture_id) { return None; }
    let rect = mesh.calc_bounds().intersect(job.clip_rect);
    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO,
        egui::vec2(screen.size_in_pixels[0] as f32, screen.size_in_pixels[1] as f32));
    Some((rect * screen.pixels_per_point).intersect(bounds))
}

/// Renderer for a egui based GUI.
pub struct Renderer {
    pipeline: wgpu::RenderPipeline,

    index_buffer: SlicedBuffer,
    vertex_buffer: SlicedBuffer,

    uniform_buffer: wgpu::Buffer,
    previous_uniform_buffer_content: UniformBuffer,
    /// rustudio: the last `update_buffers` could not stage its vertex or
    /// index data (device lost, out of memory): `render` draws nothing
    /// instead of panicking.
    upload_failed: bool,
    uniform_bind_group: wgpu::BindGroup,
    texture_bind_group_layout: wgpu::BindGroupLayout,

    /// Map of egui texture IDs to textures and their associated bindgroups (texture view +
    /// sampler). The texture may be None if the `TextureId` is just a handle to a user-provided
    /// sampler.
    textures: HashMap<epaint::TextureId, Texture>,
    short_font_atlas: Option<Texture>,
    #[cfg(target_arch = "wasm32")]
    retired_textures: Vec<wgpu::Texture>,
    #[cfg(target_arch = "wasm32")]
    retired_textures_prev: Vec<wgpu::Texture>,
    next_user_texture_id: u64,
    samplers: HashMap<epaint::textures::TextureOptions, wgpu::Sampler>,

    options: RendererOptions,

    /// Storage for resources shared with all invocations of [`CallbackTrait`]'s methods.
    ///
    /// See also [`CallbackTrait`].
    pub callback_resources: CallbackResources,
}

impl Renderer {
    /// Creates a renderer for a egui UI.
    ///
    /// `output_color_format` should preferably be [`wgpu::TextureFormat::Rgba8Unorm`] or
    /// [`wgpu::TextureFormat::Bgra8Unorm`], i.e. in gamma-space.
    pub fn new(
        device: &wgpu::Device,
        output_color_format: wgpu::TextureFormat,
        options: RendererOptions,
    ) -> Self {
        profiling::function_scope!();
        if device.adapter_info().backend == wgpu::Backend::Gl {
            crate::prewarm::set_single_thread_gpu(true);
        }

        let shader = wgpu::ShaderModuleDescriptor {
            label: Some("egui"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(include_str!("egui.wgsl"))),
        };
        let module = {
            profiling::scope!("create_shader_module");
            device.create_shader_module(shader)
        };

        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("egui_uniform_buffer"),
            contents: bytemuck::cast_slice(&[UniformBuffer {
                screen_size_in_points: [0.0, 0.0],
                dithering: u32::from(options.dithering),
                predictable_texture_filtering: u32::from(options.predictable_texture_filtering),
            }]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let uniform_bind_group_layout = {
            profiling::scope!("create_bind_group_layout");
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("egui_uniform_bind_group_layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            core::mem::size_of::<UniformBuffer>() as _
                        ),
                        ty: wgpu::BufferBindingType::Uniform,
                    },
                    count: None,
                }],
            })
        };

        let uniform_bind_group = {
            profiling::scope!("create_bind_group");
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("egui_uniform_bind_group"),
                layout: &uniform_bind_group_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &uniform_buffer,
                        offset: 0,
                        size: None,
                    }),
                }],
            })
        };

        let texture_bind_group_layout = {
            profiling::scope!("create_bind_group_layout");
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("egui_texture_bind_group_layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            })
        };

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("egui_pipeline_layout"),
            bind_group_layouts: &[
                Some(&uniform_bind_group_layout),
                Some(&texture_bind_group_layout),
            ],
            immediate_size: 0,
        });

        let depth_stencil = options
            .depth_stencil_format
            .map(|format| wgpu::DepthStencilState {
                format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            });

        let pipeline = {
            profiling::scope!("create_render_pipeline");
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("egui_pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    entry_point: Some("vs_main"),
                    module: &module,
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: 5 * 4,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        // 0: vec2 position
                        // 1: vec2 texture coordinates
                        // 2: uint color
                        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Uint32],
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default()
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    unclipped_depth: false,
                    conservative: false,
                    cull_mode: None,
                    front_face: wgpu::FrontFace::default(),
                    polygon_mode: wgpu::PolygonMode::default(),
                    strip_index_format: None,
                },
                depth_stencil,
                multisample: wgpu::MultisampleState {
                    alpha_to_coverage_enabled: false,
                    count: options.msaa_samples.max(1),
                    mask: !0,
                },

                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(if output_color_format.is_srgb() {
                        log::warn!("Detected a linear (sRGBA aware) framebuffer {output_color_format:?}. egui prefers Rgba8Unorm or Bgra8Unorm");
                        "fs_main_linear_framebuffer"
                    } else {
                        "fs_main_gamma_framebuffer" // this is what we prefer
                    }),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: output_color_format,
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default()
                }),
                multiview_mask: None,
                cache: None,
            }
        )
        };

        const VERTEX_BUFFER_START_CAPACITY: wgpu::BufferAddress =
            (core::mem::size_of::<Vertex>() * 1024) as _;
        const INDEX_BUFFER_START_CAPACITY: wgpu::BufferAddress =
            (core::mem::size_of::<u32>() * 1024 * 3) as _;

        Self {
            pipeline,
            vertex_buffer: SlicedBuffer {
                buffer: create_vertex_buffer(device, VERTEX_BUFFER_START_CAPACITY),
                slices: Vec::with_capacity(64),
                capacity: VERTEX_BUFFER_START_CAPACITY,
            },
            index_buffer: SlicedBuffer {
                buffer: create_index_buffer(device, INDEX_BUFFER_START_CAPACITY),
                slices: Vec::with_capacity(64),
                capacity: INDEX_BUFFER_START_CAPACITY,
            },
            uniform_buffer,
            // Buffers on wgpu are zero initialized, so this is indeed its current state!
            previous_uniform_buffer_content: UniformBuffer::zeroed(),
            upload_failed: false,
            uniform_bind_group,
            texture_bind_group_layout,
            textures: HashMap::default(),
            short_font_atlas: None,
            #[cfg(target_arch = "wasm32")]
            retired_textures: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            retired_textures_prev: Vec::new(),
            next_user_texture_id: 0,
            samplers: HashMap::default(),
            options,
            callback_resources: CallbackResources::default(),
        }
    }

    /// Executes the egui renderer onto an existing wgpu renderpass.
    ///
    /// Note that the lifetime of `render_pass` is `'static` which requires a call to [`wgpu::RenderPass::forget_lifetime`].
    /// This allows users to pass resources that live outside of the callback resources to the render pass.
    /// The render pass internally keeps all referenced resources alive as long as necessary.
    /// The only consequence of `forget_lifetime` is that any operation on the parent encoder will cause a runtime error
    /// instead of a compile time error.
    ///
    /// # Panic
    /// Always ensure that [`Renderer::update_buffers`] has been called otherwise calling [`Renderer::render`] will panic!
    pub fn render(
        &self,
        render_pass: &mut wgpu::RenderPass<'static>,
        paint_jobs: &[epaint::ClippedPrimitive],
        screen_descriptor: &ScreenDescriptor,
    ) {
        self.render_slice(render_pass, paint_jobs, screen_descriptor, 0, None);
    }

    pub(crate) fn has_backdrops(&self, jobs: &[epaint::ClippedPrimitive]) -> bool {
        self.callback_resources.get::<Backdrop>().is_some_and(|effect| {
            jobs.iter().any(|job| matches!(&job.primitive, Primitive::Mesh(m) if (effect.matches)(m.texture_id)))
        })
    }

    /// Draw to a sampleable target, suspending the pass only at backdrop
    /// meshes. Each resumed slice starts at the next uploaded mesh buffer.
    pub fn render_to_texture(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        pass: wgpu::RenderPassDescriptor<'_>,
        jobs: &[epaint::ClippedPrimitive],
        screen: &ScreenDescriptor,
    ) {
        let Some(effect) = self.callback_resources.get::<Backdrop>() else {
            self.render(&mut encoder.begin_render_pass(&pass).forget_lifetime(), jobs, screen);
            return;
        };
        let mut usage = BackdropUsage::default();
        let mut start = 0;
        let mut offset = 0;
        let mut texture = None;
        let mut colors = pass.color_attachments.to_vec();
        let mut draw = |encoder: &mut wgpu::CommandEncoder, range: Range<usize>, offset, texture: Option<&wgpu::BindGroup>| {
            let desc = wgpu::RenderPassDescriptor { color_attachments: &colors, ..pass.clone() };
            self.render_slice(&mut encoder.begin_render_pass(&desc).forget_lifetime(),
                &jobs[range], screen, offset, texture);
            for color in colors.iter_mut().flatten() {
                color.ops.load = wgpu::LoadOp::Load;
            }
        };
        for (end, job) in jobs.iter().enumerate() {
            let Some(rect) = backdrop_rect(job, screen, effect) else { continue };
            let Primitive::Mesh(mesh) = &job.primitive else { continue };
            draw(encoder, start..end, offset, texture.as_ref());
            offset += jobs[start..end].iter().filter(|j| matches!(j.primitive, Primitive::Mesh(_))).count();
            texture = (effect.prepare)(device, encoder, target, &self.texture_bind_group_layout,
                &self.callback_resources, mesh.texture_id, rect, &mut usage);
            start = end;
            if texture.is_none() {
                start += 1;
                offset += 1;
            }
        }
        draw(encoder, start..jobs.len(), offset, texture.as_ref());
    }

    fn render_slice(
        &self,
        render_pass: &mut wgpu::RenderPass<'static>,
        paint_jobs: &[epaint::ClippedPrimitive],
        screen_descriptor: &ScreenDescriptor,
        mesh_offset: usize,
        backdrop: Option<&wgpu::BindGroup>,
    ) {
        profiling::function_scope!();

        if self.upload_failed {
            return;
        }

        let pixels_per_point = screen_descriptor.pixels_per_point;
        let size_in_pixels = screen_descriptor.size_in_pixels;

        // Whether or not we need to reset the render pass because a paint callback has just
        // run.
        let mut needs_reset = true;

        let mut index_buffer_slices = self.index_buffer.slices[mesh_offset..].iter();
        let mut vertex_buffer_slices = self.vertex_buffer.slices[mesh_offset..].iter();

        for (index, epaint::ClippedPrimitive { clip_rect, primitive }) in paint_jobs.iter().enumerate()
        {
            if needs_reset {
                render_pass.set_viewport(
                    0.0,
                    0.0,
                    size_in_pixels[0] as f32,
                    size_in_pixels[1] as f32,
                    0.0,
                    1.0,
                );
                render_pass.set_pipeline(&self.pipeline);
                render_pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                needs_reset = false;
            }

            {
                let rect = ScissorRect::new(clip_rect, pixels_per_point, size_in_pixels);

                if rect.width == 0 || rect.height == 0 {
                    // Skip rendering zero-sized clip areas.
                    if let Primitive::Mesh(_) = primitive {
                        // If this is a mesh, we need to advance the index and vertex buffer iterators:
                        index_buffer_slices
                            .next()
                            .expect("You must call .update_buffers() before .render()");
                        vertex_buffer_slices
                            .next()
                            .expect("You must call .update_buffers() before .render()");
                    }
                    continue;
                }

                render_pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
            }

            match primitive {
                Primitive::Mesh(mesh) => {
                    let index_buffer_slice = index_buffer_slices
                        .next()
                        .expect("You must call .update_buffers() before .render()");
                    let vertex_buffer_slice = vertex_buffer_slices
                        .next()
                        .expect("You must call .update_buffers() before .render()");

                    if let Some(bind_group) = self.textures.get(&mesh.texture_id).map(|t| &t.bind_group).or_else(|| backdrop.filter(|_| index == 0)) {
                        render_pass.set_bind_group(1, bind_group, &[]);
                        render_pass.set_index_buffer(
                            self.index_buffer.buffer.slice(
                                index_buffer_slice.start as u64..index_buffer_slice.end as u64,
                            ),
                            wgpu::IndexFormat::Uint32,
                        );
                        render_pass.set_vertex_buffer(
                            0,
                            self.vertex_buffer.buffer.slice(
                                vertex_buffer_slice.start as u64..vertex_buffer_slice.end as u64,
                            ),
                        );
                        render_pass.draw_indexed(0..mesh.indices.len() as u32, 0, 0..1);
                    } else {
                        log::warn!("Missing texture: {:?}", mesh.texture_id);
                    }
                }
                Primitive::Callback(callback) => {
                    let Some(cbfn) = callback.callback.downcast_ref::<Callback>() else {
                        // We already warned in the `prepare` callback
                        continue;
                    };

                    let info = PaintCallbackInfo {
                        viewport: callback.rect,
                        clip_rect: *clip_rect,
                        pixels_per_point,
                        screen_size_px: size_in_pixels,
                    };

                    let viewport_px = info.viewport_in_pixels();
                    if viewport_px.width_px > 0 && viewport_px.height_px > 0 {
                        profiling::scope!("callback");

                        needs_reset = true;

                        // We're setting a default viewport for the render pass as a
                        // courtesy for the user, so that they don't have to think about
                        // it in the simple case where they just want to fill the whole
                        // paint area.
                        //
                        // The user still has the possibility of setting their own custom
                        // viewport during the paint callback, effectively overriding this
                        // one.
                        render_pass.set_viewport(
                            viewport_px.left_px as f32,
                            viewport_px.top_px as f32,
                            viewport_px.width_px as f32,
                            viewport_px.height_px as f32,
                            0.0,
                            1.0,
                        );

                        cbfn.0.paint(info, render_pass, &self.callback_resources);
                    }
                }
            }
        }

        render_pass.set_scissor_rect(0, 0, size_in_pixels[0], size_in_pixels[1]);
    }

    /// Should be called before [`Self::render`].
    pub fn update_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        id: epaint::TextureId,
        image_delta: &epaint::ImageDelta,
    ) {
        profiling::function_scope!();
        // (rustudio: RUSTUDIO_ATLAS_TRACE reports slow texture updates)
        #[cfg(not(target_arch = "wasm32"))]
        struct Slow(std::time::Instant, [usize; 2], bool, bool);
        #[cfg(not(target_arch = "wasm32"))]
        impl Drop for Slow {
            fn drop(&mut self) {
                let ms = self.0.elapsed().as_secs_f64() * 1000.0;
                if ms > 2.0 && std::env::var_os("RUSTUDIO_ATLAS_TRACE").is_some() {
                    eprintln!("[egui-tex] {:?} whole {} grown {} took {ms:.1} ms", self.1, self.2, self.3, );
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _slow = Slow(std::time::Instant::now(), image_delta.image.size(), image_delta.pos.is_none(), image_delta.grown.is_some());

        let width = image_delta.image.width() as u32;
        let height = image_delta.image.height() as u32;

        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };

        let data_color32 = match &image_delta.image {
            epaint::ImageData::Color(image) => {
                assert_eq!(
                    width as usize * height as usize,
                    image.pixels.len(),
                    "Mismatch between texture size and texel count"
                );
                Cow::Borrowed(&image.pixels)
            }
        };
        let data_bytes: &[u8] = bytemuck::cast_slice(data_color32.as_slice());

        let queue_write_data_to_texture = |texture: &wgpu::Texture, origin| {
            profiling::scope!("write_texture");
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin,
                    aspect: wgpu::TextureAspect::All,
                },
                data_bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                size,
            );
        };

        // Use same label for all resources associated with this texture id (no point in retyping the type)
        let label_str = format!("egui_texid_{id:?}");
        let label = Some(label_str.as_str());

        // rustudio: a font atlas that only grew taller keeps its old rows on
        // the GPU (copied into the taller texture) and uploads just what
        // changed, instead of the whole atlas from the CPU (an 8192-wide
        // atlas is 32 MB per 1024 rows).
        if let (None, Some(grown)) = (image_delta.pos, image_delta.grown) {
            let old = self.textures.get(&id).and_then(|t| Some((t.texture.as_ref()?, t.options?)));
            if let Some((old, options)) = old.filter(|(old, options)| {
                old.width() == width
                    && old.height() as usize == grown.old_height
                    && grown.old_height <= height as usize
                    && *options == image_delta.options
                    && old.usage().contains(wgpu::TextureUsages::COPY_SRC)
            }) {
                let _ = options;
                let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC;
                // (made and cleared ahead of time when rustudio saw the atlas
                // filling: crate::prewarm)
                let prewarmed = crate::prewarm::take(crate::prewarm::Key {
                    width,
                    height,
                    mip_levels: 1,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage,
                });
                let texture = match prewarmed {
                    Some(t) => t,
                    None => {
                        let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                        let t = device.create_texture(&wgpu::TextureDescriptor {
                            label,
                            size,
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage,
                            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
                        });
                        if let Some(err) = pop_error_scope(oom) {
                            // Free speculative prewarmed atlas textures and retry once.
                            crate::prewarm::drop_except(&[]);
                            let oom_retry = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                            let t_retry = device.create_texture(&wgpu::TextureDescriptor {
                                label,
                                size,
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: wgpu::TextureFormat::Rgba8Unorm,
                                usage,
                                view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
                            });
                            if let Some(err2) = pop_error_scope(oom_retry) {
                                log::error!(
                                    "egui_wgpu: out of GPU memory growing texture {label_str} ({width}x{height}): {err}; retry: {err2}"
                                );
                                return;
                            }
                            t_retry
                        } else {
                            t
                        }
                    }
                };
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label });
                encoder.copy_texture_to_texture(
                    old.as_image_copy(),
                    texture.as_image_copy(),
                    wgpu::Extent3d { width, height: grown.old_height as u32, depth_or_array_layers: 1 },
                );
                // (writes queued before this submit land first; the changed
                // texels written below land after the copy)
                queue.submit([encoder.finish()]);
                let [x, y, w, h] = grown.changed.map(|v| v as u32);
                if w > 0 && h > 0 {
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x, y, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        data_bytes,
                        wgpu::TexelCopyBufferLayout {
                            offset: 4 * (y as u64 * width as u64 + x as u64),
                            bytes_per_row: Some(4 * width),
                            rows_per_image: Some(h),
                        },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                }
                let sampler = self
                    .samplers
                    .entry(image_delta.options)
                    .or_insert_with(|| create_sampler(image_delta.options, device));
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label,
                    layout: &self.texture_bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(
                                &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(sampler),
                        },
                    ],
                });
                let old = self.textures.insert(
                    id,
                    Texture {
                        texture: Some(texture),
                        bind_group,
                        options: Some(image_delta.options),
                    },
                );
                #[cfg(target_arch = "wasm32")]
                {
                    // On BrowserWebGpu, Texture::drop is a no-op and mobile
                    // browsers have tight Jetsam caps: defer destroy by 1 frame
                    // so the GPU copy submitted above finishes cleanly before
                    // WebKit tears down the source texture.
                    if let Some(old_tex) = old.and_then(|t| t.texture) {
                        self.retired_textures.push(old_tex);
                    }
                    if let Some(prev_tex) = self.short_font_atlas.take().and_then(|t| t.texture) {
                        self.retired_textures.push(prev_tex);
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    // (the shorter atlas is freed on another thread; this frame's
                    // earlier passes using it are submitted, and wgpu waits for them)
                    if id == epaint::TextureId::default() && !cfg!(target_os = "ios") {
                        // A font reset returns to the smaller atlas. Retain one
                        // allocation so that full replacement can reuse it.
                        let previous = std::mem::replace(&mut self.short_font_atlas, old);
                        if previous.is_some() {
                            crate::prewarm::drop_gpu_later(previous);
                        }
                    } else {
                        let shorter = old.as_ref().and_then(|t| t.texture.clone()).into_iter().collect();
                        crate::prewarm::destroy_later(shorter, old);
                    }
                }
                return;
            }
        }

        // Font resets with the same dimensions can keep the allocation and
        // bind group. The full write still clears glyphs from the old atlas.
        if id == epaint::TextureId::default() && image_delta.pos.is_none() && image_delta.grown.is_none()
            && let Some(entry) = self.textures.get(&id)
            && entry.options == Some(image_delta.options)
            && let Some(texture) = entry.texture.as_ref().filter(|texture| texture.size() == size)
        {
            queue_write_data_to_texture(texture, wgpu::Origin3d::ZERO);
            return;
        }

        if id == epaint::TextureId::default() && image_delta.pos.is_none() && image_delta.grown.is_none()
            && self.short_font_atlas.as_ref().is_some_and(|entry| {
                entry.options == Some(image_delta.options)
                    && entry.texture.as_ref().is_some_and(|texture| texture.size() == size)
            })
        {
            let entry = self.short_font_atlas.take().expect("matching font atlas");
            queue_write_data_to_texture(entry.texture.as_ref().expect("font texture"), wgpu::Origin3d::ZERO);
            if let Some(old) = self.textures.insert(id, entry) {
                #[cfg(target_arch = "wasm32")]
                if let Some(old_tex) = old.texture {
                    self.retired_textures.push(old_tex);
                }
                #[cfg(not(target_arch = "wasm32"))]
                crate::prewarm::drop_gpu_later(old);
            }
            return;
        }

        let (texture, origin, bind_group) = if let Some(pos) = image_delta.pos {
            // update the existing texture
            let Some(Texture {
                texture: Some(texture),
                bind_group,
                options: Some(options),
            }) = self.textures.remove(&id)
            else {
                log::warn!("egui-wgpu: skipping partial update for unallocated texture {id:?}");
                return;
            };
            let origin = wgpu::Origin3d {
                x: pos[0] as u32,
                y: pos[1] as u32,
                z: 0,
            };

            (
                texture,
                origin,
                // If the TextureOptions are the same as the previous ones, we can reuse the bind group. Otherwise we
                // have to recreate it.
                if image_delta.options == options {
                    Some(bind_group)
                } else {
                    None
                },
            )
        } else {
            // allocate a new texture
            let (texture, upload_data, upload_w, upload_h) = {
                profiling::scope!("create_texture");
                let usage = wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC;
                let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                let t = device.create_texture(&wgpu::TextureDescriptor {
                    label,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    // (COPY_SRC: rustudio keeps a grown font atlas's rows on the GPU)
                    usage,
                    view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
                });
                if let Some(err) = pop_error_scope(oom) {
                    // Instead of dropping a managed image completely (which would
                    // blank out particles, beams, trails, and GUI images),
                    // downsample in-place to <= 64x64 (~16 KiB) and retry.
                    // Never downsample the font atlas (TextureId::default()) whose
                    // glyph UVs rely on exact pixel coordinates.
                    if id != epaint::TextureId::default() && (width > 64 || height > 64) {
                        let (dw, dh, down) = downsample_rgba8_to_max(data_bytes, width, height, 64);
                        let small_size = wgpu::Extent3d {
                            width: dw,
                            height: dh,
                            depth_or_array_layers: 1,
                        };
                        let oom2 = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                        let t2 = device.create_texture(&wgpu::TextureDescriptor {
                            label,
                            size: small_size,
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage,
                            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
                        });
                        if let Some(err2) = pop_error_scope(oom2) {
                            log::error!(
                                "egui_wgpu: out of GPU memory allocating texture {label_str} ({width}x{height} -> {dw}x{dh}): {err2}"
                            );
                            return;
                        }
                        log::warn!(
                            "egui_wgpu: GPU memory tight for {label_str} ({width}x{height}); uploaded downscaled {dw}x{dh}"
                        );
                        (t2, Some(down), dw, dh)
                    } else {
                        log::error!(
                            "egui_wgpu: out of GPU memory allocating texture {label_str} ({width}x{height}): {err}"
                        );
                        return;
                    }
                } else {
                    (t, None, width, height)
                }
            };
            if let Some(down) = upload_data {
                let small_size = wgpu::Extent3d {
                    width: upload_w,
                    height: upload_h,
                    depth_or_array_layers: 1,
                };
                let bind_group = {
                    let sampler = self
                        .samplers
                        .entry(image_delta.options)
                        .or_insert_with(|| create_sampler(image_delta.options, device));
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label,
                        layout: &self.texture_bind_group_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(
                                    &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                                ),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(sampler),
                            },
                        ],
                    })
                };
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &down,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * upload_w),
                        rows_per_image: Some(upload_h),
                    },
                    small_size,
                );
                let replaced = self.textures.insert(
                    id,
                    Texture {
                        texture: Some(texture),
                        bind_group,
                        options: Some(image_delta.options),
                    },
                );
                #[cfg(target_arch = "wasm32")]
                if let Some(old_tex) = replaced.and_then(|t| t.texture) {
                    self.retired_textures.push(old_tex);
                }
                #[cfg(not(target_arch = "wasm32"))]
                let _ = replaced;
                return;
            }
            let origin = wgpu::Origin3d::ZERO;
            (texture, origin, None)
        };

        let bind_group = bind_group.unwrap_or_else(|| {
            let sampler = self
                .samplers
                .entry(image_delta.options)
                .or_insert_with(|| create_sampler(image_delta.options, device));
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label,
                layout: &self.texture_bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(
                            &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        });

        if origin.x + width <= texture.width() && origin.y + height <= texture.height() {
            queue_write_data_to_texture(&texture, origin);
        } else {
            log::warn!(
                "egui_wgpu: skipping out-of-bounds partial write to {id:?} ({}+{}x{}+{} > {}x{})",
                origin.x,
                width,
                origin.y,
                height,
                texture.width(),
                texture.height()
            );
        }

        // A full update must (re)create the texture at exactly the delta's size,
        // or glyph UVs (normalized by the CPU atlas size) will sample the wrong rows.
        debug_assert!(
            image_delta.pos.is_some() || [texture.width(), texture.height()] == [width, height],
            "egui texture {id:?}: GPU texture is {}x{} but full delta is {width}x{height}",
            texture.width(),
            texture.height(),
        );

        let replaced = self.textures.insert(
            id,
            Texture {
                texture: Some(texture),
                bind_group,
                options: Some(image_delta.options),
            },
        );
        #[cfg(target_arch = "wasm32")]
        if let Some(old_tex) = replaced.and_then(|t| t.texture) {
            self.retired_textures.push(old_tex);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = replaced;
    }

    pub fn free_texture(&mut self, id: &epaint::TextureId) {
        if let Some(texture) = self.textures.remove(id).and_then(|t| t.texture) {
            texture.destroy();
        }
    }

    /// Get the WGPU texture and bind group associated to a texture that has been allocated by egui.
    ///
    /// This could be used by custom paint hooks to render images that have been added through
    /// [`epaint::Context::load_texture`](https://docs.rs/egui/latest/egui/struct.Context.html#method.load_texture).
    pub fn texture(&self, id: &epaint::TextureId) -> Option<&Texture> {
        self.textures.get(id)
    }

    /// Registers a [`wgpu::Texture`] with a [`epaint::TextureId`].
    ///
    /// This enables the application to reference the texture inside an image ui element.
    /// This effectively enables off-screen rendering inside the egui UI. Texture must have
    /// the texture format [`wgpu::TextureFormat::Rgba8Unorm`].
    pub fn register_native_texture(
        &mut self,
        device: &wgpu::Device,
        texture: &wgpu::TextureView,
        texture_filter: wgpu::FilterMode,
    ) -> epaint::TextureId {
        self.register_native_texture_with_sampler_options(
            device,
            texture,
            wgpu::SamplerDescriptor {
                label: Some(format!("egui_user_image_{}", self.next_user_texture_id).as_str()),
                mag_filter: texture_filter,
                min_filter: texture_filter,
                ..Default::default()
            },
        )
    }

    /// Registers a [`wgpu::Texture`] with an existing [`epaint::TextureId`].
    ///
    /// This enables applications to reuse [`epaint::TextureId`]s.
    pub fn update_egui_texture_from_wgpu_texture(
        &mut self,
        device: &wgpu::Device,
        texture: &wgpu::TextureView,
        texture_filter: wgpu::FilterMode,
        id: epaint::TextureId,
    ) {
        self.update_egui_texture_from_wgpu_texture_with_sampler_options(
            device,
            texture,
            wgpu::SamplerDescriptor {
                label: Some(format!("egui_user_image_{}", self.next_user_texture_id).as_str()),
                mag_filter: texture_filter,
                min_filter: texture_filter,
                ..Default::default()
            },
            id,
        );
    }

    /// Registers a [`wgpu::Texture`] with a [`epaint::TextureId`] while also accepting custom
    /// [`wgpu::SamplerDescriptor`] options.
    ///
    /// This allows applications to specify individual minification/magnification filters as well as
    /// custom mipmap and tiling options.
    ///
    /// The texture must have the format [`wgpu::TextureFormat::Rgba8Unorm`].
    /// Any compare function supplied in the [`wgpu::SamplerDescriptor`] will be ignored.
    #[expect(clippy::needless_pass_by_value)] // false positive
    pub fn register_native_texture_with_sampler_options(
        &mut self,
        device: &wgpu::Device,
        texture: &wgpu::TextureView,
        sampler_descriptor: wgpu::SamplerDescriptor<'_>,
    ) -> epaint::TextureId {
        profiling::function_scope!();

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            compare: None,
            ..sampler_descriptor
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(format!("egui_user_image_{}", self.next_user_texture_id).as_str()),
            layout: &self.texture_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(texture),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let id = epaint::TextureId::User(self.next_user_texture_id);
        self.textures.insert(
            id,
            Texture {
                texture: None,
                bind_group,
                options: None,
            },
        );
        self.next_user_texture_id += 1;

        id
    }

    /// Registers a [`wgpu::Texture`] with an existing [`epaint::TextureId`] while also accepting custom
    /// [`wgpu::SamplerDescriptor`] options.
    ///
    /// This allows applications to reuse [`epaint::TextureId`]s created with custom sampler options.
    #[expect(clippy::needless_pass_by_value)] // false positive
    pub fn update_egui_texture_from_wgpu_texture_with_sampler_options(
        &mut self,
        device: &wgpu::Device,
        texture: &wgpu::TextureView,
        sampler_descriptor: wgpu::SamplerDescriptor<'_>,
        id: epaint::TextureId,
    ) {
        profiling::function_scope!();

        let Texture {
            bind_group: user_texture_binding,
            ..
        } = self
            .textures
            .get_mut(&id)
            .expect("Tried to update a texture that has not been allocated yet.");

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            compare: None,
            ..sampler_descriptor
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(format!("egui_user_image_{}", self.next_user_texture_id).as_str()),
            layout: &self.texture_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(texture),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        *user_texture_binding = bind_group;
    }

    /// Uploads the uniform, vertex and index data used by the renderer.
    /// Should be called before [`Self::render`].
    ///
    /// Returns all user-defined command buffers gathered from [`CallbackTrait::prepare`] & [`CallbackTrait::finish_prepare`] callbacks.
    pub fn update_buffers(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        paint_jobs: &[epaint::ClippedPrimitive],
        screen_descriptor: &ScreenDescriptor,
    ) -> Vec<wgpu::CommandBuffer> {
        profiling::function_scope!();
        #[cfg(target_arch = "wasm32")]
        {
            // Destroy textures retired in the *previous* frame (not this frame's
            // `update_texture` calls, whose GPU copy commands have not executed yet).
            for tex in self.retired_textures_prev.drain(..) {
                tex.destroy();
            }
            std::mem::swap(&mut self.retired_textures_prev, &mut self.retired_textures);
        }
        let was_failing = self.upload_failed;
        self.upload_failed = false;

        let screen_size_in_points = screen_descriptor.screen_size_in_points();

        let uniform_buffer_content = UniformBuffer {
            screen_size_in_points,
            dithering: u32::from(self.options.dithering),
            predictable_texture_filtering: u32::from(self.options.predictable_texture_filtering),
        };
        if uniform_buffer_content != self.previous_uniform_buffer_content {
            profiling::scope!("update uniforms");
            queue.write_buffer(
                &self.uniform_buffer,
                0,
                bytemuck::cast_slice(&[uniform_buffer_content]),
            );
            self.previous_uniform_buffer_content = uniform_buffer_content;
        }

        // Determine how many vertices & indices need to be rendered, and gather prepare callbacks
        let mut callbacks = Vec::new();
        let (vertex_count, index_count) = {
            profiling::scope!("count_vertices_indices");
            paint_jobs.iter().fold((0, 0), |acc, clipped_primitive| {
                match &clipped_primitive.primitive {
                    Primitive::Mesh(mesh) => {
                        (acc.0 + mesh.vertices.len(), acc.1 + mesh.indices.len())
                    }
                    Primitive::Callback(callback) => {
                        if let Some(c) = callback.callback.downcast_ref::<Callback>() {
                            callbacks.push(c.0.as_ref());
                        } else {
                            log::warn!("Unknown paint callback: expected `egui_wgpu::Callback`");
                        }
                        acc
                    }
                }
            })
        };

        if index_count > 0 {
            profiling::scope!("indices", index_count.to_string().as_str());

            self.index_buffer.slices.clear();

            let required_index_buffer_size = (core::mem::size_of::<u32>() * index_count) as u64;
            if self.index_buffer.capacity < required_index_buffer_size {
                // Resize index buffer if needed; guard against OOM so a failed
                // resize never replaces a valid buffer with an invalid one.
                let doubled = (self.index_buffer.capacity * 2).at_least(required_index_buffer_size);
                let exact = required_index_buffer_size.next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
                let resized = try_create_buffer(device, doubled, create_index_buffer)
                    .or_else(|| (exact < doubled).then(|| try_create_buffer(device, exact, create_index_buffer)).flatten());
                if let Some((cap, buf)) = resized {
                    self.index_buffer.capacity = cap;
                    let old = std::mem::replace(&mut self.index_buffer.buffer, buf);
                    #[cfg(target_arch = "wasm32")]
                    old.destroy();
                    #[cfg(not(target_arch = "wasm32"))]
                    drop(old);
                } else {
                    if !was_failing {
                        log::error!(
                            "egui_wgpu: out of GPU memory growing index buffer to {exact} bytes"
                        );
                    }
                    self.upload_failed = true;
                    self.index_buffer.slices.clear();
                    self.vertex_buffer.slices.clear();
                    return Vec::new();
                }
            }

            let index_buffer_staging = queue.write_buffer_with(
                &self.index_buffer.buffer,
                0,
                #[expect(clippy::unwrap_used)] // Checked above
                NonZeroU64::new(required_index_buffer_size).unwrap(),
            );

            let Some(mut index_buffer_staging) = index_buffer_staging else {
                // rustudio: wgpu refuses the staging buffer when the device
                // is lost or out of memory. Skip this frame's egui draw
                // (logged once per failure run) rather than panic; the
                // device-lost callback reports why.
                if !was_failing {
                    log::error!(
                        "Failed to create staging buffer for index data. Index count: {index_count}. Required index buffer size: {required_index_buffer_size}. Actual size {} and capacity: {} (bytes)",
                    self.index_buffer.buffer.size(),
                    self.index_buffer.capacity
                    );
                }
                self.upload_failed = true;
                self.index_buffer.slices.clear();
                self.vertex_buffer.slices.clear();
                return Vec::new();
            };

            let mut index_offset = 0;
            for epaint::ClippedPrimitive { primitive, .. } in paint_jobs {
                match primitive {
                    Primitive::Mesh(mesh) => {
                        let size = mesh.indices.len() * core::mem::size_of::<u32>();
                        let slice = index_offset..(size + index_offset);
                        index_buffer_staging
                            .slice(slice.clone())
                            .copy_from_slice(bytemuck::cast_slice(&mesh.indices));
                        self.index_buffer.slices.push(slice);
                        index_offset += size;
                    }
                    Primitive::Callback(_) => {}
                }
            }
        }
        if vertex_count > 0 {
            profiling::scope!("vertices", vertex_count.to_string().as_str());

            self.vertex_buffer.slices.clear();

            let required_vertex_buffer_size =
                (core::mem::size_of::<Vertex>() * vertex_count) as u64;
            if self.vertex_buffer.capacity < required_vertex_buffer_size {
                // Resize vertex buffer if needed; guard against OOM so a failed
                // resize never replaces a valid buffer with an invalid one.
                let doubled = (self.vertex_buffer.capacity * 2).at_least(required_vertex_buffer_size);
                let exact = required_vertex_buffer_size.next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
                let resized = try_create_buffer(device, doubled, create_vertex_buffer)
                    .or_else(|| (exact < doubled).then(|| try_create_buffer(device, exact, create_vertex_buffer)).flatten());
                if let Some((cap, buf)) = resized {
                    self.vertex_buffer.capacity = cap;
                    let old = std::mem::replace(&mut self.vertex_buffer.buffer, buf);
                    #[cfg(target_arch = "wasm32")]
                    old.destroy();
                    #[cfg(not(target_arch = "wasm32"))]
                    drop(old);
                } else {
                    if !was_failing {
                        log::error!(
                            "egui_wgpu: out of GPU memory growing vertex buffer to {exact} bytes"
                        );
                    }
                    self.upload_failed = true;
                    self.index_buffer.slices.clear();
                    self.vertex_buffer.slices.clear();
                    return Vec::new();
                }
            }

            let vertex_buffer_staging = queue.write_buffer_with(
                &self.vertex_buffer.buffer,
                0,
                #[expect(clippy::unwrap_used)] // Checked above
                NonZeroU64::new(required_vertex_buffer_size).unwrap(),
            );

            let Some(mut vertex_buffer_staging) = vertex_buffer_staging else {
                // rustudio: wgpu refuses the staging buffer when the device
                // is lost or out of memory. Skip this frame's egui draw
                // (logged once per failure run) rather than panic; the
                // device-lost callback reports why.
                if !was_failing {
                    log::error!(
                        "Failed to create staging buffer for vertex data. Vertex count: {vertex_count}. Required vertex buffer size: {required_vertex_buffer_size}. Actual size {} and capacity: {} (bytes)",
                    self.vertex_buffer.buffer.size(),
                    self.vertex_buffer.capacity
                    );
                }
                self.upload_failed = true;
                self.index_buffer.slices.clear();
                self.vertex_buffer.slices.clear();
                return Vec::new();
            };

            let mut vertex_offset = 0;
            let effect = self.callback_resources.get::<Backdrop>();
            for job in paint_jobs {
                match &job.primitive {
                    Primitive::Mesh(mesh) => {
                        let size = mesh.vertices.len() * core::mem::size_of::<Vertex>();
                        let slice = vertex_offset..(size + vertex_offset);
                        let mut vertices = Cow::Borrowed(mesh.vertices.as_slice());
                        if let Some(rect) = effect.and_then(|e| backdrop_rect(job, screen_descriptor, e))
                            && rect.is_positive()
                        {
                            // Derive UVs after all transforms (including rotated clips).
                            for v in vertices.to_mut() {
                                v.uv = ((v.pos * screen_descriptor.pixels_per_point - rect.min) / rect.size()).to_pos2();
                            }
                        }
                        vertex_buffer_staging.slice(slice.clone()).copy_from_slice(bytemuck::cast_slice(&vertices));
                        self.vertex_buffer.slices.push(slice);
                        vertex_offset += size;
                    }
                    Primitive::Callback(_) => {}
                }
            }
        }

        let mut user_cmd_bufs = Vec::new();
        {
            profiling::scope!("prepare callbacks");
            let tex_lookup = TextureLookup {
                textures: &self.textures,
                layout: &self.texture_bind_group_layout,
            };
            for callback in &callbacks {
                user_cmd_bufs.extend(callback.prepare_with_textures(
                    device,
                    queue,
                    screen_descriptor,
                    encoder,
                    &mut self.callback_resources,
                    &tex_lookup,
                ));
            }
        }
        {
            profiling::scope!("finish prepare callbacks");
            for callback in &callbacks {
                user_cmd_bufs.extend(callback.finish_prepare(
                    device,
                    queue,
                    encoder,
                    &mut self.callback_resources,
                ));
            }
        }

        user_cmd_bufs
    }
}

fn create_sampler(
    options: epaint::textures::TextureOptions,
    device: &wgpu::Device,
) -> wgpu::Sampler {
    let mag_filter = match options.magnification {
        epaint::textures::TextureFilter::Nearest => wgpu::FilterMode::Nearest,
        epaint::textures::TextureFilter::Linear => wgpu::FilterMode::Linear,
    };
    let min_filter = match options.minification {
        epaint::textures::TextureFilter::Nearest => wgpu::FilterMode::Nearest,
        epaint::textures::TextureFilter::Linear => wgpu::FilterMode::Linear,
    };
    let address_mode = match options.wrap_mode {
        epaint::textures::TextureWrapMode::ClampToEdge => wgpu::AddressMode::ClampToEdge,
        epaint::textures::TextureWrapMode::Repeat => wgpu::AddressMode::Repeat,
        epaint::textures::TextureWrapMode::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
    };
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some(&format!(
            "egui sampler (mag: {mag_filter:?}, min {min_filter:?})"
        )),
        mag_filter,
        min_filter,
        address_mode_u: address_mode,
        address_mode_v: address_mode,
        ..Default::default()
    })
}

fn create_vertex_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    profiling::function_scope!();
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("egui_vertex_buffer"),
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        size,
        mapped_at_creation: false,
    })
}

fn create_index_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    profiling::function_scope!();
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("egui_index_buffer"),
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        size,
        mapped_at_creation: false,
    })
}

/// A Rect in physical pixel space, used for setting clipping rectangles.
struct ScissorRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl ScissorRect {
    fn new(clip_rect: &epaint::Rect, pixels_per_point: f32, target_size: [u32; 2]) -> Self {
        // Transform clip rect to physical pixels:
        let clip_min_x = pixels_per_point * clip_rect.min.x;
        let clip_min_y = pixels_per_point * clip_rect.min.y;
        let clip_max_x = pixels_per_point * clip_rect.max.x;
        let clip_max_y = pixels_per_point * clip_rect.max.y;

        // Round to integer:
        let clip_min_x = clip_min_x.round() as u32;
        let clip_min_y = clip_min_y.round() as u32;
        let clip_max_x = clip_max_x.round() as u32;
        let clip_max_y = clip_max_y.round() as u32;

        // Clamp:
        let clip_min_x = clip_min_x.clamp(0, target_size[0]);
        let clip_min_y = clip_min_y.clamp(0, target_size[1]);
        let clip_max_x = clip_max_x.clamp(clip_min_x, target_size[0]);
        let clip_max_y = clip_max_y.clamp(clip_min_y, target_size[1]);

        Self {
            x: clip_min_x,
            y: clip_min_y,
            width: clip_max_x - clip_min_x,
            height: clip_max_y - clip_min_y,
        }
    }
}

/// Synchronously poll a `wgpu::ErrorScopeGuard::pop()` future on native backends.
///
/// On `wasm32`, `WebGL2` (`wgpu-core`) resolves on the first poll, while
/// `BrowserWebGpu`'s `GPUDevice.popErrorScope()` returns an async JS Promise
/// that cannot resolve while the main thread blocks — so poll once and return
/// `None` if pending instead of spinning forever.
fn pop_error_scope(scope: wgpu::ErrorScopeGuard) -> Option<wgpu::Error> {
    let mut fut = std::pin::pin!(scope.pop());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    #[cfg(target_arch = "wasm32")]
    {
        match std::future::Future::poll(fut.as_mut(), &mut cx) {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => None,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        loop {
            if let std::task::Poll::Ready(v) = std::future::Future::poll(fut.as_mut(), &mut cx) {
                return v;
            }
            std::thread::yield_now();
        }
    }
}

fn try_create_buffer(
    device: &wgpu::Device,
    size: u64,
    make: fn(&wgpu::Device, u64) -> wgpu::Buffer,
) -> Option<(u64, wgpu::Buffer)> {
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let buf = make(device, size);
    pop_error_scope(oom).is_none().then_some((size, buf))
}

/// Box-filter downscale RGBA8 pixels by powers of two until both dimensions fit
/// within `max_dim`, used as an OOM fallback so textures keep drawing.
fn downsample_rgba8_to_max(data: &[u8], width: u32, height: u32, max_dim: u32) -> (u32, u32, Vec<u8>) {
    let (mut cw, mut ch) = (width.max(1), height.max(1));
    if data.len() != (cw as usize).saturating_mul(ch as usize).saturating_mul(4) {
        return (cw, ch, data.to_vec());
    }
    let mut cur = data.to_vec();
    while (cw > max_dim || ch > max_dim) && (cw > 1 || ch > 1) {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                let mut acc = [0u32; 4];
                for dy in 0..2 {
                    let sy = (y * 2 + dy).min(ch - 1);
                    for dx in 0..2 {
                        let sx = (x * 2 + dx).min(cw - 1);
                        let o = ((sy * cw + sx) * 4) as usize;
                        for c in 0..4 {
                            acc[c] += cur[o + c] as u32;
                        }
                    }
                }
                let o = ((y * nw + x) * 4) as usize;
                for c in 0..4 {
                    next[o + c] = ((acc[c] + 2) / 4) as u8;
                }
            }
        }
        (cw, ch, cur) = (nw, nh, next);
    }
    (cw, ch, cur)
}

// Look at the feature flag for an explanation.
#[cfg(not(all(
    target_arch = "wasm32",
    not(feature = "fragile-send-sync-non-atomic-wasm"),
)))]
#[test]
fn renderer_impl_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Renderer>();
}

#[test]
fn downsample_rgba8_to_max_reduces_large_textures() {
    let data = vec![180u8; 256 * 128 * 4];
    let (w, h, out) = downsample_rgba8_to_max(&data, 256, 128, 64);
    assert_eq!((w, h), (64, 32));
    assert_eq!(out.len(), 64 * 32 * 4);
    assert!(out.iter().all(|&b| b == 180));
}
