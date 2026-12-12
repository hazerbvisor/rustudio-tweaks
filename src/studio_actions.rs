//! What each Studio menu and ribbon item does in rustudio, and whether it
//! is available (src/studio_ui.rs lists them). Anything rustudio can't do
//! yet is disabled rather than faked.


use egui::{Rect, RichText, Sense, Vec2};
use rbx_dom_weak::types::{Ref, Variant};

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

use crate::app::{Editor, PendingAction, Tab, Tool};
use rustudio_render::render::MeshKind;
use crate::studio_ui::{menu_rect_key, RunType, MENUS, M};
use rustudio_engine::theme;

/// Studio's File menu is 233 px wide (checks/ui/studio/menu-File.png);
/// the account menu uses this width.
pub const MENU_W: f32 = 228.0;

/// One menu item as Studio draws it: a check column, the label, and the
/// shortcut left-aligned in a column after the menu's longest label.
pub fn menu_item(ui: &mut egui::Ui, label: &str, shortcut: &str, enabled: bool, checked: Option<bool>) -> egui::Response {
    menu_item_at(ui, label, shortcut, enabled, checked, MENU_W - 70.0, MENU_W)
}

pub(crate) fn menu_item_at(ui: &mut egui::Ui, label: &str, shortcut: &str, enabled: bool, checked: Option<bool>, col: f32, w: f32) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 22.0), sense);
    let p = ui.painter();
    if enabled && resp.hovered() {
        p.rect_filled(r, 2.0, theme::hover_bg());
    }
    let c = if enabled { theme::text() } else { theme::text_dim() };
    if checked == Some(true) {
        let cr = Rect::from_center_size(egui::pos2(r.min.x + 11.0, r.center().y), Vec2::splat(14.0));
        rustudio_engine::ti::paint(p, cr, "check", c);
    }
    let font = egui::FontId::proportional(13.0);
    p.text(egui::pos2(r.min.x + 24.0, r.center().y), egui::Align2::LEFT_CENTER, label, font.clone(), c);
    if !shortcut.is_empty() {
        let shortcut = crate::studio_ui::shortcut_label(shortcut);
        p.text(egui::pos2(r.min.x + col, r.center().y), egui::Align2::LEFT_CENTER, shortcut, font, c);
    }
    resp
}

/// A menu's shortcut column and width, from its longest label and effective shortcut.
fn menu_metrics(
    ui: &egui::Ui,
    items: &[M],
    shortcuts: &mut crate::shortcuts::ShortcutBindings,
) -> (f32, f32) {
    let font = egui::FontId::proportional(13.0);
    let width = |t: &str| ui.fonts_mut(|f| f.layout_no_wrap(t.to_string(), font.clone(), theme::text()).size().x);
    let (mut label, mut sc) = (0.0f32, 0.0f32);
    for m in items {
        match m {
            M::I(l, k, a) => {
                label = label.max(width(l));
                let eff = shortcuts.menu_display_shortcut(a, k);
                sc = sc.max(width(&crate::studio_ui::shortcut_label(&eff)));
            }
            M::Sub(l, _) => label = label.max(width(l) + 16.0),
            M::S => {}
        }
    }
    let col = 24.0 + label + 28.0;
    (col, (col + sc + 16.0).max(150.0))
}

/// A submenu title, indented like the items beside it (their check column).
pub(crate) fn sub_label(label: &str) -> egui::RichText {
    RichText::new(format!("\u{2007}\u{2007}\u{2007}{label}")).size(13.0)
}

impl Editor {
    /// The two instances a Model > Constraint action joins: the first two
    /// selected Attachments (or Bones) when there are two, else the first
    /// two selected parts. Studio's ConstraintTool needs two; rustudio
    /// inserts at once instead of picking them in the view.
    pub fn constraint_targets(&self) -> Option<(Ref, Ref)> {
        let mut attachments = self.game.doc.selection.iter().copied().filter(|r| {
            self.game
                .doc
                .class_of(*r)
                .is_some_and(|c| rustudio_core::doc::is_a(&c, "Attachment"))
        });
        if let (Some(a), Some(b)) = (attachments.next(), attachments.next()) {
            return Some((a, b));
        }
        let parts = self.selected_parts();
        (parts.len() >= 2).then(|| (parts[0], parts[1]))
    }

    /// Single target for 1-attachment constraints (`VectorForce`, `Torque`,
    /// `AngularVelocity`, `LinearVelocity`): first selected Attachment/Bone,
    /// else first selected BasePart.
    pub fn constraint_single_target(&self) -> Option<Ref> {
        if let Some(att) = self.game.doc.selection.iter().copied().find(|r| {
            self.game
                .doc
                .class_of(*r)
                .is_some_and(|c| rustudio_core::doc::is_a(&c, "Attachment"))
        }) {
            return Some(att);
        }
        self.selected_parts().first().copied()
    }

