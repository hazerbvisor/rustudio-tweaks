#![expect(clippy::missing_errors_doc)]
#![expect(clippy::undocumented_unsafe_blocks)]
#![expect(clippy::unwrap_used)] // TODO(emilk): avoid unwraps
#![expect(unsafe_code)]

use crate::{RenderState, SurfaceConfig, SurfaceErrorAction, WgpuConfiguration, renderer};
use crate::{
    RendererOptions,
    capture::{CaptureReceiver, CaptureSender, CaptureState, capture_channel},
};
use core::num::NonZeroU32;
use egui::{Context, Event, UserData, ViewportId, ViewportIdMap, ViewportIdSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// rustudio: whether the root window surface actually configured Mailbox
// (false when the surface lacked Mailbox and fell back to Fifo, e.g. Metal
// or OpenGL, so native_loop.rs doesn't double-pace Fifo with a software timer).
static ROOT_SURFACE_MAILBOX: AtomicBool = AtomicBool::new(false);

/// rustudio: returns whether the root window's configured surface is actually
/// presenting in `PresentMode::Mailbox` (as opposed to falling back to `Fifo`).
pub fn root_surface_uses_mailbox() -> bool {
    ROOT_SURFACE_MAILBOX.load(Ordering::Relaxed)
}

#[cfg(target_os = "windows")]
fn is_windows_software_adapter(info: &wgpu::AdapterInfo) -> bool {
    let lower = info.name.to_ascii_lowercase();
    info.device_type == wgpu::DeviceType::Cpu
        || lower.contains("microsoft basic render driver")
        || lower.contains("gdi generic")
        || lower.contains("llvmpipe")
        || lower.contains("lavapipe")
        || lower.contains("swiftshader")
        || lower.contains("softpipe")
}

struct SurfaceState {
    surface: wgpu::Surface<'static>,
    alpha_mode: wgpu::CompositeAlphaMode,
    // rustudio: the surface's present modes, so a Mailbox request falls back
    // to Fifo where the surface has no mailbox (wgpu refuses a mode the
    // surface doesn't list unless it is one of the Auto modes).
    present_modes: Vec<wgpu::PresentMode>,
    is_root: bool,
    width: u32,
    height: u32,
    resizing: bool,
    needs_reconfigure: bool,
    needs_recreate: bool,
    painted_frames: u32,
}

/// Everything you need to paint egui with [`wgpu`] on [`winit`].
///
/// Alternatively you can use [`crate::Renderer`] directly.
///
/// NOTE: all egui viewports share the same painter.
pub struct Painter {
    context: Context,
    config: WgpuConfiguration,
    options: RendererOptions,
    support_transparent_backbuffer: bool,
    screen_capture_state: Option<CaptureState>,

    instance: wgpu::Instance,
    render_state: Option<RenderState>,

    // Per viewport/window:
    depth_texture_view: ViewportIdMap<wgpu::TextureView>,
    msaa_texture_view: ViewportIdMap<wgpu::TextureView>,
    surfaces: ViewportIdMap<SurfaceState>,
    capture_tx: CaptureSender,
    capture_rx: CaptureReceiver,
}

impl Painter {
    /// Manages [`wgpu`] state, including surface state, required to render egui.
    ///
    /// Only the [`wgpu::Instance`] is initialized here. Device selection and the initialization
    /// of render + surface state is deferred until the painter is given its first window target
    /// via [`set_window()`](Self::set_window). (Ensuring that a device that's compatible with the
    /// native window is chosen)
    ///
    /// Before calling [`paint_and_update_textures()`](Self::paint_and_update_textures) a
    /// [`wgpu::Surface`] must be initialized (and corresponding render state) by calling
    /// [`set_window()`](Self::set_window) once you have
    /// a [`winit::window::Window`] with a valid `.raw_window_handle()`
    /// associated.
    pub async fn new(
        context: Context,
        config: WgpuConfiguration,
        support_transparent_backbuffer: bool,
        options: RendererOptions,
    ) -> Self {
        let (capture_tx, capture_rx) = capture_channel();
        let instance = config.wgpu_setup.new_instance().await;

        Self {
            context,
            config,
            options,
            support_transparent_backbuffer,
            screen_capture_state: None,

            instance,
            render_state: None,

            depth_texture_view: Default::default(),
            surfaces: Default::default(),
            msaa_texture_view: Default::default(),

            capture_tx,
            capture_rx,
        }
    }

    /// Get the [`RenderState`].
    ///
    /// Will return [`None`] if the render state has not been initialized yet.
    pub fn render_state(&self) -> Option<RenderState> {
        self.render_state.clone()
    }

    fn configure_surface(
        surface_state: &mut SurfaceState,
        render_state: &RenderState,
        config: &SurfaceConfig,
    ) -> bool {
        profiling::function_scope!();

        let SurfaceConfig {
            present_mode,
            desired_maximum_frame_latency,
        } = *config;

        // Transaction presentation can hold a drawable during AppKit live resize. Keep the
        // configured low-latency path normally, but use three Metal drawables while resizing.
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        let desired_maximum_frame_latency = if surface_state.resizing {
            Some(desired_maximum_frame_latency.unwrap_or(2).max(2))
        } else {
            desired_maximum_frame_latency
        };

        let width = surface_state.width;
        let height = surface_state.height;
        // rustudio: Mailbox where the surface offers it, otherwise Fifo.
        // Secondary OS viewports (multi-window Server & Clients) prefer
        // non-blocking Mailbox/Immediate so they never serialize VSync waits
        // against the root window on the event-loop thread.
        let present_mode = if !surface_state.is_root {
            if surface_state.present_modes.contains(&wgpu::PresentMode::Mailbox) {
                wgpu::PresentMode::Mailbox
            } else if surface_state.present_modes.contains(&wgpu::PresentMode::Immediate) {
                wgpu::PresentMode::Immediate
            } else {
                present_mode
            }
        } else if present_mode == wgpu::PresentMode::Mailbox
            && !surface_state.present_modes.contains(&wgpu::PresentMode::Mailbox)
        {
            if surface_state.present_modes.contains(&wgpu::PresentMode::FifoRelaxed) {
                wgpu::PresentMode::FifoRelaxed
            } else {
                wgpu::PresentMode::Fifo
            }
        } else {
            present_mode
        };
        if surface_state.is_root {
            ROOT_SURFACE_MAILBOX.store(
                present_mode == wgpu::PresentMode::Mailbox,
                Ordering::Relaxed,
            );
        }
        static SHOWN: std::sync::Once = std::sync::Once::new();
        SHOWN.call_once(|| {
            eprintln!(
                "rustudio: present mode {present_mode:?} (surface offers {:?})",
                surface_state.present_modes
            );
        });

        let mut surf_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: render_state.target_format,
            present_mode,
            alpha_mode: surface_state.alpha_mode,
            view_formats: vec![render_state.target_format],
            ..match surface_state
                .surface
                .get_default_config(&render_state.adapter, width, height)
            {
                Some(cfg) => cfg,
                None => {
                    log::warn!("The surface isn't supported by this adapter; scheduling recreate");
                    surface_state.needs_recreate = true;
                    return false;
                }
            }
        };

        if let Some(desired_maximum_frame_latency) = desired_maximum_frame_latency {
            surf_config.desired_maximum_frame_latency = desired_maximum_frame_latency;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let val_scope = render_state
                .device
                .push_error_scope(wgpu::ErrorFilter::Validation);
            let oom_scope = render_state
                .device
                .push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let int_scope = render_state
                .device
                .push_error_scope(wgpu::ErrorFilter::Internal);
            surface_state
                .surface
                .configure(&render_state.device, &surf_config);
            let int_err = pop_error_scope_sync(int_scope);
            let oom_err = pop_error_scope_sync(oom_scope);
            let val_err = pop_error_scope_sync(val_scope);
            if let Some(err) = int_err.or(oom_err).or(val_err) {
                log::warn!("Surface::configure failed ({err}); scheduling surface recreate");
                surface_state.needs_recreate = true;
                return false;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            surface_state
                .surface
                .configure(&render_state.device, &surf_config);
        }
        surface_state.painted_frames = 0;
        true
    }

    /// Drop the existing [`wgpu::Surface`] for `viewport_id` and create a fresh one for the
    /// given window via [`wgpu::Instance::create_surface`], then configure it.
    ///
    /// Used to recover from [`wgpu::CurrentSurfaceTexture::Lost`], where reconfiguring the
    /// existing surface object cannot recover.
    fn recreate_surface(
        &mut self,
        viewport_id: ViewportId,
        window: &Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::function_scope!();

        let Some(mut old_state) = self.surfaces.remove(&viewport_id) else {
            return Ok(());
        };

        let surface = match self.instance.create_surface(Arc::clone(window)) {
            Ok(surface) => surface,
            Err(err) => {
                // Keep the surface entry registered with `needs_recreate = true`
                // so a transient failure (e.g. Android ANativeWindow swap during
                // resume/rotation) retries on the next frame instead of
                // permanently dropping `ViewportId::ROOT` into a black screen.
                old_state.needs_recreate = true;
                self.surfaces.insert(viewport_id, old_state);
                self.context.request_repaint_of(viewport_id);
                return Err(err.into());
            }
        };
        let size = window.inner_size();
        let width = if size.width > 0 { size.width } else { old_state.width };
        let height = if size.height > 0 { size.height } else { old_state.height };
        self.install_surface(
            surface,
            viewport_id,
            width,
            height,
            old_state.resizing,
        );
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`]
    ///
    /// This creates a [`wgpu::Surface`] for the given Window (as well as initializing render
    /// state if needed) that is used for egui rendering.
    ///
    /// This must be called before trying to render via
    /// [`paint_and_update_textures`](Self::paint_and_update_textures)
    ///
    /// # Portability
    ///
    /// _In particular it's important to note that on Android a it's only possible to create
    /// a window surface between `Resumed` and `Paused` lifecycle events, and Winit will panic on
    /// attempts to query the raw window handle while paused._
    ///
    /// On Android [`set_window`](Self::set_window) should be called with `Some(window)` for each
    /// `Resumed` event and `None` for each `Paused` event. Currently, on all other platforms
    /// [`set_window`](Self::set_window) may be called with `Some(window)` as soon as you have a
    /// valid [`winit::window::Window`].
    ///
    /// # Errors
    /// If the provided wgpu configuration does not match an available device.
    pub async fn set_window(
        &mut self,
        viewport_id: ViewportId,
        window: Option<Arc<winit::window::Window>>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                #[cfg(target_os = "android")]
                let can_fallback_to_gl = self.render_state.is_none()
                    && wgpu::Backends::from_env().is_none()
                    && matches!(
                        &self.config.wgpu_setup,
                        crate::WgpuSetup::CreateNew(setup)
                            if setup.instance_descriptor.backends == wgpu::Backends::VULKAN
                    );
                #[cfg(target_os = "android")]
                if can_fallback_to_gl {
                    let vk_res: Result<(), crate::WgpuError> = match self
                        .instance
                        .create_surface(Arc::clone(&window))
                    {
                        Ok(surface) => self.add_surface(surface, viewport_id, size).await,
                        Err(err) => Err(err.into()),
                    };
                    let configure_failed = self
                        .surfaces
                        .get(&viewport_id)
                        .is_some_and(|s| s.needs_recreate);
                    if vk_res.is_ok() && !configure_failed {
                        return Ok(());
                    }
                    let reason = match &vk_res {
                        Err(err) => err.to_string(),
                        Ok(()) => "Surface::configure failed".to_owned(),
                    };
                    log::warn!(
                        target: "rustudio::gpu",
                        "Android Vulkan initialization failed ({reason}); falling back to GLES"
                    );
                    // Drop the Vulkan surface & device before creating a GLES-only
                    // instance so the ANativeWindow is released cleanly.
                    self.surfaces.clear();
                    self.depth_texture_view.clear();
                    self.msaa_texture_view.clear();
                    self.render_state = None;
                    if let crate::WgpuSetup::CreateNew(setup) = &mut self.config.wgpu_setup {
                        setup.instance_descriptor.backends = wgpu::Backends::GL;
                    }
                    self.instance = self.config.wgpu_setup.new_instance().await;
                    let surface = self.instance.create_surface(window)?;
                    self.add_surface(surface, viewport_id, size).await?;
                    return Ok(());
                }
                #[cfg(target_os = "windows")]
                let can_fallback_windows = self.render_state.is_none()
                    && wgpu::Backends::from_env().is_none()
                    && matches!(
                        &self.config.wgpu_setup,
                        crate::WgpuSetup::CreateNew(setup)
                            if setup.instance_descriptor.backends == wgpu::Backends::DX12
                    );
                #[cfg(target_os = "windows")]
                if can_fallback_windows {
                    let force_fallback = matches!(
                        std::env::var("WGPU_FORCE_FALLBACK_ADAPTER").ok().as_deref(),
                        Some("1" | "true")
                    );
                    if force_fallback {
                        let surface = self.instance.create_surface(window)?;
                        self.add_surface(surface, viewport_id, size).await?;
                        return Ok(());
                    }
                    // 1. DX12 hardware GPU (avoids eager WGL 256 KiB thread stack overflow
                    //    on Windows 11 and broken third-party implicit Vulkan layers).
                    match self
                        .try_windows_backend(
                            viewport_id,
                            &window,
                            size,
                            wgpu::Backends::DX12,
                            false,
                            true,
                        )
                        .await
                    {
                        Ok(()) => return Ok(()),
                        Err(err) => log::warn!(
                            target: "rustudio::gpu",
                            "Windows DX12 hardware init failed ({err}); trying Vulkan"
                        ),
                    }
                    // 2. Vulkan hardware GPU.
                    match self
                        .try_windows_backend(
                            viewport_id,
                            &window,
                            size,
                            wgpu::Backends::VULKAN,
                            true,
                            true,
                        )
                        .await
                    {
                        Ok(()) => return Ok(()),
                        Err(err) => log::warn!(
                            target: "rustudio::gpu",
                            "Windows Vulkan hardware init failed ({err}); trying OpenGL"
                        ),
                    }
                    // 3. OpenGL hardware GPU (e.g. legacy Intel HD 4600 without DX12/Vulkan).
                    match self
                        .try_windows_backend(
                            viewport_id,
                            &window,
                            size,
                            wgpu::Backends::GL,
                            true,
                            true,
                        )
                        .await
                    {
                        Ok(()) => return Ok(()),
                        Err(err) => log::warn!(
                            target: "rustudio::gpu",
                            "Windows OpenGL hardware init failed ({err}); falling back to DX12 software adapter"
                        ),
                    }
                    // 4. Last resort: DX12 software rasterizer (WARP) for VMs / RDP / driverless PCs.
                    self.try_windows_backend(
                        viewport_id,
                        &window,
                        size,
                        wgpu::Backends::DX12,
                        true,
                        false,
                    )
                    .await?;
                    return Ok(());
                }
                let surface = self.instance.create_surface(window)?;
                self.add_surface(surface, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.surfaces.clear();
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    async fn try_windows_backend(
        &mut self,
        viewport_id: ViewportId,
        window: &Arc<winit::window::Window>,
        size: winit::dpi::PhysicalSize<u32>,
        backend: wgpu::Backends,
        recreate_instance: bool,
        require_hw: bool,
    ) -> Result<(), crate::WgpuError> {
        if recreate_instance {
            self.surfaces.clear();
            self.depth_texture_view.clear();
            self.msaa_texture_view.clear();
            self.render_state = None;
            if let crate::WgpuSetup::CreateNew(setup) = &mut self.config.wgpu_setup {
                setup.instance_descriptor.backends = backend;
            }
            self.instance = self.config.wgpu_setup.new_instance().await;
        }
        let surface = self.instance.create_surface(Arc::clone(window))?;
        if require_hw {
            let adapters = self.instance.enumerate_adapters(backend).await;
            let has_hw = adapters
                .iter()
                .any(|a| a.is_surface_supported(&surface) && !is_windows_software_adapter(&a.get_info()));
            if !has_hw {
                return Err(crate::WgpuError::CustomNativeAdapterSelectionError(format!(
                    "no hardware adapter on {backend:?}"
                )));
            }
        }
        self.add_surface(surface, viewport_id, size).await?;
        if self
            .surfaces
            .get(&viewport_id)
            .is_some_and(|s| s.needs_recreate)
        {
            return Err(crate::WgpuError::CustomNativeAdapterSelectionError(format!(
                "Surface::configure failed on {backend:?}"
            )));
        }
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`] without taking ownership of the window.
    ///
    /// Like [`set_window`](Self::set_window) except:
    ///
    /// # Safety
    /// The user is responsible for ensuring that the window is alive for as long as it is set.
    pub async unsafe fn set_window_unsafe(
        &mut self,
        viewport_id: ViewportId,
        window: Option<&winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_unsafe"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = unsafe {
                    self.instance
                        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::from_window(&window)?)?
                };
                self.add_surface(surface, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.surfaces.clear();
        }
        Ok(())
    }

    async fn add_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        viewport_id: ViewportId,
        size: winit::dpi::PhysicalSize<u32>,
    ) -> Result<(), crate::WgpuError> {
        if self.render_state.is_none() {
            let render_state =
                RenderState::create(&self.config, &self.instance, Some(&surface), self.options)
                    .await?;
            self.render_state = Some(render_state);
        }
        self.install_surface(surface, viewport_id, size.width, size.height, false);
        Ok(())
    }

    /// Inserts a freshly created surface into [`Self::surfaces`] and configures it.
    ///
    /// Render state must already be initialised before calling this.
    // NOTE: The same assumption is already required by `resize_and_generate_depth_texture_view_and_msaa_view`.
    fn install_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        viewport_id: ViewportId,
        width: u32,
        height: u32,
        resizing: bool,
    ) {
        let alpha_mode = {
            // Panic: We use the same failure mode as `resize_and_generate_depth_texture_view_and_msaa_view`
            let render_state = self
                .render_state
                .as_ref()
                .expect("install_surface called before render_state initialization");
            if self.support_transparent_backbuffer {
                let supported_alpha_modes =
                    surface.get_capabilities(&render_state.adapter).alpha_modes;
                // Prefer pre multiplied over post multiplied!
                if supported_alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
                    wgpu::CompositeAlphaMode::PreMultiplied
                } else if supported_alpha_modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied)
                {
                    wgpu::CompositeAlphaMode::PostMultiplied
                } else {
                    log::warn!(
                        "Transparent window was requested, but the active wgpu surface does not support a `CompositeAlphaMode` with transparency."
                    );
                    wgpu::CompositeAlphaMode::Auto
                }
            } else {
                wgpu::CompositeAlphaMode::Auto
            }
        };
        let present_modes = {
            let render_state = self
                .render_state
                .as_ref()
                .expect("install_surface called before render_state initialization");
            surface.get_capabilities(&render_state.adapter).present_modes
        };
        log::info!("surface present modes: {present_modes:?}");
        self.surfaces.insert(
            viewport_id,
            SurfaceState {
                surface,
                present_modes,
                is_root: viewport_id == ViewportId::ROOT,
                width,
                height,
                alpha_mode,
                resizing,
                needs_reconfigure: width == 0 || height == 0,
                needs_recreate: false,
                painted_frames: 0,
            },
        );
        let Some(width) = NonZeroU32::new(width) else {
            log::debug!("The window width was zero; skipping generate textures");
            return;
        };
        let Some(height) = NonZeroU32::new(height) else {
            log::debug!("The window height was zero; skipping generate textures");
            return;
        };
        self.resize_and_generate_depth_texture_view_and_msaa_view(viewport_id, width, height);
    }

    /// Returns the maximum texture dimension supported if known
    ///
    /// This API will only return a known dimension after `set_window()` has been called
    /// at least once, since the underlying device and render state are initialized lazily
    /// once we have a window (that may determine the choice of adapter/device).
    pub fn max_texture_side(&self) -> Option<usize> {
        self.render_state
            .as_ref()
            .map(|rs| rs.device.limits().max_texture_dimension_2d as usize)
    }

    fn resize_and_generate_depth_texture_view_and_msaa_view(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        let width = width_in_pixels.get();
        let height = height_in_pixels.get();

        let render_state = self.render_state.as_ref().unwrap();
        let surface_state = self.surfaces.get_mut(&viewport_id).unwrap();

        surface_state.width = width;
        surface_state.height = height;

        Self::configure_surface(surface_state, render_state, &self.config.surface);

        if let Some(depth_format) = self.options.depth_stencil_format {
            self.depth_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_depth_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: depth_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[depth_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }

        if let Some(render_state) = (self.options.msaa_samples > 1)
            .then_some(self.render_state.as_ref())
            .flatten()
        {
            let texture_format = render_state.target_format;
            self.msaa_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_msaa_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: texture_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[texture_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
    }

    /// Handles changes of the resizing state.
    ///
    /// Should be called prior to the first [`Painter::on_window_resized`] call and after the last in
    /// the chain. Used to apply platform-specific logic, e.g. OSX Metal window resize jitter fix.
    pub fn on_window_resize_state_change(&mut self, viewport_id: ViewportId, resizing: bool) {
        profiling::function_scope!();

        let Some(state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        if state.resizing == resizing {
            if resizing {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call while resizing"
                );
            } else {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call after resizing"
                );
            }
            return;
        }

        // Set before reconfiguring so macOS live resize uses the temporary latency bump above.
        state.resizing = resizing;

        // Resizing is a bit tricky on macOS.
        // It requires enabling ["present_with_transaction"](https://developer.apple.com/documentation/quartzcore/cametallayer/presentswithtransaction)
        // flag to avoid jittering during the resize. Even though resize jittering on macOS
        // is common across rendering backends, the solution for wgpu/metal is known.
        //
        // See https://github.com/emilk/egui/issues/903
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        {
            // SAFETY: `as_hal::<Metal>()` returns `None` unless this surface is backed by wgpu's
            // Metal backend.
            unsafe {
                if let (Some(render_state), Some(hal_surface)) = (
                    self.render_state.as_ref(),
                    state.surface.as_hal::<wgpu::hal::api::Metal>(),
                ) {
                    hal_surface
                        .render_layer()
                        .lock()
                        .setPresentsWithTransaction(resizing);

                    Self::configure_surface(state, render_state, &self.config.surface);
                }
            }
        }
    }

    pub fn on_window_resized(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        if self.surfaces.contains_key(&viewport_id) {
            self.resize_and_generate_depth_texture_view_and_msaa_view(
                viewport_id,
                width_in_pixels,
                height_in_pixels,
            );
        } else {
            log::warn!(
                "Ignoring window resize notification with no surface created via Painter::set_window()"
            );
        }
    }

    /// Returns two things:
    ///
    /// The approximate number of seconds spent on vsync-waiting (if any),
    /// and the captures captured screenshot if it was requested.
    ///
    /// If `capture_data` isn't empty, a screenshot will be captured.
    #[expect(clippy::too_many_arguments)]
    pub fn paint_and_update_textures(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: Vec<UserData>,
        window: &Arc<winit::window::Window>,
    ) -> f32 {
        profiling::function_scope!();
        let skip_present = crate::prewarm::take_skip_viewport_present(viewport_id);
        let capture = !capture_data.is_empty();
        if skip_present
            && !capture
            && let Some(render_state) = self.render_state.as_mut()
            && render_state.surface_config == self.config.surface
            && self.surfaces.get(&viewport_id).is_some_and(|s| {
                !s.is_root
                    && !s.needs_recreate
                    && !s.needs_reconfigure
                    && s.painted_frames >= 2
            })
        {
            let mut uploaded = false;
            if !textures_delta.set.is_empty() || !textures_delta.free.is_empty() {
                let mut renderer = render_state.renderer.write();
                #[expect(clippy::iter_over_hash_type)]
                for (id, image_deltas) in textures_delta.set.drain() {
                    for image_delta in image_deltas {
                        renderer.update_texture(
                            &render_state.device,
                            &render_state.queue,
                            id,
                            &image_delta,
                        );
                        uploaded = true;
                    }
                }
                #[expect(clippy::iter_over_hash_type)]
                for id in textures_delta.free.drain() {
                    renderer.free_texture(&id);
                }
            }
            if uploaded {
                render_state.queue.submit([]);
            }
            return 0.0;
        }
        crate::prewarm::before_paint();

        /// Guard to ensure that commands are always submitted to the renderer queue
        /// so that calls to [`write_buffer()`](https://docs.rs/wgpu/latest/wgpu/struct.Queue.html#method.write_buffer)
        /// are completed even if we take a codepath which doesn't submit commands and avoids
        /// internal buffers growing indefinitely.
        ///
        /// This may happen, for example, if no output frame is resolved.
        /// See <https://github.com/emilk/egui/pull/7928> for full context.
        struct RendererQueueGuard<'q> {
            queue: &'q wgpu::Queue,
            commands_submitted: bool,
        }

        impl Drop for RendererQueueGuard<'_> {
            fn drop(&mut self) {
                // Only submit an empty command buffer array if no commands were
                // explicitly submitted.
                if !self.commands_submitted {
                    self.queue.submit([]);
                }
            }
        }

        let mut vsync_sec = 0.0;

        // On Android resume (`InitWindow`), `Painter::set_window` can fail
        // transiently while SurfaceFlinger finishes rebinding the ANativeWindow,
        // leaving `self.surfaces` without an entry for `viewport_id`. Recover
        // here instead of permanently returning 0.0 into a black screen.
        if !self.surfaces.contains_key(&viewport_id) && self.render_state.is_some() {
            match self.instance.create_surface(Arc::clone(window)) {
                Ok(surface) => {
                    let size = window.inner_size();
                    self.install_surface(surface, viewport_id, size.width, size.height, false);
                }
                Err(err) => {
                    log::error!("Failed to create surface on paint for {viewport_id:?}: {err}");
                    self.context.request_repaint_after_for(
                        std::time::Duration::from_millis(50),
                        viewport_id,
                    );
                    return vsync_sec;
                }
            }
        }

        // If the previous frame produced `CurrentSurfaceTexture::Lost`, the action match
        // below set `needs_recreate`. Recreate the surface now, before re-borrowing
        // `self.render_state` / `self.surfaces` for the rest of the paint.
        if self
            .surfaces
            .get(&viewport_id)
            .is_some_and(|s| s.needs_recreate)
            && let Err(err) = self.recreate_surface(viewport_id, window)
        {
            log::error!("Failed to recreate surface for {viewport_id:?}: {err}");
            // Retry shortly — on Android resume, ANativeWindow can briefly reject
            // surface creation while SurfaceFlinger finishes rebinding.
            self.context
                .request_repaint_after_for(std::time::Duration::from_millis(50), viewport_id);
            return vsync_sec;
        }

        // Apply any runtime changes requested via `RenderState::surface_config`.
        // We diff against the already-applied values in `self.config.surface`
        // and, if anything differs, mark every surface as needing reconfiguration so
        // the existing `needs_reconfigure` pathway below picks them up.
        if let Some(render_state) = self.render_state.as_ref()
            && render_state.surface_config != self.config.surface
        {
            self.config.surface = render_state.surface_config;
            #[expect(clippy::iter_over_hash_type)]
            for surface in self.surfaces.values_mut() {
                surface.needs_reconfigure = true;
            }
        }

        let Some(render_state) = self.render_state.as_mut() else {
            return vsync_sec;
        };

        let mut render_queue_guard = RendererQueueGuard {
            queue: &render_state.queue,
            commands_submitted: false,
        };

        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return vsync_sec;
        };

        if surface_state.needs_recreate {
            self.context
                .request_repaint_after_for(std::time::Duration::from_millis(50), viewport_id);
            return vsync_sec;
        }

        if surface_state.width == 0 || surface_state.height == 0 {
            let size = window.inner_size();
            if size.width > 0 && size.height > 0 {
                surface_state.width = size.width;
                surface_state.height = size.height;
                surface_state.needs_reconfigure = true;
            } else {
                self.context.request_repaint_of(viewport_id);
                return vsync_sec;
            }
        }

        let mut encoder =
            render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("encoder"),
                });

        // Upload all resources for the GPU.
        let screen_descriptor = renderer::ScreenDescriptor {
            size_in_pixels: [surface_state.width, surface_state.height],
            pixels_per_point,
        };

        let user_cmd_bufs = {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for (id, image_deltas) in textures_delta.set.drain() {
                for image_delta in image_deltas {
                    renderer.update_texture(
                        &render_state.device,
                        &render_state.queue,
                        id,
                        &image_delta,
                    );
                }
            }

            renderer.update_buffers(
                &render_state.device,
                &render_state.queue,
                &mut encoder,
                clipped_primitives,
                &screen_descriptor,
            )
        };

        if surface_state.needs_reconfigure {
            if !Self::configure_surface(surface_state, render_state, &self.config.surface) {
                self.context
                    .request_repaint_after_for(std::time::Duration::from_millis(50), viewport_id);
                return vsync_sec;
            }
            surface_state.needs_reconfigure = false;
        }

        let output_frame = {
            profiling::scope!("get_current_texture");
            // This is what vsync-waiting happens on my Mac.
            let start = web_time::Instant::now();
            let output_frame = surface_state.surface.get_current_texture();
            vsync_sec += start.elapsed().as_secs_f32();
            output_frame
        };

        let output_frame = match output_frame {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                // On Android Vulkan, `wgpu-hal` leaves `preTransform = IDENTITY` while
                // landscape displays use `ROTATE_90`/`ROTATE_270`, causing
                // `vkAcquireNextImageKHR` to return `VK_SUBOPTIMAL_KHR` on every frame.
                // Reconfiguring here tears down and recreates the swapchain on every
                // touch/drag repaint, flashing black frames through SurfaceFlinger.
                // Real resizes still reconfigure via `on_window_resized` and `Outdated`/`Lost`.
                #[cfg(not(target_os = "android"))]
                {
                    surface_state.needs_reconfigure = true;
                }
                frame
            }
            other => {
                match (*self.config.on_surface_status)(&other) {
                    SurfaceErrorAction::Reconfigure => {
                        let _ = Self::configure_surface(
                            surface_state,
                            render_state,
                            &self.config.surface,
                        );
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::RecreateSurface => {
                        // Because of ownership, I could not find an easy way to do a full recovery here,
                        // as that would involve dropping the old surface and creating a new one.
                        // For now, we defer the recreation to the beginning of the next frame (which
                        // we ensure to arrive via `request_repaint_of`). A cleaner solution would be
                        // to untangle the ownership of `RenderState`.
                        surface_state.needs_recreate = true;
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::SkipFrame => {
                        match other {
                            wgpu::CurrentSurfaceTexture::Timeout => {
                                self.context.request_repaint_of(viewport_id);
                            }
                            wgpu::CurrentSurfaceTexture::Occluded => {
                                // On Android task-switcher / unlock transitions,
                                // SurfaceFlinger can report Occluded for a frame or two
                                // before becoming presentable again.
                                self.context.request_repaint_after_for(
                                    std::time::Duration::from_millis(50),
                                    viewport_id,
                                );
                            }
                            _ => {}
                        }
                    }
                }
                return vsync_sec;
            }
        };

        let mut capture_buffer = None;
        {
            let renderer = render_state.renderer.read();

            // rustudio: split at backdrop meshes so each sees exactly the
            // scene and UI already painted, including previous effects.
            let intermediate = renderer.has_backdrops(clipped_primitives);
            let target_texture = if capture || intermediate {
                let capture_state = self.screen_capture_state.get_or_insert_with(|| {
                    CaptureState::new(&render_state.device, &output_frame.texture)
                });
                capture_state.update(&render_state.device, &output_frame.texture);

                &capture_state.texture
            } else {
                &output_frame.texture
            };
            let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());

            let (view, resolve_target) = (self.options.msaa_samples > 1)
                .then_some(self.msaa_texture_view.get(&viewport_id))
                .flatten()
                .map_or((&target_view, None), |texture_view| {
                    (texture_view, Some(&target_view))
                });

            let pass = wgpu::RenderPassDescriptor {
                label: Some("egui_render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: clear_color[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: self.depth_texture_view.get(&viewport_id).map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_depth_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                // It is very unlikely that the depth buffer is needed after egui finished rendering
                                // so no need to store it. (this can improve performance on tiling GPUs like mobile chips or Apple Silicon)
                                store: wgpu::StoreOp::Discard,
                            }),
                        stencil_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_stencil_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(0),
                                store: wgpu::StoreOp::Discard,
                            }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            };
            renderer.render_to_texture(
                &render_state.device, &mut encoder, target_texture, pass,
                clipped_primitives, &screen_descriptor,
            );

            if intermediate && !capture && let Some(state) = &self.screen_capture_state {
                state.present(&output_frame, &mut encoder);
            }
            if capture && let Some(capture_state) = &mut self.screen_capture_state {
                capture_buffer = Some(capture_state.copy_textures(
                    &render_state.device,
                    &output_frame,
                    &mut encoder,
                ));
            }
        }

        let encoded = {
            profiling::scope!("CommandEncoder::finish");
            encoder.finish()
        };

        // Submit the commands: both the main buffer and user-defined ones.
        {
            profiling::scope!("Queue::submit");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state
                .queue
                .submit(core::iter::chain(user_cmd_bufs, [encoded]));
            vsync_sec += start.elapsed().as_secs_f32();
        };

        // Ensure that the queue guard does not do unnecessary work when dropped
        render_queue_guard.commands_submitted = true;

        // Free textures marked for destruction **after** queue submit since they might still be used in the current frame.
        // Calling `wgpu::Texture::destroy` on a texture that is still in use would invalidate the command buffer(s) it is used in.
        // However, once we called `wgpu::Queue::submit`, it is up for wgpu to determine how long the underlying gpu resource has to live.
        {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for id in textures_delta.free.drain() {
                renderer.free_texture(&id);
            }
        }

        if let Some(capture_buffer) = capture_buffer
            && let Some(screen_capture_state) = &mut self.screen_capture_state
        {
            screen_capture_state.read_screen_rgba(
                self.context.clone(),
                capture_buffer,
                capture_data,
                self.capture_tx.clone(),
                viewport_id,
            );
        }

        window.pre_present_notify();

        {
            profiling::scope!("present");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            render_state.queue.present(output_frame);
            vsync_sec += start.elapsed().as_secs_f32();
        }
        surface_state.painted_frames = surface_state.painted_frames.saturating_add(1);

        vsync_sec
    }

    /// Call this at the beginning of each frame to receive the requested screenshots.
    pub fn handle_screenshots(&self, events: &mut Vec<Event>) {
        for (viewport_id, user_data, screenshot) in self.capture_rx.try_iter() {
            let screenshot = Arc::new(screenshot);
            for data in user_data {
                events.push(Event::Screenshot {
                    viewport_id,
                    user_data: data,
                    image: Arc::clone(&screenshot),
                });
            }
        }
    }

    pub fn gc_viewports(&mut self, active_viewports: &ViewportIdSet) {
        self.surfaces.retain(|id, _| active_viewports.contains(id));
        self.depth_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.msaa_texture_view
            .retain(|id, _| active_viewports.contains(id));
    }

    #[expect(clippy::needless_pass_by_ref_mut, clippy::unused_self)]
    pub fn destroy(&mut self) {
        // TODO(emilk): something here?
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pop_error_scope_sync(scope: wgpu::ErrorScopeGuard) -> Option<wgpu::Error> {
    let mut fut = std::pin::pin!(scope.pop());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(err) = std::future::Future::poll(fut.as_mut(), &mut cx) {
            return err;
        }
        std::thread::yield_now();
    }
}
