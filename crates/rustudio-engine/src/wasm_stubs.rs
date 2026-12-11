//! Browser (`wasm32`) Web Audio API backend and 3D spatial sound scene.
//! The Luau 745 VM, runtime, reflection, replication, and API domains run natively on WASM.

/// Smoke-tests the embedded Luau 745 VM + Wasm C++ exception handling (`pcall`/`error`).
pub fn luau_smoke_test() -> Result<String, String> {
    let lua = mlua::Lua::new();
    let sum: i64 = lua
        .load("return 40 + 2")
        .eval()
        .map_err(|e| format!("eval failed: {e}"))?;
    let (ok, msg): (bool, String) = lua
        .load(r#"return pcall(function() error("boom") end)"#)
        .eval()
        .map_err(|e| format!("pcall failed: {e}"))?;
    let clk: f64 = lua
        .load("return os.clock()")
        .eval()
        .map_err(|e| format!("os.clock failed: {e}"))?;
    Ok(format!("sum={sum}, pcall_ok={ok}, err={msg:?}, clock={clk:.4}"))
}

pub mod audio_dsp {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Settings {
        pub volume: f32,
        pub gain: f32,
        pub pan: f32,
        pub speed: f32,
    }

    impl Default for Settings {
        fn default() -> Self {
            Self {
                volume: 1.0,
                gain: 1.0,
                pan: 0.0,
                speed: 1.0,
            }
        }
    }

    /// Matches Roblox Sound RollOffMode attenuation (`audio_dsp.rs`).
    pub fn rolloff(mode: u32, distance: f32, min: f32, max: f32, scale: f32) -> f32 {
        let min = min.max(0.001);
        let max = max.max(min);
        if distance >= max {
            return 0.0;
        }
        if distance <= min {
            return 1.0;
        }
        let linear = ((max - distance) / (max - min)).clamp(0.0, 1.0);
        let inverse = min / (min + (distance - min) * scale.max(0.0));
        match mode {
            1 => linear,
            2 => linear * linear,
            3 => inverse.min(linear * linear),
            _ => inverse,
        }
    }
}

pub mod audio {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
    use std::sync::Arc;
    use wasm_bindgen::{JsCast as _, JsValue};

    // Re-exported here so downstream crates can reach `wasm_gamepad` via the
    // already-public `rustudio_engine::audio` path without modifying `lib.rs`.
    pub use super::wasm_gamepad;

    static MUTED: AtomicBool = AtomicBool::new(false);
    static MASTER: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

    pub const GRAPH_LATENCY: f64 = 4.0 * 1024.0 / 48000.0;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Region {
        pub play: Option<(f64, f64)>,
        pub looped: Option<(f64, f64)>,
    }

    #[derive(Clone, Debug)]
    pub struct Pcm {
        pub rate: u32,
        pub chans: Vec<Vec<f32>>,
    }

    impl Pcm {
        pub fn len_secs(&self) -> f64 {
            let frames = self.chans.first().map_or(0, Vec::len);
            if self.rate == 0 { 0.0 } else { frames as f64 / self.rate as f64 }
        }

        pub fn bytes(&self) -> usize {
            self.chans
                .iter()
                .map(|c| c.capacity().saturating_mul(std::mem::size_of::<f32>()))
                .sum()
        }
    }

    fn bridge() -> Option<JsValue> {
        let win = web_sys::window()?;
        let obj = js_sys::Reflect::get(&win, &JsValue::from_str("__rswAudio")).ok()?;
        (!obj.is_undefined() && !obj.is_null()).then_some(obj)
    }

    fn call(method: &str, args: &[JsValue]) -> Option<JsValue> {
        let obj = bridge()?;
        let fn_val = js_sys::Reflect::get(&obj, &JsValue::from_str(method)).ok()?;
        let func = fn_val.dyn_into::<js_sys::Function>().ok()?;
        let arr = js_sys::Array::new();
        for a in args {
            arr.push(a);
        }
        func.apply(&obj, &arr).ok()
    }

    /// Fast content hash for Web Audio `AudioBuffer` caching (length + FNV-1a over sampled bytes).
    fn hash_bytes(bytes: &[u8]) -> String {
        let mut h: u64 = 0xcbf29ce484222325 ^ (bytes.len() as u64);
        let step = (bytes.len() / 512).max(1);
        let mut i = 0usize;
        while i < bytes.len() {
            h ^= bytes[i] as u64;
            h = h.wrapping_mul(0x100000001b3);
            i += step;
        }
        for &b in bytes.iter().rev().take(32) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("{:x}_{:x}", bytes.len(), h)
    }

    /// Fast synchronous duration extraction for uncompressed PCM WAV (`RIFF....WAVE`).
    fn wav_duration(bytes: &[u8]) -> Option<f64> {
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return None;
        }
        let mut pos = 12usize;
        let mut byte_rate = 0u32;
        let mut data_len = 0u32;
        while pos + 8 <= bytes.len() {
            let tag = &bytes[pos..pos + 4];
            let sz = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
            let body = pos + 8;
            if tag == b"fmt " && body + 12 <= bytes.len() {
                byte_rate = u32::from_le_bytes(bytes[body + 8..body + 12].try_into().ok()?);
            } else if tag == b"data" {
                data_len = sz as u32;
            }
            pos = body.saturating_add(sz).saturating_add(sz & 1);
        }
        (byte_rate > 0 && data_len > 0).then(|| data_len as f64 / byte_rate as f64)
    }

    pub fn volume_gain(volume: f32) -> f32 {
        volume.max(0.0)
    }

    pub fn muted() -> bool {
        MUTED.load(Relaxed)
    }

    pub fn set_muted_global(on: bool) {
        MUTED.store(on, Relaxed);
        let _ = call("setMuted", &[JsValue::from_bool(on)]);
    }

    pub fn set_master_global(v: f32) {
        let clamped = v.clamp(0.0, 10.0);
        MASTER.store(clamped.to_bits(), Relaxed);
        let _ = call("setMaster", &[JsValue::from_f64(clamped as f64)]);
    }

    pub fn master_volume() -> f32 {
        f32::from_bits(MASTER.load(Relaxed))
    }

    pub fn set_studio_main(v: f32) {
        let _ = call("setStudioMain", &[JsValue::from_f64(v.clamp(0.0, 10.0) as f64)]);
    }

    pub fn decode_pcm(_bytes: &Arc<Vec<u8>>) -> Result<Pcm, String> {
        Err("raw PCM graph decoding not enabled on wasm32".into())
    }

    pub fn probe_duration_secs(bytes: &Arc<Vec<u8>>) -> Result<f64, String> {
        wav_duration(bytes).ok_or_else(|| "audio duration probing not enabled on wasm32".into())
    }

    pub fn graph_demand() -> Option<(usize, usize)> {
        None
    }

    pub fn graph_output(_stereo: &[f32]) {}

    #[derive(Default)]
    pub struct Audio;

    impl Audio {
        pub fn new() -> Self {
            Self
        }

        pub fn play(
            &mut self,
            key: u64,
            bytes: Arc<Vec<u8>>,
            volume: f32,
            speed: f32,
            looped: bool,
            start: f64,
            region: Region,
        ) -> Result<(), String> {
            let hash = hash_bytes(&bytes);
            let u8_arr = js_sys::Uint8Array::from(bytes.as_slice());
            let (ps, pe) = region.play.unwrap_or((-1.0, -1.0));
            let (ls, le) = region.looped.unwrap_or((-1.0, -1.0));
            let _ = call(
                "play",
                &[
                    JsValue::from_str(&key.to_string()),
                    u8_arr.into(),
                    JsValue::from_str(&hash),
                    JsValue::from_f64(volume_gain(volume) as f64),
                    JsValue::from_f64(speed.max(0.01) as f64),
                    JsValue::from_bool(looped),
                    JsValue::from_f64(start.max(0.0)),
                    JsValue::from_f64(ps),
                    JsValue::from_f64(pe),
                    JsValue::from_f64(ls),
                    JsValue::from_f64(le),
                ],
            );
            Ok(())
        }

        pub fn configure(
            &mut self,
            key: u64,
            groups: Vec<(u64, super::audio_dsp::Settings)>,
            settings: super::audio_dsp::Settings,
        ) {
            let group_gain: f32 = groups.iter().map(|(_, g)| g.gain.max(0.0)).product();
            let total_gain = (settings.gain.max(0.0) * group_gain).clamp(0.0, 10.0);
            let _ = call(
                "configure",
                &[
                    JsValue::from_str(&key.to_string()),
                    JsValue::from_f64(total_gain as f64),
                    JsValue::from_f64(settings.pan.clamp(-1.0, 1.0) as f64),
                ],
            );
        }

        pub fn seek(&mut self, key: u64, t: f64) -> bool {
            call("seek", &[JsValue::from_str(&key.to_string()), JsValue::from_f64(t.max(0.0))])
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }

        pub fn stop(&mut self, key: u64) {
            let _ = call("stop", &[JsValue::from_str(&key.to_string())]);
        }

        pub fn stop_all(&mut self) {
            let _ = call("stopAll", &[]);
        }

        pub fn set_master(&mut self, v: f32) {
            set_master_global(v);
        }

        pub fn set_muted(&mut self, on: bool) {
            set_muted_global(on);
        }
        pub fn set_local_muted(&mut self, _on: bool) {}
        pub fn is_local_muted(&self) -> bool {
            false
        }

        pub fn pause(&mut self, key: u64) {
            let _ = call("pause", &[JsValue::from_str(&key.to_string())]);
        }

        pub fn resume(&mut self, key: u64) {
            let _ = call("resume", &[JsValue::from_str(&key.to_string())]);
        }

        pub fn set_volume(&mut self, key: u64, v: f32) {
            let _ = call(
                "setVolume",
                &[JsValue::from_str(&key.to_string()), JsValue::from_f64(volume_gain(v) as f64)],
            );
        }

        pub fn set_speed(&mut self, key: u64, sp: f32) {
            let _ = call(
                "setSpeed",
                &[JsValue::from_str(&key.to_string()), JsValue::from_f64(sp.max(0.01) as f64)],
            );
        }

        pub fn set_looped(&mut self, key: u64, l: bool) {
            let _ = call("setLooped", &[JsValue::from_str(&key.to_string()), JsValue::from_bool(l)]);
        }

        pub fn is_playing(&self, key: u64) -> bool {
            call("isPlaying", &[JsValue::from_str(&key.to_string())])
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }

        pub fn position(&self, key: u64) -> f64 {
            call("position", &[JsValue::from_str(&key.to_string())])
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        }

        pub fn length(bytes: &[u8]) -> Option<f64> {
            let hash = hash_bytes(bytes);
            if let Some(d) = call("durationForHash", &[JsValue::from_str(&hash)]).and_then(|v| v.as_f64()) {
                if d > 0.0 {
                    return Some(d);
                }
            }
            wav_duration(bytes)
        }

        /// The native mixer's cached `length`; the browser keeps durations
        /// by hash already, so this is `length`.
        pub fn length_cached(&mut self, bytes: &std::sync::Arc<Vec<u8>>) -> Option<f64> {
            Self::length(bytes)
        }

        pub fn poll_finished(&mut self) -> Vec<u64> {
            let Some(val) = call("pollFinished", &[]) else { return Vec::new() };
            let Ok(arr) = val.dyn_into::<js_sys::Array>() else { return Vec::new() };
            let mut out = Vec::with_capacity(arr.length() as usize);
            for i in 0..arr.length() {
                if let Some(s) = arr.get(i).as_string() {
                    if let Ok(k) = s.parse::<u64>() {
                        out.push(k);
                    }
                }
            }
            out
        }

        pub fn looped_since_poll(&mut self) -> Vec<(u64, u64)> {
            let Some(val) = call("pollLooped", &[]) else { return Vec::new() };
            let Ok(arr) = val.dyn_into::<js_sys::Array>() else { return Vec::new() };
            let mut out = Vec::with_capacity(arr.length() as usize);
            for i in 0..arr.length() {
                if let Ok(pair) = arr.get(i).dyn_into::<js_sys::Array>() {
                    if let (Some(ks), Some(cnt)) = (pair.get(0).as_string(), pair.get(1).as_f64()) {
                        if let Ok(k) = ks.parse::<u64>() {
                            out.push((k, cnt.max(1.0) as u64));
                        }
                    }
                }
            }
            out
        }

        pub fn playing_count(&self) -> usize {
            call("playingCount", &[])
                .and_then(|v| v.as_f64())
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(0)
        }

        pub fn playback_loudness(&self, _key: u64) -> f32 {
            0.0
        }
    }
}

