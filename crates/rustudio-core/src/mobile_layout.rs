//! Customizable, safe-to-share Mobile Studio HUD layout model.
//!
//! Pure data only: every action is a closed enum allowlist (`MobileAction`),
//! every icon is validated against built-in icons, all sizes/offsets are
//! clamped to finite screen-safe bounds, and share codes (`RSTUI1:...`) use
//! size-capped DEFLATE + URL-safe Base64 so importing layouts from other users
//! can never execute code, crash, or lock out the Studio menu.

use std::io::{Read, Write};
use std::path::PathBuf;

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

/// Prefix for compact shareable layout strings.
pub const SHARE_PREFIX: &str = "RSTUI1:";

/// Current schema version.
pub const SCHEMA_VERSION: u32 = 9;

/// Safety caps enforced during import & sanitization.
pub const MAX_SHARE_INPUT_BYTES: usize = 64 * 1024;
pub const MAX_DECOMPRESSED_BYTES: usize = 128 * 1024;
pub const MAX_WIDGETS: usize = 24;
pub const MAX_ITEMS_PER_BAR: usize = 24;
pub const MAX_DROPDOWNS_PER_BAR: usize = 8;
pub const MAX_ITEMS_PER_DROPDOWN: usize = 16;
pub const MAX_NAME_CHARS: usize = 24;

/// Built-in Tabler icon allowlist usable for custom dropdowns and bars.
pub const ALLOWED_CUSTOM_ICONS: &[&str] = &[
    "layout-grid",
    "tools",
    "box",
    "layers-subtract",
    "sparkles",
    "wand",
    "camera",
    "adjustments",
    "folder",
    "bolt",
    "cube",
    "palette",
    "pencil",
    "star",
    "compass",
    "sliders",
    "puzzle",
    "plug",
    "squares-diagonal",
];

/// Closed allowlist of actions that can be placed in any Mobile UI bar or
/// custom dropdown menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MobileAction {
    // Core top bar
    Menu,
    Undo,
    Redo,
    Insert,
    Account,
    // Transform & selection tools
    ToolSelect,
    ToolMove,
    ToolScale,
    ToolRotate,
    ToolTransform,
    BoxSelect,
    MultiSelectAdd,
    GridSnap,
    CycleSnapStep,
    MoveIncrement,
    RotateIncrement,
    PartColor,
    PartMaterial,
    Collisions,
    JoinSurfaces,
    InsertPart,
    LocalSpace,
    Focus,
    ToggleFlyPad,
    // Quick editing actions
    Copy,
    Paste,
    PasteInto,
    Duplicate,
    Delete,
    Anchor,
    Lock,
    Group,
    Ungroup,
    Union,
    Intersect,
    Negate,
    Separate,
    // Drawers / panels
    DrawerExplorer,
    DrawerProps,
    DrawerOutput,
    DrawerToolbox,
    DrawerTerrain,
    DrawerScripts,
    DrawerAnim,
    DrawerBeeAnimate,
    DrawerPlugins,
    DrawerAssets,
    DrawerAssistant,
    DrawerRigs,
    DrawerProfiler,
    DrawerController,
    // View / workflow / file
    AvatarSettings,
    DeviceSimulator,
    ManagePlugins,
    ToggleGrid,
    CustomizeUi,
    Save,
    OpenLocal,
    OpenRoblox,
    SwitchDesktopUi,
}

impl MobileAction {
    pub const ALL: &'static [Self] = &[
        Self::Menu,
        Self::Undo,
        Self::Redo,
        Self::Insert,
        Self::Account,
        Self::ToolSelect,
        Self::ToolMove,
        Self::ToolScale,
        Self::ToolRotate,
        Self::ToolTransform,
        Self::BoxSelect,
        Self::MultiSelectAdd,
        Self::GridSnap,
        Self::CycleSnapStep,
        Self::MoveIncrement,
        Self::RotateIncrement,
        Self::PartColor,
        Self::PartMaterial,
        Self::Collisions,
        Self::JoinSurfaces,
        Self::InsertPart,
        Self::LocalSpace,
        Self::Focus,
        Self::ToggleFlyPad,
        Self::Copy,
        Self::Paste,
        Self::PasteInto,
        Self::Duplicate,
        Self::Delete,
        Self::Anchor,
        Self::Lock,
        Self::Group,
        Self::Ungroup,
        Self::Union,
        Self::Intersect,
        Self::Negate,
        Self::Separate,
        Self::DrawerExplorer,
        Self::DrawerProps,
        Self::DrawerOutput,
        Self::DrawerToolbox,
        Self::DrawerTerrain,
        Self::DrawerScripts,
        Self::DrawerAnim,
        Self::DrawerBeeAnimate,
        Self::DrawerPlugins,
        Self::DrawerAssets,
        Self::DrawerAssistant,
        Self::DrawerRigs,
        Self::DrawerProfiler,
        Self::DrawerController,
        Self::AvatarSettings,
        Self::DeviceSimulator,
        Self::ManagePlugins,
        Self::ToggleGrid,
        Self::CustomizeUi,
        Self::Save,
        Self::OpenLocal,
        Self::OpenRoblox,
        Self::SwitchDesktopUi,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Menu => "Menu",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::Insert => "Insert",
            Self::Account => "Account",
            Self::ToolSelect => "Select",
            Self::ToolMove => "Move",
            Self::ToolScale => "Scale",
            Self::ToolRotate => "Rotate",
            Self::ToolTransform => "Transform",
            Self::BoxSelect => "Box Select",
            Self::MultiSelectAdd => "Multi-Add",
            Self::GridSnap => "Snap to Parts",
            Self::CycleSnapStep => "Snap Size",
            Self::MoveIncrement => "Move Increment",
            Self::RotateIncrement => "Rotate Increment",
            Self::PartColor => "Part Color",
            Self::PartMaterial => "Part Material",
            Self::Collisions => "Collisions",
            Self::JoinSurfaces => "Join Surfaces",
            Self::InsertPart => "Insert Part",
            Self::LocalSpace => "Local Space",
            Self::Focus => "Focus",
            Self::ToggleFlyPad => "Fly Pad",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::PasteInto => "Paste Into",
            Self::Duplicate => "Duplicate",
            Self::Delete => "Delete",
            Self::Anchor => "Anchor",
            Self::Lock => "Lock",
            Self::Group => "Group",
            Self::Ungroup => "Ungroup",
            Self::Union => "Union",
            Self::Intersect => "Intersect",
            Self::Negate => "Negate",
            Self::Separate => "Separate",
            Self::DrawerExplorer => "Explorer",
            Self::DrawerProps => "Properties",
            Self::DrawerOutput => "Output",
            Self::DrawerToolbox => "Toolbox",
            Self::DrawerTerrain => "Terrain",
            Self::DrawerScripts => "Scripts",
            Self::DrawerAnim => "Animation Editor",
            Self::DrawerBeeAnimate => "Clip Editor+",
            Self::DrawerPlugins => "Plugins",
            Self::DrawerAssets => "Asset Manager",
            Self::DrawerAssistant => "AI Assistant",
            Self::DrawerRigs => "Rig Builder",
            Self::DrawerProfiler => "MicroProfiler",
            Self::DrawerController => "Controller Emulator",
            Self::AvatarSettings => "Avatar Settings",
            Self::DeviceSimulator => "Device Simulator",
            Self::ManagePlugins => "Manage Plugins",
            Self::ToggleGrid => "Floor Grid",
            Self::CustomizeUi => "Customize UI",
            Self::Save => "Save",
            Self::OpenLocal => "Open File",
            Self::OpenRoblox => "Roblox Cloud",
            Self::SwitchDesktopUi => "Desktop UI",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ToolTransform => "Xform",
            Self::BoxSelect => "Box",
            Self::MultiSelectAdd => "Multi",
            Self::GridSnap => "Snap",
            Self::CycleSnapStep => "Step",
            Self::MoveIncrement => "Move Inc",
            Self::RotateIncrement => "Rot Inc",
            Self::PartColor => "Color",
            Self::PartMaterial => "Mat",
            Self::Collisions => "Collide",
            Self::JoinSurfaces => "Join",
            Self::InsertPart => "Part",
            Self::LocalSpace => "Local",
            Self::ToggleFlyPad => "Fly",
            Self::PasteInto => "Into",
            Self::Duplicate => "Dupe",
            Self::Intersect => "Isect",
            Self::Separate => "Split",
            Self::DrawerExplorer => "Explorer",
            Self::DrawerProps => "Props",
            Self::DrawerOutput => "Output",
            Self::DrawerToolbox => "Toolbox",
            Self::DrawerTerrain => "Terrain",
            Self::DrawerScripts => "Scripts",
            Self::DrawerAnim => "Anim",
            Self::DrawerBeeAnimate => "Clip+",
            Self::DrawerPlugins => "Plugins",
            Self::DrawerAssets => "Assets",
            Self::DrawerAssistant => "AI",
            Self::DrawerRigs => "Rigs",
            Self::DrawerProfiler => "Perf",
            Self::DrawerController => "Gamepad",
            Self::AvatarSettings => "Avatar",
            Self::DeviceSimulator => "Device",
            Self::ManagePlugins => "Manage",
            Self::ToggleGrid => "Grid",
            Self::CustomizeUi => "Layout",
            Self::OpenLocal => "Open",
            Self::OpenRoblox => "Cloud",
            Self::SwitchDesktopUi => "Desktop",
            other => other.label(),
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Menu => "menu-2",
            Self::Undo => "arrow-back-up",
            Self::Redo => "arrow-forward-up",
            Self::Insert => "plus",
            Self::Account => "user",
            Self::ToolSelect => "pointer",
            Self::ToolMove => "arrows-move",
            Self::ToolScale => "resize",
            Self::ToolRotate => "rotate-clockwise-2",
            Self::ToolTransform => "transform",
            Self::BoxSelect => "marquee-2",
            Self::MultiSelectAdd => "layers-union",
            Self::GridSnap => "magnet",
            Self::CycleSnapStep => "ruler-2",
            Self::MoveIncrement => "ruler-2",
            Self::RotateIncrement => "rotate-clockwise-2",
            Self::PartColor => "palette",
            Self::PartMaterial => "texture",
            Self::Collisions => "shield",
            Self::JoinSurfaces => "link",
            Self::InsertPart => "cube",
            Self::LocalSpace => "cube",
            Self::Focus => "focus-2",
            Self::ToggleFlyPad => "device-gamepad-2",
            Self::Copy => "copy",
            Self::Paste => "clipboard",
            Self::PasteInto => "clipboard-plus",
            Self::Duplicate => "copy",
            Self::Delete => "trash",
            Self::Anchor => "anchor",
            Self::Lock => "lock",
            Self::Group => "folder-plus",
            Self::Ungroup => "folder-minus",
            Self::Union => "squares-diagonal",
            Self::Intersect => "squares-selected",
            Self::Negate => "square-minus",
            Self::Separate => "squares",
            Self::DrawerExplorer => "list-tree",
            Self::DrawerProps => "list-details",
            Self::DrawerOutput => "terminal",
            Self::DrawerToolbox => "package",
            Self::DrawerTerrain => "mountain",
            Self::DrawerScripts => "file-code",
            Self::DrawerAnim => "movie",
            Self::DrawerBeeAnimate => "rs-bee-animate",
            Self::DrawerPlugins => "puzzle",
            Self::DrawerAssets => "folders",
            Self::DrawerAssistant => "sparkles",
            Self::DrawerRigs => "user-plus",
            Self::DrawerProfiler => "activity",
            Self::DrawerController => "rs-virtual-controller",
            Self::AvatarSettings => "user",
            Self::DeviceSimulator => "device-mobile",
            Self::ManagePlugins => "plug",
            Self::ToggleGrid => "grid-dots",
            Self::CustomizeUi => "adjustments",
            Self::Save => "device-floppy",
            Self::OpenLocal => "folder-open",
            Self::OpenRoblox => "cloud-download",
            Self::SwitchDesktopUi => "device-desktop",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::ToolSelect
            | Self::ToolMove
            | Self::ToolScale
            | Self::ToolRotate
            | Self::ToolTransform
            | Self::BoxSelect
            | Self::MultiSelectAdd
            | Self::GridSnap
            | Self::CycleSnapStep
            | Self::MoveIncrement
            | Self::RotateIncrement
            | Self::PartColor
            | Self::PartMaterial
            | Self::Collisions
            | Self::JoinSurfaces
            | Self::InsertPart
            | Self::LocalSpace => "Tools",
            Self::Copy
            | Self::Paste
            | Self::PasteInto
            | Self::Duplicate
            | Self::Delete
            | Self::Anchor
            | Self::Lock
            | Self::Group
            | Self::Ungroup
            | Self::Union
            | Self::Intersect
            | Self::Negate
            | Self::Separate
            | Self::Undo
            | Self::Redo
            | Self::Insert => "Edit",
            Self::DrawerExplorer
            | Self::DrawerProps
            | Self::DrawerOutput
            | Self::DrawerToolbox
            | Self::DrawerTerrain
            | Self::DrawerScripts
            | Self::DrawerAnim
            | Self::DrawerBeeAnimate
            | Self::DrawerPlugins
            | Self::DrawerAssets
            | Self::DrawerAssistant
            | Self::DrawerRigs
            | Self::DrawerProfiler
            | Self::DrawerController => "Panels",
            Self::Focus | Self::ToggleFlyPad | Self::ToggleGrid => "Camera",
            Self::Menu
            | Self::Account
            | Self::AvatarSettings
            | Self::DeviceSimulator
            | Self::ManagePlugins
            | Self::CustomizeUi
            | Self::Save
            | Self::OpenLocal
            | Self::OpenRoblox
            | Self::SwitchDesktopUi => "Studio",
        }
    }
}

