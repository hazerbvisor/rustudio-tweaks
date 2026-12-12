//! Customizable keyboard shortcuts for built-in Studio actions (and, on
//! desktop, plugin actions via `plugin_host::ui_shortcuts`).
//!
//! Works on both native desktop (`<config>/rustudio/shortcuts.json`) and Web
//! (`wasm32`, persisted in `localStorage` under `rustudio.shortcuts.v1`).
//!
//! File > Customize Shortcuts opens the "Keyboard and Mouse" dialog, listing
//! every built-in action (menus + viewport/editor/tool shortcuts) and any
//! loaded plugin actions/buttons so the user can inspect, search, rebind,
//! unbind, or restore defaults.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use egui::{Key, KeyboardShortcut, Modifiers, RichText};

use crate::app::Editor;
use crate::studio_ui::{shortcut_label, MENUS, M};
use rustudio_engine::theme;

#[cfg(target_arch = "wasm32")]
const WEB_STORAGE_KEY: &str = "rustudio.shortcuts.v1";

/// Scope in which a built-in shortcut is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutScope {
    /// Fires even while a text field or Script Editor has focus (Play / Run / Stop).
    Global,
    /// Fires in the Studio workspace / menus / viewport when no text input is focused.
    Workspace,
    /// Fires inside a focused Script Editor tab.
    ScriptEditor,
}

impl ShortcutScope {
    pub const fn label(self) -> &'static str {
        match self {
            ShortcutScope::Global => "Global",
            ShortcutScope::Workspace => "Workspace",
            ShortcutScope::ScriptEditor => "Script Editor",
        }
    }
}

/// One built-in action that can have a keyboard shortcut.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinAction {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Primary default shortcut in canonical text (`"Ctrl+D"`, `"F5"`, `"1"`, or `""`).
    pub default_shortcut: &'static str,
    /// Secondary default shortcuts active only while the action is NOT overridden.
    pub alt_defaults: &'static [&'static str],
    /// Where this shortcut is active.
    pub scope: ShortcutScope,
    /// True if the shortcut fires even while a text field / Script Editor has focus
    /// (Play / Run / Stop).
    pub global: bool,
    /// True if triggered via `Editor::run_action` (viewport/editor commands) rather
    /// than `Editor::ui_action` (menu/ribbon commands).
    pub editor_action: bool,
}

/// Built-in Script Editor actions (previously hardcoded in `script_editor/edit_ops.rs`).
const SCRIPT_EDITOR_ACTIONS: &[BuiltinAction] = &[
    BuiltinAction {
        id: "script.find",
        name: "Script: Find",
        description: "Open Find bar in the active Script Editor tab",
        default_shortcut: "Ctrl+F",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.find_in_all",
        name: "Script: Find in All Scripts",
        description: "Open Find in All Scripts window",
        default_shortcut: "Ctrl+Shift+F",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.replace",
        name: "Script: Find and Replace",
        description: "Open Find and Replace bar in the active Script Editor tab",
        default_shortcut: "Ctrl+H",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.goto_line",
        name: "Script: Go to Line",
        description: "Jump to a specific line number in the active script",
        default_shortcut: "Ctrl+G",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.close_tab",
        name: "Script: Close Tab",
        description: "Close the active Script Editor tab",
        default_shortcut: "Ctrl+W",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.next_tab",
        name: "Script: Next Tab",
        description: "Cycle to the next open Script Editor tab",
        default_shortcut: "Ctrl+Tab",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.goto_definition",
        name: "Script: Go to Definition",
        description: "Jump to the definition of the symbol under the cursor",
        default_shortcut: "F12",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.toggle_comment",
        name: "Script: Toggle Line Comment",
        description: "Toggle `--` line comments on the current line or selection",
        default_shortcut: "Ctrl+/",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.move_line_up",
        name: "Script: Move Line Up",
        description: "Move the current line or selection up by one line",
        default_shortcut: "Alt+Up",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.move_line_down",
        name: "Script: Move Line Down",
        description: "Move the current line or selection down by one line",
        default_shortcut: "Alt+Down",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.duplicate_line_up",
        name: "Script: Duplicate Line Up",
        description: "Duplicate the current line or selection above",
        default_shortcut: "Shift+Alt+Up",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.duplicate_line_down",
        name: "Script: Duplicate Line Down",
        description: "Duplicate the current line or selection below",
        default_shortcut: "Shift+Alt+Down",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.outdent",
        name: "Script: Outdent Lines",
        description: "Remove one indentation level from the current line or selection",
        default_shortcut: "Shift+Tab",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.select_next_occurrence",
        name: "Script: Select Word / Next Occurrence",
        description: "Select word under cursor or jump to the next matching occurrence",
        default_shortcut: "Ctrl+D",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "script.format_document",
        name: "Script: Format Document",
        description: "Format the active script using the highest-priority enabled formatter addon",
        default_shortcut: "Shift+Alt+F",
        alt_defaults: &[],
        scope: ShortcutScope::ScriptEditor,
        global: false,
        editor_action: false,
    },
];

/// Extra built-in editor/viewport/tool shortcuts not defined (or without their
/// shortcut) in `studio_ui::MENUS`.
const EDITOR_ACTIONS: &[BuiltinAction] = &[
    BuiltinAction {
        id: "tool_select",
        name: "Select Tool",
        description: "Switch to the Select tool",
        default_shortcut: "1",
        alt_defaults: &["Ctrl+1"],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "tool_move",
        name: "Move Tool",
        description: "Switch to the Move tool",
        default_shortcut: "2",
        alt_defaults: &["Ctrl+2"],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "tool_scale",
        name: "Scale Tool",
        description: "Switch to the Scale tool",
        default_shortcut: "3",
        alt_defaults: &["Ctrl+3"],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "tool_rotate",
        name: "Rotate Tool",
        description: "Switch to the Rotate tool",
        default_shortcut: "4",
        alt_defaults: &["Ctrl+4"],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "focus",
        name: "Focus Selection",
        description: "Frame the camera on the selected objects (Zoom to)",
        default_shortcut: "F",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "rename",
        name: "Rename",
        description: "Rename the selected instance in Explorer",
        default_shortcut: "F2",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "toggle_space",
        name: "Toggle Local Space",
        description: "Switch between World and Local transform space",
        default_shortcut: "Ctrl+L",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "rotate_selection",
        name: "Rotate Selection",
        description: "Rotate selected parts 90° around Y",
        default_shortcut: "Ctrl+R",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "tilt_selection",
        name: "Tilt Selection",
        description: "Tilt selected parts 90°",
        default_shortcut: "Ctrl+T",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "focus_explorer_search",
        name: "Search Explorer",
        description: "Focus the Explorer search field",
        default_shortcut: "Ctrl+Shift+X",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "focus_props_filter",
        name: "Filter Properties",
        description: "Focus the Properties search filter",
        default_shortcut: "Ctrl+Shift+P",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: true,
    },
    BuiltinAction {
        id: "union",
        name: "Union",
        description: "Combine selected parts into a UnionOperation",
        default_shortcut: "Ctrl+Shift+G",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "intersect",
        name: "Intersect",
        description: "Keep only the overlapping volume of selected parts",
        default_shortcut: "Ctrl+Shift+I",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "negate",
        name: "Negate",
        description: "Negate selected parts into cutters (or un-negate)",
        default_shortcut: "Ctrl+Shift+N",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: false,
    },
    BuiltinAction {
        id: "separate",
        name: "Separate",
        description: "Separate selected unions or negative parts back into source parts",
        default_shortcut: "Ctrl+Shift+U",
        alt_defaults: &[],
        scope: ShortcutScope::Workspace,
        global: false,
        editor_action: false,
    },
];

