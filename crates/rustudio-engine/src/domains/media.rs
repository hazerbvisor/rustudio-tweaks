//! Engine API domain: media. See crates/rustudio-engine/src/domains/mod.rs for the hook contract.
//!
//! The Audio* API as a real processing graph: Wires connect pins
//! (GetInputPins / GetOutputPins / GetConnectedWires, Wire.Connected,
//! WiringChanged), AudioPlayers decode their asset and play it, effects
//! process it (media_dsp.rs), AudioEmitters are heard by AudioListeners
//! through their distance / angle curves and panning, AudioAnalyzers measure
//! what reaches them (RmsLevel, PeakLevel, GetSpectrum) and
//! AudioDeviceOutput plays it (audio::graph_output; silent under
//! RUSTUDIO_NO_AUDIO). The graph renders once per frame at 48 kHz.
//!
//! Studio's rules, measured in an offline Studio (checks/parity/media.md):
//! - A wire's validity is decided when its SourceInstance / TargetInstance /
//!   SourceName / TargetName are set: unknown pin, a loop (target already
//!   reaches source, or source == target) and a duplicate of a connected
//!   wire are refused, with an error in Output only when the wire is in the
//!   DataModel at that moment. Parenting doesn't re-check, so wires built
//!   outside the DataModel (or loaded from a file) all connect.
//! - Connected = valid and wire, source and target all in the DataModel.
//! - WiringChanged(connected, pin, wire, other) fires on the source, then on
//!   the target, for every change of Connected.
//! - AudioPlayer: Play() with no asset still sets IsPlaying; the asset loads
//!   (IsReady false → true, TimeLength) and plays then. At the end IsPlaying
//!   turns false without a Changed signal, Ended fires and TimePosition goes
//!   back to the start the next frame; Looping fires Looped per wrap.
//!   Stop() keeps TimePosition.
//!
//! Where Studio has no backend offline (text-to-speech, speech-to-text,
//! recording, voice, video capture), rustudio does what Studio does then:
//! see media_misc.rs.
#![allow(unused_imports, unused_variables)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Content, Enum, Ref, Variant, VariantType};
use rbx_dom_weak::ustr;

use rustudio_core::log::Level;
use crate::audio::Pcm;
use rustudio_core::doc::Document;
use rustudio_core::math::Xform;
use crate::runtime::*;

#[path = "media_dsp.rs"]
pub mod dsp;
#[path = "media_misc.rs"]
mod misc;
#[path = "media_video.rs"]
pub mod video;

use dsp::Buf;

// ------------------------------------------------------------------ tables

/// Classes with pins.
///
/// AudioStreamReader / AudioStreamWriter carry samples through their wires:
/// see "stream pair" below.
pub const WIRABLE: [&str; 29] = [
    "AudioPlayer", "AudioEmitter", "AudioListener", "AudioAnalyzer", "AudioRecorder",
    "AudioFader", "AudioDeviceInput", "AudioDeviceOutput", "AudioChannelMixer",
    "AudioChannelSplitter", "AudioChorus", "AudioCompressor", "AudioDistortion", "AudioEcho",
    "AudioEqualizer", "AudioFilter", "AudioFlanger", "AudioGate", "AudioLimiter",
    "AudioPitchShifter", "AudioReverb", "AudioTremolo", "AudioWindSynthesizer",
    "AudioSpeechToText", "AudioTextToSpeech", "VideoPlayer", "VideoDisplay",
    "AudioStreamReader", "AudioStreamWriter",
];

const MIXER_IN: [&str; 13] = [
    "BackLeft", "BackRight", "Center", "Input", "Left", "Right", "Sub", "SurroundLeft",
    "SurroundRight", "TopBackLeft", "TopBackRight", "TopLeft", "TopRight",
];
const SPLITTER_OUT: [&str; 13] = [
    "BackLeft", "BackRight", "Center", "Left", "Output", "Right", "Sub", "SurroundLeft",
    "SurroundRight", "TopBackLeft", "TopBackRight", "TopLeft", "TopRight",
];

/// (input pins, output pins), as Studio lists them (sorted).
pub fn pins(class: &str) -> (&'static [&'static str], &'static [&'static str]) {
    const IN: &[&str] = &["Input"];
    const OUT: &[&str] = &["Output"];
    const NONE: &[&str] = &[];
    match class {
        "AudioPlayer" | "AudioListener" | "AudioDeviceInput" | "AudioWindSynthesizer"
        | "AudioTextToSpeech" | "VideoPlayer" | "AudioStreamWriter" => (NONE, OUT),
        "AudioEmitter" | "AudioAnalyzer" | "AudioRecorder" | "AudioDeviceOutput"
        | "AudioSpeechToText" | "VideoDisplay" | "AudioStreamReader" => (IN, NONE),
        "AudioChannelMixer" => (&MIXER_IN, OUT),
        "AudioChannelSplitter" => (IN, &SPLITTER_OUT),
        "AudioCompressor" => (&["Input", "Sidechain"], OUT),
        c if WIRABLE.contains(&c) => (IN, OUT),
        _ => (NONE, NONE),
    }
}

/// Studio's ranges (setter clamps), measured by writing ±1e9.
const CLAMPS: &[(&str, &str, f32, f32)] = &[
    ("AudioCompressor", "Attack", 0.0001, 0.5),
    ("AudioCompressor", "MakeupGain", -30.0, 30.0),
    ("AudioCompressor", "Ratio", 1.0, 50.0),
    ("AudioCompressor", "Release", 0.01, 5.0),
    ("AudioCompressor", "Threshold", -60.0, 0.0),
    ("AudioFlanger", "Depth", 0.01, 1.0),
    ("AudioFlanger", "Mix", 0.0, 1.0),
    ("AudioFlanger", "Rate", 0.0, 20.0),
    ("AudioChorus", "Depth", 0.0, 1.0),
    ("AudioChorus", "Mix", 0.0, 1.0),
    ("AudioChorus", "Rate", 0.0, 20.0),
    ("AudioWindSynthesizer", "Volume", 0.0, 3.0),
    ("AudioReverb", "DecayRatio", 0.1, 1.0),
    ("AudioReverb", "DecayTime", 0.1, 20.0),
    ("AudioReverb", "Density", 0.1, 1.0),
    ("AudioReverb", "Diffusion", 0.1, 1.0),
    ("AudioReverb", "DryLevel", -80.0, 20.0),
    ("AudioReverb", "EarlyDelayTime", 0.0, 0.3),
    ("AudioReverb", "HighCutFrequency", 20.0, 20000.0),
    ("AudioReverb", "LateDelayTime", 0.0, 0.1),
    ("AudioReverb", "LowShelfFrequency", 20.0, 20000.0),
    ("AudioReverb", "LowShelfGain", -36.0, 12.0),
    ("AudioReverb", "ReferenceFrequency", 20.0, 20000.0),
    ("AudioReverb", "WetLevel", -80.0, 20.0),
    ("AudioPitchShifter", "Pitch", 0.5, 2.0),
    ("AudioEqualizer", "HighGain", -80.0, 10.0),
    ("AudioEqualizer", "LowGain", -80.0, 10.0),
    ("AudioEqualizer", "MidGain", -80.0, 10.0),
    ("AudioEcho", "DelayTime", 0.001, 5.0),
    ("AudioEcho", "DryLevel", -80.0, 10.0),
    ("AudioEcho", "Feedback", 0.0, 1.0),
    ("AudioEcho", "RampTime", 0.0, 60000.0),
    ("AudioEcho", "WetLevel", -80.0, 10.0),
    ("AudioGate", "Attack", 0.001, 5.0),
    ("AudioGate", "Release", 0.001, 5.0),
    ("AudioTremolo", "Depth", 0.0, 1.0),
    ("AudioTremolo", "Duty", 0.0, 1.0),
    ("AudioTremolo", "Frequency", 0.0, 20.0),
    ("AudioTremolo", "Shape", 0.0, 1.0),
    ("AudioTremolo", "Skew", -1.0, 1.0),
    ("AudioTremolo", "Square", 0.0, 1.0),
    ("AudioFader", "Volume", 0.0, 3.0),
    ("AudioLimiter", "MaxLevel", -12.0, 0.0),
    ("AudioLimiter", "Release", 0.001, 1.0),
    ("AudioTextToSpeech", "Pitch", -12.0, 12.0),
    ("AudioTextToSpeech", "PlaybackSpeed", 0.0, 20.0),
    ("AudioTextToSpeech", "Speed", 0.5, 2.0),
    ("AudioTextToSpeech", "Volume", 0.0, 3.0),
    ("AudioDistortion", "Level", 0.0, 1.0),
    ("AudioPlayer", "Volume", 0.0, 10.0),
    ("AudioPlayer", "PlaybackSpeed", 0.0, 20.0),
    ("AudioFilter", "Frequency", 20.0, 22000.0),
    ("AudioFilter", "Gain", -30.0, 30.0),
    ("AudioFilter", "Q", 0.1, 10.0),
    ("AudioDeviceInput", "Volume", 0.0, 3.0),
];

/// NumberRange setters: (class, property, lowest, highest).
const RANGE_CLAMPS: &[(&str, &str, f32, f32)] = &[
    ("AudioGate", "Threshold", -80.0, 30.0),
    ("AudioEqualizer", "MidRange", 200.0, 20000.0),
];

/// Studio's defaults, for parameters the reflection database may lack.
const DEFAULTS: &[(&str, &str, f32)] = &[
    ("AudioChorus", "Depth", 0.45), ("AudioChorus", "Mix", 0.85), ("AudioChorus", "Rate", 5.0),
    ("AudioFlanger", "Depth", 0.45), ("AudioFlanger", "Mix", 0.85), ("AudioFlanger", "Rate", 5.0),
    ("AudioCompressor", "Attack", 0.1), ("AudioCompressor", "MakeupGain", 0.0),
    ("AudioCompressor", "Ratio", 40.0), ("AudioCompressor", "Release", 0.1),
    ("AudioCompressor", "Threshold", -40.0),
    ("AudioDistortion", "Level", 0.5),
    ("AudioEcho", "DelayTime", 1.0), ("AudioEcho", "DryLevel", 0.0), ("AudioEcho", "Feedback", 0.5),
    ("AudioEcho", "RampTime", 0.0), ("AudioEcho", "WetLevel", 0.0),
    ("AudioEqualizer", "HighGain", 0.0), ("AudioEqualizer", "LowGain", 0.0), ("AudioEqualizer", "MidGain", 0.0),
    ("AudioFilter", "Frequency", 2000.0), ("AudioFilter", "Gain", 0.0), ("AudioFilter", "Q", 0.707),
    ("AudioGate", "Attack", 0.01), ("AudioGate", "Release", 0.1),
    ("AudioLimiter", "MaxLevel", 0.0), ("AudioLimiter", "Release", 0.01),
    ("AudioPitchShifter", "Pitch", 1.25),
    ("AudioReverb", "DecayRatio", 0.5), ("AudioReverb", "DecayTime", 1.5), ("AudioReverb", "Density", 1.0),
    ("AudioReverb", "Diffusion", 1.0), ("AudioReverb", "DryLevel", 0.0), ("AudioReverb", "EarlyDelayTime", 0.02),
    ("AudioReverb", "HighCutFrequency", 20000.0), ("AudioReverb", "LateDelayTime", 0.04),
    ("AudioReverb", "LowShelfFrequency", 250.0), ("AudioReverb", "LowShelfGain", 0.0),
    ("AudioReverb", "ReferenceFrequency", 5000.0), ("AudioReverb", "WetLevel", -6.0),
    ("AudioTremolo", "Depth", 1.0), ("AudioTremolo", "Duty", 0.5), ("AudioTremolo", "Frequency", 5.0),
    ("AudioTremolo", "Shape", 0.0), ("AudioTremolo", "Skew", 0.0), ("AudioTremolo", "Square", 0.0),
    ("AudioFader", "Volume", 1.0),
    ("AudioWindSynthesizer", "Volume", 1.0),
    ("AudioPlayer", "Volume", 1.0), ("AudioPlayer", "PlaybackSpeed", 1.0),
    ("AudioDeviceInput", "Volume", 1.0),
];

fn default_f(class: &str, k: &str) -> f32 {
    DEFAULTS.iter().find(|(c, p, _)| *c == class && *p == k).map_or(0.0, |x| x.2)
}

// --------------------------------------------------------- property access

fn pf(d: &Document, r: Ref, k: &str, def: f32) -> f32 {
    match d.prop(r, k) {
        Some(Variant::Float32(f)) => f,
        Some(Variant::Float64(f)) => f as f32,
        Some(Variant::Int32(i)) => i as f32,
        Some(Variant::Int64(i)) => i as f32,
        _ => def,
    }
}
fn pd(d: &Document, r: Ref, k: &str, def: f64) -> f64 {
    match d.prop(r, k) {
        Some(Variant::Float32(f)) => f as f64,
        Some(Variant::Float64(f)) => f,
        Some(Variant::Int32(i)) => i as f64,
        _ => def,
    }
}
fn pb(d: &Document, r: Ref, k: &str, def: bool) -> bool {
    match d.prop(r, k) {
        Some(Variant::Bool(b)) => b,
        _ => def,
    }
}
fn pe(d: &Document, r: Ref, k: &str, def: u32) -> u32 {
    match d.prop(r, k) {
        Some(Variant::Enum(e)) => e.to_u32(),
        _ => def,
    }
}
fn prange(d: &Document, r: Ref, k: &str, def: (f32, f32)) -> (f32, f32) {
    match d.prop(r, k) {
        Some(Variant::NumberRange(n)) => (n.min, n.max),
        _ => def,
    }
}
fn pref(d: &Document, r: Ref, k: &str) -> Option<Ref> {
    match d.prop(r, k) {
        Some(Variant::Ref(x)) if !x.is_none() && d.exists(x) => Some(x),
        _ => None,
    }
}
fn pstr(d: &Document, r: Ref, k: &str) -> String {
    match d.prop(r, k) {
        Some(Variant::String(s)) => s,
        Some(Variant::ContentId(c)) => c.as_str().to_string(),
        Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
        _ => String::new(),
    }
}
fn class_of(d: &Document, r: Ref) -> String {
    d.class_of(r).map(|c| c.to_string()).unwrap_or_default()
}
fn name_of(d: &Document, r: Ref) -> String {
    d.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default()
}

/// In the DataModel (a descendant of the root).
fn in_dm(d: &Document, r: Ref) -> bool {
    let root = d.dom.root_ref();
    let mut cur = r;
    for _ in 0..4096 {
        if cur == root {
            return true;
        }
        match d.dom.get_by_ref(cur) {
            Some(i) => cur = i.parent(),
            None => return false,
        }
        if cur.is_none() {
            return false;
        }
    }
    false
}

/// Effect parameters read straight from the instance.
struct NodeParams<'a> {
    d: &'a Document,
    r: Ref,
    class: &'a str,
}

impl dsp::Params for NodeParams<'_> {
    fn f(&self, k: &str) -> f32 {
        pf(self.d, self.r, k, default_f(self.class, k))
    }
    fn b(&self, k: &str) -> bool {
        pb(self.d, self.r, k, false)
    }
    fn range(&self, k: &str) -> (f32, f32) {
        let def = match (self.class, k) {
            ("AudioEqualizer", "MidRange") => (400.0, 4000.0),
            ("AudioGate", "Threshold") => (-36.0, -24.0),
            _ => (0.0, 0.0),
        };
        prange(self.d, self.r, k, def)
    }
    fn e(&self, k: &str) -> u32 {
        let def = match k {
            "WindowSize" => 1,
            _ => 0,
        };
        pe(self.d, self.r, k, def)
    }
}

// ------------------------------------------------------------------- state

#[derive(Clone, Default)]
struct WireRec {
    valid: bool,
    connected: bool,
    /// Whether the wire is currently listed on its source/target pin (GetConnectedWires).
    on_source: bool,
    on_target: bool,
    /// (source, source pin, target, target pin) while connected.
    ends: Option<(Ref, String, Ref, String)>,
    /// The four properties when validity was last decided: a change made
    /// elsewhere (replication) is re-validated quietly.
    seen: Option<(Option<Ref>, String, Option<Ref>, String)>,
}

/// (target, pin) → [(source, source pin)] over connected wires.
type Inputs = HashMap<(Ref, String), Vec<(Ref, String)>>;

/// A stream node's sample queue, one per channel: written at the back,
/// consumed from the front.
type Ring = Vec<VecDeque<f32>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SinkKind {
    DeviceOutput,
    Analyzer,
    StreamReader,
}

/// The frame's walks over `Media::nodes`, made once per change of it: each
/// node's place in it, and in its order the AudioPlayers, AudioEmitters and
/// sinks (AudioDeviceOutput, AudioAnalyzer, AudioStreamReader).
#[derive(Default)]
struct NodeLists {
    at: rustc_hash::FxHashMap<Ref, usize>,
    players: Vec<Ref>,
    emitters: Vec<Ref>,
    sinks: Vec<(Ref, SinkKind)>,
}

impl NodeLists {
    fn of(nodes: &[(Ref, String)]) -> Self {
        let mut l = NodeLists::default();
        for (i, (r, c)) in nodes.iter().enumerate() {
            l.at.insert(*r, i);
            match c.as_str() {
                "AudioPlayer" => l.players.push(*r),
                "AudioEmitter" => l.emitters.push(*r),
                "AudioDeviceOutput" => l.sinks.push((*r, SinkKind::DeviceOutput)),
                "AudioAnalyzer" => l.sinks.push((*r, SinkKind::Analyzer)),
                "AudioStreamReader" => l.sinks.push((*r, SinkKind::StreamReader)),
                _ => {}
            }
        }
        l
    }

    fn has_output(&self) -> bool {
        self.sinks.iter().any(|(_, kind)| *kind == SinkKind::DeviceOutput)
    }
}

enum Load {
    Fetch(u64, bool),
    Decode(std::sync::mpsc::Receiver<Result<Arc<Pcm>, String>>),
    NextFrame(Arc<Pcm>),
    #[cfg(target_arch = "wasm32")]
    Vfs(bool),
}

enum SoundLoad {
    Fetch(u64, bool),
    Probe(std::sync::mpsc::Receiver<Result<f64, String>>),
    #[cfg(target_arch = "wasm32")]
    Vfs(bool),
}

#[derive(Default)]
struct PlayerState {
    asset: String,
    pcm: Option<Arc<Pcm>>,
    loading: Option<Load>,
    pos: f64,
    playing: bool,
    reset_next: bool,
    failed: bool,
}

#[derive(Default)]
struct AnalyzerState {
    ring: Vec<Vec<f32>>,
    rms: f32,
    peak: f32,
    spectrum: Vec<f32>,
    active: bool,
}

struct Action {
    id: i64,
    target: Ref,
    play: bool,
    at: f64,
}

pub struct Media {
    /// (Fx hashing: looked up for every wire several times a frame.)
    wires: rustc_hash::FxHashMap<Ref, WireRec>,
    wire_order: Vec<Ref>,
    /// Wirable instances (and VideoFrames) in the DataModel at the last scan,
    /// by class. Shared: the step reads it every frame without copying it.
    nodes: Arc<[(Ref, String)]>,
    /// What the frame's walks read off `nodes`, made with it (`NodeLists`).
    lists: Arc<NodeLists>,
    /// Wires in the index at the last scan (with `nodes`: unchanged while
    /// the index is).
    indexed_wires: Vec<Ref>,
    /// Moves whenever what `render` maps the connected wires into can
    /// change: a wire's validity or Connected, its four properties (checked
    /// by `validate`), the wire list, a wire leaving the document. The map
    /// is kept with the number it was made at.
    graph_rev: u64,
    wire_count: usize,
    inputs: Option<(u64, Arc<Inputs>)>,
    /// Sounds in the DataModel's index at the last scan. Kept apart from
    /// `nodes`: a place's thousands of Sounds were copied with it, with
    /// their class names, several times a frame on each side (2 ms a frame
    /// in a large game).
    sounds: Vec<Ref>,
    scanned_at: f64,
    /// Wires and wirable instances, kept from the document's change journal.
    index: Option<rustudio_core::doc::ClassIndex>,
    players: HashMap<Ref, PlayerState>,
    fx: HashMap<Ref, dsp::Fx>,
    wind: HashMap<Ref, dsp::Wind>,
    analyzers: HashMap<Ref, AnalyzerState>,
    /// AudioStreamWriter -> frames written and not yet consumed by the graph.
    writers: HashMap<Ref, Ring>,
    /// AudioStreamReader -> frames received from its Input and not yet Read.
    readers: HashMap<Ref, Ring>,
    /// (emitter, listener) → the L/R gains the last block ended on.
    pans: HashMap<(Ref, Ref), (f32, f32)>,
    access: HashMap<Ref, Vec<i64>>,
    mixer_time: f64,
    carry: f64,
    actions: Vec<Action>,
    next_action: i64,
    /// Last SoundId seen for each Sound, including failed and empty ids.
    sound_assets: HashMap<Ref, String>,
    /// Sounds whose SoundId is probing duration for Sound.Loaded / TimeLength.
    sound_loads: HashMap<Ref, (String, Option<SoundLoad>)>,
    /// Playing sounds whose scripts explicitly read `Sound.PlaybackLoudness`.
    loudness_loads: HashMap<String, Option<Load>>,
    pub misc: misc::MiscState,
}

