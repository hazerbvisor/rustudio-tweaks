//! The GPU renderer: the wgpu viewport renderer with its scene build,
//! lighting, shadow maps, skinning and effects. No mlua, rapier3d or parry3d
//! dependencies. The scene probe
//! that casts rays through the collision meshes is engine's (`env_probe`);
//! its GPU half is [`render::env_probe_gpu`] and stays here.
//!
//! What is not added here: anything that runs Luau or steps physics, editor
//! state, and any reference to `rustudio-engine` or the studio crate — those
//! do not compile. `cargo test -p rustudio-render` and
//! `cargo build -p rustudio-render --example dof_regression` build without
//! the editor.

pub mod quality;
pub mod ui_blur;
pub mod postfx;
pub mod occlusion;
pub mod render;
pub mod render_thread;
pub mod gpu_timing;
pub mod gpu_health;
pub mod gpu_caps;
pub mod pixel_probe;
pub mod pipeline_cache;
pub mod world_gui;
pub mod sun_shadow;
pub mod highlight;
pub mod forcefield;
pub mod adorn;
pub mod terrain_stream;
pub mod water;
pub mod clouds;
pub mod skin;
pub mod skin_gpu;
pub mod wrap;
pub mod hsr;
pub mod lightgrid;
pub mod lightgrid_gpu;
pub mod lightocc;
pub mod lshadow;
pub mod light_cells;
pub mod matpack;
pub mod grass_temporal;
pub mod effects;
pub mod lighting;
pub mod scene;
pub mod camera;
pub mod snapshot;

/// Stack size for threads that parse WGSL shaders or emit Metal/SPIR-V/HLSL
/// via `naga`. iOS gives the main thread 1 MiB and secondary pthreads 512 KiB
/// by default, which `naga`'s recursive WGSL expression parser overflows on
/// `shader.wgsl`.
pub const SHADER_STACK_SIZE: usize = 8 * 1024 * 1024;

#[cfg(any(target_os = "ios", target_os = "android"))]
std::thread_local! {
    static IN_SHADER_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` on an 8 MiB stack on iOS/Android (inline on other targets).
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn with_shader_stack<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    if IN_SHADER_STACK.with(|c| c.get()) {
        return f();
    }
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("ios-shader".into())
            .stack_size(SHADER_STACK_SIZE)
            .spawn_scoped(s, || {
                IN_SHADER_STACK.with(|c| c.set(true));
                f()
            })
            .expect("spawn ios-shader thread")
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

#[cfg(all(not(any(target_os = "ios", target_os = "android")), not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn with_shader_stack<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    f()
}

#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub(crate) fn with_shader_stack<R>(f: impl FnOnce() -> R) -> R {
    f()
}