/// An entry inside any customizable floating bar or selection bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MenuItem {
    Action {
        action: MobileAction,
    },
    Dropdown {
        id: String,
        label: String,
        icon: String,
        items: Vec<MobileAction>,
    },
    Separator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorH {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorV {
    Top,
    Center,
    Bottom,
}

/// Screen-edge-relative placement in logical dp so layouts adapt gracefully
/// across different phone and tablet resolutions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WidgetPlacement {
    pub anchor_h: AnchorH,
    pub anchor_v: AnchorV,
    /// Offset in dp from the anchored horizontal edge/center.
    pub offset_x: f32,
    /// Offset in dp from the anchored vertical edge/center.
    pub offset_y: f32,
    /// Multiplier applied to button/control dimensions (`0.70..=1.50`).
    #[serde(default = "default_scale")]
    pub scale: f32,
    /// Whether this widget is shown in this orientation.
    #[serde(default = "default_true")]
    pub visible: bool,
}

fn default_scale() -> f32 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_opacity() -> f32 {
    0.88
}

impl WidgetPlacement {
    pub const fn new(anchor_h: AnchorH, anchor_v: AnchorV, offset_x: f32, offset_y: f32) -> Self {
        Self {
            anchor_h,
            anchor_v,
            offset_x,
            offset_y,
            scale: 1.0,
            visible: true,
        }
    }

    /// Resolves top-left corner `(x, y)` inside `bounds` (safe-area-inset screen rect).
    pub fn resolve_top_left(&self, bounds: [f32; 4], size: [f32; 2]) -> [f32; 2] {
        let [min_x, min_y, max_x, max_y] = bounds;
        let [w, h] = size;
        let raw_x = match self.anchor_h {
            AnchorH::Left => min_x + self.offset_x,
            AnchorH::Center => (min_x + max_x - w) * 0.5 + self.offset_x,
            AnchorH::Right => max_x - w - self.offset_x,
        };
        let raw_y = match self.anchor_v {
            AnchorV::Top => min_y + self.offset_y,
            AnchorV::Center => (min_y + max_y - h) * 0.5 + self.offset_y,
            AnchorV::Bottom => max_y - h - self.offset_y,
        };
        let x = raw_x.clamp(min_x, (max_x - w).max(min_x));
        let y = raw_y.clamp(min_y, (max_y - h).max(min_y));
        [x, y]
    }

    /// Updates anchor + offset from a dragged top-left `(x, y)` inside `bounds`,
    /// automatically anchoring to the nearest edge or screen center.
    pub fn set_from_top_left(&mut self, bounds: [f32; 4], pos: [f32; 2], size: [f32; 2]) {
        let [min_x, min_y, max_x, max_y] = bounds;
        let [w, h] = size;
        let x = pos[0].clamp(min_x, (max_x - w).max(min_x));
        let y = pos[1].clamp(min_y, (max_y - h).max(min_y));
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let nx = (cx - min_x) / span_x;
        let ny = (cy - min_y) / span_y;

        if nx < 0.36 {
            self.anchor_h = AnchorH::Left;
            self.offset_x = (x - min_x).round();
        } else if nx > 0.64 {
            self.anchor_h = AnchorH::Right;
            self.offset_x = (max_x - w - x).round();
        } else {
            self.anchor_h = AnchorH::Center;
            self.offset_x = (x - (min_x + max_x - w) * 0.5).round();
        }

        if ny < 0.36 {
            self.anchor_v = AnchorV::Top;
            self.offset_y = (y - min_y).round();
        } else if ny > 0.64 {
            self.anchor_v = AnchorV::Bottom;
            self.offset_y = (max_y - h - y).round();
        } else {
            self.anchor_v = AnchorV::Center;
            self.offset_y = (y - (min_y + max_y - h) * 0.5).round();
        }
    }
}

