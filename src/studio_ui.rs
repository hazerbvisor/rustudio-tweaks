//! Studio's window chrome, matched to an offline Studio (references in
//! checks/ui/studio): the menu bar (File, Edit, View, Plugins, Test, Window,
//! Help with Studio's items, order and shortcuts), the top row (run type,
//! Play / Pause / Stop on the left, the ribbon tabs in the middle, the
//! account at the right) and the ribbon tabs (Home, Model, Avatar, UI,
//! Script, Plugins). What rustudio can't do yet is shown disabled, never
//! left out or faked. Names and icons are rustudio's own (Tabler, crates/rustudio-engine/src/ti.rs).
//!
//! This file: the state and the menus' contents; studio_actions.rs: what
//! each item does; studio_ribbon.rs: the top row and the ribbon.

use std::collections::HashSet;
use std::path::PathBuf;

use egui::KeyboardShortcut;

use crate::app::Tab;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RibbonTab {
    Home,
    Model,
    Avatar,
    Ui,
    Script,
    Plugins,
}

impl RibbonTab {
    pub const ALL: [RibbonTab; 6] = [
        RibbonTab::Home,
        RibbonTab::Model,
        RibbonTab::Avatar,
        RibbonTab::Ui,
        RibbonTab::Script,
        RibbonTab::Plugins,
    ];
    pub fn label(self) -> &'static str {
        match self {
            RibbonTab::Home => "Home",
            RibbonTab::Model => "Model",
            RibbonTab::Avatar => "Avatar",
            RibbonTab::Ui => "UI",
            RibbonTab::Script => "Script",
            RibbonTab::Plugins => "Plugins",
        }
    }
}

/// Studio's test drop-down: what the Play button starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunType {
    Test,
    TestHere,
    Run,
    ServerClients,
}

impl RunType {
    pub const ALL: [RunType; 4] = [RunType::Test, RunType::TestHere, RunType::Run, RunType::ServerClients];
    pub fn label(self) -> &'static str {
        match self {
            RunType::Test => "Test",
            RunType::TestHere => "Test Here",
            RunType::Run => "Run",
            RunType::ServerClients => "Server & Clients",
        }
    }
    pub fn available(self) -> bool {
        true
    }
}

/// The Insert Object popup (Explorer row "+", Window > Insert Object).
pub struct InsertPopup {
    pub parent: rbx_dom_weak::types::Ref,
    pub at: egui::Pos2,
    pub query: String,
    pub opened_frame: u64,
}

/// Default presentation for newly opened Client tabs/windows in "Server & Clients" mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum PlayClientOpenMode {
    /// Separate popped-out OS window per Client (falls back to `Docked` on
    /// platforms where secondary OS windows aren't supported).
    #[default]
    OsWindow,
    /// Docked as a center tab alongside the Server Viewport.
    Docked,
    /// Floating in-app dock window (`egui_dock`) inside the main Studio window.
    InAppFloating,
}

impl PlayClientOpenMode {
    pub const ALL: [PlayClientOpenMode; 3] = [
        PlayClientOpenMode::OsWindow,
        PlayClientOpenMode::Docked,
        PlayClientOpenMode::InAppFloating,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PlayClientOpenMode::OsWindow => "OS Window",
            PlayClientOpenMode::Docked => "Docked",
            PlayClientOpenMode::InAppFloating => "In-App Floating",
        }
    }

    pub fn os_window_supported() -> bool {
        #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
        {
            false
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        {
            !rustudio_core::rustudio_settings::mobile_ui()
                && !rustudio_core::rustudio_settings::touch_device()
        }
    }

    pub fn effective(self, embedded_backend: bool) -> Self {
        if std::env::var_os("RUSTUDIO_IN_APP_CLIENTS").is_some() {
            return PlayClientOpenMode::Docked;
        }
        if self == PlayClientOpenMode::OsWindow
            && (!Self::os_window_supported() || embedded_backend)
        {
            PlayClientOpenMode::Docked
        } else {
            self
        }
    }
}

