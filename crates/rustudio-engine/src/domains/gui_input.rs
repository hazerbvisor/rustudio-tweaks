//! Engine API domain: gui_input (GUI objects, input services, the new input
//! action system, styles, haptics / VR / gamepad). Hook contract in mod.rs.
//!
//! Most behaviour is Luau (gui_input.luau, loaded by `install`): its
//! methods are reached through `call` by "BaseClass.Method", its computed
//! properties through `prop_get` by "Class.Prop". Rust here: the glue, the
//! property store for classes rbx-reflection doesn't know (UIBlur,
//! ParticleEmitter2D, …), Path2D's curve maths and Path2DControlPoint.
//!
//! Studio's answers where there's no device (measured in an offline Studio
//! in an offline Studio, 2026-11-07; checks/parity/gui_input.md): no VR (identity
//! CFrames, VREnabled false), no accelerometer / gyroscope (warnings and an
//! empty InputObject), no touch (Touch* events exist and never fire), no
//! on-screen keyboard (0, 0), haptics as Studio's desktop (gamepad motors
//! Large / Small on connected pads), notifications "not yet enabled".

#![allow(clippy::too_many_arguments)]

use mlua::{Function, Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant, VariantType};

use crate::ltypes::*;
use crate::runtime::*;

#[path = "gui_input_path2d.rs"]
pub(crate) mod path2d;
#[path = "gui_style_match.rs"]
mod style_match;

/// (method, base class), each one a function in gui_input.luau keyed
/// "Base.Method" (Path2D's are Rust, in gui_input_path2d.rs).
pub const METHODS: &[(&str, &str)] = &[
    // GuiService
    ("AddSelectionParent", "GuiService"),
    ("AddSelectionTuple", "GuiService"),
    ("RemoveSelectionGroup", "GuiService"),
    ("CloseInspectMenu", "GuiService"),
    ("DismissNotification", "GuiService"),
    ("SendNotification", "GuiService"),
    ("GetGameplayPausedNotificationEnabled", "GuiService"),
    ("SetGameplayPausedNotificationEnabled", "GuiService"),
    ("GetInsetArea", "GuiService"),
    ("InspectPlayerFromHumanoidDescription", "GuiService"),
    ("InspectPlayerFromUserId", "GuiService"),
    ("Select", "GuiService"),
    ("SetEmotesMenuOpen", "GuiService"),
    ("SetInspectMenuEnabled", "GuiService"),
    ("GetResolutionScale", "GuiService"),
    ("GetSafeZoneOffsets", "GuiService"),
    ("GetHardwareSafeViewport", "GuiService"),
    ("SetTopbarInset", "GuiService"),
    ("SetGlobalGuiInset", "GuiService"),
    ("SetMenuIsOpen", "GuiService"),
    ("GetErrorMessage", "GuiService"),
    ("GetErrorCode", "GuiService"),
    ("GetErrorType", "GuiService"),
    ("BroadcastNotification", "GuiService"),
    ("AddCenterDialog", "GuiService"),
    ("RemoveCenterDialog", "GuiService"),
    ("IsMemoryTrackerEnabled", "GuiService"),
    ("GetAutoUIScaleHundredths", "GuiService"),
    ("GetEffectiveUIScaleHundredths", "GuiService"),
    ("GetRawScreenScale", "GuiService"),
    ("GetScreenResolution", "GuiService"),
    ("GetBrickCount", "GuiService"),
    ("GetUiMessage", "GuiService"),
    ("GetErrorDetails", "GuiService"),
    ("GetGuiIsVisible", "GuiService"),
    ("ClearError", "GuiService"),
    ("CloseStatsBasedOnInputString", "GuiService"),
    ("ShowStatsBasedOnInputString", "GuiService"),
    ("ForceTenFootInterface", "GuiService"),
    ("AddKey", "GuiService"),
    ("RemoveKey", "GuiService"),
    ("AddSpecialKey", "GuiService"),
    ("RemoveSpecialKey", "GuiService"),
    ("SetHardwareSafeAreaInsets", "GuiService"),
    ("SetPurchasePromptIsShown", "GuiService"),
    ("SetSafeZoneOffsets", "GuiService"),
    ("SetUIScaleMultiplier", "GuiService"),
    ("SetUiMessage", "GuiService"),
    ("ToggleFullscreen", "GuiService"),
    ("ToggleGuiIsVisibleForCaptures", "GuiService"),
    ("ToggleGuiIsVisibleIfAllowed", "GuiService"),
    ("OnNotificationDisplayed", "GuiService"),
    ("OnNotificationInteraction", "GuiService"),
    ("OpenBrowserWindow", "GuiService"),
    ("OpenNativeOverlay", "GuiService"),
    ("SendUIOcclusionMetricsForQueryRegion", "GuiService"),
    ("InspectPlayerFromUserIdWithCtx", "GuiService"),
    // UserInputService
    ("CreateVirtualInput", "UserInputService"),
    ("GetDeviceAcceleration", "UserInputService"),
    ("GetMouseButtonsPressed", "UserInputService"),
    ("GetUserCFrame", "UserInputService"),
    ("RecenterUserHeadCFrame", "UserInputService"),
    ("SetNavigationGamepad", "UserInputService"),
    ("GetFocusedTextBox", "UserInputService"),
    // InputObject (real Instance subclass)
    ("IsModifierKeyDown", "InputObject"),
    // VirtualInput (also its non-Instance form from CreateVirtualInput)
    ("SendKey", "VirtualInput"),
    ("SendMouseButton", "VirtualInput"),
    ("SendMouseDelta", "VirtualInput"),
    ("SendMousePosition", "VirtualInput"),
    ("SendPointerAction", "VirtualInput"),
    ("SendTextInput", "VirtualInput"),
    // ContextActionService
    ("BindActionToInputTypes", "ContextActionService"),
    ("GetCurrentLocalToolIcon", "ContextActionService"),
    ("BindCoreAction", "ContextActionService"),
    ("BindCoreActionAtPriority", "ContextActionService"),
    ("UnbindCoreAction", "ContextActionService"),
    ("GetBoundCoreActionInfo", "ContextActionService"),
    ("GetAllBoundCoreActionInfo", "ContextActionService"),
    ("FireActionButtonFoundSignal", "ContextActionService"),
    // LayerCollector / PlayerGui
    ("GetGuiObjectsAtPosition", "LayerCollector"),
    ("GetGuiObjectsAtPosition", "BasePlayerGui"),
    ("GetLayoutNodeTree", "LayerCollector"),
    ("GetTopbarTransparency", "PlayerGui"),
    ("SetTopbarTransparency", "PlayerGui"),
    // TextBox
    ("CaptureFocus", "TextBox"),
    ("IsFocused", "TextBox"),
    ("ReleaseFocus", "TextBox"),
    // ScrollingFrame
    ("GetScrollVelocity", "ScrollingFrame"),
    ("ResetScrollVelocity", "ScrollingFrame"),
    // Layouts
    ("JumpTo", "UIPageLayout"),
    ("JumpToIndex", "UIPageLayout"),
    ("Next", "UIPageLayout"),
    ("Previous", "UIPageLayout"),
    ("ApplyLayout", "UIGridStyleLayout"),
    ("SetCustomSortFunction", "UIGridStyleLayout"),
    // UIDragDetector
    ("AddConstraintFunction", "UIDragDetector"),
    ("GetReferencePosition", "UIDragDetector"),
    ("GetReferenceRotation", "UIDragDetector"),
    ("SetDragStyleFunction", "UIDragDetector"),
    // Styles
    ("GetDefaultPropertyTransition", "StyleRule"),
    ("GetProperties", "StyleRule"),
    ("GetProperty", "StyleRule"),
    ("GetPropertyTransitions", "StyleRule"),
    ("SetDefaultPropertyTransition", "StyleRule"),
    ("SetProperties", "StyleRule"),
    ("SetProperty", "StyleRule"),
    ("SetPropertyTransition", "StyleRule"),
    ("SetPropertyTransitions", "StyleRule"),
    ("GetDerives", "StyleSheet"),
    ("SetDerives", "StyleSheet"),
    ("GetCondition", "StyleQuery"),
    ("GetConditions", "StyleQuery"),
    ("SetCondition", "StyleQuery"),
    ("SetConditions", "StyleQuery"),
    ("GetStyleRules", "StyleBase"),
    ("InsertStyleRule", "StyleBase"),
    ("SetStyleRules", "StyleBase"),
    // ParticleEmitter2D
    ("Clear", "ParticleEmitter2D"),
    ("Emit", "ParticleEmitter2D"),
    // Path2D (Rust)
    ("GetBoundingRect", "Path2D"),
    ("GetControlPoint", "Path2D"),
    ("GetControlPoints", "Path2D"),
    ("GetLength", "Path2D"),
    ("GetMaxControlPoints", "Path2D"),
    ("GetPositionOnCurve", "Path2D"),
    ("GetPositionOnCurveArcLength", "Path2D"),
    ("GetTangentOnCurve", "Path2D"),
    ("GetTangentOnCurveArcLength", "Path2D"),
    ("InsertControlPoint", "Path2D"),
    ("RemoveControlPoint", "Path2D"),
    ("SetControlPoints", "Path2D"),
    ("UpdateControlPoint", "Path2D"),
    // Input actions
    ("Fire", "InputAction"),
    ("GetState", "InputAction"),
    ("Fire", "InputBinding"),
    // Gamepad / haptics / VR
    ("DisableGamepadCursor", "GamepadService"),
    ("EnableGamepadCursor", "GamepadService"),
    ("GetMotor", "HapticService"),
    ("IsMotorSupported", "HapticService"),
    ("IsVibrationSupported", "HapticService"),
    ("SetMotor", "HapticService"),
    ("Play", "HapticEffect"),
    ("SetWaveformKeys", "HapticEffect"),
    ("Stop", "HapticEffect"),
    ("GetTouchpadMode", "VRService"),
    ("SetTouchpadMode", "VRService"),
    ("IsVRAppBuild", "VRService"),
    ("IsMaquettes", "VRService"),
    // ProximityPrompt / Dialog / TextGenerator
    ("InputHoldBegin", "ProximityPrompt"),
    ("InputHoldEnd", "ProximityPrompt"),
    ("GetCurrentPlayers", "Dialog"),
];

/// Yielding methods, written in gui_input.luau (put in `__rs_lua_methods`).
pub const LUA_METHODS: &[(&str, &str)] = &[
    ("GenerateTextAsync", "TextGenerator"),
    ("CaptureSnapshotAsync", "ViewportFrame"),
];

/// Events this domain fires (the rest of its classes' events were already
/// known to runtime_ext.rs; gui_input.luau fires many of those too).
pub const EVENTS: &[(&str, &str)] = &[
    ("DeviceAccelerationChanged", "UserInputService"),
    ("DeviceGravityChanged", "UserInputService"),
    ("TouchDrag", "UserInputService"),
    ("UserCFrameChanged", "UserInputService"),
    ("LocalToolEquipped", "ContextActionService"),
    ("LocalToolUnequipped", "ContextActionService"),
    ("BoundActionChanged", "ContextActionService"),
    ("BoundActionAdded", "ContextActionService"),
    ("BoundActionRemoved", "ContextActionService"),
    ("GetActionButtonEvent", "ContextActionService"),
    // ContextActionService's remaining RobloxScriptSecurity signals (hidden
    // from game scripts; Connect/Wait requires CoreScript capability).
    ("InputContextsChanged", "ContextActionService"),
    ("OpenInputActionManagerSignal", "ContextActionService"),
    ("SafeZoneOffsetsChanged", "GuiService"),
    ("ErrorMessageChanged", "GuiService"),
    ("NativeClose", "GuiService"),
    ("CoreGuiRenderOverflowed", "GuiService"),
    ("BrowserWindowClosed", "GuiService"),
    ("CloseInspectMenuRequest", "GuiService"),
    ("EmotesMenuOpenChanged", "GuiService"),
    ("GuiVisibilityChangedSignal", "GuiService"),
    ("InspectMenuEnabledChangedSignal", "GuiService"),
    ("InspectPlayerFromHumanoidDescriptionRequest", "GuiService"),
    ("InspectPlayerFromUserIdRequest", "GuiService"),
    ("InspectPlayerFromUserIdWithCtxRequest", "GuiService"),
    ("KeyPressed", "GuiService"),
    ("NetworkPausedEnabledChanged", "GuiService"),
    ("PurchasePromptShown", "GuiService"),
    ("ScrollStateChanged", "GuiService"),
    ("ShowLeaveConfirmation", "GuiService"),
    ("SpecialKeyPressed", "GuiService"),
    ("UiMessageChanged", "GuiService"),
    ("Open9SliceEditor", "GuiService"),
    ("OpenStyleEditor", "GuiService"),
    ("LaserPointerTriggered", "VRService"),
    // gui_input.rs `Gui::input`: a right-click press and release on the button.
    ("SecondaryActivated", "GuiButton"),
    ("DragBegin", "GuiObject"),
    ("DragStopped", "GuiObject"),
    ("TouchLongPress", "GuiObject"),
    ("TouchPan", "GuiObject"),
    ("TouchPinch", "GuiObject"),
    ("TouchRotate", "GuiObject"),
    ("TouchSwipe", "GuiObject"),
    ("SelectionChanged", "GuiBase2d"),
    ("TopbarTransparencyChangedSignal", "PlayerGui"),
    ("PageEnter", "UIPageLayout"),
    ("PageLeave", "UIPageLayout"),
    ("Stopped", "UIPageLayout"),
    ("DragStart", "UIDragDetector"),
    ("DragContinue", "UIDragDetector"),
    ("DragEnd", "UIDragDetector"),
    ("StyleRulesChanged", "StyleBase"),
    ("ControlPointChanged", "Path2D"),
    ("Pressed", "InputAction"),
    ("Released", "InputAction"),
    ("StateChanged", "InputAction"),
    ("Ended", "HapticEffect"),
    ("TouchpadModeChanged", "VRService"),
    ("IndicatorShown", "ProximityPrompt"),
    ("IndicatorHidden", "ProximityPrompt"),
    ("PromptShown", "ProximityPromptService"),
    ("PromptHidden", "ProximityPromptService"),
    ("PromptTriggered", "ProximityPromptService"),
    ("PromptTriggerEnded", "ProximityPromptService"),
    ("PromptButtonHoldBegan", "ProximityPromptService"),
    ("PromptButtonHoldEnded", "ProximityPromptService"),
    ("IndicatorShown", "ProximityPromptService"),
    ("IndicatorHidden", "ProximityPromptService"),
    ("DialogChoiceSelected", "Dialog"),
    ("MouseButton1Down", "HandleAdornment"),
    ("MouseButton1Up", "HandleAdornment"),
    ("MouseEnter", "HandleAdornment"),
    ("MouseLeave", "HandleAdornment"),
    ("MouseButton1Down", "HandlesBase"),
    ("MouseButton1Up", "HandlesBase"),
    ("MouseDrag", "HandlesBase"),
    ("MouseEnter", "HandlesBase"),
    ("MouseLeave", "HandlesBase"),
];

/// Properties of classes rbx-reflection doesn't know, kept in the DOM (so
/// saved and replicated like any other): class, name, type, enum, Studio's
/// default (a Luau expression; measured, the API dump's are placeholders).
const STORED: &[(&str, &str, VariantType, &str, &str)] = &[
    ("InputObject", "Delta", VariantType::Vector3, "", "Vector3.zero"),
    ("InputObject", "KeyCode", VariantType::Enum, "KeyCode", "Enum.KeyCode.Unknown"),
    ("InputObject", "Position", VariantType::Vector3, "", "Vector3.zero"),
    ("InputObject", "UserInputState", VariantType::Enum, "UserInputState", "Enum.UserInputState.None"),
    ("InputObject", "UserInputType", VariantType::Enum, "UserInputType", "Enum.UserInputType.None"),
    ("UserInputService", "OverrideMouseIconBehavior", VariantType::Enum, "OverrideMouseIconBehavior", "Enum.OverrideMouseIconBehavior.None"),
    ("ScreenGui", "OnTopOfCoreBlur", VariantType::Bool, "", "false"),
    ("ScreenGui", "IgnoresTitleBarReservation", VariantType::Bool, "", "false"),
    ("SurfaceGui", "Shape", VariantType::Enum, "SurfaceGuiShape", "Enum.SurfaceGuiShape.Flat"),
    ("SurfaceGui", "HorizontalCurvature", VariantType::Float32, "", "0"),
    ("BillboardGui", "DistanceLowerLimit", VariantType::Float32, "", "0"),
    ("BillboardGui", "DistanceUpperLimit", VariantType::Float32, "", "-1"),
    ("BillboardGui", "DistanceStep", VariantType::Float32, "", "0"),
    ("GuiObject", "SelectionBehaviorUp", VariantType::Enum, "SelectionBehavior", "Enum.SelectionBehavior.Escape"),
    ("GuiObject", "SelectionBehaviorDown", VariantType::Enum, "SelectionBehavior", "Enum.SelectionBehavior.Escape"),
    ("GuiObject", "SelectionBehaviorLeft", VariantType::Enum, "SelectionBehavior", "Enum.SelectionBehavior.Escape"),
    ("GuiObject", "SelectionBehaviorRight", VariantType::Enum, "SelectionBehavior", "Enum.SelectionBehavior.Escape"),
    ("UIBlur", "Color", VariantType::Color3, "", "Color3.new(1, 1, 1)"),
    ("UIBlur", "Enabled", VariantType::Bool, "", "true"),
    ("UIBlur", "Strength", VariantType::Enum, "UIBlurStrength", "Enum.UIBlurStrength.Heavy"),
    ("UIBlur", "Transparency", VariantType::Float32, "", "0"),
    ("UIDragDetector", "Selectable", VariantType::Bool, "", "true"),
    ("InputBinding", "Deadzone", VariantType::NumberRange, "", "NumberRange.new(0.1, 1)"),
    ("ParticleEmitter2D", "Acceleration", VariantType::Vector2, "", "Vector2.zero"),
    ("ParticleEmitter2D", "Blend", VariantType::Float32, "", "0"),
    ("ParticleEmitter2D", "Brightness", VariantType::Float32, "", "1"),
    ("ParticleEmitter2D", "Color", VariantType::ColorSequence, "", "ColorSequence.new(Color3.new(1, 1, 1))"),
    ("ParticleEmitter2D", "Drag", VariantType::Float32, "", "0"),
    ("ParticleEmitter2D", "EmissionAngle", VariantType::Float32, "", "0"),
    ("ParticleEmitter2D", "EmissionMode", VariantType::Enum, "ParticleEmitter2DEmissionMode", "Enum.ParticleEmitter2DEmissionMode.BoundingBox"),
    ("ParticleEmitter2D", "EmissionOffset", VariantType::Vector2, "", "Vector2.zero"),
    ("ParticleEmitter2D", "EmissionSpread", VariantType::Vector2, "", "Vector2.zero"),
    ("ParticleEmitter2D", "Enabled", VariantType::Bool, "", "true"),
    ("ParticleEmitter2D", "FlipbookBlendFrames", VariantType::Bool, "", "true"),
    ("ParticleEmitter2D", "FlipbookFramerate", VariantType::NumberRange, "", "NumberRange.new(1)"),
    ("ParticleEmitter2D", "FlipbookLayout", VariantType::Enum, "ParticleFlipbookLayout", "Enum.ParticleFlipbookLayout.None"),
    ("ParticleEmitter2D", "FlipbookMode", VariantType::Enum, "ParticleFlipbookMode", "Enum.ParticleFlipbookMode.Loop"),
    ("ParticleEmitter2D", "FlipbookSizeX", VariantType::Int32, "", "1"),
    ("ParticleEmitter2D", "FlipbookSizeY", VariantType::Int32, "", "1"),
    ("ParticleEmitter2D", "FlipbookStartRandom", VariantType::Bool, "", "false"),
    ("ParticleEmitter2D", "Lifetime", VariantType::NumberRange, "", "NumberRange.new(5, 10)"),
    ("ParticleEmitter2D", "LightEmission", VariantType::Float32, "", "0"),
    ("ParticleEmitter2D", "LockedToParent", VariantType::Bool, "", "false"),
    ("ParticleEmitter2D", "Rate", VariantType::Float32, "", "20"),
    ("ParticleEmitter2D", "RotSpeed", VariantType::NumberRange, "", "NumberRange.new(0)"),
    ("ParticleEmitter2D", "Rotation", VariantType::NumberRange, "", "NumberRange.new(0)"),
    ("ParticleEmitter2D", "Size", VariantType::NumberSequence, "", "NumberSequence.new(32)"),
    ("ParticleEmitter2D", "Speed", VariantType::NumberRange, "", "NumberRange.new(64)"),
    ("ParticleEmitter2D", "SpreadAngle", VariantType::Float32, "", "0"),
    ("ParticleEmitter2D", "Squash", VariantType::NumberSequence, "", "NumberSequence.new(0)"),
    ("ParticleEmitter2D", "TextureContent", VariantType::Content, "", "Content.fromUri(\"rbxasset://textures/particles/sparkles_main.dds\")"),
    ("ParticleEmitter2D", "TimeScale", VariantType::Float32, "", "1"),
    ("ParticleEmitter2D", "Transparency", VariantType::NumberSequence, "", "NumberSequence.new(0)"),
    ("ParticleEmitter2D", "ZIndex", VariantType::Int32, "", "1"),
];

