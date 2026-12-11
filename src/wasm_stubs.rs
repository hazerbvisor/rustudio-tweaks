//! Lightweight WASM stubs for native-only `rustudio` subsystems (plugins,
//! Roblox cloud/account sync, Team Create, MCP server, local project sync,
//! CLI selftest/update/hyprland) so the real 1:1 desktop `RustudioApp` UI
//! compiles directly to `wasm32-unknown-unknown`.

use std::path::PathBuf;
use rbx_dom_weak::types::{Ref, Variant};
use crate::app::{Editor, Tab};

pub(crate) struct WebLiveActivity {
    pub joined: bool,
    pub last_sent: Option<rustudio_core::time::Instant>,
    pub pending_commits: usize,
    pub unsynced: usize,
    pub sync_failed: bool,
}

pub mod native_loop {
    use std::sync::atomic::AtomicBool;
    pub static NATIVE_FRAMES: AtomicBool = AtomicBool::new(false);
}

pub mod studio_hooks {
    use std::sync::Once;

    pub fn install() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            crate::plugin_host::api::install_domain();
            crate::studio_settings::install_hooks();
            crate::game::install_output_limit(|| {
                crate::studio_settings::studio("Maximum Output Lines", 5000.0)
            });
        });
    }

    pub fn new_runtime() -> Result<rustudio_engine::runtime::Runtime, String> {
        install();
        rustudio_engine::runtime::Runtime::new()
    }
}

pub mod frame_watchdog {
    #[derive(Default)]
    pub struct Watchdog;

    impl Watchdog {
        pub fn new(_ctx: egui::Context) -> Self {
            Self
        }
        pub fn start() -> Self {
            Self
        }
        pub fn tick(&self) {}
        pub fn hidden(&self) {}
        pub fn begin(&self, _active: bool) {}
        pub fn stage(&self, _prev: &'static str, _next: &'static str) {}
        pub fn complete(&self) {}
    }
}

pub mod update {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Action {
        None,
        Restart,
    }

    #[derive(Default)]
    pub struct Updater;

    impl Updater {
        pub fn start() -> Self {
            Self
        }
        pub fn check_now(&mut self) {}
        pub fn show(&mut self, _ctx: &egui::Context) -> Action {
            Action::None
        }
        pub fn available(&self) -> Option<&str> {
            None
        }
        pub fn ui(&mut self, _ctx: &egui::Context) {}
        pub fn banner(&mut self, _ui: &mut egui::Ui) {}
    }

    pub fn installed_exe() -> Option<std::path::PathBuf> {
        None
    }
}

pub mod hypr {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Placement;

    pub fn float_panel_windows() {}
    pub fn preplace(_app_id: &str, _p: Option<&Placement>, _size: [f32; 2], _pos: Option<[f32; 2]>) {}
    pub fn restore(_app_id: &str, _p: &Placement) -> bool {
        true
    }
    pub fn seen(_app_id: &str) -> Option<Placement> {
        None
    }
    pub fn capture(_app_id: &str) -> Option<Placement> {
        None
    }
}

pub mod cloud_ui {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Arc;
    use rbx_dom_weak::types::Ref;
    use rustudio_account::{
        CloudApi, CloudOrigin, Endpoints, Experience, PlaceCache, SaveOutcome, TeamCreateStatus,
        VersionType,
    };
    use rustudio_core::log::Level;
    use rustudio_core::time::Instant;

    pub(crate) type ApiFactory = Arc<dyn Fn() -> Option<CloudApi> + Send + Sync>;

    type Listing = Option<Result<Vec<Experience>, String>>;

    /// An experience list that loads a page at a time (shared with `start_page.rs`).
    #[derive(Default)]
    pub(crate) struct Paged {
        pub list: Listing,
        pub page: u32,
        pub more: bool,
        pub loading: bool,
        pub refreshing: bool,
    }

    impl Paged {
        pub fn fresh() -> Paged {
            Paged { list: Some(Ok(Vec::new())), more: true, ..Default::default() }
        }

        pub fn next_page(&mut self) -> Option<u32> {
            if self.loading || !self.more {
                return None;
            }
            self.loading = true;
            Some(self.page)
        }

        pub fn arrived(&mut self, page: u32, r: Result<(Vec<Experience>, bool), String>) {
            if page != self.page {
                return;
            }
            self.loading = false;
            let refreshing = std::mem::take(&mut self.refreshing);
            match r {
                Ok((rows, more)) if refreshing => {
                    self.list = Some(Ok(rows));
                    self.page = 1;
                    self.more = more;
                }
                Err(_) if refreshing => self.more = false,
                Ok((rows, more)) => {
                    if let Some(Ok(list)) = &mut self.list {
                        list.extend(rows);
                    }
                    self.page += 1;
                    self.more = more;
                }
                Err(e) => {
                    self.list = Some(Err(e));
                    self.more = false;
                }
            }
        }
    }

    #[derive(Debug, Clone)]
    pub(crate) struct LivePeerInfo {
        pub user_id: u64,
        pub name: String,
        pub is_self: bool,
        pub cframe: Option<rbx_types::CFrame>,
        pub idle: bool,
        pub script_guid: String,
        pub script_line: i64,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PickerTab {
        Recent,
        Mine,
        Groups,
        Shared,
    }

    pub mod live_status {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum Leave {
            Free,
            Ask { lacking: Vec<String>, note: String },
        }
    }

    pub(crate) struct LiveSave {
        pub revision: u64,
        pub vt: VersionType,
        pub from_dialog: bool,
        pub sent: Option<Instant>,
    }

    pub(crate) struct SaveJob {
        pub document: u64,
        pub revision: u64,
        pub universe: u64,
        pub place: u64,
        pub vt: VersionType,
        pub from_dialog: bool,
        pub is_save_as: bool,
        pub relink: bool,
        pub source_place_name: String,
        pub origin: Option<CloudOrigin>,
    }

    #[derive(Clone, Copy)]
    pub(crate) struct Conflict {
        pub opened: u64,
        pub server: u64,
        pub vt: VersionType,
    }

    pub(crate) enum CloudSaveMsg {
        SaveFinished(SaveJob, Result<SaveOutcome, String>),
        Icon(u64, egui::ColorImage),
        Log(Level, String),
    }

    pub(crate) struct LiveView {
        pub universe: u64,
        pub place: u64,
        pub session: rustudio_net::live::LiveSession,
        pub model: rustudio_net::model::LiveModel,
        pub drafts: crate::live_drafts::DraftStore,
        pub document_id: Option<u64>,
        pub origin: Option<CloudOrigin>,
        pub owner_user: Option<u64>,
        pub own_player: Option<u64>,
        pub players: HashMap<u64, u64>,
        pub selections: HashMap<u64, Vec<u64>>,
        pub collaborators: HashSet<Ref>,
        pub publish_service: Option<u64>,
        pub save_pending: Option<LiveSave>,
        pub script_service: Option<u64>,
        pub version_control_service: Option<u64>,
        pub remote_cursor_service: Option<u64>,
        pub collaborators_service: Option<u64>,
        pub annotations_service: Option<u64>,
        pub script_configuration_sent: bool,
        pub next_script_request: u64,
        /// Pending `SendAtomicOperation` requests: `(server_id, sent_at, text, is_live_auto)`.
        pub script_commits: HashMap<u64, (u64, Instant, String, bool)>,
        /// Active Jupiter OT live-scripting sessions keyed by local script `Ref`.
        pub live_ot_sessions: HashMap<Ref, rustudio_net::jupiter::JupiterClient>,
        /// Reverse lookup from `LiveScriptingService` session id to local script `Ref`.
        pub ot_by_session_id: HashMap<i32, Ref>,
        pub next_ot_session_id: i32,
        /// Peer remote cursors per open script (`RemoteCursorService`).
        pub remote_cursors: HashMap<Ref, Vec<rustudio_net::jupiter::UserCursors>>,
        /// Peer script editors reported by `VersionControlService` (`script_guid -> user_ids`).
        pub vc_script_editors: HashMap<String, HashSet<u64>>,
        /// Script GUIDs for which we sent `VersionControlService.ScriptStartEdit`.
        pub vc_editing_scripts: HashSet<String>,
        /// Last `CollaboratorsService` status enum we requested (`1=Editing3D, 2=Scripting, 3=PrivateScripting`).
        pub last_collab_status: Option<u32>,
        /// Throttle for outbound `RemoteCursorService` updates per script.
        pub last_remote_cursor_sent: HashMap<Ref, ((usize, usize, usize, usize), Instant)>,
        pub labels: HashMap<u64, String>,
        pub unsynced: Vec<String>,
        pub sync_failed: bool,
        pub last_camera: Option<[f32; 5]>,
        pub last_selection: Option<Vec<Ref>>,
        pub last_active: Option<bool>,
        pub last_presence: Option<Instant>,
        pub last_activity: Instant,
        pub terrain_lods: HashMap<[i32; 3], u8>,
        pub terrain_shared: Option<std::sync::Arc<rustudio_core::terrain_store::Shared>>,
        pub terrain_synced: Option<rustudio_core::terrain::Voxels>,
        pub last_terrain_flush: Option<Instant>,
    }

    pub(crate) const MAX_AUTO_RECONNECT_ATTEMPTS: u8 = 5;

    pub(crate) struct LiveReconnect {
        pub universe: u64,
        pub place: u64,
        pub origin: Option<CloudOrigin>,
        pub doc_id: u64,
        pub disconnect_revision: u64,
        pub attempt: u8,
        pub next_at: Instant,
        pub in_flight: bool,
    }

    pub(crate) enum CloudOpenMsg {
        Opened {
            origin: CloudOrigin,
            bytes: Vec<u8>,
        },
        TeamCreateFound(CloudOrigin),
        Failed(String),
        Done,
    }

    pub struct CloudUi {
        pub open: bool,
        pub tab: Option<PickerTab>,
        pub picker_open: bool,
        pub settings_open: bool,
        pub open_when_ready: Option<(u64, Option<u64>, bool)>,
        pub picker_when_ready: Option<PickerTab>,
        pub status: Option<(u64, TeamCreateStatus)>,
        pub live_collaborators_open: bool,
        pub collaborator_labels: Vec<(glam::Vec3, String)>,
        pub endpoints: Endpoints,
        pub cache: PlaceCache,
        pub open_error: Option<String>,
        pub join: Option<crate::join_ui::JoinProgress>,
        pub(crate) live: Option<LiveView>,
        pub(crate) live_origin: Option<CloudOrigin>,
        pub(crate) live_reconnect: Option<LiveReconnect>,
        pub(crate) live_reconnect_manual: bool,
        pub(crate) live_ended: Option<(u64, u64, u64, String)>,
        pub(crate) live_reconnected_at: Option<(u64, Instant)>,
        pub(crate) live_banner_dismissed: bool,
        pub(crate) open_hint: Option<crate::start_page::CloudOpenHint>,
        pub(crate) tc_confirm: Option<CloudOrigin>,
        pub(crate) tc_dont_show_again: bool,
        pub(crate) tc_risk_accepted: bool,
        pub(crate) open_cancel: Arc<AtomicBool>,
        pub(crate) open_tx: Sender<CloudOpenMsg>,
        pub(crate) open_rx: Receiver<CloudOpenMsg>,
        pub(crate) open_jobs: usize,
        pub(crate) drafts_panel: crate::drafts_panel::DraftsPanelState,
        pub(crate) upload_mode: Option<(u64, VersionType)>,
        pub(crate) upload_result: Option<Result<Option<u64>, String>>,
        pub(crate) save_pending: bool,
        pub(crate) last_saved: Option<(u64, VersionType)>,
        pub(crate) conflict: Option<Conflict>,
        pub(crate) conflict_from_dialog: bool,
        pub confirm_copy_save: Option<VersionType>,
        pub(crate) save_error: Option<String>,
        pub(crate) save_tx: Sender<CloudSaveMsg>,
        pub(crate) save_rx: Receiver<CloudSaveMsg>,
        pub(crate) icons: HashMap<u64, egui::TextureHandle>,
        pub(crate) icons_asked: HashSet<u64>,
        pub(crate) repaint_ctx: Option<egui::Context>,
        pub(crate) toasts: crate::publish_toast::PublishToasts,
    }

    impl Default for CloudUi {
        fn default() -> Self {
            Self::new()
        }
    }

    impl CloudUi {
        pub fn new() -> Self {
            let (open_tx, open_rx) = channel();
            let (save_tx, save_rx) = channel();
            let accepted = web_sys::window()
                .and_then(|w| w.local_storage().ok().flatten())
                .and_then(|s| s.get_item("rustudio_tc_warning_accepted").ok().flatten())
                .is_some_and(|v| v == "1");
            Self {
                open: false,
                tab: None,
                picker_open: false,
                settings_open: false,
                open_when_ready: None,
                picker_when_ready: None,
                status: None,
                live_collaborators_open: false,
                collaborator_labels: Vec::new(),
                endpoints: Endpoints::default(),
                cache: PlaceCache::default(),
                open_error: None,
                join: None,
                live: None,
                live_origin: None,
                live_reconnect: None,
                live_reconnect_manual: false,
                live_ended: None,
                live_reconnected_at: None,
                live_banner_dismissed: false,
                open_hint: None,
                tc_confirm: None,
                tc_dont_show_again: accepted,
                tc_risk_accepted: accepted,
                open_cancel: Arc::new(AtomicBool::new(false)),
                open_tx,
                open_rx,
                open_jobs: 0,
                drafts_panel: crate::drafts_panel::DraftsPanelState::default(),
                upload_mode: None,
                upload_result: None,
                save_pending: false,
                last_saved: None,
                conflict: None,
                conflict_from_dialog: false,
                confirm_copy_save: None,
                save_error: None,
                save_tx,
                save_rx,
                icons: HashMap::new(),
                icons_asked: HashSet::new(),
                repaint_ctx: None,
                toasts: crate::publish_toast::PublishToasts::default(),
            }
        }
        pub fn busy(&self) -> bool {
            self.open_jobs > 0 || self.join.is_some() || self.save_pending
        }
        pub fn forget_lists(&mut self) {
            self.open_error = None;
            self.status = None;
        }
        pub fn open_picker(&mut self, _tab: PickerTab) {}
        pub fn refresh(&mut self, _client: Option<rustudio_core::assets::SharedClient>, _tab: Option<PickerTab>) {}
        pub fn icon(&self, universe: u64) -> Option<egui::TextureHandle> {
            self.icons.get(&universe).cloned()
        }
        pub(crate) fn factory(&self, client: Option<rustudio_core::assets::SharedClient>) -> ApiFactory {
            let ep = self.endpoints.clone();
            Arc::new(move || {
                let session = {
                    let g = client.as_ref()?.lock().ok()?;
                    g.as_ref()?.session.downloader()
                };
                Some(CloudApi::new(session, ep.clone(), None))
            })
        }
        pub(crate) fn request_experience_icons(
            &mut self,
            client: Option<rustudio_core::assets::SharedClient>,
            ids: Vec<u64>,
        ) {
            let missing: Vec<u64> = ids
                .into_iter()
                .filter(|&id| id > 0 && self.icons_asked.insert(id))
                .collect();
            if missing.is_empty() {
                return;
            }
            let factory = self.factory(client);
            let tx = self.save_tx.clone();
            let ctx = self.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(api) = factory() else { return };
                let Ok(urls) = api.icon_urls_async(&missing).await else { return };
                for (uid, url) in urls {
                    let Ok(bytes) = api.image_async(&url).await else { continue };
                    let Ok(img) = image::load_from_memory(&bytes) else { continue };
                    let rgba = img.thumbnail(128, 128).to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let _ = tx.send(CloudSaveMsg::Icon(
                        uid,
                        egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                    ));
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                }
            });
        }
        pub(crate) fn start_save(
            &mut self,
            client: Option<rustudio_core::assets::SharedClient>,
            doc: &rustudio_core::doc::Document,
            mut job: SaveJob,
            overwrite: bool,
        ) {
            self.save_error = None;
            self.conflict = None;
            self.save_pending = true;
            let snapshot = doc.save_snapshot_async();
            let avatar_type = (job.vt == VersionType::Published)
                .then(|| doc.explicit_avatar_type())
                .flatten();
            let cache = self.cache.clone();
            let factory = self.factory(client);
            let tx = self.save_tx.clone();
            let ctx = self.repaint_ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let result: Result<SaveOutcome, String> = async {
                    let api = factory()
                        .ok_or_else(|| "Sign in to save or publish places to Roblox".to_owned())?;
                    let mut bytes = Vec::new();
                    snapshot
                        .encode_binary_zstd(&mut bytes)
                        .map_err(|err| format!("Could not encode the place: {err}"))?;
                    let (mut origin, outcome) = if let Some(origin) = job.origin.take() {
                        let outcome = api
                            .save_place_async(&origin, &bytes, false, job.vt, overwrite)
                            .await
                            .map_err(|err| err.0)?;
                        (origin, outcome)
                    } else {
                        let mut origin = api.resolve_async(job.place).await.map_err(|err| err.0)?;
                        if origin.universe_id != job.universe {
                            return Err("The selected place belongs to a different universe".into());
                        }
                        origin.local_copy = origin.team_create == Some(true);
                        let version = api
                            .upload_place_async(job.universe, job.place, &bytes, false, job.vt)
                            .await
                            .map_err(|err| err.0)?;
                        (origin, SaveOutcome::Saved { version })
                    };
                    if let SaveOutcome::Saved { version } = outcome {
                        if let Some(av) = avatar_type {
                            if let Err(err) =
                                api.set_universe_avatar_type_async(origin.universe_id, av).await
                            {
                                let _ = tx.send(CloudSaveMsg::Log(
                                    Level::Warn,
                                    format!(
                                        "Place published, but could not update experience Avatar Type: {err}"
                                    ),
                                ));
                            }
                        }
                        origin.version = version;
                        cache.remember_recent(origin.clone());
                        job.origin = Some(origin);
                    }
                    Ok(outcome)
                }
                .await;
                let _ = tx.send(CloudSaveMsg::SaveFinished(job, result));
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            });
        }
        pub fn drop_live(&mut self) {
            self.live = None;
            self.live_origin = None;
            self.live_reconnect = None;
            self.collaborator_labels.clear();
        }
        pub fn cancel_open(&mut self) {
            self.open_cancel.store(true, Ordering::Release);
            self.open_cancel = Arc::new(AtomicBool::new(false));
        }
    }
}

pub mod file_sync {
    #[derive(Default)]
    pub struct FileSync {
        pub pick: String,
    }

    impl FileSync {
        pub fn connected(&self) -> bool {
            false
        }
        pub fn is_attached(&self) -> bool {
            false
        }
    }
}

pub mod project {
    use std::path::{Path, PathBuf};
    pub fn name_of(p: &Path) -> String {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
    pub fn project_files(_dir: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
}

pub mod project_config {
    pub fn set_active(_cfg: Option<()>) {}
}
pub mod project_export {}

pub mod project_sync {
    pub struct ProjectState;
}

pub mod project_ui {
    pub struct ExportDialog {
        pub parent: String,
    }
    pub struct SettingsDialog;
}

pub mod selftest {
    pub struct SelfTest;
    impl SelfTest {
        pub fn inject(&mut self, _raw: &mut egui::RawInput) {}
    }
    pub fn running() -> bool {
        false
    }
}

pub mod ui_shots {
    pub struct UiShots;
    impl UiShots {
        pub fn inject(&mut self, _raw: &mut egui::RawInput) {}
    }
}

fn live_source_text(value: &rustudio_net::replicator::PropValue) -> Option<String> {
    use rustudio_net::replicator::PropValue as P;
    match value {
        P::String(s) => Some(s.clone()),
        P::SharedString(b) | P::CachedSharedString { bytes: b, .. } => {
            Some(String::from_utf8_lossy(b).into_owned())
        }
        _ => None,
    }
}

fn format_cloud_save_message(
    vt: rustudio_account::VersionType,
    place_name: &str,
    game_name: &str,
    is_save_as: bool,
    still_editing: Option<&str>,
) -> String {
    let publish = vt == rustudio_account::VersionType::Published;
    if !is_save_as {
        return if publish {
            format!("Published new changes in \"{place_name}\" to Roblox.")
        } else {
            format!("Saved new changes in \"{place_name}\" to Roblox.")
        };
    }
    let same_name = game_name.is_empty() || place_name == game_name;
    match (publish, still_editing, same_name) {
        (true, Some(editing), true) => format!("Published \"{place_name}\" to Roblox, but you are still editing \"{editing}\"."),
        (true, Some(editing), false) => format!("Published \"{place_name}\" to \"{game_name}\" in Roblox, but you are still editing \"{editing}\"."),
        (false, Some(editing), true) => format!("Saved \"{place_name}\" to Roblox, but you are still editing \"{editing}\"."),
        (false, Some(editing), false) => format!("Saved \"{place_name}\" to \"{game_name}\" in Roblox, but you are still editing \"{editing}\"."),
        (true, None, true) => format!("Published \"{place_name}\" to Roblox."),
        (true, None, false) => format!("Published \"{place_name}\" to \"{game_name}\" in Roblox."),
        (false, None, true) => format!("Saved \"{place_name}\" to Roblox."),
        (false, None, false) => format!("Saved \"{place_name}\" to \"{game_name}\" in Roblox."),
    }
}

fn format_cloud_save_failed(vt: rustudio_account::VersionType, place_name: &str) -> String {
    if vt == rustudio_account::VersionType::Published {
        format!("{place_name} publish failed.")
    } else {
        format!("{place_name} save failed.")
    }
}

fn persist_tc_warning_accepted_web() {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item("rustudio_tc_warning_accepted", "1");
    }
}

fn page_is_hidden_web() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_some_and(|d| d.hidden())
}

fn auto_reconnect_backoff(attempt: u8) -> rustudio_core::time::Duration {
    let ms = match attempt {
        0 => 1_000,
        1 => 2_000,
        2 => 4_000,
        3 => 8_000,
        _ => 16_000,
    };
    rustudio_core::time::Duration::from_millis(ms)
}

impl Editor {
    pub fn open_team_create(&mut self, universe: u64, place: u64) {
        self.open_team_create_inner(universe, place, false);
    }

    fn handle_auto_reconnect_failure(&mut self, reason: &str) {
        let Some(rec) = self.cloud.live_reconnect.as_mut() else {
            return;
        };
        rec.in_flight = false;
        self.cloud.join = None;
        self.cloud.open_error = None;
        if rec.attempt < cloud_ui::MAX_AUTO_RECONNECT_ATTEMPTS {
            let delay = auto_reconnect_backoff(rec.attempt);
            rec.next_at = rustudio_core::time::Instant::now() + delay;
            let attempt = rec.attempt;
            log::warn!(
                "Team Create (web) auto-reconnect attempt {attempt}/{} failed ({reason}); retrying in {}ms",
                cloud_ui::MAX_AUTO_RECONNECT_ATTEMPTS,
                delay.as_millis()
            );
        } else {
            self.cloud.live_reconnect = None;
            self.warn(format!(
                "Team Create could not reconnect after {} attempts: {reason}",
                cloud_ui::MAX_AUTO_RECONNECT_ATTEMPTS
            ));
        }
    }