    /// (enabled, checked) of a menu / ribbon action.
    pub fn action_state(&self, a: &str) -> (bool, Option<bool>) {
        let sel = !self.game.doc.selection.is_empty();
        let playing = self.game.play.is_some();
        let edit = !playing;
        let open = |n: &str| Some(self.ui.panels_open.contains(n));
        match a {
            "new" | "open" | "open_roblox" | "open_folder" | "close_place" => (edit, None),
            "import_model" => (true, None),
            "export_obj" | "export_gltf" | "export_bundle" => (edit && sel, None),
            "import_3d" => {
                if self.builtin_tools.plugins_enabled {
                    let (on, chk) = self.builtin_button_state("AssetImporter", Some("Mesh Importer"), Some("Import"));
                    if on { (true, chk) } else { (edit, None) }
                } else {
                    (edit, None)
                }
            }
            "save" | "save_as" => (edit, None),
            "save_roblox" | "save_roblox_as" | "publish" | "publish_as" => {
                (edit && self.game.doc.kind == rustudio_core::doc::DocKind::Place, None)
            }
            "export_project" => (edit, None),
            "project_settings" => (edit && (self.project.is_some() || self.file_sync.is_attached()), None),
            "experience_settings" | "account" | "add_account" => (true, None),
            a if a.starts_with("experience_settings:") => (true, None),
            "live_collaborators" | "invite_collaborators" => (true,None),
            "avatar_settings" => (true, Some(self.avatar_settings_open || self.ui.panels_open.contains("Avatar Settings"))),
            "terrain_editor" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::TerrainEditor) {
                    self.promoted_button_state("TerrainEditor")
                } else if self.native_tool_loaded(crate::plugin_host::builtin_suite::TERRAIN_EDITOR_ID) {
                    (true, open("Terrain Editor"))
                } else {
                    (false, Some(false))
                }
            }
            "toolbox" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Toolbox) {
                    self.promoted_button_state("Toolbox")
                } else if self.native_tool_loaded(crate::plugin_host::builtin_suite::TOOLBOX_ID) {
                    (true, open("Toolbox"))
                } else {
                    (false, Some(false))
                }
            }
            "asset_manager" => {
                if self.native_tool_loaded(crate::plugin_host::builtin_suite::ASSET_MANAGER_ID) {
                    (true, open("Asset Manager"))
                } else {
                    (false, Some(false))
                }
            }
            // Test > Device Simulator: greyed (with its check) during Play,
            // as Studio; the device can still be switched or turned.
            "device_simulator" => (edit, Some(self.device_sim.shown)),
            "device_rotate" => (self.device_sim.shown && self.device_sim.current().is_some_and(|d| d.rotates()), None),
            "device_back" => (playing && self.device_sim.current().is_some_and(|d| d.platform == rustudio_core::devices::Platform::Android), None),
            "device_controller" => (self.device_sim.shown || self.device_sim.controller, Some(self.device_sim.controller)),
            // Test > Controller Emulator: the same switch as the bar's button.
            "controller_emulator" => (true, Some(self.device_sim.controller)),
            a if a.starts_with("device:") || a.starts_with("device_form:") => (self.device_sim.shown || edit, None),
            a if a.starts_with("device_") => (self.device_sim.shown, None),
            "microprofiler" => (true, open("MicroProfiler")),
            a if a.starts_with("toolbox:") => (
                self.native_tool_loaded(crate::plugin_host::builtin_suite::TOOLBOX_ID),
                None,
            ),
            "character" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::RigBuilder) {
                    self.promoted_button_state("RigGenerator")
                } else if self.native_tool_loaded(crate::plugin_host::builtin_suite::RIG_BUILDER_ID) {
                    (true, Some(self.chars.open))
                } else {
                    (false, Some(false))
                }
            }
            a if a.starts_with("character:") => (
                self.native_tool_loaded(crate::plugin_host::builtin_suite::RIG_BUILDER_ID),
                None,
            ),
            "about" | "exit" | "beta_features" | "studio_settings" | "debug_report" | "check_updates" | "setup_screen" => (true, None),
            "debug_logging" => (true, Some(crate::debug_report::is_debug_logging_enabled())),
            "logs_folder" => (!cfg!(target_arch = "wasm32"), None),
            "auto_saves" => (!cfg!(target_arch = "wasm32"), Some(self.autosave.browser_open)),
            "customize_shortcuts" => (true, Some(self.plugin_bar.shortcuts.open)),
            "customize_theme" => (true, Some(self.ui.theme_customizer.open)),
            "manage_addons" => (true, Some(self.ui.manage_addons.open)),
            "command_palette" => (true, Some(self.ui.command_palette.open)),
            a if a.starts_with("addon_panel:") || a.starts_with("addon_cmd:") => (true, None),
            a if a.starts_with("ui_theme:") => (true, None),
            a if a.starts_with("studio_settings:") || a.starts_with("studio_settings_fill:") || a.starts_with("ribbon_tab:") => (true, None),
            "undo" => (
                if self.has_active_edit_script() {
                    true
                } else if self.anim_editor_active() {
                    self.anim_editor_history_state().0
                } else {
                    self.game.doc.can_undo().is_some()
                },
                None,
            ),
            "redo" => (
                if self.has_active_edit_script() {
                    true
                } else if self.anim_editor_active() {
                    self.anim_editor_history_state().1
                } else {
                    self.game.doc.can_redo().is_some()
                },
                None,
            ),
            "cut" | "copy" => (sel || self.has_active_edit_script(), None),
            "duplicate" | "delete" => (sel, None),
            "paste" => (
                self.has_paste_data()
                    || (self.has_active_edit_script()
                        && crate::script_editor::can_paste_text_clipboard()),
                None,
            ),
            "paste_original" => (self.has_paste_data(), None),
            "paste_into" | "paste_into_original" => (self.has_paste_data() && sel, None),
            "group" | "group_folder" => (sel, None),
            "ungroup" => (
                self.game
                    .doc
                    .selection
                    .iter()
                    .any(|r| matches!(self.game.doc.class_of(*r).as_deref(), Some("Model" | "Folder"))),
                None,
            ),
            "union" | "intersect" => {
                use rustudio_engine::runtime::domains::geometry::ops;
                let s = &self.game.doc.selection;
                (edit && s.len() >= 2 && s.iter().all(|&r| ops::is_csg_part(&self.game.doc, r)), None)
            }
            "negate" => {
                use rustudio_engine::runtime::domains::geometry::ops;
                let s = &self.game.doc.selection;
                (edit && !s.is_empty() && s.iter().all(|&r| ops::is_csg_part(&self.game.doc, r)), None)
            }
            "separate" => {
                use rustudio_engine::runtime::domains::geometry::ops;
                let s = &self.game.doc.selection;
                (edit && !s.is_empty() && s.iter().all(|&r| ops::is_part_operation(&self.game.doc, r)), None)
            }
            "lock" | "anchor" => {
                let any = !self.selected_parts_shared().is_empty();
                let prop = if a == "lock" { "Locked" } else { "Anchored" };
                (any, Some(any && self.selected_parts_all(prop)))
            }
            "lock_tool" => (edit, Some(self.tool == Tool::Lock)),
            "unlock_all" | "select_all" => (true, None),
            "desktop_layout" => (true, None),
            "collapse_ribbon" => (true, Some(self.ui.space.collapsed())),
            "zoom_in" | "zoom_out" | "zoom_reset" => (true, None),
            "full_screen" => if crate::viewport_fullscreen::supported() {
                (!self.start.visible, Some(self.viewport_fullscreen.active()))
            } else {
                (true, Some(self.game.fullscreen))
            },
            "view_selector" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::ViewSelector) {
                    self.promoted_button_state("ViewSelector")
                } else if self.native_tool_loaded(crate::plugin_host::builtin_suite::VIEW_SELECTOR_ID) {
                    (true, Some(self.ui.show_view_selector))
                } else {
                    (false, Some(false))
                }
            }
            "wind_direction" => self.capability_state("wind_direction"),
            "player_emulator" => self.capability_state("player_emulator"),
            "event_emulator" => self.capability_state("event_emulator"),
            "force_visualization" => self.capability_state("force_visualization"),
            "align" => self.capability_state("align"),
            "collision_groups" => self.capability_state("collision_groups"),
            "material_manager" => self.capability_state("material_manager"),
            "clip_editor" => self.capability_state("clip_editor"),
            "bee_animate" => self.capability_state("bee_animate"),
            "avatar_setup" => {
                if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("AvatarCompatibilityPreviewer", Some("AvatarPreviewer"), Some("previewAvatar"))
                } else {
                    (false, None)
                }
            }
            "style_editor" => self.capability_state("style_editor"),
            "nine_slice_editor" => self.capability_state("nine_slice_editor"),
            "path_editor" => self.capability_state("path_editor"),
            "texture_viewer" => self.capability_state("texture_viewer"),
            "localization_tools" => self.capability_state("localization_tools"),
            "drafts" => (true, Some(self.ui.panels_open.contains("Drafts"))),
            "tag_editor" => self.capability_state("tag_editor"),
            "audio_discovery" => self.capability_state("audio_discovery"),
            "find_in_place" => self.capability_state("find_in_place"),
            "object_browser" => self.capability_state("object_browser"),
            "pivot" => self.capability_state("pivot"),
            "pivot_reset" => self.capability_state("pivot_reset"),
            "constraint" => {
                if self.has_roblox_constraint_tool() {
                    let any = crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
                        .iter()
                        .flatten()
                        .any(|(tb, _)| self.builtin_button_state("ConstraintTool", Some(tb), Some("Place")).0);
                    let active = crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
                        .iter()
                        .flatten()
                        .any(|(tb, _)| self.builtin_button_state("ConstraintTool", Some(tb), Some("Place")).1 == Some(true));
                    (any, Some(active))
                } else {
                    // The menu opens in edit; each item joins two parts /
                    // attachments, else lands in the selection or Workspace.
                    (edit, None)
                }
            }
            "constraint_menu" => (edit, None),
            a if a.starts_with("constraint:") => {
                let tb = &a["constraint:".len()..];
                if self.builtin_tools.plugins_enabled
                    && self
                        .builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))
                        .is_some()
                {
                    self.builtin_button_state("ConstraintTool", Some(tb), Some("Place"))
                } else {
                    // Two parts / attachments join; otherwise the class goes
                    // into the selection, else Workspace, so it is always on.
                    (edit, None)
                }
            }
            "show_grid" => (true, Some(self.show_grid)),
            "wireframe" => (true, Some(self.show_wireframe)),
            "mobile_ui" => (true, Some(rustudio_core::rustudio_settings::mobile_ui())),
            "virtual_keyboard" => (true, Some(self.mobile_ui.virtual_keyboard.enabled)),
            "fly_pad" => (true, Some(rustudio_core::rustudio_settings::desktop_fly_pad())),
            "customize_fly_pad" => (!rustudio_core::rustudio_settings::mobile_ui(), Some(self.mobile_ui.desktop_fly_customize)),
            "show_status_bar" => (true, Some(self.ui.show_status_bar)),
            "show_welds" => (true, Some(self.show_welds)),
            "constraint_details" => (true, Some(self.show_constraint_details)),
            "draw_constraints_on_top" => (true, Some(self.draw_constraints_on_top)),
            "show_light_guides" => (true, Some(crate::studio_settings::flag("Studio", "Show Light Guides", true))),
            "show_part_comments" => (true, Some(self.part_comments.visible)),
            "toggle_comment_cursor" => (true, Some(self.part_comments.cursor_mode)),
            "align_dragged" => (true, Some(self.align_dragged)),
            "dragger_menu" | "dragger_physical" | "dragger_geometric" => (true, None),
            "grid_2" => (self.show_grid, Some(self.ui.grid_size == 2.0)),
            "grid_4" => (self.show_grid, Some(self.ui.grid_size == 4.0)),
            "grid_16" => (self.show_grid, Some(self.ui.grid_size == 16.0)),
            "show_ui" => (true, Some(self.starter_gui_shown())),
            "show_core_ui" => (true, Some(self.ui.show_core_gui)),
            "screenshot" => (true, None),
            "mute" => (true, Some(rustudio_engine::audio::muted())),
            "audio_preview" => {
                let target = (self.game.doc.selection.len() == 1)
                    .then(|| self.game.doc.selection[0])
                    .filter(|r| matches!(self.game.doc.class_of(*r).as_deref(), Some("Sound" | "AudioPlayer")));
                match target {
                    Some(r) => (true, Some(self.game.edit_audio.preview_state(r).0)),
                    None => (false, None),
                }
            }
            "test" | "test_here" | "run" | "server_clients" => (!playing, None),
            "break_never" => (false, Some(true)),
            "toggle_client_server" => (
                self.game.play.as_ref().is_some_and(|p| p.mode == rustudio_engine::runtime::RunMode::Play),
                None,
            ),
            "add_clients" => (
                self.game
                    .play
                    .as_ref()
                    .is_some_and(|p| p.multi_client && p.client_count < 8),
                None,
            ),
            "client_viewport" => (
                self.game
                    .play
                    .as_ref()
                    .is_some_and(|p| p.multi_client && p.client_count > 0),
                None,
            ),
            "server_viewport" => (
                self.game.play.as_ref().is_some_and(|p| p.multi_client),
                None,
            ),
            "exit_client" => (
                self.game
                    .play
                    .as_ref()
                    .is_some_and(|p| p.multi_client && p.client_count > 0),
                None,
            ),
            "stop" | "end_session" => (playing, None),
            "panel_properties" => (true, open("Properties")),
            "panel_explorer" => (true, open("Explorer")),
            "panel_output" => (true, open("Output")),
            "panel_bytecode" => (true, open("Bytecode")),
            a if a.starts_with("open_script:") || a.starts_with("bytecode_mode:") => (true, None),
            "panel_assistant" => (true, open("AI Assistant")),
            "insert_object" => (true, None),
            "reset_layout" => (true, None),
            "dock_all" => (!self.ui.popped.is_empty(), None),
            "documentation" | "tutorials" | "developer_forum" => (true, None),
            "manage_plugins" => (true, Some(self.plugin_store.ui.open)),
            a if a.starts_with("manage_plugins:") => (true, None),
            "plugins_folder" => (true, None),
            "save_local_plugin" | "publish_plugin" => (edit && sel, None),
            "command_bar" => self.capability_state("command_bar"),
            // Ribbon-only actions.
            "transform" => (true, None),
            "tool_select" | "tool_move" | "tool_scale" | "tool_rotate" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers) {
                    let stem = match a {
                        "tool_select" => "SelectDragger",
                        "tool_move" => "MoveDragger",
                        "tool_scale" => "ScaleDragger",
                        _ => "RotateDragger",
                    };
                    self.promoted_button_state(stem)
                } else {
                    (self.native_tool_loaded(crate::plugin_host::builtin_suite::DRAGGERS_ID), None)
                }
            }
            "part" | "part_block" | "part_sphere" | "part_wedge" | "part_corner" | "part_cylinder" => (true, None),
            "gui" | "script" => (true, None),
            "effect" | "color" => (self.has_selected_parts(), None),
            "material" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::MaterialPicker) {
                    self.promoted_button_state("MaterialPicker")
                } else {
                    (
                        self.native_tool_loaded(crate::plugin_host::builtin_suite::MATERIAL_PICKER_ID)
                            && self.has_selected_parts(),
                        None,
                    )
                }
            }
            "attachment" => {
                if self.builtin_tools.plugins_enabled
                    && self.builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place")).is_some()
                {
                    self.builtin_button_state("ConstraintTool", Some("Attachment"), Some("Place"))
                } else {
                    (self.has_selected_parts(), None)
                }
            }
            "weld" => {
                if self.builtin_tools.plugins_enabled
                    && self.builtin_plugin_button("ConstraintTool", Some("WeldConstraint"), Some("Place")).is_some()
                {
                    self.builtin_button_state("ConstraintTool", Some("WeldConstraint"), Some("Place"))
                } else {
                    // Matches Roblox Studio's ConstraintTool.rbxm: always enabled in Edit.
                    (edit, Some(self.weld_place.is_some()))
                }
            }
            "ui_frame" | "ui_label" | "ui_input" | "ui_appearance" | "ui_layout" | "ui_constraint" => {
                (self.gui_target().is_some(), None)
            }
            _ => (false, None),
        }
    }

    pub fn all_parts(&self, prop: &str) -> bool {
        self.parts_have(&self.selected_parts(), prop)
    }

    fn parts_have(&self, parts: &[Ref], prop: &str) -> bool {
        parts.iter()
            .all(|r| matches!(self.game.doc.prop(*r, prop), Some(Variant::Bool(true))))
    }

    /// Where a UI-tab insert goes: the first selected `GuiBase2d`
    /// (`LayerCollector` or `GuiObject`), else — when nothing is selected —
    /// `StarterGui`'s first `ScreenGui` child (Studio's
    /// `InsertObjectUtils::setGuiObjectParent`).
    pub fn gui_target(&self) -> Option<Ref> {
        if self.game.doc.selection.is_empty() {
            let root = self.game.doc.dom.root_ref();
            let sg = self.game.doc.find_child(root, "StarterGui")?;
            return self
                .game
                .doc
                .dom
                .get_by_ref(sg)?
                .children()
                .iter()
                .copied()
                .find(|r| self.game.doc.class_of(*r).as_deref() == Some("ScreenGui"));
        }
        self.game.doc.selection.iter().copied().find(|r| {
            self.game
                .doc
                .class_of(*r)
                .is_some_and(|c| rustudio_core::doc::is_a(&c, "GuiBase2d"))
        })
    }

    /// Inserts go into the first selected object, else Workspace (Studio).
    pub fn insert_parent(&self) -> Ref {
        self.game.doc.selection.first().copied().unwrap_or(self.game.doc.default_parent())
    }

    fn service(&self, name: &str) -> Ref {
        let root = self.game.doc.dom.root_ref();
        self.game.doc.find_child(root, name).unwrap_or(self.game.doc.default_parent())
    }

    fn set_on_parts(&mut self, label: &str, prop: &str, v: bool) {
        let edits = self
            .selected_parts()
            .into_iter()
            .map(|r| (r, rbx_dom_weak::ustr(prop), Variant::Bool(v)))
            .collect();
        self.game.doc.set_props(label, edits, None);
    }

    /// Runs a menu or ribbon action (disabled ones do nothing).
    pub fn ui_action(&mut self, ctx: &egui::Context, a: &str) {
        if !a.starts_with("class:") && !self.action_state(a).0 {
            return;
        }
        match a {
            "live_collaborators" | "invite_collaborators" => self.cloud.live_collaborators_open=true,
            "new" => self.request(PendingAction::New),
            "close_place" => self.request(PendingAction::Close),
            "open" => self.request(PendingAction::Open(None)),
            "open_folder" => self.request(PendingAction::OpenFolder),
            "export_project" => self.open_export_dialog(),
            "project_settings" => self.open_settings_dialog(),
            "open_roblox" => {
                self.cloud.open = true;
                let client = self.game.account.shared_client();
                let tab = self.cloud.tab;
                self.cloud.refresh(client, tab);
            }
            "import_model" => self.insert_from_file(),
            "export_obj" => self.export_obj_selection(),
            "export_bundle" => self.export_bundle(),
            "export_gltf" => self.export_gltf_selection(),
            "import_3d" => {
                let (plugin_ready, _) = if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("AssetImporter", Some("Mesh Importer"), Some("Import"))
                } else {
                    (false, None)
                };
                if plugin_ready {
                    self.trigger_builtin_plugin_button("AssetImporter", Some("Mesh Importer"), Some("Import"));
                } else {
                    self.import_3d_file();
                }
            }
            "character" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::RigBuilder) {
                    self.trigger_promoted_plugin_button("RigGenerator");
                } else {
                    self.toggle_character_builder();
                }
            }
            a if a.starts_with("character:") => self.character_action(&a["character:".len()..]),
            // "Save to File": a place from Roblox goes to a file too (Ctrl+S
            // saves it to Roblox). On Android and web, `doc.path` points into an
            // ephemeral SAF staging / app-private directory, so always route to
            // `save_as()` instead of writing into a dead `Exports/saf_*` folder.
            #[cfg(any(target_arch = "wasm32", target_os = "android"))]
            "save" => self.save_as(),
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            "save" if self.game.doc.cloud.is_some() || self.live_team_create_ids().is_some() => match self.game.doc.path.clone() {
                Some(p) => self.save_to(p),
                None => self.save_as(),
            },
            #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
            "save" => self.save(),
            "save_as" => self.save_as(),
            "save_roblox" | "save_roblox_as" | "publish" | "publish_as" => {
                use rustudio_account::VersionType;
                let vt = match a {
                    "publish" | "publish_as" => VersionType::Published,
                    _ => VersionType::Saved,
                };
                let can_direct = self.can_direct_publish_cloud();
                if matches!(a, "save_roblox_as" | "publish_as") || !can_direct {
                    self.open_roblox_destination(vt);
                } else if self.game.doc.cloud.as_ref().is_some_and(|o| o.local_copy) {
                    self.cloud.confirm_copy_save = Some(vt);
                } else {
                    self.save_cloud(vt, false);
                }
            }
            "account" => self.game.account.open = true,
            "add_account" => {
                self.game.account.open = true;
                self.game.account.adding = true;
            }
            "experience_settings" => self.open_game_settings(),
            a if a.starts_with("experience_settings:") => {
                if let Some(p) = crate::game_settings_ui::SettingsPage::parse(&a["experience_settings:".len()..]) {
                    self.game_settings.page = p;
                }
                self.open_game_settings();
            }
            "avatar_settings" => self.avatar_settings_open = !self.avatar_settings_open,
            "terrain_editor" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::TerrainEditor) {
                    self.trigger_promoted_plugin_button("TerrainEditor");
                } else {
                    self.ui.panel_requests.push((Tab::TerrainEditor, None));
                }
            }
            "toolbox" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Toolbox) {
                    self.trigger_promoted_plugin_button("Toolbox");
                } else {
                    self.ui.panel_requests.push((Tab::Toolbox, None));
                }
            }
            "asset_manager" => self.ui.panel_requests.push((Tab::AssetManager, None)),
            "file_sync" => self.ui.panel_requests.push((Tab::FileSync, Some(true))),
            "microprofiler" => self.ui.panel_requests.push((Tab::Profiler, None)),
            "controller_emulator" => self.run_action("device_controller"),
            // (the Device Simulator's bar and menus: --action too)
            a if a.starts_with("device") => self.run_action(a),
            a if a.starts_with("toolbox:") => self.toolbox_action(a),
            "about" => self.ui.about = true,
            "debug_report" => self.ui.debug_report.open_dialog(false),
            "check_updates" => self.ui.check_updates_requested = true,
            "setup_screen" => self.ui.setup_open = true,
            "debug_logging" => {
                let next = !crate::debug_report::is_debug_logging_enabled();
                let tag = (!self.ui.debug_report.tag.is_empty()).then_some(self.ui.debug_report.tag.as_str());
                crate::debug_report::set_debug_logging_enabled(next, tag);
            }
            "logs_folder" => {
                if let Err(error) = rustudio_core::diagnostics::open_folder() {
                    self.error(format!("Could not open the logs folder: {error}"));
                }
            }
            "auto_saves" => self.autosave.open_browser(),
            "beta_features" => self.ui.beta_features = Some(crate::beta_features::Dialog::open()),
            "studio_settings" => self.ui.studio_settings.open = true,
            "customize_shortcuts" => self.plugin_bar.shortcuts.open = true,
            "customize_theme" => self.ui.theme_customizer.open_for_active(),
            "manage_addons" => self.ui.manage_addons.open = !self.ui.manage_addons.open,
            "command_palette" => self.ui.command_palette.toggle(),
            a if a.starts_with("addon_panel:") => {
                let panel_id = &a["addon_panel:".len()..];
                let tab = Tab::Addon(crate::addons::intern_panel_id(panel_id));
                self.ui.panel_requests.push((tab, None));
            }
            a if a.starts_with("addon_cmd:") => {
                let cmd_id = &a["addon_cmd:".len()..];
                if let Err(err) = self.ui.addon_host.invoke_command(cmd_id) {
                    self.warn(err);
                }
            }
            a if a.starts_with("ui_theme:") => {
                let id = &a["ui_theme:".len()..];
                if crate::addons::select_ui_theme(id) {
                    ctx.request_repaint();
                }
            }
            // Harness: open on a page ("studio_settings:Physics"), or filling
            // the window like the Vinegar captures ("studio_settings_fill:…").
            a if a.starts_with("studio_settings:") => self.ui.studio_settings.open_at(&a["studio_settings:".len()..], false),
            a if a.starts_with("studio_settings_fill:") => self.ui.studio_settings.open_at(&a["studio_settings_fill:".len()..], true),
            a if a.starts_with("ribbon_tab:") => {
                let want = &a["ribbon_tab:".len()..];
                if let Some(tab) = crate::studio_ui::RibbonTab::ALL
                    .into_iter()
                    .find(|t| t.label().eq_ignore_ascii_case(want))
                {
                    self.ui.tab = tab;
                }
            }
            "restart" => self.request(PendingAction::Restart),
            "exit" => self.request(PendingAction::Quit),
            "undo" | "redo" | "cut" | "copy" | "paste" | "paste_into" | "duplicate" | "delete" | "group"
            | "ungroup" | "union" | "intersect" | "negate" | "separate" => {
                if matches!(a, "undo" | "redo" | "cut" | "copy" | "paste") {
                    if let Some(sr) = self.active_script_for_edit(ctx) {
                        if self.exec_script_edit_action(ctx, sr, a) {
                            return;
                        }
                    }
                }
                self.run_action(a);
                if matches!(a, "cut" | "copy") {
                    self.note_os_clipboard(ctx);
                }
            }
            "paste_original" => self.run_action("paste"),
            "paste_into_original" => self.run_action("paste_into"),
            "group_folder" => {
                let sel = self.game.doc.selection.clone();
                if let Some(f) = self.game.doc.group_as(&sel, "Folder") {
                    self.select(vec![f]);
                }
            }
            "lock" => {
                let on = !self.all_parts("Locked");
                self.set_on_parts("Lock", "Locked", on);
            }
            "lock_tool" => self.toggle_lock_tool(),
            "anchor" => {
                let on = !self.all_parts("Anchored");
                self.set_on_parts("Anchor", "Anchored", on);
            }
            "unlock_all" => {
                let edits: Vec<_> = self.game
                    .doc
                    .dom
                    .descendants()
                    .filter(|i| {
                        rustudio_core::doc::is_a(i.class.as_str(), "BasePart")
                            && matches!(self.game.doc.prop(i.referent(), "Locked"), Some(Variant::Bool(true)))
                    })
                    .map(|i| (i.referent(), rbx_dom_weak::ustr("Locked"), Variant::Bool(false)))
                    .collect();
                if !edits.is_empty() {
                    self.game.doc.set_props("Unlock All", edits, None);
                }
            }
            "select_all" => {
                if let Some(sr) = self.active_script_for_edit(ctx) {
                    self.exec_script_edit_action(ctx, sr, "select_all");
                    return;
                }
                if self.explorer.focused && self.select_explorer_results() {
                    return;
                }
                // Studio: everything directly in Workspace but the camera and terrain.
                if let Some(ws) = self.game.doc.workspace() {
                    let kids: Vec<Ref> = self.game
                        .doc
                        .dom
                        .get_by_ref(ws)
                        .map(|i| i.children().to_vec())
                        .unwrap_or_default();
                    let all = kids
                        .into_iter()
                        .filter(|r| !matches!(self.game.doc.class_of(*r).as_deref(), Some("Camera" | "Terrain")))
                        .collect();
                    self.select(all);
                }
            }
            "zoom_in" => {
                if self.has_active_edit_script() {
                    crate::studio_settings::adjust_script_font_pt(1.0);
                } else {
                    self.ui.zoom = (self.ui.zoom + 0.1).min(2.0);
                    self.ui.sync_zoom_for_mode(rustudio_core::rustudio_settings::mobile_ui());
                    self.ui.layout_dirty = true;
                }
            }
            "zoom_out" => {
                if self.has_active_edit_script() {
                    crate::studio_settings::adjust_script_font_pt(-1.0);
                } else {
                    self.ui.zoom = (self.ui.zoom - 0.1).max(0.6);
                    self.ui.sync_zoom_for_mode(rustudio_core::rustudio_settings::mobile_ui());
                    self.ui.layout_dirty = true;
                }
            }
            "zoom_reset" => {
                if self.has_active_edit_script() {
                    crate::studio_settings::reset_script_font_pt();
                } else {
                    self.ui.zoom = 1.0;
                    self.ui.sync_zoom_for_mode(rustudio_core::rustudio_settings::mobile_ui());
                    self.ui.layout_dirty = true;
                }
            }
            "desktop_layout" => self.ui.space.dialog = true,
            "collapse_ribbon" => self.ui.space.pick_tab(self.ui.tab, self.ui.tab),
            "full_screen" => {
                if crate::viewport_fullscreen::supported() {
                    self.toggle_viewport_fullscreen(ctx);
                } else {
                    self.game.fullscreen = !self.game.fullscreen;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.game.fullscreen));
                }
            }
            "view_selector" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::ViewSelector) {
                    self.trigger_promoted_plugin_button("ViewSelector");
                } else {
                    self.ui.show_view_selector = !self.ui.show_view_selector;
                    self.ui.layout_dirty = true;
                }
            }
            "wind_direction" => {
                self.trigger_capability("wind_direction");
            }
            "player_emulator" => {
                self.trigger_capability("player_emulator");
            }
            "event_emulator" => {
                self.trigger_capability("event_emulator");
            }
            "force_visualization" => {
                self.trigger_capability("force_visualization");
            }
            "align" => {
                self.trigger_capability("align");
            }
            "collision_groups" => {
                self.trigger_capability("collision_groups");
            }
            "material_manager" => {
                self.trigger_capability("material_manager");
            }
            "material" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::MaterialPicker) {
                    self.trigger_promoted_plugin_dropdown("MaterialPicker");
                }
            }
            "clip_editor" => {
                // Immediately release Clip Editor Plus before opening Clip Editor so the two
                // animators never overlap even for a single tick.
                if self.capability_state("bee_animate").1 == Some(true) {
                    self.release_anim_editor_for_play();
                    self.trigger_capability("bee_animate");
                }
                self.trigger_capability("clip_editor");
            }
            "bee_animate" => {
                // Immediately release Clip Editor before opening Clip Editor Plus so the two
                // animators never overlap even for a single tick.
                if self.capability_state("clip_editor").1 == Some(true) {
                    self.release_anim_editor_for_play();
                    self.trigger_capability("clip_editor");
                }
                self.trigger_capability("bee_animate");
            }
            "avatar_setup" => {
                self.trigger_builtin_plugin_button("AvatarCompatibilityPreviewer", Some("AvatarPreviewer"), Some("previewAvatar"));
            }
            "style_editor" => {
                self.trigger_capability("style_editor");
            }
            "nine_slice_editor" => {
                self.trigger_capability("nine_slice_editor");
            }
            "path_editor" => {
                self.trigger_capability("path_editor");
            }
            "texture_viewer" => {
                self.trigger_capability("texture_viewer");
            }
            "localization_tools" => {
                self.trigger_capability("localization_tools");
            }
            "drafts" => self.ui.panel_requests.push((Tab::Drafts, None)),
            "tag_editor" => {
                self.trigger_capability("tag_editor");
            }
            "audio_discovery" => {
                self.trigger_capability("audio_discovery");
            }
            "find_in_place" => {
                self.trigger_capability("find_in_place");
            }
            "object_browser" => {
                self.trigger_capability("object_browser");
            }
            "pivot" => {
                self.trigger_capability("pivot");
            }
            "pivot_reset" => {
                self.trigger_capability("pivot_reset");
            }
            "constraint_menu" => egui::Popup::open_id(ctx, egui::Id::new(crate::studio_ribbon::CONSTRAINT_MENU_ID)),
            a if a.starts_with("constraint:") => {
                let tb = &a["constraint:".len()..];
                if self.builtin_tools.plugins_enabled
                    && self.trigger_builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))
                {
                } else if tb == "NoCollisionConstraint" {
                    let parts = self.selected_parts();
                    if parts.len() >= 2 {
                        if let Some(c) = rustudio_core::constraint::insert_between(
                            &mut self.game.doc,
                            "NoCollisionConstraint",
                            parts[0],
                            parts[1],
                        ) {
                            self.select(vec![c]);
                        }
                    } else {
                        let parent = self.insert_parent();
                        self.insert_class(tb, parent);
                    }
                } else if tb == "WeldConstraint" {
                    self.trigger_weld_tool();
                } else if rustudio_core::constraint::is_one_attachment_constraint(tb) {
                    if let Some(target) = self.constraint_single_target() {
                        if let Some(c) = rustudio_core::constraint::insert_one_attachment(&mut self.game.doc, tb, target) {
                            self.select(vec![c]);
                        }
                    } else {
                        let parent = self.insert_parent();
                        self.insert_class(tb, parent);
                    }
                } else if matches!(tb, "Attachment" | "Bone") {
                    let parent = self.insert_parent();
                    self.insert_class(tb, parent);
                } else if let Some((a, b)) = self.constraint_targets() {
                    if let Some(c) = rustudio_core::constraint::insert_between(&mut self.game.doc, tb, a, b) {
                        self.select(vec![c]);
                    }
                } else if rustudio_core::constraint::allows_same_part(tb) {
                    let sel = self.game.doc.selection.clone();
                    let made = rustudio_core::constraint::insert_constraint_for_selection(&mut self.game.doc, tb, &sel);
                    if !made.is_empty() {
                        self.select(made);
                    } else {
                        let parent = self.insert_parent();
                        self.insert_class(tb, parent);
                    }
                } else {
                    // One object selected: the constraint goes into it; with
                    // nothing selected, into Workspace (Studio's insert rule).
                    let parent = self.insert_parent();
                    self.insert_class(tb, parent);
                }
            }
            "show_grid" => {
                self.show_grid = !self.show_grid;
                self.ui.layout_dirty = true;
            }
            "wireframe" => {
                self.show_wireframe = !self.show_wireframe;
            }
            "mobile_ui" => {
                let on = !rustudio_core::rustudio_settings::mobile_ui();
                rustudio_core::rustudio_settings::set_mobile_ui(on);
            }
            "virtual_keyboard" => {
                let on = !self.mobile_ui.virtual_keyboard.enabled;
                self.mobile_ui.virtual_keyboard.set_enabled(on);
            }
            "fly_pad" => {
                let on = !rustudio_core::rustudio_settings::desktop_fly_pad();
                rustudio_core::rustudio_settings::set_desktop_fly_pad(on);
                if !on {
                    self.mobile_ui.desktop_fly_customize = false;
                }
            }
            "customize_fly_pad" => {
                if !rustudio_core::rustudio_settings::desktop_fly_pad() {
                    rustudio_core::rustudio_settings::set_desktop_fly_pad(true);
                }
                self.mobile_ui.desktop_fly_customize = !self.mobile_ui.desktop_fly_customize;
                self.mobile_ui.desktop_fly_drag = None;
            }
            "show_status_bar" => {
                self.ui.show_status_bar = !self.ui.show_status_bar;
                self.ui.layout_dirty = true;
            }
            "show_welds" => {
                self.show_welds = !self.show_welds;
                self.ui.layout_dirty = true;
            }
            "constraint_details" => {
                self.show_constraint_details = !self.show_constraint_details;
                self.ui.layout_dirty = true;
            }
            "draw_constraints_on_top" => {
                self.draw_constraints_on_top = !self.draw_constraints_on_top;
                self.ui.layout_dirty = true;
            }
            "show_light_guides" => {
                let next = !crate::studio_settings::flag("Studio", "Show Light Guides", true);
                crate::studio_settings::set("Studio", "Show Light Guides", crate::studio_settings::Val::Bool(next));
                crate::studio_settings::flush();
            }
            "show_part_comments" => {
                self.part_comments.visible = !self.part_comments.visible;
            }
            "toggle_comment_cursor" => {
                self.part_comments.toggle_cursor_mode();
            }
            "align_dragged" => {
                self.align_dragged = !self.align_dragged;
                self.ui.layout_dirty = true;
            }
            "dragger_menu" => egui::Popup::open_id(ctx, egui::Id::new(crate::studio_ribbon::DRAGGER_MENU_ID)),
            "dragger_physical" => {
                self.physical_drag = true;
                self.ui.layout_dirty = true;
            }
            "dragger_geometric" => {
                self.physical_drag = false;
                self.ui.layout_dirty = true;
            }
            "grid_2" => {
                self.ui.grid_size = 2.0;
                self.ui.layout_dirty = true;
            }
            "grid_4" => {
                self.ui.grid_size = 4.0;
                self.ui.layout_dirty = true;
            }
            "grid_16" => {
                self.ui.grid_size = 16.0;
                self.ui.layout_dirty = true;
            }
            "show_ui" => {
                let next = !self.starter_gui_shown();
                self.set_starter_gui_shown(next);
                self.ui.layout_dirty = true;
            }
            "show_core_ui" => {
                self.ui.show_core_gui = !self.ui.show_core_gui;
                self.ui.show_core_gui_saved = None;
                self.ui.layout_dirty = true;
            }
            "screenshot" => {
                let dir = rustudio_core::paths::pictures();
                let _ = std::fs::create_dir_all(&dir);
                let secs = rustudio_core::time::SystemTime::now()
                    .duration_since(rustudio_core::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                self.pending_user_shot = Some(dir.join(format!("rustudio-{secs}.png")));
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            "mute" => {
                let on = !rustudio_engine::audio::muted();
                rustudio_engine::audio::set_muted_global(on);
                self.game.edit_audio.set_muted(on);
                if let Some(s) = self.game.play.as_mut() {
                    s.set_muted(on);
                }
            }
            "audio_preview" => self.run_action("audio_preview"),
            "test" => self.start_run(RunType::Test),
            "test_here" => self.start_run(RunType::TestHere),
            "run" => self.start_run(RunType::Run),
            "server_clients" => self.start_run(RunType::ServerClients),
            "add_clients" => {
                if let Some(new_idx) = self.add_play_client() {
                    if let Some(w) = self
                        .game
                        .play
                        .as_mut()
                        .and_then(|p| p.client_windows.get_mut(new_idx))
                    {
                        w.open = true;
                        w.focus_requested = true;
                    }
                }
            }
            "client_viewport" => {
                let target = self.game.play.as_ref().and_then(|p| {
                    if p.client_count == 0 {
                        return None;
                    }
                    Some(
                        p.focused_client
                            .filter(|&i| i < p.client_count)
                            .unwrap_or_else(|| p.viewed_client.min(p.client_count - 1)),
                    )
                });
                if let Some(idx) = target {
                    if self.game.is_multi_window() {
                        if let Some(p) = self.game.play.as_mut() {
                            if let Some(w) = p.client_windows.get_mut(idx) {
                                w.open = true;
                                w.focus_requested = true;
                            }
                            p.focused_client = Some(idx);
                        }
                    } else {
                        self.show_play_client(idx);
                    }
                }
            }
            "server_viewport" => {
                if self.game.is_multi_window() {
                    if let Some(p) = self.game.play.as_mut() {
                        p.focused_client = None;
                        p.inspected_client = None;
                    }
                    self.switch_to_viewport = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                } else {
                    self.show_play_side(rustudio_engine::runtime::Side::Server);
                }
            }
            "exit_client" => {
                let target = self.game.play.as_ref().and_then(|p| {
                    if !p.multi_client || p.client_count == 0 {
                        return None;
                    }
                    Some(
                        p.focused_client
                            .filter(|&i| i < p.client_count)
                            .or_else(|| p.inspected_client.filter(|&i| i < p.client_count))
                            .unwrap_or_else(|| p.viewed_client.min(p.client_count - 1)),
                    )
                });
                if let Some(idx) = target {
                    self.remove_play_client(idx);
                }
            }
            // Studio's Client / Server button: the other side of the running
            // Play in front (Explorer, viewport, the plugins' toolbars and
            // widgets); each Play still starts on the client.
            "toggle_client_server" => {
                use rustudio_engine::runtime::Side;
                if let Some((showing, count, viewed, multi_window, focused)) = self
                    .game
                    .play
                    .as_ref()
                    .map(|p| (p.showing, p.client_count, p.viewed_client, p.multi_window, p.focused_client))
                {
                    if multi_window {
                        let next = match focused {
                            Some(i) if i + 1 < count => Some(i + 1),
                            Some(_) => None,
                            None if count > 0 => Some(0),
                            None => None,
                        };
                        if let Some(idx) = next {
                            if let Some(w) = self
                                .game
                                .play
                                .as_mut()
                                .and_then(|p| p.client_windows.get_mut(idx))
                            {
                                w.open = true;
                                w.focus_requested = true;
                            }
                        } else {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        }
                    } else if count > 1 {
                        if showing == Side::Server {
                            self.show_play_client(0);
                        } else if viewed + 1 < count {
                            self.show_play_client(viewed + 1);
                        } else {
                            self.show_play_side(Side::Server);
                        }
                    } else {
                        let side = match showing {
                            Side::Client => Side::Server,
                            Side::Server => Side::Client,
                        };
                        self.show_play_side(side);
                    }
                }
            }
            "stop" | "end_session" => self.request_stop(),
            "panel_properties" => self.ui.panel_requests.push((Tab::Properties, None)),
            "panel_explorer" => self.ui.panel_requests.push((Tab::Explorer, None)),
            "panel_output" => self.ui.panel_requests.push((Tab::Output, None)),
            "panel_bytecode" => self.ui.panel_requests.push((Tab::Bytecode, None)),
            a if a.starts_with("open_script:") => {
                let rest = &a["open_script:".len()..];
                let (path, line) = match rest.rsplit_once(':') {
                    Some((p, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                        (p, n.parse::<u32>().ok())
                    }
                    _ => (rest, None),
                };
                self.open_script_named(path, line);
            }
            a if a.starts_with("bytecode_mode:") => {
                use crate::bytecode_panel::BytecodeViewMode;
                let mode = match &a["bytecode_mode:".len()..] {
                    "remarks" => BytecodeViewMode::Remarks,
                    "ir" => BytecodeViewMode::Ir,
                    "asm" => BytecodeViewMode::Asm,
                    "hex" => BytecodeViewMode::Hex,
                    _ => BytecodeViewMode::Bytecode,
                };
                self.bytecode_panel.view_mode = mode;
                self.bytecode_panel.selected_fn = None;
            }
            "panel_assistant" => self.ui.panel_requests.push((Tab::Assistant, None)),
            "insert_object" => {
                let parent = self.insert_parent();
                let at = ctx.content_rect().center() - Vec2::new(120.0, 200.0);
                self.open_insert_popup(parent, at);
            }
            "dock_all" => self.ui.dock_moves.push(crate::panels::DockMove::DockAll),
            "reset_layout" => {
                ctx.data_mut(|d| d.insert_temp(egui::Id::new("reset_dock"), true));
            }
            "documentation" => ctx.open_url(egui::OpenUrl::new_tab("https://create.roblox.com/docs")),
            "tutorials" => ctx.open_url(egui::OpenUrl::new_tab("https://create.roblox.com/docs/tutorials")),
            "developer_forum" => ctx.open_url(egui::OpenUrl::new_tab("https://devforum.roblox.com")),
            "manage_plugins" => self.plugin_store.ui.open = !self.plugin_store.ui.open,
            // Harness: Manage Plugins on a page ("manage_plugins:find:WORDS",
            // "manage_plugins:perms:ID").
            a if a.starts_with("manage_plugins:") => {
                self.plugin_store.ui.open = true;
                let rest = &a["manage_plugins:".len()..];
                if let Some(q) = rest.strip_prefix("find:") {
                    self.plugin_store.ui.find = true;
                    self.plugin_store.ui.query = q.to_string();
                    let client = self.game.account.shared_client();
                    self.plugin_store.search(client, q.to_string());
                } else if let Some(id) = rest.strip_prefix("perms:") {
                    self.plugin_store.ui.perms_page = Some(id.to_string());
                } else if let Some((on, id)) = rest.strip_prefix("enable:").map(|i| (true, i)).or_else(|| rest.strip_prefix("disable:").map(|i| (false, i))) {
                    // The Enabled switch on a plugin's card.
                    let client = self.game.account.shared_client();
                    self.plugin_store.set_enabled(client, id, on);
                }
            }
            "plugins_folder" => crate::plugin_store::ui::open_plugins_folder(&mut self.plugin_store),
            "save_local_plugin" => self.save_local_plugin(),
            "publish_plugin" => self.publish_as_plugin(),
            "command_bar" => {
                self.trigger_capability("command_bar");
            }
            "transform" => {
                self.weld_place = None;
                self.tool = self.tool.toggle(Tool::Transform);
            }
            "tool_select" => self.trigger_dragger_or_native(Tool::Select, "SelectDragger"),
            "tool_move" => self.trigger_dragger_or_native(Tool::Move, "MoveDragger"),
            "tool_scale" => self.trigger_dragger_or_native(Tool::Scale, "ScaleDragger"),
            "tool_rotate" => self.trigger_dragger_or_native(Tool::Rotate, "RotateDragger"),
            "part" | "part_block" => self.insert_part(MeshKind::Block),
            "part_sphere" => self.insert_part(MeshKind::Ball),
            "part_wedge" => self.insert_part(MeshKind::Wedge),
            "part_corner" => self.insert_part(MeshKind::CornerWedge),
            "part_cylinder" => self.insert_part(MeshKind::Cylinder),
            "gui" => {
                let sg = self.service("StarterGui");
                self.insert_class("ScreenGui", sg);
            }
            "script" => {
                // Into the selection, else ServerScriptService (Studio's Script button).
                let p = match self.game.doc.selection.first() {
                    Some(r) => *r,
                    None => self.service("ServerScriptService"),
                };
                self.insert_class("Script", p);
            }
            "attachment" => {
                if self.builtin_tools.plugins_enabled
                    && self.trigger_builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place"))
                {
                } else {
                    for p in self.selected_parts() {
                        self.insert_class("Attachment", p);
                    }
                }
            }
            "weld" => {
                if self.builtin_tools.plugins_enabled
                    && self.trigger_builtin_plugin_button("ConstraintTool", Some("WeldConstraint"), Some("Place"))
                {
                } else {
                    self.trigger_weld_tool();
                }
            }
            other => {
                if let Some(class) = other.strip_prefix("class:") {
                    let class = class.to_string();
                    let gui_class = rustudio_core::doc::is_a(&class, "UIComponent")
                        || rustudio_core::doc::is_a(&class, "GuiObject");
                    if gui_class {
                        if let Some(t) = self.gui_target() {
                            self.insert_class(&class, t);
                        }
                    } else {
                        for p in self.selected_parts() {
                            self.insert_class(&class, p);
                        }
                    }
                }
            }
        }
    }

    /// True when Roblox built-in plugins are enabled AND Studio's
    /// `ConstraintTool.rbxm` actually registered its constraint buttons.
    /// When false (e.g. web, mobile, or desktop without a Roblox Studio
    /// install), the Constraint ribbon dropdown and menu fall back to
    /// rustudio's native constraint inserter — matching `attachment` and `weld`.
    pub(crate) fn has_roblox_constraint_tool(&self) -> bool {
        self.builtin_tools.plugins_enabled
            && crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
                .iter()
                .flatten()
                .any(|(tb, _)| {
                    self.builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))
                        .is_some()
                })
    }

    /// Native Weld tool matching Roblox Studio's `ConstraintTool.rbxm`
    /// (`Bin.main` + `WeldInitiator` + `ConstraintToolModel._initSelectionHighlight`):
    /// - Clicking while interactive placement is active cancels placement.
    /// - Exactly 2 `BasePart`s selected: creates a `WeldConstraint` immediately.
    /// - 3+ `BasePart`s or a `Model`/`Folder` with 2+ `BasePart`s: batch-welds all
    ///   touching unconnected pairs within `0.001` studs immediately.
    /// - 0 parts or 1 `BasePart` selected: enters interactive click-to-weld mode
    ///   (pre-selecting the 1 selected `BasePart` as `Part0`, just like Studio).
    pub fn trigger_weld_tool(&mut self) {
        if self.weld_place.is_some() {
            self.weld_place = None;
            return;
        }
        if self.game.is_playing() {
            return;
        }
        let sel = self.game.doc.selection.clone();
        let is_part = |doc: &rustudio_core::doc::Document, r: Ref| -> bool {
            doc.class_of(r)
                .as_deref()
                .is_some_and(|c| rustudio_core::doc::is_a(c, "BasePart"))
        };
        let two_direct_parts = sel.len() == 2 && is_part(&self.game.doc, sel[0]) && is_part(&self.game.doc, sel[1]);
        let mut expanded_count = 0usize;
        if !two_direct_parts {
            let mut seen = std::collections::HashSet::new();
            for &r in &sel {
                if !self.game.doc.exists(r) {
                    continue;
                }
                if is_part(&self.game.doc, r) {
                    if seen.insert(r) {
                        expanded_count += 1;
                    }
                } else if matches!(self.game.doc.class_of(r).as_deref(), Some("Model" | "Folder")) {
                    for inst in self.game.doc.dom.descendants_of(r) {
                        let pr = inst.referent();
                        if is_part(&self.game.doc, pr) && seen.insert(pr) {
                            expanded_count += 1;
                        }
                    }
                }
            }
        }
        if two_direct_parts || expanded_count >= 2 {
            let made = rustudio_core::constraint::insert_constraint_for_selection(
                &mut self.game.doc,
                "WeldConstraint",
                &sel,
            );
            if !made.is_empty() {
                self.select(made);
                self.show_mobile_toast("link-plus", "Welded", crate::mobile_ui::ActionToastTone::Neutral);
            } else {
                self.warn("No touching parts found within 0.001 studs to weld");
            }
            return;
        }
        self.exit_lock_tool();
        self.props.ref_pick = None;
        self.part_comments.cursor_mode = false;
        self.drag = None;
        self.pinch_scale = None;
        self.part_drag = None;
        self.marquee = None;
        let initial_part = (sel.len() == 1 && is_part(&self.game.doc, sel[0])).then(|| sel[0]);
        self.weld_place = Some(initial_part);
    }

    /// Plugins > Save as Local Plugin: the selection as a model file in the
    /// local Plugins folder, named after the first selected object, then
    /// loaded at once (Studio).
    pub fn save_local_plugin(&mut self) {
        if self.game.doc.selection.is_empty() {
            self.warn("Select the plugin's objects in the Explorer first");
            return;
        }
        let name = self.game.doc.dom.get_by_ref(self.game.doc.selection[0]).map(|i| i.name.to_string()).unwrap_or_else(|| "Plugin".into());
        let _ = self.plugin_store.store.ensure_plugins_dir();
        let default = self.plugin_store.store.local_save_path(&name, "rbxmx");
        #[cfg(target_arch = "wasm32")]
        {
            self.save_local_plugin_to(default);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if std::env::var_os("RUSTUDIO_NO_DIALOGS").is_some() {
                self.save_local_plugin_to(default);
                return;
            }
            use crate::file_dialog::{Kind, Purpose};
            let d = rfd::AsyncFileDialog::new()
                .add_filter("Roblox model", &["rbxmx", "rbxm"])
                .set_directory(&self.plugin_store.store.plugins_dir)
                .set_file_name(default.file_name().unwrap().to_string_lossy());
            self.dialogs.start(Purpose::SaveLocalPlugin(self.game.doc.selection.clone()), d, Kind::SaveFile);
        }
    }

    /// Writes the selection to `path` as a local plugin and loads it.
    pub fn save_local_plugin_to(&mut self, path: std::path::PathBuf) {
        let sel = self.game.doc.selection.clone();
        let xml = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rbxmx"));
        let bytes = match self.game.doc.encode(&self.game.doc.top_level(&sel), xml) {
            Ok(b) => b,
            Err(e) => return self.error(format!("Save as Local Plugin: {e}")),
        };
        if let Err(e) = self.plugin_store.save_local(&path, &bytes) {
            self.error(format!("Save as Local Plugin: {e}"));
        }
    }

    /// Plugins > Publish as Plugin: the confirm dialog (name, description,
    /// creator; new plugin or overwrite one the account owns), then the
    /// upload through the session.
    pub fn publish_as_plugin(&mut self) {
        if self.game.doc.selection.is_empty() {
            self.warn("Select the plugin's objects in the Explorer first");
            return;
        }
        if !self.game.account.signed_in() {
            self.warn("Sign in to publish a plugin (File > Account)");
            return;
        }
        let sel = self.game.doc.top_level(&self.game.doc.selection.clone());
        let rbxm = match self.game.doc.encode(&sel, false) {
            Ok(b) => b,
            Err(e) => return self.error(format!("Publish as Plugin: {e}")),
        };
        let name = self.game.doc.dom.get_by_ref(sel[0]).map(|i| i.name.to_string()).unwrap_or_default();
        let creator = self.game.account.shared_client().and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| c.who()))).unwrap_or_default();
        self.plugin_store.ui.publish = Some(crate::plugin_store::ui::PublishDialog { name, description: String::new(), creator, overwrite: String::new(), rbxm, error: None });
    }

    /// Starts the selected kind of test session (Studio's Play button).
    pub fn start_run(&mut self, t: RunType) {
        use rustudio_engine::runtime::RunMode;
        if self.game.play.is_some() || !t.available() {
            return;
        }
        self.ui.run_type = t;
        match t {
            RunType::Test => {
                self.game.play_here = None;
                self.start_play(RunMode::Play);
            }
            RunType::TestHere => {
                // The character starts where the camera is (Studio's Test Here).
                self.game.play_here = Some(self.game.cam.pos);
                self.start_play(RunMode::Play);
            }
            RunType::Run => {
                self.game.play_here = None;
                self.start_play(RunMode::Run);
            }
            RunType::ServerClients => {
                self.game.play_here = None;
                self.start_play_multi(self.ui.server_client_count as usize);
            }
        }

        // switch window to main viewport when playtesting
        // (the dock lives on RustudioApp, which consumes this flag in ui())
        self.switch_to_viewport = true;
    }

    /// The editor caption and the OS window title share the unsaved indicator.
    pub(crate) fn place_caption(&self, details: &str) -> String {
        let doc = &self.game.doc;
        let name = if doc.title.is_empty() { "Untitled" } else { &doc.title };
        let dirty = if doc.dirty() { "• " } else { "" };
        format!("{dirty}{name}{details} - Rustudio")
    }

    /// The menu bar: Studio's menus in Studio's order.
    /// Returns `(button_rect, popup_id, was_open_before_click)` for touch hitbox extension.
    pub fn studio_menu_bar(&mut self, ui: &mut egui::Ui) -> Vec<(egui::Rect, egui::Id, bool)> {
        let ctx = ui.ctx().clone();
        let mut chosen: Option<String> = None;
        let touch_mode = rustudio_core::rustudio_settings::touch_device();
        let mut touch_hits: Vec<(egui::Rect, egui::Id, bool)> = Vec::new();
        egui::MenuBar::new().ui(ui, |ui| {
            if touch_mode {
                // Give top menu items genuine touch-sized padding directly on
                // the MenuButton widgets (instead of a competing overlay area).
                ui.spacing_mut().button_padding = egui::vec2(7.0, if self.ui.space.compact { 2.0 } else { 4.0 });
                ui.spacing_mut().item_spacing.x = 3.0;
                // The panel handles cutouts. The logo itself offsets File from the edge.
                let (badge_r, badge_resp) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
                if crate::christmas::is_active() {
                    let strip_left = ctx.content_rect().left() + 4.0;
                    let strip_right = badge_r.left() - 4.0;
                    let avail_w = strip_right - strip_left;
                    if avail_w >= 48.0 {
                        let row_bottom = badge_r.bottom() + 4.0;
                        let max_h = (badge_r.height() + 8.0).min(30.0);
                        let scale = (avail_w / crate::christmas::STRIP_W as f32)
                            .min(max_h / crate::christmas::STRIP_H as f32);
                        let draw_w = (crate::christmas::STRIP_W as f32 * scale).round();
                        let draw_h = (crate::christmas::STRIP_H as f32 * scale).round();
                        let strip_r = egui::Rect::from_min_max(
                            egui::pos2(strip_right - draw_w, row_bottom - draw_h),
                            egui::pos2(strip_right, row_bottom),
                        );
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(strip_r));
                        child.set_clip_rect(strip_r);
                        let strip_resp = crate::christmas::paint_menu_strip(&mut child, strip_r);
                        if strip_resp.clicked() {
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                            crate::christmas::trigger(&ctx);
                        }
                    }
                }
                if badge_resp.hovered() {
                    ui.painter().rect_filled(badge_r, 5.0, theme::hover_bg());
                }
                crate::icons::paint_menu_logo(ui.painter(), badge_r);
                if badge_resp.clicked() {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    if crate::christmas::is_active() {
                        crate::christmas::trigger(&ctx);
                    } else {
                        chosen = Some("about".to_string());
                    }
                }
                let (sep_r, _) = ui.allocate_exact_size(egui::vec2(1.0, 12.0), egui::Sense::hover());
                ui.painter().rect_filled(sep_r, 0.5, theme::text_dim().gamma_multiply(0.35));
                ui.add_space(2.0);
            } else {
                // Studio's desktop title bar is 32 px including the frame margins.
                ui.spacing_mut().button_padding.x = 7.0;
                let (badge, _) = ui.allocate_exact_size(egui::vec2(20.0, 28.0), Sense::hover());
                crate::icons::paint_menu_logo(ui.painter(), badge);
            }
            for (title, items) in MENUS {
                let expected_popup_id = ui.next_auto_id().with("popup");
                let was_open = egui::Popup::is_id_open(&ctx, expected_popup_id);
                let r = ui.menu_button(*title, |ui| {
                    let max_h = (ui.ctx().content_rect().height() - 68.0).max(160.0);
                    egui::ScrollArea::vertical()
                        .id_salt(("top_menu_scroll", *title))
                        .max_height(max_h)
                        .show(ui, |ui| {
                            self.menu_items(ui, items, &mut chosen);
                            if *title == "Plugins" {
                                // One submenu per plugin toolbar (src/plugin_host/ui_ribbon.rs).
                                self.plugins_menu_toolbars(ui);
                            }
                            if *title == "Window" {
                                self.window_menu_addon_panels(ui, &mut chosen);
                            }
                        });
                });
                self.ui_rects.insert(menu_rect_key(title), r.response.rect);
                if touch_mode {
                    let popup_id = egui::Popup::default_response_id(&r.response);
                    touch_hits.push((r.response.rect, popup_id, was_open));
                }
            }
            let (title_rect, close) = crate::window_chrome::caption_rect(ui);
            if close {
                chosen = Some("exit".into());
            }
            if title_rect.width() > 0.0 {
                #[cfg(not(target_arch = "wasm32"))]
                let cloud = match &self.game.doc.cloud {
                    Some(o) => {
                        let mut parts = Vec::new();
                        // Only include "@ <experience>" when this is a sub-place whose
                        // title differs from the experience name (avoid repeating the title).
                        if !o.experience.is_empty() && !self.game.doc.title.starts_with(&o.experience) {
                            parts.push(format!("@ {}", o.experience));
                        }
                        let creator = o.creator_label();
                        if !creator.is_empty() {
                            parts.push(creator);
                        }
                        if o.version > 0 {
                            parts.push(format!("v{}", o.version));
                        }
                        if parts.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", parts.join(" · "))
                        }
                    }
                    None => String::new(),
                };
                #[cfg(target_arch = "wasm32")]
                let cloud = String::new();
                let r = crate::window_chrome::caption(ui, title_rect, self.place_caption(&cloud));
                #[cfg(not(target_arch = "wasm32"))]
                if let Some((_, s)) = self.cloud.status.as_ref().filter(|_| self.game.doc.cloud.is_some()) {
                    r.on_hover_text(s.describe());
                }
                #[cfg(target_arch = "wasm32")]
                let _ = r;
            }
        });
        if let Some(a) = chosen {
            self.ui_action(&ctx, &a);
        }
        touch_hits
    }

    pub(crate) fn menu_items(&mut self, ui: &mut egui::Ui, items: &'static [M], chosen: &mut Option<String>) {
        let (col, w) = menu_metrics(ui, items, &mut self.ui.shortcuts);
        ui.set_width(w);
        for m in items {
            match m {
                M::S => {
                    ui.separator();
                }
                M::I(label, sc, a) => {
                    let label = if *a == "group" && self.game.doc.should_group_as_frame(&self.game.doc.selection) {
                        "Group as Frame"
                    } else {
                        *label
                    };
                    let (en, ck) = self.action_state(a);
                    let eff_sc = self.ui.shortcuts.menu_display_shortcut(a, sc);
                    if menu_item_at(ui, label, &eff_sc, en, ck, col, w).clicked() {
                        *chosen = Some(a.to_string());
                        ui.close();
                    }
                }
                M::Sub("Recent", _) => {
                    let recent = self.ui.recent.clone();
                    ui.add_enabled_ui(!recent.is_empty(), |ui| {
                        ui.menu_button(sub_label("Recent"), |ui| {
                            let max_h = (ui.ctx().content_rect().height() - 68.0).max(160.0);
                            egui::ScrollArea::vertical()
                                .id_salt("top_menu_scroll_recent")
                                .max_height(max_h)
                                .show(ui, |ui| {
                                    for p in recent {
                                        if ui.button(p.display().to_string()).clicked() {
                                            self.request(PendingAction::Open(Some(p)));
                                            ui.close();
                                        }
                                    }
                                });
                        });
                    });
                }
                M::Sub(label, sub) => {
                    ui.menu_button(sub_label(label), |ui| {
                        let max_h = (ui.ctx().content_rect().height() - 68.0).max(160.0);
                        egui::ScrollArea::vertical()
                            .id_salt(("top_menu_scroll_sub", *label))
                            .max_height(max_h)
                            .show(ui, |ui| {
                                self.menu_items(ui, sub, chosen);
                            });
                    });
                }
            }
        }
    }

    /// The menus' own accelerators (Ctrl+Shift+V, Alt+A, F11…), as actions.
    pub fn menu_shortcut_actions(&mut self, ctx: &egui::Context) -> Vec<&'static str> {
        let bindings = self.ui.shortcuts.non_global_bindings().to_vec();
        let mut out = Vec::new();
        ctx.input_mut(|i| {
            // (only a key press can match a shortcut)
            if !i.events.iter().any(|e| matches!(e, egui::Event::Key { .. })) {
                return;
            }
            for &(k, a) in &bindings {
                if crate::shortcuts::lookup_builtin(a).is_some_and(|b| b.editor_action) {
                    continue;
                }
                if i.consume_shortcut(&k) {
                    out.push(a);
                }
            }
        });
        out
    }

    /// File > Studio Settings (Alt+S); keeps the Diagnostics counts current
    /// and writes changed settings.
    pub fn studio_settings_ui(&mut self, ctx: &egui::Context) {
        if self.ui.studio_settings.open {
            let instances = self.game.doc.dom.descendants_of(self.game.doc.dom.root_ref()).count() as i64;
            let (models, players) = match self.game.play.as_ref() {
                Some(p) if p.mode == rustudio_engine::runtime::RunMode::Play => (3, 1),
                Some(_) => (2, 0),
                None => (1, 0),
            };
            crate::studio_settings::set_live([instances, players, models, 0]);
        }
        self.ui.studio_settings.ui(ctx);
        if self.ui.beta_features.as_mut().is_some_and(|dialog| dialog.show(ctx)) {
            self.ui.beta_features = None;
        }
        if std::mem::take(&mut self.ui.studio_settings.open_debug_report_requested) {
            self.ui.debug_report.open_dialog(false);
        }
        if std::mem::take(&mut self.ui.studio_settings.open_manage_addons_requested) {
            self.ui.manage_addons.open = true;
        }
        if std::mem::take(&mut self.ui.studio_settings.open_theme_customizer_requested) {
            self.ui.theme_customizer.open_for_active();
        }
        crate::studio_settings::tick();
        rustudio_core::rustudio_settings::tick();
    }

    fn window_menu_addon_panels(&self, ui: &mut egui::Ui, chosen: &mut Option<String>) {
        let panels = self.ui.addon_host.panels();
        ui.separator();
        ui.menu_button(sub_label("Addon Panels"), |ui| {
            if panels.is_empty() {
                ui.add_enabled(
                    false,
                    egui::Label::new(
                        RichText::new("No active addon panels")
                            .small()
                            .color(theme::text_dim()),
                    ),
                );
                ui.separator();
                if menu_item(ui, "Manage Addons…", "", true, None).clicked() {
                    *chosen = Some("manage_addons".into());
                    ui.close();
                }
            } else {
                let font = egui::FontId::proportional(13.0);
                let labels: Vec<String> = panels
                    .iter()
                    .map(|p| {
                        if p.addon_name == p.title {
                            p.title.clone()
                        } else {
                            format!("{} — {}", p.title, p.addon_name)
                        }
                    })
                    .collect();
                let max_label_w = labels
                    .iter()
                    .map(|lbl| {
                        ui.fonts_mut(|f| {
                            f.layout_no_wrap(lbl.clone(), font.clone(), theme::text())
                                .size()
                                .x
                        })
                    })
                    .fold(0.0_f32, f32::max);
                let w = (24.0 + max_label_w + 18.0).max(MENU_W);
                for (p, label) in panels.iter().zip(labels.iter()) {
                    let is_open = self.ui.open_addon_panels.contains(&p.full_id);
                    if menu_item_at(ui, label, "", true, Some(is_open), w, w).clicked() {
                        *chosen = Some(format!("addon_panel:{}", p.full_id));
                        ui.close();
                    }
                }
            }
        });
    }

    /// File > Manage Addons… modal (src/addons/ui.rs) and Customize Theme… modal.
    pub fn manage_addons_ui(&mut self, ctx: &egui::Context) {
        let reqs = self.ui.manage_addons.show(ctx, &mut self.ui.addon_host);
        if let Some(opt_theme_id) = reqs.open_theme_customizer {
            match opt_theme_id {
                Some(id) => self.ui.theme_customizer.open_for_theme_id(&id),
                None => self.ui.theme_customizer.open_for_active(),
            }
        }
        self.ui.theme_customizer.show(ctx);
        for panel_id in reqs.open_panels {
            let tab = Tab::Addon(crate::addons::intern_panel_id(&panel_id));
            self.ui.panel_requests.push((tab, Some(true)));
        }
        for cmd_id in reqs.run_commands {
            if let Err(err) = self.ui.addon_host.invoke_command(&cmd_id) {
                self.warn(err);
            }
        }
        self.apply_addon_doc_commands();
    }

    /// Drains any queued `rustudio.doc.*` / `rustudio.ui.open_panel` commands
    /// from programmable addons and applies them via undoable `Document`
    /// transactions and editor navigation queues.
    pub fn apply_addon_doc_commands(&mut self) {
        let cmds = self.ui.addon_host.drain_doc_commands();
        if cmds.is_empty() {
            return;
        }
        let prev_sel = self.game.doc.selection.clone();
        let snap = self.ui.addon_host.doc_snapshot();
        let effects = crate::addons::doc_bridge::apply_doc_commands(&mut self.game.doc, &snap, cmds);
        for (script_ref, line) in effects.open_scripts {
            self.open_script.push(script_ref);
            if let Some(ln) = line {
                self.scripts.goto.insert(script_ref, ln);
            }
        }
        for panel_id in effects.open_panels {
            let tab = Tab::Addon(crate::addons::intern_panel_id(&panel_id));
            self.ui.panel_requests.push((tab, Some(true)));
        }
        if self.game.doc.selection != prev_sel && rustudio_core::rustudio_settings::explorer_expand_selection() {
            if let Some(&first) = self.game.doc.selection.first() {
                self.explorer.expand_ancestors(&self.game.doc, first);
                self.explorer.scroll_to = Some(first);
            }
        }
        if effects.mutated {
            self.ui.addon_host.sync_document(&self.game.doc);
        }
    }

    /// Per-frame tick for the programmable Luau addon host: reconciles VMs with
    /// registry/enabled/permission changes, syncs document snapshots/events,
    /// drains logs to Output, and opens `default_open` panels.
    pub fn addons_host_tick(&mut self, ctx: &egui::Context) {
        self.ui.addon_host.sync_if_needed();
        self.ui.addon_host.sync_document(&self.game.doc);
        self.apply_addon_doc_commands();
        for (is_warn, msg) in self.ui.addon_host.drain_output_lines() {
            if is_warn {
                self.warn(msg);
            } else {
                self.info(msg);
            }
        }
        for panel_id in self.ui.addon_host.drain_default_open_panels() {
            let tab = Tab::Addon(crate::addons::intern_panel_id(&panel_id));
            self.ui.panel_requests.push((tab, Some(true)));
        }
        if self.ui.addon_host.has_active_toasts() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    /// Floating Command Palette modal (`View > Command Palette…`, `F1` / `Ctrl+Shift+K`).
    pub fn command_palette_ui(&mut self, ctx: &egui::Context) {
        if !self.ui.command_palette.open {
            return;
        }
        let addon_cmds = self.ui.addon_host.commands();
        let addon_panels = self.ui.addon_host.panels();
        let items = crate::addons::palette::build_palette_items(
            &mut self.ui.shortcuts,
            &addon_cmds,
            &addon_panels,
        );
        if let Some(action) = self.ui.command_palette.show(ctx, &items) {
            match action {
                crate::addons::palette::PaletteAction::BuiltinUi(id) => {
                    self.ui_action(ctx, id);
                }
                crate::addons::palette::PaletteAction::BuiltinEditor(id) => {
                    self.run_action(id);
                }
                crate::addons::palette::PaletteAction::AddonCommand(full_id) => {
                    if let Err(err) = self.ui.addon_host.invoke_command(&full_id) {
                        self.warn(err);
                    }
                    self.apply_addon_doc_commands();
                }
                crate::addons::palette::PaletteAction::AddonPanel(panel_id) => {
                    let tab = Tab::Addon(crate::addons::intern_panel_id(&panel_id));
                    self.ui.panel_requests.push((tab, None));
                }
            }
        }
    }

    /// Standalone permission consent modal for user programmable addons awaiting review.
    pub fn addon_permissions_ui(&mut self, ctx: &egui::Context) {
        // When Manage Addons is open, the user reviews permissions inline inside the inspector.
        if self.ui.manage_addons.open {
            return;
        }
        let Some(prompt) = self.ui.addon_host.current_permission_prompt().cloned() else {
            return;
        };
        if let Some(decision) = crate::addons::permissions::show_permission_modal(ctx, &prompt) {
            match decision {
                crate::addons::permissions::PromptDecision::Allow => {
                    crate::addons::permissions::allow_addon(&prompt.addon_id, &prompt.requested);
                }
                crate::addons::permissions::PromptDecision::Deny => {
                    crate::addons::permissions::deny_addon(&prompt.addon_id, &prompt.requested);
                }
                crate::addons::permissions::PromptDecision::Dismiss => {
                    self.ui.addon_host.dismiss_permission_prompt(&prompt.addon_id);
                }
            }
        }
    }

    /// Renders open custom addon modal dialogs (`rustudio.ui.register_modal` / `open_modal`).
    pub fn addon_modals_ui(&mut self, ctx: &egui::Context) {
        self.ui.addon_host.render_modals(ctx);
        self.apply_addon_doc_commands();
    }

    /// Renders non-blocking addon notification toasts (`rustudio.notify`).
    pub fn addon_toasts_ui(&mut self, ctx: &egui::Context) {
        let toasts = self.ui.addon_host.active_toasts();
        crate::addons::host::show_toasts_overlay(ctx, toasts);
    }

    /// Help > Send Debug Report… modal and Desktop unseen-crash notice banner.
    pub fn debug_report_ui(&mut self, ctx: &egui::Context) {
        self.ui.debug_report.show(ctx, &self.game.log);
    }

    /// File > About rustudio.
    pub fn about_ui(&mut self, ctx: &egui::Context) {
        if !self.ui.about {
            return;
        }
        let mut open = true;
        let mut close_clicked = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let win_w = (ctx.content_rect().width() - 24.0).clamp(280.0, 380.0);
        egui::Window::new("About rustudio")
            .id(egui::Id::new("about_rustudio_modal"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(win_w)
            .max_width(win_w)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.set_width((win_w - 32.0).max(220.0));
                ui.vertical_centered(|ui| {
                    ui.add_space(4.0);
                    crate::icons::logo(ui, 64.0);
                    ui.add_space(10.0);

                    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
                    let title_font = egui::FontId::proportional(20.0);
                    let pill_font = egui::FontId::proportional(11.5);
                    let title_w = ui.fonts_mut(|f| {
                        f.layout_no_wrap("rustudio".into(), title_font.clone(), theme::text())
                            .size()
                            .x
                    });
                    let pill_w = ui.fonts_mut(|f| {
                        f.layout_no_wrap(ver.clone(), pill_font.clone(), theme::text())
                            .size()
                            .x
                    }) + 14.0;
                    let row_w = title_w + 8.0 + pill_w;
                    let lead = ((ui.available_width() - row_w) * 0.5).max(0.0);
                    ui.horizontal(|ui| {
                        ui.add_space(lead);
                        ui.label(
                            RichText::new("rustudio")
                                .size(20.0)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(2.0);
                        let pill_text = if theme::is_dark() {
                            theme::selection_text()
                        } else {
                            theme::text()
                        };
                        egui::Frame::new()
                            .fill(theme::select_bg())
                            .stroke(egui::Stroke::new(1.0, theme::select().gamma_multiply(0.55)))
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(egui::Margin::symmetric(7, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(&ver)
                                        .size(11.5)
                                        .strong()
                                        .color(pill_text),
                                );
                            });
                    });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("A native editor for Roblox places.")
                            .size(13.0)
                            .color(theme::text()),
                    );
                    ui.label(
                        RichText::new("Independent open-source project — not made by Roblox.")
                            .small()
                            .color(theme::text_dim()),
                    );
                });

                ui.add_space(14.0);

                egui::Frame::new()
                    .fill(theme::faint_bg())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .corner_radius(egui::CornerRadius::same(5))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::Grid::new("about_rustudio_credits")
                            .num_columns(2)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("Icons").small().strong().color(theme::text_dim()));
                                ui.label(RichText::new("Tabler Icons (MIT License)").small().color(theme::text()));
                                ui.end_row();

                                ui.label(RichText::new("Runtime").small().strong().color(theme::text_dim()));
                                ui.label(RichText::new("Luau, wgpu, egui, rbx-dom").small().color(theme::text()));
                                ui.end_row();

                                ui.label(RichText::new("Credits").small().strong().color(theme::text_dim()));
                                ui.vertical(|ui| {
                                    ui.label(RichText::new("Third-party notices & licenses in CREDITS.md").small().color(theme::text()));
                                    ui.collapsing("Font licenses", |ui| {
                                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                                            ui.label(rustudio_engine::fallback::FONT_NOTICES);
                                        });
                                    });
                                });
                                ui.end_row();
                            });
                    });

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new("Close").min_size(Vec2::new(78.0, 26.0)))
                        .clicked()
                    {
                        close_clicked = true;
                    }
                });
            });
        self.ui.about = open && !close_clicked;
    }

    /// True when `save_roblox` / `publish` can overwrite the currently linked
    /// cloud place directly. Returns `false` for unlinked places, built-in or
    /// Start Page template places, or places owned by a different Roblox user
    /// when not in a live Team Create session (routing instead to "Publish As").
    pub(crate) fn can_direct_publish_cloud(&self) -> bool {
        can_direct_publish_cloud_origin(
            self.game.doc.cloud.as_ref(),
            self.live_team_create_ids().is_some(),
            self.game.account.user_id(),
        )
    }
}

