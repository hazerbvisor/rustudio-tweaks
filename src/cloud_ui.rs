//! Places stored on Roblox (docs/MECHANICS.md, round 27), the way Studio opens
//! them: File > Open from Roblox (Recent, My Experiences, Group Experiences,
//! Shared with Me, a place ID or link), a version picker, the download
//! cache that reopens a place offline, the document's cloud origin, Save to
//! Roblox / Publish with the version check against the server, and the
//! Team Create status. Network work runs on threads (as account_ui.rs);
//! results come back over a channel and are polled each frame.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use egui::RichText;
use rustudio_account::cloud::{CloudPlace, GroupInfo, RecentPlace, VersionInfo};
use rustudio_account::{
    open_mode, parse_place_ref, CloudApi, CloudOrigin, OpenMode, Endpoints, Experience, ExperienceSource, PlaceCache,
    SaveOutcome, TeamCreateStatus, VersionType,
};

use crate::app::{Editor, Level, PendingAction};
use rustudio_core::doc::{DocKind, Document};
use rustudio_engine::theme;

type Listing = Option<Result<Vec<Experience>, String>>;

/// An experience list that loads a page at a time.
#[derive(Default)]
pub(crate) struct Paged {
    pub list: Listing,
    pub page: u32,
    pub more: bool,
    pub loading: bool,
    /// `list` is the last session's first page (the Start Page's disk
    /// cache), shown until page 0 arrives and replaces it.
    pub refreshing: bool,
}

impl Paged {
    pub fn fresh() -> Paged {
        Paged { list: Some(Ok(Vec::new())), more: true, ..Default::default() }
    }

    /// The page to ask for next, marking it as on its way; None while one
    /// is on its way or when there are no more.
    pub fn next_page(&mut self) -> Option<u32> {
        if self.loading || !self.more {
            return None;
        }
        self.loading = true;
        Some(self.page)
    }

    /// Adds an arrived page. One from before a Refresh has the wrong number
    /// and is dropped.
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
            // The cached page stays when the refresh fails (offline).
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

/// Builds the API for a job (the self-test swaps in a mock server's).
pub type ApiFactory = Arc<dyn Fn() -> Option<CloudApi> + Send + Sync>;

/// Summary of one live collaborator peer in an active Team Create session.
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

impl PickerTab {
    const ALL: [PickerTab; 4] = [PickerTab::Recent, PickerTab::Mine, PickerTab::Groups, PickerTab::Shared];

    pub fn parse(s: &str) -> Option<PickerTab> {
        Some(match s.to_ascii_lowercase().as_str() {
            "recent" => PickerTab::Recent,
            "mine" | "my" => PickerTab::Mine,
            "groups" | "group" => PickerTab::Groups,
            "shared" => PickerTab::Shared,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            PickerTab::Recent => "Recent",
            PickerTab::Mine => "My Experiences",
            PickerTab::Groups => "Group Experiences",
            PickerTab::Shared => "Shared with Me",
        }
    }
}

/// A place downloaded (or read from the cache), ready to become the document.
pub struct Opened {
    pub origin: CloudOrigin,
    pub bytes: Vec<u8>,
    /// Why the cached copy was used instead of Roblox's, if it was.
    pub offline: Option<String>,
    pub cache_file: Option<std::path::PathBuf>,
}

enum Msg {
    Log(Level, String),
    Page(ExperienceSource, u32, Result<(Vec<Experience>, bool), String>),
    Groups(Result<Vec<GroupInfo>, String>),
    Places(u64, Result<Vec<CloudPlace>, String>),
    Icon(u64, egui::ColorImage),
    Versions(u64, Result<Vec<VersionInfo>, String>),
    Opened(Box<Opened>),
    OpenFailed(String),
    /// Team Create is on: Studio would join, not download.
    TeamCreateOn(Box<CloudOrigin>),
    Status(u64, TeamCreateStatus),
    SaveFinished(SaveJob, Result<SaveOutcome, String>),
    AnnotationUserNames(Vec<(u64, String)>),
    Done,
}

/// The newer server version that stopped a save, and what was being done.
#[derive(Debug, Clone, Copy)]
pub struct Conflict {
    pub opened: u64,
    pub server: u64,
    pub vt: VersionType,
}

struct SaveJob {
    document: u64,
    revision: u64,
    universe: u64,
    place: u64,
    vt: VersionType,
    from_dialog: bool,
    is_save_as: bool,
    relink: bool,
    source_place_name: String,
    origin: Option<CloudOrigin>,
}

/// Formats Studio's exact purple `MESSAGE_SYSTEM` Output line on a successful
/// Save to Roblox / Publish to Roblox.
fn format_cloud_save_message(
    vt: VersionType,
    place_name: &str,
    game_name: &str,
    is_save_as: bool,
    still_editing: Option<&str>,
) -> String {
    let publish = vt == VersionType::Published;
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

/// Formats Studio's exact purple `MESSAGE_SYSTEM` Output line when a cloud
/// publish or save fails.
fn format_cloud_save_failed(vt: VersionType, place_name: &str) -> String {
    if vt == VersionType::Published {
        format!("{place_name} publish failed.")
    } else {
        format!("{place_name} save failed.")
    }
}

struct LiveSave {
    revision: u64,
    vt: VersionType,
    from_dialog: bool,
    sent: Option<std::time::Instant>,
}

/// One Team Create edit that did not reach the server.
pub(crate) struct UnsyncedEdit {
    pub(crate) reference: Option<rbx_types::Ref>,
    pub(crate) path: Option<String>,
    pub(crate) message: String,
}

struct LiveView {
    session: rustudio_net::live::LiveSession,
    model: rustudio_net::model::LiveModel,
    origin: Option<CloudOrigin>,
    place: u64,
    universe: u64,
    document_id: Option<u64>,
    requested_document_id: u64,
    owner_user: Option<u64>,
    own_player: Option<u64>,
    publish_service: Option<u64>,
    save_pending: Option<LiveSave>,
    sync_failed: bool,
    /// The last poll ran out of time with events still queued (the server's
    /// backlog after a long Play): the next poll gets a bigger budget so the
    /// catch-up ends quickly instead of replaying collaborators' cameras.
    backlogged: bool,
    initial_model_used: bool,
    drafts: crate::live_drafts::DraftStore,
    script_service: Option<u64>,
    version_control_service: Option<u64>,
    remote_cursor_service: Option<u64>,
    collaborators_service: Option<u64>,
    annotations_service: Option<u64>,
    script_configuration_sent: bool,
    next_script_request: i64,
    /// Pending `SendAtomicOperation` requests: `(server_id, sent_at, text, is_live_auto)`.
    script_commits: HashMap<i64, (u64, std::time::Instant, String, bool)>,
    /// Active Jupiter OT live-scripting sessions keyed by local script `Ref`.
    live_ot_sessions: HashMap<rbx_types::Ref, rustudio_net::jupiter::JupiterClient>,
    /// Reverse lookup from `LiveScriptingService` session id to local script `Ref`.
    ot_by_session_id: HashMap<i32, rbx_types::Ref>,
    next_ot_session_id: i32,
    /// Peer remote cursors per open script (`RemoteCursorService`).
    remote_cursors: HashMap<rbx_types::Ref, Vec<rustudio_net::jupiter::UserCursors>>,
    /// Peer script editors reported by `VersionControlService` (`script_guid -> user_ids`).
    vc_script_editors: HashMap<String, HashSet<u64>>,
    /// Script GUIDs for which we sent `VersionControlService.ScriptStartEdit`.
    vc_editing_scripts: HashSet<String>,
    /// Last `CollaboratorsService` status enum we requested (`1=Editing3D, 2=Scripting, 3=PrivateScripting`).
    last_collab_status: Option<u32>,
    /// Throttle for outbound `RemoteCursorService` updates per script.
    last_remote_cursor_sent: HashMap<rbx_types::Ref, ((usize, usize, usize, usize), std::time::Instant)>,
    /// Metadata for drafts whose script was deleted on the server (`server_id -> (name, class, guid)`).
    deleted_drafts: HashMap<u64, (String, String, String)>,
    last_presence: Option<std::time::Instant>,
    last_camera: Option<[f32; 5]>,
    /// What each referent sent this session is (by path), for reports.
    labels: HashMap<u64,String>,
    /// Referents this session deleted: `(local ref, path, log label)`. A later
    /// server op naming one means the server did not apply the delete.
    deleted: HashMap<u64, (rbx_types::Ref, String, String)>,
    /// Document edits queued, newest last: (when, what), for the report a
    /// disconnect gives of edits the server may not have applied.
    sent: std::collections::VecDeque<(std::time::Instant,String)>,
    /// Edits that were not sent at all this session.
    unsynced: Vec<UnsyncedEdit>,
    collaborators: HashSet<rbx_types::Ref>,
    players: HashMap<u64,u64>,
    selections: HashMap<u64,Vec<u64>>,
    last_selection: Option<Vec<rbx_types::Ref>>,
    last_activity: std::time::Instant,
    last_active: Option<bool>,
    /// The place's saved terrain voxels (SmoothGrid), fetched when the join
    /// brought a Terrain without any (`saved_terrain`).
    saved_terrain: Option<std::sync::mpsc::Receiver<SavedPlaceTerrain>>,
    terrain_lods: HashMap<[i32; 3], u8>,
    terrain_shared: Option<std::sync::Arc<rustudio_core::terrain_store::Shared>>,
    /// Last server-synced snapshot of `Terrain.SmoothGrid` voxels so local
    /// terrain edits send only the dirty 16×16×16 `0x8d` chunks.
    terrain_synced: Option<rustudio_core::terrain::Voxels>,
    /// Last mid-stroke 20 Hz (`50 ms`) terrain brush flush timestamp.
    last_terrain_flush: Option<std::time::Instant>,
}

pub struct CloudUi {
    /// File > Open from Roblox.
    pub open: bool,
    pub live_collaborators_open: bool,
    /// Projected 2D name labels for active Team Create collaborators (drawn in `viewport.rs`).
    pub collaborator_labels: Vec<(glam::Vec3, String)>,
    /// File > Experience Settings (the place's info).
    pub settings_open: bool,
    pub tab: PickerTab,
    pub cache: PlaceCache,
    pub endpoints: Endpoints,
    /// Set by the self-test: jobs use this API instead of the session's.
    pub api_override: Option<ApiFactory>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    jobs: usize,
    lists: HashMap<ExperienceSource, Paged>,
    groups: Option<Result<Vec<GroupInfo>, String>>,
    group_sel: Option<u64>,
    places: HashMap<u64, Result<Vec<CloudPlace>, String>>,
    icons: HashMap<u64, egui::TextureHandle>,
    icon_images: Vec<(u64, egui::ColorImage)>,
    icons_asked: HashSet<u64>,
    expanded: HashSet<u64>,
    /// The place whose versions are shown: (place id, name).
    versions_of: Option<(u64, String)>,
    versions: HashMap<u64, Result<Vec<VersionInfo>, String>>,
    version_input: String,
    pub url_input: String,
    pub url_error: Option<String>,
    opened: Option<Opened>,
    /// The last open that failed (shown in the picker; the self-test reads it).
    pub open_error: Option<String>,
    live: Option<LiveView>,
    /// The opening / joining dialog (src/join_ui.rs).
    pub join: Option<crate::join_ui::JoinProgress>,
    /// Opens cancelled from the dialog whose worker hasn't answered yet.
    open_cancelled: u32,
    live_origin: Option<CloudOrigin>,
    /// Team Create and edit access of the open document's universe.
    pub status: Option<(u64, TeamCreateStatus)>,
    pub conflict: Option<Conflict>,
    conflict_from_dialog: bool,
    save_pending: bool,
    upload_mode: Option<(u64, VersionType)>,
    upload_result: Option<Result<Option<u64>, String>>,
    pub save_error: Option<String>,
    /// The last save that went through: (version, Saved/Published).
    pub last_saved: Option<(u64, VersionType)>,
    window_title: String,
    /// `--open-roblox` / `--roblox-picker`: done once the session is checked.
    pub open_when_ready: Option<(u64, Option<u64>, bool)>,
    /// Save to Roblox / Publish asked for a local copy: confirm first.
    pub confirm_copy_save: Option<VersionType>,
    pub picker_when_ready: Option<PickerTab>,
    /// Opens of a Roblox place still downloading (Opened / OpenFailed /
    /// TeamCreateOn ends one).
    opening: u32,
    /// Play pressed while the opened place was still loading: it starts once
    /// the place (and so its PlaceId / GameId) is in, as Studio only lets Play
    /// run on a loaded DataModel.
    play_when_loaded: Option<rustudio_engine::runtime::RunMode>,
    /// The live session that ended while its document stays open.
    ended_live: Option<live_status::EndedLive>,
    /// Automatic reconnect state after a transient Team Create disconnect
    /// (e.g. iOS/Android background suspend or network drop) while the local
    /// document has no unpushed edits.
    live_reconnect: Option<LiveReconnect>,
    /// True when the user clicked `Reconnect` manually so `Ready` preserves
    /// the camera and shows the green "Team Create reconnected" banner.
    live_reconnect_manual: bool,
    /// `(document_id, when)` of the last successful reconnect, driving the
    /// temporary green "Team Create reconnected" banner.
    live_reconnected_at: Option<(u64, std::time::Instant)>,
    /// User dismissed the red disconnect banner for the current `ended_live`.
    live_banner_dismissed: bool,
    /// Optional metadata hint seeded by a Start Page card click.
    pub(crate) open_hint: Option<crate::start_page::CloudOpenHint>,
    /// Team Create account-risk confirmation pending before joining a live session.
    tc_confirm: Option<CloudOrigin>,
    /// User acknowledged the unofficial Team Create protocol warning this session
    /// (or permanently via "Don't show this again").
    tc_risk_accepted: bool,
    /// Checkbox state inside the Team Create warning modal.
    tc_dont_show_again: bool,
    /// Studio-style floating publish toast notifications.
    pub(crate) toasts: crate::publish_toast::PublishToasts,
}

const MAX_AUTO_RECONNECT_ATTEMPTS: u8 = 5;
/// Fallback suspend duration when the transport hasn't recorded a server RX
/// timestamp yet (e.g. still connecting). Past ~55 s exceeds both the iOS
/// ~25–30 s background keepalive window and the 30 s QUIC idle timeout.
const RESUME_RECONNECT_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(55);
/// If no packet/frame arrived from the Team Create server for at least this
/// long (measured via wall clock so deep mobile CPU sleep counts), the 30 s
/// QUIC idle timeout has likely expired or is about to — proactively reconnect
/// on resume. If Android's `KeepAliveService` kept 1-second server pings flowing
/// while backgrounded, `time_since_last_rx()` stays ~1 s and the healthy live
/// session is kept untouched.
const RESUME_RX_STALE_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(25);

fn should_proactive_reconnect_on_resume(
    suspended_for: Option<std::time::Duration>,
    rx_idle: Option<std::time::Duration>,
    transport_closed: bool,
) -> bool {
    if transport_closed {
        return true;
    }
    match rx_idle {
        Some(idle) => idle >= RESUME_RX_STALE_THRESHOLD,
        None => suspended_for.is_some_and(|d| d >= RESUME_RECONNECT_THRESHOLD),
    }
}

pub(super) struct LiveReconnect {
    pub(super) universe: u64,
    pub(super) place: u64,
    pub(super) origin: Option<CloudOrigin>,
    pub(super) doc_id: u64,
    pub(super) disconnect_revision: u64,
    pub(super) attempt: u8,
    pub(super) next_at: std::time::Instant,
    pub(super) in_flight: bool,
}

fn auto_reconnect_backoff(attempt: u8) -> std::time::Duration {
    let ms = match attempt {
        0 => 1_000,
        1 => 2_000,
        2 => 4_000,
        3 => 8_000,
        _ => 16_000,
    };
    std::time::Duration::from_millis(ms)
}

fn disconnect_code(error: &str) -> Option<u64> {
    error
        .rsplit("error ")
        .next()
        .and_then(|n| n.trim().parse::<u64>().ok())
        .filter(|c| c >> 40 == 1)
        .map(|c| c & 0xffff)
}

/// Fatal protocol / session-displacement disconnect codes where automatic
/// reconnect would loop or kick another active Studio session.
fn disconnect_allows_auto_reconnect(error: &str) -> bool {
    !error.contains("could not be decoded")
        && !matches!(disconnect_code(error), Some(0x101 | 0x102 | 0x103 | 0x104 | 0x114))
}

// The MCP server's view of the live session (src/mcp).
#[path = "cloud_mcp.rs"]
mod mcp_hooks;
// The status bar's connection indicator and what leaving the live document loses.
#[path = "live_status.rs"]
pub(crate) mod live_status;
pub(crate) use mcp_hooks::DraftState;

fn live_source_text(value:&rustudio_net::replicator::PropValue)->Option<String> {
    use rustudio_net::replicator::PropValue as P;
    match value {P::String(text)=>Some(text.clone()),P::SharedString(bytes)|P::CachedSharedString{bytes,..}=>String::from_utf8(bytes.clone()).ok(),_=>None}
}

/// How long after an edit is sent a disconnect still leaves it in doubt when
/// the server is actively responding to pings.
const UNCONFIRMED_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// Effective unconfirmed window for `live.sent`: while the server has gone
/// silent (e.g. during a 30 s QUIC idle stall before disconnect fires), keep
/// every edit sent since the last server packet in doubt so auto-reconnect
/// never silently overwrites unsynced work and the disconnect report lists it.
pub(super) fn effective_unconfirmed_window(rx_idle: Option<std::time::Duration>) -> std::time::Duration {
    match rx_idle {
        Some(idle) if idle > std::time::Duration::from_secs(5) => {
            UNCONFIRMED_WINDOW.max(idle.saturating_add(std::time::Duration::from_secs(2)))
        }
        _ => UNCONFIRMED_WINDOW,
    }
}

impl LiveView {
    pub(super) fn unconfirmed_window(&self) -> std::time::Duration {
        effective_unconfirmed_window(self.session.time_since_last_rx())
    }
}

fn tc_warning_marker_path() -> std::path::PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("rustudio")
        .join("tc-warning-accepted")
}

fn tc_warning_persisted() -> bool {
    tc_warning_marker_path().is_file()
}

fn persist_tc_warning_accepted() {
    let path = tc_warning_marker_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, "accepted\n");
}

/// The server's reason, when the stream reset carries a Roblox disconnect
/// code (QUIC application error `0x100_0000_0000 | code`; the texts are
/// Studio's own, checks/tc/disconnect_codes.txt).
fn disconnect_reason(error: &str) -> String {
    let code = disconnect_code(error);
    let text = match code {
        Some(0x101) => "handshake hash rejected by Roblox (DisconnectBadhash — a newer Studio protocol build may be required)",
        Some(0x102) => "unsupported version",
        Some(0x103) => "protocol mismatch",
        Some(0x104) => "the server could not read an edit rustudio sent (Error while receiving data)",
        Some(0x105) => "Error while streaming data",
        Some(0x106) => "Error while sending data",
        Some(0x109) => "Error processing ticket",
        Some(0x114) => "the same account joined from somewhere else",
        _ => return error.to_string(),
    };
    format!("{text} ({error})")
}

#[cfg(test)]
#[test]
fn disconnect_codes_name_the_server_reason() {
    let badhash = disconnect_reason("The replication stream ended: stream reset by peer: error 1099511628033");
    assert!(badhash.contains("DisconnectBadhash"), "{badhash}");
    assert!(!disconnect_allows_auto_reconnect("stream reset by peer: error 1099511628033")); // 0x101
    let reason = disconnect_reason("The replication stream ended: stream reset by peer: error 1099511628036");
    assert!(reason.starts_with("the server could not read an edit"), "{reason}");
    assert_eq!(disconnect_reason("The Team Create connection ended"), "The Team Create connection ended");
    assert!(!disconnect_allows_auto_reconnect("stream reset by peer: error 1099511628036")); // 0x104
    assert!(!disconnect_allows_auto_reconnect("stream reset by peer: error 1099511628052")); // 0x114 joined elsewhere
    assert!(!disconnect_allows_auto_reconnect("Some live place data could not be decoded; the session was stopped"));
    assert!(disconnect_allows_auto_reconnect("The replication stream ended: connection lost"));
}

#[cfg(test)]
#[test]
fn resume_reconnect_keeps_healthy_background_session_and_restarts_stale_one() {
    use std::time::Duration;
    // Healthy Android KeepAliveService session: backgrounded 2 minutes, last server ping 1s ago -> keep!
    assert!(!should_proactive_reconnect_on_resume(
        Some(Duration::from_secs(120)),
        Some(Duration::from_secs(1)),
        false,
    ));
    // Transport already closed -> reconnect even after a brief tab-out.
    assert!(should_proactive_reconnect_on_resume(
        Some(Duration::from_secs(3)),
        Some(Duration::from_secs(1)),
        true,
    ));
    // Process was frozen / background UDP dropped for >= 25s -> reconnect even if <55s.
    assert!(should_proactive_reconnect_on_resume(
        Some(Duration::from_secs(35)),
        Some(Duration::from_secs(30)),
        false,
    ));
    // Fallback when no RX timestamp is known yet.
    assert!(!should_proactive_reconnect_on_resume(
        Some(Duration::from_secs(10)),
        None,
        false,
    ));
    assert!(should_proactive_reconnect_on_resume(
        Some(Duration::from_secs(60)),
        None,
        false,
    ));
}

#[cfg(test)]
#[test]
fn unconfirmed_window_expands_during_server_rx_stall() {
    use std::time::Duration;
    // Healthy connection (server responding every ~1s): normal 10s window.
    assert_eq!(
        effective_unconfirmed_window(Some(Duration::from_secs(1))),
        UNCONFIRMED_WINDOW
    );
    assert_eq!(effective_unconfirmed_window(None), UNCONFIRMED_WINDOW);
    // Stalled/half-dead socket (no packets for 28s): keeps all edits from the
    // entire stall window in doubt so auto-reconnect never overwrites them.
    assert_eq!(
        effective_unconfirmed_window(Some(Duration::from_secs(28))),
        Duration::from_secs(30)
    );
}

impl CloudUi {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        CloudUi {
            open: false,
            live_collaborators_open: false,
            collaborator_labels: Vec::new(),
            settings_open: false,
            tab: PickerTab::Recent,
            cache: PlaceCache::default(),
            endpoints: Endpoints::default(),
            api_override: None,
            tx,
            rx,
            jobs: 0,
            lists: HashMap::new(),
            groups: None,
            group_sel: None,
            places: HashMap::new(),
            icons: HashMap::new(),
            icon_images: Vec::new(),
            icons_asked: HashSet::new(),
            expanded: HashSet::new(),
            versions_of: None,
            versions: HashMap::new(),
            version_input: String::new(),
            url_input: String::new(),
            url_error: None,
            opened: None,
            open_error: None,
            live: None,
            join: None,
            open_cancelled: 0,
            live_origin: None,
            status: None,
            conflict: None,
            conflict_from_dialog: false,
            save_pending: false,
            upload_mode: None,
            upload_result: None,
            save_error: None,
            last_saved: None,
            window_title: String::new(),
            open_when_ready: None,
            confirm_copy_save: None,
            picker_when_ready: None,
            opening: 0,
            play_when_loaded: None,
            ended_live: None,
            live_reconnect: None,
            live_reconnect_manual: false,
            live_reconnected_at: None,
            live_banner_dismissed: false,
            open_hint: None,
            tc_confirm: None,
            tc_risk_accepted: std::env::var_os("RUSTUDIO_TC_SKIP_WARNING").is_some()
                || tc_warning_persisted(),
            tc_dont_show_again: false,
            toasts: crate::publish_toast::PublishToasts::default(),
        }
    }

    pub fn busy(&self) -> bool {
        self.jobs > 0 || self.live.as_ref().is_some_and(|v| v.document_id.is_none())
    }

    /// The API for a job: the session's (a downloader copy, so the account
    /// lock isn't held), or the self-test's mock.
    pub(crate) fn factory(&self, client: Option<rustudio_core::assets::SharedClient>) -> ApiFactory {
        if let Some(f) = &self.api_override {
            return f.clone();
        }
        let ep = self.endpoints.clone();
        Arc::new(move || {
            let session = {
                let g = client.as_ref()?.lock().ok()?;
                g.as_ref()?.session.downloader()
            };
            Some(CloudApi::new(session, ep.clone(), None))
        })
    }

