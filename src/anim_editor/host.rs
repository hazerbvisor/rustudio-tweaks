//! Modular [`NativePlugin`] adapter for Rustudio's Animation Editor
//! (`AnimationClipEditor` 1:1 port).
//!
//! Runs inside [`crate::plugin_host::PluginHost`] using the same dock widget
//! (`Tab::Plugin(slot)`), viewport interaction, file dialog, and lifecycle
//! hooks as any other modular plugin — zero hardcoded fields or branches in
//! `Editor` or `viewport.rs`.

use std::any::Any;
use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use egui::Ui;
use rbx_dom_weak::types::Ref;
use serde::{Deserialize, Serialize};

use rustudio_core::doc::Document;
use rustudio_core::rustudio_settings::BuiltinTool;
use rustudio_render::render::LineVertex;

use crate::anim_editor::constants::{AUTOMATIC_SAVE_NAME, DEFAULT_ANIMATION_NAME};
use crate::anim_editor::model::{AnimationData, KeyframeValue, Track};
use crate::anim_editor::publish::{self, PublishCreator, PublishMsg, PublishRequest};
use crate::anim_editor::state::{
    ActiveDialog, ImportSettingsDialogState, MigrationChoice, MigrationItem, PlayState,
    PublishStatus, PublishToRobloxState, ReduceKeyframesDialogMode, ReduceKeyframesState,
    RigTypeKind, ValidationSeverity,
};
use crate::anim_editor::ui_dialogs::DialogOutcome;
use crate::anim_editor::ui_menus::MenuCommand;
use crate::anim_editor::{
    facs, history, ops, playback, reduction, rig, rig_viz, selection, serialization, ui_main,
    viewport_dragger, AnimationEditor,
};
use crate::app::Level;
use crate::plugin_host::native::{
    NativeHostCtx, NativePlugin, NativePluginEntry, NativePluginMeta, NativePluginRequest,
    NativeViewportCtx, NativeWidgetSpec,
};

/// Stable plugin id under [`crate::plugin_host::PluginHost`].
pub const PLUGIN_ID: &str = "rustudio_AnimationEditor";
/// Shell capability / ribbon action id owned by this plugin.
pub const CAPABILITY: &str = "clip_editor";

const TAG_IMPORT_FBX: &str = "import_fbx";
const TAG_IMPORT_RBXM: &str = "import_rbxm";
const TAG_EXPORT_RBXM: &str = "export_rbxm";

/// Debounce after the most recent animation edit before running periodic autosave.
const AUTOSAVE_DEBOUNCE_SECS: f64 = 3.0;
/// Maximum interval between autosaves during continuous editing.
const AUTOSAVE_MAX_WAIT_SECS: f64 = 12.0;
/// Minimum interval between fingerprint polls while the Animation Editor is open.
const AUTOSAVE_POLL_SECS: f64 = 0.5;
/// Crash-recovery storage key (`localStorage` on web).
#[cfg(target_arch = "wasm32")]
const ANIM_RECOVERY_STORAGE_KEY: &str = "rustudio.anim_autosave.v1";
/// Maximum raw `.rbxm` size stored in crash-recovery storage per rig (256 KiB).
const MAX_RECOVERY_RBXM_BYTES: usize = 256 * 1024;
/// Maximum number of recent rigs kept in the crash-recovery map.
const MAX_RECOVERY_ENTRIES: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryEntry {
    clip_name: String,
    timestamp: u64,
    rbxm_b64: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct RecoveryStore {
    entries: BTreeMap<String, RecoveryEntry>,
}

fn recovery_key(doc: &Document, rig_name: &str) -> String {
    let place = if let Some(cloud) = doc.cloud.as_ref() {
        format!("cloud:{}:{}", cloud.universe_id, cloud.place_id)
    } else if let Some(path) = doc.path.as_ref() {
        format!("file:{}", path.display())
    } else {
        format!("title:{}", doc.title)
    };
    format!("{place}::{rig_name}")
}

#[cfg(all(not(target_arch = "wasm32"), not(test)))]
fn recovery_file_path() -> PathBuf {
    rustudio_core::paths::config()
        .join("rustudio")
        .join("anim_autosave.json")
}

fn load_recovery_store() -> RecoveryStore {
    #[cfg(test)]
    {
        return RecoveryStore::default();
    }
    #[cfg(all(target_arch = "wasm32", not(test)))]
    {
        if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            if let Ok(Some(raw)) = storage.get_item(ANIM_RECOVERY_STORAGE_KEY) {
                if let Ok(store) = serde_json::from_str::<RecoveryStore>(&raw) {
                    return store;
                }
            }
        }
        return RecoveryStore::default();
    }
    #[cfg(all(not(target_arch = "wasm32"), not(test)))]
    {
        let path = recovery_file_path();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(store) = serde_json::from_str::<RecoveryStore>(&raw) {
                return store;
            }
        }
        RecoveryStore::default()
    }
}

fn save_recovery_store(store: &RecoveryStore) {
    #[cfg(test)]
    {
        let _ = store;
        return;
    }
    #[cfg(all(target_arch = "wasm32", not(test)))]
    {
        if let Ok(raw) = serde_json::to_string(store) {
            if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten())
            {
                let _ = storage.set_item(ANIM_RECOVERY_STORAGE_KEY, &raw);
            }
        }
    }
    #[cfg(all(not(target_arch = "wasm32"), not(test)))]
    {
        let path = recovery_file_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(raw) = serde_json::to_string(store) {
            let _ = std::fs::write(&path, raw);
        }
    }
}