fn stored(class: &str, key: &str) -> Option<&'static (&'static str, &'static str, VariantType, &'static str, &'static str)> {
    STORED.iter().find(|s| s.1 == key && rustudio_core::doc::is_a(class, s.0))
}

/// Computed properties answered by gui_input.luau's `get["Class.Prop"]`
/// (class matched with IsA).
const LUA_PROPS: &[(&str, &str)] = &[
    ("GuiService", "CoreGuiNavigationEnabled"),
    ("GuiService", "SendCoreUiNotification"),
    ("GuiService", "PreferredTextSize"),
    ("GuiService", "PreferredTransparency"),
    ("GuiService", "ReducedMotionEnabled"),
    ("GuiService", "TopbarInset"),
    ("GuiService", "ViewportDisplaySize"),
    ("GuiService", "SelectedCoreObject"),
    ("GuiService", "CoreGuiFolder"),
    ("GuiService", "CoreEffectFolder"),
    ("GuiService", "DisplayScalingMode"),
    ("GuiService", "ViewportSizeInMM"),
    ("GuiService", "IsWindows"),
    ("UserInputService", "OnScreenKeyboardPosition"),
    ("UserInputService", "OnScreenKeyboardSize"),
    ("UserInputService", "UserHeadCFrame"),
    ("GuiObject", "GuiState"),
    ("GuiObject", "InputSink"),
    ("GuiObject", "Transparency"),
    ("BillboardGui", "CurrentDistance"),
    ("PlayerGui", "CurrentScreenOrientation"),
    ("CoreGui", "Version"),
    ("TextBox", "ContentText"),
    ("TextBox", "CursorPosition"),
    ("TextBox", "SelectionStart"),
    ("TextBox", "OpenTypeFeaturesError"),
    ("TextButton", "ContentText"),
    ("TextButton", "LocalizedText"),
    ("TextButton", "OpenTypeFeaturesError"),
    ("TextLabel", "ContentText"),
    ("TextLabel", "LocalizedText"),
    ("TextLabel", "OpenTypeFeaturesError"),
    ("ImageButton", "IsLoaded"),
    ("ImageLabel", "IsLoaded"),
    ("ScrollingFrame", "AbsoluteCanvasSize"),
    ("ScrollingFrame", "AbsoluteWindowSize"),
    ("UIPageLayout", "CurrentPage"),
    ("UIGridLayout", "AbsoluteCellCount"),
    ("UIGridLayout", "AbsoluteCellSize"),
    ("StyleRule", "SelectorError"),
    ("StyleQuery", "IsActive"),
    ("InputAction", "PreferredBinding"),
    ("InputActionLabel", "ResolvedText"),
    ("InputActionLabel", "ResolvedImageContent"),
    ("VRService", "GuiInputUserCFrame"),
    ("VRService", "VRDeviceAvailable"),
    ("VRService", "VRDeviceName"),
    ("VRService", "VRSessionState"),
    ("VRService", "DidPointerHit"),
    ("VRService", "LaserDistance"),
    ("VRService", "PointerHitCFrame"),
    ("VRService", "QuestDisplayRefreshRate"),
    ("VRService", "QuestASWState"),
    ("VRService", "LaserPointer"),
    ("VRService", "PresentationMode"),
    ("Dialog", "InUse"),
    ("GuiService", "MenuIsOpen"),
];

fn lua_prop(class: &str, key: &str) -> Option<&'static str> {
    LUA_PROPS
        .iter()
        .find(|(c, k)| *k == key && rustudio_core::doc::is_a(class, c))
        .map(|(c, _)| *c)
}

/// Writes gui_input.luau acts on ("Class.Prop" in its `set` table).
const LUA_WRITES: &[(&str, &str)] = &[
    ("TextBox", "CursorPosition"),
    ("TextBox", "SelectionStart"),
    ("GuiService", "SelectedObject"),
    ("GuiService", "SelectedCoreObject"),
    ("GuiService", "CoreGuiNavigationEnabled"),
    ("GuiService", "SendCoreUiNotification"),
    ("GuiObject", "InputSink"),
    ("GuiObject", "Interactable"),
    ("GuiObject", "Transparency"),
    ("VRService", "GuiInputUserCFrame"),
    ("Dialog", "InUse"),
    ("InputAction", "Type"),
    ("InputAction", "Enabled"),
    ("InputContext", "Enabled"),
];

fn lua_write(class: &str, key: &str) -> Option<&'static str> {
    LUA_WRITES
        .iter()
        .find(|(c, k)| *k == key && rustudio_core::doc::is_a(class, c))
        .map(|(c, _)| *c)
}

/// A non-Instance engine Object (typeof "Object": VirtualInput), its
/// methods from a Lua table.
pub(crate) struct LObject {
    class: String,
    methods: Table,
}

impl LObject {
    /// This domain's only non-Instance object has VM-local methods, not
    /// transferable references to the Lua closures of its creator.
    pub(crate) fn import(lua: &Lua) -> mlua::Result<Value> {
        let methods: Table = module(lua)?.raw_get("methods")?;
        methods.raw_get::<Function>("UserInputService.CreateVirtualInput")?.call(())
    }
}

impl mlua::UserData for LObject {
    fn add_fields<F: mlua::UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "Object");
    }

    fn add_methods<M: mlua::UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(mlua::MetaMethod::Index, |_, this, key: String| {
            if key == "ClassName" {
                return Ok(Value::String(this.methods.raw_get::<mlua::String>("__class")?));
            }
            let f: Value = this.methods.raw_get(key.as_str())?;
            if f.is_nil() || key.starts_with("__") {
                return Err(rt_err(format!("{key} is not a valid member of {}", this.class)));
            }
            Ok(f)
        });
        m.add_meta_method(mlua::MetaMethod::NewIndex, |_, this, (k, _): (String, Value)| {
            Err::<(), _>(rt_err(format!("{k} is not a valid member of {}", this.class)))
        });
        m.add_meta_method(mlua::MetaMethod::ToString, |_, this, ()| Ok(this.class.clone()));
    }
}

fn module(lua: &Lua) -> mlua::Result<Table> {
    lua.named_registry_value::<Table>("rs_gui_input")
}

fn class_of(lua: &Lua, r: Ref) -> mlua::Result<String> {
    Ok(world(lua)?
        .d()
        .class_of(r)
        .map(|c| c.to_string())
        .unwrap_or_default())
}

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if !METHODS.iter().any(|(m, _)| *m == name) {
        return None;
    }
    let class = match class_of(lua, this) {
        Ok(c) => c,
        Err(e) => return Some(Err(e)),
    };
    let base = METHODS
        .iter()
        .find(|(m, b)| *m == name && rustudio_core::doc::is_a(&class, b))
        .map(|(_, b)| *b)?;
    if base == "Path2D" {
        return Some(path2d::call(lua, name, this, args));
    }
    lua.remove_app_data::<EditStepCache>();
    Some((|| {
        let m: Table = module(lua)?.get("methods")?;
        let f: Function = m.get(format!("{base}.{name}"))?;
        f.call::<MultiValue>(args.clone())
    })())
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if let Some(s) = stored(class, key) {
        let v = world(lua)?.d().prop(r, key);
        return Ok(Some(match v {
            Some(v) => variant_to_lua(lua, &v, (!s.3.is_empty()).then_some(s.3))?,
            None => default_of(lua, s.4)?,
        }));
    }
    if class == "ScrollingFrame" && matches!(key, "AbsoluteCanvasSize" | "AbsoluteWindowSize") {
        return crate::runtime::ext::scrolling_prop(lua, r, key).map(Some);
    }
    // TextFits: whether its full text layout fit inside its padded box last
    // frame; before its first layout, whether its TextBounds measured now
    // fit its AbsoluteSize, both read as a script reads them. (SettingsHub's
    // version footer reads TextFits right after making each label and turns
    // TextScaled on when it is false: the footer drew huge, over itself.
    // Here rather than in gui_input.luau: a game's marquee polls it on
    // 277 labels every 0.5 s.)
    if key == "TextFits" && matches!(class, "TextLabel" | "TextButton" | "TextBox") {
        let drawn = world(lua)?.input.gui_layout.get(&r).and_then(|b| b.text.filter(|t| !(t[0] < 0.0)).map(|_| b.text_fits));
        if let Some(fits) = drawn {
            return Ok(Some(Value::Boolean(fits)));
        }
        let Value::UserData(o) = inst_value(lua, r)? else { return Ok(None) };
        let read = |k: &str| -> mlua::Result<glam::Vec2> {
            use mlua::ObjectLike;
            match o.get::<Value>(k)? {
                Value::UserData(v) => Ok(v.borrow::<LVector2>()?.0),
                other => Err(mlua::Error::runtime(format!("{k} is a {}", other.type_name()))),
            }
        };
        let (b, s) = (read("TextBounds")?, read("AbsoluteSize")?);
        let fits = b.x as f64 <= s.x as f64 + 0.5 && b.y as f64 <= s.y as f64 + 0.5;
        return Ok(Some(Value::Boolean(fits)));
    }
    if let Some(base) = lua_prop(class, key) {
        let get: Table = module(lua)?.get("get")?;
        let f: Function = get.get(format!("{base}.{key}"))?;
        return Ok(Some(f.call::<Value>((inst_value(lua, r)?, key))?));
    }
    Ok(None)
}

fn default_of(lua: &Lua, expr: &str) -> mlua::Result<Value> {
    let cache: Table = module(lua)?.get("defaults")?;
    let v: Value = cache.get(expr)?;
    if !v.is_nil() {
        return Ok(v);
    }
    let v: Value = lua.load(format!("return {expr}")).set_name("=gui_input.default").eval()?;
    cache.set(expr, v.clone())?;
    Ok(v)
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    // Path2D.Thickness clamps to [0, 100] on write; a non-number falls through to the type check.
    if key == "Thickness" && rustudio_core::doc::is_a(class, "Path2D") {
        let n = match value {
            Value::Integer(i) => Some(*i as f64),
            Value::Number(n) => Some(*n),
            _ => None,
        };
        if let Some(n) = n {
            store_prop(lua, r, key, Variant::Float32(n.clamp(0.0, 100.0) as f32))?;
            lua.remove_app_data::<EditStepCache>();
            return Ok(true);
        }
    }
    if key == "Transparency" && rustudio_core::doc::is_a(class, "UIBlur") {
        let n = match value {
            Value::Integer(i) => Some(*i as f64),
            Value::Number(n) => Some(*n),
            _ => None,
        };
        if let Some(n) = n {
            store_prop(lua, r, key, Variant::Float32((n as f32).clamp(0.0, 1.0)))?;
            lua.remove_app_data::<EditStepCache>();
            return Ok(true);
        }
    }
    if let Some(s) = stored(class, key) {
        let existing = world(lua)?.d().prop(r, key);
        let en = (!s.3.is_empty()).then_some(s.3);
        let v = lua_to_variant(key, value, s.2, en, existing.as_ref())?;
        store_prop(lua, r, key, v)?;
        lua.remove_app_data::<EditStepCache>();
        return Ok(true);
    }
    if let Some(base) = lua_write(class, key) {
        let set: Table = module(lua)?.get("set")?;
        let f: Function = set.get(format!("{base}.{key}"))?;
        // true: the Luau stored it itself; false: store it as usual too.
        let done: bool = f.call((inst_value(lua, r)?, key, value.clone()))?;
        lua.remove_app_data::<EditStepCache>();
        return Ok(done);
    }
    Ok(false)
}

pub fn write_acts(class: &str, key: &str) -> bool {
    stored(class, key).is_some() || lua_write(class, key).is_some()
}

/// The library's InputObject maker, for Rust callers.
/// Every GuiObject drawn at (x, y) in GUI coordinates (AbsolutePosition's)
/// in `guis` (LayerCollectors, top-most first), top-most first: ZIndexBehavior's
/// order inside each, clipped by ClipsDescendants and ScrollingFrames. Boxes
/// are AbsolutePosition / AbsoluteSize as a script reads them (abs_now).
fn objects_at(w: &mut World, guis: &[Ref], x: f32, y: f32) -> Vec<Ref> {
    use rustudio_core::doc::is_a;
    fn class(w: &World, r: Ref) -> Option<&str> {
        w.d().dom.get_by_ref(r).map(|i| i.class.as_str())
    }
    fn boolp(w: &World, r: Ref, name: &str, default: bool) -> bool {
        match w.d().prop(r, name) {
            Some(Variant::Bool(b)) => b,
            _ => default,
        }
    }
    fn zindex(w: &World, r: Ref) -> i64 {
        match w.d().prop(r, "ZIndex") {
            Some(Variant::Int32(z)) => z as i64,
            Some(Variant::Int64(z)) => z,
            _ => 1,
        }
    }
    // GuiObject children, a Folder's taken in its place.
    fn kids(w: &World, p: Ref, out: &mut Vec<Ref>) {
        let Some(i) = w.d().dom.get_by_ref(p) else { return };
        for &c in i.children() {
            match class(w, c) {
                Some(k) if is_a(k, "GuiObject") => out.push(c),
                Some(k) if is_a(k, "Folder") => kids(w, c, out),
                _ => {}
            }
        }
    }
    let (x, y) = (x as f64, y as f64);
    let inside = |w: &mut World, o: Ref| {
        let b = crate::runtime::ext::abs_now(w, o);
        let (px, py, sx, sy) = (b.pos[0] as f64, b.pos[1] as f64, b.size[0] as f64, b.size[1] as f64);
        if b.rot.abs() > 1e-3 {
            let cx = px + sx * 0.5;
            let cy = py + sy * 0.5;
            let rad = -(b.rot as f64).to_radians();
            let (sn, cs) = rad.sin_cos();
            let dx = x - cx;
            let dy = y - cy;
            let lx = cs * dx - sn * dy;
            let ly = sn * dx + cs * dy;
            lx >= -sx * 0.5 && ly >= -sy * 0.5 && lx < sx * 0.5 && ly < sy * 0.5
        } else {
            x >= px && y >= py && x < px + sx && y < py + sy
        }
    };
    // One walk in draw order (ZIndex then child order: among siblings, or
    // across the whole GUI for a Global ScreenGui). An invisible object's
    // subtree is never drawn, so it isn't walked. `clip_ok`: every GuiObject
    // above (up to the first non-GuiObject: a Folder ends the climb) that
    // clips (ClipsDescendants, ScrollingFrame) holds the point.
    struct Walk<'a> {
        global: bool,
        all: Vec<(Ref, i64, usize)>,
        inside: &'a dyn Fn(&mut World, Ref) -> bool,
    }
    fn walk(w: &mut World, st: &mut Walk, p: Ref, p_gui: bool, clip_ok: bool) {
        let mut list = Vec::new();
        {
            let w = &*w;
            kids(w, p, &mut list);
        }
        // Children reached through a Folder have it as their parent: the climb stops there.
        let mut keyed: Vec<(i64, usize, Ref, bool)> = list
            .into_iter()
            .enumerate()
            .map(|(i, c)| {
                let direct = w.d().dom.get_by_ref(c).is_some_and(|k| k.parent() == p);
                (zindex(w, c), i, c, direct)
            })
            .collect();
        if !st.global {
            keyed.sort_unstable_by_key(|e| (e.0, e.1));
        }
        let mine = p_gui && clip_ok && {
            let clips = class(w, p).is_some_and(|k| is_a(k, "ScrollingFrame")) || boolp(w, p, "ClipsDescendants", false);
            let rotated = clips && crate::runtime::ext::abs_now(w, p).rot.abs() > 1e-3;
            !clips || rotated || (st.inside)(w, p)
        };
        for (z, _, c, direct) in keyed {
            if !boolp(w, c, "Visible", true) {
                continue;
            }
            let ok = if direct { if p_gui { mine } else { true } } else { true };
            let seq = st.all.len();
            st.all.push((if ok { c } else { Ref::none() }, z, seq));
            walk(w, st, c, true, ok);
        }
    }
    let mut res = Vec::new();
    for &g in guis {
        let global = class(w, g) == Some("ScreenGui")
            && matches!(w.d().prop(g, "ZIndexBehavior"), Some(Variant::Enum(e)) if e.to_u32() == 0);
        // (every object's climb ends at this LayerCollector: drawn while it's Enabled)
        if !boolp(w, g, "Enabled", true) {
            continue;
        }
        let mut st = Walk { global, all: Vec::new(), inside: &inside };
        walk(w, &mut st, g, false, true);
        let mut all = st.all;
        if global {
            all.sort_unstable_by_key(|e| (e.1, e.2));
        }
        let mut here = Vec::new();
        for (o, _, _) in all {
            if !o.is_none() && inside(w, o) {
                here.push(o);
            }
        }
        res.extend(here.into_iter().rev());
    }
    res
}

