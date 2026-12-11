//! What the GPU can do and what rustudio asks of it: the device limits
//! (only what the adapter offers), whether the renderer builds its reduced
//! binding set (adapters under 24 sampled textures per stage, and OpenGL),
//! weak-GPU mode (software adapters, OpenGL, integrated GPUs, low-VRAM
//! discrete GPUs: start at the lowest Automatic quality level) and which adapter to pick.

use egui_wgpu::wgpu;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Process-wide GPU VRAM & low-VRAM flags populated once `decide_lowend` runs,
/// so `rustudio-engine` (`gui.rs`) and `world_gui.rs` share the same budgets.
static GLOBAL_VRAM_BYTES: AtomicU64 = AtomicU64::new(0);
static GLOBAL_LOW_VRAM: AtomicBool = AtomicBool::new(false);
static GLOBAL_DISCRETE: AtomicBool = AtomicBool::new(false);
/// `Rgba16Float` format feature flags recorded from the active adapter in
/// `GpuCaps::of_adapter` so `postfx.rs` can gate additive float blending
/// without adding a field to `GpuCaps`.
static RGBA16F_FORMAT_FLAGS_SET: AtomicBool = AtomicBool::new(false);
static RGBA16F_FORMAT_FLAGS: AtomicU32 = AtomicU32::new(0);

pub fn record_rgba16f_format_flags(flags: wgpu::TextureFormatFeatureFlags) {
    RGBA16F_FORMAT_FLAGS.store(flags.bits(), Ordering::Relaxed);
    RGBA16F_FORMAT_FLAGS_SET.store(true, Ordering::Relaxed);
}

pub fn rgba16f_format_flags() -> Option<wgpu::TextureFormatFeatureFlags> {
    RGBA16F_FORMAT_FLAGS_SET
        .load(Ordering::Relaxed)
        .then(|| wgpu::TextureFormatFeatureFlags::from_bits_truncate(RGBA16F_FORMAT_FLAGS.load(Ordering::Relaxed)))
}

/// True when `name` identifies an Imagination PowerVR mobile GPU (legacy
/// PowerVR Rogue / GE8xxx on budget MediaTek Helio devices, or newer
/// Imagination DXT/B-Series GPUs such as Google Tensor G5/G6).
pub fn is_powervr_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("powervr") || lower.contains("rogue") || lower.contains("ge8")
}

/// True when `name` identifies a legacy Imagination PowerVR Rogue / GE8xxx /
/// GM9xxx / GX6xxx / SGX mobile GPU (e.g. PowerVR Rogue GE8320 on budget
/// MediaTek Helio devices), as opposed to modern flagship Imagination GPUs
/// such as Google Tensor G5/G6 (PowerVR DXT / E-Series).
pub fn is_powervr_rogue_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("rogue")
        || lower.contains("ge8")
        || lower.contains("gm9")
        || lower.contains("gx6")
        || lower.contains("sgx")
}

/// Extracts the 3-digit Qualcomm Adreno model number from an adapter name
/// (e.g. `"Adreno (TM) 505"` -> `Some(505)`, `"Adreno (TM) 642L"` -> `Some(642)`),
/// returning `None` for non-Adreno GPUs and X-series laptop GPUs (`"Adreno X1-85"`).
pub fn adreno_model_number(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    let idx = lower.find("adreno")?;
    let after = &lower[idx + "adreno".len()..];
    for tok in after.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()) {
        if matches!(tok, "tm" | "r" | "qualcomm" | "gpu") {
            continue;
        }
        let digits: String = tok.bytes().take_while(u8::is_ascii_digit).map(char::from).collect();
        if !digits.is_empty() {
            return digits.parse::<u32>().ok();
        }
        return None;
    }
    None
}

/// Returns a human-readable reason when an Android Vulkan adapter should be
/// skipped in favor of the OpenGL ES fallback (`winit.rs` Vulkan -> GLES path).
///
/// Qualcomm's proprietary Adreno 5xx/4xx/3xx Vulkan drivers (`qglinternal`,
/// e.g. Adreno 505 on vivo 1906, Adreno 506 on SM-A207M / Vsmart Joy 3)
/// exhibit severe flashing/jittering on presentation and `SIGSEGV` inside
/// `qglinternal::vkCmdDraw` / `vkCmdDrawIndexed`, whereas their OpenGL ES 3.2
/// drivers work cleanly. Open-source Mesa Turnip/Freedreno drivers are excluded.
pub fn android_vulkan_blocklist_reason(info: &wgpu::AdapterInfo) -> Option<&'static str> {
    if info.backend != wgpu::Backend::Vulkan {
        return None;
    }
    let name_l = info.name.to_ascii_lowercase();
    let driver_l = info.driver.to_ascii_lowercase();
    if name_l.contains("turnip")
        || name_l.contains("freedreno")
        || name_l.contains("mesa")
        || driver_l.contains("turnip")
        || driver_l.contains("freedreno")
        || driver_l.contains("mesa")
    {
        return None;
    }
    if adreno_model_number(&info.name).is_some_and(|n| (300..600).contains(&n)) {
        return Some("legacy Adreno 5xx/4xx/3xx Vulkan driver has broken presentation and vkCmdDraw crashes");
    }
    None
}

/// True when requesting `wgpu::Features::PIPELINE_CACHE` risks crashing the
/// driver on launch (PowerVR Vulkan drivers, or any adapter whose previous
/// launch crashed during pipeline-cache initialization).
pub fn skip_pipeline_cache(info: &wgpu::AdapterInfo, _limits: &wgpu::Limits) -> bool {
    if info.backend != wgpu::Backend::Vulkan {
        return false;
    }
    is_powervr_gpu(&info.name) || crate::pipeline_cache::is_disabled_for(info)
}

const ANDROID_LOW_RAM_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const ANDROID_MID_RAM_BYTES: u64 = 6 * 1024 * 1024 * 1024;

/// Parse `MemTotal:` from Linux/Android `/proc/meminfo` text into bytes.
pub fn parse_meminfo_total_bytes(meminfo: &str) -> Option<u64> {
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else { continue };
        let mut parts = rest.split_whitespace();
        let val: u64 = parts.next()?.parse().ok()?;
        if val == 0 {
            return None;
        }
        let unit = parts.next().unwrap_or("kB");
        let mult: u64 = match unit.to_ascii_lowercase().as_str() {
            "kb" | "kib" => 1024,
            "mb" | "mib" => 1024 * 1024,
            "gb" | "gib" => 1024 * 1024 * 1024,
            "b" => 1,
            _ => 1024,
        };
        return Some(val.saturating_mul(mult));
    }
    None
}