/// Kind of HUD widget and its kind-specific configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WidgetKind {
    Bar {
        horizontal_landscape: bool,
        horizontal_portrait: bool,
        #[serde(default)]
        show_labels_portrait: bool,
        #[serde(default)]
        only_when_selected: bool,
        items: Vec<MenuItem>,
    },
    PlayPill,
    Joystick {
        radius: f32,
        touch_pad: f32,
        dynamic: bool,
    },
    AltitudePad {
        button_size: f32,
        horizontal: bool,
    },
    ViewCube {
        size: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HudWidget {
    pub id: String,
    pub name: String,
    pub kind: WidgetKind,
    pub landscape: WidgetPlacement,
    pub portrait: WidgetPlacement,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub removable: bool,
}

impl HudWidget {
    pub fn placement(&self, portrait: bool) -> &WidgetPlacement {
        if portrait {
            &self.portrait
        } else {
            &self.landscape
        }
    }

    pub fn placement_mut(&mut self, portrait: bool) -> &mut WidgetPlacement {
        if portrait {
            &mut self.portrait
        } else {
            &mut self.landscape
        }
    }
}

fn default_desktop_joy_placement() -> WidgetPlacement {
    WidgetPlacement::new(AnchorH::Left, AnchorV::Bottom, 6.0, 8.0)
}
fn default_desktop_alt_placement() -> WidgetPlacement {
    WidgetPlacement::new(AnchorH::Right, AnchorV::Bottom, 6.0, 8.0)
}
fn default_desktop_joy_radius() -> f32 {
    50.0
}
fn default_desktop_joy_touch_pad() -> f32 {
    56.0
}
fn default_desktop_alt_size() -> f32 {
    42.0
}
fn default_desktop_gizmo_opacity() -> f32 {
    0.86
}

/// Customizable placement, size, opacity, and behavior for the Desktop UI
/// viewport Movement Gizmos (fly joystick + altitude rocker).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopFlyPadConfig {
    #[serde(default = "default_desktop_joy_placement")]
    pub joystick_placement: WidgetPlacement,
    #[serde(default = "default_desktop_joy_radius")]
    pub joystick_radius: f32,
    #[serde(default = "default_desktop_joy_touch_pad")]
    pub joystick_touch_pad: f32,
    #[serde(default = "default_true")]
    pub joystick_dynamic: bool,
    #[serde(default = "default_desktop_gizmo_opacity")]
    pub joystick_opacity: f32,
    #[serde(default = "default_desktop_alt_placement")]
    pub altitude_placement: WidgetPlacement,
    #[serde(default = "default_desktop_alt_size")]
    pub altitude_button_size: f32,
    #[serde(default)]
    pub altitude_horizontal: bool,
    #[serde(default = "default_desktop_gizmo_opacity")]
    pub altitude_opacity: f32,
}

impl Default for DesktopFlyPadConfig {
    fn default() -> Self {
        Self {
            joystick_placement: default_desktop_joy_placement(),
            joystick_radius: default_desktop_joy_radius(),
            joystick_touch_pad: default_desktop_joy_touch_pad(),
            joystick_dynamic: true,
            joystick_opacity: default_desktop_gizmo_opacity(),
            altitude_placement: default_desktop_alt_placement(),
            altitude_button_size: default_desktop_alt_size(),
            altitude_horizontal: false,
            altitude_opacity: default_desktop_gizmo_opacity(),
        }
    }
}

impl DesktopFlyPadConfig {
    pub fn sanitize(&mut self, clamped: &mut usize) {
        sanitize_placement(&mut self.joystick_placement, clamped);
        sanitize_placement(&mut self.altitude_placement, clamped);
        self.joystick_radius = clamp_finite(self.joystick_radius, 24.0, 96.0, 50.0, clamped);
        self.joystick_touch_pad = clamp_finite(self.joystick_touch_pad, 0.0, 120.0, 16.0, clamped);
        self.joystick_opacity = clamp_finite(self.joystick_opacity, 0.25, 1.0, 0.86, clamped);
        self.altitude_button_size = clamp_finite(self.altitude_button_size, 24.0, 84.0, 42.0, clamped);
        self.altitude_opacity = clamp_finite(self.altitude_opacity, 0.25, 1.0, 0.86, clamped);
    }

    /// Swaps the joystick and altitude pad horizontal anchors (right-handed <-> left-handed).
    pub fn swap_sides(&mut self) {
        let flip = |a: AnchorH| match a {
            AnchorH::Left => AnchorH::Right,
            AnchorH::Right => AnchorH::Left,
            AnchorH::Center => AnchorH::Center,
        };
        self.joystick_placement.anchor_h = flip(self.joystick_placement.anchor_h);
        self.altitude_placement.anchor_h = flip(self.altitude_placement.anchor_h);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MobileLayoutConfig {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default = "default_true")]
    pub haptics_enabled: bool,
    #[serde(default = "default_true")]
    pub double_tap_focus: bool,
    #[serde(default = "default_true")]
    pub long_press_menu: bool,
    #[serde(default = "default_true")]
    pub show_tool_labels: bool,
    /// User-dragged top-left position of the Mobile Playtest Stop/FPS pill.
    #[serde(default)]
    pub play_pill_pos: Option<[f32; 2]>,
    /// Whether the Mobile Script Editor drawer was expanded fullscreen.
    #[serde(default)]
    pub scripts_fullscreen: bool,
    /// Whether wide bottom drawers (Output/Anim/Profiler) were expanded fullscreen.
    #[serde(default)]
    pub wide_drawer_fullscreen: bool,
    /// Side-by-side Split View preference for the Mobile Animation Editor.
    #[serde(default)]
    pub anim_split_view: bool,
    /// Split View 1-finger Pan vs Orbit default preference.
    #[serde(default)]
    pub split_cam_pan_default: bool,
    #[serde(default)]
    pub desktop_fly: DesktopFlyPadConfig,
    pub widgets: Vec<HudWidget>,
}

/// Result of safely parsing & validating an imported share code or JSON file.
#[derive(Debug, Clone)]
pub struct ImportPreview {
    pub layout: MobileLayoutConfig,
    pub bar_count: usize,
    pub dropdown_count: usize,
    pub action_count: usize,
    pub skipped_items: usize,
    pub clamped_fields: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    DefaultErgonomic,
    LeftHanded,
    MinimalDropdowns,
    TabletPro,
}

impl LayoutPreset {
    pub const ALL: &'static [Self] = &[
        Self::DefaultErgonomic,
        Self::LeftHanded,
        Self::MinimalDropdowns,
        Self::TabletPro,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::DefaultErgonomic => "Default (Ergonomic)",
            Self::LeftHanded => "Left-Handed",
            Self::MinimalDropdowns => "Minimal Dropdowns",
            Self::TabletPro => "Tablet Pro",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::DefaultErgonomic => "Single-row top tools in landscape, dynamic left stick, right altitude.",
            Self::LeftHanded => "Swaps dynamic joystick to bottom-right and altitude buttons to bottom-left.",
            Self::MinimalDropdowns => "Collapses tools and drawers into clean top dropdowns for maximum 3D view.",
            Self::TabletPro => "Larger controls plus an extra quick-build action bar for big screens.",
        }
    }

    pub fn build(self) -> MobileLayoutConfig {
        match self {
            Self::DefaultErgonomic => MobileLayoutConfig::default_ergonomic(),
            Self::LeftHanded => MobileLayoutConfig::preset_left_handed(),
            Self::MinimalDropdowns => MobileLayoutConfig::preset_minimal_dropdowns(),
            Self::TabletPro => MobileLayoutConfig::preset_tablet_pro(),
        }
    }
}

impl Default for MobileLayoutConfig {
    fn default() -> Self {
        Self::default_ergonomic()
    }
}

impl MobileLayoutConfig {
    /// Ergonomic default layout tuned on iPhone + Android emulator:
    /// - Separate Top-Left `[Menu, Undo, Redo]` (no place-name clutter) and Tools bar
    ///   sitting side-by-side on the same top row in landscape, and stacked cleanly
    ///   in narrow portrait.
    /// - User-tuned dynamic lower-left thumbstick (`left=71, bottom=62, r=56, hit=+91`)
    ///   and lower-right altitude buttons (`right=51/56, size=46`).
    pub fn default_ergonomic() -> Self {
        let mut cfg = Self::default_ergonomic_raw();
        cfg.sanitize();
        cfg
    }