impl Default for Media {
    fn default() -> Self {
        Media {
            wires: Default::default(),
            wire_order: Vec::new(),
            nodes: Arc::from(Vec::new()),
            lists: Default::default(),
            indexed_wires: Vec::new(),
            graph_rev: 0,
            wire_count: 0,
            inputs: None,
            sounds: Vec::new(),
            scanned_at: f64::NEG_INFINITY,
            index: None,
            players: HashMap::new(),
            fx: HashMap::new(),
            wind: HashMap::new(),
            analyzers: HashMap::new(),
            writers: HashMap::new(),
            readers: HashMap::new(),
            pans: HashMap::new(),
            access: HashMap::new(),
            mixer_time: 0.0,
            carry: 0.0,
            actions: Vec::new(),
            next_action: 1,
            sound_assets: HashMap::new(),
            sound_loads: HashMap::new(),
            loudness_loads: HashMap::new(),
            misc: Default::default(),
        }
    }
}

fn media(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Media>> {
    lua.app_data_mut::<Media>().ok_or_else(|| rt_err("media state missing"))
}

// ------------------------------------------------------------ decoded audio

struct PcmCache {
    entries: HashMap<String, (Arc<Pcm>, u64)>,
    tick: u64,
}

impl PcmCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get(&mut self, id: &str) -> Option<Arc<Pcm>> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(id)?;
        entry.1 = tick;
        Some(entry.0.clone())
    }

    fn total_bytes(&self) -> usize {
        self.entries.values().map(|(p, _)| p.bytes()).sum()
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn remove(&mut self, id: &str) -> Option<Arc<Pcm>> {
        self.entries.remove(id).map(|(p, _)| p)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    fn insert_unbounded(&mut self, id: &str, p: Arc<Pcm>) {
        let tick = self.next_tick();
        self.entries.insert(id.to_string(), (p, tick));
    }

    /// Inserts `p` while enforcing `max_entry` and `max_total` via LRU eviction.
    /// Unused cached entries (`Arc::strong_count == 1`) are evicted oldest-first
    /// before touching actively playing/referenced sounds, keeping active and
    /// recently used cutscene audio intact instead of wiping the whole cache.
    fn insert_bounded(&mut self, id: &str, p: Arc<Pcm>, max_entry: usize, max_total: usize) {
        let entry_bytes = p.bytes();
        if entry_bytes > max_entry {
            return;
        }
        self.entries.remove(id);
        let mut cur_bytes = self.total_bytes();
        if cur_bytes.saturating_add(entry_bytes) > max_total {
            let mut candidates: Vec<(bool, u64, String, usize)> = self
                .entries
                .iter()
                .map(|(k, (v, last_used))| {
                    let in_use = Arc::strong_count(v) > 1;
                    (in_use, *last_used, k.clone(), v.bytes())
                })
                .collect();
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
            for (_in_use, _ts, k, bytes) in candidates {
                if cur_bytes.saturating_add(entry_bytes) <= max_total {
                    break;
                }
                if self.entries.remove(&k).is_some() {
                    cur_bytes = cur_bytes.saturating_sub(bytes);
                }
            }
        }
        let tick = self.next_tick();
        self.entries.insert(id.to_string(), (p, tick));
    }
}

static PCM: Mutex<Option<PcmCache>> = Mutex::new(None);
/// Duration-only cache (8 bytes/entry) for legacy `Sound.TimeLength` / `Loaded`,
/// avoiding decoding every place `Sound` into hundreds of MiB of uncompressed f32 PCM.
static SOUND_LEN: Mutex<Option<HashMap<String, f64>>> = Mutex::new(None);

pub fn pcm_cache_stats() -> (usize, usize) {
    let Ok(g) = PCM.lock() else { return (0, 0) };
    let Some(cache) = g.as_ref() else { return (0, 0) };
    (cache.total_bytes(), cache.len())
}

pub fn clear_pcm_cache() {
    if let Ok(mut g) = PCM.lock() {
        if let Some(cache) = g.as_mut() {
            cache.clear();
        }
    }
}

fn sound_len_cached(id: &str) -> Option<f64> {
    if !audio_allowed(id) {
        return None;
    }
    if let Some(secs) = SOUND_LEN.lock().ok()?.as_ref().and_then(|m| m.get(id).copied()) {
        return Some(secs);
    }
    pcm_cached(id).map(|p| p.len_secs())
}

fn sound_len_store(id: &str, secs: f64) {
    if let Ok(mut g) = SOUND_LEN.lock() {
        g.get_or_insert_with(HashMap::new).insert(id.to_string(), secs);
    }
}

fn pcm_cached(id: &str) -> Option<Arc<Pcm>> {
    if !audio_allowed(id) {
        return None;
    }
    PCM.lock().ok()?.as_mut()?.get(id)
}

fn pcm_store(id: &str, p: Arc<Pcm>) {
    if let Ok(mut g) = PCM.lock() {
        let cache = g.get_or_insert_with(PcmCache::new);
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
            const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
            cache.insert_bounded(id, p, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES);
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            cache.insert_unbounded(id, p);
        }
    }
}

enum Got {
    Ready(Arc<Pcm>),
    Pending(Load),
    Failed(String),
}

enum GotLen {
    Ready(f64),
    Pending(SoundLoad),
    Failed,
}

struct DecodeJob {
    id: String,
    bytes: Arc<Vec<u8>>,
    result: std::sync::mpsc::Sender<Result<Arc<Pcm>, String>>,
}

struct ProbeJob {
    id: String,
    bytes: Arc<Vec<u8>>,
    result: std::sync::mpsc::Sender<Result<f64, String>>,
}

fn decode_jobs() -> &'static std::sync::mpsc::Sender<DecodeJob> {
    static JOBS: std::sync::OnceLock<std::sync::mpsc::Sender<DecodeJob>> = std::sync::OnceLock::new();
    JOBS.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<DecodeJob>();
        let rx = Arc::new(Mutex::new(rx));
        let workers = if cfg!(any(target_os = "ios", target_os = "android")) { 1 } else { 2 };
        // A place can load many SoundIds in one step. Bound the decoding
        // concurrency so a burst cannot spawn a worker per Sound.
        for _ in 0..workers {
            let rx = rx.clone();
            std::thread::spawn(move || loop {
                let job = { rx.lock().unwrap().recv() };
                let Ok(job) = job else { break };
                let decoded = match pcm_cached(&job.id) {
                    Some(p) => Ok(p),
                    None => crate::audio::decode_pcm(&job.bytes).map(|p| {
                        let p = Arc::new(p);
                        pcm_store(&job.id, p.clone());
                        p
                    }),
                };
                let _ = job.result.send(decoded);
            });
        }
        tx
    })
}

thread_local! {
    /// Compressed audio bytes decoded on this (the game) thread since the
    /// frame's media step began.
    static SYNC_DECODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A new frame's game-thread decoding (`take_sync_decode`), at the start of
/// the media step.
fn begin_frame_decodes() {
    SYNC_DECODED.with(|c| c.set(0));
}

/// Whether `len` more compressed bytes fit in this frame's game-thread
/// decoding (`mech::AUDIO_SYNC_DECODE_BYTES`); counts them when they do.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn take_sync_decode(len: usize) -> bool {
    SYNC_DECODED.with(|c| {
        let used = c.get() + len;
        let fits = used <= rustudio_core::mech::AUDIO_SYNC_DECODE_BYTES;
        if fits {
            c.set(used);
        }
        fits
    })
}

fn probe_jobs() -> &'static std::sync::mpsc::Sender<ProbeJob> {
    static JOBS: std::sync::OnceLock<std::sync::mpsc::Sender<ProbeJob>> = std::sync::OnceLock::new();
    JOBS.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<ProbeJob>();
        let rx = Arc::new(Mutex::new(rx));
        let workers = if cfg!(any(target_os = "ios", target_os = "android")) { 1 } else { 2 };
        for _ in 0..workers {
            let rx = rx.clone();
            std::thread::spawn(move || loop {
                let job = { rx.lock().unwrap().recv() };
                let Ok(job) = job else { break };
                let probed = match sound_len_cached(&job.id) {
                    Some(secs) => Ok(secs),
                    None => crate::audio::probe_duration_secs(&job.bytes).map(|secs| {
                        sound_len_store(&job.id, secs);
                        secs
                    }),
                };
                let _ = job.result.send(probed);
            });
        }
        tx
    })
}

fn decode(id: &str, bytes: Arc<Vec<u8>>, eager: bool) -> Got {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (id, bytes, eager);
        return Got::Failed("audio decoding not yet enabled on wasm32".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    // An AudioPlayer's cached asset is ready in the frame it is parented
    // while this frame's decoding on the game thread stays within
    // AUDIO_SYNC_DECODE_BYTES; the rest decode on the workers and arrive a
    // few frames later (a streamed AudioPlayer's 1-2 MB mp3 took 150-200 ms
    // to decode on the game thread, in one frame). Roblox doesn't decode
    // there either: an AudioPlayer's load is handed off and the call
    // returns [verified: matches Roblox]. Legacy Sound readiness is polled
    // by the frame loop.
    // --fixed-dt decodes here so a run repeats frame for frame.
    let sim = rustudio_core::sim_clock::on();
    if !eager && bytes.len() < 1 << 21 {
        return match crate::audio::decode_pcm(&bytes) {
            Ok(p) => {
                let p = Arc::new(p);
                pcm_store(id, p.clone());
                Got::Pending(Load::NextFrame(p))
            }
            Err(e) => Got::Failed(e),
        };
    }
    let sync = if sim { bytes.len() < 1 << 21 } else { eager && take_sync_decode(bytes.len()) };
    if sync {
        return match crate::audio::decode_pcm(&bytes) {
            Ok(p) => {
                let p = Arc::new(p);
                pcm_store(id, p.clone());
                Got::Ready(p)
            }
            Err(e) => Got::Failed(e),
        };
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let job = DecodeJob { id: id.to_owned(), bytes, result: tx };
    match decode_jobs().send(job) {
        Ok(()) => Got::Pending(Load::Decode(rx)),
        Err(_) => Got::Failed("decoder stopped".into()),
    }
    }
}

/// Audio is script-readable (GetWaveformAsync, AudioAnalyzer), and a
/// runtime means scripts run: Roblox content only, unless
/// RUSTUDIO_ALLOW_LOCAL_CONTENT=1 (assets::place_content_allowed). Asked
/// before the PCM cache so cached samples never bypass it (#16).
fn audio_allowed(id: &str) -> bool {
    rustudio_core::assets::place_content_allowed(id, true)
}

fn start_load(id: &str, eager: bool) -> Got {
    if !audio_allowed(id) {
        return Got::Failed("Invalid Asset identifier or not found".into());
    }
    if let Some(p) = pcm_cached(id) {
        return Got::Ready(p);
    }
    if let Some(b) = rustudio_core::studio_vfs::read_uri(id) {
        let got = decode(id, b, eager);
        if !matches!(got, Got::Failed(_)) {
            return got;
        }
    }
    if let Some(a) = rustudio_core::assets::asset_ref(id) {
        return poll_fetch(id, a.id, eager);
    }
    #[cfg(target_arch = "wasm32")]
    if id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://") {
        if rustudio_core::studio_vfs::is_bg_loading() || !rustudio_core::studio_vfs::is_loaded() {
            return Got::Pending(Load::Vfs(eager));
        }
        if id.starts_with("rbxasset://sounds/") && rustudio_core::studio_vfs::ensure_sounds_loading() {
            return Got::Pending(Load::Vfs(eager));
        }
        if let Some(pcm) = builtin_sound_pcm(id) {
            pcm_store(id, pcm.clone());
            return Got::Ready(pcm);
        }
        return Got::Failed(format!("{id}: not in loaded web Studio bundle"));
    }
    if let Some(path) = rustudio_core::assets::resolve(id, None) {
        if let Ok(b) = std::fs::read(&path) {
            let got = decode(id, Arc::new(b), eager);
            if !matches!(got, Got::Failed(_)) {
                return got;
            }
        }
    }
    if let Some(pcm) = builtin_sound_pcm(id) {
        pcm_store(id, pcm.clone());
        return Got::Ready(pcm);
    }
    Got::Failed("Invalid Asset identifier or not found".into())
}

/// Exact Roblox builtin `rbxasset://sounds/*` fallback lengths when Studio's
/// content sound files are absent on disk (adapted from roblox-engine-emulator).
fn builtin_sound_pcm(id: &str) -> Option<Arc<Pcm>> {
    const BUILTINS: &[(&str, u32, usize)] = &[
        ("rbxasset://sounds/action_footsteps_plastic.mp3", 44100, 109440),
        ("rbxasset://sounds/uuhhh.mp3", 44100, 14654),
        ("rbxasset://sounds/action_get_up.mp3", 44100, 25344),
        ("rbxasset://sounds/action_swim.mp3", 44100, 215424),
        ("rbxasset://sounds/action_jump.mp3", 44100, 14976),
        ("rbxasset://sounds/action_jump_land.mp3", 44100, 11520),
        ("rbxasset://sounds/impact_water.mp3", 44100, 104832),
        ("rbxasset://sounds/action_falling.ogg", 100, 1000),
    ];
    let t = id.trim();
    BUILTINS
        .iter()
        .find(|(uri, _, _)| uri.eq_ignore_ascii_case(t))
        .map(|&(_, rate, samples)| {
            Arc::new(Pcm {
                rate,
                chans: vec![vec![0.0; samples]],
            })
        })
}

fn poll_fetch(id: &str, asset: u64, eager: bool) -> Got {
    match rustudio_core::assets::public_prefetch(asset) {
        rustudio_core::assets::Fetch::Ready(b) => decode(id, b, eager),
        rustudio_core::assets::Fetch::Pending => Got::Pending(Load::Fetch(asset, eager)),
        rustudio_core::assets::Fetch::Unavailable(e) => Got::Failed(e),
    }
}

fn poll_load(id: &str, l: Load) -> Got {
    match l {
        Load::Fetch(a, eager) => poll_fetch(id, a, eager),
        Load::NextFrame(p) => Got::Ready(p),
        Load::Decode(rx) => match rx.try_recv() {
            Ok(Ok(p)) => Got::Ready(p),
            Ok(Err(e)) => Got::Failed(e),
            Err(std::sync::mpsc::TryRecvError::Empty) => Got::Pending(Load::Decode(rx)),
            Err(_) => Got::Failed("decoder stopped".into()),
        },
        #[cfg(target_arch = "wasm32")]
        Load::Vfs(eager) => {
            if let Some(b) = rustudio_core::studio_vfs::read_uri(id) {
                decode(id, b, eager)
            } else if rustudio_core::studio_vfs::is_bg_loading() || !rustudio_core::studio_vfs::is_loaded() {
                Got::Pending(Load::Vfs(eager))
            } else {
                Got::Failed(format!("{id}: not in loaded web Studio bundle"))
            }
        }
    }
}

fn probe_len(id: &str, bytes: Arc<Vec<u8>>, eager: bool) -> GotLen {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = eager;
        return match crate::audio::probe_duration_secs(&bytes) {
            Ok(secs) => {
                sound_len_store(id, secs);
                GotLen::Ready(secs)
            }
            Err(_) => GotLen::Failed,
        };
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if (eager || rustudio_core::sim_clock::on()) && bytes.len() < 1 << 21 {
            return match crate::audio::probe_duration_secs(&bytes) {
                Ok(secs) => {
                    sound_len_store(id, secs);
                    GotLen::Ready(secs)
                }
                Err(_) => GotLen::Failed,
            };
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let job = ProbeJob { id: id.to_owned(), bytes, result: tx };
        match probe_jobs().send(job) {
            Ok(()) => GotLen::Pending(SoundLoad::Probe(rx)),
            Err(_) => GotLen::Failed,
        }
    }
}

fn start_sound_len(id: &str, eager: bool) -> GotLen {
    if !audio_allowed(id) {
        return GotLen::Failed;
    }
    if let Some(secs) = sound_len_cached(id) {
        return GotLen::Ready(secs);
    }
    if let Some(b) = rustudio_core::studio_vfs::read_uri(id) {
        return probe_len(id, b, eager);
    }
    if let Some(a) = rustudio_core::assets::asset_ref(id) {
        return poll_sound_fetch(id, a.id, eager);
    }
    #[cfg(target_arch = "wasm32")]
    if id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://") {
        if rustudio_core::studio_vfs::is_bg_loading() || !rustudio_core::studio_vfs::is_loaded() {
            return GotLen::Pending(SoundLoad::Vfs(eager));
        }
        if id.starts_with("rbxasset://sounds/") && rustudio_core::studio_vfs::ensure_sounds_loading() {
            return GotLen::Pending(SoundLoad::Vfs(eager));
        }
        return GotLen::Failed;
    }
    if let Some(path) = rustudio_core::assets::resolve(id, None) {
        return match std::fs::read(&path) {
            Ok(b) => probe_len(id, Arc::new(b), eager),
            Err(_) => GotLen::Failed,
        };
    }
    GotLen::Failed
}

fn poll_sound_fetch(id: &str, asset: u64, eager: bool) -> GotLen {
    match rustudio_core::assets::public_prefetch(asset) {
        rustudio_core::assets::Fetch::Ready(b) => probe_len(id, b, eager),
        rustudio_core::assets::Fetch::Pending => GotLen::Pending(SoundLoad::Fetch(asset, eager)),
        rustudio_core::assets::Fetch::Unavailable(_) => GotLen::Failed,
    }
}

fn poll_sound_len(id: &str, l: SoundLoad) -> GotLen {
    match l {
        SoundLoad::Fetch(a, eager) => poll_sound_fetch(id, a, eager),
        SoundLoad::Probe(rx) => match rx.try_recv() {
            Ok(Ok(secs)) => GotLen::Ready(secs),
            Ok(Err(_)) => GotLen::Failed,
            Err(std::sync::mpsc::TryRecvError::Empty) => GotLen::Pending(SoundLoad::Probe(rx)),
            Err(_) => GotLen::Failed,
        },
        #[cfg(target_arch = "wasm32")]
        SoundLoad::Vfs(eager) => {
            if let Some(b) = rustudio_core::studio_vfs::read_uri(id) {
                probe_len(id, b, eager)
            } else if rustudio_core::studio_vfs::is_bg_loading() || !rustudio_core::studio_vfs::is_loaded() {
                GotLen::Pending(SoundLoad::Vfs(eager))
            } else {
                GotLen::Failed
            }
        }
    }
}

// ------------------------------------------------------------------ hooks

const fn concat<const N: usize>(parts: &[&[(&'static str, &'static str)]]) -> [(&'static str, &'static str); N] {
    let mut out = [("", ""); N];
    let mut k = 0;
    let mut p = 0;
    while p < parts.len() {
        let mut i = 0;
        while i < parts[p].len() {
            out[k] = parts[p][i];
            k += 1;
            i += 1;
        }
        p += 1;
    }
    out
}

