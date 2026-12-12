//! Agent access to the same clip, undo stack, IK solver and FK sampler as Clip Editor Plus.
use super::tree;
use crate::{
    anim_editor::{
        constants::*,
        events, history, ik,
        model::{AnimationData, Track, TrackType},
        ops, rig, selection, serialization,
        state::{ActiveDialog, EditorState, PlayState, ValidationSeverity},
    },
    app::Editor,
    bee_animate::{
        self,
        extras::sample_rig_world_at,
        ops::{self as bee, EasingPreset},
        BeeAnimatePlugin, PLUGIN_ID,
    },
    plugin_host::native::NativeHostCtx,
};
use glam::{EulerRot, Mat3, Quat, Vec3};
use rustudio_core::{doc::Document, math::Xform};
use serde::Deserialize;
use serde_json::{json, Value as J};
use std::collections::{BTreeMap, BTreeSet};

type R<T> = Result<T, String>;
fn tick(f: u32, fps: u32) -> R<i32> {
    if f > MAX_TIME as u32 * fps {
        return Err(format!("Frame {f} exceeds clip limit"));
    }
    Ok((f as f64 * TICK_FREQUENCY as f64 / fps as f64).round() as i32)
}
fn frame(t: i32, fps: u32) -> u32 {
    (t as f64 * fps as f64 / TICK_FREQUENCY as f64).round() as u32
}
fn transform(x: Xform) -> J {
    let (a, b, c) = Quat::from_mat3(&x.rot).normalize().to_euler(EulerRot::XYZ);
    json!({"position":x.pos.to_array(),"rotation":([a,b,c].map(f32::to_degrees))})
}
fn check_part(s: &EditorState, name: &str) -> R<()> {
    if s.rig_cache.root_part_name.as_deref() == Some(name)
        || s.rig_cache.joints_by_part.contains_key(name)
    {
        Ok(())
    } else {
        Err(format!(
            "Unknown part {name:?}. Use bee_inspect for exact part names."
        ))
    }
}
fn summary(s: &EditorState, doc: &Document) -> J {
    let Some(d) = &s.animation_data else {
        return J::Null;
    };
    let fps = s.frame_rate;
    let module = s
        .event_preview
        .as_ref()
        .and_then(|p| p.link.handle)
        .filter(|&r| doc.exists(r))
        .map(|r| tree::path(doc, r));
    json!({"clip_id":d.metadata.guid,"name":d.metadata.name,"fps":fps,"end_frame":frame(d.metadata.end_tick,fps),
        "playhead":frame(s.playback.playhead,fps),"looping":d.metadata.looping,"curves":d.is_channel_animation(),
        "dirty":s.is_dirty,"event_module":module,"rig":s.rig_cache.root_ref.map(tree::id)})
}