fn b64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn b64_decode(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() % 4 != 0 {
        return None;
    }
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let groups = input.len() / 4;
    for (gi, g) in input.chunks(4).enumerate() {
        let last = gi + 1 == groups;
        let pad = g.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for (i, &c) in g.iter().enumerate() {
            let v = if i >= 4 - pad { 0 } else { val(c)? };
            n = (n << 6) | v;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

fn persist_recovery_backup(
    doc: &Document,
    rig: &crate::anim_editor::state::RigCache,
    data: &AnimationData,
    timestamp: u64,
) {
    if rig.root_name.is_empty() {
        return;
    }
    let Ok(bytes) = serialization::encode_clip_to_rbxm_bytes(data, Some(rig)) else {
        return;
    };
    if bytes.len() > MAX_RECOVERY_RBXM_BYTES {
        return;
    }
    let rbxm_b64 = b64_encode(&bytes);
    let key = recovery_key(doc, &rig.root_name);
    let mut store = load_recovery_store();
    store.entries.insert(
        key,
        RecoveryEntry {
            clip_name: data.metadata.name.clone(),
            timestamp,
            rbxm_b64,
        },
    );
    while store.entries.len() > MAX_RECOVERY_ENTRIES {
        if let Some(oldest_key) = store
            .entries
            .iter()
            .min_by_key(|(_, e)| e.timestamp)
            .map(|(k, _)| k.clone())
        {
            store.entries.remove(&oldest_key);
        } else {
            break;
        }
    }
    save_recovery_store(&store);
}

fn clear_recovery_backup(doc: &Document, rig_name: &str) {
    if rig_name.is_empty() {
        return;
    }
    let key = recovery_key(doc, rig_name);
    let mut store = load_recovery_store();
    if store.entries.remove(&key).is_some() {
        save_recovery_store(&store);
    }
}

fn load_newer_recovery_backup(
    doc: &Document,
    rig_name: &str,
    latest_saved_ts: u64,
    frame_rate: u32,
) -> Option<AnimationData> {
    if rig_name.is_empty() {
        return None;
    }
    let key = recovery_key(doc, rig_name);
    let store = load_recovery_store();
    let entry = store.entries.get(&key)?;
    if entry.timestamp <= latest_saved_ts {
        return None;
    }
    let bytes = b64_decode(entry.rbxm_b64.as_bytes())?;
    let mut data =
        serialization::import_clip_from_rbxm_bytes(&bytes, &entry.clip_name, frame_rate).ok()?;
    if !entry.clip_name.is_empty() {
        data.metadata.name = entry.clip_name.clone();
    }
    Some(data)
}

fn hash_f32(h: &mut DefaultHasher, v: f32) {
    let bits = if v == 0.0 { 0u32 } else { v.to_bits() };
    bits.hash(h);
}

fn hash_track_recursive(h: &mut DefaultHasher, track: &Track) {
    track.is_curve_track.hash(h);
    std::mem::discriminant(&track.track_type).hash(h);
    track.euler_angles_order.hash(h);
    track.data.len().hash(h);
    for (tick, kf) in &track.data {
        tick.hash(h);
        match kf.value {
            KeyframeValue::CFrame(xf) => {
                0u8.hash(h);
                for v in xf.pos.to_array() {
                    hash_f32(h, v);
                }
                for v in xf.rot.to_cols_array() {
                    hash_f32(h, v);
                }
            }
            KeyframeValue::Position(p) => {
                1u8.hash(h);
                for v in p.to_array() {
                    hash_f32(h, v);
                }
            }
            KeyframeValue::Quaternion(q) => {
                2u8.hash(h);
                for v in q.to_array() {
                    hash_f32(h, v);
                }
            }
            KeyframeValue::Number(v) => {
                3u8.hash(h);
                hash_f32(h, v);
            }
            KeyframeValue::Angle(v) => {
                4u8.hash(h);
                hash_f32(h, v);
            }
            KeyframeValue::Facs(v) => {
                5u8.hash(h);
                hash_f32(h, v);
            }
        }
        kf.easing_style.hash(h);
        kf.easing_direction.hash(h);
        kf.interpolation_mode.hash(h);
        if let Some(ls) = kf.left_slope {
            1u8.hash(h);
            hash_f32(h, ls);
        } else {
            0u8.hash(h);
        }
        if let Some(rs) = kf.right_slope {
            1u8.hash(h);
            hash_f32(h, rs);
        } else {
            0u8.hash(h);
        }
    }
    track.components.len().hash(h);
    for (k, child) in &track.components {
        k.hash(h);
        hash_track_recursive(h, child);
    }
}

/// Fast content fingerprint for `AnimationData` used to trigger debounced
/// periodic autosaves only when edits actually changed.
pub(crate) fn animation_fingerprint(data: &AnimationData) -> u64 {
    let mut h = DefaultHasher::new();
    data.metadata.name.hash(&mut h);
    data.metadata.looping.hash(&mut h);
    data.metadata.priority.hash(&mut h);
    data.metadata.start_tick.hash(&mut h);
    data.metadata.end_tick.hash(&mut h);
    data.is_channel_animation().hash(&mut h);
    data.instances.len().hash(&mut h);
    for (inst_name, inst) in &data.instances {
        inst_name.hash(&mut h);
        inst.tracks.len().hash(&mut h);
        for (tname, track) in &inst.tracks {
            tname.hash(&mut h);
            hash_track_recursive(&mut h, track);
        }
    }
    data.events.data.len().hash(&mut h);
    for (tick, map) in &data.events.data {
        tick.hash(&mut h);
        for (ename, param) in map {
            ename.hash(&mut h);
            param.hash(&mut h);
        }
    }
    data.events.named_keyframes.len().hash(&mut h);
    for (tick, name) in &data.events.named_keyframes {
        tick.hash(&mut h);
        name.hash(&mut h);
    }
    h.finish()
}

/// Real wall-clock Unix epoch seconds (used for autosave debounce and
/// crash-recovery timestamps; compatible with both native and wasm32).
fn now_secs() -> f64 {
    rustudio_core::time::SystemTime::now()
        .duration_since(rustudio_core::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Sentinel timestamp (`0.0`) passed to `ToastNotification::show_notice` so
/// `ui_dialogs::show_toasts` stamps the toast using egui's own monotonic
/// `ctx.input(|i| i.time)` clock on first paint instead of comparing a
/// `UNIX_EPOCH` wall-clock timestamp against uptime.
const TOAST_STAMP_SENTINEL: f64 = 0.0;

/// Static manifest for Rustudio's modular Animation Editor plugin.
pub const META: NativePluginMeta = NativePluginMeta {
    id: PLUGIN_ID,
    display_name: "Animation Editor",
    description: "Create, preview, and edit keyframe and curve animations on R6/R15/custom rigs",
    builtin_tool: Some(BuiltinTool::AnimationEditor),
    capability: Some(CAPABILITY),
    widget: Some(NativeWidgetSpec {
        id: "AnimationEditor",
        title: "Animation Editor",
        placement_key: Some("clip_editor"),
        dock_state: "Bottom",
        float_size: [900.0, 320.0],
    }),
    has_bottom_bar: false,
};

/// Factory entry registering [`AnimationEditorPlugin`] in the native plugin suite.
pub fn plugin_entry() -> NativePluginEntry {
    NativePluginEntry {
        meta: META,
        factory: Box::new(|| Box::new(AnimationEditorPlugin::default())),
    }
}

/// Modular Animation Editor plugin hosted inside `PluginHost`.
#[derive(Default)]
pub struct AnimationEditorPlugin {
    pub state: AnimationEditor,
    publish_tx: Option<Sender<PublishMsg>>,
    publish_rx: Option<Receiver<PublishMsg>>,
    last_autosave_check_at: f64,
    last_seen_dirty_fp: u64,
    last_autosaved_fp: u64,
    last_edit_at: f64,
    first_unsaved_edit_at: Option<f64>,
    last_autosave_at: f64,
    last_studio_tool: Option<crate::app::Tool>,
    last_anim_tool: Option<crate::anim_editor::state::ToolMode>,
    last_clip_list_tree_rev: Option<u64>,
}

impl AnimationEditorPlugin {
    fn publish_sender(&mut self) -> Sender<PublishMsg> {
        if self.publish_tx.is_none() || self.publish_rx.is_none() {
            let (tx, rx) = mpsc::channel();
            self.publish_tx = Some(tx);
            self.publish_rx = Some(rx);
        }
        self.publish_tx.as_ref().unwrap().clone()
    }

    fn poll_publish_msgs(&mut self, ctx: &mut NativeHostCtx<'_>) {
        let mut msgs = Vec::new();
        if let Some(rx) = &self.publish_rx {
            while let Ok(msg) = rx.try_recv() {
                msgs.push(msg);
            }
        }
        for msg in msgs {
            match msg {
                PublishMsg::CreatorsLoaded(creators) => {
                    if let ActiveDialog::PublishToRoblox(ps) = &mut self.state.active_dialog {
                        let prev_group = ps
                            .creators
                            .get(ps.creator_index)
                            .and_then(|c| c.group_id);
                        ps.creators = creators;
                        ps.creator_index = ps
                            .creators
                            .iter()
                            .position(|c| c.group_id == prev_group)
                            .unwrap_or(0);
                        ps.loading_creators = false;
                    }
                }
                PublishMsg::ExistingLoaded {
                    group_id,
                    items,
                    error,
                } => {
                    if let ActiveDialog::PublishToRoblox(ps) = &mut self.state.active_dialog {
                        if ps.existing_loaded_for == Some(group_id) {
                            ps.existing_animations = items;
                            ps.existing_error = error;
                            ps.loading_existing = false;
                        }
                    }
                }
                PublishMsg::UploadFinished(Ok(uploaded)) => {
                    if let ActiveDialog::PublishToRoblox(ps) = &mut self.state.active_dialog {
                        ps.status = PublishStatus::Succeeded {
                            asset_id: uploaded.asset_id,
                            revision_id: uploaded.revision_id,
                            copied: false,
                        };
                    }
                    let msg = format!(
                        "Published animation to Roblox: rbxassetid://{}",
                        uploaded.asset_id
                    );
                    self.state.toast.show_notice(msg.clone(), TOAST_STAMP_SENTINEL);
                    ctx.requests.push(NativePluginRequest::Log(Level::Info, msg));
                }
                PublishMsg::UploadFinished(Err(err)) => {
                    if let ActiveDialog::PublishToRoblox(ps) = &mut self.state.active_dialog {
                        ps.status = PublishStatus::Failed(err.clone());
                    }
                    self.state
                        .toast
                        .show_notice(format!("Publish failed: {err}"), TOAST_STAMP_SENTINEL);
                    ctx.requests.push(NativePluginRequest::Log(
                        Level::Error,
                        format!("Animation publish failed: {err}"),
                    ));
                }
            }
        }
    }
    /// Attaches a rig `Model` to the Animation Editor: validates with all 9
    /// `RigValidation` rules, populates `RigCache`, checks legacy `AnimSaves`,
    /// and loads the latest saved animation (or prepares `StartScreen`).
    pub fn attach_rig(&mut self, doc: &mut Document, model: Ref, requests: &mut Vec<NativePluginRequest>) {
        if self.state.rig_cache.root_ref == Some(model) && self.state.active {
            return;
        }
        if self.state.rig_cache.root_ref.is_some() {
            self.release(doc);
        }

        let issues = rig::validate_rig(doc, model);
        let has_errors = issues.iter().any(|i| i.severity == ValidationSeverity::Error);
        if has_errors {
            self.state.active_dialog = ActiveDialog::RigErrors {
                title: "Rig Errors".to_string(),
                issues,
            };
            return;
        }

        let cache = rig::build_rig_cache(doc, model);
        let mut all_saves = cache.anim_saves.clone();
        all_saves.extend(cache.legacy_anim_saves.iter().cloned());
        rig::sort_anim_saves_latest(&mut all_saves);
        let latest = all_saves.into_iter().next();
        let legacy_items: Vec<MigrationItem> = cache
            .legacy_anim_saves
            .iter()
            .map(|e| MigrationItem {
                anim_ref: e.anim_ref,
                name: e.name.clone(),
                choice: MigrationChoice::Migrate,
            })
            .collect();

        let latest_saved_ts = latest.as_ref().and_then(|e| e.timestamp_tag).unwrap_or(0);
        self.state.rig_cache = cache;
        self.state.active = true;
        self.state.active_clip_ref = None;
        self.state.ik.enabled = false;
        self.state.ik.pinned_parts.clear();
        self.state.viewport_dragger.hovered_part = None;
        self.reset_autosave_tracking();
        self.last_clip_list_tree_rev = Some(doc.tree_revision);

        let recovered = load_newer_recovery_backup(
            doc,
            &self.state.rig_cache.root_name,
            latest_saved_ts,
            self.state.frame_rate,
        );
        if let Some(data) = recovered {
            let fp = animation_fingerprint(&data);
            ops::load_animation_data(&mut self.state, data);
            self.state.is_dirty = true;
            self.last_autosaved_fp = fp;
            self.last_seen_dirty_fp = fp;
            self.step_rig(doc);
            if let Some(cur) = self.state.animation_data.clone() {
                let ts = now_secs().max(0.0) as u64;
                let _ = rig::save_clip_to_anim_saves_at(
                    doc,
                    &mut self.state.rig_cache,
                    &cur,
                    AUTOMATIC_SAVE_NAME,
                    ts,
                );
            }
            self.state
                .toast
                .show_notice("Recovered unsaved animation from autosave", TOAST_STAMP_SENTINEL);
        } else if let Some(entry) = latest {
            self.load_ref(doc, entry.anim_ref, requests);
        } else {
            self.state.animation_data = None;
            self.state.tracks.clear();
            selection::rebuild_track_list(&mut self.state);
        }

        if !legacy_items.is_empty() {
            self.state.active_dialog = ActiveDialog::Migration {
                items: legacy_items,
            };
        }
    }

    fn reset_autosave_tracking(&mut self) {
        self.last_autosave_check_at = 0.0;
        self.last_seen_dirty_fp = 0;
        self.last_autosaved_fp = 0;
        self.last_edit_at = 0.0;
        self.first_unsaved_edit_at = None;
    }

    /// Writes `"Automatic Save"` into `ServerStorage.RBX_ANIMSAVES` and mirrors
    /// the clip to crash-recovery storage (`localStorage` on web, config disk on
    /// desktop) with the exact same Unix timestamp.
    pub(crate) fn write_autosave(&mut self, doc: &mut Document, now: f64) -> bool {
        let Some(data) = self.state.animation_data.clone() else {
            return false;
        };
        if self.state.rig_cache.root_ref.is_none() {
            return false;
        }
        let ts = now.max(0.0) as u64;
        if rig::save_clip_to_anim_saves_at(
            doc,
            &mut self.state.rig_cache,
            &data,
            AUTOMATIC_SAVE_NAME,
            ts,
        )
        .is_ok()
        {
            persist_recovery_backup(doc, &self.state.rig_cache, &data, ts);
            let fp = animation_fingerprint(&data);
            self.last_autosaved_fp = fp;
            self.last_seen_dirty_fp = fp;
            self.first_unsaved_edit_at = None;
            self.last_autosave_at = now;
            return true;
        }
        false
    }

    /// Periodically autosaves dirty animation edits after a short debounce
    /// (3 s idle after last edit, or at least every 12 s during continuous edits),
    /// skipping while actively dragging or playing back so interaction stays smooth.
    pub(crate) fn maybe_periodic_autosave(&mut self, doc: &mut Document, is_playing: bool, now: f64) -> bool {
        if !self.state.active
            || !self.state.is_dirty
            || is_playing
            || self.state.rig_cache.root_ref.is_none()
            || self.state.drag_context.is_some()
            || self.state.viewport_dragger.dragging
            || self.state.playback.play_state != PlayState::Pause
        {
            return false;
        }
        if self.last_autosave_check_at > 0.0
            && (now - self.last_autosave_check_at) < AUTOSAVE_POLL_SECS
        {
            return false;
        }
        self.last_autosave_check_at = now;

        let Some(data) = self.state.animation_data.as_ref() else {
            return false;
        };
        let fp = animation_fingerprint(data);
        if fp == self.last_autosaved_fp {
            self.first_unsaved_edit_at = None;
            return false;
        }
        if fp != self.last_seen_dirty_fp {
            self.last_seen_dirty_fp = fp;
            self.last_edit_at = now;
            if self.first_unsaved_edit_at.is_none() {
                self.first_unsaved_edit_at = Some(now);
            }
            return false;
        }
        let idle_elapsed = now - self.last_edit_at;
        let total_elapsed = now - self.first_unsaved_edit_at.unwrap_or(now);
        if idle_elapsed >= AUTOSAVE_DEBOUNCE_SECS || total_elapsed >= AUTOSAVE_MAX_WAIT_SECS {
            return self.write_autosave(doc, now);
        }
        false
    }

    /// Detaches the Animation Editor from the active rig: autosaves
    /// `"Automatic Save"` when dirty, restores rest poses, and clears active state.
    pub fn release(&mut self, doc: &mut Document) {
        if self.state.is_dirty {
            let _ = self.write_autosave(doc, now_secs());
        }
        if self.state.rig_cache.root_ref.is_some() {
            rig::reset_rig_pose(doc, &self.state.rig_cache);
        }
        self.state.active = false;
        self.state.playback.set_play_state(PlayState::Pause);
        self.state.rig_cache.clear();
        self.state.animation_data = None;
        self.state.active_clip_ref = None;
        self.state.tracks.clear();
        self.state.selected_keyframes.clear();
        self.state.selected_events.clear();
        self.state.selected_tracks.clear();
        self.state.selected_track_instances.clear();
        self.state.is_dirty = false;
        self.state.drag_context = None;
        self.reset_autosave_tracking();
        self.last_clip_list_tree_rev = None;
        history::clear_history(&mut self.state);
    }

    /// Attaches or switches to a rig whenever the place selection changes
    /// while the panel is open. Selecting parts/joints inside the already-
    /// attached rig is ignored so editing is never interrupted.
    pub fn sync_selection(&mut self, ctx: &mut NativeHostCtx<'_>, widget_open: bool) {
        if !widget_open || ctx.is_playing {
            if !widget_open {
                self.state.last_synced_selection.clear();
            }
            return;
        }
        if self.state.last_synced_selection == ctx.doc.selection {
            return;
        }
        self.state.last_synced_selection = ctx.doc.selection.clone();

        let sel = ctx.doc.selection.clone();
        for r in sel {
            let mut candidate = None;
            let mut cur = r;
            while let Some(inst) = ctx.doc.dom.get_by_ref(cur) {
                if rig::is_valid_rig_candidate(ctx.doc, cur) {
                    candidate = Some(cur);
                }
                let parent = inst.parent();
                if parent.is_none() || cur == ctx.doc.dom.root_ref() {
                    break;
                }
                cur = parent;
            }
            if let Some(rig_model) = candidate {
                if self.state.rig_cache.root_ref != Some(rig_model) {
                    self.attach_rig(ctx.doc, rig_model, ctx.requests);
                }
                break;
            }
        }
    }

    /// Loads a `KeyframeSequence` or `CurveAnimation` instance by `Ref`.
    pub fn load_ref(&mut self, doc: &mut Document, anim_ref: Ref, requests: &mut Vec<NativePluginRequest>) {
        let frame_rate = self.state.frame_rate;
        let cls = doc.class_of(anim_ref).unwrap_or_default();
        let loaded = if cls == "CurveAnimation" {
            serialization::from_curve_animation(doc, anim_ref, frame_rate)
        } else {
            serialization::from_keyframe_sequence(doc, anim_ref, frame_rate)
        };
        match loaded {
            Ok(data) => {
                ops::load_animation_data(&mut self.state, data);
                self.state.active_clip_ref = Some(anim_ref);
                // Loading a saved clip is not an edit. Keep recovery/imports dirty.
                self.state.is_dirty = false;
                self.step_rig(doc);
            }
            Err(e) => {
                self.state
                    .toast
                    .show_notice(format!("Failed to load animation: {e}"), TOAST_STAMP_SENTINEL);
                requests.push(NativePluginRequest::Log(
                    Level::Error,
                    format!("Animation Editor: {e}"),
                ));
            }
        }
    }

    /// Steps the attached rig in the `Document` to the current `playhead`.
    pub fn step_rig(&mut self, doc: &mut Document) {
        if self.state.rig_cache.root_ref.is_none() {
            return;
        }
        if let Some(data) = self.state.animation_data.as_ref() {
            rig::step_rig_animation(
                doc,
                &self.state.rig_cache,
                data,
                self.state.playback.playhead,
            );
        }
    }

    fn handle_menu_cmd(&mut self, cmd: MenuCommand, ctx: &mut NativeHostCtx<'_>) {
        match cmd {
            MenuCommand::LoadSaved(anim_ref) => {
                clear_recovery_backup(ctx.doc, &self.state.rig_cache.root_name);
                self.reset_autosave_tracking();
                self.load_ref(ctx.doc, anim_ref, ctx.requests);
            }
            MenuCommand::Save => {
                if let Some(data) = self.state.animation_data.clone() {
                    let name = data.metadata.name.clone();
                    let now = now_secs();
                    let ts = now.max(0.0) as u64;
                    match rig::save_clip_to_anim_saves_at(
                        ctx.doc,
                        &mut self.state.rig_cache,
                        &data,
                        &name,
                        ts,
                    ) {
                        Ok(saved_ref) => {
                            persist_recovery_backup(ctx.doc, &self.state.rig_cache, &data, ts);
                            let fp = animation_fingerprint(&data);
                            self.last_autosaved_fp = fp;
                            self.last_seen_dirty_fp = fp;
                            self.first_unsaved_edit_at = None;
                            self.state.is_dirty = false;
                            self.state.active_clip_ref = Some(saved_ref);
                            self.last_clip_list_tree_rev = None;
                            self.state
                                .toast
                                .show_notice(format!("Saved \"{name}\""), TOAST_STAMP_SENTINEL);
                        }
                        Err(e) => {
                            self.state
                                .toast
                                .show_notice(format!("Save failed: {e}"), TOAST_STAMP_SENTINEL);
                        }
                    }
                }
            }
            MenuCommand::SaveAs(name) => {
                if let Some(data) = self.state.animation_data.as_mut() {
                    if data.metadata.name != name {
                        if let Some(p) = self.state.event_preview.as_mut() {
                            // Keep the source but give this copy an independent module.
                            data.metadata.guid = crate::anim_editor::model::generate_guid();
                            let source = std::mem::take(&mut p.link.source);
                            p.link = Default::default();
                            p.link.source = source;
                        }
                    }
                    data.metadata.name = name.clone();
                }
                if let Some(data) = self.state.animation_data.clone() {
                    let now = now_secs();
                    let ts = now.max(0.0) as u64;
                    match rig::save_clip_to_anim_saves_at(
                        ctx.doc,
                        &mut self.state.rig_cache,
                        &data,
                        &name,
                        ts,
                    ) {
                        Ok(saved_ref) => {
                            persist_recovery_backup(ctx.doc, &self.state.rig_cache, &data, ts);
                            let fp = animation_fingerprint(&data);
                            self.last_autosaved_fp = fp;
                            self.last_seen_dirty_fp = fp;
                            self.first_unsaved_edit_at = None;
                            self.state.is_dirty = false;
                            self.state.active_clip_ref = Some(saved_ref);
                            self.last_clip_list_tree_rev = None;
                            self.state
                                .toast
                                .show_notice(format!("Saved as \"{name}\""), TOAST_STAMP_SENTINEL);
                        }
                        Err(e) => {
                            self.state
                                .toast
                                .show_notice(format!("Save failed: {e}"), TOAST_STAMP_SENTINEL);
                        }
                    }
                }
            }
            MenuCommand::CreateNew(name) => {
                clear_recovery_backup(ctx.doc, &self.state.rig_cache.root_name);
                self.reset_autosave_tracking();
                self.state.active_clip_ref = None;
                ops::create_new_animation(&mut self.state, name);
                self.step_rig(ctx.doc);
            }
            MenuCommand::ImportFbx => {
                ctx.requests.push(NativePluginRequest::OpenFileDialog {
                    tag: TAG_IMPORT_FBX.to_string(),
                    title: "Import FBX Animation".to_string(),
                    default_name: None,
                    filters: vec![("FBX Animation".to_string(), vec!["fbx".to_string()])],
                    save: false,
                });
            }
            MenuCommand::ImportRbxm => {
                ctx.requests.push(NativePluginRequest::OpenFileDialog {
                    tag: TAG_IMPORT_RBXM.to_string(),
                    title: "Import Animation Clip".to_string(),
                    default_name: None,
                    filters: vec![(
                        "Roblox Model".to_string(),
                        vec!["rbxm".to_string(), "rbxmx".to_string()],
                    )],
                    save: false,
                });
            }
            MenuCommand::PublishToRoblox => {
                if let Some(data) = self.state.animation_data.as_ref() {
                    let title = if data.metadata.name.trim().is_empty() {
                        DEFAULT_ANIMATION_NAME.to_string()
                    } else {
                        data.metadata.name.clone()
                    };
                    let me_label = publish::default_creator_label();
                    let signed_in = me_label.is_some();
                    let creators = vec![PublishCreator {
                        group_id: None,
                        label: me_label.unwrap_or_else(|| "Me".to_string()),
                    }];
                    self.state.active_dialog =
                        ActiveDialog::PublishToRoblox(PublishToRobloxState {
                            title,
                            description: String::new(),
                            creator_index: 0,
                            creators,
                            loading_creators: signed_in,
                            overwrite_mode: false,
                            existing_asset_id_text: String::new(),
                            existing_animations: Vec::new(),
                            loading_existing: false,
                            existing_error: None,
                            existing_filter: String::new(),
                            existing_loaded_for: None,
                            signed_in,
                            status: PublishStatus::Editing,
                        });
                    if signed_in {
                        let tx = self.publish_sender();
                        publish::spawn_load_creators(tx);
                    }
                }
            }
            MenuCommand::ExportRbxm => {
                let default_name = self
                    .state
                    .animation_data
                    .as_ref()
                    .map(|a| format!("{}.rbxm", a.metadata.name))
                    .unwrap_or_else(|| "Animation.rbxm".to_string());
                #[cfg(target_arch = "wasm32")]
                {
                    if let Some(data) = self.state.animation_data.as_ref() {
                        let rig_opt = self
                            .state
                            .rig_cache
                            .root_ref
                            .is_some()
                            .then_some(&self.state.rig_cache);
                        match serialization::encode_clip_to_rbxm_bytes(data, rig_opt) {
                            Ok(bytes) => {
                                crate::file_dialog::download_bytes(&default_name, &bytes);
                                self.state.toast.show_notice(
                                    format!("Exported {default_name}"),
                                    TOAST_STAMP_SENTINEL,
                                );
                            }
                            Err(e) => {
                                self.state.toast.show_notice(
                                    format!("Export failed: {e}"),
                                    TOAST_STAMP_SENTINEL,
                                );
                                ctx.requests.push(NativePluginRequest::Log(
                                    Level::Error,
                                    format!("Animation export failed: {e}"),
                                ));
                            }
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                ctx.requests.push(NativePluginRequest::OpenFileDialog {
                    tag: TAG_EXPORT_RBXM.to_string(),
                    title: "Export Animation Clip".to_string(),
                    default_name: Some(default_name),
                    filters: vec![(
                        "Roblox Model".to_string(),
                        vec!["rbxm".to_string(), "rbxmx".to_string()],
                    )],
                    save: true,
                });
            }
            MenuCommand::OpenReduceKeyframes => {
                if let Some(orig) = self.state.animation_data.clone() {
                    let prioritized_ticks = reduction::compute_reduction_order(&orig);
                    let total = prioritized_ticks.len().max(2);
                    self.state.active_dialog =
                        ActiveDialog::ReduceKeyframes(ReduceKeyframesState {
                            mode: ReduceKeyframesDialogMode::FromMenu,
                            animation_backup: Some(orig.clone()),
                            source_data: Some(orig),
                            prioritized_ticks,
                            initial_keyframes: total,
                            target_keyframes: total,
                            has_moved: false,
                        });
                }
            }
            MenuCommand::PromoteToCurves => {
                ops::promote_to_curves(&mut self.state);
                self.step_rig(ctx.doc);
            }
            MenuCommand::SanitizeAnimation => {
                ops::sanitize_animation(&mut self.state);
                self.step_rig(ctx.doc);
                self.state
                    .toast
                    .show_notice("Animation sanitized", TOAST_STAMP_SENTINEL);
            }
            MenuCommand::SetPriority(prio) => {
                if self.state.animation_data.is_some() {
                    history::add_waypoint(&mut self.state);
                    if let Some(data) = self.state.animation_data.as_mut() {
                        data.metadata.priority = prio;
                    }
                    self.state.is_dirty = true;
                }
            }
            MenuCommand::DeleteSaved(anim_ref) => {
                if self.state.active_clip_ref == Some(anim_ref) {
                    self.state.active_clip_ref = None;
                }
                ctx.doc.remove(&[anim_ref]);
                if self.state.rig_cache.root_ref.is_some() {
                    rig::refresh_rig_clip_lists(ctx.doc, &mut self.state.rig_cache);
                    self.state.is_legacy_anim_saves =
                        !self.state.rig_cache.legacy_anim_saves.is_empty();
                    self.last_clip_list_tree_rev = Some(ctx.doc.tree_revision);
                }
                self.state
                    .toast
                    .show_notice("Deleted saved animation", TOAST_STAMP_SENTINEL);
            }
        }
    }

    fn handle_dialog_outcome(&mut self, outcome: DialogOutcome, ctx: &mut NativeHostCtx<'_>) {
        match outcome {
            DialogOutcome::None => {}
            DialogOutcome::CreateNew(name) => {
                self.state.active_clip_ref = None;
                ops::create_new_animation(&mut self.state, name);
                self.step_rig(ctx.doc);
            }
            DialogOutcome::SaveAs(name) => {
                self.handle_menu_cmd(MenuCommand::SaveAs(name), ctx);
            }
            DialogOutcome::RenameKeyframe(tick, name) => {
                ops::rename_keyframe(&mut self.state, tick, name);
            }
            DialogOutcome::PromoteToCurves => {
                ops::promote_to_curves(&mut self.state);
                self.step_rig(ctx.doc);
            }
            DialogOutcome::ApplyReduction(reduced) => {
                history::add_waypoint(&mut self.state);
                self.state.animation_data = Some(reduced);
                selection::prune_invalid_selection(&mut self.state);
                selection::rebuild_track_list(&mut self.state);
                self.state.is_dirty = true;
                self.step_rig(ctx.doc);
            }
            DialogOutcome::ConfirmFbxImport {
                path,
                bytes,
                scale_factor,
                is_r15,
            } => {
                let imported = if let Some(raw) = bytes {
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(crate::anim_editor::constants::DEFAULT_IMPORTED_NAME);
                    serialization::import_fbx_bytes(
                        &raw,
                        stem,
                        &self.state.rig_cache,
                        scale_factor,
                        is_r15,
                    )
                } else {
                    serialization::import_fbx_file(
                        &path,
                        &self.state.rig_cache,
                        scale_factor,
                        is_r15,
                    )
                };
                match imported {
                    Ok(data) => {
                        ops::load_animation_data(&mut self.state, data);
                        self.state.active_clip_ref = None;
                        self.state.is_dirty = true;
                        self.step_rig(ctx.doc);
                        self.state.toast.show_notice(
                            format!(
                                "Imported FBX: {}",
                                path.file_name().unwrap_or_default().to_string_lossy()
                            ),
                            TOAST_STAMP_SENTINEL,
                        );
                    }
                    Err(e) => {
                        self.state.toast.show_notice(
                            format!("FBX import failed: {e}"),
                            TOAST_STAMP_SENTINEL,
                        );
                        ctx.requests.push(NativePluginRequest::Log(
                            Level::Error,
                            format!("FBX import failed: {e}"),
                        ));
                    }
                }
            }
            DialogOutcome::ApplyMigration(choices) => {
                rig::migrate_legacy_anim_saves(ctx.doc, &mut self.state.rig_cache, &choices);
                self.last_clip_list_tree_rev = None;
                self.state
                    .toast
                    .show_notice("Legacy AnimSaves migration complete", TOAST_STAMP_SENTINEL);
            }
            DialogOutcome::FetchExistingAnimations { group_id } => {
                let tx = self.publish_sender();
                publish::spawn_load_existing(group_id, tx);
            }
            DialogOutcome::SubmitPublishToRoblox {
                title,
                description,
                group_id,
                overwrite_asset_id,
            } => {
                let Some(mut data) = self.state.animation_data.clone() else {
                    if let ActiveDialog::PublishToRoblox(ps) = &mut self.state.active_dialog {
                        ps.status = PublishStatus::Failed("No animation clip loaded.".into());
                    }
                    return;
                };
                data.metadata.name = title.clone();
                let rig_opt = self
                    .state
                    .rig_cache
                    .root_ref
                    .is_some()
                    .then_some(&self.state.rig_cache);
                match serialization::encode_clip_to_rbxm_bytes(&data, rig_opt) {
                    Ok(rbxm_bytes) => {
                        let tx = self.publish_sender();
                        publish::spawn_upload(
                            PublishRequest {
                                title,
                                description,
                                group_id,
                                overwrite_asset_id,
                                rbxm_bytes,
                            },
                            tx,
                        );
                    }
                    Err(e) => {
                        if let ActiveDialog::PublishToRoblox(ps) = &mut self.state.active_dialog {
                            ps.status = PublishStatus::Failed(e.clone());
                        }
                        ctx.requests.push(NativePluginRequest::Log(
                            Level::Error,
                            format!("Animation encode failed: {e}"),
                        ));
                    }
                }
            }
        }
    }
}

impl NativePlugin for AnimationEditorPlugin {
    fn meta(&self) -> NativePluginMeta {
        META
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_unload(&mut self, ctx: &mut NativeHostCtx<'_>) {
        if self.state.active || self.state.rig_cache.root_ref.is_some() {
            self.release(ctx.doc);
        }
    }

    fn on_place_changed(&mut self, ctx: &mut NativeHostCtx<'_>) {
        if self.state.active || self.state.rig_cache.root_ref.is_some() {
            self.release(ctx.doc);
        }
        self.state.last_synced_selection.clear();
    }

    fn on_widget_close(&mut self, ctx: &mut NativeHostCtx<'_>) {
        if self.state.active || self.state.rig_cache.root_ref.is_some() {
            self.release(ctx.doc);
        }
        self.state.last_synced_selection.clear();
    }

    fn tick(&mut self, ctx: &mut NativeHostCtx<'_>, widget_open: bool) {
        self.poll_publish_msgs(ctx);
        let rig_missing = self
            .state
            .rig_cache
            .root_ref
            .is_some_and(|r| !ctx.doc.exists(r));
        if (self.state.active || self.state.rig_cache.root_ref.is_some())
            && (!widget_open || rig_missing)
        {
            self.release(ctx.doc);
        }
        self.sync_selection(ctx, widget_open);
        if widget_open {
            self.maybe_periodic_autosave(ctx.doc, ctx.is_playing, now_secs());
        }
    }

    fn render_widget(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) {
        self.poll_publish_msgs(ctx);
        let clip_popup_was_open =
            self.state.menus.show_clip_selector || self.state.menus.show_clip_menu;
        if clip_popup_was_open
            && self.state.rig_cache.root_ref.is_some()
            && self.last_clip_list_tree_rev != Some(ctx.doc.tree_revision)
        {
            rig::refresh_rig_clip_lists(ctx.doc, &mut self.state.rig_cache);
            self.last_clip_list_tree_rev = Some(ctx.doc.tree_revision);
        }

        let dt = ui.ctx().input(|i| i.stable_dt).min(0.1);
        let res = ui_main::show_animation_editor_panel(ui, &mut self.state, ctx.is_playing, dt);

        let clip_popup_is_open =
            self.state.menus.show_clip_selector || self.state.menus.show_clip_menu;
        if !clip_popup_was_open
            && clip_popup_is_open
            && self.state.rig_cache.root_ref.is_some()
            && self.last_clip_list_tree_rev != Some(ctx.doc.tree_revision)
        {
            rig::refresh_rig_clip_lists(ctx.doc, &mut self.state.rig_cache);
            self.last_clip_list_tree_rev = Some(ctx.doc.tree_revision);
            ui.ctx().request_repaint();
        }

        if res.needs_rig_step {
            self.step_rig(ctx.doc);
        }
        if res.focus_face_camera {
            if let Some((cam_pos, look_at)) =
                facs::focus_camera_on_face_target(ctx.doc, &self.state.rig_cache)
            {
                ctx.cam.pos = cam_pos;
                let dir = (look_at - cam_pos).normalize_or_zero();
                if dir.length_squared() > 1e-6 {
                    ctx.cam.yaw = (-dir.x).atan2(-dir.z);
                    ctx.cam.pitch = dir.y.clamp(-0.99, 0.99).asin();
                }
            }
        }

        if let Some(cmd) = res.menu_cmd {
            self.handle_menu_cmd(cmd, ctx);
        }
        self.handle_dialog_outcome(res.dialog_outcome, ctx);
    }

    fn owns_viewport(&self, widget_open: bool, is_playing: bool) -> bool {
        widget_open && !is_playing
    }

    fn suppress_selection_outline(&self, widget_open: bool, is_playing: bool) -> bool {
        self.owns_viewport(widget_open, is_playing) && self.state.active
    }

    fn append_viewport_lines(
        &self,
        doc: &Document,
        widget_open: bool,
        is_playing: bool,
        lines: &mut Vec<LineVertex>,
    ) {
        if !self.owns_viewport(widget_open, is_playing)
            || !self.state.settings.visualize_grid
            || self.state.rig_cache.root_ref.is_none()
        {
            return;
        }
        let grid_offset = playback::compute_grid_offset(&self.state);
        rig_viz::append_floor_grid_lines(lines, doc, &self.state.rig_cache, grid_offset);
    }

    fn render_viewport(&mut self, vctx: &mut NativeViewportCtx<'_>, widget_open: bool) -> bool {
        if !self.owns_viewport(widget_open, vctx.is_playing) {
            vctx.ctx.data_mut(|d| {
                d.remove::<egui::Rect>(egui::Id::new(
                    crate::anim_editor::ui_main::ANIM_TIMELINE_NO_SCROLL_RECT_KEY,
                ));
            });
            return false;
        }
        // Two-way sync between Studio's ribbon Move/Rotate tool and the
        // Animation Editor's viewport gizmo tool (`ToolMode::Move` / `Rotate`).
        // If the user switched the Animation Editor's own tool (via `R` or its
        // toolbar pill), push that choice to Studio's ribbon; otherwise if the
        // user clicked Move/Rotate in Studio's ribbon (or pressed `2`/`4`),
        // adopt it immediately.
        let cur_anim_tool = self.state.viewport_dragger.tool;
        if self.last_anim_tool.is_some_and(|prev| prev != cur_anim_tool) {
            let mapped = match cur_anim_tool {
                crate::anim_editor::state::ToolMode::Move => crate::app::Tool::Move,
                crate::anim_editor::state::ToolMode::Rotate => crate::app::Tool::Rotate,
            };
            self.last_studio_tool = Some(mapped);
            vctx.requests.push(NativePluginRequest::SetTool(mapped));
        } else if self.last_studio_tool != Some(vctx.studio_tool) {
            self.last_studio_tool = Some(vctx.studio_tool);
            match vctx.studio_tool {
                crate::app::Tool::Move => {
                    self.state.viewport_dragger.tool = crate::anim_editor::state::ToolMode::Move;
                }
                crate::app::Tool::Rotate => {
                    self.state.viewport_dragger.tool = crate::anim_editor::state::ToolMode::Rotate;
                }
                _ => {}
            }
        }
        let tool_before = self.state.viewport_dragger.tool;
        let action = viewport_dragger::handle_viewport_interaction(
            vctx.ctx,
            vctx.painter,
            vctx.rect,
            vctx.resp,
            vctx.cam,
            vctx.scene,
            vctx.doc,
            &mut self.state,
            vctx.snap_move,
            vctx.snap_rot,
        );
        let tool_after = self.state.viewport_dragger.tool;
        if tool_after != tool_before {
            let mapped = match tool_after {
                crate::anim_editor::state::ToolMode::Move => crate::app::Tool::Move,
                crate::anim_editor::state::ToolMode::Rotate => crate::app::Tool::Rotate,
            };
            self.last_studio_tool = Some(mapped);
            vctx.requests.push(NativePluginRequest::SetTool(mapped));
        }
        self.last_anim_tool = Some(tool_after);
        if let Some(rig_ref) = action.attach_rig {
            vctx.doc.selection = vec![rig_ref];
            vctx.requests.push(NativePluginRequest::Select(vec![rig_ref]));
            self.state.last_synced_selection = vctx.doc.selection.clone();
            self.attach_rig(vctx.doc, rig_ref, vctx.requests);
        }
        if action.pose_changed {
            self.step_rig(vctx.doc);
        }
        action.consumed_pointer
    }

    fn on_file_dialog(&mut self, tag: &str, path: PathBuf, ctx: &mut NativeHostCtx<'_>) {
        match tag {
            TAG_IMPORT_FBX => {
                self.state.active_dialog =
                    ActiveDialog::ImportSettings(ImportSettingsDialogState {
                        fbx_path: Some(path),
                        rig_type_index: usize::from(
                            self.state.rig_cache.rig_type != RigTypeKind::R15,
                        ),
                        ..Default::default()
                    });
            }
            TAG_IMPORT_RBXM => {
                match serialization::import_clip_from_rbxm(&path, self.state.frame_rate) {
                    Ok(data) => {
                        ops::load_animation_data(&mut self.state, data);
                        self.state.active_clip_ref = None;
                        self.state.is_dirty = true;
                        self.step_rig(ctx.doc);
                        self.state
                            .toast
                            .show_notice("Imported animation clip", TOAST_STAMP_SENTINEL);
                    }
                    Err(e) => {
                        self.state
                            .toast
                            .show_notice(format!("Import failed: {e}"), TOAST_STAMP_SENTINEL);
                        ctx.requests.push(NativePluginRequest::Log(
                            Level::Error,
                            format!("Animation import failed: {e}"),
                        ));
                    }
                }
            }
            TAG_EXPORT_RBXM => {
                if let Some(data) = self.state.animation_data.as_ref() {
                    let rig_opt = self
                        .state
                        .rig_cache
                        .root_ref
                        .is_some()
                        .then_some(&self.state.rig_cache);
                    match serialization::export_clip_to_rbxm(ctx.doc, data, rig_opt, &path) {
                        Ok(()) => {
                            self.state.toast.show_notice(
                                format!("Exported to {}", path.display()),
                                TOAST_STAMP_SENTINEL,
                            );
                        }
                        Err(e) => {
                            self.state
                                .toast
                                .show_notice(format!("Export failed: {e}"), TOAST_STAMP_SENTINEL);
                            ctx.requests.push(NativePluginRequest::Log(
                                Level::Error,
                                format!("Animation export failed: {e}"),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn on_file_dialog_bytes(
        &mut self,
        tag: &str,
        name: String,
        bytes: Vec<u8>,
        ctx: &mut NativeHostCtx<'_>,
    ) {
        match tag {
            TAG_IMPORT_FBX => {
                self.state.active_dialog =
                    ActiveDialog::ImportSettings(ImportSettingsDialogState {
                        fbx_path: Some(PathBuf::from(name)),
                        fbx_bytes: Some(bytes),
                        rig_type_index: usize::from(
                            self.state.rig_cache.rig_type != RigTypeKind::R15,
                        ),
                        ..Default::default()
                    });
            }
            TAG_IMPORT_RBXM => {
                match serialization::import_clip_from_rbxm_bytes(
                    &bytes,
                    &name,
                    self.state.frame_rate,
                ) {
                    Ok(data) => {
                        ops::load_animation_data(&mut self.state, data);
                        self.state.active_clip_ref = None;
                        self.state.is_dirty = true;
                        self.step_rig(ctx.doc);
                        self.state
                            .toast
                            .show_notice("Imported animation clip", TOAST_STAMP_SENTINEL);
                    }
                    Err(e) => {
                        self.state
                            .toast
                            .show_notice(format!("Import failed: {e}"), TOAST_STAMP_SENTINEL);
                        ctx.requests.push(NativePluginRequest::Log(
                            Level::Error,
                            format!("Animation import failed: {e}"),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim_editor::state::ToastKind;

    #[test]
    fn now_secs_returns_real_unix_clock_while_toasts_use_zero_sentinel() {
        let now = now_secs();
        assert!(
            now > 1_000_000_000.0,
            "now_secs() must return real Unix epoch seconds for autosave & recovery timestamps, got {now}"
        );

        let mut plugin = AnimationEditorPlugin::default();
        let mut doc = Document::new_place();
        let mut cam = rustudio_render::camera::Camera::default();
        let mut requests = Vec::new();
        let mut host_ctx = NativeHostCtx {
            doc: &mut doc,
            cam: &mut cam,
            is_playing: false,
            play_side: None,
            interactive: false,
            requests: &mut requests,
        };
        plugin.handle_menu_cmd(MenuCommand::SanitizeAnimation, &mut host_ctx);
        match plugin.state.toast.active.as_ref() {
            Some(ToastKind::Notice {
                started_at_secs, ..
            }) => {
                assert_eq!(
                    *started_at_secs, 0.0,
                    "toast notifications must start with 0.0 sentinel so draw_toast stamps egui uptime"
                );
            }
            other => panic!("expected active Notice toast, got {other:?}"),
        }
    }
}