pub struct UiState {
    pub(crate) space: crate::compact_layout::State,
    pub tab: RibbonTab,
    pub run_type: RunType,
    /// Number of clients to spawn when `run_type == RunType::ServerClients` (`0..=8`, default `2`).
    pub server_client_count: u8,
    /// Where new Client views open by default (`OsWindow`, `Docked`, `InAppFloating`).
    pub play_client_open_mode: PlayClientOpenMode,
    /// Whether Server & Client views default to Full Quality (HQ) on start/join.
    pub play_clients_default_hq: bool,
    /// Mobile play HUD clients dropdown popover open state.
    pub mobile_clients_menu_open: bool,
    /// Pending client disconnect triggered from a `Tab::PlayClient` context menu.
    pub play_client_disconnect_req: Option<u64>,
    /// Current frame dt for `Tab::PlayClient` viewport rendering inside `Viewer::ui`.
    pub play_client_frame_dt: f32,
    /// Per-frame focus bookkeeping across docked/floating/popped `Tab::PlayClient` tabs.
    pub play_client_popped_focused: Option<usize>,
    pub play_client_main_drawn: Vec<usize>,
    pub play_client_main_clicked: Option<usize>,
    pub play_server_drawn: bool,
    pub play_server_clicked: bool,
    /// Dock panels to open / close at the end of the frame (None = toggle).
    pub panel_requests: Vec<(Tab, Option<bool>)>,
    /// Panels open in the dock last frame (their menu checkmarks).
    pub panels_open: HashSet<&'static str>,
    /// Pop out / dock back / move between panel windows, done at the end
    /// of the frame (src/panels.rs).
    pub dock_moves: Vec<crate::panels::DockMove>,
    /// Main-window tabs in a floating window inside it (their pop-out
    /// button docks them back).
    pub floating_tabs: Vec<Tab>,
    /// The panel windows last frame: key and tabs (menus and the self-test).
    pub popped: Vec<(String, Vec<Tab>)>,
    /// The tabs in the 3D view's tab group last frame.
    pub viewport_group: Vec<Tab>,
    /// Another tab (a script) was in front of the 3D view last frame.
    pub viewport_hidden: bool,
    /// How the panel windows were shown last frame (`Immediate`: real OS
    /// windows; `EmbeddedWindow`: the backend can't, so inside the main one).
    pub popped_class: Option<egui::ViewportClass>,
    pub zoom: f32,
    /// Saved UI scale for Desktop UI mode (independent from `mobile_zoom`).
    pub desktop_zoom: f32,
    /// Saved UI scale for Mobile UI mode (independent from `desktop_zoom`).
    pub mobile_zoom: f32,
    /// Last observed `rustudio_settings::mobile_ui()` value so `zoom` swaps
    /// automatically between `mobile_zoom` and `desktop_zoom` on mode switch.
    pub last_mobile_ui_mode: bool,
    pub show_gui: bool,
    pub show_core_gui: bool,
    /// The saved Core UI choice while `--show-core-ui` / `--no-core-ui`
    /// overrides it for this run, so the override isn't written back to the
    /// layout. A toggle in the session drops it.
    pub show_core_gui_saved: Option<bool>,
    pub show_view_selector: bool,
    pub show_status_bar: bool,
    /// Set by UI toggles persisted in `layout_store` to flush immediately (important on mobile).
    pub layout_dirty: bool,
    pub grid_size: f32,
    pub about: bool,
    /// Help > Send Debug Report… modal & Desktop crash notice (src/debug_report.rs).
    pub debug_report: crate::debug_report::DebugReportDialog,
    /// Set by Help / Mobile Menu "Check for Updates" to trigger `Updater::check_now`.
    pub check_updates_requested: bool,
    /// First-run / quick Setup Screen (theme, mobile/desktop layout, perf, haptics).
    pub setup_open: bool,
    pub beta_features: Option<crate::beta_features::Dialog>,
    /// File > Studio Settings (src/studio_settings.rs).
    pub studio_settings: crate::studio_settings::Dialog,
    /// File > Customize Shortcuts (src/shortcuts.rs).
    pub shortcuts: crate::shortcuts::ShortcutBindings,
    /// File > Manage Addons… (src/addons/ui.rs).
    pub manage_addons: crate::addons::ui::ManageAddonsDialog,
    /// File > Customize Theme… (src/addons/theme_customizer.rs).
    pub theme_customizer: crate::addons::theme_customizer::ThemeCustomizerDialog,
    /// Programmable Luau addon runtime host (src/addons/host.rs).
    pub addon_host: crate::addons::host::AddonHost,
    /// View > Command Palette… modal (src/addons/palette.rs).
    pub command_palette: crate::addons::palette::CommandPalette,
    /// Open dockable addon panel IDs last frame (`Window > Addon Panels` checkmarks).
    pub open_addon_panels: HashSet<String>,
    pub insert_popup: Option<InsertPopup>,
    /// Explicit screen position & last rendered rect for the 3D viewport right-click menu.
    pub viewport_menu_pos: Option<egui::Pos2>,
    pub viewport_menu_rect: Option<egui::Rect>,
    pub recent: Vec<PathBuf>,
}