    fn default_ergonomic_raw() -> Self {
        Self {
            version: SCHEMA_VERSION,
            name: "Default (Ergonomic)".into(),
            author: "Rustudio".into(),
            haptics_enabled: true,
            double_tap_focus: true,
            long_press_menu: true,
            show_tool_labels: true,
            play_pill_pos: None,
            scripts_fullscreen: false,
            wide_drawer_fullscreen: false,
            anim_split_view: false,
            split_cam_pan_default: false,
            desktop_fly: DesktopFlyPadConfig::default(),
            widgets: vec![
                HudWidget {
                    id: "top_left".into(),
                    name: "Top Bar".into(),
                    kind: WidgetKind::Bar {
                        horizontal_landscape: true,
                        horizontal_portrait: true,
                        show_labels_portrait: false,
                        only_when_selected: false,
                        items: vec![
                            MenuItem::Action { action: MobileAction::Menu },
                            MenuItem::Action { action: MobileAction::Undo },
                            MenuItem::Action { action: MobileAction::Redo },
                        ],
                    },
                    landscape: WidgetPlacement::new(AnchorH::Left, AnchorV::Top, 8.0, 6.0),
                    portrait: WidgetPlacement::new(AnchorH::Left, AnchorV::Top, 8.0, 6.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "tools".into(),
                    name: "Tools Bar".into(),
                    kind: WidgetKind::Bar {
                        horizontal_landscape: true,
                        horizontal_portrait: true,
                        show_labels_portrait: false,
                        only_when_selected: false,
                        items: vec![
                            MenuItem::Action { action: MobileAction::ToolSelect },
                            MenuItem::Action { action: MobileAction::ToolMove },
                            MenuItem::Action { action: MobileAction::ToolScale },
                            MenuItem::Action { action: MobileAction::ToolRotate },
                            MenuItem::Action { action: MobileAction::ToolTransform },
                            MenuItem::Separator,
                            MenuItem::Action { action: MobileAction::BoxSelect },
                            MenuItem::Action { action: MobileAction::GridSnap },
                            MenuItem::Action { action: MobileAction::Focus },
                            MenuItem::Action { action: MobileAction::ToggleFlyPad },
                        ],
                    },
                    // Landscape: sits right beside [Menu, Undo, Redo] on the exact same top row!
                    landscape: WidgetPlacement::new(AnchorH::Left, AnchorV::Top, 128.0, 6.0),
                    // Portrait: centered cleanly below the top row.
                    portrait: WidgetPlacement::new(AnchorH::Center, AnchorV::Top, 0.0, 48.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "play_pill".into(),
                    name: "Play Controls".into(),
                    kind: WidgetKind::PlayPill,
                    landscape: WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 108.0, 6.0),
                    portrait: WidgetPlacement::new(AnchorH::Center, AnchorV::Top, 0.0, 6.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "top_right".into(),
                    name: "Quick Insert & Account".into(),
                    kind: WidgetKind::Bar {
                        horizontal_landscape: true,
                        horizontal_portrait: true,
                        show_labels_portrait: false,
                        only_when_selected: false,
                        items: vec![
                            MenuItem::Action { action: MobileAction::Insert },
                            MenuItem::Action { action: MobileAction::Account },
                        ],
                    },
                    landscape: WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 8.0, 6.0),
                    portrait: WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 8.0, 6.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "drawers".into(),
                    name: "Panels Dock".into(),
                    kind: WidgetKind::Bar {
                        horizontal_landscape: false,
                        horizontal_portrait: true,
                        show_labels_portrait: true,
                        only_when_selected: false,
                        items: vec![
                            MenuItem::Action { action: MobileAction::DrawerExplorer },
                            MenuItem::Action { action: MobileAction::DrawerProps },
                            MenuItem::Action { action: MobileAction::DrawerOutput },
                            MenuItem::Action { action: MobileAction::DrawerToolbox },
                            MenuItem::Action { action: MobileAction::DrawerTerrain },
                            MenuItem::Action { action: MobileAction::DrawerScripts },
                            MenuItem::Action { action: MobileAction::DrawerAnim },
                            MenuItem::Action { action: MobileAction::DrawerBeeAnimate },
                            MenuItem::Action { action: MobileAction::DrawerPlugins },
                            MenuItem::Action { action: MobileAction::DrawerAssets },
                            MenuItem::Action { action: MobileAction::DrawerAssistant },
                            MenuItem::Action { action: MobileAction::DrawerRigs },
                            MenuItem::Action { action: MobileAction::DrawerProfiler },
                        ],
                    },
                    landscape: WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 8.0, 48.0),
                    portrait: WidgetPlacement::new(AnchorH::Center, AnchorV::Bottom, 0.0, 8.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "selection_bar".into(),
                    name: "Selection Quick Bar".into(),
                    kind: WidgetKind::Bar {
                        horizontal_landscape: true,
                        horizontal_portrait: true,
                        show_labels_portrait: false,
                        only_when_selected: true,
                        items: vec![
                            MenuItem::Action { action: MobileAction::Duplicate },
                            MenuItem::Action { action: MobileAction::Anchor },
                            MenuItem::Action { action: MobileAction::Lock },
                            MenuItem::Action { action: MobileAction::Group },
                            MenuItem::Dropdown {
                                id: "dd_solid".into(),
                                label: "Solid Modeling".into(),
                                icon: "squares-diagonal".into(),
                                items: vec![
                                    MobileAction::Union,
                                    MobileAction::Intersect,
                                    MobileAction::Negate,
                                    MobileAction::Separate,
                                ],
                            },
                            MenuItem::Action { action: MobileAction::LocalSpace },
                            MenuItem::Action { action: MobileAction::Delete },
                        ],
                    },
                    landscape: WidgetPlacement::new(AnchorH::Center, AnchorV::Bottom, 0.0, 10.0),
                    portrait: WidgetPlacement::new(AnchorH::Center, AnchorV::Bottom, 0.0, 50.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "view_cube".into(),
                    name: "View Selector".into(),
                    kind: WidgetKind::ViewCube { size: 84.0 },
                    landscape: WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 62.0, 50.0),
                    portrait: WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 8.0, 94.0),
                    opacity: 1.0,
                    removable: false,
                },
                HudWidget {
                    id: "joystick".into(),
                    name: "Fly Joystick".into(),
                    kind: WidgetKind::Joystick {
                        radius: 56.0,
                        touch_pad: 91.0,
                        dynamic: true,
                    },
                    landscape: WidgetPlacement::new(AnchorH::Left, AnchorV::Bottom, 71.0, 62.0),
                    portrait: WidgetPlacement::new(AnchorH::Left, AnchorV::Bottom, 24.0, 96.0),
                    opacity: 0.88,
                    removable: false,
                },
                HudWidget {
                    id: "altitude".into(),
                    name: "Altitude Buttons".into(),
                    kind: WidgetKind::AltitudePad {
                        button_size: 46.0,
                        horizontal: false,
                    },
                    landscape: WidgetPlacement::new(AnchorH::Right, AnchorV::Bottom, 80.0, 62.0),
                    portrait: WidgetPlacement::new(AnchorH::Right, AnchorV::Bottom, 22.0, 96.0),
                    opacity: 0.88,
                    removable: false,
                },
            ],
        }
    }

    pub fn preset_left_handed() -> Self {
        let mut cfg = Self::default_ergonomic();
        cfg.name = "Left-Handed".into();
        if let Some(j) = cfg.widget_mut("joystick") {
            j.landscape = WidgetPlacement::new(AnchorH::Right, AnchorV::Bottom, 71.0, 62.0);
            j.portrait = WidgetPlacement::new(AnchorH::Right, AnchorV::Bottom, 24.0, 96.0);
        }
        if let Some(a) = cfg.widget_mut("altitude") {
            a.landscape = WidgetPlacement::new(AnchorH::Left, AnchorV::Bottom, 36.0, 62.0);
            a.portrait = WidgetPlacement::new(AnchorH::Left, AnchorV::Bottom, 22.0, 96.0);
        }
        cfg.sanitize();
        cfg
    }

