//! Per-place editor camera persistence.
//!
//! Remembers the last editor viewport camera per place in
//! `$XDG_CONFIG_HOME/rustudio/camera_state.json` (or `localStorage` on web)
//! so rejoining Team Create places or reopening local/cloud places restores
//! where you left off.
//!
//! Disabled in tests, selftests, screenshots, benchmarks, and `--camera` runs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use glam::Vec3;
use rustudio_core::doc::{DocKind, Document};
use rustudio_core::mech;
use rustudio_core::time::{Duration, Instant};
use rustudio_player::game::Game;
use rustudio_render::camera::Camera;
use serde::{Deserialize, Serialize};

use crate::app::Harness;

const VERSION: u32 = 1;
const MAX_ENTRIES: usize = 256;
const SAVE_EVERY: Duration = Duration::from_secs(2);
#[cfg(target_arch = "wasm32")]
const STORAGE_KEY: &str = "rustudio.camera_state.v1";

fn default_fov() -> f32 {
    mech::FOV_DEG
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedCamera {
    pub pos: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    // Yaw and pitch alone lose camera roll and the heading at vertical views.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<[f32; 9]>,
    pub focus: [f32; 3],
    #[serde(default = "default_fov")]
    pub fov_deg: f32,
    #[serde(default)]
    pub updated_at: u64,
}

impl SavedCamera {
    pub fn from_camera(c: &Camera) -> Option<Self> {
        if !c.pos.is_finite()
            || !c.yaw.is_finite()
            || !c.pitch.is_finite()
            || !c.focus.is_finite()
            || !c.fov_deg.is_finite()
        {
            return None;
        }
        Some(Self {
            pos: c.pos.to_array(),
            yaw: c.yaw,
            pitch: c.pitch,
            basis: c.basis.filter(|b| b.is_finite() && -b.z_axis == c.forward()).map(|b| b.to_cols_array()),
            focus: c.focus.to_array(),
            fov_deg: c.fov_deg.clamp(1.0, 120.0),
            updated_at: now_unix_secs(),
        })
    }

    pub fn same_pose(&self, other: &Self) -> bool {
        Vec3::from_array(self.pos).distance(Vec3::from_array(other.pos)) < 1e-3
            && (self.yaw - other.yaw).abs() < 1e-4
            && (self.pitch - other.pitch).abs() < 1e-4
            && self.basis == other.basis
            && Vec3::from_array(self.focus).distance(Vec3::from_array(other.focus)) < 1e-3
            && (self.fov_deg - other.fov_deg).abs() < 1e-2
    }

    pub fn apply(&self, game: &mut Game) -> bool {
        if !game.apply_saved_camera_pose(
            Vec3::from_array(self.pos),
            self.yaw,
            self.pitch,
            Vec3::from_array(self.focus),
            self.fov_deg,
        ) {
            return false;
        }
        if let Some(basis) = self.basis {
            let rot = glam::Mat3::from_cols_array(&basis);
            if rot.is_finite() && (rot.determinant() - 1.0).abs() < 1e-3 {
                game.cam.set_rotation(rot);
                game.sync_camera_to_doc();
            }
        }
        true
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, SavedCamera>,
}

/// Whether this run reads and writes per-place camera state.
pub fn enabled(h: &Harness) -> bool {
    h.plain()
        && h.run.camera.is_none()
        && std::env::var_os("RUSTUDIO_NO_LAYOUT").is_none()
        && std::env::var_os("RUSTUDIO_NO_RECENT").is_none()
}

/// Stable persistence key for a place, or `None` for unsaved places / models.
pub fn place_key(doc: &Document, project_file: Option<&Path>) -> Option<String> {
    if doc.kind != DocKind::Place {
        return None;
    }
    if let Some(cloud) = &doc.cloud {
        if !cloud.local_copy && cloud.place_id != 0 {
            return Some(format!("place:{}", cloud.place_id));
        }
    }
    if let Some(path) = &doc.path {
        return Some(file_key("file", path));
    }
    if let Some(project) = project_file {
        return Some(file_key("project", project));
    }
    None
}

fn file_key(prefix: &str, path: &Path) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    let norm = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(target_arch = "wasm32")]
    let norm = path.to_path_buf();
    format!("{prefix}:{}", norm.to_string_lossy())
}

fn store_path() -> PathBuf {
    rustudio_core::paths::config()
        .join("rustudio")
        .join("camera_state.json")
}

fn now_unix_secs() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        (js_sys::Date::now() / 1000.0).max(0.0) as u64
    }
}