const fn per_wirable<const N: usize>(names: &[&'static str]) -> [(&'static str, &'static str); N] {
    let mut out = [("", ""); N];
    let mut i = 0;
    while i < WIRABLE.len() {
        let mut j = 0;
        while j < names.len() {
            out[i * names.len() + j] = (names[j], WIRABLE[i]);
            j += 1;
        }
        i += 1;
    }
    out
}

const WIRE_FNS: [(&str, &str); 87] = per_wirable(&["GetConnectedWires", "GetInputPins", "GetOutputPins"]);

const OWN_FNS: &[(&str, &str)] = &[
    ("Play", "AudioPlayer"),
    ("Stop", "AudioPlayer"),
    ("Cancel", "AudioPlayer"),
    ("GetWaveformAsync", "AudioPlayer"),
    ("GetAngleAttenuation", "AudioEmitter"),
    ("SetAngleAttenuation", "AudioEmitter"),
    ("GetDistanceAttenuation", "AudioEmitter"),
    ("SetDistanceAttenuation", "AudioEmitter"),
    ("GetAudibilityFor", "AudioEmitter"),
    ("GetInteractingListeners", "AudioEmitter"),
    ("GetAngleAttenuation", "AudioListener"),
    ("SetAngleAttenuation", "AudioListener"),
    ("GetDistanceAttenuation", "AudioListener"),
    ("SetDistanceAttenuation", "AudioListener"),
    ("GetAudibilityFor", "AudioListener"),
    ("GetInteractingEmitters", "AudioListener"),
    ("GetSpectrum", "AudioAnalyzer"),
    ("GetGainAt", "AudioFilter"),
    ("Write", "AudioStreamWriter"),
    ("Space", "AudioStreamWriter"),
    ("Read", "AudioStreamReader"),
    ("Peek", "AudioStreamReader"),
    ("GetUserIdAccessList", "AudioDeviceInput"),
    ("SetUserIdAccessList", "AudioDeviceInput"),
    ("GetMixerTime", "SoundService"),
    ("SetInputDevice", "SoundService"),
];

const N_METHODS: usize = WIRE_FNS.len() + OWN_FNS.len() + misc::METHODS.len();
const METHODS_ARR: [(&str, &str); N_METHODS] = concat(&[&WIRE_FNS, OWN_FNS, misc::METHODS]);
pub const METHODS: &[(&str, &str)] = &METHODS_ARR;

const WIRING_EVENTS: [(&str, &str); 29] = per_wirable(&["WiringChanged"]);
const PLAYER_EVENTS: &[(&str, &str)] = &[("Ended", "AudioPlayer"), ("Looped", "AudioPlayer")];
const N_EVENTS: usize = WIRING_EVENTS.len() + PLAYER_EVENTS.len() + misc::EVENTS.len();
const EVENTS_ARR: [(&str, &str); N_EVENTS] = concat(&[&WIRING_EVENTS, PLAYER_EVENTS, misc::EVENTS]);
pub const EVENTS: &[(&str, &str)] = &EVENTS_ARR;

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let class = world(lua).ok().map(|w| class_of(w.d(), this))?;
    if let Some(r) = misc::call(lua, name, this, &class, args) {
        return Some(r);
    }
    let wirable = WIRABLE.contains(&class.as_str());
    let r = match name {
        "GetInputPins" | "GetOutputPins" if wirable => pin_list(lua, this, &class, name == "GetInputPins"),
        "GetConnectedWires" if wirable => connected_wires(lua, this, args),
        "Play" | "Stop" if class == "AudioPlayer" => player_play(lua, this, name == "Play", args),
        "Cancel" if class == "AudioPlayer" => cancel(lua, args),
        "GetWaveformAsync" if class == "AudioPlayer" => waveform(lua, this, args),
        "GetDistanceAttenuation" | "GetAngleAttenuation"
            if matches!(class.as_str(), "AudioEmitter" | "AudioListener") =>
        {
            get_curve(lua, this, name == "GetAngleAttenuation")
        }
        "SetDistanceAttenuation" | "SetAngleAttenuation"
            if matches!(class.as_str(), "AudioEmitter" | "AudioListener") =>
        {
            set_curve(lua, this, &class, name, args)
        }
        "GetAudibilityFor" if matches!(class.as_str(), "AudioEmitter" | "AudioListener") => {
            audibility_call(lua, this, &class, args)
        }
        "GetInteractingListeners" if class == "AudioEmitter" => interacting(lua, this, true),
        "GetInteractingEmitters" if class == "AudioListener" => interacting(lua, this, false),
        "GetSpectrum" if class == "AudioAnalyzer" => get_spectrum(lua, this),
        "GetGainAt" if class == "AudioFilter" => gain_at(lua, this, args),
        "Write" if class == "AudioStreamWriter" => stream_write(lua, this, args),
        "Space" if class == "AudioStreamWriter" => stream_space(lua, this),
        "Read" | "Peek" if class == "AudioStreamReader" => stream_read(lua, this, args, name == "Read"),
        "GetUserIdAccessList" if class == "AudioDeviceInput" => get_access(lua, this),
        "SetUserIdAccessList" if class == "AudioDeviceInput" => set_access(lua, this, args),
        "GetMixerTime" if class == "SoundService" => {
            media(lua).map(|m| one(Value::Number(m.mixer_time)))
        }
        // Studio (2026-11, game and command bar alike).
        "SetInputDevice" if class == "SoundService" => Err(rt_err(
            "The current thread cannot call 'SetInputDevice' (lacking capability InternalTest)",
        )),
        _ => return None,
    };
    Some(r)
}