    fn open_team_create_inner(&mut self, universe: u64, place: u64, auto_reconnect: bool) {
        let saved_reconnect = if auto_reconnect {
            self.cloud.live_reconnect.take()
        } else {
            None
        };
        let pending_origin = self
            .cloud
            .live_origin
            .take()
            .filter(|o| o.place_id == place && (o.universe_id == 0 || o.universe_id == universe));
        self.cloud.drop_live();
        self.cloud.live_reconnect = saved_reconnect;
        self.cloud.open_error = None;
        if !auto_reconnect {
            let j = self
                .cloud
                .join
                .get_or_insert_with(|| crate::join_ui::JoinProgress::new(place));
            if j.place != place {
                *j = crate::join_ui::JoinProgress::new(place);
            }
            if j.universe == 0 {
                let name = pending_origin
                    .as_ref()
                    .map(|o| o.name.as_str())
                    .unwrap_or("");
                let exp = pending_origin
                    .as_ref()
                    .map(|o| o.experience.as_str())
                    .unwrap_or("");
                j.found(universe, name, exp);
            }
        }
        match rustudio_net::live::LiveSession::connect(universe, place) {
            Ok(session) => {
                let now = rustudio_core::time::Instant::now();
                let origin = pending_origin;
                self.cloud.live = Some(cloud_ui::LiveView {
                    universe,
                    place,
                    session,
                    model: rustudio_net::model::LiveModel::new(),
                    drafts: crate::live_drafts::DraftStore::for_place(place),
                    document_id: None,
                    origin,
                    owner_user: None,
                    own_player: None,
                    players: std::collections::HashMap::new(),
                    selections: std::collections::HashMap::new(),
                    collaborators: std::collections::HashSet::new(),
                    publish_service: None,
                    save_pending: None,
                    script_service: None,
                    version_control_service: None,
                    remote_cursor_service: None,
                    collaborators_service: None,
                    annotations_service: None,
                    script_configuration_sent: false,
                    next_script_request: 1,
                    script_commits: std::collections::HashMap::new(),
                    live_ot_sessions: std::collections::HashMap::new(),
                    ot_by_session_id: std::collections::HashMap::new(),
                    next_ot_session_id: 1,
                    remote_cursors: std::collections::HashMap::new(),
                    vc_script_editors: std::collections::HashMap::new(),
                    vc_editing_scripts: std::collections::HashSet::new(),
                    last_collab_status: None,
                    last_remote_cursor_sent: std::collections::HashMap::new(),
                    labels: std::collections::HashMap::new(),
                    unsynced: Vec::new(),
                    sync_failed: false,
                    last_camera: None,
                    last_selection: None,
                    last_active: None,
                    last_presence: None,
                    last_activity: now,
                    terrain_lods: std::collections::HashMap::new(),
                    terrain_shared: None,
                    terrain_synced: None,
                    last_terrain_flush: None,
                });
            }
            Err(e) => {
                let msg = e.to_string();
                if auto_reconnect {
                    self.handle_auto_reconnect_failure(&msg);
                } else {
                    if let Some(j) = self.cloud.join.as_mut() {
                        j.fail(msg.clone());
                    }
                    self.cloud.open_error = Some(msg.clone());
                    self.error(format!("Team Create: {msg}"));
                }
            }
        }
    }

    pub fn begin_team_create_join(&mut self, mut o: rustudio_account::CloudOrigin) {
        o.team_create = Some(true);
        o.local_copy = false;
        let j = self
            .cloud
            .join
            .get_or_insert_with(|| crate::join_ui::JoinProgress::new(o.place_id));
        j.found(o.universe_id, &o.name, &o.experience);
        self.info(format!(
            "Team Create is on for {} (universe {}): joining the live session",
            o.experience, o.universe_id
        ));
        self.cloud.live_origin = Some(o.clone());
        self.open_team_create(o.universe_id, o.place_id);
    }