fn input_object(lua: &Lua, fields: Table) -> mlua::Result<Value> {
    let f: Function = lua.globals().get("__rs_new_input_object")?;
    f.call(fields)
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    path2d::install(lua)?;
    let g = lua.create_table()?;
    g.set("require_serial_input", lua.create_function(|lua, ()| crate::runtime::actor_vm::require_serial(lua))?)?;
    // fire(inst, name, ...): queue an event the way the engine does.
    g.set(
        "fire",
        lua.create_function(|lua, args: MultiValue| {
            let mut it = args.into_iter();
            let r = it.next().as_ref().and_then(opt_inst).ok_or_else(|| rt_err("fire: Instance expected"))?;
            let name = match it.next() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => return Err(rt_err("fire: event name expected")),
            };
            world(lua)?.fire(r, &name, it.collect());
            Ok(())
        })?,
    )?;
    g.set(
        "has_handler",
        lua.create_function(|lua, (inst, name): (Value, String)| {
            let Some(r) = opt_inst(&inst) else {
                return Ok(false);
            };
            Ok(has_any_handler(lua, r, &[name.as_str()]))
        })?,
    )?;
    // Studio's error / warning lines (Output) without throwing.
    g.set(
        "log",
        lua.create_function(|lua, (level, msg): (String, String)| {
            let lv = match level.as_str() {
                "error" => rustudio_core::log::Level::Error,
                "warn" => rustudio_core::log::Level::Warn,
                _ => rustudio_core::log::Level::Info,
            };
            world(lua)?.output.push((lv, msg));
            Ok(())
        })?,
    )?;
    // The GUI module keeps its DataModel and Workspace across frames.
    // Refresh the Lua references only when those instances change.
    let cached_roots = std::cell::Cell::new(None::<(u64, u64, Ref, Option<Ref>)>);
    g.set(
        "world_roots",
        lua.create_function(move |lua, ()| {
            let previous = cached_roots.get();
            let (doc_id, revision, root, workspace) = {
                let w = world(lua)?;
                let d = w.d();
                if previous.is_some_and(|(id, rev, _, _)| id == d.id && rev == d.tree_revision) {
                    return Ok((Value::Nil, Value::Nil));
                }
                let root = d.dom.root_ref();
                let workspace = d.dom.get_by_ref(root).and_then(|r| {
                    r.children().iter().copied().find(|child| d.class_of(*child).is_some_and(|class| class == "Workspace"))
                });
                (d.id, d.tree_revision, root, workspace)
            };
            let old = previous.filter(|(id, _, _, _)| *id == doc_id);
            let game = if old.is_none_or(|(_, _, prev, _)| root != prev) {
                inst_value(lua, root)?
            } else {
                Value::Nil
            };
            let workspace_value = match workspace {
                Some(ws) if old.is_none_or(|(_, _, _, prev)| Some(ws) != prev) => inst_value(lua, ws)?,
                _ => Value::Nil,
            };
            cached_roots.set(Some((doc_id, revision, root, workspace)));
            Ok((game, workspace_value))
        })?,
    )?;
    // class_signals({classes}): (added, removing) signals on game for the
    // instances of those classes only (runtime::class_signals).
    g.set(
        "class_signals",
        lua.create_function(|lua, classes: Vec<String>| crate::runtime::class_signals(lua, classes))?,
    )?;
    // drop_gone(t, …): removes from each table the entries keyed by an
    // Instance that no longer exists (gui_input.luau prune), without a Lua
    // call and pcall closure per key.
    g.set(
        "drop_gone",
        lua.create_function(|lua, tables: mlua::Variadic<Table>| {
            let mut dead = Vec::new();
            for t in tables.iter() {
                {
                    let w = world(lua)?;
                    let d = w.d();
                    for pair in t.pairs::<Value, Value>() {
                        let (k, _) = pair?;
                        if opt_inst(&k).is_some_and(|r| d.dom.get_by_ref(r).is_none()) {
                            dead.push(k);
                        }
                    }
                }
                for k in dead.drain(..) {
                    t.raw_set(k, Value::Nil)?;
                }
            }
            Ok(())
        })?,
    )?;
    // prompts_in_reach(prompts, workspace, origin): step_prompts' first
    // test of each tracked ProximityPrompt, in the table's order, as a flat
    // list (prompt, order, position): Enabled, under `workspace`, and its
    // position (its BasePart's Position, Attachment's WorldPosition or
    // Model's pivot) within MaxActivationDistance of `origin`. Each member
    // is read through the instance __index path, as the Lua test it
    // replaces read them, without a Lua call per member (a lobby's prompts
    // were most of the GUI input step).
    g.set(
        "prompts_in_reach",
        lua.create_function(|lua, (set, ws, origin): (Table, Value, LVector3)| {
            let ws = opt_inst(&ws);
            let out = lua.create_table()?;
            for pair in set.pairs::<Value, Value>() {
                let (k, order) = pair?;
                let Some(p) = opt_inst(&k) else { continue };
                if matches!(index_entry(lua, p, "Enabled", -1)?, Value::Nil | Value::Boolean(false)) {
                    continue;
                }
                let holder = {
                    let w = world(lua)?;
                    let d = w.d();
                    if !ws.is_some_and(|o| d.is_ancestor(o, p)) {
                        continue;
                    }
                    d.dom
                        .get_by_ref(p)
                        .map(|i| i.parent())
                        .filter(|a| a.is_some())
                        .and_then(|a| d.class_of(a).map(|c| (a, c)))
                };
                let pos = match holder {
                    Some((a, c)) if rustudio_core::doc::is_a(&c, "BasePart") => {
                        v3_opt(&index_entry(lua, a, "Position", -1)?).map(|v| v.0)
                    }
                    Some((a, c)) if rustudio_core::doc::is_a(&c, "Attachment") => {
                        v3_opt(&index_entry(lua, a, "WorldPosition", -1)?).map(|v| v.0)
                    }
                    Some((a, c)) if rustudio_core::doc::is_a(&c, "Model") => Some(model_pivot(&*world(lua)?, a).pos),
                    _ => None,
                };
                let Some(pos) = pos else { continue };
                let reach = match index_entry(lua, p, "MaxActivationDistance", -1)? {
                    Value::Number(n) => n,
                    Value::Integer(n) => n as f64,
                    v => return Err(rt_err(format!("attempt to compare number <= {}", crate::cmeta::type_name(&v)))),
                };
                if ((pos - origin.0).length() as f64) <= reach {
                    out.raw_push(k)?;
                    out.raw_push(order)?;
                    out.raw_push(LVector3(pos).into_value())?;
                }
            }
            Ok(out)
        })?,
    )?;
    // local_player(): Players.LocalPlayer, read here (step_tools asks every
    // frame; svc("Players").LocalPlayer under pcall was 1 ms of each frame in
    // a large place). The Players in the tree, not a destroyed copy
    // GetService can hand back.
    g.set(
        "local_player",
        lua.create_function(|lua, ()| {
            let lp = {
                let w = world(lua)?;
                let d = w.d();
                d.dom.root().children().iter().copied().find_map(|p| {
                    if !d.dom.get_by_ref(p).is_some_and(|i| i.class == "Players") {
                        return None;
                    }
                    match d.prop(p, "LocalPlayer") {
                        Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
                        _ => None,
                    }
                })
            };
            match lp {
                Some(r) => inst_value(lua, r),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    g.set(
        "is_client",
        // (the edit DataModel's plugins see the edit viewport as a client
        // does its view: src/plugin_host/widgets_ui.rs feeds its input)
        lua.create_function(|lua, ()| Ok(world(lua).is_ok_and(|w| w.side == Side::Client || w.mode == RunMode::Edit)))?,
    )?;
    g.set(
        "is_edit",
        lua.create_function(|lua, ()| Ok(world(lua).is_ok_and(|w| w.mode == RunMode::Edit)))?,
    )?;
    g.set(
        "topbar_inset",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            Ok(w.topbar_inset(w.input.view_size[0]))
        })?,
    )?;
    g.set(
        "set_topbar_inset",
        lua.create_function(|lua, rect: LRect| {
            let mut w = world(lua)?;
            if w.topbar_inset == Some(rect) {
                return Ok(false);
            }
            w.topbar_inset = Some(rect);
            w.abs_all = true;
            w.abs_memo.clear();
            Ok(true)
        })?,
    )?;
    // A handle adornment is under the mouse or held: the edit viewport's
    // selection tools leave the press to it (Studio's priority).
    g.set(
        "set_adorn_hot",
        lua.create_function(|_, (on, handles): (bool, Option<bool>)| {
            let mut s = crate::gui::share();
            s.adorn_hot = on;
            s.adorn_handles = on && handles.unwrap_or(false);
            Ok(())
        })?,
    )?;
    // Whether a HandleAdornment has any mouse event listener connected;
    // purely visual adornments (e.g. LightGuides) must not eat viewport clicks.
    g.set(
        "adorn_interactive",
        lua.create_function(|lua, inst: Value| {
            let Some(r) = opt_inst(&inst) else {
                return Ok(false);
            };
            Ok(crate::runtime::has_any_handler(
                lua,
                r,
                &["MouseButton1Down", "MouseButton1Up", "MouseEnter", "MouseLeave"],
            ))
        })?,
    )?;
    g.set(
        "playing",
        lua.create_function(|lua, ()| {
            Ok(world(lua).is_ok_and(|w| w.side == Side::Client && w.mode == RunMode::Play && w.has_peer))
        })?,
    )?;
    g.set(
        "time",
        lua.create_function(|lua, ()| Ok(world(lua).map(|w| w.time).unwrap_or(0.0)))?,
    )?;
    g.set(
        "view",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            let v = w.input.view_size;
            Ok((v[0], v[1], w.input.mouse_xy[0], w.input.mouse_xy[1]))
        })?,
    )?;
    g.set(
        "gamepads",
        lua.create_function(|lua, ()| Ok(world(lua).map(|w| w.input.gamepad_mask()).unwrap_or(0)))?,
    )?;
    // The device in gamepad slot i (1–8), or nil: { keys = {name…},
    // held = {name = true}, axes = {name = {x, y}} }.
    g.set(
        "gamepad",
        lua.create_function(|lua, i: i64| {
            let Some(pad) = world(lua)?.input.gamepads.get((i - 1) as usize).cloned().flatten() else {
                return Ok(Value::Nil);
            };
            let t = lua.create_table()?;
            t.set("keys", lua.create_sequence_from(pad.keys.iter().copied())?)?;
            t.set("held", lua.create_table_from(pad.held.iter().map(|k| (*k, true)))?)?;
            let axes = lua.create_table()?;
            for (k, [x, y]) in &pad.axes {
                axes.set(*k, lua.create_sequence_from([*x, *y])?)?;
            }
            t.set("axes", axes)?;
            Ok(Value::Table(t))
        })?,
    )?;
    // An input event for gamepad slot i moves that slot's device with it.
    g.set(
        "gamepad_event",
        lua.create_function(|lua, (i, key, state, x, y): (i64, String, String, f32, f32)| {
            if let Some(Some(pad)) = world(lua)?.input.gamepads.get_mut((i - 1) as usize) {
                pad.apply(&key, &state, [x, y]);
            }
            Ok(())
        })?,
    )?;
    // The simulated device (Device Simulator): portrait, the whole screen's
    // size, the safe-area insets (left, top, right, bottom), ten-foot and
    // GuiService.ViewportDisplaySize's item name.
    g.set(
        "device",
        lua.create_function(|lua, ()| {
            let w = world(lua)?;
            let dev = w.input.device;
            let [sw, sh] = dev.screen_or(w.input.view_size);
            Ok((
                dev.portrait,
                dev.simulated,
                sw,
                sh,
                dev.safe[0],
                dev.safe[1],
                dev.safe[2],
                dev.safe[3],
                dev.flags.ten_foot,
                dev.display_size.enum_name(),
            ))
        })?,
    )?;
    g.set(
        "mouse",
        lua.create_function(|lua, ()| {
            // (The World borrow ends before inst_value borrows it again.)
            let m = world(lua)?.input.mouse;
            match m {
                Some(m) => inst_value(lua, m),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    g.set(
        "tool_mouse",
        lua.create_function(|lua, ()| {
            let m = world(lua)?.input.tool_mouse;
            match m {
                Some(m) => inst_value(lua, m),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    g.set(
        "menu_open",
        lua.create_function(|lua, ()| Ok(world(lua).is_ok_and(|w| w.input.menu_open)))?,
    )?;
    // Drawn box of a GuiObject last frame: x, y, w, h, canvas w, canvas h (or nil).
    g.set(
        "layout",
        lua.create_function(|lua, inst: Value| {
            let r = opt_inst(&inst).ok_or_else(|| rt_err("Instance expected"))?;
            let w = world(lua)?;
            Ok(match w.input.gui_layout.get(&r) {
                Some(b) => {
                    let c = if w.d().class_of(r).as_deref() == Some("ScrollingFrame") {
                        let cs = match w.d().prop(r, "CanvasSize") {
                            Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
                            _ => [0.0, 0.0, 2.0, 0.0],
                        };
                        b.canvas_for(cs).or(b.canvas).unwrap_or([-1.0, -1.0])
                    } else {
                        b.canvas.unwrap_or([-1.0, -1.0])
                    };
                    let t = b.text.unwrap_or([-1.0, -1.0]);
                    let win = b.window.unwrap_or([-1.0, -1.0]);
                    MultiValue::from_iter([
                        Value::Number(b.pos[0] as f64),
                        Value::Number(b.pos[1] as f64),
                        Value::Number(b.size[0] as f64),
                        Value::Number(b.size[1] as f64),
                        Value::Number(c[0] as f64),
                        Value::Number(c[1] as f64),
                        Value::Number(t[0] as f64),
                        Value::Number(t[1] as f64),
                        Value::Number(win[0] as f64),
                        Value::Number(win[1] as f64),
                        Value::Boolean(b.text_fits),
                    ])
                }
                None => MultiValue::new(),
            })
        })?,
    )?;
    // objects_at({LayerCollector…}, x, y): GetGuiObjectsAtPosition's walk
    // (gui_input.luau), native: a test place's PlayerGui has ~4,600 GuiObjects and
    // Kohl's Admin asks on every mouse move over its buttons; walked in Luau
    // through the engine that was 80+ ms a call.
    g.set(
        "objects_at",
        lua.create_function(|lua, (guis, x, y): (Vec<Value>, f64, f64)| {
            let guis: Vec<Ref> = guis.iter().filter_map(opt_inst).collect();
            let hits = {
                let mut w = world(lua)?;
                objects_at(&mut w, &guis, x as f32, y as f32)
            };
            let out = lua.create_table_with_capacity(hits.len(), 0)?;
            for (i, r) in hits.into_iter().enumerate() {
                out.raw_set(i + 1, inst_value(lua, r)?)?;
            }
            Ok(out)
        })?,
    )?;
    // The viewport GUI's shared state (crates/rustudio-engine/src/gui.rs GuiShare).
    g.set(
        "focus",
        lua.create_function(|lua, ()| match crate::gui::share().focus {
            Some(r) => inst_value(lua, r),
            None => Ok(Value::Nil),
        })?,
    )?;
    g.set(
        "set_focus",
        lua.create_function(|_, inst: Value| {
            let r = opt_inst(&inst);
            let mut sh = crate::gui::share();
            sh.focus = r;
            sh.focus_req.push(r);
            Ok(())
        })?,
    )?;
    g.set(
        "sync_tb_sel",
        lua.create_function(|_, (inst, cur, sel): (Value, Option<i32>, Option<i32>)| {
            if let Some(r) = opt_inst(&inst) {
                let mut sh = crate::gui::share();
                if let Some(c) = cur {
                    sh.tb_cursor.insert(r, c);
                }
                if let Some(s) = sel {
                    sh.tb_sel.insert(r, s);
                }
                sh.tb_script_sel.push((r, cur, sel));
            }
            Ok(())
        })?,
    )?;
    g.set(
        "take_focus_click",
        lua.create_function(|_, inst: Value| {
            let Some(r) = opt_inst(&inst) else { return Ok(None) };
            let mut sh = crate::gui::share();
            if sh.tb_focus_click.is_some_and(|(fr, _)| fr == r) {
                Ok(sh.tb_focus_click.take().map(|(_, pos)| pos as i32))
            } else {
                Ok(None)
            }
        })?,
    )?;
    g.set(
        "set_text_silent",
        lua.create_function(|lua, (inst, text): (Value, String)| {
            if let Some(r) = opt_inst(&inst) {
                let mut w = world(lua)?;
                let d = w.dm();
                if d.exists(r) {
                    d.set_prop_live(r, rbx_dom_weak::ustr("Text"), Variant::String(text));
                }
            }
            Ok(())
        })?,
    )?;
    // Sync GuiService.SelectedCoreObject into the Document so gui_walk can draw
    // the white keyboard/gamepad focus ring around the selected CoreGui object.
    g.set(
        "set_selected_core",
        lua.create_function(|lua, (gs, inst): (Value, Value)| {
            if let Some(gs_r) = opt_inst(&gs) {
                let target = opt_inst(&inst).unwrap_or_else(Ref::none);
                let mut w = world(lua)?;
                let d = w.dm();
                if d.exists(gs_r) {
                    d.set_prop_live(gs_r, rbx_dom_weak::ustr("SelectedCoreObject"), Variant::Ref(target));
                }
            }
            Ok(())
        })?,
    )?;
    g.set(
        "set_core_menu_open",
        lua.create_function(|_, open: bool| {
            crate::gui::share().core_menu_open = open;
            Ok(())
        })?,
    )?;
    // Fast native class scan over DataModel skipping CorePackages (49k+ ModuleScripts),
    // replacing full-tree Lua game:GetDescendants() scans at Play startup.
    g.set(
        "find_classes",
        lua.create_function(|lua, classes: Vec<String>| {
            let found = {
                let w = world(lua)?;
                let d = w.d();
                let mut out = Vec::new();
                let mut stack = vec![d.dom.root_ref()];
                while let Some(r) = stack.pop() {
                    let Some(inst) = d.dom.get_by_ref(r) else { continue };
                    if inst.class == "CorePackages" {
                        continue;
                    }
                    if classes.iter().any(|c| rustudio_core::doc::is_a(&inst.class, c)) {
                        out.push(r);
                    }
                    for &child in inst.children().iter().rev() {
                        stack.push(child);
                    }
                }
                out
            };
            let t = lua.create_table_with_capacity(found.len(), 0)?;
            for (i, r) in found.into_iter().enumerate() {
                t.raw_set(i + 1, inst_value(lua, r)?)?;
            }
            Ok(t)
        })?,
    )?;
    g.set(
        "profile_step",
        lua.create_function(|_, (phase, step, args): (u8, Function, MultiValue)| {
            let name = match phase {
                1 => "input_prune",
                2 => "input_styles",
                3 => "input_styles_rules",
                6 => "input_styles_apply",
                8 => "input_styles_write",
                9 => "input_styles_restore",
                10 => "input_styles_pseudo",
                11 => "input_styles_links",
                12 => "input_fx",
                13 => "input_inspect",
                14 => "input_tracking",
                15 => "input_topbar",
                16 => "input_focus",
                17 => "input_tools",
                18 => "input_pages",
                19 => "input_drags",
                20 => "input_adorns",
                21 => "input_mouse",
                22 => "input_prompts",
                23 => "input_ui_buttons",
                24 => "input_refresh",
                _ => return Err(rt_err("unknown GUI step phase")),
            };
            let _scope = rustudio_core::bench::scope(name);
            step.call::<()>(args)
        })?,
    )?;
    // Native StyleSheet selector matching, kept per StyleLink across
    // restyles (`style_match::LinkMatch`): `style_match_new()` makes a
    // link's state, `style_match_update` matches again only the subtrees
    // that changed and returns only the nodes whose rules changed.
    g.set("style_match_new", lua.create_function(|lua, ()| style_match::new_link_match(lua))?)?;
    g.set(
        "style_match_update",
        lua.create_function(
            |lua, (state, root, rules, focused, tops, queries): (mlua::AnyUserData, Value, Table, Vec<Value>, Value, Value)| {
                style_match::match_update(lua, state, root, rules, focused, tops, queries)
            },
        )?,
    )?;
    g.set(
        "style_selector_error",
        lua.create_function(|lua, rule: Value| {
            let Some(r) = opt_inst(&rule) else { return Ok(String::new()) };
            let w = world(lua)?;
            Ok(style_match::selector::rule_selector_error(w.d(), r))
        })?,
    )?;
    g.set(
        "style_selector_anchored",
        lua.create_function(|_, s: String| Ok(style_match::is_anchored(&s)))?,
    )?;
    g.set(
        "style_pseudo_target",
        lua.create_function(|lua, (inst, active, text): (Value, bool, String)| {
            let Some(r) = opt_inst(&inst) else {
                return Ok((Value::Nil, Value::Nil, Value::Nil, Value::String(lua.create_string("Argument 1 missing or nil")?)));
            };
            let (class, capable) = {
                let w = world(lua)?;
                let c = w.d().class_of(r).map(|u| u.to_string()).unwrap_or_default();
                let cap = rustudio_core::doc::is_a(&c, "GuiBase2d");
                (c, cap)
            };
            match style_match::selector::pseudo_target(&class, capable, active, &text) {
                Ok(style_match::selector::PseudoTarget::Own) => {
                    Ok((Value::String(lua.create_string("own")?), Value::Nil, Value::Nil, Value::Nil))
                }
                Ok(style_match::selector::PseudoTarget::Pseudo(cls, name)) => {
                    let nv = match name {
                        Some(n) => Value::String(lua.create_string(n.as_str())?),
                        None => Value::Nil,
                    };
                    Ok((
                        Value::String(lua.create_string("pseudo")?),
                        Value::String(lua.create_string(cls.as_str())?),
                        nv,
                        Value::Nil,
                    ))
                }
                Err(msg) => Ok((Value::Nil, Value::Nil, Value::Nil, Value::String(lua.create_string(msg)?))),
            }
        })?,
    )?;
    g.set(
        "style_member_kind",
        lua.create_function(|_, (class, prop): (String, String)| {
            let is_prop = rustudio_core::api::get()
                .and_then(|a| a.lookup(&class, &prop))
                .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property)
                || rustudio_core::doc::db()
                    .classes
                    .get(class.as_str())
                    .is_some_and(|c| c.properties.contains_key(prop.as_str()));
            Ok(is_prop)
        })?,
    )?;
    // Roblox's per-class styleable property table (adapted from
    // roblox-engine-emulator data/styled-properties.txt & styles/cast.rs).
    g.set(
        "style_prop_target",
        lua.create_function(|lua, (class, prop): (String, String)| {
            if let Some(target) = style_prop_target_for(&class, &prop) {
                Ok(Value::String(lua.create_string(target)?))
            } else {
                Ok(Value::Nil)
            }
        })?,
    )?;
    g.set(
        "style_f32",
        lua.create_function(|_, n: f64| Ok((n as f32) as f64))?,
    )?;
    // Casts and clamps a StyleRule property value to the target property's Roblox type
    // (adapted from roblox-engine-emulator src/styles/cast.rs).
    // Returns (ok, canon_or_err, val):
    // - (true, canon_key, value) on success
    // - (false, err_msg, nil) on cast failure (caller logs warning)
    // - (false, nil, nil) when silently refused / not styleable
    g.set(
        "style_cast_prop",
        lua.create_function(|lua, (inst_v, prop, val): (Value, String, Value)| {
            let Some(r) = opt_inst(&inst_v) else {
                return Ok((false, Value::Nil, Value::Nil));
            };
            let cls = world(lua)?.d().class_of(r).map(|c| c.to_string()).unwrap_or_default();
            let Some(canon) = style_prop_target_for(&cls, &prop) else {
                return Ok((false, Value::Nil, Value::Nil));
            };
            let from_name = style_value_type_name(&val);
            // Legacy Font -> FontFace via font_enum::face_of_enum.
            if prop == "Font" && canon == "FontFace" {
                if let Some(e) = opt_ud::<LEnumItem>(&val) {
                    if e.enum_type == "Font" {
                        if let Some(face) = crate::font_enum::face_of_enum(e.value) {
                            return Ok((
                                true,
                                Value::String(lua.create_string("FontFace")?),
                                Value::UserData(lua.create_userdata(LFont(face))?),
                            ));
                        }
                    }
                }
                return Ok((
                    false,
                    Value::String(lua.create_string("Variant cast failed")?),
                    Value::Nil,
                ));
            }
            // Legacy BackgroundColor / TextColor must receive BrickColor or Color3.
            let is_legacy_bc = (prop == "BackgroundColor" && canon == "BackgroundColor3")
                || (prop == "TextColor" && canon == "TextColor3");
            if is_legacy_bc
                && opt_ud::<LColor3>(&val).is_none()
                && opt_ud::<LBrickColor>(&val).is_none()
            {
                return Ok((
                    false,
                    Value::String(lua.create_string(format!("Unable to cast {from_name} to BrickColor"))?),
                    Value::Nil,
                ));
            }
            let (canon_key, vt, en_owned): (&str, VariantType, Option<String>) =
                if let Some((ck, dt, ro)) = prop_desc(&cls, canon) {
                    if ro {
                        return Ok((false, Value::Nil, Value::Nil));
                    }
                    match dt {
                        rbx_reflection::DataType::Value(t) => (ck, t, None),
                        rbx_reflection::DataType::Enum(e) => (ck, VariantType::Enum, Some(e.to_owned())),
                        _ => return Ok((false, Value::Nil, Value::Nil)),
                    }
                } else if let Some(s) = stored(&cls, canon) {
                    (s.1, s.2, (!s.3.is_empty()).then(|| s.3.to_string()))
                } else if cls == "Path2D" {
                    match canon {
                        "Closed" | "Visible" => (canon, VariantType::Bool, None),
                        "Color3" => (canon, VariantType::Color3, None),
                        "Thickness" => (canon, VariantType::Float32, None),
                        "ZIndex" => (canon, VariantType::Int32, None),
                        _ => return Ok((false, Value::Nil, Value::Nil)),
                    }
                } else {
                    return Ok((false, Value::Nil, Value::Nil));
                };
            let en = en_owned.as_deref();
            match vt {
                VariantType::Float32 | VariantType::Float64 | VariantType::Int32 | VariantType::Int64 => {
                    let to_name = match vt {
                        VariantType::Int32 => "int",
                        VariantType::Int64 => "int64",
                        VariantType::Float32 => "float",
                        _ => "double",
                    };
                    let num_val = match &val {
                        Value::Number(n) => Some(*n),
                        Value::Integer(n) => Some(*n as f64),
                        Value::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
                        Value::String(s) => s.to_str().ok().and_then(|t| style_text_number(&t)),
                        _ => None,
                    };
                    let Some(n) = num_val else {
                        return Ok((
                            false,
                            Value::String(lua.create_string(format!("Unable to cast {from_name} to {to_name}"))?),
                            Value::Nil,
                        ));
                    };
                    let typed = match vt {
                        VariantType::Int32 => {
                            let r = n.round() + 0.0;
                            if r >= i32::MIN as f64 && r <= i32::MAX as f64 {
                                r
                            } else {
                                i32::MIN as f64
                            }
                        }
                        VariantType::Int64 => {
                            let r = n.round() + 0.0;
                            if r.is_finite() && r.abs() < 9.223372036854775808e18 {
                                r
                            } else {
                                0.0
                            }
                        }
                        VariantType::Float32 => (n as f32) as f64,
                        _ => n,
                    };
                    let Some(clamped) = style_apply_number_limit(&cls, canon_key, typed) else {
                        return Ok((false, Value::Nil, Value::Nil));
                    };
                    let out_lua = match vt {
                        VariantType::Int32 => Value::Number(clamped),
                        VariantType::Int64 => Value::Number(clamped),
                        VariantType::Float32 => Value::Number((clamped as f32) as f64),
                        _ => Value::Number(clamped),
                    };
                    return Ok((true, Value::String(lua.create_string(canon_key)?), out_lua));
                }
                VariantType::Bool => {
                    let b = match &val {
                        Value::Boolean(b) => Some(*b),
                        Value::Number(n) => Some(*n != 0.0),
                        Value::Integer(n) => Some(*n != 0),
                        Value::String(s) => match s.to_str().ok().as_deref() {
                            Some("true") => Some(true),
                            Some("false") => Some(false),
                            _ => None,
                        },
                        _ => None,
                    };
                    let Some(b) = b else {
                        return Ok((
                            false,
                            Value::String(lua.create_string(format!("Unable to cast {from_name} to bool"))?),
                            Value::Nil,
                        ));
                    };
                    return Ok((true, Value::String(lua.create_string(canon_key)?), Value::Boolean(b)));
                }
                VariantType::String => {
                    let text = match &val {
                        Value::String(s) => Some(s.to_str()?.to_string()),
                        Value::Number(n) => Some(style_format_number_text(*n)),
                        Value::Integer(n) => Some(n.to_string()),
                        Value::Boolean(b) => Some(if *b { "true" } else { "false" }.to_string()),
                        _ => {
                            if let Some(c) = opt_ud::<LColor3>(&val) {
                                Some(format!(
                                    "{}, {}, {}",
                                    style_format_g6(c.0[0] as f64),
                                    style_format_g6(c.0[1] as f64),
                                    style_format_g6(c.0[2] as f64),
                                ))
                            } else if let Some(e) = opt_ud::<LEnumItem>(&val) {
                                Some(e.name.clone())
                            } else {
                                None
                            }
                        }
                    };
                    let Some(s) = text else {
                        return Ok((
                            false,
                            Value::String(lua.create_string(format!("Unable to cast {from_name} to string"))?),
                            Value::Nil,
                        ));
                    };
                    return Ok((
                        true,
                        Value::String(lua.create_string(canon_key)?),
                        Value::String(lua.create_string(s)?),
                    ));
                }
                VariantType::Color3 => {
                    let c3 = if let Some(c) = opt_ud::<LColor3>(&val) {
                        Some(c.0)
                    } else if let Some(bc) = opt_ud::<LBrickColor>(&val) {
                        let c = bc.0.to_color3uint8();
                        Some([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0])
                    } else {
                        None
                    };
                    let Some(rgb) = c3 else {
                        return Ok((
                            false,
                            Value::String(lua.create_string(format!("Unable to cast {from_name} to Color3"))?),
                            Value::Nil,
                        ));
                    };
                    return Ok((
                        true,
                        Value::String(lua.create_string(canon_key)?),
                        Value::UserData(lua.create_userdata(LColor3(rgb))?),
                    ));
                }
                VariantType::Enum => {
                    if let (Some(e), Some(expected_enum)) = (opt_ud::<LEnumItem>(&val), en) {
                        if e.enum_type == expected_enum {
                            return Ok((true, Value::String(lua.create_string(canon_key)?), val));
                        }
                    }
                    return Ok((
                        false,
                        Value::String(lua.create_string("Variant cast failed")?),
                        Value::Nil,
                    ));
                }
                VariantType::Vector2 => {
                    let Some(v) = opt_ud::<LVector2>(&val) else {
                        return Ok((
                            false,
                            Value::String(lua.create_string(format!("Unable to cast {from_name} to Vector2"))?),
                            Value::Nil,
                        ));
                    };
                    let out_v = if canon_key == "AnchorPoint" && rustudio_core::doc::is_a(&cls, "GuiObject") {
                        glam::Vec2::new(v.0.x.clamp(0.0, 1.0), v.0.y.clamp(0.0, 1.0))
                    } else {
                        v.0
                    };
                    return Ok((
                        true,
                        Value::String(lua.create_string(canon_key)?),
                        Value::UserData(lua.create_userdata(LVector2(out_v))?),
                    ));
                }
                VariantType::Content | VariantType::ContentId => {
                    if let Value::String(s) = &val {
                        let text = s.to_str()?;
                        let c = if text.is_empty() {
                            rbx_dom_weak::types::Content::none()
                        } else {
                            rbx_dom_weak::types::Content::from(text.to_string())
                        };
                        let out_lua = if vt == VariantType::Content {
                            Value::UserData(lua.create_userdata(crate::runtime::editable::LContent(c))?)
                        } else {
                            Value::String(lua.create_string(text.as_ref())?)
                        };
                        return Ok((true, Value::String(lua.create_string(canon_key)?), out_lua));
                    }
                    let existing = world(lua)?.d().prop(r, canon_key);
                    if let Ok(var) = lua_to_variant(canon_key, &val, vt, en, existing.as_ref()) {
                        let out_lua = variant_to_lua(lua, &var, en)?;
                        return Ok((true, Value::String(lua.create_string(canon_key)?), out_lua));
                    }
                    return Ok((
                        false,
                        Value::String(lua.create_string(format!("Unable to cast {from_name} to Content"))?),
                        Value::Nil,
                    ));
                }
                _ => {
                    let existing = world(lua)?.d().prop(r, canon_key);
                    if let Ok(var) = lua_to_variant(canon_key, &val, vt, en, existing.as_ref()) {
                        let out_lua = variant_to_lua(lua, &var, en)?;
                        return Ok((true, Value::String(lua.create_string(canon_key)?), out_lua));
                    }
                    let to_name = format!("{vt:?}");
                    return Ok((
                        false,
                        Value::String(lua.create_string(format!("Unable to cast {from_name} to {to_name}"))?),
                        Value::Nil,
                    ));
                }
            }
        })?,
    )?;
    g.set(
        "style_font_to_enum",
        lua.create_function(|lua, face_v: Value| {
            let Some(f) = opt_ud::<LFont>(&face_v) else {
                return Ok(Value::Nil);
            };
            let val = crate::font_enum::enum_of_face(&f.0);
            variant_to_lua(lua, &Variant::Enum(rbx_dom_weak::types::Enum::from_u32(val)), Some("Font"))
        })?,
    )?;
    g.set(
        "styled_prop_signal",
        lua.create_function(|lua, (inst_v, prop): (Value, String)| {
            let Some(r) = opt_inst(&inst_v) else {
                return Err(rt_err("GetStyledPropertyChangedSignal: Instance expected"));
            };
            let cls = world(lua)?.d().class_of(r).map(|c| c.to_string()).unwrap_or_default();
            let is_prop = rustudio_core::api::get()
                .and_then(|a| a.lookup(&cls, &prop))
                .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property)
                || rustudio_core::doc::db()
                    .classes
                    .get(cls.as_str())
                    .is_some_and(|c| c.properties.contains_key(prop.as_str()));
            if !is_prop {
                return Err(rt_err(format!("{prop} is not a valid property name.")));
            }
            let canon = style_prop_target_for(&cls, &prop).unwrap_or(prop.as_str());
            signal(lua, r, &format!("StyledProp:{canon}"))
        })?,
    )?;
    // The StyleLinks that apply this restyle, as `{ link, sheet, root, covered }`:
    // a link with a StyleSheet, a Parent and in the DataModel. `covered` when
    // another link to the same sheet styles the same root (earlier in the
    // list) or an ancestor of it, so its pass matches this subtree too.
    // Native because CoreGui carries hundreds of links and the pairwise
    // IsDescendantOf check cost ~1 ms per restyle in Luau.
    g.set(
        "style_links",
        lua.create_function(|lua, list: Vec<Value>| {
            let entries: Vec<(Ref, Ref, Ref, bool)> = {
                let w = world(lua)?;
                let d = w.d();
                let dm = d.dom.root_ref();
                let k_sheet = rbx_dom_weak::ustr("StyleSheet");
                let live: Vec<(Ref, Ref, Ref)> = list
                    .iter()
                    .filter_map(opt_inst)
                    .filter_map(|link| {
                        let inst = d.dom.get_by_ref(link)?;
                        let sheet = match inst.properties.get(&k_sheet) {
                            Some(Variant::Ref(s)) if d.dom.get_by_ref(*s).is_some() => *s,
                            _ => return None,
                        };
                        let root = inst.parent();
                        (root.is_some() && d.is_ancestor(dm, link) && d.is_ancestor(dm, sheet))
                            .then_some((link, sheet, root))
                    })
                    .collect();
                let mut roots: rustc_hash::FxHashMap<Ref, rustc_hash::FxHashSet<Ref>> = Default::default();
                for &(_, sheet, root) in &live {
                    roots.entry(sheet).or_default().insert(root);
                }
                let mut seen: rustc_hash::FxHashSet<(Ref, Ref)> = Default::default();
                live.into_iter()
                    .map(|(link, sheet, root)| {
                        let same_root = !seen.insert((sheet, root));
                        let set = &roots[&sheet];
                        let mut covered = same_root;
                        let mut cur = d.dom.get_by_ref(root).map(|i| i.parent());
                        while let Some(p) = cur.filter(|p| p.is_some() && !covered) {
                            covered = set.contains(&p);
                            cur = d.dom.get_by_ref(p).map(|i| i.parent());
                        }
                        (link, sheet, root, covered)
                    })
                    .collect()
            };
            let out = lua.create_table_with_capacity(entries.len(), 0)?;
            for (i, (link, sheet, root, covered)) in entries.into_iter().enumerate() {
                let e = lua.create_table_with_capacity(0, 4)?;
                e.raw_set("link", inst_value(lua, link)?)?;
                e.raw_set("sheet", inst_value(lua, sheet)?)?;
                e.raw_set("root", inst_value(lua, root)?)?;
                e.raw_set("covered", covered)?;
                out.raw_set(i + 1, e)?;
            }
            Ok(out)
        })?,
    )?;
    // Property writes since the last call (or the last style_props_discard),
    // of the properties StyleRules set (`style_prop_names`): `(all, insts,
    // props)`, one pair per instance and property; `all` when the journal
    // lost track (the restyle then reads every styled property). step_styles
    // calls it every pass, so a script's write to a styled property (an
    // override, or a reset to the class default that hands it back to the
    // sheet) is seen the frame it happens without reading the properties.
    let style_names: std::rc::Rc<std::cell::RefCell<rustc_hash::FxHashSet<rbx_dom_weak::Ustr>>> = Default::default();
    let names = style_names.clone();
    g.set(
        "style_prop_names",
        lua.create_function(move |_, list: Vec<String>| {
            *names.borrow_mut() = list.iter().map(|s| rbx_dom_weak::ustr(s)).collect();
            Ok(())
        })?,
    )?;
    g.set(
        "style_written",
        lua.create_function(move |lua, ()| {
            let names = style_names.borrow();
            let mut seen: rustc_hash::FxHashSet<(Ref, rbx_dom_weak::Ustr)> = Default::default();
            let mut pairs = Vec::new();
            let ok = {
                let mut w = world(lua)?;
                w.dm().visit_marks_for(rustudio_core::doc::Reader::StyleProps, |mark| {
                    if let rustudio_core::doc::Mark::Prop(r, name) = *mark {
                        if names.contains(&name) && seen.insert((r, name)) {
                            pairs.push((r, name));
                        }
                    }
                })
            };
            let insts = lua.create_table_with_capacity(pairs.len(), 0)?;
            let props = lua.create_table_with_capacity(pairs.len(), 0)?;
            for (i, (r, name)) in pairs.into_iter().enumerate() {
                insts.raw_set(i + 1, inst_value(lua, r)?)?;
                props.raw_set(i + 1, name.as_str())?;
            }
            Ok((!ok, insts, props))
        })?,
    )?;
    g.set(
        "style_props_discard",
        lua.create_function(|lua, ()| {
            let mut w = world(lua)?;
            w.dm().discard_marks_for(rustudio_core::doc::Reader::StyleProps);
            Ok(())
        })?,
    )?;
    // Publish StyleSheet styled-property deltas into GuiShare's isolated overlay
    // so gui.rs / gui_walk.rs / runtime_ext::abs_now read styled values while DOM
    // Instance.properties remains unmutated for scripts.
    g.set(
        "style_sync_overlay",
        lua.create_function(
            |lua,
             (set_insts, set_keys, set_vals, del_insts, del_keys): (
                Option<Table>,
                Option<Table>,
                Option<Table>,
                Option<Table>,
                Option<Table>,
            )| {
                let mut sets: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
                let mut dels: Vec<(Ref, Option<rbx_dom_weak::Ustr>)> = Vec::new();
                let mut marks: Vec<rustudio_core::doc::Mark> = Vec::new();
                let doc_id = {
                    let w = world(lua)?;
                    let d = w.d();
                    if let (Some(insts), Some(keys), Some(vals)) = (set_insts, set_keys, set_vals) {
                        let n = insts.raw_len();
                        sets.reserve(n);
                        for i in 1..=n {
                            let Ok(iv) = insts.raw_get::<Value>(i) else { continue };
                            let Some(r) = opt_inst(&iv) else { continue };
                            let Ok(k_str) = keys.raw_get::<String>(i) else { continue };
                            let Ok(val) = vals.raw_get::<Value>(i) else { continue };
                            let Some(cls) = d.class_of(r) else { continue };
                            let Some(canon) = style_prop_target_for(cls.as_str(), &k_str) else { continue };
                            let desc: Option<(&str, VariantType, Option<String>)> =
                                if let Some((ck, dt, ro)) = prop_desc(cls.as_str(), canon) {
                                    if ro {
                                        None
                                    } else {
                                        match dt {
                                            rbx_reflection::DataType::Value(t) => Some((ck, t, None)),
                                            rbx_reflection::DataType::Enum(e) => Some((ck, VariantType::Enum, Some(e.to_owned()))),
                                            _ => None,
                                        }
                                    }
                                } else if let Some(s) = stored(cls.as_str(), canon) {
                                    Some((s.1, s.2, (!s.3.is_empty()).then(|| s.3.to_string())))
                                } else if cls.as_str() == "Path2D" {
                                    match canon {
                                        "Closed" | "Visible" => Some((canon, VariantType::Bool, None)),
                                        "Color3" => Some((canon, VariantType::Color3, None)),
                                        "Thickness" => Some((canon, VariantType::Float32, None)),
                                        "ZIndex" => Some((canon, VariantType::Int32, None)),
                                        _ => None,
                                    }
                                } else {
                                    None
                                };
                            let Some((ck, vt, en_owned)) = desc else { continue };
                            let existing = d.prop(r, ck);
                            if let Ok(var) = lua_to_variant(ck, &val, vt, en_owned.as_deref(), existing.as_ref()) {
                                let uk = rbx_dom_weak::ustr(ck);
                                sets.push((r, uk, var));
                                marks.push(rustudio_core::doc::Mark::Prop(r, uk));
                            }
                        }
                    }
                    if let (Some(insts), Some(keys)) = (del_insts, del_keys) {
                        let n = insts.raw_len();
                        dels.reserve(n);
                        for i in 1..=n {
                            let Ok(iv) = insts.raw_get::<Value>(i) else { continue };
                            let Some(r) = opt_inst(&iv) else { continue };
                            let k_opt = match keys.raw_get::<Value>(i) {
                                Ok(Value::String(s)) => {
                                    let st = s.to_str()?;
                                    if st.is_empty() { None } else { Some(rbx_dom_weak::ustr(&st)) }
                                }
                                _ => None,
                            };
                            match k_opt {
                                Some(uk) => marks.push(rustudio_core::doc::Mark::Prop(r, uk)),
                                None => marks.push(rustudio_core::doc::Mark::Tree(r)),
                            }
                            dels.push((r, k_opt));
                        }
                    }
                    d.id
                };
                if !sets.is_empty() || !dels.is_empty() {
                    crate::gui::update_styled_props(doc_id, &sets, &dels);
                    if let Ok(mut w) = world(lua) {
                        crate::runtime::ext::note_styled_marks(&mut w, &marks);
                    }
                }
                Ok(())
            },
        )?,
    )?;
    // Style application depends on the linked roots and their sheets, not
    // on edits elsewhere in the DataModel. Track linked UI trees separately
    // from watched StyleSheets so UI-only edits (e.g. Esc menu toggle) keep
    // cached sheet rules intact, and skip non-UI script/CorePackages subtrees.
    // A sheet's rules depend only on its own subtree (rules, queries, tokens)
    // and the sheets it derives from, which are watched roots themselves, so
    // edits above a sheet (a CoreGui ScreenGui toggling) never invalidate them.
    // Per root, whether its selector matches can have changed (`dirty`):
    // its subtree's structure, or a Name / Tags / Interactable a selector
    // reads. The other roots' matches are reused by step_styles: opening
    // the Esc menu restyles the menu's roots, not the top bar's or chat's.
    #[derive(Default)]
    struct StyleWatch {
        document: u64,
        tree_roots: rustc_hash::FxHashSet<Ref>,
        /// Each watched UI instance → the nearest tree root at or above it
        /// (for an instance destroyed since: where it was).
        tree_members: rustc_hash::FxHashMap<Ref, Ref>,
        tree_ancestors: rustc_hash::FxHashSet<Ref>,
        sheet_roots: rustc_hash::FxHashSet<Ref>,
        sheet_members: rustc_hash::FxHashSet<Ref>,
    }
    let watch = std::rc::Rc::new(std::cell::RefCell::new(StyleWatch::default()));
    let reader = watch.clone();
    let read_roots = |roots: Vec<Value>| roots.iter().filter_map(opt_inst).collect::<rustc_hash::FxHashSet<_>>();
    // Returns (any_changed, sheets_changed, dirty): `dirty` maps each tree
    // root whose matches may have changed to the instances under it whose
    // subtrees changed (built, moved, destroyed, renamed, retagged), or is
    // `true` for all. Instances added under a watched root become members
    // here, so a later move or Destroy finds the root they were under.
    g.set(
        "style_watch_changed",
        lua.create_function(move |lua, ()| {
            let _scope = rustudio_core::bench::scope("input_style_watch_changed");
            let (any_changed, sheets_changed, dirty, sel_rules_all, sel_rules_dirty) = {
                let mut w = world(lua)?;
                let d = w.dm();
                let mut watch = reader.borrow_mut();
                if watch.document != d.id {
                    return Ok((true, true, Value::Boolean(true), true, Value::Nil));
                }
                let rustudio_core::doc::Marks::Some(marks) = d.take_style_marks() else {
                    rustudio_core::bench::add("input_style_journal_miss", 0.0, 1);
                    return Ok((true, true, Value::Boolean(true), true, Value::Nil));
                };
                let mut any_changed = false;
                let mut sheets_changed = false;
                let mut sel_rules_all = false;
                let mut sel_rules_dirty: Vec<Ref> = Vec::new();
                let mut dirty: rustc_hash::FxHashMap<Ref, Vec<Ref>> = Default::default();
                let mut joined: Vec<(Ref, Ref)> = Vec::new();
                // The tree roots at or above an instance, worked out once per
                // instance: a React commit marks hundreds of siblings under
                // the same parents.
                let mut above: rustc_hash::FxHashMap<Ref, std::rc::Rc<Vec<Ref>>> = Default::default();
                let mut roots_above = |x: Ref| -> std::rc::Rc<Vec<Ref>> {
                    let mut path = Vec::new();
                    let mut cur = x;
                    let mut known = std::rc::Rc::new(Vec::new());
                    while cur.is_some() {
                        if let Some(k) = above.get(&cur) {
                            known = k.clone();
                            break;
                        }
                        path.push(cur);
                        cur = d.dom.get_by_ref(cur).map_or(Ref::none(), |i| i.parent());
                    }
                    for &node in path.iter().rev() {
                        if watch.tree_roots.contains(&node) {
                            let mut v = (*known).clone();
                            v.push(node);
                            known = std::rc::Rc::new(v);
                        }
                        above.insert(node, known.clone());
                    }
                    known
                };
                for &mark in &marks {
                    let (r, matching) = match mark {
                        rustudio_core::doc::Mark::Tree(r) => {
                            if !sel_rules_all
                                && d.class_of(r).is_some_and(|c| {
                                    matches!(c.as_str(), "StyleRule" | "StyleSheet" | "StyleQuery" | "StyleDerive")
                                })
                            {
                                sel_rules_all = true;
                            }
                            (r, true)
                        }
                        rustudio_core::doc::Mark::Prop(r, name) => {
                            if !sel_rules_all
                                && name.as_str() == "Selector"
                                && d.class_of(r).as_deref() == Some("StyleRule")
                            {
                                sel_rules_dirty.push(r);
                            }
                            (r, matches!(name.as_str(), "Name" | "Tags" | "Interactable"))
                        }
                    };
                    if watch.sheet_members.contains(&r) {
                        any_changed = true;
                        sheets_changed = true;
                        sel_rules_all = true;
                        break;
                    }
                    let member = watch.tree_members.get(&r).copied();
                    if member.is_some() || watch.tree_ancestors.contains(&r) {
                        any_changed = true;
                    }
                    let live = d.dom.get_by_ref(r).is_some();
                    if matches!(mark, rustudio_core::doc::Mark::Tree(_)) && live {
                        // (a new member can enter an old watched root, or a
                        // new sheet rule enter a sheet)
                        let mut cur = d.dom.get_by_ref(r).map_or(Ref::none(), |i| i.parent());
                        while let Some(i) = d.dom.get_by_ref(cur) {
                            if watch.sheet_roots.contains(&cur) {
                                sheets_changed = true;
                                break;
                            }
                            cur = i.parent();
                        }
                        if sheets_changed {
                            any_changed = true;
                            sel_rules_all = true;
                            break;
                        }
                    }
                    if !matching {
                        continue;
                    }
                    // Dirty both current ancestors (if live) and where it used
                    // to live (`member`), so reparenting out or `:Destroy()`
                    // (which leaves the instance in `d.dom` as an orphan)
                    // invalidates the old root's match_cache too.
                    if live {
                        let roots = roots_above(r);
                        if let Some(&near) = roots.last() {
                            any_changed = true;
                            for &root in roots.iter() {
                                dirty.entry(root).or_default().push(r);
                            }
                            if matches!(mark, rustudio_core::doc::Mark::Tree(_)) {
                                joined.push((r, near));
                            }
                        }
                    }
                    if let Some(near) = member {
                        let roots = roots_above(near);
                        if !roots.is_empty() {
                            any_changed = true;
                            for &root in roots.iter() {
                                dirty.entry(root).or_default().push(r);
                            }
                        }
                    }
                }
                // (each joined subtree's members → the nearest root above
                // them, as style_watch_reset records them)
                let mut stack: Vec<(Ref, Ref)> = Vec::new();
                for (r, near) in joined {
                    stack.push((r, near));
                    while let Some((x, near)) = stack.pop() {
                        let Some(inst) = d.dom.get_by_ref(x) else { continue };
                        if style_match::skip_non_ui_class(inst.class.as_str()) {
                            continue;
                        }
                        if watch.tree_members.insert(x, near) == Some(near) && x != r {
                            continue;
                        }
                        let carry = if watch.tree_roots.contains(&x) { x } else { near };
                        stack.extend(inst.children().iter().map(|&c| (c, carry)));
                    }
                }
                (any_changed, sheets_changed, dirty, sel_rules_all, sel_rules_dirty)
            };
            let dirty_val = if dirty.is_empty() {
                Value::Nil
            } else {
                let t = lua.create_table_with_capacity(0, dirty.len())?;
                for (root, tops) in dirty {
                    t.raw_set(
                        inst_value(lua, root)?,
                        lua.create_sequence_from(
                            tops.into_iter().map(|r| inst_value(lua, r)).collect::<mlua::Result<Vec<_>>>()?,
                        )?,
                    )?;
                }
                Value::Table(t)
            };
            let sel_dirty_val = if sel_rules_all || sel_rules_dirty.is_empty() {
                Value::Nil
            } else {
                let s = lua.create_table_with_capacity(sel_rules_dirty.len(), 0)?;
                for (i, r) in sel_rules_dirty.into_iter().enumerate() {
                    s.raw_set(i + 1, inst_value(lua, r)?)?;
                }
                Value::Table(s)
            };
            Ok((any_changed, sheets_changed, dirty_val, sel_rules_all, sel_dirty_val))
        })?,
    )?;
    g.set(
        "style_watch_reset",
        lua.create_function(move |lua, (tree_roots, sheet_roots): (Vec<Value>, Option<Vec<Value>>)| {
            let tree_roots = read_roots(tree_roots);
            let sheet_roots = read_roots(sheet_roots.unwrap_or_default());
            let mut w = world(lua)?;
            let d = w.dm();
            let mut watch = watch.borrow_mut();
            let _scope = rustudio_core::bench::scope("input_style_watch_reset");
            watch.tree_members.clear();
            watch.tree_ancestors.clear();
            watch.sheet_members.clear();
            // (each member → the nearest root above its parent: for a
            // member, the root it is under; for a nested root, the one
            // enclosing it, which stays dirty-able when it is destroyed)
            let mut stack: Vec<(Ref, Ref)> = Vec::new();
            for &root in &tree_roots {
                if d.dom.get_by_ref(root).is_none() {
                    continue;
                }
                let mut enclosing = root;
                let mut cur = d.dom.get_by_ref(root).map_or(Ref::none(), |i| i.parent());
                while let Some(i) = d.dom.get_by_ref(cur) {
                    if tree_roots.contains(&cur) {
                        enclosing = cur;
                        break;
                    }
                    cur = i.parent();
                }
                stack.push((root, enclosing));
                while let Some((r, near)) = stack.pop() {
                    let Some(inst) = d.dom.get_by_ref(r) else { continue };
                    if style_match::skip_non_ui_class(inst.class.as_str()) {
                        continue;
                    }
                    if watch.tree_members.contains_key(&r) {
                        continue;
                    }
                    watch.tree_members.insert(r, near);
                    let carry = if tree_roots.contains(&r) { r } else { near };
                    stack.extend(inst.children().iter().map(|&c| (c, carry)));
                }
                let mut ancestor = root;
                while let Some(parent) = d.dom.get_by_ref(ancestor).map(|inst| inst.parent()).filter(Ref::is_some) {
                    if !watch.tree_ancestors.insert(parent) {
                        break;
                    }
                    ancestor = parent;
                }
            }
            for &root in &sheet_roots {
                if d.dom.get_by_ref(root).is_none() {
                    continue;
                }
                stack.push((root, root));
                while let Some((r, _)) = stack.pop() {
                    let Some(inst) = d.dom.get_by_ref(r) else { continue };
                    if !watch.sheet_members.insert(r) {
                        continue;
                    }
                    stack.extend(inst.children().iter().map(|&c| (c, root)));
                }
            }
            watch.document = d.id;
            d.take_style_marks();
            watch.tree_roots = tree_roots;
            watch.sheet_roots = sheet_roots;
            Ok(())
        })?,
    )?;
    // Cheap revision/state snapshot for skipping idle prune() and step_styles() frames.
    g.set(
        "style_state",
        lua.create_function(|lua, ()| {
            use std::hash::{Hash, Hasher};
            let (tree_rev, style_rev, vw, vh) = {
                let w = world(lua)?;
                let d = w.d();
                (d.tree_revision, d.style_revision, w.input.view_size[0], w.input.view_size[1])
            };
            let hover_sig = {
                let sh = crate::gui::share();
                let mut h = std::collections::hash_map::DefaultHasher::new();
                sh.pressed.hash(&mut h);
                sh.focus.hash(&mut h);
                sh.hovered.len().hash(&mut h);
                // Order-independent mix of hovered refs.
                let mut x = 0u64;
                for r in &sh.hovered {
                    let mut rh = std::collections::hash_map::DefaultHasher::new();
                    r.hash(&mut rh);
                    x ^= rh.finish();
                }
                x.hash(&mut h);
                (h.finish() & 0x001f_ffff_ffff_ffff) as i64
            };
            Ok((tree_rev as i64, style_rev as i64, vw as f64, vh as f64, hover_sig))
        })?,
    )?;
    // Whether an instance was destroyed and not restored. A destroyed context
    // keeps Enabled = true, so input-action liveness asks this too.
    g.set(
        "is_destroyed",
        lua.create_function(|lua, v: Value| {
            let Some(r) = opt_inst(&v) else { return Ok(false) };
            Ok(world(lua)?.destroyed.contains(&r))
        })?,
    )?;
    g.set(
        "focus_events",
        lua.create_function(|lua, ()| {
            let evs = std::mem::take(&mut crate::gui::share().focus_events);
            let out = lua.create_table()?;
            for (r, gained, enter, by) in evs {
                let t = lua.create_table()?;
                t.set("box", inst_value(lua, r)?)?;
                t.set("gained", gained)?;
                t.set("enter", enter)?;
                if let Some((b, x, y)) = by {
                    t.set("button", b)?;
                    t.set("x", x)?;
                    t.set("y", y)?;
                }
                out.push(t)?;
            }
            Ok(out)
        })?,
    )?;
    // Mouse presses / releases since the last call: {button, down, gui}.
    g.set(
        "mouse_edges",
        lua.create_function(|lua, ()| {
            let evs = std::mem::take(&mut crate::gui::share().mouse_edges);
            let out = lua.create_table()?;
            for (b, down, gui) in evs {
                let t = lua.create_table()?;
                t.set("button", b)?;
                t.set("down", down)?;
                t.set("gui", gui)?;
                out.push(t)?;
            }
            Ok(out)
        })?,
    )?;
    // The mouse's ray into the world this frame (origin, unit direction).
    g.set(
        "mouse_ray",
        lua.create_function(|lua, ()| {
            let (o, d) = world(lua)?.input.mouse_ray;
            Ok((
                LVector3(o).into_value(),
                LVector3(d.normalize_or_zero()).into_value(),
            ))
        })?,
    )?;
    // ParticleEmitter2D:Emit(n) / Clear() (n = 0) for the GUI walk.
    g.set(
        "p2d",
        lua.create_function(|_, (inst, n): (Value, u32)| {
            if let Some(r) = opt_inst(&inst) {
                crate::gui::share().p2d.push((r, n));
            }
            Ok(())
        })?,
    )?;
    g.set(
        "drags",
        lua.create_function(|lua, ()| {
            let evs = std::mem::take(&mut crate::gui::share().drags);
            let out = lua.create_table()?;
            for (r, kind, x, y) in evs {
                let t = lua.create_table()?;
                t.set("obj", inst_value(lua, r)?)?;
                t.set("kind", kind)?;
                t.set("x", x)?;
                t.set("y", y)?;
                out.push(t)?;
            }
            Ok(out)
        })?,
    )?;
    g.set(
        "hover_state",
        lua.create_function(|_, inst: Value| {
            let Some(r) = opt_inst(&inst) else { return Ok((false, false)) };
            let sh = crate::gui::share();
            Ok((sh.hovered.contains(&r), sh.pressed == Some(r)))
        })?,
    )?;
    g.set(
        "image_loaded",
        lua.create_function(|_, id: String| Ok(!id.is_empty() && crate::gui::share().loaded.contains(&id)))?,
    )?;
    g.set(
        "buttons",
        lua.create_function(|_, ()| {
            let b = crate::gui::share().buttons;
            Ok((b[0], b[1], b[2]))
        })?,
    )?;
    g.set(
        "drag_held",
        lua.create_function(|_, ()| {
            let sh = crate::gui::share();
            Ok(sh.buttons[0] || sh.touch_dragging)
        })?,
    )?;
    g.set(
        "content_text",
        lua.create_function(|_, s: String| Ok(crate::gui::content_text(&s)))?,
    )?;
    g.set(
        "set_page",
        lua.create_function(|_, (lay, from, to, alpha, dir): (Value, Value, Value, f32, Option<i8>)| {
            let Some(l) = opt_inst(&lay) else { return Ok(()) };
            let mut sh = crate::gui::share();
            match opt_inst(&to) {
                Some(t) => {
                    sh.pages.insert(l, (opt_inst(&from).unwrap_or(t), t, alpha, dir.unwrap_or(0)));
                }
                None => {
                    sh.pages.remove(&l);
                }
            }
            sh.pages_rev = sh.pages_rev.wrapping_add(1);
            Ok(())
        })?,
    )?;
    g.set(
        "page_scrolls",
        lua.create_function(|lua, ()| {
            let evs = std::mem::take(&mut crate::gui::share().page_scrolls);
            let out = lua.create_table()?;
            for (lay, dir, is_touch) in evs {
                let t = lua.create_table()?;
                t.set("layout", inst_value(lua, lay)?)?;
                t.set("dir", dir)?;
                t.set("touch", is_touch)?;
                out.push(t)?;
            }
            Ok(out)
        })?,
    )?;
    g.set(
        "set_custom_sort",
        lua.create_function(|_, (lay, ordered): (Value, Value)| {
            let Some(l) = opt_inst(&lay) else { return Ok(()) };
            let mut sh = crate::gui::share();
            match ordered {
                Value::Table(tbl) => {
                    let mut refs = Vec::new();
                    for v in tbl.sequence_values::<Value>() {
                        if let Ok(val) = v {
                            if let Some(r) = opt_inst(&val) {
                                refs.push(r);
                            }
                        }
                    }
                    sh.custom_sorts.insert(l, refs);
                }
                _ => {
                    sh.custom_sorts.remove(&l);
                }
            }
            sh.custom_sorts_rev = sh.custom_sorts_rev.wrapping_add(1);
            Ok(())
        })?,
    )?;
    g.set(
        "camera",
        lua.create_function(|lua, ()| {
            // The client camera's position (BillboardGui.CurrentDistance).
            let w = world(lua)?;
            let d = w.d();
            let cam = d
                .workspace()
                .and_then(|ws| match d.prop(ws, "CurrentCamera") {
                    Some(Variant::Ref(c)) if d.exists(c) => Some(c),
                    _ => None,
                });
            Ok(match cam.and_then(|c| d.prop(c, "CFrame")) {
                Some(Variant::CFrame(cf)) => (cf.position.x as f64, cf.position.y as f64, cf.position.z as f64, true),
                _ => (0.0, 0.0, 0.0, false),
            })
        })?,
    )?;
    g.set(
        "make_object",
        lua.create_function(|_, (class, methods): (String, Table)| {
            methods.raw_set("__class", class.as_str())?;
            Ok(LObject { class, methods })
        })?,
    )?;
    // Studio's own proximity prompt UI (CoreScripts/ProximityPrompt.lua from
    // the Studio install), with its two CoreGui-only requires shimmed.
    g.set(
        "prompt_ui",
        lua.create_function(|lua, ()| {
            if DISABLE_STUDIO_PROMPT_UI.with(|c| c.get()) {
                return Ok(Value::Nil);
            }
            let Some(dir) = rustudio_core::default_scripts::studio_dir() else { return Ok(Value::Nil) };
            let path = dir.join("ExtraContent/scripts/CoreScripts/CoreScripts/ProximityPrompt.lua");
            let Some(raw) = rustudio_core::studio_vfs::read_vfs_path_text(&path)
                .or_else(|| std::fs::read_to_string(&path).ok()) else { return Ok(Value::Nil) };
            let src = match apply_prompt_ui_shims(&raw) {
                Ok(s) => s,
                Err(missing) => {
                    if let Ok(mut w) = world(lua) {
                        w.output.push((
                            rustudio_core::log::Level::Warn,
                            format!("ProximityPrompt UI: Studio CoreScript shim did not match {missing:?}; falling back to built-in UI"),
                        ));
                    }
                    return Ok(Value::Nil);
                }
            };
            let f = lua.load(src).set_name("=CoreGui.RobloxGui.CoreScripts/ProximityPrompt").set_environment(crate::globals_parity::new_privileged_env(lua, None)?).into_function()?;
            Ok(Value::Function(f))
        })?,
    )?;
    // Studio's legacy Dialog conversations (CoreScripts/MainBotChatScript2.lua
    // from the Studio install): its CoreGui-only pieces (RobloxGui, the
    // SetDialogInUse remote, three CoreGui modules, analytics, core actions,
    // SignalDialogChoiceSelected, the dialog collection) point at stand-ins
    // gui_input.luau passes in as `...`.
    g.set(
        "dialog_ui",
        lua.create_function(|lua, ()| {
            let Some(dir) = rustudio_core::default_scripts::studio_dir() else { return Ok(Value::Nil) };
            let path = dir.join("ExtraContent/scripts/CoreScripts/CoreScripts/MainBotChatScript2.lua");
            let Some(mut src) = rustudio_core::studio_vfs::read_vfs_path_text(&path)
                .or_else(|| std::fs::read_to_string(&path).ok()) else { return Ok(Value::Nil) };
            let once: [(&str, &str); 14] = [
                ("local CoreGui = game:GetService(\"CoreGui\")", "local CoreGui = __D.coregui"),
                ("local CorePackages = game:GetService(\"CorePackages\")", ""),
                ("local RobloxGui = CoreGui.RobloxGui", "local RobloxGui = __D.robloxgui"),
                ("local RobloxReplicatedStorage = game:GetService('RobloxReplicatedStorage')", "local RobloxReplicatedStorage = __D.rrs"),
                ("local AnalyticsService = game:GetService(\"RbxAnalyticsService\")", "local AnalyticsService = __D.analytics"),
                ("require(RobloxGui.Modules.TenFootInterface)", "__D.tenfoot"),
                ("require(RobloxGui.Modules.Settings.Utility)", "__D.utility"),
                ("require(RobloxGui.Modules.GameTranslator)", "__D.translator"),
                ("currentConversationDialog:SignalDialogChoiceSelected(localPlayer, dialogChoice)", "__D.signal(currentConversationDialog, localPlayer, dialogChoice)"),
                ("game:GetService(\"Chat\"):ChatLocal(...)", "__D.chat_local(...)"),
                ("game:GetService(\"CollectionService\").ItemAdded", "__D.item_added"),
                ("game:GetService(\"CollectionService\").ItemRemoved", "__D.item_removed"),
                ("game:GetService(\"CollectionService\"):GetCollection(\"Dialog\")", "__D.dialogs()"),
                ("local getClosestDialogToPosition = guiService.GetClosestDialogToPosition", "local getClosestDialogToPosition = __D.closest"),
            ];
            for (from, to) in once {
                if !src.contains(from) {
                    return Ok(Value::Nil);
                }
                src = src.replacen(from, to, 1);
            }
            src = src
                .replace("RobloxLocked = true", "Archivable = true")
                .replace("BindCoreAction", "BindAction")
                .replace("UnbindCoreAction", "UnbindAction")
                .replace("SelectedCoreObject", "SelectedObject")
                .replace("game:GetEngineFeature(\"ClosestVisibleDialogAPI\")", "false");
            let src = format!("local __D = ...\n{src}");
            let f = lua.load(src).set_name("=CoreGui.RobloxGui.CoreScripts/MainBotChatScript2").set_environment(crate::globals_parity::new_privileged_env(lua, None)?).into_function()?;
            Ok(Value::Function(f))
        })?,
    )?;
    // TextGenerator: Studio's user-auth generateText call on a worker
    // thread (the login session); the Luau polls it.
    g.set(
        "textgen_start",
        lua.create_function(|_, (universe, body): (i64, String)| {
            let url = format!("https://apis.roblox.com/user/cloud/v2/universes/{universe}:generateText");
            Ok(super::avatar::web::start("POST", url, Some(body)))
        })?,
    )?;
    // A read-only GET through the login session (poll with textgen_poll).
    g.set(
        "web_get",
        lua.create_function(|_, url: String| {
            if !url.starts_with("https://avatar.roblox.com/") {
                return Err(rt_err("web_get: only the avatar API"));
            }
            Ok(super::avatar::web::start("GET", url, None))
        })?,
    )?;
    g.set(
        "textgen_poll",
        lua.create_function(|lua, id: u64| {
            Ok(match super::avatar::web::poll(id) {
                None => MultiValue::new(),
                Some(Ok((status, text))) => MultiValue::from_vec(vec![
                    crate::lua_int(status as i64),
                    Value::String(lua.create_string(text)?),
                ]),
                Some(Err(e)) => MultiValue::from_vec(vec![Value::Integer(0), Value::String(lua.create_string(e)?)]),
            })
        })?,
    )?;
    g.set(
        "http_error",
        lua.create_function(|_, status: u16| Ok(super::avatar::web::http_error(status)))?,
    )?;
    // ViewportFrame:CaptureSnapshotAsync: queue on the renderer, poll from Luau.
    g.set(
        "vf_snap_start",
        lua.create_function(|_, vf: LInst| Ok(crate::gui::vf_snap_request(vf.0)))?,
    )?;
    g.set(
        "vf_snap_poll",
        lua.create_function(|lua, id: u64| match crate::gui::vf_snap_poll(id) {
            None => Ok(Value::Nil),
            Some(uri) => Ok(Value::String(lua.create_string(uri)?)),
        })?,
    )?;
    // The inspect menu: set(view table or nil) / closed() (taken once).
    g.set(
        "inspect_set",
        lua.create_function(|_, v: Option<Table>| {
            let mut sh = crate::gui::share();
            sh.inspect = match v {
                None => None,
                Some(t) => {
                    let mut items = Vec::new();
                    if let Ok(list) = t.get::<Table>("items") {
                        for it in list.sequence_values::<Table>() {
                            let it = it?;
                            items.push((it.get::<String>("name").unwrap_or_default(), it.get::<Option<i64>>("price").unwrap_or(None)));
                        }
                    }
                    let scroll = sh.inspect.as_ref().map(|i| i.scroll).unwrap_or(0.0);
                    Some(crate::gui::InspectView {
                        title: t.get("title").unwrap_or_default(),
                        robux: t.get("robux").unwrap_or(0),
                        items,
                        loading: t.get("loading").unwrap_or(false),
                        scroll,
                    })
                }
            };
            Ok(())
        })?,
    )?;
    g.set(
        "inspect_closed",
        lua.create_function(|_, ()| Ok(std::mem::take(&mut crate::gui::share().inspect_closed)))?,
    )?;
    g.set("new_input_object", lua.create_function(|lua, t: Table| input_object(lua, t))?)?;
    // send(inst, kind, ...): an engine message to the server's copy of inst
    // (the client's prompt input; see `engine_message`).
    g.set(
        "send",
        lua.create_function(|lua, args: MultiValue| {
            let mut it = args.into_iter();
            let r = it.next().as_ref().and_then(opt_inst).ok_or_else(|| rt_err("send: Instance expected"))?;
            let mut xs = vec![Xfer::Str(ENGINE_MSG.into())];
            for v in it {
                xs.push(export(&v)?);
            }
            let mut w = world(lua)?;
            if w.side == Side::Client {
                w.outbox.push(RemoteMsg { inst: r, target: None, kind: RemoteKind::Event, args: xs });
            }
            Ok(())
        })?,
    )?;
    let m: Table = lua
        .load(include_str!("gui_input.luau"))
        .set_name("=rustudio.gui_input")
        .call(g)?;
    m.set("defaults", lua.create_table()?)?;
    lua.set_named_registry_value("rs_gui_input", m)?;
    // Override Instance:GetStyledPropertyChangedSignal to return dedicated StyledProp signals
    // (separate from Changed / GetPropertyChangedSignal, matching Studio).
    let raw_styled_sig = lua.create_function(|lua, args: MultiValue| {
        let mut it = args.into_iter();
        let this_v = it.next().unwrap_or(Value::Nil);
        let prop_v = it.next().unwrap_or(Value::Nil);
        let Some(r) = opt_inst(&this_v) else {
            return Err(rt_err("Expected ':' not '.' calling member function GetStyledPropertyChangedSignal"));
        };
        let prop = match prop_v {
            Value::String(s) => s.to_str()?.to_string(),
            _ => return Err(rt_err("Argument 1 missing or nil")),
        };
        let cls = world(lua)?.d().class_of(r).map(|c| c.to_string()).unwrap_or_default();
        let is_prop = rustudio_core::api::get()
            .and_then(|a| a.lookup(&cls, &prop))
            .is_some_and(|(_, m)| m.kind == rustudio_core::api::Kind::Property)
            || rustudio_core::doc::db()
                .classes
                .get(cls.as_str())
                .is_some_and(|c| c.properties.contains_key(prop.as_str()));
        if !is_prop {
            return Err(rt_err(format!("{prop} is not a valid property name.")));
        }
        let canon = style_prop_target_for(&cls, &prop).unwrap_or(prop.as_str());
        signal(lua, r, &format!("StyledProp:{canon}"))
    })?;
    let wrapped_styled_sig = crate::cmeta::method(lua, "GetStyledPropertyChangedSignal", Some(raw_styled_sig), None, None)?;
    if let Some(mut c) = lua.app_data_mut::<Cache>() {
        c.overrides.insert("GetStyledPropertyChangedSignal", wrapped_styled_sig);
    }
    Ok(())
}

/// First argument marking a client → server message as the engine's own
/// (not a RemoteEvent's).
const ENGINE_MSG: &[u8] = b"\x01rustudio.gui_input";

/// Whether a client → server message is one of this domain's (play.rs
/// hands those to `engine_message` instead of OnServerEvent).
pub fn is_engine_msg(args: &[Xfer]) -> bool {
    matches!(args.first(), Some(Xfer::Str(s)) if s.as_ref() == ENGINE_MSG)
}

/// The server's side of an engine message: the prompt events the client's
/// input caused, fired on the server's prompt (gui_input.luau remote_in).
pub fn engine_message(rt: &Runtime, inst: Ref, player: Ref, args: &[Xfer], map: &dyn Fn(Ref) -> Option<Ref>) {
    let lua = &rt.lua;
    let run = || -> mlua::Result<()> {
        let f: Function = module(lua)?.get("remote_in")?;
        let mut vals = vec![inst_value(lua, inst)?, inst_value(lua, player)?];
        for a in args.iter().skip(1) {
            vals.push(import(lua, a, map)?);
        }
        f.call::<()>(MultiValue::from_vec(vals))
    };
    if let Err(e) = run() {
        if let Ok(mut w) = world(lua) {
            w.output.push((rustudio_core::log::Level::Error, format!("gui_input: {}", error_message(&e))));
        }
    }
    rt.dispatch();
}

/// GuiService.TopbarInset's Changed when the view resized it, fired right
/// after Camera.ViewportSize (ext::fire_layout_changes; Studio's order).
pub fn step_topbar(lua: &Lua) {
    if world(lua).is_ok_and(|w| w.mode == RunMode::Edit || w.side != Side::Client) {
        return;
    }
    if let Ok(f) = module(lua).and_then(|m| m.get::<Function>("step_topbar")) {
        let _ = f.call::<()>(());
    }
}

/// Fires the focus changes queued so far (FocusLost of a box a press left)
/// before the GUI events of the same frame are fired.
pub fn focus_now(lua: &Lua) {
    if crate::gui::share().focus_events.is_empty() {
        return;
    }
    lua.remove_app_data::<EditStepCache>();
    if let Ok(f) = module(lua).and_then(|m| m.get::<Function>("focus_now")) {
        let _ = f.call::<()>(());
    }
}

/// Applies one TextBox edit/navigation commit from the UI thread in Roblox's exact
/// signal order: commit all new values first, then fire CursorPosition -> SelectionStart -> Text.
pub fn apply_textbox_edit(
    lua: &Lua,
    r: Ref,
    text: Option<String>,
    cursor: Option<i32>,
    selection: Option<i32>,
) {
    lua.remove_app_data::<EditStepCache>();
    let Ok(inst) = inst_value(lua, r) else { return };
    let Ok(f) = module(lua).and_then(|m| m.get::<Function>("apply_textbox_edit")) else { return };
    let _ = f.call::<()>((inst, text, cursor, selection));
}

/// Checks whether a GuiObject's `GuiState` transitioned (hover / press / focus)
/// and fires `Changed` / `GetPropertyChangedSignal("GuiState")` if so.
pub fn check_gui_state(lua: &Lua, r: Ref) {
    let Ok(inst) = inst_value(lua, r) else { return };
    let Ok(f) = module(lua).and_then(|m| m.get::<Function>("check_gui_state")) else { return };
    let _ = f.call::<()>(inst);
}

#[derive(Default)]
struct EditStepCache {
    primed: bool,
    busy: bool,
    doc_id: u64,
    tree_rev: u64,
    style_rev: u64,
    view_size: [u32; 2],
    mouse_xy: [u32; 2],
    hover_sig: i64,
}

fn compute_hover_sig() -> (i64, bool) {
    use std::hash::{Hash, Hasher};
    let sh = crate::gui::share();
    let has_events = !sh.focus_events.is_empty() || !sh.mouse_edges.is_empty();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sh.pressed.hash(&mut h);
    sh.focus.hash(&mut h);
    sh.hovered.len().hash(&mut h);
    let mut x = 0u64;
    for r in &sh.hovered {
        let mut rh = std::collections::hash_map::DefaultHasher::new();
        r.hash(&mut rh);
        x ^= rh.finish();
    }
    x.hash(&mut h);
    ((h.finish() & 0x001f_ffff_ffff_ffff) as i64, has_events)
}

/// A GuiButton's MouseButton1Down (`down`) or MouseButton1Up: the input
/// actions bound to it through InputBinding.UIButton / UIModifier.
pub fn ui_button(lua: &Lua, button: Value, down: bool) {
    if let Ok(f) = module(lua).and_then(|m| m.get::<Function>("ui_button")) {
        let _ = f.call::<()>((button, down));
    }
}

pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    let (side, edit_key) = match world(lua) {
        Ok(w) => {
            let key = if w.mode == RunMode::Edit {
                let d = w.d();
                Some((
                    d.id,
                    d.tree_revision,
                    d.style_revision,
                    [w.input.view_size[0].to_bits(), w.input.view_size[1].to_bits()],
                    [w.input.mouse_xy[0].to_bits(), w.input.mouse_xy[1].to_bits()],
                ))
            } else {
                None
            };
            (Some(w.side), key)
        }
        Err(_) => (None, None),
    };
    if let Some((doc_id, tree_rev, style_rev, view_size, mouse_xy)) = edit_key {
        let (hover_sig, has_events) = compute_hover_sig();
        let skip = !has_events
            && lua.app_data_ref::<EditStepCache>().is_some_and(|c| {
                c.primed
                    && !c.busy
                    && c.doc_id == doc_id
                    && c.tree_rev == tree_rev
                    && c.style_rev == style_rev
                    && c.view_size == view_size
                    && c.mouse_xy == mouse_xy
                    && c.hover_sig == hover_sig
            });
        if skip {
            return Ok(());
        }
        let _scope = rustudio_core::bench::scope(if side == Some(Side::Server) {
            "input_step_server"
        } else {
            "input_step_client"
        });
        let Ok(m) = module(lua) else { return Ok(()) };
        let f: Function = m.get("step")?;
        let busy = match f.call::<bool>(dt) {
            Ok(b) => b,
            Err(e) => {
                if let Ok(mut w) = world(lua) {
                    w.output.push((rustudio_core::log::Level::Error, format!("gui_input step: {}", error_message(&e))));
                }
                true
            }
        };
        let (hover_after, _) = compute_hover_sig();
        let (tree_after, style_after) = world(lua)
            .map(|w| (w.d().tree_revision, w.d().style_revision))
            .unwrap_or((tree_rev, style_rev));
        lua.set_app_data(EditStepCache {
            primed: true,
            busy,
            doc_id,
            tree_rev: tree_after,
            style_rev: style_after,
            view_size,
            mouse_xy,
            hover_sig: hover_after,
        });
        return Ok(());
    }
    let _scope = rustudio_core::bench::scope(if side == Some(Side::Server) {
        "input_step_server"
    } else {
        "input_step_client"
    });
    let Ok(m) = module(lua) else { return Ok(()) };
    let f: Function = m.get("step")?;
    if let Err(e) = f.call::<Value>(dt) {
        if let Ok(mut w) = world(lua) {
            w.output.push((rustudio_core::log::Level::Error, format!("gui_input step: {}", error_message(&e))));
        }
    }
    if side != Some(Side::Server) {
        validate_selection(lua);
    }
    Ok(())
}

/// True when `r` exists in `d` under `game` (and under `CoreGui` when
/// `require_core_gui` is set), every `GuiObject` along its ancestor chain has
/// `Visible ~= false`, and every `LayerCollector` ancestor has
/// `Enabled ~= false`. Matches Roblox's effective-visibility check for
/// `GuiService.SelectedCoreObject` / `SelectedObject` and pointer-entry events.
pub fn gui_is_effectively_visible(
    d: &rustudio_core::doc::Document,
    r: Ref,
    require_core_gui: bool,
) -> bool {
    let root = d.dom.root_ref();
    let mut cur = r;
    let mut saw_core_gui = false;
    let mut depth = 0usize;
    while !cur.is_none() && depth < 256 {
        depth += 1;
        let Some(inst) = d.dom.get_by_ref(cur) else {
            return false;
        };
        if cur == root {
            return !require_core_gui || saw_core_gui;
        }
        let cls = inst.class.as_str();
        if cls == "CoreGui" {
            saw_core_gui = true;
        }
        if rustudio_core::doc::is_a(cls, "GuiObject")
            && matches!(d.prop(cur, "Visible"), Some(Variant::Bool(false)))
        {
            return false;
        }
        if rustudio_core::doc::is_a(cls, "LayerCollector")
            && matches!(d.prop(cur, "Enabled"), Some(Variant::Bool(false)))
        {
            return false;
        }
        cur = inst.parent();
    }
    false
}

/// Clears `GuiService.SelectedCoreObject` and `GuiService.SelectedObject` when
/// their targets are no longer effectively visible (e.g. an ancestor became
/// `Visible = false`, a `LayerCollector` became `Enabled = false`, or the
/// object left the tree), matching Roblox's `GuiService` selection lifecycle.
/// Returns `true` if either selection was cleared.
pub fn validate_selection(lua: &Lua) -> bool {
    let (clear_core, clear_game) = {
        let Ok(w) = world(lua) else { return false };
        let d = w.d();
        let Some(gs) = d.find_child(d.dom.root_ref(), "GuiService") else {
            return false;
        };
        let core = match d.prop(gs, "SelectedCoreObject") {
            Some(Variant::Ref(r)) if !r.is_none() => !gui_is_effectively_visible(d, r, true),
            _ => false,
        };
        let game = match d.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if !r.is_none() => !gui_is_effectively_visible(d, r, false),
            _ => false,
        };
        (core, game)
    };
    if !clear_core && !clear_game {
        return false;
    }
    let Ok(m) = module(lua) else { return false };
    let Ok(f) = m.get::<Function>("clear_invalid_selection") else { return false };
    if let Err(e) = f.call::<()>((clear_core, clear_game)) {
        if let Ok(mut w) = world(lua) {
            w.output.push((
                rustudio_core::log::Level::Error,
                format!("gui_input validate_selection: {}", error_message(&e)),
            ));
        }
        return false;
    }
    true
}

/// StyleSheets applied again after all of a client frame's scripts ran
/// (its RenderStepped too), just before the frame is drawn: what scripts
/// made or changed this frame draws styled from its first frame. Styled at
/// the domain step only, a React list's new rows drew one frame in their
/// class defaults (a light grey flash on a dark menu). Incremental: costs
/// next to nothing when nothing styled changed.
pub fn restyle(lua: &Lua) {
    restyle_dt(lua, 0.0);
}

/// Runs one client style pass (stepping running transitions by `dt`, then resolving rules).
pub fn restyle_dt(lua: &Lua, dt: f64) {
    let Ok(m) = module(lua) else { return };
    let Ok(f) = m.get::<Function>("restyle") else { return };
    if let Err(e) = f.call::<()>(dt) {
        if let Ok(mut w) = world(lua) {
            w.output.push((rustudio_core::log::Level::Error, format!("gui_input restyle: {}", error_message(&e))));
        }
    }
}


/// Fires StyledPropertiesChanged and StyledProp:<k> signals deferred from the
/// client's PreRender style pass right after PreRender callbacks are queued.
pub fn flush_style_signals(lua: &Lua) {
    let Ok(m) = module(lua) else { return };
    let Ok(f) = m.get::<Function>("flush_style_signals") else { return };
    if let Err(e) = f.call::<()>(()) {
        if let Ok(mut w) = world(lua) {
            w.output.push((rustudio_core::log::Level::Error, format!("gui_input flush_style_signals: {}", error_message(&e))));
        }
    }
}
thread_local! {
    static DISABLE_STUDIO_PROMPT_UI: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Forces `G.prompt_ui()` to return `nil` on the current thread so tests can
/// exercise the built-in ProximityPrompt fallback renderer even when Roblox
/// Studio CoreScripts are installed locally. Returns the previous value.
pub fn set_disable_studio_prompt_ui(disabled: bool) -> bool {
    DISABLE_STUDIO_PROMPT_UI.with(|c| c.replace(disabled))
}

fn apply_prompt_ui_shims(raw: &str) -> Result<String, &'static str> {
    let mut src = raw.replace("\r\n", "\n");
    let shims: [(&str, &str); 6] = [
        ("local CoreGui = game:GetService(\"CoreGui\")\n", ""),
        ("local CorePackages = game:GetService(\"CorePackages\")\n", ""),
        ("local RobloxGui = CoreGui.RobloxGui\n", ""),
        (
            "local CoreUtility = require(RobloxGui.Modules.CoreUtility)",
            "local CoreUtility = { waitForChildOfClass = function(p, c) local x = p:FindFirstChildOfClass(c) while not x do p.ChildAdded:Wait() x = p:FindFirstChildOfClass(c) end return x end }",
        ),
        (
            "local AppFonts = require(CorePackages.Workspace.Packages.Style).AppFonts",
            "local AppFonts = { default = { getMedium = function() return Enum.Font.BuilderSansMedium end } }",
        ),
        ("UserInputService:GetPlatform() == Enum.Platform.OSX", "false"),
    ];
    for (from, to) in shims {
        if !src.contains(from) {
            return Err(from);
        }
        src = src.replacen(from, to, 1);
    }
    // Optional Touch/mobile hardening for Studio's ProximityPrompt.lua:
    // keep the clickable TextButton above the prompt frame and avoid a 0-width
    // BillboardGui (or NaN SizeOffset) before AutomaticSize settles.
    let touch_btn = "button.Parent = promptUI\n\t\tbutton.Selectable = false";
    if src.contains(touch_btn) {
        src = src.replacen(
            touch_btn,
            "button.ZIndex = 10\n\t\tbutton.Parent = promptUI\n\t\tbutton.Selectable = false",
            1,
        );
    }
    let width_assign = "promptWidth = frame.AbsoluteSize.X";
    if src.contains(width_assign) {
        src = src.replacen(
            width_assign,
            "if frame.AbsoluteSize.X > 0 then promptWidth = frame.AbsoluteSize.X end",
            1,
        );
    }
    Ok(src)
}

/// Per-class Roblox styleable property map, adapted from
/// roblox-engine-emulator (data/styled-properties.txt & styles/cast.rs).
fn style_prop_target_for(class: &str, prop: &str) -> Option<&'static str> {
    use std::sync::OnceLock;
    const RAW: &str = "\
AdGui AutoLocalize,SelectionGroup
BillboardGui AutoLocalize,SelectionGroup
CanvasGroup Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,GroupColor3,GroupTransparency,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Visible,ZIndex
Frame Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Style,Visible,ZIndex
GuiBase2d AutoLocalize,SelectionGroup
GuiButton Active,AnchorPoint,AutoButtonColor,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Modal,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Style,Visible,ZIndex
GuiLabel Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Visible,ZIndex
GuiMain AutoLocalize,SelectionGroup
GuiObject Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Visible,ZIndex
ImageButton Active,AnchorPoint,AutoButtonColor,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,HoverImage,HoverImageContent,Image,ImageColor3,ImageContent,ImageRectOffset,ImageRectSize,ImageTransparency,InputSink,Interactable,LayoutOrder,Modal,Position,PressedImage,PressedImageContent,ResampleMode,Rotation,ScaleType,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,SliceCenter,SliceScale,Style,TileSize,Visible,ZIndex
ImageLabel Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,Image,ImageColor3,ImageContent,ImageRectOffset,ImageRectSize,ImageTransparency,InputSink,Interactable,LayoutOrder,Position,ResampleMode,Rotation,ScaleType,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,SliceCenter,SliceScale,TileSize,Visible,ZIndex
InputActionLabel Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,FontFace,ImageColor3,ImageTransparency,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,TextColor3,TextSize,TextTransparency,TextWrapped,TextXAlignment,TextYAlignment,Visible,ZIndex
LayerCollector AutoLocalize,SelectionGroup
Path2D Closed,Color3,Thickness,Visible,ZIndex
ScreenGui AutoLocalize,SelectionGroup
ScrollingFrame Active,AnchorPoint,AutoLocalize,AutomaticCanvasSize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,BottomImage,BottomImageContent,CanvasSize,ClipsDescendants,ElasticBehavior,HorizontalScrollBarInset,InputSink,Interactable,LayoutOrder,MidImage,MidImageContent,Position,Rotation,ScrollBarImageColor3,ScrollBarImageTransparency,ScrollBarThickness,ScrollingDirection,ScrollingEnabled,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,TopImage,TopImageContent,VerticalScrollBarInset,VerticalScrollBarPosition,Visible,ZIndex
SurfaceGui AutoLocalize,SelectionGroup
SurfaceGuiBase AutoLocalize,SelectionGroup
TextBox Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClearTextOnFocus,ClipsDescendants,FontFace,InputSink,Interactable,LayoutOrder,LineHeight,MaxVisibleGraphemes,MultiLine,OpenTypeFeatures,PlaceholderColor3,PlaceholderText,Position,RichText,Rotation,Selectable,SelectionGroup,SelectionOrder,ShowNativeInput,Size,SizeConstraint,Text,TextColor3,TextDirection,TextEditable,TextScaled,TextSize,TextStrokeColor3,TextStrokeTransparency,TextTransparency,TextTruncate,TextWrapped,TextXAlignment,TextYAlignment,Visible,ZIndex
TextButton Active,AnchorPoint,AutoButtonColor,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,FontFace,InputSink,Interactable,LayoutOrder,LineHeight,MaxVisibleGraphemes,Modal,OpenTypeFeatures,Position,RichText,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Style,Text,TextColor3,TextDirection,TextScaled,TextSize,TextStrokeColor3,TextStrokeTransparency,TextTransparency,TextTruncate,TextWrapped,TextXAlignment,TextYAlignment,Visible,ZIndex
TextChannelWindow Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Visible,ZIndex
TextLabel Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,FontFace,InputSink,Interactable,LayoutOrder,LineHeight,MaxVisibleGraphemes,OpenTypeFeatures,Position,RichText,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Text,TextColor3,TextDirection,TextScaled,TextSize,TextStrokeColor3,TextStrokeTransparency,TextTransparency,TextTruncate,TextWrapped,TextXAlignment,TextYAlignment,Visible,ZIndex
UIAspectRatioConstraint AspectRatio,AspectType,DominantAxis
UIBlur Color,Enabled,Strength,Transparency
UICorner BottomLeftRadius,BottomRightRadius,CornerRadius,TopLeftRadius,TopRightRadius
UIFlexItem FlexMode,GrowRatio,ItemLineAlignment,ShrinkRatio
UIGradient Color,Enabled,Offset,Rotation,Scale,TileMode,Transparency,Type
UIGridLayout CellPadding,CellSize,FillDirection,FillDirectionMaxCells,HorizontalAlignment,SortOrder,StartCorner,VerticalAlignment
UIGridStyleLayout FillDirection,HorizontalAlignment,SortOrder,VerticalAlignment
UIListLayout FillDirection,HorizontalAlignment,HorizontalFlex,ItemLineAlignment,Padding,SortOrder,VerticalAlignment,VerticalFlex,Wraps
UIPadding PaddingBottom,PaddingLeft,PaddingRight,PaddingTop
UIPageLayout Animated,Circular,EasingDirection,EasingStyle,FillDirection,GamepadInputEnabled,HorizontalAlignment,Padding,ScrollWheelInputEnabled,SortOrder,TouchInputEnabled,TweenTime,VerticalAlignment
UIScale Scale
UIShadow BlurRadius,Color,Enabled,Inset,Mode,Offset,ShowBehindParent,Spread,Transparency,ZIndex
UISizeConstraint MaxSize,MinSize
UIStroke ApplyStrokeMode,BorderOffset,BorderStrokePosition,Color,Enabled,LineJoinMode,StrokeSizingMode,Thickness,Transparency,ZIndex
UITableLayout FillDirection,HorizontalAlignment,SortOrder,VerticalAlignment
UITextSizeConstraint MaxTextSize,MinTextSize
VideoDisplay Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Position,ResampleMode,Rotation,ScaleType,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,TileSize,VideoColor3,VideoRectOffset,VideoRectSize,VideoTransparency,Visible,ZIndex
VideoFrame Active,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,InputSink,Interactable,LayoutOrder,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Visible,ZIndex
ViewportFrame Active,Ambient,AnchorPoint,AutoLocalize,AutomaticSize,BackgroundColor3,BackgroundTransparency,BorderColor3,BorderMode,BorderSizePixel,ClipsDescendants,ImageColor3,ImageTransparency,InputSink,Interactable,LayoutOrder,LightColor,LightDirection,Position,Rotation,Selectable,SelectionGroup,SelectionOrder,Size,SizeConstraint,Visible,ZIndex";
    const UNSTYLED: &[(&str, &str)] = &[
        ("ScrollingFrame", "SelectionGroup"),
        ("CanvasGroup", "ClipsDescendants"),
        ("UITableLayout", "FillDirection"),
    ];
    const LEGACY: &[(&str, &str)] = &[
        ("BackgroundColor", "BackgroundColor3"),
        ("Transparency", "BackgroundTransparency"),
        ("TextColor", "TextColor3"),
        ("Font", "FontFace"),
    ];
    static TABLE: OnceLock<rustc_hash::FxHashMap<&'static str, Vec<&'static str>>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut m = rustc_hash::FxHashMap::default();
        for line in RAW.lines() {
            if let Some((cls, props)) = line.split_once(' ') {
                let mut list: Vec<&'static str> = props
                    .split(',')
                    .filter(|p| !UNSTYLED.contains(&(cls, *p)))
                    .collect();
                list.sort_unstable();
                m.insert(cls, list);
            }
        }
        m
    });
    let db = rustudio_core::doc::db();
    let mut cur = Some(class);
    let list = loop {
        let c = cur?;
        if let Some(l) = table.get(c) {
            break l;
        }
        cur = db.classes.get(c).and_then(|d| d.superclass.as_deref());
    };
    if let Ok(idx) = list.binary_search(&prop) {
        return Some(list[idx]);
    }
    let &(_, canon) = LEGACY.iter().find(|&&(old, _)| old == prop)?;
    if list.binary_search(&canon).is_ok() {
        // Legacy alias applies when the class actually declares it.
        let has = rustudio_core::api::get()
            .and_then(|a| a.lookup(class, prop))
            .is_some();
        if has {
            return Some(canon);
        }
    }
    None
}