pub fn default_ui_zoom_for_sw_dp(sw_dp: f32) -> f32 {
    if sw_dp > 0.0 && sw_dp < 360.0 {
        0.8
    } else if sw_dp > 0.0 && sw_dp < 420.0 {
        0.85
    } else {
        1.0
    }
}

fn default_ui_zoom() -> f32 {
    #[cfg(target_os = "android")]
    {
        return default_ui_zoom_for_sw_dp(rustudio_core::android_ffi::smallest_screen_width_dp());
    }
    #[cfg(target_os = "ios")]
    {
        if !rustudio_core::ios_ffi::is_ipad() {
            return 0.85;
        }
    }
    1.0
}

impl Default for UiState {
    fn default() -> Self {
        UiState {
            space: Default::default(),
            tab: RibbonTab::Home,
            run_type: RunType::Test,
            server_client_count: 2,
            play_client_open_mode: PlayClientOpenMode::OsWindow,
            play_clients_default_hq: false,
            mobile_clients_menu_open: false,
            play_client_disconnect_req: None,
            play_client_frame_dt: 1.0 / 60.0,
            play_client_popped_focused: None,
            play_client_main_drawn: Vec::new(),
            play_client_main_clicked: None,
            play_server_drawn: false,
            play_server_clicked: false,
            panel_requests: Vec::new(),
            panels_open: HashSet::new(),
            dock_moves: Vec::new(),
            floating_tabs: Vec::new(),
            popped: Vec::new(),
            viewport_group: Vec::new(),
            viewport_hidden: false,
            popped_class: None,
            zoom: default_ui_zoom(),
            desktop_zoom: default_ui_zoom(),
            mobile_zoom: default_ui_zoom(),
            last_mobile_ui_mode: rustudio_core::rustudio_settings::mobile_ui(),
            show_gui: true,
            show_core_gui: true,
            show_core_gui_saved: None,
            show_view_selector: true,
            show_status_bar: true,
            layout_dirty: false,
            grid_size: rustudio_core::mech::GRID_SPACING,
            about: false,
            debug_report: Default::default(),
            check_updates_requested: false,
            setup_open: false,
            beta_features: None,
            studio_settings: Default::default(),
            shortcuts: Default::default(),
            manage_addons: Default::default(),
            theme_customizer: Default::default(),
            addon_host: Default::default(),
            command_palette: Default::default(),
            open_addon_panels: HashSet::new(),
            insert_popup: None,
            viewport_menu_pos: None,
            viewport_menu_rect: None,
            recent: load_recent(),
        }
    }
}

