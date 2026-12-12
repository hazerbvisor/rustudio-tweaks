//! Local, per-place scene history. Never publish or write to the user's .bee file.
use super::BeeAnimatePlugin;
use rustudio_core::doc::Document;
use std::{
    fs,
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(10);
const KEEP: usize = 12;

#[derive(Default)]
pub(super) struct Recovery {
    doc: Option<u64>,
    dir: PathBuf,
    next: Option<Instant>,
    last: Option<blake3::Hash>,
    worker: Option<JoinHandle<Result<blake3::Hash, String>>>,
    blocked: bool,
    error: Option<String>,
    saved: Option<String>,
}

fn root() -> PathBuf {
    crate::autosave::autosave_dir().join("ClipEditorPlus")
}

fn directory(root: &Path, key: Option<&str>) -> PathBuf {
    match key {
        Some(key) => root.join(blake3::hash(key.as_bytes()).to_hex().as_str()),
        None => root.join("Untitled"),
    }
}

fn history(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let mut paths = vec![];
    for f in files {
        let path = f.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|s| s == "bee")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.parse::<i64>().is_ok())
        {
            paths.push(path);
        }
    }
    paths.sort_unstable_by(|a, b| b.cmp(a));
    Ok(paths)
}

fn label(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse().ok())
        .and_then(chrono::DateTime::from_timestamp_micros)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%b %d, %Y  %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn store(dir: &Path, bytes: &[u8], stamp: i64) -> Result<(), String> {
    let path = dir.join(format!("{stamp:020}.bee"));
    super::project::write(&path, bytes)?;
    // Keep the two most recent saves and a longer trail of minute checkpoints.
    // Prune only after the atomic replacement has succeeded.
    let mut minute = None;
    let mut count = 0;
    for p in history(dir)? {
        let bucket = p
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<i64>().ok())
            .map(|v| v / 60_000_000);
        if count >= KEEP || (count >= 2 && minute == bucket) {
            let _ = fs::remove_file(p);
        } else {
            count += 1;
            minute = bucket;
        }
    }
    Ok(())
}