    pub fn preset_minimal_dropdowns() -> Self {
        let mut cfg = Self::default_ergonomic();
        cfg.name = "Minimal Dropdowns".into();
        if let Some(t) = cfg.widget_mut("tools") {
            t.kind = WidgetKind::Bar {
                horizontal_landscape: true,
                horizontal_portrait: true,
                show_labels_portrait: false,
                only_when_selected: false,
                items: vec![
                    MenuItem::Dropdown {
                        id: "dd_tools".into(),
                        label: "Tools".into(),
                        icon: "tools".into(),
                        items: vec![
                            MobileAction::ToolSelect,
                            MobileAction::ToolMove,
                            MobileAction::ToolScale,
                            MobileAction::ToolRotate,
                            MobileAction::ToolTransform,
                            MobileAction::BoxSelect,
                            MobileAction::GridSnap,
                            MobileAction::CycleSnapStep,
                            MobileAction::LocalSpace,
                        ],
                    },
                    MenuItem::Dropdown {
                        id: "dd_panels".into(),
                        label: "Panels".into(),
                        icon: "layout-grid".into(),
                        items: vec![
                            MobileAction::DrawerExplorer,
                            MobileAction::DrawerProps,
                            MobileAction::DrawerOutput,
                            MobileAction::DrawerToolbox,
                            MobileAction::DrawerTerrain,
                            MobileAction::DrawerScripts,
                            MobileAction::DrawerAnim,
                            MobileAction::DrawerBeeAnimate,
                            MobileAction::DrawerPlugins,
                            MobileAction::DrawerAssets,
                            MobileAction::DrawerAssistant,
                            MobileAction::DrawerRigs,
                            MobileAction::DrawerProfiler,
                        ],
                    },
                    MenuItem::Action { action: MobileAction::Focus },
                    MenuItem::Action { action: MobileAction::ToggleFlyPad },
                ],
            };
        }
        if let Some(d) = cfg.widget_mut("drawers") {
            d.landscape.visible = false;
            d.portrait.visible = false;
        }
        if let Some(vc) = cfg.widget_mut("view_cube") {
            vc.landscape = WidgetPlacement::new(AnchorH::Right, AnchorV::Top, 10.0, 50.0);
        }
        if let Some(a) = cfg.widget_mut("altitude") {
            a.landscape = WidgetPlacement::new(AnchorH::Right, AnchorV::Bottom, 32.0, 62.0);
        }
        cfg.sanitize();
        cfg
    }

    pub fn preset_tablet_pro() -> Self {
        let mut cfg = Self::default_ergonomic();
        cfg.name = "Tablet Pro".into();
        for w in &mut cfg.widgets {
            w.landscape.scale = 1.12;
            w.portrait.scale = 1.08;
        }
        cfg.widgets.push(HudWidget {
            id: "custom_build".into(),
            name: "Build Actions".into(),
            kind: WidgetKind::Bar {
                horizontal_landscape: true,
                horizontal_portrait: true,
                show_labels_portrait: false,
                only_when_selected: false,
                items: vec![
                    MenuItem::Action { action: MobileAction::Duplicate },
                    MenuItem::Action { action: MobileAction::Group },
                    MenuItem::Action { action: MobileAction::Ungroup },
                    MenuItem::Separator,
                    MenuItem::Action { action: MobileAction::Union },
                    MenuItem::Action { action: MobileAction::Negate },
                    MenuItem::Action { action: MobileAction::Separate },
                    MenuItem::Separator,
                    MenuItem::Action { action: MobileAction::CycleSnapStep },
                    MenuItem::Action { action: MobileAction::ToggleGrid },
                ],
            },
            landscape: WidgetPlacement::new(AnchorH::Left, AnchorV::Top, 12.0, 54.0),
            portrait: WidgetPlacement::new(AnchorH::Left, AnchorV::Top, 8.0, 96.0),
            opacity: 0.88,
            removable: true,
        });
        cfg.sanitize();
        cfg
    }

    pub fn widget(&self, id: &str) -> Option<&HudWidget> {
        self.widgets.iter().find(|w| w.id == id)
    }

    pub fn widget_mut(&mut self, id: &str) -> Option<&mut HudWidget> {
        self.widgets.iter_mut().find(|w| w.id == id)
    }

    pub fn next_custom_id(&self, prefix: &str) -> String {
        for n in 1..=999 {
            let cand = format!("{prefix}_{n}");
            if self.widget(&cand).is_none() {
                return cand;
            }
        }
        format!("{prefix}_x")
    }

    /// Clamps every value to safe finite bounds, strips invalid/control characters,
    /// caps collections, and guarantees the Studio Menu (`MobileAction::Menu`)
    /// remains accessible in at least one visible bar so no layout can lock out the user.
    pub fn sanitize(&mut self) -> usize {
        let mut clamped = 0usize;
        self.version = SCHEMA_VERSION;
        self.name = sanitize_text(&self.name, "Custom Layout", &mut clamped);
        self.author = sanitize_text(&self.author, "", &mut clamped);
        self.desktop_fly.sanitize(&mut clamped);

        if self.widgets.len() > MAX_WIDGETS {
            clamped += self.widgets.len() - MAX_WIDGETS;
            self.widgets.truncate(MAX_WIDGETS);
        }

        let mut seen_ids = std::collections::HashSet::new();
        for (idx, w) in self.widgets.iter_mut().enumerate() {
            w.id = sanitize_id(&w.id, &format!("widget_{idx}"));
            while !seen_ids.insert(w.id.clone()) {
                w.id.push('_');
            }
            w.name = sanitize_text(&w.name, "Panel", &mut clamped);
            w.opacity = clamp_finite(w.opacity, 0.35, 1.0, 0.88, &mut clamped);
            sanitize_placement(&mut w.landscape, &mut clamped);
            sanitize_placement(&mut w.portrait, &mut clamped);

            match &mut w.kind {
                WidgetKind::Bar { items, .. } => {
                    if items.len() > MAX_ITEMS_PER_BAR {
                        clamped += items.len() - MAX_ITEMS_PER_BAR;
                        items.truncate(MAX_ITEMS_PER_BAR);
                    }
                    let mut dd_count = 0usize;
                    items.retain_mut(|item| match item {
                        MenuItem::Action { .. } | MenuItem::Separator => true,
                        MenuItem::Dropdown { id, label, icon, items: ditems } => {
                            dd_count += 1;
                            if dd_count > MAX_DROPDOWNS_PER_BAR {
                                clamped += 1;
                                return false;
                            }
                            *id = sanitize_id(id, &format!("dd_{dd_count}"));
                            *label = sanitize_text(label, "Menu", &mut clamped);
                            if !ALLOWED_CUSTOM_ICONS.contains(&icon.as_str()) {
                                *icon = ALLOWED_CUSTOM_ICONS[0].to_string();
                                clamped += 1;
                            }
                            if ditems.len() > MAX_ITEMS_PER_DROPDOWN {
                                clamped += ditems.len() - MAX_ITEMS_PER_DROPDOWN;
                                ditems.truncate(MAX_ITEMS_PER_DROPDOWN);
                            }
                            true
                        }
                    });
                }
                WidgetKind::Joystick { radius, touch_pad, .. } => {
                    *radius = clamp_finite(*radius, 36.0, 84.0, 56.0, &mut clamped);
                    *touch_pad = clamp_finite(*touch_pad, 16.0, 120.0, 91.0, &mut clamped);
                }
                WidgetKind::AltitudePad { button_size, .. } => {
                    *button_size = clamp_finite(*button_size, 32.0, 68.0, 46.0, &mut clamped);
                }
                WidgetKind::ViewCube { size } => {
                    *size = clamp_finite(*size, 56.0, 112.0, 84.0, &mut clamped);
                }
                WidgetKind::PlayPill => {}
            }
        }

        // Ensure core non-removable widgets exist so nothing essential disappears.
        let missing_core = ["top_left", "play_pill", "joystick", "altitude", "view_cube"]
            .iter()
            .any(|id| self.widget(id).is_none());
        if missing_core {
            let defaults = Self::default_ergonomic_raw();
            for core_id in ["top_left", "play_pill", "joystick", "altitude", "view_cube"] {
                if self.widget(core_id).is_none() {
                    if let Some(dw) = defaults.widget(core_id) {
                        self.widgets.push(dw.clone());
                        clamped += 1;
                    }
                }
            }
        }

        // Guarantee at least one visible bar contains `MobileAction::Menu` in both
        // landscape and portrait so an imported layout can never lock the user out.
        let has_menu_land = self.widgets.iter().any(|w| {
            w.landscape.visible && bar_contains_action(w, MobileAction::Menu)
        });
        let has_menu_port = self.widgets.iter().any(|w| {
            w.portrait.visible && bar_contains_action(w, MobileAction::Menu)
        });
        if !has_menu_land || !has_menu_port {
            if let Some(tl) = self.widget_mut("top_left") {
                tl.landscape.visible = true;
                tl.portrait.visible = true;
                if let WidgetKind::Bar { items, only_when_selected, .. } = &mut tl.kind {
                    *only_when_selected = false;
                    if !items.iter().any(|it| matches!(it, MenuItem::Action { action: MobileAction::Menu })) {
                        items.insert(0, MenuItem::Action { action: MobileAction::Menu });
                    }
                }
                clamped += 1;
            }
        }

        clamped
    }

