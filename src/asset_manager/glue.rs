//! Editor integration for the Asset Manager: per-frame tick, session sync,
//! DOM asset scanning, insertion via the Toolbox pipeline, drag-and-drop,
//! audio preview, place opening, and bulk import file dialog.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use rustudio_core::time::{Duration, Instant};

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

use crate::app::Editor;
use crate::file_dialog::Purpose;
use crate::toolbox::insert::Target;
use rustudio_account::VersionType;

use super::ui::DrawCtx;
use super::{Action, ImportModal, Scope};

impl Editor {
    /// Per-frame tick (runs whether the Asset Manager tab is open or hidden).
    pub fn asset_manager_tick(&mut self, ctx: &egui::Context) {
        #[cfg(target_arch = "wasm32")]
        {
            self.asset_manager.pool.set_ctx(ctx);
            if self.dialogs.pending_multi_bytes_is(&Purpose::AssetManagerImport) {
                if let Some((_, files)) = self.dialogs.poll_multi_bytes() {
                    if !files.is_empty() {
                        self.asset_manager_import_bytes(files);
                    }
                }
            }
        }
        if self.asset_manager.session_checked.is_none_or(|t| t.elapsed().as_millis() > 500) {
            self.asset_manager.session_checked = Some(Instant::now());
            if let Some(c) = self.game.account.shared_client() {
                let got = c
                    .try_lock()
                    .ok()
                    .map(|g| g.as_ref().map(|c| (c.session.downloader(), c.user_id())));
                if let Some(s) = got {
                    #[cfg(not(target_arch = "wasm32"))]
                    let no_session = std::env::var_os("RUSTUDIO_NO_SESSION").is_some();
                    #[cfg(target_arch = "wasm32")]
                    let no_session = false;
                    self.asset_manager.set_session(s.filter(|_| !no_session));
                }
            } else {
                self.asset_manager.set_session(None);
            }
        }

        let polled = self.asset_manager.poll();
        let thumbs_dirty = self.asset_manager.thumbs.tick(ctx);

        // Keep audio preview state synced with Toolbox's audio player.
        self.asset_manager.playing_audio = self.toolbox.player.playing;

        // Forward any logs to the Output panel.
        for (err, line) in std::mem::take(&mut self.asset_manager.log) {
            if err {
                self.error(line);
            } else {
                self.info(line);
            }
        }

        // Scan the active document for In-Experience assets when revision changes.
        if self.ui.panels_open.contains("Asset Manager") {
            self.asset_manager.scan_document(&self.game.doc);
        }

        // Repaint while background tasks or thumbnails are loading.
        if polled || thumbs_dirty || self.asset_manager.pool.busy.load(Ordering::Relaxed) > 0 {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        self.asset_manager.save_if_changed(false);
    }

    /// Draws the Asset Manager dock panel.
    pub fn asset_manager_ui(&mut self, ui: &mut egui::Ui) {
        // Ensure the in-experience scan is fresh.
        self.asset_manager.scan_document(&self.game.doc);

        let project_name = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| {
                if !c.experience.is_empty() {
                    c.experience.clone()
                } else {
                    c.name.clone()
                }
            })
            .or_else(|| {
                self.game
                    .doc
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "Current Place".into());
        let universe_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.universe_id)
            .filter(|u| *u > 0)
            .or_else(|| self.live_team_create_ids().map(|(u, _)| u));
        let place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.place_id)
            .filter(|p| *p > 0)
            .or_else(|| self.live_team_create_ids().map(|(_, p)| p));
        let root_place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.root_place_id)
            .filter(|p| *p > 0)
            .or_else(|| self.live_team_create_root_place_id());

        // Register visible entries into toolbox's asset map so ToolboxDrag works
        // seamlessly with the 3D Viewport and Explorer drop targets!
        let vis = self.asset_manager.visible_entries();
        for e in &vis {
            self.toolbox
                .assets
                .entry(e.id)
                .or_insert_with(|| e.to_toolbox_asset());
        }

        let doc_ref = &self.game.doc;
        let name_fn = |r| {
            doc_ref
                .dom
                .get_by_ref(r)
                .map(|i| format!("{} ({})", i.name, i.class))
                .unwrap_or_else(|| "Instance".into())
        };
        let dctx = DrawCtx {
            project_name: &project_name,
            universe_id,
            place_id,
            root_place_id,
            instance_name: &name_fn,
        };
        self.asset_manager.show(ui, &dctx);

        // Execute any queued actions.
        let actions = std::mem::take(&mut self.asset_manager.actions);
        for action in actions {
            match action {
                Action::Insert { entry, into_selection } => {
                    self.toolbox.assets.insert(entry.id, entry.to_toolbox_asset());
                    let target = if into_selection {
                        self.game
                            .doc
                            .selection
                            .first()
                            .copied()
                            .map(Target::Parent)
                            .unwrap_or(Target::Click)
                    } else {
                        Target::Click
                    };
                    self.toolbox_insert(entry.id, target);
                }
                Action::OpenPlace(pid) => {
                    self.asset_manager_open_place_window(pid);
                }
                Action::PlaceRenamed { place_id, name } => {
                    if let Some(cloud) = self.game.doc.cloud.as_mut() {
                        if cloud.place_id == place_id {
                            if self.game.doc.title == cloud.name {
                                self.game.doc.title = name.clone();
                            }
                            cloud.name = name;
                        }
                    }
                }
                Action::SelectInstances(refs) => {
                    let valid: Vec<_> = refs
                        .into_iter()
                        .filter(|r| self.game.doc.dom.get_by_ref(*r).is_some())
                        .collect();
                    if !valid.is_empty() {
                        self.select(valid);
                    }
                }
                Action::CopyText(text, msg) => {
                    ui.ctx().copy_text(text);
                    self.info(msg);
                }
                Action::OpenImportDialog => {
                    self.asset_manager_open_import();
                }
                Action::SaveToRoblox => {
                    self.open_roblox_destination(VersionType::Saved);
                }
                Action::OpenAccount => {
                    self.game.account.open = true;
                }
                Action::PreviewAudio(id) => {
                    self.toolbox.play(id);
                }
                Action::StopAudio => {
                    if let Some(a) = self.toolbox.player.audio.as_mut() {
                        a.stop_all();
                    }
                    self.toolbox.player.playing = None;
                }
                Action::OpenUrl(url) => {
                    crate::toolbox::ui::open_url(&url);
                }
                Action::ImportLocalModel { index, path, bytes } => {
                    let result = self.asset_manager_import_local_model(&path, bytes.as_deref());
                    if let Some(modal) = self.asset_manager.import_modal.as_mut() {
                        let target_idx = modal
                            .items
                            .get(index)
                            .filter(|i| i.path == path && matches!(i.status, super::ImportStatus::Pending))
                            .map(|_| index)
                            .or_else(|| {
                                modal
                                    .items
                                    .iter()
                                    .position(|i| i.path == path && matches!(i.status, super::ImportStatus::Pending))
                            });
                        if let Some(idx) = target_idx {
                            modal.items[idx].status = match &result {
                                Ok(_) => super::ImportStatus::LocalImported,
                                Err(err) => super::ImportStatus::Failed(err.clone()),
                            };
                        }
                    }
                    match result {
                        Ok(refs) => {
                            self.info(format!("Inserted {} object(s) from {}", refs.len(), path.display()));
                            self.select_created(refs);
                        }
                        Err(err) => {
                            self.error(format!("Failed to import {}: {err}", path.display()));
                        }
                    }
                }
            }
        }
    }

    /// Reads and inserts a local model, 3D mesh, image, or audio file (or
    /// browser-picked bytes) into the active document, returning inserted refs.
    fn asset_manager_import_local_model(
        &mut self,
        path: &std::path::Path,
        in_memory: Option<&[u8]>,
    ) -> Result<Vec<rbx_dom_weak::types::Ref>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        let owned: Vec<u8>;
        #[cfg(not(target_arch = "wasm32"))]
        let bytes: &[u8] = if let Some(b) = in_memory {
            b
        } else {
            owned = std::fs::read(path).map_err(|e| e.to_string())?;
            &owned
        };
        #[cfg(target_arch = "wasm32")]
        let bytes: &[u8] = {
            in_memory.ok_or_else(|| "File bytes unavailable in browser".to_string())?
        };
        let parent = self.paste_target(false);
        let target = self.import_target_kind(parent);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("asset");
        let base_dir = if in_memory.is_some() { None } else { path.parent() };
        let dom = rustudio_core::asset_import::import_local_bytes(name, bytes, base_dir, target)?;
        let refs = self.game.doc.try_paste_dom(dom, parent, "Insert from file");
        if refs.is_empty() {
            return Err("file contained no instances".into());
        }
        Ok(refs)
    }

    /// Opens a place of the experience in a new rustudio window on desktop, or
    /// switches to it in the active session on mobile (`ios`/`android`) and
    /// `wasm32` where spawning a second app process is not permitted. The place
    /// already open here is not opened twice.
    fn asset_manager_open_place_window(&mut self, place: u64) {
        let current = self.live_team_create_place()
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.place_id));
        if current == Some(place) {
            self.info(format!("Place {place} is already open in this window"));
            return;
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(e) => {
                    self.error(format!("Can't open place {place} in a new window: {e}"));
                    return;
                }
            };
            match std::process::Command::new(exe)
                .args(["--open-roblox", &place.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(_) => self.info(format!("Opening place {place} in a new window")),
                Err(e) => self.error(format!("Can't open place {place} in a new window: {e}")),
            }
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            if self.game.play.is_some() {
                self.stop_play();
            }
            self.mobile_ui.open_drawer = None;
            let universe_id = self
                .game
                .doc
                .cloud
                .as_ref()
                .map(|c| c.universe_id)
                .filter(|u| *u > 0)
                .or_else(|| self.live_team_create_ids().map(|(u, _)| u))
                .unwrap_or(self.asset_manager.places.universe_id);
            let team_create = self
                .game
                .doc
                .cloud
                .as_ref()
                .and_then(|c| c.team_create)
                .or_else(|| self.live_team_create_ids().map(|_| true));
            let name = self
                .asset_manager
                .places
                .places
                .iter()
                .find(|p| p.id == place)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let hint = (universe_id > 0).then_some(crate::start_page::CloudOpenHint {
                place_id: place,
                universe_id,
                team_create,
                name,
            });
            self.open_cloud_with_hint(place, None, false, hint);
        }
    }

    pub fn asset_manager_open_import(&mut self) {
        let d = rfd::AsyncFileDialog::new()
            .set_title("Import Assets")
            .add_filter(
                "All Supported Assets",
                &["png", "jpg", "jpeg", "bmp", "tga", "mp3", "ogg", "wav", "flac", "rbxm", "rbxmx", "fbx", "obj", "gltf", "glb"],
            )
            .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "tga"])
            .add_filter("Audio", &["mp3", "ogg", "wav", "flac"])
            .add_filter("Models & Meshes", &["rbxm", "rbxmx", "fbx", "obj", "gltf", "glb"]);
        self.dialogs.start_multi(Purpose::AssetManagerImport, d);
    }

    /// Called by `poll_file_dialogs` when the multi-file import dialog finishes (native).
    pub fn asset_manager_import_files(&mut self, paths: Vec<PathBuf>) {
        let items: Vec<_> = paths
            .iter()
            .filter_map(|p| super::api::classify_import_file(p))
            .collect();
        if items.is_empty() {
            if !paths.is_empty() {
                self.error("None of the selected files are supported Roblox asset formats.");
            }
            return;
        }
        let target_group = self.asset_manager_default_upload_group();
        let target_folder = self.asset_manager.persist.scope.folder_id().map(str::to_string);
        self.asset_manager.import_modal = Some(ImportModal {
            items,
            target_group,
            target_folder,
            uploading: false,
        });
    }

    /// Picks the default upload destination group: explicit Group scope, else
    /// `None` for explicit My Inventory scope, else the open experience's group
    /// when editing a group-owned cloud place.
    fn asset_manager_default_upload_group(&self) -> Option<u64> {
        match self.asset_manager.persist.scope {
            Scope::Group { group_id, .. } => Some(group_id),
            Scope::MyInventory { .. } => None,
            _ => self
                .game
                .doc
                .cloud
                .as_ref()
                .filter(|c| {
                    c.creator_type == rustudio_account::cloud::CreatorKind::Group
                        && c.creator_id > 0
                })
                .map(|c| c.creator_id),
        }
    }

    /// Opens the Bulk Import modal for browser-picked `(filename, bytes)` files.
    #[cfg(target_arch = "wasm32")]
    pub fn asset_manager_import_bytes(&mut self, files: Vec<(String, Vec<u8>)>) {
        let had_files = !files.is_empty();
        let items: Vec<_> = files
            .into_iter()
            .filter_map(|(name, bytes)| super::api::classify_import_bytes(&name, bytes))
            .collect();
        if items.is_empty() {
            if had_files {
                self.error("None of the selected files are supported Roblox asset formats.");
            }
            return;
        }
        let target_group = self.asset_manager_default_upload_group();
        let target_folder = self.asset_manager.persist.scope.folder_id().map(str::to_string);
        self.asset_manager.import_modal = Some(ImportModal {
            items,
            target_group,
            target_folder,
            uploading: false,
        });
    }
}