fn load_store_from(path: &Path) -> StoreFile {
    let text = std::fs::read_to_string(path).ok();
    parse_store(text.as_deref())
}

fn parse_store(text: Option<&str>) -> StoreFile {
    let Some(text) = text else {
        return StoreFile {
            version: VERSION,
            entries: BTreeMap::new(),
        };
    };
    let mut store = serde_json::from_str::<StoreFile>(text).unwrap_or_default();
    if store.version != VERSION {
        store.version = VERSION;
    }
    store
}

fn trim_entries(entries: &mut BTreeMap<String, SavedCamera>, max_entries: usize) {
    if entries.len() <= max_entries {
        return;
    }
    let mut by_age: Vec<(u64, String)> = entries
        .iter()
        .map(|(k, v)| (v.updated_at, k.clone()))
        .collect();
    by_age.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let drop_n = entries.len() - max_entries;
    for (_, k) in by_age.into_iter().take(drop_n) {
        entries.remove(&k);
    }
}

fn save_entry_to(path: &Path, key: String, cam: SavedCamera) {
    let mut store = load_store_from(path);
    store.version = VERSION;
    store.entries.insert(key, cam);
    trim_entries(&mut store.entries, MAX_ENTRIES);
    let Ok(text) = serde_json::to_string_pretty(&store) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Write to a sibling temporary file and rename so concurrent instances
    // never observe a truncated JSON file.
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, &text).is_ok() {
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::write(path, &text);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

pub fn load(key: &str) -> Option<SavedCamera> {
    #[cfg(target_arch = "wasm32")]
    let text = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(STORAGE_KEY).ok().flatten());
    #[cfg(target_arch = "wasm32")]
    let store = parse_store(text.as_deref());

    #[cfg(not(target_arch = "wasm32"))]
    let store = load_store_from(&store_path());

    store.entries.get(key).copied()
}

