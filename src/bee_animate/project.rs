//! A project owns independent clip editors. Only the focused one receives editor input.
use super::{extras::*, host::BeeAnimatePlugin};
use crate::{
    anim_editor::{
        constants::{MAX_ANIMATION_LENGTH, TICK_FREQUENCY},
        event_preview::{Binding, Fragment, Preview, Settings},
        host::AnimationEditorPlugin,
        model::{AnimationData, Tick},
        ops, rig,
        state::{PlayState, ValidationSeverity},
    },
    plugin_host::native::{NativeHostCtx, NativePluginRequest},
};
use glam::{Mat3, Quat};
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::{
    doc::{self, Document},
    math::Xform,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const SAVE: &str = "bee_save_project";
pub const EXPORT: &str = "bee_export_project";
pub const OPEN: &str = "bee_open_project";

#[derive(Default)]
pub struct Actor {
    pub editor: AnimationEditorPlugin,
    pub props: Vec<AnimatedProp>,
}
#[derive(Default)]
pub struct Project {
    pub actors: Vec<Actor>,
    pub tracks: Vec<SceneTrack>,
    pub overview: bool,
    pub selected: Option<usize>,
    pub duration: Tick,
    pub message: String,
    pub playing: bool,
    pub looping: bool,
    pub clock: f64,
    pub key_drag: Option<(usize, Tick)>,
    pub camera_before: Option<CameraKey>,
    pub confirm_load: Option<Vec<u8>>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Values {
    Transform(#[serde(with = "crate::anim_editor::model::xform_wire")] Xform),
    Scalar(f32),
}
pub struct SceneTrack {
    pub target: Ref,
    pub property: String,
    pub keys: BTreeMap<Tick, Values>,
}

pub fn properties(class: &str) -> &'static [&'static str] {
    match class {
        "Lighting" => &["Brightness", "ClockTime", "ExposureCompensation"],
        "ParticleEmitter" => &["Rate", "TimeScale", "Brightness"],
        "PointLight" | "SpotLight" | "SurfaceLight" => &["Brightness"],
        "BloomEffect" => &["Intensity", "Size", "Threshold"],
        "BlurEffect" => &["Size"],
        "SunRaysEffect" => &["Intensity", "Spread"],
        "ColorCorrectionEffect" => &["Brightness", "Contrast", "Saturation"],
        "DepthOfFieldEffect" => &[
            "FocusDistance",
            "InFocusRadius",
            "NearIntensity",
            "FarIntensity",
        ],
        "Fire" => &["Size", "Heat"],
        "Smoke" => &["Opacity", "Size"],
        _ if doc::is_a(class, "BasePart") => &["CFrame"],
        _ => &[],
    }
}
impl SceneTrack {
    pub fn capture(&mut self, d: &Document, t: Tick) {
        let v = if self.property == "CFrame" {
            let Some(x) = doc::xform_of(d, self.target) else {
                return;
            };
            Values::Transform(x)
        } else {
            Values::Scalar(
                doc::f32_of(d.visual_prop(self.target, &self.property)).unwrap_or_default(),
            )
        };
        self.keys.insert(t, v);
    }
    pub fn sample(&self, t: Tick) -> Option<Values> {
        let mut left = self.keys.range(..=t);
        let mut right = self.keys.range(t..);
        let (&a, x) = left.next_back().or_else(|| self.keys.first_key_value())?;
        let (&b, y) = right.next().or_else(|| self.keys.last_key_value())?;
        if b <= a {
            return Some(x.clone());
        }
        let u = (t - a) as f32 / (b - a) as f32;
        Some(match (x, y) {
            (Values::Scalar(v), Values::Scalar(w)) => Values::Scalar(v + (w - v) * u),
            (Values::Transform(v), Values::Transform(w)) => Values::Transform(Xform {
                pos: v.pos.lerp(w.pos, u),
                rot: Mat3::from_quat(Quat::from_mat3(&v.rot).slerp(Quat::from_mat3(&w.rot), u)),
            }),
            _ => return None,
        })
    }
    pub fn clear(&self, d: &mut Document) {
        if self.property == "CFrame" {
            d.clear_visual_part_cframe(self.target)
        } else {
            d.set_visual_number(self.target, &self.property, None)
        }
    }
    pub fn apply(&self, d: &mut Document, t: Tick) {
        if !d.exists(self.target) {
            return;
        }
        match self.sample(t) {
            Some(Values::Scalar(v)) => d.set_visual_number(self.target, &self.property, Some(v)),
            Some(Values::Transform(x)) => d.set_visual_part_cframe(self.target, x),
            None => self.clear(d),
        }
    }
}

// A sibling ordinal disambiguates identically named rigs without storing session-local Refs.
#[derive(Serialize, Deserialize)]
struct Target(Vec<(String, String, usize)>);
impl Target {
    fn capture(d: &Document, mut r: Ref) -> Result<Self, String> {
        let mut path = vec![];
        while r != d.dom.root_ref() {
            let i = d.dom.get_by_ref(r).ok_or("Missing project target")?;
            let p = d
                .dom
                .get_by_ref(i.parent())
                .ok_or("Detached project target")?;
            let n = p
                .children()
                .iter()
                .take_while(|&&c| c != r)
                .filter_map(|&c| d.dom.get_by_ref(c))
                .filter(|c| c.name == i.name && c.class == i.class)
                .count();
            path.push((i.name.clone(), i.class.to_string(), n));
            r = i.parent();
        }
        path.reverse();
        Ok(Self(path))
    }
    fn resolve(&self, d: &Document) -> Result<Ref, String> {
        let mut r = d.dom.root_ref();
        for (name, class, n) in &self.0 {
            r = d
                .dom
                .get_by_ref(r)
                .ok_or("Missing parent")?
                .children()
                .iter()
                .copied()
                .filter(|&c| {
                    d.dom
                        .get_by_ref(c)
                        .is_some_and(|i| i.name == *name && i.class.as_str() == class)
                })
                .nth(*n)
                .ok_or_else(|| format!("Missing {class} {name} in this place"))?;
        }
        Ok(r)
    }
}
#[derive(Serialize, Deserialize)]
struct SavedProp {
    target: Target,
    #[serde(with = "crate::anim_editor::model::xform_wire")]
    initial: Xform,
    switches: Vec<PropParentSwitch>,
}
#[derive(Serialize, Deserialize)]
struct SavedActor {
    #[serde(default)]
    dirty: bool,
    target: Target,
    clip: Option<AnimationData>,
    props: Vec<SavedProp>,
    #[serde(default)]
    previews: SavedPreviews,
}
#[derive(Default, Serialize, Deserialize)]
struct SavedPreviews {
    muted: bool,
    scrub: bool,
    bindings: BTreeMap<String, Vec<(Target, u32)>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    scripts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    module: String,
}
#[derive(Serialize, Deserialize)]
struct SavedTrack {
    target: Target,
    property: String,
    keys: BTreeMap<Tick, Values>,
}
#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    playhead: Tick,
    #[serde(default)]
    overview: bool,
    duration: Tick,
    looping: bool,
    actors: Vec<SavedActor>,
    tracks: Vec<SavedTrack>,
    camera: CameraFxState,
    ghosts: OnionSkinConfig,
    paths: MotionPathConfig,
}

impl BeeAnimatePlugin {
    pub fn focus_actor(&mut self, i: usize, doc: &mut Document) {
        let t = self.inner.state.playback.playhead;
        let a = &mut self.project.actors[i];
        std::mem::swap(&mut self.inner, &mut a.editor);
        std::mem::swap(&mut self.extras.props, &mut a.props);
        a.editor.state.playback.set_play_state(PlayState::Pause);
        self.inner.state.playback.set_play_state(PlayState::Pause);
        self.inner.state.playback.playhead = t;
        self.inner.state.last_synced_selection = doc.selection.clone();
        self.step_all(doc, None);
    }
    pub fn add_actor(&mut self, r: Ref, ctx: &mut NativeHostCtx<'_>) {
        if self.inner.state.rig_cache.root_ref == Some(r) {
            return;
        }
        if let Some(i) = self
            .project
            .actors
            .iter()
            .position(|a| a.editor.state.rig_cache.root_ref == Some(r))
        {
            self.focus_actor(i, ctx.doc);
            return;
        }
        let mut a = Actor::default();
        a.editor.attach_rig(ctx.doc, r, ctx.requests);
        if !a.editor.state.active {
            self.project.message = "Invalid animation rig".into();
            return;
        }
        if self.inner.state.active {
            self.inner.state.playback.set_play_state(PlayState::Pause);
            self.project.actors.push(a);
            self.focus_actor(self.project.actors.len() - 1, ctx.doc);
        } else {
            self.inner = a.editor;
            self.inner.state.last_synced_selection = ctx.doc.selection.clone();
        }
    }
    pub fn sync_actors(&mut self, ctx: &mut NativeHostCtx<'_>) {
        if ctx.is_playing {
            return;
        }
        if self.inner.state.last_synced_selection != ctx.doc.selection {
            let mut seen = HashSet::new();
            for mut r in ctx.doc.selection.clone() {
                while let Some(inst) = ctx.doc.dom.get_by_ref(r) {
                    if rig::is_valid_rig_candidate(ctx.doc, r) {
                        if seen.insert(r) {
                            self.add_actor(r, ctx)
                        }
                        break;
                    }
                    r = inst.parent();
                }
            }
            self.inner.state.last_synced_selection = ctx.doc.selection.clone();
        }
        self.project.actors.retain_mut(|a| {
            if a.editor
                .state
                .rig_cache
                .root_ref
                .is_some_and(|r| ctx.doc.exists(r))
            {
                return true;
            }
            reset_animated_props(ctx.doc, &a.props);
            a.editor.release(ctx.doc);
            false
        });
        if self
            .inner
            .state
            .rig_cache
            .root_ref
            .is_none_or(|r| !ctx.doc.exists(r))
            && !self.project.actors.is_empty()
        {
            let a = self.project.actors.pop().unwrap();
            reset_animated_props(ctx.doc, &self.extras.props);
            self.inner.release(ctx.doc);
            self.inner = a.editor;
            self.extras.props = a.props;
            self.inner.state.last_synced_selection = ctx.doc.selection.clone();
        }
    }
    pub fn end_tick(&self) -> Tick {
        let clip = std::iter::once(&self.inner)
            .chain(self.project.actors.iter().map(|a| &a.editor))
            .filter_map(|e| e.state.animation_data.as_ref().map(|d| d.metadata.end_tick))
            .max()
            .unwrap_or_default();
        let keys = self
            .project
            .tracks
            .iter()
            .filter_map(|t| t.keys.keys().next_back())
            .chain(self.extras.camera_fx.keys.keys().next_back())
            .copied()
            .max()
            .unwrap_or_default();
        let fx = &self.extras.camera_fx;
        let step = super::ops::ticks_per_frame(self.inner.state.frame_rate.max(1));
        let fx_end = fx
            .shakes
            .iter()
            .map(|v| (v.tick, v.duration_frames))
            .chain(fx.impacts.iter().map(|v| (v.tick, v.duration_frames)))
            .map(|(t, n)| t.saturating_add(step.saturating_mul(n as i32)))
            .max()
            .unwrap_or(0);
        clip.max(keys)
            .max(fx_end)
            .max(self.project.duration)
            .max(TICK_FREQUENCY)
            .min(MAX_ANIMATION_LENGTH)
    }
    pub fn clear_scene(&mut self, doc: &mut Document) {
        for mut a in self.project.actors.drain(..) {
            reset_animated_props(doc, &a.props);
            a.editor.release(doc)
        }
        for tr in self.project.tracks.drain(..) {
            tr.clear(doc)
        }
        reset_animated_props(doc, &self.extras.props);
        self.extras.props.clear();
        self.extras.camera_fx = Default::default();
        self.extras.collapse_mode = super::CollapseMode::Standard;
        self.project = Default::default();
    }
    pub fn encode(&self, d: &Document) -> Result<Vec<u8>, String> {
        let mut actors = vec![];
        for (editor, props) in std::iter::once((&self.inner, &self.extras.props))
            .chain(self.project.actors.iter().map(|a| (&a.editor, &a.props)))
        {
            let Some(r) = editor.state.rig_cache.root_ref else {
                continue;
            };
            let props = props
                .iter()
                .map(|p| {
                    Ok(SavedProp {
                        target: Target::capture(d, p.part_ref)?,
                        initial: p.initial_cframe,
                        switches: p.switches.clone(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let mut previews = SavedPreviews::default();
            if let Some(p) = &editor.state.event_preview {
                previews.module = p.link.handle.and_then(|r| d.prop(r,"Source")).and_then(|v| match v {
                    Variant::String(s) => Some(s), _ => None,
                }).unwrap_or_else(|| p.link.source.clone());
                previews.muted = p.settings.muted;
                previews.scrub = p.settings.scrub;
                previews.scripts = p
                    .settings
                    .scripts
                    .iter()
                    .map(|(name, f)| (name.clone(), f.source.clone()))
                    .collect();
                for (name, list) in &p.settings.bindings {
                    for binding in list {
                        if let Ok(target) = Target::capture(d, binding.target) {
                            previews
                                .bindings
                                .entry(name.clone())
                                .or_default()
                                .push((target, binding.count));
                        }
                    }
                }
            }
            actors.push(SavedActor {
                dirty: editor.state.is_dirty,
                previews,
                target: Target::capture(d, r)?,
                clip: editor.state.animation_data.clone(),
                props,
            });
        }
        let tracks = self
            .project
            .tracks
            .iter()
            .map(|tr| {
                Ok(SavedTrack {
                    target: Target::capture(d, tr.target)?,
                    property: tr.property.clone(),
                    keys: tr.keys.clone(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        serde_json::to_vec(&File {
            version: 1,
            playhead: self.inner.state.playback.playhead,
            overview: self.project.overview,
            duration: self.project.duration,
            looping: self.project.looping,
            actors,
            tracks,
            camera: self.extras.camera_fx.clone(),
            ghosts: self.extras.onion_skin.clone(),
            paths: self.extras.motion_paths.clone(),
        })
        .map_err(|e| e.to_string())
    }
    pub fn decode(&mut self, d: &mut Document, bytes: &[u8]) -> Result<(), String> {
        let file: File = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if file.version != 1 || !(0..=MAX_ANIMATION_LENGTH).contains(&file.duration) {
            return Err("Unsupported project version or duration".into());
        }
        let valid = |t: &Tick| (0..=MAX_ANIMATION_LENGTH).contains(t);
        if !file.camera.keys.keys().all(valid)
            || !file.camera.easing.keys().all(valid)
            || file
                .camera
                .impacts
                .iter()
                .any(|v| !valid(&v.tick) || v.duration_frames > 10000)
            || file
                .camera
                .shakes
                .iter()
                .any(|v| !valid(&v.tick) || v.duration_frames > 10000)
            || file.paths.range_frames > 10000
            || file.ghosts.before_count > 5
            || file.ghosts.after_count > 5
        {
            return Err("Invalid camera or preview settings".into());
        }
        let mut seen = HashSet::new();
        let mut actors = vec![];
        let mut tracks = vec![];
        // Resolve and validate everything before releasing the open project.
        for actor in file.actors {
            if let Some(clip) = &actor.clip {
                if !(1..=TICK_FREQUENCY as u32).contains(&clip.metadata.frame_rate)
                    || !valid(&clip.metadata.end_tick)
                    || !clip.get_summary_ticks().iter().all(valid)
                    || !clip.events.keyframes.iter().all(valid)
                {
                    return Err("Invalid rig timing".into());
                }
            }
            let r = actor.target.resolve(d)?;
            if !seen.insert(r)
                || !rig::is_valid_rig_candidate(d, r)
                || rig::validate_rig(d, r)
                    .iter()
                    .any(|i| i.severity == ValidationSeverity::Error)
            {
                return Err("Invalid or repeated rig".into());
            }
            let mut props = vec![];
            for p in actor.props {
                let part_ref = p.target.resolve(d)?;
                if !doc::is_a(
                    d.class_of(part_ref).unwrap_or_default().as_str(),
                    "BasePart",
                ) || !p.switches.iter().all(|v| valid(&v.tick))
                {
                    return Err("Invalid prop track".into());
                }
                props.push(AnimatedProp {
                    name: d.dom.get_by_ref(part_ref).unwrap().name.clone(),
                    part_ref,
                    initial_cframe: p.initial,
                    switches: p.switches,
                });
            }
            actors.push((r, actor.clip, props, actor.previews, actor.dirty));
        }
        for tr in file.tracks {
            let target = tr.target.resolve(d)?;
            if !properties(d.class_of(target).unwrap_or_default().as_str())
                .contains(&tr.property.as_str())
                || tr.keys.iter().any(|(t, v)| {
                    !(0..=MAX_ANIMATION_LENGTH).contains(t)
                        || matches!(v, Values::Transform(_)) != (tr.property == "CFrame")
                })
            {
                return Err("Invalid scene track".into());
            }
            tracks.push(SceneTrack {
                target,
                property: tr.property,
                keys: tr.keys,
            });
        }
        self.release(d);
        self.inner = AnimationEditorPlugin::default();
        self.inner.state.last_synced_selection = d.selection.clone();
        self.project.tracks = tracks;
        self.project.duration = file.duration;
        self.project.looping = file.looping;
        for (r, clip, props, previews, dirty) in actors.into_iter().rev() {
            let mut editor = AnimationEditorPlugin::default();
            editor.state.rig_cache = rig::build_rig_cache(d, r);
            editor.state.active = true;
            if let Some(clip) = clip {
                let end = clip.metadata.end_tick;
                ops::load_animation_data(&mut editor.state, clip);
                editor.state.is_dirty = dirty;
                editor
                    .state
                    .animation_data
                    .as_mut()
                    .unwrap()
                    .metadata
                    .end_tick = end;
            }
            editor.state.event_preview.get_or_insert_with(Default::default).link.source = previews.module;
            let mut settings = Settings {
                muted: previews.muted,
                scrub: previews.scrub,
                scripts: previews
                    .scripts
                    .into_iter()
                    .map(|(name, source)| (name, Fragment::loaded(source)))
                    .collect(),
                ..Default::default()
            };
            for (name, list) in previews.bindings {
                for (path, count) in list {
                    let target = path.resolve(d).ok().filter(|&r| {
                        matches!(
                            (d.class_of(r).as_deref(), count),
                            (Some("Sound"), 0) | (Some("ParticleEmitter"), 1..=1000)
                        )
                    });
                    if let Some(target) = target {
                        settings
                            .bindings
                            .entry(name.clone())
                            .or_default()
                            .push(Binding { target, count });
                    } else {
                        self.project.message =
                            format!("Skipped missing or invalid preview for {name}");
                    }
                }
            }
            editor
                .state
                .event_preview
                .get_or_insert_with(Box::<Preview>::default)
                .settings = settings;
            editor.state.last_synced_selection = d.selection.clone();
            self.project.actors.push(Actor { editor, props });
        }
        if let Some(a) = self.project.actors.pop() {
            self.inner = a.editor;
            self.extras.props = a.props
        }
        self.extras.camera_fx = file.camera;
        self.extras.onion_skin = file.ghosts;
        self.extras.motion_paths = file.paths;
        self.project.actors.reverse();
        self.project.overview = file.overview || !self.inner.state.active;
        self.inner.state.playback.playhead = file.playhead.clamp(0, self.end_tick());
        self.step_all(d, None);
        Ok(())
    }
    /// Data module, not an executable scene player. An arbitrary label can contain
    /// a Luau closing delimiter, so choose a delimiter absent from the payload.
    pub fn module_source(&self, doc: &Document) -> Result<String, String> {
        let json = String::from_utf8(self.encode(doc)?).map_err(|e| e.to_string())?;
        let mut eq = String::new();
        while json.contains(&format!("]{eq}]")) {
            eq.push('=')
        }
        Ok(format!("-- Clip Editor+ project data, 2400 ticks per second\nreturn game:GetService(\"HttpService\"):JSONDecode([{eq}[{json}]{eq}])\n"))
    }
    pub fn dialog(ctx: &mut NativeHostCtx<'_>, save: bool) {
        ctx.requests.push(NativePluginRequest::OpenFileDialog {
            tag: if save { SAVE } else { OPEN }.into(),
            title: if save {
                "Save Clip Editor+ project"
            } else {
                "Open Clip Editor+ project"
            }
            .into(),
            default_name: save.then(|| "Scene.bee".into()),
            filters: vec![("Clip Editor+ project".into(), vec!["bee".into()])],
            save,
        });
    }
}

pub(super) fn write(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::autosave::atomic_write_file(path, bytes)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, bytes);
        Err("Local project files require the desktop editor".into())
    }
}

pub(super) fn move_key<T>(keys: &mut BTreeMap<Tick, T>, from: Tick, to: Tick) -> bool {
    if keys.contains_key(&to) {
        return false;
    }
    if let Some(v) = keys.remove(&from) {
        keys.insert(to, v);
        true
    } else {
        false
    }
}