pub mod audio_scene {
    use glam::{Mat3, Vec3};
    use rbx_dom_weak::types::{Ref, Variant};
    use rustudio_core::doc::{self, Document};
    use rustudio_core::math::Xform;
    use rustudio_render::scene::{self, xform_of};

    use super::audio_dsp::{rolloff, Settings};

    #[derive(Clone)]
    pub struct RemovedSound {
        pub source: Ref,
        pub id: String,
        pub volume: f32,
        pub speed: f32,
        pub position: f64,
        pub region: super::audio::Region,
        pub groups: Vec<(u64, Settings)>,
        pub settings: Settings,
    }

    fn number(d: &Document, r: Ref, k: &str, default: f32) -> f32 {
        match d.prop(r, k) {
            Some(Variant::Float32(x)) => x,
            Some(Variant::Float64(x)) => x as f32,
            Some(Variant::Int32(x)) => x as f32,
            _ => default,
        }
    }

    fn key(r: Ref) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        r.hash(&mut h);
        h.finish()
    }

    fn world(d: &Document, r: Ref, depth: u8) -> Option<Xform> {
        if depth > 32 {
            return None;
        }
        let c = d.class_of(r)?;
        if c == "Terrain" {
            return Some(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
        }
        if doc::is_a(&c, "Attachment") {
            let local = match d.prop(r, "CFrame") {
                Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
                _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            };
            let parent = d.dom.get_by_ref(r)?.parent();
            let p = world(d, parent, depth + 1).unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
            Some(Xform { pos: p.pos + p.rot * local.pos, rot: p.rot * local.rot })
        } else {
            xform_of(d, r)
        }
    }

    pub fn on_remove(
        d: &Document,
        r: Ref,
        listener: Option<(u32, Option<Xform>, Option<Ref>)>,
    ) -> Option<RemovedSound> {
        if d.class_of(r).as_deref() != Some("Sound")
            || !matches!(d.prop(r, "PlayOnRemove"), Some(Variant::Bool(true)))
        {
            return None;
        }
        let id = match d.prop(r, "SoundId") {
            Some(Variant::ContentId(c)) => c.as_str().to_owned(),
            Some(Variant::Content(c)) => c.as_uri()?.to_owned(),
            Some(Variant::String(s)) => s,
            _ => return None,
        };
        if id.trim().is_empty() {
            return None;
        }
        let camera = d.workspace().and_then(|ws| match d.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(camera)) if camera.is_some() => xform_of(d, camera),
            _ => d.find_child(ws, "Camera").and_then(|camera| xform_of(d, camera)),
        });
        let (cam, right) = camera.map_or((Vec3::ZERO, Vec3::X), |c| (c.pos, c.rot.x_axis));
        let (groups, settings) = settings(d, r, cam, right, listener);
        let region = if matches!(d.prop(r, "PlaybackRegionsEnabled"), Some(Variant::Bool(true))) {
            match d.prop(r, "PlaybackRegion") {
                Some(Variant::NumberRange(n)) => Some((n.min as f64, n.max as f64)),
                _ => None,
            }
        } else {
            None
        };
        Some(RemovedSound {
            source: r,
            id,
            volume: number(d, r, "Volume", 0.5),
            speed: number(d, r, "PlaybackSpeed", 1.0),
            position: number(d, r, "TimePosition", 0.0) as f64,
            region: super::audio::Region { play: region, looped: None },
            groups,
            settings,
        })
    }

    pub fn settings(
        d: &Document,
        r: Ref,
        cam: Vec3,
        right: Vec3,
        listener: Option<(u32, Option<Xform>, Option<Ref>)>,
    ) -> (Vec<(u64, Settings)>, Settings) {
        let (cam, right) = match listener {
            Some((1, Some(cf), _)) => (cf.pos, cf.rot.x_axis),
            Some((mode, _, Some(part))) if mode == 2 || mode == 3 => world(d, part, 0)
                .map(|x| (x.pos, if mode == 3 { x.rot.x_axis } else { right }))
                .unwrap_or((cam, right)),
            _ => (cam, right),
        };
        let mut groups = Vec::new();
        let mut group = match d.prop(r, "SoundGroup") {
            Some(Variant::Ref(g)) => g,
            _ => Ref::none(),
        };
        for _ in 0..32 {
            if d.class_of(group).as_deref() != Some("SoundGroup") {
                break;
            }
            if groups.iter().any(|(id, _)| *id == key(group)) {
                break;
            }
            groups.push((
                key(group),
                Settings {
                    gain: number(d, group, "Volume", 1.0).clamp(0.0, 10.0),
                    ..Settings::default()
                },
            ));
            group = d.dom.get_by_ref(group).map(|i| i.parent()).unwrap_or_else(Ref::none);
        }
        groups.reverse();
        let mut s = Settings::default();
        let parent = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
        let c = d.class_of(parent).unwrap_or_default();
        if doc::is_a(&c, "Attachment") || doc::is_a(&c, "BasePart") {
            if let Some(at) = world(d, parent, 0) {
                let delta = at.pos - cam;
                let distance = delta.length();
                let service = d.find_child(d.dom.root_ref(), "SoundService").unwrap_or_else(Ref::none);
                let scale = number(d, service, "RolloffScale", 1.0);
                s.gain = rolloff(
                    scene::enum_u32(d.prop(r, "RollOffMode")).unwrap_or(0),
                    distance,
                    number(d, r, "RollOffMinDistance", 10.0),
                    number(d, r, "RollOffMaxDistance", 10000.0),
                    scale,
                );
                s.pan = delta.normalize_or_zero().dot(right).clamp(-1.0, 1.0);
            }
        }
        (groups, s)
    }

    pub fn emitter_pos_and_part(d: &Document, r: Ref) -> Option<(Vec3, Ref)> {
        let parent = d.dom.get_by_ref(r)?.parent();
        let c = d.class_of(parent)?;
        if doc::is_a(&c, "BasePart") {
            let xf = world(d, parent, 0)?;
            Some((xf.pos, parent))
        } else if doc::is_a(&c, "Attachment") {
            let xf = world(d, parent, 0)?;
            let mut cur = d.dom.get_by_ref(parent)?.parent();
            for _ in 0..8 {
                if d.class_of(cur).is_some_and(|k| doc::is_a(&k, "BasePart")) {
                    return Some((xf.pos, cur));
                }
                cur = d.dom.get_by_ref(cur)?.parent();
            }
            Some((xf.pos, parent))
        } else {
            None
        }
    }

    pub fn doppler_factor(d: &Document, r: Ref, listener_pos: Vec3, listener_vel: Vec3) -> f32 {
        let Some((emitter_pos, host_part)) = emitter_pos_and_part(d, r) else {
            return 1.0;
        };
        let service = d.find_child(d.dom.root_ref(), "SoundService").unwrap_or_else(Ref::none);
        let doppler_scale = number(d, service, "DopplerScale", 1.0).max(0.0);
        if doppler_scale <= 1e-4 {
            return 1.0;
        }
        let emitter_vel = match d
            .prop(host_part, "AssemblyLinearVelocity")
            .or_else(|| d.prop(host_part, "Velocity"))
        {
            Some(Variant::Vector3(v)) if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() => {
                Vec3::new(v.x, v.y, v.z)
            }
            _ => Vec3::ZERO,
        };
        if listener_vel.length_squared() < 1e-4 && emitter_vel.length_squared() < 1e-4 {
            return 1.0;
        }
        let dir = (emitter_pos - listener_pos).normalize_or_zero();
        if dir == Vec3::ZERO {
            return 1.0;
        }
        let dist_factor = number(d, service, "DistanceFactor", 3.33).max(0.1);
        let c = 340.0 * dist_factor;
        let vl = listener_vel.dot(dir) * doppler_scale;
        let vs = emitter_vel.dot(dir) * doppler_scale;
        (((c + vl).max(c * 0.25)) / ((c + vs).max(c * 0.25))).clamp(0.25, 4.0)
    }

    pub fn apply_occlusion(settings: &mut Settings, occlusion: f32) {
        let occ = occlusion.clamp(0.0, 1.0);
        if occ > 0.01 {
            settings.gain *= 1.0 - 0.5 * occ;
        }
    }
}