impl UiState {
    /// Keeps `self.zoom` synchronized with the active UI mode's independent
    /// scale (`mobile_zoom` vs `desktop_zoom`). Returns `true` when the UI mode
    /// flipped since the previous frame.
    pub fn sync_zoom_for_mode(&mut self, mobile_ui: bool) -> bool {
        if mobile_ui != self.last_mobile_ui_mode {
            if self.last_mobile_ui_mode {
                self.mobile_zoom = self.zoom.clamp(0.5, 3.0);
            } else {
                self.desktop_zoom = self.zoom.clamp(0.5, 3.0);
            }
            self.last_mobile_ui_mode = mobile_ui;
            self.zoom = if mobile_ui { self.mobile_zoom } else { self.desktop_zoom };
            self.layout_dirty = true;
            return true;
        }
        let slot = if mobile_ui {
            &mut self.mobile_zoom
        } else {
            &mut self.desktop_zoom
        };
        let clamped = self.zoom.clamp(0.5, 3.0);
        if (*slot - clamped).abs() > 1e-4 {
            *slot = clamped;
            self.layout_dirty = true;
        }
        false
    }
}

fn recent_file() -> PathBuf {
    let base = rustudio_core::paths::config();
    base.join("rustudio").join("recent.txt")
}

fn load_recent() -> Vec<PathBuf> {
    std::fs::read_to_string(recent_file())
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .take(10)
        .collect()
}

/// Remembers an opened file or folder for File > Recent (newest first).
/// Test runs (RUSTUDIO_NO_RECENT; the harness sets it) don't.
pub fn remember_recent(ui: &mut UiState, p: &std::path::Path) {
    if std::env::var_os("RUSTUDIO_NO_RECENT").is_some() {
        return;
    }
    let p = p.to_path_buf();
    ui.recent.retain(|r| *r != p);
    ui.recent.insert(0, p);
    ui.recent.truncate(10);
    save_recent(ui);
}

/// Writes File > Recent (the Start Page's Remove from Recent too).
pub fn save_recent(ui: &UiState) {
    if std::env::var_os("RUSTUDIO_NO_RECENT").is_some() {
        return;
    }
    let f = recent_file();
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let text: String = ui.recent.iter().map(|p| format!("{}\n", p.display())).collect();
    let _ = std::fs::write(f, text);
}