fn inspect(b: &BeeAnimatePlugin, doc: &Document, a: &J) -> R<J> {
    let r = match a.get("rig") {
        Some(v) => tree::resolve(doc, v.as_str().ok_or("Expected rig path")?)?,
        None => b
            .inner
            .state
            .rig_cache
            .root_ref
            .ok_or("Supply a rig path or id from get_tree")?,
    };
    if !rig::is_valid_rig_candidate(doc, r) {
        return Err("Expected an animation rig Model".into());
    }
    let actors = std::iter::once(&b.inner).chain(b.project.actors.iter().map(|a| &a.editor));
    let active = actors
        .clone()
        .find(|e| e.state.rig_cache.root_ref == Some(r))
        .map(|e| &e.state);
    let fresh;
    let rig = if let Some(s) = active {
        &s.rig_cache
    } else {
        fresh = rig::build_rig_cache(doc, r);
        &fresh
    };
    let joints:BTreeMap<_,_>=rig.joints_by_part.iter().map(|(n,j)|(n,json!({"parent":j.part0_name,"joint":j.name,"kind":format!("{:?}",j.kind),"c0":transform(j.c0),"c1":transform(j.c1)}))).collect();
    let saves: Vec<_> = rig::list_anim_saves(doc, r)
        .0
        .iter()
        .map(|e| json!({"id":tree::id(e.anim_ref),"name":e.name}))
        .collect();
    let mut tracks = BTreeMap::new();
    let mut markers = vec![];
    if let Some(s) = active {
        if let Some(d) = &s.animation_data {
            if let Some(root) = d.instances.get("Root") {
                for (name, t) in &root.tracks {
                    let mut ticks = BTreeSet::new();
                    t.collect_ticks(&mut ticks);
                    let frames: Vec<_> = ticks
                        .iter()
                        .take(512)
                        .map(|&t| frame(t, s.frame_rate))
                        .collect();
                    tracks.insert(name, json!({"count":ticks.len(),"frames":frames}));
                }
            }
            for (&t, row) in &d.events.data {
                markers.push(json!({"frame":frame(t,s.frame_rate),"events":row}));
            }
        }
    }
    Ok(
        json!({"rig":tree::path(doc,r),"rig_id":tree::id(r),"type":format!("{:?}",rig.rig_type),"root":rig.root_part_name,
        "root_world":rig.root_cframe.map(transform),"scale":rig.rig_scale,"joints":joints,"saved":saves,
        "focused":b.inner.state.rig_cache.root_ref==Some(r),"clip":active.map(|s|summary(s,doc)),
        "actors":actors.filter_map(|e|e.state.rig_cache.root_ref.map(tree::id)).collect::<Vec<_>>(),
        "tracks":tracks,"markers":markers,"issues":rig.validation_issues.iter().map(|v|&v.message).collect::<Vec<_>>() }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    rig: String,
    new_clip: Option<String>,
    saved_clip: Option<String>,
    fps: Option<u32>,
}
fn open(b: &mut BeeAnimatePlugin, ctx: &mut NativeHostCtx<'_>, o: Open) -> R<J> {
    let r = tree::resolve(ctx.doc, &o.rig)?;
    if !rig::is_valid_rig_candidate(ctx.doc, r) {
        return Err("Expected a rig Model".into());
    }
    if let Some(issue) = rig::validate_rig(ctx.doc, r)
        .iter()
        .find(|i| i.severity == ValidationSeverity::Error)
    {
        return Err(issue.message.clone());
    }
    if o.new_clip.is_some() && o.saved_clip.is_some() || o.fps.is_some() && o.new_clip.is_none() {
        return Err("Use new_clip with optional fps, or saved_clip".into());
    }
    let saves = rig::list_anim_saves(ctx.doc, r).0;
    let mut saved = None;
    let data = if let Some(name) = o.new_clip {
        let fps = o.fps.unwrap_or(30);
        if !(MIN_FRAMERATE..=MAX_FRAMERATE).contains(&fps)
            || name.trim().is_empty()
            || name == AUTOMATIC_SAVE_NAME
        {
            return Err("Invalid clip name or fps".into());
        }
        if saves.iter().any(|e| e.name == name) {
            return Err("Clip already exists. Use saved_clip or another name.".into());
        }
        let mut d = AnimationData::new_rig_animation(name);
        d.metadata.frame_rate = fps;
        Some(d)
    } else if let Some(path) = o.saved_clip {
        let id = tree::resolve(ctx.doc, &path)?;
        if !saves.iter().any(|e| e.anim_ref == id) {
            return Err("Choose a saved clip belonging to this rig".into());
        }
        saved = Some(id);
        Some(
            if ctx.doc.class_of(id).as_deref() == Some("CurveAnimation") {
                serialization::from_curve_animation(ctx.doc, id, DEFAULT_FRAMERATE)?
            } else {
                serialization::from_keyframe_sequence(ctx.doc, id, DEFAULT_FRAMERATE)?
            },
        )
    } else {
        None
    };
    b.restore_suspended(ctx);
    if !matches!(
        b.inner.state.active_dialog,
        ActiveDialog::None | ActiveDialog::CreateNewAnimation { .. }
    ) {
        return Err("Close the active animation dialog first".into());
    }
    if data.is_some()
        && std::iter::once(&b.inner)
            .chain(b.project.actors.iter().map(|a| &a.editor))
            .any(|editor| editor.state.rig_cache.root_ref == Some(r) && editor.state.is_dirty)
    {
        return Err("Save the current clip before switching".into());
    }
    b.add_actor(r, ctx);
    let s = &mut b.inner.state;
    if s.rig_cache.root_ref != Some(r) {
        return Err("Could not attach rig".into());
    }
    if let Some(data) = data {
        if s.is_dirty {
            return Err("Save the current clip before switching".into());
        }
        s.active_dialog = ActiveDialog::None;
        s.event_preview = Some(Default::default());
        ops::load_animation_data(s, data);
        s.active_clip_ref = saved;
        s.is_dirty = false;
        s.playback.playhead = 0;
    }
    s.last_synced_selection = ctx.doc.selection.clone();
    finish(b, ctx)
}
fn finish(b: &mut BeeAnimatePlugin, ctx: &mut NativeHostCtx<'_>) -> R<J> {
    b.project.playing = false;
    let s = &mut b.inner.state;
    s.playback.set_play_state(PlayState::Pause);
    let warning = bee_animate::live::sync(ctx.doc, s, false).err();
    let mut out = json!({"clip":summary(s,ctx.doc),"rig":s.rig_cache.root_ref.map(tree::id)});
    if let Some(msg) = warning {
        out["event_module_warning"] = json!(msg)
    }
    b.step_all(ctx.doc, Some(ctx.cam));
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    clip_id: String,
    looping: Option<bool>,
    #[serde(default)]
    poses: Vec<Pose>,
    #[serde(default)]
    markers: Vec<Marker>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pose {
    frame: u32,
    copy_frame: Option<u32>,
    #[serde(default)]
    mirror: bool,
    easing: Option<EasingPreset>,
    #[serde(default)]
    joints: Vec<Joint>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Joint {
    part: String,
    position: Option<[f32; 3]>,
    rotation: Option<[f32; 3]>,
    ik_target: Option<[f32; 3]>,
    easing: Option<EasingPreset>,
    #[serde(default)]
    delete: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    frame: u32,
    name: String,
    parameter: Option<String>,
    #[serde(default)]
    delete: bool,
}

fn patch(t: &mut Track, at: i32, easing: Option<EasingPreset>, delete: bool) -> bool {
    let mut hit = t.data.contains_key(&at);
    if delete {
        t.delete_keyframe(at);
    } else if let Some(e) = easing {
        let mut p = e.to_patch();
        if t.is_curve_track {
            p.easing_style = None;
            p.easing_direction = None;
        } else {
            p.interpolation_mode = None;
        }
        t.set_keyframe_data(at, &p);
    }
    for child in t.components.values_mut() {
        hit |= patch(child, at, easing, delete)
    }
    hit
}
fn key(s: &mut EditorState, n: &str, t: i32, x: Xform, e: Option<EasingPreset>) -> R<()> {
    check_part(s, n)?;
    if !x.pos.is_finite() || !x.rot.is_finite() {
        return Err("Nonfinite transform".into());
    }
    bee::write_joint_cframe(s, n, t, x);
    let tr = s
        .animation_data
        .as_mut()
        .unwrap()
        .get_track_mut("Root", &[n.into()])
        .ok_or("Unable to create track")?;
    if !patch(tr, t, e, false) {
        return Err(format!("Key not written for {n}"));
    }
    Ok(())
}
fn edit(doc: &Document, s: &mut EditorState, input: Edit) -> R<Vec<J>> {
    if input.poses.len() > 256
        || input.markers.len() > 256
        || input.poses.iter().map(|p| p.joints.len()).sum::<usize>() > 2048
    {
        return Err("Split into smaller batches (256 poses, 2048 joints, 256 markers)".into());
    }
    if input.poses.is_empty() && input.markers.is_empty() && input.looping.is_none() {
        return Err("Empty edit".into());
    }
    if s.animation_data
        .as_ref()
        .is_none_or(|d| d.metadata.guid != input.clip_id)
    {
        return Err("Clip changed".into());
    }
    // Stage every change, including IK and dependent copies. No partial keys on failure.
    let mut next = EditorState {
        animation_data: s.animation_data.clone(),
        rig_cache: s.rig_cache.clone(),
        settings: s.settings.clone(),
        frame_rate: s.frame_rate,
        ..Default::default()
    };
    let mut errors = vec![];
    let mut budget = 2048usize;
    let fps = s.frame_rate;
    if let Some(v) = input.looping {
        next.animation_data.as_mut().unwrap().set_looping(v);
    }
    for p in input.poses {
        let t = tick(p.frame, fps)?;
        if let Some(f) = p.copy_frame {
            let src = tick(f, fps)?;
            let tracks = &next
                .animation_data
                .as_ref()
                .unwrap()
                .instances
                .get("Root")
                .ok_or("No pose tracks")?
                .tracks;
            let keys: Vec<_> = tracks
                .iter()
                .filter(|(_, tr)| tr.track_type != TrackType::Facs)
                .map(|(part, _)| {
                    let x = bee::evaluate_joint_cframe(&next, part, src);
                    if p.mirror {
                        (bee::mirror_part_name(part), bee::mirror_xform_sagittal(x))
                    } else {
                        (part.clone(), x)
                    }
                })
                .collect();
            if keys.is_empty() {
                return Err("No pose tracks to copy".into());
            }
            budget = budget
                .checked_sub(keys.len())
                .ok_or("Split into smaller pose batches")?;
            for (n, x) in keys {
                key(&mut next, &n, t, x, p.easing)?;
            }
        } else if p.mirror || p.joints.is_empty() {
            return Err("Specify joints or copy_frame. Mirror requires copy_frame.".into());
        }
        for j in p.joints {
            budget = budget
                .checked_sub(1)
                .ok_or("Split into smaller pose batches")?;
            let n = &j.part;
            check_part(&next, n)?;
            let e = j.easing.or(p.easing);
            if j.delete {
                if j.position.is_some() || j.rotation.is_some() || j.ik_target.is_some() {
                    return Err("Delete cannot also set a transform".into());
                }
                let tr = next
                    .animation_data
                    .as_mut()
                    .unwrap()
                    .get_track_mut("Root", &[n.clone()])
                    .ok_or("Missing track")?;
                if !patch(tr, t, None, true) {
                    return Err(format!("No key at {} on {n}", p.frame));
                }
                continue;
            }
            if j.position.is_none() && j.rotation.is_none() && j.ik_target.is_none() && e.is_none()
            {
                return Err("Provide a transform or easing".into());
            }
            let rot = j.rotation.map(|v| {
                let [a, b, c] = v.map(f32::to_radians);
                Mat3::from_euler(EulerRot::XYZ, a, b, c)
            });
            if let Some(pos) = j.ik_target {
                if j.position.is_some() {
                    return Err("Use either local position or ik_target".into());
                }
                let world = sample_rig_world_at(&next, doc, t);
                let target = Xform {
                    pos: Vec3::from_array(pos),
                    rot: rot.unwrap_or(world.get(n).ok_or("No world transform for IK")?.rot),
                };
                let result =
                    ik::solve_sampled_limb(doc, &next, t, n, &world, target, rot.is_some())
                        .ok_or_else(|| format!("Cannot solve {n}"))?;
                for (part, x) in result.joint_transforms {
                    key(&mut next, &part, t, x, e)?;
                }
                let actual = sample_rig_world_at(&next, doc, t)
                    .get(n)
                    .ok_or("IK part missing")?
                    .pos;
                errors.push(json!({"frame":p.frame,"part":n,"actual":actual.to_array(),"error_studs":actual.distance(target.pos)}));
            } else {
                let mut x = bee::evaluate_joint_cframe(&next, n, t);
                if let Some(v) = j.position {
                    x.pos = Vec3::from_array(v)
                }
                if let Some(v) = rot {
                    x.rot = v
                }
                key(&mut next, n, t, x, e)?;
            }
        }
    }
    let d = next.animation_data.as_mut().unwrap();
    for m in input.markers {
        let t = tick(m.frame, fps)?;
        if m.name.trim().is_empty() {
            return Err("Empty marker name".into());
        }
        if m.delete {
            d.remove_event(t, &m.name)
        } else {
            d.add_event(t, &m.name, "");
            d.set_event_value(t, &m.name, m.parameter.unwrap_or_default());
        }
    }
    d.set_end_tick();
    if next.animation_data == s.animation_data {
        return Ok(errors);
    }
    history::add_waypoint(s);
    if !next.animation_data.as_ref().unwrap().events.data.is_empty() {
        s.settings.show_events = true;
    }
    s.animation_data = next.animation_data;
    Ok(errors)
}

fn sample(doc: &Document, s: &EditorState, a: &J) -> R<J> {
    let frames: Vec<u32> =
        serde_json::from_value(a["frames"].clone()).map_err(|e| e.to_string())?;
    let parts: Vec<String> =
        serde_json::from_value(a["parts"].clone()).map_err(|e| e.to_string())?;
    if !(1..=128).contains(&frames.len())
        || !(1..=64).contains(&parts.len())
        || parts.len() * frames.len() > 1024
        || frames.windows(2).any(|w| w[0] >= w[1])
    {
        return Err("Use 1-128 increasing frames, 1-64 parts, at most 1024 samples".into());
    }
    for name in &parts {
        check_part(s, name)?
    }
    let mut rows = vec![];
    let mut paths: BTreeMap<&str, Vec<Xform>> = BTreeMap::new();
    for f in frames {
        let t = tick(f, s.frame_rate)?;
        let world = sample_rig_world_at(s, doc, t);
        let mut joints = BTreeMap::new();
        for name in &parts {
            let local = bee::evaluate_joint_cframe(s, name, t);
            let w = world.get(name).copied();
            if let Some(x) = w {
                paths.entry(name).or_default().push(x);
            }
            joints.insert(
                name,
                json!({"local":transform(local),"world":w.map(transform)}),
            );
        }
        rows.push(json!({"frame":f,"parts":joints}));
    }
    let mut stats = BTreeMap::new();
    for (name, path) in paths {
        let first = path[0];
        let last = path.last().unwrap();
        let drift = path
            .iter()
            .map(|x| x.pos.distance(first.pos))
            .fold(0., f32::max);
        let step = path
            .windows(2)
            .map(|w| w[0].pos.distance(w[1].pos))
            .fold(0., f32::max);
        let angle = Quat::from_mat3(&first.rot)
            .normalize()
            .angle_between(Quat::from_mat3(&last.rot).normalize())
            .to_degrees();
        stats.insert(name,json!({"max_drift_studs":drift,"max_step_studs":step,"endpoint_studs":first.pos.distance(last.pos),"endpoint_degrees":angle}));
    }
    Ok(json!({"samples":rows,"world_metrics":stats}))
}
impl Editor {
    pub(super) fn mcp_bee(&mut self, tool: &str, a: &J) -> R<J> {
        let mut requests = vec![];
        let mut ctx = NativeHostCtx {
            doc: &mut self.game.doc,
            cam: &mut self.game.cam,
            is_playing: false,
            play_side: None,
            interactive: false,
            requests: &mut requests,
        };
        let b = self
            .plugins
            .native_mut()
            .get_mut::<BeeAnimatePlugin>(PLUGIN_ID)
            .ok_or("Enable Clip Editor+ in Manage Plugins")?;
        if tool == "bee_inspect" {
            return inspect(b, ctx.doc, a);
        }
        if tool == "bee_open" {
            let result = open(
                b,
                &mut ctx,
                serde_json::from_value(a.clone()).map_err(|e| e.to_string())?,
            )?;
            self.plugins.native_mut().set_widget_open(PLUGIN_ID, true);
            self.sync_native_plugin_widgets();
            return Ok(result);
        }
        let s = &mut b.inner.state;
        let d = s
            .animation_data
            .as_ref()
            .ok_or("Use bee_open with a rig and new_clip or saved_clip")?;
        if a["clip_id"].as_str() != Some(d.metadata.guid.as_str()) {
            return Err("Focused clip changed. Check bee_inspect.".into());
        }
        if tool == "bee_sample" {
            return sample(ctx.doc, s, a);
        }
        if s.read_only || !matches!(s.active_dialog, ActiveDialog::None) || s.drag_context.is_some()
        {
            return Err("Clip is read-only or busy. Finish the current action first.".into());
        }
        let rig_ref = s
            .rig_cache
            .root_ref
            .filter(|&r| ctx.doc.exists(r))
            .ok_or("Missing rig")?;
        let mut errors = vec![];
        let mut saved = None;
        match tool {
            "bee_edit" => {
                errors = edit(
                    ctx.doc,
                    s,
                    serde_json::from_value(a.clone()).map_err(|e| e.to_string())?,
                )?
            }
            "bee_seek" => {
                let f = serde_json::from_value(a["frame"].clone()).map_err(|e| e.to_string())?;
                s.playback.playhead = tick(f, s.frame_rate)?;
            }
            "bee_clip" => match a["action"].as_str() {
                Some("undo") => {
                    if !history::undo(s) {
                        return Err("No clip edits to undo".into());
                    }
                }
                Some("redo") => {
                    if !history::redo(s) {
                        return Err("No clip edits to redo".into());
                    }
                }
                Some("save") => {
                    let name = &d.metadata.name;
                    if a["overwrite"] != true
                        && rig::list_anim_saves(ctx.doc, rig_ref)
                            .0
                            .iter()
                            .any(|e| e.name == *name && Some(e.anim_ref) != s.active_clip_ref)
                    {
                        return Err(
                            "Save name already in use. Set overwrite explicitly to replace.".into(),
                        );
                    }
                    let id = rig::save_clip_to_anim_saves(ctx.doc, &mut s.rig_cache, d, name)?;
                    saved = Some(tree::id(id));
                    s.active_clip_ref = Some(id);
                    s.is_dirty = false;
                }
                _ => return Err("Expected undo, redo or save".into()),
            },
            _ => return Err("Unknown Clip Editor+ tool".into()),
        }
        if tool != "bee_seek" {
            let end = s.animation_data.as_ref().unwrap().metadata.end_tick;
            s.playback.editing_length = s.playback.editing_length.max(end);
            selection::prune_invalid_selection(s);
            selection::rebuild_track_list(s);
            events::refresh_available_events(s);
        }
        let mut out = finish(b, &mut ctx)?;
        if !errors.is_empty() {
            out["ik"] = json!(errors)
        }
        if let Some(id) = saved {
            out["saved_clip"] = json!(id)
        }
        Ok(out)
    }
}