/// Browser Gamepad API (`navigator.getGamepads()`) reader using `web_sys::window()`
/// and `js_sys::Reflect` so no extra `web-sys` feature flags are required.
pub mod wasm_gamepad {
    use wasm_bindgen::{JsCast as _, JsValue};

    /// Raw snapshot of one browser `GamepadButton`.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct ButtonSnapshot {
        pub pressed: bool,
        pub value: f32,
    }

    /// Raw snapshot of one connected browser `Gamepad`.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct GamepadSnapshot {
        pub index: u32,
        pub connected: bool,
        pub standard_mapping: bool,
        pub buttons: Vec<ButtonSnapshot>,
        pub axes: Vec<f32>,
    }

    const MAX_GAMEPADS: u32 = 16;
    const MAX_BUTTONS: u32 = 32;
    const MAX_AXES: u32 = 16;

    fn js_len(obj: &JsValue) -> u32 {
        if obj.is_null() || obj.is_undefined() {
            return 0;
        }
        js_sys::Reflect::get(obj, &JsValue::from_str("length"))
            .ok()
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|n| n as u32)
            .unwrap_or(0)
    }

    fn read_buttons(gp: &JsValue) -> Vec<ButtonSnapshot> {
        let Ok(list) = js_sys::Reflect::get(gp, &JsValue::from_str("buttons")) else {
            return Vec::new();
        };
        let len = js_len(&list).min(MAX_BUTTONS);
        let mut buttons = Vec::with_capacity(len as usize);
        let key_pressed = JsValue::from_str("pressed");
        let key_value = JsValue::from_str("value");
        for i in 0..len {
            let Ok(btn) = js_sys::Reflect::get(&list, &JsValue::from(i)) else {
                buttons.push(ButtonSnapshot::default());
                continue;
            };
            if btn.is_null() || btn.is_undefined() {
                buttons.push(ButtonSnapshot::default());
                continue;
            }
            let pressed = js_sys::Reflect::get(&btn, &key_pressed)
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let value = js_sys::Reflect::get(&btn, &key_value)
                .ok()
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0))
                .unwrap_or(if pressed { 1.0 } else { 0.0 });
            buttons.push(ButtonSnapshot { pressed, value });
        }
        buttons
    }

    fn read_axes(gp: &JsValue) -> Vec<f32> {
        let Ok(list) = js_sys::Reflect::get(gp, &JsValue::from_str("axes")) else {
            return Vec::new();
        };
        let len = js_len(&list).min(MAX_AXES);
        let mut axes = Vec::with_capacity(len as usize);
        for i in 0..len {
            let raw = js_sys::Reflect::get(&list, &JsValue::from(i))
                .ok()
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-1.0, 1.0))
                .unwrap_or(0.0);
            axes.push(raw);
        }
        axes
    }

    /// Polls `navigator.getGamepads()` and returns snapshots for all connected
    /// gamepads. Safely returns an empty list if unavailable or blocked by
    /// permissions policy.
    pub fn poll_gamepads() -> Vec<GamepadSnapshot> {
        let Some(win) = web_sys::window() else {
            return Vec::new();
        };
        let Ok(nav) = js_sys::Reflect::get(&win, &JsValue::from_str("navigator")) else {
            return Vec::new();
        };
        if nav.is_null() || nav.is_undefined() {
            return Vec::new();
        }
        let Ok(get_val) = js_sys::Reflect::get(&nav, &JsValue::from_str("getGamepads")) else {
            return Vec::new();
        };
        let Ok(get_fn) = get_val.dyn_into::<js_sys::Function>() else {
            return Vec::new();
        };
        let Ok(raw_list) = get_fn.call0(&nav) else {
            return Vec::new();
        };
        let len = js_len(&raw_list).min(MAX_GAMEPADS);
        let mut out = Vec::new();
        let key_connected = JsValue::from_str("connected");
        let key_index = JsValue::from_str("index");
        let key_mapping = JsValue::from_str("mapping");
        for i in 0..len {
            let Ok(gp) = js_sys::Reflect::get(&raw_list, &JsValue::from(i)) else {
                continue;
            };
            if gp.is_null() || gp.is_undefined() {
                continue;
            }
            let connected = js_sys::Reflect::get(&gp, &key_connected)
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !connected {
                continue;
            }
            let index = js_sys::Reflect::get(&gp, &key_index)
                .ok()
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u32)
                .unwrap_or(i);
            let standard_mapping = js_sys::Reflect::get(&gp, &key_mapping)
                .ok()
                .and_then(|v| v.as_string())
                .is_some_and(|m| m == "standard");
            let buttons = read_buttons(&gp);
            let axes = read_axes(&gp);
            if buttons.is_empty() && axes.is_empty() {
                continue;
            }
            out.push(GamepadSnapshot {
                index,
                connected,
                standard_mapping,
                buttons,
                axes,
            });
        }
        out
    }
}