/// Full deduplicated catalog of built-in actions (editor/tool actions + all
/// `studio_ui::MENUS` entries).
pub fn builtin_actions() -> &'static [BuiltinAction] {
    static CATALOG: std::sync::OnceLock<Vec<BuiltinAction>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(build_catalog)
}

fn build_catalog() -> Vec<BuiltinAction> {
    let mut out: Vec<BuiltinAction> = EDITOR_ACTIONS.to_vec();
    out.extend_from_slice(SCRIPT_EDITOR_ACTIONS);
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    out.push(BuiltinAction {
        id: "exit_viewport_fullscreen",
        name: "Exit Viewport Fullscreen",
        description: "Restore the Studio layout (Escape in Edit mode; in Play mode Escape goes to the game)",
        default_shortcut: "Escape",
        alt_defaults: &[],
        scope: ShortcutScope::Global,
        global: true,
        editor_action: false,
    });
    let mut seen: HashSet<&'static str> = out.iter().map(|a| a.id).collect();

    fn walk(
        menu_title: &'static str,
        items: &'static [M],
        seen: &mut HashSet<&'static str>,
        out: &mut Vec<BuiltinAction>,
    ) {
        for m in items {
            match m {
                M::I(label, sc, action) => {
                    if !seen.insert(*action) {
                        continue;
                    }
                    let (default_shortcut, alt_defaults, global, editor_action) = match *action {
                        "test" => ("F5", &[][..], true, false),
                        "server_clients" => ("F7", &[][..], true, false),
                        "run" => ("F8", &[][..], true, false),
                        "stop" => ("Shift+F5", &[][..], true, false),
                        "command_palette" => ("F1", &["Ctrl+Shift+K"][..], true, false),
                        // Ctrl+S saves to Roblox when cloud-linked, else local file.
                        "save" => ("Ctrl+S", &[][..], false, true),
                        "insert_object" => ("Ctrl+I", &[][..], false, true),
                        "redo" => ("Ctrl+Y", &["Ctrl+Shift+Z"][..], false, false),
                        "delete" => {
                            #[cfg(target_os = "macos")]
                            let alts: &'static [&'static str] = &["Backspace"];
                            #[cfg(not(target_os = "macos"))]
                            let alts: &'static [&'static str] = &[];
                            ("Del", alts, false, true)
                        }
                        "cut" | "copy" | "paste" | "paste_into" => (*sc, &[][..], false, true),
                        _ => (*sc, &[][..], false, false),
                    };
                    let description = match *action {
                        "save" => "Save place (cloud when linked, else file)",
                        "insert_object" => "Open Insert Object popup",
                        "command_palette" => "Open the Command Palette for Studio and addon commands",
                        _ => menu_description(menu_title, label),
                    };
                    out.push(BuiltinAction {
                        id: *action,
                        name: *label,
                        description,
                        default_shortcut,
                        alt_defaults,
                        scope: if global {
                            ShortcutScope::Global
                        } else {
                            ShortcutScope::Workspace
                        },
                        global,
                        editor_action,
                    });
                }
                M::Sub(_, sub) => walk(menu_title, sub, seen, out),
                M::S => {}
            }
        }
    }

    for (title, items) in MENUS {
        walk(title, items, &mut seen, &mut out);
    }
    out
}

fn menu_description(menu_title: &'static str, label: &'static str) -> &'static str {
    // Keep descriptions concise and non-allocating; fall back to label when
    // menu title is obvious, otherwise keep label.
    let _ = menu_title;
    label
}

pub fn lookup_builtin(id: &str) -> Option<&'static BuiltinAction> {
    builtin_actions().iter().find(|a| a.id == id)
}

/// Canonical shortcut text from egui modifiers + key (e.g. `"Ctrl+Alt+J"`, `"Shift+F5"`, `"Del"`).
pub fn format_shortcut(m: Modifiers, k: Key) -> String {
    let mut s = String::new();
    if m.command || m.ctrl {
        s.push_str("Ctrl+");
    }
    if m.alt {
        s.push_str("Alt+");
    }
    if m.shift {
        s.push_str("Shift+");
    }
    let key_name = match k {
        Key::Delete => "Del",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::Plus => "Plus",
        Key::Equals => "=",
        Key::Minus => "-",
        Key::Slash => "/",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backslash => "\\",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Semicolon => ";",
        Key::Quote => "'",
        Key::Backtick => "`",
        other => other.name(),
    };
    s.push_str(key_name);
    s
}

/// Parses shortcut text (`"Ctrl+Shift+V"`, `"Alt+P"`, `"F5"`, `"Del"`, `"1"`, `"Ctrl+="`, etc.)
/// into an `egui::KeyboardShortcut`.
pub fn parse_shortcut(s: &str) -> Option<KeyboardShortcut> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split('+').collect();
    let (key, mods) = (parts.last().copied().unwrap_or(""), &parts[..parts.len() - 1]);
    let mut m = Modifiers::NONE;
    for p in mods {
        match p.trim() {
            "Ctrl" | "Cmd" | "Command" | "Meta" => m = m | Modifiers::COMMAND,
            "Shift" => m = m | Modifiers::SHIFT,
            "Alt" | "Option" => m = m | Modifiers::ALT,
            _ => return None,
        }
    }
    let k = match key.trim() {
        "Del" | "Delete" => Key::Delete,
        "Up" | "ArrowUp" => Key::ArrowUp,
        "Down" | "ArrowDown" => Key::ArrowDown,
        "Left" | "ArrowLeft" => Key::ArrowLeft,
        "Right" | "ArrowRight" => Key::ArrowRight,
        "Tab" => Key::Tab,
        "Enter" | "Return" => Key::Enter,
        "Esc" | "Escape" => Key::Escape,
        "Space" => Key::Space,
        "Plus" => Key::Plus,
        "=" | "Equals" => Key::Equals,
        "-" | "Minus" => Key::Minus,
        "/" | "Slash" => Key::Slash,
        "]" | "CloseBracket" => Key::CloseBracket,
        "[" | "OpenBracket" => Key::OpenBracket,
        "\\" | "Backslash" => Key::Backslash,
        "," | "Comma" => Key::Comma,
        "." | "Period" => Key::Period,
        ";" | "Semicolon" => Key::Semicolon,
        "'" | "Quote" => Key::Quote,
        "`" | "Backtick" => Key::Backtick,
        other => Key::from_name(other)?,
    };
    Some(KeyboardShortcut::new(m, k))
}

/// Canonicalizes a shortcut string for equality/conflict comparisons.
pub fn normalize_shortcut(s: &str) -> Option<String> {
    let ks = parse_shortcut(s)?;
    Some(format_shortcut(ks.modifiers, ks.logical_key))
}

fn modifier_count(ks: KeyboardShortcut) -> u8 {
    ks.modifiers.command as u8 + ks.modifiers.shift as u8 + ks.modifiers.alt as u8
}