    fn spawn(
        &mut self,
        api: ApiFactory,
        f: impl FnOnce(Option<CloudApi>, &Sender<Msg>) + Send + 'static,
    ) {
        self.jobs += 1;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            f(api(), &tx);
            let _ = tx.send(Msg::Done);
        });
    }

    fn signed_out() -> String {
        "signed out: sign in to list experiences (Recent places cached on this computer still open)".into()
    }

    /// Drops the lists of the previous account (account switch).
    pub fn forget_lists(&mut self) {
        self.lists.clear();
        self.groups = None;
        self.group_sel = None;
        self.places.clear();
        self.versions.clear();
        self.versions_of = None;
        self.expanded.clear();
        self.icons_asked.retain(|id| self.icons.contains_key(id));
    }

    /// Fills the open tab's list (and Recent's icons).
    pub fn refresh(&mut self, client: Option<rustudio_core::assets::SharedClient>, tab: PickerTab) {
        let api = self.factory(client);
        match tab {
            PickerTab::Recent => {
                let ids: Vec<u64> = self.cache.recent().iter().map(|r| r.origin.universe_id).collect();
                self.request_icons(api, ids);
            }
            PickerTab::Mine => self.reset_list(api, ExperienceSource::Mine),
            PickerTab::Shared => self.reset_list(api, ExperienceSource::Shared),
            PickerTab::Groups => {
                self.groups = Some(Ok(Vec::new()));
                self.spawn(api, |a, tx| {
                    let r = a.ok_or_else(Self::signed_out).and_then(|a| a.groups_with_roles().map_err(|e| e.0));
                    let _ = tx.send(Msg::Groups(r));
                });
            }
        }
    }

    fn load_group(&mut self, client: Option<rustudio_core::assets::SharedClient>, group: u64) {
        let api = self.factory(client);
        self.reset_list(api, ExperienceSource::Group(group));
    }

    /// Starts a list again from its first page.
    fn reset_list(&mut self, api: ApiFactory, src: ExperienceSource) {
        self.lists.insert(src, Paged::fresh());
        self.load_page(api, src);
    }

    /// Asks for a list's next page, unless one is on its way or there are no more.
    fn load_page(&mut self, api: ApiFactory, src: ExperienceSource) {
        let Some(page) = self.lists.get_mut(&src).and_then(Paged::next_page) else { return };
        self.spawn(api, move |a, tx| {
            let r = a
                .ok_or_else(Self::signed_out)
                .and_then(|a| a.experiences_page(src, page, 25).map_err(|e| e.0));
            let _ = tx.send(Msg::Page(src, page, r));
        });
    }

    fn load_places(&mut self, client: Option<rustudio_core::assets::SharedClient>, universe: u64) {
        self.places.insert(universe, Ok(Vec::new()));
        self.spawn(self.factory(client), move |a, tx| {
            let r = a.ok_or_else(Self::signed_out).and_then(|a| a.places(universe).map_err(|e| e.0));
            let _ = tx.send(Msg::Places(universe, r));
        });
    }

    fn load_versions(&mut self, client: Option<rustudio_core::assets::SharedClient>, place: u64) {
        self.versions.insert(place, Ok(Vec::new()));
        self.spawn(self.factory(client), move |a, tx| {
            let r = a.ok_or_else(Self::signed_out).and_then(|a| a.versions(place).map_err(|e| e.0));
            let _ = tx.send(Msg::Versions(place, r));
        });
    }

    /// A loaded experience icon.
    pub fn icon(&self, universe: u64) -> Option<egui::TextureHandle> {
        self.icons.get(&universe).cloned()
    }

    /// Ends the live session (its worker stops).
    pub fn drop_live(&mut self) {
        self.live = None;
    }

    /// Opens still waiting on their worker are ignored when they answer.
    pub fn cancel_open(&mut self) {
        self.open_cancelled = self.opening;
    }

    pub fn request_experience_icons(&mut self, client: Option<rustudio_core::assets::SharedClient>, ids: Vec<u64>) {
        self.request_icons(self.factory(client), ids);
    }

    /// Experience icons from thumbnails.roblox.com, each once.
    fn request_icons(&mut self, api: ApiFactory, ids: Vec<u64>) {
        let ids: Vec<u64> = ids
            .into_iter()
            .filter(|&i| i > 0 && self.icons_asked.insert(i))
            .collect();
        if ids.is_empty() {
            return;
        }
        self.spawn(api, move |a, tx| {
            let Some(a) = a else { return };
            let Ok(urls) = a.icon_urls(&ids) else { return };
            for (id, url) in urls {
                let Ok(bytes) = a.image(&url) else { continue };
                let Ok(img) = image::load_from_memory(&bytes) else { continue };
                let img = img.thumbnail(256, 256).to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let _ = tx.send(Msg::Icon(id, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw())));
            }
        });
    }

    /// Opens a place as Studio does: its universe's Team Create status
    /// first; Team Create on means joining the live session
    /// ([`Editor::open_team_create`]) unless `as_copy` asks for a local copy
    /// of the last saved version. Otherwise the latest version (or
    /// `version`) downloads; the cached copy when Roblox can't be asked.
    pub fn start_open(
        &mut self,
        client: Option<rustudio_core::assets::SharedClient>,
        place: u64,
        version: Option<u64>,
        as_copy: bool,
    ) {
        self.open_error = None;
        self.opening += 1;
        self.join = Some(crate::join_ui::JoinProgress::new(place));
        let hint = self.open_hint.take().filter(|h| h.place_id == place);
        let cache = self.cache.clone();
        self.spawn(self.factory(client), move |a, tx| {
            let what = match version {
                Some(v) => format!("place {place} version {v}"),
                None => format!("place {place}"),
            };
            let _ = tx.send(Msg::Log(Level::Info, format!("Opening {what} from Roblox…")));
            // A cached Team Create place opens as a copy: the live session
            // can't be what's on disk.
            let from_cache = |why: String| -> Option<Opened> {
                let (mut origin, bytes, path) = cache.load(place, version)?;
                origin.local_copy = as_copy || origin.team_create == Some(true);
                Some(Opened {
                    origin,
                    bytes,
                    offline: Some(why),
                    cache_file: Some(path),
                })
            };
            let Some(a) = a else {
                let msg = match from_cache("signed out".into()) {
                    Some(o) => Msg::Opened(Box::new(o)),
                    None => Msg::OpenFailed(format!("Could not open {what}: {}", Self::signed_out())),
                };
                let _ = tx.send(msg);
                return;
            };
            let refused = |e: &str| e.contains("won't give") || e.contains("has no place");
            let mut origin = match a.resolve(place) {
                Ok(o) => o,
                Err(e) => {
                    if let Some(h) = hint.as_ref().filter(|h| h.universe_id != 0 && !refused(&e.0)) {
                        CloudOrigin {
                            universe_id: h.universe_id,
                            place_id: place,
                            version: 0,
                            name: if h.name.is_empty() { format!("Place {place}") } else { h.name.clone() },
                            experience: h.name.clone(),
                            root_place_id: place,
                            creator_id: 0,
                            creator_type: rustudio_account::CreatorKind::User,
                            creator_name: String::new(),
                            team_create: h.team_create,
                            local_copy: false,
                        }
                    } else {
                        let msg = match (!refused(&e.0)).then(|| from_cache(e.0.clone())).flatten() {
                            Some(o) => Msg::Opened(Box::new(o)),
                            None => Msg::OpenFailed(format!("Could not open {what}: {e}")),
                        };
                        let _ = tx.send(msg);
                        return;
                    }
                }
            };
            let mut st = a.team_create(origin.universe_id);
            st.enabled = st.enabled.or(origin.team_create).or_else(|| hint.as_ref().and_then(|h| h.team_create));
            origin.team_create = st.enabled;
            let _ = tx.send(Msg::Status(origin.universe_id, st.clone()));
            if open_mode(st.enabled, as_copy) == OpenMode::JoinTeamCreate {
                // Live Team Create sessions count as opened too.
                let _ = cache.remember(&origin);
                let _ = tx.send(Msg::TeamCreateOn(Box::new(origin)));
                return;
            }
            origin.local_copy = as_copy && st.enabled == Some(true);
            let opened = match a.download(place, version) {
                Ok((bytes, v)) => {
                    origin.version = v;
                    let cache_file = cache.store(&origin, &bytes).ok();
                    Opened {
                        origin,
                        bytes,
                        offline: None,
                        cache_file,
                    }
                }
                Err(e) => {
                    // Roblox refused (no access, no such place): say so. A
                    // network failure falls back to the cache.
                    match (!refused(&e.0)).then(|| from_cache(e.0.clone())).flatten() {
                        Some(o) => o,
                        None => {
                            let _ = tx.send(Msg::OpenFailed(format!("Could not open {what}: {e}")));
                            return;
                        }
                    }
                }
            };
            let _ = cache.remember(&opened.origin);
            let _ = tx.send(Msg::Opened(Box::new(opened)));
        });
    }

    /// Saves the open cloud document as a new version (Saved or
    /// Published), serializing the submitted snapshot on the save worker.
    fn start_save(
        &mut self,
        client: Option<rustudio_core::assets::SharedClient>,
        doc: &Document,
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
        self.spawn(self.factory(client), move |api, tx| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let result = (|| {
                let mut api = api.ok_or_else(|| "Sign in to save or publish places to Roblox".to_owned())?;
                api.session = api.session.with_timeout(std::time::Duration::from_secs(20));
                // Studio compresses uploaded place chunks with zstd
                // (DFFlagStudioZstdPlaceUploadCompressionRollout).
                let mut local_decal_count = 0usize;
                snapshot.for_each_instance(|inst| {
                    if rustudio_core::doc::is_a(inst.class.as_str(), "Decal")
                        && inst.properties.iter().any(|(k, v)| {
                            matches!(k.as_str(), "Texture" | "TextureContent")
                                && match v {
                                    rbx_dom_weak::types::Variant::ContentId(c) => {
                                        c.as_str().starts_with("rbxtemp://")
                                    }
                                    rbx_dom_weak::types::Variant::Content(c) => c
                                        .as_uri()
                                        .is_some_and(|u| u.starts_with("rbxtemp://")),
                                    rbx_dom_weak::types::Variant::String(s) => {
                                        s.starts_with("rbxtemp://")
                                    }
                                    _ => false,
                                }
                        })
                    {
                        local_decal_count += 1;
                    }
                });
                if local_decal_count > 0 {
                    let _ = tx.send(Msg::Log(
                        Level::Warn,
                        format!(
                            "{local_decal_count} Decal/Texture instance(s) reference local rbxtemp:// images that will not appear on Roblox until uploaded as Roblox image assets."
                        ),
                    ));
                }
                let mut bytes = Vec::new();
                // Consumes and drops `snapshot` (releasing the CoW `WeakDom` Arc)
                // before any Roblox HTTP upload begins.
                snapshot
                    .encode_binary_zstd(&mut bytes)
                    .map_err(|err| format!("Could not encode the place: {err}"))?;
                let (mut origin, outcome) = if let Some(origin) = job.origin.take() {
                    let outcome = api.save_place(&origin, &bytes, false, job.vt, overwrite)
                        .map_err(|err| err.0)?;
                    (origin, outcome)
                } else {
                    let mut origin = api.resolve(job.place).map_err(|err| err.0)?;
                    if origin.universe_id != job.universe {
                        return Err("The selected place belongs to a different universe".into());
                    }
                    origin.local_copy = origin.team_create == Some(true);
                    let version = api.upload_place(job.universe, job.place, &bytes, false, job.vt)
                        .map_err(|err| err.0)?;
                    (origin, SaveOutcome::Saved { version })
                };
                if let SaveOutcome::Saved { version } = outcome {
                    if let Some(av) = avatar_type {
                        if let Err(err) = api.set_universe_avatar_type(origin.universe_id, av) {
                            let _ = tx.send(Msg::Log(
                                Level::Warn,
                                format!("Place published, but could not update experience Avatar Type: {err}"),
                            ));
                        }
                    }
                    origin.version = version;
                    let _ = cache.store(&origin, &bytes);
                    let _ = cache.remember(&origin);
                    job.origin = Some(origin);
                }
                Ok(outcome)
                })();
                (job, result)
            }));
            match outcome {
                Ok((job, result)) => {
                    let _ = tx.send(Msg::SaveFinished(job, result));
                }
                Err(_) => {
                    // Never leave `save_pending` stuck true if encoding/upload panicked.
                    let fallback = SaveJob {
                        document: 0,
                        revision: 0,
                        universe: 0,
                        place: 0,
                        vt: VersionType::Saved,
                        from_dialog: false,
                        is_save_as: false,
                        relink: false,
                        source_place_name: String::new(),
                        origin: None,
                    };
                    let _ = tx.send(Msg::SaveFinished(
                        fallback,
                        Err("Unexpected internal error while saving to Roblox".into()),
                    ));
                }
            }
        });
    }

    pub fn take_opened(&mut self) -> Option<Opened> {
        self.opened.take()
    }
}