fn can_direct_publish_cloud_origin(
    cloud: Option<&rustudio_account::CloudOrigin>,
    live_team_create: bool,
    current_user_id: Option<u64>,
) -> bool {
    if live_team_create {
        return true;
    }
    let Some(cloud) = cloud else {
        return false;
    };
    if crate::start_page::templates::is_template_place(cloud.place_id) {
        return false;
    }
    if cloud.creator_type == rustudio_account::CreatorKind::User
        && cloud.creator_id != 0
        && current_user_id.is_some_and(|uid| uid != cloud.creator_id)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod publish_guard_tests {
    use super::can_direct_publish_cloud_origin;
    use rustudio_account::{CloudOrigin, CreatorKind};

    fn origin(place_id: u64, creator_type: CreatorKind, creator_id: u64) -> CloudOrigin {
        CloudOrigin {
            universe_id: 1,
            place_id,
            version: 1,
            name: "Place".into(),
            experience: "Exp".into(),
            root_place_id: place_id,
            creator_id,
            creator_type,
            creator_name: "Creator".into(),
            team_create: None,
            local_copy: false,
        }
    }

    #[test]
    fn guards_templates_and_other_users_places() {
        // Unlinked -> false
        assert!(!can_direct_publish_cloud_origin(None, false, Some(42)));
        // Live Team Create -> always true
        assert!(can_direct_publish_cloud_origin(None, true, Some(42)));
        // Built-in template place ID -> false even if creator matches
        let tpl = origin(crate::start_page::templates::DEFAULT_PLACE_ID, CreatorKind::User, 42);
        assert!(!can_direct_publish_cloud_origin(Some(&tpl), false, Some(42)));
        // Another user's place -> false
        let foreign = origin(987_654, CreatorKind::User, 999);
        assert!(!can_direct_publish_cloud_origin(Some(&foreign), false, Some(42)));
        // Live Team Create on another user's place -> true
        assert!(can_direct_publish_cloud_origin(Some(&foreign), true, Some(42)));
        // Own user place -> true
        let own = origin(987_654, CreatorKind::User, 42);
        assert!(can_direct_publish_cloud_origin(Some(&own), false, Some(42)));
        // Group place -> true
        let group = origin(987_654, CreatorKind::Group, 777);
        assert!(can_direct_publish_cloud_origin(Some(&group), false, Some(42)));
    }
}

#[cfg(test)]
mod weld_tool_tests {
    use rbx_dom_weak::types::{CFrame, Matrix3, Variant, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    fn add_part(ed: &mut crate::app::Editor, parent: rbx_dom_weak::types::Ref, name: &str, pos: [f32; 3]) -> rbx_dom_weak::types::Ref {
        ed.game.doc.dom.insert(
            parent,
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property("Size", Variant::Vector3(Vector3::new(4.0, 2.0, 4.0)))
                .with_property(
                    "CFrame",
                    Variant::CFrame(CFrame::new(
                        Vector3::new(pos[0], pos[1], pos[2]),
                        Matrix3::identity(),
                    )),
                ),
        )
    }

    #[test]
    fn weld_tool_matches_studio_constraint_tool_behavior() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        ed.builtin_tools.plugins_enabled = false;
        let ws = ed.game.doc.workspace().unwrap();
        let a = add_part(ed, ws, "PartA", [0.0, 1.0, 0.0]);
        let b = add_part(ed, ws, "PartB", [4.0, 1.0, 0.0]); // touches PartA
        let c = add_part(ed, ws, "PartC", [20.0, 1.0, 0.0]); // separated

        // 0 parts selected -> Weld is STILL enabled (not greyed out) and enters placement mode waiting for Part0.
        ed.game.doc.selection.clear();
        assert_eq!(ed.action_state("weld"), (true, Some(false)));
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, Some(None));
        assert_eq!(ed.action_state("weld"), (true, Some(true)));

        // Clicking Weld again cancels placement mode.
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, None);
        assert_eq!(ed.action_state("weld"), (true, Some(false)));

        // 1 BasePart selected -> enters placement mode with Part0 pre-selected (ConstraintToolModel._initSelectionHighlight).
        ed.game.doc.selection = vec![a];
        assert_eq!(ed.action_state("weld"), (true, Some(false)));
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, Some(Some(a)));
        assert_eq!(ed.action_state("weld"), (true, Some(true)));
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, None);

        // Exactly 2 BaseParts selected -> welds immediately even if separated, without entering placement mode.
        ed.game.doc.selection = vec![a, c];
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, None);
        assert_eq!(ed.game.doc.selection.len(), 1);
        let w = ed.game.doc.selection[0];
        assert_eq!(ed.game.doc.class_of(w).as_deref(), Some("WeldConstraint"));
        assert_eq!(ed.game.doc.prop(w, "Part0"), Some(Variant::Ref(a)));
        assert_eq!(ed.game.doc.prop(w, "Part1"), Some(Variant::Ref(c)));

        // 3 BaseParts selected (PartA touches PartB, PartC is far) -> welds touching pair (A, B) immediately.
        ed.game.doc.selection = vec![a, b, c];
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, None);
        assert_eq!(ed.game.doc.selection.len(), 1);
        let ab = ed.game.doc.selection[0];
        assert_eq!(ed.game.doc.class_of(ab).as_deref(), Some("WeldConstraint"));
        assert_eq!(ed.game.doc.prop(ab, "Part0"), Some(Variant::Ref(a)));
        assert_eq!(ed.game.doc.prop(ab, "Part1"), Some(Variant::Ref(b)));

        // 1 Model with 2 touching parts -> batch-welds touching pair immediately without entering placement mode.
        let model = ed.game.doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("M"));
        let m1 = add_part(ed, model, "M1", [0.0, 10.0, 0.0]);
        let m2 = add_part(ed, model, "M2", [4.0, 10.0, 0.0]);
        ed.game.doc.selection = vec![model];
        ed.trigger_weld_tool();
        assert_eq!(ed.weld_place, None);
        assert_eq!(ed.game.doc.selection.len(), 1);
        let mw = ed.game.doc.selection[0];
        assert_eq!(ed.game.doc.class_of(mw).as_deref(), Some("WeldConstraint"));
        assert_eq!(ed.game.doc.prop(mw, "Part0"), Some(Variant::Ref(m1)));
        assert_eq!(ed.game.doc.prop(mw, "Part1"), Some(Variant::Ref(m2)));
    }

    #[test]
    fn constraint_falls_back_to_native_when_builtin_plugins_enabled_but_unloaded() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        // Simulates web / mobile / desktop without Roblox Studio installed,
        // where the user toggled Built-in Plugins ON in settings.
        ed.builtin_tools.plugins_enabled = true;
        assert!(!ed.has_roblox_constraint_tool());

        let ws = ed.game.doc.workspace().unwrap();
        let a = add_part(ed, ws, "PartA", [0.0, 2.0, 0.0]);
        let b = add_part(ed, ws, "PartB", [8.0, 2.0, 0.0]);
        ed.game.scene.sync(&mut ed.game.doc);
        ed.game.doc.selection = vec![a, b];

        assert_eq!(ed.action_state("constraint"), (true, None));
        assert_eq!(ed.action_state("constraint_menu"), (true, None));
        assert_eq!(ed.action_state("constraint:HingeConstraint"), (true, None));
        assert_eq!(ed.action_state("attachment"), (true, None));
        assert_eq!(ed.action_state("weld"), (true, Some(false)));

        ed.ui_action(&ctx, "constraint:HingeConstraint");
        assert_eq!(ed.game.doc.selection.len(), 1);
        assert_eq!(
            ed.game.doc.class_of(ed.game.doc.selection[0]).as_deref(),
            Some("HingeConstraint")
        );
    }

    #[test]
    fn wireframe_action_is_enabled_and_toggles() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        assert_eq!(ed.action_state("wireframe"), (true, Some(false)));
        ed.ui_action(&ctx, "wireframe");
        assert_eq!(ed.action_state("wireframe"), (true, Some(true)));
        assert!(ed.show_wireframe);
        ed.ui_action(&ctx, "wireframe");
        assert_eq!(ed.action_state("wireframe"), (true, Some(false)));
        assert!(!ed.show_wireframe);
    }

    #[test]
    fn focus_selection_switches_camera_to_orbit_mode() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let p = add_part(ed, ws, "Target", [12.0, 5.0, -8.0]);
        ed.game.doc.selection = vec![p];
        assert_eq!(ed.game.cam.mode, rustudio_render::camera::CameraMode::Fly);
        ed.focus_selection();
        assert_eq!(ed.game.cam.mode, rustudio_render::camera::CameraMode::Orbit);
        assert!((ed.game.cam.focus - glam::Vec3::new(12.0, 5.0, -8.0)).length() < 1e-3);
    }
}