/// A menu entry: (label, shortcut, action), a separator, or a submenu.
pub enum M {
    I(&'static str, &'static str, &'static str),
    S,
    Sub(&'static str, &'static [M]),
}
use M::{Sub, I, S};

pub const FILE: &[M] = &[
    I("New", "Ctrl+N", "new"),
    I("Open from File", "Ctrl+O", "open"),
    I("Open from Roblox", "Ctrl+Shift+O", "open_roblox"),
    I("Open Folder…", "", "open_folder"),
    I("Save as Project Folder…", "", "export_project"),
    I("Project Settings…", "", "project_settings"),
    Sub("Recent", &[]),
    S,
    I("Close Place", "Ctrl+F4", "close_place"),
    S,
    I("Import", "Ctrl+M", "import_3d"),
    I("Import Roblox Model", "", "import_model"),
    I("Export as .obj", "", "export_obj"),
    I("Export as glTF", "", "export_gltf"),
    I("Export Model and Assets (.zip)…", "", "export_bundle"),
    S,
    I("Save to File", "", "save"),
    I("Save to File As", "Ctrl+Shift+S", "save_as"),
    I("Save to Roblox", "", "save_roblox"),
    I("Save to Roblox As", "", "save_roblox_as"),
    S,
    I("Publish", "Alt+P", "publish"),
    I("Publish As", "", "publish_as"),
    I("Manage Audience", "", "manage_audience"),
    S,
    I("Experience Settings", "", "experience_settings"),
    I("Avatar Settings", "", "avatar_settings"),
    I("Open Configs", "", "open_configs"),
    S,
    I("Studio Settings", "", "studio_settings"),
    I("Beta Features", "", "beta_features"),
    I("Customize Shortcuts", "", "customize_shortcuts"),
    I("Customize Theme…", "", "customize_theme"),
    I("Manage Addons…", "", "manage_addons"),
    S,
    I("Open Auto Saves", "", "auto_saves"),
    S,
    I("About rustudio", "", "about"),
    I("Restart rustudio", "", "restart"),
    S,
    I("Exit", "", "exit"),
];

pub const EDIT: &[M] = &[
    I("Undo", "Ctrl+Z", "undo"),
    I("Redo", "Ctrl+Y", "redo"),
    S,
    I("Cut", "Ctrl+X", "cut"),
    I("Copy", "Ctrl+C", "copy"),
    I("Paste", "Ctrl+V", "paste"),
    I("Paste Into", "Ctrl+Shift+V", "paste_into"),
    I("Paste at Original Location", "", "paste_original"),
    I("Paste into at Original Location", "", "paste_into_original"),
    I("Duplicate", "Ctrl+D", "duplicate"),
    I("Delete", "Del", "delete"),
    S,
    Sub("Group", &[I("Group as Model", "Ctrl+G", "group"), I("Group as Folder", "Ctrl+Alt+G", "group_folder")]),
    I("Ungroup", "Ctrl+U", "ungroup"),
    Sub("Lock", &[I("Lock Tool", "Alt+L", "lock_tool"), I("Lock Selection", "", "lock")]),
    I("Unlock All", "", "unlock_all"),
    Sub("Anchor", &[I("Anchor Selection", "Alt+A", "anchor"), I("Anchor Tool", "", "anchor_tool")]),
    I("Select All", "Ctrl+A", "select_all"),
    S,
    I("Convert to Package", "", "convert_package"),
    I("Get Latest Package", "", "latest_package"),
    S,
    I("Save as Default Instance", "", "default_instance"),
    S,
    I("Format Document", "", "format_document"),
    I("Format Selection", "Alt+Shift+F", "format_selection"),
    I("Indent", "Ctrl+]", "indent"),
    I("Unindent", "Ctrl+[", "unindent"),
];

pub const VIEW: &[M] = &[
    I("Desktop Layout…", "", "desktop_layout"),
    I("Collapse Ribbon", "", "collapse_ribbon"),
    S,
    I("Zoom In", "Ctrl+=", "zoom_in"),
    I("Zoom Out", "Ctrl+-", "zoom_out"),
    I("Reset Zoom", "Ctrl+0", "zoom_reset"),
    I("Viewport Fullscreen", "F11", "full_screen"),
    I("Mobile UI", "", "mobile_ui"),
    I("Virtual Keyboard", "", "virtual_keyboard"),
    Sub("Movement Gizmos", &[
        I("Show Movement Gizmos", "", "fly_pad"),
        I("Customize Movement Gizmos…", "", "customize_fly_pad"),
    ]),
    S,
    I("Show Status Bar", "", "show_status_bar"),
    I("Show View Selector", "", "view_selector"),
    I("Show Wind Direction", "", "wind_direction"),
    Sub("Show Grid", &[
        I("Show Grid", "Alt+G", "show_grid"),
        I("2 Studs", "", "grid_2"),
        I("4 Studs", "", "grid_4"),
        I("16 Studs", "", "grid_16"),
    ]),
    I("Show Grid Material", "", "grid_material"),
    I("Show Wireframe Rendering", "", "wireframe"),
    I("Show UI", "", "show_ui"),
    I("Show Core UI", "", "show_core_ui"),
    S,
    I("Show Welds", "Alt+W", "show_welds"),
    I("Show Constraint Details", "Alt+D", "constraint_details"),
    I("Draw On Top", "", "draw_constraints_on_top"),
    I("Show Light Guides", "", "show_light_guides"),
    I("Show Part Comments", "", "show_part_comments"),
    I("Toggle Comment Cursor", "C", "toggle_comment_cursor"),
    S,
    I("Expand Script Folds", "Ctrl+E", "expand_folds"),
    I("Collapse Script Folds", "Ctrl+Shift+E", "collapse_folds"),
    I("Toggle Comment", "Ctrl+/", "toggle_comment"),
    S,
    I("Screenshot", "", "screenshot"),
    I("MicroProfiler", "Ctrl+F6", "microprofiler"),
    I("Command Palette…", "F1", "command_palette"),
    S,
    I("Mute", "", "mute"),
];

pub const PLUGINS: &[M] = &[
    I("Manage Plugins", "", "manage_plugins"),
    #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
    I("Import Local Plugin…", "", "plugins_folder"),
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    I("Plugins Folder", "", "plugins_folder"),
    S,
    I("Save as Local Plugin", "", "save_local_plugin"),
    I("Publish as Plugin", "", "publish_plugin"),
];

pub const TEST: &[M] = &[
    Sub("Start Test Session", &[
        I("Test", "F5", "test"),
        I("Test Here", "", "test_here"),
        I("Run", "F8", "run"),
        I("Server and Clients", "F7", "server_clients"),
        I("Team Test", "", "team_test"),
    ]),
    S,
    I("Device Simulator", "", "device_simulator"),
    I("Controller Emulator", "", "controller_emulator"),
    I("Player Emulator", "", "player_emulator"),
    I("Event Emulator", "", "event_emulator"),
    I("Force Visualization", "", "force_visualization"),
    S,
    Sub("Debug Error", &[
        I("Never", "", "break_never"),
        I("On Unhandled Exceptions", "", "break_unhandled"),
        I("On All Exceptions", "", "break_all"),
    ]),
    I("Reload Script", "Ctrl+R", "reload_script"),
    S,
    I("Toggle Client/Server View", "", "toggle_client_server"),
    I("Show Client Viewport", "", "client_viewport"),
    I("Show / Hide Server Viewport", "", "server_viewport"),
    I("Add Clients", "", "add_clients"),
    S,
    I("Pause", "", "pause"),
    I("Pause Client/Server", "", "pause_side"),
    S,
    I("Stop", "Shift+F5", "stop"),
    I("End Session", "", "end_session"),
    I("Exit Client", "", "exit_client"),
];

pub const WINDOW: &[M] = &[
    I("AI Assistant", "Ctrl+J", "panel_assistant"),
    I("Toolbox", "", "toolbox"),
    I("File Sync", "", "file_sync"),
    I("Properties", "", "panel_properties"),
    I("Explorer", "Alt+X", "panel_explorer"),
    I("Output", "", "panel_output"),
    I("Activity History", "", "activity_history"),
    I("Asset Manager", "", "asset_manager"),
    I("Insert Object", "", "insert_object"),
    S,
    Sub("3D", &[
        I("Align", "", "align"),
        I("Collision Groups", "", "collision_groups"),
        I("Material", "", "material_manager"),
        I("Material Generator", "", "material_generator"),
        I("Terrain", "", "terrain_editor"),
    ]),
    Sub("Avatar", &[I("Clip Editor+", "", "bee_animate"), I("Legacy Clip Editor", "", "clip_editor"), I("Accessory", "", "accessory_editor"), I("Setup", "", "avatar_setup")]),
    Sub("Audio", &[I("View Sounds", "", "audio_discovery")]),
    Sub("UI & 2D", &[
        I("Style Editor", "", "style_editor"),
        I("9-Slice Editor", "", "nine_slice_editor"),
        I("Path2D Editor", "", "path_editor"),
        I("Texture Viewer", "", "texture_viewer"),
    ]),
    Sub("Collaboration", &[I("Live Collaborators", "", "live_collaborators"), I("Invite Collaborators", "", "invite_collaborators")]),
    Sub("Debug", &[I("Breakpoints", "", "breakpoints"), I("Call Stack", "", "call_stack"), I("Watch", "", "watch")]),
    Sub("Localization", &[I("Localization Tools", "", "localization_tools")]),
    Sub("Performance Summary", &[
        I("Performance Diagnostics", "", "perf_diagnostics"),
        I("MicroProfiler", "Ctrl+F6", "microprofiler"),
        I("Network Summary", "Ctrl+Shift+F3", "net_summary"),
        I("Performance Summary", "Ctrl+Shift+F5", "perf_summary"),
        I("Physics", "Ctrl+Shift+F4", "physics_stats"),
        I("Render", "Ctrl+Shift+F2", "render_stats"),
        I("Stats", "Ctrl+Shift+F1", "stats"),
        I("Scene Analysis", "", "scene_analysis"),
    ]),
    Sub("Script", &[
        I("Bytecode", "", "panel_bytecode"),
        I("Command Bar", "", "command_bar"),
        I("Drafts", "", "drafts"),
        I("Find in Place", "", "find_in_place"),
        I("Object Browser", "", "object_browser"),
        I("Analysis", "", "script_analysis"),
        I("Script Activity", "", "script_activity"),
        I("Run Script", "", "run_script"),
        I("Tag Editor", "", "tag_editor"),
        I("Task Scheduler", "", "task_scheduler"),
    ]),
    S,
    I("Dock All Windows", "", "dock_all"),
    I("Reset Layout", "", "reset_layout"),
];

pub const HELP: &[M] = &[
    I("Documentation", "", "documentation"),
    I("Tutorials", "", "tutorials"),
    I("Developer Forum", "", "developer_forum"),
    S,
    I("Start Studio Tour", "", "studio_tour"),
    S,
    I("Send Debug Report…", "", "debug_report"),
    I("Check for Updates", "", "check_updates"),
    I("Setup Wizard…", "", "setup_screen"),
    I("Debug Logging", "", "debug_logging"),
    I("Open Logs Folder", "", "logs_folder"),
];

pub const MENUS: &[(&str, &[M])] = &[
    ("File", FILE),
    ("Edit", EDIT),
    ("View", VIEW),
    ("Plugins", PLUGINS),
    ("Test", TEST),
    ("Window", WINDOW),
    ("Help", HELP),
];

/// A shortcut as this system writes it. The tables use Studio's Windows
/// names, and "Ctrl" is the command key (egui's COMMAND): on macOS
/// "Ctrl+Shift+S" shows as "⇧⌘S" and "Alt+P" as "Option+P", in Apple modifier
/// order, like Studio for Mac; elsewhere unchanged.
pub fn shortcut_label(s: &str) -> std::borrow::Cow<'_, str> {
    if !cfg!(target_os = "macos") || s.is_empty() {
        return s.into();
    }
    mac_shortcut_label(s).into()
}