fn one(v: Value) -> MultiValue {
    let mut m = MultiValue::new();
    m.push_back(v);
    m
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if let Some(v) = misc::prop_get(lua, r, class, key)? {
        return Ok(Some(v));
    }
    Ok(match (class, key) {
        ("Wire", "Connected") => {
            refresh(lua, false)?;
            Some(Value::Boolean(connected_now(lua, r)?))
        }
        ("AudioPlayer", "IsPlaying" | "IsReady" | "TimeLength" | "TimePosition") => {
            ensure_player(lua, r)?;
            let m = media(lua)?;
            let p = m.players.get(&r);
            Some(match key {
                "IsPlaying" => Value::Boolean(p.is_some_and(|p| p.playing)),
                "IsReady" => Value::Boolean(p.is_some_and(|p| p.pcm.is_some())),
                "TimeLength" => Value::Number(p.and_then(|p| p.pcm.as_ref()).map_or(0.0, |x| x.len_secs())),
                _ => Value::Number(p.map_or(0.0, |p| p.pos)),
            })
        }
        ("AudioAnalyzer", "RmsLevel" | "PeakLevel") => {
            let m = media(lua)?;
            let a = m.analyzers.get(&r);
            Some(Value::Number(a.map_or(0.0, |a| if key == "RmsLevel" { a.rms } else { a.peak }) as f64))
        }
        ("AudioStreamReader" | "AudioStreamWriter", "SampleRate") => Some(crate::lua_int(dsp::RATE as i64)),
        ("AudioStreamReader" | "AudioStreamWriter", "SampleFormat") => {
            match crate::ltypes::LEnumItem::from_name("AudioSampleFormat", "Float32") {
                Some(i) => Some(crate::ltypes::enum_value(lua, i)?),
                None => None,
            }
        }
        ("Sound", "MaxDistance") => {
            let w = world(lua)?;
            Some(Value::Number(pf(w.d(), r, "RollOffMaxDistance", 10000.0) as f64))
        }
        ("Sound", "isPlaying") => {
            let w = world(lua)?;
            Some(Value::Boolean(w.input.sound_playing.contains(&r)))
        }
        ("Sound", "PlaybackLoudness") => Some(Value::Number(sound_loudness(lua, r)?)),
        ("Sound", "TimeLength") => Some(Value::Number(sound_length(lua, r)?.unwrap_or(0.0))),
        ("AudioSearchParams", "MaxPageSize") => {
            let w = world(lua)?;
            Some(crate::lua_int(match w.d().prop(r, "MaxPageSize") {
                Some(Variant::Int32(i)) => i as i64,
                _ => 0,
            }))
        }
        ("AudioSearchParams", "SortType") => {
            let v = world(lua)?.d().prop(r, "SortType");
            let item = match v {
                Some(Variant::Enum(e)) => crate::ltypes::LEnumItem::from_value("AudioSortType", e.to_u32()),
                _ => None,
            }
            .or_else(|| crate::ltypes::LEnumItem::from_name("AudioSortType", "Relevance"));
            match item {
                Some(i) => Some(crate::ltypes::enum_value(lua, i)?),
                None => None,
            }
        }
        _ => None,
    })
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    if misc::newindex(lua, r, class, key, value)? {
        return Ok(true);
    }
    // Studio's clamps.
    if let Some((_, _, lo, hi)) = CLAMPS.iter().find(|(c, p, _, _)| *c == class && *p == key) {
        if let Some(n) = crate::ltypes::num(value) {
            let c = if class == "AudioPlayer" && matches!(key, "Volume" | "PlaybackSpeed") && n.is_nan() {
                1.0
            } else {
                (n as f32).clamp(*lo, *hi)
            };
            let Some((canon, dt, ro)) = prop_desc(class, key) else { return Ok(false) };
            if ro {
                return Ok(false);
            }
            let ty = match dt {
                rbx_reflection::DataType::Value(t) => t,
                _ => return Ok(false),
            };
            let v = if ty == VariantType::Float64 { Variant::Float64(c as f64) } else { Variant::Float32(c) };
            store_prop(lua, r, canon, v)?;
            return Ok(true);
        }
    }
    if let Some((_, _, lo, hi)) = RANGE_CLAMPS.iter().find(|(c, p, _, _)| *c == class && *p == key) {
        if let Some(nr) = opt_ud::<crate::ltypes::LNumberRange>(value) {
            let (a, b) = (nr.min.clamp(*lo, *hi), nr.max.clamp(*lo, *hi));
            store_prop(lua, r, key, Variant::NumberRange(rbx_dom_weak::types::NumberRange::new(a, b.max(a))))?;
            return Ok(true);
        }
    }
    match (class, key) {
        ("Wire", "SourceInstance" | "TargetInstance" | "SourceName" | "TargetName") => {
            set_wire_prop(lua, r, key, value)?;
            Ok(true)
        }
        ("AudioPlayer", "Asset" | "AudioContent" | "AssetId") => {
            ensure_player(lua, r)?;
            let Some((canon, dt, _)) = prop_desc(class, key) else { return Ok(false) };
            let existing = world(lua)?.d().prop(r, canon);
            let (ty, en) = match &dt {
                rbx_reflection::DataType::Value(t) => (*t, None),
                _ => return Ok(false),
            };
            let v = lua_to_variant(key, value, ty, en, existing.as_ref())?;
            let uri = match &v {
                Variant::String(s) => s.clone(),
                Variant::ContentId(c) => c.as_str().to_string(),
                Variant::Content(c) => c.as_uri().unwrap_or("").to_string(),
                _ => String::new(),
            };
            {
                let mut w = world(lua)?;
                if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                    i.properties.insert(ustr("Asset"), Variant::String(uri.clone()));
                    i.properties.insert(ustr("AssetId"), Variant::ContentId(uri.clone().into()));
                    i.properties.insert(
                        ustr("AudioContent"),
                        Variant::Content(if uri.is_empty() {
                            rbx_dom_weak::types::Content::none()
                        } else {
                            rbx_dom_weak::types::Content::from(uri.clone())
                        }),
                    );
                }
                w.dm().mark_prop(r, ustr(canon));
                w.record(RepOp::Prop(r, canon.to_string()));
            }
            {
                let mut m = media(lua)?;
                let p = m.players.entry(r).or_default();
                p.pcm = None;
                p.loading = None;
                p.failed = false;
                p.asset.clear();
            }
            {
                let mut w = world(lua)?;
                if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                    i.properties.insert(ustr("IsReady"), Variant::Bool(false));
                    i.properties.insert(ustr("TimeLength"), Variant::Float64(0.0));
                }
                for prop in ["IsReady", "TimeLength", "AssetId", "Asset", "AudioContent"] {
                    w.fire(r, "Changed", vec![Value::String(lua.create_string(prop)?)]);
                    w.fire(r, &format!("Changed:{prop}"), vec![]);
                }
            }
            asset_changed_opts(lua, r, true)?;
            Ok(true)
        }
        ("AudioPlayer", "IsPlaying") => {
            ensure_player(lua, r)?;
            let on = matches!(value, Value::Boolean(true));
            set_playing(lua, r, on)?;
            Ok(true)
        }
        ("AudioPlayer", "TimePosition") => {
            ensure_player(lua, r)?;
            if let Some(n) = crate::ltypes::num(value) {
                if n.is_nan() {
                    return Ok(true);
                }
                if let Some(p) = media(lua)?.players.get_mut(&r) {
                    p.pos = if p.playing { n.max(0.0) } else { n };
                    p.reset_next = false;
                }
            }
            Ok(false)
        }
        ("Sound", "MaxDistance") => {
            let Some(n) = crate::ltypes::num(value) else {
                return Err(rt_err(format!(
                    "Unable to assign property MaxDistance. Number expected, got {}",
                    value.type_name()
                )));
            };
            store_prop(lua, r, "RollOffMaxDistance", Variant::Float32(n as f32))?;
            Ok(true)
        }
        ("Sound", "SoundId" | "AudioContent") => {
            let Some((canon, rbx_reflection::DataType::Value(ty), _)) = prop_desc(class, key) else {
                return Ok(false);
            };
            let old = world(lua)?.d().prop(r, canon);
            let new = lua_to_variant(key, value, ty, None, old.as_ref())?;
            if old.as_ref() != Some(&new) {
                store_prop(lua, r, canon, new)?;
                let (inside, id) = {
                    let w = world(lua)?;
                    let a = pstr(w.d(), r, canon);
                    let id = if a.is_empty() {
                        pstr(w.d(), r, if canon == "SoundId" { "AudioContent" } else { "SoundId" })
                    } else {
                        a
                    };
                    (in_dm(w.d(), r), id)
                };
                // Studio (Edit and Play): a Sound outside the DataModel
                // doesn't load; it does once parented (touch_sound).
                if !inside {
                    clear_sound_asset(lua, r)?;
                } else {
                    let got = if id.starts_with("rbxasset://") {
                        Some(start_sound_len(&id, true))
                    } else {
                        sound_len_cached(&id).map(GotLen::Ready)
                    };
                    update_sound_asset(lua, r, id, got)?;
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn write_acts(class: &str, key: &str) -> bool {
    matches!(
        (class, key),
        ("Wire", "SourceInstance" | "TargetInstance" | "SourceName" | "TargetName")
            | ("AudioPlayer", "Asset" | "AudioContent" | "IsPlaying" | "TimePosition")
            | ("Sound", "SoundId" | "AudioContent" | "MaxDistance")
    ) || CLAMPS.iter().any(|(c, p, _, _)| *c == class && *p == key)
        || misc::write_acts(class, key)
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(Media::default());
    // *Async members yield on the task scheduler as Studio's do: they run,
    // then the calling thread waits a frame before getting the result.
    for name in ASYNC {
        let n = name.to_string();
        let raw = lua.create_function(move |lua, args: MultiValue| {
            rustudio_core::bench::api_timed("call", &n, || checked(lua, call_method(lua, &n, args)))
        })?;
        let f = crate::cmeta::method(lua, name, Some(raw), None, None)?;
        let maker: mlua::Function = lua
            .load(
                "local f = ... return function(...) local r = table.pack(f(...)) task.wait() return table.unpack(r, 1, r.n) end",
            )
            .into_function()?;
        let y: mlua::Function = maker.call(f)?;
        if let Some(mut c) = lua.app_data_mut::<Cache>() {
            c.overrides.insert(name, y);
        }
    }
    Ok(())
}

const ASYNC: &[&str] = &[
    "GetSamplesAtTimesAsync",
    "GetWaveformAsync",
    "CanRecordAsync",
    "GetUnrecordableInstancesAsync",
    "RecordAsync",
    "LoadAsync",
    "IsVoiceEnabledForUserIdAsync",
    "GetChatGroupsAsync",
    "CreateVideoSamplerAsync",
    "SetMockInputAsync",
];

// ------------------------------------------------------------------ wiring

fn pin_list(lua: &Lua, r: Ref, class: &str, input: bool) -> mlua::Result<MultiValue> {
    let (i, o) = pins(class);
    let t = lua.create_sequence_from(if input { i } else { o }.iter().copied())?;
    Ok(one(Value::Table(t)))
}

fn set_wire_prop(lua: &Lua, r: Ref, key: &str, value: &Value) -> mlua::Result<()> {
    let v = match key {
        "SourceInstance" | "TargetInstance" => match value {
            Value::Nil => Variant::Ref(Ref::none()),
            v => match opt_inst(v) {
                Some(x) => {
                    let ok_cls = world(lua)
                        .ok()
                        .map(|w| class_of(w.d(), x))
                        .is_some_and(|c| WIRABLE.contains(&c.as_str()));
                    if ok_cls {
                        Variant::Ref(x)
                    } else {
                        Variant::Ref(Ref::none())
                    }
                }
                None => {
                    return Err(rt_err(format!(
                        "Unable to assign property {key}. Object expected, got {}",
                        value.type_name()
                    )))
                }
            },
        },
        _ => match value {
            Value::String(s) => Variant::String(s.to_str()?.to_string()),
            Value::Number(n) => Variant::String(n.to_string()),
            Value::Integer(n) => Variant::String(n.to_string()),
            v => {
                return Err(rt_err(format!(
                    "Unable to assign property {key}. string expected, got {}",
                    v.type_name()
                )))
            }
        },
    };
    let old = world(lua)?.d().prop(r, key);
    let same = match (&old, &v) {
        (Some(Variant::Ref(a)), Variant::Ref(b)) => a == b,
        (None, Variant::Ref(b)) => b.is_none(),
        (Some(Variant::String(a)), Variant::String(b)) => a == b,
        _ => false,
    };
    let before_ends = wire_ends(world(lua)?.d(), r);
    {
        let mut w = world(lua)?;
        if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
            i.properties.insert(rbx_dom_weak::ustr(key), v);
        }
        w.dm().mark_prop(r, rbx_dom_weak::ustr(key));
        w.record(RepOp::Prop(r, key.to_string()));
    }
    if !same {
        // Adapted from `roblox-engine-emulator` (`src/services/audio.rs::rewired`):
        // fire Changed("Connected") around disconnection and nil-end transitions.
        let (old_on_src, old_on_tgt, old_conn) = media(lua)?
            .wires
            .get(&r)
            .map(|rec| (rec.on_source, rec.on_target, rec.connected))
            .unwrap_or((false, false, false));
        let wire_in = in_dm(world(lua)?.d(), r);
        if wire_in && (old_on_src != old_on_tgt || (before_ends.0.is_none() && before_ends.2.is_none())) {
            let mut w = world(lua)?;
            w.fire(r, "Changed", vec![Value::String(lua.create_string("Connected")?)]);
            w.fire(r, "Changed:Connected", vec![]);
        }
        validate(lua, r, true)?;
        sync_wire_rewired(lua, r, old_conn)?;
        let mut w = world(lua)?;
        w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
        w.fire(r, &format!("Changed:{key}"), vec![]);
    }
    Ok(())
}

fn wire_ends(d: &Document, w: Ref) -> (Option<Ref>, String, Option<Ref>, String) {
    let (s, t) = wire_refs(d, w);
    (s, wire_pin(d, w, rustudio_core::ukey!("SourceName"), "Output").into_owned(), t, wire_pin(d, w, rustudio_core::ukey!("TargetName"), "Input").into_owned())
}

// `wire_ends` without copies: every wire is looked at several times a frame
// (a large game's audio graph: 2 % of its gameplay thread copying names).

/// A wire's SourceInstance and TargetInstance (`pref`).
fn wire_refs(d: &Document, w: Ref) -> (Option<Ref>, Option<Ref>) {
    let end = |k: rbx_dom_weak::Ustr| match d.prop_key(w, k) {
        Some(Variant::Ref(x)) if !x.is_none() && d.exists(x) => Some(x),
        _ => None,
    };
    (end(rustudio_core::ukey!("SourceInstance")), end(rustudio_core::ukey!("TargetInstance")))
}

/// A wire's SourceName / TargetName (`def` unless a string), borrowed when stored.
fn wire_pin<'a>(d: &'a Document, w: Ref, key: rbx_dom_weak::Ustr, def: &'static str) -> std::borrow::Cow<'a, str> {
    match d.dom.get_by_ref(w).and_then(|i| i.properties.get(&key)) {
        Some(Variant::String(s)) => std::borrow::Cow::Borrowed(s.as_str()),
        Some(_) => std::borrow::Cow::Borrowed(def),
        None => match d.prop_key(w, key) {
            Some(Variant::String(s)) => std::borrow::Cow::Owned(s),
            _ => std::borrow::Cow::Borrowed(def),
        },
    }
}

/// Whether the wire's four properties are still `seen`.
fn ends_are(d: &Document, w: Ref, seen: &(Option<Ref>, String, Option<Ref>, String)) -> bool {
    let (s, t) = wire_refs(d, w);
    s == seen.0
        && t == seen.2
        && wire_pin(d, w, rustudio_core::ukey!("SourceName"), "Output") == seen.1.as_str()
        && wire_pin(d, w, rustudio_core::ukey!("TargetName"), "Input") == seen.3.as_str()
}

/// Decides whether a wire may connect (Studio checks this when one of its
/// four properties is set). `loud`: the checks against the connected graph
/// run and errors print (a property write); quiet = discovered wire.
fn validate(lua: &Lua, wire: Ref, loud: bool) -> mlua::Result<()> {
    let (msg, valid, on_source, on_target) = {
        let w = world(lua)?;
        let d = w.d();
        let (s, sn, t, tn) = wire_ends(d, wire);
        let wire_in = in_dm(d, wire);
        let check_end = |inst: Option<Ref>, pin: &str, is_source: bool| -> (bool, bool) {
            let Some(r) = inst else { return (false, true) };
            let cls = class_of(d, r);
            if !WIRABLE.contains(&cls.as_str()) {
                return (false, false);
            }
            let (ins, outs) = pins(&cls);
            let list = if is_source { outs } else { ins };
            if list.contains(&pin) {
                (in_dm(d, r), true)
            } else {
                (false, false)
            }
        };
        let (s_in, s_ok) = check_end(s, &sn, true);
        let (t_in, t_ok) = check_end(t, &tn, false);
        match (s, t) {
            (Some(s), Some(t)) => {
                let (sc, tc) = (class_of(d, s), class_of(d, t));
                let (_, souts) = pins(&sc);
                let (tins, _) = pins(&tc);
                if !WIRABLE.contains(&sc.as_str()) || !WIRABLE.contains(&tc.as_str()) {
                    (None, false, false, false)
                } else if !souts.contains(&sn.as_str()) {
                    let m = (wire_in && loud).then(|| {
                        format!("Invalid Wire Connection: \"{}\" has no \"{sn}\" output pin.", name_of(d, s))
                    });
                    (m, false, false, false)
                } else if !tins.contains(&tn.as_str()) {
                    let m = (wire_in && loud).then(|| {
                        format!("Invalid Wire Connection: \"{}\" has no \"{tn}\" input pin.", name_of(d, t))
                    });
                    (m, false, false, false)
                } else if !loud {
                    (None, true, wire_in && s_in, wire_in && t_in)
                } else if s == t || reaches(lua, d, t, s)? {
                    let m = (wire_in && loud).then(|| {
                        format!(
                            "Invalid Wire Connection: Connecting \"{}\" to \"{}\" would create a loop.",
                            name_of(d, s),
                            name_of(d, t)
                        )
                    });
                    (m, false, false, false)
                } else if duplicate(lua, d, wire, s, &sn, t, &tn)? {
                    let m = (wire_in && loud).then(|| {
                        format!(
                            "Invalid Wire Connection: \"{}\"'s \"{sn}\" pin is already connected to \"{}\"'s \"{tn}\" pin.",
                            name_of(d, s),
                            name_of(d, t)
                        )
                    });
                    (m, false, false, false)
                } else {
                    (None, true, wire_in && s_in, wire_in && t_in)
                }
            }
            _ => {
                // Adapted from `roblox-engine-emulator` (`src/services/audio.rs::status`):
                // a half-connected wire in the DataModel with one valid in-DM end and the
                // other end nil is listed in GetConnectedWires on its valid end.
                let ok = wire_in && s_ok && t_ok;
                (None, false, ok && s_in, ok && t_in)
            }
        }
    };
    if let Some(m) = msg {
        world(lua)?.output.push((Level::Error, m));
    }
    let seen = wire_ends(world(lua)?.d(), wire);
    let mut m = media(lua)?;
    if !m.wires.contains_key(&wire) {
        m.wire_order.push(wire);
    }
    let rec = m.wires.entry(wire).or_default();
    rec.valid = valid;
    rec.on_source = on_source;
    rec.on_target = on_target;
    rec.seen = Some(seen);
    m.graph_rev += 1;
    Ok(())
}

trait MapMsg {
    fn map_msg(self, show: bool) -> (Option<String>, bool);
}
impl MapMsg for (Option<String>, bool) {
    fn map_msg(self, show: bool) -> (Option<String>, bool) {
        (self.0.filter(|_| show), self.1)
    }
}

/// Connected wires leaving `from` (any pin), judged now (a wire parented
/// this frame counts).
fn out_wires(lua: &Lua, d: &Document, from: Ref) -> mlua::Result<Vec<Ref>> {
    let m = media(lua)?;
    Ok(m.wire_order
        .iter()
        .filter(|w| {
            m.wires.get(w).is_some_and(|r| r.valid)
                && pref(d, **w, "SourceInstance") == Some(from)
                && in_dm(d, **w)
                && in_dm(d, from)
                && pref(d, **w, "TargetInstance").is_some_and(|t| in_dm(d, t))
        })
        .copied()
        .collect())
}

/// Whether `to` is reachable from `from` over connected wires.
fn reaches(lua: &Lua, d: &Document, from: Ref, to: Ref) -> mlua::Result<bool> {
    let mut seen = HashSet::new();
    let mut stack = vec![from];
    while let Some(n) = stack.pop() {
        if n == to {
            return Ok(true);
        }
        if !seen.insert(n) {
            continue;
        }
        for w in out_wires(lua, d, n)? {
            if let Some(t) = pref(d, w, "TargetInstance") {
                stack.push(t);
            }
        }
    }
    Ok(false)
}

fn duplicate(lua: &Lua, d: &Document, wire: Ref, s: Ref, sn: &str, t: Ref, tn: &str) -> mlua::Result<bool> {
    for w in out_wires(lua, d, s)? {
        if w == wire {
            continue;
        }
        let (_, wsn, wt, wtn) = wire_ends(d, w);
        if wt == Some(t) && wsn == sn && wtn == tn {
            return Ok(true);
        }
    }
    Ok(false)
}

fn connected_now(lua: &Lua, wire: Ref) -> mlua::Result<bool> {
    let valid = media(lua)?.wires.get(&wire).is_some_and(|w| w.valid);
    if !valid {
        return Ok(false);
    }
    let w = world(lua)?;
    let d = w.d();
    let (s, t) = wire_refs(d, wire);
    Ok(match (s, t) {
        (Some(s), Some(t)) => in_dm(d, wire) && in_dm(d, s) && in_dm(d, t),
        _ => false,
    })
}

/// Brings a wire's Connected and pin-listing state up to date, firing WiringChanged on a change.
fn sync_wire(lua: &Lua, wire: Ref) -> mlua::Result<()> {
    let (now, new_ends, on_src, on_tgt) = {
        let w = world(lua)?;
        let d = w.d();
        let (s, sn, t, tn) = wire_ends(d, wire);
        let wire_in = in_dm(d, wire);
        let valid = media(lua)?.wires.get(&wire).is_some_and(|r| r.valid);
        let check_end = |inst: Option<Ref>, pin: &str, is_source: bool| -> (bool, bool) {
            let Some(r) = inst else { return (false, true) };
            let cls = class_of(d, r);
            if !WIRABLE.contains(&cls.as_str()) {
                return (false, false);
            }
            let (ins, outs) = pins(&cls);
            let list = if is_source { outs } else { ins };
            if list.contains(&pin) { (in_dm(d, r), true) } else { (false, false) }
        };
        let (s_in, s_ok) = check_end(s, &sn, true);
        let (t_in, t_ok) = check_end(t, &tn, false);
        let (on_s, on_t) = match (s, t) {
            (Some(_), Some(_)) => if valid && wire_in { (s_in, t_in) } else { (false, false) },
            _ => {
                let ok = wire_in && s_ok && t_ok;
                (ok && s_in, ok && t_in)
            }
        };
        let now = valid && on_s && on_t;
        let ends = if now { s.zip(t).map(|(s, t)| (s, sn, t, tn)) } else { None };
        (now, ends, on_s, on_t)
    };
    let (prev_conn, prev_ends) = {
        let mut m = media(lua)?;
        let rec = m.wires.entry(wire).or_default();
        rec.on_source = on_src;
        rec.on_target = on_tgt;
        (rec.connected, rec.ends.clone())
    };
    if prev_conn == now && prev_ends == new_ends {
        return Ok(());
    }
    {
        let mut m = media(lua)?;
        m.graph_rev += 1;
        let rec = m.wires.entry(wire).or_default();
        rec.connected = now;
        rec.ends = new_ends.clone();
    }
    let wv = inst_value(lua, wire)?;
    // If previously connected (either disconnecting or reconnecting to different ends), fire disconnect on old ends.
    if prev_conn {
        if let Some((s, sn, t, tn)) = prev_ends {
            let (sv, tv) = (inst_value(lua, s)?, inst_value(lua, t)?);
            let (snv, tnv) = (Value::String(lua.create_string(&sn)?), Value::String(lua.create_string(&tn)?));
            let mut w = world(lua)?;
            w.fire(s, "WiringChanged", vec![Value::Boolean(false), snv, wv.clone(), tv]);
            w.fire(t, "WiringChanged", vec![Value::Boolean(false), tnv, wv.clone(), sv]);
            if !now {
                w.fire(wire, "Changed", vec![Value::String(lua.create_string("Connected")?)]);
                w.fire(wire, "Changed:Connected", vec![]);
            }
        }
    }
    if now {
        if let Some((s, sn, t, tn)) = new_ends {
            let (sv, tv) = (inst_value(lua, s)?, inst_value(lua, t)?);
            let (snv, tnv) = (Value::String(lua.create_string(&sn)?), Value::String(lua.create_string(&tn)?));
            let mut w = world(lua)?;
            w.fire(wire, "Changed", vec![Value::String(lua.create_string("Connected")?)]);
            w.fire(wire, "Changed:Connected", vec![]);
            w.fire(s, "WiringChanged", vec![Value::Boolean(true), snv, wv.clone(), tv]);
            w.fire(t, "WiringChanged", vec![Value::Boolean(true), tnv, wv, sv]);
        }
    }
    Ok(())
}

fn sync_wire_rewired(lua: &Lua, wire: Ref, _old_conn: bool) -> mlua::Result<()> {
    let (now, new_ends, on_src, on_tgt, wire_in, nil_end) = {
        let w = world(lua)?;
        let d = w.d();
        let (s, sn, t, tn) = wire_ends(d, wire);
        let wire_in = in_dm(d, wire);
        let valid = media(lua)?.wires.get(&wire).is_some_and(|r| r.valid);
        let check_end = |inst: Option<Ref>, pin: &str, is_source: bool| -> (bool, bool) {
            let Some(r) = inst else { return (false, true) };
            let cls = class_of(d, r);
            if !WIRABLE.contains(&cls.as_str()) {
                return (false, false);
            }
            let (ins, outs) = pins(&cls);
            let list = if is_source { outs } else { ins };
            if list.contains(&pin) { (in_dm(d, r), true) } else { (false, false) }
        };
        let (s_in, s_ok) = check_end(s, &sn, true);
        let (t_in, t_ok) = check_end(t, &tn, false);
        let (on_s, on_t) = match (s, t) {
            (Some(_), Some(_)) => if valid && wire_in { (s_in, t_in) } else { (false, false) },
            _ => {
                let ok = wire_in && s_ok && t_ok;
                (ok && s_in, ok && t_in)
            }
        };
        let now = valid && on_s && on_t;
        let ends = if now { s.zip(t).map(|(s, t)| (s, sn, t, tn)) } else { None };
        (now, ends, on_s, on_t, wire_in, s.is_none() || t.is_none())
    };
    let (prev_conn, prev_ends) = {
        let mut m = media(lua)?;
        let rec = m.wires.entry(wire).or_default();
        rec.on_source = on_src;
        rec.on_target = on_tgt;
        (rec.connected, rec.ends.clone())
    };
    {
        let mut m = media(lua)?;
        m.graph_rev += 1;
        let rec = m.wires.entry(wire).or_default();
        rec.connected = now;
        rec.ends = new_ends.clone();
    }
    let wv = inst_value(lua, wire)?;
    if prev_conn {
        if let Some((s, sn, t, tn)) = prev_ends {
            let (sv, tv) = (inst_value(lua, s)?, inst_value(lua, t)?);
            let (snv, tnv) = (Value::String(lua.create_string(&sn)?), Value::String(lua.create_string(&tn)?));
            let mut w = world(lua)?;
            w.fire(s, "WiringChanged", vec![Value::Boolean(false), snv, wv.clone(), tv]);
            w.fire(t, "WiringChanged", vec![Value::Boolean(false), tnv, wv.clone(), sv]);
            w.fire(wire, "Changed", vec![Value::String(lua.create_string("Connected")?)]);
            w.fire(wire, "Changed:Connected", vec![]);
        }
    }
    if now {
        if let Some((s, sn, t, tn)) = new_ends {
            let (sv, tv) = (inst_value(lua, s)?, inst_value(lua, t)?);
            let (snv, tnv) = (Value::String(lua.create_string(&sn)?), Value::String(lua.create_string(&tn)?));
            let mut w = world(lua)?;
            w.fire(s, "WiringChanged", vec![Value::Boolean(true), snv, wv.clone(), tv]);
            w.fire(t, "WiringChanged", vec![Value::Boolean(true), tnv, wv, sv]);
            w.fire(wire, "Changed", vec![Value::String(lua.create_string("Connected")?)]);
            w.fire(wire, "Changed:Connected", vec![]);
        }
    }
    if wire_in && nil_end {
        let mut w = world(lua)?;
        w.fire(wire, "Changed", vec![Value::String(lua.create_string("Connected")?)]);
        w.fire(wire, "Changed:Connected", vec![]);
    }
    Ok(())
}

/// Finds wires and audio nodes in the DataModel (at most once per frame
/// unless `force`): wires made by Clone or loaded from a file are only seen
/// this way.
fn refresh(lua: &Lua, force: bool) -> mlua::Result<()> {
    let now = world(lua)?.time;
    {
        let m = media(lua)?;
        if !force && m.scanned_at == now {
            return Ok(());
        }
    }
    // Only what changed in the DataModel since the last scan is visited
    // (doc::ClassIndex): walking every instance each time cost tens of ms a
    // scan in big places, on the server and the client at once.
    let mut index = media(lua)?
        .index
        .take()
        .unwrap_or_else(|| rustudio_core::doc::ClassIndex::new(rustudio_core::doc::Reader::Media));
    // (the same membership as at the last scan: the same lists, kept)
    let (wires, nodes, sounds) = {
        let mut w = world(lua)?;
        let d = w.dm();
        let changed = index.update(d, |c| c == "Wire" || WIRABLE.contains(&c) || matches!(c, "Sound" | "VideoFrame"));
        let mut m = media(lua)?;
        let mut sounds = std::mem::take(&mut m.sounds);
        if changed {
            let mut wires = Vec::new();
            let mut nodes = Vec::new();
            sounds.clear();
            for r in index.list() {
                let Some(i) = d.dom.get_by_ref(*r) else { continue };
                let c = i.class.as_str();
                if c == "Wire" {
                    wires.push(*r);
                } else if c == "Sound" {
                    sounds.push(*r);
                } else {
                    nodes.push((*r, c.to_string()));
                }
            }
            (Some(wires), Some(nodes), sounds)
        } else {
            (None, None, sounds)
        }
    };
    {
        let w = world(lua)?;
        let d = w.d();
        media(lua)?.sound_assets.retain(|r, _| d.exists(*r));
    }
    // Sounds whose SoundId differs from the one last seen (most don't: the
    // stored id is compared in place, without a copy).
    let changed: Vec<(Ref, String)> = {
        let w = world(lua)?;
        let d = w.d();
        let m = media(lua)?;
        let key = rustudio_core::ukey!("SoundId");
        sounds
            .iter()
            .filter(|r| in_dm(d, **r))
            .filter_map(|&r| {
                let seen = m.sound_assets.get(&r).map(String::as_str);
                let stored = d.dom.get_by_ref(r).and_then(|i| match i.properties.get(&key)? {
                    Variant::String(s) => Some(s.as_str()),
                    Variant::ContentId(c) => Some(c.as_str()),
                    Variant::Content(c) => Some(c.as_uri().unwrap_or("")),
                    _ => None,
                });
                match stored {
                    Some(id) if seen == Some(id) => None,
                    Some(id) => Some((r, id.to_string())),
                    None => {
                        let id = pstr(d, r, "SoundId");
                        (seen != Some(id.as_str())).then_some((r, id))
                    }
                }
            })
            .collect()
    };
    for (r, id) in changed {
        update_sound_asset(lua, r, id, None)?;
    }
    let fresh: Vec<Ref> = {
        let mut m = media(lua)?;
        m.index = Some(index);
        m.scanned_at = now;
        if let Some(nodes) = nodes {
            m.lists = Arc::new(NodeLists::of(&nodes));
            m.nodes = nodes.into();
        }
        if let Some(wires) = wires {
            m.indexed_wires = wires;
        }
        m.sounds = sounds;
        m.indexed_wires.iter().filter(|w| !m.wires.contains_key(w)).copied().collect()
    };
    for w in fresh {
        validate(lua, w, false)?;
    }
    Ok(())
}

/// The instance on the far end of the first connected wire into `pin`.
fn wired_source(lua: &Lua, node: Ref, pin: &str) -> mlua::Result<Option<Ref>> {
    let order = media(lua)?.wire_order.clone();
    for w in order {
        if !connected_now(lua, w)? {
            continue;
        }
        let wd = world(lua)?;
        let (s, _, t, tn) = wire_ends(wd.d(), w);
        if t == Some(node) && tn == pin {
            return Ok(s);
        }
    }
    Ok(None)
}

fn connected_wires(lua: &Lua, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let pin = match arg(args, 1) {
        Value::String(s) => s.to_str()?.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Integer(n) => n.to_string(),
        v => {
            return Err(rt_err(format!(
                "Argument 1 missing or nil"
            )))
        }
    };
    refresh(lua, false)?;
    let order = media(lua)?.wire_order.clone();
    let mut out = Vec::new();
    let wd = world(lua)?;
    let d = wd.d();
    let this_class = class_of(d, this);
    let (tins, touts) = pins(&this_class);
    let is_in_pin = tins.contains(&pin.as_str());
    let is_out_pin = touts.contains(&pin.as_str());
    if in_dm(d, this) && (is_in_pin || is_out_pin) {
        let mut cand = Vec::new();
        for w in order {
            if !in_dm(d, w) {
                continue;
            }
            let (s, sn, t, tn) = wire_ends(d, w);
            if is_out_pin && s == Some(this) && sn == pin {
                cand.push((w, true));
            } else if is_in_pin && t == Some(this) && tn == pin {
                cand.push((w, false));
            }
        }
        drop(wd);
        let m = media(lua)?;
        for (w, as_source) in cand {
            let listed = m.wires.get(&w).is_some_and(|rec| if as_source { rec.on_source } else { rec.on_target });
            if listed {
                out.push(w);
            }
        }
    } else {
        drop(wd);
    }
    Ok(one(Value::Table(list(lua, out)?)))
}

// ----------------------------------------------------------------- players

fn ensure_player(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let settled = media(lua)?.players.get(&r).map(|p| p.pcm.is_some() || p.loading.is_some() || p.failed);
    match settled {
        None => {
            media(lua)?.players.insert(r, PlayerState::default());
            // A player from a file or a Clone: its asset loads now (once in
            // the DataModel).
            asset_changed(lua, r)?;
        }
        // Registered outside the DataModel (a fresh Clone that was read
        // before it was parented): it loads when it gets there.
        Some(false) if in_dm(world(lua)?.d(), r) => asset_changed(lua, r)?,
        Some(_) => {}
    }
    Ok(())
}

fn asset_changed(lua: &Lua, r: Ref) -> mlua::Result<()> {
    asset_changed_opts(lua, r, false)
}

fn asset_changed_opts(lua: &Lua, r: Ref, force_defer: bool) -> mlua::Result<()> {
    let (id, auto_load, inside) = {
        let w = world(lua)?;
        let d = w.d();
        let a = pstr(d, r, "Asset");
        let id = if a.is_empty() { pstr(d, r, "AudioContent") } else { a };
        (id, pb(d, r, "AutoLoad", true), in_dm(d, r))
    };
    let (changed, is_playing) = {
        let mut m = media(lua)?;
        let p = m.players.entry(r).or_default();
        let playing = p.playing;
        if p.asset == id && (p.pcm.is_some() || p.loading.is_some() || p.failed) {
            (false, playing)
        } else {
            let had = p.pcm.is_some();
            p.asset = id.clone();
            p.pcm = None;
            p.loading = None;
            p.failed = false;
            (had, playing)
        }
    };
    if changed {
        store_prop(lua, r, "IsReady", Variant::Bool(false))?;
        store_prop(lua, r, "TimeLength", Variant::Float64(0.0))?;
    }
    if id.trim().is_empty() || !inside || (!auto_load && !is_playing) {
        return Ok(());
    }
    let got = match start_load(&id, false) {
        Got::Ready(p) if force_defer => Got::Pending(Load::NextFrame(p)),
        other => other,
    };
    finish_load(lua, r, got)
}

fn finish_load(lua: &Lua, r: Ref, got: Got) -> mlua::Result<()> {
    match got {
        Got::Ready(pcm) => {
            let len = pcm.len_secs();
            let autoplay = {
                let mut m = media(lua)?;
                let Some(p) = m.players.get_mut(&r) else { return Ok(()) };
                p.pcm = Some(pcm);
                p.loading = None;
                !p.playing
            };
            store_prop(lua, r, "IsReady", Variant::Bool(true))?;
            store_prop(lua, r, "TimeLength", Variant::Float64(len))?;
            let auto = autoplay && pb(world(lua)?.d(), r, "AutoPlay", false);
            if auto {
                set_playing(lua, r, true)?;
            }
        }
        Got::Pending(l) => {
            if let Some(p) = media(lua)?.players.get_mut(&r) {
                p.loading = Some(l);
            }
        }
        Got::Failed(e) => {
            let id = {
                let mut m = media(lua)?;
                let Some(p) = m.players.get_mut(&r) else { return Ok(()) };
                p.failed = true;
                p.loading = None;
                p.asset.clone()
            };
            world(lua)?.output.push((Level::Warn, format!("Failed to load sound {id}: {e}")));
        }
    }
    Ok(())
}

fn set_playing(lua: &Lua, r: Ref, on: bool) -> mlua::Result<()> {
    let was_playing = {
        let mut m = media(lua)?;
        let p = m.players.entry(r).or_default();
        let prev = p.playing;
        p.playing = on;
        if on && p.reset_next {
            p.reset_next = false;
        }
        prev
    };
    if on {
        // Starting at or past the end goes back to the start; starting below
        // PlaybackRegion.Min is snapped on the next mixer step (Studio keeps
        // TimePosition unchanged synchronously inside Play()).
        let (start, end) = {
            let w = world(lua)?;
            let m = media(lua)?;
            region(w.d(), r, m.players.get(&r).and_then(|p| p.pcm.as_ref()).map(|p| p.len_secs()))
        };
        if let Some(p) = media(lua)?.players.get_mut(&r) {
            if p.pcm.is_some() && p.pos >= end {
                p.pos = start;
            }
        }
        let need_load = media(lua)?
            .players
            .get(&r)
            .is_some_and(|p| p.pcm.is_none() && p.loading.is_none() && !p.failed);
        if need_load {
            asset_changed_opts(lua, r, true)?;
        }
    }
    if was_playing == on {
        return Ok(());
    }
    let mut w = world(lua)?;
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        i.properties.insert(ustr("IsPlaying"), Variant::Bool(on));
    }
    w.dm().mark_prop(r, ustr("IsPlaying"));
    let name = Value::String(lua.create_string("IsPlaying")?);
    w.fire(r, "Changed", vec![name]);
    w.fire(r, "Changed:IsPlaying", vec![]);
    Ok(())
}

/// PlaybackRegion clamped to the asset.
fn region(d: &Document, r: Ref, len: Option<f64>) -> (f64, f64) {
    let len = len.unwrap_or(f64::INFINITY);
    let (a, b) = prange(d, r, "PlaybackRegion", (0.0, 60000.0));
    let (a, b) = ((a as f64).clamp(0.0, len), (b as f64).clamp(0.0, len));
    if b <= a { (0.0, len) } else { (a, b) }
}

fn loop_region(d: &Document, r: Ref, play: (f64, f64)) -> (f64, f64) {
    let (a, b) = prange(d, r, "LoopRegion", (0.0, 60000.0));
    let (a, b) = ((a as f64).clamp(play.0, play.1), (b as f64).clamp(play.0, play.1));
    if b <= a { play } else { (a, b) }
}

fn player_play(lua: &Lua, r: Ref, play: bool, args: &MultiValue) -> mlua::Result<MultiValue> {
    if args.len() > 1 && !matches!(arg(args, 1), Value::Nil) {
        if world(lua)?.side == Side::Server {
            return Err(rt_err(format!(
                "AudioPlayer:{}(atTime) cannot be used on the server",
                if play { "Play" } else { "Stop" }
            )));
        }
    }
    ensure_player(lua, r)?;
    if let Some(at) = crate::ltypes::num(&arg(args, 1)) {
        let mut m = media(lua)?;
        let id = m.next_action;
        m.next_action += 1;
        m.actions.push(Action { id, target: r, play, at });
        return Ok(one(crate::lua_int(id)));
    }
    set_playing(lua, r, play)?;
    Ok(one(Value::Nil))
}

fn cancel(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let id = crate::ltypes::num(&arg(args, 1)).map(|n| n as i64);
    let mut m = media(lua)?;
    let before = m.actions.len();
    if let Some(id) = id {
        m.actions.retain(|a| a.id != id);
    }
    Ok(one(Value::Boolean(m.actions.len() != before)))
}

/// GetWaveformAsync(timeRange, samples): the asset's samples at evenly spaced
/// times over the range (clamped to the asset), at most 8192 (Studio). Not
/// loaded yet: an empty table.
fn waveform(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    ensure_player(lua, r)?;
    let range = opt_ud::<crate::ltypes::LNumberRange>(&arg(args, 1))
        .ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
    let n = crate::ltypes::num(&arg(args, 2)).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
    let n = (n.max(0.0) as usize).min(8192);
    let pcm = media(lua)?.players.get(&r).and_then(|p| p.pcm.clone());
    let t = lua.create_table()?;
    if let Some(p) = pcm {
        let len = p.len_secs();
        let a = (range.min as f64).clamp(0.0, len);
        let b = (range.max as f64).clamp(0.0, len);
        for i in 0..n {
            let at = a + (b - a) * i as f64 / n as f64;
            let k = ((at * p.rate as f64) as usize).min(p.chans[0].len().saturating_sub(1));
            let s = p.chans.iter().map(|c| c.get(k).copied().unwrap_or(0.0)).sum::<f32>() / p.chans.len() as f32;
            t.raw_set(i + 1, s as f64)?;
        }
    }
    Ok(one(Value::Table(t)))
}

/// Renders `n` frames of a player from `pos` (loop / region aware).
fn render_player(d: &Document, r: Ref, p: &PlayerState, n: usize) -> Option<Buf> {
    if !p.playing {
        return None;
    }
    let pcm = p.pcm.as_ref()?;
    let len = pcm.len_secs();
    let speed = pd(d, r, "PlaybackSpeed", 1.0).max(0.0);
    let vol = pf(d, r, "Volume", 1.0);
    let looping = pb(d, r, "Looping", false);
    let play = region(d, r, Some(len));
    let lr = loop_region(d, r, play);
    let mut out = dsp::silence(pcm.chans.len(), n);
    let mut t = p.pos;
    let step = speed / dsp::RATE as f64;
    let rate = pcm.rate as f64;
    let frames = pcm.chans[0].len();
    for i in 0..n {
        if looping && t >= lr.1 {
            t = lr.0 + (t - lr.1) % (lr.1 - lr.0).max(1e-6);
        } else if !looping && t >= play.1 {
            break;
        }
        let x = t * rate;
        let k = x as usize;
        let f = (x - k as f64) as f32;
        if k + 1 >= frames {
            if k < frames {
                for (c, o) in out.iter_mut().enumerate() {
                    o[i] = pcm.chans[c][k] * vol;
                }
            }
        } else {
            for (c, o) in out.iter_mut().enumerate() {
                let s = &pcm.chans[c];
                o[i] = (s[k] * (1.0 - f) + s[k + 1] * f) * vol;
            }
        }
        t += step;
    }
    Some(out)
}

/// `n` frames of decoded audio from `pos` (linear interpolation; silence past the end).
fn render_pcm(pcm: &Pcm, pos: f64, speed: f64, vol: f32, n: usize) -> Buf {
    let mut out = dsp::silence(pcm.chans.len(), n);
    let frames = pcm.chans.first().map_or(0, |c| c.len());
    let step = speed / dsp::RATE as f64;
    for i in 0..n {
        let x = (pos + step * i as f64) * pcm.rate as f64;
        let k = x as usize;
        if k + 1 >= frames {
            break;
        }
        let f = (x - k as f64) as f32;
        for (c, o) in out.iter_mut().enumerate() {
            let s = &pcm.chans[c];
            o[i] = (s[k] * (1.0 - f) + s[k + 1] * f) * vol;
        }
    }
    out
}

/// Sound.PlaybackLoudness: 1000 × the source's RMS around TimePosition
/// (Studio: independent of Volume; 0 when not playing).
fn sound_loudness(lua: &Lua, r: Ref) -> mlua::Result<f64> {
    let (playing, pos, id) = {
        let w = world(lua)?;
        (
            w.input.sound_playing.contains(&r),
            w.input.sound_pos.get(&r).copied().unwrap_or(0.0),
            pstr(w.d(), r, "SoundId"),
        )
    };
    if !playing {
        return Ok(0.0);
    }
    let pcm = match pcm_cached(&id) {
        Some(p) => p,
        None => {
            if !id.trim().is_empty() {
                media(lua)?.loudness_loads.entry(id).or_insert(None);
            }
            return Ok(0.0);
        }
    };
    let k = (pos * pcm.rate as f64) as usize;
    let win = 1024usize;
    let a = k.saturating_sub(win);
    let (mut sum, mut cnt) = (0f64, 0usize);
    for c in &pcm.chans {
        for &x in &c[a.min(c.len())..k.min(c.len())] {
            sum += (x as f64) * (x as f64);
            cnt += 1;
        }
    }
    Ok(if cnt == 0 { 0.0 } else { 1000.0 * (sum / cnt as f64).sqrt() })
}

// ------------------------------------------------------ emitters/listeners

/// The property a curve lives in (BinaryString, as Studio saves it).
fn curve_prop(angle: bool) -> &'static str {
    if angle { "AngleAttenuation" } else { "DistanceAttenuation" }
}