impl Editor {
    /// The editor's side of the cloud jobs, once a frame.
    pub fn cloud_poll(&mut self, ctx: &egui::Context) {
        let checked = !matches!(self.game.account.state, crate::account_ui::SessionState::Checking(_));
        if checked {
            if let Some((p, v, copy)) = self.cloud.open_when_ready.take() {
                self.perform_open_cloud(p, v, copy);
            }
            if let Some(tab) = self.cloud.picker_when_ready.take() {
                self.cloud.open = true;
                self.cloud.tab = tab;
                let client = self.game.account.shared_client();
                self.cloud.refresh(client, tab);
            }
        }
        while let Ok(m) = self.cloud.rx.try_recv() {
            match m {
                Msg::Log(l, t) => self.push_log(l, t),
                Msg::Page(src, page, r) => {
                    if let Some(p) = self.cloud.lists.get_mut(&src) {
                        p.arrived(page, r);
                    }
                }
                Msg::Groups(r) => {
                    if let Ok(g) = &r {
                        crate::group_icons::request(ctx, &self.cloud.endpoints.thumbnails, g.iter().map(|g| g.id));
                        if self.cloud.group_sel.is_none() {
                            self.cloud.group_sel = g.first().map(|g| g.id);
                        }
                    }
                    self.cloud.groups = Some(r);
                }
                Msg::Places(u, r) => {
                    self.cloud.places.insert(u, r);
                }
                Msg::Icon(u, img) => self.cloud.icon_images.push((u, img)),
                Msg::Versions(p, r) => {
                    self.cloud.versions.insert(p, r);
                }
                Msg::Opened(_) | Msg::TeamCreateOn(_) | Msg::OpenFailed(_) if self.cloud.open_cancelled > 0 => {
                    self.cloud.open_cancelled -= 1;
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                }
                Msg::Opened(o) => {
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                    self.cloud.opened = Some(*o);
                    self.cloud.join = None;
                }
                Msg::TeamCreateOn(o) => {
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                    if !self.cloud.tc_risk_accepted {
                        self.cloud.join = None;
                        self.cloud.tc_confirm = Some(*o);
                    } else {
                        self.begin_team_create_join(*o);
                    }
                }
                Msg::OpenFailed(e) => {
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                    if let Some(j) = self.cloud.join.as_mut() {
                        j.fail(e.clone());
                    }
                    self.error(e.clone());
                    self.cloud.open_error = Some(e);
                }
                Msg::Status(u, st) => {
                    if self.game.doc.cloud.as_ref().is_some_and(|o| o.universe_id == u) {
                        let line = st.describe();
                        if st.enabled == Some(true) || st.can_edit() == Some(false) {
                            self.warn(line);
                        } else {
                            self.info(line);
                        }
                    }
                    self.cloud.status = Some((u, st));
                }
                Msg::SaveFinished(job, result) => {
                    self.finish_cloud_save(job, result);
                    ctx.request_repaint();
                }
                Msg::AnnotationUserNames(names) => {
                    self.part_comments.insert_user_names(names);
                    ctx.request_repaint();
                }
                Msg::Done => self.cloud.jobs = self.cloud.jobs.saturating_sub(1),
            }
        }
        if self.cloud.save_pending || self.cloud.jobs > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
        if !self.cloud.icon_images.is_empty() {
            for (u, img) in std::mem::take(&mut self.cloud.icon_images) {
                let tex = ctx.load_texture(format!("experience-icon-{u}"), img, egui::TextureOptions::LINEAR);
                self.cloud.icons.insert(u, tex);
            }
            ctx.request_repaint();
        }
        if let Some(o) = self.cloud.take_opened() {
            self.set_cloud_document(o);
        }
        self.game.extra_adorn.clear();
        self.game.extra_highlights.clear();
        // The editor's own 3D overlays for this frame (the attachment widget;
        // Team Create cameras add theirs below).
        if !self.game.is_playing() && !self.clean_view {
            self.collect_attachment_gizmos();
        } else {
            self.adorn_picks.clear();
        }
        self.cloud.collaborator_labels.clear();
        self.poll_live_team_create(ctx);
        self.collect_debug_collaborators();
        if self.cloud.jobs == 0 {
            self.cloud.opening = 0;
        }
        if !self.place_loading() {
            if let Some(mode) = self.cloud.play_when_loaded.take() {
                self.start_play(mode);
            }
        }
        // The window title, as Studio's: the place's name.
        let dirty = if self.game.doc.dirty() { " •" } else { "" };
        let title = format!("{}{dirty} - rustudio", if self.game.doc.title.is_empty() { "Untitled" } else { &self.game.doc.title });
        if title != self.cloud.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.cloud.window_title = title;
        }
    }

    fn set_cloud_document(&mut self, o: Opened) {
        let Opened { origin, bytes, offline, cache_file } = o;
        let title = if origin.local_copy {
            format!("{} (local copy)", origin.name)
        } else {
            origin.name.clone()
        };
        match Document::from_place_bytes_owned(bytes, title) {
            Ok(mut d) => {
                let root = d.dom.root_ref();
                if let Some(i) = d.dom.get_by_ref_mut(root) {
                    use rbx_dom_weak::{types::{Enum, Variant}, ustr};
                    i.properties.insert(ustr("PlaceId"), Variant::Int64(origin.place_id as i64));
                    i.properties.insert(ustr("GameId"), Variant::Int64(origin.universe_id as i64));
                    i.properties.insert(ustr("CreatorId"), Variant::Int64(origin.creator_id as i64));
                    i.properties.insert(
                        ustr("CreatorType"),
                        Variant::Enum(Enum::from_u32(origin.creator_type.enum_value())),
                    );
                    i.properties.insert(ustr("PlaceVersion"), Variant::Int32(origin.version as i32));
                }
                d.cloud = Some(origin.clone());
                let n = d.dom.descendants().count();
                self.set_document(d);
                self.cloud.open = false;
                if self.cloud.status.as_ref().is_some_and(|(u, _)| *u != origin.universe_id) {
                    self.cloud.status = None;
                }
                self.info(format!(
                    "Opened {} from Roblox: place {} version {} of {} (universe {}, by {}), {n} instances",
                    origin.name,
                    origin.place_id,
                    origin.version,
                    origin.experience,
                    origin.universe_id,
                    origin.creator_label()
                ));
                if origin.local_copy {
                    self.warn(format!(
                        "This is a local copy of {}'s last saved version (Team Create is on; others may be editing it live). {} saves it to a file; File > Save to Roblox asks first",
                        origin.experience,
                        crate::studio_ui::shortcut_label("Ctrl+S")
                    ));
                }
                if let Some(why) = offline {
                    self.warn(format!(
                        "Roblox couldn't be asked ({why}): this is the copy cached at {}; saving checks Roblox's version first",
                        cache_file.map(|p| p.display().to_string()).unwrap_or_default()
                    ));
                }
            }
            Err(e) => {
                let msg = format!("Place {} was downloaded but could not be read: {e}", origin.place_id);
                self.error(msg.clone());
                self.cloud.open_error = Some(msg);
            }
        }
    }

    /// Opens a place from Roblox (after the unsaved-changes question);
    /// `as_copy`: a local copy of a Team Create place.
    pub fn open_cloud(&mut self, place: u64, version: Option<u64>, as_copy: bool) {
        self.open_cloud_with_hint(place, version, as_copy, None);
    }

    pub(crate) fn open_cloud_with_hint(
        &mut self,
        place: u64,
        version: Option<u64>,
        as_copy: bool,
        hint: Option<crate::start_page::CloudOpenHint>,
    ) {
        self.cloud.open_hint = hint;
        rustudio_account::session::set_place_context(place);
        self.request(PendingAction::OpenCloud(place, version, as_copy));
    }

    pub fn perform_open_cloud(&mut self, place: u64, version: Option<u64>, as_copy: bool) {
        let client = self.game.account.shared_client();
        self.cloud.start_open(client, place, version, as_copy);
    }

    /// Join the server's live DataModel, with network work on its own thread.
    pub fn open_team_create(&mut self, universe: u64, place: u64) {
        self.open_team_create_inner(universe, place, false);
    }

    fn open_team_create_inner(&mut self, universe: u64, place: u64, auto_reconnect: bool) {
        rustudio_account::session::set_place_context(place);
        if !auto_reconnect {
            self.cloud.live_reconnect = None;
            if self.cloud.join.is_none() {
                let mut j = crate::join_ui::JoinProgress::new(place);
                j.found(universe, "", "");
                self.cloud.join = Some(j);
            }
        }
        match rustudio_net::live::LiveSession::connect_for_editor(universe, place) {
            Ok(session) => {
                self.cloud.open_error = None;
                let requested_doc_id = if auto_reconnect {
                    self.cloud
                        .live_reconnect
                        .as_ref()
                        .map(|r| r.doc_id)
                        .unwrap_or(self.game.doc.id)
                } else {
                    self.game.doc.id
                };
                self.cloud.live = Some(LiveView {
                    session, model: rustudio_net::model::LiveModel::new(),
                    origin: self.cloud.live_origin.take(), place, universe, document_id: None, requested_document_id: requested_doc_id,
                    owner_user: None, own_player: None, publish_service: None, save_pending: None, sync_failed: false, backlogged: false, initial_model_used: false, drafts: crate::live_drafts::DraftStore::for_place(place), script_service: None, version_control_service: None, remote_cursor_service: None, collaborators_service: None, annotations_service: None, script_configuration_sent: false, next_script_request: 1, script_commits: HashMap::new(), live_ot_sessions: HashMap::new(), ot_by_session_id: HashMap::new(), next_ot_session_id: 1, remote_cursors: HashMap::new(), vc_script_editors: HashMap::new(), vc_editing_scripts: HashSet::new(), last_collab_status: None, last_remote_cursor_sent: HashMap::new(), deleted_drafts: HashMap::new(),
                    last_presence: None, last_camera: None, labels: HashMap::new(), deleted: HashMap::new(), sent: Default::default(), unsynced: Vec::new(), collaborators: HashSet::new(), players: HashMap::new(), selections: HashMap::new(), last_selection: None, last_activity: std::time::Instant::now(), last_active: None, saved_terrain: None, terrain_lods: HashMap::new(), terrain_shared: None, terrain_synced: None, last_terrain_flush: None,
                });
                if !auto_reconnect {
                    self.info(format!("Joining live Team Create place {place}…"));
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if auto_reconnect {
                    self.handle_auto_reconnect_failure(&msg);
                } else {
                    if let Some(j) = self.cloud.join.as_mut() { j.fail(msg.clone()); }
                    self.error(msg.clone()); self.cloud.open_error = Some(msg);
                }
            }
        }
    }

    fn can_auto_reconnect_live(&self, live: &LiveView, raw_error: &str) -> bool {
        if !disconnect_allows_auto_reconnect(raw_error) || live.universe == 0 || live.place == 0 {
            return false;
        }
        let Some(doc_id) = live.document_id else {
            return false;
        };
        let matches_doc = doc_id == self.game.doc.id
            || self.game.play_saved_doc().is_some_and(|d| d.id == doc_id);
        let window = live.unconfirmed_window();
        matches_doc
            && !live.drafts.has_unsubmitted()
            && live.script_commits.is_empty()
            && !live.sync_failed
            && live.unsynced.is_empty()
            && live.sent.iter().all(|(at, _)| at.elapsed() > window)
    }

    fn handle_auto_reconnect_failure(&mut self, reason: &str) {
        let Some(rec) = self.cloud.live_reconnect.as_mut() else {
            return;
        };
        rec.in_flight = false;
        self.cloud.join = None;
        self.cloud.open_error = None;
        if rec.attempt < MAX_AUTO_RECONNECT_ATTEMPTS {
            let delay = auto_reconnect_backoff(rec.attempt);
            rec.next_at = std::time::Instant::now() + delay;
            let attempt = rec.attempt;
            log::warn!(
                "Team Create auto-reconnect attempt {attempt}/{MAX_AUTO_RECONNECT_ATTEMPTS} failed ({reason}); retrying in {}ms",
                delay.as_millis()
            );
        } else {
            self.cloud.live_reconnect = None;
            self.cloud.live_banner_dismissed = false;
            self.warn(format!(
                "Team Create could not reconnect after {MAX_AUTO_RECONNECT_ATTEMPTS} attempts: {reason}"
            ));
        }
    }

    /// Called when iOS/Android brings the app back to the foreground after being
    /// suspended. Checks actual Team Create transport liveness: if Android's
    /// `KeepAliveService` kept server pings flowing in the background, the live
    /// socket is left untouched; if the transport closed or went silent past
    /// `RESUME_RX_STALE_THRESHOLD`, proactively reconnect right away (when no
    /// local edits are unpushed) instead of letting edits hit a half-dead socket.
    pub(crate) fn on_app_resumed(&mut self, suspended_for: Option<std::time::Duration>) {
        if let Some(rec) = self.cloud.live_reconnect.as_mut() {
            if !rec.in_flight {
                let settle = std::time::Instant::now() + std::time::Duration::from_millis(600);
                if rec.next_at < settle {
                    rec.next_at = settle;
                }
            }
        }
        let stale_info = self.cloud.live.as_ref().and_then(|live| {
            let rx_idle = live.session.time_since_last_rx();
            let closed = live.session.is_transport_closed();
            if !should_proactive_reconnect_on_resume(suspended_for, rx_idle, closed) {
                return None;
            }
            self.can_auto_reconnect_live(live, "app resumed after background suspend")
                .then_some((rx_idle, closed))
        });
        let Some((rx_idle, closed)) = stale_info else {
            return;
        };
        let Some(live) = self.cloud.live.take() else {
            return;
        };
        let Some(doc_id) = live.document_id else {
            self.cloud.live = Some(live);
            return;
        };
        let edit_rev = self
            .game
            .play_saved_doc()
            .filter(|d| d.id == doc_id)
            .unwrap_or(&self.game.doc)
            .place_revision;
        let reason = if closed {
            "connection closed while app was in background".to_string()
        } else if let Some(idle) = rx_idle {
            format!("no server traffic for {}s while in background", idle.as_secs())
        } else {
            format!(
                "app resumed after {}s in background",
                suspended_for.unwrap_or_default().as_secs()
            )
        };
        log::info!(
            "Team Create: {reason}; proactively reconnecting live session (place={})",
            live.place
        );
        self.note_live_ended(&live, &reason);
        self.cloud.live_banner_dismissed = false;
        self.cloud.live_reconnected_at = None;
        self.cloud.live_reconnect = Some(LiveReconnect {
            universe: live.universe,
            place: live.place,
            origin: live.origin.clone().or_else(|| self.game.doc.cloud.clone()),
            doc_id,
            disconnect_revision: edit_rev,
            attempt: 0,
            next_at: std::time::Instant::now() + std::time::Duration::from_millis(600),
            in_flight: false,
        });
    }

    /// (universe, place) of the live Team Create session this document is.
    /// A Team Create join is under way and its DataModel isn't loaded yet.
    pub fn live_join_pending(&self)->bool { self.cloud.live.as_ref().is_some_and(|l| l.document_id.is_none()) }
    /// A place being opened isn't the document yet: an open waiting for the
    /// session, downloading, unread, or
    /// a live join before its DataModel is in. Its PlaceId / GameId (set at
    /// Play from the document's origin) aren't known until then.
    pub fn place_loading(&self)->bool {
        self.cloud.open_when_ready.is_some()
            || self.cloud.opening > 0
            || self.cloud.opened.is_some()
            || self.live_join_pending()
    }
    /// Play asked for while [`Self::place_loading`]: held until the place is in.
    /// True when it was held.
    pub fn defer_play_until_loaded(&mut self, mode: rustudio_engine::runtime::RunMode)->bool {
        if !self.place_loading() { return false; }
        if self.cloud.play_when_loaded.replace(mode).is_none() {
            self.info("Play starts once the place has finished loading".to_string());
        }
        true
    }
    pub fn live_team_create_ids(&self)->Option<(u64,u64)> {
        self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id)).map(|l|(l.universe,l.place))
    }

    pub fn live_team_create_root_place_id(&self) -> Option<u64> {
        self.cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))
            .and_then(|l| l.origin.as_ref())
            .map(|o| o.root_place_id)
            .filter(|&id| id > 0)
    }

    /// A Team Create session is open (joining or joined).
    pub fn live_session_open(&self)->bool { self.cloud.live.is_some() }

    /// Gracefully closes any active live Team Create session (sending QUIC
    /// CONNECTION_CLOSE and flushing pending script drafts) before exit.
    pub fn disconnect_live_session(&mut self) {
        self.cloud.live = None;
        self.cloud.live_reconnect = None;
        self.cloud.live_reconnect_manual = false;
    }

    pub fn live_team_create_place(&self)->Option<u64> {
        self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id)).map(|l|l.place)
    }

    pub fn live_script_has_draft(&self,reference:rbx_types::Ref)->Option<bool> {
        let live=self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id))?;
        let id=live.model.server_id(reference)?;
        Some(live.drafts.get(id).is_some())
    }

    /// Reads `StudioData.EnableScriptCollabByDefaultOnLoad` from the open place
    /// (`false` by default, matching Roblox Studio's Live Scripting default).
    pub fn studio_data_collab_editing_enabled(&self) -> bool {
        let root = self.game.doc.dom.root();
        for &child in root.children() {
            if let Some(inst) = self.game.doc.dom.get_by_ref(child) {
                if inst.class.as_str() == "StudioData" {
                    return matches!(
                        inst.properties.get(&rbx_dom_weak::ustr("EnableScriptCollabByDefaultOnLoad")),
                        Some(rbx_types::Variant::Bool(true))
                    );
                }
            }
        }
        false
    }

    /// Sets `StudioData.EnableScriptCollabByDefaultOnLoad` (creating `StudioData`
    /// under `DataModel` if missing) so the setting replicates and persists.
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
            rbx_types::Variant::Bool(enabled),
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
                rbx_types::Variant::Bool(enabled),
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
                    if let Some(rbx_types::Variant::Bool(b)) =
                        inst.properties.get(&rbx_dom_weak::ustr("ScriptCollabEnabled"))
                    {
                        return *b;
                    }
                }
                "LiveScriptingService" => {
                    if let Some(rbx_types::Variant::Enum(e)) =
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

    /// Live QUIC round-trip time in milliseconds, when connected.
    pub fn live_rtt_ms(&self) -> Option<u32> {
        let live = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))?;
        live.session.rtt_ms().filter(|&ms| ms > 0)
    }

    /// Resolves a peer's Collaborator display color `[r, g, b]` in `0..=1` by UserId.
    fn collaborator_color_for_user(&self, live: &LiveView, user_id: u64) -> [f32; 3] {
        for &r in &live.collaborators {
            let Some(inst) = self.game.doc.dom.get_by_ref(r) else {
                continue;
            };
            let uid = match inst.properties.get(&rbx_dom_weak::ustr("UserId")) {
                Some(rbx_types::Variant::Int64(v)) if *v > 0 => Some(*v as u64),
                Some(rbx_types::Variant::Int32(v)) if *v > 0 => Some(*v as u64),
                _ => None,
            };
            if uid == Some(user_id) {
                if let Some(rbx_types::Variant::Color3(c)) =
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

    /// Whether the current document is in an active live Team Create session
    /// backed by Roblox Studio's native `AnnotationsService`.
    pub(crate) fn is_live_annotations_active(&self) -> bool {
        self.cloud
            .live
            .as_ref()
            .is_some_and(|l| l.document_id == Some(self.game.doc.id) && l.annotations_service.is_some())
    }

    /// Flushes queued native `AnnotationsService` RPCs and kicks off async
    /// username lookups for any historical comment authors not in the session.
    pub(crate) fn flush_annotation_rpcs(&mut self) {
        use crate::part_comments::{
            AnnotationAction, annotations_service_ref, new_annotation_unique_id, new_request_uuid,
            now_unix, unique_id_to_dashed,
        };
        use rbx_dom_weak::InstanceBuilder;
        use rbx_types::{Color3, Variant, Vector3};
        use rustudio_net::model::typed_value;
        use rustudio_net::replicator::PropValue;

        let missing_ids = self.part_comments.take_missing_user_ids();
        if !missing_ids.is_empty() {
            let client = self.game.account.shared_client();
            self.cloud.spawn(self.cloud.factory(client), move |api, tx| {
                if let Some(api) = api {
                    let body = serde_json::json!({
                        "userIds": missing_ids,
                        "excludeBannedUsers": false,
                    });
                    let payload = body.to_string();
                    if let Ok((200..=299, text)) = api.session.post_csrf(
                        "https://users.roblox.com/v1/users",
                        "application/json",
                        payload.as_bytes(),
                    ) {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                            let names: Vec<(u64, String)> = v
                                .get("data")
                                .and_then(|d| d.as_array())
                                .into_iter()
                                .flatten()
                                .filter_map(|u| {
                                    let id = u.get("id")?.as_u64()?;
                                    let name = u
                                        .get("name")
                                        .and_then(|s| s.as_str())
                                        .or_else(|| u.get("displayName").and_then(|s| s.as_str()))?
                                        .to_string();
                                    Some((id, name))
                                })
                                .collect();
                            if !names.is_empty() {
                                let _ = tx.send(Msg::AnnotationUserNames(names));
                            }
                        }
                    }
                }
            });
        }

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
                        self.warn("Team Create: could not allocate referent for comment.");
                        continue;
                    };
                    let ann_uid = new_annotation_unique_id();
                    let ann_uid_str = unique_id_to_dashed(&ann_uid);
                    let req_id = new_request_uuid();
                    let now = now_unix();

                    let mut builder = InstanceBuilder::new("WorkspaceAnnotation")
                        .with_name(ann_uid_str.clone())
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
                    if let Err(err) = live.session.send_create(
                        ann_id,
                        "WorkspaceAnnotation".into(),
                        svc_id,
                        wire_props,
                    ) {
                        self.warn(format!("Team Create: comment create failed: {err}"));
                        continue;
                    }
                    if let Some(adornee_sid) = adornee.and_then(|r| live.model.server_id(r)) {
                        let _ = live.session.send_property(
                            ann_id,
                            "WorkspaceAnnotation".into(),
                            "Adornee".into(),
                            PropValue::Ref(Some(adornee_sid)),
                        );
                    }
                    if let Err(err) = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "AnnotationAdded".into(),
                        vec![
                            PropValue::String(req_id),
                            PropValue::Ref(Some(ann_id)),
                            PropValue::String(String::new()),
                        ],
                    ) {
                        self.warn(format!("Team Create: AnnotationAdded failed: {err}"));
                    } else {
                        self.part_comments.open_annotation_thread(local_ref);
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
                        self.warn("Team Create: could not allocate referent for reply.");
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
                    if let Err(err) = live.session.send_create(
                        rep_id,
                        "WorkspaceAnnotation".into(),
                        parent_sid,
                        wire_props,
                    ) {
                        self.warn(format!("Team Create: reply create failed: {err}"));
                        continue;
                    }
                    if let Err(err) = live.session.send_event(
                        svc_id,
                        "AnnotationsService".into(),
                        "AnnotationAdded".into(),
                        vec![
                            PropValue::String(req_id),
                            PropValue::Ref(Some(rep_id)),
                            PropValue::String(String::new()),
                        ],
                    ) {
                        self.warn(format!("Team Create: reply AnnotationAdded failed: {err}"));
                    }
                }
                AnnotationAction::Edit { ann_ref, contents } => {
                    let uid_str = crate::part_comments::annotation_unique_id_string(&self.game.doc, ann_ref);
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

    /// Returns `(peer_name, peer_color_rgb)` if an active remote collaborator
    /// currently has `reference` selected (used by Explorer row highlights).
    pub fn live_peer_selecting(&self, reference: rbx_types::Ref) -> Option<(String, [f32; 3])> {
        if let Ok(spec) = std::env::var("RUSTUDIO_DEBUG_COLLABORATORS") {
            if !spec.trim().is_empty() {
                if let Some(inst) = self.game.doc.dom.get_by_ref(reference) {
                    for raw in spec.split(';') {
                        let p: Vec<&str> = raw.split(',').map(str::trim).collect();
                        if p.len() >= 11 && !p[10].is_empty() && p[10] == inst.name {
                            let idle = p.get(9).is_some_and(|v| matches!(*v, "1" | "true" | "idle"));
                            if !idle {
                                if let (Ok(r), Ok(g), Ok(b)) =
                                    (p[6].parse::<f32>(), p[7].parse::<f32>(), p[8].parse::<f32>())
                                {
                                    return Some((p[0].to_string(), [r, g, b]));
                                }
                            }
                        }
                    }
                }
            }
        }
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
            let color = self.collaborator_color_for_user(live, uid);
            return Some((name, color));
        }
        None
    }

    /// Remote collaborators' cursor/selection overlays for an open script tab.
    pub fn live_script_remote_cursors(
        &self,
        reference: rbx_types::Ref,
    ) -> Vec<(String, [f32; 3], Vec<rustudio_net::jupiter::CursorSpan>)> {
        if let Ok(spec) = std::env::var("RUSTUDIO_DEBUG_REMOTE_CURSORS") {
            if !spec.trim().is_empty() {
                let mut debug_out = Vec::new();
                for raw in spec.split(';') {
                    let p: Vec<&str> = raw.split(',').map(str::trim).collect();
                    if p.len() < 8 {
                        continue;
                    }
                    if let (Ok(r), Ok(g), Ok(b), Ok(al), Ok(ac), Ok(pl), Ok(pc)) = (
                        p[1].parse::<f32>(),
                        p[2].parse::<f32>(),
                        p[3].parse::<f32>(),
                        p[4].parse::<usize>(),
                        p[5].parse::<usize>(),
                        p[6].parse::<usize>(),
                        p[7].parse::<usize>(),
                    ) {
                        debug_out.push((
                            p[0].to_string(),
                            [r, g, b],
                            vec![rustudio_net::jupiter::CursorSpan {
                                anchor_line: al,
                                anchor_col: ac,
                                pos_line: pl,
                                pos_col: pc,
                            }],
                        ));
                    }
                }
                if !debug_out.is_empty() {
                    return debug_out;
                }
            }
        }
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

    fn send_collab_status(live: &mut LiveView, status: u32) {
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

    fn ensure_live_scripting_config_sent(live: &mut LiveView) -> Result<(), String> {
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

    /// Registers an open script tab with `LiveScriptingService` (Jupiter OT) or
    /// `VersionControlService` (Drafts), plus `RemoteCursorService` and collaborator status.
    pub fn live_script_opened(&mut self, reference: rbx_types::Ref) {
        let collab_editing = self.live_collab_editing_enabled();
        let Some((guid, current_source)) = self.game.doc.dom.get_by_ref(reference).and_then(|i| {
            if !matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                return None;
            }
            let guid = match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                Some(rbx_types::Variant::String(g)) if !g.is_empty() => g.clone(),
                _ => return None,
            };
            let src = match i.properties.get(&rbx_dom_weak::ustr("Source")) {
                Some(rbx_types::Variant::String(s)) => s.clone(),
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
    pub fn live_script_closed(&mut self, reference: rbx_types::Ref) {
        let guid = self.game.doc.dom.get_by_ref(reference).and_then(|i| {
            match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                Some(rbx_types::Variant::String(g)) if !g.is_empty() => Some(g.clone()),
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

    /// Broadcasts the local caret/selection to peers via `RemoteCursorService`
    /// (throttled in Live Scripting mode).
    pub fn live_script_cursor_moved(
        &mut self,
        reference: rbx_types::Ref,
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
                Some(rbx_types::Variant::String(g)) if !g.is_empty() => Some(g.clone()),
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
            if *prev == key || at.elapsed() < std::time::Duration::from_millis(80) {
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
                .insert(reference, (key, std::time::Instant::now()));
        }
    }

    /// Server base source for a script in an active Team Create session (used
    /// for inline draft diff bars in the script editor gutter).
    pub fn live_script_base_source(&self, reference: rbx_types::Ref) -> Option<String> {
        let live = self.cloud.live.as_ref().filter(|l| l.document_id == Some(self.game.doc.id))?;
        let id = live.model.server_id(reference)?;
        live.drafts.source(id).map(str::to_string)
    }

    fn commit_live_draft(&mut self, server_id: u64, overwrite: bool) {
        let Some(live) = self
            .cloud
            .live
            .as_mut()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        else {
            return;
        };
        let Some(reference) = live.model.reference(server_id) else {
            self.error("The script was removed on the server; use Restore in Drafts to recreate it.");
            return;
        };
        let result = live.drafts.commit_text(server_id, overwrite).and_then(|text| {
            let inst = self
                .game
                .doc
                .dom
                .get_by_ref(reference)
                .ok_or("The script was removed")?;
            let guid = inst
                .properties
                .get(&"ScriptGuid".into())
                .and_then(|v| {
                    if let rbx_types::Variant::String(g) = v {
                        Some(g.clone())
                    } else {
                        None
                    }
                });
            if let (Some(service), Some(guid)) = (live.script_service, guid) {
                Self::ensure_live_scripting_config_sent(live)?;
                let request = live.next_script_request;
                live.next_script_request = live
                    .next_script_request
                    .checked_add(1)
                    .ok_or("Script request counter exhausted")?;
                let base = live
                    .drafts
                    .source(server_id)
                    .ok_or("The server source is unavailable")?;
                let args = rustudio_net::scripts::replace(request, &guid, base, &text);
                live.session
                    .send_event(
                        service,
                        "LiveScriptingService".into(),
                        "SendAtomicOperation".into(),
                        args,
                    )
                    .map_err(|e| e.to_string())?;
                live.script_commits
                    .insert(request, (server_id, std::time::Instant::now(), text, false));
                Ok(true)
            } else {
                live.session
                    .send_property(
                        server_id,
                        inst.class.to_string(),
                        "Source".into(),
                        rustudio_net::replicator::PropValue::String(text),
                    )
                    .map_err(|e| e.to_string())?;
                live.drafts.submitted(server_id);
                Ok(false)
            }
        });
        match result {
            Ok(true) => self.info("Waiting for the server to confirm the script commit"),
            Ok(false) => self.info("Script draft sent; its recovery copy is retained"),
            Err(error) => self.error(error),
        }
    }

    pub fn live_draft_toolbar(&mut self,ui:&mut egui::Ui,reference:rbx_types::Ref) {
        let Some(live)=self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id)) else {return;};
        let Some(id)=live.model.server_id(reference) else {return;};
        let Some(draft)=live.drafts.get(id).cloned() else {
            return;
        };
        let conflict=live.drafts.conflict(id);
        let committing=live.script_commits.values().any(|(script,_,_,_)| *script==id);
        let server=live.drafts.source(id).unwrap_or("").to_string();
        let mut action=0;
        egui::Frame::NONE
            .fill(theme::panel_dark())
            .stroke(egui::Stroke::new(1.0, if conflict { theme::warn() } else { theme::divider() }))
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let dot_col = if conflict { theme::warn() } else { theme::accent() };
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
                        .color(if conflict { theme::warn() } else { theme::text() }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !committing,
                                egui::Button::new(egui::RichText::new("Discard").size(11.5).color(theme::text_dim())),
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
                                    egui::Button::new(egui::RichText::new(label).size(11.5).color(theme::text_on(theme::accent())))
                                        .fill(theme::accent()),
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
                crate::drafts_panel::draw_source_diff(
                    ui,
                    ("live_draft_diff", id),
                    "Server",
                    "My Draft",
                    &server,
                    &draft.text,
                    200.0,
                );
            });
        }
        if action == 1 {
            self.commit_live_draft(id, conflict);
        } else if action == 2 {
            self.discard_live_draft(reference);
        }
    }

    pub fn discard_live_draft(&mut self,reference:rbx_types::Ref) {
        let Some(live)=self.cloud.live.as_mut() else {return;};
        let Some(id)=live.model.server_id(reference) else {return;};
        self.discard_live_draft_by_id(id);
    }

    fn discard_live_draft_by_id(&mut self, server_id: u64) {
        let Some(live) = self.cloud.live.as_mut() else {
            return;
        };
        live.deleted_drafts.remove(&server_id);
        let reference = live.model.reference(server_id);
        if let Some(source) = live.drafts.discard(server_id) {
            if let Some(reference) = reference {
                if self.game.doc.dom.get_by_ref(reference).is_some() {
                    self.game.doc.set_props(
                        "Discard script draft",
                        vec![(reference, "Source".into(), rbx_types::Variant::String(source.clone()))],
                        None,
                    );
                    if let Some(buf) = self.scripts.bufs.get_mut(&reference) {
                        buf.text = source;
                    }
                }
            }
        }
    }

    /// Dockable native Drafts panel (`Tab::Drafts`, Window > Script > Drafts).
    pub fn drafts_panel_ui(&mut self, ui: &mut egui::Ui) {
        let collab_editing = self.live_collab_editing_enabled();
        let (live_active, entries) = if let Some(live) = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.document_id == Some(self.game.doc.id))
        {
            let mut list: Vec<crate::drafts_panel::DraftEntry> = Vec::new();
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
                    } else if let Some((name, class, guid)) = live.deleted_drafts.get(&sid) {
                        (
                            name.clone(),
                            live.labels
                                .get(&sid)
                                .cloned()
                                .unwrap_or_else(|| name.clone()),
                            class.clone(),
                            guid.clone(),
                            true,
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
                let mut peer_editors = Vec::new();
                if !script_guid.is_empty() {
                    if let Some(uids) = live.vc_script_editors.get(&script_guid) {
                        for &uid in uids {
                            if Some(uid) == live.owner_user {
                                continue;
                            }
                            let label = live
                                .players
                                .iter()
                                .find(|(_, &u)| u == uid)
                                .and_then(|(&pid, _)| live.model.reference(pid))
                                .and_then(|r| self.game.doc.dom.get_by_ref(r))
                                .map(|p| p.name.clone())
                                .unwrap_or_else(|| format!("User {uid}"));
                            peer_editors.push(label);
                        }
                        peer_editors.sort();
                    }
                }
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
                    peer_editors,
                });
            }
            list.sort_by(|a, b| a.full_path.cmp(&b.full_path));
            (true, list)
        } else {
            (false, Vec::new())
        };

        let actions = crate::drafts_panel::drafts_panel_ui(
            ui,
            &mut self.drafts_panel,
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
                        self.commit_live_draft(sid, false);
                    }
                }
                crate::drafts_panel::DraftsAction::CommitReplacing(sid) => {
                    self.commit_live_draft(sid, true);
                }
                crate::drafts_panel::DraftsAction::Discard(ids) => {
                    for sid in ids {
                        self.discard_live_draft_by_id(sid);
                    }
                }
                crate::drafts_panel::DraftsAction::Restore(sid) => {
                    let restore_info = self.cloud.live.as_ref().and_then(|live| {
                        let draft = live.drafts.get(sid)?.text.clone();
                        let (name, class, _) = live
                            .deleted_drafts
                            .get(&sid)
                            .cloned()
                            .unwrap_or_else(|| ("RestoredScript".into(), "Script".into(), String::new()));
                        Some((name, class, draft))
                    });
                    if let Some((name, class, text)) = restore_info {
                        let target_service = match class.as_str() {
                            "LocalScript" => "StarterPlayer",
                            "ModuleScript" => "ReplicatedStorage",
                            _ => "ServerScriptService",
                        };
                        let parent = self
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
                                    .is_some_and(|i| i.class.as_str() == target_service)
                            })
                            .or_else(|| self.game.doc.workspace())
                            .unwrap_or_else(|| self.game.doc.dom.root_ref());
                        let new_ref = self.game.doc.insert(
                            parent,
                            rbx_dom_weak::InstanceBuilder::new(class)
                                .with_name(name.clone())
                                .with_property("Source", rbx_types::Variant::String(text)),
                        );
                        self.discard_live_draft_by_id(sid);
                        self.open_script.push(new_ref);
                        self.info(format!("Restored deleted draft \"{name}\" under {target_service}."));
                    }
                }
            }
        }
    }

    /// Streams in-progress terrain brush chunks at 20 Hz (50 ms) matching
    /// Roblox Studio's `ReplicationSend` `0x8d mode 2` cadence, without
    /// re-encoding `SmoothGrid` or splitting the single undo step on release.
    fn flush_live_terrain_brush(&mut self, live: &mut LiveView) {
        let Some((lo, hi)) = self.terrain_ed.live_dirty_box else {
            return;
        };
        if live
            .last_terrain_flush
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(50))
        {
            return;
        }
        let Some(terrain_ref) = self.terrain_ref() else {
            return;
        };
        let Some(id) = live.model.server_id(terrain_ref) else {
            return;
        };
        let Some((after, _, _)) = self.game.terrain_brushed.as_ref() else {
            return;
        };
        self.terrain_ed.live_dirty_box = None;
        live.last_terrain_flush = Some(std::time::Instant::now());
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
        if chunks.is_empty() {
            return;
        }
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

    /// Flushes any pending Team Create journal marks immediately (for example,
    /// between back-to-back MCP calls or while backgrounded on mobile).
    pub(crate) fn mcp_flush_live_edits(&mut self) {
        let Some(mut live) = self.cloud.live.take() else { return };
        if live.document_id == Some(self.game.doc.id) {
            self.flush_live_marks(&mut live);
        }
        self.cloud.live = Some(live);
    }

    fn flush_live_marks(&mut self, live: &mut LiveView) {
        self.flush_live_terrain_brush(live);
        match self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate) {
            rustudio_core::doc::Marks::Some(marks) if !marks.is_empty() => {
                self.send_live_edits(live, &marks);
            }
            rustudio_core::doc::Marks::Some(_) => {
                let window = live.unconfirmed_window();
                while live.sent.front().is_some_and(|(at, _)| at.elapsed() > window) {
                    live.sent.pop_front();
                }
            }
            // The journal overflowed: which edits were made is unknown.
            rustudio_core::doc::Marks::All => {
                live.sync_failed = true;
                live.unsynced.push(UnsyncedEdit {
                    reference: None,
                    path: None,
                    message: "a burst of edits too large for the change journal".into(),
                });
                self.error("Team Create: too many edits at once to synchronize; keep a local copy and reopen the live place");
            }
        }
    }

    /// Sends one frame's journal marks, planned by [`crate::live_sync`].
    fn send_live_edits(&mut self, live: &mut LiveView, marks: &[rustudio_core::doc::Mark]) {
        use crate::live_sync::LiveOp;
        let collab_editing = self.live_collab_editing_enabled();
        crate::live_sync::renew_shared_script_guids(&mut self.game.doc, &live.model, marks);
        let session = &live.session;
        let plan = crate::live_sync::plan(&self.game.doc, &mut live.model, marks, &mut || session.allocate_id().map_err(|e| e.to_string()));
        for (reference, message) in plan.skipped {
            let path = crate::live_sync::path(&self.game.doc, reference);
            self.warn(format!("Team Create: not synchronized: {message}"));
            live.unsynced.push(UnsyncedEdit { reference: Some(reference), path: Some(path), message });
        }
        for (reference, message) in plan.unsynced {
            let path = crate::live_sync::path(&self.game.doc, reference);
            live.sync_failed = true;
            self.warn(format!("Team Create: not synchronized: {message}"));
            live.unsynced.push(UnsyncedEdit { reference: Some(reference), path: Some(path), message });
        }
        for op in plan.ops {
            let (reference, path, label, result) = match op {
                LiveOp::Create { reference, id, class, parent, props } => {
                    let path = crate::live_sync::path(&self.game.doc, reference);
                    let label = format!("created {path}");
                    if matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                        let source = props
                            .iter()
                            .find_map(|(n, v)| (n == "Source").then(|| live_source_text(v)).flatten())
                            .or_else(|| {
                                self.game.doc.prop(reference, "Source").and_then(|v| match v {
                                    rbx_types::Variant::String(s) => Some(s),
                                    _ => None,
                                })
                            })
                            .unwrap_or_default();
                        let guid = self.game.doc.prop(reference, "ScriptGuid").and_then(|v| {
                            if let rbx_types::Variant::String(g) = v { Some(g) } else { None }
                        });
                        if let Err(error) = live.drafts.register(id, guid.as_deref(), source) {
                            self.warn(error);
                        }
                    }
                    live.labels.insert(id, path.clone());
                    log::info!("Team Create: {label} ({class} {id:#x} under {parent:#x})");
                    (reference, path, label, live.session.send_create(id, class, parent, props))
                }
                LiveOp::Reparent { reference, id, parent } => {
                    let path = crate::live_sync::path(&self.game.doc, reference);
                    (reference, path.clone(), format!("moved {path}"), live.session.send_reparent(id, parent))
                }
                LiveOp::Property { reference, id, class, name, value } => {
                    let path = crate::live_sync::path(&self.game.doc, reference);
                    (reference, path.clone(), format!("set {path}.{name}"), live.session.send_property(id, class, name, value))
                }
                LiveOp::Source { id, text } => {
                    let reference = live.model.reference(id);
                    if collab_editing {
                        if let Err(error) = live.drafts.edit(id, text) {
                            self.warn(error);
                        } else if let Some(guid) = reference
                            .and_then(|r| self.game.doc.prop(r, "ScriptGuid"))
                            .and_then(|v| match v {
                                rbx_types::Variant::String(g) if !g.is_empty() => Some(g),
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
                    // Live Scripting mode (Roblox Studio default): sync edits straight to the server!
                    let path = reference
                        .map(|r| crate::live_sync::path(&self.game.doc, r))
                        .or_else(|| live.labels.get(&id).cloned())
                        .unwrap_or_else(|| format!("server #{id}"));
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
                                        live.sent.push_back((std::time::Instant::now(), format!("edited {path}")));
                                        synced_via_ot = true;
                                    }
                                } else {
                                    synced_via_ot = true;
                                }
                            }
                        }
                    }
                    if !synced_via_ot {
                        let inst_meta = reference.and_then(|r| self.game.doc.dom.get_by_ref(r)).map(|i| {
                            let guid = match i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                                Some(rbx_types::Variant::String(g)) if !g.is_empty() => Some(g.clone()),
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
                                let args = rustudio_net::scripts::replace(request, guid, &base, &text);
                                match live.session.send_event(
                                    service,
                                    "LiveScriptingService".into(),
                                    "SendAtomicOperation".into(),
                                    args,
                                ) {
                                    Ok(()) => {
                                        live.script_commits.insert(
                                            request,
                                            (id, std::time::Instant::now(), text.clone(), true),
                                        );
                                        live.drafts.receive(id, text);
                                        live.sent.push_back((std::time::Instant::now(), format!("edited {path}")));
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
                                live.sent.push_back((std::time::Instant::now(), format!("edited {path}")));
                            }
                        }
                    }
                    continue;
                }
                LiveOp::Delete { reference, id } => {
                    let path = live.labels.get(&id).cloned().unwrap_or_else(|| crate::live_sync::path(&self.game.doc, reference));
                    let label = format!("deleted {path}");
                    log::info!("Team Create: {label} ({id:#x})");
                    live.deleted.insert(id, (reference, path.clone(), label.clone()));
                    // 0x01 DeleteInstanceItem is the client->server delete; 0x1b DestroyInstanceItem
                    // is server->client only (ClientReplicator::readItem) and causes the TC server
                    // to reset the stream with 0x104 ("Error while receiving data").
                    let res = live.session.send_delete(id);
                    (reference, path, label, res)
                }
                LiveOp::Terrain { reference, id } => {
                    let path = crate::live_sync::path(&self.game.doc, reference);
                    let after = match self.game.doc.prop(reference, "SmoothGrid") {
                        Some(rbx_types::Variant::BinaryString(bytes)) => {
                            rustudio_core::terrain::Voxels::decode(bytes.as_ref())
                        }
                        None => Ok(rustudio_core::terrain::Voxels::empty()),
                        _ => Err("SmoothGrid is not a BinaryString".into()),
                    };
                    let after = match after {
                        Ok(v) => v,
                        Err(e) => {
                            let msg = format!("edited {path} terrain: {e}");
                            live.sync_failed = true;
                            self.warn(format!("Team Create: not synchronized: {msg}"));
                            live.unsynced.push(UnsyncedEdit { reference: Some(reference), path: Some(path), message: msg });
                            continue;
                        }
                    };
                    let before = live
                        .terrain_synced
                        .clone()
                        .or_else(|| live.terrain_shared.as_ref().map(|s| s.snapshot().0))
                        .unwrap_or_else(rustudio_core::terrain::Voxels::empty);
                    let chunks = diff_terrain_chunks(&before, &after);
                    if chunks.is_empty() {
                        live.terrain_synced = Some(after);
                        continue;
                    }
                    for chunk in &chunks {
                        live.terrain_lods.insert(chunk.origin, chunk.lod);
                    }
                    live.terrain_synced = Some(after);
                    let mut send_res = Ok(());
                    for batch in chunks.chunks(64) {
                        if let Err(e) = live.session.send_terrain(id, batch.to_vec()) {
                            send_res = Err(e);
                            break;
                        }
                    }
                    (reference, path.clone(), format!("edited {path} terrain"), send_res)
                }
            };
            match result {
                Ok(()) => live.sent.push_back((std::time::Instant::now(), label)),
                Err(error) => {
                    live.sync_failed = true;
                    self.warn(format!("Team Create: {label} was not sent: {error}"));
                    live.unsynced.push(UnsyncedEdit { reference: Some(reference), path: Some(path), message: label });
                }
            }
        }
        // Kept for the disconnect report only.
        let window = live.unconfirmed_window();
        while live.sent.front().is_some_and(|(at, _)| at.elapsed() > window) { live.sent.pop_front(); }
    }

    /// Instances the server sent under one referent: rustudio can't name
    /// either, so it won't edit or delete them (a delete by that referent
    /// could remove the other one).
    fn report_live_conflicts(&mut self, live: &mut LiveView) {
        for (id, first, second) in live.model.take_conflicts() {
            let (a, b) = (crate::live_sync::path(&self.game.doc, first), crate::live_sync::path(&self.game.doc, second));
            log::warn!("Team Create (place={}): referent {id:#x} is used by both {a} and {b}", live.place);
            self.error(format!("Team Create: the server holds two instances under one referent ({a} and {b}); rustudio will not edit or delete either. Change them in Roblox Studio"));
        }
    }

    /// After a disconnect: the edits that never left, and the ones sent just
    /// before it that the server may not have applied (it doesn't confirm
    /// edits; a reset drops whatever it had not processed).
    fn report_live_loss(&mut self, live: &LiveView) {
        let window = live.unconfirmed_window();
        let recent: Vec<&String> = live.sent.iter().filter(|(at, _)| at.elapsed() <= window).map(|(_, l)| l).collect();
        if live.unsynced.is_empty() && recent.is_empty() { return; }
        let list = |items: &[&String]| {
            let mut text = items.iter().take(12).map(|l| format!("\n  • {l}")).collect::<String>();
            if items.len() > 12 { text += &format!("\n  … and {} more (all in the log)", items.len() - 12); }
            text
        };
        let mut message = String::from("Team Create disconnected. Your local copy still has every edit; the server may not.");
        if !live.unsynced.is_empty() {
            let items: Vec<&String> = live.unsynced.iter().map(|u| &u.message).collect();
            message += &format!("\n{} local edit(s) never reached the server:{}", items.len(), list(&items));
        }
        if !recent.is_empty() {
            message += &format!("\n{} edit(s) sent in the last {} s before the disconnect may not have been applied:{}", recent.len(), window.as_secs(), list(&recent));
        }
        message += "\nKeep a local copy (File > Save As), then reopen the live place and compare.";
        for label in live.unsynced.iter().map(|u| &u.message).chain(recent.iter().copied()) { log::warn!("Team Create edit possibly not on the server (place={}): {label}", live.place); }
        self.error(message);
    }

    fn poll_live_team_create(&mut self, ctx: &egui::Context) {
        use rustudio_net::live::LiveEvent;
        let Some(mut live) = self.cloud.live.take() else {
            self.poll_live_reconnect(ctx);
            return;
        };
        if live.document_id.is_none() {
            if let Some(rec) = self.cloud.live_reconnect.as_ref().filter(|r| r.in_flight) {
                let edit_doc = self
                    .game
                    .play_saved_doc()
                    .filter(|d| d.id == rec.doc_id)
                    .unwrap_or(&self.game.doc);
                if self.game.doc.id != rec.doc_id
                    && !self.game.play_saved_doc().is_some_and(|d| d.id == rec.doc_id)
                {
                    self.cloud.live_reconnect = None;
                    return;
                }
                if edit_doc.place_revision != rec.disconnect_revision {
                    self.cloud.live_reconnect = None;
                    self.cloud.live_banner_dismissed = false;
                    self.warn("Team Create auto-reconnect paused to keep your local edits.");
                    return;
                }
            }
        }
        let live_doc = live.document_id.unwrap_or(live.requested_document_id);
        if live_doc != self.game.doc.id {
            // Play shows its own document and keeps the live one aside: the
            // session stays (server changes wait in its bounded queue and
            // apply when Play stops). This returned without putting it back,
            // so the first frame of Play (an MCP play call included) dropped
            // the connection without a word, and every edit after it stayed
            // local while the window still looked live.
            if self.game.play_saved_doc().is_some_and(|d| d.id == live_doc) {
                self.cloud.live = Some(live);
                return;
            }
            // Another place replaced it: the session ends, and says so.
            log::info!("Team Create: left the live session of place {} (another place was opened)", live.place);
            self.warn(format!("Left the live Team Create session of place {}: another place was opened", live.place));
            self.note_live_ended(&live, "another place was opened");
            self.report_live_loss(&live);
            return;
        }
        if live.document_id.is_some() {
            self.flush_live_marks(&mut live);
        }
        if live.sync_failed {
            self.fail_live_save(&mut live, "Save blocked because some local edits have not synchronized; retain a local copy and reopen the live place");
        }
        if let Some(save) = live.save_pending.as_mut() {
            if save.sent.is_none() {
                if let Some(service) = live.publish_service {
                    use rustudio_net::replicator::PropValue as P;
                    let options=P::Dictionary(vec![("publish".into(),P::Bool(save.vt==VersionType::Published)),("upload_to_edge".into(),P::Bool(false))]);
                    match live.session.send_event(service,"TeamCreatePublishService".into(),"TeamCreatePlaceUploadRequest".into(),vec![options]) {
                        Ok(()) => save.sent=Some(std::time::Instant::now()),
                        Err(error) => self.fail_live_save(&mut live, error.to_string()),
                    }
                } else {
                    self.fail_live_save(&mut live, "The live server does not expose saving yet");
                }
            } else if save.sent.is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(120)) {
                self.fail_live_save(&mut live, "The Team Create server has not confirmed the save; check Version History before retrying");
            }
        }
        let mut keep = true;
        let mut changed = false;
        // What the server's ops touched, so the scene, physics and effects
        // update only that instead of rebuilding everything (a full rebuild
        // per batch reset every particle and hitched ~twice a second, when a
        // collaborator's camera presence arrived).
        let mut live_marks: Vec<rustudio_core::doc::Mark> = Vec::new();
        let mut live_rebuild = false;
        let mut terrain_packets = Vec::new();
        let was_dirty = self.game.doc.dirty();
        // The saved terrain arrived (see `saved_terrain`): it goes in as the
        // server's own data, never sent back.
        if let Some(saved) = live.saved_terrain.as_ref().and_then(|rx| rx.try_recv().ok()) {
            live.saved_terrain = None;
            if live.document_id == Some(self.game.doc.id) {
                let mut loaded_voxels = false;
                let mut loaded_style = false;
                if let Some(ws) = self.game.doc.workspace() {
                    if let Some(terrain) = self.game.doc.find_child(ws, "Terrain") {
                        let need_voxels = live_terrain_without_voxels(&self.game.doc) == Some(terrain);
                        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(terrain) {
                            if need_voxels {
                                if let Some(grid) = saved.smooth_grid {
                                    if let Ok(voxels) = rustudio_core::terrain::Voxels::decode(&grid) {
                                        live.terrain_synced = Some(voxels);
                                    }
                                    inst.properties.insert("SmoothGrid".into(), rbx_types::Variant::BinaryString(grid.into()));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "SmoothGrid".into()));
                                    loaded_voxels = true;
                                }
                            }
                            if !inst.properties.contains_key(&rbx_dom_weak::ustr("MaterialColors")) {
                                if let Some(colors) = saved.material_colors {
                                    inst.properties.insert("MaterialColors".into(), rbx_types::Variant::BinaryString(colors.into()));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "MaterialColors".into()));
                                    loaded_style = true;
                                }
                            }
                            if !inst.properties.contains_key(&rbx_dom_weak::ustr("GrassLength")) {
                                if let Some(gl) = saved.grass_length {
                                    inst.properties.insert("GrassLength".into(), rbx_types::Variant::Float32(gl));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "GrassLength".into()));
                                    loaded_style = true;
                                }
                            }
                            if !inst.properties.contains_key(&rbx_dom_weak::ustr("Decoration")) {
                                if let Some(dec) = saved.decoration {
                                    inst.properties.insert("Decoration".into(), rbx_types::Variant::Bool(dec));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "Decoration".into()));
                                    loaded_style = true;
                                }
                            }
                        }
                    }
                }
                if let Some(use_2022) = saved.use_2022_materials {
                    let root = self.game.doc.dom.root_ref();
                    if let Some(ms) = self.game.doc.find_child(root, "MaterialService") {
                        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(ms) {
                            let has_2022 = inst.properties.contains_key(&rbx_dom_weak::ustr("Use2022Materials"))
                                || inst.properties.contains_key(&rbx_dom_weak::ustr("Use2022MaterialsXml"));
                            if !has_2022 {
                                inst.properties.insert("Use2022MaterialsXml".into(), rbx_types::Variant::Bool(use_2022));
                                live_marks.push(rustudio_core::doc::Mark::Prop(ms, "Use2022MaterialsXml".into()));
                                loaded_style = true;
                            }
                        }
                    }
                }
                if loaded_voxels || loaded_style {
                    changed = true;
                    if loaded_voxels {
                        self.info("Team Create: terrain loaded from the place's saved version");
                    }
                }
            }
        }
        // Limit UI work per frame while retaining the stream's batch ordering.
        // During initial join (modal progress dialog only), grant a generous
        // drain slice so 500k+ instance places ingest quickly without backpressuring
        // QUIC into a server stream reset (0x106).
        let started = std::time::Instant::now();
        let joining_now = live.document_id.is_none();
        let budget = std::time::Duration::from_millis(if joining_now {
            120
        } else if live.backlogged {
            60
        } else {
            12
        });
        live.backlogged = true;
        while started.elapsed() < budget {
            let event = match live.session.events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    live.backlogged = false;
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.warn("Team Create connection ended"); self.note_live_ended(&live, "the connection ended"); self.report_live_loss(&live); keep = false; break;
                }
            };
            match event {
                LiveEvent::Stage(stage) => {
                    log::info!("Team Create join stage (place={}): {stage:?}", live.place);
                    if live.document_id.is_none() {
                        if let Some(j) = self.cloud.join.as_mut() { j.stage(stage); }
                    }
                }
                LiveEvent::Waiting(attempt, message) => {
                    if let Some(j) = self.cloud.join.as_mut() { j.waiting(attempt, message); }
                }
                LiveEvent::InitialProgress { instances, batches } => {
                    if live.document_id.is_none() {
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.progress(instances, batches);
                        }
                        ctx.request_repaint();
                    }
                }
                LiveEvent::InitialModel(init) => {
                    if live.document_id.is_none() {
                        live.initial_model_used = true;
                        live.model = init.model;
                        terrain_packets.extend(init.terrain);
                        for (pid, sel) in init.selections {
                            live.selections.insert(pid, sel.into_iter().collect());
                        }
                        let n = live.model.instance_count();
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.data(n);
                        }
                    }
                }
                LiveEvent::Batch(ops) => {
                    let joining = live.document_id.is_none();
                    if live.document_id.is_some() {
                        std::mem::swap(live.model.dom_mut(), &mut self.game.doc.dom);
                    }
                    for op in ops {
                        if let rustudio_net::replicator::RepOp::Terrain { id, chunks } = op {
                            terrain_packets.push((id, chunks));
                            continue;
                        }
                        if let rustudio_net::replicator::RepOp::NewInstance { id, .. } | rustudio_net::replicator::RepOp::ChangeProperty { id, .. } | rustudio_net::replicator::RepOp::ChangeAttribute { id, .. } | rustudio_net::replicator::RepOp::Reparent { id, .. } = &op {
                            if let Some((reference, path, label)) = live.deleted.remove(id) {
                                let message = format!("{label}: the server still has it (it sent a change to it after the delete); delete it again or in Roblox Studio");
                                log::warn!("Team Create (place={}): {message} ({id:#x})", live.place);
                                self.error(format!("Team Create: {message}"));
                                live.sync_failed = true;
                                live.unsynced.push(UnsyncedEdit { reference: Some(reference), path: Some(path), message });
                            }
                        }
                        if let rustudio_net::replicator::RepOp::Event {id,name,args} = &op {
                            if Some(*id)==live.script_service && name=="LiveScriptingService.SendAtomicUpdateResponse" {
                                use rustudio_net::replicator::PropValue as P;
                                if let [P::Int(request) | P::Int64(request), P::Enum(status)] = args.as_slice() {
                                    if let Some((script,_,text,is_live_auto))=live.script_commits.remove(request) {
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
                            if Some(*id) == live.script_service && name == "LiveScriptingService.OpenedWithSource" {
                                use rustudio_net::replicator::PropValue as P;
                                if let [P::Int(sid) | P::Int64(sid), P::String(source)] = args.as_slice() {
                                    if let Some(&script_ref) = live.ot_by_session_id.get(&(*sid as i32)) {
                                        if let Some(client) = live.live_ot_sessions.get_mut(&script_ref) {
                                            client.on_opened(source.clone());
                                        }
                                        if let Some(server_id) = live.model.server_id(script_ref) {
                                            live.drafts.receive(server_id, source.clone());
                                        }
                                        if let Some(inst) = live.model.dom_mut().get_by_ref_mut(script_ref) {
                                            inst.properties.insert(
                                                rbx_dom_weak::ustr("Source"),
                                                rbx_types::Variant::String(source.clone()),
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
                            if Some(*id) == live.script_service && name == "LiveScriptingService.SendOperation" {
                                use rustudio_net::replicator::PropValue as P;
                                if let [P::Int(sid) | P::Int64(sid), P::String(op_json)] = args.as_slice() {
                                    if let Ok(remote_op) = rustudio_net::jupiter::JupiterOp::from_json(op_json) {
                                        if let Some(&script_ref) = live.ot_by_session_id.get(&(*sid as i32)) {
                                            if let Some(client) = live.live_ot_sessions.get_mut(&script_ref) {
                                                let (new_text, transformed_atoms) = client.receive_remote(&remote_op);
                                                if let Some(server_id) = live.model.server_id(script_ref) {
                                                    live.drafts.receive(server_id, new_text.clone());
                                                }
                                                if let Some(inst) = live.model.dom_mut().get_by_ref_mut(script_ref) {
                                                    inst.properties.insert(
                                                        rbx_dom_weak::ustr("Source"),
                                                        rbx_types::Variant::String(new_text.clone()),
                                                    );
                                                }
                                                if let Some(buf) = self.scripts.bufs.get_mut(&script_ref) {
                                                    buf.text = new_text.clone();
                                                }
                                                // Shift the local TextEdit caret/selection around remote edits cleanly.
                                                let ed_id = egui::Id::new(("script_text", script_ref));
                                                if let Some(mut st) = egui::TextEdit::load_state(ctx, ed_id) {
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
                                    if let Some(script_ref) = live.ot_by_session_id.remove(&(*sid as i32)) {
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
                            if Some(*id) == live.script_service && name == "LiveScriptingService.BroadcastMessage" {
                                use rustudio_net::replicator::PropValue as P;
                                if let Some(P::String(msg)) = args.first() {
                                    match args.get(1) {
                                        Some(P::Enum(1)) => self.warn(format!("Team Create: {msg}")),
                                        Some(P::Enum(2)) => self.error(format!("Team Create: {msg}")),
                                        _ => self.info(format!("Team Create: {msg}")),
                                    }
                                }
                            }
                            if Some(*id) == live.remote_cursor_service
                                && (name == "RemoteCursorService.BroadcastRemoteCursorPositions"
                                    || name == "RemoteCursorService.BroadcastRemoteCursorPositionsWithConnectionId")
                            {
                                use rustudio_net::replicator::PropValue as P;
                                let (target_ref, json_opt): (Option<rbx_types::Ref>, Option<&str>) = match args.as_slice() {
                                    [P::String(guid), P::String(json)] => {
                                        let r = live
                                            .live_ot_sessions
                                            .iter()
                                            .find(|(_, c)| c.script_guid == *guid)
                                            .map(|(&r, _)| r)
                                            .or_else(|| {
                                                live.model.dom_mut().descendants().find_map(|i| {
                                                    matches!(
                                                        i.properties.get(&rbx_dom_weak::ustr("ScriptGuid")),
                                                        Some(rbx_types::Variant::String(g)) if g == guid
                                                    )
                                                    .then_some(i.referent())
                                                })
                                            });
                                        (r, Some(json.as_str()))
                                    }
                                    [P::Int(cid) | P::Int64(cid), P::String(json)] => {
                                        (live.ot_by_session_id.get(&(*cid as i32)).copied(), Some(json.as_str()))
                                    }
                                    [P::Ref(Some(script_sid)), P::String(json)] => {
                                        (live.model.reference(*script_sid), Some(json.as_str()))
                                    }
                                    _ => (None, None),
                                };
                                if let (Some(script_ref), Some(json)) = (target_ref, json_opt) {
                                    let incoming = rustudio_net::jupiter::decode_remote_cursors(json);
                                    log::debug!(
                                        "Team Create remote cursors ({name}): {} peer(s) for {script_ref:?}",
                                        incoming.len()
                                    );
                                    let slot = live.remote_cursors.entry(script_ref).or_default();
                                    for uc in incoming {
                                        slot.retain(|existing| existing.owner_user_id != uc.owner_user_id);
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
                                        } else if let Some(set) = live.vc_script_editors.get_mut(guid) {
                                            set.remove(&uid);
                                        }
                                    }
                                }
                            }

                            if name=="Player.CloudEditSelectionChanged" {
                                if let Some(rustudio_net::replicator::PropValue::Array(values))=args.first() {
                                    live.selections.insert(*id,values.iter().filter_map(|v| if let rustudio_net::replicator::PropValue::Ref(Some(id))=v {Some(*id)} else {None}).take(512).collect());
                                }
                            }
                            if Some(*id)==live.publish_service && name=="TeamCreatePublishService.TeamCreatePlaceUploadResponse" {
                                use rustudio_net::replicator::PropValue as P;
                                if !matches!(args.first(), Some(P::Bool(true))) {
                                    self.fail_live_save(&mut live, "The Team Create server could not save the place");
                                } else if let Some(save) = live.save_pending.take() {
                                    let version = match args.get(1) {
                                        Some(P::Dictionary(metadata)) => metadata.iter().find_map(|(key, value)| match (key.as_str(), value) {
                                            ("version_number", P::Int(v) | P::Int64(v)) if *v > 0 => Some(*v as u64),
                                            _ => None,
                                        }),
                                        _ => None,
                                    };
                                    if let Some(version) = version {
                                        if let Some(origin) = self.game.doc.cloud.as_mut() {
                                            origin.version = version;
                                        }
                                        self.cloud.last_saved = Some((version, save.vt));
                                    }
                                    self.game.doc.mark_saved_at(save.revision);
                                    let place_name = live.origin.as_ref().map(|o| o.name.as_str())
                                        .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.as_str()))
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or_else(|| {
                                            let t = self.game.doc.title.strip_suffix(" (Live)").unwrap_or(&self.game.doc.title);
                                            if t.is_empty() { "Place" } else { t }
                                        })
                                        .to_string();
                                    self.system(format_cloud_save_message(save.vt, &place_name, "", false, None));
                                    if save.vt == VersionType::Published {
                                        let universe_id = live.origin
                                            .as_ref()
                                            .map(|o| o.universe_id)
                                            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.universe_id))
                                            .unwrap_or(live.universe);
                                        self.cloud.toasts.show_published(&place_name, universe_id);
                                        if let (Some(universe_id), Some(av)) = (
                                            (universe_id > 0).then_some(universe_id),
                                            self.game.doc.explicit_avatar_type(),
                                        ) {
                                            let client = self.game.account.shared_client();
                                            self.cloud.spawn(self.cloud.factory(client), move |api, tx| {
                                                if let Some(mut api) = api {
                                                    api.session = api.session.with_timeout(std::time::Duration::from_secs(20));
                                                    if let Err(err) = api.set_universe_avatar_type(universe_id, av) {
                                                        let _ = tx.send(Msg::Log(
                                                            Level::Warn,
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
                            if Some(*id)==live.publish_service && name=="TeamCreatePublishService.TeamCreateErrorStatus" {
                                use rustudio_net::replicator::PropValue as P;
                                match args.first() {
                                    Some(P::Enum(1))=>self.warn("The Team Create place is approaching the save size limit"),
                                    Some(P::Enum(0 | 2)) => self.fail_live_save(&mut live, "The Team Create server reported a save error"),
                                    _=>{},
                                }
                            }
                            if matches!(
                                name.as_str(),
                                "WorkspaceAnnotation.RequestCompleted" | "Annotation.RequestCompleted"
                            ) {
                                use rustudio_net::replicator::PropValue as P;
                                match args.get(2) {
                                    Some(P::Enum(4)) => {
                                        self.warn("Comment was moderated by Roblox.");
                                    }
                                    Some(P::Enum(2)) => {
                                        self.warn("Team Create comment request failed.");
                                    }
                                    _ => {}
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
                        if let rustudio_net::replicator::RepOp::NewInstance { id, class, props, .. } = &op {
                            if class == "Player" {
                                let user = props
                                    .iter()
                                    .find_map(|(k, v)| {
                                        if k == "UserId" {
                                            match v {
                                                rustudio_net::replicator::PropValue::Int(user)
                                                | rustudio_net::replicator::PropValue::Int64(user)
                                                    if *user > 0 =>
                                                {
                                                    Some(*user as u64)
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
                                    if let Err(error) = live.drafts.register(*id, guid, source.unwrap_or_default()) {
                                        self.warn(error);
                                    }
                                    Some(*id)
                                } else {
                                    None
                                }
                            }
                            rustudio_net::replicator::RepOp::ChangeProperty {id,name,value} if name=="Source" => {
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
                                    if let Some(source)=live_source_text(value) {live.drafts.receive(*id,source);}
                                }
                                Some(*id)
                            }
                            _=>None,
                        };
                        let collaborator = match &op { rustudio_net::replicator::RepOp::NewInstance {id, class, ..} if class=="Collaborator" => Some(*id), _ => None };
                        use rustudio_net::replicator::RepOp as Op;
                        let touched = match &op {
                            Op::NewInstance { id, .. } | Op::Reparent { id, .. } => Some((*id, None)),
                            Op::ChangeProperty { id, name, .. } => Some((*id, Some(name.clone()))),
                            Op::ChangeAttribute { id, .. } => Some((*id, Some("Attributes".to_string()))),
                            Op::DeleteInstance { id } => {
                                if live.drafts.get(*id).is_some() {
                                    if let Some(inst) = live
                                        .model
                                        .reference(*id)
                                        .and_then(|r| live.model.dom_mut().get_by_ref(r))
                                    {
                                        let guid = match inst.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                                            Some(rbx_types::Variant::String(g)) => g.clone(),
                                            _ => String::new(),
                                        };
                                        live.deleted_drafts.insert(
                                            *id,
                                            (inst.name.clone(), inst.class.to_string(), guid),
                                        );
                                    }
                                }
                                live_rebuild = true;
                                None
                            }
                            Op::JoinDataBegin => { live_rebuild = true; None }
                            // A listed service may be made here, with children parked for it.
                            Op::Services(_) => { live_rebuild = true; None }
                            Op::Presence { .. } | Op::Event { .. } | Op::Ping(_) | Op::Unhandled { .. } | Op::NetAsset { .. } | Op::Terrain { .. } | Op::StreamInfo { .. } | Op::StreamRegions(_) => None,
                        };
                        live.model.apply(op);
                        // Unions whose geometry just arrived on the 0xa5 channel.
                        for r in live.model.take_resolved() {
                            if !joining {
                                live_marks.push(rustudio_core::doc::Mark::Prop(r, rbx_dom_weak::ustr("SolidMeshHolder")));
                            }
                        }
                        // References sent before the instances they name, filled in now.
                        for (r, name) in live.model.take_resolved_refs() {
                            if !joining {
                                live_marks.push(rustudio_core::doc::Mark::Prop(r, name));
                            }
                        }
                        // The time of day as the server sends it (2026-11-05: rustudio
                        // joined Place B at ~02:xx while the place saves 14:00).
                        if let Some((id, Some(prop))) = &touched {
                            if prop == "TimeOfDay" || prop == "ClockTime" {
                                if let Some(inst) = live.model.reference(*id).and_then(|r| live.model.dom_mut().get_by_ref(r)) {
                                    let value = inst.properties.get(&rbx_dom_weak::ustr(prop)).map(|v| format!("{v:?}")).unwrap_or_default();
                                    let line = format!("Team Create: {} {:?}.{prop} = {value}", inst.class, inst.name);
                                    self.info(line);
                                }
                            }
                        }
                        if !joining {
                            if let Some((id, prop)) = touched {
                                match live.model.reference(id).filter(|r| live.model.dom_mut().get_by_ref(*r).is_some()) {
                                    Some(r) => live_marks.push(match prop {
                                        Some(name) => rustudio_core::doc::Mark::Prop(r, rbx_dom_weak::ustr(&name)),
                                        None => rustudio_core::doc::Mark::Tree(r),
                                    }),
                                    // A NewInstance parked until its parent arrives
                                    // touches nothing yet; a pending drain later
                                    // shows up as its parent's own NewInstance.
                                    None => {}
                                }
                            }
                        }
                        if let Some(id)=source_id {
                            if let Some(reference)=live.model.reference(id) {
                                // Never let a stale replicated `ChangeProperty("Source")`
                                // echo roll back an uncommitted draft, an active Jupiter OT
                                // live-scripting session, or an in-flight atomic update.
                                let keep_text = if let Some(draft)=live.drafts.get(id).filter(|d| !d.submitted) {
                                    Some(draft.text.clone())
                                } else if let Some(client)=live.live_ot_sessions.get(&reference).filter(|c| c.opened) {
                                    Some(client.text.clone())
                                } else {
                                    live.script_commits
                                        .iter()
                                        .filter(|(_, (sid, _, _, _))| *sid == id)
                                        .max_by_key(|(req, _)| *req)
                                        .map(|(_, (_, _, text, _))| text.clone())
                                };
                                if let Some(text) = keep_text {
                                    if let Some(inst)=live.model.dom_mut().get_by_ref_mut(reference) {inst.properties.insert("Source".into(),rbx_types::Variant::String(text));}
                                }
                            }
                        }
                        if let Some(reference) = collaborator.and_then(|id| live.model.reference(id)) { live.collaborators.insert(reference); }
                    }
                    if live.document_id.is_some() {
                        std::mem::swap(live.model.dom_mut(), &mut self.game.doc.dom);
                        changed = true;
                    }
                    if joining {
                        let n = live.model.instance_count();
                        if let Some(j) = self.cloud.join.as_mut() { j.data(n); }
                    }
                }
                LiveEvent::Ready => {
                    self.cloud.join = None;
                    if live.document_id.is_none() {
                        let auto_rec = self.cloud.live_reconnect.take();
                        let manual_rec = std::mem::take(&mut self.cloud.live_reconnect_manual);
                        let was_reconnect = auto_rec.is_some() || manual_rec;
                        if let Some(rec) = &auto_rec {
                            let edit_doc = self
                                .game
                                .play_saved_doc()
                                .filter(|d| d.id == rec.doc_id)
                                .unwrap_or(&self.game.doc);
                            if edit_doc.place_revision != rec.disconnect_revision {
                                self.cloud.live_banner_dismissed = false;
                                self.warn("Team Create auto-reconnect paused to keep your local edits.");
                                keep = false;
                                break;
                            }
                        }
                        let prev_cam = was_reconnect.then(|| self.game.cam.clone());
                        let dom = std::mem::replace(live.model.dom_mut(), rbx_dom_weak::WeakDom::new(
                            rbx_dom_weak::InstanceBuilder::new("DataModel")));
                        let title = live.origin.as_ref().map(|o| o.name.clone())
                            .unwrap_or_else(|| format!("Place {}", live.place));
                        let mut document = Document::from_play_dom(dom, format!("{title} (Live)"));
                        let origin = live.origin.clone().unwrap_or_else(|| CloudOrigin {
                            universe_id: live.universe,
                            place_id: live.place,
                            name: title.clone(),
                            experience: title.clone(),
                            team_create: Some(true),
                            ..CloudOrigin::default()
                        });
                        if let Some(root_inst) = document.dom.get_by_ref_mut(document.dom.root_ref()) {
                            let place_k = rbx_dom_weak::ustr("PlaceId");
                            if !root_inst.properties.contains_key(&place_k) {
                                root_inst
                                    .properties
                                    .insert(place_k, rbx_types::Variant::Int64(live.place as i64));
                            }
                            let game_k = rbx_dom_weak::ustr("GameId");
                            if !root_inst.properties.contains_key(&game_k) {
                                root_inst
                                    .properties
                                    .insert(game_k, rbx_types::Variant::Int64(live.universe as i64));
                            }
                        }
                        document.cloud = Some(origin);
                        document.ensure_current_camera(); // Studio's own, never sent (live_sync::local_camera)
                        self.set_document(document);
                        if let Some(cam) = prev_cam {
                            self.game.cam = cam;
                        }
                        // A test run's --camera holds for the live document too.
                        if let Some([x, y, z, yaw, pitch]) = self.harness.run.camera {
                            self.game.cam.pos = glam::Vec3::new(x, y, z);
                            self.game.cam.yaw = yaw.to_radians();
                            self.game.cam.pitch = pitch.to_radians();
                            self.game.cam.focus = self.game.cam.pos + self.game.cam.forward() * 50.0;
                        }
                        live.document_id = Some(self.game.doc.id);
                        self.cloud.ended_live = None;
                        self.cloud.live_banner_dismissed = false;
                        if was_reconnect {
                            self.cloud.live_reconnected_at = Some((self.game.doc.id, std::time::Instant::now()));
                            ctx.request_repaint();
                        }
                        self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
                        if live.initial_model_used {
                            let mut draft_warnings = Vec::new();
                            for inst in self.game.doc.dom.descendants() {
                                let source = match inst.properties.get(&rbx_dom_weak::ustr("Source")) {
                                    Some(rbx_types::Variant::String(s)) => Some(s.clone()),
                                    _ => None,
                                };
                                let is_script = matches!(
                                    inst.class.as_str(),
                                    "Script" | "LocalScript" | "ModuleScript"
                                );
                                if source.is_some() || is_script {
                                    if let Some(id) = live.model.server_id(inst.referent()) {
                                        let guid = match inst.properties.get(&rbx_dom_weak::ustr("ScriptGuid")) {
                                            Some(rbx_types::Variant::String(g)) => Some(g.as_str()),
                                            _ => None,
                                        };
                                        if let Err(error) = live.drafts.register(id, guid, source.unwrap_or_default()) {
                                            draft_warnings.push(error);
                                        }
                                    }
                                }
                            }
                            for error in draft_warnings {
                                self.warn(error);
                            }
                        }
                        Self::sync_live_peers_from_dom(&self.game.doc.dom, &mut live);
                        live.publish_service = self.game.doc.dom.descendants().find(|i| i.class.as_str()=="TeamCreatePublishService").and_then(|i| live.model.server_id(i.referent()));
                        live.script_service=self.game.doc.dom.descendants().find(|i|i.class.as_str()=="LiveScriptingService").and_then(|i|live.model.server_id(i.referent()));
                        live.version_control_service = self.game.doc.dom.descendants().find(|i| i.class.as_str() == "VersionControlService").and_then(|i| live.model.server_id(i.referent()));
                        live.remote_cursor_service = self.game.doc.dom.descendants().find(|i| i.class.as_str() == "RemoteCursorService").and_then(|i| live.model.server_id(i.referent()));
                        live.collaborators_service = self.game.doc.dom.descendants().find(|i| i.class.as_str() == "CollaboratorsService").and_then(|i| live.model.server_id(i.referent()));
                        live.annotations_service = self.game.doc.dom.descendants().find(|i| i.class.as_str() == "AnnotationsService").and_then(|i| live.model.server_id(i.referent()));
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
                        if was_reconnect {
                            self.info(format!("Reconnected to live Team Create place {}: {} instances", live.place, live.model.instance_count()));
                        } else {
                            self.info(format!("Joined live Team Create place {}: {} instances", live.place, live.model.instance_count()));
                        }
                        rustudio_core::platform::log_memory("after Team Create join");
                        if (live.terrain_lods.is_empty() && terrain_packets.is_empty()
                            && live_terrain_without_voxels(&self.game.doc).is_some())
                            || live_missing_terrain_style(&self.game.doc)
                        {
                            live.saved_terrain = self.game.account.shared_client().and_then(|client| saved_terrain(client, live.place));
                        }
                        self.report_live_conflicts(&mut live);
                    }
                }
                LiveEvent::Identity(user) => {
                    live.owner_user = Some(user);
                    if live.document_id.is_some() {
                        Self::sync_live_peers_from_dom(&self.game.doc.dom, &mut live);
                    }
                    if live.last_collab_status.is_none() && live.collaborators_service.is_some() {
                        Self::send_collab_status(&mut live, 1);
                    }
                }
                LiveEvent::EditRejected(message) => {
                    live.sync_failed = true;
                    self.fail_live_save(&mut live, "The Team Create server rejected a local edit during the save");
                    self.error(format!("Team Create: {message}"));
                }
                LiveEvent::EditFailed { id, error } => {
                    live.sync_failed = true;
                    let reference = live.model.reference(id);
                    let path = live.labels.get(&id).cloned()
                        .or_else(|| reference.map(|r| crate::live_sync::path(&self.game.doc, r)));
                    let what = path.clone().unwrap_or_else(|| format!("instance {id:#x}"));
                    self.error(format!("Team Create: {what} did not reach the server: {error}"));
                    live.unsynced.push(UnsyncedEdit { reference, path, message: format!("{what}: {error}") });
                }
                LiveEvent::PropertySkipped { id, name, reason } => {
                    let reference = live.model.reference(id);
                    let path = live.labels.get(&id).cloned()
                        .or_else(|| reference.map(|r| crate::live_sync::path(&self.game.doc, r)));
                    let what = path.clone().unwrap_or_else(|| format!("instance {id:#x}"));
                    self.warn(format!("Team Create: {what} was created without {name}: {reason}"));
                    live.unsynced.push(UnsyncedEdit { reference, path, message: format!("{what}.{name}: {reason}") });
                }
                LiveEvent::Notice(message) => self.warn(format!("Team Create: {message}")),
                LiveEvent::Error(e) => {
                    if live.document_id.is_none()
                        && self.cloud.live_reconnect.as_ref().is_some_and(|r| r.in_flight)
                    {
                        self.handle_auto_reconnect_failure(&e);
                        keep = false;
                        break;
                    }
                    self.cloud.live_reconnect_manual = false;
                    if live.document_id.is_none() {
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.fail(e.clone());
                        }
                    }
                    self.note_live_ended(&live, &e);
                    self.cloud.live_banner_dismissed = false;
                    self.cloud.live_reconnected_at = None;
                    if self.can_auto_reconnect_live(&live, &e) {
                        let doc_id = live.document_id.unwrap_or(self.game.doc.id);
                        let edit_rev = self
                            .game
                            .play_saved_doc()
                            .filter(|d| d.id == doc_id)
                            .unwrap_or(&self.game.doc)
                            .place_revision;
                        self.cloud.live_reconnect = Some(LiveReconnect {
                            universe: live.universe,
                            place: live.place,
                            origin: live.origin.clone().or_else(|| self.game.doc.cloud.clone()),
                            doc_id,
                            disconnect_revision: edit_rev,
                            attempt: 0,
                            next_at: std::time::Instant::now() + auto_reconnect_backoff(0),
                            in_flight: false,
                        });
                        self.warn(format!("Team Create disconnected ({e}); reconnecting automatically…"));
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                    } else {
                        self.error(format!("Team Create: {e}"));
                        self.cloud.open_error = Some(e);
                        self.report_live_loss(&live);
                    }
                    keep = false;
                    break;
                }
                LiveEvent::Disconnected(e) => {
                    let reason = disconnect_reason(&e);
                    if live.document_id.is_none()
                        && self.cloud.live_reconnect.as_ref().is_some_and(|r| r.in_flight)
                    {
                        self.handle_auto_reconnect_failure(&reason);
                        keep = false;
                        break;
                    }
                    self.cloud.live_reconnect_manual = false;
                    if live.document_id.is_none() { if let Some(j) = self.cloud.join.as_mut() { j.fail(reason.clone()); } }
                    self.note_live_ended(&live, &reason);
                    self.cloud.live_banner_dismissed = false;
                    self.cloud.live_reconnected_at = None;
                    if self.can_auto_reconnect_live(&live, &e) {
                        let doc_id = live.document_id.unwrap_or(self.game.doc.id);
                        let edit_rev = self
                            .game
                            .play_saved_doc()
                            .filter(|d| d.id == doc_id)
                            .unwrap_or(&self.game.doc)
                            .place_revision;
                        self.cloud.live_reconnect = Some(LiveReconnect {
                            universe: live.universe,
                            place: live.place,
                            origin: live.origin.clone().or_else(|| self.game.doc.cloud.clone()),
                            doc_id,
                            disconnect_revision: edit_rev,
                            attempt: 0,
                            next_at: std::time::Instant::now() + auto_reconnect_backoff(0),
                            in_flight: false,
                        });
                        self.warn(format!("Team Create disconnected ({reason}); reconnecting automatically…"));
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                    } else {
                        self.warn(format!("Team Create disconnected: {reason}"));
                        self.report_live_loss(&live);
                    }
                    keep = false;
                    break;
                }
            }
        }
        if !terrain_packets.is_empty() {
            let mut packets = terrain_packets.into_iter();
            if let Some((id, first)) = packets.next() {
                let reference = live.model.reference(id);
                let dom = if live.document_id.is_some() {
                    &mut self.game.doc.dom
                } else {
                    live.model.dom_mut()
                };
                if let Some(inst) = reference.and_then(|r| dom.get_by_ref_mut(r))
                    .filter(|i| i.class.as_str() == "Terrain")
                {
                    let chunks = first.into_iter().chain(
                        packets.filter(|(target, _)| *target == id).flat_map(|(_, chunks)| chunks),
                    );
                    let first_live_packet = live.terrain_lods.is_empty();
                    let applied = write_live_terrain(inst, &mut live.terrain_lods, &mut live.terrain_shared, chunks);
                    if applied != 0 {
                        if first_live_packet {
                            log::info!("Team Create terrain source is the live chunk stream (place={})", live.place);
                        }
                        log::debug!("Team Create applied {applied} terrain chunks (place={})", live.place);
                        live.saved_terrain = None;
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
        if changed {
            Self::sync_live_peers_from_dom(&self.game.doc.dom, &mut live);
            if live.document_id.is_some() { self.report_live_conflicts(&mut live); }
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
            // Server-originated deltas are not local edits; keep `place_revision`
            // intact so deltas flushed in the same frame as a disconnect never
            // falsely pause auto-reconnect or trip the leave-without-edits prompt.
            self.game.doc.place_revision = place_rev_before;
            self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate); // Do not echo server changes.
            if !was_dirty { self.game.doc.mark_saved_at(self.game.doc.place_revision); }
        }
        if ctx.input(|i| !i.raw.events.is_empty()) {live.last_activity=std::time::Instant::now();}
        if live.document_id.is_some()
            && live
                .last_presence
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(200))
        {
            let camera = [self.game.cam.pos.x, self.game.cam.pos.y, self.game.cam.pos.z, self.game.cam.yaw, self.game.cam.pitch];
            if live.last_camera != Some(camera) {
                if let Some(id) = live.own_player {
                    let right = self.game.cam.right(); let up = self.game.cam.up(); let back = -self.game.cam.forward();
                    let value = rustudio_net::replicator::PropValue::CFrame { pos: self.game.cam.pos.to_array(),
                        rot: [right.x, up.x, back.x, right.y, up.y, back.y, right.z, up.z, back.z] };
                    if live.session.send_property(id, "Player".into(), "CloudEditCameraCoordinateFrame".into(), value).is_ok() { live.last_camera = Some(camera); }
                }
            }
            if let Some(player)=live.own_player {
                if self.marquee.is_none() && live.last_selection.as_ref()!=Some(&self.game.doc.selection) {
                    let refs=self.game.doc.selection.iter().filter_map(|r|live.model.server_id(*r)).take(512).map(|id|rustudio_net::replicator::PropValue::Ref(Some(id))).collect();
                    if live.session.send_event(player,"Player".into(),"CloudEditSelectionChanged".into(),vec![rustudio_net::replicator::PropValue::Array(refs)]).is_ok() {live.last_selection=Some(self.game.doc.selection.clone());}
                }
                let active=live.last_activity.elapsed()<std::time::Duration::from_secs(300);
                if live.last_active!=Some(active) && live.session.send_property(player,"Player".into(),"CloudEditPlayerActive".into(),rustudio_net::replicator::PropValue::Bool(active)).is_ok() {live.last_active=Some(active);}
                live.last_presence = Some(std::time::Instant::now());
            }
        }
        if live.document_id.is_some() {
            self.collect_live_collaborators(&live);
        }
        let timed_out: Vec<(i64, bool)> = live
            .script_commits
            .iter()
            .filter_map(|(request, (_, sent, _, is_live_auto))| {
                (sent.elapsed() > std::time::Duration::from_secs(60)).then_some((*request, *is_live_auto))
            })
            .collect();
        for (request, is_live_auto) in timed_out {
            live.script_commits.remove(&request);
            if !is_live_auto {
                self.warn("The server has not confirmed the script commit; the local draft is retained");
            }
        }
        if let Err(error)=live.drafts.flush_due() {self.warn(error);}
        if keep {
            let backlogged = live.backlogged;
            self.cloud.live = Some(live);
            if backlogged {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
            }
        } else {
            self.fail_live_save(&mut live, "Team Create disconnected before confirming the save; check Version History before retrying");
            rustudio_core::terrain_store::materialize(&mut self.game.doc.dom);
        }
    }

    fn poll_live_reconnect(&mut self, ctx: &egui::Context) {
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
            self.cloud.live_banner_dismissed = false;
            self.warn("Team Create auto-reconnect paused to keep your local edits.");
            return;
        }
        if self.game.is_playing() || self.app_suspended {
            rec.next_at = std::time::Instant::now() + std::time::Duration::from_millis(800);
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
            return;
        }
        let now = std::time::Instant::now();
        if now < rec.next_at {
            let wait = (rec.next_at - now).min(std::time::Duration::from_millis(250));
            ctx.request_repaint_after(wait.max(std::time::Duration::from_millis(16)));
            return;
        }
        rec.attempt = rec.attempt.saturating_add(1);
        rec.in_flight = true;
        let attempt = rec.attempt;
        let universe = rec.universe;
        let place = rec.place;
        let origin = rec.origin.clone();
        log::info!(
            "Team Create auto-reconnect attempt {attempt}/{MAX_AUTO_RECONNECT_ATTEMPTS} (place={place}, universe={universe})"
        );
        self.cloud.live_origin = origin;
        self.open_team_create_inner(universe, place, true);
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }

    fn cframe_from_variant(v: &rbx_types::Variant) -> Option<rbx_types::CFrame> {
        match v {
            rbx_types::Variant::CFrame(cf) => Some(*cf),
            rbx_types::Variant::OptionalCFrame(Some(cf)) => Some(*cf),
            _ => None,
        }
    }

    /// Rebuild `live.collaborators`, `live.players`, and `live.own_player` strictly
    /// from live children of `CollaboratorsService` and `Players` (ignoring any dead
    /// instances destroyed or reparented to root on disconnect).
    fn sync_live_peers_from_dom(dom: &rbx_dom_weak::WeakDom, live: &mut LiveView) {
        let prev_own = live.own_player;
        live.collaborators.clear();
        live.players.clear();
        live.own_player = None;
        let mut owner_name: Option<String> = None;
        for &top in dom.root().children() {
            let Some(svc) = dom.get_by_ref(top) else { continue; };
            match svc.class.as_str() {
                "CollaboratorsService" => {
                    for &c in svc.children() {
                        let Some(inst) = dom.get_by_ref(c) else { continue; };
                        if inst.class.as_str() == "Collaborator" {
                            live.collaborators.insert(c);
                            if live.owner_user.is_some() {
                                let uid = inst.properties.get(&"UserId".into()).and_then(|v| match v {
                                    rbx_types::Variant::Int64(id) if *id > 0 => Some(*id as u64),
                                    rbx_types::Variant::Int32(id) if *id > 0 => Some(*id as u64),
                                    _ => None,
                                });
                                if uid == live.owner_user {
                                    let uname = match inst.properties.get(&"Username".into()) {
                                        Some(rbx_types::Variant::String(s)) if !s.is_empty() => s.as_str(),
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
                        let Some(inst) = dom.get_by_ref(p) else { continue; };
                        if inst.class.as_str() != "Player" {
                            continue;
                        }
                        let Some(sid) = live.model.server_id(p) else { continue; };
                        let user = inst
                            .properties
                            .get(&"UserId".into())
                            .and_then(|v| match v {
                                rbx_types::Variant::Int64(id) if *id > 0 => Some(*id as u64),
                                rbx_types::Variant::Int32(id) if *id > 0 => Some(*id as u64),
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
        // Fallback: if our own Player hasn't received UserId yet, match by
        // Collaborator.Username against Players.Player.Name.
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
    }

    fn live_player_for<'a>(
        dom: &'a rbx_dom_weak::WeakDom,
        live: &LiveView,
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

    fn collect_live_collaborators(&mut self, live: &LiveView) {
        let mut entries: Vec<(f32, rustudio_core::math::Xform, [f32; 3], String)> = Vec::new();
        let mut seen_users: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut seen_players: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let push_selection_highlight =
            |doc: &Document,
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

        let mut best_collabs: Vec<((u8, u64), rbx_dom_weak::types::Ref)> = live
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
                    Some(rbx_types::Variant::Color3(_))
                );
                let not_idle = !matches!(
                    inst.properties.get(&"IsIdle".into()),
                    Some(rbx_types::Variant::Bool(true))
                );
                let score = (u8::from(not_idle) * 4) + (u8::from(has_cf) * 2) + u8::from(has_col);
                let sid = live.model.server_id(r).unwrap_or(0);
                Some(((score, sid), r))
            })
            .collect();
        best_collabs.sort_by(|a, b| b.0.cmp(&a.0));

        for (_, reference) in best_collabs {
            let Some(inst) = self.game.doc.dom.get_by_ref(reference) else { continue; };
            // Studio 0.748 CloudEditAdornable: skip local player.
            let user = inst.properties.get(&"UserId".into()).and_then(|v| match v {
                rbx_types::Variant::Int64(id) if *id > 0 => Some(*id as u64),
                rbx_types::Variant::Int32(id) if *id > 0 => Some(*id as u64),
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
                Some(rbx_types::Variant::String(s)) if !s.is_empty() => s.as_str(),
                _ => inst.name.as_str(),
            };
            let matched_player = Self::live_player_for(&self.game.doc.dom, live, user, collab_name);
            let player_server_id = matched_player.map(|(pid, _)| pid);
            let player_inst = matched_player.map(|(_, p)| p);
            if let Some(pid) = player_server_id {
                seen_players.insert(pid);
            }
            // Skip idle collaborators before adding selection highlights or 3D camera gizmos.
            let is_idle = match inst.properties.get(&"IsIdle".into()) {
                Some(rbx_types::Variant::Bool(b)) => *b,
                _ => player_inst.is_some_and(|p| matches!(
                    p.properties.get(&"CloudEditPlayerActive".into()),
                    Some(rbx_types::Variant::Bool(false))
                )),
            };
            if is_idle {
                continue;
            }
            let color = match inst.properties.get(&"CollaboratorColor3".into()) {
                Some(rbx_types::Variant::Color3(c)) => [c.r, c.g, c.b],
                _ => [80.0 / 255.0, 190.0 / 255.0, 1.0],
            };
            // Collaborator selection highlight: occluded, 25% fill alpha, solid outline.
            if let Some(selection) = player_server_id.and_then(|id| live.selections.get(&id)) {
                push_selection_highlight(
                    &self.game.doc,
                    &self.game.scene,
                    &mut self.game.extra_highlights,
                    selection,
                    color,
                );
            }
            // Studio 0.748: reads Player.CloudEditCameraCoordinateFrame,
            // falling back to Collaborator.CFrame if the Player lacks it.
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
            let Some(frame) = cframe else { continue; };
            let xf = rustudio_core::math::Xform::from_cframe(&frame);
            let name = player_inst
                .map(|p| p.name.clone())
                .unwrap_or_else(|| collab_name.to_string());
            let dist_sq = (xf.pos - self.game.cam.pos).length_squared();
            entries.push((dist_sq, xf, color, name));
        }

        // Fallback: also render any active remote Player that didn't match a Collaborator.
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
            if matches!(
                player_inst.properties.get(&"CloudEditPlayerActive".into()),
                Some(rbx_types::Variant::Bool(false))
            ) {
                continue;
            }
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

        // Far-to-near for translucent gizmos.
        entries.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, xf, color, name) in entries {
            self.game.extra_adorn.extend(rustudio_render::adorn::collaborator_camera_draws(xf, color));
            self.cloud.collaborator_labels.push((xf.pos, name));
        }
    }

    /// Test/visual-check hook: `RUSTUDIO_DEBUG_COLLABORATORS` injects fake
    /// collaborators without a live Team Create session.
    /// Format (semicolon-separated entries):
    /// `name,x,y,z,yaw_deg,pitch_deg,r,g,b[,idle[,select_part_name]]`
    fn collect_debug_collaborators(&mut self) {
        let Ok(spec) = std::env::var("RUSTUDIO_DEBUG_COLLABORATORS") else { return; };
        if spec.trim().is_empty() {
            return;
        }
        let mut entries: Vec<(f32, rustudio_core::math::Xform, [f32; 3], String)> = Vec::new();
        for raw in spec.split(';') {
            let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
            if parts.len() < 9 {
                continue;
            }
            let name = parts[0].to_string();
            let (Ok(x), Ok(y), Ok(z), Ok(yaw), Ok(pitch), Ok(r), Ok(g), Ok(b)) = (
                parts[1].parse::<f32>(),
                parts[2].parse::<f32>(),
                parts[3].parse::<f32>(),
                parts[4].parse::<f32>(),
                parts[5].parse::<f32>(),
                parts[6].parse::<f32>(),
                parts[7].parse::<f32>(),
                parts[8].parse::<f32>(),
            ) else { continue; };
            let is_idle = parts.get(9).is_some_and(|v| matches!(*v, "1" | "true" | "idle"));
            if is_idle {
                continue;
            }
            let color = [r, g, b];
            if let Some(sel_name) = parts.get(10).filter(|s| !s.is_empty()) {
                if let Some(ws) = self.game.doc.workspace() {
                    let items: Vec<rbx_types::Ref> = self
                        .game
                        .doc
                        .dom
                        .descendants_of(ws)
                        .filter(|i| i.name == *sel_name)
                        .flat_map(|i| {
                            let r = i.referent();
                            if self.game.scene.get(r).is_some() {
                                vec![r]
                            } else {
                                self.game
                                    .doc
                                    .dom
                                    .descendants_of(r)
                                    .filter_map(|d| self.game.scene.get(d.referent()).map(|_| d.referent()))
                                    .collect()
                            }
                        })
                        .collect();
                    if !items.is_empty() {
                        self.game.extra_highlights.push(rustudio_render::highlight::HighlightDraw {
                            items,
                            fill: [color[0], color[1], color[2], 0.25],
                            outline: [color[0], color[1], color[2], 1.0],
                            on_top: false,
                            outline_px: 0.0,
                            include_invisible: false,
                        });
                    }
                }
            }
            let rot = glam::Mat3::from_euler(glam::EulerRot::YXZ, yaw.to_radians(), pitch.to_radians(), 0.0);
            let xf = rustudio_core::math::Xform { pos: glam::Vec3::new(x, y, z), rot };
            let dist_sq = (xf.pos - self.game.cam.pos).length_squared();
            entries.push((dist_sq, xf, color, name));
        }
        entries.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, xf, color, name) in entries {
            self.game.extra_adorn.extend(rustudio_render::adorn::collaborator_camera_draws(xf, color));
            self.cloud.collaborator_labels.push((xf.pos, name));
        }
    }

    fn fail_live_save(&mut self, live: &mut LiveView, error: impl Into<String>) {
        if let Some(save) = live.save_pending.take() {
            let error = error.into();
            let place_name = live.origin.as_ref().map(|o| o.name.clone())
                .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.clone()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Place {}", live.place));
            self.system(format_cloud_save_failed(save.vt, &place_name));
            self.error(error.clone());
            self.cloud.toasts.clear_publishing();
            if save.from_dialog && self.cloud_upload_mode().is_some() {
                self.cloud.upload_result = Some(Err(error));
            } else if save.vt == VersionType::Published {
                self.cloud.toasts.show_publish_failed(&place_name);
                self.cloud.save_error = Some(error);
            } else {
                self.cloud.toasts.show_save_failed(&place_name);
                self.cloud.save_error = Some(error);
            }
        }
    }

    pub fn open_roblox_destination(&mut self, vt: VersionType) {
        if let Err(error) = self.check_cloud_submission() {
            self.warn(error.clone());
            self.cloud.save_error = Some(error);
            return;
        }
        self.cloud.upload_mode = Some((self.game.doc.id, vt));
        self.cloud.upload_result = None;
    }

    pub fn cloud_upload_mode(&self) -> Option<VersionType> {
        self.cloud.upload_mode.filter(|(doc, _)| *doc == self.game.doc.id).map(|(_, vt)| vt)
    }

    pub fn cloud_upload_pending(&self) -> bool {
        self.cloud.save_pending || self.cloud.live.as_ref().is_some_and(|live|
            live.document_id == Some(self.game.doc.id) && live.save_pending.is_some())
    }

    pub fn cloud_upload_result(&self) -> Option<&Result<Option<u64>, String>> {
        self.cloud_upload_mode()?;
        self.cloud.upload_result.as_ref()
    }

    pub fn submit_cloud_upload(&mut self, universe: u64, place: u64, vt: VersionType) -> Result<(), String> {
        self.check_cloud_submission()?;
        if self.cloud_upload_mode() != Some(vt) {
            return Err("Reopen the Roblox destination dialog for this document".into());
        }
        if universe == 0 || place == 0 {
            return Err("Universe and place IDs must be positive numbers".into());
        }

        let target = self.live_team_create_ids().or_else(|| self.game.doc.cloud.as_ref()
            .map(|origin| (origin.universe_id, origin.place_id)));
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
        if self.game.doc.kind != DocKind::Place {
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

    /// Ctrl+S / Save to Roblox / Publish for a document opened from Roblox.
    pub fn save_cloud(&mut self, vt: VersionType, overwrite: bool) {
        if let Err(error) = self.save_linked_cloud(vt, overwrite, false) {
            self.warn(error.clone());
            self.cloud.save_error = Some(error);
        }
    }

    fn save_linked_cloud(&mut self, vt: VersionType, overwrite: bool, from_dialog: bool) -> Result<(), String> {
        self.check_cloud_submission()?;
        if let Some(live) = self.cloud.live.as_mut().filter(|live| live.document_id == Some(self.game.doc.id)) {
            if live.sync_failed {
                return Err("Some local edits have not synchronized; retain a local copy and reopen the live place before saving".into());
            }
            if live.drafts.has_unsubmitted() {
                return Err("Commit or discard your script drafts before saving the live place".into());
            }
            let live_place_name = live.origin.as_ref().map(|o| o.name.clone())
                .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.clone()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    self.game.doc.title.strip_suffix(" (Live)").unwrap_or(&self.game.doc.title).to_string()
                });
            live.save_pending = Some(LiveSave { revision: self.game.doc.place_revision, vt, from_dialog, sent: None });
            if from_dialog {
                self.cloud.upload_result = None;
            }
            if !from_dialog {
                if vt == VersionType::Published {
                    self.cloud.toasts.show_publishing(&live_place_name);
                } else {
                    self.cloud.toasts.show_saving(&live_place_name);
                }
            }
            // MESSAGE_SYSTEM purple status line.
            self.system(if vt == VersionType::Published {
                "Sent message to server to publish."
            } else {
                "Saving to Roblox..."
            });
            return Ok(());
        }
        let origin = self.game.doc.cloud.clone().ok_or("This place has no Roblox destination")?;
        if origin.team_create == Some(true) && !origin.local_copy {
            return Err("The Team Create session disconnected. Save a local copy to preserve your edits, then reopen the live place.".into());
        }
        self.start_cloud_save(origin.universe_id, origin.place_id, vt, overwrite, from_dialog, Some(origin));
        Ok(())
    }

    fn start_cloud_save(
        &mut self, universe: u64, place: u64, vt: VersionType, overwrite: bool, from_dialog: bool,
        origin: Option<CloudOrigin>,
    ) {
        if self.refuse_during_play("save to Roblox") {
            return;
        }
        let is_save_as = origin.is_none();
        let relink = is_save_as && self.live_team_create_ids().is_none();
        let source_place_name = self.cloud.live.as_ref()
            .filter(|live| live.document_id == Some(self.game.doc.id))
            .and_then(|live| live.origin.as_ref().map(|o| o.name.clone()))
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.name.clone()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                self.game.doc.title
                    .strip_suffix(" (Live)")
                    .or_else(|| self.game.doc.title.strip_suffix(" (local copy)"))
                    .unwrap_or(&self.game.doc.title)
                    .to_string()
            });
        let toast_place_name = origin.as_ref()
            .map(|o| o.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(source_place_name.as_str())
            .to_string();
        let job = SaveJob {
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
            if vt == VersionType::Published {
                self.cloud.toasts.show_publishing(&toast_place_name);
            } else {
                self.cloud.toasts.show_saving(&toast_place_name);
            }
        }
        // MESSAGE_SYSTEM purple status line.
        self.system("Saving to Roblox...");
        self.game.sync_camera_to_doc();
        self.cloud.start_save(self.game.account.shared_client(), &self.game.doc, job, overwrite);
    }

    fn finish_cloud_save(&mut self, job: SaveJob, result: Result<SaveOutcome, String>) {
        self.cloud.save_pending = false;
        let current = self.game.doc.id == job.document;
        let place_name = job.origin.as_ref()
            .map(|o| o.name.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| (!job.is_save_as && !job.source_place_name.is_empty()).then_some(job.source_place_name.as_str()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("Place {}", job.place));
        let game_name = job.origin.as_ref()
            .map(|o| o.experience.as_str())
            .unwrap_or("")
            .to_string();
        match result {
            Ok(SaveOutcome::Saved { version }) => {
                self.cloud.last_saved = Some((version, job.vt));
                let moved = current && job.relink && self.live_team_create_ids().is_none() && job.origin.is_some();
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
                    } else if let Some(origin) = self.game.doc.cloud.as_mut().filter(|origin|
                        (origin.universe_id, origin.place_id) == (job.universe, job.place))
                    {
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
                let error = format!("Roblox has a newer version of place {} (opened {opened}, server {server})", job.place);
                self.warn(error.clone());
                if current {
                    self.cloud.conflict = Some(Conflict { opened, server, vt: job.vt });
                    self.cloud.conflict_from_dialog = job.from_dialog;
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Err(error));
                    }
                }
            }
            Err(error) => {
                self.cloud.toasts.clear_publishing();
                // MESSAGE_SYSTEM purple failure line, followed by the detailed error reason.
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

    pub fn close_cloud_upload(&mut self) {
        self.cloud.upload_mode = None;
        self.cloud.upload_result = None;
    }

    pub(crate) fn reset_cloud_save_dialogs(&mut self) {
        self.close_cloud_upload();
        self.cloud.conflict = None;
        self.cloud.save_error = None;
        self.cloud.confirm_copy_save = None;
        self.cloud.toasts.clear_publishing();
    }

    pub fn cloud_windows(&mut self, ctx: &egui::Context) {
        self.cloud_poll(ctx);
        self.live_collaborators_window(ctx);
        self.picker_window(ctx);
        self.place_info_window(ctx);
        self.conflict_modal(ctx);
        self.copy_save_modal(ctx);
        self.tc_confirm_modal(ctx);
        self.save_error_modal(ctx);
        self.join_modal(ctx);
        self.live_connection_banner_ui(ctx);
        self.cloud.toasts.ui(ctx);
    }

    pub(crate) fn begin_team_create_join(&mut self, mut o: CloudOrigin) {
        o.team_create = Some(true);
        o.local_copy = false;
        let j = self.cloud.join.get_or_insert_with(|| crate::join_ui::JoinProgress::new(o.place_id));
        j.found(o.universe_id, &o.name, &o.experience);
        let api = self.cloud.factory(self.game.account.shared_client());
        self.cloud.request_icons(api, vec![o.universe_id]);
        self.info(format!(
            "Team Create is on for {} (universe {}): joining the live session",
            o.experience, o.universe_id
        ));
        self.cloud.live_origin = Some(o.clone());
        self.open_team_create(o.universe_id, o.place_id);
    }

    fn tc_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(origin) = self.cloud.tc_confirm.clone() else { return; };
        let mut choice: Option<&str> = None;
        egui::Window::new("Team Create Warning")
            .id(egui::Id::new("tc_confirm_modal"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([440.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "\"{}\" has Team Create enabled.",
                        origin.experience
                    ))
                    .strong(),
                );
                ui.add_space(6.0);
                ui.label(
                    "Joining a live Team Create session from Rustudio uses an unofficial implementation \
                     of Roblox's live replication protocol. Using it may risk account moderation or \
                     unexpected sync issues compared to opening a local copy.",
                );
                ui.add_space(8.0);
                ui.checkbox(&mut self.cloud.tc_dont_show_again, "Don't show this warning again");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Open Local Copy (Safe)").clicked() {
                        choice = Some("copy");
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Join Live Session Anyway")
                                    .color(theme::warn()),
                            ),
                        )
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
                    persist_tc_warning_accepted();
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

    fn live_collaborators_window(&mut self, ctx: &egui::Context) {
        self.collaborate_window(ctx);
    }

    pub(crate) fn live_universe_and_origin(&self) -> (Option<u64>, Option<CloudOrigin>) {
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
            .or_else(|| origin.as_ref().map(|o| o.universe_id));
        (universe, origin)
    }

    pub(crate) fn live_peer_infos(&self) -> Vec<LivePeerInfo> {
        let Some(live) = self.cloud.live.as_ref() else {
            return Vec::new();
        };
        let mut best_collabs: Vec<((u8, u64), rbx_dom_weak::types::Ref)> = live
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
                    Some(rbx_types::Variant::Color3(_))
                );
                let not_idle = !matches!(
                    inst.properties.get(&"IsIdle".into()),
                    Some(rbx_types::Variant::Bool(true))
                );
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
            let Some(inst) = self.game.doc.dom.get_by_ref(r) else { continue; };
            let user_opt = match inst.properties.get(&"UserId".into()) {
                Some(rbx_types::Variant::Int64(v)) if *v > 0 => Some(*v as u64),
                Some(rbx_types::Variant::Int32(v)) if *v > 0 => Some(*v as u64),
                _ => None,
            };
            let collab_name = match inst.properties.get(&"Username".into()) {
                Some(rbx_types::Variant::String(v)) if !v.is_empty() => v.clone(),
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
            let idle = matches!(
                inst.properties.get(&"IsIdle".into()),
                Some(rbx_types::Variant::Bool(true))
            );
            let script_guid = match inst.properties.get(&"CurDocGUID".into()) {
                Some(rbx_types::Variant::String(v)) => v.clone(),
                _ => String::new(),
            };
            let script_line = match inst.properties.get(&"CurScriptLineNumber".into()) {
                Some(rbx_types::Variant::Int64(v)) => *v,
                Some(rbx_types::Variant::Int32(v)) => i64::from(*v),
                _ => 0,
            };
            out.push(LivePeerInfo {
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
                Some(rbx_types::Variant::Bool(false))
            );
            out.push(LivePeerInfo {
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
                    Some(rbx_types::Variant::String(g)) if g == guid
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
            self.request(PendingAction::JoinTeamCreate(origin));
        }
    }

    pub(crate) fn reconnect_team_create(&mut self, universe: u64, place: u64) {
        if self.cloud.live_origin.is_none() {
            self.cloud.live_origin = self
                .game
                .doc
                .cloud
                .clone()
                .filter(|c| c.place_id == place && (c.universe_id == 0 || c.universe_id == universe));
        }
        self.cloud.live_reconnect = None;
        self.cloud.ended_live = None;
        self.cloud.live_banner_dismissed = false;
        self.cloud.live_reconnected_at = None;
        self.cloud.live_reconnect_manual = true;
        self.open_team_create(universe, place);
    }

    fn conflict_modal(&mut self, ctx: &egui::Context) {
        let Some(c) = self.cloud.conflict else { return };
        let mut pick: Option<u8> = None;
        egui::Modal::new(egui::Id::new("cloud_conflict")).show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.label(RichText::new("Someone saved this place since you opened it").strong());
            ui.label(format!(
                "You opened version {}; Roblox now has version {}. Saving now replaces their changes with yours.",
                c.opened, c.server
            ));
            if self.cloud.status.as_ref().is_some_and(|(_, s)| s.enabled == Some(true)) {
                ui.label(
                    RichText::new("Team Create is on for this experience. Reopen the live session to merge current changes.")
                        .small()
                        .color(theme::warn()),
                );
            }
            ui.horizontal(|ui| {
                if ui.button("Overwrite").on_hover_text("Save your version on top of theirs").clicked() {
                    pick = Some(0);
                }
                if ui
                    .button(format!("Download version {}", c.server))
                    .on_hover_text("Open Roblox's newer version (your unsaved changes are discarded)")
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
                if let Err(error) = self.save_linked_cloud(c.vt, true, self.cloud.conflict_from_dialog) {
                    self.warn(error.clone());
                    if self.cloud.conflict_from_dialog {
                        self.cloud.upload_result = Some(Err(error));
                    }
                }
            }
            Some(1) => {
                self.cloud.conflict = None;
                if let Some(p) = self.game.doc.cloud.as_ref().map(|o| o.place_id) {
                    // The person chose to drop their changes.
                    let copy = self.game.doc.cloud.as_ref().is_some_and(|o| o.local_copy);
                    self.perform_open_cloud(p, Some(c.server), copy);
                }
            }
            Some(_) => self.cloud.conflict = None,
            None => {}
        }
    }

    /// Save to Roblox for a local copy of a Team Create place: only when
    /// the person says so.
    fn copy_save_modal(&mut self, ctx: &egui::Context) {
        let Some(vt) = self.cloud.confirm_copy_save else { return };
        let exp = self.game.doc.cloud.as_ref().map(|o| o.experience.clone()).unwrap_or_default();
        let mut pick: Option<bool> = None;
        egui::Modal::new(egui::Id::new("cloud_copy_save")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.label(RichText::new("This is a local copy").strong());
            ui.label(format!(
                "Team Create is on for {exp}: others may be editing it live. {} this copy replaces the server copy with yours (Roblox's version is checked first).",
                if vt == VersionType::Published { "Publishing" } else { "Saving" }
            ));
            ui.horizontal(|ui| {
                let label = if vt == VersionType::Published { "Publish to Roblox anyway" } else { "Save to Roblox anyway" };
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
            ui.label(RichText::new("Not saved to Roblox").strong());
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

    /// File > Experience Settings: Studio's full Game Settings dialog (`src/game_settings_ui.rs`).
    fn place_info_window(&mut self, ctx: &egui::Context) {
        self.game_settings_window(ctx);
    }

    fn picker_window(&mut self, ctx: &egui::Context) {
        if !self.cloud.open {
            return;
        }
        self.game.account.restore();
        let mut open = true;
        let mut todo: Vec<PickerDo> = Vec::new();
        let screen = ctx.content_rect();
        let max_size = (screen.size() - egui::vec2(32.0, 48.0)).max(egui::vec2(360.0, 320.0));
        let def_size = egui::vec2(720.0, 560.0).min(max_size);
        let def_pos = screen.center() - def_size * 0.5;
        let window_frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::panel())
            .stroke(egui::Stroke::new(1.0, theme::divider()))
            .inner_margin(egui::Margin::ZERO);
        egui::Window::new("Open from Roblox")
            .id(egui::Id::new("cloud_open_from_roblox"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_pos(def_pos)
            .default_size(def_size)
            .min_size(egui::vec2(520.0, 380.0).min(max_size))
            .max_size(max_size)
            .constrain_to(screen)
            .frame(window_frame)
            .show(ctx, |ui| self.picker_contents(ui, &mut todo));
        if !open {
            self.cloud.open = false;
        }
        let client = self.game.account.shared_client();
        for t in todo {
            match t {
                PickerDo::Tab(tab) => {
                    self.cloud.tab = tab;
                    let empty = match tab {
                        PickerTab::Recent => true,
                        PickerTab::Mine => !self.cloud.lists.contains_key(&ExperienceSource::Mine),
                        PickerTab::Shared => !self.cloud.lists.contains_key(&ExperienceSource::Shared),
                        PickerTab::Groups => self.cloud.groups.is_none(),
                    };
                    if empty {
                        self.cloud.refresh(client.clone(), tab);
                    }
                }
                PickerDo::Refresh => {
                    let tab = self.cloud.tab;
                    self.cloud.refresh(client.clone(), tab);
                    if tab == PickerTab::Groups {
                        self.cloud.lists.retain(|s, _| !matches!(s, ExperienceSource::Group(_)));
                    }
                }
                PickerDo::Group(g) => {
                    self.cloud.group_sel = Some(g);
                    if !self.cloud.lists.contains_key(&ExperienceSource::Group(g)) {
                        self.cloud.load_group(client.clone(), g);
                    }
                }
                PickerDo::Expand(u) => {
                    if !self.cloud.expanded.remove(&u) {
                        self.cloud.expanded.insert(u);
                        if !self.cloud.places.contains_key(&u) {
                            self.cloud.load_places(client.clone(), u);
                        }
                    }
                }
                PickerDo::Icons(ids) => {
                    let api = self.cloud.factory(client.clone());
                    self.cloud.request_icons(api, ids);
                }
                PickerDo::More(src) => {
                    let api = self.cloud.factory(client.clone());
                    self.cloud.load_page(api, src);
                }
                PickerDo::Versions(p, name) => {
                    self.cloud.versions_of = Some((p, name));
                    self.cloud.version_input.clear();
                    if !self.cloud.versions.contains_key(&p) {
                        self.cloud.load_versions(client.clone(), p);
                    }
                }
                PickerDo::CloseVersions => {
                    self.cloud.versions_of = None;
                }
                PickerDo::Open(p, v) => self.open_cloud(p, v, false),
                PickerDo::Forget(p) => {
                    let _ = self.cloud.cache.forget(p);
                }
                PickerDo::Account => self.game.account.open = true,
            }
        }
    }

    fn picker_contents(&mut self, ui: &mut egui::Ui, todo: &mut Vec<PickerDo>) {
        let signed = self.game.account.signed_in();
        let status_short = self.game.account.status_short();
        let c = &mut self.cloud;
        let dark = theme::is_dark();
        let header_bg = if dark { theme::panel_dark() } else { theme::faint_bg() };
        let footer_bg = header_bg;
        let card_bg = if dark { theme::panel_dark() } else { theme::faint_bg() };
        let card_border = theme::divider().gamma_multiply(if dark { 0.72 } else { 0.85 });

        let full = ui.available_rect_before_wrap();
        let full_w = full.width().max(480.0);
        let full_h = full.height().max(320.0);
        let full = egui::Rect::from_min_size(full.min, egui::vec2(full_w, full_h));
        ui.allocate_rect(full, egui::Sense::hover());

        let has_err = c.url_error.is_some() || c.open_error.is_some();
        let header_h = 46.0;
        let footer_h = if has_err { 74.0 } else { 52.0 };
        let header_rect = egui::Rect::from_min_size(full.min, egui::vec2(full.width(), header_h));
        let footer_rect = egui::Rect::from_min_max(
            egui::pos2(full.min.x, (full.max.y - footer_h).max(header_rect.max.y + 120.0)),
            full.max,
        );
        let body_rect = egui::Rect::from_min_max(
            egui::pos2(full.min.x, header_rect.max.y + 1.0),
            egui::pos2(full.max.x, (footer_rect.min.y - 1.0).max(header_rect.max.y + 1.0)),
        );

        let p = ui.painter();
        p.rect_filled(header_rect, 0.0, header_bg);
        p.hline(header_rect.x_range(), header_rect.max.y, egui::Stroke::new(1.0, theme::divider()));
        p.rect_filled(footer_rect, 0.0, footer_bg);
        p.hline(footer_rect.x_range(), footer_rect.min.y, egui::Stroke::new(1.0, theme::divider()));

        // ── Header Tab Bar ───────────────────────────────────────────────────
        let mut header_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(header_rect.shrink2(egui::vec2(14.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        header_ui.spacing_mut().item_spacing.x = 6.0;
        for t in PickerTab::ALL {
            let selected = c.tab == t;
            let tab_icon = match t {
                PickerTab::Recent => "clock",
                PickerTab::Mine => "world",
                PickerTab::Groups => "users",
                PickerTab::Shared => "share",
            };
            if picker_tab_pill(&mut header_ui, tab_icon, t.label(), selected).clicked() {
                todo.push(PickerDo::Tab(t));
            }
        }
        header_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let busy = c.busy();
            let (rr, r_resp) = ui.allocate_exact_size(
                egui::vec2(82.0, 28.0),
                if busy { egui::Sense::hover() } else { egui::Sense::click() },
            );
            let hovered = !busy && r_resp.hovered();
            let p = ui.painter();
            let cr = egui::CornerRadius::same(6);
            let fill = if hovered {
                theme::hover_bg()
            } else if dark {
                theme::panel_alt()
            } else {
                theme::panel()
            };
            p.rect_filled(rr, cr, fill);
            p.rect_stroke(
                rr,
                cr,
                egui::Stroke::new(1.0, if hovered { theme::select() } else { card_border }),
                egui::StrokeKind::Inside,
            );
            let fg = if busy { theme::text_dim() } else { theme::text() };
            let ir = egui::Rect::from_center_size(
                egui::pos2(rr.min.x + 16.0, rr.center().y),
                egui::Vec2::splat(13.5),
            );
            rustudio_engine::ti::paint(p, ir, "refresh", fg);
            p.text(
                egui::pos2(ir.max.x + 5.0, rr.center().y),
                egui::Align2::LEFT_CENTER,
                "Refresh",
                egui::FontId::proportional(12.5),
                fg,
            );
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if !busy && r_resp.clicked() {
                todo.push(PickerDo::Refresh);
            }
            if busy {
                ui.add_space(4.0);
                ui.add(egui::Spinner::new().size(14.0));
            }
        });

        // ── Scrollable Body + optional Versions Drawer ───────────────────────
        let mut body_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(body_rect.shrink2(egui::vec2(14.0, 10.0)))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        body_ui.set_clip_rect(body_rect);

        if !signed {
            egui::Frame::new()
                .fill(theme::warn().gamma_multiply(if dark { 0.14 } else { 0.12 }))
                .stroke(egui::Stroke::new(1.0, theme::warn().gamma_multiply(0.45)))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(&mut body_ui, |ui| {
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                        rustudio_engine::ti::paint(ui.painter(), ir, "alert-triangle", theme::warn());
                        ui.label(
                            RichText::new(format!(
                                "{status_short}: only places cached on this computer can open."
                            ))
                            .size(12.5)
                            .color(theme::text()),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Sign In…")
                                            .size(12.0)
                                            .color(theme::text_on(theme::accent())),
                                    )
                                    .fill(theme::accent())
                                    .corner_radius(egui::CornerRadius::same(5))
                                    .min_size(egui::vec2(72.0, 24.0)),
                                )
                                .clicked()
                            {
                                todo.push(PickerDo::Account);
                            }
                        });
                    });
                });
            body_ui.add_space(10.0);
        }

        let versions_reserve = if c.versions_of.is_some() { 156.0 } else { 0.0 };
        let list_h = (body_ui.available_height() - versions_reserve).max(120.0);

        egui::ScrollArea::vertical()
            .id_salt("cloud_picker_list")
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(&mut body_ui, |ui| match c.tab {
                PickerTab::Recent => recent_list(ui, c, todo),
                PickerTab::Mine => experience_list(
                    ui,
                    c,
                    ExperienceSource::Mine,
                    "world",
                    "No experiences yet",
                    "This account does not own any experiences yet.",
                    todo,
                ),
                PickerTab::Shared => experience_list(
                    ui,
                    c,
                    ExperienceSource::Shared,
                    "share",
                    "No shared experiences",
                    "No experiences are shared with this account.",
                    todo,
                ),
                PickerTab::Groups => match c.groups.clone() {
                    None => {
                        picker_empty_state(
                            ui,
                            "users",
                            "Group Experiences",
                            "Press Refresh to list your groups.",
                        );
                    }
                    Some(Err(e)) => {
                        picker_empty_state(ui, "alert-triangle", "Could not load groups", &e);
                    }
                    Some(Ok(groups)) if groups.is_empty() => {
                        if c.busy() {
                            picker_loading_state(ui, "Loading groups…");
                        } else {
                            picker_empty_state(
                                ui,
                                "users",
                                "No groups found",
                                "This account isn't a member of any Roblox group.",
                            );
                        }
                    }
                    Some(Ok(groups)) => {
                        let sel = c.group_sel.and_then(|g| groups.iter().find(|x| x.id == g)).cloned();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Group").size(12.5).color(theme::text_dim()));
                            egui::ComboBox::from_id_salt("cloud_group")
                                .width((ui.available_width() - 56.0).clamp(180.0, 340.0))
                                .selected_text(
                                    sel.as_ref()
                                        .map(|g| g.name.clone())
                                        .unwrap_or_else(|| "Select a group".into()),
                                )
                                .show_ui(ui, |ui| {
                                    for g in &groups {
                                        let text = format!(
                                            "{}  ({}{})",
                                            g.name,
                                            g.role,
                                            if g.can_edit == Some(false) { ", can't edit" } else { "" }
                                        );
                                        let icon = crate::group_icons::image(ui.ctx(), g.id, 16.0);
                                        if ui
                                            .add(egui::Button::selectable(
                                                sel.as_ref().is_some_and(|s| s.id == g.id),
                                                (icon, text),
                                            ))
                                            .clicked()
                                        {
                                            todo.push(PickerDo::Group(g.id));
                                        }
                                    }
                                });
                        });
                        ui.add_space(8.0);
                        if let Some(g) = sel {
                            let src = ExperienceSource::Group(g.id);
                            let none = c.lists.get(&src).is_some_and(|p| {
                                !p.loading && matches!(&p.list, Some(Ok(v)) if v.is_empty())
                            });
                            if g.can_edit == Some(false) && none {
                                egui::Frame::new()
                                    .fill(theme::warn().gamma_multiply(if dark { 0.14 } else { 0.12 }))
                                    .stroke(egui::Stroke::new(1.0, theme::warn().gamma_multiply(0.45)))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::symmetric(12, 8))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "Your role in {} is {}: it cannot edit the group's experiences. A group owner can grant the 'Edit group experiences' permission.",
                                                g.name, g.role
                                            ))
                                            .size(12.0)
                                            .color(theme::text()),
                                        );
                                    });
                                ui.add_space(8.0);
                            }
                            if c.lists.contains_key(&src) {
                                experience_list(
                                    ui,
                                    c,
                                    src,
                                    "users",
                                    "No group experiences",
                                    "This group has no editable experiences.",
                                    todo,
                                );
                            } else {
                                todo.push(PickerDo::Group(g.id));
                            }
                        }
                    }
                },
            });

        // ── Versions Drawer ──────────────────────────────────────────────────
        if let Some((p_id, name)) = c.versions_of.clone() {
            body_ui.add_space(8.0);
            egui::Frame::new()
                .fill(card_bg)
                .stroke(egui::Stroke::new(1.0, card_border))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(&mut body_ui, |ui| {
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        rustudio_engine::ti::paint(ui.painter(), ir, "history", theme::accent());
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Versions of {name}"))
                                    .size(13.0)
                                    .strong()
                                    .color(theme::text()),
                            )
                            .truncate(),
                        );
                        let cached = c.cache.cached_versions(p_id);
                        if !cached.is_empty() {
                            let list: Vec<String> = cached.iter().take(4).map(|v| format!("v{v}")).collect();
                            ui.label(
                                RichText::new(format!("· cached: {}", list.join(", ")))
                                    .size(11.5)
                                    .color(theme::text_dim()),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (xr, x_resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
                            if x_resp.hovered() {
                                ui.painter().rect_filled(xr, 4.0, theme::hover_bg());
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            rustudio_engine::ti::paint(
                                ui.painter(),
                                xr.shrink(4.0),
                                "x",
                                if x_resp.hovered() { theme::text() } else { theme::text_dim() },
                            );
                            if x_resp.on_hover_text("Close versions").clicked() {
                                todo.push(PickerDo::CloseVersions);
                            }
                        });
                    });
                    ui.add_space(4.0);
                    match c.versions.get(&p_id) {
                        Some(Ok(vs)) if vs.is_empty() && c.busy() => {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(13.0));
                                ui.label(RichText::new("Loading version history…").size(12.0).color(theme::text_dim()));
                            });
                        }
                        Some(Ok(vs)) if vs.is_empty() => {
                            ui.label(RichText::new("No saved versions returned.").size(12.0).color(theme::text_dim()));
                        }
                        Some(Ok(vs)) => {
                            egui::ScrollArea::vertical()
                                .id_salt("cloud_versions")
                                .max_height(68.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for v in vs {
                                        let (r, _) = ui.allocate_exact_size(
                                            egui::vec2(ui.available_width(), 26.0),
                                            egui::Sense::hover(),
                                        );
                                        let btn_w = 56.0;
                                        let text_rect = egui::Rect::from_min_max(
                                            r.min,
                                            egui::pos2((r.max.x - btn_w - 8.0).max(r.min.x + 40.0), r.max.y),
                                        );
                                        let label = format!(
                                            "v{}  ·  {}  ·  {}{}",
                                            v.version,
                                            v.created.get(..16).unwrap_or(&v.created).replace('T', " "),
                                            v.kind,
                                            if v.published { " (Published)" } else { "" }
                                        );
                                        let font = egui::FontId::proportional(12.0);
                                        let shown = picker_elide(ui.painter(), &label, &font, text_rect.width());
                                        ui.painter().with_clip_rect(text_rect).text(
                                            egui::pos2(text_rect.min.x, text_rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            shown,
                                            font,
                                            theme::text(),
                                        );
                                        let btn_rect = egui::Rect::from_min_max(
                                            egui::pos2(r.max.x - btn_w, r.min.y + 2.0),
                                            egui::pos2(r.max.x, r.max.y - 2.0),
                                        );
                                        let mut btn_ui = ui.new_child(
                                            egui::UiBuilder::new()
                                                .max_rect(btn_rect)
                                                .layout(egui::Layout::right_to_left(egui::Align::Center)),
                                        );
                                        if btn_ui
                                            .add(
                                                egui::Button::new(RichText::new("Open").size(11.5))
                                                    .corner_radius(egui::CornerRadius::same(4))
                                                    .min_size(egui::vec2(52.0, 22.0)),
                                            )
                                            .clicked()
                                        {
                                            todo.push(PickerDo::Open(p_id, Some(v.version)));
                                        }
                                    }
                                });
                        }
                        Some(Err(e)) => {
                            ui.label(RichText::new(e).size(12.0).color(theme::error()));
                        }
                        None => {}
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Version #:").size(12.0).color(theme::text_dim()));
                        ui.add(
                            egui::TextEdit::singleline(&mut c.version_input)
                                .desired_width(78.0)
                                .hint_text("e.g. 42"),
                        );
                        let v = c.version_input.trim().parse::<u64>().ok().filter(|v| *v > 0);
                        if ui
                            .add_enabled(
                                v.is_some(),
                                egui::Button::new(RichText::new("Open version").size(12.0))
                                    .corner_radius(egui::CornerRadius::same(5)),
                            )
                            .clicked()
                        {
                            todo.push(PickerDo::Open(p_id, v));
                        }
                    });
                });
        }

        // ── Footer Place ID / URL Bar ────────────────────────────────────────
        let mut footer_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(footer_rect.shrink2(egui::vec2(14.0, 10.0)))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        footer_ui.horizontal(|ui| {
            let (ir, _) = ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
            rustudio_engine::ti::paint(ui.painter(), ir, "link", theme::text_dim());
            ui.label(RichText::new("Place ID or URL").size(12.5).color(theme::text_dim()));
            let open_btn_w = 78.0;
            let input_w = (ui.available_width() - open_btn_w - 10.0).max(120.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut c.url_input)
                    .hint_text("roblox.com/games/… or place ID")
                    .desired_width(input_w),
            );
            let can_open = !c.url_input.trim().is_empty();
            let accent = theme::accent();
            let fill = if can_open { accent } else { theme::panel_alt() };
            let fg = if can_open { theme::text_on(accent) } else { theme::text_dim() };
            let go = ui
                .add_enabled(
                    can_open,
                    egui::Button::new(RichText::new("Open").size(12.5).color(fg))
                        .fill(fill)
                        .corner_radius(egui::CornerRadius::same(6))
                        .min_size(egui::vec2(open_btn_w, 28.0)),
                )
                .clicked()
                || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && can_open);
            if go {
                match parse_place_ref(&c.url_input) {
                    Ok(p) => {
                        c.url_error = None;
                        todo.push(PickerDo::Open(p.place_id, None));
                    }
                    Err(e) => c.url_error = Some(e),
                }
            }
        });
        if let Some(e) = c.url_error.as_ref().or(c.open_error.as_ref()) {
            footer_ui.add_space(4.0);
            footer_ui.add(
                egui::Label::new(RichText::new(e).size(11.5).color(theme::error())).truncate(),
            );
        }
    }
}

enum PickerDo {
    Tab(PickerTab),
    Refresh,
    Group(u64),
    Expand(u64),
    Icons(Vec<u64>),
    Versions(u64, String),
    CloseVersions,
    Open(u64, Option<u64>),
    Forget(u64),
    Account,
    More(ExperienceSource),
}

const PICKER_ROW_H: f32 = 64.0;
const PICKER_THUMB_SZ: f32 = 46.0;

fn picker_elide(p: &egui::Painter, text: &str, font: &egui::FontId, max_w: f32) -> String {
    if max_w <= 8.0 || text.is_empty() {
        return String::new();
    }
    if p.layout_no_wrap(text.to_string(), font.clone(), egui::Color32::WHITE).size().x <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if p.layout_no_wrap(candidate, font.clone(), egui::Color32::WHITE).size().x <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        "…".to_string()
    } else {
        let mut out: String = chars[..lo].iter().collect();
        out.push('…');
        out
    }
}

fn picker_cover_uv(tex_size: egui::Vec2, rect: egui::Rect) -> egui::Rect {
    let tw = tex_size.x.max(1.0);
    let th = tex_size.y.max(1.0);
    let rw = rect.width().max(1.0);
    let rh = rect.height().max(1.0);
    let tex_aspect = tw / th;
    let rect_aspect = rw / rh;
    if rect_aspect > tex_aspect {
        let v_span = (tex_aspect / rect_aspect).clamp(0.05, 1.0);
        let v_top = (1.0 - v_span) * 0.44;
        egui::Rect::from_min_max(egui::pos2(0.0, v_top), egui::pos2(1.0, (v_top + v_span).min(1.0)))
    } else {
        let u_span = (rect_aspect / tex_aspect).clamp(0.05, 1.0);
        let u_left = (1.0 - u_span) * 0.5;
        egui::Rect::from_min_max(egui::pos2(u_left, 0.0), egui::pos2((u_left + u_span).min(1.0), 1.0))
    }
}

fn paint_picker_thumb(p: &egui::Painter, r: egui::Rect, c: &CloudUi, universe: u64, name: &str) {
    let cr = egui::CornerRadius::same(7);
    if let Some(tex) = c.icons.get(&universe) {
        let uv = picker_cover_uv(tex.size_vec2(), r);
        p.add(egui::epaint::RectShape::filled(r, cr, egui::Color32::WHITE).with_texture(tex.id(), uv));
    } else {
        let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        let hue = (h % 360) as f32 / 360.0;
        let base: egui::Color32 = egui::ecolor::Hsva::new(
            hue,
            if theme::is_dark() { 0.44 } else { 0.48 },
            if theme::is_dark() { 0.42 } else { 0.62 },
            1.0,
        )
        .into();
        p.rect_filled(r, cr, base);
        let initials: String = name
            .split_whitespace()
            .filter_map(|w| w.chars().next())
            .take(2)
            .flat_map(|ch| ch.to_uppercase())
            .collect();
        let label = if initials.is_empty() { "?".to_string() } else { initials };
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(15.0),
            egui::Color32::WHITE,
        );
    }
    p.rect_stroke(
        r,
        cr,
        egui::Stroke::new(1.0, theme::divider().gamma_multiply(if theme::is_dark() { 0.55 } else { 0.7 })),
        egui::StrokeKind::Inside,
    );
}

fn picker_tab_pill(ui: &mut egui::Ui, icon: &str, label: &str, selected: bool) -> egui::Response {
    let font = egui::FontId::proportional(12.5);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), theme::text()).size().x;
    let icon_sz = 14.0;
    let pad_x = 10.0;
    let gap = 5.0;
    let w = pad_x * 2.0 + icon_sz + gap + text_w;
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click());
    let p = ui.painter();
    let cr = egui::CornerRadius::same(6);
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    let (bg, fg, stroke) = if selected {
        let a = theme::accent();
        (a, theme::text_on(a), egui::Stroke::NONE)
    } else if active {
        (theme::hover_bg(), theme::text(), egui::Stroke::new(1.0, theme::divider()))
    } else {
        (egui::Color32::TRANSPARENT, theme::text_dim(), egui::Stroke::NONE)
    };
    if bg != egui::Color32::TRANSPARENT {
        p.rect_filled(r, cr, bg);
    }
    if stroke != egui::Stroke::NONE {
        p.rect_stroke(r, cr, stroke, egui::StrokeKind::Inside);
    }
    let ir = egui::Rect::from_center_size(
        egui::pos2(r.min.x + pad_x + icon_sz * 0.5, r.center().y),
        egui::Vec2::splat(icon_sz),
    );
    rustudio_engine::ti::paint(p, ir, icon, fg);
    p.text(
        egui::pos2(ir.max.x + gap, r.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        fg,
    );
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn picker_empty_state(ui: &mut egui::Ui, icon: &str, title: &str, subtitle: &str) {
    ui.add_space(44.0);
    ui.vertical_centered(|ui| {
        let (cr_rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
        let bg = theme::accent().gamma_multiply(if theme::is_dark() { 0.16 } else { 0.11 });
        ui.painter().circle_filled(cr_rect.center(), 24.0, bg);
        rustudio_engine::ti::paint(
            ui.painter(),
            egui::Rect::from_center_size(cr_rect.center(), egui::Vec2::splat(22.0)),
            icon,
            theme::accent(),
        );
        ui.add_space(10.0);
        ui.label(RichText::new(title).size(14.5).strong().color(theme::text()));
        ui.add_space(4.0);
        ui.set_max_width(380.0);
        ui.add(egui::Label::new(RichText::new(subtitle).size(12.5).color(theme::text_dim())).wrap());
    });
}

fn picker_loading_state(ui: &mut egui::Ui, label: &str) {
    ui.add_space(56.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Spinner::new().size(20.0));
        ui.add_space(8.0);
        ui.label(RichText::new(label).size(13.0).color(theme::text_dim()));
    });
}

/// Paints a single picker row card with strictly separated left thumbnail,
/// elided middle title+subtitle column (guaranteed never to collide with action
/// buttons), and right-aligned action zone. Returns `true` if the card body was
/// double-clicked.
fn picker_row_card(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    c: &CloudUi,
    universe: u64,
    title: &str,
    subtitle: &str,
    actions_w: f32,
    actions: impl FnOnce(&mut egui::Ui),
) -> bool {
    let dark = theme::is_dark();
    let row_w = ui.available_width();
    let (row_rect, _) = ui.allocate_exact_size(egui::vec2(row_w, PICKER_ROW_H), egui::Sense::empty());

    let pad_x = 10.0;
    let thumb_rect = egui::Rect::from_min_size(
        egui::pos2(row_rect.min.x + pad_x, row_rect.center().y - PICKER_THUMB_SZ * 0.5),
        egui::Vec2::splat(PICKER_THUMB_SZ),
    );
    let actions_rect = egui::Rect::from_min_max(
        egui::pos2((row_rect.max.x - pad_x - actions_w).max(thumb_rect.max.x + 24.0), row_rect.min.y),
        egui::pos2(row_rect.max.x - pad_x, row_rect.max.y),
    );
    let body_hit_rect = egui::Rect::from_min_max(row_rect.min, egui::pos2(actions_rect.min.x - 4.0, row_rect.max.y));
    let body_resp = ui.interact(body_hit_rect, ui.id().with(id_salt), egui::Sense::click());
    let hovered = ui.rect_contains_pointer(row_rect);

    let cr = egui::CornerRadius::same(8);
    let fill = if hovered {
        theme::hover_bg()
    } else if dark {
        theme::panel_dark()
    } else {
        theme::faint_bg()
    };
    let stroke_col = if hovered {
        theme::select().gamma_multiply(0.65)
    } else {
        theme::divider().gamma_multiply(if dark { 0.65 } else { 0.85 })
    };
    let p = ui.painter();
    p.rect_filled(row_rect, cr, fill);
    p.rect_stroke(row_rect, cr, egui::Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);

    paint_picker_thumb(p, thumb_rect, c, universe, title);

    // Strictly bounded middle text zone: NEVER overlaps the right action buttons.
    let text_left = thumb_rect.max.x + 12.0;
    let text_right = (actions_rect.min.x - 12.0).max(text_left + 16.0);
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(text_left, row_rect.min.y + 8.0),
        egui::pos2(text_right, row_rect.max.y - 8.0),
    );
    let text_w = text_rect.width();
    let tp = p.with_clip_rect(text_rect);
    let title_font = egui::FontId::proportional(13.5);
    let sub_font = egui::FontId::proportional(11.5);
    let title_shown = picker_elide(&tp, title, &title_font, text_w);
    let sub_shown = picker_elide(&tp, subtitle, &sub_font, text_w);
    tp.text(
        egui::pos2(text_left, row_rect.center().y - 9.5),
        egui::Align2::LEFT_CENTER,
        title_shown,
        title_font,
        theme::text(),
    );
    tp.text(
        egui::pos2(text_left, row_rect.center().y + 10.5),
        egui::Align2::LEFT_CENTER,
        sub_shown,
        sub_font,
        theme::text_dim(),
    );

    if body_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let dbl = body_resp.double_clicked();
    body_resp.on_hover_ui(|ui| {
        ui.label(RichText::new(title).strong());
        ui.label(RichText::new(subtitle).small().color(theme::text_dim()));
    });

    // Right action zone
    let mut actions_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(actions_rect)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    actions_ui.spacing_mut().item_spacing.x = 6.0;
    actions(&mut actions_ui);

    dbl
}

fn picker_primary_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let accent = theme::accent();
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(theme::text_on(accent)))
            .fill(accent)
            .corner_radius(egui::CornerRadius::same(5))
            .min_size(egui::vec2(56.0, 26.0)),
    )
}

fn picker_secondary_btn(ui: &mut egui::Ui, label: &str, min_w: f32) -> egui::Response {
    let dark = theme::is_dark();
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(theme::text()))
            .fill(if dark { theme::panel_alt() } else { theme::panel() })
            .stroke(egui::Stroke::new(1.0, theme::divider()))
            .corner_radius(egui::CornerRadius::same(5))
            .min_size(egui::vec2(min_w, 26.0)),
    )
}

fn date(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

fn experience_list(
    ui: &mut egui::Ui,
    c: &CloudUi,
    src: ExperienceSource,
    empty_icon: &str,
    empty_title: &str,
    empty_sub: &str,
    todo: &mut Vec<PickerDo>,
) {
    let paged = c.lists.get(&src);
    let more = paged.is_some_and(|p| p.more);
    let exps = match paged.and_then(|p| p.list.as_ref()) {
        None => {
            picker_empty_state(ui, empty_icon, empty_title, "Press Refresh to load experiences.");
            return;
        }
        Some(Err(e)) => {
            picker_empty_state(ui, "alert-triangle", "Could not load experiences", e);
            return;
        }
        Some(Ok(v)) => v,
    };
    if exps.is_empty() {
        if c.busy() {
            picker_loading_state(ui, "Loading experiences…");
        } else {
            picker_empty_state(ui, empty_icon, empty_title, empty_sub);
        }
        return;
    }
    let row_stride = PICKER_ROW_H + 6.0;
    let mut visible: Vec<u64> = Vec::new();
    for e in exps {
        let expanded = c.expanded.contains(&e.id);
        let probe = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), row_stride));

        if !expanded && !ui.is_rect_visible(probe) {
            ui.add_space(row_stride);
            continue;
        }

        visible.push(e.id);

        let subtitle = format!(
            "by {}{}  ·  universe {}{}{}",
            if e.creator_type == rustudio_account::CreatorKind::User { "@" } else { "" },
            e.creator_name,
            e.id,
            if e.updated.is_empty() { String::new() } else { format!("  ·  updated {}", date(&e.updated)) },
            if e.team_create == Some(true) { "  ·  Team Create" } else { "" }
        );
        let actions_w = if e.root_place_id.is_some() { 150.0 } else { 86.0 };
        let dbl = picker_row_card(ui, ("exp_row", e.id), c, e.id, &e.name, &subtitle, actions_w, |ui| {
            if picker_secondary_btn(ui, if expanded { "Hide" } else { "Places" }, 70.0).clicked() {
                todo.push(PickerDo::Expand(e.id));
            }
            if let Some(root) = e.root_place_id {
                if picker_primary_btn(ui, "Open")
                    .on_hover_text("Open the start place")
                    .clicked()
                {
                    todo.push(PickerDo::Open(root, None));
                }
            }
        });
        if dbl {
            if let Some(root) = e.root_place_id {
                todo.push(PickerDo::Open(root, None));
            }
        }

        if expanded {
            ui.add_space(4.0);
            let dark = theme::is_dark();
            egui::Frame::new()
                .fill(if dark { theme::bg() } else { theme::panel_alt().gamma_multiply(0.55) })
                .stroke(egui::Stroke::new(1.0, theme::divider().gamma_multiply(0.75)))
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::symmetric(12, 6))
                .outer_margin(egui::Margin { left: 20, right: 0, top: 0, bottom: 2 })
                .show(ui, |ui| match c.places.get(&e.id) {
                    Some(Ok(ps)) if ps.is_empty() => {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(12.0));
                            ui.label(RichText::new("Loading places…").size(12.0).color(theme::text_dim()));
                        });
                    }
                    Some(Ok(ps)) => {
                        for p in ps {
                            let (pr, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 32.0),
                                egui::Sense::hover(),
                            );
                            let btns_w = 148.0;
                            let text_rect = egui::Rect::from_min_max(
                                pr.min,
                                egui::pos2((pr.max.x - btns_w - 8.0).max(pr.min.x + 40.0), pr.max.y),
                            );
                            let label = format!(
                                "{}{}  ({})",
                                if Some(p.id) == e.root_place_id { "★ " } else { "" },
                                p.name,
                                p.id
                            );
                            let font = egui::FontId::proportional(12.5);
                            let shown = picker_elide(ui.painter(), &label, &font, text_rect.width());
                            ui.painter().with_clip_rect(text_rect).text(
                                egui::pos2(text_rect.min.x, text_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                shown,
                                font,
                                theme::text(),
                            );
                            let btns_rect = egui::Rect::from_min_max(
                                egui::pos2(pr.max.x - btns_w, pr.min.y),
                                pr.max,
                            );
                            let mut bui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(btns_rect)
                                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
                            );
                            bui.spacing_mut().item_spacing.x = 6.0;
                            if picker_secondary_btn(&mut bui, "Versions…", 74.0).clicked() {
                                todo.push(PickerDo::Versions(p.id, p.name.clone()));
                            }
                            if picker_primary_btn(&mut bui, "Open").clicked() {
                                todo.push(PickerDo::Open(p.id, None));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        ui.label(RichText::new(err).size(12.0).color(theme::error()));
                    }
                    None => {}
                });
        }
        ui.add_space(6.0);
    }

    if more {
        let probe = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 28.0));
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(13.0));
            ui.label(RichText::new("Loading more…").size(12.0).color(theme::text_dim()));
        });
        if ui.is_rect_visible(probe) {
            todo.push(PickerDo::More(src));
        }
    }

    visible.retain(|u| !c.icons_asked.contains(u));

    if !visible.is_empty() {
        todo.push(PickerDo::Icons(visible));
    }
}