/// Total device RAM in bytes on Android (read once from `/proc/meminfo`).
pub fn android_total_ram_bytes() -> Option<u64> {
    #[cfg(target_os = "android")]
    {
        static TOTAL: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        *TOTAL.get_or_init(|| {
            std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|s| parse_meminfo_total_bytes(&s))
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// True on Android devices with <= 4 GiB total RAM or under OS low-memory pressure.
pub fn android_is_low_ram() -> bool {
    #[cfg(target_os = "android")]
    {
        if rustudio_core::android_ffi::low_memory() {
            return true;
        }
        android_total_ram_bytes().is_some_and(|b| b <= ANDROID_LOW_RAM_BYTES)
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// Returns `(part_texture_vram_budget, gui_vram_budget)` in bytes for an
/// Android device given its total RAM and OS low-memory flag:
/// - `<= 4 GiB` or low-memory: `(64 MiB, 32 MiB)`
/// - `<= 6 GiB`: `(128 MiB, 64 MiB)`
/// - `> 6 GiB`: `(160 MiB, 96 MiB)`
/// - unknown RAM: `(96 MiB, 48 MiB)`
pub fn android_vram_budgets_for(total_ram_bytes: Option<u64>, low_memory: bool) -> (usize, usize) {
    const MIB: usize = 1024 * 1024;
    if low_memory {
        return (64 * MIB, 32 * MIB);
    }
    match total_ram_bytes {
        Some(b) if b <= ANDROID_LOW_RAM_BYTES => (64 * MIB, 32 * MIB),
        Some(b) if b <= ANDROID_MID_RAM_BYTES => (128 * MIB, 64 * MIB),
        Some(_) => (160 * MIB, 96 * MIB),
        None => (96 * MIB, 48 * MIB),
    }
}

/// True on iOS devices with <= 3 GB total RAM (iPhone 7/8/8 Plus/X/XR/SE 2,
/// iPad 6–9th gen) or under OS low-memory pressure. Always false on 4 GB+ iOS
/// devices (when not under OS memory pressure) and non-iOS platforms.
pub fn ios_is_low_ram() -> bool {
    #[cfg(target_os = "ios")]
    {
        rustudio_core::platform::ios_is_low_ram() || rustudio_core::ios_ffi::low_memory()
    }
    #[cfg(not(target_os = "ios"))]
    {
        false
    }
}

/// Returns `(part_texture_vram_budget, gui_vram_budget)` in bytes for an iOS
/// device given its total physical RAM and OS low-memory flag:
/// - `<= 2.5 GB` (2 GB iPhone 7/8/iPad 6) or low-memory: `(64 MiB, 32 MiB)`
/// - `<= 3.5 GB` (3 GB iPhone 8 Plus/X/XR/SE 2/iPad 7–9): `(96 MiB, 48 MiB)`
/// - `> 3.5 GB` (4 GB+ iPhones/iPads) or unknown RAM: `(160 MiB, 96 MiB)` (unchanged)
pub fn ios_vram_budgets_for(total_ram_bytes: Option<u64>, low_memory: bool) -> (usize, usize) {
    const MIB: usize = 1024 * 1024;
    if low_memory || rustudio_core::platform::ios_is_ultra_low_ram_for(total_ram_bytes) {
        return (64 * MIB, 32 * MIB);
    }
    if rustudio_core::platform::ios_is_low_ram_for(total_ram_bytes) {
        return (96 * MIB, 48 * MIB);
    }
    (160 * MIB, 96 * MIB)
}
/// Set on web boots whose probed WebGL renderer identifies a constrained
/// mobile/console GPU (e.g. Adreno/Mali/PowerVR on Android tablets sending a
/// desktop Linux UA, or Xbox Edge `SraKmd`). Keeps `weak_reason()` and texture
/// budgets conservative even when `mobile_ui()` is false or `BrowserWebGpu`
/// reports blank adapter info.
static WEB_CONSTRAINED_GPU: AtomicBool = AtomicBool::new(false);

pub fn set_web_constrained_gpu(constrained: bool) {
    WEB_CONSTRAINED_GPU.store(constrained, Ordering::Relaxed);
}

pub fn web_constrained_gpu() -> bool {
    WEB_CONSTRAINED_GPU.load(Ordering::Relaxed)
}

/// True when a browser WebGL renderer string identifies a mobile SoC GPU
/// (Adreno, Mali, PowerVR, Immortalis, Xclipse, Maleoon). Excludes Windows /
/// Direct3D11/12 so Snapdragon X Windows laptops are not misclassified.
pub fn is_mobile_gpu_renderer(renderer: &str, user_agent: &str) -> bool {
    let r = renderer.trim();
    if r.is_empty() || r.eq_ignore_ascii_case("none") || r.eq_ignore_ascii_case("webgl2") {
        return false;
    }
    let lower = r.to_ascii_lowercase();
    if ["mali", "powervr", "immortalis", "xclipse", "maleoon"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return true;
    }
    if lower.contains("adreno")
        && !lower.contains("direct3d")
        && !lower.contains("d3d11")
        && !lower.contains("d3d12")
        && !user_agent.to_ascii_lowercase().contains("windows")
    {
        return true;
    }
    false
}

/// Sampled textures per stage the full binding set needs (the part pass's
/// globals, texture and glass groups: 13 + 3 + 2, rounded to wgpu's tier).
pub const FULL_SAMPLED_TEXTURES: u32 = 24;

/// Discrete GPUs at or below this dedicated VRAM (e.g. 2 GiB MX150 / GT 1030 /
/// GTX 1050, 3 GiB GTX 1060) start in weak-GPU mode and cap part texture sizes
/// so large places do not exhaust VRAM and starve egui_wgpu.
pub const LOW_VRAM_BYTES: u64 = 3 * 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct GpuCaps {
    pub name: String,
    pub vendor: u32,
    pub backend: wgpu::Backend,
    pub device_type: wgpu::DeviceType,
    pub limits: wgpu::Limits,
    pub features: wgpu::Features,
    pub downlevel: wgpu::DownlevelFlags,
    /// R8Unorm storage textures (HBAO's visibility output); else it writes
    /// Rgba8Unorm.
    pub r8_storage: bool,
    /// Dedicated device-local GPU memory in bytes, when the backend reports it
    /// (Vulkan `VK_MEMORY_HEAP_DEVICE_LOCAL_BIT` / Linux sysfs).
    pub vram_bytes: Option<u64>,
}

/// Query dedicated GPU memory in bytes for `adapter` (`RUSTUDIO_VRAM_MB`
/// overrides for testing).
pub fn adapter_vram_bytes(adapter: &wgpu::Adapter) -> Option<u64> {
    if let Ok(v) = std::env::var("RUSTUDIO_VRAM_MB") {
        if let Ok(mb) = v.trim().parse::<u64>() {
            return (mb > 0).then_some(mb.saturating_mul(1024 * 1024));
        }
    }
    let info = adapter.get_info();
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "android", target_os = "freebsd"))]
    if info.backend == wgpu::Backend::Vulkan {
        // SAFETY: we only read the physical device's immutable memory heap
        // properties through the live wgpu-hal Vulkan adapter.
        if let Some(hal) = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() } {
            let props = unsafe {
                hal.shared_instance()
                    .raw_instance()
                    .get_physical_device_memory_properties(hal.raw_physical_device())
            };
            // Take the largest DEVICE_LOCAL heap (bit 0 = VK_MEMORY_HEAP_DEVICE_LOCAL_BIT)
            // rather than summing, so a 256 MiB host-visible BAR heap is never
            // double-counted alongside the main VRAM heap.
            let count = (props.memory_heap_count as usize).min(props.memory_heaps.len());
            let max_local = props.memory_heaps[..count]
                .iter()
                .filter(|h| (h.flags.as_raw() & 1) != 0)
                .map(|h| h.size)
                .max()
                .filter(|&b| b > 0);
            if max_local.is_some() {
                return max_local;
            }
        }
    }
    #[cfg(target_os = "windows")]
    if info.backend == wgpu::Backend::Dx12 {
        // SAFETY: read-only DXGI adapter descriptor query through the live
        // wgpu-hal DX12 adapter.
        if let Some(hal) = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() } {
            if let Ok(desc) = unsafe { hal.as_raw().GetDesc2() } {
                if desc.DedicatedVideoMemory > 0 {
                    return Some(desc.DedicatedVideoMemory as u64);
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    if !info.device_pci_bus_id.is_empty() {
        let path = format!("/sys/bus/pci/devices/{}/mem_info_vram_total", info.device_pci_bus_id);
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(bytes) = text.trim().parse::<u64>() {
                if bytes > 0 {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

impl GpuCaps {
    /// The device made from `adapter`.
    pub fn of_adapter(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        let mut caps = Self::of_device(device);
        caps.downlevel = adapter.get_downlevel_capabilities().flags;
        caps.r8_storage = device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
            && adapter
                .get_texture_format_features(wgpu::TextureFormat::R8Unorm)
                .allowed_usages
                .contains(wgpu::TextureUsages::STORAGE_BINDING);
        caps.vram_bytes = adapter_vram_bytes(adapter);
        record_rgba16f_format_flags(
            adapter
                .get_texture_format_features(wgpu::TextureFormat::Rgba16Float)
                .flags,
        );
        caps
    }

    /// The device's limits and features with its adapter's info, where the
    /// adapter is not at hand: compute from its limits, R8 storage from the
    /// adapter-specific format feature.
    pub fn of_device(device: &wgpu::Device) -> Self {
        let info = device.adapter_info();
        let limits = device.limits();
        let mut downlevel = wgpu::DownlevelFlags::compliant();
        downlevel.set(wgpu::DownlevelFlags::COMPUTE_SHADERS, limits.max_compute_workgroups_per_dimension > 0);
        Self {
            name: info.name,
            vendor: info.vendor,
            backend: info.backend,
            device_type: info.device_type,
            r8_storage: info.backend != wgpu::Backend::Gl
                && device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES),
            limits,
            features: device.features(),
            downlevel,
            vram_bytes: None,
        }
    }

    /// Whether the adapter supports storage buffers in shaders (OpenGL 4.0 /
    /// WebGL2 / Intel HD 4000 report 0; storage buffers require OpenGL 4.3+).
    pub fn storage_buffers(&self) -> bool {
        self.limits.max_storage_buffers_per_shader_stage > 0
    }

    /// The renderer's main pass binds 13 + 3 + 2 textures in one stage; under
    /// 24 (OpenGL's 16) it drops the local light shadow atlas, the scene
    /// probe's blend target and the BRDF table (render.rs REDUCED_BINDINGS).
    /// OpenGL also numbers texture units across every group of a pipeline
    /// layout, whatever the stage, with 16 in all. Adapters without storage
    /// buffers (OpenGL 4.0) also use reduced bindings to drop `lshadow_slots`.
    pub fn reduced_bindings(&self) -> bool {
        self.backend == wgpu::Backend::Gl
            || self.limits.max_sampled_textures_per_shader_stage < FULL_SAMPLED_TEXTURES
            || !self.storage_buffers()
    }

    /// Ultra-tight fragment texture budget (<= 13 sampled textures per stage):
    /// PowerVR Rogue GPUs under ANGLE/WebGL2 (e.g. PowerVR Rogue GE8320) report
    /// 16 `max_sampled_textures_per_shader_stage` to satisfy WebGL2's minimum
    /// while ANGLE/PowerVR rejects fragment shaders above `MAX_TEXTURE_IMAGE_UNITS(13)`.
    /// Tight mode also drops `lightocc_tex`, `indoor_tex`, and glass refraction
    /// snapshots so the main part shader fits in 11 fragment texture units.
    pub fn tight_bindings(&self) -> bool {
        self.limits.max_sampled_textures_per_shader_stage < 16
            || is_powervr_rogue_gpu(&self.name)
            || (self.backend == wgpu::Backend::Gl && is_powervr_gpu(&self.name))
            || (self.backend != wgpu::Backend::Gl
                && self.limits.max_sampled_textures_per_shader_stage <= 16)
    }

    /// A clamp on a pipeline's depth bias (the decals' cap: render.rs
    /// decal_bias). OpenGL ES has none, and `of_device` assumes a compliant
    /// adapter, so OpenGL never takes it.
    pub fn depth_bias_clamp(&self) -> bool {
        self.backend != wgpu::Backend::Gl && self.downlevel.contains(wgpu::DownlevelFlags::DEPTH_BIAS_CLAMP)
    }

    /// Whether the opaque pass should run a biased `Depth32Float` depth prepass
    /// before shading (`render.rs`). Disabled on mobile TBDR GPUs (Android/iOS,
    /// Mali, Adreno, PowerVR, Immortalis, Xclipse, Maleoon) and OpenGL/GLES:
    /// TBDR hardware already performs hidden-surface removal / forward pixel
    /// kill in tile memory (so a prepass doubles vertex/tiler cost), and ARM
    /// Mali (e.g. Mali-G52 on Vivo Y27) fails `CompareFunction::Greater`
    /// against `SCENE_PREPASS_DEPTH_BIAS = -4` at `Depth32Float` exponent
    /// boundaries (`z_ndc = 2^-8, 2^-9, 2^-10`), leaving black horizontal bands
    /// on large grazing faces like the Baseplate.
    pub fn use_depth_prepass(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            return false;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            self.backend != wgpu::Backend::Gl && !is_mobile_gpu_renderer(&self.name, "")
        }
    }

    /// Multisampled textures the shaders read (the 3D view's MSAA colour,
    /// depth and see-through targets). wgpu-hal's OpenGL backend makes a
    /// sampled multisampled texture a GL_TEXTURE_2D (it has no
    /// GL_TEXTURE_2D_MULTISAMPLE path), so every pass drawing into one is an
    /// incomplete framebuffer: on OpenGL the view draws one sample a pixel
    /// (as Studio does through quality level 16), which also leaves out the
    /// 4x-only HBAO.
    pub fn sampled_msaa(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            // Mobile TBDR + high-DPI displays stay crisp at 1x while avoiding
            // 4x MSAA render-target memory & resolve bandwidth bottlenecks.
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        if self.weak_reason().is_some() {
            return false;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            self.backend != wgpu::Backend::Gl
        }
    }

    /// Compute shaders (skinning, HBAO, light grid builds).
    pub fn compute(&self) -> bool {
        self.downlevel.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            && self.limits.max_compute_workgroups_per_dimension > 0
            && self.limits.max_compute_invocations_per_workgroup >= 64
            && self.storage_buffers()
    }


    /// True for discrete GPUs with tight dedicated VRAM (<= 3 GiB), or iOS/Android
    /// where CPU + GPU share a tight mobile unified memory budget.
    pub fn is_low_vram(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            return true;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            self.device_type == wgpu::DeviceType::DiscreteGpu
                && self.vram_bytes.is_some_and(|b| b <= LOW_VRAM_BYTES)
        }
    }

    /// Approximate GPU memory budget (bytes) reserved for part textures so
    /// large places cannot exhaust VRAM and starve viewport targets / egui.
    /// `RUSTUDIO_TEXTURE_VRAM_MB=0` disables the cap.
    pub fn texture_vram_budget(&self) -> usize {
        if let Ok(v) = std::env::var("RUSTUDIO_TEXTURE_VRAM_MB") {
            if let Ok(mb) = v.trim().parse::<u64>() {
                return if mb == 0 { usize::MAX } else { (mb as usize).saturating_mul(1024 * 1024) };
            }
        }
        #[cfg(target_os = "android")]
        {
            return android_vram_budgets_for(
                android_total_ram_bytes(),
                rustudio_core::android_ffi::low_memory(),
            )
            .0;
        }
        #[cfg(target_os = "ios")]
        {
            return ios_vram_budgets_for(
                rustudio_core::platform::ios_total_ram_bytes(),
                rustudio_core::ios_ffi::low_memory(),
            )
            .0;
        }
        #[cfg(target_arch = "wasm32")]
        if rustudio_core::rustudio_settings::mobile_ui() {
            return 32 * 1024 * 1024;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        texture_vram_budget_for(self.device_type, self.vram_bytes, self.weak_reason().is_some())
    }

    /// Starting maximum dimension for uploaded part textures before budget
    /// pressure steps it down further. Capable > 3 GiB GPUs upload full size.
    pub fn initial_texture_max_dim(&self) -> u32 {
        #[cfg(target_os = "android")]
        {
            return if android_is_low_ram() { 256 } else { 512 };
        }
        #[cfg(target_os = "ios")]
        {
            return if ios_is_low_ram() { 256 } else { 512 };
        }
        #[cfg(target_arch = "wasm32")]
        if rustudio_core::rustudio_settings::mobile_ui() {
            return 256;
        }
        #[cfg(target_arch = "wasm32")]
        if web_constrained_gpu() {
            return 512;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if self.is_low_vram() {
            512
        } else {
            u32::MAX
        }
    }

    /// Why this adapter runs in weak-GPU mode, if it does (before the
    /// RUSTUDIO_LOWEND override).
    pub fn weak_reason(&self) -> Option<String> {
        #[cfg(target_os = "ios")]
        {
            return Some("iOS unified memory budget".into());
        }
        #[cfg(target_os = "android")]
        {
            return Some(format!("Android mobile GPU ({})", self.name));
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            #[cfg(target_arch = "wasm32")]
            if rustudio_core::rustudio_settings::mobile_ui() {
                return Some("mobile browser memory budget".into());
            }
            #[cfg(target_arch = "wasm32")]
            if web_constrained_gpu() {
                return Some("constrained mobile/console web GPU".into());
            }
            if self.device_type == wgpu::DeviceType::Cpu {
                return Some("software adapter".into());
            }
            if self.backend == wgpu::Backend::Gl {
                return Some("OpenGL backend".into());
            }
            if old_intel(self.vendor, &self.name) {
                return Some("pre-Skylake Intel graphics".into());
            }
            if old_amd_apu(self.vendor, &self.name) {
                return Some(format!("AMD APU ({})", self.name));
            }
            if self.device_type == wgpu::DeviceType::IntegratedGpu
                && !is_apple_silicon(self.vendor, self.backend, &self.name)
            {
                return Some(format!("integrated GPU ({})", self.name));
            }
            if self.is_low_vram() {
                return Some(format!("low VRAM ({} MiB)", self.vram_bytes.unwrap_or(0) >> 20));
            }
            if self.limits.max_sampled_textures_per_shader_stage < FULL_SAMPLED_TEXTURES
                || self.limits.max_texture_dimension_2d < 8192
            {
                return Some(format!(
                    "downlevel limits ({} sampled textures per stage, {} px textures)",
                    self.limits.max_sampled_textures_per_shader_stage, self.limits.max_texture_dimension_2d
                ));
            }
            None
        }
    }
}

fn is_apple_silicon(vendor: u32, backend: wgpu::Backend, name: &str) -> bool {
    vendor == 0x106b
        || (backend == wgpu::Backend::Metal
            && name.to_ascii_lowercase().starts_with("apple"))
}

pub(crate) fn texture_vram_budget_for(
    device_type: wgpu::DeviceType,
    vram_bytes: Option<u64>,
    weak: bool,
) -> usize {
    const MIB: u64 = 1024 * 1024;
    let bytes = match vram_bytes {
        Some(v) if device_type == wgpu::DeviceType::DiscreteGpu => {
            // Keep headroom for GUI/FX textures, render targets, shadow maps,
            // meshes, pipelines, egui and driver overhead:
            //   2 GiB MX150 -> 512 MiB parts (+ 256 MiB GUI/FX + 128 MiB mips = 896 MiB)
            //   4 GiB       -> 1433 MiB parts
            //  16 GiB       -> 6553 MiB parts
            let pct = if v <= LOW_VRAM_BYTES { 25 } else { 40 };
            let share = v * pct / 100;
            let headroom = v.saturating_sub(1024 * MIB);
            let floor = if v >= 512 * MIB { 192 * MIB } else { v / 4 };
            share.min(headroom).max(floor)
        }
        Some(v) => (v * 35 / 100).clamp(256 * MIB, 4096 * MIB),
        None => {
            #[cfg(target_arch = "wasm32")]
            {
                if weak { 96 * MIB } else { 512 * MIB }
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                if weak { 384 * MIB } else { 2048 * MIB }
            }
        }
    };
    bytes.min(usize::MAX as u64) as usize
}

/// GPU memory budget (bytes) for GUI + 3D effect (`egui_texid_Managed`)
/// textures. `RUSTUDIO_GUI_VRAM_MB=0` disables the cap.
pub(crate) fn gui_vram_budget_for(
    device_type: wgpu::DeviceType,
    vram_bytes: Option<u64>,
    weak: bool,
) -> usize {
    const MIB: u64 = 1024 * 1024;
    let bytes = match vram_bytes {
        Some(v) if device_type == wgpu::DeviceType::DiscreteGpu => {
            // 2 GiB -> 256 MiB, 4 GiB -> 512 MiB, 8 GiB -> 1024 MiB, 16 GiB -> 2048 MiB.
            (v / 8).clamp(128 * MIB, 2048 * MIB)
        }
        Some(v) => (v / 10).clamp(192 * MIB, 2048 * MIB),
        None => {
            #[cfg(target_arch = "wasm32")]
            {
                if weak { 64 * MIB } else { 256 * MIB }
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                if weak { 256 * MIB } else { 1024 * MIB }
            }
        }
    };
    bytes.min(usize::MAX as u64) as usize
}

/// True when the active adapter is a low-VRAM discrete GPU (<= 3 GiB).
pub fn is_low_vram_global() -> bool {
    GLOBAL_LOW_VRAM.load(Ordering::Relaxed)
}

/// Process-wide GPU memory budget (bytes) for GUI & 3D effect textures.
pub fn gui_vram_budget() -> usize {
    if let Ok(v) = std::env::var("RUSTUDIO_GUI_VRAM_MB") {
        if let Ok(mb) = v.trim().parse::<u64>() {
            return if mb == 0 { usize::MAX } else { (mb as usize).saturating_mul(1024 * 1024) };
        }
    }
    #[cfg(target_os = "android")]
    {
        return android_vram_budgets_for(
            android_total_ram_bytes(),
            rustudio_core::android_ffi::low_memory(),
        )
        .1;
    }
    #[cfg(target_os = "ios")]
    {
        return ios_vram_budgets_for(
            rustudio_core::platform::ios_total_ram_bytes(),
            rustudio_core::ios_ffi::low_memory(),
        )
        .1;
    }
    #[cfg(target_arch = "wasm32")]
    if rustudio_core::rustudio_settings::mobile_ui() {
        return 24 * 1024 * 1024;
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let raw = GLOBAL_VRAM_BYTES.load(Ordering::Relaxed);
        let vram = (raw > 0).then_some(raw);
        let dtype = if GLOBAL_DISCRETE.load(Ordering::Relaxed) {
            wgpu::DeviceType::DiscreteGpu
        } else {
            wgpu::DeviceType::IntegratedGpu
        };
        gui_vram_budget_for(dtype, vram, rustudio_core::rustudio_settings::weak_gpu())
    }
}

/// Process-wide GPU memory budget (bytes) for `WorldGuiPass` mipmap copies.
pub fn world_gui_mips_budget() -> usize {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        // Mobile shares CPU + GPU RAM; sample base textures directly instead of
        // holding duplicate mipmapped copies.
        return 0;
    }
    #[cfg(target_arch = "wasm32")]
    if rustudio_core::rustudio_settings::weak_gpu() {
        // Mobile browsers (especially iOS Safari) run under strict ~350–500 MB
        // process Jetsam limits; skip duplicate mipmapped copies of world GUI /
        // particle textures and sample the base textures directly instead.
        return 0;
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let b = gui_vram_budget();
        if b == usize::MAX { usize::MAX } else { (b / 4).clamp(64 * 1024 * 1024, 256 * 1024 * 1024) }
    }
}

/// Intel's Gen7/Gen7.5/Gen8 graphics (HD 2500/4000, HD 4200-5200 Haswell,
/// HD 5300-6300 and Iris 5100-6200 Broadwell, Bay Trail's unnumbered "HD
/// Graphics"): no Vulkan on Windows, DX12 only on old Haswell drivers.
/// Skylake's HD 5xx and every UHD / Iris Xe / Arc are not old.
pub fn old_intel(vendor: u32, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if vendor != 0x8086 && !lower.contains("intel") {
        return false;
    }
    if lower.contains("uhd") || lower.contains("xe") || lower.contains("arc") {
        return false;
    }
    // Linux names the chip: "Intel(R) HD Graphics 4600 (HSW GT2)", "Mesa
    // Intel(R) HD Graphics 4600 (HSW GT2)", "... (BDW GT2)", "(IVB GT2)".
    for gen in ["(hsw", "(ivb", "(bdw", "(byt", "(chv", "(snb", "(ilk", "hsw gt", "ivb gt", "bdw gt"] {
        if lower.contains(gen) {
            return true;
        }
    }
    if !(lower.contains("hd graphics") || lower.contains("iris")) {
        return false;
    }
    let number: Option<u32> = lower
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .find(|n| *n >= 100);
    match number {
        // "Intel(R) HD Graphics" alone: Bay Trail / Cherry Trail / Ivy Bridge.
        None => lower.contains("hd graphics"),
        Some(n) => (2000..=6300).contains(&n),
    }
}

/// AMD APUs (A-series / E-series Kaveri / Carrizo / Bristol Ridge "Radeon R2..R9
/// Graphics" and Ryzen "Radeon Vega 3..11 / RX Vega 10..11 Graphics"). Some
/// Windows/Vulkan/DX12 drivers report these integrated GPUs with carved-out UMA
/// framebuffers as `DiscreteGpu` or `Other`, bypassing the `IntegratedGpu`
/// check. Discrete Radeon RX/Pro cards and numbered discrete R5/R7/R9 GPUs
/// (e.g. `R7 260X`, `R9 290`, `RX Vega 56/64`, `RX 9070`) are excluded.
pub fn old_amd_apu(vendor: u32, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if vendor != 0x1002 && !lower.contains("amd") && !lower.contains("radeon") {
        return false;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    // Exclude workstation/discrete product families.
    if tokens.iter().any(|&t| matches!(t, "pro" | "fury" | "nano" | "vii" | "instinct" | "firepro" | "frontier")) {
        return false;
    }
    // Vega APUs: "Vega 3", "Vega 6", "Vega 8", "RX Vega 10", "RX Vega 11"
    // (discrete RX Vega cards are 56/64 or unnumbered "RX Vega").
    for w in tokens.windows(2) {
        if w[0] == "vega" {
            if let Ok(n) = w[1].parse::<u32>() {
                if (1..=11).contains(&n) {
                    return true;
                }
            }
        }
    }
    // Pre-Ryzen A-series / E-series APUs: "Radeon (TM) R2..R9 Graphics".
    // Exclude discrete RX cards and discrete numbered R-series ("R7 260X", "R9 290", "R7 200 Series").
    if tokens.contains(&"rx") {
        return false;
    }
    for w in tokens.windows(2) {
        if matches!(w[0], "r2" | "r3" | "r4" | "r5" | "r6" | "r7" | "r8" | "r9") && w[1] == "graphics" {
            return true;
        }
    }
    false
}

/// The limits rustudio asks of `adapter`: wgpu's defaults with 24 sampled
/// textures per stage and 8192-pixel textures where the adapter has them
/// (every Vulkan / DX12 / Metal GPU of the last decade: unchanged), else
/// the same with each limit lowered to what the adapter offers, so the
/// device never fails for a limit (OpenGL's 16 textures, WARP's, ...).
pub fn required_limits(adapter_limits: &wgpu::Limits) -> wgpu::Limits {
    let full = wgpu::Limits {
        max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
        max_texture_dimension_2d: 8192,
        ..wgpu::Limits::default()
    };
    if full.check_limits(adapter_limits) {
        full
    } else {
        full.or_worse_values_from(adapter_limits)
    }
}

/// RUSTUDIO_LOWEND=1 forces weak-GPU mode, =0 turns it off.
pub fn lowend_override() -> Option<bool> {
    match std::env::var("RUSTUDIO_LOWEND").ok()?.trim() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Decide weak-GPU mode for this device and log it under `rustudio::gpu`.
/// Returns whether it is on.
pub fn decide_lowend(caps: &GpuCaps) -> bool {
    GLOBAL_VRAM_BYTES.store(caps.vram_bytes.unwrap_or(0), Ordering::Relaxed);
    GLOBAL_LOW_VRAM.store(caps.is_low_vram(), Ordering::Relaxed);
    GLOBAL_DISCRETE.store(caps.device_type == wgpu::DeviceType::DiscreteGpu, Ordering::Relaxed);
    let reason = caps.weak_reason();
    let forced = lowend_override();
    let on = forced.unwrap_or(reason.is_some());
    let why = match (forced, &reason) {
        (Some(true), _) => "RUSTUDIO_LOWEND=1".to_string(),
        (Some(false), Some(r)) => format!("RUSTUDIO_LOWEND=0 (would be on: {r})"),
        (Some(false), None) => "RUSTUDIO_LOWEND=0".to_string(),
        (None, Some(r)) => r.clone(),
        (None, None) => "capable GPU".to_string(),
    };
    if let Some(vram) = caps.vram_bytes {
        log::info!(
            target: "rustudio::gpu",
            "GPU memory: {} MiB (part textures {} MiB, GUI/FX textures {} MiB, FX mips {} MiB)",
            vram >> 20,
            caps.texture_vram_budget() >> 20,
            gui_vram_budget() >> 20,
            world_gui_mips_budget() >> 20,
        );
    }
    if on {
        log::info!(
            target: "rustudio::gpu",
            "weak-GPU mode on ({why}): Automatic quality from level 1 (no HBAO, sun or light shadows, clouds, grass, depth of field, bloom or scene probe until frame times allow); RUSTUDIO_LOWEND=0 turns it off"
        );
    } else {
        log::info!(target: "rustudio::gpu", "weak-GPU mode off ({why})");
    }
    if !caps.sampled_msaa() {
        log::info!(target: "rustudio::gpu", "no sampled multisample textures ({:?}): 3D view without MSAA", caps.backend);
    }
    if !caps.compute() {
        log::info!(target: "rustudio::gpu", "no compute shaders: skinned meshes drawn at rest");
    }
    if caps.reduced_bindings() {
        log::info!(
            target: "rustudio::gpu",
            "reduced shader bindings ({:?}, {} sampled textures per stage): no local light shadows, scene probe blending or BRDF table (analytic fit)",
            caps.backend, caps.limits.max_sampled_textures_per_shader_stage
        );
    }
    if caps.tight_bindings() {
        log::info!(
            target: "rustudio::gpu",
            "tight shader bindings ({:?}, {}): dropping glass refraction, indoor probe, and voxel occupancy textures to stay <= 13 fragment texture units",
            caps.backend, caps.name
        );
    }
    on
}

/// Rank for picking an adapter: a real GPU before a software one, a native
/// API before OpenGL, discrete before integrated. With
/// WGPU_FORCE_FALLBACK_ADAPTER=1, software adapters rank first.
pub fn adapter_rank(info: &wgpu::AdapterInfo, force_fallback: bool) -> u32 {
    let cpu = info.device_type == wgpu::DeviceType::Cpu
        || info.name.contains("Microsoft Basic Render Driver")
        || info.name.to_ascii_lowercase().contains("llvmpipe");
    let device = match info.device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    };
    let api = if info.backend == wgpu::Backend::Gl { 1 } else { 0 };
    let soft = if cpu != force_fallback { 1 } else { 0 };
    soft * 100 + api * 10 + device
}

/// WGPU_FORCE_FALLBACK_ADAPTER=1: pick the software adapter (WARP on
/// Windows DX12, llvmpipe on Linux) to test it.
pub fn force_fallback() -> bool {
    matches!(std::env::var("WGPU_FORCE_FALLBACK_ADAPTER").ok().as_deref(), Some("1" | "true"))
}

/// The adapters in the order to try them: surface-compatible ones ranked
/// by [`adapter_rank`] (so on Windows a real GPU through OpenGL beats WARP,
/// the only DX12 adapter of an HD 4600 without a DX12 driver).
pub fn rank_adapters(adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>) -> Vec<wgpu::Adapter> {
    let fallback = force_fallback();
    let mut ranked: Vec<(u32, usize, wgpu::Adapter)> = adapters
        .iter()
        .enumerate()
        .filter(|(_, a)| surface.is_none_or(|s| a.is_surface_supported(s)))
        .map(|(i, a)| (adapter_rank(&a.get_info(), fallback), i, a.clone()))
        .collect();
    ranked.sort_by_key(|(rank, i, _)| (*rank, *i));
    ranked.into_iter().map(|(_, _, a)| a).collect()
}

/// OpenGL (`wgpu::Backend::Gl`) serializes every call behind a single
/// `AdapterContext` lock (`wglMakeCurrent` / `eglMakeCurrent`) that panics
/// after 1 s of contention on Windows WGL ("Could not lock adapter context").
/// Off-thread `wgpu` work adds context-switch overhead with no parallelism
/// and risks deadlocking/panicking against slow shader compiles or draws, so
/// callers keep all `wgpu` calls on the main thread when this is true.
pub fn single_context_backend(device: &wgpu::Device) -> bool {
    device.adapter_info().backend == wgpu::Backend::Gl
}

/// OpenGL: GLSL has no `textureLoad` from depth textures (naga's GLSL
/// writer refuses it), so there depth textures are bound as unfilterable
/// float textures (WebGPU allows both for a depth format) and the shaders
/// read `.x` (see [`depth_as_float`]).
pub fn depth_loads_as_float(device: &wgpu::Device) -> bool {
    device.adapter_info().backend == wgpu::Backend::Gl
}

/// OpenGL: wgpu-hal picks a texture's GL target from its layer count, so a
/// one-layer texture meant to be viewed as `texture_2d_array` becomes a
/// GL_TEXTURE_2D and the array view of it reads nothing. Such textures get
/// a second (unused) layer there.
pub fn single_layer_arrays_break(device: &wgpu::Device) -> bool {
    device.adapter_info().backend == wgpu::Backend::Gl
}

/// The sample type for a depth texture binding read with `textureLoad`.
pub fn depth_sample_type(device: &wgpu::Device) -> wgpu::TextureSampleType {
    if depth_loads_as_float(device) {
        wgpu::TextureSampleType::Float { filterable: false }
    } else {
        wgpu::TextureSampleType::Depth
    }
}

/// Devices whose uniform buffer binding limit is under 40 KiB (e.g. WebGL2 on
/// iOS Safari / Apple GPU where `GL_MAX_UNIFORM_BLOCK_SIZE = 16384`) pack
/// `mat_params` into 960 vec4s (15,360 B): 128 material layers + 32² detile
/// noise + 32² Wang tile, instead of 2560 vec4s (40,960 B).
pub fn compact_mat_params(device: &wgpu::Device) -> bool {
    device.limits().max_uniform_buffer_binding_size < 2560 * 16
}

/// `src` for this device: unchanged except on OpenGL, where its depth
/// textures become float ones ([`depth_as_float`]) and each texture keeps
/// one sampler (GLSL combines them; naga refuses a texture sampled with two
/// in one entry point): the materials' low-quality sampler (anisotropy 2)
/// becomes the studs sampler.
pub fn shader_for(device: &wgpu::Device, src: &str) -> String {
    let mut out = if depth_loads_as_float(device) { gl_shader(src) } else { src.to_owned() };
    if device.limits().max_storage_buffers_per_shader_stage == 0 {
        out = rewrite_texture_num_levels(out);
    }
    out
}

fn rewrite_texture_num_levels(src: String) -> String {
    src.replace(
        "f32(textureNumLevels(sky_tex))",
        "(floor(log2(max(f32(textureDimensions(sky_tex).x), 1.0))) + 1.0)",
    )
    .replace(
        "f32(textureNumLevels(indoor_tex))",
        "(floor(log2(max(f32(textureDimensions(indoor_tex).x), 1.0))) + 1.0)",
    )
}

/// [`shader_for`]'s OpenGL rewrite: depth textures become float textures,
/// low-quality material sampling reuses `studs_sampler`, `textureNumLevels`
/// is lowered to `floor(log2(textureDimensions(...).x)) + 1` (naga rejects
/// `Features::TEXTURE_LEVELS` on all OpenGL ES versions including ES 3.2,
/// even when SSBOs are supported), `@invariant` is stripped (OpenGL/GLES
/// never uses a depth prepass, and naga emits illegal `invariant gl_FragCoord;`
/// in fragment shaders sharing a vertex output struct, which PowerVR GLES 3.2
/// rejects), and multisampled textures / `@builtin(sample_index)` are lowered
/// to single-sample because OpenGL / WebGL2 devices never use sampled MSAA
/// (`sampled_msaa() == false`) and WebGL2 contexts often lack
/// `MULTISAMPLED_SHADING`.
pub fn gl_shader(src: &str) -> String {
    rewrite_texture_num_levels(
        depth_as_float(src)
            .replace("@invariant ", "")
            .replace(" @invariant", "")
            .replace("@invariant", "")
            .replace(", low_material_sampler,", ", studs_sampler,")
            .replace("texture_multisampled_2d<f32>", "texture_2d<f32>")
            .replace(", @builtin(sample_index) s: u32", "")
            .replace("vec2<i32>(p.xy), i32(s)", "vec2<i32>(p.xy), 0")
            .replace("textureLoad(ssao_depth_ms, pixel, i)", "textureLoad(ssao_depth_ms, pixel, 0)")
            .replace("textureLoad(ssao_depth_ms, p, sample)", "textureLoad(ssao_depth_ms, p, 0)"),
    )
}

/// Rewrite WGSL's depth textures as float textures: `texture_depth_2d` ->
/// `texture_2d<f32>`, `texture_depth_multisampled_2d` ->
/// `texture_multisampled_2d<f32>`, and each `textureLoad(name, ..)` of one
/// gets `.x` (the depth). Only loads are rewritten: these shaders never
/// sample or compare their depth textures.
pub fn depth_as_float(src: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    for line in src.lines() {
        let line = line.trim_start();
        if !(line.contains(": texture_depth_2d") || line.contains(": texture_depth_multisampled_2d")) {
            continue;
        }
        let Some(var) = line.find("var") else { continue };
        let rest = &line[var + 3..];
        let rest = match rest.strip_prefix('<') {
            Some(r) => &r[r.find('>').map_or(0, |i| i + 1)..],
            None => rest,
        };
        let name = rest.trim_start().split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
        if !name.is_empty() {
            names.push(name.to_owned());
        }
    }
    let mut out = src
        .replace("texture_depth_multisampled_2d", "texture_multisampled_2d<f32>")
        .replace("texture_depth_2d", "texture_2d<f32>");
    for name in &names {
        let mut at = 0;
        while let Some(i) = out[at..].find("textureLoad(") {
            let open = at + i + "textureLoad(".len();
            let arg = out[open..].trim_start();
            let ident_end = arg.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(arg.len());
            if &arg[..ident_end] != name.as_str() {
                at = open;
                continue;
            }
            let mut depth = 1;
            let mut close = open;
            for (j, c) in out[open..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = open + j;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            out.insert_str(close + 1, ".x");
            at = close + 1;
        }
    }
    out
}

/// Poll a wgpu future to completion: on native backends adapter, device
/// and error-scope futures are ready when first polled.
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

/// Pop a wgpu error scope without deadlocking `BrowserWebGpu`.
///
/// On native backends and WebGL2 (`wgpu-core`), `scope.pop()` resolves on the
/// first poll. On `BrowserWebGpu`, `GPUDevice.popErrorScope()` returns a JS
/// Promise that cannot resolve while the main thread blocks, so we hand pending
/// scopes to `spawn_local` and log any error asynchronously.
pub fn pop_error_scope(scope: wgpu::ErrorScopeGuard) -> Option<wgpu::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        block_on(scope.pop())
    }
    #[cfg(target_arch = "wasm32")]
    {
        use std::future::Future as _;
        let mut fut = Box::pin(scope.pop());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(err) => err,
            std::task::Poll::Pending => {
                rustudio_core::task::spawn_local(async move {
                    if let Some(err) = fut.await {
                        log::error!("wgpu async error scope: {err}");
                    }
                });
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, backend: wgpu::Backend, device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.into(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    #[test]
    fn depth_loads_become_float_loads() {
        let src = "@group(0) @binding(0) var depth_tex: texture_depth_2d;\n@group(0) @binding(1) var ms: texture_depth_multisampled_2d;\nfn f(p: vec2<i32>) -> f32 { return textureLoad(depth_tex, p, 0) + textureLoad( ms, max(p, vec2<i32>(0)), i32(1)) + textureLoad(other, p, 0).x; }";
        let out = depth_as_float(src);
        assert!(out.contains("var depth_tex: texture_2d<f32>;"));
        assert!(out.contains("var ms: texture_multisampled_2d<f32>;"));
        assert!(out.contains("textureLoad(depth_tex, p, 0).x + textureLoad( ms, max(p, vec2<i32>(0)), i32(1)).x + textureLoad(other, p, 0).x;"), "{out}");
    }

    #[test]
    fn gl_shader_strips_multisampled_shading() {
        let out = gl_shader(include_str!("shader.wgsl"));
        assert!(!out.contains("sample_index"), "gl_shader left @builtin(sample_index) in WGSL");
        assert!(!out.contains("texture_multisampled_2d"), "gl_shader left texture_multisampled_2d in WGSL");
        assert!(!out.contains("texture_depth_multisampled_2d"), "gl_shader left texture_depth_multisampled_2d in WGSL");
    }

    #[test]
    fn old_intel_names() {
        assert!(old_intel(0x8086, "Intel(R) HD Graphics 4600"));
        assert!(old_intel(0x8086, "Mesa Intel(R) HD Graphics 4600 (HSW GT2)"));
        assert!(old_intel(0x8086, "Intel(R) HD Graphics 5500"));
        assert!(old_intel(0x8086, "Intel(R) Iris(TM) Pro Graphics 5200"));
        assert!(old_intel(0x8086, "Intel(R) HD Graphics"));
        assert!(!old_intel(0x8086, "Intel(R) UHD Graphics 620"));
        assert!(!old_intel(0x8086, "Intel(R) HD Graphics 520"));
        assert!(!old_intel(0x8086, "Intel(R) Iris(R) Xe Graphics"));
        assert!(!old_intel(0x8086, "Intel(R) Arc(TM) A770 Graphics"));
        assert!(!old_intel(0x1002, "AMD Radeon RX 9070"));
    }

    #[test]
    fn old_amd_apu_names() {
        // Pre-Ryzen A-series / Bristol Ridge / Kaveri APUs
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) R7 Graphics"));
        assert!(old_amd_apu(0x1002, "Radeon (TM) R7 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) R5 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) R3 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon R8 Graphics (CARRIZO)"));
        // Ryzen Vega APUs (including RX Vega 10/11 iGPUs)
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) Vega 3 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) Vega 8 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) RX Vega 10 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) RX Vega 11 Graphics"));
        // Discrete AMD GPUs must not be flagged
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX 9070"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX 7900 XTX"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX 580 Series"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX Vega 56"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX Vega 64"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon Pro Vega 20"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon R7 260X"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon R9 290"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon R7 200 Series"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon Graphics (RADV RENOIR)"));
        // Non-AMD GPUs must not be flagged
        assert!(!old_amd_apu(0x8086, "Intel(R) HD Graphics 4600"));
        assert!(!old_amd_apu(0x10de, "NVIDIA GeForce RTX 4090"));

        // Even if a Windows DX12/Vulkan driver misreports an AMD APU as DiscreteGpu
        // with unknown VRAM, weak_reason() must still engage weak-GPU mode.
        let kaveri_misreported = GpuCaps {
            name: "Radeon (TM) R7 Graphics".into(),
            vendor: 0x1002,
            backend: wgpu::Backend::Dx12,
            device_type: wgpu::DeviceType::DiscreteGpu,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
                max_texture_dimension_2d: 8192,
                ..wgpu::Limits::default()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: true,
            vram_bytes: None,
        };
        let reason = kaveri_misreported
            .weak_reason()
            .expect("AMD APU should trigger weak-GPU mode even when misreported as DiscreteGpu");
        assert!(reason.contains("AMD APU"), "{reason}");
    }

    #[test]
    fn a_real_gpu_through_gl_beats_warp() {
        use wgpu::{Backend as B, DeviceType as D};
        let warp = info("Microsoft Basic Render Driver", B::Dx12, D::Cpu);
        let gl = info("Intel(R) HD Graphics 4600", B::Gl, D::IntegratedGpu);
        let dx = info("Intel(R) HD Graphics 4600", B::Dx12, D::IntegratedGpu);
        assert!(adapter_rank(&gl, false) < adapter_rank(&warp, false));
        assert!(adapter_rank(&dx, false) < adapter_rank(&gl, false));
        assert!(adapter_rank(&warp, true) < adapter_rank(&gl, true));
    }

    #[test]
    fn limits_never_exceed_the_adapter() {
        let mut gl = wgpu::Limits::downlevel_defaults();
        gl.max_sampled_textures_per_shader_stage = 16;
        let asked = required_limits(&gl);
        assert!(asked.check_limits(&gl));
        assert_eq!(asked.max_sampled_textures_per_shader_stage, 16);
        // A capable adapter gets exactly what it always got.
        let big = wgpu::Limits { max_sampled_textures_per_shader_stage: 1_000_000, max_texture_dimension_2d: 32768, ..wgpu::Limits::default() }
            .or_better_values_from(&wgpu::Limits::default());
        let asked = required_limits(&big);
        assert_eq!(asked.max_sampled_textures_per_shader_stage, 24);
        assert_eq!(asked.max_texture_dimension_2d, 8192);
    }

    #[test]
    fn low_vram_discrete_triggers_weak_mode_and_tight_budget() {
        const GIB: u64 = 1024 * 1024 * 1024;
        const MIB: usize = 1024 * 1024;
        let mx150 = GpuCaps {
            name: "NVIDIA GeForce MX150".into(),
            vendor: 0x10de,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::DiscreteGpu,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
                max_texture_dimension_2d: 8192,
                ..wgpu::Limits::default()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: true,
            vram_bytes: Some(2 * GIB),
        };
        assert!(mx150.is_low_vram());
        assert!(mx150.weak_reason().unwrap().contains("low VRAM"));
        assert_eq!(mx150.initial_texture_max_dim(), 512);
        let b2 = texture_vram_budget_for(mx150.device_type, mx150.vram_bytes, true);
        assert!(b2 >= 384 * MIB && b2 <= 600 * MIB, "unexpected 2 GiB part budget: {b2}");
        let g2 = gui_vram_budget_for(mx150.device_type, mx150.vram_bytes, true);
        assert_eq!(g2, 256 * MIB);

        let rx9070 = GpuCaps { vram_bytes: Some(16 * GIB), ..mx150.clone() };
        assert!(!rx9070.is_low_vram());
        assert!(rx9070.weak_reason().is_none());
        assert_eq!(rx9070.initial_texture_max_dim(), u32::MAX);
        assert!(texture_vram_budget_for(rx9070.device_type, rx9070.vram_bytes, false) > 4096 * MIB);
    }

    #[test]
    fn integrated_gpu_triggers_weak_mode_even_with_shared_memory() {
        const MIB: u64 = 1024 * 1024;
        let renoir = GpuCaps {
            name: "AMD Radeon Graphics (RADV RENOIR)".into(),
            vendor: 0x1002,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::IntegratedGpu,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
                max_texture_dimension_2d: 8192,
                ..wgpu::Limits::default()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: true,
            vram_bytes: Some(5619 * MIB),
        };
        assert!(!renoir.is_low_vram());
        let reason = renoir.weak_reason().expect("integrated GPU should trigger weak-GPU mode");
        assert!(reason.contains("integrated GPU"), "{reason}");
        assert_eq!(renoir.initial_texture_max_dim(), u32::MAX);

        // Apple Silicon Macs report IntegratedGpu on Metal (vendor 0x106b or 0)
        // and should keep full quality by default.
        let apple_m3 = GpuCaps {
            name: "Apple M3 Max".into(),
            vendor: 0x106b,
            backend: wgpu::Backend::Metal,
            vram_bytes: Some(24 * 1024 * MIB),
            ..renoir.clone()
        };
        assert!(apple_m3.weak_reason().is_none());
        let apple_m1_zero_vendor = GpuCaps {
            name: "Apple M1".into(),
            vendor: 0,
            backend: wgpu::Backend::Metal,
            vram_bytes: Some(10 * 1024 * MIB),
            ..renoir
        };
        assert!(apple_m1_zero_vendor.weak_reason().is_none());
    }

    #[test]
    fn mobile_gpu_renderer_detection() {
        let linux_desktop_ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/158.0.0.0 Safari/537.36";
        let win_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/158.0.0.0 Safari/537.36";

        assert!(is_mobile_gpu_renderer("ANGLE (Qualcomm, Adreno (TM) 610, OpenGL ES 3.2)", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("Adreno (TM) 740", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("ANGLE (ARM, Mali-G710, OpenGL ES 3.2)", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("ANGLE (ARM, Immortalis-G720, OpenGL ES 3.2)", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("PowerVR Rogue GE8320", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("ANGLE (Samsung, Samsung Xclipse 920, OpenGL ES 3.2)", linux_desktop_ua));

        assert!(!is_mobile_gpu_renderer(
            "ANGLE (Qualcomm, Qualcomm(R) Adreno(TM) X1-85 GPU (0x00000000) Direct3D11 vs_5_0 ps_5_0, D3D11)",
            win_ua,
        ));
        assert!(!is_mobile_gpu_renderer("ANGLE (AMD, AMD Radeon RX 9070, OpenGL 4.6)", linux_desktop_ua));
        assert!(!is_mobile_gpu_renderer("none", linux_desktop_ua));
        assert!(!is_mobile_gpu_renderer("webgl2", linux_desktop_ua));
    }

    #[test]
    fn powervr_gles_triggers_tight_bindings() {
        let pvr = GpuCaps {
            name: "ANGLE (Imagination Technologies, PowerVR Rogue GE8320, OpenGL ES 3.2)".into(),
            vendor: 0,
            backend: wgpu::Backend::Gl,
            device_type: wgpu::DeviceType::Other,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: 16,
                ..wgpu::Limits::downlevel_webgl2_defaults()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::empty(),
            r8_storage: false,
            vram_bytes: None,
        };
        assert!(pvr.reduced_bindings());
        assert!(pvr.tight_bindings());

        let mali = GpuCaps {
            name: "ANGLE (ARM, Mali-G57 MC2, OpenGL ES 3.2)".into(),
            ..pvr.clone()
        };
        assert!(mali.reduced_bindings());
        assert!(!mali.tight_bindings());
    }

    #[test]
    fn depth_prepass_disabled_on_mali_and_gles() {
        let base = GpuCaps {
            name: "Mali-G52 MC2".into(),
            vendor: 0x13B5,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::IntegratedGpu,
            limits: wgpu::Limits::default(),
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::all(),
            r8_storage: true,
            vram_bytes: None,
        };
        assert!(!base.use_depth_prepass());

        let gl_desktop = GpuCaps {
            name: "AMD Radeon RX 9070".into(),
            backend: wgpu::Backend::Gl,
            device_type: wgpu::DeviceType::DiscreteGpu,
            ..base.clone()
        };
        assert!(!gl_desktop.use_depth_prepass());

        let vk_desktop = GpuCaps {
            name: "AMD Radeon RX 9070".into(),
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::DiscreteGpu,
            ..base
        };
        assert!(vk_desktop.use_depth_prepass());
    }

    #[test]
    fn android_vram_budgets_scale_for_3gb_budget_vs_12gb_flagship() {
        const MIB: usize = 1024 * 1024;
        const GIB: u64 = 1024 * 1024 * 1024;

        let meminfo_3gb = "MemTotal:        2987652 kB\nMemFree:          412000 kB\n";
        let meminfo_12gb = "MemTotal:       11894272 kB\nMemFree:         4120000 kB\n";
        let ram_3gb = parse_meminfo_total_bytes(meminfo_3gb).expect("3 GB meminfo");
        let ram_12gb = parse_meminfo_total_bytes(meminfo_12gb).expect("12 GB meminfo");
        assert!(ram_3gb < 4 * GIB);
        assert!(ram_12gb > 6 * GIB);

        // 3 GB budget Android (e.g. Poco C71) -> (64 MiB, 32 MiB)
        assert_eq!(android_vram_budgets_for(Some(ram_3gb), false), (64 * MIB, 32 * MIB));
        // 4 GiB boundary -> (64 MiB, 32 MiB)
        assert_eq!(android_vram_budgets_for(Some(4 * GIB), false), (64 * MIB, 32 * MIB));
        // 6 GiB mid-range -> (128 MiB, 64 MiB)
        assert_eq!(android_vram_budgets_for(Some(6 * GIB), false), (128 * MIB, 64 * MIB));
        // 12 GB flagship -> (160 MiB, 96 MiB)
        assert_eq!(android_vram_budgets_for(Some(ram_12gb), false), (160 * MIB, 96 * MIB));
        // OS low_memory override forces budget tier even on 12 GB device
        assert_eq!(android_vram_budgets_for(Some(ram_12gb), true), (64 * MIB, 32 * MIB));
        // Unknown total RAM -> conservative middle ground (96 MiB, 48 MiB)
        assert_eq!(android_vram_budgets_for(None, false), (96 * MIB, 48 * MIB));
    }

    #[test]
    fn ios_vram_budgets_scale_for_2gb_3gb_and_leave_4gb_plus_unchanged() {
        const MIB: usize = 1024 * 1024;
        const MIB64: u64 = 1024 * 1024;

        // 2 GB iPhone 8 / iPad 6 (~1.95–2.0 GiB) -> (64 MiB, 32 MiB)
        assert_eq!(ios_vram_budgets_for(Some(1950 * MIB64), false), (64 * MIB, 32 * MIB));
        assert_eq!(ios_vram_budgets_for(Some(2048 * MIB64), false), (64 * MIB, 32 * MIB));
        // 3 GB iPhone 8 Plus / X / XR (~2.9–3.0 GiB) -> (96 MiB, 48 MiB)
        assert_eq!(ios_vram_budgets_for(Some(2900 * MIB64), false), (96 * MIB, 48 * MIB));
        assert_eq!(ios_vram_budgets_for(Some(3072 * MIB64), false), (96 * MIB, 48 * MIB));
        // 4 GB+ iPhone 11–17 (~3.8–8.0 GiB) -> unchanged (160 MiB, 96 MiB)
        assert_eq!(ios_vram_budgets_for(Some(3800 * MIB64), false), (160 * MIB, 96 * MIB));
        assert_eq!(ios_vram_budgets_for(Some(6144 * MIB64), false), (160 * MIB, 96 * MIB));
        // OS low_memory override forces budget tier even on 6 GB iPhone
        assert_eq!(ios_vram_budgets_for(Some(6144 * MIB64), true), (64 * MIB, 32 * MIB));
        // Unknown RAM -> unchanged standard iOS tier
        assert_eq!(ios_vram_budgets_for(None, false), (160 * MIB, 96 * MIB));
    }

    #[test]
    fn powervr_vulkan_preferred_over_gles_and_rogue_uses_tight_bindings() {
        use wgpu::{Backend as B, DeviceType as D};
        let pvr_vk = info("PowerVR Rogue GE8320", B::Vulkan, D::IntegratedGpu);
        let pvr_gl = info("PowerVR Rogue GE8320", B::Gl, D::IntegratedGpu);
        let dxt_vk = info("PowerVR DXT-48-1536", B::Vulkan, D::IntegratedGpu);
        let dxt_gl = info("PowerVR DXT-48-1536", B::Gl, D::IntegratedGpu);
        let sw = info("llvmpipe", B::Vulkan, D::Cpu);
        // Vulkan must always beat GLES, including on PowerVR (Android EGL
        // `create_window_surface` fails with BadSurface/BadAlloc on PowerVR).
        assert!(adapter_rank(&pvr_vk, false) < adapter_rank(&pvr_gl, false));
        assert!(adapter_rank(&dxt_vk, false) < adapter_rank(&dxt_gl, false));
        assert!(adapter_rank(&pvr_gl, false) < adapter_rank(&sw, false));
        assert!(is_powervr_gpu("PowerVR Rogue GE8320"));
        assert!(is_powervr_gpu("PowerVR DXT-48-1536"));
        assert!(is_powervr_gpu("Imagination GE8300"));
        assert!(!is_powervr_gpu("Mali-G57 MC2"));
        assert!(is_powervr_rogue_gpu("PowerVR Rogue GE8320"));
        assert!(is_powervr_rogue_gpu("Imagination GE8300"));
        assert!(!is_powervr_rogue_gpu("PowerVR DXT-48-1536"));

        let vk_limits = wgpu::Limits {
            max_sampled_textures_per_shader_stage: 16,
            ..wgpu::Limits::downlevel_defaults()
        };
        assert!(skip_pipeline_cache(&pvr_vk, &vk_limits));
        assert!(skip_pipeline_cache(&dxt_vk, &wgpu::Limits::default()));
        assert!(!skip_pipeline_cache(&pvr_gl, &vk_limits));

        let pvr_vk_caps = GpuCaps {
            name: "PowerVR Rogue GE8320".into(),
            vendor: 0x1010,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::IntegratedGpu,
            limits: vk_limits.clone(),
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: false,
            vram_bytes: None,
        };
        assert!(pvr_vk_caps.tight_bindings());

        let dxt_vk_caps = GpuCaps {
            name: "PowerVR DXT-48-1536".into(),
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: 64,
                ..wgpu::Limits::default()
            },
            ..pvr_vk_caps.clone()
        };
        assert!(!dxt_vk_caps.tight_bindings());

        let low_vk_caps = GpuCaps {
            name: "Mali-G52".into(),
            backend: wgpu::Backend::Vulkan,
            limits: vk_limits,
            ..pvr_vk_caps
        };
        assert!(low_vk_caps.tight_bindings());
    }

    #[test]
    fn android_vulkan_blocklist_skips_legacy_adreno_5xx_only() {
        use wgpu::{Backend as B, DeviceType as D};
        assert_eq!(adreno_model_number("Adreno (TM) 504"), Some(504));
        assert_eq!(adreno_model_number("Adreno (TM) 505"), Some(505));
        assert_eq!(adreno_model_number("Adreno (TM) 506"), Some(506));
        assert_eq!(adreno_model_number("Adreno (TM) 509"), Some(509));
        assert_eq!(adreno_model_number("Adreno (TM) 540"), Some(540));
        assert_eq!(adreno_model_number("Adreno(TM) 430"), Some(430));
        assert_eq!(adreno_model_number("Adreno (TM) 610"), Some(610));
        assert_eq!(adreno_model_number("Adreno (TM) 642L"), Some(642));
        assert_eq!(adreno_model_number("Adreno (TM) 740"), Some(740));
        assert_eq!(adreno_model_number("Adreno (TM) 830"), Some(830));
        assert_eq!(adreno_model_number("Qualcomm(R) Adreno(TM) X1-85 GPU"), None);
        assert_eq!(adreno_model_number("Mali-G52 MC2"), None);

        for name in ["Adreno (TM) 504", "Adreno (TM) 505", "Adreno (TM) 506", "Adreno (TM) 509", "Adreno (TM) 540", "Adreno (TM) 430"] {
            let mut vk = info(name, B::Vulkan, D::IntegratedGpu);
            vk.driver = "Qualcomm Technologies Inc. Adreno Vulkan Driver".into();
            assert!(
                android_vulkan_blocklist_reason(&vk).is_some(),
                "{name} on Qualcomm Vulkan should fall back to GLES"
            );
            let gl = info(name, B::Gl, D::IntegratedGpu);
            assert!(
                android_vulkan_blocklist_reason(&gl).is_none(),
                "{name} on GLES must not be blocklisted"
            );
        }

        // Open-source Turnip/Mesa drivers are not affected by Qualcomm's qglinternal bug.
        let mut turnip = info("Turnip Adreno (TM) 530", B::Vulkan, D::IntegratedGpu);
        turnip.driver = "turnip".into();
        assert!(android_vulkan_blocklist_reason(&turnip).is_none());

        // Adreno 6xx/7xx/8xx, X-series, Mali, and PowerVR stay on Vulkan.
        for name in [
            "Adreno (TM) 610",
            "Adreno (TM) 642L",
            "Adreno (TM) 740",
            "Adreno (TM) 830",
            "Qualcomm(R) Adreno(TM) X1-85 GPU",
            "Mali-G52 MC2",
            "PowerVR DXT-48-1536",
        ] {
            let vk = info(name, B::Vulkan, D::IntegratedGpu);
            assert!(
                android_vulkan_blocklist_reason(&vk).is_none(),
                "{name} should remain on Vulkan"
            );
        }
    }
}