fn style_value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Nil => "nil",
        Value::Boolean(_) => "bool",
        Value::Number(_) | Value::Integer(_) => "double",
        Value::String(_) => "string",
        _ => {
            if opt_ud::<LEnumItem>(val).is_some() {
                "token"
            } else if opt_inst(val).is_some() {
                "Object"
            } else if opt_ud::<LUDim>(val).is_some() {
                "UDim"
            } else if opt_ud::<LUDim2>(val).is_some() {
                "UDim2"
            } else if opt_ud::<LVector2>(val).is_some() {
                "Vector2"
            } else if opt_ud::<LVector3>(val).is_some() {
                "Vector3"
            } else if opt_ud::<LColor3>(val).is_some() {
                "Color3"
            } else if opt_ud::<LBrickColor>(val).is_some() {
                "BrickColor"
            } else if opt_ud::<LRect>(val).is_some() {
                "Rect"
            } else if opt_ud::<LNumberRange>(val).is_some() {
                "NumberRange"
            } else if opt_ud::<LNumberSequence>(val).is_some() {
                "NumberSequence"
            } else if opt_ud::<LColorSequence>(val).is_some() {
                "ColorSequence"
            } else if opt_ud::<LFont>(val).is_some() {
                "Font"
            } else if crate::cmeta::type_name(val) == "Content" {
                "Content"
            } else if opt_ud::<LCFrame>(val).is_some() {
                "CFrame"
            } else {
                "Variant"
            }
        }
    }
}