fn recent_list(ui: &mut egui::Ui, c: &CloudUi, todo: &mut Vec<PickerDo>) {
    let recent: Vec<RecentPlace> = c.cache.recent();
    if recent.is_empty() {
        picker_empty_state(
            ui,
            "clock",
            "No recent places",
            "Places you open from Roblox will appear here. Pick one from another tab, or enter a Place ID or URL below.",
        );
        return;
    }
    let missing: Vec<u64> = recent
        .iter()
        .map(|r| r.origin.universe_id)
        .filter(|&u| u > 0 && !c.icons_asked.contains(&u))
        .collect();
    if !missing.is_empty() {
        todo.push(PickerDo::Icons(missing));
    }
    for r in &recent {
        let o = &r.origin;
        let cached = c.cache.cached_versions(o.place_id);
        let subtitle = format!(
            "{} by {}  ·  place {}  ·  {}",
            o.experience,
            o.creator_label(),
            o.place_id,
            match cached.first() {
                Some(v) => format!("version {v} cached"),
                None => "not cached".into(),
            }
        );
        let dbl = picker_row_card(ui, ("recent_row", o.place_id), c, o.universe_id, &o.name, &subtitle, 178.0, |ui| {
            let (xr, x_resp) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
            if x_resp.hovered() {
                ui.painter().rect_filled(xr, 5.0, theme::error().gamma_multiply(0.16));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            rustudio_engine::ti::paint(
                ui.painter(),
                xr.shrink(5.5),
                "x",
                if x_resp.hovered() { theme::error() } else { theme::text_dim() },
            );
            if x_resp
                .on_hover_text("Remove from Recent (the cached copy stays)")
                .clicked()
            {
                todo.push(PickerDo::Forget(o.place_id));
            }
            if picker_secondary_btn(ui, "Versions…", 74.0).clicked() {
                todo.push(PickerDo::Versions(o.place_id, o.name.clone()));
            }
            if picker_primary_btn(ui, "Open")
                .on_hover_text("Download the latest version (uses cached copy offline)")
                .clicked()
            {
                todo.push(PickerDo::Open(o.place_id, None));
            }
        });
        if dbl {
            todo.push(PickerDo::Open(o.place_id, None));
        }
        ui.add_space(6.0);
    }
}

fn write_live_terrain(
    inst: &mut rbx_dom_weak::Instance,
    lods: &mut HashMap<[i32; 3], u8>,
    shared: &mut Option<std::sync::Arc<rustudio_core::terrain_store::Shared>>,
    chunks: impl IntoIterator<Item = rustudio_net::replicator::TerrainChunk>,
) -> usize {
    use rustudio_core::terrain::Voxels;
    use rustudio_core::terrain_store::{stand_in_of, Shared};

    let property = rbx_dom_weak::ustr("SmoothGrid");
    let had_lods = !lods.is_empty();
    let inst_matches_shared = had_lods
        && match (inst.properties.get(&property), shared.as_ref()) {
            (Some(rbx_types::Variant::BinaryString(bytes)), Some(current)) => {
                stand_in_of(bytes.as_ref()).is_some_and(|(id, _)| id == current.id())
            }
            _ => false,
        };
    let mut boxes = Vec::new();
    let applied = collect_live_terrain_boxes(lods, chunks, &mut boxes);
    if applied == 0 {
        return 0;
    }
    // Start an authoritative grid on the first update (replacing a saved
    // fallback), or re-seed if SmoothGrid was replaced locally since the
    // last live packet. Keeping the terrain in `terrain_store::Shared`
    // avoids re-decoding and re-encoding the full SmoothGrid on every chunk
    // batch and lets the renderer and physics update only touched chunks.
    let grid = if !had_lods {
        shared.insert(Shared::new())
    } else if !inst_matches_shared {
        let existing = match inst.properties.get(&property) {
            Some(rbx_types::Variant::BinaryString(bytes)) => {
                Voxels::decode(bytes.as_ref()).unwrap_or_else(|_| Voxels::empty())
            }
            _ => Voxels::empty(),
        };
        shared.insert(Shared::from_voxels(existing))
    } else {
        shared.get_or_insert_with(Shared::new)
    };
    let wrote = grid.write_boxes(boxes);
    if !had_lods || !inst_matches_shared || wrote {
        inst.properties.insert(property, rbx_types::Variant::BinaryString(grid.stand_in().into()));
    }
    applied
}

/// Filters incoming terrain chunks by LOD/authority and collapses each
/// run into world-space half-open voxel boxes `(lo, hi, raw)`. Live edits
/// (mode 2), non-streaming packets (`mode: None`), and empty clear chunks
/// (e.g. `lod = 3, size_log2 = 1` clears sent after carving/cleanup) always
/// overwrite the box; streamed non-empty chunks only overwrite if their LOD
/// is at least as fine as the last applied LOD for that origin.
fn collect_live_terrain_boxes(
    lods: &mut HashMap<[i32; 3], u8>,
    chunks: impl IntoIterator<Item = rustudio_net::replicator::TerrainChunk>,
    out: &mut Vec<([i32; 3], [i32; 3], (u8, u8, u16))>,
) -> usize {
    use rustudio_core::terrain::{material_name, WATER};
    use rustudio_net::replicator::TerrainRun;

    let mut applied = 0;
    for mut chunk in chunks {
        let authoritative = chunk.runs.is_empty() || matches!(chunk.mode, None | Some(2));
        let selected = (authoritative || lods.get(&chunk.origin).is_none_or(|lod| chunk.lod <= *lod))
            && chunk.runs.iter().all(|run| material_name(run.material) != "Unknown");
        if !selected {
            continue;
        }
        lods.insert(chunk.origin, chunk.lod);
        applied += 1;
        if chunk.runs.is_empty() {
            chunk.runs.push(TerrainRun {
                length: 1 << (3 * chunk.size_log2),
                material: 0,
                occupancy: 0,
                water: 0,
            });
        }
        let edge = 1i32 << chunk.size_log2;
        let scale = 1i32 << chunk.lod;
        let cells_total = edge * edge * edge;
        let mut index = 0i32;
        for run in chunk.runs {
            let water = if run.material > WATER && run.occupancy != 255 { run.water } else { 0 };
            let raw = if run.material == 0 { (0, 0, 0) } else { (run.material, run.occupancy, water) };
            let mut rem = i32::from(run.length).min(cells_total.saturating_sub(index));
            let mut pos = index;
            while rem > 0 {
                let x = pos % edge;
                let y = pos / (edge * edge);
                let z = (pos / edge) % edge;
                let (l_lo, l_hi, step) = if x == 0 && z == 0 && rem >= edge * edge {
                    let dy = (rem / (edge * edge)).min(edge - y);
                    (
                        [0, y * scale, 0],
                        [edge * scale, (y + dy) * scale, edge * scale],
                        dy * edge * edge,
                    )
                } else if x == 0 && rem >= edge {
                    let dz = (rem / edge).min(edge - z);
                    (
                        [0, y * scale, z * scale],
                        [edge * scale, (y + 1) * scale, (z + dz) * scale],
                        dz * edge,
                    )
                } else {
                    let dx = rem.min(edge - x);
                    (
                        [x * scale, y * scale, z * scale],
                        [(x + dx) * scale, (y + 1) * scale, (z + 1) * scale],
                        dx,
                    )
                };
                if chunk.boxes.is_empty() {
                    out.push((
                        [chunk.origin[0] + l_lo[0], chunk.origin[1] + l_lo[1], chunk.origin[2] + l_lo[2]],
                        [chunk.origin[0] + l_hi[0], chunk.origin[1] + l_hi[1], chunk.origin[2] + l_hi[2]],
                        raw,
                    ));
                } else {
                    for &(min, max) in &chunk.boxes {
                        let c_lo = [
                            l_lo[0].max(i32::from(min[0])),
                            l_lo[1].max(i32::from(min[1])),
                            l_lo[2].max(i32::from(min[2])),
                        ];
                        let c_hi = [
                            l_hi[0].min(i32::from(max[0])),
                            l_hi[1].min(i32::from(max[1])),
                            l_hi[2].min(i32::from(max[2])),
                        ];
                        if c_lo[0] < c_hi[0] && c_lo[1] < c_hi[1] && c_lo[2] < c_hi[2] {
                            out.push((
                                [chunk.origin[0] + c_lo[0], chunk.origin[1] + c_lo[1], chunk.origin[2] + c_lo[2]],
                                [chunk.origin[0] + c_hi[0], chunk.origin[1] + c_hi[1], chunk.origin[2] + c_hi[2]],
                                raw,
                            ));
                        }
                    }
                }
                pos += step;
                rem -= step;
            }
            index = index.saturating_add(i32::from(run.length));
        }
    }
    applied
}

/// Diffs two `Voxels` grids into the minimal set of changed 16×16×16 (`size_log2 = 4`,
/// `lod = 0`) Roblox `TerrainChunk`s for outgoing `0x8d ClusterItem` replication.
///
/// Chunks are emitted in sorted origin order (so coordinate deltas stay small)
/// with SmoothGrid RLE runs in X-fastest, Z, Y order; all-Air chunks emit an
/// empty `runs` vector (`is_empty = 1`) to clear prior voxels on the server.
fn diff_terrain_chunks(
    before: &rustudio_core::terrain::Voxels,
    after: &rustudio_core::terrain::Voxels,
) -> Vec<rustudio_net::replicator::TerrainChunk> {
    use rustudio_net::replicator::{TerrainChunk, TerrainRun};
    use std::collections::BTreeSet;

    let mut keys: BTreeSet<[i32; 3]> = BTreeSet::new();
    keys.extend(before.chunk_keys());
    keys.extend(after.chunk_keys());

    let mut out = Vec::new();
    for key in keys {
        if before.chunk_same_raw(after, key) {
            continue;
        }
        let base = key.map(|c| c << 5);
        for sy in 0..2 {
            for sz in 0..2 {
                for sx in 0..2 {
                    let origin = [base[0] + sx * 16, base[1] + sy * 16, base[2] + sz * 16];
                    let mut dirty = false;
                    let mut all_air = true;
                    let mut cells = [(0u8, 0u8, 0u16); 16 * 16 * 16];
                    let mut idx = 0usize;
                    for y in 0..16 {
                        for z in 0..16 {
                            for x in 0..16 {
                                let v = [origin[0] + x, origin[1] + y, origin[2] + z];
                                let a = after.get_raw(v);
                                let b = before.get_raw(v);
                                if a != b {
                                    dirty = true;
                                }
                                if a.0 != 0 {
                                    all_air = false;
                                }
                                cells[idx] = a;
                                idx += 1;
                            }
                        }
                    }
                    if !dirty {
                        continue;
                    }
                    let runs = if all_air {
                        Vec::new()
                    } else {
                        let mut runs: Vec<TerrainRun> = Vec::new();
                        let mut i = 0usize;
                        while i < cells.len() {
                            let (mat, occ, water) = cells[i];
                            let (m, o, w) = if mat == 0 { (0, 0, 0) } else { (mat, occ, water) };
                            if w > 0 {
                                runs.push(TerrainRun { length: 1, material: m, occupancy: o, water: w });
                                i += 1;
                                continue;
                            }
                            let mut len = 1usize;
                            while i + len < cells.len() && len < 256 {
                                let (nm, no, nw) = cells[i + len];
                                let next = if nm == 0 { (0, 0, 0) } else { (nm, no, nw) };
                                if next != (m, o, 0) {
                                    break;
                                }
                                len += 1;
                            }
                            runs.push(TerrainRun {
                                length: len as u16,
                                material: m,
                                occupancy: o,
                                water: 0,
                            });
                            i += len;
                        }
                        runs
                    };
                    out.push(TerrainChunk {
                        mode: None,
                        origin,
                        size_log2: 4,
                        lod: 0,
                        runs,
                        boxes: Vec::new(),
                    });
                }
            }
        }
    }
    out
}

/// Workspace.Terrain when it has no voxels yet (no SmoothGrid, or an empty one).
fn live_terrain_without_voxels(doc: &Document) -> Option<rbx_types::Ref> {
    let ws = doc.workspace()?;
    let terrain = doc.find_child(ws, "Terrain").filter(|t| doc.class_of(*t).is_some_and(|c| c == "Terrain"))?;
    let empty = match doc.prop(terrain, "SmoothGrid") {
        Some(rbx_types::Variant::BinaryString(b)) => {
            let b: &[u8] = b.as_ref();
            b.len() <= 2
        }
        None => true,
        _ => false,
    };
    empty.then_some(terrain)
}

/// True when the live Team Create DOM is missing Terrain/MaterialService
/// styling properties that are stored in the place file (MaterialColors,
/// GrassLength, Decoration, or MaterialService.Use2022Materials*).
fn live_missing_terrain_style(doc: &rustudio_core::doc::Document) -> bool {
    let missing_terrain = doc
        .workspace()
        .and_then(|ws| doc.find_child(ws, "Terrain"))
        .and_then(|t| doc.dom.get_by_ref(t))
        .is_some_and(|i| {
            !i.properties.contains_key(&rbx_dom_weak::ustr("MaterialColors"))
                || !i.properties.contains_key(&rbx_dom_weak::ustr("GrassLength"))
                || !i.properties.contains_key(&rbx_dom_weak::ustr("Decoration"))
        });
    let missing_2022 = doc
        .find_child(doc.dom.root_ref(), "MaterialService")
        .and_then(|ms| doc.dom.get_by_ref(ms))
        .is_some_and(|i| {
            !i.properties.contains_key(&rbx_dom_weak::ustr("Use2022Materials"))
                && !i.properties.contains_key(&rbx_dom_weak::ustr("Use2022MaterialsXml"))
        });
    missing_terrain || missing_2022
}

/// Terrain voxels and material/grass styling recovered from a place's saved
/// RBXL when the Team Create stream omits them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SavedPlaceTerrain {
    pub smooth_grid: Option<Vec<u8>>,
    pub material_colors: Option<Vec<u8>>,
    pub grass_length: Option<f32>,
    pub decoration: Option<bool>,
    pub use_2022_materials: Option<bool>,
}