/// Studio's encoding (measured from a saved place): a 0 byte, then
/// (key, value) pairs as little-endian f32. Empty curve = the 0 byte alone.
pub fn encode_curve(pts: &[(f32, f32)]) -> Vec<u8> {
    let mut b = Vec::with_capacity(1 + pts.len() * 8);
    b.push(0);
    for (k, v) in pts {
        b.extend_from_slice(&k.to_le_bytes());
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

pub fn decode_curve(b: &[u8]) -> Vec<(f32, f32)> {
    let mut pts: Vec<(f32, f32)> = b
        .get(1..)
        .unwrap_or(&[])
        .chunks_exact(8)
        .map(|c| (f32::from_le_bytes([c[0], c[1], c[2], c[3]]), f32::from_le_bytes([c[4], c[5], c[6], c[7]])))
        .filter(|(k, v)| k.is_finite() && v.is_finite())
        .collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    pts
}

/// An emitter's / listener's curve, from the instance (set by a script or
/// loaded from a file).
fn curve(d: &Document, r: Ref, angle: bool) -> Vec<(f32, f32)> {
    match d.prop(r, curve_prop(angle)) {
        Some(Variant::BinaryString(b)) => decode_curve(AsRef::<[u8]>::as_ref(&b)),
        Some(Variant::String(s)) => decode_curve(s.as_bytes()),
        _ => Vec::new(),
    }
}

fn get_curve(lua: &Lua, r: Ref, angle: bool) -> mlua::Result<MultiValue> {
    let pts = curve(world(lua)?.d(), r, angle);
    let t = lua.create_table()?;
    for (k, v) in pts {
        t.raw_set(k as f64, v as f64)?;
    }
    Ok(one(Value::Table(t)))
}

fn set_curve(lua: &Lua, r: Ref, class: &str, name: &str, args: &MultiValue) -> mlua::Result<MultiValue> {
    let angle = name == "SetAngleAttenuation";
    let max_pts = if angle { 180 } else { 400 };
    // Studio takes a non-table silently.
    let Value::Table(t) = arg(args, 1) else { return Ok(MultiValue::new()) };
    let parse_num = |v: &Value| -> Option<f64> {
        match v {
            Value::Number(n) => Some(*n),
            Value::Integer(i) => Some(*i as f64),
            Value::String(s) => s.to_str().ok().and_then(|t| t.trim().parse::<f64>().ok()),
            _ => None,
        }
    };
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for pair in t.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let k = parse_num(&k).ok_or_else(|| rt_err(format!("{class}:{name}: numeric key expected.")))?;
        let v = parse_num(&v).ok_or_else(|| rt_err(format!("{class}:{name}: numeric value expected.")))?;
        let k = if k.is_nan() {
            0.0f32
        } else if angle {
            (k as f32).clamp(0.0, 180.0)
        } else if k.is_infinite() {
            if k.is_sign_positive() { f32::MAX } else { 0.0 }
        } else {
            (k as f32).clamp(0.0, f32::MAX)
        };
        let v = if v.is_nan() { 0.0f32 } else { (v as f32).clamp(0.0, 1.0) };
        pts.retain(|p| p.0 != k);
        pts.push((k, v));
    }
    if pts.len() > max_pts {
        return Err(rt_err(format!("{class}:{name} called with too many points")));
    }
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Into the instance (saved with the place, replicated), without a
    // Changed signal: the property is RobloxSecurity.
    let name = curve_prop(angle);
    let mut w = world(lua)?;
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        i.properties.insert(ustr(name), Variant::BinaryString(encode_curve(&pts).into()));
    }
    w.dm().mark_prop(r, ustr(name));
    w.record(RepOp::Prop(r, name.to_string()));
    Ok(MultiValue::new())
}

/// World frame an emitter / listener sounds from (PositionType Parent or
/// Instance → PositionInstance): a part, attachment, camera or model.
fn node_frame(lua: &Lua, r: Ref) -> mlua::Result<Option<Xform>> {
    let target = {
        let w = world(lua)?;
        let d = w.d();
        if !in_dm(d, r) {
            return Ok(None);
        }
        if pe(d, r, "PositionType", 0) == 1 {
            pref(d, r, "PositionInstance")
        } else {
            d.dom.get_by_ref(r).map(|i| i.parent()).filter(|p| !p.is_none())
        }
    };
    let Some(t) = target else { return Ok(None) };
    let class = class_of(world(lua)?.d(), t);
    let is = |b: &str| rustudio_core::doc::is_a(&class, b);
    Ok(if is("BasePart") {
        Some(part_xform(lua, t)?)
    } else if class == "Attachment" {
        let (local, part) = attachment_frames(lua, t)?;
        Some(compose(&part, &local))
    } else if class == "Camera" {
        match world(lua)?.d().prop(t, "CFrame") {
            Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
            _ => None,
        }
    } else if is("Model") {
        let w = world(lua)?;
        Some(model_pivot(&w, t))
    } else {
        None
    })
}

fn look(x: &Xform) -> glam::Vec3 {
    -x.rot.z_axis
}

fn angle_between(a: glam::Vec3, b: glam::Vec3) -> f32 {
    let (a, b) = (a.normalize_or_zero(), b.normalize_or_zero());
    if a == glam::Vec3::ZERO || b == glam::Vec3::ZERO {
        return 0.0;
    }
    a.dot(b).clamp(-1.0, 1.0).acos().to_degrees()
}

/// GetAudibilityFor: emitter distance·angle curves × listener distance·angle
/// curves (empty listener curves are 1), 0 across interaction groups or
/// when either has no position.
fn audibility(lua: &Lua, em: Ref, li: Ref) -> mlua::Result<f32> {
    let (ge, gl) = {
        let w = world(lua)?;
        (pstr(w.d(), em, "AudioInteractionGroup"), pstr(w.d(), li, "AudioInteractionGroup"))
    };
    if ge != gl {
        return Ok(0.0);
    }
    let (Some(fe), Some(fl)) = (node_frame(lua, em)?, node_frame(lua, li)?) else {
        return Ok(0.0);
    };
    let delta = fl.pos - fe.pos;
    let dist = delta.length();
    let (mode, bounds) = {
        let w = world(lua)?;
        (pe(w.d(), em, "DistanceAttenuationMode", 0), prange(w.d(), em, "DistanceAttenuationBounds", (4.0, 10000.0)))
    };
    let w = world(lua)?;
    let curve = |r: Ref, a: bool| curve(w.d(), r, a);
    let ed = dsp::distance_gain(mode, &curve(em, false), bounds, dist);
    let ea = { let c = curve(em, true); if c.is_empty() { 1.0 } else { dsp::interp(&c, angle_between(look(&fe), delta)) } };
    let ld = { let c = curve(li, false); if c.is_empty() { 1.0 } else { dsp::interp(&c, dist) } };
    let la = { let c = curve(li, true); if c.is_empty() { 1.0 } else { dsp::interp(&c, angle_between(look(&fl), -delta)) } };
    Ok(ed * ea * ld * la)
}

fn audibility_call(lua: &Lua, this: Ref, class: &str, args: &MultiValue) -> mlua::Result<MultiValue> {
    let other_class = if class == "AudioEmitter" { "AudioListener" } else { "AudioEmitter" };
    let o = opt_inst(&arg(args, 1)).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
    let oc = class_of(world(lua)?.d(), o);
    if oc != other_class {
        return Err(rt_err(format!("Unable to cast {oc} to {other_class}")));
    }
    let (em, li) = if class == "AudioEmitter" { (this, o) } else { (o, this) };
    Ok(one(Value::Number(audibility(lua, em, li)? as f64)))
}

fn interacting(lua: &Lua, this: Ref, emitter: bool) -> mlua::Result<MultiValue> {
    refresh(lua, true)?;
    let want = if emitter { "AudioListener" } else { "AudioEmitter" };
    let others: Vec<Ref> = media(lua)?.nodes.iter().filter(|(_, c)| c == want).map(|(r, _)| *r).collect();
    let mut out = Vec::new();
    for o in others {
        let (em, li) = if emitter { (this, o) } else { (o, this) };
        if audibility(lua, em, li)? > 0.0 {
            out.push(o);
        }
    }
    Ok(one(Value::Table(list(lua, out)?)))
}

// ---------------------------------------------------------------- analyzer

fn get_spectrum(lua: &Lua, r: Ref) -> mlua::Result<MultiValue> {
    let (enabled, win) = {
        let w = world(lua)?;
        if w.side == Side::Server {
            return Ok(one(Value::Table(lua.create_table()?)));
        }
        (pb(w.d(), r, "SpectrumEnabled", true), dsp::window_samples(pe(w.d(), r, "WindowSize", 1)))
    };
    let spec = {
        let mut m = media(lua)?;
        let a = m.analyzers.entry(r).or_default();
        if enabled && a.active {
            a.spectrum = dsp::spectrum(&a.ring, win);
        } else if !a.active {
            a.spectrum.clear();
        }
        a.spectrum.clone()
    };
    let t = lua.create_table_with_capacity(spec.len(), 0)?;
    for (i, v) in spec.iter().enumerate() {
        t.raw_set(i + 1, *v as f64)?;
    }
    Ok(one(Value::Table(t)))
}