fn style_text_number(text: &str) -> Option<f64> {
    let text = text.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'));
    let (neg, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let num = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()? as f64
    } else {
        if digits.is_empty()
            || !digits
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            return None;
        }
        digits.parse::<f64>().ok()?
    };
    Some(if neg { -num } else { num })
}

fn style_apply_number_limit(class: &str, prop: &str, n: f64) -> Option<f64> {
    use rustudio_core::doc::is_a;
    match prop {
        "ImageTransparency"
            if is_a(class, "ImageLabel")
                || is_a(class, "ImageButton")
                || is_a(class, "ViewportFrame") =>
        {
            Some(n.clamp(0.0, 1.0))
        }
        "ScrollBarImageTransparency" if is_a(class, "ScrollingFrame") => Some(n.clamp(0.0, 1.0)),
        "GroupTransparency" if is_a(class, "CanvasGroup") => Some(n.clamp(0.0, 1.0)),
        "Transparency" if is_a(class, "UIShadow") || is_a(class, "UIBlur") => Some(n.clamp(0.0, 1.0)),
        "LineHeight"
            if is_a(class, "TextLabel") || is_a(class, "TextButton") || is_a(class, "TextBox") =>
        {
            Some(n.clamp(0.0, 3.0))
        }
        "MaxVisibleGraphemes"
            if is_a(class, "TextLabel") || is_a(class, "TextButton") || is_a(class, "TextBox") =>
        {
            Some(n.clamp(-1.0, f64::INFINITY))
        }
        "ScrollBarThickness" if is_a(class, "ScrollingFrame") => Some(n.clamp(0.0, f64::INFINITY)),
        "BorderSizePixel" if is_a(class, "GuiObject") => Some(n.clamp(0.0, 100.0)),
        "MinTextSize" | "MaxTextSize" if is_a(class, "UITextSizeConstraint") => {
            Some(n.clamp(1.0, 100.0))
        }
        "Scale" if is_a(class, "UIScale") => Some(n.clamp(1e-7_f32 as f64, 1000.0)),
        "AspectRatio" if is_a(class, "UIAspectRatioConstraint") => {
            if n > 0.0 {
                Some(n)
            } else {
                None
            }
        }
        _ => Some(n),
    }
}

