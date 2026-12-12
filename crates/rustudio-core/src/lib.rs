//! The part of rustudio every other crate sits on: the document model, math
//! and mechanics, the shared data types, the asset cache, terrain data,
//! logging and benchmarking. The core tests build with
//! `cargo test -p rustudio-core`.
//! It does depend on `rustudio-account` for the calls that need the session
//! (asset and place downloads, the avatar's description).
//!
//! What is not added here: anything that draws a frame, runs Luau or steps
//! physics, anything that only the editor or the player needs, and any
//! reference to the crates above this one — they do not compile.

/// A property name interned once per call site. `ustr` hashes the name and
/// looks it up in the global table on every call, which showed up as ~5% of
/// the Play thread in per-frame joint reads (a large test place, round 4).
#[macro_export]
macro_rules! ukey {
    ($s:literal) => {{
        static K: ::std::sync::OnceLock<$crate::__rbx::Ustr> = ::std::sync::OnceLock::new();
        *K.get_or_init(|| $crate::__rbx::ustr($s))
    }};
}
#[doc(hidden)]
pub use rbx_dom_weak as __rbx;

pub mod beta;
pub mod grass_stream;
pub mod motion_trace;
pub mod sim_clock;
pub mod heap;
pub mod load_trace;
pub mod log;
pub mod studio_content;
pub mod studio_vfs;
pub mod paths;
pub mod platform;
#[cfg(target_os = "ios")]
pub mod ios_ffi;
#[cfg(target_os = "android")]
pub mod android_ffi;
#[cfg(any(target_os = "android", target_os = "ios"))]
pub mod android_telemetry;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub mod ios_dialog;
#[cfg(target_os = "android")]
pub use ios_dialog as android_dialog;
pub mod time;
pub mod task;
pub mod apply_budget;
pub mod assets;
pub mod asset_import;
pub mod asset_work;
pub mod bench;
pub mod profiler;
pub mod collision_groups;
pub mod crash;
pub mod devices;
pub mod client_flags;
pub mod diagnostics;
pub mod default_scripts;
pub mod core_scripts;
pub mod doc;
pub mod engine_flags;
/// Server ↔ client instance maps (Play replication) and their readers:
/// Fx-hashed, as every frame looks up thousands of parts in them.
pub type RefMap = std::collections::HashMap<rbx_dom_weak::types::Ref, rbx_dom_weak::types::Ref, rustc_hash::FxBuildHasher>;
pub mod editable_source;
pub mod attachment;
pub mod authority;
pub mod game_settings;
pub mod experience_security;
pub mod mobile_layout;
pub mod rustudio_settings;
pub mod fbx;
pub mod fixed_sim;
pub mod fbx_anim;
pub mod api;
pub mod api_stubs;
pub mod telemetry;
pub mod math;
pub mod mech;
pub mod mesh;
pub mod body;
pub mod constraint;
pub mod truss;
pub mod mesh_bvh;
pub mod project_values;
pub mod cage_rbf;
pub mod terrain;
pub mod terrain_region;
pub mod terrain_mat;
pub mod terrain_store;
pub mod texture;
pub mod texture_pack;
pub mod vertex;
pub mod rig_type;