// ------------------------------------------------------------- stream pair
//
// AudioStreamWriter / AudioStreamReader:
// - Write(audioBuffer) / Read(into) / Peek(into) take an array of Luau
//   buffers, one per channel of Layout, and return the frames moved. Samples
//   are little-endian f32 at 48 kHz (the graph's native rate).
// - The writer's ring buffer is bounded by WindowSize and Write refuses what
//   does not fit; Space() returns the remaining frame capacity. Each rendered
//   block drains up to the block length from every writer in the DataModel,
//   wired or not.
// - The reader accumulates what reaches its Input (dropping oldest frames when
//   full); Read removes frames, Peek observes them non-destructively.

/// Channels of a stream node's Layout (Mono by default).
fn stream_chans(d: &Document, r: Ref) -> usize {
    dsp::layout(pe(d, r, "Layout", 0)).len()
}

/// Frames a stream node's ring buffer holds.
fn stream_capacity(d: &Document, r: Ref) -> usize {
    dsp::window_samples(pe(d, r, "WindowSize", 0))
}

/// Argument 1: an array of buffers, exactly one per channel of Layout.
fn stream_buffers(args: &MultiValue, who: &str, chans: usize) -> mlua::Result<Vec<mlua::Buffer>> {
    let Value::Table(t) = arg(args, 1) else { return Err(rt_err("Argument 1 missing or nil")) };
    let mut out = Vec::new();
    for v in t.sequence_values::<Value>() {
        match v? {
            Value::Buffer(b) => out.push(b),
            v => return Err(rt_err(format!("{who}: buffer expected, got {}", v.type_name()))),
        }
    }
    if out.len() != chans {
        return Err(rt_err(format!("{who}: expected {chans} buffer(s), one per channel of Layout, got {}", out.len())));
    }
    Ok(out)
}

fn stream_write(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let (chans, cap) = {
        let w = world(lua)?;
        (stream_chans(w.d(), r), stream_capacity(w.d(), r))
    };
    let bufs = stream_buffers(args, "AudioStreamWriter:Write", chans)?;
    let data: Vec<Vec<u8>> = bufs.iter().map(|b| b.to_vec()).collect();
    let frames = data.iter().map(|b| b.len() / 4).min().unwrap_or(0);
    let mut m = media(lua)?;
    let q = m.writers.entry(r).or_default();
    if q.len() != chans {
        *q = vec![VecDeque::new(); chans];
    }
    let k = frames.min(cap.saturating_sub(q[0].len()));
    for (c, b) in q.iter_mut().zip(&data) {
        c.extend(b[..k * 4].chunks_exact(4).map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])));
    }
    Ok(one(crate::lua_int(k as i64)))
}

fn stream_space(lua: &Lua, r: Ref) -> mlua::Result<MultiValue> {
    let cap = stream_capacity(world(lua)?.d(), r);
    let used = media(lua)?.writers.get(&r).and_then(|q| q.first()).map_or(0, |c| c.len());
    Ok(one(crate::lua_int(cap.saturating_sub(used) as i64)))
}

fn stream_read(lua: &Lua, r: Ref, args: &MultiValue, consume: bool) -> mlua::Result<MultiValue> {
    let chans = stream_chans(world(lua)?.d(), r);
    let who = if consume { "AudioStreamReader:Read" } else { "AudioStreamReader:Peek" };
    let bufs = stream_buffers(args, who, chans)?;
    let frames = bufs.iter().map(|b| b.len() / 4).min().unwrap_or(0);
    let block: Buf = {
        let mut m = media(lua)?;
        match m.readers.get_mut(&r) {
            Some(q) if q.len() == chans => {
                let k = frames.min(q[0].len());
                if consume {
                    q.iter_mut().map(|c| c.drain(..k).collect()).collect()
                } else {
                    q.iter().map(|c| c.iter().take(k).copied().collect()).collect()
                }
            }
            _ => Vec::new(),
        }
    };
    for (b, c) in bufs.iter().zip(&block) {
        let bytes: Vec<u8> = c.iter().flat_map(|x| x.to_le_bytes()).collect();
        b.write_bytes(0, &bytes);
    }
    Ok(one(crate::lua_int(block.first().map_or(0, |c| c.len()) as i64)))
}

/// This block's frames from every writer in the DataModel (up to `n` each),
/// taken out of their rings: the engine consumes them whether or not
/// anything is wired to the writer.
fn take_writer_blocks(lua: &Lua, n: usize) -> mlua::Result<HashMap<Ref, Buf>> {
    let w = world(lua)?;
    let d = w.d();
    let mut m = media(lua)?;
    m.writers.retain(|r, _| d.exists(*r));
    m.readers.retain(|r, _| d.exists(*r));
    let mut out = HashMap::new();
    for (r, q) in m.writers.iter_mut() {
        let k = q.first().map_or(0, |c| c.len()).min(n);
        if k > 0 && in_dm(d, *r) {
            out.insert(*r, q.iter_mut().map(|c| c.drain(..k).collect()).collect());
        }
    }
    Ok(out)
}

fn gain_at(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let f = crate::ltypes::num(&arg(args, 1)).ok_or_else(|| rt_err("Argument 1 missing or nil"))?;
    let w = world(lua)?;
    let d = w.d();
    let g = dsp::filter_gain_at(
        pe(d, r, "FilterType", 0),
        pf(d, r, "Frequency", 2000.0),
        pf(d, r, "Q", 0.707),
        pf(d, r, "Gain", 0.0),
        f as f32,
    );
    Ok(one(Value::Number(g as f64)))
}

// ------------------------------------------------------------ device input

fn get_access(lua: &Lua, r: Ref) -> mlua::Result<MultiValue> {
    let l = media(lua)?.access.get(&r).cloned().unwrap_or_default();
    Ok(one(Value::Table(lua.create_sequence_from(l)?)))
}

fn set_access(lua: &Lua, r: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let t = match arg(args, 1) {
        Value::Table(t) => t,
        v => {
            let ty = match v {
                Value::Number(_) | Value::Integer(_) => "double",
                Value::String(_) => "string",
                Value::Boolean(_) => "bool",
                Value::Nil => "nil",
                _ => v.type_name(),
            };
            return Err(rt_err(format!("Unable to cast {ty} to Array")));
        }
    };
    // Studio keeps the numbers (rounded), drops anything else.
    let mut ids: Vec<i64> = Vec::new();
    for v in t.sequence_values::<Value>() {
        if let Some(n) = match v? {
            Value::Number(n) => Some(n.round() as i64),
            Value::Integer(i) => Some(i as i64),
            _ => None,
        } {
            if !ids.contains(&n) {
                ids.push(n);
            }
        }
    }
    media(lua)?.access.insert(r, ids);
    Ok(MultiValue::new())
}

// -------------------------------------------------------------------- step

pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    if lua.app_data_ref::<Media>().is_none() {
        return Ok(());
    }
    begin_frame_decodes();
    let edit = world(lua)?.mode == RunMode::Edit;
    if edit {
        // Edit mode does not play place audio or eagerly decode every Sound
        // in the place; only step explicit plugin-created audio objects.
        let idle = {
            let m = media(lua)?;
            m.actions.is_empty()
                && m.wire_order.is_empty()
                && m.players.is_empty()
                && m.sound_loads.is_empty()
                && m.loudness_loads.is_empty()
                && m.nodes.is_empty()
                && m.sounds.is_empty()
        };
        if idle {
            return Ok(());
        }
    } else {
        // Scripts' own wires / players register as they're touched; a full scan
        // (files, Clone, replication) runs 4× a second.
        let due = {
            let now = world(lua)?.time;
            now - media(lua)?.scanned_at >= 0.25
        };
        if due {
            let _scope = rustudio_core::bench::scope("media_refresh");
            refresh(lua, true)?;
        }
    }
    // Scheduled Play / Stop (atTime on the mixer clock).
    let due: Vec<Action> = {
        let mut m = media(lua)?;
        m.mixer_time += dt;
        let t = m.mixer_time;
        let (due, keep): (Vec<Action>, Vec<Action>) = std::mem::take(&mut m.actions).into_iter().partition(|a| a.at <= t);
        m.actions = keep;
        due
    };
    for a in due {
        set_playing(lua, a.target, a.play)?;
    }
    // Wires: Connected may change with ancestry. One pass over the document
    // finds the wires whose four properties moved since `validate` last
    // saw them and those whose Connected no longer holds (or that have no
    // record yet); only those go through `validate` / `sync_wire`, in wire
    // order, as every wire did. (Neither changes the document or another
    // wire's record, so reading them all first reads what each would have.)
    let wires = media(lua)?.wire_order.clone();
    let (exists, todo) = {
        let w = world(lua)?;
        let d = w.d();
        let m = media(lua)?;
        let mut dm: rustc_hash::FxHashMap<Ref, bool> = Default::default();
        let mut in_dm_once = |r: Ref| *dm.entry(r).or_insert_with(|| in_dm(d, r));
        let mut exists = Vec::with_capacity(wires.len());
        let mut todo: Vec<(Ref, bool)> = Vec::new();
        for wr in wires {
            if !d.exists(wr) {
                continue;
            }
            exists.push(wr);
            let Some(rec) = m.wires.get(&wr) else {
                todo.push((wr, false));
                continue;
            };
            if rec.seen.as_ref().is_none_or(|seen| !ends_are(d, wr, seen)) {
                todo.push((wr, true));
                continue;
            }
            // (`connected_now`)
            let now = rec.valid
                && match wire_refs(d, wr) {
                    (Some(s), Some(t)) => in_dm_once(wr) && in_dm_once(s) && in_dm_once(t),
                    _ => false,
                };
            if now != rec.connected {
                todo.push((wr, false));
            }
        }
        (exists, todo)
    };
    for (wr, stale) in todo {
        if stale {
            validate(lua, wr, false)?;
        }
        sync_wire(lua, wr)?;
    }
    {
        // Forget destroyed wires (after their last WiringChanged).
        let mut m = media(lua)?;
        if exists.len() != m.wire_count {
            // (one left the document: `render`'s map drops it)
            m.wire_count = exists.len();
            m.graph_rev += 1;
        }
        if exists.len() != m.wire_order.len() {
            let keep: HashSet<Ref> = exists.iter().copied().collect();
            let gone: Vec<Ref> = m.wire_order.iter().filter(|w| !keep.contains(w)).copied().collect();
            for g in gone {
                if m.wires.get(&g).is_some_and(|w| !w.connected) {
                    m.wires.remove(&g);
                    m.wire_order.retain(|w| *w != g);
                    m.graph_rev += 1;
                }
            }
        }
    }
    let (nodes, lists) = {
        let m = media(lua)?;
        (m.nodes.clone(), m.lists.clone())
    };
    // Players found in the DataModel load their assets; pending loads poll.
    {
        let _scope = rustudio_core::bench::scope("media_ensure_players");
        rustudio_core::bench::add("count: media_players", lists.players.len() as f64, 1);
        for r in &lists.players {
            ensure_player(lua, *r)?;
        }
    }
    let pending: Vec<(Ref, String, Load)> = {
        let mut m = media(lua)?;
        m.players
            .iter_mut()
            .filter_map(|(r, p)| p.loading.take().map(|l| (*r, p.asset.clone(), l)))
            .collect()
    };
    {
        let _scope = rustudio_core::bench::scope("media_player_loads");
        for (r, id, l) in pending {
            let got = poll_load(&id, l);
            finish_load(lua, r, got)?;
        }
    }
    {
        let _scope = rustudio_core::bench::scope("media_sound_loads");
        sound_loads(lua)?;
    }
    {
        let _scope = rustudio_core::bench::scope("media_misc");
        misc::step(lua, dt)?;
    }

    // Render the graph for this frame. The side that plays it (a client, or
    // a session with no peer) runs on the device's clock like Studio's mixer
    // thread (audio::graph_demand); otherwise by game time.
    let device = {
        let w = world(lua)?;
        (w.side == Side::Client || !w.has_peer) && lists.has_output()
    };
    let demand = if device { crate::audio::graph_demand() } else { None };
    let (drop, n) = match demand {
        Some((drop, keep)) => (drop, drop + keep),
        None => {
            let mut m = media(lua)?;
            let exact = dt * dsp::RATE as f64 + m.carry;
            let n = exact.floor().max(0.0);
            m.carry = exact - n;
            (0, (n as usize).min(dsp::RATE as usize / 4))
        }
    };
    if n > 0 {
        let _scope = rustudio_core::bench::scope("media_render");
        render(lua, &nodes, &lists, n, drop, demand.is_some())?;
    }
    // Players advance by exactly what was rendered, so TimePosition, Ended
    // and the audio agree.
    advance_players(lua, n as f64 / dsp::RATE as f64)?;
    Ok(())
}

/// Length of the current, ready SoundId. A pending, empty or failed asset
/// has no length, including while Play is queued.
pub fn sound_length(lua: &Lua, r: Ref) -> mlua::Result<Option<f64>> {
    if media(lua)?.sound_loads.contains_key(&r) {
        return Ok(None);
    }
    Ok(world(lua)?.input.sound_len.get(&r).copied())
}

/// Register a single `Sound` with media on demand: in `RunMode::Edit` when a
/// Sound is created, reparented, edited, or played (Edit loads only touched
/// Sounds, no scan of the whole place), and in Play when a Sound enters or
/// leaves the DataModel. Studio (0.748, Edit, Client and Server alike):
/// `template:Clone()` reads IsLoaded false / TimeLength 0 until parented, then
/// true and its length on the very next line when the asset is already
/// loaded; a Sound under a Model that gets parented too; unparented again it
/// reads false / 0. In Play this used to wait for the 4 Hz media scan, so the
/// common one-shot `s.Parent = part; s:Play(); task.delay(s.TimeLength,
/// s.Destroy)` read 0 and destroyed the sound the next frame, never heard.
pub fn touch_sound(lua: &Lua, r: Ref) -> mlua::Result<()> {
    if lua.app_data_ref::<Media>().is_none() {
        return Ok(());
    }
    let (inside, id) = {
        let w = world(lua)?;
        let d = w.d();
        if d.class_of(r).as_deref() != Some("Sound") {
            return Ok(());
        }
        let sid = pstr(d, r, "SoundId");
        let id = if sid.is_empty() { pstr(d, r, "AudioContent") } else { sid };
        (in_dm(d, r), id)
    };
    if !inside {
        return clear_sound_asset(lua, r);
    }
    let (same, ready, queued) = {
        let m = media(lua)?;
        (
            m.sound_assets.get(&r) == Some(&id),
            world(lua)?.input.sound_len.contains_key(&r),
            m.sound_loads.contains_key(&r),
        )
    };
    if same && ready {
        return Ok(());
    }
    if same && queued {
        // Queued by a scan (or still fetching / probing) while another
        // Sound already has the asset duration cached: ready now.
        if let Some(secs) = sound_len_cached(&id) {
            media(lua)?.sound_loads.remove(&r);
            return finish_sound_load(lua, r, id, GotLen::Ready(secs));
        }
        return Ok(());
    }
    let got = if id.trim().is_empty() {
        None
    } else if id.starts_with("rbxasset://") {
        Some(start_sound_len(&id, true))
    } else {
        sound_len_cached(&id).map(GotLen::Ready)
    };
    update_sound_asset(lua, r, id, got)
}

/// Drops media's loaded state for an unparented or removed `Sound`.
pub fn clear_sound_asset(lua: &Lua, r: Ref) -> mlua::Result<()> {
    if let Some(mut m) = lua.app_data_mut::<Media>() {
        m.sound_assets.remove(&r);
        m.sound_loads.remove(&r);
    }
    world(lua)?.input.sound_len.remove(&r);
    Ok(())
}

fn update_sound_asset(lua: &Lua, r: Ref, id: String, got: Option<GotLen>) -> mlua::Result<()> {
    {
        let mut m = media(lua)?;
        if m.sound_assets.get(&r) == Some(&id) {
            return Ok(());
        }
        m.sound_assets.insert(r, id.clone());
        m.sound_loads.remove(&r);
    }
    world(lua)?.input.sound_len.remove(&r);
    if !id.trim().is_empty() {
        if let Some(got) = got {
            finish_sound_load(lua, r, id, got)?;
        } else {
            media(lua)?.sound_loads.insert(r, (id, None));
        }
    }
    Ok(())
}

fn sound_loads(lua: &Lua) -> mlua::Result<()> {
    let items: Vec<(Ref, String, Option<SoundLoad>)> = {
        let mut m = media(lua)?;
        m.sound_loads.drain().map(|(r, (id, l))| (r, id, l)).collect()
    };
    for (r, id, l) in items {
        if pstr(world(lua)?.d(), r, "SoundId") != id {
            continue;
        }
        let got = match l {
            Some(l) => poll_sound_len(&id, l),
            None => start_sound_len(&id, false),
        };
        finish_sound_load(lua, r, id, got)?;
    }
    let loud_items: Vec<(String, Option<Load>)> = {
        let mut m = media(lua)?;
        m.loudness_loads.drain().collect()
    };
    for (id, l) in loud_items {
        let got = match l {
            Some(l) => poll_load(&id, l),
            None => start_load(&id, false),
        };
        if let Got::Pending(load) = got {
            media(lua)?.loudness_loads.insert(id, Some(load));
        }
    }
    Ok(())
}

fn finish_sound_load(lua: &Lua, r: Ref, id: String, got: GotLen) -> mlua::Result<()> {
    match got {
        GotLen::Ready(secs) => {
            let v = Value::String(lua.create_string(&id)?);
            let mut w = world(lua)?;
            w.input.sound_len.insert(r, secs);
            w.fire(r, "Loaded", vec![v]);
        }
        GotLen::Pending(load) => {
            media(lua)?.sound_loads.insert(r, (id, Some(load)));
        }
        GotLen::Failed => {
            world(lua)?.input.sound_len.remove(&r);
        }
    }
    Ok(())
}

fn advance_players(lua: &Lua, dt: f64) -> mlua::Result<()> {
    let refs: Vec<Ref> = media(lua)?.players.keys().copied().collect();
    let mut ended = Vec::new();
    let mut looped = Vec::new();
    {
        let w = world(lua)?;
        let d = w.d();
        let mut m = media(lua)?;
        for r in refs {
            if !d.exists(r) {
                m.players.remove(&r);
                continue;
            }
            let Some(p) = m.players.get_mut(&r) else { continue };
            let len = p.pcm.as_ref().map(|x| x.len_secs());
            let play = region(d, r, len);
            if p.reset_next {
                p.reset_next = false;
                p.pos = 0.0;
            }
            if !p.playing || p.pcm.is_none() || !in_dm(d, r) {
                continue;
            }
            if p.pos < play.0 {
                p.pos = play.0;
            }
            let speed = pd(d, r, "PlaybackSpeed", 1.0).max(0.0);
            p.pos += dt * speed;
            if pb(d, r, "Looping", false) {
                let lr = loop_region(d, r, play);
                let span = (lr.1 - lr.0).max(1e-6);
                let mut wraps = 0;
                while p.pos >= lr.1 && wraps < 64 {
                    p.pos -= span;
                    wraps += 1;
                    looped.push(r);
                }
            } else if p.pos >= play.1 {
                p.pos = 0.0;
                p.playing = false;
                p.reset_next = false;
                ended.push(r);
            }
        }
    }
    for r in ended {
        // IsPlaying goes false with no Changed signal (Studio).
        let mut w = world(lua)?;
        if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
            i.properties.insert(ustr("IsPlaying"), Variant::Bool(false));
        }
        w.fire(r, "Ended", vec![]);
    }
    for r in looped {
        world(lua)?.fire(r, "Looped", vec![]);
    }
    Ok(())
}

struct Ctx<'a> {
    lua: &'a Lua,
    n: usize,
    /// (target, pin) → [(source, source pin)] over connected wires.
    inputs: Arc<Inputs>,
    /// Each node's class (`NodeLists::at` into the frame's node list).
    nodes: &'a [(Ref, String)],
    at: &'a rustc_hash::FxHashMap<Ref, usize>,
    memo: HashMap<(Ref, String), Option<Buf>>,
    visiting: HashSet<Ref>,
    emitters: &'a [Ref],
    frames: HashMap<Ref, Option<Xform>>,
    /// This block's frames from each AudioStreamWriter (take_writer_blocks).
    streams: HashMap<Ref, Buf>,
}