impl Recovery {
    fn finish(&mut self) {
        if let Some(worker) = self.worker.take() {
            match worker
                .join()
                .unwrap_or_else(|_| Err("Scene writer stopped".into()))
            {
                Ok(hash) => {
                    self.last = Some(hash);
                    self.saved = Some(chrono::Local::now().format("%H:%M:%S").to_string());
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn save(&mut self, bytes: Vec<u8>, flush: bool) {
        self.finish();
        let hash = blake3::hash(&bytes);
        if self.last == Some(hash) && self.error.is_none() {
            return;
        }
        let dir = self.dir.clone();
        let stamp = chrono::Utc::now().timestamp_micros();
        match std::thread::Builder::new()
            .name("ce-scene-save".into())
            .spawn(move || store(&dir, &bytes, stamp).map(|_| hash))
        {
            Ok(worker) => self.worker = Some(worker),
            Err(e) => self.error = Some(e.to_string()),
        }
        if flush {
            self.finish();
        }
    }

    pub(super) fn indicator(&self) -> Option<egui::Color32> {
        if self.error.is_some() {
            Some(egui::Color32::from_rgb(243, 157, 65))
        } else if self.worker.is_some() {
            Some(egui::Color32::from_rgb(89, 169, 245))
        } else if self.saved.is_some() {
            Some(egui::Color32::from_rgb(90, 191, 149))
        } else {
            None
        }
    }

    pub(super) fn status(&self) -> String {
        if self.error.is_some() {
            return "Check scene recovery".into();
        }
        if self.worker.is_some() {
            return "Saving…".into();
        }
        if let Some(t) = &self.saved {
            return format!("Saved locally at {t}");
        }
        "Local autosave".into()
    }

    pub(super) fn menu(&mut self, ui: &mut egui::Ui, pending: &mut Option<Vec<u8>>) {
        if self.doc.is_none() {
            return;
        }
        ui.separator();
        ui.weak(self.status());
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().warn_fg_color, e);
        }
        if self.blocked && ui.button("Start saving current scene").clicked() {
            self.resume();
        }
        ui.menu_button("Version history", |ui| {
            for (title, dir) in [
                ("This place", self.dir.clone()),
                ("Untitled places", directory(&root(), None)),
            ] {
                if title == "This place" && dir.ends_with("Untitled") {
                    continue;
                }
                ui.weak(title);
                match history(&dir) {
                    Err(e) => {
                        ui.label(e);
                    }
                    Ok(files) if files.is_empty() => {
                        ui.weak("No snapshots yet");
                    }
                    Ok(files) => {
                        for path in files {
                            if ui.button(label(&path)).clicked() {
                                match fs::read(path) {
                                    Ok(bytes) => *pending = Some(bytes),
                                    Err(e) => self.error = Some(e.to_string()),
                                }
                                ui.close();
                            }
                        }
                    }
                }
            }
        });
    }

    pub(super) fn resume(&mut self) {
        self.blocked = false;
        self.error = None;
        self.last = None;
        self.next = None;
    }
}

impl BeeAnimatePlugin {
    pub(super) fn has_scene(&self) -> bool {
        let fx = &self.extras.camera_fx;
        self.inner.state.animation_data.is_some()
            || !self.project.actors.is_empty()
            || !self.extras.props.is_empty()
            || !self.project.tracks.is_empty()
            || !fx.keys.is_empty()
            || !fx.impacts.is_empty()
            || !fx.shakes.is_empty()
    }

    pub(crate) fn start_recovery(&mut self, doc: &mut Document, base: &Path) {
        if self.recovery.doc == Some(doc.id) {
            return;
        }
        let key = crate::camera_store::place_key(doc, self.project_file.as_deref());
        let dir = directory(base, key.as_deref());
        self.recovery = Recovery {
            doc: Some(doc.id),
            dir,
            ..Default::default()
        };
        // Never infer identity from a display name, or replace an already edited scene.
        if key.is_none() || self.has_scene() {
            return;
        }
        let result = history(&self.recovery.dir).and_then(|files| {
            let Some(path) = files.first() else {
                return Ok(());
            };
            let bytes = fs::read(path).map_err(|e| e.to_string())?;
            self.decode(doc, &bytes)?;
            self.recovery.last = Some(blake3::hash(&bytes));
            self.recovery.saved = Some(label(path));
            if self.project.message.is_empty() {
                self.project.message = "Scene restored".into();
            }
            Ok(())
        });
        if let Err(e) = result {
            self.recovery.blocked = true;
            self.recovery.error = Some(format!("Could not restore scene: {e}"));
            self.project.message = "Check Project → Version history".into();
        }
    }

    pub(super) fn begin_recovery(&mut self, doc: &mut Document) {
        if self.recovery.doc != Some(doc.id) {
            self.start_recovery(doc, &root());
        }
    }

    pub(crate) fn snapshot(&mut self, doc: &Document, flush: bool) {
        let r = &mut self.recovery;
        if r.doc != Some(doc.id) || r.blocked {
            return;
        }
        if flush || r.worker.as_ref().is_some_and(|w| w.is_finished()) {
            r.finish();
        }
        let now = Instant::now();
        if !flush
            && (r.worker.is_some()
                || r.next.is_some_and(|t| now < t)
                || self.inner.state.viewport_dragger.dragging
                || self.inner.state.drag_context.is_some()
                || self.project.key_drag.is_some())
        {
            return;
        }
        r.next = Some(now + INTERVAL);
        let dir = directory(
            r.dir.parent().unwrap(),
            crate::camera_store::place_key(doc, self.project_file.as_deref()).as_deref(),
        );
        if r.dir != dir {
            r.dir = dir;
            r.last = None;
            r.saved = None;
        }
        let bytes = if self.has_scene() {
            self.encode(doc)
        } else if let Some((id, bytes, _)) = &self.suspended {
            if *id != doc.id || self.recovery.last.is_some() {
                return;
            }
            Ok(bytes.clone())
        } else {
            return;
        };
        match bytes {
            Ok(bytes) => self.recovery.save(bytes, flush),
            Err(e) => self.recovery.error = Some(e),
        }
    }
}

impl crate::app::Editor {
    pub(crate) fn flush_clip_scene(&mut self) {
        if self.game.play.is_some() {
            return;
        }
        if let Some(bee) = self
            .plugins
            .native_mut()
            .find_mut(super::PLUGIN_ID)
            .and_then(|host| host.plugin.as_any_mut().downcast_mut::<BeeAnimatePlugin>())
        {
            bee.snapshot(&self.game.doc, true);
            if let Some(error) = bee.recovery.error.clone() {
                self.warn(format!("Clip Editor+ recovery: {error}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bee_animate::extras::CameraKey;
    use rustudio_render::camera::Camera;

    fn folder(test: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ce-{test}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ))
    }

    #[test]
    fn recovery_isolates_places_and_handles_save_as_and_damage() {
        let base = folder("reopen");
        let mut doc = Document::new_place();
        let mut bee = BeeAnimatePlugin::default();
        bee.start_recovery(&mut doc, &base);
        bee.extras
            .camera_fx
            .keys
            .insert(50, CameraKey::capture(&Camera::default()));
        bee.project.overview = true;
        bee.inner.state.playback.playhead = 50;
        bee.snapshot(&doc, false);
        bee.snapshot(&doc, true);
        assert_eq!(history(&bee.recovery.dir).unwrap().len(), 1);
        let mut fresh = BeeAnimatePlugin::default();
        fresh.start_recovery(&mut Document::new_place(), &base);
        assert!(!fresh.has_scene());
        doc.path = Some(base.join("a/Test.rbxl"));
        bee.snapshot(&doc, true);
        let dir = bee.recovery.dir.clone();
        assert_ne!(dir, directory(&base, None));
        let mut other = Document::new_place();
        other.path = Some(base.join("b/Test.rbxl"));
        fresh.start_recovery(&mut other, &base);
        assert!(!fresh.has_scene());
        let mut opened = Document::new_place();
        opened.path = doc.path.clone();
        fresh.start_recovery(&mut opened, &base);
        assert!(fresh.extras.camera_fx.keys.contains_key(&50));
        assert_eq!(fresh.inner.state.playback.playhead, 50);
        assert!(fresh.project.overview);
        let bad = dir.join("09000000000000000000.bee");
        fs::write(&bad, b"broken").unwrap();
        let mut broken = BeeAnimatePlugin::default();
        broken.start_recovery(&mut opened, &base);
        assert!(broken.recovery.blocked);
        broken.extras.camera_fx = fresh.extras.camera_fx.clone();
        broken.snapshot(&opened, true);
        let files = history(&dir).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0], bad);
        broken
            .decode(&mut opened, &fs::read(&files[1]).unwrap())
            .unwrap();
        assert_eq!(broken.inner.state.playback.playhead, 50);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn history_is_bounded_and_failed_writes_can_retry() {
        let base = folder("history");
        let mut recovery = Recovery {
            dir: base.join("snapshots"),
            ..Default::default()
        };
        fs::write(&base, b"not a directory").unwrap();
        recovery.save(vec![1], true);
        assert!(recovery.error.is_some());
        assert!(recovery.last.is_none());
        fs::remove_file(&base).unwrap();
        recovery.save(vec![1], true);
        assert!(recovery.error.is_none());
        for n in 1..20 {
            store(
                &recovery.dir,
                &[n],
                chrono::Utc::now().timestamp_micros() + i64::from(n) * 60_000_000,
            )
            .unwrap();
        }
        let files = history(&recovery.dir).unwrap();
        assert_eq!(files.len(), KEEP);
        assert_eq!(fs::read(&files[0]).unwrap(), [19]);
        fs::remove_dir_all(base).unwrap();
    }
}