fn mac_shortcut_label(s: &str) -> String {
    let parts: Vec<&str> = s.split('+').collect();
    let (key, mods) = (parts[parts.len() - 1], &parts[..parts.len() - 1]);
    let mut out = String::new();
    for (name, sym) in [("Alt", "Option+"), ("Shift", "⇧"), ("Ctrl", "⌘")] {
        if mods.contains(&name) {
            out.push_str(sym);
        }
    }
    out.push_str(match key {
        "Del" => "Delete",
        k => k,
    });
    out
}

/// Shortcut text ("Ctrl+Shift+V", "Alt+P", "F5", "Del") → egui shortcut.
pub fn parse_shortcut(s: &str) -> Option<KeyboardShortcut> {
    crate::shortcuts::parse_shortcut(s)
}

/// Every (shortcut, action) in the menus, most modifiers first (so
/// Ctrl+Shift+V is taken before Ctrl+V). The menus are a static table, so
/// this is worked out once (it was parsed every frame).
pub fn menu_shortcuts() -> &'static [(KeyboardShortcut, &'static str)] {
    static ALL: std::sync::OnceLock<Vec<(KeyboardShortcut, &'static str)>> = std::sync::OnceLock::new();
    ALL.get_or_init(build_menu_shortcuts)
}

fn build_menu_shortcuts() -> Vec<(KeyboardShortcut, &'static str)> {
    fn walk(items: &'static [M], out: &mut Vec<(KeyboardShortcut, &'static str)>) {
        for m in items {
            match m {
                I(_, sc, a) => {
                    if let Some(k) = parse_shortcut(sc) {
                        out.push((k, a));
                    }
                }
                Sub(_, items) => walk(items, out),
                S => {}
            }
        }
    }
    let mut out = Vec::new();
    for (_, items) in MENUS {
        walk(items, &mut out);
    }
    // An action listed in two menus (MicroProfiler: View and Window) binds once.
    let mut seen = Vec::new();
    out.retain(|(k, a)| {
        let dup = seen.contains(&(*k, *a));
        seen.push((*k, *a));
        !dup
    });
    out.sort_by_key(|(k, _)| {
        std::cmp::Reverse(k.modifiers.command as u8 + k.modifiers.shift as u8 + k.modifiers.alt as u8)
    });
    out
}