/// Renders `n` frames of the graph. With `device`, the AudioDeviceOutputs'
/// sum (silence when nothing plays) goes to the device minus the first `drop`
/// frames (time it already played as silence, see audio::graph_demand).
fn render<'a>(lua: &'a Lua, nodes: &'a [(Ref, String)], lists: &'a NodeLists, n: usize, drop: usize, device: bool) -> mlua::Result<()> {
    let client = world(lua)?.side == Side::Client;
    // Writers drain at the graph's rate whether or not anything listens.
    let streams = take_writer_blocks(lua, n)?;
    let sinks: Vec<(Ref, SinkKind)> = lists
        .sinks
        .iter()
        .copied()
        .filter(|(_, kind)| *kind != SinkKind::Analyzer || client)
        .collect();
    if sinks.is_empty() {
        return Ok(());
    }
    // (the map made from the wires is kept until one of them changes:
    // `Media::graph_rev`)
    let kept = {
        let m = media(lua)?;
        m.inputs.as_ref().filter(|(rev, _)| *rev == m.graph_rev).map(|(_, i)| i.clone())
    };
    let inputs = match kept {
        Some(i) => i,
        None => {
            let mut inputs: Inputs = HashMap::new();
            let order = media(lua)?.wire_order.clone();
            for wr in order {
                if !media(lua)?.wires.get(&wr).is_some_and(|w| w.connected) {
                    continue;
                }
                let (s, sn, t, tn) = wire_ends(world(lua)?.d(), wr);
                if let (Some(s), Some(t)) = (s, t) {
                    inputs.entry((t, tn)).or_default().push((s, sn));
                }
            }
            let inputs = Arc::new(inputs);
            let mut m = media(lua)?;
            m.inputs = Some((m.graph_rev, inputs.clone()));
            inputs
        }
    };
    {
        // Forget pans of emitters / listeners that are gone.
        let w = world(lua)?;
        let d = w.d();
        media(lua)?.pans.retain(|(e, l), _| d.exists(*e) && d.exists(*l));
    }
    let mut ctx = Ctx {
        lua,
        n,
        inputs,
        nodes,
        at: &lists.at,
        memo: HashMap::new(),
        visiting: HashSet::new(),
        emitters: &lists.emitters,
        frames: HashMap::new(),
        streams,
    };
    let (side_out, me) = {
        let w = world(lua)?;
        let local = w.side == Side::Client || !w.has_peer;
        (local, local_player(&w))
    };
    // Every AudioDeviceOutput heard here, summed into one block.
    let mut speakers: Option<Buf> = None;
    for (r, kind) in sinks {
        let input = in_mix(&mut ctx, r, "Input")?;
        match kind {
            SinkKind::StreamReader => {
                let Some(b) = input else { continue };
                let (chans, cap) = {
                    let w = world(lua)?;
                    (stream_chans(w.d(), r), stream_capacity(w.d(), r))
                };
                let b = dsp::convert(&b, chans);
                let mut m = media(lua)?;
                let q = m.readers.entry(r).or_default();
                if q.len() != chans {
                    *q = vec![VecDeque::new(); chans];
                }
                for (ring, ch) in q.iter_mut().zip(&b) {
                    ring.extend(ch.iter().copied());
                    let extra = ring.len().saturating_sub(cap);
                    ring.drain(..extra);
                }
            }
            SinkKind::Analyzer => {
                let win = dsp::window_samples(pe(world(lua)?.d(), r, "WindowSize", 1));
                let mut m = media(lua)?;
                let a = m.analyzers.entry(r).or_default();
                match input {
                    Some(b) => {
                        if a.ring.len() != b.len() {
                            a.ring = vec![Vec::new(); b.len()];
                        }
                        for (ring, ch) in a.ring.iter_mut().zip(&b) {
                            ring.extend_from_slice(ch);
                            let extra = ring.len().saturating_sub(4096);
                            if extra > 0 {
                                ring.drain(..extra);
                            }
                        }
                        let (rms, peak) = dsp::levels(&a.ring, win);
                        a.rms = rms;
                        a.peak = peak;
                        a.active = true;
                    }
                    None => {
                        a.ring.clear();
                        a.rms = 0.0;
                        a.peak = 0.0;
                        a.active = false;
                    }
                }
            }
            SinkKind::DeviceOutput => {
                if let Some(b) = input {
                    // AudioDeviceOutput: on this machine's speakers when its Player is
                    // unset or the local player.
                    let player = pref(world(lua)?.d(), r, "Player");
                    if side_out && (player.is_none() || player == me) {
                        let mut st = dsp::convert(&b, 2);
                        // (A stream writer's block may be shorter than the frame.)
                        for c in st.iter_mut() {
                            c.resize(n, 0.0);
                        }
                        match &mut speakers {
                            Some(sum) => {
                                for (o, i) in sum.iter_mut().zip(&st) {
                                    for (a, b) in o.iter_mut().zip(i) {
                                        *a += b;
                                    }
                                }
                            }
                            None => speakers = Some(st),
                        }
                    }
                }
            }
        }
    }
    if side_out && (device || speakers.is_some()) {
        let st = speakers.unwrap_or_else(|| dsp::silence(2, n));
        let mut inter = Vec::with_capacity((n - drop.min(n)) * 2);
        for i in drop.min(n)..n {
            inter.push(st[0][i]);
            inter.push(st[1][i]);
        }
        crate::audio::graph_output(&inter);
    }
    Ok(())
}

fn local_player(w: &World) -> Option<Ref> {
    let d = w.d();
    // The first Players in tree order: normally a child of the DataModel
    // (its service), looked for there before walking everything else.
    let is_players = |r: &Ref| d.dom.get_by_ref(*r).is_some_and(|i| i.class.as_str() == "Players");
    let root = d.dom.root_ref();
    let players = Some(root)
        .filter(is_players)
        .or_else(|| d.dom.get_by_ref(root).and_then(|i| i.children().iter().copied().find(is_players)))
        .or_else(|| d.dom.descendants().find(|i| i.class.as_str() == "Players").map(|i| i.referent()))?;
    match d.prop(players, "LocalPlayer") {
        Some(Variant::Ref(r)) if !r.is_none() => Some(r),
        _ => None,
    }
}

fn in_mix(ctx: &mut Ctx, node: Ref, pin: &str) -> mlua::Result<Option<Buf>> {
    let srcs = ctx.inputs.get(&(node, pin.to_string())).cloned().unwrap_or_default();
    let mut bufs = Vec::new();
    for (s, sn) in srcs {
        if let Some(b) = output(ctx, s, &sn)? {
            bufs.push(b);
        }
    }
    Ok(dsp::mix(bufs.iter()))
}

fn output(ctx: &mut Ctx, node: Ref, pin: &str) -> mlua::Result<Option<Buf>> {
    let key = (node, pin.to_string());
    if let Some(b) = ctx.memo.get(&key) {
        return Ok(b.clone());
    }
    if !ctx.visiting.insert(node) {
        return Ok(None);
    }
    let lua = ctx.lua;
    let n = ctx.n;
    let (nodes, at) = (ctx.nodes, ctx.at);
    let class: std::borrow::Cow<str> = match at.get(&node) {
        Some(&i) => std::borrow::Cow::Borrowed(nodes[i].1.as_str()),
        None => std::borrow::Cow::Owned(class_of(world(lua)?.d(), node)),
    };
    let out = match class.as_ref() {
        "AudioPlayer" => {
            let w = world(lua)?;
            let m = media(lua)?;
            m.players.get(&node).and_then(|p| render_player(w.d(), node, p, n))
        }
        "AudioChannelMixer" => {
            let layout = dsp::layout(pe(world(lua)?.d(), node, "Layout", 1));
            let base = in_mix(ctx, node, "Input")?.map(|b| dsp::convert(&b, layout.len()));
            let mut any = base.is_some();
            let mut out = base.unwrap_or_else(|| dsp::silence(layout.len(), n));
            for pin in dsp::CHANNEL_PINS {
                let ch = dsp::pin_channel(pin).unwrap();
                if let Some(b) = in_mix(ctx, node, pin)? {
                    any = true;
                    if let Some(i) = layout.iter().position(|c| *c == ch) {
                        let mono = dsp::convert(&b, 1);
                        for (o, s) in out[i].iter_mut().zip(&mono[0]) {
                            *o += s;
                        }
                    }
                }
            }
            any.then_some(out)
        }
        "AudioChannelSplitter" => {
            let layout = dsp::layout(pe(world(lua)?.d(), node, "Layout", 1));
            in_mix(ctx, node, "Input")?.map(|b| {
                let conv = dsp::convert(&b, layout.len());
                if pin == "Output" {
                    conv
                } else {
                    let ch = dsp::pin_channel(pin);
                    match ch.and_then(|ch| layout.iter().position(|c| *c == ch)) {
                        Some(i) => vec![conv[i].clone()],
                        None => dsp::silence(1, n),
                    }
                }
            })
        }
        "AudioListener" => render_listener(ctx, node)?,
        "AudioWindSynthesizer" => {
            let (on, vol, profile) = {
                let w = world(lua)?;
                let d = w.d();
                (pb(d, node, "Enabled", true), pf(d, node, "Volume", 1.0), pe(d, node, "Profile", 0))
            };
            if on {
                let speed = {
                    let w = world(lua)?;
                    let d = w.d();
                    let ws = d.dom.descendants().find(|i| i.class.as_str() == "Workspace").map(|i| i.referent());
                    match ws.and_then(|ws| d.prop(ws, "GlobalWind")) {
                        Some(Variant::Vector3(v)) => (v.x * v.x + v.y * v.y + v.z * v.z).sqrt(),
                        _ => 0.0,
                    }
                };
                let mut m = media(lua)?;
                Some(m.wind.entry(node).or_default().render(n, speed, profile, vol))
            } else {
                None
            }
        }
        // No device / backend here (as Studio offline): nothing comes out.
        "AudioDeviceInput" | "AudioTextToSpeech" => None,
        // What Write() buffered, this block's share (see "stream pair").
        "AudioStreamWriter" => ctx.streams.get(&node).cloned(),
        // A VideoPlayer's soundtrack (Opus, media_video.rs) at its TimePosition.
        "VideoPlayer" => {
            let got = { let m = media(lua)?; misc::video_audio(&m, node) };
            match got {
                Some((pcm, pos)) => {
                    let w = world(lua)?;
                    let d = w.d();
                    let speed = pf(d, node, "PlaybackSpeed", 1.0).max(0.0) as f64;
                    let vol = pf(d, node, "Volume", 1.0);
                    Some(render_pcm(&pcm, pos, speed, vol, n))
                }
                None => None,
            }
        }
        c => {
            let side = if c == "AudioCompressor" { in_mix(ctx, node, "Sidechain")? } else { None };
            match in_mix(ctx, node, "Input")? {
                Some(mut b) => {
                    let w = world(lua)?;
                    let mut m = media(lua)?;
                    if !m.fx.contains_key(&node) {
                        if let Some(fx) = dsp::Fx::new(c) {
                            m.fx.insert(node, fx);
                        }
                    }
                    if let Some(fx) = m.fx.get_mut(&node) {
                        let p = NodeParams { d: w.d(), r: node, class: c };
                        fx.process(&p, &mut b, side.as_ref());
                    }
                    Some(b)
                }
                None => None,
            }
        }
    };
    ctx.visiting.remove(&node);
    ctx.memo.insert(key, out.clone());
    Ok(out)
}

fn frame_cached(ctx: &mut Ctx, r: Ref) -> mlua::Result<Option<Xform>> {
    if let Some(f) = ctx.frames.get(&r) {
        return Ok(*f);
    }
    let f = node_frame(ctx.lua, r)?;
    ctx.frames.insert(r, f);
    Ok(f)
}