pub fn save(key: String, cam: SavedCamera) {
    #[cfg(target_arch = "wasm32")]
    {
        let storage = web_sys::window().and_then(|w| w.local_storage().ok().flatten());
        let Some(storage) = storage else { return };
        let existing = storage.get_item(STORAGE_KEY).ok().flatten();
        let mut store = parse_store(existing.as_deref());
        store.version = VERSION;
        store.entries.insert(key, cam);
        trim_entries(&mut store.entries, MAX_ENTRIES);
        if let Ok(text) = serde_json::to_string(&store) {
            let _ = storage.set_item(STORAGE_KEY, &text);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        save_entry_to(&store_path(), key, cam);
    }
}

/// Tracks the currently open place's camera baseline so we write periodically
/// only when the camera actually moves, and flush on switch/save/exit.
pub struct CameraStateTracker {
    last: Option<(String, SavedCamera)>,
    checked_at: Instant,
}

impl Default for CameraStateTracker {
    fn default() -> Self {
        Self {
            last: None,
            checked_at: Instant::now(),
        }
    }
}

impl CameraStateTracker {
    /// Sets the baseline pose after opening a document without writing to disk.
    pub fn anchor(&mut self, key: Option<String>, cam: &Camera) {
        self.last = key.and_then(|k| SavedCamera::from_camera(cam).map(|c| (k, c)));
        self.checked_at = Instant::now();
    }

    /// Periodic write while editing (debounced to [`SAVE_EVERY`]).
    pub fn tick(&mut self, active: bool, key: Option<String>, cam: &Camera) {
        if !active || self.checked_at.elapsed() < SAVE_EVERY {
            return;
        }
        self.checked_at = Instant::now();
        self.flush(true, key, cam, false);
    }

    /// Writes immediately if the camera moved from the baseline (or if
    /// `force_new_key` is set, e.g. right after Save As assigns a new key).
    pub fn flush(&mut self, active: bool, key: Option<String>, cam: &Camera, force_new_key: bool) {
        if !active {
            return;
        }
        let Some(key) = key else {
            return;
        };
        let Some(now) = SavedCamera::from_camera(cam) else {
            return;
        };
        let unchanged = match &self.last {
            Some((prev_key, prev_cam)) if prev_key == &key => prev_cam.same_pose(&now),
            _ => !force_new_key && self.last.is_none(),
        };
        if unchanged {
            return;
        }
        save(key.clone(), now);
        self.last = Some((key, now));
        self.checked_at = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_account::{CloudOrigin, CreatorKind};

    fn cloud_origin(place_id: u64, team_create: Option<bool>, local_copy: bool) -> CloudOrigin {
        CloudOrigin {
            universe_id: 100,
            place_id,
            version: 1,
            name: "Test".into(),
            experience: "Exp".into(),
            root_place_id: place_id,
            creator_id: 1,
            creator_type: CreatorKind::User,
            creator_name: "user".into(),
            team_create,
            local_copy,
        }
    }

    #[test]
    fn place_key_distinguishes_cloud_local_project_and_unsaved() {
        let mut doc = Document::new_place();
        assert_eq!(place_key(&doc, None), None);

        // Live Team Create place keys by place_id.
        doc.cloud = Some(cloud_origin(4242, Some(true), false));
        assert_eq!(place_key(&doc, None).as_deref(), Some("place:4242"));

        // Non-TC cloud place also keys by place_id.
        doc.cloud = Some(cloud_origin(777, Some(false), false));
        assert_eq!(place_key(&doc, None).as_deref(), Some("place:777"));

        // Local copy of a TC place does not collide with live place key.
        doc.cloud = Some(cloud_origin(4242, Some(true), true));
        assert_eq!(place_key(&doc, None), None);
        doc.path = Some(PathBuf::from("/tmp/local_copy.rbxl"));
        assert_eq!(
            place_key(&doc, None).as_deref(),
            Some("file:/tmp/local_copy.rbxl")
        );

        // Project folder fallback when no .rbxl file exists.
        doc.cloud = None;
        doc.path = None;
        let proj = Path::new("/tmp/myproj/default.project.json");
        assert_eq!(
            place_key(&doc, Some(proj)).as_deref(),
            Some("project:/tmp/myproj/default.project.json")
        );

        // Model files are never keyed as places.
        doc.kind = DocKind::Model;
        doc.path = Some(PathBuf::from("/tmp/part.rbxm"));
        assert_eq!(place_key(&doc, None), None);
    }

    #[test]
    fn save_entry_merges_concurrent_places_and_evicts_oldest() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio_cam_store_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("camera_state.json");

        let cam_a = SavedCamera {
            pos: [1.0, 2.0, 3.0],
            yaw: 0.5,
            pitch: -0.2,
            basis: None,
            focus: [0.0, 0.0, 0.0],
            fov_deg: 70.0,
            updated_at: 10,
        };
        let cam_b = SavedCamera {
            pos: [10.0, 20.0, 30.0],
            yaw: -1.0,
            pitch: 0.1,
            basis: None,
            focus: [5.0, 5.0, 5.0],
            fov_deg: 65.0,
            updated_at: 20,
        };

        save_entry_to(&path, "place:1".into(), cam_a);
        save_entry_to(&path, "place:2".into(), cam_b);

        let loaded = load_store_from(&path);
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries.get("place:1"), Some(&cam_a));
        assert_eq!(loaded.entries.get("place:2"), Some(&cam_b));

        let mut map = BTreeMap::new();
        for i in 0..5u64 {
            map.insert(
                format!("place:{i}"),
                SavedCamera {
                    updated_at: i * 10,
                    ..cam_a
                },
            );
        }
        trim_entries(&mut map, 3);
        assert_eq!(map.len(), 3);
        assert!(!map.contains_key("place:0"));
        assert!(!map.contains_key("place:1"));
        assert!(map.contains_key("place:2"));
        assert!(map.contains_key("place:3"));
        assert!(map.contains_key("place:4"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_camera_same_pose_and_apply_roundtrip() {
        let mut game = Game::new(None);
        game.doc = Document::new_place();
        let saved = SavedCamera {
            pos: [15.0, 25.0, -35.0],
            yaw: 1.2,
            pitch: -0.4,
            basis: None,
            focus: [0.0, 5.0, -10.0],
            fov_deg: 60.0,
            updated_at: 1,
        };
        assert!(saved.apply(&mut game));
        let round = SavedCamera::from_camera(&game.cam).expect("valid camera");
        assert!(saved.same_pose(&round));

        game.cam.set_rotation(glam::Mat3::from_rotation_z(0.75));
        let rolled = SavedCamera::from_camera(&game.cam).unwrap();
        game.cam.set_rotation(glam::Mat3::IDENTITY);
        assert!(!rolled.same_pose(&SavedCamera::from_camera(&game.cam).unwrap()));
        assert!(rolled.apply(&mut game));
        assert!(game.cam.right().abs_diff_eq(glam::Mat3::from_rotation_z(0.75).x_axis, 1e-5));
    }
}