#[cfg(not(target_arch = "wasm32"))]
pub fn file() -> PathBuf {
    if let Some(p) = std::env::var_os("RUSTUDIO_SHORTCUTS") {
        return PathBuf::from(p);
    }
    rustudio_core::paths::config().join("rustudio").join("shortcuts.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditTarget {
    Builtin(&'static str),
    Addon(String),
    Plugin(String),
}

const ADDON_OVERRIDE_PREFIX: &str = "addon:";

fn addon_override_key(full_cmd_id: &str) -> String {
    format!("{ADDON_OVERRIDE_PREFIX}{full_cmd_id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FilterMode {
    #[default]
    All,
    Bound,
    Modified,
}

/// User overrides for built-in shortcuts, plus transient UI state for the
/// "Keyboard and Mouse" dialog.
#[derive(Default)]
pub struct ShortcutBindings {
    /// Action ID -> custom shortcut text (`""` = explicitly unbound).
    /// Absent key means "use active addon keymap preset, else built-in default".
    /// Loaded lazily on first use.
    overrides: Option<BTreeMap<String, String>>,
    /// Cached sorted list of `(shortcut, action_id)` for workspace actions
    /// (most modifiers first). Rebuilt whenever `overrides` or active addon keymap changes.
    cached_non_global: Option<Vec<(KeyboardShortcut, &'static str)>>,
    /// Cached sorted list of `(shortcut, action_id)` for global actions
    /// (Play / Run / Stop).
    cached_global: Option<Vec<(KeyboardShortcut, &'static str)>>,
    /// Cached sorted list of `(shortcut, action_id)` for Script Editor actions.
    cached_script_editor: Option<Vec<(KeyboardShortcut, &'static str)>>,
    /// Last `crate::addons::keymap_rev()` observed when building the caches.
    cached_keymap_rev: u64,
    // --- Dialog state ---
    search: String,
    filter: FilterMode,
    editing: Option<EditTarget>,
    draft_builtin: Option<BTreeMap<String, String>>,
    draft_plugin: Option<BTreeMap<String, String>>,
    #[cfg(target_arch = "wasm32")]
    web_recording_sent: bool,
}

impl ShortcutBindings {
    fn ensure_loaded(&mut self) -> &mut BTreeMap<String, String> {
        if self.overrides.is_none() {
            let loaded = load_overrides();
            self.overrides = Some(loaded);
            self.invalidate_cache();
            self.sync_web_hooks();
        }
        self.overrides.as_mut().expect("initialized above")
    }

    fn invalidate_cache(&mut self) {
        self.cached_non_global = None;
        self.cached_global = None;
        self.cached_script_editor = None;
    }

    fn check_keymap_rev(&mut self) {
        let rev = crate::addons::keymap_rev();
        if rev != self.cached_keymap_rev {
            self.invalidate_cache();
        }
    }

    fn rebuild_cache(&mut self) {
        let rev = crate::addons::keymap_rev();
        let addon_keymap = crate::addons::active_keymap_bindings();
        self.rebuild_cache_with_addon_keymap(&addon_keymap);
        self.cached_keymap_rev = rev;
    }

    /// Rebuilds shortcut caches using precedence:
    /// `User overrides (shortcuts.json)` > `Active Addon Keymap` > `Built-in Defaults`.
    fn rebuild_cache_with_addon_keymap(&mut self, addon_keymap: &BTreeMap<String, Vec<String>>) {
        let overrides = self.ensure_loaded().clone();
        let mut global = Vec::new();
        let mut non_global = Vec::new();
        let mut script_editor = Vec::new();

        for a in builtin_actions() {
            let target = match a.scope {
                ShortcutScope::Global => &mut global,
                ShortcutScope::Workspace => &mut non_global,
                ShortcutScope::ScriptEditor => &mut script_editor,
            };
            if let Some(custom) = overrides.get(a.id) {
                // 1. User override (empty string = explicitly unbound).
                if let Some(ks) = parse_shortcut(custom) {
                    target.push((ks, a.id));
                }
            } else if let Some(preset_list) = addon_keymap.get(a.id) {
                // 2. Active addon keymap preset (empty list = explicitly unbound).
                for sc in preset_list {
                    if let Some(ks) = parse_shortcut(sc) {
                        target.push((ks, a.id));
                    }
                }
            } else {
                // 3. Built-in defaults.
                if let Some(ks) = parse_shortcut(a.default_shortcut) {
                    target.push((ks, a.id));
                }
                for alt in a.alt_defaults {
                    if let Some(ks) = parse_shortcut(alt) {
                        target.push((ks, a.id));
                    }
                }
            }
        }

        // Most modifiers first so e.g. Ctrl+Shift+V beats Ctrl+V and Shift+F5 beats F5.
        let sort_key = |entry: &(KeyboardShortcut, &'static str)| std::cmp::Reverse(modifier_count(entry.0));
        global.sort_by_key(sort_key);
        non_global.sort_by_key(sort_key);
        script_editor.sort_by_key(sort_key);

        self.cached_global = Some(global);
        self.cached_non_global = Some(non_global);
        self.cached_script_editor = Some(script_editor);
    }

    /// Active global shortcuts (Play / Run / Stop), most modifiers first.
    pub fn global_bindings(&mut self) -> &[(KeyboardShortcut, &'static str)] {
        self.check_keymap_rev();
        if self.cached_global.is_none() {
            self.rebuild_cache();
        }
        self.cached_global.as_deref().unwrap_or(&[])
    }

    /// Active workspace built-in shortcuts (menus + editor/viewport/tools),
    /// most modifiers first.
    pub fn non_global_bindings(&mut self) -> &[(KeyboardShortcut, &'static str)] {
        self.check_keymap_rev();
        if self.cached_non_global.is_none() {
            self.rebuild_cache();
        }
        self.cached_non_global.as_deref().unwrap_or(&[])
    }

    /// Active Script Editor shortcuts, most modifiers first.
    pub fn script_editor_bindings(&mut self) -> &[(KeyboardShortcut, &'static str)] {
        self.check_keymap_rev();
        if self.cached_script_editor.is_none() {
            self.rebuild_cache();
        }
        self.cached_script_editor.as_deref().unwrap_or(&[])
    }

    /// Returns true if `action_id` has been overridden by the user (either
    /// rebound to another key or explicitly unbound).
    pub fn is_overridden(&mut self, action_id: &str) -> bool {
        self.ensure_loaded().contains_key(action_id)
    }

    /// Returns the effective primary shortcut text for `action_id` (empty if unbound),
    /// following `User overrides > Active Addon Keymap > Built-in Defaults`.
    pub fn effective_shortcut(&mut self, action_id: &str) -> String {
        if let Some(custom) = self.ensure_loaded().get(action_id) {
            return custom.clone();
        }
        let addon_km = crate::addons::active_keymap_bindings();
        if let Some(list) = addon_km.get(action_id) {
            return list.first().cloned().unwrap_or_default();
        }
        lookup_builtin(action_id)
            .map(|a| a.default_shortcut.to_string())
            .unwrap_or_default()
    }

    /// Returns the effective primary shortcut text for an addon command (`""` if unbound),
    /// honoring `User override > Command default shortcut`.
    pub fn effective_addon_command_shortcut(
        &mut self,
        full_cmd_id: &str,
        default_shortcut: &str,
    ) -> String {
        let key = addon_override_key(full_cmd_id);
        if let Some(custom) = self.ensure_loaded().get(&key) {
            return custom.clone();
        }
        default_shortcut.to_string()
    }

    /// Active shortcuts for registered programmable addon commands, ordered
    /// most-modifiers-first so multi-modifier combos match before simpler ones.
    pub fn addon_command_bindings(
        &mut self,
        commands: &[crate::addons::host::RegisteredCommand],
    ) -> Vec<(KeyboardShortcut, String)> {
        if commands.is_empty() {
            return Vec::new();
        }
        let overrides = self.ensure_loaded().clone();
        let mut out = Vec::new();
        for cmd in commands {
            let key = addon_override_key(&cmd.full_id);
            let sc_text = overrides
                .get(&key)
                .map(String::as_str)
                .unwrap_or(cmd.shortcut.as_str());
            if let Some(ks) = parse_shortcut(sc_text) {
                out.push((ks, cmd.full_id.clone()));
            }
        }
        out.sort_by_key(|(ks, _)| std::cmp::Reverse(modifier_count(*ks)));
        out
    }

    /// Returns the shortcut text to display in menus/context menus.
    /// When the user or active addon keymap has overridden `action_id`, returns
    /// that binding (or `""` if unbound); otherwise returns `menu_default`
    /// unchanged so unmodified menus keep their exact Studio labels.
    pub fn menu_display_shortcut(&mut self, action_id: &str, menu_default: &str) -> String {
        if let Some(custom) = self.ensure_loaded().get(action_id) {
            return custom.clone();
        }
        let addon_km = crate::addons::active_keymap_bindings();
        if let Some(list) = addon_km.get(action_id) {
            return list.first().cloned().unwrap_or_default();
        }
        menu_default.to_string()
    }

    /// Returns true if a clipboard action (`"copy"`, `"cut"`, `"paste"`,
    /// `"paste_into"`) should still respond to egui's OS clipboard events
    /// (`Event::Copy` / `Event::Cut` / `Event::Paste`).
    pub fn uses_os_clipboard_event(&mut self, action_id: &str) -> bool {
        let Some(custom) = self.ensure_loaded().get(action_id) else {
            return true;
        };
        let Some(default_sc) = lookup_builtin(action_id).map(|a| a.default_shortcut) else {
            return false;
        };
        normalize_shortcut(custom).is_some()
            && normalize_shortcut(custom) == normalize_shortcut(default_sc)
    }

    /// Sets a single built-in override (or removes it when equal to the default)
    /// and persists to disk / `localStorage`.
    pub fn set_override(&mut self, action_id: &str, shortcut: &str) -> Result<(), String> {
        let map = self.ensure_loaded();
        apply_override_entry(map, action_id, shortcut);
        self.invalidate_cache();
        let res = save_overrides(self.ensure_loaded());
        self.sync_web_hooks();
        res
    }

    /// Replaces the entire override map (normalizing away entries that match defaults)
    /// and persists.
    pub fn replace_all(&mut self, raw: BTreeMap<String, String>) -> Result<(), String> {
        let mut clean = BTreeMap::new();
        for (id, sc) in raw {
            apply_override_entry(&mut clean, &id, &sc);
        }
        self.overrides = Some(clean);
        self.invalidate_cache();
        let res = save_overrides(self.ensure_loaded());
        self.sync_web_hooks();
        res
    }

    /// Restores all built-in shortcuts to their defaults and persists.
    pub fn restore_defaults(&mut self) -> Result<(), String> {
        self.replace_all(BTreeMap::new())
    }

    /// Snapshot of current override map.
    pub fn snapshot(&mut self) -> BTreeMap<String, String> {
        self.ensure_loaded().clone()
    }

    /// Syncs custom bindings to `web/index.html` (`window.__rswSetCustomShortcuts`)
    /// so the browser does not hijack user-bound `Ctrl+...` / `Alt+...` / `F1..F11`
    /// combos on Rustudio Web.
    #[cfg(target_arch = "wasm32")]
    fn sync_web_hooks(&mut self) {
        let Some(win) = web_sys::window() else {
            return;
        };
        let Ok(func_val) = js_sys::Reflect::get(&win, &wasm_bindgen::JsValue::from_str("__rswSetCustomShortcuts")) else {
            return;
        };
        let Some(func) = wasm_bindgen::JsCast::dyn_ref::<js_sys::Function>(&func_val) else {
            return;
        };
        let arr = js_sys::Array::new();
        let overrides = self.overrides.clone().unwrap_or_default();
        for sc in overrides.values() {
            let Some(ks) = parse_shortcut(sc) else {
                continue;
            };
            let m = ks.modifiers;
            let is_fn = is_function_key(ks.logical_key);
            // Only intercept combos with Ctrl/Alt or F1..F11 so plain typing is never affected.
            if !(m.command || m.ctrl || m.alt || is_fn) {
                continue;
            }
            let obj = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&obj, &"ctrl".into(), &(m.command || m.ctrl).into());
            let _ = js_sys::Reflect::set(&obj, &"alt".into(), &m.alt.into());
            let _ = js_sys::Reflect::set(&obj, &"shift".into(), &m.shift.into());
            let _ = js_sys::Reflect::set(&obj, &"key".into(), &web_key_name(ks.logical_key).into());
            arr.push(&obj);
        }
        let _ = func.call1(&win, &arr);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn sync_web_hooks(&mut self) {}

    #[cfg(target_arch = "wasm32")]
    fn set_web_recording(&mut self, active: bool) {
        if self.web_recording_sent == active {
            return;
        }
        self.web_recording_sent = active;
        let Some(win) = web_sys::window() else {
            return;
        };
        if let Ok(func_val) = js_sys::Reflect::get(&win, &wasm_bindgen::JsValue::from_str("__rswSetShortcutRecording")) {
            if let Some(func) = wasm_bindgen::JsCast::dyn_ref::<js_sys::Function>(&func_val) {
                let _ = func.call1(&win, &active.into());
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_web_recording(&mut self, _active: bool) {}
}

#[cfg(target_arch = "wasm32")]
fn is_function_key(k: Key) -> bool {
    matches!(
        k,
        Key::F1
            | Key::F2
            | Key::F3
            | Key::F4
            | Key::F5
            | Key::F6
            | Key::F7
            | Key::F8
            | Key::F9
            | Key::F10
            | Key::F11
    )
}

#[cfg(target_arch = "wasm32")]
fn web_key_name(k: Key) -> String {
    match k {
        Key::Delete => "delete".into(),
        Key::Backspace => "backspace".into(),
        Key::Space => " ".into(),
        Key::Enter => "enter".into(),
        Key::Tab => "tab".into(),
        Key::ArrowUp => "arrowup".into(),
        Key::ArrowDown => "arrowdown".into(),
        Key::ArrowLeft => "arrowleft".into(),
        Key::ArrowRight => "arrowright".into(),
        Key::Plus => "+".into(),
        Key::Equals => "=".into(),
        Key::Minus => "-".into(),
        Key::Slash => "/".into(),
        Key::OpenBracket => "[".into(),
        Key::CloseBracket => "]".into(),
        Key::Backslash => "\\".into(),
        Key::Comma => ",".into(),
        Key::Period => ".".into(),
        Key::Semicolon => ";".into(),
        Key::Quote => "'".into(),
        Key::Backtick => "`".into(),
        other => other.name().to_ascii_lowercase(),
    }
}

fn apply_override_entry(map: &mut BTreeMap<String, String>, action_id: &str, shortcut: &str) {
    let trimmed = shortcut.trim();
    let canonical = if trimmed.is_empty() {
        String::new()
    } else if let Some(norm) = normalize_shortcut(trimmed) {
        norm
    } else {
        return;
    };

    if let Some(def) = lookup_builtin(action_id) {
        let def_norm = normalize_shortcut(def.default_shortcut).unwrap_or_default();
        if canonical == def_norm {
            map.remove(action_id);
            return;
        }
    }
    map.insert(action_id.to_string(), canonical);
}

#[cfg(not(target_arch = "wasm32"))]
fn load_overrides() -> BTreeMap<String, String> {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
        .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
fn load_overrides() -> BTreeMap<String, String> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(WEB_STORAGE_KEY).ok().flatten())
        .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
        .unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_overrides(map: &BTreeMap<String, String>) -> Result<(), String> {
    let path = file();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
fn save_overrides(map: &BTreeMap<String, String>) -> Result<(), String> {
    let storage = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| "Browser localStorage is unavailable".to_string())?;
    if map.is_empty() {
        let _ = storage.remove_item(WEB_STORAGE_KEY);
        return Ok(());
    }
    let text = serde_json::to_string(map).map_err(|e| e.to_string())?;
    storage
        .set_item(WEB_STORAGE_KEY, &text)
        .map_err(|_| "Could not write shortcuts to localStorage".to_string())
}

/// One row displayed in the "Keyboard and Mouse" dialog.
struct DialogRow {
    target: EditTarget,
    name: String,
    shortcut: String,
    default_shortcut: String,
    alt_hint: String,
    description: String,
    scope: ShortcutScope,
    badge: Option<&'static str>,
    modified: bool,
    /// False for unimplemented menu stubs so they don't raise false conflict
    /// badges against active shortcuts (e.g. unimplemented Reload Script Ctrl+R
    /// vs Rotate Selection Ctrl+R).
    conflict_active: bool,
}

impl Editor {
    fn build_shortcut_rows(
        &self,
        draft_builtin: &BTreeMap<String, String>,
        draft_plugin: &BTreeMap<String, String>,
    ) -> Vec<DialogRow> {
        let addon_km = crate::addons::active_keymap_bindings();
        let mut rows = Vec::new();
        for a in builtin_actions() {
            let preset_default = addon_km
                .get(a.id)
                .map(|list| list.first().cloned().unwrap_or_default());
            let base_sc = preset_default
                .as_deref()
                .unwrap_or(a.default_shortcut);
            let (shortcut, modified) = match draft_builtin.get(a.id) {
                Some(custom) => {
                    let def_norm = normalize_shortcut(base_sc).unwrap_or_default();
                    let cur_norm = normalize_shortcut(custom).unwrap_or_default();
                    (custom.clone(), cur_norm != def_norm)
                }
                None => (base_sc.to_string(), false),
            };
            let alt_hint = if !modified && preset_default.is_none() && !a.alt_defaults.is_empty() {
                let joined: Vec<String> = a
                    .alt_defaults
                    .iter()
                    .map(|s| shortcut_label(s).into_owned())
                    .collect();
                format!(" (also: {})", joined.join(", "))
            } else {
                String::new()
            };
            let conflict_active =
                modified || a.editor_action || a.global || a.scope == ShortcutScope::ScriptEditor || a.id != "reload_script";
            rows.push(DialogRow {
                target: EditTarget::Builtin(a.id),
                name: a.name.to_string(),
                shortcut,
                default_shortcut: base_sc.to_string(),
                alt_hint,
                description: a.description.to_string(),
                scope: a.scope,
                badge: None,
                modified,
                conflict_active,
            });
        }

        // Programmable addon commands (Desktop & Web).
        for cmd in self.ui.addon_host.commands() {
            let key = addon_override_key(&cmd.full_id);
            let (shortcut, modified) = match draft_builtin.get(&key) {
                Some(custom) => {
                    let def_norm = normalize_shortcut(&cmd.shortcut).unwrap_or_default();
                    let cur_norm = normalize_shortcut(custom).unwrap_or_default();
                    (custom.clone(), cur_norm != def_norm)
                }
                None => (cmd.shortcut.clone(), false),
            };
            rows.push(DialogRow {
                target: EditTarget::Addon(cmd.full_id.clone()),
                name: format!("{}: {}", cmd.category, cmd.title),
                shortcut,
                default_shortcut: cmd.shortcut.clone(),
                alt_hint: String::new(),
                description: cmd.description.clone(),
                scope: ShortcutScope::Workspace,
                badge: Some("Addon"),
                modified,
                conflict_active: true,
            });
        }

        {
            for a in &self.plugin_bar.model.actions {
                let sc = draft_plugin.get(&a.key).cloned().unwrap_or_default();
                let modified = !sc.is_empty();
                rows.push(DialogRow {
                    target: EditTarget::Plugin(a.key.clone()),
                    name: a.text.clone(),
                    shortcut: sc,
                    default_shortcut: String::new(),
                    alt_hint: String::new(),
                    description: a.status_tip.clone(),
                    scope: ShortcutScope::Workspace,
                    badge: Some("Plugin"),
                    modified,
                    conflict_active: true,
                });
            }
            for g in &self.plugin_bar.model.groups {
                if self.is_hidden_from_plugins_tab(g) {
                    continue;
                }
                for b in &g.buttons {
                    let sc = draft_plugin.get(&b.key).cloned().unwrap_or_default();
                    let modified = !sc.is_empty();
                    rows.push(DialogRow {
                        target: EditTarget::Plugin(b.key.clone()),
                        name: b.label.clone(),
                        shortcut: sc,
                        default_shortcut: String::new(),
                        alt_hint: String::new(),
                        description: b.tooltip.clone(),
                        scope: ShortcutScope::Workspace,
                        badge: Some("Plugin"),
                        modified,
                        conflict_active: true,
                    });
                }
            }
        }

        rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
        rows
    }

    /// The "Keyboard and Mouse" window (File > Customize Shortcuts), shared
    /// across Desktop and Web (`wasm32`).
    pub fn customize_shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.plugin_bar.shortcuts.open {
            self.ui.shortcuts.set_web_recording(false);
            return;
        }
        if self.ui.shortcuts.draft_builtin.is_none() {
            let snap = self.ui.shortcuts.snapshot();
            self.ui.shortcuts.draft_builtin = Some(snap);
        }
        if self.ui.shortcuts.draft_plugin.is_none() {
            let snap = self.plugin_bar.shortcuts.snapshot();
            self.ui.shortcuts.draft_plugin = Some(snap);
        }

        let mut draft_builtin = self.ui.shortcuts.draft_builtin.clone().unwrap_or_default();
        let mut draft_plugin = self.ui.shortcuts.draft_plugin.clone().unwrap_or_default();

        let search_id = egui::Id::new("customize_shortcuts_search");

        // Capture next key press when a row is actively recording.
        self.ui.shortcuts.set_web_recording(self.ui.shortcuts.editing.is_some());
        if let Some(target) = self.ui.shortcuts.editing.clone() {
            ctx.memory_mut(|m| m.surrender_focus(search_id));
            let pressed = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((key, mods)) = pressed {
                match key {
                    Key::Escape => {
                        // Cancel capture without changing the binding.
                    }
                    Key::Backspace if !mods.any() => match &target {
                        EditTarget::Builtin(id) => apply_override_entry(&mut draft_builtin, id, ""),
                        EditTarget::Addon(cmd_id) => {
                            let key = addon_override_key(cmd_id);
                            draft_builtin.insert(key, String::new());
                        }
                        EditTarget::Plugin(k) => {
                            draft_plugin.insert(k.clone(), String::new());
                        }
                    },
                    _ => {
                        let text = format_shortcut(mods, key);
                        match &target {
                            EditTarget::Builtin(id) => apply_override_entry(&mut draft_builtin, id, &text),
                            EditTarget::Addon(cmd_id) => {
                                let key = addon_override_key(cmd_id);
                                draft_builtin.insert(key, text);
                            }
                            EditTarget::Plugin(k) => {
                                draft_plugin.insert(k.clone(), text);
                            }
                        }
                    }
                }
                self.ui.shortcuts.editing = None;
                self.ui.shortcuts.set_web_recording(false);
            }
        }

        let rows = self.build_shortcut_rows(&draft_builtin, &draft_plugin);

        // Compute (scope, normalized shortcut) -> list of conflicting action names.
        // Global shortcuts conflict with every scope; Workspace and ScriptEditor only conflict within themselves (or Global).
        let mut by_scope_norm: HashMap<(ShortcutScope, String), Vec<String>> = HashMap::new();
        for r in &rows {
            if !r.conflict_active {
                continue;
            }
            if let Some(norm) = normalize_shortcut(&r.shortcut) {
                if r.scope == ShortcutScope::Global {
                    for sc in [ShortcutScope::Global, ShortcutScope::Workspace, ShortcutScope::ScriptEditor] {
                        by_scope_norm.entry((sc, norm.clone())).or_default().push(r.name.clone());
                    }
                } else {
                    by_scope_norm.entry((r.scope, norm)).or_default().push(r.name.clone());
                }
            }
        }
        let modified_count = rows.iter().filter(|r| r.modified).count();

        let screen = ctx.content_rect();
        let max_w = (screen.width() - 24.0).max(320.0);
        let max_h = (screen.height() - 32.0).max(280.0);
        let win_w = 476.0_f32.min(max_w);
        let win_h = 520.0_f32.min(max_h);
        let def_pos = egui::pos2(
            (screen.center().x - win_w * 0.5).max(screen.min.x + 8.0),
            (screen.center().y - win_h * 0.5).max(screen.min.y + 8.0),
        );

        let mut open = true;
        let mut ok = false;
        let mut cancel = false;
        let mut restore = false;
        let mut pending_clear: Option<EditTarget> = None;
        let mut pending_reset: Option<EditTarget> = None;

        egui::Window::new("Keyboard and Mouse")
            .id(egui::Id::new("customize_shortcuts"))
            .open(&mut open)
            .default_pos(def_pos)
            .default_size([win_w, win_h])
            .min_size([340.0_f32.min(max_w), 260.0_f32.min(max_h)])
            .max_size([max_w, max_h])
            .collapsible(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Keyboard Shortcuts").color(theme::text_dim()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mod_label = if modified_count > 0 {
                            format!("Modified ({modified_count})")
                        } else {
                            "Modified".to_string()
                        };
                        ui.selectable_value(&mut self.ui.shortcuts.filter, FilterMode::Modified, mod_label);
                        ui.selectable_value(&mut self.ui.shortcuts.filter, FilterMode::Bound, "Bound");
                        ui.selectable_value(&mut self.ui.shortcuts.filter, FilterMode::All, "All");
                    });
                });

                ui.add_space(4.0);
                ui.add_enabled_ui(self.ui.shortcuts.editing.is_none(), |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.ui.shortcuts.search)
                            .id(search_id)
                            .hint_text("Search actions or shortcuts…")
                            .desired_width(f32::INFINITY),
                    );
                });

                if self.ui.shortcuts.editing.is_some() {
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new("Press any key combination…  (Backspace to unbind, Esc to cancel)")
                            .small()
                            .color(theme::accent()),
                    );
                }

                ui.add_space(4.0);
                let q = self.ui.shortcuts.search.trim().to_lowercase();
                let filter = self.ui.shortcuts.filter;
                let scroll_h = (ui.available_height() - 38.0).max(120.0);

                egui::ScrollArea::vertical()
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let avail_w = ui.available_width();
                        let shortcut_col_w = 188.0_f32.min((avail_w * 0.44).max(136.0));
                        let action_col_w = (avail_w - shortcut_col_w - 10.0).max(140.0);
                        let btn_w = (shortcut_col_w - 48.0).clamp(92.0, 134.0);

                        egui::Grid::new("shortcut_rows")
                            .num_columns(2)
                            .striped(true)
                            .spacing([10.0, 4.0])
                            .min_col_width(0.0)
                            .show(ui, |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(action_col_w, 18.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.strong("Action");
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    egui::vec2(shortcut_col_w, 18.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.strong("Shortcut");
                                    },
                                );
                                ui.end_row();

                                for r in rows.iter().filter(|r| {
                                    let pass_filter = match filter {
                                        FilterMode::All => true,
                                        FilterMode::Bound => !r.shortcut.is_empty(),
                                        FilterMode::Modified => r.modified,
                                    };
                                    if !pass_filter {
                                        return false;
                                    }
                                    if q.is_empty() {
                                        return true;
                                    }
                                    r.name.to_lowercase().contains(&q)
                                        || r.shortcut.to_lowercase().contains(&q)
                                        || shortcut_label(&r.shortcut).to_lowercase().contains(&q)
                                        || r.description.to_lowercase().contains(&q)
                                }) {
                                    // Column 1: Action name (+ optional source badge)
                                    let name_resp = ui.allocate_ui_with_layout(
                                        egui::vec2(action_col_w, 20.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.set_max_width(action_col_w);
                                            let name_text = if r.modified {
                                                RichText::new(format!("• {}", r.name)).strong()
                                            } else {
                                                RichText::new(&r.name)
                                            };
                                            let lbl = ui.add(egui::Label::new(name_text).truncate());
                                            if let Some(badge) = r.badge {
                                                ui.label(RichText::new(badge).small().color(theme::text_dim()));
                                            }
                                            lbl
                                        },
                                    );
                                    let mut hover_parts = Vec::new();
                                    if !r.description.is_empty() && r.description != r.name {
                                        hover_parts.push(r.description.clone());
                                    }
                                    if !r.alt_hint.is_empty() {
                                        hover_parts.push(r.alt_hint.trim().to_string());
                                    } else if r.modified && !r.default_shortcut.is_empty() {
                                        hover_parts.push(format!(
                                            "Default: {}",
                                            shortcut_label(&r.default_shortcut)
                                        ));
                                    }
                                    if !hover_parts.is_empty() {
                                        name_resp.inner.on_hover_text(hover_parts.join("\n"));
                                    }

                                    // Column 2: Shortcut button + clear/reset controls
                                    let editing = self.ui.shortcuts.editing.as_ref() == Some(&r.target);
                                    let conflicts: Vec<&String> = if r.conflict_active {
                                        normalize_shortcut(&r.shortcut)
                                            .and_then(|n| by_scope_norm.get(&(r.scope, n)))
                                            .map(|names| names.iter().filter(|n| **n != r.name).collect())
                                            .unwrap_or_default()
                                    } else {
                                        Vec::new()
                                    };
                                    let has_conflict = !conflicts.is_empty();

                                    ui.allocate_ui_with_layout(
                                        egui::vec2(shortcut_col_w, 20.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let display = if editing {
                                                RichText::new("Press keys…").color(theme::accent())
                                            } else if r.shortcut.is_empty() {
                                                RichText::new("—").color(theme::text_dim())
                                            } else if has_conflict {
                                                RichText::new(shortcut_label(&r.shortcut).into_owned())
                                                    .color(theme::warn())
                                            } else {
                                                RichText::new(shortcut_label(&r.shortcut).into_owned())
                                            };

                                            let mut resp = ui.add(
                                                egui::Button::new(display)
                                                    .min_size(egui::vec2(btn_w, 0.0))
                                                    .selected(editing),
                                            );
                                            if has_conflict {
                                                let list = conflicts
                                                    .iter()
                                                    .map(|s| s.as_str())
                                                    .collect::<Vec<_>>()
                                                    .join(", ");
                                                resp = resp.on_hover_text(format!("Conflicts with: {list}"));
                                            } else if !editing {
                                                resp = resp.on_hover_text("Click to rebind shortcut");
                                            }
                                            if resp.clicked() || resp.double_clicked() {
                                                self.ui.shortcuts.editing = Some(r.target.clone());
                                                ctx.memory_mut(|m| m.surrender_focus(search_id));
                                            }

                                            if !r.shortcut.is_empty() {
                                                if ui
                                                    .small_button("×")
                                                    .on_hover_text("Unbind shortcut")
                                                    .clicked()
                                                {
                                                    pending_clear = Some(r.target.clone());
                                                }
                                            }
                                            if r.modified {
                                                let tip = if r.default_shortcut.is_empty() {
                                                    "Reset to default (unbound)".to_string()
                                                } else {
                                                    format!("Reset to default ({})", shortcut_label(&r.default_shortcut))
                                                };
                                                if ui.small_button("↺").on_hover_text(tip).clicked() {
                                                    pending_reset = Some(r.target.clone());
                                                }
                                            }
                                        },
                                    );

                                    ui.end_row();
                                }
                            });
                        ui.add_space(6.0);
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Restore Defaults").clicked() {
                        restore = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                        if ui.button("OK").clicked() {
                            ok = true;
                        }
                    });
                });
            });

        if let Some(target) = pending_clear {
            match target {
                EditTarget::Builtin(id) => apply_override_entry(&mut draft_builtin, id, ""),
                EditTarget::Addon(cmd_id) => {
                    draft_builtin.insert(addon_override_key(&cmd_id), String::new());
                }
                EditTarget::Plugin(k) => {
                    draft_plugin.insert(k, String::new());
                }
            }
            self.ui.shortcuts.editing = None;
        }

        if let Some(target) = pending_reset {
            match target {
                EditTarget::Builtin(id) => {
                    draft_builtin.remove(id);
                }
                EditTarget::Addon(cmd_id) => {
                    draft_builtin.remove(&addon_override_key(&cmd_id));
                }
                EditTarget::Plugin(k) => {
                    draft_plugin.insert(k, String::new());
                }
            }
            self.ui.shortcuts.editing = None;
        }

        if restore {
            draft_builtin.clear();
            for v in draft_plugin.values_mut() {
                v.clear();
            }
            self.ui.shortcuts.editing = None;
        }

        self.ui.shortcuts.draft_builtin = Some(draft_builtin.clone());
        self.ui.shortcuts.draft_plugin = Some(draft_plugin.clone());

        if ok {
            if let Err(e) = self.ui.shortcuts.replace_all(draft_builtin) {
                self.warn(format!("Shortcuts could not be saved: {e}"));
            }
            if let Err(e) = self.plugin_bar.shortcuts.apply_and_save(draft_plugin) {
                self.warn(format!("Plugin shortcuts could not be saved: {e}"));
            }
        }

        if ok || cancel || !open {
            self.plugin_bar.shortcuts.open = false;
            self.ui.shortcuts.draft_builtin = None;
            self.ui.shortcuts.draft_plugin = None;
            self.ui.shortcuts.editing = None;
            self.ui.shortcuts.set_web_recording(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_parse_roundtrip_common_keys() {
        let cases = [
            (Modifiers::NONE, Key::F5, "F5"),
            (Modifiers::SHIFT, Key::F5, "Shift+F5"),
            (Modifiers::COMMAND, Key::Z, "Ctrl+Z"),
            (Modifiers::COMMAND | Modifiers::SHIFT, Key::P, "Ctrl+Shift+P"),
            (Modifiers::COMMAND | Modifiers::ALT, Key::J, "Ctrl+Alt+J"),
            (Modifiers::ALT | Modifiers::SHIFT, Key::F, "Alt+Shift+F"),
            (Modifiers::NONE, Key::Num1, "1"),
            (Modifiers::COMMAND, Key::Num2, "Ctrl+2"),
            (Modifiers::NONE, Key::Delete, "Del"),
            (Modifiers::NONE, Key::Backspace, "Backspace"),
            (Modifiers::COMMAND, Key::Equals, "Ctrl+="),
            (Modifiers::COMMAND, Key::Minus, "Ctrl+-"),
            (Modifiers::COMMAND, Key::Slash, "Ctrl+/"),
            (Modifiers::COMMAND, Key::OpenBracket, "Ctrl+["),
            (Modifiers::COMMAND, Key::CloseBracket, "Ctrl+]"),
            (Modifiers::COMMAND, Key::Plus, "Ctrl+Plus"),
            (Modifiers::NONE, Key::Space, "Space"),
        ];
        for (mods, key, expected) in cases {
            let text = format_shortcut(mods, key);
            assert_eq!(text, expected, "format failed for {key:?}");
            let parsed = parse_shortcut(&text).unwrap_or_else(|| panic!("parse failed for {text}"));
            assert_eq!(parsed.logical_key, key, "key mismatch for {text}");
            assert_eq!(parsed.modifiers.command, mods.command || mods.ctrl);
            assert_eq!(parsed.modifiers.alt, mods.alt);
            assert_eq!(parsed.modifiers.shift, mods.shift);
        }
        assert!(parse_shortcut("").is_none());
        assert!(parse_shortcut("Delete").is_some());
        assert_eq!(normalize_shortcut("Delete").as_deref(), Some("Del"));
        assert_eq!(normalize_shortcut("Shift+Ctrl+V").as_deref(), Some("Ctrl+Shift+V"));
    }

    #[test]
    fn catalog_covers_all_menu_and_editor_actions_without_duplicates() {
        let cat = builtin_actions();
        let mut seen = HashSet::new();
        for a in cat {
            assert!(seen.insert(a.id), "duplicate action id in catalog: {}", a.id);
            if !a.default_shortcut.is_empty() {
                assert!(
                    parse_shortcut(a.default_shortcut).is_some(),
                    "default shortcut failed to parse for {}: {}",
                    a.id,
                    a.default_shortcut
                );
            }
            for alt in a.alt_defaults {
                assert!(
                    parse_shortcut(alt).is_some(),
                    "alt shortcut failed to parse for {}: {}",
                    a.id,
                    alt
                );
            }
        }
        for required in [
            "tool_select",
            "tool_move",
            "tool_scale",
            "tool_rotate",
            "focus",
            "rename",
            "toggle_space",
            "rotate_selection",
            "tilt_selection",
            "focus_props_filter",
            "test",
            "run",
            "stop",
            "save",
            "save_as",
            "undo",
            "redo",
            "copy",
            "cut",
            "paste",
            "paste_into",
            "duplicate",
            "delete",
            "group",
            "ungroup",
            "union",
            "intersect",
            "negate",
            "separate",
            "insert_object",
            "customize_shortcuts",
            "command_palette",
        ] {
            assert!(
                lookup_builtin(required).is_some(),
                "missing required action in catalog: {required}"
            );
        }
    }

    #[test]
    fn override_unbind_and_restore_behavior() {
        let mut map = BTreeMap::new();
        // Rebinding to a different key stores the canonical override.
        apply_override_entry(&mut map, "tool_move", "Shift+W");
        assert_eq!(map.get("tool_move").map(String::as_str), Some("Shift+W"));

        // Setting back to the default removes the override entry.
        apply_override_entry(&mut map, "tool_move", "2");
        assert!(!map.contains_key("tool_move"));

        // Explicitly unbinding stores "" so defaults don't re-activate.
        apply_override_entry(&mut map, "focus", "");
        assert_eq!(map.get("focus").map(String::as_str), Some(""));
    }

    #[test]
    fn bindings_order_most_modifiers_first_and_drop_alt_defaults_when_overridden() {
        let mut sb = ShortcutBindings {
            overrides: Some(BTreeMap::new()),
            ..Default::default()
        };
        let globals = sb.global_bindings().to_vec();
        // Shift+F5 (stop) must come before F5 (test).
        let stop_idx = globals.iter().position(|(_, id)| *id == "stop").unwrap();
        let test_idx = globals.iter().position(|(_, id)| *id == "test").unwrap();
        assert!(stop_idx < test_idx);

        // Default tool_move has both "2" and alt "Ctrl+2".
        let ng = sb.non_global_bindings().to_vec();
        let move_count = ng.iter().filter(|(_, id)| *id == "tool_move").count();
        assert_eq!(move_count, 2);

        // Once overridden to "W", only "W" is bound (alt "Ctrl+2" is dropped).
        let mut custom = BTreeMap::new();
        apply_override_entry(&mut custom, "tool_move", "W");
        sb.overrides = Some(custom);
        sb.invalidate_cache();
        let ng2 = sb.non_global_bindings().to_vec();
        let move_keys: Vec<_> = ng2.iter().filter(|(_, id)| *id == "tool_move").collect();
        assert_eq!(move_keys.len(), 1);
        assert_eq!(move_keys[0].0, parse_shortcut("W").unwrap());

        // Clipboard event behavior: default uses OS event; rebound or unbound does not.
        assert!(sb.uses_os_clipboard_event("copy"));
        sb.overrides.as_mut().unwrap().insert("copy".into(), "Alt+C".into());
        assert!(!sb.uses_os_clipboard_event("copy"));
        sb.overrides.as_mut().unwrap().insert("copy".into(), String::new());
        assert!(!sb.uses_os_clipboard_event("copy"));
    }

    #[test]
    fn keymap_precedence_user_overrides_beat_addon_keymap_beat_defaults() {
        let mut addon_km = BTreeMap::new();
        // Addon keymap remaps script.find -> Ctrl+K, unbinds script.close_tab, remaps tool_move -> W
        addon_km.insert("script.find".into(), vec!["Ctrl+K".into()]);
        addon_km.insert("script.close_tab".into(), Vec::new());
        addon_km.insert("tool_move".into(), vec!["W".into()]);

        // User override remaps script.find -> Ctrl+Shift+K (must beat addon keymap's Ctrl+K)
        let mut user_overrides = BTreeMap::new();
        user_overrides.insert("script.find".into(), "Ctrl+Shift+K".into());

        let mut sb = ShortcutBindings {
            overrides: Some(user_overrides),
            ..Default::default()
        };
        sb.rebuild_cache_with_addon_keymap(&addon_km);

        let se = sb.cached_script_editor.as_ref().unwrap();
        let find_keys: Vec<_> = se.iter().filter(|(_, id)| *id == "script.find").collect();
        assert_eq!(find_keys.len(), 1);
        assert_eq!(find_keys[0].0, parse_shortcut("Ctrl+Shift+K").unwrap());

        // Addon keymap explicitly unbound script.close_tab -> no entry.
        assert!(!se.iter().any(|(_, id)| *id == "script.close_tab"));

        // Unmentioned script action keeps built-in default (script.goto_line -> Ctrl+G).
        let goto_keys: Vec<_> = se.iter().filter(|(_, id)| *id == "script.goto_line").collect();
        assert_eq!(goto_keys.len(), 1);
        assert_eq!(goto_keys[0].0, parse_shortcut("Ctrl+G").unwrap());

        // Workspace action remapped by addon keymap (tool_move -> W, dropping default 2 / Ctrl+2).
        let ng = sb.cached_non_global.as_ref().unwrap();
        let move_keys: Vec<_> = ng.iter().filter(|(_, id)| *id == "tool_move").collect();
        assert_eq!(move_keys.len(), 1);
        assert_eq!(move_keys[0].0, parse_shortcut("W").unwrap());

        // ScriptEditor actions must NOT leak into Workspace bindings.
        assert!(!ng.iter().any(|(_, id)| id.starts_with("script.")));
    }

    #[test]
    fn command_palette_and_addon_command_shortcuts_do_not_conflict_with_filter_properties() {
        let palette = lookup_builtin("command_palette").expect("command_palette registered");
        assert_eq!(palette.scope, ShortcutScope::Global);
        assert_eq!(palette.default_shortcut, "F1");
        assert!(palette.alt_defaults.contains(&"Ctrl+Shift+K"));

        let filter_props = lookup_builtin("focus_props_filter").unwrap();
        assert_eq!(filter_props.default_shortcut, "Ctrl+Shift+P");
        assert_ne!(palette.default_shortcut, filter_props.default_shortcut);

        let cmds = vec![crate::addons::host::RegisteredCommand {
            full_id: "acme.kit:run".into(),
            local_id: "run".into(),
            addon_id: "acme.kit".into(),
            addon_name: "Acme Kit".into(),
            title: "Run Tool".into(),
            category: "Acme Kit".into(),
            shortcut: "Alt+Shift+R".into(),
            description: String::new(),
        }];
        let mut sb = ShortcutBindings {
            overrides: Some(BTreeMap::new()),
            ..Default::default()
        };
        let list = sb.addon_command_bindings(&cmds);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, parse_shortcut("Alt+Shift+R").unwrap());
        assert_eq!(list[0].1, "acme.kit:run");

        // User override replaces addon command shortcut; empty string unbinds it.
        sb.overrides
            .as_mut()
            .unwrap()
            .insert(addon_override_key("acme.kit:run"), "Ctrl+Alt+R".into());
        let list2 = sb.addon_command_bindings(&cmds);
        assert_eq!(list2[0].0, parse_shortcut("Ctrl+Alt+R").unwrap());

        sb.overrides
            .as_mut()
            .unwrap()
            .insert(addon_override_key("acme.kit:run"), String::new());
        assert!(sb.addon_command_bindings(&cmds).is_empty());
    }
}