    /// Encodes this layout into a compact, clipboard-friendly share string (`RSTUI1:...`).
    pub fn encode_share_code(&self) -> Result<String, String> {
        let mut copy = self.clone();
        copy.sanitize();
        let json = serde_json::to_vec(&copy).map_err(|e| format!("Serialize error: {e}"))?;
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&json).map_err(|e| format!("Compress error: {e}"))?;
        let compressed = enc.finish().map_err(|e| format!("Compress finish error: {e}"))?;
        Ok(format!("{SHARE_PREFIX}{}", base64url_encode(&compressed)))
    }

    /// Pretty-prints this layout as a safe `.rustudio-ui.json` file string.
    pub fn to_json_pretty(&self) -> Result<String, String> {
        let mut copy = self.clone();
        copy.sanitize();
        serde_json::to_string_pretty(&copy).map_err(|e| format!("JSON serialize error: {e}"))
    }

    /// Safely decodes either a `RSTUI1:...` share code or raw JSON text into a
    /// validated `ImportPreview`. Unknown actions from newer versions are skipped
    /// gracefully rather than failing.
    pub fn decode_import(raw_input: &str) -> Result<ImportPreview, String> {
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            return Err("Paste a RSTUI1:... share code or JSON layout first.".into());
        }
        if trimmed.len() > MAX_SHARE_INPUT_BYTES {
            return Err(format!(
                "Layout input is too large ({} bytes, max {}).",
                trimmed.len(),
                MAX_SHARE_INPUT_BYTES
            ));
        }

        let json_str = if let Some(b64) = trimmed.strip_prefix(SHARE_PREFIX) {
            let compressed = base64url_decode(b64.trim())?;
            let mut dec = DeflateDecoder::new(compressed.as_slice());
            let mut out = Vec::new();
            dec.by_ref()
                .take((MAX_DECOMPRESSED_BYTES + 1) as u64)
                .read_to_end(&mut out)
                .map_err(|_| "Corrupted share code (decompression failed).".to_string())?;
            if out.len() > MAX_DECOMPRESSED_BYTES {
                return Err("Share code exceeds maximum safe decompressed size.".into());
            }
            String::from_utf8(out).map_err(|_| "Share code did not contain valid UTF-8.".to_string())?
        } else if trimmed.starts_with('{') {
            trimmed.to_string()
        } else {
            return Err("Unrecognized format. Expected a `RSTUI1:...` share code or JSON object.".into());
        };

        // Parse via serde_json::Value first so unknown actions/items from future
        // versions are gracefully skipped and reported instead of failing hard.
        let mut val: serde_json::Value =
            serde_json::from_str(&json_str).map_err(|e| format!("Invalid layout JSON: {e}"))?;
        let skipped_items = strip_unknown_actions_in_value(&mut val);

        let mut layout: MobileLayoutConfig =
            serde_json::from_value(val).map_err(|e| format!("Layout schema mismatch: {e}"))?;
        let clamped_fields = layout.sanitize();

        let (mut bar_count, mut dropdown_count, mut action_count) = (0, 0, 0);
        for w in &layout.widgets {
            if let WidgetKind::Bar { items, .. } = &w.kind {
                bar_count += 1;
                for it in items {
                    match it {
                        MenuItem::Action { .. } => action_count += 1,
                        MenuItem::Dropdown { items: d, .. } => {
                            dropdown_count += 1;
                            action_count += d.len();
                        }
                        MenuItem::Separator => {}
                    }
                }
            }
        }

        Ok(ImportPreview {
            layout,
            bar_count,
            dropdown_count,
            action_count,
            skipped_items,
            clamped_fields,
        })
    }

    pub fn config_path() -> PathBuf {
        crate::paths::config().join("rustudio").join("mobile_layout.json")
    }

    /// Applies one-time schema migrations for persisted layouts loaded from disk/localStorage.
    /// Returns `true` if the layout was modified and should be re-saved.
    pub fn migrate_saved(&mut self, saved_version: u32) -> bool {
        let mut changed = false;
        // v1 -> v2 upgrade: add Plugins drawer to the Panels Dock on native builds
        // if the user's saved v1 layout doesn't already place it anywhere.
        #[cfg(not(target_arch = "wasm32"))]
        if saved_version < 2
            && !self.widgets.iter().any(|w| bar_contains_action(w, MobileAction::DrawerPlugins))
        {
            if let Some(drawers) = self.widget_mut("drawers") {
                if let WidgetKind::Bar { items, .. } = &mut drawers.kind {
                    if items.len() < MAX_ITEMS_PER_BAR {
                        items.push(MenuItem::Action { action: MobileAction::DrawerPlugins });
                        changed = true;
                    }
                }
            }
        }
        // v2 -> v3 upgrade: move default right-anchored landscape altitude buttons
        // further left away from the Panels Dock (56 -> 80) so they don't crowd Scripts.
        if saved_version < 3 {
            if let Some(alt) = self.widget_mut("altitude") {
                if alt.landscape.anchor_h == AnchorH::Right
                    && alt.landscape.anchor_v == AnchorV::Bottom
                    && (alt.landscape.offset_x - 56.0).abs() < 0.5
                {
                    alt.landscape.offset_x = 80.0;
                    changed = true;
                }
            }
        }
        // v3 -> v4 upgrade: add Solid Modeling dropdown (Union / Intersect / Negate / Separate)
        // to the Selection Quick Bar if the saved layout doesn't already include any CSG actions.
        let has_any_csg = self.widgets.iter().any(|w| {
            bar_contains_action(w, MobileAction::Union)
                || bar_contains_action(w, MobileAction::Intersect)
                || bar_contains_action(w, MobileAction::Negate)
                || bar_contains_action(w, MobileAction::Separate)
        });
        if saved_version < 4 && !has_any_csg {
            if let Some(sel_bar) = self.widget_mut("selection_bar") {
                if let WidgetKind::Bar { items, .. } = &mut sel_bar.kind {
                    if items.len() < MAX_ITEMS_PER_BAR {
                        let insert_at = items
                            .iter()
                            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::Group }))
                            .map(|i| i + 1)
                            .unwrap_or(items.len());
                        items.insert(
                            insert_at,
                            MenuItem::Dropdown {
                                id: "dd_solid".into(),
                                label: "Solid Modeling".into(),
                                icon: "squares-diagonal".into(),
                                items: vec![
                                    MobileAction::Union,
                                    MobileAction::Intersect,
                                    MobileAction::Negate,
                                    MobileAction::Separate,
                                ],
                            },
                        );
                        changed = true;
                    }
                }
            }
        }
        // v4 -> v5 upgrade: remove duplicate Props shortcut from the bottom Selection Quick Bar
        // (Properties is already in the right-side Panels Dock).
        if saved_version < 5 {
            if let Some(sel_bar) = self.widget_mut("selection_bar") {
                if let WidgetKind::Bar { items, .. } = &mut sel_bar.kind {
                    let before = items.len();
                    items.retain(|it| !matches!(it, MenuItem::Action { action: MobileAction::DrawerProps }));
                    if items.len() != before {
                        changed = true;
                    }
                }
            }
        }
        // v5 -> v6 upgrade: ensure Plugins drawer is present right under Scripts
        // in the Panels Dock (and Minimal Dropdowns' Panels dropdown) on all platforms
        // including Web.
        if saved_version < 6
            && !self.widgets.iter().any(|w| bar_contains_action(w, MobileAction::DrawerPlugins))
        {
            if let Some(drawers) = self.widget_mut("drawers") {
                if let WidgetKind::Bar { items, .. } = &mut drawers.kind {
                    if items.len() < MAX_ITEMS_PER_BAR {
                        let insert_at = items
                            .iter()
                            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::DrawerScripts }))
                            .map(|i| i + 1)
                            .unwrap_or(items.len());
                        items.insert(insert_at, MenuItem::Action { action: MobileAction::DrawerPlugins });
                        changed = true;
                    }
                }
            }
            for w in &mut self.widgets {
                if let WidgetKind::Bar { items, .. } = &mut w.kind {
                    for it in items.iter_mut() {
                        if let MenuItem::Dropdown { items: ditems, .. } = it {
                            if !ditems.contains(&MobileAction::DrawerPlugins) {
                                if let Some(pos) = ditems.iter().position(|a| *a == MobileAction::DrawerScripts) {
                                    if ditems.len() < MAX_ITEMS_PER_DROPDOWN {
                                        ditems.insert(pos + 1, MobileAction::DrawerPlugins);
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // v6 -> v7 upgrade: populate Row 2 of the Panels Dock (and Minimal Dropdowns'
        // Panels dropdown) with Animation Editor, Asset Manager, AI Assistant,
        // Rig Builder, and MicroProfiler so the rotating switcher exposes all tools.
        if saved_version < 7 {
            const ROW2: [MobileAction; 6] = [
                MobileAction::DrawerAnim,
                MobileAction::DrawerPlugins,
                MobileAction::DrawerAssets,
                MobileAction::DrawerAssistant,
                MobileAction::DrawerRigs,
                MobileAction::DrawerProfiler,
            ];
            let missing: Vec<MobileAction> = ROW2
                .iter()
                .copied()
                .filter(|a| !self.widgets.iter().any(|w| bar_contains_action(w, *a)))
                .collect();
            if !missing.is_empty() {
                if let Some(drawers) = self.widget_mut("drawers") {
                    if let WidgetKind::Bar { items, .. } = &mut drawers.kind {
                        // Place DrawerAnim right after DrawerScripts (before Plugins) so
                        // Row 2 starts cleanly with Anim, Plugins, Assets, AI, Rigs, Perf.
                        for action in &missing {
                            if items.len() >= MAX_ITEMS_PER_BAR {
                                break;
                            }
                            if items.iter().any(|it| matches!(it, MenuItem::Action { action: a } if a == action)) {
                                continue;
                            }
                            if *action == MobileAction::DrawerAnim {
                                let pos = items
                                    .iter()
                                    .position(|it| matches!(it, MenuItem::Action { action: MobileAction::DrawerScripts }))
                                    .map(|i| i + 1)
                                    .unwrap_or(items.len());
                                items.insert(pos, MenuItem::Action { action: *action });
                            } else {
                                items.push(MenuItem::Action { action: *action });
                            }
                            changed = true;
                        }
                    }
                }
                for w in &mut self.widgets {
                    if let WidgetKind::Bar { items, .. } = &mut w.kind {
                        for it in items.iter_mut() {
                            if let MenuItem::Dropdown { items: ditems, .. } = it {
                                if ditems.contains(&MobileAction::DrawerScripts) {
                                    for action in &missing {
                                        if ditems.len() >= MAX_ITEMS_PER_DROPDOWN {
                                            break;
                                        }
                                        if !ditems.contains(action) {
                                            if *action == MobileAction::DrawerAnim {
                                                let pos = ditems
                                                    .iter()
                                                    .position(|a| *a == MobileAction::DrawerScripts)
                                                    .map(|i| i + 1)
                                                    .unwrap_or(ditems.len());
                                                ditems.insert(pos, *action);
                                            } else {
                                                ditems.push(*action);
                                            }
                                            changed = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // v7 -> v8 upgrade: add Local / World Space toggle to the Selection Quick Bar
        // (and Minimal Dropdowns' Tools dropdown) if the saved layout doesn't already place it.
        if saved_version < 8
            && !self.widgets.iter().any(|w| any_bar_contains_action(w, MobileAction::LocalSpace))
        {
            if let Some(sel_bar) = self.widget_mut("selection_bar") {
                if let WidgetKind::Bar { items, .. } = &mut sel_bar.kind {
                    if items.len() < MAX_ITEMS_PER_BAR {
                        let insert_at = items
                            .iter()
                            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::Delete }))
                            .unwrap_or(items.len());
                        items.insert(insert_at, MenuItem::Action { action: MobileAction::LocalSpace });
                        changed = true;
                    }
                }
            }
            for w in &mut self.widgets {
                if let WidgetKind::Bar { items, .. } = &mut w.kind {
                    for it in items.iter_mut() {
                        if let MenuItem::Dropdown { items: ditems, .. } = it {
                            if ditems.contains(&MobileAction::GridSnap)
                                && !ditems.contains(&MobileAction::LocalSpace)
                                && ditems.len() < MAX_ITEMS_PER_DROPDOWN
                            {
                                let insert_at = ditems
                                    .iter()
                                    .position(|a| *a == MobileAction::CycleSnapStep || *a == MobileAction::GridSnap)
                                    .map(|i| i + 1)
                                    .unwrap_or(ditems.len());
                                ditems.insert(insert_at, MobileAction::LocalSpace);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        // v8 -> v9 upgrade: place Clip Editor Plus right next to Animation Editor on mobile Panels Dock & dropdowns.
        if saved_version < 9
            && !self
                .widgets
                .iter()
                .any(|w| any_bar_contains_action(w, MobileAction::DrawerBeeAnimate))
        {
            if let Some(drawers) = self.widget_mut("drawers") {
                if let WidgetKind::Bar { items, .. } = &mut drawers.kind {
                    if items.len() < MAX_ITEMS_PER_BAR {
                        let insert_at = items
                            .iter()
                            .position(|it| {
                                matches!(it, MenuItem::Action { action: MobileAction::DrawerAnim })
                            })
                            .map(|i| i + 1)
                            .unwrap_or(items.len());
                        items.insert(
                            insert_at,
                            MenuItem::Action {
                                action: MobileAction::DrawerBeeAnimate,
                            },
                        );
                        changed = true;
                    }
                }
            }
            for w in &mut self.widgets {
                if let WidgetKind::Bar { items, .. } = &mut w.kind {
                    for it in items.iter_mut() {
                        if let MenuItem::Dropdown { items: ditems, .. } = it {
                            if ditems.contains(&MobileAction::DrawerAnim)
                                && !ditems.contains(&MobileAction::DrawerBeeAnimate)
                                && ditems.len() < MAX_ITEMS_PER_DROPDOWN
                            {
                                let insert_at = ditems
                                    .iter()
                                    .position(|a| *a == MobileAction::DrawerAnim)
                                    .map(|i| i + 1)
                                    .unwrap_or(ditems.len());
                                ditems.insert(insert_at, MobileAction::DrawerBeeAnimate);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        changed
    }

    pub fn load_or_default() -> Self {
        let path = Self::config_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default_ergonomic();
        };
        let saved_version = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("version")?.as_u64())
            .unwrap_or(1) as u32;
        let mut layout = Self::decode_import(&raw)
            .map(|p| p.layout)
            .unwrap_or_else(|_| Self::default_ergonomic());
        if layout.migrate_saved(saved_version) {
            layout.save_to_disk();
        }
        layout
    }

    pub fn save_to_disk(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = self.to_json_pretty() {
            let _ = std::fs::write(&path, json);
        }
    }
}

fn any_bar_contains_action(w: &HudWidget, target: MobileAction) -> bool {
    let WidgetKind::Bar { items, .. } = &w.kind else {
        return false;
    };
    items.iter().any(|it| match it {
        MenuItem::Action { action } => *action == target,
        MenuItem::Dropdown { items, .. } => items.contains(&target),
        MenuItem::Separator => false,
    })
}

fn bar_contains_action(w: &HudWidget, target: MobileAction) -> bool {
    let WidgetKind::Bar { only_when_selected, .. } = &w.kind else {
        return false;
    };
    if *only_when_selected {
        return false;
    }
    any_bar_contains_action(w, target)
}

fn clamp_finite(v: f32, lo: f32, hi: f32, fallback: f32, clamped: &mut usize) -> f32 {
    if !v.is_finite() {
        *clamped += 1;
        return fallback;
    }
    let c = v.clamp(lo, hi);
    if (c - v).abs() > 1e-4 {
        *clamped += 1;
    }
    c
}

fn sanitize_placement(p: &mut WidgetPlacement, clamped: &mut usize) {
    p.offset_x = clamp_finite(p.offset_x, -600.0, 1200.0, 8.0, clamped);
    p.offset_y = clamp_finite(p.offset_y, -600.0, 1200.0, 8.0, clamped);
    p.scale = clamp_finite(p.scale, 0.70, 1.50, 1.0, clamped);
}

fn sanitize_text(s: &str, fallback: &str, clamped: &mut usize) -> String {
    let clean: String = s
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let trimmed = clean.trim().to_string();
    if trimmed != s {
        *clamped += 1;
    }
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn sanitize_id(s: &str, fallback: &str) -> String {
    let clean: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean
    }
}

/// Removes unknown `MobileAction` variants from a parsed JSON `Value` tree so
/// layouts shared from newer versions still import cleanly without errors.
fn strip_unknown_actions_in_value(root: &mut serde_json::Value) -> usize {
    let mut skipped = 0usize;
    let Some(widgets) = root.get_mut("widgets").and_then(|v| v.as_array_mut()) else {
        return 0;
    };
    for w in widgets {
        let Some(items) = w
            .get_mut("kind")
            .and_then(|k| k.get_mut("items"))
            .and_then(|it| it.as_array_mut())
        else {
            continue;
        };
        items.retain_mut(|item| {
            let Some(ty) = item.get("type").and_then(|t| t.as_str()) else {
                skipped += 1;
                return false;
            };
            match ty {
                "action" => {
                    let ok = item
                        .get("action")
                        .and_then(|a| serde_json::from_value::<MobileAction>(a.clone()).ok())
                        .is_some();
                    if !ok {
                        skipped += 1;
                    }
                    ok
                }
                "dropdown" => {
                    if let Some(ditems) = item.get_mut("items").and_then(|a| a.as_array_mut()) {
                        let before = ditems.len();
                        ditems.retain(|a| serde_json::from_value::<MobileAction>(a.clone()).is_ok());
                        skipped += before - ditems.len();
                    }
                    true
                }
                "separator" => true,
                _ => {
                    skipped += 1;
                    false
                }
            }
        });
    }
    skipped
}

const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(B64_URL[((n >> 18) & 63) as usize] as char);
        out.push(B64_URL[((n >> 12) & 63) as usize] as char);
        out.push(B64_URL[((n >> 6) & 63) as usize] as char);
        out.push(B64_URL[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(B64_URL[((n >> 18) & 63) as usize] as char);
        out.push(B64_URL[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(B64_URL[((n >> 18) & 63) as usize] as char);
        out.push(B64_URL[((n >> 12) & 63) as usize] as char);
        out.push(B64_URL[((n >> 6) & 63) as usize] as char);
    }
    out
}

fn base64url_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return Err("Invalid character in share code.".into()),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | (vals[i + 3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
        i += 4;
    }
    match vals.len() - i {
        0 => {}
        2 => {
            let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
            out.push(((n >> 16) & 0xFF) as u8);
        }
        3 => {
            let n = ((vals[i] as u32) << 18)
                | ((vals[i + 1] as u32) << 12)
                | ((vals[i + 2] as u32) << 6);
            out.push(((n >> 16) & 0xFF) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
        }
        _ => return Err("Truncated share code.".into()),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_code_round_trip_preserves_custom_dropdowns() {
        let mut cfg = LayoutPreset::MinimalDropdowns.build();
        cfg.name = "My Builder HUD".into();
        cfg.author = "tester".into();
        let code = cfg.encode_share_code().expect("encode");
        assert!(code.starts_with(SHARE_PREFIX));
        let imported = MobileLayoutConfig::decode_import(&code).expect("decode");
        assert_eq!(imported.layout, cfg);
        assert!(imported.dropdown_count >= 2);
        assert_eq!(imported.skipped_items, 0);
    }

    #[test]
    fn malicious_or_corrupted_imports_are_safely_sanitized_or_rejected() {
        // 1. Oversized input rejected immediately.
        let huge = format!("{}{}", SHARE_PREFIX, "A".repeat(MAX_SHARE_INPUT_BYTES + 16));
        assert!(MobileLayoutConfig::decode_import(&huge).is_err());

        // 2. Zip bomb (highly compressible >128KiB payload) rejected.
        let bomb_json = format!("{{\"pad\":\"{}\"}}", "a".repeat(MAX_DECOMPRESSED_BYTES + 2048));
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(bomb_json.as_bytes()).unwrap();
        let bomb_code = format!("{}{}", SHARE_PREFIX, base64url_encode(&enc.finish().unwrap()));
        assert!(MobileLayoutConfig::decode_import(&bomb_code).is_err());

        // 3. Unknown future actions stripped gracefully; Menu escape hatch restored; bounds clamped.
        let mut cfg = MobileLayoutConfig::default_ergonomic();
        // Remove Menu and put extreme values in JSON.
        if let Some(tl) = cfg.widget_mut("top_left") {
            tl.landscape.visible = false;
            tl.landscape.scale = 99.0;
            tl.opacity = -5.0;
            if let WidgetKind::Bar { items, .. } = &mut tl.kind {
                items.clear();
            }
        }
        let mut val = serde_json::to_value(&cfg).unwrap();
        val["widgets"][0]["kind"]["items"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({ "type": "action", "action": "future_teleport_laser" }));
        let imported = MobileLayoutConfig::decode_import(&val.to_string()).expect("import");
        assert_eq!(imported.skipped_items, 1);
        assert!(imported.clamped_fields >= 2);
        let tl = imported.layout.widget("top_left").unwrap();
        assert!(tl.landscape.visible);
        assert!((0.70..=1.50).contains(&tl.landscape.scale));
        assert!((0.35..=1.0).contains(&tl.opacity));
        assert!(bar_contains_action(tl, MobileAction::Menu));
    }

    #[test]
    fn all_presets_sanitize_cleanly_without_clamping() {
        for p in LayoutPreset::ALL {
            let mut cfg = p.build();
            assert_eq!(cfg.sanitize(), 0, "preset {:?} needed sanitization", p);
            let code = cfg.encode_share_code().unwrap();
            let back = MobileLayoutConfig::decode_import(&code).unwrap();
            assert_eq!(back.layout, cfg);
        }
    }

    #[test]
    fn selection_bar_excludes_props_and_migrates_v4() {
        let cfg = MobileLayoutConfig::default_ergonomic();
        let sel = cfg.widget("selection_bar").expect("selection_bar");
        assert!(!bar_contains_action(sel, MobileAction::DrawerProps));

        let mut legacy = cfg.clone();
        if let Some(sb) = legacy.widget_mut("selection_bar") {
            if let WidgetKind::Bar { items, .. } = &mut sb.kind {
                items.push(MenuItem::Action { action: MobileAction::DrawerProps });
            }
        }
        assert!(legacy.migrate_saved(4));
        let sel_after = legacy.widget("selection_bar").expect("selection_bar");
        assert!(!bar_contains_action(sel_after, MobileAction::DrawerProps));
    }

    #[test]
    fn row2_drawers_sit_after_scripts_and_migrate_v5_v6() {
        let cfg = MobileLayoutConfig::default_ergonomic();
        let drawers = cfg.widget("drawers").expect("drawers");
        let WidgetKind::Bar { items, .. } = &drawers.kind else { panic!("expected bar") };
        let scripts_i = items
            .iter()
            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::DrawerScripts }))
            .expect("scripts");
        let anim_i = items
            .iter()
            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::DrawerAnim }))
            .expect("anim");
        let bee_i = items
            .iter()
            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::DrawerBeeAnimate }))
            .expect("bee_animate");
        let plugins_i = items
            .iter()
            .position(|it| matches!(it, MenuItem::Action { action: MobileAction::DrawerPlugins }))
            .expect("plugins");
        assert_eq!(anim_i, scripts_i + 1);
        assert_eq!(bee_i, anim_i + 1);
        assert_eq!(plugins_i, bee_i + 1);
        assert_eq!(items.len(), 13);

        let min = MobileLayoutConfig::preset_minimal_dropdowns();
        for act in [
            MobileAction::DrawerAnim,
            MobileAction::DrawerPlugins,
            MobileAction::DrawerAssets,
            MobileAction::DrawerAssistant,
            MobileAction::DrawerRigs,
            MobileAction::DrawerProfiler,
        ] {
            assert!(min.widgets.iter().any(|w| bar_contains_action(w, act)), "minimal missing {act:?}");
        }

        // Simulate a v6 layout that only had the original 7 drawers (up to Plugins).
        let mut legacy = cfg.clone();
        if let Some(d) = legacy.widget_mut("drawers") {
            if let WidgetKind::Bar { items, .. } = &mut d.kind {
                items.retain(|it| {
                    !matches!(
                        it,
                        MenuItem::Action {
                            action: MobileAction::DrawerAnim
                                | MobileAction::DrawerAssets
                                | MobileAction::DrawerAssistant
                                | MobileAction::DrawerRigs
                                | MobileAction::DrawerProfiler
                        }
                    )
                });
            }
        }
        assert!(legacy.migrate_saved(6));
        let d = legacy.widget("drawers").unwrap();
        for act in [
            MobileAction::DrawerAnim,
            MobileAction::DrawerPlugins,
            MobileAction::DrawerAssets,
            MobileAction::DrawerAssistant,
            MobileAction::DrawerRigs,
            MobileAction::DrawerProfiler,
        ] {
            assert!(bar_contains_action(d, act), "migrated missing {act:?}");
        }
    }

    #[test]
    fn local_space_action_present_and_migrates_v7() {
        let cfg = MobileLayoutConfig::default_ergonomic();
        let sel = cfg.widget("selection_bar").expect("selection_bar");
        assert!(any_bar_contains_action(sel, MobileAction::LocalSpace));

        let min = MobileLayoutConfig::preset_minimal_dropdowns();
        assert!(min.widgets.iter().any(|w| any_bar_contains_action(w, MobileAction::LocalSpace)));

        let mut legacy = cfg.clone();
        if let Some(sb) = legacy.widget_mut("selection_bar") {
            if let WidgetKind::Bar { items, .. } = &mut sb.kind {
                items.retain(|it| !matches!(it, MenuItem::Action { action: MobileAction::LocalSpace }));
            }
        }
        assert!(legacy.migrate_saved(7));
        let sel_after = legacy.widget("selection_bar").expect("selection_bar");
        assert!(any_bar_contains_action(sel_after, MobileAction::LocalSpace));
        // Running v7 migration again when LocalSpace is already present should be a no-op.
        assert!(!legacy.migrate_saved(7));
    }
}