pub fn menu_rect_key(title: &str) -> &'static str {
    match title {
        "File" => "menu.File",
        "Edit" => "menu.Edit",
        "View" => "menu.View",
        "Plugins" => "menu.Plugins",
        "Test" => "menu.Test",
        "Window" => "menu.Window",
        _ => "menu.Help",
    }
}

pub fn tab_rect_key(t: RibbonTab) -> &'static str {
    match t {
        RibbonTab::Home => "tab.Home",
        RibbonTab::Model => "tab.Model",
        RibbonTab::Avatar => "tab.Avatar",
        RibbonTab::Ui => "tab.UI",
        RibbonTab::Script => "tab.Script",
        RibbonTab::Plugins => "tab.Plugins",
    }
}

pub fn run_type_key(t: RunType) -> &'static str {
    match t {
        RunType::Test => "runtype.Test",
        RunType::TestHere => "runtype.TestHere",
        RunType::Run => "runtype.Run",
        RunType::ServerClients => "runtype.ServerClients",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_shortcut_labels() {
        assert_eq!(mac_shortcut_label("Ctrl+Shift+S"), "⇧⌘S");
        assert_eq!(mac_shortcut_label("Ctrl+Alt+F6"), "Option+⌘F6");
        assert_eq!(mac_shortcut_label("Alt+P"), "Option+P");
        assert_eq!(mac_shortcut_label("F5"), "F5");
        assert_eq!(mac_shortcut_label("Del"), "Delete");
    }

    /// Every menu shortcut parses.
    #[test]
    fn shortcuts_parse() {
        fn walk(items: &[M], bad: &mut Vec<String>) {
            for m in items {
                match m {
                    I(l, sc, _) if !sc.is_empty() && parse_shortcut(sc).is_none() => bad.push(format!("{l}: {sc}")),
                    Sub(_, s) => walk(s, bad),
                    _ => {}
                }
            }
        }
        let mut bad = Vec::new();
        for (_, items) in MENUS {
            walk(items, &mut bad);
        }
        assert!(bad.is_empty(), "unparsed shortcuts: {bad:?}");
    }

    #[test]
    fn compact_phone_default_ui_zoom() {
        assert_eq!(default_ui_zoom_for_sw_dp(0.0), 1.0);
        assert_eq!(default_ui_zoom_for_sw_dp(320.0), 0.8);
        assert_eq!(default_ui_zoom_for_sw_dp(360.0), 0.85);
        assert_eq!(default_ui_zoom_for_sw_dp(412.0), 0.85);
        assert_eq!(default_ui_zoom_for_sw_dp(420.0), 1.0);
        assert_eq!(default_ui_zoom_for_sw_dp(600.0), 1.0);
    }

    #[test]
    fn mobile_and_desktop_zoom_are_independent() {
        let mut ui = UiState {
            zoom: 0.80,
            desktop_zoom: 0.80,
            mobile_zoom: 1.08,
            last_mobile_ui_mode: false,
            ..UiState::default()
        };
        // Adjust desktop zoom without affecting mobile zoom.
        ui.zoom = 0.72;
        assert!(!ui.sync_zoom_for_mode(false));
        assert!((ui.desktop_zoom - 0.72).abs() < 1e-5);
        assert!((ui.mobile_zoom - 1.08).abs() < 1e-5);

        // Switch to Mobile UI: loads mobile_zoom and keeps desktop_zoom intact.
        assert!(ui.sync_zoom_for_mode(true));
        assert!((ui.zoom - 1.08).abs() < 1e-5);
        assert!((ui.desktop_zoom - 0.72).abs() < 1e-5);

        // Adjust mobile zoom and switch back to Desktop UI.
        ui.zoom = 1.16;
        assert!(!ui.sync_zoom_for_mode(true));
        assert!((ui.mobile_zoom - 1.16).abs() < 1e-5);
        assert!(ui.sync_zoom_for_mode(false));
        assert!((ui.zoom - 0.72).abs() < 1e-5);
        assert!((ui.mobile_zoom - 1.16).abs() < 1e-5);
    }
}