fn style_format_g6(v: f64) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    if v == 0.0 {
        return "0".to_string();
    }
    let s = format!("{:.6}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

fn style_format_number_text(v: f64) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    if v == 0.0 {
        return "0".to_string();
    }
    format!("{v}")
}

#[cfg(test)]
mod prompt_ui_tests {
    use super::*;

    #[test]
    fn prompt_ui_shims_normalize_crlf_and_report_missing() {
        let crlf_src = concat!(
            "local CoreGui = game:GetService(\"CoreGui\")\r\n",
            "local CorePackages = game:GetService(\"CorePackages\")\r\n",
            "local RobloxGui = CoreGui.RobloxGui\r\n",
            "local CoreUtility = require(RobloxGui.Modules.CoreUtility)\r\n",
            "local AppFonts = require(CorePackages.Workspace.Packages.Style).AppFonts\r\n",
            "local isMac = UserInputService:GetPlatform() == Enum.Platform.OSX\r\n",
        );
        let shimmed = apply_prompt_ui_shims(crlf_src).expect("CRLF shims should match");
        assert!(!shimmed.contains('\r'));
        assert!(shimmed.contains("local isMac = false"));
        assert!(!shimmed.contains("CoreGui.RobloxGui"));

        let missing = apply_prompt_ui_shims("local CoreGui = game:GetService(\"CoreGui\")\n");
        assert_eq!(missing, Err("local CorePackages = game:GetService(\"CorePackages\")\n"));
    }