    fn tc_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(origin) = self.cloud.tc_confirm.clone() else {
            return;
        };
        let mut choice: Option<&str> = None;
        egui::Window::new("Team Create Warning")
            .id(egui::Id::new("tc_confirm_modal"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([440.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!("\"{}\" has Team Create enabled.", origin.experience))
                        .strong(),
                );
                ui.add_space(6.0);
                ui.label(
                    "Joining a live Team Create session from Rustudio Web runs RUPP + QUIC v1 + \
                     TLS 1.3 directly in your browser over the local WebSocket-to-UDP relay. \
                     Using an unofficial client may risk account moderation or sync issues \
                     compared to opening a local copy.",
                );
                ui.add_space(8.0);
                ui.checkbox(&mut self.cloud.tc_dont_show_again, "Don't show this warning again");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Open Local Copy (Safe)").clicked() {
                        choice = Some("copy");
                    }
                    if ui
                        .add(egui::Button::new(
                            egui::RichText::new("Join Live Session Anyway")
                                .color(egui::Color32::from_rgb(255, 200, 140)),
                        ))
                        .clicked()
                    {
                        choice = Some("join");
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some("cancel");
                    }
                });
            });
        match choice {
            Some("join") => {
                self.cloud.tc_confirm = None;
                self.cloud.tc_risk_accepted = true;
                if self.cloud.tc_dont_show_again {
                    persist_tc_warning_accepted_web();
                }
                self.begin_team_create_join(origin);
            }
            Some("copy") => {
                self.cloud.tc_confirm = None;
                self.perform_open_cloud(origin.place_id, None, true);
            }
            Some("cancel") => {
                self.cloud.tc_confirm = None;
            }
            _ => {}
        }
    }

    pub fn close_cloud_upload(&mut self) {
        self.cloud.upload_mode = None;
        self.cloud.upload_result = None;
    }

    pub fn reset_cloud_save_dialogs(&mut self) {
        self.close_cloud_upload();
        self.cloud.conflict = None;
        self.cloud.save_error = None;
        self.cloud.confirm_copy_save = None;
        self.cloud.toasts.clear_publishing();
    }

    pub fn open_roblox_destination(&mut self, vt: rustudio_account::VersionType) {
        if let Err(error) = self.check_cloud_submission() {
            self.warn(error.clone());
            self.cloud.save_error = Some(error);
            return;
        }
        self.cloud.upload_mode = Some((self.game.doc.id, vt));
        self.cloud.upload_result = None;
    }

    pub fn cloud_upload_mode(&self) -> Option<rustudio_account::VersionType> {
        self.cloud
            .upload_mode
            .filter(|(doc, _)| *doc == self.game.doc.id)
            .map(|(_, vt)| vt)
    }

    pub fn cloud_upload_pending(&self) -> bool {
        self.cloud.save_pending
            || self.cloud.live.as_ref().is_some_and(|live| {
                live.document_id == Some(self.game.doc.id) && live.save_pending.is_some()
            })
    }

    pub fn cloud_upload_result(&self) -> Option<&Result<Option<u64>, String>> {
        self.cloud_upload_mode()?;
        self.cloud.upload_result.as_ref()
    }

    pub fn submit_cloud_upload(
        &mut self,
        universe: u64,
        place: u64,
        vt: rustudio_account::VersionType,
    ) -> Result<(), String> {
        self.check_cloud_submission()?;
        if self.cloud_upload_mode() != Some(vt) {
            return Err("Reopen the Roblox destination dialog for this document".into());
        }
        if universe == 0 || place == 0 {
            return Err("Universe and place IDs must be positive numbers".into());
        }
        let target = self
            .live_team_create_ids()
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| (o.universe_id, o.place_id)));
        if let Some((linked_universe, linked_place)) = target {
            if place == linked_place {
                if universe != linked_universe {
                    return Err("The selected place belongs to a different universe".into());
                }
                return self.save_linked_cloud(vt, false, true);
            }
        }
        self.start_cloud_save(universe, place, vt, false, true, None);
        Ok(())
    }

    fn check_cloud_submission(&self) -> Result<(), String> {
        if self.game.doc.kind != rustudio_core::doc::DocKind::Place {
            return Err("Open a place (.rbxl) to save or publish to Roblox".into());
        }
        if self.game.play.is_some() {
            return Err("Stop the play session before saving to Roblox".into());
        }
        if self.cloud_upload_pending() {
            return Err("A Place Publish / Save is already in progress".into());
        }
        Ok(())
    }

    pub fn save_cloud(&mut self, vt: rustudio_account::VersionType, overwrite: bool) {
        if let Err(error) = self.save_linked_cloud(vt, overwrite, false) {
            self.warn(error.clone());
            self.cloud.save_error = Some(error);
        }
    }

    fn save_linked_cloud(
        &mut self,
        vt: rustudio_account::VersionType,
        overwrite: bool,
        from_dialog: bool,
    ) -> Result<(), String> {
        self.check_cloud_submission()?;
        if let Some(live) = self
            .cloud
            .live
            .as_mut()
            .filter(|live| live.document_id == Some(self.game.doc.id))
        {
            if live.sync_failed {
                return Err(
                    "Some local edits have not synchronized; retain a local copy and reopen the live place before saving"
                        .into(),
                );
            }
            if live.drafts.has_unsubmitted() {
                return Err(
                    "Commit or discard your script drafts before saving the live place".into(),
                );
            }
            let live_place_name = live
                .origin
                .as_ref()
                .map(|o| o.name.clone())
                .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.clone()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    self.game
                        .doc
                        .title
                        .strip_suffix(" (Live)")
                        .unwrap_or(&self.game.doc.title)
                        .to_string()
                });
            live.save_pending = Some(cloud_ui::LiveSave {
                revision: self.game.doc.place_revision,
                vt,
                from_dialog,
                sent: None,
            });
            if from_dialog {
                self.cloud.upload_result = None;
            }
            if !from_dialog {
                if vt == rustudio_account::VersionType::Published {
                    self.cloud.toasts.show_publishing(&live_place_name);
                } else {
                    self.cloud.toasts.show_saving(&live_place_name);
                }
            }
            self.system(if vt == rustudio_account::VersionType::Published {
                "Sent message to server to publish."
            } else {
                "Saving to Roblox..."
            });
            return Ok(());
        }
        let origin = self
            .game
            .doc
            .cloud
            .clone()
            .ok_or("This place has no Roblox destination")?;
        if origin.team_create == Some(true) && !origin.local_copy {
            return Err(
                "The Team Create session disconnected. Save a local copy to preserve your edits, then reopen the live place."
                    .into(),
            );
        }
        self.start_cloud_save(
            origin.universe_id,
            origin.place_id,
            vt,
            overwrite,
            from_dialog,
            Some(origin),
        );
        Ok(())
    }

    fn start_cloud_save(
        &mut self,
        universe: u64,
        place: u64,
        vt: rustudio_account::VersionType,
        overwrite: bool,
        from_dialog: bool,
        origin: Option<rustudio_account::CloudOrigin>,
    ) {
        if self.refuse_during_play("save to Roblox") {
            return;
        }
        let is_save_as = origin.is_none();
        let relink = is_save_as && self.live_team_create_ids().is_none();
        let source_place_name = self
            .cloud
            .live
            .as_ref()
            .filter(|live| live.document_id == Some(self.game.doc.id))
            .and_then(|live| live.origin.as_ref().map(|o| o.name.clone()))
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.clone()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                self.game
                    .doc
                    .title
                    .strip_suffix(" (Live)")
                    .or_else(|| self.game.doc.title.strip_suffix(" (local copy)"))
                    .unwrap_or(&self.game.doc.title)
                    .to_string()
            });
        let toast_place_name = origin
            .as_ref()
            .map(|o| o.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(source_place_name.as_str())
            .to_string();
        let job = cloud_ui::SaveJob {
            document: self.game.doc.id,
            revision: self.game.doc.place_revision,
            universe,
            place,
            vt,
            from_dialog,
            is_save_as,
            relink,
            source_place_name,
            origin,
        };
        if from_dialog {
            self.cloud.upload_result = None;
        }
        if !from_dialog {
            if vt == rustudio_account::VersionType::Published {
                self.cloud.toasts.show_publishing(&toast_place_name);
            } else {
                self.cloud.toasts.show_saving(&toast_place_name);
            }
        }
        self.system("Saving to Roblox...");
        self.game.sync_camera_to_doc();
        self.cloud
            .start_save(self.game.account.shared_client(), &self.game.doc, job, overwrite);
    }

    fn finish_cloud_save(
        &mut self,
        job: cloud_ui::SaveJob,
        result: Result<rustudio_account::SaveOutcome, String>,
    ) {
        use rustudio_account::{SaveOutcome, VersionType};
        self.cloud.save_pending = false;
        let current = self.game.doc.id == job.document;
        let place_name = job
            .origin
            .as_ref()
            .map(|o| o.name.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!job.is_save_as && !job.source_place_name.is_empty())
                    .then_some(job.source_place_name.as_str())
            })
            .map(str::to_string)
            .unwrap_or_else(|| format!("Place {}", job.place));
        let game_name = job
            .origin
            .as_ref()
            .map(|o| o.experience.as_str())
            .unwrap_or("")
            .to_string();
        match result {
            Ok(SaveOutcome::Saved { version }) => {
                self.cloud.last_saved = Some((version, job.vt));
                let moved = current
                    && job.relink
                    && self.live_team_create_ids().is_none()
                    && job.origin.is_some();
                let still_editing = (job.is_save_as && !moved && !job.source_place_name.is_empty())
                    .then_some(job.source_place_name.as_str());
                self.system(format_cloud_save_message(
                    job.vt,
                    &place_name,
                    &game_name,
                    job.is_save_as,
                    still_editing,
                ));
                if job.vt == VersionType::Published {
                    self.cloud.toasts.show_published(&place_name, job.universe);
                } else {
                    self.cloud.toasts.show_saved(&place_name);
                }
                if current {
                    if job.relink && self.live_team_create_ids().is_none() {
                        if let Some(origin) = job.origin {
                            self.game.doc.title.clone_from(&origin.name);
                            self.game.doc.cloud = Some(origin);
                            self.cloud.status = None;
                            self.game.doc.mark_saved_at(job.revision);
                            self.save_camera_state_now();
                        }
                    } else if let Some(origin) = self.game.doc.cloud.as_mut().filter(|origin| {
                        (origin.universe_id, origin.place_id) == (job.universe, job.place)
                    }) {
                        origin.version = version;
                        self.game.doc.mark_saved_at(job.revision);
                    }
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Ok(Some(version)));
                    }
                }
            }
            Ok(SaveOutcome::Conflict { opened, server }) => {
                self.cloud.toasts.clear_publishing();
                let error = format!(
                    "Roblox has a newer version of place {} (opened {opened}, server {server})",
                    job.place
                );
                self.warn(error.clone());
                if current {
                    self.cloud.conflict = Some(cloud_ui::Conflict {
                        opened,
                        server,
                        vt: job.vt,
                    });
                    self.cloud.conflict_from_dialog = job.from_dialog;
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Err(error));
                    }
                }
            }
            Err(error) => {
                self.cloud.toasts.clear_publishing();
                self.system(format_cloud_save_failed(job.vt, &place_name));
                if job.vt == VersionType::Published {
                    self.error(format!("Error while publishing: {error}"));
                } else {
                    self.error(error.clone());
                }
                if current {
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Err(error));
                    } else {
                        self.cloud.save_error = Some(error);
                    }
                }
            }
        }
    }

    fn fail_live_save(&mut self, live: &mut cloud_ui::LiveView, reason: impl Into<String>) {
        if let Some(save) = live.save_pending.take() {
            let reason = reason.into();
            let place_name = live
                .origin
                .as_ref()
                .map(|o| o.name.as_str())
                .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.as_str()))
                .filter(|s| !s.is_empty())
                .unwrap_or("Place")
                .to_string();
            self.system(format_cloud_save_failed(save.vt, &place_name));
            self.error(reason.clone());
            self.cloud.toasts.clear_publishing();
            if save.from_dialog && self.cloud_upload_mode().is_some() {
                self.cloud.upload_result = Some(Err(reason));
            } else {
                self.cloud.save_error = Some(reason);
            }
        }
    }

    pub fn cloud_poll(&mut self, ctx: &egui::Context) {
        self.cloud.repaint_ctx = Some(ctx.clone());
        while let Ok(msg) = self.cloud.save_rx.try_recv() {
            match msg {
                cloud_ui::CloudSaveMsg::SaveFinished(job, res) => {
                    self.finish_cloud_save(job, res);
                    ctx.request_repaint();
                }
                cloud_ui::CloudSaveMsg::Icon(uid, img) => {
                    let tex = ctx.load_texture(
                        format!("cloud-exp-icon-{uid}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.cloud.icons.insert(uid, tex);
                    ctx.request_repaint();
                }
                cloud_ui::CloudSaveMsg::Log(level, text) => {
                    self.game.push_log(level, text);
                }
            }
        }
        while let Ok(msg) = self.cloud.open_rx.try_recv() {
            match msg {
                cloud_ui::CloudOpenMsg::Opened { origin, bytes } => {
                    self.cloud.open_error = None;
                    self.cloud.join = None;
                    let title = if origin.name.is_empty() {
                        format!("Place {}", origin.place_id)
                    } else {
                        origin.name.clone()
                    };
                    match rustudio_core::doc::Document::from_place_bytes(&bytes, title.clone()) {
                        Ok(mut doc) => {
                            crate::start_page::templates::migrate_lighting(&mut doc);
                            doc.cloud = Some(origin.clone());
                            self.cloud.cache.remember_recent(origin.clone());
                            self.set_document(doc);
                            self.info(format!(
                                "Opened {title} (place {}, v{})",
                                origin.place_id, origin.version
                            ));
                        }
                        Err(e) => {
                            let msg = format!("Couldn't open {title}: {e}");
                            self.cloud.open_error = Some(msg.clone());
                            self.error(msg);
                        }
                    }
                    ctx.request_repaint();
                }
                cloud_ui::CloudOpenMsg::TeamCreateFound(origin) => {
                    self.cloud.open_error = None;
                    if self.cloud.tc_risk_accepted {
                        self.begin_team_create_join(origin);
                    } else {
                        self.cloud.join = None;
                        self.cloud.tc_confirm = Some(origin);
                    }
                    ctx.request_repaint();
                }
                cloud_ui::CloudOpenMsg::Failed(e) => {
                    if let Some(j) = self.cloud.join.as_mut() {
                        j.fail(e.clone());
                    }
                    self.cloud.open_error = Some(e.clone());
                    self.error(format!("Open from Roblox failed: {e}"));
                    ctx.request_repaint();
                }
                cloud_ui::CloudOpenMsg::Done => {
                    self.cloud.open_jobs = self.cloud.open_jobs.saturating_sub(1);
                    ctx.request_repaint();
                }
            }
        }
        self.poll_live_web(ctx);
    }

    pub(crate) fn mcp_flush_live_edits(&mut self) {
        let Some(mut live) = self.cloud.live.take() else { return };
        if live.document_id == Some(self.game.doc.id) {
            self.flush_live_marks_web(&mut live);
        }
        self.cloud.live = Some(live);
    }

    fn flush_live_marks_web(&mut self, live: &mut cloud_ui::LiveView) {
        match self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate) {
            rustudio_core::doc::Marks::All => {
                live.sync_failed = true;
                live.unsynced.push("a burst of edits too large for the change journal".into());
                self.error("Team Create: too many edits at once for the change journal");
            }
            rustudio_core::doc::Marks::Some(marks) if !marks.is_empty() => {
                let collab_editing = self.live_collab_editing_enabled();
                crate::live_sync::renew_shared_script_guids(
                    &mut self.game.doc,
                    &live.model,
                    &marks,
                );
                let plan = crate::live_sync::plan(&self.game.doc, &mut live.model, &marks, &mut || {
                    live.session.allocate_id().map_err(|e| e.to_string())
                });
                for (_, msg) in plan.unsynced {
                    live.sync_failed = true;
                    self.error(format!("Team Create: {msg}"));
                    live.unsynced.push(msg);
                }
                for (_, msg) in plan.skipped {
                    self.warn(format!("Team Create: {msg}"));
                    live.unsynced.push(msg);
                }
                for op in plan.ops {
                    match op {
                        crate::live_sync::LiveOp::Create {
                            reference,
                            id,
                            class,
                            parent,
                            props,
                        } => {
                            if matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                                let source = props
                                    .iter()
                                    .find_map(|(k, v)| (k == "Source").then(|| live_source_text(v)).flatten())
                                    .or_else(|| {
                                        self.game.doc.prop(reference, "Source").and_then(|v| match v {
                                            Variant::String(s) => Some(s),
                                            _ => None,
                                        })
                                    })
                                    .unwrap_or_default();
                                let guid = self.game.doc.prop(reference, "ScriptGuid").and_then(|v| {
                                    if let Variant::String(g) = v { Some(g) } else { None }
                                });
                                if let Err(err) = live.drafts.register(id, guid.as_deref(), source) {
                                    self.warn(err);
                                }
                            }
                            live.labels
                                .insert(id, crate::live_sync::path(&self.game.doc, reference));
                            if let Err(e) = live.session.send_create(id, class, parent, props) {
                                live.sync_failed = true;
                                self.error(format!("Team Create: {e}"));
                            }
                        }
                        crate::live_sync::LiveOp::Reparent { reference, id, parent } => {
                            live.labels
                                .insert(id, crate::live_sync::path(&self.game.doc, reference));
                            if let Err(e) = live.session.send_reparent(id, parent) {
                                live.sync_failed = true;
                                self.error(format!("Team Create: {e}"));
                            }
                        }
                        crate::live_sync::LiveOp::Property {
                            reference,
                            id,
                            class,
                            name,
                            value,
                        } => {
                            live.labels
                                .insert(id, crate::live_sync::path(&self.game.doc, reference));
                            if let Err(e) = live.session.send_property(id, class, name, value) {
                                live.sync_failed = true;
                                self.error(format!("Team Create: {e}"));
                            }
                        }
                        crate::live_sync::LiveOp::Source { id, text } => {
                            let reference = live.model.reference(id);
                            if collab_editing {
                                if let Err(e) = live.drafts.edit(id, text) {
                                    self.warn(format!("Team Create draft: {e}"));
                                } else if let Some(guid) = reference
                                    .and_then(|r| self.game.doc.prop(r, "ScriptGuid"))
                                    .and_then(|v| match v {
                                        Variant::String(g) if !g.is_empty() => Some(g),
                                        _ => None,
                                    })
                                {
                                    if live.vc_editing_scripts.insert(guid.clone()) {
                                        if let Some(vc) = live.version_control_service {
                                            let _ = live.session.send_event(
                                                vc,
                                                "VersionControlService".into(),
                                                "ScriptStartEdit".into(),
                                                rustudio_net::scripts::version_control_start_edit(&guid),
                                            );
                                        }
                                    }
                                }
                                continue;
                            }
                            // Live Scripting mode (Roblox Studio default): sync edits directly to the server.
                            let mut synced_via_ot = false;
                            if let (Some(r), Some(service)) = (reference, live.script_service) {
                                if let Some(client) = live.live_ot_sessions.get_mut(&r) {
                                    if client.opened {
                                        if let Some(jupiter_op) = client.local_edit(&text) {
                                            let args = rustudio_net::scripts::send_operation(
                                                i64::from(client.session_id),
                                                jupiter_op.to_json(),
                                            );
                                            if let Err(error) = live.session.send_event(
                                                service,
                                                "LiveScriptingService".into(),
                                                "SendOperation".into(),
                                                args,
                                            ) {
                                                self.warn(format!("Live Scripting: failed to send edit: {error}"));
                                            } else {
                                                live.drafts.receive(id, text.clone());
                                                synced_via_ot = true;
                                            }
                                        } else {
                                            synced_via_ot = true;
                                        }
                                    }
                                }
                            }
                            if !synced_via_ot {
                                let inst_meta = reference
                                    .and_then(|r| self.game.doc.dom.get_by_ref(r))
                                    .map(|i| {
                                        let guid = match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                                            Some(Variant::String(g)) if !g.is_empty() => Some(g.clone()),
                                            _ => None,
                                        };
                                        (i.class.to_string(), guid)
                                    });
                                if let (Some(service), Some((_, Some(guid))), Some(base)) = (
                                    live.script_service,
                                    inst_meta.as_ref(),
                                    live.drafts.source(id).map(str::to_string),
                                ) {
                                    if Self::ensure_live_scripting_config_sent(live).is_ok() {
                                        let request = live.next_script_request;
                                        live.next_script_request = live.next_script_request.saturating_add(1);
                                        let args = rustudio_net::scripts::replace(
                                            request as i64,
                                            guid,
                                            &base,
                                            &text,
                                        );
                                        match live.session.send_event(
                                            service,
                                            "LiveScriptingService".into(),
                                            "SendAtomicOperation".into(),
                                            args,
                                        ) {
                                            Ok(()) => {
                                                live.script_commits.insert(
                                                    request,
                                                    (
                                                        id,
                                                        rustudio_core::time::Instant::now(),
                                                        text.clone(),
                                                        true,
                                                    ),
                                                );
                                                live.drafts.receive(id, text);
                                            }
                                            Err(error) => {
                                                self.warn(format!("Live Scripting: atomic update failed: {error}"));
                                            }
                                        }
                                    }
                                } else if let Some((class, _)) = inst_meta {
                                    if let Err(error) = live.session.send_property(
                                        id,
                                        class,
                                        "Source".into(),
                                        rustudio_net::replicator::PropValue::String(text.clone()),
                                    ) {
                                        self.warn(format!("Live Scripting: source property update failed: {error}"));
                                    } else {
                                        live.drafts.receive(id, text);
                                    }
                                }
                            }
                        }
                        crate::live_sync::LiveOp::Delete { reference, id } => {
                            live.labels
                                .insert(id, crate::live_sync::path(&self.game.doc, reference));
                            if let Err(e) = live.session.send_delete(id) {
                                live.sync_failed = true;
                                self.error(format!("Team Create: {e}"));
                            }
                        }
                        crate::live_sync::LiveOp::Terrain { reference, id } => {
                            let after = match self.game.doc.prop(reference, "SmoothGrid") {
                                Some(rbx_types::Variant::BinaryString(bytes)) => {
                                    rustudio_core::terrain::Voxels::decode(bytes.as_ref())
                                }
                                None => Ok(rustudio_core::terrain::Voxels::empty()),
                                _ => Err("SmoothGrid is not a BinaryString".into()),
                            };
                            match after {
                                Ok(after) => {
                                    let before = live
                                        .terrain_synced
                                        .clone()
                                        .or_else(|| live.terrain_shared.as_ref().map(|s| s.snapshot().0))
                                        .unwrap_or_else(rustudio_core::terrain::Voxels::empty);
                                    let chunks = crate::live_sync::diff_terrain_chunks(&before, &after);
                                    if chunks.is_empty() {
                                        live.terrain_synced = Some(after);
                                    } else {
                                        for chunk in &chunks {
                                            live.terrain_lods.insert(chunk.origin, chunk.lod);
                                        }
                                        live.terrain_synced = Some(after);
                                        for batch in chunks.chunks(64) {
                                            if let Err(e) = live.session.send_terrain(id, batch.to_vec()) {
                                                live.sync_failed = true;
                                                self.error(format!("Team Create: {e}"));
                                                break;
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    live.sync_failed = true;
                                    self.warn(format!("Team Create: terrain decode failed: {e}"));
                                }
                            }
                        }
                    }
                }
            }
            rustudio_core::doc::Marks::Some(_) => {}
        }
    }

    fn poll_live_web(&mut self, ctx: &egui::Context) {
        self.game.extra_adorn.clear();
        self.game.extra_highlights.clear();
        // The editor's own 3D overlays for this frame (attachments, bones,
        // welds, constraints; Team Create cameras add theirs below).
        if !self.game.is_playing() && !self.clean_view {
            self.collect_attachment_gizmos();
        } else {
            self.adorn_picks.clear();
        }
        self.cloud.collaborator_labels.clear();
        let Some(mut live) = self.cloud.live.take() else {
            self.poll_live_reconnect_web(ctx);
            return;
        };
        if let Some(live_doc) = live.document_id {
            if live_doc != self.game.doc.id {
                // Play shows its own document and keeps the live one aside: keep
                // the Team Create session alive (server changes wait in its queue
                // and apply when Play stops).
                if self.game.play_saved_doc().is_some_and(|d| d.id == live_doc) {
                    self.cloud.live = Some(live);
                    return;
                }
                return;
            }
        } else if let Some(rec) = &self.cloud.live_reconnect {
            // An auto-reconnect is in flight for `rec.doc_id`.
            if self.game.is_playing() {
                if self.game.play_saved_doc().is_some_and(|d| d.id == rec.doc_id) {
                    self.cloud.live = Some(live);
                    return;
                }
                self.cloud.live_reconnect = None;
                return;
            }
            if self.game.doc.id != rec.doc_id {
                self.cloud.live_reconnect = None;
                return;
            }
            if self.game.doc.place_revision != rec.disconnect_revision {
                self.cloud.live_reconnect = None;
                self.warn("Team Create auto-reconnect cancelled to preserve your local edits.");
                return;
            }
        } else if self.game.is_playing() {
            self.cloud.live = Some(live);
            return;
        }

        // 1. Plan and transmit local edits from the change journal.
        if live.document_id == Some(self.game.doc.id) {
            if let Some((lo, hi)) = self.terrain_ed.live_dirty_box {
                if live
                    .last_terrain_flush
                    .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(50))
                {
                    if let (Some(terrain_ref), Some((after, _, _))) =
                        (self.terrain_ref(), self.game.terrain_brushed.as_ref())
                    {
                        if let Some(id) = live.model.server_id(terrain_ref) {
                            self.terrain_ed.live_dirty_box = None;
                            live.last_terrain_flush = Some(rustudio_core::time::Instant::now());
                            let before = live.terrain_synced.get_or_insert_with(|| {
                                live.terrain_shared
                                    .as_ref()
                                    .map(|s| s.snapshot().0)
                                    .unwrap_or_else(|| match self.game.doc.prop(terrain_ref, "SmoothGrid") {
                                        Some(rbx_types::Variant::BinaryString(b)) => {
                                            rustudio_core::terrain::Voxels::decode(b.as_ref())
                                                .unwrap_or_else(|_| rustudio_core::terrain::Voxels::empty())
                                        }
                                        _ => rustudio_core::terrain::Voxels::empty(),
                                    })
                            });
                            let chunks = crate::live_sync::diff_terrain_chunks_in_box(before, after, lo, hi);
                            if !chunks.is_empty() {
                                for chunk in &chunks {
                                    live.terrain_lods.insert(chunk.origin, chunk.lod);
                                }
                                let k_lo = lo.map(|c| c >> 5);
                                let k_hi = hi.map(|c| c >> 5);
                                for kz in k_lo[2]..=k_hi[2] {
                                    for ky in k_lo[1]..=k_hi[1] {
                                        for kx in k_lo[0]..=k_hi[0] {
                                            before.copy_chunk_from(after, [kx, ky, kz]);
                                        }
                                    }
                                }
                                for batch in chunks.chunks(64) {
                                    if let Err(e) = live.session.send_terrain(id, batch.to_vec()) {
                                        live.sync_failed = true;
                                        self.error(format!("Team Create: {e}"));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            self.flush_live_marks_web(&mut live);
        }
        if live.sync_failed {
            self.fail_live_save(
                &mut live,
                "Save blocked because some local edits have not synchronized; retain a local copy and reopen the live place",
            );
        }
        if let Some(save) = live.save_pending.as_mut() {
            if save.sent.is_none() {
                if let Some(service) = live.publish_service {
                    use rustudio_net::replicator::PropValue as P;
                    let options = P::Dictionary(vec![
                        (
                            "publish".into(),
                            P::Bool(save.vt == rustudio_account::VersionType::Published),
                        ),
                        ("upload_to_edge".into(), P::Bool(false)),
                    ]);
                    match live.session.send_event(
                        service,
                        "TeamCreatePublishService".into(),
                        "TeamCreatePlaceUploadRequest".into(),
                        vec![options],
                    ) {
                        Ok(()) => save.sent = Some(rustudio_core::time::Instant::now()),
                        Err(error) => self.fail_live_save(&mut live, error.to_string()),
                    }
                } else {
                    self.fail_live_save(&mut live, "The live server does not expose saving yet");
                }
            } else if save
                .sent
                .is_some_and(|at| at.elapsed() > rustudio_core::time::Duration::from_secs(120))
            {
                self.fail_live_save(
                    &mut live,
                    "The Team Create server has not confirmed the save; check Version History before retrying",
                );
            }
        }

        // 2. Drain incoming live events from the WebSocket/QUIC worker.
        let mut keep = true;
        let mut changed = false;
        let mut live_rebuild = false;
        let mut live_marks: Vec<rustudio_core::doc::Mark> = Vec::new();
        let was_dirty = self.game.doc.dirty();
        let joining = live.document_id.is_none();

        let poll_started = rustudio_core::time::Instant::now();
        let mut drained_batches = 0usize;
        while let Ok(event) = live.session.events.try_recv() {
            use rustudio_net::live::LiveEvent;
            match event {
                LiveEvent::Stage(s) => {
                    if let Some(j) = self.cloud.join.as_mut() {
                        j.stage(s);
                    }
                }
                LiveEvent::Waiting(attempt, msg) => {
                    if let Some(j) = self.cloud.join.as_mut() {
                        j.waiting(attempt, msg);
                    }
                }
                LiveEvent::InitialProgress { .. } | LiveEvent::InitialModel(_) => {}
                LiveEvent::Identity(user) => {
                    live.owner_user = Some(user);
                    if live.document_id.is_some() {
                        Self::sync_live_peers_from_dom(&self.game.doc.dom, &mut live);
                    }
                    if live.last_collab_status.is_none() && live.collaborators_service.is_some() {
                        Self::send_collab_status(&mut live, 1);
                    }
                }
                LiveEvent::Batch(ops) => {
                    if live.document_id.is_some() {
                        std::mem::swap(live.model.dom_mut(), &mut self.game.doc.dom);
                    }
                    let mut terrain_packets: Vec<(u64, Vec<rustudio_net::replicator::TerrainChunk>)> = Vec::new();
                    for op in ops {
                        if let rustudio_net::replicator::RepOp::Terrain { id, chunks } = op {
                            terrain_packets.push((id, chunks));
                            continue;
                        }
                        if let rustudio_net::replicator::RepOp::Event { id, name, args } = &op {
                            if name == "Player.CloudEditSelectionChanged" {
                                let refs = args
                                    .first()
                                    .and_then(|v| match v {
                                        rustudio_net::replicator::PropValue::Array(a) => Some(
                                            a.iter()
                                                .filter_map(|x| match x {
                                                    rustudio_net::replicator::PropValue::Ref(Some(r)) => Some(*r),
                                                    _ => None,
                                                })
                                                .collect::<Vec<_>>(),
                                        ),
                                        _ => None,
                                    })
                                    .unwrap_or_default();
                                log::info!(
                                    "Team Create (web) peer selection: player={id:#x} count={}",
                                    refs.len()
                                );
                                live.selections.insert(*id, refs);
                            }
                            if Some(*id) == live.script_service
                                && name == "LiveScriptingService.SendAtomicUpdateResponse"
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if let [P::Int(request) | P::Int64(request), P::Enum(status)] =
                                    args.as_slice()
                                {
                                    let req_id = *request as u64;
                                    if let Some((script, _, text, is_live_auto)) =
                                        live.script_commits.remove(&req_id)
                                    {
                                        match (status, is_live_auto) {
                                            (0, true) => {
                                                live.drafts.confirmed(script, text);
                                            }
                                            (0, false) => {
                                                live.drafts.confirmed(script, text);
                                                self.info("Script draft committed by the Team Create server");
                                            }
                                            (2, true) => {
                                                self.warn("Live Scripting: script changed concurrently on the server");
                                            }
                                            (2, false) => {
                                                live.drafts.rejected(script);
                                                self.warn("The script changed on the server; your draft was retained for comparison");
                                            }
                                            (_, true) => {
                                                self.warn("Live Scripting: server rejected script update");
                                            }
                                            (_, false) => {
                                                self.error("The server rejected the script commit; your draft was retained");
                                            }
                                        }
                                    }
                                }
                            }
                            if Some(*id) == live.script_service
                                && name == "LiveScriptingService.OpenedWithSource"
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if let [P::Int(sid) | P::Int64(sid), P::String(source)] =
                                    args.as_slice()
                                {
                                    if let Some(&script_ref) =
                                        live.ot_by_session_id.get(&(*sid as i32))
                                    {
                                        if let Some(client) =
                                            live.live_ot_sessions.get_mut(&script_ref)
                                        {
                                            client.on_opened(source.clone());
                                        }
                                        if let Some(server_id) = live.model.server_id(script_ref) {
                                            live.drafts.receive(server_id, source.clone());
                                        }
                                        if let Some(inst) =
                                            live.model.dom_mut().get_by_ref_mut(script_ref)
                                        {
                                            inst.properties.insert(
                                                rbx_dom_weak::ustr("Source"),
                                                Variant::String(source.clone()),
                                            );
                                        }
                                        if let Some(buf) = self.scripts.bufs.get_mut(&script_ref) {
                                            buf.text = source.clone();
                                        }
                                        live_marks.push(rustudio_core::doc::Mark::Prop(
                                            script_ref,
                                            rbx_dom_weak::ustr("Source"),
                                        ));
                                    }
                                }
                            }
                            if Some(*id) == live.script_service
                                && name == "LiveScriptingService.SendOperation"
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if let [P::Int(sid) | P::Int64(sid), P::String(op_json)] =
                                    args.as_slice()
                                {
                                    if let Ok(remote_op) =
                                        rustudio_net::jupiter::JupiterOp::from_json(op_json)
                                    {
                                        if let Some(&script_ref) =
                                            live.ot_by_session_id.get(&(*sid as i32))
                                        {
                                            if let Some(client) =
                                                live.live_ot_sessions.get_mut(&script_ref)
                                            {
                                                let (new_text, transformed_atoms) =
                                                    client.receive_remote(&remote_op);
                                                if let Some(server_id) =
                                                    live.model.server_id(script_ref)
                                                {
                                                    live.drafts
                                                        .receive(server_id, new_text.clone());
                                                }
                                                if let Some(inst) =
                                                    live.model.dom_mut().get_by_ref_mut(script_ref)
                                                {
                                                    inst.properties.insert(
                                                        rbx_dom_weak::ustr("Source"),
                                                        Variant::String(new_text.clone()),
                                                    );
                                                }
                                                if let Some(buf) =
                                                    self.scripts.bufs.get_mut(&script_ref)
                                                {
                                                    buf.text = new_text.clone();
                                                }
                                                let ed_id =
                                                    egui::Id::new(("script_text", script_ref));
                                                if let Some(mut st) =
                                                    egui::TextEdit::load_state(ctx, ed_id)
                                                {
                                                    if let Some(cr) = st.cursor.char_range() {
                                                        let max_ch = new_text.chars().count();
                                                        let p = rustudio_net::jupiter::transform_char_offset(
                                                            cr.primary.index.0,
                                                            &transformed_atoms,
                                                        )
                                                        .min(max_ch);
                                                        let s = rustudio_net::jupiter::transform_char_offset(
                                                            cr.secondary.index.0,
                                                            &transformed_atoms,
                                                        )
                                                        .min(max_ch);
                                                        st.cursor.set_char_range(Some(
                                                            egui::text::CCursorRange::two(
                                                                egui::text::CCursor::new(s),
                                                                egui::text::CCursor::new(p),
                                                            ),
                                                        ));
                                                        st.store(ctx, ed_id);
                                                    }
                                                }
                                                live_marks.push(rustudio_core::doc::Mark::Prop(
                                                    script_ref,
                                                    rbx_dom_weak::ustr("Source"),
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                            if Some(*id) == live.script_service
                                && (name == "LiveScriptingService.KickFromEdit"
                                    || name == "LiveScriptingService.FailedToOpen")
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if let Some(P::Int(sid) | P::Int64(sid)) = args.first() {
                                    if let Some(script_ref) =
                                        live.ot_by_session_id.remove(&(*sid as i32))
                                    {
                                        live.live_ot_sessions.remove(&script_ref);
                                        live.remote_cursors.remove(&script_ref);
                                    }
                                }
                                if let Some(P::String(msg)) = args.get(1) {
                                    if !msg.is_empty() {
                                        self.warn(format!("Live Scripting: {msg}"));
                                    }
                                }
                            }
                            if Some(*id) == live.script_service
                                && name == "LiveScriptingService.BroadcastMessage"
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if let Some(P::String(msg)) = args.first() {
                                    match args.get(1) {
                                        Some(P::Enum(1)) => {
                                            self.warn(format!("Team Create: {msg}"))
                                        }
                                        Some(P::Enum(2)) => {
                                            self.error(format!("Team Create: {msg}"))
                                        }
                                        _ => self.info(format!("Team Create: {msg}")),
                                    }
                                }
                            }
                            if Some(*id) == live.remote_cursor_service
                                && (name == "RemoteCursorService.BroadcastRemoteCursorPositions"
                                    || name == "RemoteCursorService.BroadcastRemoteCursorPositionsWithConnectionId")
                            {
                                use rustudio_net::replicator::PropValue as P;
                                let (target_ref, json_opt): (Option<Ref>, Option<&str>) =
                                    match args.as_slice() {
                                        [P::String(guid), P::String(json)] => {
                                            let r = live
                                                .live_ot_sessions
                                                .iter()
                                                .find(|(_, c)| c.script_guid == *guid)
                                                .map(|(&r, _)| r)
                                                .or_else(|| {
                                                    live.model.dom_mut().descendants().find_map(
                                                        |i| {
                                                            matches!(
                                                                i.properties.get(
                                                                    &rbx_dom_weak::ustr("ScriptGuid")
                                                                ),
                                                                Some(Variant::String(g)) if g == guid
                                                            )
                                                            .then_some(i.referent())
                                                        },
                                                    )
                                                });
                                            (r, Some(json.as_str()))
                                        }
                                        [P::Int(cid) | P::Int64(cid), P::String(json)] => (
                                            live.ot_by_session_id.get(&(*cid as i32)).copied(),
                                            Some(json.as_str()),
                                        ),
                                        [P::Ref(Some(script_sid)), P::String(json)] => (
                                            live.model.reference(*script_sid),
                                            Some(json.as_str()),
                                        ),
                                        _ => (None, None),
                                    };
                                if let (Some(script_ref), Some(json)) = (target_ref, json_opt) {
                                    let incoming =
                                        rustudio_net::jupiter::decode_remote_cursors(json);
                                    let slot = live.remote_cursors.entry(script_ref).or_default();
                                    for uc in incoming {
                                        slot.retain(|existing| {
                                            existing.owner_user_id != uc.owner_user_id
                                        });
                                        if !uc.cursors.is_empty() {
                                            slot.push(uc);
                                        }
                                    }
                                }
                            }
                            if Some(*id) == live.version_control_service
                                && (name == "VersionControlService.ScriptEditorAdded"
                                    || name == "VersionControlService.ScriptEditorRemoved")
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if let Some(P::String(guid)) = args.first() {
                                    let editor_uid = match args.get(1) {
                                        Some(P::Int(u) | P::Int64(u)) if *u > 0 => Some(*u as u64),
                                        Some(P::Ref(Some(pid))) => live.players.get(pid).copied().filter(|&u| u > 0),
                                        _ => None,
                                    };
                                    if let Some(uid) = editor_uid {
                                        if name.ends_with("Added") {
                                            live.vc_script_editors
                                                .entry(guid.clone())
                                                .or_default()
                                                .insert(uid);
                                        } else if let Some(set) =
                                            live.vc_script_editors.get_mut(guid)
                                        {
                                            set.remove(&uid);
                                        }
                                    }
                                }
                            }
                            if Some(*id) == live.publish_service
                                && name == "TeamCreatePublishService.TeamCreatePlaceUploadResponse"
                            {
                                use rustudio_net::replicator::PropValue as P;
                                if !matches!(args.first(), Some(P::Bool(true))) {
                                    self.fail_live_save(
                                        &mut live,
                                        "The Team Create server could not save the place",
                                    );
                                } else if let Some(save) = live.save_pending.take() {
                                    let version = match args.get(1) {
                                        Some(P::Dictionary(metadata)) => metadata.iter().find_map(
                                            |(key, value)| match (key.as_str(), value) {
                                                ("version_number", P::Int(v) | P::Int64(v))
                                                    if *v > 0 =>
                                                {
                                                    Some(*v as u64)
                                                }
                                                _ => None,
                                            },
                                        ),
                                        _ => None,
                                    };
                                    if let Some(version) = version {
                                        if let Some(origin) = self.game.doc.cloud.as_mut() {
                                            origin.version = version;
                                        }
                                        self.cloud.last_saved = Some((version, save.vt));
                                    }
                                    self.game.doc.mark_saved_at(save.revision);
                                    let place_name = live
                                        .origin
                                        .as_ref()
                                        .map(|o| o.name.as_str())
                                        .or_else(|| {
                                            self.game.doc.cloud.as_ref().map(|o| o.name.as_str())
                                        })
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or_else(|| {
                                            let t = self
                                                .game
                                                .doc
                                                .title
                                                .strip_suffix(" (Live)")
                                                .unwrap_or(&self.game.doc.title);
                                            if t.is_empty() { "Place" } else { t }
                                        })
                                        .to_string();
                                    self.system(format_cloud_save_message(
                                        save.vt,
                                        &place_name,
                                        "",
                                        false,
                                        None,
                                    ));
                                    if save.vt == rustudio_account::VersionType::Published {
                                        let universe_id = live
                                            .origin
                                            .as_ref()
                                            .map(|o| o.universe_id)
                                            .or_else(|| {
                                                self.game
                                                    .doc
                                                    .cloud
                                                    .as_ref()
                                                    .map(|o| o.universe_id)
                                            })
                                            .unwrap_or(live.universe);
                                        self.cloud.toasts.show_published(&place_name, universe_id);
                                        if let (Some(universe_id), Some(av)) = (
                                            (universe_id > 0).then_some(universe_id),
                                            self.game.doc.explicit_avatar_type(),
                                        ) {
                                            let factory = self
                                                .cloud
                                                .factory(self.game.account.shared_client());
                                            let tx = self.cloud.save_tx.clone();
                                            wasm_bindgen_futures::spawn_local(async move {
                                                if let Some(api) = factory() {
                                                    if let Err(err) = api
                                                        .set_universe_avatar_type_async(
                                                            universe_id,
                                                            av,
                                                        )
                                                        .await
                                                    {
                                                        let _ = tx.send(cloud_ui::CloudSaveMsg::Log(
                                                            rustudio_core::log::Level::Warn,
                                                            format!("Place published, but could not update experience Avatar Type: {err}"),
                                                        ));
                                                    }
                                                }
                                            });
                                        }
                                    } else {
                                        self.cloud.toasts.show_saved(&place_name);
                                    }
                                    if save.from_dialog && self.cloud_upload_mode().is_some() {
                                        self.cloud.upload_result = Some(Ok(version));
                                    }
                                }
                            }
                        }
                        if let rustudio_net::replicator::RepOp::ChangeProperty { id, name, value } = &op {
                            if name == "UserId" {
                                if let rustudio_net::replicator::PropValue::Int(u)
                                | rustudio_net::replicator::PropValue::Int64(u) = value
                                {
                                    let is_player = live
                                        .model
                                        .reference(*id)
                                        .and_then(|r| live.model.dom_mut().get_by_ref(r))
                                        .is_some_and(|i| i.class.as_str() == "Player");
                                    if is_player {
                                        let user = if *u > 0 { *u as u64 } else { 0 };
                                        live.players.insert(*id, user);
                                        if user > 0
                                            && Some(user) == live.owner_user
                                            && live.own_player.is_none_or(|prev| *id > prev)
                                        {
                                            live.own_player = Some(*id);
                                            live.last_camera = None;
                                            live.last_selection = None;
                                            live.last_active = None;
                                            live.last_presence = None;
                                        }
                                    }
                                }
                            }
                        }
                        if let rustudio_net::replicator::RepOp::NewInstance {
                            id,
                            class,
                            props,
                            ..
                        } = &op
                        {
                            if class == "Player" {
                                let user = props
                                    .iter()
                                    .find_map(|(k, v)| {
                                        if k == "UserId" {
                                            match v {
                                                rustudio_net::replicator::PropValue::Int(u)
                                                | rustudio_net::replicator::PropValue::Int64(u)
                                                    if *u > 0 =>
                                                {
                                                    Some(*u as u64)
                                                }
                                                _ => None,
                                            }
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or(0);
                                live.players.insert(*id, user);
                                if user > 0
                                    && Some(user) == live.owner_user
                                    && live.own_player.is_none_or(|prev| *id > prev)
                                {
                                    live.own_player = Some(*id);
                                    live.last_camera = None;
                                    live.last_selection = None;
                                    live.last_active = None;
                                    live.last_presence = None;
                                }
                            }
                        }
                        let source_id = match &op {
                            rustudio_net::replicator::RepOp::NewInstance { id, class, props, .. } => {
                                let source = props
                                    .iter()
                                    .find_map(|(k, v)| (k == "Source").then(|| live_source_text(v)).flatten());
                                let is_script = matches!(
                                    class.as_str(),
                                    "Script" | "LocalScript" | "ModuleScript"
                                );
                                if source.is_some() || is_script {
                                    let guid = props.iter().find_map(|(k, v)| {
                                        if k == "ScriptGuid" {
                                            if let rustudio_net::replicator::PropValue::String(g) = v {
                                                Some(g.as_str())
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    });
                                    if let Err(err) = live.drafts.register(*id, guid, source.unwrap_or_default()) {
                                        self.warn(err);
                                    }
                                    Some(*id)
                                } else {
                                    None
                                }
                            }
                            rustudio_net::replicator::RepOp::ChangeProperty { id, name, value }
                                if name == "Source" =>
                            {
                                let ot_active = live
                                    .model
                                    .reference(*id)
                                    .and_then(|r| live.live_ot_sessions.get(&r))
                                    .is_some_and(|c| c.opened);
                                let auto_commit_in_flight = live
                                    .script_commits
                                    .values()
                                    .any(|(sid, _, _, _)| *sid == *id);
                                if !ot_active && !auto_commit_in_flight {
                                    if let Some(source) = live_source_text(value) {
                                        live.drafts.receive(*id, source);
                                    }
                                }
                                Some(*id)
                            }
                            _ => None,
                        };
                        let collaborator = match &op {
                            rustudio_net::replicator::RepOp::NewInstance { id, class, .. }
                                if class == "Collaborator" =>
                            {
                                Some(*id)
                            }
                            _ => None,
                        };
                        use rustudio_net::replicator::RepOp as Op;
                        let touched = match &op {
                            Op::NewInstance { id, .. } | Op::Reparent { id, .. } => Some((*id, None)),
                            Op::ChangeProperty { id, name, .. } => Some((*id, Some(name.clone()))),
                            Op::ChangeAttribute { id, .. } => Some((*id, Some("Attributes".to_string()))),
                            Op::DeleteInstance { .. } | Op::JoinDataBegin | Op::Services(_) => {
                                live_rebuild = true;
                                None
                            }
                            _ => None,
                        };
                        live.model.apply(op);
                        for r in live.model.take_resolved() {
                            live_marks.push(rustudio_core::doc::Mark::Prop(
                                r,
                                rbx_dom_weak::ustr("SolidMeshHolder"),
                            ));
                        }
                        if let Some((id, prop)) = touched {
                            if let Some(r) = live
                                .model
                                .reference(id)
                                .filter(|r| live.model.dom_mut().get_by_ref(*r).is_some())
                            {
                                live_marks.push(match prop {
                                    Some(name) => {
                                        rustudio_core::doc::Mark::Prop(r, rbx_dom_weak::ustr(&name))
                                    }
                                    None => rustudio_core::doc::Mark::Tree(r),
                                });
                            }
                        }
                        if let Some(id) = source_id {
                            if let Some(reference) = live.model.reference(id) {
                                // Never let a stale replicated `ChangeProperty("Source")`
                                // echo roll back an uncommitted draft, an active Jupiter OT
                                // live-scripting session, or an in-flight atomic update.
                                let keep_text = if let Some(draft) =
                                    live.drafts.get(id).filter(|d| !d.submitted)
                                {
                                    Some(draft.text.clone())
                                } else if let Some(client) =
                                    live.live_ot_sessions.get(&reference).filter(|c| c.opened)
                                {
                                    Some(client.text.clone())
                                } else {
                                    live.script_commits
                                        .iter()
                                        .filter(|(_, (sid, _, _, _))| *sid == id)
                                        .max_by_key(|(req, _)| *req)
                                        .map(|(_, (_, _, text, _))| text.clone())
                                };
                                if let Some(text) = keep_text {
                                    if let Some(inst) = live.model.dom_mut().get_by_ref_mut(reference)
                                    {
                                        inst.properties
                                            .insert("Source".into(), Variant::String(text));
                                    }
                                }
                            }
                        }
                        if let Some(reference) = collaborator.and_then(|id| live.model.reference(id)) {
                            live.collaborators.insert(reference);
                        }
                    }
                    if !terrain_packets.is_empty() {
                        let mut packets = terrain_packets.into_iter();
                        if let Some((id, first)) = packets.next() {
                            let reference = live.model.reference(id);
                            if let Some(inst) = reference
                                .and_then(|r| live.model.dom_mut().get_by_ref_mut(r))
                                .filter(|i| i.class.as_str() == "Terrain")
                            {
                                let chunks = first.into_iter().chain(
                                    packets
                                        .filter(|(target, _)| *target == id)
                                        .flat_map(|(_, chunks)| chunks),
                                );
                                let applied = crate::live_sync::write_live_terrain(
                                    inst,
                                    &mut live.terrain_lods,
                                    &mut live.terrain_shared,
                                    chunks,
                                );
                                if applied != 0 {
                                    if let Some(shared) = live.terrain_shared.as_ref() {
                                        live.terrain_synced = Some(shared.snapshot().0);
                                    }
                                    if let Some(r) = reference.filter(|_| live.document_id.is_some()) {
                                        live_marks.push(rustudio_core::doc::Mark::Prop(r, "SmoothGrid".into()));
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                    if live.document_id.is_some() {
                        std::mem::swap(live.model.dom_mut(), &mut self.game.doc.dom);
                        changed = true;
                    }
                    if joining {
                        let n = live.model.instance_count();
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.data(n);
                        }
                    }
                    drained_batches += 1;
                    if drained_batches >= 64 || poll_started.elapsed().as_millis() >= 16 {
                        ctx.request_repaint();
                        break;
                    }
                }
                LiveEvent::Ready => {
                    self.cloud.join = None;
                    let was_reconnect = self.cloud.live_reconnect.take().is_some()
                        || std::mem::take(&mut self.cloud.live_reconnect_manual);
                    if live.document_id.is_none() {
                        let saved_cam = was_reconnect.then(|| self.game.cam.clone());
                        let dom = std::mem::replace(
                            live.model.dom_mut(),
                            rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel")),
                        );
                        let title = live
                            .origin
                            .as_ref()
                            .map(|o| o.name.clone())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("Place {}", live.place));
                        let mut document =
                            rustudio_core::doc::Document::from_play_dom(dom, format!("{title} (Live)"));
                        document.cloud = live.origin.clone();
                        document.ensure_current_camera();
                        if let Some(origin) = live.origin.clone() {
                            self.cloud.cache.remember_recent(origin);
                        }
                        self.set_document(document);
                        if let Some(cam) = saved_cam {
                            self.game.cam = cam;
                        }
                        live.document_id = Some(self.game.doc.id);
                        self.cloud.live_ended = None;
                        self.cloud.live_banner_dismissed = false;
                        if was_reconnect {
                            self.cloud.live_reconnected_at = Some((self.game.doc.id, rustudio_core::time::Instant::now()));
                            ctx.request_repaint();
                        }
                        self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
                        Self::sync_live_peers_from_dom(&self.game.doc.dom, &mut live);
                        log::info!(
                            "Team Create (web) ready peers: {} players, {} collaborators, own_player={:?}",
                            live.players.len(),
                            live.collaborators.len(),
                            live.own_player.map(|id| format!("{id:#x}"))
                        );
                        live.publish_service = self
                            .game
                            .doc
                            .dom
                            .descendants()
                            .find(|i| i.class.as_str() == "TeamCreatePublishService")
                            .and_then(|i| live.model.server_id(i.referent()));
                        live.script_service = self
                            .game
                            .doc
                            .dom
                            .descendants()
                            .find(|i| i.class.as_str() == "LiveScriptingService")
                            .and_then(|i| live.model.server_id(i.referent()));
                        live.version_control_service = self
                            .game
                            .doc
                            .dom
                            .descendants()
                            .find(|i| i.class.as_str() == "VersionControlService")
                            .and_then(|i| live.model.server_id(i.referent()));
                        live.remote_cursor_service = self
                            .game
                            .doc
                            .dom
                            .descendants()
                            .find(|i| i.class.as_str() == "RemoteCursorService")
                            .and_then(|i| live.model.server_id(i.referent()));
                        live.collaborators_service = self
                            .game
                            .doc
                            .dom
                            .descendants()
                            .find(|i| i.class.as_str() == "CollaboratorsService")
                            .and_then(|i| live.model.server_id(i.referent()));
                        live.annotations_service = self
                            .game
                            .doc
                            .dom
                            .descendants()
                            .find(|i| i.class.as_str() == "AnnotationsService")
                            .and_then(|i| live.model.server_id(i.referent()));
                        if let Some(vc) = live.version_control_service {
                            let _ = live.session.send_event(
                                vc,
                                "VersionControlService".into(),
                                "RequestAllEditorsSignal".into(),
                                rustudio_net::scripts::version_control_request_editors(),
                            );
                        }
                        if let Some(ann_svc) = live.annotations_service {
                            let _ = live.session.send_event(
                                ann_svc,
                                "AnnotationsService".into(),
                                "ServerLoadAnnotations".into(),
                                vec![rustudio_net::replicator::PropValue::Bool(false)],
                            );
                        }
                        Self::send_collab_status(&mut live, 1);
                        self.cloud.open = false;
                        self.info(format!(
                            "{} live Team Create place {}: {} instances",
                            if was_reconnect { "Reconnected to" } else { "Joined" },
                            live.place,
                            live.model.instance_count()
                        ));
                    }
                }
                LiveEvent::EditRejected(message) => {
                    live.sync_failed = true;
                    self.error(format!("Team Create: {message}"));
                }
                LiveEvent::EditFailed { id, error } => {
                    live.sync_failed = true;
                    let reference = live.model.reference(id);
                    let what = live
                        .labels
                        .get(&id)
                        .cloned()
                        .or_else(|| reference.map(|r| crate::live_sync::path(&self.game.doc, r)))
                        .unwrap_or_else(|| format!("instance {id:#x}"));
                    self.error(format!("Team Create: {what} did not reach the server: {error}"));
                    live.unsynced.push(format!("{what}: {error}"));
                }
                LiveEvent::PropertySkipped { id, name, reason } => {
                    let reference = live.model.reference(id);
                    let what = live
                        .labels
                        .get(&id)
                        .cloned()
                        .or_else(|| reference.map(|r| crate::live_sync::path(&self.game.doc, r)))
                        .unwrap_or_else(|| format!("instance {id:#x}"));
                    self.warn(format!("Team Create: {what} was created without {name}: {reason}"));
                    live.unsynced.push(format!("{what}.{name}: {reason}"));
                }
                LiveEvent::Notice(msg) => self.warn(format!("Team Create: {msg}")),
                LiveEvent::Error(e) => {
                    self.fail_live_save(&mut live, format!("Team Create disconnected during save: {e}"));
                    if live.document_id.is_none()
                        && self.cloud.live_reconnect.as_ref().is_some_and(|r| r.in_flight)
                    {
                        self.handle_auto_reconnect_failure(&e);
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                        keep = false;
                        break;
                    }
                    if live.document_id.is_none() {
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.fail(e.clone());
                        }
                    }
                    self.error(format!("Team Create: {e}"));
                    self.cloud.open_error = Some(e);
                    keep = false;
                    break;
                }
                LiveEvent::Disconnected(e) => {
                    self.fail_live_save(&mut live, format!("Team Create disconnected during save: {e}"));
                    if live.document_id.is_none()
                        && self.cloud.live_reconnect.as_ref().is_some_and(|r| r.in_flight)
                    {
                        self.handle_auto_reconnect_failure(&e);
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                        keep = false;
                        break;
                    }
                    if live.document_id.is_none() {
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.fail(e.clone());
                        }
                    }
                    if let Some(doc_id) = live.document_id {
                        self.cloud.live_ended = Some((doc_id, live.universe, live.place, e.clone()));
                        self.cloud.live_banner_dismissed = false;
                        self.cloud.live_reconnected_at = None;
                    }
                    let can_auto_reconnect = live.document_id == Some(self.game.doc.id)
                        && !live.drafts.has_unsubmitted()
                        && live.script_commits.is_empty()
                        && !live.sync_failed
                        && live.unsynced.is_empty();
                    if can_auto_reconnect {
                        self.cloud.live_reconnect = Some(cloud_ui::LiveReconnect {
                            universe: live.universe,
                            place: live.place,
                            origin: live.origin.clone(),
                            doc_id: self.game.doc.id,
                            disconnect_revision: self.game.doc.place_revision,
                            attempt: 0,
                            next_at: rustudio_core::time::Instant::now()
                                + auto_reconnect_backoff(0),
                            in_flight: false,
                        });
                        self.warn(format!(
                            "Team Create disconnected ({e}); reconnecting automatically..."
                        ));
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                    } else {
                        self.warn(format!("Team Create disconnected: {e}"));
                    }
                    keep = false;
                    break;
                }
            }
        }

        if changed {
            Self::sync_live_peers_from_dom(&self.game.doc.dom, &mut live);
            let place_rev_before = self.game.doc.place_revision;
            if live_rebuild || live_marks.len() > rustudio_core::mech::JOURNAL_READER_LAG / 2 {
                self.game.doc.mark_all();
            } else {
                for m in live_marks {
                    match m {
                        rustudio_core::doc::Mark::Prop(r, name) => self.game.doc.mark_prop(r, name),
                        rustudio_core::doc::Mark::Tree(r) => self.game.doc.mark_tree(r),
                    }
                }
            }
            self.game.doc.place_revision = place_rev_before;
            self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
            if !was_dirty {
                self.game.doc.mark_saved_at(self.game.doc.place_revision);
            }
        }

        // 3. Send collaborator presence (camera, selection, active) every 200ms.
        if ctx.input(|i| !i.raw.events.is_empty()) {
            live.last_activity = rustudio_core::time::Instant::now();
        }
        if live.document_id.is_some()
            && live
                .last_presence
                .is_none_or(|t| t.elapsed() >= rustudio_core::time::Duration::from_millis(200))
        {
            let camera = [
                self.game.cam.pos.x,
                self.game.cam.pos.y,
                self.game.cam.pos.z,
                self.game.cam.yaw,
                self.game.cam.pitch,
            ];
            if live.last_camera != Some(camera) {
                if let Some(id) = live.own_player {
                    let right = self.game.cam.right();
                    let up = self.game.cam.up();
                    let back = -self.game.cam.forward();
                    let value = rustudio_net::replicator::PropValue::CFrame {
                        pos: self.game.cam.pos.to_array(),
                        rot: [right.x, up.x, back.x, right.y, up.y, back.y, right.z, up.z, back.z],
                    };
                    if live
                        .session
                        .send_property(id, "Player".into(), "CloudEditCameraCoordinateFrame".into(), value)
                        .is_ok()
                    {
                        live.last_camera = Some(camera);
                    }
                }
            }
            if let Some(player) = live.own_player {
                if self.marquee.is_none() && live.last_selection.as_ref() != Some(&self.game.doc.selection) {
                    let refs = self
                        .game
                        .doc
                        .selection
                        .iter()
                        .filter_map(|r| live.model.server_id(*r))
                        .take(512)
                        .map(|id| rustudio_net::replicator::PropValue::Ref(Some(id)))
                        .collect();
                    if live
                        .session
                        .send_event(
                            player,
                            "Player".into(),
                            "CloudEditSelectionChanged".into(),
                            vec![rustudio_net::replicator::PropValue::Array(refs)],
                        )
                        .is_ok()
                    {
                        live.last_selection = Some(self.game.doc.selection.clone());
                    }
                }
                let active =
                    live.last_activity.elapsed() < rustudio_core::time::Duration::from_secs(300);
                if live.last_active != Some(active)
                    && live
                        .session
                        .send_property(
                            player,
                            "Player".into(),
                            "CloudEditPlayerActive".into(),
                            rustudio_net::replicator::PropValue::Bool(active),
                        )
                        .is_ok()
                {
                    live.last_active = Some(active);
                }
                live.last_presence = Some(rustudio_core::time::Instant::now());
            }
        }

        if live.document_id.is_some() {
            self.collect_live_collaborators_web(&live);
        }

        let timed_out: Vec<_> = live
            .script_commits
            .iter()
            .filter_map(|(req, (_, sent, _, is_live_auto))| {
                (sent.elapsed() > rustudio_core::time::Duration::from_secs(60))
                    .then_some((*req, *is_live_auto))
            })
            .collect();
        for (req, is_live_auto) in timed_out {
            live.script_commits.remove(&req);
            if !is_live_auto {
                self.warn("The server has not confirmed the script commit; the local draft is retained");
            }
        }
        if let Err(err) = live.drafts.flush_due() {
            self.warn(err);
        }

        if keep {
            self.cloud.live = Some(live);
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    fn poll_live_reconnect_web(&mut self, ctx: &egui::Context) {
        let Some(rec) = self.cloud.live_reconnect.as_mut() else {
            return;
        };
        let play_saved_matches = self
            .game
            .play_saved_doc()
            .is_some_and(|d| d.id == rec.doc_id);
        if self.game.doc.id != rec.doc_id && !play_saved_matches {
            self.cloud.live_reconnect = None;
            return;
        }
        let edit_doc = self
            .game
            .play_saved_doc()
            .filter(|d| d.id == rec.doc_id)
            .unwrap_or(&self.game.doc);
        if edit_doc.place_revision != rec.disconnect_revision {
            self.cloud.live_reconnect = None;
            self.warn("Team Create auto-reconnect paused to keep your local edits.");
            return;
        }
        if self.game.is_playing() || page_is_hidden_web() {
            // Wait until the tab is foregrounded and Play has stopped, then give
            // the mobile network stack a brief moment to settle before reconnecting.
            rec.next_at = rustudio_core::time::Instant::now()
                + rustudio_core::time::Duration::from_millis(1200);
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
            return;
        }
        let now = rustudio_core::time::Instant::now();
        if now < rec.next_at {
            let wait = (rec.next_at - now)
                .min(rustudio_core::time::Duration::from_millis(500));
            ctx.request_repaint_after(std::time::Duration::from_millis(wait.as_millis().max(16) as u64));
            return;
        }
        rec.attempt = rec.attempt.saturating_add(1);
        rec.in_flight = true;
        let attempt = rec.attempt;
        let universe = rec.universe;
        let place = rec.place;
        let origin = rec.origin.clone();
        log::info!(
            "Team Create (web) auto-reconnect attempt {attempt}/{} (place={place}, universe={universe})",
            cloud_ui::MAX_AUTO_RECONNECT_ATTEMPTS
        );
        self.cloud.live_origin = origin;
        self.open_team_create_inner(universe, place, true);
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }

    fn cframe_from_variant(v: &Variant) -> Option<rbx_types::CFrame> {
        match v {
            Variant::CFrame(cf) => Some(*cf),
            Variant::OptionalCFrame(Some(cf)) => Some(*cf),
            _ => None,
        }
    }

    /// Rebuild `live.collaborators`, `live.players`, and `live.own_player` strictly
    /// from live children of `CollaboratorsService` and `Players` (ignoring any dead
    /// instances destroyed or reparented to root on disconnect).
    fn sync_live_peers_from_dom(dom: &rbx_dom_weak::WeakDom, live: &mut cloud_ui::LiveView) {
        let prev_players = live.players.len();
        let prev_collabs = live.collaborators.len();
        let prev_own = live.own_player;
        live.collaborators.clear();
        live.players.clear();
        live.own_player = None;
        let mut owner_name: Option<String> = None;
        for &top in dom.root().children() {
            let Some(svc) = dom.get_by_ref(top) else {
                continue;
            };
            match svc.class.as_str() {
                "CollaboratorsService" => {
                    for &c in svc.children() {
                        let Some(inst) = dom.get_by_ref(c) else {
                            continue;
                        };
                        if inst.class.as_str() == "Collaborator" {
                            live.collaborators.insert(c);
                            if live.owner_user.is_some() {
                                let uid = inst.properties.get(&"UserId".into()).and_then(|v| match v {
                                    Variant::Int64(id) if *id > 0 => Some(*id as u64),
                                    Variant::Int32(id) if *id > 0 => Some(*id as u64),
                                    _ => None,
                                });
                                if uid == live.owner_user {
                                    let uname = match inst.properties.get(&"Username".into()) {
                                        Some(Variant::String(s)) if !s.is_empty() => s.as_str(),
                                        _ => inst.name.as_str(),
                                    };
                                    if !uname.is_empty() {
                                        owner_name = Some(uname.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                "Players" => {
                    for &p in svc.children() {
                        let Some(inst) = dom.get_by_ref(p) else {
                            continue;
                        };
                        if inst.class.as_str() != "Player" {
                            continue;
                        }
                        let Some(sid) = live.model.server_id(p) else {
                            continue;
                        };
                        let user = inst
                            .properties
                            .get(&"UserId".into())
                            .and_then(|v| match v {
                                Variant::Int64(id) if *id > 0 => Some(*id as u64),
                                Variant::Int32(id) if *id > 0 => Some(*id as u64),
                                _ => None,
                            })
                            .unwrap_or(0);
                        live.players.insert(sid, user);
                        if user > 0
                            && Some(user) == live.owner_user
                            && live.own_player.is_none_or(|prev| sid > prev)
                        {
                            live.own_player = Some(sid);
                        }
                    }
                }
                _ => {}
            }
        }
        if live.own_player.is_none() {
            if let Some(ref uname) = owner_name {
                for (&sid, &puid) in &live.players {
                    if puid != 0 {
                        continue;
                    }
                    if live
                        .model
                        .reference(sid)
                        .and_then(|r| dom.get_by_ref(r))
                        .is_some_and(|p| p.name.eq_ignore_ascii_case(uname))
                        && live.own_player.is_none_or(|prev| sid > prev)
                    {
                        live.own_player = Some(sid);
                    }
                }
            }
        }
        live.selections.retain(|pid, _| live.players.contains_key(pid));
        if live.own_player != prev_own {
            live.last_camera = None;
            live.last_selection = None;
            live.last_active = None;
            live.last_presence = None;
        }
        if live.players.len() != prev_players
            || live.collaborators.len() != prev_collabs
            || live.own_player != prev_own
        {
            log::info!(
                "Team Create (web) live peers: {} players, {} collaborators (own_player={:?})",
                live.players.len(),
                live.collaborators.len(),
                live.own_player.map(|id| format!("{id:#x}"))
            );
        }
    }

    fn live_peer_count(dom: &rbx_dom_weak::WeakDom, live: &cloud_ui::LiveView) -> usize {
        let mut users: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut unnamed = 0usize;
        for &r in &live.collaborators {
            let Some(inst) = dom.get_by_ref(r) else {
                continue;
            };
            match inst.properties.get(&"UserId".into()) {
                Some(Variant::Int64(v)) if *v > 0 => {
                    users.insert(*v as u64);
                }
                Some(Variant::Int32(v)) if *v > 0 => {
                    users.insert(*v as u64);
                }
                _ => unnamed += 1,
            }
        }
        for &uid in live.players.values() {
            if uid > 0 {
                users.insert(uid);
            }
        }
        users.len() + unnamed
    }

    fn live_player_for<'a>(
        dom: &'a rbx_dom_weak::WeakDom,
        live: &cloud_ui::LiveView,
        uid: Option<u64>,
        name: &str,
    ) -> Option<(u64, &'a rbx_dom_weak::Instance)> {
        let mut best: Option<((u8, u64), u64, &'a rbx_dom_weak::Instance)> = None;
        for (&pid, &puid) in &live.players {
            let Some(p) = live.model.reference(pid).and_then(|r| dom.get_by_ref(r)) else {
                continue;
            };
            let uid_exact = uid.is_some_and(|u| u > 0 && puid == u);
            let name_match = !name.is_empty() && p.name.eq_ignore_ascii_case(name);
            let matched = match uid {
                Some(u) if u > 0 => uid_exact || (puid == 0 && name_match),
                _ => name_match,
            };
            if !matched {
                continue;
            }
            let has_cam = p
                .properties
                .get(&"CloudEditCameraCoordinateFrame".into())
                .and_then(Self::cframe_from_variant)
                .is_some();
            let has_sel = live.selections.get(&pid).is_some_and(|s| !s.is_empty());
            let score = (u8::from(uid_exact) * 4) + (u8::from(has_cam) * 2) + u8::from(has_sel);
            let key = (score, pid);
            if best.is_none_or(|(bkey, _, _)| key > bkey) {
                best = Some((key, pid, p));
            }
        }
        best.map(|(_, pid, p)| (pid, p))
    }

    fn collect_live_collaborators_web(&mut self, live: &cloud_ui::LiveView) {
        let mut entries: Vec<(f32, rustudio_core::math::Xform, [f32; 3], String)> = Vec::new();
        let mut seen_users: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut seen_players: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let push_selection_highlight =
            |doc: &rustudio_core::doc::Document,
             scene: &rustudio_render::scene::Scene,
             extra_highlights: &mut Vec<rustudio_render::highlight::HighlightDraw>,
             selection: &[u64],
             color: [f32; 3]| {
                let mut items = Vec::new();
                for id in selection {
                    let Some(sel_ref) = live
                        .model
                        .reference(*id)
                        .filter(|r| doc.dom.get_by_ref(*r).is_some())
                    else {
                        continue;
                    };
                    if scene.get(sel_ref).is_some() {
                        items.push(sel_ref);
                    } else {
                        for desc in doc.dom.descendants_of(sel_ref).take(512) {
                            if scene.get(desc.referent()).is_some() {
                                items.push(desc.referent());
                            }
                        }
                    }
                }
                if !items.is_empty() {
                    extra_highlights.push(rustudio_render::highlight::HighlightDraw {
                        items,
                        fill: [color[0], color[1], color[2], 0.25],
                        outline: [color[0], color[1], color[2], 1.0],
                        on_top: false,
                        outline_px: 0.0,
                        include_invisible: false,
                    });
                }
            };

        // Deduplicate Collaborator instances by UserId (preferring active ones with
        // CollaboratorColor3 / CFrame, breaking ties by newest server id).
        let mut best_collabs: Vec<((u8, u64), Ref)> = live
            .collaborators
            .iter()
            .filter_map(|&r| {
                let inst = self.game.doc.dom.get_by_ref(r)?;
                let has_cf = inst
                    .properties
                    .get(&"CFrame".into())
                    .and_then(Self::cframe_from_variant)
                    .is_some();
                let has_col = matches!(
                    inst.properties.get(&"CollaboratorColor3".into()),
                    Some(Variant::Color3(_))
                );
                let not_idle = !matches!(inst.properties.get(&"IsIdle".into()), Some(Variant::Bool(true)));
                let score = (u8::from(not_idle) * 4) + (u8::from(has_cf) * 2) + u8::from(has_col);
                let sid = live.model.server_id(r).unwrap_or(0);
                Some(((score, sid), r))
            })
            .collect();
        best_collabs.sort_by(|a, b| b.0.cmp(&a.0));

        for (_, reference) in best_collabs {
            let Some(inst) = self.game.doc.dom.get_by_ref(reference) else {
                continue;
            };
            let user = inst.properties.get(&"UserId".into()).and_then(|v| match v {
                Variant::Int64(id) if *id > 0 => Some(*id as u64),
                Variant::Int32(id) if *id > 0 => Some(*id as u64),
                _ => None,
            });
            if user.is_some() && user == live.owner_user {
                continue;
            }
            if let Some(uid) = user {
                if !seen_users.insert(uid) {
                    continue;
                }
            }
            let collab_name = match inst.properties.get(&"Username".into()) {
                Some(Variant::String(s)) if !s.is_empty() => s.as_str(),
                _ => inst.name.as_str(),
            };
            let matched_player = Self::live_player_for(&self.game.doc.dom, live, user, collab_name);
            let player_server_id = matched_player.map(|(pid, _)| pid);
            let player_inst = matched_player.map(|(_, p)| p);
            if let Some(pid) = player_server_id {
                seen_players.insert(pid);
            }
            let color = match inst.properties.get(&"CollaboratorColor3".into()) {
                Some(Variant::Color3(c)) => [c.r, c.g, c.b],
                _ => [80.0 / 255.0, 190.0 / 255.0, 1.0],
            };
            if let Some(selection) = player_server_id.and_then(|id| live.selections.get(&id)) {
                push_selection_highlight(
                    &self.game.doc,
                    &self.game.scene,
                    &mut self.game.extra_highlights,
                    selection,
                    color,
                );
            }
            let is_idle = match inst.properties.get(&"IsIdle".into()) {
                Some(Variant::Bool(b)) => *b,
                _ => player_inst.is_some_and(|p| {
                    matches!(
                        p.properties.get(&"CloudEditPlayerActive".into()),
                        Some(Variant::Bool(false))
                    )
                }),
            };
            if is_idle {
                continue;
            }
            let cframe = player_inst
                .and_then(|p| {
                    p.properties
                        .get(&"CloudEditCameraCoordinateFrame".into())
                        .and_then(Self::cframe_from_variant)
                })
                .or_else(|| {
                    inst.properties
                        .get(&"CFrame".into())
                        .and_then(Self::cframe_from_variant)
                });
            let Some(frame) = cframe else { continue };
            let xf = rustudio_core::math::Xform::from_cframe(&frame);
            let name = player_inst
                .map(|p| p.name.clone())
                .unwrap_or_else(|| collab_name.to_string());
            let dist_sq = (xf.pos - self.game.cam.pos).length_squared();
            entries.push((dist_sq, xf, color, name));
        }

        // Fallback: also render any active remote Player that didn't match a
        // Collaborator instance (e.g. before Collaborator replicates).
        for (&pid, &uid) in &live.players {
            if Some(pid) == live.own_player
                || (uid > 0 && (Some(uid) == live.owner_user || seen_users.contains(&uid)))
                || seen_players.contains(&pid)
            {
                continue;
            }
            let Some(player_inst) = live
                .model
                .reference(pid)
                .and_then(|r| self.game.doc.dom.get_by_ref(r))
            else {
                continue;
            };
            let color = [80.0 / 255.0, 190.0 / 255.0, 1.0];
            if let Some(selection) = live.selections.get(&pid) {
                push_selection_highlight(
                    &self.game.doc,
                    &self.game.scene,
                    &mut self.game.extra_highlights,
                    selection,
                    color,
                );
            }
            if matches!(
                player_inst.properties.get(&"CloudEditPlayerActive".into()),
                Some(Variant::Bool(false))
            ) {
                continue;
            }
            let Some(frame) = player_inst
                .properties
                .get(&"CloudEditCameraCoordinateFrame".into())
                .and_then(Self::cframe_from_variant)
            else {
                continue;
            };
            let xf = rustudio_core::math::Xform::from_cframe(&frame);
            let dist_sq = (xf.pos - self.game.cam.pos).length_squared();
            entries.push((dist_sq, xf, color, player_inst.name.clone()));
        }

        entries.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, xf, color, name) in entries {
            self.game
                .extra_adorn
                .extend(rustudio_render::adorn::collaborator_camera_draws(xf, color));
            self.cloud.collaborator_labels.push((xf.pos, name));
        }
    }

    pub(crate) fn live_universe_and_origin(
        &self,
    ) -> (Option<u64>, Option<rustudio_account::CloudOrigin>) {
        let origin = self
            .cloud
            .live_origin
            .clone()
            .or_else(|| self.game.doc.cloud.clone());
        let universe = self
            .cloud
            .live
            .as_ref()
            .map(|l| l.universe)
            .or_else(|| origin.as_ref().map(|o| o.universe_id))
            .filter(|&u| u > 0);
        (universe, origin)
    }

    pub fn live_team_create_place(&self) -> Option<u64> {
        self.cloud
            .live
            .as_ref()
            .filter(|l| self.matches_live_doc(l.document_id))
            .map(|l| l.place)
    }

    pub(crate) fn live_peer_infos(&self) -> Vec<cloud_ui::LivePeerInfo> {
        let Some(live) = self.cloud.live.as_ref() else {
            return Vec::new();
        };
        let mut best_collabs: Vec<((u8, u64), Ref)> = live
            .collaborators
            .iter()
            .filter_map(|&r| {
                let inst = self.game.doc.dom.get_by_ref(r)?;
                let has_cf = inst
                    .properties
                    .get(&"CFrame".into())
                    .and_then(Self::cframe_from_variant)
                    .is_some();
                let has_col = matches!(
                    inst.properties.get(&"CollaboratorColor3".into()),
                    Some(Variant::Color3(_))
                );
                let not_idle =
                    !matches!(inst.properties.get(&"IsIdle".into()), Some(Variant::Bool(true)));
                let score = (u8::from(not_idle) * 4) + (u8::from(has_cf) * 2) + u8::from(has_col);
                let sid = live.model.server_id(r).unwrap_or(0);
                Some(((score, sid), r))
            })
            .collect();
        best_collabs.sort_by(|a, b| b.0.cmp(&a.0));
        let mut seen_users: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut seen_players: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut out = Vec::new();
        for (_, r) in best_collabs {
            let Some(inst) = self.game.doc.dom.get_by_ref(r) else {
                continue;
            };
            let user_opt = match inst.properties.get(&"UserId".into()) {
                Some(Variant::Int64(v)) if *v > 0 => Some(*v as u64),
                Some(Variant::Int32(v)) if *v > 0 => Some(*v as u64),
                _ => None,
            };
            let collab_name = match inst.properties.get(&"Username".into()) {
                Some(Variant::String(v)) if !v.is_empty() => v.clone(),
                _ => inst.name.clone(),
            };
            if let Some(u) = user_opt {
                if !seen_users.insert(u) {
                    continue;
                }
            } else if !seen_names.insert(collab_name.to_ascii_lowercase()) {
                continue;
            }
            let user_id = user_opt.unwrap_or(0);
            let is_self = user_opt.is_some() && user_opt == live.owner_user;
            let matched_player =
                Self::live_player_for(&self.game.doc.dom, live, user_opt, &collab_name);
            if let Some((pid, _)) = matched_player {
                seen_players.insert(pid);
            }
            let player_inst = matched_player.map(|(_, p)| p);
            let name = player_inst.map(|p| p.name.clone()).unwrap_or(collab_name);
            let cframe = player_inst
                .and_then(|p| {
                    p.properties
                        .get(&"CloudEditCameraCoordinateFrame".into())
                        .and_then(Self::cframe_from_variant)
                })
                .or_else(|| {
                    inst.properties
                        .get(&"CFrame".into())
                        .and_then(Self::cframe_from_variant)
                });
            let idle = matches!(inst.properties.get(&"IsIdle".into()), Some(Variant::Bool(true)));
            let script_guid = match inst.properties.get(&"CurDocGUID".into()) {
                Some(Variant::String(v)) => v.clone(),
                _ => String::new(),
            };
            let script_line = match inst.properties.get(&"CurScriptLineNumber".into()) {
                Some(Variant::Int64(v)) => *v,
                Some(Variant::Int32(v)) => i64::from(*v),
                _ => 0,
            };
            out.push(cloud_ui::LivePeerInfo {
                user_id,
                name,
                is_self,
                cframe,
                idle,
                script_guid,
                script_line,
            });
        }
        for (&pid, &uid) in &live.players {
            if seen_players.contains(&pid) {
                continue;
            }
            if uid > 0 && !seen_users.insert(uid) {
                continue;
            }
            let Some(p) = live
                .model
                .reference(pid)
                .and_then(|r| self.game.doc.dom.get_by_ref(r))
            else {
                continue;
            };
            if uid == 0 && !seen_names.insert(p.name.to_ascii_lowercase()) {
                continue;
            }
            let is_self = Some(pid) == live.own_player || (uid > 0 && Some(uid) == live.owner_user);
            let cframe = p
                .properties
                .get(&"CloudEditCameraCoordinateFrame".into())
                .and_then(Self::cframe_from_variant);
            let idle = matches!(
                p.properties.get(&"CloudEditPlayerActive".into()),
                Some(Variant::Bool(false))
            );
            out.push(cloud_ui::LivePeerInfo {
                user_id: uid,
                name: p.name.clone(),
                is_self,
                cframe,
                idle,
                script_guid: String::new(),
                script_line: 0,
            });
        }
        out
    }

    pub(crate) fn fly_to_cframe(&mut self, frame: rbx_types::CFrame) {
        self.game.cam.pos = glam::Vec3::new(frame.position.x, frame.position.y, frame.position.z);
        let m = frame.orientation;
        self.game.cam.set_rotation(glam::Mat3::from_cols_array(&[
            m.x.x, m.y.x, m.z.x, m.x.y, m.y.y, m.z.y, m.x.z, m.y.z, m.z.z,
        ]));
        self.game.cam.focus = self.game.cam.pos + self.game.cam.forward() * 32.0;
    }

    pub(crate) fn open_script_by_guid(&mut self, guid: &str, line: Option<usize>) {
        if let Some(reference) = self
            .game
            .doc
            .dom
            .descendants()
            .find(|i| {
                matches!(
                    i.properties.get(&"ScriptGuid".into()),
                    Some(Variant::String(g)) if g == guid
                )
            })
            .map(|i| i.referent())
        {
            self.open_script.push(reference);
            if let Some(ln) = line.filter(|&l| l > 0) {
                self.scripts.goto.insert(reference, ln);
            }
        }
    }

    pub(crate) fn join_current_team_create(&mut self) {
        if let Some(origin) = self
            .cloud
            .live_origin
            .clone()
            .or_else(|| self.game.doc.cloud.clone())
        {
            self.request(crate::app::PendingAction::JoinTeamCreate(origin));
        }
    }

    pub(crate) fn reconnect_team_create(&mut self, universe: u64, place: u64) {
        self.cloud.live_ended = None;
        self.cloud.live_banner_dismissed = false;
        self.cloud.live_reconnected_at = None;
        self.cloud.live_reconnect_manual = true;
        self.open_team_create(universe, place);
    }

    pub(crate) fn on_app_resumed(&mut self, _suspended_for: Option<std::time::Duration>) {}

    pub(crate) fn live_banner_visible(&self) -> bool {
        let doc_id = self.game.play_saved_doc().map(|d| d.id).unwrap_or(self.game.doc.id);
        if self.cloud.live_reconnect.as_ref().is_some_and(|r| r.doc_id == doc_id) {
            return true;
        }
        if self.cloud.live.is_none()
            && !self.cloud.live_banner_dismissed
            && self.cloud.live_ended.as_ref().is_some_and(|(id, ..)| *id == doc_id)
        {
            return true;
        }
        self.cloud.live_reconnected_at.is_some_and(|(id, at)| {
            id == doc_id && at.elapsed().as_secs_f32() < 4.0
        })
    }

    pub fn studio_data_collab_editing_enabled(&self) -> bool {
        let root = self.game.doc.dom.root();
        for &child in root.children() {
            if let Some(inst) = self.game.doc.dom.get_by_ref(child) {
                if inst.class.as_str() == "StudioData" {
                    return matches!(
                        inst.properties
                            .get(&rbx_dom_weak::ustr("EnableScriptCollabByDefaultOnLoad")),
                        Some(Variant::Bool(true))
                    );
                }
            }
        }
        false
    }

    pub fn set_studio_data_collab_editing_enabled(&mut self, enabled: bool) {
        let root_ref = self.game.doc.dom.root_ref();
        let studio_data_ref = self
            .game
            .doc
            .dom
            .root()
            .children()
            .iter()
            .copied()
            .find(|&c| {
                self.game
                    .doc
                    .dom
                    .get_by_ref(c)
                    .is_some_and(|i| i.class.as_str() == "StudioData")
            });
        let target = match studio_data_ref {
            Some(r) => r,
            None => self.game.doc.insert(
                root_ref,
                rbx_dom_weak::InstanceBuilder::new("StudioData").with_name("StudioData"),
            ),
        };
        let mut updates = vec![(
            target,
            rbx_dom_weak::ustr("EnableScriptCollabByDefaultOnLoad"),
            Variant::Bool(enabled),
        )];
        if let Some(vc_ref) = self.game.doc.dom.root().children().iter().copied().find(|&c| {
            self.game
                .doc
                .dom
                .get_by_ref(c)
                .is_some_and(|i| i.class.as_str() == "VersionControlService")
        }) {
            updates.push((
                vc_ref,
                rbx_dom_weak::ustr("ScriptCollabEnabled"),
                Variant::Bool(enabled),
            ));
        }
        self.game
            .doc
            .set_props("Toggle Collaborative Editing", updates, None);
        if enabled {
            self.info(
                "Collaborative Editing (Script Drafts) enabled: script edits stay as private drafts until committed.",
            );
        } else {
            self.info(
                "Live Scripting enabled: script edits sync immediately in Team Create.",
            );
        }
    }

    /// Effective Collaborative Editing (Drafts) mode for the current Team Create
    /// session, following Roblox Studio's precedence:
    /// 1. `VersionControlService.ScriptCollabEnabled` (runtime replicated),
    /// 2. `LiveScriptingService.ServerLiveEditingMode` (`1 = Live`, `2 = Drafts`),
    /// 3. `StudioData.EnableScriptCollabByDefaultOnLoad` (default `false` = Live Scripting).
    pub fn live_collab_editing_enabled(&self) -> bool {
        let root = self.game.doc.dom.root();
        let mut server_mode: Option<u32> = None;
        for &child in root.children() {
            let Some(inst) = self.game.doc.dom.get_by_ref(child) else {
                continue;
            };
            match inst.class.as_str() {
                "VersionControlService" => {
                    if let Some(Variant::Bool(b)) =
                        inst.properties.get(&rbx_dom_weak::ustr("ScriptCollabEnabled"))
                    {
                        return *b;
                    }
                }
                "LiveScriptingService" => {
                    if let Some(Variant::Enum(e)) =
                        inst.properties.get(&rbx_dom_weak::ustr("ServerLiveEditingMode"))
                    {
                        server_mode = Some(e.to_u32());
                    }
                }
                _ => {}
            }
        }
        match server_mode {
            Some(1) => false,
            Some(2) => true,
            _ => self.studio_data_collab_editing_enabled(),
        }
    }

    fn collaborator_color_for_user(&self, live: &cloud_ui::LiveView, user_id: u64) -> [f32; 3] {
        for &r in &live.collaborators {
            let Some(inst) = self.game.doc.dom.get_by_ref(r) else {
                continue;
            };
            let uid = match inst.properties.get(&rbx_dom_weak::ustr("UserId")) {
                Some(Variant::Int64(v)) if *v > 0 => Some(*v as u64),
                Some(Variant::Int32(v)) if *v > 0 => Some(*v as u64),
                _ => None,
            };
            if uid == Some(user_id) {
                if let Some(Variant::Color3(c)) =
                    inst.properties.get(&rbx_dom_weak::ustr("CollaboratorColor3"))
                {
                    return [c.r, c.g, c.b];
                }
            }
        }
        const FALLBACK: [[f32; 3]; 6] = [
            [0.31, 0.75, 1.00],
            [0.98, 0.56, 0.25],
            [0.40, 0.85, 0.52],
            [0.85, 0.45, 0.96],
            [0.97, 0.78, 0.26],
            [0.96, 0.40, 0.52],
        ];
        FALLBACK[(user_id as usize) % FALLBACK.len()]
    }

    pub(crate) fn is_live_annotations_active(&self) -> bool {
        self.cloud
            .live
            .as_ref()
            .is_some_and(|l| l.document_id == Some(self.game.doc.id) && l.annotations_service.is_some())
    }

    pub(crate) fn flush_annotation_rpcs(&mut self) {
        use crate::part_comments::{
            AnnotationAction, annotations_service_ref, new_annotation_unique_id, new_request_uuid,
            now_unix, unique_id_to_dashed,
        };
        use rbx_dom_weak::InstanceBuilder;
        use rbx_types::{Color3, Variant, Vector3};
        use rustudio_net::model::typed_value;
        use rustudio_net::replicator::PropValue;

        let _ = self.part_comments.take_missing_user_ids();
        let actions = self.part_comments.take_pending_actions();
        if actions.is_empty() {
            return;
        }
        let Some(mut live) = self.cloud.live.take() else {
            return;
        };
        if live.document_id != Some(self.game.doc.id) {
            self.cloud.live = Some(live);
            return;
        }
        let Some(svc_id) = live.annotations_service else {
            self.cloud.live = Some(live);
            return;
        };
        let author_id = live
            .owner_user
            .or_else(|| self.game.account.user_id())
            .unwrap_or(0);
        let author_color = self.collaborator_color_for_user(&live, author_id);

        for action in actions {
            match action {
                AnnotationAction::CreateRoot {
                    adornee,
                    adornee_offset,
                    contents,
                } => {
                    let Some(svc_ref) = annotations_service_ref(&self.game.doc) else {
                        continue;
                    };
                    let Ok(ann_id) = live.session.allocate_id() else {
                        continue;
                    };
                    let ann_uid = new_annotation_unique_id();
                    let ann_uid_str = unique_id_to_dashed(&ann_uid);
                    let req_id = new_request_uuid();
                    let now = now_unix();

                    let mut builder = InstanceBuilder::new("WorkspaceAnnotation")
                        .with_name(ann_uid_str)
                        .with_property(
                            "AdorneeOffset",
                            Variant::Vector3(Vector3::new(
                                adornee_offset[0],
                                adornee_offset[1],
                                adornee_offset[2],
                            )),
                        )
                        .with_property("AuthorId", Variant::Int64(author_id as i64))
                        .with_property(
                            "AuthorColor3",
                            Variant::Color3(Color3::new(
                                author_color[0],
                                author_color[1],
                                author_color[2],
                            )),
                        )
                        .with_property("ChannelId", Variant::String(String::new()))
                        .with_property("Contents", Variant::String(contents.clone()))
                        .with_property("CreationTimeUnix", Variant::Int64(now))
                        .with_property("LastModifiedTimeUnix", Variant::Int64(now))
                        .with_property("ReplyCount", Variant::Int64(0))
                        .with_property("Resolved", Variant::Bool(false))
                        .with_property("TaggedUsers", Variant::String(String::new()))
                        .with_property("UniqueId", Variant::UniqueId(ann_uid));
                    if let Some(target) = adornee {
                        builder = builder.with_property("Adornee", Variant::Ref(target));
                    }
                    let local_ref = self.game.doc.dom.insert(svc_ref, builder);
                    live.model.bind_local(ann_id, local_ref);
                    self.game.doc.revision = self.game.doc.revision.wrapping_add(1);

                    let mut wire_props = vec![
                        ("Name".into(), PropValue::String("WorkspaceAnnotation".into())),
                        ("AdorneeOffset".into(), PropValue::Vector3(adornee_offset)),
                        ("AuthorColor3".into(), PropValue::Color3(author_color)),
                        ("AuthorId".into(), PropValue::Int(author_id as i64)),
                        ("ChannelId".into(), PropValue::String(String::new())),
                        ("Contents".into(), PropValue::String(contents)),
                        ("TaggedUsers".into(), PropValue::String(String::new())),
                    ];
                    if let Some(uid_prop) = typed_value(&Variant::UniqueId(ann_uid)) {
                        wire_props.push(("UniqueId".into(), uid_prop));
                    }
                    if live
                        .session
                        .send_create(ann_id, "WorkspaceAnnotation".into(), svc_id, wire_props)
                        .is_ok()
                    {
                        if let Some(adornee_sid) = adornee.and_then(|r| live.model.server_id(r)) {
                            let _ = live.session.send_property(
                                ann_id,
                                "WorkspaceAnnotation".into(),
                                "Adornee".into(),
                                PropValue::Ref(Some(adornee_sid)),
                            );
                        }
                        if live
                            .session
                            .send_event(
                                svc_id,
                                "AnnotationsService".into(),
                                "AnnotationAdded".into(),
                                vec![
                                    PropValue::String(req_id),
                                    PropValue::Ref(Some(ann_id)),
                                    PropValue::String(String::new()),
                                ],
                            )
                            .is_ok()
                        {
                            self.part_comments.open_annotation_thread(local_ref);
                        }
                    }
                }
                AnnotationAction::CreateReply {
                    parent_ann,
                    contents,
                } => {
                    let Some(parent_sid) = live.model.server_id(parent_ann) else {
                        continue;
                    };
                    let Ok(rep_id) = live.session.allocate_id() else {
                        continue;
                    };
                    let rep_uid = new_annotation_unique_id();
                    let rep_uid_str = unique_id_to_dashed(&rep_uid);
                    let req_id = new_request_uuid();
                    let now = now_unix();

                    let builder = InstanceBuilder::new("WorkspaceAnnotation")
                        .with_name(rep_uid_str)
                        .with_property("AuthorId", Variant::Int64(author_id as i64))
                        .with_property(
                            "AuthorColor3",
                            Variant::Color3(Color3::new(
                                author_color[0],
                                author_color[1],
                                author_color[2],
                            )),
                        )
                        .with_property("ChannelId", Variant::String(String::new()))
                        .with_property("Contents", Variant::String(contents.clone()))
                        .with_property("CreationTimeUnix", Variant::Int64(now))
                        .with_property("LastModifiedTimeUnix", Variant::Int64(now))
                        .with_property("TaggedUsers", Variant::String(String::new()))
                        .with_property("UniqueId", Variant::UniqueId(rep_uid));
                    let rep_ref = self.game.doc.dom.insert(parent_ann, builder);
                    live.model.bind_local(rep_id, rep_ref);
                    if let Some(parent_inst) = self.game.doc.dom.get_by_ref_mut(parent_ann) {
                        let prev = match parent_inst.properties.get(&rbx_dom_weak::ustr("ReplyCount")) {
                            Some(Variant::Int64(n)) => *n,
                            Some(Variant::Int32(n)) => i64::from(*n),
                            _ => 0,
                        };
                        parent_inst.properties.insert(
                            rbx_dom_weak::ustr("ReplyCount"),
                            Variant::Int64(prev.saturating_add(1)),
                        );
                    }
                    self.game.doc.revision = self.game.doc.revision.wrapping_add(1);

                    let mut wire_props = vec![
                        ("Name".into(), PropValue::String("WorkspaceAnnotation".into())),
                        ("AuthorColor3".into(), PropValue::Color3(author_color)),
                        ("AuthorId".into(), PropValue::Int(author_id as i64)),
                        ("ChannelId".into(), PropValue::String(String::new())),
                        ("Contents".into(), PropValue::String(contents)),
                        ("TaggedUsers".into(), PropValue::String(String::new())),
                    ];
                    if let Some(uid_prop) = typed_value(&Variant::UniqueId(rep_uid)) {
                        wire_props.push(("UniqueId".into(), uid_prop));
                    }
                    if live
                        .session
                        .send_create(rep_id, "WorkspaceAnnotation".into(), parent_sid, wire_props)
                        .is_ok()
                    {
                        let _ = live.session.send_event(
                            svc_id,
                            "AnnotationsService".into(),
                            "AnnotationAdded".into(),
                            vec![
                                PropValue::String(req_id),
                                PropValue::Ref(Some(rep_id)),
                                PropValue::String(String::new()),
                            ],
                        );
                    }
                }
                AnnotationAction::Edit { ann_ref, contents } => {
                    let uid_str =
                        crate::part_comments::annotation_unique_id_string(&self.game.doc, ann_ref);
                    if uid_str.is_empty() {
                        continue;
                    }
                    let req_id = new_request_uuid();
                    if let Some(inst) = self.game.doc.dom.get_by_ref_mut(ann_ref) {
                        inst.properties
                            .insert(rbx_dom_weak::ustr("Contents"), Variant::String(contents.clone()));
                        inst.properties.insert(
                            rbx_dom_weak::ustr("LastModifiedTimeUnix"),
                            Variant::Int64(now_unix()),
                        );
                    }
                    self.game.doc.revision = self.game.doc.revision.wrapping_add(1);
                    let _ = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "AnnotationEdited".into(),
                        vec![
                            PropValue::String(req_id),
                            PropValue::String(uid_str),
                            PropValue::String(contents),
                            PropValue::String(String::new()),
                        ],
                    );
                }
                AnnotationAction::SetResolved { ann_ref, resolved } => {
                    let Some(ann_sid) = live.model.server_id(ann_ref) else {
                        continue;
                    };
                    let req_id = new_request_uuid();
                    if let Some(inst) = self.game.doc.dom.get_by_ref_mut(ann_ref) {
                        inst.properties
                            .insert(rbx_dom_weak::ustr("Resolved"), Variant::Bool(resolved));
                    }
                    self.game.doc.revision = self.game.doc.revision.wrapping_add(1);
                    let _ = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "AnnotationResolved".into(),
                        vec![
                            PropValue::String(req_id),
                            PropValue::Ref(Some(ann_sid)),
                            PropValue::Bool(resolved),
                        ],
                    );
                }
                AnnotationAction::Delete { ann_ref } => {
                    let Some(ann_sid) = live.model.server_id(ann_ref) else {
                        continue;
                    };
                    let req_id = new_request_uuid();
                    let _ = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "AnnotationDeleted".into(),
                        vec![PropValue::String(req_id), PropValue::Ref(Some(ann_sid))],
                    );
                }
                AnnotationAction::LoadReplies { ann_ref } => {
                    let Some(ann_sid) = live.model.server_id(ann_ref) else {
                        continue;
                    };
                    let _ = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "ServerLoadAnnotationReplies".into(),
                        vec![
                            PropValue::Ref(Some(ann_sid)),
                            PropValue::Bool(false),
                            PropValue::Bool(true),
                        ],
                    );
                }
                AnnotationAction::LoadResolved { count } => {
                    let _ = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "ServerLoadResolvedAnnotations".into(),
                        vec![PropValue::Int(i64::from(count))],
                    );
                }
            }
        }

        self.cloud.live = Some(live);
    }

    fn send_collab_status(live: &mut cloud_ui::LiveView, status: u32) {
        if live.last_collab_status == Some(status) {
            return;
        }
        let (Some(svc), Some(user_id)) = (live.collaborators_service, live.owner_user) else {
            return;
        };
        let args = rustudio_net::scripts::collaborator_status_request(user_id as i64, status);
        if live
            .session
            .send_event(
                svc,
                "CollaboratorsService".into(),
                "CollaboratorStatusUpdateRequestedSignal".into(),
                args,
            )
            .is_ok()
        {
            live.last_collab_status = Some(status);
        }
    }

    fn ensure_live_scripting_config_sent(live: &mut cloud_ui::LiveView) -> Result<(), String> {
        if !live.script_configuration_sent {
            if let Some(service) = live.script_service {
                live.session
                    .send_event(
                        service,
                        "LiveScriptingService".into(),
                        "LiveEditingClientConfiguration".into(),
                        vec![rustudio_net::scripts::client_configuration()],
                    )
                    .map_err(|e| e.to_string())?;
                live.script_configuration_sent = true;
            }
        }
        Ok(())
    }

    fn conflict_modal(&mut self, ctx: &egui::Context) {
        let Some(c) = self.cloud.conflict else { return };
        let mut pick: Option<u8> = None;
        egui::Modal::new(egui::Id::new("cloud_conflict")).show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.label(
                egui::RichText::new("Someone saved this place since you opened it").strong(),
            );
            ui.label(format!(
                "You opened version {}; Roblox now has version {}. Saving now replaces their changes with yours.",
                c.opened, c.server
            ));
            if self
                .cloud
                .status
                .as_ref()
                .is_some_and(|(_, s)| s.enabled == Some(true))
            {
                ui.label(
                    egui::RichText::new(
                        "Team Create is on for this experience. Reopen the live session to merge current changes.",
                    )
                    .small()
                    .color(rustudio_engine::theme::warn()),
                );
            }
            ui.horizontal(|ui| {
                if ui
                    .button("Overwrite")
                    .on_hover_text("Save your version on top of theirs")
                    .clicked()
                {
                    pick = Some(0);
                }
                if ui
                    .button(format!("Download version {}", c.server))
                    .on_hover_text(
                        "Open Roblox's newer version (your unsaved changes are discarded)",
                    )
                    .clicked()
                {
                    pick = Some(1);
                }
                if ui.button("Cancel").clicked() {
                    pick = Some(2);
                }
            });
        });
        match pick {
            Some(0) => {
                self.cloud.conflict = None;
                if let Err(error) =
                    self.save_linked_cloud(c.vt, true, self.cloud.conflict_from_dialog)
                {
                    self.warn(error.clone());
                    if self.cloud.conflict_from_dialog {
                        self.cloud.upload_result = Some(Err(error));
                    }
                }
            }
            Some(1) => {
                self.cloud.conflict = None;
                if let Some(p) = self.game.doc.cloud.as_ref().map(|o| o.place_id) {
                    let copy = self.game.doc.cloud.as_ref().is_some_and(|o| o.local_copy);
                    self.perform_open_cloud(p, Some(c.server), copy);
                }
            }
            Some(_) => self.cloud.conflict = None,
            None => {}
        }
    }

    fn copy_save_modal(&mut self, ctx: &egui::Context) {
        let Some(vt) = self.cloud.confirm_copy_save else { return };
        let exp = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|o| o.experience.clone())
            .unwrap_or_default();
        let mut pick: Option<bool> = None;
        egui::Modal::new(egui::Id::new("cloud_copy_save")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.label(egui::RichText::new("This is a local copy").strong());
            ui.label(format!(
                "Team Create is on for {exp}: others may be editing it live. {} this copy replaces the server copy with yours (Roblox's version is checked first).",
                if vt == rustudio_account::VersionType::Published {
                    "Publishing"
                } else {
                    "Saving"
                }
            ));
            ui.horizontal(|ui| {
                let label = if vt == rustudio_account::VersionType::Published {
                    "Publish to Roblox anyway"
                } else {
                    "Save to Roblox anyway"
                };
                if ui.button(label).clicked() {
                    pick = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    pick = Some(false);
                }
            });
        });
        if let Some(go) = pick {
            self.cloud.confirm_copy_save = None;
            if go {
                self.save_cloud(vt, false);
            }
        }
    }

    fn save_error_modal(&mut self, ctx: &egui::Context) {
        let Some(e) = self.cloud.save_error.clone() else { return };
        let mut close = false;
        let mut save_as = false;
        egui::Modal::new(egui::Id::new("cloud_save_error")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.label(egui::RichText::new("Not saved to Roblox").strong());
            ui.label(&e);
            ui.horizontal(|ui| {
                if ui.button("Save to File As…").clicked() {
                    save_as = true;
                }
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
        });
        if close || save_as {
            self.cloud.save_error = None;
        }
        if save_as {
            self.save_as();
        }
    }

    pub fn cloud_windows(&mut self, ctx: &egui::Context) {
        self.cloud_poll(ctx);
        self.collaborate_window(ctx);
        self.conflict_modal(ctx);
        self.copy_save_modal(ctx);
        self.tc_confirm_modal(ctx);
        self.save_error_modal(ctx);
        self.join_modal(ctx);
        self.game_settings_window(ctx);
        self.live_connection_banner_ui(ctx);
        self.cloud.toasts.ui(ctx);
    }

    fn live_connection_banner_ui(&mut self, ctx: &egui::Context) {
        use rustudio_engine::theme;
        let doc_id = self.game.play_saved_doc().map(|d| d.id).unwrap_or(self.game.doc.id);
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let screen = ctx.content_rect();
        let compact = mobile && screen.height() > screen.width();
        let stack_offset = if self.game.is_play_starting() { 42.0 } else { 0.0 };
        let area = egui::Area::new(egui::Id::new("tc_connection_banner"))
            .order(egui::Order::Foreground);
        let area = if mobile {
            let insets = crate::android_bridge::safe_insets_for(ctx);
            let base_y = if compact { 90.0 } else { 52.0 };
            let top_y = screen.min.y + insets[1].max(6.0) + base_y + stack_offset;
            area.anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, top_y))
        } else if self.game.viewport_rect.is_positive() && self.game.viewport_rect.width() > 240.0 {
            let vp = self.game.viewport_rect;
            area.fixed_pos(egui::pos2(vp.center().x, vp.min.y + 12.0 + stack_offset))
                .pivot(egui::Align2::CENTER_TOP)
        } else if let Some(ribbon) = self.hud.ribbon_rect {
            area.fixed_pos(egui::pos2(screen.center().x, ribbon.max.y + 12.0 + stack_offset))
                .pivot(egui::Align2::CENTER_TOP)
        } else {
            area.anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, screen.top() + 56.0 + stack_offset))
        };
        let pill_frame = |fill: egui::Color32, border: egui::Color32| {
            egui::Frame::new()
                .fill(fill)
                .stroke(egui::Stroke::new(1.25, border))
                .corner_radius(egui::CornerRadius::same(16))
                .inner_margin(egui::Margin::symmetric(14, 7))
                .shadow(egui::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(140),
                })
        };
        let max_w = if mobile {
            (screen.width() - 24.0).clamp(220.0, 460.0)
        } else {
            (screen.width() - 32.0).max(260.0)
        };

        if let Some(rec) = self.cloud.live_reconnect.as_ref().filter(|r| r.doc_id == doc_id) {
            let attempt = rec.attempt;
            let in_flight = rec.in_flight;
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            let label = if attempt > 0 {
                format!("Team Create reconnecting ({attempt}/{})…", cloud_ui::MAX_AUTO_RECONNECT_ATTEMPTS)
            } else {
                "Team Create disconnected — reconnecting…".to_string()
            };
            let mut retry_now = false;
            let mut cancel = false;
            area.show(ctx, |ui| {
                ui.set_max_width(max_w);
                pill_frame(
                    egui::Color32::from_rgba_unmultiplied(54, 39, 16, 248),
                    theme::warn(),
                )
                .show(ui, |ui| {
                    let content = |ui: &mut egui::Ui| {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new(label)
                                .color(egui::Color32::from_rgb(255, 240, 208))
                                .strong(),
                        );
                        if !in_flight
                            && ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Retry now")
                                            .size(11.5)
                                            .color(egui::Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(theme::accent())
                                    .corner_radius(10.0),
                                )
                                .clicked()
                        {
                            retry_now = true;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Cancel")
                                        .size(11.5)
                                        .color(egui::Color32::from_rgb(235, 215, 185)),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            cancel = true;
                        }
                    };
                    if compact {
                        ui.horizontal_wrapped(content);
                    } else {
                        ui.horizontal(content);
                    }
                });
            });
            if retry_now {
                if let Some(r) = self.cloud.live_reconnect.as_mut() {
                    r.next_at = rustudio_core::time::Instant::now();
                }
            }
            if cancel {
                self.cloud.drop_live();
                self.cloud.live_banner_dismissed = false;
            }
            return;
        }

        if self.cloud.live.is_none() && !self.cloud.live_banner_dismissed {
            if let Some((_, u, p, reason)) = self.cloud.live_ended.as_ref().filter(|(id, ..)| *id == doc_id).cloned() {
                let mut reconnect = false;
                let mut dismiss = false;
                let label = if compact {
                    "Team Create disconnected · local only"
                } else {
                    "Team Create disconnected — edits are local only"
                };
                area.show(ctx, |ui| {
                    ui.set_max_width(max_w);
                    pill_frame(
                        egui::Color32::from_rgba_unmultiplied(56, 20, 26, 248),
                        theme::error(),
                    )
                    .show(ui, |ui| {
                        let content = |ui: &mut egui::Ui| {
                            ui.label(egui::RichText::new("●").color(theme::error()).size(11.0));
                            ui.label(
                                egui::RichText::new(label)
                                    .color(egui::Color32::from_rgb(255, 232, 234))
                                    .strong(),
                            )
                            .on_hover_text(reason);
                            if u > 0
                                && p > 0
                                && ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("Reconnect")
                                                .size(11.5)
                                                .color(egui::Color32::WHITE)
                                                .strong(),
                                        )
                                        .fill(theme::error())
                                        .corner_radius(10.0),
                                    )
                                    .clicked()
                            {
                                reconnect = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("×")
                                            .size(14.0)
                                            .color(egui::Color32::from_rgb(236, 192, 196)),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("Dismiss")
                                .clicked()
                            {
                                dismiss = true;
                            }
                        };
                        if compact {
                            ui.horizontal_wrapped(content);
                        } else {
                            ui.horizontal(content);
                        }
                    });
                });
                if reconnect {
                    self.request(crate::app::PendingAction::ReconnectTeamCreate(u, p));
                }
                if dismiss {
                    self.cloud.live_banner_dismissed = true;
                }
                return;
            }
        }

        if let Some((id, at)) = self.cloud.live_reconnected_at {
            if id == doc_id && self.cloud.live.as_ref().is_some_and(|l| l.document_id == Some(doc_id)) {
                let elapsed = at.elapsed().as_secs_f32();
                if elapsed >= 4.0 {
                    self.cloud.live_reconnected_at = None;
                    return;
                }
                let opacity = if elapsed < 3.5 { 1.0 } else { 1.0 - (elapsed - 3.5) / 0.5 };
                if elapsed >= 3.5 {
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_secs_f32((3.5 - elapsed).max(0.05)));
                }
                let label = if compact {
                    "Team Create reconnected"
                } else {
                    "Team Create reconnected — edits are syncing live"
                };
                area.interactable(false).show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    ui.set_max_width(max_w);
                    pill_frame(
                        egui::Color32::from_rgba_unmultiplied(18, 48, 28, 246),
                        egui::Color32::from_rgb(76, 195, 114),
                    )
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("●").color(egui::Color32::from_rgb(90, 215, 128)).size(11.0));
                            ui.label(
                                egui::RichText::new(label)
                                    .color(egui::Color32::from_rgb(220, 252, 228))
                                    .strong(),
                            );
                        });
                    });
                });
            }
        }
    }

    pub fn place_loading(&self) -> bool {
        self.cloud.open_jobs > 0 || self.live_join_pending()
    }

    pub fn live_join_pending(&self) -> bool {
        self.cloud
            .live
            .as_ref()
            .is_some_and(|l| l.document_id.is_none())
    }

    fn matches_live_doc(&self, live_doc: Option<u64>) -> bool {
        live_doc == Some(self.game.doc.id)
            || self
                .game
                .play_saved_doc()
                .is_some_and(|d| Some(d.id) == live_doc)
    }

    pub fn live_session_open(&self) -> bool {
        self.cloud
            .live
            .as_ref()
            .is_some_and(|l| self.matches_live_doc(l.document_id))
    }

    pub fn live_team_create_ids(&self) -> Option<(u64, u64)> {
        self.cloud
            .live
            .as_ref()
            .filter(|l| self.matches_live_doc(l.document_id))
            .map(|l| (l.universe, l.place))
    }

    pub fn live_team_create_root_place_id(&self) -> Option<u64> {
        self.cloud
            .live
            .as_ref()
            .filter(|l| self.matches_live_doc(l.document_id))
            .and_then(|l| l.origin.as_ref())
            .map(|o| o.root_place_id)
            .filter(|&id| id > 0)
    }

    pub fn live_status_ui(&mut self, ui: &mut egui::Ui) {
        let Some(live) = self
            .cloud
            .live
            .as_ref()
            .filter(|l| self.matches_live_doc(l.document_id))
        else {
            if let Some(rec) = self
                .cloud
                .live_reconnect
                .as_ref()
                .filter(|r| self.matches_live_doc(Some(r.doc_id)))
            {
                let mut cancel = false;
                let attempt = rec.attempt;
                ui.horizontal(|ui| {
                    let label = if attempt > 0 {
                        format!("● Reconnecting ({attempt}/{})...", cloud_ui::MAX_AUTO_RECONNECT_ATTEMPTS)
                    } else {
                        "● Reconnecting...".into()
                    };
                    ui.label(
                        egui::RichText::new(label)
                            .color(rustudio_engine::theme::warn())
                            .strong(),
                    );
                    if ui.small_button("Cancel").clicked() {
                        cancel = true;
                    }
                });
                if cancel {
                    self.cloud.drop_live();
                    self.info("Cancelled Team Create reconnect");
                }
            }
            return;
        };
        let live_dom = self
            .game
            .play_saved_doc()
            .filter(|d| Some(d.id) == live.document_id)
            .map(|d| &d.dom)
            .unwrap_or(&self.game.doc.dom);
        let collab_count = Self::live_peer_count(live_dom, live);
        let draft_count = live.drafts.ids().count();
        let unsynced = live.unsynced.len();
        let mut disconnect = false;
        ui.horizontal(|ui| {
            let dot = if live.sync_failed || unsynced > 0 {
                rustudio_engine::theme::warn()
            } else {
                egui::Color32::from_rgb(76, 195, 114)
            };
            ui.label(egui::RichText::new("● Live").color(dot).strong());
            if collab_count > 0 {
                ui.label(
                    egui::RichText::new(format!("{collab_count} online"))
                        .small()
                        .color(rustudio_engine::theme::text_dim()),
                );
            }
            if draft_count > 0 {
                ui.label(
                    egui::RichText::new(format!("{draft_count} draft(s)"))
                        .small()
                        .color(rustudio_engine::theme::warn()),
                );
            }
            if ui.small_button("Disconnect").clicked() {
                disconnect = true;
            }
        });
        if disconnect {
            self.cloud.drop_live();
            self.info("Disconnected from live Team Create session");
        }
    }

    pub fn leave_check(&mut self) -> cloud_ui::live_status::Leave {
        let Some(live) = self
            .cloud
            .live
            .as_ref()
            .filter(|l| self.matches_live_doc(l.document_id))
        else {
            let doc = self.game.play_saved_doc().unwrap_or(&self.game.doc);
            return if doc.dirty() {
                cloud_ui::live_status::Leave::Ask {
                    lacking: Vec::new(),
                    note: String::new(),
                }
            } else {
                cloud_ui::live_status::Leave::Free
            };
        };
        let mut lacking = Vec::new();
        if live.drafts.has_unsubmitted() {
            lacking.push("Uncommitted local script drafts".into());
        }
        if !live.script_commits.is_empty() {
            lacking.push("Script commits waiting for server confirmation".into());
        }
        if live.sync_failed || !live.unsynced.is_empty() {
            lacking.push("Some edits could not be synchronized".into());
        }
        if lacking.is_empty() {
            cloud_ui::live_status::Leave::Free
        } else {
            cloud_ui::live_status::Leave::Ask {
                lacking,
                note: "Leaving now will disconnect your live Team Create session.".into(),
            }
        }
    }

    pub fn open_cloud(&mut self, place_id: u64, ver: Option<u64>, copy: bool) {
        self.open_cloud_with_hint(place_id, ver, copy, None);
    }

    pub(crate) fn open_cloud_with_hint(
        &mut self,
        place_id: u64,
        ver: Option<u64>,
        copy: bool,
        hint: Option<crate::start_page::CloudOpenHint>,
    ) {
        self.cloud.open_hint = hint;
        rustudio_account::session::set_place_context(place_id);
        self.request(crate::app::PendingAction::OpenCloud(place_id, ver, copy));
    }

    pub fn perform_open_cloud(&mut self, place_id: u64, ver: Option<u64>, copy: bool) {
        rustudio_account::session::set_place_context(place_id);
        let hint = self.cloud.open_hint.take().filter(|h| h.place_id == place_id);
        self.cloud.open_error = None;
        let session = self
            .game
            .account
            .shared_client()
            .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|cl| cl.session.downloader())));
        let Some(session) = session else {
            self.cloud.open_error = Some("Sign in to Roblox to open cloud places.".into());
            self.game.account.open = true;
            return;
        };
        let ep = self.cloud.endpoints.clone();
        let tx = self.cloud.open_tx.clone();
        let cancel = self.cloud.open_cancel.clone();
        self.cloud.open_jobs += 1;
        if !copy && ver.is_none() {
            self.cloud.join = Some(crate::join_ui::JoinProgress::new(place_id));
        }
        self.info(format!("Opening place {place_id} from Roblox…"));
        wasm_bindgen_futures::spawn_local(async move {
            use std::sync::atomic::Ordering;
            let api = rustudio_account::CloudApi::new(session, ep, None);

            let apply_hint = |origin: &mut rustudio_account::CloudOrigin,
                              h: &crate::start_page::CloudOpenHint| {
                if origin.team_create.is_none() {
                    origin.team_create = h.team_create;
                }
                if origin.experience.is_empty() && !h.name.is_empty() {
                    origin.experience = h.name.clone();
                }
                if (origin.name.is_empty() || origin.name == format!("Place {place_id}"))
                    && !h.name.is_empty()
                {
                    origin.name = h.name.clone();
                }
            };

            let resolved = match api.resolve_place_origin_async(place_id, 0).await {
                Ok(mut origin) => {
                    if let Some(h) = hint.as_ref() {
                        apply_hint(&mut origin, h);
                    }
                    Ok(origin)
                }
                Err(err) => {
                    if let Some(h) = hint.as_ref().filter(|h| h.universe_id != 0) {
                        let mut origin = api
                            .origin_for_universe_async(place_id, h.universe_id, 0)
                            .await
                            .unwrap_or_else(|_| rustudio_account::CloudOrigin {
                                universe_id: h.universe_id,
                                place_id,
                                version: 0,
                                name: if h.name.is_empty() {
                                    format!("Place {place_id}")
                                } else {
                                    h.name.clone()
                                },
                                experience: h.name.clone(),
                                root_place_id: place_id,
                                creator_id: 0,
                                creator_type: rustudio_account::CreatorKind::User,
                                creator_name: String::new(),
                                team_create: h.team_create,
                                local_copy: false,
                            });
                        apply_hint(&mut origin, h);
                        Ok(origin)
                    } else {
                        Err(err)
                    }
                }
            };

            if cancel.load(Ordering::Acquire) {
                let _ = tx.send(cloud_ui::CloudOpenMsg::Done);
                return;
            }

            let mut origin = match resolved {
                Ok(o) => o,
                Err(e) => {
                    let _ = tx.send(cloud_ui::CloudOpenMsg::Failed(format!(
                        "Could not open place {place_id}: {e}"
                    )));
                    let _ = tx.send(cloud_ui::CloudOpenMsg::Done);
                    return;
                }
            };

            if !copy && ver.is_none() && origin.team_create == Some(true) && origin.universe_id != 0 {
                let _ = tx.send(cloud_ui::CloudOpenMsg::TeamCreateFound(origin));
                let _ = tx.send(cloud_ui::CloudOpenMsg::Done);
                return;
            }

            match api.download_place_async(place_id, ver).await {
                Ok((bytes, version)) => {
                    if !cancel.load(Ordering::Acquire) {
                        origin.version = version;
                        origin.local_copy = copy;
                        let _ = tx.send(cloud_ui::CloudOpenMsg::Opened { origin, bytes });
                    }
                }
                Err(e) => {
                    if !cancel.load(Ordering::Acquire) {
                        let _ = tx.send(cloud_ui::CloudOpenMsg::Failed(e.0));
                    }
                }
            }
            let _ = tx.send(cloud_ui::CloudOpenMsg::Done);
        });
    }

    pub fn live_draft_toolbar(&mut self, ui: &mut egui::Ui, reference: Ref) {
        let Some(live) = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return;
        };
        let Some(id) = live.model.server_id(reference) else {
            return;
        };
        let Some(draft) = live.drafts.get(id).cloned() else {
            return;
        };
        let conflict = live.drafts.conflict(id);
        let committing = live.script_commits.values().any(|(script, _, _, _)| *script == id);
        let server = live.drafts.source(id).unwrap_or("").to_string();
        let mut action = 0;
        egui::Frame::NONE
            .fill(rustudio_engine::theme::panel_dark())
            .stroke(egui::Stroke::new(
                1.0,
                if conflict {
                    rustudio_engine::theme::warn()
                } else {
                    rustudio_engine::theme::divider()
                },
            ))
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let dot_col = if conflict {
                        rustudio_engine::theme::warn()
                    } else {
                        rustudio_engine::theme::accent()
                    };
                    ui.label(egui::RichText::new("●").size(10.0).color(dot_col));
                    ui.label(
                        egui::RichText::new(if conflict {
                            "Draft conflicts with a newer server version"
                        } else if draft.submitted {
                            "Draft sent to server"
                        } else {
                            "Uncommitted draft"
                        })
                        .size(12.0)
                        .color(if conflict {
                            rustudio_engine::theme::warn()
                        } else {
                            rustudio_engine::theme::text()
                        }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !committing,
                                egui::Button::new(
                                    egui::RichText::new("Discard")
                                        .size(11.5)
                                        .color(rustudio_engine::theme::text_dim()),
                                ),
                            )
                            .on_hover_text("Revert to the server version")
                            .clicked()
                        {
                            action = 2;
                        }
                        if !draft.submitted {
                            let label = if conflict { "Replace Server" } else { "Commit" };
                            if ui
                                .add_enabled(
                                    !committing,
                                    egui::Button::new(
                                        egui::RichText::new(label)
                                            .size(11.5)
                                            .color(rustudio_engine::theme::text_on(rustudio_engine::theme::accent())),
                                    )
                                    .fill(rustudio_engine::theme::accent()),
                                )
                                .clicked()
                            {
                                action = 1;
                            }
                        }
                    });
                });
            });
        if conflict {
            egui::CollapsingHeader::new("Compare server and draft").show(ui, |ui| {
                ui.columns(2, |cols| {
                    cols[0].label("Server");
                    egui::ScrollArea::both()
                        .id_salt(("server_source_diff", id))
                        .max_height(180.0)
                        .show(&mut cols[0], |ui| {
                            ui.monospace(&server);
                        });
                    cols[1].label("My draft");
                    egui::ScrollArea::both()
                        .id_salt(("draft_source_diff", id))
                        .max_height(180.0)
                        .show(&mut cols[1], |ui| {
                            ui.monospace(&draft.text);
                        });
                });
            });
        }
        if action == 1 {
            let live = self.cloud.live.as_mut().unwrap();
            let result = live.drafts.commit_text(id, conflict).and_then(|text| {
                let inst = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(reference)
                    .ok_or("The script was removed")?;
                let guid = inst.properties.get(&"ScriptGuid".into()).and_then(|v| {
                    if let Variant::String(g) = v {
                        Some(g.clone())
                    } else {
                        None
                    }
                });
                if let (Some(service), Some(guid)) = (live.script_service, guid) {
                    if !live.script_configuration_sent {
                        live.session
                            .send_event(
                                service,
                                "LiveScriptingService".into(),
                                "LiveEditingClientConfiguration".into(),
                                vec![rustudio_net::scripts::client_configuration()],
                            )
                            .map_err(|e| e.to_string())?;
                        live.script_configuration_sent = true;
                    }
                    let request = live.next_script_request;
                    live.next_script_request = live
                        .next_script_request
                        .checked_add(1)
                        .ok_or("Script request counter exhausted")?;
                    let base = live
                        .drafts
                        .source(id)
                        .ok_or("The server source is unavailable")?;
                    let args = rustudio_net::scripts::replace(request as i64, &guid, base, &text);
                    live.session
                        .send_event(
                            service,
                            "LiveScriptingService".into(),
                            "SendAtomicOperation".into(),
                            args,
                        )
                        .map_err(|e| e.to_string())?;
                    live.script_commits.insert(
                        request,
                        (id, rustudio_core::time::Instant::now(), text, false),
                    );
                    Ok(true)
                } else {
                    live.session
                        .send_property(
                            id,
                            inst.class.to_string(),
                            "Source".into(),
                            rustudio_net::replicator::PropValue::String(text),
                        )
                        .map_err(|e| e.to_string())?;
                    live.drafts.submitted(id);
                    Ok(false)
                }
            });
            match result {
                Ok(true) => self.info("Waiting for the server to confirm the script commit"),
                Ok(false) => self.info("Script draft sent; its recovery copy is retained"),
                Err(error) => self.error(error),
            }
        } else if action == 2 {
            let source = self
                .cloud
                .live
                .as_mut()
                .and_then(|live| live.model.server_id(reference).and_then(|id| live.drafts.discard(id)));
            if let Some(source) = source {
                self.game
                    .doc
                    .set_prop_live(reference, rbx_dom_weak::ustr("Source"), Variant::String(source));
                self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
                self.info("Restored server version of script");
            }
        }
    }

    pub fn live_script_has_draft(&self, reference: Ref) -> Option<bool> {
        let live = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))?;
        let id = live.model.server_id(reference)?;
        Some(live.drafts.get(id).is_some_and(|d| !d.submitted))
    }

    pub fn live_script_base_source(&self, reference: Ref) -> Option<String> {
        let live = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))?;
        let id = live.model.server_id(reference)?;
        live.drafts.source(id).map(str::to_string)
    }

    pub fn disconnect_live_session(&mut self) {
        self.cloud.drop_live();
    }

    /// Registers an open script tab with `LiveScriptingService` (Jupiter OT) or
    /// `VersionControlService` (Drafts), plus `RemoteCursorService` and collaborator status.
    pub fn live_script_opened(&mut self, reference: Ref) {
        let collab_editing = self.live_collab_editing_enabled();
        let Some((guid, current_source)) = self.game.doc.dom.get_by_ref(reference).and_then(|i| {
            if !matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                return None;
            }
            let guid = match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                Some(Variant::String(g)) if !g.is_empty() => g.clone(),
                _ => return None,
            };
            let src = match i.properties.get(&rbx_dom_weak::ustr("Source")) {
                Some(Variant::String(s)) => s.clone(),
                _ => String::new(),
            };
            Some((guid, src))
        }) else {
            return;
        };
        let Some(live) = self
            .cloud
            .live
            .as_mut()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return;
        };
        let Some(_server_id) = live.model.server_id(reference) else {
            return;
        };
        if !collab_editing {
            if !live.live_ot_sessions.contains_key(&reference) {
                if let Some(service) = live.script_service {
                    if Self::ensure_live_scripting_config_sent(live).is_ok() {
                        let sid = live.next_ot_session_id;
                        live.next_ot_session_id = live.next_ot_session_id.saturating_add(1);
                        let mut client =
                            rustudio_net::jupiter::JupiterClient::new(sid, guid.clone());
                        client.text = current_source;
                        if live
                            .session
                            .send_event(
                                service,
                                "LiveScriptingService".into(),
                                "BeginEdit".into(),
                                rustudio_net::scripts::begin_edit(i64::from(sid), &guid),
                            )
                            .is_ok()
                        {
                            live.ot_by_session_id.insert(sid, reference);
                            live.live_ot_sessions.insert(reference, client);
                        }
                    }
                }
                if let Some(rcs) = live.remote_cursor_service {
                    let _ = live.session.send_event(
                        rcs,
                        "RemoteCursorService".into(),
                        "RequestAllRemoteCursorPositionForScript".into(),
                        rustudio_net::scripts::remote_cursor_request_all(&guid),
                    );
                }
            }
            Self::send_collab_status(live, 2);
        } else {
            if live.vc_editing_scripts.insert(guid.clone()) {
                if let Some(vc) = live.version_control_service {
                    let _ = live.session.send_event(
                        vc,
                        "VersionControlService".into(),
                        "ScriptStartEdit".into(),
                        rustudio_net::scripts::version_control_start_edit(&guid),
                    );
                }
            }
            Self::send_collab_status(live, 3);
        }
    }

    /// Ends live scripting / draft editing notifications when a script tab closes.
    pub fn live_script_closed(&mut self, reference: Ref) {
        let guid = self.game.doc.dom.get_by_ref(reference).and_then(|i| {
            match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                Some(Variant::String(g)) if !g.is_empty() => Some(g.clone()),
                _ => None,
            }
        });
        let Some(live) = self
            .cloud
            .live
            .as_mut()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return;
        };
        if let Some(client) = live.live_ot_sessions.remove(&reference) {
            live.ot_by_session_id.remove(&client.session_id);
            live.remote_cursors.remove(&reference);
            live.last_remote_cursor_sent.remove(&reference);
            if let Some(rcs) = live.remote_cursor_service {
                let clear_payload =
                    rustudio_net::jupiter::encode_remote_cursor(&[], client.timestamps());
                let _ = live.session.send_event(
                    rcs,
                    "RemoteCursorService".into(),
                    "UpdateClientRemoteCursorPosition".into(),
                    rustudio_net::scripts::remote_cursor_update(&client.script_guid, clear_payload),
                );
            }
            if let Some(service) = live.script_service {
                let _ = live.session.send_event(
                    service,
                    "LiveScriptingService".into(),
                    "EndEdit".into(),
                    rustudio_net::scripts::end_edit(i64::from(client.session_id)),
                );
            }
        }
        if let Some(g) = guid {
            if live.vc_editing_scripts.remove(&g) {
                if let Some(vc) = live.version_control_service {
                    let _ = live.session.send_event(
                        vc,
                        "VersionControlService".into(),
                        "ScriptStopEdit".into(),
                        rustudio_net::scripts::version_control_stop_edit(&g),
                    );
                }
            }
        }
        if live.live_ot_sessions.is_empty() && live.vc_editing_scripts.is_empty() {
            Self::send_collab_status(live, 1);
        }
    }

    /// Remote collaborators' cursor/selection overlays for an open script tab.
    pub fn live_script_remote_cursors(
        &self,
        reference: Ref,
    ) -> Vec<(String, [f32; 3], Vec<rustudio_net::jupiter::CursorSpan>)> {
        let Some(live) = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return Vec::new();
        };
        let Some(list) = live.remote_cursors.get(&reference) else {
            return Vec::new();
        };
        let own_last = live.last_remote_cursor_sent.get(&reference).map(|(k, _)| *k);
        let mut out = Vec::new();
        for uc in list {
            if uc.cursors.is_empty() {
                continue;
            }
            let uid = uc.owner_user_id.max(0) as u64;
            if uid > 0 && Some(uid) == live.owner_user {
                let matches_own = uc.cursors.first().is_some_and(|c| {
                    own_last == Some((c.anchor_line, c.anchor_col, c.pos_line, c.pos_col))
                });
                if matches_own {
                    continue;
                }
            }
            let name = if !uc.player_name.is_empty() {
                uc.player_name.clone()
            } else {
                format!("User {uid}")
            };
            let color = self.collaborator_color_for_user(live, uid);
            out.push((name, color, uc.cursors.clone()));
        }
        out
    }

    /// Broadcasts the local caret/selection to peers via `RemoteCursorService`
    /// (throttled in Live Scripting mode).
    pub fn live_script_cursor_moved(
        &mut self,
        reference: Ref,
        anchor_line: usize,
        anchor_col: usize,
        pos_line: usize,
        pos_col: usize,
    ) {
        if self.live_collab_editing_enabled() {
            return;
        }
        let Some(guid) = self.game.doc.dom.get_by_ref(reference).and_then(|i| {
            match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                Some(Variant::String(g)) if !g.is_empty() => Some(g.clone()),
                _ => None,
            }
        }) else {
            return;
        };
        let Some(live) = self
            .cloud
            .live
            .as_mut()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return;
        };
        let Some(rcs) = live.remote_cursor_service else {
            return;
        };
        let key = (anchor_line, anchor_col, pos_line, pos_col);
        if let Some((prev, at)) = live.last_remote_cursor_sent.get(&reference) {
            if *prev == key || at.elapsed() < rustudio_core::time::Duration::from_millis(80) {
                return;
            }
        }
        let ts = live
            .live_ot_sessions
            .get(&reference)
            .map(|c| c.timestamps())
            .unwrap_or_default();
        let payload = rustudio_net::jupiter::encode_remote_cursor(
            &[rustudio_net::jupiter::CursorSpan {
                anchor_line,
                anchor_col,
                pos_line,
                pos_col,
            }],
            ts,
        );
        if live
            .session
            .send_event(
                rcs,
                "RemoteCursorService".into(),
                "UpdateClientRemoteCursorPosition".into(),
                rustudio_net::scripts::remote_cursor_update(&guid, payload),
            )
            .is_ok()
        {
            live.last_remote_cursor_sent
                .insert(reference, (key, rustudio_core::time::Instant::now()));
        }
    }

    pub fn live_peer_selecting(&self, reference: Ref) -> Option<(String, [f32; 3])> {
        let live = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))?;
        let sid = live.model.server_id(reference)?;
        for (&pid, sel) in &live.selections {
            if Some(pid) == live.own_player || !sel.contains(&sid) {
                continue;
            }
            let uid = live.players.get(&pid).copied().unwrap_or(0);
            if Some(uid) == live.owner_user {
                continue;
            }
            let player_inst = live
                .model
                .reference(pid)
                .and_then(|r| self.game.doc.dom.get_by_ref(r));
            if player_inst.is_some_and(|p| {
                matches!(
                    p.properties.get(&rbx_dom_weak::ustr("CloudEditPlayerActive")),
                    Some(rbx_types::Variant::Bool(false))
                )
            }) {
                continue;
            }
            let name = player_inst
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("Collaborator {uid}"));
            let color = live
                .collaborators
                .iter()
                .filter_map(|&r| self.game.doc.dom.get_by_ref(r))
                .find(|c| {
                    matches!(
                        c.properties.get(&rbx_dom_weak::ustr("UserId")),
                        Some(rbx_types::Variant::Int64(u)) if *u as u64 == uid
                    )
                })
                .and_then(|c| match c.properties.get(&rbx_dom_weak::ustr("CollaboratorColor3")) {
                    Some(rbx_types::Variant::Color3(col)) => Some([col.r, col.g, col.b]),
                    _ => None,
                })
                .unwrap_or([80.0 / 255.0, 190.0 / 255.0, 1.0]);
            return Some((name, color));
        }
        None
    }

    pub fn drafts_panel_ui(&mut self, ui: &mut egui::Ui) {
        let (live_active, entries) = if let Some(live) = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        {
            let mut list = Vec::new();
            let mut ids: Vec<u64> = live.drafts.ids().collect();
            ids.sort_unstable();
            for sid in ids {
                let Some(draft) = live.drafts.get(sid) else {
                    continue;
                };
                let server_source = live.drafts.source(sid).unwrap_or("").to_string();
                let script_ref = live
                    .model
                    .reference(sid)
                    .filter(|r| self.game.doc.dom.get_by_ref(*r).is_some());
                let (name, full_path, class_name, script_guid, deleted_on_server) =
                    if let Some(r) = script_ref {
                        let inst = self.game.doc.dom.get_by_ref(r).unwrap();
                        let guid = match inst.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                            Some(rbx_types::Variant::String(g)) => g.clone(),
                            _ => String::new(),
                        };
                        (
                            inst.name.clone(),
                            crate::live_sync::path(&self.game.doc, r),
                            inst.class.to_string(),
                            guid,
                            false,
                        )
                    } else {
                        (
                            format!("Script #{sid}"),
                            format!("Deleted script #{sid}"),
                            "Script".to_string(),
                            String::new(),
                            true,
                        )
                    };
                let status = if deleted_on_server {
                    crate::drafts_panel::DraftEntryStatus::DeletedOnServer
                } else if live.drafts.conflict(sid) {
                    crate::drafts_panel::DraftEntryStatus::Conflict
                } else if draft.submitted {
                    crate::drafts_panel::DraftEntryStatus::Submitted
                } else {
                    crate::drafts_panel::DraftEntryStatus::Modified
                };
                list.push(crate::drafts_panel::DraftEntry {
                    script_ref,
                    server_id: sid,
                    script_guid,
                    name,
                    full_path,
                    class_name,
                    status,
                    base_source: draft.base.clone(),
                    draft_source: draft.text.clone(),
                    server_source,
                    peer_editors: Vec::new(),
                });
            }
            (true, list)
        } else {
            (false, Vec::new())
        };
        let collab_editing = self.live_collab_editing_enabled();
        let actions = crate::drafts_panel::drafts_panel_ui(
            ui,
            &mut self.cloud.drafts_panel,
            &entries,
            live_active,
            collab_editing,
        );
        for action in actions {
            match action {
                crate::drafts_panel::DraftsAction::OpenScript(r) => {
                    self.open_script.push(r);
                }
                crate::drafts_panel::DraftsAction::Commit(ids) => {
                    for sid in ids {
                        let r = self
                            .cloud
                            .live
                            .as_ref()
                            .and_then(|l| l.model.reference(sid));
                        if let Some(r) = r {
                            self.live_commit_script_by_ref(r, false);
                        }
                    }
                }
                crate::drafts_panel::DraftsAction::CommitReplacing(sid) => {
                    let r = self
                        .cloud
                        .live
                        .as_ref()
                        .and_then(|l| l.model.reference(sid));
                    if let Some(r) = r {
                        self.live_commit_script_by_ref(r, true);
                    }
                }
                crate::drafts_panel::DraftsAction::Discard(ids) => {
                    for sid in ids {
                        let restored = self
                            .cloud
                            .live
                            .as_mut()
                            .and_then(|l| l.drafts.discard(sid).map(|s| (l.model.reference(sid), s)));
                        if let Some((Some(r), text)) = restored {
                            self.game.doc.set_prop_live(
                                r,
                                rbx_dom_weak::ustr("Source"),
                                Variant::String(text),
                            );
                            self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
                        }
                    }
                }
                crate::drafts_panel::DraftsAction::Restore(_) => {}
            }
        }
    }

    fn live_commit_script_by_ref(&mut self, reference: Ref, replace_conflict: bool) {
        let Some(live) = self
            .cloud
            .live
            .as_mut()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return;
        };
        let Some(id) = live.model.server_id(reference) else {
            return;
        };
        let conflict = live.drafts.conflict(id);
        if conflict && !replace_conflict {
            return;
        }
        let result = live.drafts.commit_text(id, conflict).and_then(|text| {
            let inst = self
                .game
                .doc
                .dom
                .get_by_ref(reference)
                .ok_or("The script was removed")?;
            let guid = inst.properties.get(&"ScriptGuid".into()).and_then(|v| {
                if let Variant::String(g) = v {
                    Some(g.clone())
                } else {
                    None
                }
            });
            if let (Some(service), Some(guid)) = (live.script_service, guid) {
                if !live.script_configuration_sent {
                    live.session
                        .send_event(
                            service,
                            "LiveScriptingService".into(),
                            "LiveEditingClientConfiguration".into(),
                            vec![rustudio_net::scripts::client_configuration()],
                        )
                        .map_err(|e| e.to_string())?;
                    live.script_configuration_sent = true;
                }
                let request = live.next_script_request;
                live.next_script_request = live
                    .next_script_request
                    .checked_add(1)
                    .ok_or("Script request counter exhausted")?;
                let base = live
                    .drafts
                    .source(id)
                    .ok_or("The server source is unavailable")?;
                let args = rustudio_net::scripts::replace(request as i64, &guid, base, &text);
                live.session
                    .send_event(
                        service,
                        "LiveScriptingService".into(),
                        "SendAtomicOperation".into(),
                        args,
                    )
                    .map_err(|e| e.to_string())?;
                live.script_commits.insert(
                    request,
                    (id, rustudio_core::time::Instant::now(), text, false),
                );
                Ok(true)
            } else {
                live.session
                    .send_property(
                        id,
                        inst.class.to_string(),
                        "Source".into(),
                        rustudio_net::replicator::PropValue::String(text),
                    )
                    .map_err(|e| e.to_string())?;
                live.drafts.submitted(id);
                Ok(false)
            }
        });
        match result {
            Ok(true) => self.info("Waiting for the server to confirm the script commit"),
            Ok(false) => self.info("Script draft sent; its recovery copy is retained"),
            Err(error) => self.error(error),
        }
    }

    pub(crate) fn mcp_live_activity(&self) -> Option<WebLiveActivity> {
        let live = self.cloud.live.as_ref()?;
        Some(WebLiveActivity {
            joined: live.document_id == Some(self.game.doc.id),
            last_sent: Some(live.last_activity),
            pending_commits: live.script_commits.len(),
            unsynced: live.unsynced.len(),
            sync_failed: live.sync_failed,
        })
    }

    pub(crate) fn mcp_live_drafts(&self) -> Vec<Ref> {
        let Some(live) = self.cloud.live.as_ref().filter(|l| l.document_id == Some(self.game.doc.id)) else {
            return Vec::new();
        };
        self.game
            .doc
            .dom
            .descendants()
            .filter(|i| matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript"))
            .map(|i| i.referent())
            .filter(|r| live.model.server_id(*r).is_some_and(|id| live.drafts.get(id).is_some()))
            .collect()
    }

    pub(crate) fn mcp_live_status(&self) -> serde_json::Value {
        use serde_json::json;
        let Some(live) = self.cloud.live.as_ref() else {
            return json!({ "state": "none", "note": "This tab has no Team Create session (join_team_create opens one)." });
        };
        let joined = live.document_id == Some(self.game.doc.id);
        let collab_editing = self.live_collab_editing_enabled();
        let state = match live.document_id {
            None => "joining",
            Some(_) if joined => "connected",
            Some(_) => "connected (another document is shown)",
        };
        let path = |r: Ref| crate::mcp::tree::path(&self.game.doc, r);
        let drafts: Vec<serde_json::Value> = self
            .mcp_live_drafts()
            .into_iter()
            .filter_map(|r| {
                let id = live.model.server_id(r)?;
                let d = live.drafts.get(id)?;
                Some(json!({ "path": path(r), "submitted": d.submitted, "conflict": live.drafts.conflict(id), "rejected": d.rejected }))
            })
            .collect();
        let commits: Vec<serde_json::Value> = live
            .script_commits
            .values()
            .map(|(id, at, _, _)| {
                json!({
                    "script": live.labels.get(id).cloned().or_else(|| live.model.reference(*id).map(path)).unwrap_or_else(|| format!("server #{id}")),
                    "seconds": at.elapsed().as_secs_f32()
                })
            })
            .collect();
        json!({
            "state": state,
            "universe_id": live.universe,
            "place_id": live.place,
            "place_name": live.origin.as_ref().map(|o| o.name.clone()),
            "script_editing_mode": if collab_editing { "drafts" } else { "live" },
            "collaborative_editing": collab_editing,
            "instances": live.model.instance_count(),
            "sync_failed": live.sync_failed,
            "unsynced": live.unsynced,
            "drafts": drafts,
            "pending_commits": commits,
        })
    }

    pub(crate) fn mcp_commit_draft(&mut self, reference: Ref) -> Result<String, String> {
        let collab_editing = self.live_collab_editing_enabled();
        let is_script = self
            .game
            .doc
            .class_of(reference)
            .is_some_and(|c| rustudio_core::doc::is_a(c.as_str(), "LuaSourceContainer"));
        let Some(live) = self.cloud.live.as_ref().filter(|l| l.document_id == Some(self.game.doc.id)) else {
            return Err("This tab isn't in a live Team Create session".into());
        };
        if !is_script {
            return Err("That instance isn't a script".into());
        }
        let Some(id) = live.model.server_id(reference) else {
            return Err("That script isn't on the Team Create server yet".into());
        };
        let Some(d) = live.drafts.get(id) else {
            if live.script_commits.values().any(|(script, _, _, _)| *script == id) {
                return Ok(if collab_editing {
                    "a commit is already waiting for the server".into()
                } else {
                    "Live Scripting is active; update already sent and waiting for the server".into()
                });
            }
            if !collab_editing {
                return Ok("Live Scripting is active; script edits sync automatically without drafts".into());
            }
            return Err("That script has no draft".into());
        };
        if d.submitted {
            return Ok("already sent".into());
        }
        if live.script_commits.values().any(|(script, _, _, _)| *script == id) {
            return Ok("a commit is already waiting for the server".into());
        }
        self.live_commit_script_by_ref(reference, true);
        Ok("commit sent; waiting for the server".into())
    }

    pub(crate) fn discard_live_draft(&mut self, reference: Ref) {
        let Some(live) = self.cloud.live.as_mut().filter(|l| l.document_id == Some(self.game.doc.id)) else {
            return;
        };
        let Some(id) = live.model.server_id(reference) else { return };
        if let Some(base) = live.drafts.discard(id) {
            self.game.doc.set_props(
                "Discard live draft (MCP)",
                vec![(reference, rbx_dom_weak::ustr("Source"), Variant::String(base.clone()))],
                None,
            );
            if let Some(buf) = self.scripts.bufs.get_mut(&reference) {
                buf.text = base;
            }
        }
    }

    pub fn file_sync_top_button_width(&self, _ui: &egui::Ui, _compact: bool) -> f32 { 0.0 }
    pub fn file_sync_top_button(&mut self, _ui: &mut egui::Ui, _compact: bool) {}
    pub fn file_sync_panel_ui(&mut self, ui: &mut egui::Ui) {
        ui.centered_and_justified(|ui| {
            ui.label("File Sync is available in the desktop app.");
        });
    }
    pub fn file_sync_tick(&mut self) {}
    pub fn file_sync_open_external(&mut self) {}

    pub fn open_export_dialog(&mut self) {}
    pub fn open_settings_dialog(&mut self) {}

    pub fn ui_shots_tick(&mut self, _ctx: &egui::Context) {}

    fn with_web_game_host(&mut self, play: impl FnOnce(&mut crate::game::Game, &mut dyn crate::game::GameHost)) {
        struct WebGameHost<'a> {
            plugins: &'a mut crate::plugin_host::PluginHost,
            explorer: &'a mut crate::explorer::ExplorerState,
            drag: &'a mut Option<crate::viewport::GizmoDrag>,
        }
        impl crate::game::GameHost for WebGameHost<'_> {
            fn document_changed(&mut self, doc: &rustudio_core::doc::Document) {
                self.explorer.expand_defaults(doc);
                *self.drag = None;
            }
            fn load_plugins(&mut self, runtime: &rustudio_engine::runtime::Runtime) {
                if let Some((args, _)) = &self.plugins.playtest {
                    if let Err(err) = rustudio_engine::runtime::domains::testing::set_test_args(&runtime.lua, args) {
                        if let Some(mut world) = runtime.world_mut() {
                            world.output.push((rustudio_core::log::Level::Error, err.to_string()));
                        }
                    }
                }
                self.plugins.load_into_play(runtime);
            }
            fn unload_plugins(&mut self, runtime: &rustudio_engine::runtime::Runtime) {
                self.plugins.unload_from_play(runtime);
            }
            fn plugin_pins(&self, lua: &mlua::Lua) -> std::collections::HashSet<Ref> {
                crate::plugin_host::vm::pinned(lua)
            }
            fn keep_play_layout(
                &self,
                old: &std::collections::HashMap<Ref, rustudio_engine::gui::GuiBox>,
                new: &mut std::collections::HashMap<Ref, rustudio_engine::gui::GuiBox>,
            ) {
                crate::plugin_host::widgets_ui::keep_play_layout(old, new);
            }
            fn end_test(&mut self, value: String, log: &[rustudio_core::log::LogLine]) {
                if let Some((_, completion)) = self.plugins.playtest.take() {
                    let _ = completion.set(Ok(value));
                    return;
                }
                rustudio_engine::runtime::domains::testing::report_test_run(&value, log);
            }
        }
        let mut host = WebGameHost {
            plugins: &mut self.plugins,
            explorer: &mut self.explorer,
            drag: &mut self.drag,
        };
        play(&mut self.game, &mut host);
        self.flush_output_changes();
    }

    pub fn poll_play_start(&mut self) -> bool {
        false
    }

    pub fn start_play(&mut self, mode: rustudio_engine::runtime::RunMode) {
        if self.game.is_playing() {
            return;
        }
        let clear_output = rustudio_core::rustudio_settings::studio_flag(
            "Studio",
            "Clear Output On Start",
            true,
        );
        let live_ids = self.live_team_create_ids();
        if let Some(place) = live_ids
            .map(|(_, p)| p)
            .or_else(|| self.game.doc.cloud.as_ref().map(|c| c.place_id))
            .filter(|&p| p != 0)
        {
            rustudio_account::session::set_place_context(place);
        }
        if rustudio_core::rustudio_settings::mobile_ui() {
            // Reclaim Edit-mode loose CPU pixel copies and raw downloaded asset
            // bytes before Play clones the Server & Client DataModels + Luau VMs.
            self.game.textures.evict_all_loose();
            self.game.assets.trim_memory();
            rustudio_core::studio_vfs::trim_rbx_assets(8 * 1024 * 1024);
        }
        self.flush_pending_asset_retries_for_play();
        if mode == rustudio_engine::runtime::RunMode::Play {
            self.game
                .account
                .refresh_avatar_if_stale(std::time::Duration::from_secs(15));
        }
        self.weld_place = None;
        self.release_anim_editor_for_play();
        self.plugins.stop_edit_audio_vm_state();
        self.with_web_game_host(|game, host| game.start_play(mode, host, clear_output, live_ids));
    }

    pub fn start_play_multi(&mut self, client_count: usize) {
        if self.game.is_playing() {
            return;
        }
        let clear_output = rustudio_core::rustudio_settings::studio_flag(
            "Studio",
            "Clear Output On Start",
            true,
        );
        let live_ids = self.live_team_create_ids();
        self.flush_pending_asset_retries_for_play();
        self.game
            .account
            .refresh_avatar_if_stale(std::time::Duration::from_secs(15));
        self.weld_place = None;
        self.release_anim_editor_for_play();
        self.plugins.stop_edit_audio_vm_state();
        let count = client_count.min(8);
        let default_hq = self.ui.play_clients_default_hq;
        self.with_web_game_host(|game, host| {
            game.start_play_multi(count, host, clear_output, live_ids);
            if game.render_state.is_some() {
                if let Some(s) = game.play.as_mut() {
                    s.multi_window = true;
                    s.showing = rustudio_engine::runtime::Side::Server;
                    s.focused_client = (count > 0).then_some(0);
                    s.default_full_quality = default_hq;
                    if default_hq {
                        s.server_full_quality = true;
                        for w in &mut s.client_windows {
                            w.full_quality = true;
                        }
                    }
                }
            }
        });
    }

    pub fn add_play_client(&mut self) -> Option<usize> {
        let mut added = None;
        let default_hq = self.ui.play_clients_default_hq;
        self.with_web_game_host(|game, host| {
            if let Some(s) = game.play.as_mut() {
                s.default_full_quality = default_hq;
            }
            added = game.add_play_client(host);
            if let (Some(idx), Some(s)) = (added, game.play.as_mut()) {
                if let Some(w) = s.client_windows.get_mut(idx) {
                    w.full_quality = default_hq;
                }
            }
        });
        added
    }

    pub fn remove_play_client(&mut self, idx: usize) -> bool {
        let mut removed = false;
        self.with_web_game_host(|game, host| {
            removed = game.remove_play_client(idx, host);
        });
        removed
    }

    pub(crate) fn start_plugin_playtest(
        &mut self,
        mode: rustudio_engine::runtime::RunMode,
        args: String,
        completion: crate::plugin_host::PlaytestCompletion,
    ) {
        if self.game.is_playing() || self.plugins.playtest.is_some() {
            let _ = completion.set(Err("A playtest is already running".into()));
            return;
        }
        if self.place_loading() {
            let _ = completion.set(Err("The place is still loading".into()));
            return;
        }
        self.plugins.playtest = Some((args, completion));
        self.start_play(mode);
        if !self.game.is_playing() {
            if let Some((_, completion)) = self.plugins.playtest.take() {
                let _ = completion.set(Err("Could not start the playtest".into()));
            }
        }
    }

    fn finish_stopped_plugin_playtest(&mut self) {
        if !self.game.is_playing() {
            if let Some((_, completion)) = self.plugins.playtest.take() {
                let _ = completion.set(Ok("null".into()));
            }
        }
    }

    pub fn stop_play(&mut self) {
        self.with_web_game_host(|game, host| game.stop_play(host));
        self.flush_pending_asset_retries_for_play();
        self.weld_place = None;
        self.release_anim_editor_for_play();
        self.plugins.stop_edit_audio_vm_state();
        self.finish_stopped_plugin_playtest();
        if rustudio_core::rustudio_settings::mobile_ui() {
            self.game.textures.evict_all_loose();
            self.game.assets.trim_memory();
            rustudio_core::studio_vfs::trim_rbx_assets(8 * 1024 * 1024);
        }
    }

    pub fn play_tick(&mut self, ctx: &egui::Context, dt: f32) {
        let (no_ui, shift) = (self.harness.run.no_ui, self.harness.run.input.shift);
        self.with_web_game_host(|game, host| game.play_tick(ctx, dt, host, no_ui, shift));
        self.finish_close();
        self.finish_stopped_plugin_playtest();
    }

    pub fn play_tick_hidden(&mut self, dt: f32) {
        let no_ui = self.harness.run.no_ui;
        self.with_web_game_host(|game, host| game.play_tick_hidden(dt, host, no_ui));
        self.finish_close();
        self.finish_stopped_plugin_playtest();
    }

    /// Stop as the Stop button / Shift+F5 / MCP `stop`: begins BindToClose
    /// shutdown; a second Stop while closing ends the session immediately.
    pub fn request_stop(&mut self) {
        if !self.game.is_playing() {
            return;
        }
        self.with_web_game_host(|game, host| game.request_stop(host));
        if !self.game.is_playing() {
            self.stop_play();
        } else {
            self.finish_close();
        }
    }

    fn finish_close(&mut self) {
        if self.game.close_finished() {
            self.stop_play();
        }
    }

    pub fn show_play_side(&mut self, side: rustudio_engine::runtime::Side) {
        self.with_web_game_host(|game, host| game.show_play_side(side, host));
    }

    pub fn show_play_client(&mut self, client_idx: usize) {
        self.with_web_game_host(|game, host| game.show_play_client(client_idx, host));
    }
}