impl SavedPlaceTerrain {
    fn is_empty(&self) -> bool {
        self.smooth_grid.is_none()
            && self.material_colors.is_none()
            && self.grass_length.is_none()
            && self.decoration.is_none()
            && self.use_2022_materials.is_none()
    }
}

/// Fetches the place's latest saved version on a worker and hands back its
/// Terrain voxels and material/grass styling properties.
fn saved_terrain(client: rustudio_core::assets::SharedClient, place: u64) -> Option<std::sync::mpsc::Receiver<SavedPlaceTerrain>> {
    let session = client.lock().ok()?.as_ref()?.session.downloader();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("tc-saved-terrain".into())
        .spawn(move || {
            let Ok(bytes) = session.download_asset(place, None) else { return };
            let raw_kib = bytes.len() >> 10;
            let saved = saved_place_terrain_of_place(&bytes);
            drop(bytes);
            rustudio_core::platform::log_memory(&format!(
                "after saved_terrain (place={place}, rbxl={raw_kib} KiB)"
            ));
            if let Some(saved) = saved {
                let _ = tx.send(saved);
            }
        })
        .ok()?;
    Some(rx)
}

/// Terrain voxels + MaterialColors/GrassLength/Decoration + MaterialService
/// Use2022Materials from a place file (binary or XML).
pub(crate) fn saved_place_terrain_of_place(bytes: &[u8]) -> Option<SavedPlaceTerrain> {
    let dom = if bytes.starts_with(b"<roblox!") {
        // Filter binary places down to only Workspace/Terrain/MaterialService
        // and their 5 terrain/material properties before invoking `rbx_binary`,
        // avoiding a +1.7 GB duplicate WeakDom allocation on 300k-instance
        // Team Create places (e.g. heavy ReplicatedStorage/ServerStorage).
        let filtered = rustudio_core::terrain_mat::filter_rbxl_for_terrain(bytes)?;
        rbx_binary::from_reader(filtered.as_slice()).ok()?
    } else {
        rbx_xml::from_reader_default(bytes).ok()?
    };
    let mut out = SavedPlaceTerrain::default();
    if let Some(ws) = dom.root().children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class.as_str() == "Workspace") {
        if let Some(terrain) = ws.children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class.as_str() == "Terrain") {
            if let Some(grid) = terrain.properties.get(&rbx_dom_weak::ustr("SmoothGrid")).and_then(|v| match v {
                rbx_types::Variant::BinaryString(b) => { let s: &[u8] = b.as_ref(); Some(s.to_vec()) }
                rbx_types::Variant::SharedString(s) => Some(s.data().to_vec()),
                _ => None,
            }) {
                if grid.len() > 2 {
                    out.smooth_grid = Some(grid);
                }
            }
            out.material_colors = terrain
                .properties
                .get(&rbx_dom_weak::ustr("MaterialColors"))
                .and_then(rustudio_core::terrain_mat::material_colors_bytes);
            out.grass_length = terrain
                .properties
                .get(&rbx_dom_weak::ustr("GrassLength"))
                .and_then(|v| match v {
                    rbx_types::Variant::Float32(f) => Some(*f),
                    rbx_types::Variant::Float64(f) => Some(*f as f32),
                    _ => None,
                });
            out.decoration = terrain
                .properties
                .get(&rbx_dom_weak::ustr("Decoration"))
                .and_then(|v| match v {
                    rbx_types::Variant::Bool(b) => Some(*b),
                    _ => None,
                });
        }
    }
    if let Some(ms) = dom.root().children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class.as_str() == "MaterialService") {
        out.use_2022_materials = ["Use2022Materials", "Use2022MaterialsXml"].iter().find_map(|k| {
            match ms.properties.get(&rbx_dom_weak::ustr(k)) {
                Some(rbx_types::Variant::Bool(b)) => Some(*b),
                _ => None,
            }
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Terrain.SmoothGrid of a place file (binary or XML), when it holds voxels.
#[cfg(test)]
pub(crate) fn smooth_grid_of_place(bytes: &[u8]) -> Option<Vec<u8>> {
    saved_place_terrain_of_place(bytes)?.smooth_grid
}

#[cfg(test)]
mod saved_terrain_tests {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    fn place(grid: Option<Vec<u8>>) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut t = InstanceBuilder::new("Terrain").with_name("Terrain");
        if let Some(g) = grid {
            t = t.with_property("SmoothGrid", rbx_types::BinaryString::from(g));
        }
        dom.insert(ws, t);
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, &[ws]).unwrap();
        out
    }

    #[test]
    fn captured_live_terrain_update_replaces_loaded_voxels() {
        use rustudio_core::terrain::{material_index, Voxels};
        use rustudio_net::replicator::{Decoder, RepOp};

        // Same box before and after the unsaved edit in a scratch        // place. The two packets arrive after initial instances.
        let before = [
            0x8d, 0x01, 0x81, 0x2f, 0x00, 0x00, 0x03, 0x98, 0x00, 0x00, 0x00, 0x37, 0x01, 0x00,
            0x00, 0x28, 0xb5, 0x2f, 0xfd, 0x60, 0x37, 0x00, 0x75, 0x04, 0x00, 0xc2, 0x85, 0x13,
            0x1d, 0xb0, 0x25, 0xe9, 0x0c, 0x39, 0xe5, 0x29, 0x01, 0x0b, 0x4b, 0x4a, 0x8d, 0xc5,
            0x12, 0x15, 0x05, 0xd7, 0x1c, 0x72, 0x40, 0x52, 0x76, 0xdb, 0xad, 0x91, 0x46, 0x88,
            0x25, 0x3b, 0x95, 0x94, 0x90, 0xa4, 0x5e, 0xf0, 0xc3, 0x19, 0x0e, 0xa3, 0x30, 0x3a,
            0x81, 0x1f, 0x03, 0x43, 0xc7, 0xf4, 0x43, 0x9c, 0xe8, 0x86, 0xb8, 0x75, 0x83, 0x0b,
            0x50, 0xe9, 0xa8, 0x17, 0x79, 0xa0, 0xdb, 0xa5, 0xbc, 0x48, 0x21, 0x2f, 0x92, 0x2e,
            0x3f, 0xdd, 0x72, 0x40, 0xaf, 0xaa, 0x3a, 0x01, 0x1a, 0x00, 0x39, 0x39, 0x3a, 0xb9,
            0xe0, 0x32, 0x30, 0x2f, 0x45, 0x58, 0x53, 0x27, 0x41, 0xb5, 0x97, 0x32, 0xd9, 0x4e,
            0xd9, 0xd4, 0xb1, 0x22, 0x34, 0xc9, 0x4a, 0xdc, 0x51, 0x13, 0x41, 0x5d, 0x37, 0x35,
            0xf5, 0x18, 0x62, 0xba, 0x70, 0x07, 0xed, 0x45, 0x81, 0x8b, 0x29, 0x04, 0x34, 0x25,
            0x26, 0xaa, 0x05, 0x2f, 0x0d, 0x7f, 0xca, 0x9d, 0x79, 0xfe, 0xdb, 0xb2, 0x04,
        ];
        let after = [
            0x8d, 0x01, 0x81, 0x2f, 0x00, 0x00, 0x03, 0xb1, 0x00, 0x00, 0x00, 0xc7, 0x01, 0x00,
            0x00, 0x28, 0xb5, 0x2f, 0xfd, 0x60, 0xc7, 0x00, 0x3d, 0x05, 0x00, 0x02, 0x07, 0x17,
            0x1f, 0xb0, 0x25, 0xe9, 0x1c, 0x5c, 0xca, 0x53, 0x02, 0x0b, 0x65, 0x19, 0xa5, 0x2a,
            0x21, 0x4b, 0x42, 0x14, 0x1c, 0x72, 0x00, 0x32, 0x25, 0x29, 0xa4, 0xed, 0xd6, 0x08,
            0x21, 0xad, 0xb5, 0x1d, 0xa7, 0xb4, 0xb5, 0xb5, 0xb5, 0x35, 0x58, 0xc4, 0x0c, 0xaa,
            0x34, 0xd8, 0x11, 0x73, 0x58, 0x9d, 0xc8, 0x0d, 0xaa, 0x90, 0x20, 0x07, 0xd2, 0x51,
            0x9e, 0x08, 0x30, 0x1d, 0xa3, 0xab, 0xcc, 0x51, 0xc7, 0xcc, 0xb1, 0x1b, 0x79, 0x20,
            0x11, 0x3d, 0xf5, 0x83, 0x0d, 0xe8, 0xa8, 0x16, 0xbb, 0x0b, 0x81, 0xdd, 0x65, 0x29,
            0xf6, 0xe9, 0xc8, 0x2e, 0xfa, 0xdd, 0xdd, 0x09, 0x1f, 0x00, 0xed, 0x0c, 0x00, 0x16,
            0xdc, 0x4c, 0xee, 0x2e, 0x0d, 0x5c, 0xc0, 0x13, 0xbc, 0x28, 0xa0, 0x00, 0xc1, 0xc0,
            0xbc, 0x14, 0x61, 0x4d, 0x9d, 0x04, 0xd5, 0x5e, 0xca, 0x64, 0x3b, 0x65, 0x53, 0xc7,
            0x8a, 0xd0, 0x24, 0x2b, 0x71, 0x47, 0x4d, 0x04, 0x75, 0xdd, 0xd4, 0xd4, 0x63, 0x88,
            0xe9, 0xc2, 0x1d, 0xb4, 0x17, 0x05, 0x2e, 0xa6, 0x10, 0xd0, 0x94, 0x98, 0xa8, 0x16,
            0xbc, 0x34, 0xfc, 0x29, 0x77, 0xe6, 0xf9, 0x6f, 0xcb, 0x12,
        ];
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let terrain = dom.insert(ws, InstanceBuilder::new("Terrain"));
        let mut decoder = Decoder::new();
        let mut lods = Default::default();
        let mut shared = None;
        for (frame, expected) in [
            (before.as_slice(), 0),
            (after.as_slice(), material_index("CrackedLava").unwrap()),
        ] {
            let mut ops = decoder.decode_frame(frame[0], &frame[1..]);
            assert!(decoder.errors.is_empty(), "{:?}", decoder.errors);
            let Some(RepOp::Terrain { id: 0x2f81, chunks }) = ops.pop() else {
                panic!("expected the captured Terrain update");
            };
            assert!(ops.is_empty());
            let inst = dom.get_by_ref_mut(terrain).unwrap();
            assert_eq!(super::write_live_terrain(inst, &mut lods, &mut shared, chunks), 1);
            let grid = Voxels::from_dom(&dom).expect("Terrain has a SmoothGrid").unwrap();
            assert_eq!(grid.get_raw([11, 9, 11]).0, expected);
            if expected != 0 {
                assert_eq!(grid.get_raw([11, 9, 11]), (expected, 255, 0));
            }
        }
    }

    #[test]
    fn write_live_terrain_replaces_fallback_and_handles_lod_runs_and_boxes() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        use rustudio_core::terrain::{material_index, Voxels, WATER};
        use rustudio_net::replicator::{TerrainChunk, TerrainRun};

        let rock = material_index("Rock").unwrap();
        let mut fallback = Voxels::empty();
        fallback.set([0, 0, 0], rock, 1.0);

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let terrain = dom.insert(
            ws,
            InstanceBuilder::new("Terrain")
                .with_property("SmoothGrid", rbx_types::BinaryString::from(fallback.encode())),
        );
        let mut lods = Default::default();
        let mut shared = None;

        // First live batch replaces the saved fallback and spans rows, planes, sub-boxes, and LOD scaling.
        let batch1 = vec![TerrainChunk {
            mode: Some(0),
            origin: [-16, 0, -16],
            size_log2: 3, // edge = 8
            lod: 1,       // scale = 2 => 16x16x16 world voxels
            runs: vec![
                TerrainRun { length: 64, material: rock, occupancy: 255, water: 0 }, // full y=0..2 plane
                TerrainRun { length: 10, material: WATER, occupancy: 255, water: 0 }, // full z=0 row + 2 cells on z=1
                TerrainRun { length: 1, material: rock, occupancy: 120, water: 42 },   // shoreline water voxel
                TerrainRun { length: 8 * 8 * 8 - 75, material: 0, occupancy: 0, water: 0 },
            ],
            boxes: vec![([0, 0, 0], [16, 4, 16])],
        }];
        let inst = dom.get_by_ref_mut(terrain).unwrap();
        assert_eq!(super::write_live_terrain(inst, &mut lods, &mut shared, batch1), 1);
        let grid = Voxels::from_dom(&dom).unwrap().unwrap();
        assert_eq!(grid.get_raw([0, 0, 0]), (0, 0, 0), "saved fallback is replaced on first live packet");
        assert_eq!(grid.get_raw([-1, 0, -1]), (rock, 255, 0));
        assert_eq!(grid.get_raw([-16, 2, -16]), (WATER, 255, 0));
        assert_eq!(grid.get_raw([-12, 2, -14]), (rock, 120, 42));

        // Coarser streaming packet for same origin is ignored; empty clear chunk is applied.
        let ignored = vec![TerrainChunk {
            mode: Some(0),
            origin: [-16, 0, -16],
            size_log2: 2,
            lod: 2,
            runs: vec![TerrainRun { length: 64, material: WATER, occupancy: 255, water: 0 }],
            boxes: Vec::new(),
        }];
        let inst = dom.get_by_ref_mut(terrain).unwrap();
        assert_eq!(super::write_live_terrain(inst, &mut lods, &mut shared, ignored), 0);

        let clear = vec![TerrainChunk {
            mode: Some(0),
            origin: [-16, 0, -16],
            size_log2: 1,
            lod: 3,
            runs: Vec::new(),
            boxes: Vec::new(),
        }];
        let inst = dom.get_by_ref_mut(terrain).unwrap();
        assert_eq!(super::write_live_terrain(inst, &mut lods, &mut shared, clear), 1);
        assert_eq!(Voxels::from_dom(&dom).unwrap().unwrap().count(), 0);
    }

    #[test]
    fn smooth_grid_comes_from_the_saved_place() {
        let mut v = rustudio_core::terrain::Voxels::empty();
        let grass = rustudio_core::terrain::material_index("Grass").unwrap();
        v.fill([0.0, 0.0, 0.0], [16.0, 8.0, 16.0], grass, |_| 1.0);
        let grid = v.encode();
        assert_eq!(super::smooth_grid_of_place(&place(Some(grid.clone()))), Some(grid));
        assert_eq!(super::smooth_grid_of_place(&place(Some(vec![1, 5]))), None);
        assert_eq!(super::smooth_grid_of_place(&place(None)), None);
    }

    #[test]
    fn saved_place_terrain_recovers_material_colors_grass_and_2022() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut colors = vec![0u8; 69];
        colors[12..15].copy_from_slice(&[104, 113, 93]);
        let terrain = InstanceBuilder::new("Terrain")
            .with_name("Terrain")
            .with_property("MaterialColors", rbx_types::BinaryString::from(colors.clone()))
            .with_property("GrassLength", 0.3f32)
            .with_property("Decoration", true);
        dom.insert(ws, terrain);
        let ms = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("MaterialService")
                .with_name("MaterialService")
                .with_property("Use2022MaterialsXml", true),
        );
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, &[ws, ms]).unwrap();
        let saved = super::saved_place_terrain_of_place(&out).expect("saved terrain style");
        assert_eq!(saved.material_colors, Some(colors));
        assert_eq!(saved.grass_length, Some(0.3));
        assert_eq!(saved.decoration, Some(true));
        assert_eq!(saved.use_2022_materials, Some(true));
    }

    #[test]
    fn studio_publish_and_save_output_lines() {
        use rustudio_account::VersionType as VT;
        assert_eq!(
            super::format_cloud_save_message(VT::Published, "Lobby", "MyGame", false, None),
            "Published new changes in \"Lobby\" to Roblox."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Saved, "Lobby", "MyGame", false, None),
            "Saved new changes in \"Lobby\" to Roblox."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Published, "MyGame", "MyGame", true, None),
            "Published \"MyGame\" to Roblox."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Published, "Lobby", "MyGame", true, None),
            "Published \"Lobby\" to \"MyGame\" in Roblox."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Saved, "MyGame", "MyGame", true, None),
            "Saved \"MyGame\" to Roblox."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Saved, "Lobby", "MyGame", true, None),
            "Saved \"Lobby\" to \"MyGame\" in Roblox."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Published, "Target", "Target", true, Some("Current")),
            "Published \"Target\" to Roblox, but you are still editing \"Current\"."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Published, "Target", "Game", true, Some("Current")),
            "Published \"Target\" to \"Game\" in Roblox, but you are still editing \"Current\"."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Saved, "Target", "Target", true, Some("Current")),
            "Saved \"Target\" to Roblox, but you are still editing \"Current\"."
        );
        assert_eq!(
            super::format_cloud_save_message(VT::Saved, "Target", "Game", true, Some("Current")),
            "Saved \"Target\" to \"Game\" in Roblox, but you are still editing \"Current\"."
        );
        assert_eq!(
            super::format_cloud_save_failed(VT::Published, "Lobby"),
            "Lobby publish failed."
        );
        assert_eq!(
            super::format_cloud_save_failed(VT::Saved, "Lobby"),
            "Lobby save failed."
        );
    }

    #[test]
    fn diff_terrain_chunks_round_trips_through_wire_and_apply() {
        use rustudio_core::terrain::Voxels;
        use rustudio_net::replicator::{Decoder, RepOp};

        let mut before = Voxels::empty();
        before.set([5, 2, 7], 2, 1.0); // Grass in (0,0,0) chunk
        let mut after = before.clone();
        after.set([20, 3, -5], 8, 0.5); // Rock in (16,0,-16) chunk
        after.set([5, 2, 7], 0, 0.0); // Clear Grass in (0,0,0) chunk

        let chunks = super::diff_terrain_chunks(&before, &after);
        assert_eq!(chunks.len(), 2, "only the 2 modified 16^3 chunks should be emitted");
        let frame = rustudio_net::writer::terrain(0x2f86, true, &chunks).unwrap();

        let mut dec = Decoder::new();
        dec.terrain_streaming = true;
        let ops = dec.decode_frame(frame[0], &frame[1..]);
        assert!(dec.errors.is_empty(), "{:?}", dec.errors);
        let [RepOp::Terrain { chunks: decoded, .. }] = ops.as_slice() else {
            panic!("expected RepOp::Terrain");
        };

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        let t = dom.insert(
            ws,
            InstanceBuilder::new("Terrain")
                .with_name("Terrain")
                .with_property("SmoothGrid", rbx_types::Variant::BinaryString(before.encode().into())),
        );
        let mut lods = std::collections::HashMap::new();
        let mut shared = None;
        let applied = super::write_live_terrain(
            dom.get_by_ref_mut(t).unwrap(),
            &mut lods,
            &mut shared,
            decoded.clone(),
        );
        assert_eq!(applied, 2);
        let grid = shared.expect("shared terrain").snapshot().0;
        assert_eq!(grid.get(5, 2, 7), (0, 0.0), "cleared cell must become Air");
        let (mat, occ) = grid.get(20, 3, -5);
        assert_eq!(mat, 8, "new Rock cell must replicate");
        assert!((occ - 0.5).abs() < 0.02, "occupancy should round-trip: {occ}");
    }
}