    /// ContextActionService's six hidden events are RobloxScriptSecurity in the
    /// API dump: a game script finds each signal and is refused Connect / Wait
    /// with the capability error, while a CoreScript identity connects.
    #[test]
    fn gui_context_action_service_hidden_events_are_gated_from_game_scripts() {
        use crate::runtime::{RunMode, Runtime, Side, World};
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;

        let names = [
            "BoundActionAdded",
            "BoundActionChanged",
            "BoundActionRemoved",
            "GetActionButtonEvent",
            "InputContextsChanged",
            "OpenInputActionManagerSignal",
        ];
        let mut src = String::from("local CAS = game:GetService(\"ContextActionService\")\n");
        for n in names {
            src.push_str(&format!(
                "print('type {n}', typeof(CAS.{n}))\nprint('connect {n}', pcall(function() return CAS.{n}:Connect(print) end))\n"
            ));
        }
        let mut d = Document::new_place();
        let sps = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        let sps_scripts = d.find_child(sps, "StarterPlayerScripts").unwrap();
        let s = d.dom.insert(
            sps_scripts,
            InstanceBuilder::new("LocalScript").with_name("T").with_property("Source", src),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let mut core = String::from("local CAS = game:GetService(\"ContextActionService\")\n");
        for n in names {
            core.push_str(&format!(
                "local c = CAS.{n}:Connect(function() end)\nprint('core {n}', typeof(c), c.Connected)\nc:Disconnect()\n"
            ));
        }
        crate::runtime::security::with_main_identity(&rt.lua, crate::runtime::security::CORE, || {
            rt.lua.load(core).set_name("=harness").exec()
        })
        .unwrap();
        let out = rt
            .leave()
            .output
            .into_iter()
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join("\n");
        let deny = |verb: &str, name: &str| {
            format!("The current thread cannot {verb} '{name}' (lacking capability RobloxScript)")
        };
        for n in names {
            assert!(out.contains(&format!("type {n} RBXScriptSignal")), "missing type for {n} in:\n{out}");
            assert!(
                out.contains(&format!("connect {n} false {}", deny("connect", n))),
                "missing deny for {n} in:\n{out}"
            );
            assert!(out.contains(&format!("core {n} RBXScriptConnection true")), "missing core for {n} in:\n{out}");
        }
    }

    #[test]
    fn gui_gamepad_queries_follow_the_device_table() {
        use crate::runtime::ext::GamepadDevice;
        use crate::runtime::{RunMode, Runtime, Side, World};
        use rustudio_core::doc::Document;
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        world(&rt.lua).unwrap().input.gamepads[0] = Some(GamepadDevice {
            keys: vec!["ButtonA", "ButtonB", "Thumbstick1"],
            held: vec!["ButtonA"],
            axes: vec![("Thumbstick1", [0.5, 0.0])],
        });
        let run = |src: &str| rt.lua.load(src).set_name("=harness").exec().unwrap();
        run(r#"
            local UIS = game:GetService("UserInputService")
            local P1, P2, K = Enum.UserInputType.Gamepad1, Enum.UserInputType.Gamepad2, Enum.KeyCode
            assert(UIS.GamepadEnabled == true)
            local pads = UIS:GetConnectedGamepads()
            assert(#pads == 1 and pads[1] == P1)
            assert(UIS:GetGamepadConnected(P1) and not UIS:GetGamepadConnected(P2))
            -- Studio 0.750: all eight slots navigate by default, connected or not.
            local nav = UIS:GetNavigationGamepads()
            assert(#nav == 8 and nav[1] == P1 and nav[8] == Enum.UserInputType.Gamepad8, #nav)
            assert(UIS:IsNavigationGamepad(P2))
            UIS:SetNavigationGamepad(P2, false)
            nav = UIS:GetNavigationGamepads()
            assert(#nav == 7 and nav[1] == P1 and nav[2] == Enum.UserInputType.Gamepad3, #nav)
            UIS:SetNavigationGamepad(P2, true)
            assert(#UIS:GetNavigationGamepads() == 8)

            assert(UIS:GamepadSupports(P1, K.ButtonA) == true)
            assert(UIS:GamepadSupports(P1, K.Thumbstick1) == true)
            assert(UIS:GamepadSupports(P1, K.ButtonY) == false)
            assert(UIS:GamepadSupports(P2, K.ButtonA) == false)
            local codes = UIS:GetSupportedGamepadKeyCodes(P1)
            assert(#codes == 3 and codes[1] == K.ButtonA and codes[2] == K.ButtonB and codes[3] == K.Thumbstick1,
                #codes)
            assert(#UIS:GetSupportedGamepadKeyCodes(P2) == 0)

            -- Studio 0.750: the same 24 InputObjects, in its order, for any slot.
            local order = { "ButtonStart", "ButtonA", "ButtonSelect", "ButtonB", "ButtonX", "ButtonY", "ButtonL1",
                "ButtonR1", "ButtonL2", "ButtonR2", "ButtonL3", "ButtonUp", "ButtonR3", "ButtonLeft", "DPadUp",
                "DPadDown", "DPadLeft", "DPadRight", "Thumbstick1", "Thumbstick2", "ButtonCenter", "ButtonBack",
                "ButtonDown", "ButtonRight" }
            local state = UIS:GetGamepadState(P1)
            assert(#state == 24, #state)
            local by = {}
            for i, io in state do
                assert(typeof(io) == "Instance" and io:IsA("InputObject") and io.UserInputType == P1)
                assert(io.KeyCode.Name == order[i], io.KeyCode.Name)
                by[io.KeyCode] = io
            end
            assert(UIS:GetGamepadState(P1)[1] == state[1])
            assert(by[K.ButtonA].UserInputState == Enum.UserInputState.Begin)
            assert(by[K.ButtonA].Position == Vector3.zero)
            assert(by[K.ButtonB].UserInputState == Enum.UserInputState.End)
            assert(by[K.ButtonY].UserInputState == Enum.UserInputState.End)
            assert(by[K.Thumbstick1].UserInputState == Enum.UserInputState.Change)
            assert(by[K.Thumbstick1].Position == Vector3.new(0.5, 0, 0), tostring(by[K.Thumbstick1].Position))
            local state2 = UIS:GetGamepadState(P2)
            assert(#state2 == 24 and state2[1].UserInputType == P2 and state2[1].KeyCode == K.ButtonStart)
            for _, io in state2 do
                assert(io.UserInputState == Enum.UserInputState.End and io.Position == Vector3.zero)
            end

            assert(UIS:IsGamepadButtonDown(P1, K.ButtonA))
            assert(not UIS:IsGamepadButtonDown(P1, K.ButtonB))
            assert(not UIS:IsGamepadButtonDown(P2, K.ButtonA))
            __rs_input_event("Begin", "Gamepad1", "ButtonB", 0, 0, 0, 0, 0, false)
            __rs_input_event("End", "Gamepad1", "ButtonA", 0, 0, 0, 0, 0, false)
            __rs_input_event("Begin", "Gamepad1", "ButtonY", 0, 0, 0, 0, 0, false)
            __rs_input_event("Change", "Gamepad1", "Thumbstick1", 0, 0, 0, -0.5, 0, false)
            assert(UIS:IsGamepadButtonDown(P1, K.ButtonB) and not UIS:IsGamepadButtonDown(P1, K.ButtonA))
            assert(not UIS:IsGamepadButtonDown(P1, K.ButtonY))
        "#);
        world(&rt.lua).unwrap().input.gamepads[0] = None;
        run(r#"
            local UIS = game:GetService("UserInputService")
            local P1, K = Enum.UserInputType.Gamepad1, Enum.KeyCode
            assert(not UIS:GetGamepadConnected(P1))
            assert(#UIS:GetConnectedGamepads() == 0)
            assert(#UIS:GetNavigationGamepads() == 8)
            assert(not UIS:GamepadSupports(P1, K.ButtonA))
            assert(#UIS:GetSupportedGamepadKeyCodes(P1) == 0)
            local state = UIS:GetGamepadState(P1)
            assert(#state == 24)
            for _, io in state do
                assert(io.UserInputState == Enum.UserInputState.End and io.Position == Vector3.zero)
            end
            assert(not UIS:IsGamepadButtonDown(P1, K.ButtonA))
        "#);
        // A standard pad (the virtual controller's) lists Studio 0.750's 20.
        world(&rt.lua).unwrap().input.gamepads[1] = Some(GamepadDevice::standard());
        run(r#"
            local names = {}
            for _, k in game:GetService("UserInputService"):GetSupportedGamepadKeyCodes(Enum.UserInputType.Gamepad2) do
                table.insert(names, k.Name)
            end
            local got = table.concat(names, ",")
            assert(got == "ButtonA,ButtonB,ButtonSelect,DPadDown,DPadLeft,DPadRight,DPadUp,ButtonL1,ButtonL3,ButtonL2,"
                .. "Thumbstick1,Thumbstick1,ButtonR1,ButtonR3,ButtonR2,Thumbstick2,Thumbstick2,ButtonStart,ButtonX,ButtonY", got)
        "#);
    }

    #[test]
    fn selected_core_and_game_object_clear_when_ancestor_hidden() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;
        use rustudio_core::log::Level;

        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Test").with_property(
                "Source",
                r#"
                local GuiService = game:GetService("GuiService")
                local CoreGui = game:GetService("CoreGui")

                local core_sg = Instance.new("ScreenGui")
                core_sg.Parent = CoreGui
                local shield = Instance.new("Frame")
                shield.Parent = core_sg
                local selector = Instance.new("ImageButton")
                selector.Parent = shield

                local core_lost = 0
                selector.SelectionLost:Connect(function() core_lost += 1 end)
                GuiService.SelectedCoreObject = selector
                assert(GuiService.SelectedCoreObject == selector, "selected core while visible")

                -- Staying visible keeps selection across a step.
                task.wait()
                assert(GuiService.SelectedCoreObject == selector, "still selected while visible")

                -- Hiding an ancestor (like SettingsHub closing Shield / Page) clears SelectedCoreObject.
                shield.Visible = false
                task.wait()
                assert(GuiService.SelectedCoreObject == nil, "cleared when ancestor Visible=false")
                assert(core_lost == 1, "SelectionLost fired once, got " .. tostring(core_lost))

                -- Same for SelectedObject when LayerCollector.Enabled becomes false.
                local game_sg = Instance.new("ScreenGui")
                game_sg.Parent = CoreGui
                local btn = Instance.new("TextButton")
                btn.Parent = game_sg
                local game_lost = 0
                btn.SelectionLost:Connect(function() game_lost += 1 end)
                GuiService.SelectedObject = btn
                assert(GuiService.SelectedObject == btn, "selected game obj while enabled")
                game_sg.Enabled = false
                task.wait()
                assert(GuiService.SelectedObject == nil, "cleared when ScreenGui.Enabled=false")
                assert(game_lost == 1, "game SelectionLost fired once, got " .. tostring(game_lost))
                print("OK")
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script_as(script, security::CORE);
        for _ in 0..6 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert!(w.output.iter().any(|(_, s)| s.contains("OK")), "{:?}", w.output);
    }
}