/// What a listener hears: every emitter's input, attenuated
/// (GetAudibilityFor) and panned to stereo around the listener. A change of
/// gain or pan (the emitter or listener moved) glides across the block, as
/// Studio's mixer settles a jump within one block instead of stepping
/// (which clicks on every frame of a moving source).
fn render_listener(ctx: &mut Ctx, li: Ref) -> mlua::Result<Option<Buf>> {
    let lua = ctx.lua;
    let Some(fl) = frame_cached(ctx, li)? else { return Ok(None) };
    let mut out: Option<Buf> = None;
    let emitters = ctx.emitters;
    for &em in emitters {
        let a = audibility(lua, em, li)?;
        let target = match frame_cached(ctx, em)? {
            Some(fe) if a > 0.0 => {
                let local = fl.inverse().apply(fe.pos);
                let (pl, pr) = dsp::pan(local.x, local.length());
                (a * pl, a * pr)
            }
            _ => (0.0, 0.0),
        };
        let from = media(lua)?.pans.get(&(em, li)).copied();
        if target == (0.0, 0.0) && from.is_none_or(|f| f == (0.0, 0.0)) {
            media(lua)?.pans.remove(&(em, li));
            continue;
        }
        let Some(x) = in_mix(ctx, em, "Input")? else {
            media(lua)?.pans.remove(&(em, li));
            continue;
        };
        // A source that just started begins at its gain; one already heard glides.
        let from = from.unwrap_or(target);
        media(lua)?.pans.insert((em, li), target);
        let mono = dsp::convert(&x, 1);
        let o = out.get_or_insert_with(|| dsp::silence(2, ctx.n));
        let n = mono[0].len().max(1) as f32;
        for (i, s) in mono[0].iter().enumerate() {
            let k = (i + 1) as f32 / n;
            o[0][i] += s * (from.0 + (target.0 - from.0) * k);
            o[1][i] += s * (from.1 + (target.1 - from.1) * k);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod curve_tests {
    use super::*;

    /// A streamed AudioPlayer's 1-2 MB mp3 decoded on the game thread for
    /// 150-200 ms in one frame. A frame decodes there only up to
    /// AUDIO_SYNC_DECODE_BYTES; a file over it, or past it, goes to the
    /// decode workers.
    #[test]
    fn game_thread_audio_decoding_stops_at_the_frame_budget() {
        let budget = rustudio_core::mech::AUDIO_SYNC_DECODE_BYTES;
        let small = crate::audio::tests::wav(0.5, 8000);
        let large = crate::audio::tests::wav(budget as f64 / 16000.0 + 0.1, 8000);
        assert!(large.len() > budget && small.len() * 2 < budget);
        let pending = |g: Got| matches!(g, Got::Pending(_));
        let ready = |g: Got| matches!(g, Got::Ready(_));
        begin_frame_decodes();
        assert!(pending(decode("rbxassetid://9900012100", large.clone(), true)), "a file over the budget");
        let fit = budget / small.len();
        for i in 0..fit {
            assert!(ready(decode(&format!("rbxassetid://99000122{i:02}"), small.clone(), true)), "file {i} fits");
        }
        assert!(pending(decode("rbxassetid://9900012300", small.clone(), true)), "the frame's budget is spent");
        // (a legacy Sound never decodes on the game thread)
        begin_frame_decodes();
        assert!(pending(decode("rbxassetid://9900012301", small.clone(), false)));
        assert!(ready(decode("rbxassetid://9900012302", small.clone(), true)), "a new frame decodes at once again");
    }

    /// #16: a running place's audio (Sound.SoundId, AudioPlayer.Asset) is
    /// readable through GetWaveformAsync / AudioAnalyzer, so local files
    /// don't load, even with their samples already decoded and cached.
    #[test]
    fn local_audio_is_denied_even_if_pcm_is_cached() {
        let path = std::env::temp_dir().join(format!("rustudio-private-audio-{}.wav", std::process::id()));
        let path = path.to_string_lossy().into_owned();
        for id in [format!("file://{path}"), path.clone(), "private.wav".to_string()] {
            pcm_store(&id, Arc::new(Pcm { rate: 8000, chans: vec![vec![0.25, -0.25]] }));
            let denied = matches!(start_load(&id, true), Got::Failed(_)) && pcm_cached(&id).is_none();
            PCM.lock().unwrap().as_mut().unwrap().remove(&id);
            assert!(denied || rustudio_core::assets::local_content_opt_in(), "local audio cache bypass: {id}");
        }
        // Roblox content still plays from the cache.
        for id in ["rbxasset://sounds/x.wav", "rbxassetid://123", "rbxtemp://rustudio/tts/1"] {
            pcm_store(id, Arc::new(Pcm { rate: 8000, chans: vec![vec![0.25, -0.25]] }));
            let ready = matches!(start_load(id, true), Got::Ready(_));
            PCM.lock().unwrap().as_mut().unwrap().remove(id);
            assert!(ready, "{id}");
        }
    }

    /// Byte-for-byte what Studio saved (curves.rbxlx, 2026-11-08).
    #[test]
    fn curve_encoding_matches_studio() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let unhex = |h: &str| (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        assert_eq!(hex(&encode_curve(&[])), "00");
        assert_eq!(hex(&encode_curve(&[(0.0, 1.0), (10.0, 0.5), (30.0, 0.1)])), "00000000000000803f000020410000003f0000f041cdcccc3d");
        assert_eq!(hex(&encode_curve(&[(0.0, 1.0), (90.0, 0.25), (180.0, 0.0)])), "00000000000000803f0000b4420000803e0000344300000000");
        assert_eq!(hex(&encode_curve(&[(2.5, 0.75)])), "00000020400000403f");
        let back = decode_curve(&unhex("00000000000000803f0000004100000000"));
        assert_eq!(back, vec![(0.0, 1.0), (8.0, 0.0)]);
    }

    /// rustudio's place writer keeps it as Studio writes it.
    #[test]
    fn curve_saves_like_studio() {
        let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let e = dom.insert(
            root,
            rbx_dom_weak::InstanceBuilder::new("AudioEmitter").with_property(
                "DistanceAttenuation",
                Variant::BinaryString(encode_curve(&[(0.0, 1.0), (10.0, 0.5), (30.0, 0.1)]).into()),
            ),
        );
        let mut out = Vec::new();
        rbx_xml::to_writer_default(&mut out, &dom, &[e]).unwrap();
        let xml = String::from_utf8(out).unwrap();
        assert!(
            // rbx_xml writes BinaryStrings as CDATA; the payload is Studio's.
            xml.contains("<BinaryString name=\"DistanceAttenuation\"><![CDATA[AAAAAAAAAIA/AAAgQQAAAD8AAPBBzczMPQ==]]></BinaryString>"),
            "{xml}"
        );
        let mut bin = Vec::new();
        rbx_binary::to_writer(&mut bin, &dom, &[e]).unwrap();
        let back = rbx_binary::from_reader(&bin[..]).unwrap();
        let em = back.root().children()[0];
        match back.get_by_ref(em).unwrap().properties.get(&ustr("DistanceAttenuation")) {
            Some(Variant::BinaryString(b)) => assert_eq!(decode_curve(b.as_ref()).len(), 3),
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod asset_tests {
    use rustudio_core::doc::Document;
    use crate::runtime::{RunMode, Runtime, Side, World};

    fn run(code: &str) -> Vec<String> {
        run_for(code, 1)
    }

    fn run_for(code: &str, frames: usize) -> Vec<String> {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(code).set_name("=t").exec().unwrap();
        for _ in 0..frames {
            rt.step(1.0 / 60.0);
        }
        rt.leave().output.iter().map(|(_, t)| t.split("  —").next().unwrap_or("").to_string()).collect()
    }

    /// AudioStreamWriter -> Wire -> AudioStreamReader: pins, GetConnectedWires
    /// (empty without a wire and containing the wire from both ends with one),
    /// and WiringChanged(connected, pin, wire, other) on connect and destroy.
    #[test]
    fn stream_reader_writer_pins_wires_and_wiring_changed() {
        let out = run_for(
            r#"
            local wr = Instance.new("AudioStreamWriter")
            wr.Name = "W"
            wr.Parent = workspace
            local rd = Instance.new("AudioStreamReader")
            rd.Name = "R"
            rd.Parent = workspace
            print("pins", #wr:GetInputPins(), wr:GetOutputPins()[1], #wr:GetOutputPins(),
                rd:GetInputPins()[1], #rd:GetInputPins(), #rd:GetOutputPins())
            print("unwired", #wr:GetConnectedWires("Output"), #rd:GetConnectedWires("Input"))
            local function log(who)
                return function(connected, pin, wire, other)
                    print("wiring", who, connected, pin, wire.Name, other.Name)
                end
            end
            wr.WiringChanged:Connect(log("W"))
            rd.WiringChanged:Connect(log("R"))
            local w = Instance.new("Wire")
            w.Name = "Link"
            w.SourceInstance, w.TargetInstance = wr, rd
            w.Parent = workspace
            task.defer(function()
                print("connected", w.Connected, w.SourceName, w.TargetName)
                local a, b = wr:GetConnectedWires("Output"), rd:GetConnectedWires("Input")
                print("wired", #a, a[1] == w, #b, b[1] == w)
                print("wrong pin", #wr:GetConnectedWires("Input"), #rd:GetConnectedWires("Output"))
                -- A reader has no output pin, so it cannot be a source.
                local back = Instance.new("Wire")
                back.Parent = workspace
                back.SourceInstance, back.TargetInstance = rd, wr
                print("reversed", back.Connected)
                w:Destroy()
            end)
        "#,
            6,
        );
        for want in [
            "pins 0 Output 1 Input 1 0",
            "unwired 0 0",
            "wiring W true Output Link R",
            "wiring R true Input Link W",
            "connected true Output Input",
            "wired 1 true 1 true",
            "wrong pin 0 0",
            "reversed false",
            "wiring W false Output Link R",
            "wiring R false Input Link W",
        ] {
            assert!(out.iter().any(|l| l == want), "{want:?} not in {out:?}");
        }
        let at = |s: &str| out.iter().position(|l| l == s).unwrap();
        assert!(at("wiring W true Output Link R") < at("wiring R true Input Link W"), "{out:?}");
        assert!(at("wired 1 true 1 true") < at("wiring W false Output Link R"), "{out:?}");
        assert!(out.iter().any(|l| l.contains("has no \"Output\" output pin")), "{out:?}");
    }

    /// A writer wired into a rendered graph carries what was written: an
    /// AudioAnalyzer fed by it measures the samples (a constant 0.5 -> RMS
    /// and peak 0.5), and a reader on the same writer receives them.
    #[test]
    fn stream_writer_wired_into_a_rendered_graph_carries_its_samples() {
        let out = run_for(
            r#"
            local wr = Instance.new("AudioStreamWriter")
            wr.Parent = workspace
            local an = Instance.new("AudioAnalyzer")
            an.Parent = workspace
            local rd = Instance.new("AudioStreamReader")
            rd.Parent = workspace
            local a = Instance.new("Wire")
            a.SourceInstance, a.TargetInstance, a.Parent = wr, an, workspace
            local b = Instance.new("Wire")
            b.SourceInstance, b.TargetInstance, b.Parent = wr, rd, workspace
            local src = buffer.create(256 * 4)
            for i = 0, 255 do buffer.writef32(src, i * 4, 0.5) end
            task.spawn(function()
                for _ = 1, 4 do
                    wr:Write({ src })
                    task.wait()
                end
                local into = buffer.create(256 * 4)
                local got = rd:Read({ into })
                print("graph", a.Connected, b.Connected, an.RmsLevel, an.PeakLevel,
                    got, buffer.readf32(into, 0), buffer.readf32(into, 255 * 4))
            end)
        "#,
            10,
        );
        assert!(out.iter().any(|l| l == "graph true true 0.5 0.5 256 0.5 0.5"), "{out:?}");
    }

    /// Write -> Wire -> Read through the per-frame render: the writer's ring
    /// is bounded (Write returns the frames that fit, Space shrinks and
    /// recovers once the graph consumes them), the reader gets the exact
    /// samples, Peek leaves them and Read removes them. SampleRate and
    /// SampleFormat are fixed at 48000 / Float32.
    #[test]
    fn stream_writer_samples_reach_a_wired_reader() {
        let out = run_for(
            r#"
            local wr = Instance.new("AudioStreamWriter")
            wr.Parent = workspace
            local rd = Instance.new("AudioStreamReader")
            rd.Parent = workspace
            local w = Instance.new("Wire")
            w.SourceInstance, w.TargetInstance, w.Parent = wr, rd, workspace
            print("format", wr.SampleRate, rd.SampleRate, wr.SampleFormat, rd.SampleFormat)
            print("space", wr:Space())
            local src = buffer.create(200 * 4)
            for i = 0, 199 do buffer.writef32(src, i * 4, (i + 1) / 256) end
            print("wrote", wr:Write({ src }), wr:Space())
            local more = buffer.create(300 * 4)
            for i = 0, 299 do buffer.writef32(more, i * 4, -1) end
            print("full", wr:Write({ more }), wr:Space())
            print("arity", pcall(wr.Write, wr, {}), pcall(rd.Read, rd, { src, src }) == false)
            task.spawn(function()
                task.wait(0.05)
                print("recovered", wr:Space())
                local a, b = buffer.create(100 * 4), buffer.create(100 * 4)
                local n1, n2 = rd:Peek({ a }), rd:Peek({ b })
                print("peek", n1, n2, buffer.readf32(a, 0) * 256, buffer.readf32(b, 99 * 4) * 256)
                local r1 = buffer.create(100 * 4)
                print("read", rd:Read({ r1 }), buffer.readf32(r1, 0) * 256, buffer.readf32(r1, 99 * 4) * 256)
                local r2 = buffer.create(400 * 4)
                print("rest", rd:Read({ r2 }), buffer.readf32(r2, 0) * 256, buffer.readf32(r2, 99 * 4) * 256,
                    buffer.readf32(r2, 100 * 4), buffer.readf32(r2, 155 * 4))
                print("empty", rd:Read({ r2 }), rd:Peek({ r2 }))
            end)
        "#,
            8,
        );
        for want in [
            "format 48000 48000 Enum.AudioSampleFormat.Float32 Enum.AudioSampleFormat.Float32",
            "space 256",
            "wrote 200 56",
            "full 56 0",
            "recovered 256",
            "peek 100 100 1 100",
            "read 100 1 100",
            "rest 156 101 200 -1 -1",
            "empty 0 0",
        ] {
            assert!(out.iter().any(|l| l == want), "{want:?} not in {out:?}");
        }
        assert!(out.iter().any(|l| l.starts_with("arity false") && l.ends_with(" true")), "{out:?}");
    }

    #[test]
    fn api_tail_legacy_sound_methods() {
        run(r#"
            local s = Instance.new("Sound")
            assert(s.play ~= s.Play and s.stop ~= s.Stop)
            assert(s.pause ~= s.Pause and s.resume ~= s.Resume)
            s:play()
            assert(s.Playing)
            s:pause()
            assert(not s.Playing)
            s:resume()
            assert(s.Playing)
            s:stop()
            assert(not s.Playing)
            assert(not pcall(s.play, workspace))
        "#);
    }

    /// playSoundFromSource (Laser Tag): Clone a template, parent it to a bus,
    /// wire it, Play, Ended:Once(Destroy). Studio: the unparented clone
    /// isn't loaded (IsReady false, TimeLength 0), it loads and plays once
    /// parented, Ended fires once at its length and the clone is destroyed.
    #[test]
    fn cloned_player_loads_when_parented_and_ends_once() {
        let id = "rbxassetid://9900012026";
        super::pcm_store(id, std::sync::Arc::new(crate::audio::Pcm { rate: 48000, chans: vec![vec![0.25; 4800]; 2] }));
        let out = run_for(
            r#"
            local bus = Instance.new("AudioFader")
            bus.Parent = workspace
            local out = Instance.new("AudioDeviceOutput")
            out.Parent = workspace
            local w0 = Instance.new("Wire")
            w0.SourceInstance, w0.TargetInstance, w0.Parent = bus, out, bus
            local t = Instance.new("AudioPlayer")
            t.Asset = "rbxassetid://9900012026"
            t.Parent = workspace
            print("template", t.IsReady, t.TimeLength)
            local c = t:Clone()
            print("clone", c.IsReady, c.TimeLength)
            c.Parent = bus
            local w = Instance.new("Wire")
            w.SourceInstance, w.TargetInstance, w.Parent = c, bus, c
            c:Play()
            print("parented", c.IsReady, c.TimeLength, c.IsPlaying)
            local n = 0
            c.Ended:Connect(function()
                n += 1
                print("ended", n, c.IsPlaying)
                c:Destroy()
            end)
        "#,
            12,
        );
        for want in ["template true 0.1", "clone false 0", "parented true 0.1 true", "ended 1 false"] {
            assert!(out.iter().any(|l| l == want), "{want:?} not in {out:?}");
        }
        assert!(!out.iter().any(|l| l.starts_with("ended 2")), "{out:?}");
    }

    /// TECHDEV's SoundSet:Play (sword draw / sheathe / hit): Clone a loaded
    /// template Sound, parent it to a part, Play, `task.delay(TimeLength,
    /// Destroy)`. Studio 0.748, measured on Client and Server in Play and in
    /// Edit (checks/sound-clone-load): the unparented clone reads IsLoaded
    /// false / TimeLength 0; parented, it reads true and the asset's length on
    /// the next line; a clone under a Model is loaded once the Model is
    /// parented; unparented again it reads false / 0. rustudio waited for the
    /// 4 Hz media scan, so TimeLength read 0 and the sound was destroyed the
    /// next frame, silent.
    #[test]
    fn cloned_sound_is_loaded_once_parented_in_play() {
        let id = "rbxassetid://9900012031";
        super::pcm_store(id, std::sync::Arc::new(crate::audio::Pcm { rate: 48000, chans: vec![vec![0.25; 4800]; 2] }));
        let out = run_for(
            r#"
            task.spawn(function()
            local folder = Instance.new("Folder")
            folder.Parent = game:GetService("ReplicatedStorage")
            local t = Instance.new("Sound")
            t.SoundId = "rbxassetid://9900012031"
            t.Parent = folder
            print("template", t.IsLoaded, t.TimeLength)
            local part = Instance.new("Part")
            part.Parent = workspace
            local c = t:Clone()
            print("clone", c.IsLoaded, c.TimeLength)
            c.Parent = part
            print("parented", c.IsLoaded, c.TimeLength)
            c:Play()
            local gone = false
            task.delay(c.TimeLength, function() gone = true; c:Destroy() end)
            task.wait()
            print("next frame", c.Parent ~= nil, gone, c.IsPlaying)
            local m = Instance.new("Model")
            local mp = Instance.new("Part")
            mp.Parent = m
            local c2 = t:Clone()
            c2.Parent = mp
            print("in model", c2.IsLoaded, c2.TimeLength)
            m.Parent = workspace
            print("model parented", c2.IsLoaded, c2.TimeLength)
            c2.Parent = nil
            print("unparented", c2.IsLoaded, c2.TimeLength)
            local n = Instance.new("Sound")
            n.SoundId = "rbxassetid://9900012031"
            print("new", n.IsLoaded, n.TimeLength)
            n.Parent = part
            print("new parented", n.IsLoaded, n.TimeLength)
            end)
        "#,
            3,
        );
        for want in [
            "template true 0.1",
            "clone false 0",
            "parented true 0.1",
            "next frame true false true",
            "in model false 0",
            "model parented true 0.1",
            "unparented false 0",
            "new false 0",
            "new parented true 0.1",
        ] {
            assert!(out.iter().any(|l| l == want), "{want:?} not in {out:?}");
        }
    }

    /// Laser Tag's AudioPlayers load with the id in AudioContent (Studio
    /// saves Asset there); `Asset` reads it back like Studio, and setting
    /// either keeps the other in step (2026-11-12: Asset read "").
    #[test]
    fn audio_player_asset_and_audio_content_are_one_property() {
        let out = run(r#"
            local p = Instance.new("AudioPlayer")
            p.AudioContent = Content.fromUri("rbxassetid://17682716783")
            print("a", p.Asset)
            p.Asset = "rbxassetid://17686647820"
            print("b", p.AudioContent.Uri, p.Asset)
            print("c", Instance.new("AudioPlayer").Asset == "")
        "#);
        assert!(out.iter().any(|l| l == "a rbxassetid://17682716783"), "{out:?}");
        assert!(out.iter().any(|l| l == "b rbxassetid://17686647820 rbxassetid://17686647820"), "{out:?}");
        assert!(out.iter().any(|l| l == "c true"), "{out:?}");
    }

    #[test]
    fn edit_mode_loads_touched_sounds_and_allows_play_local_sound_without_place_scan() {
        let id = "rbxassetid://9900012099";
        let bulk = "rbxassetid://9900012098";
        super::pcm_store(id, std::sync::Arc::new(crate::audio::Pcm { rate: 48000, chans: vec![vec![0.25; 16300]; 2] }));
        super::pcm_store(bulk, std::sync::Arc::new(crate::audio::Pcm { rate: 48000, chans: vec![vec![0.1; 48000]; 2] }));

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let pre = doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Sound")
                .with_name("PreExisting")
                .with_property("SoundId", rbx_dom_weak::types::Variant::ContentId(bulk.into())),
        );

        let rt = Runtime::new().unwrap();
        let w = World::new(doc, RunMode::Edit);
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.step(1.0 / 60.0);
        // Place-wide scan must stay skipped in Edit mode: pre-existing untouched sound is not loaded.
        assert!(!crate::runtime::world(&rt.lua).unwrap().input.sound_len.contains_key(&pre));

        rt.lua
            .load(
                r#"
                local SS = game:GetService("SoundService")
                local s = Instance.new("Sound")
                s.SoundId = "rbxassetid://9900012099"
                assert(not s.IsLoaded and s.TimeLength == 0, "unparented sound must stay unloaded in Edit")
                s.Parent = workspace
                assert(s.IsLoaded and math.abs(s.TimeLength - (16300 / 48000)) < 1e-4, "parented sound must load in Edit")
                local ok, err = pcall(function() SS:PlayLocalSound(s) end)
                assert(ok, "PlayLocalSound must work in Edit: " .. tostring(err))
                assert(not s.Playing and not s.IsPlaying)
                s.Parent = nil
                assert(not s.IsLoaded and s.TimeLength == 0, "unparented sound must unload in Edit")
                -- Studio 0.748 Edit semantics: Play/Pause/Resume/Stop/Playing update flags and fire
                -- events without starting audible playback or advancing TimePosition.
                local pre = workspace:FindFirstChild("PreExisting")
                assert(not pre.IsLoaded)
                local evs = {}
                for _, name in { "Played", "Paused", "Resumed", "Stopped", "Ended", "DidLoop" } do
                    pre[name]:Connect(function() table.insert(evs, name) end)
                end
                pre.TimePosition = 0.25
                pre:Play()
                assert(pre.IsLoaded and math.abs(pre.TimeLength - 1.0) < 1e-4)
                assert(pre.Playing and pre.IsPlaying and not pre.IsPaused and math.abs(pre.TimePosition - 0.25) < 1e-6)
                pre:Pause()
                assert(not pre.Playing and not pre.IsPlaying and pre.IsPaused and math.abs(pre.TimePosition - 0.25) < 1e-6)
                pre:Resume()
                assert(pre.Playing and pre.IsPlaying and not pre.IsPaused and math.abs(pre.TimePosition - 0.25) < 1e-6)
                pre:Stop()
                assert(not pre.Playing and not pre.IsPlaying and pre.IsPaused and pre.TimePosition == 0)
                pre.TimePosition = 0.15
                pre.Playing = true
                assert(pre.Playing and pre.IsPlaying and not pre.IsPaused and math.abs(pre.TimePosition - 0.15) < 1e-6)
                pre.Playing = false
                assert(not pre.Playing and not pre.IsPlaying and pre.IsPaused and math.abs(pre.TimePosition - 0.15) < 1e-6)
                assert(table.concat(evs, ",") == "Played,Paused,Resumed,Stopped", "unexpected events: " .. table.concat(evs, ","))
                "#,
            )
            .set_name("=edit_sound_test")
            .exec()
            .unwrap();
        rt.step(1.0 / 60.0);
        let w = rt.leave();
        assert!(
            w.requests.sounds.iter().any(|(_, c)| *c == crate::runtime::ext::SoundCmd::PlayLocal),
            "PlayLocalSound should queue a PlayLocal request"
        );
        assert!(
            !w.requests.sounds.iter().any(|(r, c)| *r == pre && *c != crate::runtime::ext::SoundCmd::PlayLocal),
            "Play/Pause/Resume/Stop in Edit must not queue audible playback"
        );
    }
}

#[cfg(test)]
mod graph_tests {
    use super::*;
    use crate::runtime::{RunMode, Runtime, Side, World};

    /// The wire map `render` keeps (`Media::inputs`) is, after every frame,
    /// the one made fresh from the wires, while wires connect, change pins
    /// and ends, leave, and their ends leave and come back.
    #[test]
    fn kept_wire_map_is_the_one_made_fresh() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua
            .load(
                r#"
            local f = Instance.new("Folder", workspace)
            out = Instance.new("AudioDeviceOutput", f)
            fader = Instance.new("AudioFader", f)
            eq = Instance.new("AudioEqualizer", f)
            p1 = Instance.new("AudioPlayer", f)
            p2 = Instance.new("AudioPlayer", f)
            function wire(a, b)
                local w = Instance.new("Wire")
                w.SourceInstance = a
                w.TargetInstance = b
                w.Parent = f
                return w
            end
            w1 = wire(p1, fader); w2 = wire(fader, out); w3 = wire(p2, eq); w4 = wire(eq, out)
        "#,
            )
            .exec()
            .unwrap();
        let fresh = |lua: &Lua| -> Inputs {
            let m = media(lua).unwrap();
            let w = world(lua).unwrap();
            let mut inputs: Inputs = HashMap::new();
            for wr in &m.wire_order {
                if !m.wires.get(wr).is_some_and(|w| w.connected) {
                    continue;
                }
                if let (Some(s), sn, Some(t), tn) = wire_ends(w.d(), *wr) {
                    inputs.entry((t, tn)).or_default().push((s, sn));
                }
            }
            inputs
        };
        let mut most = 0;
        for (i, change) in [
            "",
            "w3.TargetInstance = fader",
            "w4:Destroy()",
            "eq.Parent = nil",
            "w5 = wire(p2, out)",
            "fader.Parent = nil",
            "fader.Parent = workspace",
            "w1.SourceName = 'Nope'",
            "w1.SourceName = 'Output'",
            "w2.Parent = nil",
            "",
        ]
        .into_iter()
        .enumerate()
        {
            rt.lua.load(change).exec().unwrap();
            rt.step(1.0 / 60.0);
            let want = fresh(&rt.lua);
            let m = media(&rt.lua).unwrap();
            let (rev, kept) = m.inputs.as_ref().expect("rendered");
            assert_eq!(*rev, m.graph_rev, "frame {i} ({change}): kept map out of date");
            assert_eq!(**kept, want, "frame {i} ({change})");
            most = most.max(want.values().map(Vec::len).sum::<usize>());
        }
        assert!(most >= 3, "wires connected: {most}");
    }

    #[test]
    fn pcm_cache_lru_evicts_unused_oldest_before_active_and_recent() {
        let make = |samples: usize| {
            Arc::new(Pcm {
                rate: 8000,
                chans: vec![vec![0.0; samples]],
            })
        };
        let mut cache = PcmCache::new();
        // Each entry is 1000 samples * 4 bytes = 4000 bytes; budget = 10000 bytes (fits 2).
        let a = make(1000);
        let b = make(1000);
        let c = make(1000);
        let d = make(1000);
        // Keep an external Arc to `a` (simulating an actively playing cutscene sound).
        let _active_a = a.clone();
        cache.insert_bounded("a", a, 8000, 10000);
        cache.insert_bounded("b", b, 8000, 10000);
        assert_eq!(cache.len(), 2);

        // Inserting `c` must evict unused `b` rather than active `a`, without wiping the cache!
        cache.insert_bounded("c", c, 8000, 10000);
        assert!(cache.get("a").is_some(), "active sound should stay cached");
        assert!(cache.get("c").is_some(), "newly inserted sound should stay cached");
        assert!(cache.get("b").is_none(), "unused sound should be evicted first");

        // Drop active ref on `a`, touch `a` so `c` is now older, then insert `d`:
        // `c` (least recently used) should be evicted while `a` stays intact.
        drop(_active_a);
        assert!(cache.get("a").is_some());
        cache.insert_bounded("d", d, 8000, 10000);
        assert!(cache.get("a").is_some(), "recently used sound should stay cached");
        assert!(cache.get("d").is_some(), "newly inserted sound should stay cached");
        assert!(cache.get("c").is_none(), "least recently used sound should be evicted");
        assert!(cache.total_bytes() <= 10000);
    }
}
