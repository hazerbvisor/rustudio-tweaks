//! Engine members beyond the core Instance API, following the public Roblox
//! docs: legacy lowercase aliases, ClickDetector / GUI / Sound / Tool /
//! Mouse events, Sound playback requests, CollectionService tags, raycasts
//! and region queries, Humanoid helpers, Players / Teams / HttpService
//! helpers. Lua-side services (TweenService, Debris, DataStores…) live in
//! library.luau.

use mlua::ObjectLike;
use rbx_dom_weak::types::Tags;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundCmd {
    Play,
    Stop,
    Pause,
    Resume,
    /// SoundService:PlayLocalSound (client): a detached copy plays.
    PlayLocal,
}

/// Things scripts asked the engine for this frame; the play session acts on them.
#[derive(Default)]
pub struct Requests {
    pub sounds: Vec<(Ref, SoundCmd)>,
    pub removed_sounds: Vec<crate::audio_scene::RemovedSound>,
    /// Sound.TimePosition set by a script while it plays: (sound, seconds).
    pub sound_seeks: Vec<(Ref, f64)>,
    /// Humanoid:MoveTo / WalkToPoint: (humanoid, target).
    pub move_to: Vec<(Ref, Vec3)>,
    /// Humanoid.Jump = true / ChangeState(Jumping).
    pub jumps: Vec<Ref>,
    /// Humanoid:EquipTool / UnequipTools: (humanoid, tool or None).
    pub equip: Vec<(Ref, Option<Ref>)>,
    /// Explosions parented into Workspace.
    pub explosions: Vec<Ref>,
    /// Humanoid:ChangeState other than Jumping: (humanoid, state name).
    pub change_state: Vec<(Ref, String)>,
    /// Seat:Sit / VehicleSeat:Sit: (seat, humanoid).
    pub sits: Vec<(Ref, Ref)>,
    /// Humanoid:SetStateEnabled: (humanoid, state name, enabled).
    pub state_enabled: Vec<(Ref, String, bool)>,
}

/// The simulated device the client is on (the Device Simulator), or the
/// desktop Studio's Play reports with no device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeviceInput {
    pub flags: rustudio_core::devices::InputFlags,
    pub portrait: bool,
    /// The whole device screen in points (ScreenInsets None); 0 = the view.
    pub screen: [f32; 2],
    /// The safe-area insets taken off the screen: left, top, right, bottom.
    pub safe: [f32; 4],
    pub display_size: rustudio_core::devices::DisplaySize,
    /// A device is simulated (not Current device).
    pub simulated: bool,
    /// A key (or a console's mouse) was used on a device without them: its
    /// keyboard and mouse read as enabled until the next touch (measured).
    pub flip: bool,
    /// Which device (a hash of its id; 0 with none): two devices can have
    /// the same screen.
    pub id: u64,
    /// The device has a gamepad of its own (consoles, headsets, the TV,
    /// the handhelds).
    pub own_pad: bool,
}

impl Default for DeviceInput {
    fn default() -> Self {
        Self {
            flags: rustudio_core::devices::InputFlags::DESKTOP,
            portrait: false,
            screen: [0.0; 2],
            safe: [0.0; 4],
            display_size: rustudio_core::devices::DisplaySize::Medium,
            simulated: false,
            flip: false,
            id: 0,
            own_pad: false,
        }
    }
}

impl DeviceInput {
    /// The whole screen: `screen`, or the view when no device sets it.
    pub fn screen_or(&self, view: [f32; 2]) -> [f32; 2] {
        if self.screen[0] > 0.0 { self.screen } else { view }
    }
}

/// A standard gamepad's inputs as Studio 0.750's GetSupportedGamepadKeyCodes
/// lists them (used for the Device Simulator / virtual controller slot): its
/// mapping's elements by SDL name (a, b, back, dpdown, dpleft, dpright, dpup,
/// leftshoulder, leftstick, lefttrigger, leftx, lefty, rightshoulder,
/// rightstick, righttrigger, rightx, righty, start, x, y), so each
/// thumbstick comes once per axis.
pub const STANDARD_GAMEPAD_KEYS: &[&str] = &[
    "ButtonA",
    "ButtonB",
    "ButtonSelect",
    "DPadDown",
    "DPadLeft",
    "DPadRight",
    "DPadUp",
    "ButtonL1",
    "ButtonL3",
    "ButtonL2",
    "Thumbstick1",
    "Thumbstick1",
    "ButtonR1",
    "ButtonR3",
    "ButtonR2",
    "Thumbstick2",
    "Thumbstick2",
    "ButtonStart",
    "ButtonX",
    "ButtonY",
];

/// One connected controller as the Play session reads it (rustudio-player
/// `gamepad.rs` / `virtual_pad.rs`). Its `UserInputType` is its slot in
/// `Inputs::gamepads`. Inputs are named by their `Enum.KeyCode` item name.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct GamepadDevice {
    /// The inputs the controller has, in Studio's order (a thumbstick once
    /// per mapped axis: `GetSupportedGamepadKeyCodes`, `GamepadSupports`).
    pub keys: Vec<&'static str>,
    /// The buttons held now (`IsGamepadButtonDown`).
    pub held: Vec<&'static str>,
    /// Thumbsticks' current (x, y); a stick missing here is centred.
    pub axes: Vec<(&'static str, [f32; 2])>,
}

impl GamepadDevice {
    /// A generic gamepad with all standard buttons and both thumbsticks at rest.
    pub fn standard() -> Self {
        Self {
            keys: STANDARD_GAMEPAD_KEYS.to_vec(),
            held: Vec::new(),
            axes: Vec::new(),
        }
    }

    /// An input event for this pad (the Play session's, or VirtualInput's)
    /// moves the table with it, so a press and release in one frame are
    /// both seen by the scripts the events run. Inputs the pad doesn't
    /// have are ignored.
    pub fn apply(&mut self, key: &str, state: &str, xy: [f32; 2]) {
        let Some(&key) = self.keys.iter().find(|k| **k == key) else { return };
        if key.starts_with("Thumbstick") {
            match self.axes.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => *v = xy,
                None => self.axes.push((key, xy)),
            }
        } else if state == "Begin" {
            if !self.held.contains(&key) {
                self.held.push(key);
            }
        } else if state == "End" {
            self.held.retain(|k| *k != key);
        }
    }
}

/// What the play session tells scripts each frame.
#[derive(Default, Clone)]
pub struct Inputs {
    /// The in-game menu is open (GuiService.MenuIsOpen).
    pub menu_open: bool,
    /// Connected gamepads by slot: index 0 is Gamepad1, … 7 is Gamepad8.
    pub gamepads: [Option<GamepadDevice>; 8],
    /// Point and part under the cursor (client).
    pub mouse_hit: Option<Xform>,
    pub mouse_target: Option<Ref>,
    pub mouse_ray: (Vec3, Vec3),
    pub mouse_xy: [f32; 2],
    /// Held mouse buttons: `[MouseButton1, MouseButton2, MouseButton3]`.
    pub mouse_buttons: [bool; 3],
    pub view_size: [f32; 2],
    /// The Player's Mouse object, once a script asked for it.
    pub mouse: Option<Ref>,
    /// Per-equip Tool Mouse handed to `Tool.Equipped(mouse)`: automatically
    /// disconnected and cleared when the tool is unequipped so gears never
    /// keep firing `Button1Down`/`KeyDown` after unequipping.
    pub tool_mouse: Option<Ref>,
    /// Sound playback position / length by Sound.
    pub sound_pos: HashMap<Ref, f64>,
    pub sound_listener: Option<(u32, Option<Xform>, Option<Ref>)>,
    pub sound_len: HashMap<Ref, f64>,
    pub sound_playing: HashSet<Ref>,
    /// Sounds paused (Pause, or Playing = false) and not stopped since.
    pub sound_paused: HashSet<Ref>,
    /// Where the GUI was last drawn (client): AbsolutePosition / Size / TextBounds.
    pub gui_layout: HashMap<Ref, crate::gui::GuiBox>,
    /// The simulated device (flags, safe area, orientation).
    pub device: DeviceInput,
    /// The gamepad slot the simulated device's own pad (or the Controller
    /// Emulator) holds: Gamepad1 unless a real pad had it first.
    pub virtual_pad: Option<u8>,
    /// Incremented whenever the main thread installs a fresh `gui_layout`.
    pub gui_layout_gen: u64,
}

impl Inputs {
    /// Connected gamepad slots, from the least significant bit (Gamepad1).
    pub fn gamepad_mask(&self) -> u8 {
        self.gamepads.iter().enumerate().fold(0, |m, (i, p)| m | (u8::from(p.is_some()) << i))
    }
}

/// Deprecated camelCase spellings (still used by old models) → current name.
pub fn canonical(key: &str) -> Option<&'static str> {
    Some(match key {
        "findFirstChild" => "FindFirstChild",
        "FindFirstChildOfClass" => return None,
        "getChildren" | "children" => "GetChildren",
        "GetChildren" => return None,
        "clone" => "Clone",
        "destroy" => "Destroy",
        "remove" => "Remove",
        "isA" => "IsA",
        "isDescendantOf" => "IsDescendantOf",
        "getFullName" => "GetFullName",
        "clearAllChildren" => "ClearAllChildren",
        "getPlayers" => "GetPlayers",
        "playerFromCharacter" | "getPlayerFromCharacter" | "GetPlayerFromCharacter" => {
            "GetPlayerFromCharacter"
        }
        "breakJoints" => "BreakJoints",
        "makeJoints" => "MakeJoints",
        "move" | "moveTo" => "MoveTo",
        "takeDamage" => "TakeDamage",
        "loadAnimation" => "LoadAnimation",
        "addItem" => "AddItem",
        "service" | "getService" => "GetService",
        "findPartOnRay" => "FindPartOnRay",
        "findPartsInRegion3" => "FindPartsInRegion3",
        "getMouse" => "GetMouse",
        "isKeyDown" => "IsKeyDown",
        "resize" => "Resize",
        "getMass" => "GetMass",
        "GetModelCFrame" => return None,
        "lerp" => "Lerp",
        "getPluginPolicy" => "GetPluginPolicy",
        "bindAction" => "BindAction",
        "unbindAction" => "UnbindAction",
        "bindActionToInputTypes" => "BindActionToInputTypes",
        _ => return None,
    })
}

/// Returns the static deprecated method spelling when `key` is a separate
/// deprecated descriptor in Roblox reflection (distinct C function from the
/// PascalCase method, e.g. `getChildren ~= GetChildren`, `isA ~= IsA`).
pub fn deprecated_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "findFirstChild" => "findFirstChild",
        "getChildren" => "getChildren",
        "children" => "children",
        "clone" => "clone",
        "destroy" => "destroy",
        "remove" => "remove",
        "isA" => "isA",
        "isDescendantOf" => "isDescendantOf",
        "getFullName" => "getFullName",
        "clearAllChildren" => "clearAllChildren",
        "getPlayers" => "getPlayers",
        "playerFromCharacter" => "playerFromCharacter",
        "getPlayerFromCharacter" => "getPlayerFromCharacter",
        "breakJoints" => "breakJoints",
        "makeJoints" => "makeJoints",
        "move" => "move",
        "moveTo" => "moveTo",
        "takeDamage" => "takeDamage",
        "loadAnimation" => "loadAnimation",
        "addItem" => "addItem",
        "service" => "service",
        "getService" => "getService",
        "findPartOnRay" => "findPartOnRay",
        "findPartsInRegion3" => "findPartsInRegion3",
        "getMouse" => "getMouse",
        "isKeyDown" => "isKeyDown",
        "resize" => "resize",
        "getMass" => "getMass",
        "lerp" => "lerp",
        "getPluginPolicy" => "getPluginPolicy",
        _ => return None,
    })
}

/// Events beyond the core set (event_exists in runtime.rs).
pub fn event_exists(class: &str, name: &str) -> bool {
    let is = |b: &str| doc::is_a(class, b);
    match name {
        "MouseClick" | "RightMouseClick" | "MouseHoverEnter" | "MouseHoverLeave" => {
            class == "ClickDetector"
        }
        "Activated" => is("GuiButton") || class == "Tool",
        "MouseButton1Click" | "MouseButton1Down" | "MouseButton1Up" | "MouseButton2Click"
        | "MouseButton2Down" | "MouseButton2Up" => is("GuiButton"),
        "MouseEnter" | "MouseLeave" | "MouseMoved" | "MouseWheelForward" | "MouseWheelBackward"
        | "SelectionGained" | "SelectionLost" => is("GuiObject"),
        "TouchTap" => is("GuiObject") || class == "UserInputService",
        "InputBegan" | "InputEnded" | "InputChanged" => {
            is("GuiObject") || class == "UserInputService"
        }
        "FocusLost" | "Focused" | "ReturnPressedFromOnScreenKeyboard" => class == "TextBox",
        "Chatted" | "Idled" | "CharacterAppearanceLoaded" => class == "Player",
        "MoveToFinished" | "Seated" | "Climbing" | "GettingUp" | "PlatformStanding" | "Ragdoll"
        | "Strafing" | "Swimming" | "FallingDown" | "AnimationPlayed" | "Touched" => {
            class == "Humanoid" || (name == "Touched" && is("BasePart"))
        }
        "Ended" | "Played" | "Paused" | "Resumed" | "Stopped" | "DidLoop" | "Loaded" => {
            class == "Sound"
                || (matches!(name, "Stopped" | "Ended" | "DidLoop") && class == "AnimationTrack")
                || (name == "Loaded" && class == "DataModel")
        }
        "KeyframeReached" => class == "AnimationTrack",
        "Deactivated" | "Equipped" | "Unequipped" => class == "Tool",
        "Button1Down" | "Button1Up" | "Button2Down" | "Button2Up" | "Move" | "KeyDown"
        | "KeyUp" | "WheelForward" | "WheelBackward" | "Idle" => is("Mouse"),
        "JumpRequest"
        | "TextBoxFocused"
        | "TextBoxFocusReleased"
        | "WindowFocused"
        | "WindowFocusReleased"
        | "LastInputTypeChanged"
        | "GamepadConnected"
        | "GamepadDisconnected"
        | "DeviceRotationChanged" => class == "UserInputService",
        "PreferredInputChanged"
        | "PointerAction"
        | "TouchStarted"
        | "TouchMoved"
        | "TouchEnded"
        | "TouchTapInWorld"
        | "TouchPinch"
        | "TouchSwipe"
        | "TouchLongPress"
        | "TouchPan"
        | "TouchRotate" => class == "UserInputService",
        "MenuOpened" | "MenuClosed" => class == "GuiService",
        "UserCFrameChanged" | "UserCFrameEnabled" | "NavigationRequested" => class == "VRService",
        "StateEnabledChanged" => class == "Humanoid",
        "Hit" => class == "Explosion",
        "Completed" => is("TweenBase"),
        "PlayerAdded" | "PlayerRemoved" => class == "Team",
        "Triggered"
        | "TriggerEnded"
        | "PromptShown"
        | "PromptHidden"
        | "PromptButtonHoldBegan"
        | "PromptButtonHoldEnded" => class == "ProximityPrompt",
        "Error" => class == "ScriptContext",
        "Close" => class == "DataModel",
        "LightingChanged" => class == "Lighting",
        "PromptProductPurchaseFinished"
        | "PromptGamePassPurchaseFinished"
        | "PromptPurchaseFinished" => class == "MarketplaceService",
        "OnTeleport" => class == "Player",
        _ => name.starts_with("TagAdded:") || name.starts_with("TagRemoved:") || name.starts_with("StyledProp:"),
    }
}

/// (method, class that has it), implemented in `call` below.
pub const METHODS: &[(&str, &str)] = &[
    ("Spherecast", "WorldRoot"),
    ("Blockcast", "WorldRoot"),
    ("Shapecast", "WorldRoot"),
    ("GetRenderCFrame", "BasePart"),
    ("GetClosestPointOnSurface", "BasePart"),
    ("GetJoints", "BasePart"),
    ("GetNoCollisionConstraints", "BasePart"),
    ("ApplyImpulseAtPosition", "BasePart"),
    ("GetSunDirection", "Lighting"),
    ("GetMoonDirection", "Lighting"),
    ("GetMoonPhase", "Lighting"),
    ("players", "Players"),
    ("GetTestArgs", "StudioTestService"),
    ("BreakJoints", "Model"),
    ("BreakJoints", "BasePart"),
    ("MakeJoints", "Model"),
    ("MakeJoints", "BasePart"),
    ("GetModelCFrame", "Model"),
    ("GetModelSize", "Model"),
    ("GetExtentsSize", "Model"),
    ("GetBoundingBox", "Model"),
    ("TranslateBy", "Model"),
    ("GetScale", "Model"),
    ("GetTouchingParts", "BasePart"),
    ("GetConnectedParts", "BasePart"),
    ("GetRootPart", "BasePart"),
    ("SetNetworkOwner", "BasePart"),
    ("SetNetworkOwnershipAuto", "BasePart"),
    ("GetNetworkOwner", "BasePart"),
    ("CanSetNetworkOwnership", "BasePart"),
    ("Resize", "BasePart"),
    ("ApplyAngularImpulse", "BasePart"),
    ("GetVelocityAtPosition", "BasePart"),
    ("CanCollideWith", "BasePart"),
    ("Raycast", "WorldRoot"),
    ("CacheCurrentTerrain", "WorldRoot"),
    ("ClearCachedTerrain", "WorldRoot"),
    ("RaycastCachedTerrain", "WorldRoot"),
    ("FindPartOnRay", "WorldRoot"),
    ("FindPartOnRayWithIgnoreList", "WorldRoot"),
    ("FindPartOnRayWithWhitelist", "WorldRoot"),
    ("FindPartsInRegion3", "WorldRoot"),
    ("FindPartsInRegion3WithIgnoreList", "WorldRoot"),
    ("FindPartsInRegion3WithWhiteList", "WorldRoot"),
    ("GetPartBoundsInBox", "WorldRoot"),
    ("GetPartBoundsInRadius", "WorldRoot"),
    ("GetPartsInPart", "WorldRoot"),
    ("GetServerTimeNow", "Workspace"),
    ("GetRealPhysicsFPS", "Workspace"),
    ("MoveTo", "Humanoid"),
    ("EquipTool", "Humanoid"),
    ("UnequipTools", "Humanoid"),
    ("ChangeState", "Humanoid"),
    ("GetAccessories", "Humanoid"),
    ("AddAccessory", "Humanoid"),
    ("RemoveAccessories", "Humanoid"),
    ("ApplyDescription", "Humanoid"),
    ("BuildRigFromAttachments", "Humanoid"),
    ("SetStateEnabled", "Humanoid"),
    ("GetStateEnabled", "Humanoid"),
    ("Sit", "Seat"),
    ("Sit", "VehicleSeat"),
    ("Play", "Sound"),
    ("Stop", "Sound"),
    ("Pause", "Sound"),
    ("Resume", "Sound"),
    ("PlayLocalSound", "SoundService"),
    ("SetListener", "SoundService"),
    ("GetListener", "SoundService"),
    ("Activate", "Tool"),
    ("Deactivate", "Tool"),
    ("AddTag", "Instance"),
    ("RemoveTag", "Instance"),
    ("HasTag", "Instance"),
    ("GetTags", "Instance"),
    ("AddTag", "CollectionService"),
    ("RemoveTag", "CollectionService"),
    ("HasTag", "CollectionService"),
    ("GetTags", "CollectionService"),
    ("GetTagged", "CollectionService"),
    ("GetAllTags", "CollectionService"),
    ("GetInstanceAddedSignal", "CollectionService"),
    ("GetInstanceRemovedSignal", "CollectionService"),
    ("GetTeams", "Teams"),
    ("GetPlayers", "Team"),
    ("GetPlayerByUserId", "Players"),
    ("GetMouse", "Player"),
    ("HasAppearanceLoaded", "Player"),
    ("DistanceFromCharacter", "Player"),
    ("GetNetworkPing", "Player"),
    ("ClearCharacterAppearance", "Player"),
    ("JSONEncode", "HttpService"),
    ("JSONDecode", "HttpService"),
    ("GenerateGUID", "HttpService"),
    ("UrlEncode", "HttpService"),
    ("GetMouseLocation", "UserInputService"),
    ("IsMouseButtonPressed", "UserInputService"),
    ("GetKeysPressed", "UserInputService"),
    ("IsLoaded", "DataModel"),
    ("BindToClose", "DataModel"),
    ("Shutdown", "DataModel"),
    ("SetCoreGuiEnabled", "StarterGui"),
    ("GetCoreGuiEnabled", "StarterGui"),
    ("SetCore", "StarterGui"),
    ("PreloadAsync", "ContentProvider"),
    ("RegisterKeyframeSequence", "KeyframeSequenceProvider"),
    ("RegisterActiveKeyframeSequence", "KeyframeSequenceProvider"),
    ("GetKeyframeSequenceAsync", "KeyframeSequenceProvider"),
    ("LoadAsset", "InsertService"),
    ("CreateMeshPartAsync", "AssetService"),
    ("CreateMeshPartAsync", "InsertService"),
    ("LoadAssetVersion", "InsertService"),
    ("RemoveDefaultLoadingScreen", "ReplicatedFirst"),
    ("GetHumanoidDescriptionFromUserId", "Players"),
    ("GetHumanoidDescriptionFromOutfitId", "Players"),
    ("CreateHumanoidModelFromDescription", "Players"),
    ("CreateHumanoidModelFromUserId", "Players"),
    ("GetLastInputType", "UserInputService"),
    ("GetConnectedGamepads", "UserInputService"),
    ("GetGamepadConnected", "UserInputService"),
    ("FillBlock", "Terrain"),
    ("FillBall", "Terrain"),
    ("FillCylinder", "Terrain"),
    ("FillWedge", "Terrain"),
    ("FillRegion", "Terrain"),
    ("Clear", "Terrain"),
    ("ReplaceMaterial", "Terrain"),
    ("WriteVoxels", "Terrain"),
    ("ReadVoxels", "Terrain"),
    ("WriteVoxelChannels", "Terrain"),
    ("ReadVoxelChannels", "Terrain"),
    ("CopyRegion", "Terrain"),
    ("PasteRegion", "Terrain"),
    ("CellCenterToWorld", "Terrain"),
    ("CellCornerToWorld", "Terrain"),
    ("WorldToCell", "Terrain"),
    ("WorldToCellPreferSolid", "Terrain"),
    ("WorldToCellPreferEmpty", "Terrain"),
    ("SetMaterialColor", "Terrain"),
    ("GetMaterialColor", "Terrain"),
    ("ConvertToSmooth", "Terrain"),
    ("ConvertToSmooth", "TerrainRegion"),
];

/// Methods written in Lua (library.luau).
pub const LUA_METHODS: &[(&str, &str)] = &[
    ("PreloadAsync", "ContentProvider"),
    ("CreateMeshPartAsync", "AssetService"),
    ("CreateMeshPartAsync", "InsertService"),
    ("AdvanceToNextPageAsync", "Pages"),
    ("TweenPosition", "GuiObject"),
    ("TweenPositionInternal", "GuiObject"),
    ("TweenSize", "GuiObject"),
    ("TweenSizeInternal", "GuiObject"),
    ("TweenSizeAndPosition", "GuiObject"),
    ("TweenSizeAndPositionInternal", "GuiObject"),
    ("GetLimb", "Humanoid"),
    ("GetBodyPartR15", "Humanoid"),
    ("GetMoveVelocity", "Humanoid"),
    ("GetActor", "Instance"),
    ("BindToMessage", "Actor"),
    ("BindToMessageParallel", "Actor"),
    ("SendMessage", "Actor"),
    ("GetLastInputType", "UserInputService"),
    ("RegisterKeyframeSequence", "KeyframeSequenceProvider"),
    ("RegisterActiveKeyframeSequence", "KeyframeSequenceProvider"),
    ("Move", "Humanoid"),
    ("Move", "Player"),
    ("UnbindAllActions", "ContextActionService"),
    ("GetBoundActionInfo", "ContextActionService"),
    ("GetAllBoundActionInfo", "ContextActionService"),
    ("GetButton", "ContextActionService"),
    ("Emit", "ParticleEmitter"),
    ("Clear", "ParticleEmitter"),
    ("FastForward", "ParticleEmitter"),
    ("FastForward", "Fire"),
    ("FastForward", "Smoke"),
    ("FastForward", "Sparkles"),
    ("SetTitle", "ContextActionService"),
    ("SetDescription", "ContextActionService"),
    ("SetImage", "ContextActionService"),
    ("SetPosition", "ContextActionService"),
    ("BindActivate", "ContextActionService"),
    ("UnbindActivate", "ContextActionService"),
    ("GetMouseDelta", "UserInputService"),
    ("GetGamepadState", "UserInputService"),
    ("GetNavigationGamepads", "UserInputService"),
    ("GetSupportedGamepadKeyCodes", "UserInputService"),
    ("IsGamepadButtonDown", "UserInputService"),
    ("GamepadSupports", "UserInputService"),
    ("IsNavigationGamepad", "UserInputService"),
    ("GetStringForKeyCode", "UserInputService"),
    ("GetImageForKeyCode", "UserInputService"),
    ("GetDeviceRotation", "UserInputService"),
    ("GetDeviceGravity", "UserInputService"),
    ("GetUserCFrame", "VRService"),
    ("GetUserCFrameEnabled", "VRService"),
    ("RecenterUserHeadCFrame", "VRService"),
    ("RequestNavigation", "VRService"),
    ("IsTenFootInterface", "GuiService"),
    ("GetGuiInset", "GuiService"),
    ("GetEmotesMenuOpen", "GuiService"),
    ("GetInspectMenuEnabled", "GuiService"),
    ("RegisterTouchCameraMovementMode", "PlayerScripts"),
    ("RegisterComputerCameraMovementMode", "PlayerScripts"),
    ("RegisterTouchMovementMode", "PlayerScripts"),
    ("RegisterComputerMovementMode", "PlayerScripts"),
    ("ClearComputerCameraMovementModes", "PlayerScripts"),
    ("ClearComputerMovementModes", "PlayerScripts"),
    ("ClearTouchCameraMovementModes", "PlayerScripts"),
    ("ClearTouchMovementModes", "PlayerScripts"),
    ("GetRenderCFrame", "Camera"),
    ("GetPartsObscuringTarget", "Camera"),
    ("AddItem", "Debris"),
    ("Create", "TweenService"),
    ("GetValue", "TweenService"),
    ("Play", "Tween"),
    ("Pause", "Tween"),
    ("Cancel", "Tween"),
    ("LoadAnimation", "Humanoid"),
    ("LoadAnimation", "Animator"),
    ("LoadAnimation", "AnimationController"),
    ("GetPlayingAnimationTracks", "Humanoid"),
    ("GetPlayingAnimationTracks", "Animator"),
    ("Play", "AnimationTrack"),
    ("Stop", "AnimationTrack"),
    ("AdjustSpeed", "AnimationTrack"),
    ("AdjustWeight", "AnimationTrack"),
    ("GetMarkerReachedSignal", "AnimationTrack"),
    ("GetTimeOfKeyframe", "AnimationTrack"),
    ("GetDataStore", "DataStoreService"),
    ("GetGlobalDataStore", "DataStoreService"),
    ("GetOrderedDataStore", "DataStoreService"),
    ("BindAction", "ContextActionService"),
    ("BindActionAtPriority", "ContextActionService"),
    ("UnbindAction", "ContextActionService"),
    ("BindToRenderStep", "RunService"),
    ("UnbindFromRenderStep", "RunService"),
    ("BulkMoveTo", "WorldRoot"),
    ("IsUserFeatureEnabled", "UserSettings"),
    ("GetSharedTable", "SharedTableRegistry"),
    ("SetSharedTable", "SharedTableRegistry"),
    ("GetProductInfo", "MarketplaceService"),
    ("GetProductInfoAsync", "MarketplaceService"),
    // (LocalizationService / Translator: domains/players_chat.)
    ("FilterStringAsync", "TextService"),
    ("GetNonChatStringForUserAsync", "TextFilterResult"),
    ("GetNonChatStringForBroadcastAsync", "TextFilterResult"),
    ("GetChatForUserAsync", "TextFilterResult"),
];

fn none() -> mlua::Result<MultiValue> {
    Ok(MultiValue::new())
}

fn one(v: Value) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_iter([v]))
}

// ------------------------------------------------------------ terrain edits

fn num_arg(args: &MultiValue, i: usize) -> Option<f32> {
    match arg(args, i) {
        Value::Number(n) => Some(n as f32),
        Value::Integer(n) => Some(n as f32),
        _ => None,
    }
}

/// A terrain material argument: its SmoothGrid slot (Air 0, Water 1, …).
fn terrain_material(args: &MultiValue, i: usize, call: &str) -> mlua::Result<u8> {
    let e = opt_ud::<LEnumItem>(&arg(args, i))
        .filter(|e| e.enum_type == "Material")
        .ok_or_else(|| rt_err(&format!("Terrain:{call}: Enum.Material expected")))?;
    rustudio_core::terrain::material_index(&e.name)
        .ok_or_else(|| rt_err(&format!("Terrain:{call}: Enum.Material.{} is not a terrain material", e.name)))
}

/// Converts a world-space Region3 to half-open voxel cell bounds `[a, b)`,
/// matching Region3:ExpandToGrid(4) while tolerating tiny float noise on grid-aligned faces.
fn region_cell_bounds(rg: &crate::ltypes::LRegion3) -> (glam::IVec3, glam::IVec3) {
    let a = ((rg.min / rustudio_core::terrain::VOXEL) + Vec3::splat(1e-5))
        .floor()
        .as_ivec3();
    let b = ((rg.max / rustudio_core::terrain::VOXEL) - Vec3::splat(1e-5))
        .ceil()
        .as_ivec3();
    (a, b)
}

fn require_resolution_4(args: &MultiValue, i: usize, call: &str) -> mlua::Result<()> {
    let res = num_arg(args, i)
        .ok_or_else(|| rt_err(format!("Terrain:{call}: resolution number expected")))?;
    if !res.is_finite() || (res - rustudio_core::terrain::VOXEL).abs() > 1e-6 {
        return Err(rt_err(format!("Terrain:{call}: resolution must be 4")));
    }
    Ok(())
}

/// FillBlock's distance to a box of half size `h` (local coordinates): the
/// largest per-axis distance, inside and out (so a voxel's share is the
/// smallest per-axis share).
fn box_distance(p: Vec3, h: Vec3) -> f32 {
    (p.abs() - h).max_element()
}

/// Scriptable Terrain API (Fill*, Clear, ReplaceMaterial, Read/WriteVoxels,
/// Read/WriteVoxelChannels, Copy/PasteRegion, cell coordinate helpers, and
/// material colors). Voxel edits accumulate in `World::terrain_edit` and are
/// written back to SmoothGrid by `flush_terrain`.
fn terrain_call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    use rustudio_core::terrain::{self, Voxels};
    if name == "SetMaterialColor" || name == "GetMaterialColor" {
        let slot = terrain_material(args, 1, name)? as usize;
        if slot < 2 {
            return Err(rt_err(format!(
                "Terrain:{name}: Enum.Material.{} does not support custom material colors",
                terrain::material_name(slot as u8)
            )));
        }
        let mut w = world(lua)?;
        let mut blob: Vec<u8> = w
            .d()
            .prop(this, "MaterialColors")
            .as_ref()
            .and_then(rustudio_core::terrain_mat::material_colors_bytes)
            .unwrap_or_else(|| (0..23u8).flat_map(terrain::material_color).collect());
        if name == "GetMaterialColor" {
            let c = &blob[slot * 3..slot * 3 + 3];
            drop(w);
            let v = LColor3([c[0], c[1], c[2]].map(|x| x as f32 / 255.0));
            return one(Value::UserData(lua.create_userdata(v)?));
        }
        let c = opt_ud::<LColor3>(&arg(args, 2))
            .ok_or_else(|| rt_err("Terrain:SetMaterialColor: Color3 expected"))?;
        blob[slot * 3..slot * 3 + 3].copy_from_slice(&c.0.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8));
        if let Some(i) = w.dm().dom.get_by_ref_mut(this) {
            i.properties.insert(
                ustr("MaterialColors"),
                Variant::BinaryString(blob.into()),
            );
        }
        w.dm().mark_prop(this, ustr("MaterialColors"));
        w.record(RepOp::Prop(this, "MaterialColors".into()));
        return none();
    }
    // Pure cell ↔ world conversions that do not inspect the voxel grid.
    match name {
        "CellCenterToWorld" | "CellCornerToWorld" => {
            let coord = |i: usize| -> mlua::Result<i32> {
                num_arg(args, i)
                    .map(|n| n.floor() as i32)
                    .ok_or_else(|| rt_err(format!("Terrain:{name}: number expected for argument {i}")))
            };
            let c = [coord(1)?, coord(2)?, coord(3)?];
            let p = if name == "CellCenterToWorld" {
                Voxels::cell_center_to_world(c)
            } else {
                Voxels::cell_corner_to_world(c)
            };
            return one(vec3_value(lua, Vec3::from(p))?);
        }
        "WorldToCell" => {
            let p = vec3_arg(args, 1, &format!("Terrain:{name}"))?;
            let c = Voxels::world_to_cell(p.to_array());
            return one(vec3_value(lua, Vec3::new(c[0] as f32, c[1] as f32, c[2] as f32))?);
        }
        _ => {}
    }
    // The voxels being edited: this frame's pending copy, else the saved grid.
    // `pending`: the copy holds unflushed edits. Read-only calls and failed
    // calls restore `terrain_edit` only when `pending` is true, so reads never
    // dirty SmoothGrid and errors never drop earlier edits from the same step.
    // A read-only call with no pending edit reads the grid the world queries
    // keep decoded (`terrain_state`: once per SmoothGrid change) instead of
    // decoding the whole grid per call: a game's scripts call ReadVoxels
    // every frame, and a decode of a big map's terrain took ~2 ms.
    let read_only = matches!(
        name,
        "ReadVoxels" | "ReadVoxelChannels" | "CopyRegion" | "WorldToCellPreferSolid" | "WorldToCellPreferEmpty"
    );
    let (mut voxels, pending) = {
        let mut w = world(lua)?;
        match w.terrain_edit.take() {
            Some((r, v)) if r == this => (Grid::Own(v), true),
            other => {
                w.terrain_edit = other;
                if read_only {
                    drop(w);
                    query_parts(lua)?;
                    let shared = terrain_state(lua)?.map(|(_, v, _)| v);
                    (shared.map_or_else(|| Grid::Own(Voxels::empty()), Grid::Shared), false)
                } else {
                    match Voxels::from_dom(&w.d().dom) {
                        Some(Ok(v)) => (Grid::Own(v), false),
                        _ => (Grid::Own(Voxels::empty()), false),
                    }
                }
            }
        }
    };
    let corners = |xf: &Xform, h: Vec3| {
        let e = xf.rot.x_axis.abs() * h.x + xf.rot.y_axis.abs() * h.y + xf.rot.z_axis.abs() * h.z;
        ((xf.pos - e).to_array(), (xf.pos + e).to_array())
    };
    let cframe = |i: usize| {
        opt_ud::<LCFrame>(&arg(args, i))
            .map(|c| c.0)
            .ok_or_else(|| rt_err(&format!("Terrain:{name}: CFrame expected")))
    };
    let region = |i: usize| {
        opt_ud::<crate::ltypes::LRegion3>(&arg(args, i))
            .ok_or_else(|| rt_err(&format!("Terrain:{name}: Region3 expected")))
    };
    let res = (|| -> mlua::Result<(bool, MultiValue)> {
        match name {
            "WorldToCellPreferSolid" | "WorldToCellPreferEmpty" => {
                let p = vec3_arg(args, 1, &format!("Terrain:{name}"))?;
                let c = if name == "WorldToCellPreferSolid" {
                    voxels.world_to_cell_prefer_solid(p.to_array())
                } else {
                    voxels.world_to_cell_prefer_empty(p.to_array())
                };
                return Ok((false, one(vec3_value(lua, Vec3::new(c[0] as f32, c[1] as f32, c[2] as f32))?)?));
            }
            "FillBlock" | "FillWedge" => {
                let xf = cframe(1)?;
                let size = vec3_arg(args, 2, name)?;
                let mat = terrain_material(args, 3, name)?;
                let h = size.abs() * 0.5;
                if !h.is_finite() || h.x <= 0.0 || h.y <= 0.0 || h.z <= 0.0 {
                    return Ok((false, MultiValue::new()));
                }
                let (lo, hi) = corners(&xf, h);
                let wedge = name == "FillWedge";
                voxels.fill(lo, hi, mat, |c| {
                    let p = xf.rot.transpose() * (Vec3::from(c) - xf.pos);
                    let d = box_distance(p, h);
                    if wedge {
                        // Matches WedgePart: high face at +Z, low edge at -Z, slope normal facing -Z/+Y.
                        let n = Vec3::new(0.0, h.z, -h.y).normalize_or_zero();
                        d.max(n.dot(p))
                    } else {
                        d
                    }
                });
            }
            "FillBall" => {
                let c0 = vec3_arg(args, 1, name)?;
                let r = num_arg(args, 2)
                    .ok_or_else(|| rt_err("Terrain:FillBall: radius number expected"))?;
                let mat = terrain_material(args, 3, name)?;
                if !r.is_finite() || r <= 0.0 {
                    return Ok((false, MultiValue::new()));
                }
                voxels.fill((c0 - r).to_array(), (c0 + r).to_array(), mat, |c| {
                    (Vec3::from(c) - c0).length() - r
                });
            }
            "FillCylinder" => {
                let xf = cframe(1)?;
                let height = num_arg(args, 2)
                    .ok_or_else(|| rt_err("Terrain:FillCylinder: height number expected"))?;
                let r = num_arg(args, 3)
                    .ok_or_else(|| rt_err("Terrain:FillCylinder: radius number expected"))?;
                let mat = terrain_material(args, 4, name)?;
                if !height.is_finite() || !r.is_finite() || height <= 0.0 || r <= 0.0 {
                    return Ok((false, MultiValue::new()));
                }
                // Cylinder axis is local Y.
                let half_h = height * 0.5;
                let (lo, hi) = corners(&xf, Vec3::new(r, half_h, r));
                voxels.fill(lo, hi, mat, |c| {
                    let p = xf.rot.transpose() * (Vec3::from(c) - xf.pos);
                    let q = glam::Vec2::new(glam::Vec2::new(p.x, p.z).length() - r, p.y.abs() - half_h);
                    q.max(glam::Vec2::ZERO).length() + q.max_element().min(0.0)
                });
            }
            "FillRegion" => {
                let rg = region(1)?;
                require_resolution_4(args, 2, name)?;
                let mat = terrain_material(args, 3, name)?;
                let (a, b) = region_cell_bounds(&rg);
                voxels.fill_box(a.to_array(), b.to_array(), mat);
            }
            "ReplaceMaterial" => {
                let rg = region(1)?;
                require_resolution_4(args, 2, name)?;
                let from = terrain_material(args, 3, name)?;
                let to = terrain_material(args, 4, name)?;
                let (a, b) = region_cell_bounds(&rg);
                voxels.replace(a.to_array(), b.to_array(), from, to);
            }
            "Clear" => voxels.clear(),
            // CopyRegion(Region3int16 of cells, Max inclusive) → a TerrainRegion
            // storing inclusive ExtentsMin / ExtentsMax and world-cell SmoothGrid.
            "CopyRegion" => {
                let rg = opt_ud::<crate::ltypes::LRegion3int16>(&arg(args, 1))
                    .ok_or_else(|| rt_err("Terrain:CopyRegion: Region3int16 expected"))?;
                let (lo, hi) = (rg.min.0.map(i32::from), rg.max.0.map(i32::from));
                let size = [0, 1, 2].map(|k| (hi[k] - lo[k] + 1).max(0));
                let region = rustudio_core::terrain_region::Region::copy(&voxels, lo, size);
                let r = create_any(lua, "TerrainRegion")?;
                let v3 = |c: [i32; 3]| {
                    Variant::Vector3int16(rbx_dom_weak::types::Vector3int16::new(
                        c[0].clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                        c[1].clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                        c[2].clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                    ))
                };
                if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
                    if size.iter().all(|&s| s > 0) {
                        i.properties.insert(ustr("ExtentsMin"), v3(lo));
                        i.properties.insert(ustr("ExtentsMax"), v3([0, 1, 2].map(|k| lo[k] + size[k] - 1)));
                    }
                    i.properties.insert(ustr("SmoothGrid"), Variant::BinaryString(region.to_smooth_grid(lo).into()));
                }
                return Ok((false, one(inst_value(lua, r)?)?));
            }
            "PasteRegion" => {
                let src = opt_inst(&arg(args, 1))
                    .filter(|r| inst_meta(lua, *r).is_ok_and(|m| m.0 == "TerrainRegion"))
                    .ok_or_else(|| rt_err("Terrain:PasteRegion: region has to be a TerrainRegion"))?;
                let corner = opt_ud::<crate::ltypes::LVector3int16>(&arg(args, 2))
                    .ok_or_else(|| rt_err("Terrain:PasteRegion: Vector3int16 expected"))?
                    .0
                    .map(i32::from);
                let paste_empty = matches!(arg(args, 3), Value::Boolean(true));
                let region = {
                    let w = world(lua)?;
                    let d = w.d();
                    let has_extents = d
                        .dom
                        .get_by_ref(src)
                        .is_some_and(|i| i.properties.contains_key(&ustr("ExtentsMax")));
                    if !has_extents {
                        Ok(rustudio_core::terrain_region::Region::empty([0; 3]))
                    } else {
                        let ext = |k: &str| match d.prop(src, k) {
                            Some(Variant::Vector3int16(v)) => [v.x as i32, v.y as i32, v.z as i32],
                            _ => [0; 3],
                        };
                        let (min, max) = (ext("ExtentsMin"), ext("ExtentsMax"));
                        let grid = match d.prop(src, "SmoothGrid") {
                            Some(Variant::BinaryString(b)) => AsRef::<[u8]>::as_ref(&b).to_vec(),
                            Some(Variant::SharedString(s)) => s.data().to_vec(),
                            _ => Vec::new(),
                        };
                        rustudio_core::terrain_region::Region::from_smooth_grid(&grid, min, max)
                    }
                };
                match region {
                    Ok(region) => region.paste(&mut voxels, corner, paste_empty),
                    Err(e) => return Err(rt_err(format!("Terrain:PasteRegion: {e}"))),
                }
            }
            // ReadVoxelChannels(region, 4, {names}) → {Name = [x][y][z], Size}
            // and WriteVoxelChannels(region, 4, {Name = [x][y][z]}): SolidMaterial,
            // SolidOccupancy, LiquidMaterial, LiquidOccupancy, SolidMaterialIndex.
            "ReadVoxelChannels" | "WriteVoxelChannels" => {
                let rg = region(1)?;
                require_resolution_4(args, 2, name)?;
                let (a, b) = region_cell_bounds(&rg);
                let n = (b - a).max(glam::IVec3::ZERO);
                const CHANNELS: [&str; 5] = [
                    "SolidMaterial",
                    "SolidOccupancy",
                    "LiquidMaterial",
                    "LiquidOccupancy",
                    "SolidMaterialIndex",
                ];
                // (solid material, solid occupancy, liquid occupancy) of a cell.
                let read = |v: glam::IVec3| -> (u8, f32, f32) {
                    let (m, o) = voxels.get(v.x, v.y, v.z);
                    if m == terrain::WATER {
                        // LiquidOccupancy reads (byte + 1) / 255 where ReadVoxels
                        // reads (byte + 1) / 256.
                        (0, 0.0, (o * 256.0 / 255.0).min(1.0))
                    } else {
                        (m, o, voxels.water(v.x, v.y, v.z))
                    }
                };
                if name == "ReadVoxelChannels" {
                    let Value::Table(t) = arg(args, 3) else {
                        return Err(rt_err("Terrain:ReadVoxelChannels: channel names expected"));
                    };
                    let mut wanted = Vec::new();
                    for item in t.sequence_values::<Value>() {
                        let Value::String(s) = item? else {
                            return Err(rt_err("Terrain:ReadVoxelChannels: channel name string expected"));
                        };
                        let name_str = s.to_str()?.to_string();
                        if !CHANNELS.contains(&name_str.as_str()) {
                            return Err(rt_err(format!(
                                "Terrain:ReadVoxelChannels: invalid channel \"{name_str}\""
                            )));
                        }
                        if !wanted.contains(&name_str) {
                            wanted.push(name_str);
                        }
                    }
                    let out = lua.create_table()?;
                    for ch in &wanted {
                        let tbl = lua.create_table()?;
                        for x in 0..n.x {
                            let tx = lua.create_table()?;
                            for y in 0..n.y {
                                let ty = lua.create_table()?;
                                for z in 0..n.z {
                                    let (m, so, lo) = read(a + glam::IVec3::new(x, y, z));
                                    let item = match ch.as_str() {
                                        "SolidMaterial" => LEnumItem::from_name("Material", terrain::material_name(m))
                                            .map(|e| crate::ltypes::enum_value(lua, e))
                                            .transpose()?
                                            .unwrap_or(Value::Nil),
                                        "SolidMaterialIndex" => crate::lua_int(m as i64),
                                        "SolidOccupancy" => Value::Number(so as f64),
                                        "LiquidMaterial" => {
                                            let lm = if lo > 0.0 { "Water" } else { "Air" };
                                            LEnumItem::from_name("Material", lm)
                                                .map(|e| crate::ltypes::enum_value(lua, e))
                                                .transpose()?
                                                .unwrap_or(Value::Nil)
                                        }
                                        _ => Value::Number(lo as f64),
                                    };
                                    ty.raw_set(z + 1, item)?;
                                }
                                tx.raw_set(y + 1, ty)?;
                            }
                            tbl.raw_set(x + 1, tx)?;
                        }
                        out.raw_set(ch.as_str(), tbl)?;
                    }
                    out.raw_set("Size", vec3_value(lua, n.as_vec3())?)?;
                    return Ok((false, one(Value::Table(out))?));
                }
                let Value::Table(chans) = arg(args, 3) else {
                    return Err(rt_err("Terrain:WriteVoxelChannels: channel table expected"));
                };
                if let Ok(v) = chans.get::<Value>("Size") {
                    if let Some(sz) = opt_ud::<LVector3>(&v) {
                        let got = sz.0.round().as_ivec3();
                        if got != n {
                            return Err(rt_err(format!(
                                "Terrain:WriteVoxelChannels: channels.Size ({}, {}, {}) does not match region size ({}, {}, {})",
                                got.x, got.y, got.z, n.x, n.y, n.z
                            )));
                        }
                    }
                }
                let mut given: Vec<(usize, Table)> = Vec::new();
                for (i, c) in CHANNELS.iter().enumerate() {
                    let v: Value = chans.get(*c)?;
                    match v {
                        Value::Nil => {}
                        Value::Table(t) => given.push((i, t)),
                        _ => {
                            return Err(rt_err(format!(
                                "Terrain:WriteVoxelChannels: channel \"{c}\" must be a 3D table"
                            )));
                        }
                    }
                }
                let mut out = Vec::new();
                for x in 0..n.x {
                    for y in 0..n.y {
                        for z in 0..n.z {
                            let v = a + glam::IVec3::new(x, y, z);
                            let (mut m, mut so, mut lq) = read(v);
                            let mut liquid_cleared = false;
                            for (i, t) in &given {
                                let ch_name = CHANNELS[*i];
                                let tx = t
                                    .get::<Option<Table>>(x + 1)?
                                    .ok_or_else(|| rt_err(format!("Terrain:WriteVoxelChannels: {ch_name}[{}] table expected", x + 1)))?;
                                let ty = tx
                                    .get::<Option<Table>>(y + 1)?
                                    .ok_or_else(|| rt_err(format!("Terrain:WriteVoxelChannels: {ch_name}[{}][{}] table expected", x + 1, y + 1)))?;
                                let cell: Value = ty.get(z + 1)?;
                                match i {
                                    0 => {
                                        let e = opt_ud::<LEnumItem>(&cell)
                                            .filter(|e| e.enum_type == "Material")
                                            .ok_or_else(|| rt_err("Terrain:WriteVoxelChannels: Enum.Material expected for SolidMaterial"))?;
                                        m = terrain::material_index(&e.name)
                                            .ok_or_else(|| rt_err(format!("Terrain:WriteVoxelChannels: Enum.Material.{} is not a terrain material", e.name)))?;
                                        if m == terrain::WATER {
                                            m = 0;
                                        }
                                    }
                                    1 => {
                                        let o = num(&cell).unwrap_or(0.0);
                                        so = if o.is_finite() { o.clamp(0.0, 1.0) as f32 } else { 0.0 };
                                    }
                                    2 => {
                                        let e = opt_ud::<LEnumItem>(&cell)
                                            .filter(|e| e.enum_type == "Material")
                                            .ok_or_else(|| rt_err("Terrain:WriteVoxelChannels: Enum.Material expected for LiquidMaterial"))?;
                                        match e.name.as_str() {
                                            "Air" => liquid_cleared = true,
                                            "Water" => {}
                                            other => {
                                                return Err(rt_err(format!(
                                                    "Terrain:WriteVoxelChannels: Enum.Material.{other} is not a valid LiquidMaterial (expected Water or Air)"
                                                )));
                                            }
                                        }
                                    }
                                    3 => {
                                        let o = num(&cell).unwrap_or(0.0);
                                        lq = if o.is_finite() { o.clamp(0.0, 1.0) as f32 } else { 0.0 };
                                    }
                                    _ => {
                                        let idx = num(&cell)
                                            .ok_or_else(|| rt_err("Terrain:WriteVoxelChannels: number expected for SolidMaterialIndex"))? as i32;
                                        m = if (0..23).contains(&idx) && idx as u8 != terrain::WATER {
                                            idx as u8
                                        } else {
                                            0
                                        };
                                    }
                                }
                            }
                            if liquid_cleared {
                                lq = 0.0;
                            }
                            let solid = terrain::occupancy_to_byte(so).filter(|_| m != 0);
                            let water = (lq > 0.0).then(|| ((lq * 256.0).round() as u16).clamp(1, 256));
                            let cell = match (solid, water) {
                                (Some(b), w) => (m, b, if b == 255 { 0 } else { w.unwrap_or(0) }),
                                (None, Some(_)) => match terrain::occupancy_to_byte(lq) {
                                    Some(b) => (terrain::WATER, b, 0),
                                    None => (0, 0, 0),
                                },
                                (None, None) => (0, 0, 0),
                            };
                            out.push((v.to_array(), cell));
                        }
                    }
                }
                voxels.set_raw_many(out);
            }
            // WriteVoxels(region, 4, materials[x][y][z], occupancies[x][y][z]) and
            // ReadVoxels(region, 4) → (materials, occupancies), each with a Size:
            // the voxels whose cells lie in the (4-stud aligned) region.
            "WriteVoxels" | "ReadVoxels" => {
                let rg = region(1)?;
                require_resolution_4(args, 2, name)?;
                let (a, b) = region_cell_bounds(&rg);
                let n = (b - a).max(glam::IVec3::ZERO);
                if name == "ReadVoxels" {
                    let mats = lua.create_table()?;
                    let occs = lua.create_table()?;
                    for x in 0..n.x {
                        let (mx, ox) = (lua.create_table()?, lua.create_table()?);
                        for y in 0..n.y {
                            let (my, oy) = (lua.create_table()?, lua.create_table()?);
                            for z in 0..n.z {
                                let v = a + glam::IVec3::new(x, y, z);
                                let (m, o) = voxels.get(v.x, v.y, v.z);
                                let w = voxels.water(v.x, v.y, v.z);
                                let (m, o) = if m == 0 && w > 0.0 { (terrain::WATER, w) } else { (m, o) };
                                let item = LEnumItem::from_name("Material", terrain::material_name(m))
                                    .map(|e| crate::ltypes::enum_value(lua, e))
                                    .transpose()?
                                    .unwrap_or(Value::Nil);
                                my.raw_set(z + 1, item)?;
                                oy.raw_set(z + 1, o as f64)?;
                            }
                            mx.raw_set(y + 1, my)?;
                            ox.raw_set(y + 1, oy)?;
                        }
                        mats.raw_set(x + 1, mx)?;
                        occs.raw_set(x + 1, ox)?;
                    }
                    let size = LVector3(n.as_vec3()).into_value();
                    mats.raw_set("Size", size.clone())?;
                    occs.raw_set("Size", size)?;
                    return Ok((false, MultiValue::from_iter([Value::Table(mats), Value::Table(occs)])));
                }
                let (Value::Table(mats), Value::Table(occs)) = (arg(args, 3), arg(args, 4)) else {
                    return Err(rt_err("Terrain:WriteVoxels: material and occupancy arrays expected"));
                };
                for (tbl, label) in [(&mats, "materials"), (&occs, "occupancies")] {
                    if let Ok(v) = tbl.get::<Value>("Size") {
                        if let Some(sz) = opt_ud::<LVector3>(&v) {
                            let got = sz.0.round().as_ivec3();
                            if got != n {
                                return Err(rt_err(format!(
                                    "Terrain:WriteVoxels: {label}.Size ({}, {}, {}) does not match region size ({}, {}, {})",
                                    got.x, got.y, got.z, n.x, n.y, n.z
                                )));
                            }
                        }
                    }
                }
                let mut out = Vec::new();
                for x in 0..n.x {
                    let mx = mats
                        .get::<Option<Table>>(x + 1)?
                        .ok_or_else(|| rt_err(format!("Terrain:WriteVoxels: materials[{}] table expected", x + 1)))?;
                    let ox = occs
                        .get::<Option<Table>>(x + 1)?
                        .ok_or_else(|| rt_err(format!("Terrain:WriteVoxels: occupancies[{}] table expected", x + 1)))?;
                    for y in 0..n.y {
                        let my = mx
                            .get::<Option<Table>>(y + 1)?
                            .ok_or_else(|| rt_err(format!("Terrain:WriteVoxels: materials[{}][{}] table expected", x + 1, y + 1)))?;
                        let oy = ox
                            .get::<Option<Table>>(y + 1)?
                            .ok_or_else(|| rt_err(format!("Terrain:WriteVoxels: occupancies[{}][{}] table expected", x + 1, y + 1)))?;
                        for z in 0..n.z {
                            let e = opt_ud::<LEnumItem>(&my.get::<Value>(z + 1)?)
                                .filter(|e| e.enum_type == "Material")
                                .ok_or_else(|| rt_err("Terrain:WriteVoxels: Enum.Material expected"))?;
                            let m = terrain::material_index(&e.name)
                                .ok_or_else(|| rt_err(format!("Terrain:WriteVoxels: Enum.Material.{} is not a terrain material", e.name)))?;
                            let o: f64 = oy.get::<Option<f64>>(z + 1)?.unwrap_or(0.0);
                            let o = if o.is_finite() { o.clamp(0.0, 1.0) } else { 0.0 };
                            // WriteVoxels truncates to byte floor(share * 255), which is
                            // the exact inverse of ReadVoxels' (byte + 1) / 256 over 1..=255.
                            let byte = (o * 255.0).floor() as i32;
                            let cell = if m == 0 || byte <= 0 {
                                (0u8, 0u8, 0u16)
                            } else {
                                (m, byte.min(255) as u8, 0u16)
                            };
                            let v = a + glam::IVec3::new(x, y, z);
                            out.push((v.to_array(), cell));
                        }
                    }
                }
                voxels.set_raw_many(out);
            }
            _ => return Ok((false, MultiValue::new())),
        }
        Ok((true, MultiValue::new()))
    })();
    match res {
        Ok((mutated, val)) => {
            if mutated || pending {
                if let Grid::Own(v) = voxels {
                    world(lua)?.terrain_edit = Some((this, v));
                }
            }
            Ok(val)
        }
        Err(e) => {
            if let (true, Grid::Own(v)) = (pending, voxels) {
                world(lua)?.terrain_edit = Some((this, v));
            }
            Err(e)
        }
    }
}

/// The grid a Terrain call works on: its own copy (an edit, or the pending
/// edits of this step), or the decoded grid the world queries share, which
/// only the read-only calls get.
enum Grid {
    Own(GridVoxels),
    Shared(std::sync::Arc<GridVoxels>),
}

use rustudio_core::terrain::Voxels as GridVoxels;

impl std::ops::Deref for Grid {
    type Target = GridVoxels;
    fn deref(&self) -> &GridVoxels {
        match self {
            Grid::Own(v) => v,
            Grid::Shared(v) => v,
        }
    }
}

impl std::ops::DerefMut for Grid {
    fn deref_mut(&mut self) -> &mut GridVoxels {
        match self {
            Grid::Own(v) => v,
            // (`terrain_call` hands the shared grid to read-only calls only.)
            Grid::Shared(_) => unreachable!("a Terrain edit on the shared read-only grid"),
        }
    }
}

/// Writes scripts' terrain edits back to Terrain.SmoothGrid (and
/// replicates it), so the drawn terrain and the physics follow.
pub fn flush_terrain(lua: &Lua) {
    let Some(mut w) = lua.app_data_mut::<World>() else {
        return;
    };
    let Some((r, v)) = w.terrain_edit.take() else {
        return;
    };
    if w.d().dom.get_by_ref(r).is_none() {
        return;
    }
    let blob = v.encode();
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        i.properties
            .insert(ustr("SmoothGrid"), Variant::BinaryString(blob.into()));
    }
    w.dm().mark_prop(r, ustr("SmoothGrid"));
    w.record(RepOp::Prop(r, "SmoothGrid".into()));
}

fn vec3_arg(args: &MultiValue, i: usize, what: &str) -> mlua::Result<Vec3> {
    opt_ud::<LVector3>(&arg(args, i))
        .map(|v| v.0)
        .ok_or_else(|| rt_err(format!("{what}: Vector3 expected")))
}

pub(crate) fn roblox_cast_type(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Boolean(_) => "bool".into(),
        Value::Integer(_) | Value::Number(_) => "double".into(),
        Value::String(_) => "string".into(),
        Value::Function(_) => "Function".into(),
        Value::Thread(_) => "thread".into(),
        Value::Vector(_) => "Vector3".into(),
        Value::Buffer(_) => "Buffer".into(),
        Value::Table(t) => {
            if t.raw_len() > 0 || t.is_empty() {
                "Array".into()
            } else {
                "Dictionary".into()
            }
        }
        Value::UserData(u) => {
            if crate::ltypes::cframe_of(u).is_some() {
                "CoordinateFrame".into()
            } else if let Ok(item) = u.borrow::<LEnumItem>() {
                item.enum_type.clone()
            } else if u.is::<crate::ltypes::LSignal>() {
                "EventInstance".into()
            } else if opt_inst(v).is_some() {
                "Instance".into()
            } else {
                crate::ltypes::userdata_type_name(u)
            }
        }
        other => other.type_name().into(),
    }
}

fn cast_vec3(v: &Value, idx: usize) -> mlua::Result<Vec3> {
    if matches!(v, Value::Nil) {
        return Err(rt_err(format!("Argument {idx} missing or nil")));
    }
    opt_ud::<LVector3>(v)
        .map(|x| x.0)
        .ok_or_else(|| rt_err(format!("Unable to cast {} to Vector3", roblox_cast_type(v))))
}

fn cast_cframe(v: &Value, idx: usize) -> mlua::Result<Xform> {
    if matches!(v, Value::Nil) {
        return Err(rt_err(format!("Argument {idx} missing or nil")));
    }
    opt_ud::<LCFrame>(v)
        .map(|x| x.0)
        .ok_or_else(|| rt_err(format!("Unable to cast {} to CoordinateFrame", roblox_cast_type(v))))
}

fn cast_f32_arg(v: &Value, idx: usize) -> mlua::Result<f32> {
    match v {
        Value::Nil => Err(rt_err(format!("Argument {idx} missing or nil"))),
        Value::Number(n) => Ok(*n as f32),
        Value::Integer(n) => Ok(*n as f32),
        Value::Boolean(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s
            .to_str()
            .ok()
            .and_then(|t| t.trim().parse::<f64>().ok())
            .map(|n| n as f32)
            .ok_or_else(|| rt_err("Unable to cast string to float")),
        other => Err(rt_err(format!("Unable to cast {} to float", roblox_cast_type(other)))),
    }
}

fn cast_opt_bool(v: &Value) -> mlua::Result<bool> {
    match v {
        Value::Nil => Ok(false),
        Value::Boolean(b) => Ok(*b),
        Value::Number(n) => Ok(*n != 0.0),
        Value::Integer(n) => Ok(*n != 0),
        Value::String(s) => match s.to_str().ok().as_deref() {
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            _ => Err(rt_err("Unable to cast string to bool")),
        },
        other => Err(rt_err(format!("Unable to cast {} to bool", roblox_cast_type(other)))),
    }
}

fn is_params_proxy(lua: &Lua, v: &Value, expected: &str) -> bool {
    if !matches!(v, Value::UserData(_)) {
        return false;
    }
    let Ok(all) = lua.named_registry_value::<Table>("rs_params_data") else {
        return false;
    };
    let Ok(map) = all.raw_get::<Table>(expected) else {
        return false;
    };
    map.raw_get::<Value>(v.clone())
        .is_ok_and(|entry| !matches!(entry, Value::Nil))
}

/// The field table behind a RaycastParams / OverlapParams that
/// library.luau made (what its __index reads).
fn params_fields(lua: &Lua, v: &Value) -> Option<Table> {
    let all = lua.named_registry_value::<Table>("rs_params_data").ok()?;
    ["RaycastParams", "OverlapParams"]
        .into_iter()
        .find_map(|k| all.raw_get::<Table>(k).ok()?.raw_get::<Option<Table>>(v.clone()).ok().flatten())
}

fn cast_opt_raycast_params(lua: &Lua, v: &Value) -> mlua::Result<Option<Value>> {
    match v {
        Value::Nil => Ok(None),
        _ if opt_ud::<crate::ltypes::LRaycastParams>(v).is_some() || is_params_proxy(lua, v, "RaycastParams") => Ok(Some(v.clone())),
        other => Err(rt_err(format!(
            "Unable to cast {} to RaycastParams",
            roblox_cast_type(other)
        ))),
    }
}

fn cast_opt_overlap_params(lua: &Lua, v: &Value) -> mlua::Result<Option<Value>> {
    match v {
        Value::Nil => Ok(None),
        _ if opt_ud::<crate::ltypes::LOverlapParams>(v).is_some() || is_params_proxy(lua, v, "OverlapParams") => Ok(Some(v.clone())),
        other => Err(rt_err(format!(
            "Unable to cast {} to OverlapParams",
            roblox_cast_type(other)
        ))),
    }
}

fn cast_ray_arg(v: &Value, idx: usize) -> mlua::Result<(Vec3, Vec3)> {
    if matches!(v, Value::Nil) {
        return Err(rt_err(format!("Argument {idx} missing or nil")));
    }
    if let Some(r) = opt_ud::<crate::ltypes::LRay>(v) {
        return Ok((r.origin, r.direction));
    }
    Err(rt_err(format!("Unable to cast {} to Ray", roblox_cast_type(v))))
}

fn cast_instance_list(v: &Value, arg_present: bool) -> mlua::Result<Vec<Ref>> {
    if !arg_present {
        return Err(rt_err("Argument 2 missing or nil"));
    }
    let Value::Table(t) = v else {
        return Err(rt_err(format!(
            "Expected table argument, got {}",
            crate::cmeta::type_name(v)
        )));
    };
    let mut out = Vec::new();
    for pair in t.pairs::<Value, Value>() {
        let (k, item) = pair?;
        let is_arr_idx = matches!(k, Value::Integer(i) if i >= 1)
            || matches!(k, Value::Number(n) if n >= 1.0 && n.fract() == 0.0);
        if !is_arr_idx {
            continue;
        }
        if matches!(item, Value::Nil) {
            continue;
        }
        let Some(r) = opt_inst(&item) else {
            return Err(rt_err("Unable to cast value to Object"));
        };
        out.push(r);
    }
    Ok(out)
}

fn xform_is_finite(xf: &Xform) -> bool {
    xf.pos.is_finite()
        && xf.rot.x_axis.is_finite()
        && xf.rot.y_axis.is_finite()
        && xf.rot.z_axis.is_finite()
}

fn ud_field<T: Clone + 'static>(v: &Value, key: &str) -> Option<T> {
    match v {
        Value::UserData(ud) => ud.get::<Value>(key).ok().and_then(|x| opt_ud::<T>(&x)),
        Value::Table(t) => t.get::<Value>(key).ok().and_then(|x| opt_ud::<T>(&x)),
        _ => None,
    }
}

fn ud_value(v: &Value, key: &str) -> Value {
    match v {
        Value::UserData(ud) => ud.get::<Value>(key).unwrap_or(Value::Nil),
        Value::Table(t) => t.get::<Value>(key).unwrap_or(Value::Nil),
        _ => Value::Nil,
    }
}

fn refs_in(v: &Value) -> Vec<Ref> {
    match v {
        Value::Table(t) => t
            .sequence_values::<Value>()
            .flatten()
            .filter_map(|x| opt_inst(&x))
            .collect(),
        other => opt_inst(other).into_iter().collect(),
    }
}

fn vec3_value(lua: &Lua, v: Vec3) -> mlua::Result<Value> {
    Ok(LVector3(v).into_value())
}

fn cframe_value(lua: &Lua, xf: Xform) -> mlua::Result<Value> {
    Ok(LCFrame(xf).into_lua(lua)?)
}

// ------------------------------------------------------------- world queries

/// A Workspace part for queries: (ref, CFrame, size, CanCollide, CanQuery).
#[derive(Clone, Copy)]
struct QPart {
    r: Ref,
    xf: Xform,
    size: Vec3,
    /// Offset of the part's bounding box centre from `xf.pos` in part-local
    /// space (non-zero for off-centre `PartOperation`s with `PhysicalConfigData`
    /// where `xf` stays at `CFrame` for `physics_mesh` evaluation).
    box_offset: Vec3,
    collide: bool,
    query: bool,
    touch: bool,
    anchored: bool,
    /// A MeshPart whose CollisionFidelity isn't Box: rays test its mesh.
    mesh: bool,
    /// query_shapes::BOX / BALL / CYLINDER / WEDGE / CORNER_WEDGE: rays,
    /// sweeps and GetPartsInPart test the true shape.
    shape: u8,
    /// Studio's stored collision pieces (physics_mesh registry id, 0 none):
    /// rays and sweeps test these instead of the mesh or the box.
    cvx: u32,
    /// InitialSize, the space the pieces are stored in.
    initial: Vec3,
}

impl QPart {
    #[inline]
    fn box_xf(&self) -> Xform {
        if self.box_offset == Vec3::ZERO {
            self.xf
        } else {
            Xform { pos: self.xf.pos + self.xf.rot * self.box_offset, rot: self.xf.rot }
        }
    }
}

fn cvx_box_offset(cvx: u32, initial: Vec3, size: Vec3) -> Vec3 {
    let Some(pieces) = rustudio_physics::physics_mesh::pieces(cvx) else {
        return Vec3::ZERO;
    };
    let Some((lo, hi)) = pieces.bounds() else {
        return Vec3::ZERO;
    };
    let scale = rustudio_physics::physics_mesh::scale(initial, size);
    let offset = (lo + hi) * 0.5 * scale;
    if offset.length_squared() < 1e-10 || !offset.is_finite() {
        Vec3::ZERO
    } else {
        offset
    }
}

/// CollectionService's tag → instances, kept up to date from the change
/// journal: a Tree mark re-reads only that subtree, a Tags change only that
/// instance (round 27 rebuilt the whole index on any Tree mark, so with
/// enemies and effects spawning every frame each GetTagged walked the whole
/// 65k-instance DataModel: ~2.5 ms a call on a live place).
#[derive(Default)]
struct TagCache {
    doc_id: u64,
    cursor: Option<u64>,
    valid: bool,
    /// tag → (instances in tag-add order, membership). Removals only drop
    /// from the set; the order list is compacted when read.
    by_tag: HashMap<String, (Vec<Ref>, rustc_hash::FxHashSet<Ref>, bool)>,
    /// instance → its tags as indexed.
    of: rustc_hash::FxHashMap<Ref, Vec<String>>,
}

fn tags_in(v: Option<&Variant>) -> Vec<String> {
    match v {
        Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
        Some(Variant::BinaryString(b)) => Tags::decode(b.as_ref())
            .map(|t| t.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

impl TagCache {
    fn set(&mut self, r: Ref, tags: Vec<String>) {
        let old = self.of.remove(&r).unwrap_or_default();
        if old == tags {
            if !tags.is_empty() {
                self.of.insert(r, tags);
            }
            return;
        }
        for t in &old {
            if !tags.contains(t) {
                if let Some(e) = self.by_tag.get_mut(t) {
                    if e.1.remove(&r) {
                        e.2 = true;
                    }
                }
            }
        }
        for t in &tags {
            let e = self.by_tag.entry(t.clone()).or_default();
            if e.1.insert(r) {
                e.0.push(r);
            }
        }
        if !tags.is_empty() {
            self.of.insert(r, tags);
        }
    }
}

fn ensure_tag_cache(lua: &Lua) {
    if lua.app_data_ref::<TagCache>().is_none() {
        lua.set_app_data(TagCache::default());
    }
}

fn sync_tag_cache<'a>(
    lua: &'a Lua,
    w: &mut World,
    skip_core_modules: bool,
) -> mlua::Result<mlua::AppDataRefMut<'a, TagCache>> {
    let mut c = lua
        .app_data_mut::<TagCache>()
        .ok_or_else(|| rt_err("tag cache missing"))?;
    let key = ustr("Tags");
    let root = w.d().dom.root_ref();
    let in_dm = |d: &Document, x: Ref| x == root || d.is_ancestor(root, x);
    let need_all = c.doc_id != w.d().id || !c.valid;
    let mut tree_marks: Vec<Ref> = Vec::new();
    let mut prop_marks: Vec<Ref> = Vec::new();
    let mut visit = |mk: &doc::Mark| match *mk {
        doc::Mark::Tree(r) => tree_marks.push(r),
        doc::Mark::Prop(r, n) if n == key => prop_marks.push(r),
        _ => {}
    };
    let incremental = if w.actor_owner.is_some() {
        match w.vm_marks(doc::Reader::Tags, &mut c.cursor) {
            doc::Marks::Some(m) if !need_all => { m.iter().for_each(visit); true }
            _ => false,
        }
    } else if need_all {
        w.dm().discard_marks_for(doc::Reader::Tags);
        false
    } else {
        w.dm().visit_marks_for(doc::Reader::Tags, &mut visit)
    };
    let d = w.d();
    if !incremental {
        c.by_tag.clear();
        c.of.clear();
        let skip_cp = skip_core_modules
            .then(|| d.find_child(root, "CorePackages"))
            .flatten();
        let skip_mods = skip_core_modules
            .then(|| {
                let cg = d.find_child(root, "CoreGui")?;
                let rg = d.find_child(cg, "RobloxGui")?;
                d.find_child(rg, "Modules")
            })
            .flatten();
        let mut stack = vec![root];
        while let Some(r) = stack.pop() {
            if Some(r) == skip_cp || Some(r) == skip_mods {
                continue;
            }
            let Some(i) = d.dom.get_by_ref(r) else { continue };
            let t = tags_in(i.properties.get(&key));
            if !t.is_empty() {
                c.set(r, t);
            }
            stack.extend_from_slice(i.children());
        }
        c.doc_id = d.id;
        c.valid = true;
    } else {
        for r in tree_marks {
            let inside = in_dm(d, r);
            for x in d.subtree(r) {
                if inside {
                    let t = d
                        .dom
                        .get_by_ref(x)
                        .map(|i| tags_in(i.properties.get(&key)))
                        .unwrap_or_default();
                    if !t.is_empty() || c.of.contains_key(&x) {
                        c.set(x, t);
                    }
                } else if c.of.contains_key(&x) {
                    c.set(x, Vec::new());
                }
            }
        }
        for r in prop_marks {
            if in_dm(d, r) {
                let t = d
                    .dom
                    .get_by_ref(r)
                    .map(|i| tags_in(i.properties.get(&key)))
                    .unwrap_or_default();
                c.set(r, t);
            } else if c.of.contains_key(&r) {
                c.set(r, Vec::new());
            }
        }
    }
    Ok(c)
}

pub(crate) fn tagged(lua: &Lua, tag: &str) -> mlua::Result<Vec<Ref>> {
    ensure_tag_cache(lua);
    let mut w = world(lua)?;
    let skip_core = !w.core_scripts_tagged && !w.core_scripts.modules.is_empty();
    let mut c = sync_tag_cache(lua, &mut w, skip_core)?;
    let d = w.d();
    let root = d.dom.root_ref();
    let c = &mut *c;
    Ok(match c.by_tag.get_mut(tag) {
        Some(e) => {
            // Drop instances freed or detached/destroyed out of the DataModel.
            let (list, set, _) = e;
            let of = &mut c.of;
            list.retain(|r| {
                let keep = set.contains(r) && d.dom.get_by_ref(*r).is_some() && (*r == root || d.is_ancestor(root, *r));
                if !keep && set.remove(r) {
                    of.remove(r);
                }
                keep
            });
            e.2 = false;
            e.0.clone()
        }
        None => Vec::new(),
    })
}

pub(super) fn all_tags(lua: &Lua) -> mlua::Result<Vec<String>> {
    ensure_tag_cache(lua);
    let mut w = world(lua)?;
    let skip_core = !w.core_scripts_tagged && !w.core_scripts.modules.is_empty();
    let mut c = sync_tag_cache(lua, &mut w, skip_core)?;
    let d = w.d();
    let root = d.dom.root_ref();
    let c = &mut *c;
    let of = &mut c.of;
    let mut out: Vec<String> = Vec::new();
    c.by_tag.retain(|tag, (list, set, dirty)| {
        list.retain(|r| {
            let keep = set.contains(r) && d.dom.get_by_ref(*r).is_some() && (*r == root || d.is_ancestor(root, *r));
            if !keep && set.remove(r) {
                of.remove(r);
            }
            keep
        });
        *dirty = false;
        if !list.is_empty() {
            out.push(tag.clone());
            true
        } else {
            false
        }
    });
    out.sort();
    Ok(out)
}

type TerrainQuery = (Ref, std::sync::Arc<rustudio_core::terrain::Voxels>, Option<([f32; 3], [f32; 3])>);

struct CachedTerrain {
    terrain: Ref,
    voxels: std::sync::Arc<rustudio_core::terrain::Voxels>,
    bounds: Option<(Vec3, Vec3)>,
    tris: HashMap<[i32; 3], std::rc::Rc<Vec<([Vec3; 3], [u8; 3])>>>,
    water: HashMap<[i32; 3], std::rc::Rc<Vec<[Vec3; 3]>>>,
    index: HashMap<[i32; 3], std::rc::Rc<TriIndex>>,
}

/// Workspace parts for queries, kept up to date from the document's change
/// journal (only changed parts are re-read).
#[derive(Default)]
struct QueryCache {
    doc_id: u64,
    cursor: Option<u64>,
    parts: std::rc::Rc<Vec<QPart>>,
    // (Fx hashing: Ref keys are hashed thousands of times a frame here.)
    index: rustc_hash::FxHashMap<Ref, usize>,
    grid: QueryGrid,
    /// Workspace.Terrain's decoded voxels and bounds. Keep the source bytes
    /// across journal invalidations so unrelated changes do not discard meshes.
    terrain: Option<TerrainQuery>,
    terrain_source: Option<Vec<u8>>,
    /// The shared grid `terrain` copies (`rustudio_core::terrain_store`) and
    /// the revision the copy is at, when the SmoothGrid stands for one.
    terrain_shared: Option<(std::sync::Arc<rustudio_core::terrain_store::Shared>, u64)>,
    /// The voxel bounds of each chunk of `terrain` while it follows a shared
    /// grid: an update rescans only the chunks that changed for the grid's
    /// bounds, not every voxel of the grid.
    terrain_chunk_bounds: rustc_hash::FxHashMap<[i32; 3], ([i32; 3], [i32; 3])>,
    terrain_valid: bool,
    /// The material of the last ray that hit terrain (for its RaycastResult).
    terrain_material: Option<u8>,
    /// Terrain triangles per chunk for rays (dropped with `terrain`).
    terrain_tris: HashMap<[i32; 3], std::rc::Rc<Vec<([Vec3; 3], [u8; 3])>>>,
    /// Water surface triangles per chunk for rays (dropped with `terrain`).
    terrain_water: HashMap<[i32; 3], std::rc::Rc<Vec<[Vec3; 3]>>>,
    /// A cell index over each chunk's `terrain_tris` for rays (dropped with
    /// them): a ray tests the triangles in the cells it crosses, not all
    /// of the chunk's thousands.
    terrain_index: HashMap<[i32; 3], std::rc::Rc<TriIndex>>,
    /// Snapshots for WorldRoot:CacheCurrentTerrain / RaycastCachedTerrain.
    cached_terrain: HashMap<String, CachedTerrain>,
    /// Reusable scratch buffers for incremental journal sync in `query_parts`.
    scratch_touched: rustc_hash::FxHashSet<Ref>,
    scratch_touched_order: Vec<Ref>,
    scratch_marks: Vec<doc::Mark>,
    cached_terrain_seq: u64,
    /// Whether a class is a BasePart (a query part when under Workspace):
    /// property marks of other instances (a rig's Bones, Attachments) are
    /// passed over without reading the instance again.
    part_classes: rustc_hash::FxHashMap<rbx_dom_weak::Ustr, bool>,
    /// The same per instance (an instance's class never changes).
    part_refs: rustc_hash::FxHashMap<Ref, bool>,
    /// A sync's queue of listed parts whose values changed: (index in
    /// `parts`, changed-property bits), each part once …
    queued: Vec<(usize, u8)>,
    /// … by part index: (the sync that queued it, its place in `queued`).
    queued_at: Vec<(u32, u32)>,
    /// The current sync (`queued_at`).
    stamp: u32,
    /// Reusable scratch buffer for grid cell lookups in rays & overlaps.
    scratch_refs: Vec<(Ref, u32)>,
    /// Per-query dedup stamp (parallel to `parts`) for overlap queries.
    seen_at: Vec<u32>,
    seen_stamp: u32,
    /// Cached uncollidable group names per CollisionGroup, keyed by
    /// `CollisionGroups::version` so hot raycasts avoid locking/allocating.
    skip_groups_ver: u64,
    skip_groups_cache: HashMap<String, Option<std::rc::Rc<Vec<String>>>>,
    /// The last library.luau params filter list read (`params_list_refs`):
    /// a weak-valued slot holding that table (so the cache keeps neither it
    /// nor its Instances alive), its address, its length then and its
    /// Instances.
    params_list: Option<(Table, usize, usize, FilterRefs)>,
    /// Tree revision and journal tail at the last cutoff-admission sync, plus
    /// newly parented Workspace parts admitted for `Camera:GetLargestCutoffDistance`
    /// without running a full spatial-grid CFrame update when no spatial query runs.
    admitted_tree_rev: u64,
    admitted_journal: u64,
    cutoff_extra: rustc_hash::FxHashSet<Ref>,
}

impl QueryCache {
    /// Read-only BasePart check (avoids mutating caches during read-only rays).
    fn is_part_readonly(&self, d: &Document, r: Ref) -> bool {
        if let Some(&p) = self.part_refs.get(&r) {
            return p;
        }
        let Some(inst) = d.dom.get_by_ref(r) else { return false };
        let class = inst.class;
        if let Some(&p) = self.part_classes.get(&class) {
            return p;
        }
        class != "Terrain" && doc::is_a(class.as_str(), "BasePart")
    }

    fn next_seen_stamp(&mut self) -> u32 {
        self.seen_stamp = self.seen_stamp.wrapping_add(1);
        if self.seen_stamp == 0 {
            self.seen_at.fill(0);
            self.seen_stamp = 1;
        }
        if self.seen_at.len() < self.parts.len() {
            self.seen_at.resize(self.parts.len(), 0);
        }
        self.seen_stamp
    }
    /// Whether `r` is a BasePart other than Terrain (what `qpart` can list).
    fn is_part(&mut self, d: &Document, r: Ref) -> bool {
        if let Some(&p) = self.part_refs.get(&r) {
            return p;
        }
        let Some(inst) = d.dom.get_by_ref(r) else { return false };
        let class = inst.class;
        let p = *self
            .part_classes
            .entry(class)
            .or_insert_with(|| class != "Terrain" && doc::is_a(class.as_str(), "BasePart"));
        // (Destroyed instances' entries pile up: dropped now and then.)
        if self.part_refs.len() > 200_000 {
            self.part_refs.clear();
        }
        self.part_refs.insert(r, p);
        p
    }

    /// The listed part `r`, found at `hint` in `parts` when it is still
    /// there (the grid's cells keep each part's index), else by `index`.
    fn part(&self, r: Ref, hint: u32) -> Option<&QPart> {
        match self.parts.get(hint as usize) {
            Some(p) if p.r == r => Some(p),
            _ => self.index.get(&r).and_then(|i| self.parts.get(*i)),
        }
    }
}

/// Exact Roblox 8-level hierarchical spatial hash grid for WorldRoot queries
/// (adapted from `roblox-engine-emulator` `src/world/grid.rs`): levels 0..7
/// with cell side `8 * 2^L`, `0.3` stud filing margin, `prod(G + 16) <= 51200 * 8^L`,
/// separate unanchored/anchored lists per cell, and Morton-order DFS walks.
const QGRID_LEVELS: usize = 8;
const QGRID_TOP_FLOOR: u8 = 5;
const QGRID_FAR: i64 = 1 << 23;
const QGRID_MARGIN: f32 = 0.3;
const QGRID_LEVEL_BOUND: f64 = 51200.0;
const QGRID_MAX_CELLS: i64 = 1 << 16;

#[derive(Clone, Copy, PartialEq, Eq)]
struct QFiling {
    level: u8,
    lo: [i32; 3],
    hi: [i32; 3],
    list: u8,
    off: bool,
}

impl QFiling {
    #[inline]
    fn is_empty(&self) -> bool {
        self.lo[0] > self.hi[0] || self.lo[1] > self.hi[1] || self.lo[2] > self.hi[2]
    }

    #[inline]
    fn holds(&self, k: [i32; 3]) -> bool {
        self.lo[0] <= k[0]
            && k[0] <= self.hi[0]
            && self.lo[1] <= k[1]
            && k[1] <= self.hi[1]
            && self.lo[2] <= k[2]
            && k[2] <= self.hi[2]
    }
}

#[derive(Default)]
struct QGridNode {
    /// `[0]` = unanchored, `[1]` = anchored
    lists: [Vec<(Ref, u32)>; 2],
    /// Bitmask of existing Morton children (0..8) at `level - 1`.
    children: u8,
}

impl QGridNode {
    #[inline]
    fn is_empty(&self) -> bool {
        self.children == 0 && self.lists[0].is_empty() && self.lists[1].is_empty()
    }
}

#[derive(Default)]
struct QueryGrid {
    levels: [rustc_hash::FxHashMap<[i32; 3], QGridNode>; QGRID_LEVELS],
    counts: [u32; QGRID_LEVELS],
    of: rustc_hash::FxHashMap<Ref, QFiling>,
    big: rustc_hash::FxHashMap<Ref, (Vec3, Vec3)>,
}

impl QueryGrid {
    #[inline]
    fn cell_size(level: u32) -> f64 {
        8.0 * f64::from(1u32 << level.min(30))
    }

    #[inline]
    fn filed_box(p: &QPart) -> Option<(Vec3, Vec3)> {
        let xf = p.box_xf();
        let own = p.size.abs() * 0.5 + Vec3::splat(QGRID_MARGIN);
        let m = xf.rot;
        let half = m.x_axis.abs() * own.x + m.y_axis.abs() * own.y + m.z_axis.abs() * own.z;
        let lo = xf.pos - half;
        let hi = xf.pos + half;
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    #[inline]
    fn part_level(size: Vec3) -> u8 {
        let volume = (f64::from(size.x) + 16.0) * (f64::from(size.y) + 16.0) * (f64::from(size.z) + 16.0);
        let mut bound = QGRID_LEVEL_BOUND;
        for level in 0..(QGRID_LEVELS as u8 - 1) {
            if volume <= bound {
                return level;
            }
            bound *= 8.0;
        }
        (QGRID_LEVELS - 1) as u8
    }

    #[inline]
    fn query_level(lo: Vec3, hi: Vec3) -> u32 {
        let side = f64::from((hi - lo).max_element());
        let mut level = 0u32;
        while level < 30 && side > Self::cell_size(level) {
            level += 1;
        }
        level
    }

    #[inline]
    fn cells_range(lo: Vec3, hi: Vec3, level: u8, low_edge: bool) -> ([i32; 3], [i32; 3]) {
        let s = Self::cell_size(u32::from(level));
        let mut from = [0i32; 3];
        let mut to = [0i32; 3];
        for axis in 0..3 {
            let (l, h) = (f64::from(lo[axis]) / s, f64::from(hi[axis]) / s);
            let mut first = l.floor();
            if low_edge && first == l {
                first -= 1.0;
            }
            let clip = |c: f64| c.clamp(-(QGRID_FAR as f64) - 1.0, QGRID_FAR as f64 + 1.0) as i64;
            let (f, last) = (clip(first).max(-QGRID_FAR), clip(h.floor()).min(QGRID_FAR - 1));
            if f > last {
                from[axis] = 1;
                to[axis] = 0;
            } else {
                from[axis] = f as i32;
                to[axis] = last as i32;
            }
        }
        (from, to)
    }

    #[inline]
    fn cells_in(a: [i32; 3], b: [i32; 3]) -> i64 {
        (0..3)
            .map(|i| b[i] as i64 - a[i] as i64 + 1)
            .fold(1i64, |n, w| if w <= 0 { 0 } else { n.saturating_mul(w) })
    }

    #[inline]
    fn filing_of(p: &QPart) -> Option<QFiling> {
        let (lo, hi) = Self::filed_box(p)?;
        let level = Self::part_level(hi - lo);
        let (clo, chi) = Self::cells_range(lo, hi, level, true);
        if Self::cells_in(clo, chi) > QGRID_MAX_CELLS {
            return None;
        }
        Some(QFiling { level, lo: clo, hi: chi, list: u8::from(p.anchored), off: !p.collide && !p.touch })
    }

    #[inline]
    fn parent_key(k: [i32; 3]) -> ([i32; 3], u8) {
        (
            [k[0] >> 1, k[1] >> 1, k[2] >> 1],
            ((k[0] & 1) | ((k[1] & 1) << 1) | ((k[2] & 1) << 2)) as u8,
        )
    }

    #[inline]
    fn child_key(k: [i32; 3], m: u8) -> [i32; 3] {
        [
            2 * k[0] + i32::from(m & 1),
            2 * k[1] + i32::from((m >> 1) & 1),
            2 * k[2] + i32::from((m >> 2) & 1),
        ]
    }

    #[inline]
    fn within(k: [i32; 3], (lo, hi): ([i32; 3], [i32; 3])) -> bool {
        lo[0] <= k[0] && k[0] <= hi[0] && lo[1] <= k[1] && k[1] <= hi[1] && lo[2] <= k[2] && k[2] <= hi[2]
    }

    #[inline]
    fn top(&self) -> u8 {
        (0..QGRID_LEVELS)
            .rev()
            .find(|&l| self.counts[l] > 0)
            .map_or(0, |l| l as u8)
            .max(QGRID_TOP_FLOOR)
    }

    fn link(&mut self, mut level: u8, mut key: [i32; 3]) {
        use std::collections::hash_map::Entry;
        while (level as usize) < QGRID_LEVELS - 1 {
            let (up, bit) = Self::parent_key(key);
            match self.levels[level as usize + 1].entry(up) {
                Entry::Occupied(mut o) => {
                    o.get_mut().children |= 1 << bit;
                    return;
                }
                Entry::Vacant(v) => {
                    v.insert(QGridNode { children: 1 << bit, ..QGridNode::default() });
                }
            }
            level += 1;
            key = up;
        }
    }

    fn unlink(&mut self, mut level: u8, mut key: [i32; 3]) {
        use std::collections::hash_map::Entry;
        while (level as usize) < QGRID_LEVELS - 1 {
            let (up, bit) = Self::parent_key(key);
            let Entry::Occupied(mut o) = self.levels[level as usize + 1].entry(up) else { return };
            let node = o.get_mut();
            node.children &= !(1 << bit);
            if !node.is_empty() {
                return;
            }
            o.remove();
            level += 1;
            key = up;
        }
    }

    fn append_cell(&mut self, level: u8, key: [i32; 3], list: u8, entry: (Ref, u32)) {
        use std::collections::hash_map::Entry;
        match self.levels[level as usize].entry(key) {
            Entry::Occupied(mut o) => {
                o.get_mut().lists[list as usize].push(entry);
            }
            Entry::Vacant(v) => {
                let mut node = QGridNode::default();
                node.lists[list as usize].push(entry);
                v.insert(node);
                self.link(level, key);
            }
        }
    }

    fn take_cell(&mut self, level: u8, key: [i32; 3], list: u8, r: Ref) {
        use std::collections::hash_map::Entry;
        if let Entry::Occupied(mut o) = self.levels[level as usize].entry(key) {
            let node = o.get_mut();
            let vec = &mut node.lists[list as usize];
            if let Some(pos) = vec.iter().position(|e| e.0 == r) {
                vec.swap_remove(pos);
            }
            if node.is_empty() {
                o.remove();
                self.unlink(level, key);
            }
        }
    }

    fn remove(&mut self, r: Ref) {
        self.big.remove(&r);
        let Some(f) = self.of.remove(&r) else { return };
        if f.is_empty() {
            return;
        }
        for x in f.lo[0]..=f.hi[0] {
            for y in f.lo[1]..=f.hi[1] {
                for z in f.lo[2]..=f.hi[2] {
                    self.take_cell(f.level, [x, y, z], f.list, r);
                }
            }
        }
        self.counts[f.level as usize] = self.counts[f.level as usize].saturating_sub(1);
    }

    fn remove_many(&mut self, rs: &rustc_hash::FxHashSet<Ref>) {
        for &r in rs {
            self.remove(r);
        }
    }

    fn update(&mut self, p: &QPart, at: usize) {
        let new_f = Self::filing_of(p);
        if let (Some(&old_f), Some(nf)) = (self.of.get(&p.r), new_f) {
            if old_f == nf {
                return;
            }
            if old_f.level == nf.level && old_f.list == nf.list && old_f.off == nf.off && !old_f.is_empty() && !nf.is_empty() {
                for x in old_f.lo[0]..=old_f.hi[0] {
                    for y in old_f.lo[1]..=old_f.hi[1] {
                        for z in old_f.lo[2]..=old_f.hi[2] {
                            let k = [x, y, z];
                            if !nf.holds(k) {
                                self.take_cell(old_f.level, k, old_f.list, p.r);
                            }
                        }
                    }
                }
                for x in nf.lo[0]..=nf.hi[0] {
                    for y in nf.lo[1]..=nf.hi[1] {
                        for z in nf.lo[2]..=nf.hi[2] {
                            let k = [x, y, z];
                            if !old_f.holds(k) {
                                self.append_cell(nf.level, k, nf.list, (p.r, at as u32));
                            }
                        }
                    }
                }
                self.of.insert(p.r, nf);
                return;
            }
        }
        self.remove(p.r);
        self.insert(p, at);
    }

    fn moved(&mut self, _old: &QPart, p: &QPart, at: usize) {
        self.update(p, at);
    }

    fn insert(&mut self, p: &QPart, at: usize) {
        let Some(f) = Self::filing_of(p) else {
            self.big.insert(p.r, part_aabb(p));
            return;
        };
        self.of.insert(p.r, f);
        if f.is_empty() {
            return;
        }
        for x in f.lo[0]..=f.hi[0] {
            for y in f.lo[1]..=f.hi[1] {
                for z in f.lo[2]..=f.hi[2] {
                    self.append_cell(f.level, [x, y, z], f.list, (p.r, at as u32));
                }
            }
        }
        self.counts[f.level as usize] += 1;
    }

    fn rebuild(&mut self, parts: &[QPart]) {
        *self = QueryGrid::default();
        for (at, p) in parts.iter().enumerate() {
            self.insert(p, at);
        }
    }

    fn in_box(&self, lo: Vec3, hi: Vec3) -> Option<rustc_hash::FxHashSet<Ref>> {
        let mut refs = Vec::new();
        if !self.in_box_into(lo, hi, &mut refs) {
            return None;
        }
        let mut out: rustc_hash::FxHashSet<Ref> = self
            .big
            .iter()
            .filter(|(_, (plo, phi))| {
                !(plo.is_finite() && phi.is_finite())
                    || (plo.x <= hi.x && phi.x >= lo.x && plo.y <= hi.y && phi.y >= lo.y && plo.z <= hi.z && phi.z >= lo.z)
            })
            .map(|(r, _)| *r)
            .collect();
        out.extend(refs.into_iter().map(|(r, _)| r));
        Some(out)
    }

    fn in_box_into(&self, lo: Vec3, hi: Vec3, out: &mut Vec<(Ref, u32)>) -> bool {
        if !(lo.is_finite() && hi.is_finite()) {
            return false;
        }
        let top = self.top();
        let lq = Self::query_level(lo, hi);
        let lr = lq.min(u32::from(top)) as u8;
        let mut ranges = [([0i32; 3], [0i32; 3]); QGRID_LEVELS];
        for level in 0..=top.min(QGRID_LEVELS as u8 - 1) {
            ranges[level as usize] = Self::cells_range(lo, hi, level, true);
        }
        let range = ranges[lr as usize];
        let map = &self.levels[lr as usize];
        let root_cells = Self::cells_in(range.0, range.1);
        let mut roots: Vec<[i32; 3]> = Vec::new();
        if root_cells <= (map.len() as i64).max(64) {
            let (a, b) = range;
            for x in a[0]..=b[0] {
                for y in a[1]..=b[1] {
                    for z in a[2]..=b[2] {
                        if map.contains_key(&[x, y, z]) {
                            roots.push([x, y, z]);
                        }
                    }
                }
            }
        } else {
            roots.extend(map.keys().copied().filter(|&k| Self::within(k, range)));
            roots.sort_unstable();
        }
        let mut stack: Vec<(u8, [i32; 3])> = Vec::new();
        for &root in &roots {
            stack.clear();
            stack.push((lr, root));
            while let Some((level, key)) = stack.pop() {
                let Some(node) = self.levels[level as usize].get(&key) else { continue };
                // Unanchored before anchored for box overlap queries.
                out.extend_from_slice(&node.lists[0]);
                out.extend_from_slice(&node.lists[1]);
                if level == 0 || node.children == 0 {
                    continue;
                }
                let below = ranges[level as usize - 1];
                for m in (0..8u8).rev() {
                    if node.children & (1 << m) != 0 {
                        let next = Self::child_key(key, m);
                        if Self::within(next, below) {
                            stack.push((level - 1, next));
                        }
                    }
                }
            }
        }
        for level in (lq + 1)..=u32::from(top) {
            let lvl_map = &self.levels[level as usize];
            if lvl_map.is_empty() {
                continue;
            }
            let r_lvl = ranges[level as usize];
            let cnt = Self::cells_in(r_lvl.0, r_lvl.1);
            if cnt <= (lvl_map.len() as i64).max(64) {
                let (a, b) = r_lvl;
                for x in a[0]..=b[0] {
                    for y in a[1]..=b[1] {
                        for z in a[2]..=b[2] {
                            if let Some(node) = lvl_map.get(&[x, y, z]) {
                                out.extend_from_slice(&node.lists[0]);
                                out.extend_from_slice(&node.lists[1]);
                            }
                        }
                    }
                }
            } else {
                let mut keys: Vec<[i32; 3]> = lvl_map.keys().copied().filter(|&k| Self::within(k, r_lvl)).collect();
                keys.sort_unstable();
                for k in keys {
                    if let Some(node) = lvl_map.get(&k) {
                        out.extend_from_slice(&node.lists[0]);
                        out.extend_from_slice(&node.lists[1]);
                    }
                }
            }
        }
        true
    }
}

/// Where a part's Size box sits: its CFrame, except an off-centre union
/// (GeometryService keeps the main part's CFrame; mesh_bvh::union_offset).
fn geometry_box(d: &Document, r: Ref, class: &str, xf: Xform, size: Vec3) -> Xform {
    let id = if doc::is_a(class, "PartOperation") {
        rustudio_core::mesh::union_mesh(d, r).map(|m| m.id)
    } else if class == "MeshPart" {
        rustudio_render::scene::content_string(d.prop(r, "MeshId"))
    } else {
        None
    };
    match id {
        Some(id) => Xform { pos: xf.pos + xf.rot * (rustudio_core::mesh_bvh::union_offset(&id) * size), rot: xf.rot },
        None => xf,
    }
}

fn qpart(d: &Document, r: Ref) -> Option<QPart> {
    let class = d.class_of(r)?;
    if class == "Terrain" || !doc::is_a(&class, "BasePart") || query_root(d, r) != d.workspace() {
        return None;
    }
    world_root_part(d, r, &class)
}

/// Collects all queryable `BasePart`s owned directly by `root` (skipping Terrain
/// and any nested `WorldModel` subtrees).
fn world_model_parts(d: &Document, root: Ref) -> Vec<QPart> {
    let mut out = Vec::new();
    let Some(root_inst) = d.dom.get_by_ref(root) else { return out };
    let mut stack: Vec<Ref> = root_inst.children().to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = d.dom.get_by_ref(r) else { continue };
        if inst.class == "WorldModel" || inst.class == "Terrain" {
            continue;
        }
        if doc::is_a(inst.class.as_str(), "BasePart") {
            if let Some(q) = world_root_part(d, r, inst.class.as_str()) {
                out.push(q);
            }
        }
        stack.extend_from_slice(inst.children());
    }
    out
}

fn world_root_part(d: &Document, r: Ref, class: &str) -> Option<QPart> {
    let xf = rustudio_render::scene::xform_of(d, r)?;
    let size = rustudio_render::scene::vec3_of(d.prop(r, "Size")).unwrap_or(Vec3::ONE);
    let collide = !matches!(d.prop(r, "CanCollide"), Some(Variant::Bool(false)));
    let query = !matches!(d.prop(r, "CanQuery"), Some(Variant::Bool(false)));
    let touch = !matches!(d.prop(r, "CanTouch"), Some(Variant::Bool(false)));
    let anchored = matches!(d.prop(r, "Anchored"), Some(Variant::Bool(true)));
    let mesh_class = class == "MeshPart" || doc::is_a(class, "PartOperation");
    // Studio's own collision pieces (PhysicalConfigData), which also say the
    // CollisionFidelity: the file has no such property for these classes.
    let geo = if mesh_class {
        rustudio_physics::physics_mesh::of_part_id(d, r)
    } else {
        None
    };
    let fidelity = if mesh_class {
        rustudio_physics::physics_mesh::fidelity(d, r)
    } else {
        None
    };
    let cvx = match &geo {
        Some((rustudio_physics::physics_mesh::Geometry::Pieces(_), id)) if fidelity != Some(rustudio_physics::physics_mesh::FIDELITY_BOX) => *id,
        _ => 0,
    };
    let initial = rustudio_render::scene::vec3_of(d.prop(r, "InitialSize"))
        .or_else(|| rustudio_render::scene::vec3_of(d.prop(r, "MeshSize")))
        .filter(|v| v.max_element() > 0.0)
        .unwrap_or(size);
    // The pieces sit around the part's CFrame; otherwise the drawn mesh's box.
    let (xf, box_offset) = if cvx != 0 {
        (xf, cvx_box_offset(cvx, initial, size))
    } else {
        (geometry_box(d, r, class, xf, size), Vec3::ZERO)
    };
    // CollisionFidelity: Default 0, Hull 1, Box 2, PreciseConvexDecomposition 3.
    let mesh = mesh_class && cvx == 0 && fidelity != Some(rustudio_physics::physics_mesh::FIDELITY_BOX);
    let shape = rustudio_physics::query_shapes::kind_of(d, r, class);
    Some(QPart {
        r,
        xf,
        size,
        box_offset,
        collide,
        query,
        touch,
        anchored,
        mesh,
        shape,
        cvx,
        initial,
    })
}

/// Builds the world-query cache now (Play start) rather than inside the
/// game frame of the first ray: Place B's 50k parts took 80–90 ms there.
pub fn warm_queries(lua: &Lua) {
    let _ = query_parts(lua);
}

/// Lightweight per-step admission for `Camera:GetLargestCutoffDistance`:
/// returns in O(1) when `d.tree_revision` is unchanged (avoiding per-frame
/// CFrame spatial-grid updates on runtimes that perform no spatial queries),
/// and incrementally admits newly parented Workspace parts on tree changes.
pub fn warm_cutoff_queries(lua: &Lua) {
    let need_full = {
        let Ok(w) = world(lua) else { return };
        let d = w.d();
        let Some(mut c) = lua.app_data_mut::<QueryCache>() else {
            return {
                drop(w);
                let _ = query_parts(lua);
            };
        };
        if c.doc_id != d.id {
            true
        } else if c.admitted_tree_rev == d.tree_revision {
            c.admitted_journal = d.journal_end();
            false
        } else if let Some(marks) = d.marks_since(c.admitted_journal) {
            let ws = d.workspace();
            let mut tree_roots: Vec<Ref> = Vec::new();
            for mark in marks {
                if let doc::Mark::Tree(r) = *mark {
                    tree_roots.push(r);
                }
            }
            c.admitted_tree_rev = d.tree_revision;
            c.admitted_journal = d.journal_end();
            if let Some(ws) = ws {
                for r in tree_roots {
                    if !d.exists(r) || query_root(d, r) != Some(ws) {
                        continue;
                    }
                    let mut stack = vec![r];
                    while let Some(cur) = stack.pop() {
                        let Some(inst) = d.dom.get_by_ref(cur) else { continue };
                        if inst.class == "WorldModel" || inst.class == "Terrain" {
                            continue;
                        }
                        if cur != ws && c.is_part(d, cur) && !c.index.contains_key(&cur) {
                            c.cutoff_extra.insert(cur);
                        }
                        stack.extend(inst.children().iter().copied());
                    }
                }
            }
            false
        } else {
            true
        }
    };
    if need_full {
        let _ = query_parts(lua);
    }
}
/// Roblox cast error type name (adapted from roblox-engine-emulator
/// services/mod.rs cast_name & world/camera.rs cast_name).
pub(crate) fn cast_type_name(v: &Value) -> String {
    match v {
        Value::Number(_) | Value::Integer(_) => "double".into(),
        Value::Boolean(_) => "bool".into(),
        Value::String(_) => "string".into(),
        Value::Function(_) => "Function".into(),
        Value::Table(t) => {
            if t.raw_len() > 0 || t.is_empty() {
                "Array".into()
            } else {
                "Dictionary".into()
            }
        }
        Value::Thread(_) => "null".into(),
        Value::Buffer(_) => "buffer".into(),
        Value::Vector(_) => "Vector3".into(),
        Value::UserData(u) => {
            if let Some(e) = opt_ud::<crate::ltypes::LEnumItem>(v) {
                return e.enum_type.to_string();
            }
            if crate::ltypes::cframe_of(u).is_some() {
                return "CoordinateFrame".into();
            }
            let tn = crate::cmeta::type_name(v);
            match tn.as_str() {
                "Instance" => "Instance".into(),
                "RBXScriptSignal" => "EventInstance".into(),
                "Enum" | "Enums" | "userdata" => "null".into(),
                "CFrame" => "CoordinateFrame".into(),
                "Rect" => "Rect2D".into(),
                _ => tn,
            }
        }
        other => crate::cmeta::type_name(other),
    }
}

/// Single ray cast for Camera:GetLargestCutoffDistance: tests only parts already
/// admitted into QueryCache (so newly parented parts wait until next step or
/// spatial query), checking live CanCollide, live Transparency <= 0.95, live
/// transform/size, ignoring CanQuery, ignoring Terrain/WorldModel descendants
/// and ignore list descendants. Returns hit position along origin + dir * t.
/// Read-only: parts that left Workspace are skipped, and the next sync drops
/// them from the cache (removing them here alone left them in `parts`).
pub(crate) fn camera_cutoff_ray(
    lua: &Lua,
    origin: Vec3,
    dir: Vec3,
    ignore: &[Ref],
) -> mlua::Result<Option<Vec3>> {
    if !(origin.is_finite() && dir.is_finite()) {
        return Ok(None);
    }
    let len = dir.length();
    if !len.is_finite() || len < 1e-6 {
        return Ok(None);
    }
    let ray = rustudio_core::math::Ray {
        origin,
        dir: dir / len,
    };
    let w = world(lua)?;
    let d = w.d();
    let Some(ws) = d.workspace() else { return Ok(None) };
    let Some(cache) = lua.app_data_ref::<QueryCache>() else { return Ok(None) };
    if cache.doc_id != d.id {
        return Ok(None);
    }
    let is_ignored = |part: Ref| -> bool {
        if ignore.is_empty() {
            return false;
        }
        let mut cur = part;
        while cur.is_some() {
            if ignore.contains(&cur) {
                return true;
            }
            cur = d.dom.get_by_ref(cur).map_or(Ref::none(), |i| i.parent());
        }
        false
    };
    let mut best: Option<f32> = None;
    let mut test_part = |r: Ref| {
        if matches!(d.prop(r, "CanCollide"), Some(Variant::Bool(false))) {
            return;
        }
        let transp = match d.prop(r, "Transparency") {
            Some(Variant::Float32(t)) => t,
            Some(Variant::Float64(t)) => t as f32,
            _ => 0.0,
        };
        if transp > 0.95 {
            return;
        }
        let Some(xf) = rustudio_render::scene::xform_of(d, r) else { return };
        let size = rustudio_render::scene::vec3_of(d.prop(r, "Size"))
            .unwrap_or(Vec3::new(4.0, 1.0, 2.0));
        let Some(t) = ray.enter_obb(&xf, size) else { return };
        if t < 0.0 || t > len || best.is_some_and(|bt| t >= bt) {
            return;
        }
        if is_ignored(r) {
            return;
        }
        best = Some(t);
    };
    for p in cache.parts.iter() {
        if !cache.index.contains_key(&p.r) {
            continue;
        }
        if query_root(d, p.r) != Some(ws) {
            continue;
        }
        test_part(p.r);
    }
    for &r in cache.cutoff_extra.iter() {
        if cache.index.contains_key(&r) || query_root(d, r) != Some(ws) {
            continue;
        }
        test_part(r);
    }
    Ok(best.map(|t| origin + dir * (t / len)))
}

fn query_parts(lua: &Lua) -> mlua::Result<std::rc::Rc<Vec<QPart>>> {
    if lua.app_data_ref::<QueryCache>().is_none() {
        lua.set_app_data(QueryCache::default());
    }
    let mut w = world(lua)?;
    let mut c = lua
        .app_data_mut::<QueryCache>()
        .ok_or_else(|| rt_err("query cache missing"))?;
    let mut m = std::mem::take(&mut c.scratch_marks);
    m.clear();
    let incremental = if w.actor_owner.is_some() {
        match w.vm_marks(doc::Reader::Query, &mut c.cursor) {
            doc::Marks::Some(marks) if c.doc_id == w.d().id => {
                m.extend_from_slice(&marks);
                true
            }
            _ => false,
        }
    } else {
        let id = w.d().id;
        w.dm().visit_marks_for(doc::Reader::Query, |&mark| m.push(mark)) && c.doc_id == id
    };
    let d = w.d();
    if !incremental {
        let _scope = rustudio_core::bench::scope("ray_query_rebuild");
        let mut parts: Vec<QPart> = Vec::new();
        if let Some(ws) = d.workspace() {
            if let Some(ws_inst) = d.dom.get_by_ref(ws) {
                let mut stack: Vec<Ref> = ws_inst.children().iter().rev().copied().collect();
                while let Some(r) = stack.pop() {
                    let Some(i) = d.dom.get_by_ref(r) else { continue };
                    if i.class == "WorldModel" || i.class == "Terrain" {
                        continue;
                    }
                    let class = i.class;
                    let part = *c.part_classes.entry(class).or_insert_with(|| {
                        class != "Terrain" && doc::is_a(class.as_str(), "BasePart")
                    });
                    if part {
                        if let Some(q) = world_root_part(d, r, class.as_str()) {
                            parts.push(q);
                        }
                    }
                    for &ch in i.children().iter().rev() {
                        stack.push(ch);
                    }
                }
            }
        }
        c.index = parts.iter().enumerate().map(|(i, p)| (p.r, i)).collect();
        c.grid.rebuild(&parts);
        c.parts = std::rc::Rc::new(parts);
        c.doc_id = d.id;
        c.terrain_valid = false;
    } else if !m.is_empty() {
        let mut touched = std::mem::take(&mut c.scratch_touched);
        let mut touched_order = std::mem::take(&mut c.scratch_touched_order);
        touched.clear();
        touched_order.clear();
        let mut push_touched = |r: Ref| {
            if touched.insert(r) {
                touched_order.push(r);
            }
        };
        // Property changes of parts already listed: class and place in
        // the tree are as they were, only these values are read again.
        // Their place in `parts`, and which of CFrame 1, Size 2,
        // CanCollide 4, CanQuery 8, Anchored 16, CanTouch 32 changed.
        c.stamp = c.stamp.wrapping_add(1);
        if c.stamp == 0 {
            c.queued_at.iter_mut().for_each(|e| *e = (0, 0));
            c.stamp = 1;
        }
        let stamp = c.stamp;
        c.queued.clear();
        // Work counts for the bench: marks read, parts read again.
        rustudio_core::bench::add("rq_marks", 0.0, m.len() as u64);
        // (Names compared as interned pointers: a frame of animation
        // writes is thousands of marks, most of other properties.)
        thread_local!(static NAMES: [rbx_dom_weak::Ustr; 8] =
            ["CFrame", "Size", "CanCollide", "CanQuery", "SmoothGrid", "Shape", "Anchored", "CanTouch"].map(rbx_dom_weak::ustr));
        let [n_cf, n_size, n_collide, n_query, n_smooth, n_shape, n_anchored, n_touch] = NAMES.with(|k| *k);
        let ws = d.workspace();
        for &mark in &m {
            match mark {
                doc::Mark::Prop(r, name) => {
                    let bit = if name == n_cf {
                        1
                    } else if name == n_size {
                        2
                    } else if name == n_collide {
                        4
                    } else if name == n_query {
                        8
                    } else if name == n_anchored {
                        16
                    } else if name == n_touch {
                        32
                    } else {
                        0
                    };
                    // Parts only (a rig's Bones and Attachments are most
                    // of a frame's marks: qpart answers None for them).
                    // A listed part is one (looked up once: a frame of
                    // animation is a thousand of these).
                    if bit != 0 {
                        let listed = c.index.get(&r).copied();
                        if let Some(i) = listed {
                            if c.queued_at.len() <= i {
                                let n = c.parts.len().max(i + 1);
                                c.queued_at.resize(n, (0, 0));
                            }
                            let (s, at) = c.queued_at[i];
                            if s == stamp {
                                c.queued[at as usize].1 |= bit;
                            } else {
                                c.queued_at[i] = (stamp, c.queued.len() as u32);
                                c.queued.push((i, bit));
                            }
                        } else if c.is_part(d, r) {
                            // Only parts actually under Workspace can enter
                            // the query cache (off-tree probes like NavGrid's
                            // unparented box mutate CFrame/Size millions of
                            // times without ever entering Workspace).
                            if query_root(d, r) == ws {
                                push_touched(r);
                            }
                        }
                    }
                    if bit == 0 && name == n_smooth {
                        c.terrain_valid = false;
                    }
                    // A part's Shape: read the part again in full.
                    if bit == 0 && name == n_shape {
                        push_touched(r);
                    }
                }
                doc::Mark::Tree(r) => {
                    if d.class_of(r).is_some_and(|k| k == "Terrain" || k == "Workspace") {
                        c.terrain_valid = false;
                    }
                    // Roblox `taken_up` order: root first, then descendants bottom-up
                    // (each instance after its own descendants, children in order; adapted
                    // from `roblox-engine-emulator` `world/joints.rs`).
                    push_touched(r);
                    let mut path: Vec<(Ref, usize)> = vec![(r, 0)];
                    while let Some(&(node, next)) = path.last() {
                        let child = d.dom.get_by_ref(node).and_then(|inst| inst.children().get(next).copied());
                        match child {
                            Some(ch) => {
                                if let Some(top) = path.last_mut() {
                                    top.1 += 1;
                                }
                                path.push((ch, 0));
                            }
                            None => {
                                path.pop();
                                if node != r {
                                    push_touched(node);
                                }
                            }
                        }
                    }
                }
            }
        }
        // (Nothing to read again: the shared part list isn't copied.)
        if !c.queued.is_empty() || !touched.is_empty() {
            let QueryCache {
                parts, index, grid, queued, ..
            } = &mut *c;
            let parts = std::rc::Rc::make_mut(parts);
            let [k_cf, k_size, k_collide, k_query] = [n_cf, n_size, n_collide, n_query];
            for &(i, bits) in queued.iter() {
                let r = parts[i].r;
                if !touched.is_empty() && touched.contains(&r) {
                    continue;
                }
                let Some(inst) = d.dom.get_by_ref(r) else {
                    if touched.insert(r) {
                        touched_order.push(r);
                    }
                    continue;
                };
                let get = |k: rbx_dom_weak::Ustr| {
                    inst.properties.get(&k).cloned().or_else(|| d.prop_key(r, k))
                };
                let old = parts[i];
                let p = &mut parts[i];
                if bits & 1 != 0 {
                    // (Read in place: a stored CFrame is most of these.)
                    let cf = match inst.properties.get(&k_cf) {
                        Some(Variant::CFrame(cf)) => Some(rustudio_core::math::Xform::from_cframe(cf)),
                        Some(_) => None,
                        None => match d.prop_key(r, k_cf) {
                            Some(Variant::CFrame(cf)) => Some(rustudio_core::math::Xform::from_cframe(&cf)),
                            _ => None,
                        },
                    };
                    let Some(xf) = cf else {
                        if touched.insert(r) {
                            touched_order.push(r);
                        }
                        continue;
                    };
                    p.xf = xf.orthonormalized();
                }
                if bits & 2 != 0 {
                    p.size = rustudio_render::scene::vec3_of(get(k_size)).unwrap_or(Vec3::ONE);
                    if p.cvx != 0 {
                        p.box_offset = cvx_box_offset(p.cvx, p.initial, p.size);
                    }
                }
                if bits & 4 != 0 {
                    p.collide = !matches!(get(k_collide), Some(Variant::Bool(false)));
                }
                if bits & 8 != 0 {
                    p.query = !matches!(get(k_query), Some(Variant::Bool(false)));
                }
                if bits & 16 != 0 {
                    p.anchored = matches!(get(n_anchored), Some(Variant::Bool(true)));
                }
                if bits & 32 != 0 {
                    p.touch = !matches!(get(n_touch), Some(Variant::Bool(false)));
                }
                let p = *p;
                let old_off = !old.collide && !old.touch;
                let new_off = !p.collide && !p.touch;
                if ((bits & 55) != 0)
                    && (old.xf.pos != p.xf.pos
                        || old.xf.rot != p.xf.rot
                        || old.size != p.size
                        || old.anchored != p.anchored
                        || old_off != new_off)
                {
                    grid.moved(&old, &p, i);
                }
            }
            rustudio_core::bench::add("rq_parts", 0.0, (queued.len() + touched.len()) as u64);
            for r in touched_order.drain(..) {
                match (qpart(d, r), index.get(&r).copied()) {
                    (Some(p), Some(i)) => {
                        grid.update(&p, i);
                        parts[i] = p;
                    }
                    (Some(p), None) => {
                        grid.insert(&p, parts.len());
                        index.insert(r, parts.len());
                        parts.push(p);
                    }
                    (None, Some(i)) => {
                        grid.remove(r);
                        parts.swap_remove(i);
                        index.remove(&r);
                        if let Some(moved) = parts.get(i) {
                            index.insert(moved.r, i);
                        }
                    }
                    (None, None) => {}
                }
            }
            touched.clear();
        }
        c.scratch_touched = touched;
        c.scratch_touched_order = touched_order;
    }
    m.clear();
    if m.capacity() > 16_384 {
        m.shrink_to(16_384);
    }
    c.scratch_marks = m;
    c.admitted_tree_rev = d.tree_revision;
    c.admitted_journal = d.journal_end();
    c.cutoff_extra.clear();
    Ok(c.parts.clone())
}

/// Small-vector-optimized set of filter roots: avoids heap allocation for
/// 0..=4 instances (99.9% of RaycastParams / OverlapParams queries). A
/// larger set is shared, so reusing a params' list doesn't copy it.
#[derive(Clone)]
enum FilterRefs {
    Small([Ref; 4], u8),
    Large(std::rc::Rc<rustc_hash::FxHashSet<Ref>>),
}

impl FilterRefs {
    fn empty() -> Self {
        FilterRefs::Small([Ref::none(); 4], 0)
    }

    fn is_empty(&self) -> bool {
        match self {
            FilterRefs::Small(_, n) => *n == 0,
            FilterRefs::Large(s) => s.is_empty(),
        }
    }

    fn len(&self) -> usize {
        match self {
            FilterRefs::Small(_, n) => *n as usize,
            FilterRefs::Large(s) => s.len(),
        }
    }

    fn small_slice(&self) -> Option<&[Ref]> {
        match self {
            FilterRefs::Small(arr, n) => Some(&arr[..*n as usize]),
            FilterRefs::Large(_) => None,
        }
    }

    #[inline]
    fn contains(&self, r: &Ref) -> bool {
        match self {
            FilterRefs::Small(arr, n) => arr[..*n as usize].contains(r),
            FilterRefs::Large(s) => s.contains(r),
        }
    }

    fn insert(&mut self, r: Ref) {
        match self {
            FilterRefs::Small(arr, n) => {
                let len = *n as usize;
                if arr[..len].contains(&r) {
                    return;
                }
                if len < 4 {
                    arr[len] = r;
                    *n += 1;
                } else {
                    let mut set: rustc_hash::FxHashSet<Ref> =
                        arr.iter().copied().collect();
                    set.insert(r);
                    *self = FilterRefs::Large(std::rc::Rc::new(set));
                }
            }
            FilterRefs::Large(s) => {
                std::rc::Rc::make_mut(s).insert(r);
            }
        }
    }

    fn from_iter_refs(iter: impl IntoIterator<Item = Ref>) -> Self {
        let mut out = FilterRefs::empty();
        for r in iter {
            out.insert(r);
        }
        out
    }

    fn for_each(&self, mut f: impl FnMut(Ref)) {
        match self {
            FilterRefs::Small(arr, n) => {
                for &r in &arr[..*n as usize] {
                    f(r);
                }
            }
            FilterRefs::Large(s) => {
                for &r in s.iter() {
                    f(r);
                }
            }
        }
    }
}

/// Include / exclude filter by instance and descendants.
struct Filter {
    list: FilterRefs,
    include: bool,
    extra_exclude: Option<FilterRefs>,
    extra_include: Option<FilterRefs>,
    respect_collide: bool,
    /// RaycastParams / OverlapParams `BruteForceAllSlow`: bypasses both
    /// `CanQuery == false` and `RespectCanCollide`, while still enforcing
    /// `CollisionGroup`, filter lists, `MaxParts`, and `IgnoreWater`.
    brute_force: bool,
    /// OverlapParams `Tolerance` (outward expansion margin in `[0.0, 0.05]`).
    tolerance: f32,
    /// OverlapParams `MaxParts` (0 in Lua = unlimited = `usize::MAX`).
    max_parts: usize,
    /// Collision groups that don't collide with the query's CollisionGroup
    /// (PhysicsService:CollisionGroupSetCollidable): their parts are passed.
    skip_groups: Option<std::rc::Rc<Vec<String>>>,
    /// RaycastParams.IgnoreWater (and the legacy ignoreWater argument):
    /// rays and shapecasts pass through water terrain.
    ignore_water: bool,
}

impl Filter {
    fn none() -> Filter {
        Filter {
            list: FilterRefs::empty(),
            include: false,
            extra_exclude: None,
            extra_include: None,
            respect_collide: false,
            brute_force: false,
            tolerance: 0.0,
            max_parts: usize::MAX,
            skip_groups: None,
            ignore_water: false,
        }
    }

    #[inline]
    fn can_hit_part(&self, p: &QPart) -> bool {
        self.brute_force || ((p.query || p.collide) && (!self.respect_collide || p.collide))
    }

    #[inline]
    fn matches_any(refs: &FilterRefs, d: &Document, r: Ref) -> bool {
        let mut cur = r;
        while let Some(i) = d.dom.get_by_ref(cur) {
            if refs.contains(&cur) {
                return true;
            }
            cur = i.parent();
        }
        false
    }

    #[inline]
    fn passes(&self, d: &Document, r: Ref) -> bool {
        if let Some(skip) = &self.skip_groups {
            if !skip.is_empty() {
                thread_local!(static K_CG: rbx_dom_weak::Ustr = rbx_dom_weak::ustr("CollisionGroup"));
                let cg_key = K_CG.with(|k| *k);
                let g = d
                    .dom
                    .get_by_ref(r)
                    .and_then(|i| match i.properties.get(&cg_key) {
                        Some(Variant::String(s)) => Some(s.as_str()),
                        _ => None,
                    })
                    .unwrap_or("Default");
                if skip.iter().any(|s| s.as_str() == g) {
                    return false;
                }
            }
        }
        // ExcludeInstances / IncludeInstances (adapted from roblox-engine-emulator
        // world/query.rs): nearest ancestor in either list decides, ExcludeInstances
        // first on a tie; if none is listed, passes unless IncludeInstances is given.
        if self.extra_exclude.is_some() || self.extra_include.is_some() {
            let ex = self.extra_exclude.as_ref();
            let inc = self.extra_include.as_ref();
            let mut cur = r;
            let mut decided = None;
            while let Some(i) = d.dom.get_by_ref(cur) {
                if ex.is_some_and(|e| e.contains(&cur)) {
                    decided = Some(false);
                    break;
                }
                if inc.is_some_and(|e| e.contains(&cur)) {
                    decided = Some(true);
                    break;
                }
                cur = i.parent();
            }
            if !decided.unwrap_or(inc.is_none()) {
                return false;
            }
        }
        if self.list.is_empty() {
            return !self.include;
        }
        Self::matches_any(&self.list, d, r) == self.include
    }
}

/// Direct backing-table lookup for Lua proxy `RaycastParams` / `OverlapParams`
/// created by `library.luau::__rs_install_params` (zero `__index` metamethod calls
/// and zero `list_copy` clones per query).
fn params_proxy_table(lua: &Lua, v: &Value) -> Option<Table> {
    if !matches!(v, Value::UserData(_)) {
        return None;
    }
    let all = lua.named_registry_value::<Table>("rs_params_data").ok()?;
    for kind in ["RaycastParams", "OverlapParams"] {
        if let Ok(map) = all.raw_get::<Table>(kind) {
            if let Ok(Value::Table(data)) = map.raw_get::<Value>(v.clone()) {
                return Some(data);
            }
        }
    }
    None
}

/// Reads a `Filter` + optional non-Default `CollisionGroup` directly from a
/// proxy backing table using `raw_get`.
fn params_filter_from_table(data: &Table) -> (Filter, Option<String>) {
    let raw = |k: &str| data.raw_get::<Value>(k).unwrap_or(Value::Nil);
    let list = FilterRefs::from_iter_refs(refs_in(&raw("FilterDescendantsInstances")));
    let include = opt_ud::<LEnumItem>(&raw("FilterType"))
        .is_some_and(|e| matches!(e.name.as_str(), "Include" | "Whitelist"));
    let extra_exclude = match raw("ExcludeInstances") {
        Value::Table(t) => Some(FilterRefs::from_iter_refs(refs_in(&Value::Table(t)))),
        _ => None,
    };
    let extra_include = match raw("IncludeInstances") {
        Value::Table(t) => Some(FilterRefs::from_iter_refs(refs_in(&Value::Table(t)))),
        _ => None,
    };
    let respect_collide = matches!(raw("RespectCanCollide"), Value::Boolean(true));
    let brute_force = matches!(raw("BruteForceAllSlow"), Value::Boolean(true));
    let ignore_water = matches!(raw("IgnoreWater"), Value::Boolean(true));
    let tolerance = num(&raw("Tolerance")).map(|n| (n as f32).max(0.0)).unwrap_or(0.0);
    let max_parts = num(&raw("MaxParts"))
        .filter(|n| *n > 0.0)
        .map(|n| n as usize)
        .unwrap_or(usize::MAX);
    let group_owned = match raw("CollisionGroup") {
        Value::String(s) => s
            .to_str()
            .ok()
            .filter(|st| !st.is_empty() && &**st != "Default")
            .map(|st| st.to_string()),
        _ => None,
    };
    (
        Filter {
            list,
            include,
            extra_exclude,
            extra_include,
            respect_collide,
            brute_force,
            tolerance,
            max_parts,
            skip_groups: None,
            ignore_water,
        },
        group_owned,
    )
}

/// A query's filter with its RaycastParams / OverlapParams CollisionGroup
/// applied (groups set not to collide with it are skipped).
fn params_filter_groups(lua: &Lua, v: &Value) -> Filter {
    // RaycastParams / OverlapParams: read in place (each field through
    // __index was most of a short ray's cost).
    let mut group_owned: Option<String> = None;
    let mut f = match v {
        Value::UserData(u) => {
            if let Ok(p) = u.borrow::<crate::ltypes::LRaycastParams>() {
                if !p.0.collision_group.is_empty() && p.0.collision_group != "Default" {
                    group_owned = Some(p.0.collision_group.clone());
                }
                params_filter_of(&p.0)
            } else if let Ok(p) = u.borrow::<crate::ltypes::LOverlapParams>() {
                if !p.0.collision_group.is_empty() && p.0.collision_group != "Default" {
                    group_owned = Some(p.0.collision_group.clone());
                }
                params_filter_of(&p.0)
            } else if let Some(data) = params_proxy_table(lua, v) {
                let (f, g) = params_filter_from_table(&data);
                group_owned = g;
                f
            } else {
                // library.luau's params: their field table, read in place
                // (no __index per field, no copy of the filter list).
                let fields = params_fields(lua, v);
                let list = fields.as_ref().map(|t| params_list_refs(lua, t));
                let fields = fields.map(Value::Table);
                let v = fields.as_ref().unwrap_or(v);
                let f = match list {
                    Some(list) => params_filter_with(v, list),
                    None => params_filter(v),
                };
                if let Value::String(s) = ud_value(v, "CollisionGroup") {
                    if let Ok(st) = s.to_str() {
                        if !st.is_empty() && &*st != "Default" {
                            group_owned = Some(st.to_string());
                        }
                    }
                }
                f
            }
        }
        _ => {
            let f = params_filter(v);
            if let Value::String(s) = ud_value(v, "CollisionGroup") {
                if let Ok(st) = s.to_str() {
                    if !st.is_empty() && &*st != "Default" {
                        group_owned = Some(st.to_string());
                    }
                }
            }
            f
        }
    };
    let group: &str = group_owned.as_deref().unwrap_or("Default");
    if let Ok(w) = world(lua) {
        if let Ok(g) = w.groups.lock() {
            let ver = g.version;
            if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
                if c.skip_groups_ver != ver {
                    c.skip_groups_ver = ver;
                    c.skip_groups_cache.clear();
                }
                if let Some(cached) = c.skip_groups_cache.get(group) {
                    f.skip_groups = cached.clone();
                } else {
                    let list = g.uncollidable_with(group);
                    let entry = (!list.is_empty()).then(|| std::rc::Rc::new(list));
                    c.skip_groups_cache.insert(group.to_string(), entry.clone());
                    f.skip_groups = entry;
                }
            } else {
                let list = g.uncollidable_with(group);
                if !list.is_empty() {
                    f.skip_groups = Some(std::rc::Rc::new(list));
                }
            }
        }
    }
    f
}

/// `params_filter` from the params' own fields (what their getters return).
fn params_filter_of(q: &crate::ltypes::QueryParams) -> Filter {
    Filter {
        list: FilterRefs::from_iter_refs(q.filter.iter().filter_map(opt_inst)),
        include: q.is_include(),
        extra_exclude: None,
        extra_include: None,
        respect_collide: q.respect_can_collide,
        brute_force: q.brute_force_all_slow,
        tolerance: q.tolerance.max(0.0),
        max_parts: if q.max_parts > 0 { q.max_parts as usize } else { usize::MAX },
        skip_groups: None,
        ignore_water: q.ignore_water,
    }
}

fn params_filter(v: &Value) -> Filter {
    params_filter_with(v, FilterRefs::from_iter_refs(refs_in(&ud_value(v, "FilterDescendantsInstances"))))
}

/// A library.luau params' FilterDescendantsInstances as refs. That list is
/// private to the params (reads get a copy): AddToFilter only appends to it
/// and an assignment makes a new table, so the same table at the same
/// length holds the same Instances, and the last one read is reused.
fn params_list_refs(lua: &Lua, fields: &Table) -> FilterRefs {
    let list = fields.raw_get::<Value>("FilterDescendantsInstances").unwrap_or(Value::Nil);
    let Value::Table(t) = &list else {
        return FilterRefs::from_iter_refs(refs_in(&list));
    };
    let len = t.raw_len();
    let id = t.to_pointer() as usize;
    let slot = {
        let Some(c) = lua.app_data_ref::<QueryCache>() else {
            return FilterRefs::from_iter_refs(refs_in(&list));
        };
        match &c.params_list {
            // The slot still holding a table at that address means it is
            // this one (the truth test doesn't root the slot's value).
            Some((slot, last, n, refs)) if *last == id && *n == len && slot.raw_get::<bool>(1).unwrap_or(false) => {
                return refs.clone();
            }
            Some((slot, ..)) => Some(slot.clone()),
            None => None,
        }
    };
    let refs = FilterRefs::from_iter_refs(refs_in(&list));
    let slot = slot.or_else(|| {
        let slot = lua.create_table().ok()?;
        slot.set_metatable(Some(lua.create_table_from([("__mode", "v")]).ok()?)).ok()?;
        Some(slot)
    });
    if let Some(slot) = slot.filter(|slot| slot.raw_set(1, t).is_ok()) {
        if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
            c.params_list = Some((slot, id, len, refs.clone()));
        }
    }
    refs
}

fn params_filter_with(v: &Value, list: FilterRefs) -> Filter {
    let include = opt_ud::<LEnumItem>(&ud_value(v, "FilterType"))
        .is_some_and(|e| matches!(e.name.as_str(), "Include" | "Whitelist"));
    let extra_exclude = match ud_value(v, "ExcludeInstances") {
        Value::Table(t) => Some(FilterRefs::from_iter_refs(refs_in(&Value::Table(t)))),
        _ => None,
    };
    let extra_include = match ud_value(v, "IncludeInstances") {
        Value::Table(t) => Some(FilterRefs::from_iter_refs(refs_in(&Value::Table(t)))),
        _ => None,
    };
    let respect_collide = matches!(ud_value(v, "RespectCanCollide"), Value::Boolean(true));
    let brute_force = matches!(ud_value(v, "BruteForceAllSlow"), Value::Boolean(true));
    let ignore_water = matches!(ud_value(v, "IgnoreWater"), Value::Boolean(true));
    let tolerance = num(&ud_value(v, "Tolerance")).map(|n| (n as f32).max(0.0)).unwrap_or(0.0);
    let max_parts = num(&ud_value(v, "MaxParts"))
        .filter(|n| *n > 0.0)
        .map(|n| n as usize)
        .unwrap_or(usize::MAX);
    Filter {
        list,
        include,
        extra_exclude,
        extra_include,
        respect_collide,
        brute_force,
        tolerance,
        max_parts,
        skip_groups: None,
        ignore_water,
    }
}

/// Closest hit along origin + dir in `Workspace`.
fn cast(
    lua: &Lua,
    origin: Vec3,
    dir: Vec3,
    filter: &Filter,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32)>> {
    let Some(ws) = world(lua)?.d().workspace() else { return Ok(None) };
    cast_in(lua, ws, origin, dir, filter)
}

/// Closest hit along origin + dir (dir's length is the range) within `root`
/// (Workspace or WorldModel): (part, point, normal, distance).
fn cast_in(
    lua: &Lua,
    root: Ref,
    origin: Vec3,
    dir: Vec3,
    filter: &Filter,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32)>> {
    cast_swept_in(lua, root, origin, dir, filter, Vec3::ZERO, None)
}

/// A ray, or with `grow` > 0 a swept shape: each part's box grown by the
/// shape's half extents (a sphere's radius, a block's world half extents),
/// so the centre's ray against it is the sweep (Spherecast / Blockcast /
/// Shapecast). Parts the shape starts inside aren't hit, as in Roblox.
/// The grown box only narrows the parts down: `probe` (the swept shape's
/// query_shapes kind, size and turn) is then swept against each part's true
/// shape, and rays test balls / cylinders / wedges exactly too.
fn cast_swept_in(
    lua: &Lua,
    root: Ref,
    origin: Vec3,
    dir: Vec3,
    filter: &Filter,
    grow: Vec3,
    probe: Option<(u8, Vec3, glam::Mat3)>,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32)>> {
    let hit = cast_swept_once(lua, root, origin, dir, filter, grow, probe)?;
    match hit {
        Some(h) if !queryable(lua, root, h.0)? => {
            // The cache held a part that is destroyed or moved out of this
            // WorldRoot: rebuilt from the tree, then cast again.
            stale_query_part(lua, h.0, "cast");
            let again = cast_swept_once(lua, root, origin, dir, filter, grow, probe)?;
            Ok(match again {
                Some(h) if !queryable(lua, root, h.0)? => None,
                other => other,
            })
        }
        other => Ok(other),
    }
}

/// Whether `r` may come back from a world query against `root` (Workspace or
/// WorldModel): in the tree, owned directly by `root` (Terrain included under Workspace).
fn queryable(lua: &Lua, root: Ref, r: Ref) -> mlua::Result<bool> {
    let w = world(lua)?;
    let d = w.d();
    Ok(d.dom.get_by_ref(r).is_some() && query_root(d, r) == Some(root))
}

/// The nearest WorldRoot owns the part's spatial queries, including a
/// WorldModel parented outside Workspace.
fn query_root(d: &Document, part: Ref) -> Option<Ref> {
    let mut parent = d.dom.get_by_ref(part)?.parent();
    while let Some(instance) = d.dom.get_by_ref(parent) {
        if matches!(instance.class.as_str(), "Workspace" | "WorldModel") {
            return Some(parent);
        }
        parent = instance.parent();
    }
    None
}

/// A query met a cached part that is no longer queryable (the change
/// journal missed its removal): the cache is rebuilt on the next query, and
/// the first few are reported with what is known of the part.
fn stale_query_part(lua: &Lua, r: Ref, query: &str) {
    if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
        c.doc_id = 0;
    }
    static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
        let what = world(lua)
            .ok()
            .map(|w| match w.d().dom.get_by_ref(r) {
                Some(i) => format!("{} {:?} (not under Workspace: {})", i.class, i.name, w.full_name(r)),
                None => "destroyed".to_string(),
            })
            .unwrap_or_default();
        eprintln!("[query] {query}: stale part {r:?} in the query cache, {what}; rebuilt");
    }
}

fn cast_swept_once(
    lua: &Lua,
    root: Ref,
    origin: Vec3,
    dir: Vec3,
    filter: &Filter,
    grow: Vec3,
    probe: Option<(u8, Vec3, glam::Mat3)>,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32)>> {
    if !(origin.is_finite() && dir.is_finite() && grow.is_finite()) {
        return Ok(None);
    }
    let swept = grow != Vec3::ZERO;
    let len = dir.length();
    if !len.is_finite() || len < 1e-6 {
        return Ok(None);
    }
    let ray = rustudio_core::math::Ray {
        origin,
        dir: dir / len,
    };
    // (distance, part, the hit's world normal when not a box face, the
    // touching point when not on the ray)
    type Best = Option<(f32, QPart, Option<Vec3>, Option<Vec3>)>;
    let mut best: Best = None;
    let test = |p: &QPart, d: &Document, best: &mut Best| {
        if !filter.can_hit_part(p) {
            return;
        }
        // Boxes: entered from outside (a ray starting inside a part doesn't
        // hit it). MeshParts: their mesh's triangles, when the mesh is here.
        let mut normal: Option<Vec3> = None;
        let mut touch: Option<Vec3> = None;
        // The filter is asked once the part's box is met and before its
        // exact shape is: an excluded part (a car's own body, under its
        // wheels' casts) cost a convex sweep for nothing. None: not asked yet.
        let mut passes: Option<bool> = None;
        let mut filtered = |r: Ref| !*passes.get_or_insert_with(|| filter.passes(d, r));
        let t = if p.cvx != 0 {
            // Studio's collision pieces: the grown box only narrows down (a
            // probe may start inside the box yet outside every piece).
            let bxf = p.box_xf();
            if ray.hit_obb(&bxf, p.size + grow * 2.0).is_none_or(|t| best.is_some_and(|(bt, ..)| t >= bt)) {
                return;
            }
            if filtered(p.r) {
                return;
            }
            let scale = rustudio_physics::physics_mesh::scale(p.initial, p.size);
            if swept {
                let Some((kind, size, rot)) = probe else { return };
                let Some(shapes) = rustudio_physics::physics_mesh::shapes(p.cvx, scale, p.size) else { return };
                let start = rustudio_core::math::Xform { pos: ray.origin, rot };
                let Some((t, at, n)) =
                    rustudio_physics::query_shapes::sweep_pieces(
                        &start,
                        size,
                        kind,
                        ray.dir,
                        len,
                        &p.xf,
                        &shapes,
                    )
                else {
                    return;
                };
                normal = Some(n);
                touch = Some(at);
                t
            } else {
                let Some(pieces) = rustudio_physics::physics_mesh::pieces(p.cvx) else { return };
                let Some((t, n)) = rustudio_physics::physics_mesh::ray(&pieces, &p.xf, scale, ray.origin, ray.dir, len) else {
                    return;
                };
                normal = Some(n);
                t
            }
        } else if swept {
            // Exact shapes below: only a box the probe starts inside is out
            // (sweep_part then reports the start overlap).
            let Some(t) = (if probe.is_some() { ray.hit_obb(&p.xf, p.size + grow * 2.0) } else { ray.enter_obb(&p.xf, p.size + grow * 2.0) }) else {
                return;
            };
            match probe {
                Some((kind, size, rot)) => {
                    if best.is_some_and(|(bt, ..)| t >= bt) || filtered(p.r) {
                        return;
                    }
                    let start = rustudio_core::math::Xform { pos: ray.origin, rot };
                    let abs_size = size.abs();
                    let Some((t, mut at, n)) = rustudio_physics::query_shapes::sweep_part(
                        &start, abs_size, kind, ray.dir, len, &p.xf, p.size, p.shape,
                    ) else {
                        return;
                    };
                    if kind == rustudio_physics::query_shapes::BOX
                        && p.shape == rustudio_physics::query_shapes::BOX
                        && !p.mesh
                    {
                        let a = CastBox {
                            centre: glam::DVec3::from(ray.origin),
                            axes: [
                                glam::DVec3::from(rot.x_axis),
                                glam::DVec3::from(rot.y_axis),
                                glam::DVec3::from(rot.z_axis),
                            ],
                            half: glam::DVec3::from(size) * 0.5,
                        };
                        let b = CastBox {
                            centre: glam::DVec3::from(p.xf.pos),
                            axes: [
                                glam::DVec3::from(p.xf.rot.x_axis),
                                glam::DVec3::from(p.xf.rot.y_axis),
                                glam::DVec3::from(p.xf.rot.z_axis),
                            ],
                            half: glam::DVec3::from(p.size) * 0.5,
                        };
                        if let Some(w) = box_cast_witness(&a, glam::DVec3::from(dir), &b) {
                            at = w.as_vec3();
                        }
                    }
                    normal = Some(n);
                    touch = Some(at);
                    t
                }
                None => t,
            }
        } else if p.shape != rustudio_physics::query_shapes::BOX && !p.mesh {
            let Some((t, n)) = rustudio_physics::query_shapes::ray_part(&p.xf, p.size, p.shape, ray.origin, ray.dir)
            else {
                return;
            };
            normal = Some(n);
            t
        } else if p.mesh {
            let Some(_) = ray.hit_obb(&p.xf, p.size) else {
                return;
            };
            if filtered(p.r) {
                return;
            }
            // Borrowed when stored as MeshId; else the canonical lookup
            // (MeshContent and other stored names).
            let owned;
            let id = match d.dom.get_by_ref(p.r).and_then(|i| i.properties.get(&ustr("MeshId"))) {
                Some(Variant::ContentId(c)) => c.as_str(),
                _ => {
                    owned = match d.prop(p.r, "MeshId") {
                        Some(Variant::ContentId(c)) => c.as_str().to_string(),
                        // A union: its mesh (geometry_box already centred p.xf on it).
                        _ => rustudio_core::mesh::union_mesh(d, p.r).map(|m| m.id).unwrap_or_default(),
                    };
                    owned.as_str()
                }
            };
            let _m = rustudio_core::bench::scope("ray_mesh");
            match (!id.is_empty())
                .then(|| rustudio_core::mesh_bvh::for_mesh(id))
                .flatten()
            {
                Some(bvh) => {
                    rustudio_core::bench::add("ray_mesh_tris", 0.0, bvh.tris.len() as u64);
                    let inv = p.xf.rot.transpose();
                    let size = p.size.max(Vec3::splat(1e-4));
                    let o = (inv * (ray.origin - p.xf.pos)) / size;
                    let dl = (inv * ray.dir) / size;
                    let Some((t, n)) = bvh.ray_normal(o, dl) else {
                        return;
                    };
                    // Unit-mesh normal to world: inverse-transpose of the scale.
                    normal = Some((p.xf.rot * (n / size)).normalize_or_zero());
                    t
                }
                None => {
                    let Some(t) = ray.enter_obb(&p.xf, p.size) else {
                        return;
                    };
                    t
                }
            }
        } else {
            // A ray that only touches an edge or corner (no length inside)
            // misses the box, as in Studio (a diagonal ray through a wall's
            // corner edge passes it).
            let Some(t) = ray.enter_obb(&p.xf, p.size) else {
                return;
            };
            if ray_box_chord(&ray, &p.xf, p.size) <= 1e-4 {
                return;
            }
            t
        };
        if t < 0.0 || t >= len || best.is_some_and(|(bt, ..)| t >= bt) {
            return;
        }
        if !filtered(p.r) {
            *best = Some((t, *p, normal, touch));
        }
    };
    // Along the ray a few grid cells at a time; stop once a hit is nearer
    // than the next stretch.
    let parts_scope = rustudio_core::bench::scope("ray_parts");
    if filter.include && filter.list.is_empty() {
        return Ok(None);
    }
    let is_workspace = world(lua)?.d().workspace() == Some(root);
    let mut skip_terrain = !is_workspace;
    if !is_workspace {
        let w = world(lua)?;
        let d = w.d();
        let wm_parts = world_model_parts(d, root);
        for p in &wm_parts {
            test(p, d, &mut best);
        }
    } else {
        {
            let _q = rustudio_core::bench::scope("ray_query_sync");
            query_parts(lua)?;
        }
        let w = world(lua)?;
        let d = w.d();
        // Fast path: Include filter naming 1..=4 leaf BaseParts (e.g. NavGrid's
        // innerFloors casting against one Terrain MeshPart millions of times).
        // Test only those parts directly instead of scanning the grid & big set.
        let direct_done = if filter.include {
            if let Some(roots) = filter.list.small_slice() {
                if let Some(c) = lua.app_data_ref::<QueryCache>() {
                    let all_leaf_parts = roots.iter().all(|r| {
                        c.index.contains_key(r)
                            && d.dom.get_by_ref(*r).is_some_and(|i| {
                                i.children().iter().all(|ch| {
                                    !c.is_part_readonly(d, *ch)
                                        && d.dom
                                            .get_by_ref(*ch)
                                            .is_some_and(|ci| ci.children().is_empty())
                                })
                            })
                    });
                    if all_leaf_parts {
                        for r in roots {
                            if let Some(&idx) = c.index.get(r) {
                                if let Some(p) = c.parts.get(idx) {
                                    test(p, d, &mut best);
                                }
                            }
                        }
                        skip_terrain = true;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        if !direct_done {
            let mut refs = lua
                .app_data_mut::<QueryCache>()
                .map(|mut c| std::mem::take(&mut c.scratch_refs))
                .unwrap_or_default();
            let step = mech::QUERY_GRID_CELL * 4.0;
            let mut t0 = 0.0f32;
            let mut scanned_all = false;
            let mut big_done = false;
            let ray_lo = origin.min(origin + dir) - grow;
            let ray_hi = origin.max(origin + dir) + grow;
            if let Some(c) = lua.app_data_ref::<QueryCache>() {
                while t0 < len && !scanned_all {
                    let t1 = (t0 + step).min(len);
                    let (a, b) = (ray.at(t0), ray.at(t1));
                    refs.clear();
                    let gridded = c.grid.in_box_into(a.min(b) - grow, a.max(b) + grow, &mut refs);
                    if gridded {
                        // Parts too big for the grid: once per ray, AABB-culled against the ray box.
                        if !big_done {
                            big_done = true;
                            refs.extend(c.grid.big.iter().filter_map(|(r, (plo, phi))| {
                                let overlap = !(plo.is_finite() && phi.is_finite())
                                    || (plo.x <= ray_hi.x
                                        && phi.x >= ray_lo.x
                                        && plo.y <= ray_hi.y
                                        && phi.y >= ray_lo.y
                                        && plo.z <= ray_hi.z
                                        && phi.z >= ray_lo.z);
                                overlap.then_some((*r, u32::MAX))
                            }));
                        }
                        for &(r, hint) in &refs {
                            if let Some(p) = c.part(r, hint) {
                                test(p, d, &mut best);
                            }
                        }
                    } else {
                        for p in c.parts.iter() {
                            test(p, d, &mut best);
                        }
                        scanned_all = true;
                    }
                    if best.is_some_and(|(bt, ..)| bt <= t1) || t1 <= t0 {
                        break;
                    }
                    t0 = t1;
                }
            }
            if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
                refs.clear();
                c.scratch_refs = refs;
            }
        }
    }
    // Terrain: rays meet its surface, sweeps its surface with the shape.
    if !skip_terrain {
        drop(parts_scope);
        let _t = rustudio_core::bench::scope("ray_terrain");
        let terrain = match probe {
            Some(pr) if swept => terrain_sweep(lua, pr, ray.origin, grow, ray.dir, len, filter.ignore_water)?,
            _ => terrain_hit(lua, ray.origin, ray.dir, len, filter.ignore_water)?,
        };
        let passes = terrain.as_ref().is_some_and(|(r, ..)| {
            world(lua).is_ok_and(|w| filter.passes(w.d(), *r))
        });
        if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
            c.terrain_material = None;
        }
        if let (true, Some((r, point, n, t, m))) = (passes, terrain) {
            if best.as_ref().is_none_or(|(bt, ..)| t < *bt) {
                if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
                    c.terrain_material = Some(m);
                }
                return Ok(Some((r, point, n, t)));
            }
        }
    } else {
        drop(parts_scope);
        if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
            c.terrain_material = None;
        }
    }
    Ok(best.map(|(t, p, shape_normal, touch)| {
        let point = ray.at(t);
        if let Some(n) = shape_normal {
            return (p.r, touch.unwrap_or(point), n, t);
        }
        // Normal of the box face the ray enters through (of the grown box for
        // a sweep): the slab entered last; through an edge or corner, the
        // faces entered there together, summed (Studio: a ray into a corner
        // gets (-1, -1, 1) / √3). A face along the ray isn't entered (from
        // x = -150 along +Z into a wall whose side is at x = -150: its front
        // face, (0, 0, -1)).
        let inv = p.xf.rot.transpose();
        let (lo, ld) = (inv * (ray.origin - p.xf.pos), inv * ray.dir);
        let half = ((p.size + grow * 2.0) * 0.5).max(Vec3::splat(1e-4));
        let mut slabs = [f32::NEG_INFINITY; 3];
        for k in 0..3 {
            if ld[k].abs() >= 1e-8 {
                slabs[k] = ((-half[k] - lo[k]) / ld[k]).min((half[k] - lo[k]) / ld[k]);
            }
        }
        let enter = slabs[0].max(slabs[1]).max(slabs[2]);
        let mut n = Vec3::ZERO;
        for k in 0..3 {
            if slabs[k].is_finite() && (enter - slabs[k]) * ld[k].abs() <= 1e-4 {
                n[k] = -ld[k].signum();
            }
        }
        let n = p.xf.rot * if n == Vec3::ZERO { -ld } else { n }.normalize_or_zero();
        // A sweep reports where the shape touches the part: back from the
        // centre by the shape's extent along the normal.
        let touch = if swept {
            point - n * (n.abs().dot(grow))
        } else {
            point
        };
        (p.r, touch, n, t)
    }))
}

// Box-vs-box Blockcast/Shapecast hit Position witness (GJK subsimplex cast),
// adapted from roblox-engine-emulator (world/box_cast.rs).
struct CastBox {
    centre: glam::DVec3,
    axes: [glam::DVec3; 3],
    half: glam::DVec3,
}

impl CastBox {
    fn support(&self, d: glam::DVec3) -> glam::DVec3 {
        let mut corner = glam::DVec3::ZERO;
        for (i, axis) in self.axes.iter().enumerate() {
            let sign = if axis.dot(d) < 0.0 { -1.0 } else { 1.0 };
            corner += *axis * (sign * self.half[i]);
        }
        self.centre + corner
    }
}

fn box_cast_witness(a: &CastBox, motion: glam::DVec3, b: &CastBox) -> Option<glam::DVec3> {
    const STOP: f64 = 1e-4;
    let r = motion;
    let mut lambda = 0.0;
    let mut v = a.support(-r) - b.support(r);
    let mut simplex: Vec<(glam::DVec3, glam::DVec3)> = Vec::with_capacity(5);
    let mut weights: Vec<f64> = Vec::new();
    let mut distance = v.length_squared();
    let mut steps = 0;
    while distance > STOP && steps < 32 {
        steps += 1;
        let on_b = b.support(v);
        let q = a.support(-v) - on_b;
        if lambda > 1.0 {
            return None;
        }
        let vw = v.dot(q + r * lambda);
        if vw > 0.0 {
            let vr = v.dot(r);
            if vr >= -1e-14 {
                return None;
            }
            lambda -= vw / vr;
        }
        if !simplex.iter().any(|&(p, _)| {
            (q - p)
                .abs()
                .cmple(glam::DVec3::splat(1e-8) + p.abs() * 1e-5)
                .all()
        }) {
            simplex.push((q, on_b));
        }
        let points: Vec<glam::DVec3> = simplex.iter().map(|&(p, _)| p + r * lambda).collect();
        let (squared, closest, kept, subset) = box_cast_closest_hull(&points)?;
        distance = squared;
        v = closest;
        simplex = subset.iter().map(|&i| simplex[i]).collect();
        weights = kept;
    }
    if weights.is_empty() {
        return None;
    }
    Some(
        simplex
            .iter()
            .zip(&weights)
            .fold(glam::DVec3::ZERO, |sum, (&(_, on_b), &weight)| sum + on_b * weight),
    )
}

fn box_cast_closest_hull(
    points: &[glam::DVec3],
) -> Option<(f64, glam::DVec3, Vec<f64>, Vec<usize>)> {
    let mut best: Option<(f64, glam::DVec3, Vec<f64>, Vec<usize>)> = None;
    for size in 1..=points.len() {
        let mut pick: Vec<usize> = (0..size).collect();
        loop {
            let sub_pts: Vec<glam::DVec3> = pick.iter().map(|&i| points[i]).collect();
            if let Some(weights) = box_cast_affine_weights(&sub_pts) {
                if !weights.iter().any(|&w| w < -1e-12) {
                    let x = pick
                        .iter()
                        .zip(&weights)
                        .fold(glam::DVec3::ZERO, |sum, (&i, &w)| sum + points[i] * w);
                    let squared = x.dot(x);
                    if best.as_ref().is_none_or(|b| squared < b.0 - 1e-15) {
                        best = Some((squared, x, weights, pick.clone()));
                    }
                }
            }
            let Some(i) = (0..size).rev().find(|&i| pick[i] < points.len() - size + i) else {
                break;
            };
            pick[i] += 1;
            for j in i + 1..size {
                pick[j] = pick[j - 1] + 1;
            }
        }
    }
    best
}

fn box_cast_affine_weights(p: &[glam::DVec3]) -> Option<Vec<f64>> {
    let n = p.len() - 1;
    if n == 0 {
        return Some(vec![1.0]);
    }
    let edges: Vec<glam::DVec3> = p[1..].iter().map(|&e| e - p[0]).collect();
    let mut g: Vec<Vec<f64>> = (0..n)
        .map(|i| {
            (0..n)
                .map(|j| edges[i].dot(edges[j]))
                .chain([-edges[i].dot(p[0])])
                .collect()
        })
        .collect();
    for col in 0..n {
        let pivot = (col..n).max_by(|&a, &b| g[a][col].abs().total_cmp(&g[b][col].abs()))?;
        if g[pivot][col] == 0.0 {
            return None;
        }
        g.swap(col, pivot);
        let (above, below) = g.split_at_mut(col + 1);
        let pivot_row = &above[col];
        for row in below.iter_mut() {
            let factor = row[col] / pivot_row[col];
            for (x, top) in row[col..=n].iter_mut().zip(&pivot_row[col..=n]) {
                *x -= factor * top;
            }
        }
    }
    let mut mu = vec![0.0; n];
    for row in (0..n).rev() {
        let tail: f64 = (row + 1..n).map(|k| g[row][k] * mu[k]).sum();
        mu[row] = (g[row][n] - tail) / g[row][row];
    }
    Some(std::iter::once(1.0 - mu.iter().sum::<f64>()).chain(mu).collect())
}

/// How long a ray stays inside a box (0 when it misses or only touches it).
fn ray_box_chord(ray: &rustudio_core::math::Ray, xf: &Xform, size: Vec3) -> f32 {
    let inv = xf.rot.transpose();
    let (o, d) = (inv * (ray.origin - xf.pos), inv * ray.dir);
    let h = size * 0.5;
    let (mut a, mut b) = (f32::NEG_INFINITY, f32::INFINITY);
    for k in 0..3 {
        if d[k].abs() < 1e-8 {
            if o[k] < -h[k] || o[k] > h[k] {
                return 0.0;
            }
        } else {
            let (t1, t2) = ((-h[k] - o[k]) / d[k], (h[k] - o[k]) / d[k]);
            a = a.max(t1.min(t2));
            b = b.min(t1.max(t2));
        }
    }
    (b - a).max(0.0)
}

/// Parts a query has to look at: with an include list just the parts in it.
fn candidates(lua: &Lua, filter: &Filter) -> mlua::Result<std::rc::Rc<Vec<QPart>>> {
    if filter.include {
        // The listed parts as the (current) query cache holds them: every
        // BasePart under Workspace is in it.
        let all = query_parts(lua)?;
        let w = world(lua)?;
        let d = w.d();
        let c = lua.app_data_ref::<QueryCache>();
        let mut out = Vec::new();
        filter.list.for_each(|root| {
            for i in d.dom.descendants_of(root) {
                let r = i.referent();
                match c.as_ref().and_then(|c| c.index.get(&r)).and_then(|k| all.get(*k)) {
                    Some(p) if p.r == r => out.push(*p),
                    _ => {
                        if let Some(p) = qpart(d, r) {
                            out.push(p);
                        }
                    }
                }
            }
        });
        return Ok(std::rc::Rc::new(out));
    }
    query_parts(lua)
}

fn part_aabb(p: &QPart) -> (Vec3, Vec3) {
    let xf = p.box_xf();
    let h = p.size * 0.5;
    let r = xf.rot;
    let ext = r.x_axis.abs() * h.x + r.y_axis.abs() * h.y + r.z_axis.abs() * h.z;
    (xf.pos - ext, xf.pos + ext)
}

/// PathfindingService's view of the world near a box (geometry_nav.rs):
/// the Workspace parts the grid has there, in the cache's order (stable for
/// a given history of edits), and the terrain voxels, both kept current
/// from the document journal instead of a walk over Workspace and a
/// terrain decode per path request.
pub(crate) fn nav_world(lua: &Lua, lo: Vec3, hi: Vec3) -> mlua::Result<crate::runtime::domains::geometry::nav::NavWorld> {
    query_parts(lua)?;
    let parts = {
        let Some(c) = lua.app_data_ref::<QueryCache>() else {
            return Ok(Default::default());
        };
        Some(match c.grid.in_box(lo, hi) {
            Some(refs) => {
                let mut v: Vec<(usize, Ref)> = refs.into_iter().filter_map(|r| c.index.get(&r).map(|i| (*i, r))).collect();
                v.sort_unstable_by_key(|e| e.0);
                v.into_iter().map(|e| e.1).collect()
            }
            // Too many cells for the grid: the flat list, by bounds.
            None => c
                .parts
                .iter()
                .filter(|p| {
                    let (a, b) = part_aabb(p);
                    !(a.cmpgt(hi).any() || b.cmplt(lo).any())
                })
                .map(|p| p.r)
                .collect(),
        })
    };
    let voxels = Some(terrain_state(lua)?.map(|(_, v, (blo, bhi))| {
        let cell = |x: f32, up: bool| {
            let c = x / rustudio_core::terrain::VOXEL;
            (if up { c.round() as i32 - 1 } else { c.round() as i32 })
        };
        let b = (
            [cell(blo.x, false), cell(blo.y, false), cell(blo.z, false)],
            [cell(bhi.x, true), cell(bhi.y, true), cell(bhi.z, true)],
        );
        (v, b)
    }));
    Ok(crate::runtime::domains::geometry::nav::NavWorld { parts, voxels })
}

#[derive(Clone, Copy)]
enum OverlapShape {
    /// Axis-aligned box `[lo, hi]` (legacy `FindPartsInRegion3*` & broadphase).
    Aabb(Vec3, Vec3),
    /// Oriented box `(cframe, clamped_size)` (`GetPartBoundsInBox`).
    Obb(Xform, Vec3),
    /// Sphere `(center, radius)` (`GetPartBoundsInRadius`).
    Sphere(Vec3, f32),
}

impl OverlapShape {
    #[inline]
    fn broadphase_aabb(&self, tol: f32) -> (Vec3, Vec3) {
        let tol = tol.max(0.0);
        match *self {
            OverlapShape::Aabb(lo, hi) => (lo - Vec3::splat(tol), hi + Vec3::splat(tol)),
            OverlapShape::Obb(cf, size) => {
                let h = size * 0.5;
                let r = cf.rot;
                let ext = r.x_axis.abs() * h.x
                    + r.y_axis.abs() * h.y
                    + r.z_axis.abs() * h.z
                    + Vec3::splat(tol);
                (cf.pos - ext, cf.pos + ext)
            }
            OverlapShape::Sphere(c, r) => {
                let rr = r + tol;
                (c - Vec3::splat(rr), c + Vec3::splat(rr))
            }
        }
    }

    #[inline]
    fn hits_part(&self, p: &QPart, tol: f32) -> bool {
        let tol = tol.max(0.0);
        match *self {
            OverlapShape::Aabb(lo, hi) => {
                let (plo, phi) = part_aabb(p);
                plo.cmple(hi + Vec3::splat(tol)).all() && phi.cmpge(lo - Vec3::splat(tol)).all()
            }
            OverlapShape::Obb(cf, size) => {
                let bxf = p.box_xf();
                if tol == 0.0 {
                    rustudio_physics::query_shapes::obb_obb(&cf, size, &bxf, p.size)
                } else {
                    rustudio_physics::query_shapes::part_part_tol(
                        &cf,
                        size,
                        rustudio_physics::query_shapes::BOX,
                        &bxf,
                        p.size,
                        rustudio_physics::query_shapes::BOX,
                        tol,
                    )
                }
            }
            OverlapShape::Sphere(c, r) => {
                rustudio_physics::query_shapes::sphere_obb(c, r + tol, &p.box_xf(), p.size)
            }
        }
    }
}

/// Zero-copy read of the live Workspace.Terrain voxels (preferring an unflushed
/// same-frame `World::terrain_edit` over cached `terrain_state`), used by
/// spatial overlap queries so same-frame terrain edits are immediately visible
/// while preserving deferred raycast visibility.
fn with_live_terrain<T>(
    lua: &Lua,
    f: impl FnOnce(&Document, Ref, &rustudio_core::terrain::Voxels, (Vec3, Vec3)) -> T,
) -> mlua::Result<Option<T>> {
    {
        let w = world(lua)?;
        if let Some((r, ref v)) = w.terrain_edit {
            if v.count() == 0 {
                return Ok(None);
            }
            let Some((lo, hi)) = v.world_bounds() else { return Ok(None) };
            return Ok(Some(f(w.d(), r, v, (Vec3::from(lo), Vec3::from(hi)))));
        }
    }
    let Some((r, v, bounds)) = terrain_state(lua)? else { return Ok(None) };
    let w = world(lua)?;
    Ok(Some(f(w.d(), r, &v, bounds)))
}

fn terrain_can_overlap(d: &Document, r: Ref, filter: &Filter) -> bool {
    let can_collide = !matches!(d.prop(r, "CanCollide"), Some(Variant::Bool(false)));
    let can_query = !matches!(d.prop(r, "CanQuery"), Some(Variant::Bool(false)));
    (filter.brute_force || ((can_query || can_collide) && (!filter.respect_collide || can_collide)))
        && filter.passes(d, r)
}

fn terrain_hits_shape(
    lua: &Lua,
    shape: OverlapShape,
    filter: &Filter,
) -> mlua::Result<Option<Ref>> {
    let tol = filter.tolerance.max(0.0);
    let (qlo, qhi) = shape.broadphase_aabb(tol);
    let hit = with_live_terrain(lua, |d, tr, v, (tlo, thi)| {
        if !terrain_can_overlap(d, tr, filter) {
            return None;
        }
        if tlo.x > qhi.x || thi.x < qlo.x
            || tlo.y > qhi.y || thi.y < qlo.y
            || tlo.z > qhi.z || thi.z < qlo.z
        {
            return None;
        }
        let overlapped = match shape {
            OverlapShape::Aabb(lo, hi) => {
                let c = (lo + hi) * 0.5;
                let cf = Xform { pos: c, rot: glam::Mat3::IDENTITY };
                let sz = (hi - lo).max(Vec3::ZERO);
                v.is_point_inside_solid(c.to_array())
                    || v.any_solid_surface_tri_in_box(qlo.to_array(), qhi.to_array(), |tri| {
                        rustudio_physics::query_shapes::part_overlaps_triangle(
                            &cf,
                            sz,
                            rustudio_physics::query_shapes::BOX,
                            tri.map(Vec3::from),
                            tol,
                        )
                    })
            }
            OverlapShape::Obb(cf, size) => {
                v.is_point_inside_solid(cf.pos.to_array())
                    || v.any_solid_surface_tri_in_box(qlo.to_array(), qhi.to_array(), |tri| {
                        rustudio_physics::query_shapes::part_overlaps_triangle(
                            &cf,
                            size,
                            rustudio_physics::query_shapes::BOX,
                            tri.map(Vec3::from),
                            tol,
                        )
                    })
            }
            OverlapShape::Sphere(c, r) => {
                v.is_point_inside_solid(c.to_array())
                    || v.any_solid_surface_tri_in_box(qlo.to_array(), qhi.to_array(), |tri| {
                        rustudio_physics::query_shapes::sphere_triangle(c, r + tol, tri.map(Vec3::from))
                    })
            }
        };
        overlapped.then_some(tr)
    })?;
    Ok(hit.flatten())
}

/// Parts (and optionally Terrain) within `root` (Workspace or WorldModel) whose
/// bounds overlap `shape` (with `filter.tolerance` outward expansion).
fn overlap_in(
    lua: &Lua,
    root: Ref,
    shape: OverlapShape,
    filter: &Filter,
    max: usize,
    include_terrain: bool,
) -> mlua::Result<Vec<Ref>> {
    let out = overlap_once(lua, root, shape, filter, max, include_terrain)?;
    let mut stale = None;
    for r in &out {
        if !queryable(lua, root, *r)? {
            stale = Some(*r);
            break;
        }
    }
    let Some(r) = stale else { return Ok(out) };
    stale_query_part(lua, r, "overlap");
    let out = overlap_once(lua, root, shape, filter, max, include_terrain)?;
    let mut keep = Vec::with_capacity(out.len());
    for r in out {
        if queryable(lua, root, r)? {
            keep.push(r);
        }
    }
    Ok(keep)
}

fn overlap_once(
    lua: &Lua,
    root: Ref,
    shape: OverlapShape,
    filter: &Filter,
    max: usize,
    include_terrain: bool,
) -> mlua::Result<Vec<Ref>> {
    if max == 0 || (filter.include && filter.list.is_empty()) {
        return Ok(Vec::new());
    }
    let tol = filter.tolerance.max(0.0);
    let (lo, hi) = shape.broadphase_aabb(tol);
    let is_workspace = world(lua)?.d().workspace() == Some(root);
    if !is_workspace {
        let w = world(lua)?;
        let d = w.d();
        let mut out = Vec::new();
        for p in world_model_parts(d, root) {
            if !filter.can_hit_part(&p) {
                continue;
            }
            if shape.hits_part(&p, tol) && filter.passes(d, p.r) {
                out.push(p.r);
                if out.len() >= max {
                    break;
                }
            }
        }
        return Ok(out);
    }

    query_parts(lua)?;
    let mut out = Vec::new();
    let mut gridded = false;
    {
        let w = world(lua)?;
        let d = w.d();
        if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
            let mut refs = std::mem::take(&mut c.scratch_refs);
            refs.clear();
            if c.grid.in_box_into(lo, hi, &mut refs) {
                gridded = true;
                for (r, (plo, phi)) in &c.grid.big {
                    if !(plo.is_finite() && phi.is_finite())
                        || (plo.x <= hi.x
                            && phi.x >= lo.x
                            && plo.y <= hi.y
                            && phi.y >= lo.y
                            && plo.z <= hi.z
                            && phi.z >= lo.z)
                    {
                        refs.push((*r, u32::MAX));
                    }
                }
                let stamp = c.next_seen_stamp();
                for &(r, hint) in &refs {
                    let idx = match c.parts.get(hint as usize) {
                        Some(p) if p.r == r => hint as usize,
                        _ => match c.index.get(&r) {
                            Some(&i) => i,
                            None => continue,
                        },
                    };
                    if c.seen_at[idx] == stamp {
                        continue;
                    }
                    c.seen_at[idx] = stamp;
                    let p = &c.parts[idx];
                    if !filter.can_hit_part(p) {
                        continue;
                    }
                    if shape.hits_part(p, tol) && filter.passes(d, p.r) {
                        out.push(p.r);
                        if out.len() >= max {
                            break;
                        }
                    }
                }
            }
            refs.clear();
            c.scratch_refs = refs;
        }
    }
    if !gridded {
        let parts = candidates(lua, filter)?;
        let w = world(lua)?;
        let d = w.d();
        for p in parts.iter() {
            if !filter.can_hit_part(p) {
                continue;
            }
            if shape.hits_part(p, tol) && filter.passes(d, p.r) {
                out.push(p.r);
                if out.len() >= max {
                    break;
                }
            }
        }
    }
    if include_terrain && out.len() < max {
        if let Some(tr) = terrain_hits_shape(lua, shape, filter)? {
            out.push(tr);
        }
    }
    Ok(out)
}

/// Workspace.Terrain with its voxels and their world bounds (studs), read
/// once per terrain change.
fn terrain_state(lua: &Lua) -> mlua::Result<Option<(Ref, std::sync::Arc<rustudio_core::terrain::Voxels>, (Vec3, Vec3))>> {
    let terrain = match lua.app_data_mut::<QueryCache>() {
        Some(c) if c.terrain_valid => c.terrain.clone(),
        Some(mut c) => {
            use rustudio_core::terrain::{bounds_union, voxel_bounds_to_world, Voxels};
            use rustudio_core::terrain_store::{resolve, Update};
            let all_bounds = |v: &Voxels| v.chunk_keys().filter_map(|k| Some((k, v.chunk_bounds(k)?))).collect();
            let c = &mut *c;
            let w = world(lua)?;
            let d = w.d();
            let r = d.workspace().and_then(|ws| d.find_child(ws, "Terrain"));
            let source = Voxels::smooth_grid_bytes(&d.dom).and_then(Result::ok);
            let shared = source.and_then(resolve).and_then(Result::ok);
            // A shared grid's stand-in: the copy takes the chunks that
            // changed and only their meshes are dropped.
            let follows = shared.as_ref().is_some_and(|s| c.terrain_shared.as_ref().is_some_and(|(h, _)| h.id() == s.id()))
                && c.terrain.as_ref().map(|t| t.0) == r;
            if let (true, Some(shared), Some((_, synced)), Some(t)) = (follows, &shared, c.terrain_shared.as_mut(), c.terrain.as_mut()) {
                let voxels = std::sync::Arc::make_mut(&mut t.1);
                let bounds = &mut c.terrain_chunk_bounds;
                match shared.update(voxels, synced) {
                    Update::Same => {}
                    Update::Chunks(changed) => {
                        for k in changed.solid.iter().chain(&changed.water) {
                            c.terrain_tris.remove(k);
                            c.terrain_water.remove(k);
                            c.terrain_index.remove(k);
                            match voxels.chunk_bounds(*k) {
                                Some(b) => bounds.insert(*k, b),
                                None => bounds.remove(k),
                            };
                        }
                    }
                    Update::Whole => {
                        c.terrain_tris.clear();
                        c.terrain_water.clear();
                        c.terrain_index.clear();
                        *bounds = all_bounds(&*voxels);
                    }
                }
                t.2 = bounds.values().copied().reduce(bounds_union).map(voxel_bounds_to_world);
                c.terrain_source = source.map(<[u8]>::to_vec);
            } else if c.terrain.as_ref().map(|t| t.0) != r || c.terrain_source.as_deref() != source {
                let decoded = match &shared {
                    Some(s) => {
                        let (v, rev) = s.snapshot();
                        c.terrain_shared = Some((s.clone(), rev));
                        c.terrain_chunk_bounds = all_bounds(&v);
                        Ok(v)
                    }
                    None => {
                        c.terrain_shared = None;
                        c.terrain_chunk_bounds.clear();
                        source.map_or(Err(String::new()), Voxels::decode)
                    }
                };
                c.terrain = match (r, decoded) {
                    (Some(r), Ok(v)) if v.count() > 0 || shared.is_some() => {
                        let bounds = match &shared {
                            Some(_) => c.terrain_chunk_bounds.values().copied().reduce(bounds_union).map(voxel_bounds_to_world),
                            None => v.world_bounds(),
                        };
                        Some((r, std::sync::Arc::new(v), bounds))
                    }
                    _ => None,
                };
                c.terrain_source = source.map(<[u8]>::to_vec);
                c.terrain_tris.clear();
                c.terrain_water.clear();
                c.terrain_index.clear();
            }
            c.terrain_valid = true;
            c.terrain.clone()
        }
        None => {
            let w = world(lua)?;
            let d = w.d();
            let r = d.workspace().and_then(|ws| d.find_child(ws, "Terrain"));
            match (r, rustudio_core::terrain::Voxels::from_dom(&d.dom)) {
                (Some(r), Some(Ok(v))) if v.count() > 0 => {
                    let bounds = v.world_bounds();
                    Some((r, std::sync::Arc::new(v), bounds))
                }
                _ => None,
            }
        }
    };
    Ok(terrain.and_then(|(r, v, b)| b.map(|(lo, hi)| (r, v, (Vec3::from(lo), Vec3::from(hi))))))
}

/// The chunk keys a world box touches (a chunk's surface reaches one voxel
/// past its corner; water's lies half a voxel lower still).
fn terrain_chunk_keys(lo: Vec3, hi: Vec3) -> impl Iterator<Item = [i32; 3]> {
    use rustudio_core::terrain::VOXEL;
    let chunk = VOXEL * 32.0;
    let a = ((lo - VOXEL) / chunk).floor().as_ivec3();
    let b = ((hi + VOXEL + Vec3::Y * rustudio_core::terrain::WATER_RAY_DROP) / chunk).floor().as_ivec3();
    (a.x..=b.x).flat_map(move |x| (a.y..=b.y).flat_map(move |y| (a.z..=b.z).map(move |z| [x, y, z])))
}

/// Terrain under a ray (WorldRoot:Raycast, the legacy FindPartOnRay family
/// and the play mouse): the smooth surface as drawn (each chunk's
/// triangles, material shapes included), front faces only, nearest along
/// the ray. Water is hit too (Studio's IgnoreWater defaults to false), on
/// its own surface half a voxel below the drawn one, unless `ignore_water`.
/// Returns (terrain, point, normal, distance, SmoothGrid material).
/// Round 19: rays never saw terrain; 2026-11-11: water.
fn terrain_hit(
    lua: &Lua,
    origin: Vec3,
    dir: Vec3,
    len: f32,
    ignore_water: bool,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32, u8)>> {
    use rustudio_core::terrain::VOXEL;
    let Some((r, v, (lo, hi))) = terrain_state(lua)? else {
        return Ok(None);
    };
    let (lo, hi) = (lo - VOXEL - Vec3::Y * rustudio_core::terrain::WATER_RAY_DROP, hi + VOXEL);
    let dir_n = dir.normalize_or_zero();
    // The stretch of the ray inside the terrain's bounds.
    let (mut t0, mut t1) = (0.0f32, len);
    for k in 0..3 {
        if dir_n[k].abs() < 1e-9 {
            if origin[k] < lo[k] || origin[k] > hi[k] {
                return Ok(None);
            }
            continue;
        }
        let (a, b) = ((lo[k] - origin[k]) / dir_n[k], (hi[k] - origin[k]) / dir_n[k]);
        t0 = t0.max(a.min(b));
        t1 = t1.min(a.max(b));
    }
    if t0 > t1 {
        return Ok(None);
    }
    let mut best: Option<(f32, Vec3, u8)> = None;
    let chunk = VOXEL * 32.0;
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    let mut t = t0;
    let step = chunk * 0.5;
    loop {
        let seg_end = (t + step).min(t1);
        let (a, b) = (origin + dir_n * t, origin + dir_n * seg_end);
        for key in terrain_chunk_keys(a.min(b), a.max(b)) {
            if !seen.insert(key) {
                continue;
            }
            let (tris, water) = terrain_chunk_tris(lua, &v, key, !ignore_water);
            // The chunk's nearest front-facing hit in [t0, t1] (the first
            // triangle among equals, as a scan in order finds it), through
            // its cell index.
            if !tris.is_empty() {
                let index = terrain_tri_index(lua, key, &tris);
                if let Some((d, i, w)) = index.ray(&tris, origin, dir_n, t0, t1) {
                    if best.is_none_or(|(bt, _, _)| d < bt) {
                        let tri = &tris[i];
                        let n = (tri.0[1] - tri.0[0]).cross(tri.0[2] - tri.0[0]).normalize_or_zero();
                        let k = if w.x >= w.y && w.x >= w.z { 0 } else if w.y >= w.z { 1 } else { 2 };
                        best = Some((d, n, tri.1[k]));
                    }
                }
            }
            for tri in water.iter().flat_map(|w| w.iter()) {
                if let Some((d, _)) = ray_triangle(origin, dir_n, tri) {
                    if d >= t0 && d <= t1 && best.is_none_or(|(bt, _, _)| d < bt) {
                        let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
                        best = Some((d, n, rustudio_core::terrain::WATER));
                    }
                }
            }
        }
        if best.is_some_and(|(bt, _, _)| bt <= seg_end) || seg_end >= t1 {
            break;
        }
        t = seg_end;
    }
    Ok(best.map(|(d, n, m)| (r, origin + dir_n * d, n, d, m)))
}

/// Raycast against a snapshot cached by `WorldRoot:CacheCurrentTerrain`.
fn raycast_cached_terrain(
    lua: &Lua,
    id: &str,
    origin: Vec3,
    dir: Vec3,
    ignore_water: bool,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32, u8)>> {
    use rustudio_core::terrain::VOXEL;
    let len = dir.length();
    if len <= 1e-9 || !len.is_finite() {
        return Ok(None);
    }
    let dir_n = dir / len;
    let Some(mut qc) = lua.app_data_mut::<QueryCache>() else {
        return Ok(None);
    };
    let Some(ct) = qc.cached_terrain.get_mut(id) else {
        return Ok(None);
    };
    let Some((lo, hi)) = ct.bounds else {
        return Ok(None);
    };
    let (lo, hi) = (lo - VOXEL - Vec3::Y * rustudio_core::terrain::WATER_RAY_DROP, hi + VOXEL);
    let (mut t0, mut t1) = (0.0f32, len);
    for k in 0..3 {
        if dir_n[k].abs() < 1e-9 {
            if origin[k] < lo[k] || origin[k] > hi[k] {
                return Ok(None);
            }
            continue;
        }
        let (a, b) = ((lo[k] - origin[k]) / dir_n[k], (hi[k] - origin[k]) / dir_n[k]);
        t0 = t0.max(a.min(b));
        t1 = t1.min(a.max(b));
    }
    if t0 > t1 {
        return Ok(None);
    }
    let terrain_ref = ct.terrain;
    let mut best: Option<(f32, Vec3, u8)> = None;
    let chunk = VOXEL * 32.0;
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    let mut t = t0;
    let step = chunk * 0.5;
    loop {
        let seg_end = (t + step).min(t1);
        let (a, b) = (origin + dir_n * t, origin + dir_n * seg_end);
        for key in terrain_chunk_keys(a.min(b), a.max(b)) {
            if !seen.insert(key) || !ct.voxels.chunk_near(key) {
                continue;
            }
            let solid = ct.tris.entry(key).or_insert_with(|| {
                let verts = rustudio_core::terrain::chunk_triangles(&ct.voxels, key, &|_| false);
                let tris: Vec<([Vec3; 3], [u8; 3])> = verts
                    .chunks_exact(3)
                    .map(|tri| {
                        let mats = [0, 1, 2].map(|i| tri[0].palette[i] / 3);
                        ([Vec3::from(tri[0].pos), Vec3::from(tri[1].pos), Vec3::from(tri[2].pos)], mats)
                    })
                    .collect();
                std::rc::Rc::new(tris)
            }).clone();
            if !solid.is_empty() {
                let index = ct.index.entry(key).or_insert_with(|| std::rc::Rc::new(TriIndex::build(&solid))).clone();
                if let Some((d, i, w)) = index.ray(&solid, origin, dir_n, t0, t1) {
                    if best.is_none_or(|(bt, _, _)| d < bt) {
                        let tri = &solid[i];
                        let n = (tri.0[1] - tri.0[0]).cross(tri.0[2] - tri.0[0]).normalize_or_zero();
                        let k = if w.x >= w.y && w.x >= w.z { 0 } else if w.y >= w.z { 1 } else { 2 };
                        best = Some((d, n, tri.1[k]));
                    }
                }
            }
            if !ignore_water {
                let wet = ct.water.entry(key).or_insert_with(|| {
                    let tris: Vec<[Vec3; 3]> = rustudio_core::terrain::chunk_water_triangles(&ct.voxels, key)
                        .into_iter()
                        .map(|tri| tri.map(Vec3::from))
                        .collect();
                    std::rc::Rc::new(tris)
                }).clone();
                for tri in wet.iter() {
                    if let Some((d, _)) = ray_triangle(origin, dir_n, tri) {
                        if d >= t0 && d <= t1 && best.is_none_or(|(bt, _, _)| d < bt) {
                            let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
                            best = Some((d, n, rustudio_core::terrain::WATER));
                        }
                    }
                }
            }
        }
        if best.is_some_and(|(bt, _, _)| bt <= seg_end) || seg_end >= t1 {
            break;
        }
        t = seg_end;
    }
    Ok(best.map(|(d, n, m)| (terrain_ref, origin + dir_n * d, n, d, m)))
}

/// Terrain against a swept shape (Spherecast / Blockcast / Shapecast):
/// `probe` is the query_shapes kind, size and turn, starting at `origin`,
/// with world half extents `ext`, moving along unit `dir` for `len`. The
/// same surfaces as `terrain_hit`; a shape that starts touching terrain
/// doesn't hit it (Studio). Returns (terrain, touching point, normal,
/// distance, material).
fn terrain_sweep(
    lua: &Lua,
    probe: (u8, Vec3, glam::Mat3),
    origin: Vec3,
    ext: Vec3,
    dir: Vec3,
    len: f32,
    ignore_water: bool,
) -> mlua::Result<Option<(Ref, Vec3, Vec3, f32, u8)>> {
    use rustudio_core::terrain::VOXEL;
    let Some((r, v, (lo, hi))) = terrain_state(lua)? else {
        return Ok(None);
    };
    let (lo, hi) = (lo - VOXEL - Vec3::Y * rustudio_core::terrain::WATER_RAY_DROP, hi + VOXEL);
    let end = origin + dir * len;
    let (plo, phi) = (origin.min(end) - ext, origin.max(end) + ext);
    if plo.cmpgt(hi).any() || phi.cmplt(lo).any() {
        return Ok(None);
    }
    let start = rustudio_core::math::Xform { pos: origin, rot: probe.2 };
    let chunk = VOXEL * 32.0;
    let step = chunk * 0.5;
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    // (distance, point, normal, material)
    let mut best: Option<(f32, Vec3, Vec3, u8)> = None;
    let mut t = 0.0f32;
    let mut cand: Vec<(usize, [Vec3; 3])> = Vec::new();
    let mut mats: Vec<[u8; 3]> = Vec::new();
    loop {
        let seg_end = (t + step).min(len);
        let (a, b) = (origin + dir * t, origin + dir * seg_end);
        let (slo, shi) = (a.min(b) - ext, a.max(b) + ext);
        cand.clear();
        mats.clear();
        for key in terrain_chunk_keys(slo, shi) {
            if !seen.insert(key) {
                continue;
            }
            let (tris, water) = terrain_chunk_tris(lua, &v, key, !ignore_water);
            let near = |p: &[Vec3; 3]| {
                let (tl, th) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
                tl.cmple(phi).all() && th.cmpge(plo).all()
            };
            // The triangles in the cells the swept box meets, in index
            // order (the same candidates, in the same order, as a scan).
            let index = (!tris.is_empty()).then(|| terrain_tri_index(lua, key, &tris));
            let picked = index.as_ref().map(|ix| ix.in_box(plo, phi));
            let all: Box<dyn Iterator<Item = usize>> = match &picked {
                Some(list) => Box::new(list.iter().map(|i| *i as usize)),
                None => Box::new(0..tris.len()),
            };
            for i in all {
                let (p, m) = &tris[i];
                if near(p) {
                    cand.push((mats.len(), *p));
                    mats.push(*m);
                }
            }
            for p in water.iter().flat_map(|w| w.iter()) {
                if near(p) {
                    cand.push((mats.len(), *p));
                    mats.push([rustudio_core::terrain::WATER; 3]);
                }
            }
        }
        let hit = rustudio_physics::query_shapes::sweep_triangles(&start, probe.1, probe.0, dir, len, &cand);
        match hit {
            Err(()) => return Ok(None),
            Ok(Some((i, d, at, n))) if best.is_none_or(|(bt, ..)| d < bt) => {
                let tri = cand.iter().find(|(k, _)| *k == i).map(|c| c.1).unwrap_or([at; 3]);
                // The material of the triangle corner nearest the contact.
                let k = (0..3)
                    .min_by(|x, y| at.distance_squared(tri[*x]).total_cmp(&at.distance_squared(tri[*y])))
                    .unwrap_or(0);
                best = Some((d, at, n, mats[i][k]));
            }
            _ => {}
        }
        if best.is_some_and(|(bt, ..)| bt <= seg_end) || seg_end >= len {
            break;
        }
        t = seg_end;
    }
    Ok(best.map(|(d, at, n, m)| (r, at, n, d, m)))
}

/// One chunk's terrain triangles (positions, corner materials) and, when
/// `water`, its water surface for rays; cached until the terrain changes.
#[allow(clippy::type_complexity)]
fn terrain_chunk_tris(
    lua: &Lua,
    v: &rustudio_core::terrain::Voxels,
    key: [i32; 3],
    water: bool,
) -> (std::rc::Rc<Vec<([Vec3; 3], [u8; 3])>>, Option<std::rc::Rc<Vec<[Vec3; 3]>>>) {
    thread_local! {
        static NONE: (std::rc::Rc<Vec<([Vec3; 3], [u8; 3])>>, std::rc::Rc<Vec<[Vec3; 3]>>) = Default::default();
    }
    // Empty space (most of a long ray over a big map): nothing to mesh.
    if !v.chunk_near(key) {
        return NONE.with(|(s, w)| (s.clone(), water.then(|| w.clone())));
    }
    let solid = match lua.app_data_ref::<QueryCache>().and_then(|c| c.terrain_tris.get(&key).cloned()) {
        Some(t) => t,
        None => {
            let verts = rustudio_core::terrain::chunk_triangles(v, key, &|_| false);
            let tris: Vec<([Vec3; 3], [u8; 3])> = verts
                .chunks_exact(3)
                .map(|t| {
                    let mats = [0, 1, 2].map(|i| t[0].palette[i] / 3);
                    ([Vec3::from(t[0].pos), Vec3::from(t[1].pos), Vec3::from(t[2].pos)], mats)
                })
                .collect();
            let tris = std::rc::Rc::new(tris);
            if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
                c.terrain_tris.insert(key, tris.clone());
            }
            tris
        }
    };
    if !water {
        return (solid, None);
    }
    let wet = match lua.app_data_ref::<QueryCache>().and_then(|c| c.terrain_water.get(&key).cloned()) {
        Some(t) => t,
        None => {
            let tris: Vec<[Vec3; 3]> = rustudio_core::terrain::chunk_water_triangles(v, key)
                .into_iter()
                .map(|t| t.map(Vec3::from))
                .collect();
            let tris = std::rc::Rc::new(tris);
            if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
                c.terrain_water.insert(key, tris.clone());
            }
            tris
        }
    };
    (solid, Some(wet))
}

/// A uniform grid of cells over a chunk's triangles (by bounding box,
/// grown by `TriIndex::PAD`), in compressed rows: cell c's triangles are
/// `items[starts[c]..starts[c + 1]]`, in index order.
pub(crate) struct TriIndex {
    lo: Vec3,
    n: [i32; 3],
    starts: Vec<u32>,
    items: Vec<u32>,
}

impl TriIndex {
    const CELL: f32 = 8.0;
    /// Studs a triangle's box and a ray stretch's box are grown by: a hit
    /// point the triangle test puts a hair outside the triangle still lies
    /// in a cell the ray visits.
    const PAD: f32 = 0.01;

    fn build(tris: &[([Vec3; 3], [u8; 3])]) -> TriIndex {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for (t, _) in tris {
            lo = lo.min(t[0]).min(t[1]).min(t[2]);
            hi = hi.max(t[0]).max(t[1]).max(t[2]);
        }
        lo -= Vec3::splat(Self::PAD);
        hi += Vec3::splat(Self::PAD);
        let span = ((hi - lo) / Self::CELL).ceil().max(Vec3::ONE).min(Vec3::splat(64.0));
        let n = [span.x as i32, span.y as i32, span.z as i32];
        let mut idx = TriIndex { lo, n, starts: vec![0; (n[0] * n[1] * n[2]) as usize + 1], items: Vec::new() };
        let range = |t: &[Vec3; 3], idx: &TriIndex| {
            let a = t[0].min(t[1]).min(t[2]) - Vec3::splat(Self::PAD);
            let b = t[0].max(t[1]).max(t[2]) + Vec3::splat(Self::PAD);
            (idx.cell_of(a), idx.cell_of(b))
        };
        for (t, _) in tris {
            let (a, b) = range(t, &idx);
            for x in a[0]..=b[0] {
                for y in a[1]..=b[1] {
                    for z in a[2]..=b[2] {
                        let c = idx.flat([x, y, z]);
                        idx.starts[c + 1] += 1;
                    }
                }
            }
        }
        for c in 1..idx.starts.len() {
            idx.starts[c] += idx.starts[c - 1];
        }
        let mut fill = idx.starts.clone();
        idx.items = vec![0; *idx.starts.last().unwrap_or(&0) as usize];
        for (i, (t, _)) in tris.iter().enumerate() {
            let (a, b) = range(t, &idx);
            for x in a[0]..=b[0] {
                for y in a[1]..=b[1] {
                    for z in a[2]..=b[2] {
                        let c = idx.flat([x, y, z]);
                        idx.items[fill[c] as usize] = i as u32;
                        fill[c] += 1;
                    }
                }
            }
        }
        idx
    }

    /// The triangles whose cells meet the box (a superset of those whose
    /// boxes do), each once, in index order.
    fn in_box(&self, lo: Vec3, hi: Vec3) -> Vec<u32> {
        let pad = Vec3::splat(Self::PAD);
        let top = self.lo + Vec3::new(self.n[0] as f32, self.n[1] as f32, self.n[2] as f32) * Self::CELL;
        if (hi + pad).cmplt(self.lo).any() || (lo - pad).cmpgt(top).any() {
            return Vec::new();
        }
        let (a, b) = (self.cell_of(lo - pad), self.cell_of(hi + pad));
        let mut out = Vec::new();
        for x in a[0]..=b[0] {
            for y in a[1]..=b[1] {
                for z in a[2]..=b[2] {
                    let c = self.flat([x, y, z]);
                    out.extend_from_slice(&self.items[self.starts[c] as usize..self.starts[c + 1] as usize]);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn cell_of(&self, p: Vec3) -> [i32; 3] {
        let c = ((p - self.lo) / Self::CELL).floor();
        [
            (c.x as i32).clamp(0, self.n[0] - 1),
            (c.y as i32).clamp(0, self.n[1] - 1),
            (c.z as i32).clamp(0, self.n[2] - 1),
        ]
    }

    fn flat(&self, c: [i32; 3]) -> usize {
        ((c[0] * self.n[1] + c[1]) * self.n[2] + c[2]) as usize
    }

    /// The nearest front-facing hit of the ray (unit `dir`) at a distance in
    /// [t0, t1]: (distance, triangle, barycentric weights), the lowest
    /// triangle index among equal distances: what testing every triangle
    /// in order with `ray_triangle` finds. Walks the ray a cell length at
    /// a time and stops once a hit lies inside the stretch walked.
    fn ray(&self, tris: &[([Vec3; 3], [u8; 3])], o: Vec3, dir: Vec3, t0: f32, t1: f32) -> Option<(f32, usize, Vec3)> {
        // The ray's stretch inside the index's box.
        let hi = self.lo + Vec3::new(self.n[0] as f32, self.n[1] as f32, self.n[2] as f32) * Self::CELL;
        let (mut ta, mut tb) = (t0, t1);
        for k in 0..3 {
            if dir[k].abs() < 1e-9 {
                if o[k] < self.lo[k] || o[k] > hi[k] {
                    return None;
                }
                continue;
            }
            let (a, b) = ((self.lo[k] - o[k]) / dir[k], (hi[k] - o[k]) / dir[k]);
            ta = ta.max(a.min(b));
            tb = tb.min(a.max(b));
        }
        if ta > tb {
            return None;
        }
        thread_local!(static SEEN: std::cell::RefCell<(Vec<u32>, u32)> = const { std::cell::RefCell::new((Vec::new(), 0)) });
        SEEN.with(|seen| {
            let mut seen = seen.borrow_mut();
            let (stamps, gen) = &mut *seen;
            if stamps.len() < tris.len() {
                stamps.resize(tris.len(), 0);
            }
            *gen = gen.wrapping_add(1);
            if *gen == 0 {
                stamps.iter_mut().for_each(|s| *s = 0);
                *gen = 1;
            }
            let g = *gen;
            let mut best: Option<(f32, usize, Vec3)> = None;
            let pad = Vec3::splat(Self::PAD);
            let mut t = ta;
            loop {
                let end = (t + Self::CELL).min(tb);
                let (p, q) = (o + dir * t, o + dir * end);
                let (a, b) = (self.cell_of(p.min(q) - pad), self.cell_of(p.max(q) + pad));
                for x in a[0]..=b[0] {
                    for y in a[1]..=b[1] {
                        for z in a[2]..=b[2] {
                            let c = self.flat([x, y, z]);
                            for &i in &self.items[self.starts[c] as usize..self.starts[c + 1] as usize] {
                                let i = i as usize;
                                if stamps[i] == g {
                                    continue;
                                }
                                stamps[i] = g;
                                if let Some((d, w)) = ray_triangle(o, dir, &tris[i].0) {
                                    if d >= t0
                                        && d <= t1
                                        && best.is_none_or(|(bd, bi, _)| d < bd || (d == bd && i < bi))
                                    {
                                        best = Some((d, i, w));
                                    }
                                }
                            }
                        }
                    }
                }
                // Every triangle hit up to `end` lies in a cell visited.
                if best.is_some_and(|(bd, ..)| bd + Self::PAD <= end) || end >= tb {
                    break;
                }
                t = end;
            }
            best
        })
    }
}

/// A chunk's triangle index (built on its first ray).
fn terrain_tri_index(lua: &Lua, key: [i32; 3], tris: &[([Vec3; 3], [u8; 3])]) -> std::rc::Rc<TriIndex> {
    if let Some(i) = lua.app_data_ref::<QueryCache>().and_then(|c| c.terrain_index.get(&key).cloned()) {
        return i;
    }
    let i = std::rc::Rc::new(TriIndex::build(tris));
    if let Some(mut c) = lua.app_data_mut::<QueryCache>() {
        c.terrain_index.insert(key, i.clone());
    }
    i
}

/// Terrain under a ray for the play mouse (Mouse.Hit / Mouse.Target):
/// (terrain, distance). Water counts, as for Raycast.
/// The part under the game's mouse: the shown side's Raycast (true shapes, so
/// a union's doorway or a mesh's gaps let the ray through; invisible parts
/// still catch it, as Roblox's Mouse does), passing `skip` (the player's own
/// character and held tool).
pub fn mouse_part_hit(lua: &Lua, origin: Vec3, dir: Vec3, len: f32, skip: rustc_hash::FxHashSet<Ref>) -> Option<(Ref, f32)> {
    let filter = Filter { list: FilterRefs::Large(std::rc::Rc::new(skip)), ..Filter::none() };
    cast(lua, origin, dir.normalize_or_zero() * len, &filter).ok().flatten().map(|(r, _, _, t)| (r, t))
}

pub fn mouse_terrain_hit(lua: &Lua, origin: Vec3, dir: Vec3, len: f32) -> Option<(Ref, f32)> {
    terrain_hit(lua, origin, dir, len, false).ok().flatten().map(|(r, _, _, t, _)| (r, t))
}

/// Ray / triangle (Möller–Trumbore), front faces only (a ray starting
/// inside terrain doesn't hit it on the way out, as in Roblox): distance and
/// barycentric weights of the corners.
fn ray_triangle(o: Vec3, d: Vec3, t: &[Vec3; 3]) -> Option<(f32, Vec3)> {
    let e1 = t[1] - t[0];
    let e2 = t[2] - t[0];
    let p = d.cross(e2);
    let det = e1.dot(p);
    // Counter-clockwise from outside: the ray must come at the front.
    if det < 1e-8 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - t[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let w = d.dot(q) * inv;
    if w < 0.0 || u + w > 1.0 {
        return None;
    }
    let dist = e2.dot(q) * inv;
    (dist >= 0.0).then_some((dist, Vec3::new(1.0 - u - w, u, w)))
}

fn raycast_result(lua: &Lua, hit: (Ref, Vec3, Vec3, f32)) -> mlua::Result<Value> {
    let terrain_mat = lua
        .app_data_ref::<QueryCache>()
        .and_then(|c| c.terrain_material)
        .filter(|_| world(lua).is_ok_and(|w| w.d().class_of(hit.0).is_some_and(|k| k == "Terrain")));
    let (material, name) = {
        let w = world(lua)?;
        let d = w.d();
        let material = match terrain_mat {
            Some(m) => LEnumItem::from_name("Material", rustudio_core::terrain::material_name(m)),
            None => match d.prop(hit.0, "Material") {
                Some(Variant::Enum(e)) => LEnumItem::from_value("Material", e.to_u32()),
                _ => LEnumItem::from_name("Material", "Plastic"),
            },
        };
        let name = d.dom.get_by_ref(hit.0).map(|i| i.name.clone()).unwrap_or_default();
        (material, name)
    };
    let r = crate::ltypes::LRaycastResult {
        instance: inst_value(lua, hit.0)?,
        name,
        position: hit.1,
        normal: Vec3::new(hit.2.x + 0.0, hit.2.y + 0.0, hit.2.z + 0.0),
        distance: hit.3,
        material,
    };
    Ok(Value::UserData(lua.create_userdata(r)?))
}

/// Region3 → its world AABB.
fn region_box(v: &Value) -> Option<(Vec3, Vec3)> {
    let cf = ud_field::<LCFrame>(v, "CFrame")?;
    let size = ud_field::<LVector3>(v, "Size")?;
    let h = size.0 * 0.5;
    Some((cf.0.pos - h, cf.0.pos + h))
}

// -------------------------------------------------------------------- tags

fn tags_of(lua: &Lua, r: Ref) -> mlua::Result<Vec<String>> {
    Ok(
        match world(lua)?
            .d()
            .dom
            .get_by_ref(r)
            .and_then(|i| i.properties.get(&ustr("Tags")).cloned())
        {
            Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
            Some(Variant::BinaryString(b)) => Tags::decode(b.as_ref())
                .map(|t| t.iter().map(|s| s.to_string()).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        },
    )
}

fn set_tags(lua: &Lua, r: Ref, tags: Vec<String>) -> mlua::Result<()> {
    let mut w = world(lua)?;
    if !w.core_scripts_tagged && !w.core_scripts.modules.is_empty() {
        let d = w.d();
        let root = d.dom.root_ref();
        let in_cp = d.find_child(root, "CorePackages").is_some_and(|cp| r == cp || d.is_ancestor(cp, r));
        let in_mods = d
            .find_child(root, "CoreGui")
            .and_then(|cg| d.find_child(cg, "RobloxGui"))
            .and_then(|rg| d.find_child(rg, "Modules"))
            .is_some_and(|m| r == m || d.is_ancestor(m, r));
        if in_cp || in_mods {
            w.core_scripts_tagged = true;
        }
    }
    let mut old = None;
    if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
        old = i.properties
            .insert(ustr("Tags"), Variant::Tags(Tags::from(tags)));
    }
    // (A plugin's tag edit is in the change history: Studio undoes it.)
    crate::runtime::note_script_prop(&mut w, r, ustr("Tags"), old);
    w.dm().mark_prop(r, ustr("Tags"));
    Ok(())
}

fn in_data_model(lua: &Lua, r: Ref) -> mlua::Result<bool> {
    let w = world(lua)?;
    let d = w.d();
    let root = d.dom.root_ref();
    Ok(r == root || d.is_ancestor(root, r))
}

pub(crate) fn add_tag(lua: &Lua, r: Ref, tag: &str) -> mlua::Result<()> {
    let mut tags = tags_of(lua, r)?;
    if tags.iter().any(|t| t == tag) {
        return Ok(());
    }
    tags.push(tag.to_string());
    set_tags(lua, r, tags)?;
    world(lua)?.record(RepOp::Tag(r, tag.to_string()));
    // InstanceAdded only fires for instances in the DataModel; one tagged
    // while out of it fires when it is parented in (set_parent).
    if !in_data_model(lua, r)? {
        return Ok(());
    }
    let cs = get_service(lua, "CollectionService", true)?;
    if let Some(cs) = cs {
        let v = inst_value(lua, r)?;
        world(lua)?.fire(cs, &format!("TagAdded:{tag}"), vec![v]);
    }
    Ok(())
}

pub(crate) fn remove_tag(lua: &Lua, r: Ref, tag: &str) -> mlua::Result<()> {
    let tags = tags_of(lua, r)?;
    if !tags.iter().any(|t| t == tag) {
        return Ok(());
    }
    set_tags(lua, r, tags.into_iter().filter(|t| t != tag).collect())?;
    world(lua)?.record(RepOp::Tag(r, tag.to_string()));
    if !in_data_model(lua, r)? {
        return Ok(());
    }
    if let Some(cs) = get_service(lua, "CollectionService", true)? {
        let v = inst_value(lua, r)?;
        world(lua)?.fire(cs, &format!("TagRemoved:{tag}"), vec![v]);
    }
    Ok(())
}

// --------------------------------------------------------------------- json

/// HttpService:JSONEncode as Studio writes it (measured in Studio 0.748):
/// values JSON can't hold (Vector3, CFrame, Instances, functions, threads,
/// EnumItems, …) encode as `null` instead of failing; NaN/±inf and buffers
/// become tagged objects (`{"m":null,"t":"numeric","v":"nan"}`,
/// `{"m":null,"t":"buffer","base64":…}`) that JSONDecode turns back; a table
/// with a border (`#t > 0`) is an array of 1..#t (other keys dropped, holes
/// `null`), else an object whose number keys are truncated to integers and
/// whose other keys are `"<Type> (tostring)"`; boolean keys error with
/// "Invalid table key type used", and a table met again on its own path
/// errors with "tables cannot be cyclic". Numbers are written like
/// JavaScript's Number#toString without the exponent's `+`.
pub(crate) fn json_encode(lua: &Lua, v: &Value) -> mlua::Result<String> {
    let mut out = String::new();
    let mut path = Vec::new();
    json_write(lua, v, &mut out, &mut path, 1)?;
    Ok(out)
}

fn json_number(n: f64, out: &mut String) {
    if n.is_nan() {
        out.push_str(r#"{"m":null,"t":"numeric","v":"nan"}"#);
        return;
    }
    if n.is_infinite() {
        out.push_str(if n > 0.0 {
            r#"{"m":null,"t":"numeric","v":"inf"}"#
        } else {
            r#"{"m":null,"t":"numeric","v":"-inf"}"#
        });
        return;
    }
    out.push_str(&js_number(n));
}

/// JavaScript's Number#toString (ECMA-262 Number::toString, radix 10) with
/// the shortest round-trip digits; Studio leaves out the `+` of a positive
/// exponent (`1e21`, not `1e+21`).
pub(crate) fn js_number(n: f64) -> String {
    if n == 0.0 {
        return if n.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let sci = format!("{:e}", n.abs()); // shortest digits: "d.ddde±x"
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let e: i32 = exp.parse().unwrap_or(0);
    let nexp = e + 1; // value = 0.digits × 10^nexp
    let mut s = String::new();
    if n < 0.0 {
        s.push('-');
    }
    if k <= nexp && nexp <= 21 {
        s.push_str(&digits);
        s.extend(std::iter::repeat('0').take((nexp - k) as usize));
    } else if 0 < nexp && nexp <= 21 {
        s.push_str(&digits[..nexp as usize]);
        s.push('.');
        s.push_str(&digits[nexp as usize..]);
    } else if -6 < nexp && nexp <= 0 {
        s.push_str("0.");
        s.extend(std::iter::repeat('0').take((-nexp) as usize));
        s.push_str(&digits);
    } else {
        s.push_str(&digits[..1]);
        if k > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push('e');
        s.push_str(&(nexp - 1).to_string());
    }
    s
}

fn json_string(s: &[u8], out: &mut String) {
    let s = String::from_utf8_lossy(s);
    out.push_str(&serde_json::to_string(s.as_ref()).unwrap_or_else(|_| "\"\"".into()));
}

fn json_write(
    lua: &Lua,
    v: &Value,
    out: &mut String,
    path: &mut Vec<*const std::ffi::c_void>,
    height: usize,
) -> mlua::Result<()> {
    match v {
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Integer(i) => json_number(*i as f64, out),
        Value::Number(n) => json_number(*n, out),
        Value::String(s) => json_string(&s.as_bytes(), out),
        Value::Buffer(b) => {
            out.push_str(r#"{"m":null,"t":"buffer","base64":"#);
            let enc = crate::runtime::domains::services::encoding::base64_encode(&b.to_vec());
            json_string(&enc, out);
            out.push('}');
        }
        Value::Table(t) => {
            // Stack-slot depth limit matching Roblox (300 max; credit roblox-engine-emulator):
            // checked before cycle detection so deep rings hit the stack limit first.
            if height > 300 {
                return Err(rt_err("Max lua stack size reached"));
            }
            let p = t.to_pointer();
            if path.contains(&p) {
                return Err(rt_err("tables cannot be cyclic"));
            }
            path.push(p);
            let n = t.raw_len();
            if n > 0 {
                out.push('[');
                for i in 1..=n {
                    if i > 1 {
                        out.push(',');
                    }
                    json_write(lua, &t.raw_get::<Value>(i)?, out, path, height + 1)?;
                }
                out.push(']');
            } else {
                let mut first = true;
                for pair in t.pairs::<Value, Value>() {
                    let (k, v) = pair?;
                    let key = match &k {
                        Value::String(s) => String::from_utf8_lossy(&s.as_bytes()).into_owned(),
                        Value::Number(n) => {
                            let i = if n.is_finite() && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 {
                                n.trunc() as i64
                            } else {
                                i64::MIN
                            };
                            i.to_string()
                        }
                        Value::Integer(i) => i.to_string(),
                        Value::Boolean(_) | Value::Thread(_) | Value::Nil | Value::LightUserData(_) | Value::Error(_) | Value::Other(..) => {
                            return Err(rt_err("Invalid table key type used"))
                        }
                        // "<Table> (table: 0x…)", "<Vector3> (1, 2, 3)",
                        // "<Instance> (Workspace)", "<Function> (function: 0x…)".
                        _ => {
                            let g = lua.globals();
                            let text = g.get::<mlua::Function>("tostring")?.call::<String>(k.clone())?;
                            let cap = table_key_type_tag(&k);
                            format!("<{cap}> ({text})")
                        }
                    };
                    out.push(if first { '{' } else { ',' });
                    first = false;
                    json_string(key.as_bytes(), out);
                    out.push(':');
                    json_write(lua, &v, out, path, height + 2)?;
                }
                // An empty table is "[]" in Roblox's JSONEncode.
                out.push_str(if first { "[]" } else { "}" });
            }
            path.pop();
        }
        // nil, functions, threads, userdata (Vector3, CFrame, Instances,
        // EnumItems…), native vectors: Studio writes null.
        _ => out.push_str("null"),
    }
    Ok(())
}

pub(crate) fn table_key_type_tag(k: &Value) -> String {
    match k {
        Value::Table(_) => "Table".into(),
        Value::Function(_) => "Function".into(),
        Value::Buffer(_) => "Buffer".into(),
        Value::Vector(_) => "Vector3".into(),
        Value::UserData(u) => {
            if crate::ltypes::cframe_of(u).is_some() {
                "CoordinateFrame".into()
            } else if u.is::<LEnumItem>() {
                "token".into()
            } else if u.is::<crate::ltypes::LSignal>() {
                "EventInstance".into()
            } else if u.is::<crate::runtime::instance_handle::LInstanceHandle>() {
                "InstanceRef".into()
            } else if crate::runtime::domains::web_social::user::is_user(u) {
                "User".into()
            } else if opt_inst(k).is_some() {
                "Instance".into()
            } else {
                let s = crate::ltypes::userdata_type_name(u);
                match s.as_str() {
                    "BrickColor" => "int".into(),
                    "Rect" => "Rect2D".into(),
                    "RBXScriptConnection" => "Connection".into(),
                    "Enum" | "Enums" | "RotationCurveKey" | "FloatCurveKey" | "ValueCurveKey" | "userdata" => "null".into(),
                    _ => {
                        let mut ch = s.chars();
                        ch.next().map(|c| c.to_uppercase().chain(ch).collect()).unwrap_or(s)
                    }
                }
            }
        }
        _ => k.type_name().into(),
    }
}

pub(crate) fn from_json(lua: &Lua, v: &serde_json::Value) -> mlua::Result<Value> {
    Ok(match v {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(b) => Value::Boolean(*b),
        serde_json::Value::Number(n) => Value::Number(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => Value::String(lua.create_string(s)?),
        serde_json::Value::Array(a) => {
            let t = lua.create_table()?;
            for (i, x) in a.iter().enumerate() {
                t.raw_set(i + 1, from_json(lua, x)?)?;
            }
            Value::Table(t)
        }
        serde_json::Value::Object(m) => {
            // JSONEncode's tagged values come back as what they stood for.
            if m.get("m").is_some_and(|x| x.is_null()) {
                match m.get("t").and_then(|t| t.as_str()) {
                    Some("numeric") => match m.get("v").and_then(|v| v.as_str()) {
                        Some("nan") => return Ok(Value::Number(f64::NAN)),
                        Some("inf") => return Ok(Value::Number(f64::INFINITY)),
                        Some("-inf") => return Ok(Value::Number(f64::NEG_INFINITY)),
                        _ => {}
                    },
                    Some("buffer") => {
                        if let Some(b) = m.get("base64").and_then(|b| b.as_str()).and_then(|b| {
                            crate::runtime::domains::services::encoding::base64_decode(b.as_bytes())
                        }) {
                            return Ok(Value::Buffer(lua.create_buffer(b)?));
                        }
                        // `zbase64` is the same payload zstd-compressed first.
                        if let Some(b) = m.get("zbase64").and_then(|b| b.as_str()).and_then(|b| {
                            let z = crate::runtime::domains::services::encoding::base64_decode(b.as_bytes())?;
                            zstd_unbounded_frame(&z)
                        }) {
                            return Ok(Value::Buffer(lua.create_buffer(b)?));
                        }
                    }
                    _ => {}
                }
            }
            let t = lua.create_table()?;
            for (k, x) in m {
                t.raw_set(k.as_str(), from_json(lua, x)?)?;
            }
            Value::Table(t)
        }
    })
}

/// Decompresses a zstd payload for JSONDecode's `zbase64` buffers. Frames
/// that don't record their content size (streaming compressors) are read
/// through the stream decoder, capped at Luau's 1 GiB buffer limit.
fn zstd_unbounded_frame(z: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    const LIMIT: u64 = 1 << 30;
    if let Ok(b) = crate::runtime::domains::services::encoding::decompress(z) {
        return Some(b);
    }
    let mut out = Vec::new();
    zstd::stream::read::Decoder::new(z)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() as u64 <= LIMIT).then_some(out)
}

fn guid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(
            rustudio_core::time::SystemTime::now()
                .duration_since(rustudio_core::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{{{}-{}-{}-{}-{}}}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

// ------------------------------------------------------------------ helpers

fn joint_class(class: &str) -> bool {
    matches!(
        class,
        "Weld"
            | "ManualWeld"
            | "Snap"
            | "Glue"
            | "ManualGlue"
            | "Motor"
            | "Motor6D"
            | "WeldConstraint"
            | "VelocityMotor"
            | "Rotate"
            | "RotateP"
            | "RotateV"
    )
}

/// BreakJoints: destroys joints connected to parts at or under `r` (even if
/// parented outside `r`), without destroying unrelated joints merely parented
/// inside `r` (verified Studio Section 2 oracle).
fn break_joints(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let joints: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        let parts: HashSet<Ref> = d
            .dom
            .descendants_of(r)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        if parts.is_empty() {
            return Ok(());
        }
        let mut seen: rustc_hash::FxHashSet<Ref> = Default::default();
        let mut js: Vec<Ref> = Vec::new();
        let breakable_joint = |c: &str| -> bool {
            (joint_class(c) && c != "RigidConstraint") || c == "AnimationConstraint"
        };
        // Joints anywhere in Workspace/WorldModel/JointsService that hold one of these parts.
        if d.workspace().is_some() {
            domains::world::part::with_graph(d, |g| {
                for &p in &parts {
                    for j in g.joints_of(p) {
                        if seen.insert(j) && d.class_of(j).is_some_and(|c| breakable_joint(&c)) {
                            js.push(j);
                        }
                    }
                }
            });
        }
        // Also detach joints under `r` (e.g. outside Workspace) ONLY if connected to a part in `parts`.
        let touches_part = |j: Ref| -> bool {
            if let Some((a, b)) = rustudio_core::body::joint_parts(d, j) {
                return parts.contains(&a) || parts.contains(&b);
            }
            ["Part0", "Part1"].iter().any(|k| {
                matches!(d.prop(j, k), Some(Variant::Ref(p)) if parts.contains(&p))
            })
        };
        for i in d.dom.descendants_of(r) {
            let j = i.referent();
            if breakable_joint(&i.class) && touches_part(j) && seen.insert(j) {
                js.push(j);
            }
        }
        js
    };
    for j in joints {
        let _ = set_parent(lua, j, Ref::none());
    }
    Ok(())
}

/// Computes Roblox's `Model:GetBoundingBox()` `(orientationCFrame, size)`:
/// the minimum bounding box of all descendant `BasePart`s (excluding Terrain)
/// aligned to `PrimaryPart`'s rotation if set, or world axes otherwise.
/// Both `Model:GetModelCFrame()` (returns `cf`) and `Model:GetExtentsSize()`
/// (returns `size`) share this exact box in Roblox.
fn model_bounding_box(lua: &Lua, r: Ref) -> mlua::Result<(Xform, Vec3)> {
    let pivot = {
        let w = world(lua)?;
        super::model_pivot(&w, r)
    };
    let rot = pivot.rot;
    let inv_rot = rot.transpose();
    let inv_pos = -(inv_rot * pivot.pos);
    let boxes = super::model_parts_map(lua, r, |d, p, class| {
        if class == "Terrain" {
            return None;
        }
        let xf = rustudio_render::scene::xform_of(d, p)?;
        let size = rustudio_render::scene::vec3_of(d.prop(p, "Size")).unwrap_or(Vec3::ONE);
        let xf = geometry_box(d, p, class, xf, size);
        let rel_rot = inv_rot * xf.rot;
        let rel_pos = inv_rot * xf.pos + inv_pos;
        let half = size * 0.5;
        let mut plo = Vec3::splat(f32::INFINITY);
        let mut phi = Vec3::splat(f32::NEG_INFINITY);
        for corner in 0..8 {
            let sx = if corner & 1 == 0 { -half.x } else { half.x };
            let sy = if corner & 2 == 0 { -half.y } else { half.y };
            let sz = if corner & 4 == 0 { -half.z } else { half.z };
            let pt = rel_pos + rel_rot * Vec3::new(sx, sy, sz);
            plo = plo.min(pt);
            phi = phi.max(pt);
        }
        Some((plo, phi))
    })?;
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for (a, b) in boxes {
        lo = lo.min(a);
        hi = hi.max(b);
    }
    if !lo.is_finite() {
        return Ok((pivot, Vec3::ZERO));
    }
    let center_local = (lo + hi) * 0.5;
    let center_world = pivot.pos + rot * center_local;
    Ok((Xform { pos: center_world, rot }, hi - lo))
}

fn character_root(d: &Document, player: Ref) -> Option<Vec3> {
    let ch = match d.prop(player, "Character") {
        Some(Variant::Ref(c)) if c.is_some() => c,
        _ => return None,
    };
    let root = d
        .find_named(ch, "HumanoidRootPart")
        .or_else(|| d.find_named(ch, "Torso"))?;
    rustudio_render::scene::xform_of(d, root).map(|x| x.pos)
}

fn sound_key_of(r: Ref) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    r.hash(&mut h);
    h.finish() % 1_000_000_000
}

/// A parentless instance of any class (Mouse, Tween, AnimationTrack…).
pub fn create_any(lua: &Lua, class: &str) -> mlua::Result<Ref> {
    let mut w = world(lua)?;
    let r=w.dm().dom.insert(Ref::none(), InstanceBuilder::new(class).with_name(class));
    drop(w);
    super::domains::assets_cloud::scene::track_instance(lua,r)?;
    Ok(r)
}

/// Sound:Play / Stop / Pause / Resume.
pub fn sound(lua: &Lua, r: Ref, cmd: SoundCmd) -> mlua::Result<()> {
    sound_ev(lua, r, cmd, true)
}

/// A Sound's TimePosition as scripts read it (the playback clock while it
/// plays, else what Play / Stop / the end or a script left).
fn sound_time(w: &World, r: Ref) -> f64 {
    w.input
        .sound_pos
        .get(&r)
        .copied()
        .unwrap_or_else(|| sound_set_time(w, r))
}

/// The TimePosition a script set (stored), where the next Play() starts.
fn sound_set_time(w: &World, r: Ref) -> f64 {
    match w.d().prop(r, "TimePosition") {
        Some(Variant::Float64(v)) => v,
        Some(Variant::Float32(v)) => v as f64,
        _ => 0.0,
    }
    .max(0.0)
}

/// Sound playback requests. `events` is false for Sound.Playing writes,
/// which pause / resume without firing Played, Paused, or Resumed.
/// Studio playback guards:
/// - `IsPaused` is `!Playing`: `Resume()` starts from the
///   current `TimePosition` whenever not playing (including fresh/stopped
///   sounds) and is a no-op if already playing.
/// - `Pause()` and `Stop()` are no-ops when already not playing.
/// - `Play()` always restarts from the explicitly set `TimePosition` (else 0),
///   firing `Played` only when transitioning from not playing.
pub fn sound_ev(lua: &Lua, r: Ref, cmd: SoundCmd, events: bool) -> mlua::Result<()> {
    if cmd == SoundCmd::PlayLocal {
        if world(lua)?.mode == RunMode::Edit {
            super::domains::media::touch_sound(lua, r)?;
        }
        // SoundService:PlayLocalSound: a copy plays on this client only;
        // the Sound itself is untouched (Playing stays false, no events).
        world(lua)?.requests.sounds.push((r, cmd));
        return Ok(());
    }
    let was_playing = {
        let w = world(lua)?;
        if w.mode == RunMode::Edit {
            matches!(w.d().prop(r, "Playing"), Some(Variant::Bool(true)))
        } else {
            w.input.sound_playing.contains(&r)
        }
    };
    match cmd {
        SoundCmd::Resume if was_playing => return Ok(()),
        SoundCmd::Pause | SoundCmd::Stop if !was_playing => return Ok(()),
        _ => {}
    }
    if world(lua)?.mode == RunMode::Edit && matches!(cmd, SoundCmd::Play | SoundCmd::Resume) {
        super::domains::media::touch_sound(lua, r)?;
    }
    if events && (cmd != SoundCmd::Play || !was_playing) {
        let ev = match cmd {
            SoundCmd::Play => "Played",
            SoundCmd::Stop => "Stopped",
            SoundCmd::Pause => "Paused",
            SoundCmd::Resume | SoundCmd::PlayLocal => "Resumed",
        };
        let sid = match world(lua)?.d().prop(r, "SoundId") {
            Some(Variant::ContentId(c)) => c.as_str().to_string(),
            Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
            _ => String::new(),
        };
        let s = Value::String(lua.create_string(&sid)?);
        world(lua)?.fire(r, ev, vec![s]);
        flush_immediate(lua);
    }
    let playing = matches!(cmd, SoundCmd::Play | SoundCmd::Resume);
    let moved = {
        let mut w = world(lua)?;
        let old = sound_time(&w, r);
        let new = match cmd {
            SoundCmd::Play => {
                let t = sound_set_time(&w, r);
                w.input.sound_pos.insert(r, t);
                Some(t)
            }
            SoundCmd::Stop => {
                if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                    i.properties.insert(ustr("TimePosition"), Variant::Float64(0.0));
                }
                w.input.sound_pos.remove(&r);
                Some(0.0)
            }
            _ => None,
        };
        if w.mode != RunMode::Edit {
            w.requests.sounds.push((r, cmd));
        }
        if playing {
            w.input.sound_playing.insert(r);
        } else {
            w.input.sound_playing.remove(&r);
        }
        if cmd == SoundCmd::Pause {
            w.input.sound_paused.insert(r);
        } else {
            w.input.sound_paused.remove(&r);
        }
        new.is_some_and(|t| t != old)
    };
    if world(lua)?.d().exists(r) {
        store_prop(lua, r, "Playing", Variant::Bool(playing))?;
    }
    if moved {
        let mut w = world(lua)?;
        w.record(RepOp::Prop(r, "TimePosition".into()));
        let name = Value::String(lua.create_string("TimePosition")?);
        w.fire(r, "Changed", vec![name]);
        w.fire(r, "Changed:TimePosition", vec![]);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum LoadedAssetBytes {
    Model(Vec<u8>),
    Fbx(Vec<u8>),
}

/// Resolves bytes for `InsertService:LoadAsset(id)`.
///
/// Local-only sources (`RUSTUDIO_LOCAL_ASSETS` / `asset-sources.json`) may
/// supply an `.fbx` directly. Uploaded assets recorded in `rbxasset/ledger.json`
/// skip `.fbx` / `.png` source files first so Roblox's converted `.rbxm` (with
/// real `rbxassetid://<meshId>` sub-meshes) is fetched when signed in, falling
/// back to the ledger's `.fbx` only when offline or refused by Roblox.
fn resolve_load_asset_bytes<F>(
    id: u64,
    local_only: Option<&[u8]>,
    ledger: Option<&[u8]>,
    cache_file: Option<&[u8]>,
    mut fetch_remote: F,
) -> Result<LoadedAssetBytes, String>
where
    F: FnMut() -> Result<Vec<u8>, String>,
{
    let is_model = |b: &[u8]| b.starts_with(b"<roblox") || b.starts_with(b"<?xml");
    if let Some(b) = local_only {
        if rustudio_core::fbx::is_fbx(b) {
            return Ok(LoadedAssetBytes::Fbx(b.to_vec()));
        }
        if is_model(b) {
            return Ok(LoadedAssetBytes::Model(b.to_vec()));
        }
    }
    if let Some(b) = ledger.filter(|b| is_model(b)) {
        return Ok(LoadedAssetBytes::Model(b.to_vec()));
    }
    if let Some(b) = cache_file.filter(|b| is_model(b)) {
        return Ok(LoadedAssetBytes::Model(b.to_vec()));
    }
    let why = match fetch_remote() {
        Ok(b) if is_model(&b) => return Ok(LoadedAssetBytes::Model(b)),
        Ok(_) => "Roblox's copy isn't a model".to_string(),
        Err(e) => e,
    };
    if let Some(b) = ledger.filter(|b| rustudio_core::fbx::is_fbx(b)) {
        return Ok(LoadedAssetBytes::Fbx(b.to_vec()));
    }
    Err(format!(
        "Asset {id} isn't available: not in the local asset store, upload ledger or cache, and Roblox refused it to this session ({why})"
    ))
}

/// InsertService:LoadAsset: a Model holding the asset's instances, from the
/// local asset store (the offline Studio's ~/.local/share/rustudio/assets) or the asset cache.
fn load_asset(lua: &Lua, id: u64) -> mlua::Result<Ref> {
    let local_only = rustudio_core::assets::local_only_asset_path(id)
        .and_then(|p| std::fs::read(p).ok());
    let ledger = rustudio_core::assets::upload_ledger_path(id)
        .and_then(|p| std::fs::read(p).ok());
    let cache_file = std::fs::read(
        rustudio_core::assets::cache_dir().join(format!("assets/{id}_vlatest.bin")),
    )
    .ok();
    // Signed in, a model not on disk is downloaded (LoadAsset yields in
    // Roblox; here it waits for the download), once per id per run.
    static FAILED: std::sync::Mutex<Option<HashMap<u64, String>>> = std::sync::Mutex::new(None);
    let mut fetched = || -> Result<Vec<u8>, String> {
        let signed_in = rustudio_core::assets::wait_for_session(std::time::Duration::from_secs(2));
        {
            let mut f = FAILED.lock().map_err(|_| "lock poisoned".to_string())?;
            let map = f.get_or_insert_with(Default::default);
            if let Some(e) = map.get(&id) {
                return Err(e.clone());
            }
        }
        let res = if signed_in {
            rustudio_core::assets::remote_cached(id)
        } else {
            rustudio_core::assets::public_cached(id)
                .or_else(|_| rustudio_core::assets::remote_cached(id))
        };
        match res {
            Ok(b) => Ok((*b).clone()),
            Err(e) => {
                if let Ok(mut f) = FAILED.lock() {
                    f.get_or_insert_with(Default::default).insert(id, e.clone());
                }
                Err(e)
            }
        }
    };
    let loaded = resolve_load_asset_bytes(
        id,
        local_only.as_deref(),
        ledger.as_deref(),
        cache_file.as_deref(),
        || crate::runtime::outside_budget(lua, &mut fetched),
    )
    .map_err(rt_err)?;
    let bytes = match loaded {
        LoadedAssetBytes::Fbx(b) => return load_fbx(lua, id, &b),
        LoadedAssetBytes::Model(b) => b,
    };
    let mut tmp = Document::decode(&bytes)
        .map_err(|e| rt_err(format!("Asset {id} couldn't be read: {e}")))?;
    let mut w = world(lua)?;
    let model = w.dm().dom.insert(
        Ref::none(),
        InstanceBuilder::new("Model").with_name("Model"),
    );
    for c in tmp.root().children().to_vec() {
        tmp.transfer(c, &mut w.dm().dom, model);
    }
    Ok(model)
}

/// Maps an Enum.AssetType name to `(Enum.AccessoryType name, is_layered)`.
fn accessory_type_info(kind: &str) -> Option<(&'static str, bool)> {
    Some(match kind {
        "Hat" => ("Hat", false),
        "HairAccessory" => ("Hair", false),
        "FaceAccessory" => ("Face", false),
        "NeckAccessory" => ("Neck", false),
        "ShoulderAccessory" => ("Shoulder", false),
        "FrontAccessory" => ("Front", false),
        "BackAccessory" => ("Back", false),
        "WaistAccessory" => ("Waist", false),
        "TShirtAccessory" => ("TShirt", true),
        "ShirtAccessory" => ("Shirt", true),
        "PantsAccessory" => ("Pants", true),
        "JacketAccessory" => ("Jacket", true),
        "SweaterAccessory" => ("Sweater", true),
        "ShortsAccessory" => ("Shorts", true),
        "LeftShoeAccessory" => ("LeftShoe", true),
        "RightShoeAccessory" => ("RightShoe", true),
        "DressSkirtAccessory" => ("DressSkirt", true),
        "EyebrowAccessory" => ("Eyebrow", true),
        "EyelashAccessory" => ("Eyelash", true),
        _ => return None,
    })
}

/// The rigid accessory property of a HumanoidDescription an Enum.AssetType
/// name's ids go in (Hat → HatAccessory, ShoulderAccessory → ShouldersAccessory).
fn accessory_prop(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "Hat" => "HatAccessory",
        "HairAccessory" => "HairAccessory",
        "FaceAccessory" => "FaceAccessory",
        "NeckAccessory" => "NeckAccessory",
        "ShoulderAccessory" => "ShouldersAccessory",
        "FrontAccessory" => "FrontAccessory",
        "BackAccessory" => "BackAccessory",
        "WaistAccessory" => "WaistAccessory",
        _ => return None,
    })
}

/// The HumanoidDescription property an Enum.AssetType name's id goes in
/// (TShirt → GraphicTShirt, DynamicHead → Head, body parts and animation
/// packages under their own names).
fn description_prop(kind: &str) -> Option<&str> {
    match kind {
        "TShirt" => Some("GraphicTShirt"),
        "Head" | "DynamicHead" => Some("Head"),
        "Shirt" | "Pants" | "Face" | "Torso" | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg" => Some(kind),
        k if crate::avatar::is_animation_pack(k) => Some(kind),
        _ => None,
    }
}

/// What GetHumanoidDescriptionFromUserId fills a description with.
struct WornDescription {
    r15: bool,
    /// head, torso, left arm, right arm, left leg, right leg.
    colors: [[u8; 3]; 6],
    scales: [(&'static str, f32); 6],
    /// (Enum.AssetType name, asset id, per-accessory adjustment meta).
    items: Vec<(String, u64, rustudio_account::avatar::AccessoryMeta)>,
}

impl WornDescription {
    fn from_look(look: &crate::avatar::AvatarLook) -> Self {
        let (c, s) = (look.colors, look.scales);
        let ids = [("Shirt", look.shirt_id), ("Pants", look.pants_id), ("TShirt", look.tshirt_id), ("Face", look.face_id), ("Head", look.head_id)];
        let dmeta = || rustudio_account::avatar::AccessoryMeta::default();
        let items = ids
            .into_iter()
            .filter_map(|(k, id)| Some((k.to_string(), id?, dmeta())))
            .chain(look.body_part_ids.iter().map(|(k, id)| (k.clone(), *id, dmeta())))
            .chain(look.animations.iter().map(|(k, id, _)| (k.clone(), *id, dmeta())))
            .chain(look.accessory_ids.iter().enumerate().map(|(i, (k, id))| {
                let meta = look.accessory_meta.get(i).cloned().unwrap_or_default();
                (k.clone(), *id, meta)
            }))
            .chain(look.spawn_effect.iter().map(|(id, _)| ("SpawnEffect".to_string(), *id, dmeta())))
            .collect();
        WornDescription {
            r15: look.r15,
            colors: [c.head, c.torso, c.left_arm, c.right_arm, c.left_leg, c.right_leg],
            scales: [("HeightScale", s.height), ("WidthScale", s.width), ("DepthScale", s.depth), ("HeadScale", s.head),
                ("BodyTypeScale", s.body_type), ("ProportionScale", s.proportion)],
            items,
        }
    }

    fn from_info(info: &rustudio_account::avatar::AvatarInfo) -> Self {
        WornDescription {
            r15: info.r15,
            colors: info.colors,
            scales: [("HeightScale", info.height), ("WidthScale", info.width), ("DepthScale", info.depth), ("HeadScale", info.head),
                ("BodyTypeScale", info.body_type), ("ProportionScale", info.proportion)],
            items: info
                .assets
                .iter()
                .map(|a| (crate::avatar::asset_type_name(&a.type_name, a.type_id), a.id, a.meta.clone()))
                .collect(),
        }
    }
}

/// Players:GetHumanoidDescriptionFromUserId. The signed-in person's own
/// avatar comes from the avatar Play fetched; anyone else's from
/// avatar.roblox.com/v1/users/{id}/avatar, read with the session. Offline,
/// or when it can't be read: a blank description (black body), as the
/// offline Studio answers. A filled one carries a BodyPartDescription per
/// body part (BodyPart, AssetId, Color), as Studio's does, and its avatar
/// type is kept for CreateHumanoidModelFromUserId (`World::desc_rig`).
fn description_from_user_id(lua: &Lua, uid: f64) -> mlua::Result<Ref> {
    use crate::runtime::domains::avatar::desc::{body_part_id, BODY_PARTS};
    let r = create_any(lua, "HumanoidDescription")?;
    let own = world(lua)?.avatar.clone().filter(|l| l.user_id as f64 == uid);
    let worn = match own {
        Some(look) => Some(WornDescription::from_look(&look)),
        None if uid >= 1.0 => {
            #[cfg(target_arch = "wasm32")]
            {
                let _ = uid;
                None
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let uid = uid as u64;
                crate::runtime::outside_budget(lua, || {
                    let info = crate::runtime::domains::avatar::web::fetch_user_avatar_cached(uid)?;
                    Some(WornDescription::from_info(&info))
                })
            }
        }
        None => None,
    };
    let Some(worn) = worn else { return Ok(r) };
    let mut w = world(lua)?;
    w.desc_rig.insert(r, worn.r15);
    let d = w.dm();
    let col = |v: [u8; 3]| Variant::Color3(rbx_types::Color3::new(v[0] as f32 / 255.0, v[1] as f32 / 255.0, v[2] as f32 / 255.0));
    let mut spawn_effect_ids: Vec<u64> = Vec::new();
    if let Some(i) = d.dom.get_by_ref_mut(r) {
        for (k, v) in ["HeadColor", "TorsoColor", "LeftArmColor", "RightArmColor", "LeftLegColor", "RightLegColor"].into_iter().zip(worn.colors) {
            i.properties.insert(ustr(k), col(v));
        }
        for (k, v) in worn.scales {
            i.properties.insert(ustr(k), Variant::Float32(v));
        }
        let mut lists: Vec<(&'static str, Vec<String>)> = Vec::new();
        let mut acc_blob: Vec<serde_json::Value> = Vec::new();
        for (kind, id, meta) in &worn.items {
            if matches!(kind.as_str(), "SpawnEffect" | "AvatarSpawnEffect") {
                if *id > 0 {
                    spawn_effect_ids.push(*id);
                }
            } else if let Some(p) = description_prop(kind) {
                i.properties.insert(ustr(p), Variant::Int64(*id as i64));
            } else {
                if let Some(p) = accessory_prop(kind) {
                    match lists.iter_mut().find(|(q, _)| *q == p) {
                        Some((_, ids)) => ids.push(id.to_string()),
                        None => lists.push((p, vec![id.to_string()])),
                    }
                }
                if let Some((ty, layered)) = accessory_type_info(kind) {
                    let entry = crate::runtime::domains::avatar::desc::Acc {
                        asset_id: *id as i64,
                        ty: ty.to_string(),
                        layered,
                        order: meta.order,
                        puffiness: meta.puffiness,
                        pos: meta.position,
                        rot: meta.rotation,
                        scale: meta.scale,
                    };
                    acc_blob.push(entry.to_json());
                }
            }
        }
        for (p, ids) in lists {
            i.properties.insert(ustr(p), Variant::String(ids.join(",")));
        }
        if !acc_blob.is_empty() {
            i.properties.insert(
                ustr("AccessoryBlob"),
                Variant::String(serde_json::Value::Array(acc_blob).to_string()),
            );
        }
    }
    for (n, part) in BODY_PARTS.into_iter().enumerate() {
        let id = body_part_id(&d.dom, r, part);
        d.dom.insert(r, InstanceBuilder::new("BodyPartDescription")
            .with_name("BodyPartDescription")
            .with_property("BodyPart", rbx_dom_weak::types::Enum::from_u32(n as u32))
            .with_property("AssetId", Variant::Int64(id))
            .with_property("Color", col(worn.colors[n])));
    }
    for id in spawn_effect_ids {
        d.dom.insert(r, InstanceBuilder::new("AvatarEffectDescription")
            .with_name("AvatarEffectDescription")
            .with_property("AssetId", Variant::Int64(id as i64))
            .with_property("EffectType", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1))));
    }
    d.mark_tree(r);
    Ok(r)
}

/// Puts a description's body parts (Head / Torso / limbs, as
/// BodyPartDescription children or properties) on a new character, as
/// Studio's CreateHumanoidModelFromDescription does: R6 wears each
/// package's CharacterMeshes and the head's SpecialMesh, R15 their MeshParts
/// (a head in its `avatar_meshpart_head` form), the way a spawned
/// character's are put on (avatar::put_on_body_packages); a NoFace head
/// loses its face. `fit` gives R15 parts their scales.
fn dress_body_from_description(lua: &Lua, model: Ref, desc: Ref, fit: &crate::avatar::AvatarLook) -> mlua::Result<()> {
    use crate::runtime::domains::avatar::desc::{body_part_id, BODY_PARTS};
    let (ids, r15) = {
        let w = world(lua)?;
        let d = w.d();
        let ids: Vec<(&str, u64)> = BODY_PARTS.iter()
            .map(|p| (*p, body_part_id(&d.dom, desc, p)))
            .filter(|(_, id)| *id > 0)
            .map(|(p, id)| (p, id as u64))
            .collect();
        (ids, d.find_named(model, "UpperTorso").is_some())
    };
    if ids.is_empty() {
        return Ok(());
    }
    let packages: Vec<Vec<u8>> = crate::runtime::outside_budget(lua, || {
        let mut out = Vec::new();
        for (part, id) in &ids {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if *part == "Head" && r15 {
                    if let Some(b) = crate::runtime::domains::avatar::web::fetch_asset_format_cached(*id, Some("avatar_meshpart_head")) {
                        out.push((*b).clone());
                    }
                }
                if let Some(b) = crate::runtime::domains::avatar::web::fetch_asset_format_cached(*id, None) {
                    out.push((*b).clone());
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (part, r15);
                out.extend(crate::runtime::domains::assets_cloud::web::load::asset_bytes(*id).ok());
            }
        }
        out
    });
    let mut w = world(lua)?;
    let d = w.dm();
    if crate::avatar::put_on_body_packages(d, model, packages.iter().map(Vec::as_slice), fit) {
        if let Some(face) = d.find_named(model, "Head").and_then(|h| d.find_named(h, "face")) {
            d.dom.destroy(face);
        }
    }
    d.mark_tree(model);
    Ok(())
}

/// Puts a HumanoidDescription's accessories on a character, as Studio's
/// CreateHumanoidModelFromDescription / ApplyDescription do (read from a
/// running Studio with a jacket, pants, shoes and a hat, Order and
/// Puffiness set, checks/mesh-deform/AUDIT.md (d)): each accessory is the
/// asset's own Accessory, AccessoryType set from the entry; a layered one's
/// WrapLayer takes the entry's Order and Puffiness (1 when the entry has
/// none); the Handle carries an OriginalSize Vector3Value. On R15 the
/// accessory is the asset's MeshPart form, a rigid one's handle also keeps
/// OriginalPosition, and it is held by a RigidConstraint named
/// AccessoryRigidConstraint from its attachment to the body's of the same
/// name. On R6 it is the plain asset (Part + SpecialMesh handle) welded by
/// an AccessoryWeld Weld (Studio 0.747's R6 model from a description:
/// Part handles, AccessoryWeld, OriginalSize, no OriginalPosition). An
/// accessory whose asset can't be loaded is left off with a warning.
pub fn dress_from_description(lua: &Lua, model: Ref, desc: Ref) -> mlua::Result<()> {
    use rbx_dom_weak::types::{Enum as DEnum, Vector3 as DV3};
    const TYPES: &[&str] = &[
        "Unknown", "Hat", "Hair", "Face", "Neck", "Shoulder", "Front", "Back", "Waist", "TShirt", "Shirt", "Pants",
        "Jacket", "Sweater", "Shorts", "LeftShoe", "RightShoe", "DressSkirt", "Eyebrow", "Eyelash",
    ];
    let r15 = world(lua)?.d().find_named(model, "UpperTorso").is_some();
    let list = crate::runtime::domains::avatar::desc::accessories(lua, desc)?;
    for a in list {
        if a.asset_id <= 0 {
            continue;
        }
        // Studio's loader asks for the MeshPart form of the accessory (R15).
        #[cfg(not(target_arch = "wasm32"))]
        let meshpart = if r15 {
            crate::runtime::outside_budget(lua, || {
                crate::runtime::domains::avatar::web::fetch_asset_format_cached(
                    a.asset_id as u64,
                    Some("avatar_meshpart_accessory"),
                )
            })
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let meshpart: Option<std::sync::Arc<Vec<u8>>> = None;
        #[cfg(not(target_arch = "wasm32"))]
        let plain_bytes = if meshpart.is_none() {
            crate::runtime::outside_budget(lua, || {
                crate::runtime::domains::avatar::web::fetch_asset_format_cached(a.asset_id as u64, None)
            })
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let plain_bytes: Option<std::sync::Arc<Vec<u8>>> = None;
        let holder = match meshpart
            .as_deref()
            .or(plain_bytes.as_deref())
            .and_then(|b| Document::decode(b).ok())
        {
            Some(mut tmp) => {
                let mut w = world(lua)?;
                let model = w.dm().dom.insert(Ref::none(), InstanceBuilder::new("Model").with_name("Model"));
                for c in tmp.root().children().to_vec() {
                    tmp.transfer(c, &mut w.dm().dom, model);
                }
                model
            }
            None => match load_asset(lua, a.asset_id as u64) {
                Ok(m) => m,
                Err(e) => {
                    world(lua)?.output.push((Level::Warn, format!("{e}")));
                    continue;
                }
            },
        };
        let mut w = world(lua)?;
        let d = w.dm();
        let accs: Vec<Ref> = d
            .dom
            .get_by_ref(holder)
            .map(|h| h.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter(|c| d.dom.get_by_ref(*c).is_some_and(|i| rustudio_core::doc::is_a(&i.class, "Accoutrement")))
            .collect();
        for acc in accs {
            d.dom.transfer_within(acc, model);
            if let (Some(i), Some(t)) = (d.dom.get_by_ref_mut(acc), TYPES.iter().position(|t| *t == a.ty)) {
                i.properties.insert(ustr("AccessoryType"), Variant::Enum(DEnum::from_u32(t as u32)));
            }
            let Some(handle) = d.find_named(acc, "Handle") else { continue };
            if a.layered {
                let wl = d.dom.get_by_ref(handle).and_then(|h| {
                    h.children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "WrapLayer"))
                });
                if let Some(i) = wl.and_then(|wl| d.dom.get_by_ref_mut(wl)) {
                    if let Some(o) = a.order {
                        i.properties.insert(ustr("Order"), Variant::Int32(o as i32));
                    }
                    i.properties.insert(ustr("Puffiness"), Variant::Float32(a.puffiness.unwrap_or(1.0).clamp(-1.0, 1.0)));
                }
            }
            // OriginalPosition: the handle attachment's own position.
            let att_pos = d.dom.get_by_ref(handle).and_then(|h| {
                h.children().iter().find_map(|c| {
                    let i = d.dom.get_by_ref(*c)?;
                    match (i.class.as_str(), i.properties.get(&ustr("CFrame"))) {
                        ("Attachment", Some(Variant::CFrame(c))) => Some(c.position),
                        _ => None,
                    }
                })
            });
            let (size, pos) = (d.dom.get_by_ref(handle).and_then(|h| h.properties.get(&ustr("Size")).cloned()), att_pos);
            // (ApplyDescription, avatar_apply.luau, finds the accessories it put on by these)
            if let Some(i) = d.dom.get_by_ref_mut(acc) {
                let mut attrs = match i.properties.get(&ustr("Attributes")) {
                    Some(Variant::Attributes(a)) => a.clone(),
                    _ => rbx_dom_weak::types::Attributes::new(),
                };
                attrs.insert("RustudioAssetId".into(), Variant::Float64(a.asset_id as f64));
                if a.layered {
                    attrs.insert("RustudioLayered".into(), Variant::Bool(true));
                }
                i.properties.insert(ustr("Attributes"), Variant::Attributes(attrs));
            }
            if let Some(i) = d.dom.get_by_ref_mut(handle) {
                i.properties.insert(ustr("Anchored"), Variant::Bool(false));
                i.properties.insert(ustr("CanCollide"), Variant::Bool(false));
            }
            // (the MeshPart form carries its own: Studio's handles have one)
            if let (Some(Variant::Vector3(v)), None) = (size, d.find_named(handle, "OriginalSize")) {
                d.dom.insert(handle, InstanceBuilder::new("Vector3Value").with_name("OriginalSize").with_property("Value", Variant::Vector3(v)));
            }
            if r15 && !a.layered {
                if let Some(p) = pos {
                    d.dom.insert(handle, InstanceBuilder::new("Vector3Value").with_name("OriginalPosition").with_property("Value", Variant::Vector3(DV3::new(p.x, p.y, p.z))));
                }
            }
            let meta = rustudio_account::avatar::AccessoryMeta {
                position: a.pos,
                rotation: a.rot,
                scale: a.scale,
                order: a.order,
                puffiness: a.puffiness,
            };
            if r15 {
                crate::avatar::hold_accessory_refined(&mut d.dom, model, acc, &meta);
            } else {
                let head_scale = glam::Vec3::ONE;
                crate::avatar::weld_accessory_refined(&mut d.dom, model, acc, head_scale, &meta);
            }
            d.mark_tree(acc);
        }
        d.dom.destroy(holder);
    }
    dress_clothing_from_description(lua, model, desc)?;
    // The Humanoid keeps a copy of the description, as in Studio.
    let mut w = world(lua)?;
    let d = w.dm();
    if let Some(hum) = d.dom.get_by_ref(model).and_then(|m| {
        m.children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "Humanoid"))
    }) {
        let copy = d.dom.clone_within(desc);
        d.dom.transfer_within(copy, hum);
        d.mark_tree(copy);
    }
    Ok(())
}

/// Applies Shirt, Pants, GraphicTShirt, and Face from a HumanoidDescription to `model`.
fn dress_clothing_from_description(lua: &Lua, model: Ref, desc: Ref) -> mlua::Result<()> {
    let read_id = |d: &Document, prop: &str| -> i64 {
        match d.prop(desc, prop) {
            Some(Variant::Int64(v)) => v,
            Some(Variant::Int32(v)) => v as i64,
            Some(Variant::Float64(v)) => v as i64,
            Some(Variant::Float32(v)) => v as i64,
            _ => 0,
        }
    };
    let read_content = |d: &Document, r: Ref, prop: &str| -> Option<String> {
        let alt = format!("{prop}Content");
        for k in [prop, alt.as_str()] {
            match d.prop(r, k) {
                Some(Variant::ContentId(c)) if !c.as_str().is_empty() => return Some(c.as_str().to_string()),
                Some(Variant::Content(c)) => {
                    if let Some(u) = c.as_uri().filter(|s| !s.is_empty()) {
                        return Some(u.to_string());
                    }
                }
                Some(Variant::String(s)) if !s.is_empty() => return Some(s),
                _ => {}
            }
        }
        None
    };
    const SLOTS: &[(&str, &str, &str, &str)] = &[
        ("Shirt", "Shirt", "Shirt", "ShirtTemplate"),
        ("Pants", "Pants", "Pants", "PantsTemplate"),
        ("GraphicTShirt", "ShirtGraphic", "Shirt Graphic", "Graphic"),
    ];
    for &(prop, class, inst_name, field) in SLOTS {
        let id = read_id(world(lua)?.d(), prop);
        if id <= 0 {
            continue;
        }
        let Ok(holder) = load_asset(lua, id as u64) else {
            continue;
        };
        let mut w = world(lua)?;
        let d = w.dm();
        let url = d
            .dom
            .descendants_of(holder)
            .find(|i| i.class == class)
            .and_then(|i| read_content(d, i.referent(), field));
        d.dom.destroy(holder);
        if let Some(url) = url {
            let old: Vec<Ref> = d
                .dom
                .get_by_ref(model)
                .map(|m| m.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| d.class_of(*c).is_some_and(|k| k == class))
                .collect();
            for c in old {
                d.dom.destroy(c);
            }
            let r = d.dom.insert(
                model,
                InstanceBuilder::new(class)
                    .with_name(inst_name)
                    .with_property(field, Variant::ContentId(rbx_types::ContentId::from(url))),
            );
            d.mark_tree(r);
        }
    }
    let face_id = read_id(world(lua)?.d(), "Face");
    if face_id > 0 {
        if let Ok(holder) = load_asset(lua, face_id as u64) {
            let mut w = world(lua)?;
            let d = w.dm();
            let url = d
                .dom
                .descendants_of(holder)
                .find(|i| i.class == "Decal")
                .and_then(|i| read_content(d, i.referent(), "Texture"));
            d.dom.destroy(holder);
            if let (Some(url), Some(head)) = (url, d.find_named(model, "Head")) {
                if let Some(face) = d.find_named(head, "face") {
                    if let Some(i) = d.dom.get_by_ref_mut(face) {
                        i.properties.insert(ustr("Texture"), Variant::ContentId(rbx_types::ContentId::from(url)));
                    }
                    d.mark_tree(face);
                } else {
                    let face = d.dom.insert(
                        head,
                        InstanceBuilder::new("Decal")
                            .with_name("face")
                            .with_property("Texture", Variant::ContentId(rbx_types::ContentId::from(url))),
                    );
                    d.mark_tree(face);
                }
            }
        }
    }
    Ok(())
}

/// An FBX upload, imported the way Roblox imports FBX models (see fbx.rs):
/// a Model of MeshParts (empty nodes become Models), each re-centred on its
/// own bounds. Meshes and embedded textures get `rbxtemp://rustudio/fbx/…`
/// ids, so every copy of the parts (clones, the client's) draws them.
pub fn load_fbx(lua: &Lua, id: u64, bytes: &[u8]) -> mlua::Result<Ref> {
    use rbx_dom_weak::types::{CFrame, Color3, Matrix3};
    // Parse once per asset; later loads reuse the meshes.
    static IMPORTED: std::sync::Mutex<
        Option<HashMap<u64, std::sync::Arc<Vec<rustudio_core::fbx::ImportNode>>>>,
    > = std::sync::Mutex::new(None);
    let nodes = {
        let mut g = IMPORTED.lock().map_err(|_| rt_err("FBX import busy"))?;
        let map = g.get_or_insert_with(HashMap::new);
        match map.get(&id) {
            Some(n) => n.clone(),
            None => {
                let n =
                    std::sync::Arc::new(rustudio_core::fbx::import(bytes).map_err(|e| {
                        rt_err(format!("Asset {id} (FBX) couldn't be imported: {e}"))
                    })?);
                for (i, node) in n.iter().enumerate() {
                    if let Some(g) = &node.mesh {
                        rustudio_core::assets::register_generated(
                            &format!("rbxtemp://rustudio/fbx/{id}/{i}"),
                            rustudio_core::fbx::mesh_v2(g),
                        );
                    }
                    if let Some((_, tex)) = &node.texture {
                        rustudio_core::assets::register_generated(
                            &format!("rbxtemp://rustudio/fbx/{id}/{i}.tex"),
                            tex.clone(),
                        );
                    }
                }
                map.insert(id, n.clone());
                n
            }
        }
    };
    let mut w = world(lua)?;
    let dom = &mut w.dm().dom;
    let model = dom.insert(
        Ref::none(),
        InstanceBuilder::new("Model").with_name("Model"),
    );
    let mut made: Vec<Ref> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let parent = n.parent.and_then(|p| made.get(p).copied()).unwrap_or(model);
        let r = match &n.mesh {
            Some(g) => {
                let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
                for p in &g.positions {
                    lo = lo.min(*p);
                    hi = hi.max(*p);
                }
                let size = (hi - lo).max(Vec3::splat(0.001));
                let centre = (hi + lo) * 0.5;
                let color = n
                    .color
                    .unwrap_or([163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0]);
                let mut b = InstanceBuilder::new("MeshPart")
                    .with_name(n.name.clone())
                    .with_property(
                        "MeshId",
                        Variant::ContentId(format!("rbxtemp://rustudio/fbx/{id}/{i}").into()),
                    )
                    .with_property("Size", Vector3::new(size.x, size.y, size.z))
                    .with_property("InitialSize", Vector3::new(size.x, size.y, size.z))
                    .with_property("MeshSize", Vector3::new(size.x, size.y, size.z))
                    .with_property(
                        "CFrame",
                        CFrame::new(
                            Vector3::new(centre.x, centre.y, centre.z),
                            Matrix3::identity(),
                        ),
                    )
                    .with_property("Color", Color3::new(color[0], color[1], color[2]))
                    .with_property("Anchored", true);
                if n.texture.is_some() {
                    b = b.with_property(
                        "TextureID",
                        Variant::ContentId(format!("rbxtemp://rustudio/fbx/{id}/{i}.tex").into()),
                    );
                }
                dom.insert(parent, b)
            }
            None => dom.insert(
                parent,
                InstanceBuilder::new("Model").with_name(n.name.clone()),
            ),
        };
        made.push(r);
    }
    Ok(model)
}

/// A GUI object's absolute position and size (simple UDim2 layout from the
/// screen down; UIListLayout and friends aren't applied).
/// A GuiBase2d's AbsolutePosition / AbsoluteSize / AbsoluteRotation.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct AbsBox {
    pub pos: [f32; 2],
    pub size: [f32; 2],
    pub rot: f32,
}

/// A GUI object's box as Studio reports it when a script reads it: Studio
/// lays the object out on the read, so a box read right after a script
/// moved, resized or reparented it (or one of its ancestors) in the same
/// frame is the new one. Here: the drawn box when nothing on its way up
/// changed since the layout was handed over, else placed from the nearest
/// unchanged drawn ancestor with the UDim2s (a game's 2D emitter
/// reads its host's box right after scripts move it; it got last frame's).
/// A listener connected to a GUI object never laid out yet (not drawn, its
/// box never read; Fusion / Roact connect OnChange "AbsoluteSize" as they
/// build): its box is still the zero one, so the first layout is a change it
/// hears (Studio: Argon's error box sizes itself from that change and shows
/// its three lines, checks/plugins/ref/corpus/screens/argon-load-popup.jpg).
/// A read (abs_now through a script) lays it out and replaces the zero box.
pub(crate) fn seed_unlaid(w: &mut World, r: Ref) {
    let Some(class) = w.d().class_of(r) else { return };
    if !(doc::is_a(&class, "GuiObject") || class == "ScreenGui") || w.input.gui_layout.contains_key(&r) {
        return;
    }
    w.abs_seen.entry(r).or_insert(AbsBox { pos: [0.0; 2], size: [0.0; 2], rot: 0.0 });
    if class == "ScrollingFrame" {
        w.scroll_seen.entry(r).or_insert(([0.0; 2], [0.0; 2]));
    }
    // Undrawn text has no TextBounds yet: its first layout is a change.
    if matches!(class.as_str(), "TextLabel" | "TextButton" | "TextBox") {
        w.text_seen.entry(r).or_insert([0.0; 2]);
    }
}

/// Computes a ScrollingFrame's `(AbsoluteCanvasSize, AbsoluteWindowSize)` to
/// match Studio (and `domains/gui_input.luau`).
fn scrolling_sizes(w: &mut World, r: Ref) -> ([f32; 2], [f32; 2]) {
    let _styled = crate::gui::enter_styled(w.d().id);
    let size = drawn_box(w, r).map_or_else(|| abs_now(w, r).size, |b| b.size);
    let d = w.d();
    let cs = match crate::gui::eff_prop(d, r, "CanvasSize") {
        Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
        _ => [0.0, 0.0, 2.0, 0.0],
    };
    let thickness = rustudio_render::scene::f32_of(crate::gui::eff_prop(d, r, "ScrollBarThickness")).unwrap_or(12.0);
    let gutter = if thickness > 0.0 { thickness + 1.0 } else { 0.0 };
    let sd = rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, r, "ScrollingDirection")).unwrap_or(4);
    let can_x = sd != 2;
    let can_y = sd != 1;
    let laid = w.input.gui_layout.get(&r).copied();
    let canvas = match laid {
        Some(b) => b.canvas_for(cs).or(b.canvas).unwrap_or([
            (cs[0] * size[0] + cs[1]).max(size[0]),
            (cs[2] * size[1] + cs[3]).max(size[1]),
        ]),
        None => [
            (cs[0] * size[0] + cs[1]).max(size[0]),
            (cs[2] * size[1] + cs[3]).max(size[1]),
        ],
    };
    let window = laid.and_then(|b| b.window).unwrap_or_else(|| {
        let show_v = can_y && canvas[1] > size[1] + 0.5;
        let show_h = can_x && canvas[0] > size[0] + 0.5;
        [
            if show_v { (size[0] - gutter).max(0.0) } else { size[0] },
            if show_h { (size[1] - gutter).max(0.0) } else { size[1] },
        ]
    });
    (canvas, window)
}

#[derive(Clone, Copy)]
struct ScrollGeometry {
    canvas: [f32; 2],
    window: [f32; 2],
    content: [f32; 2],
}

#[derive(Clone, Copy, PartialEq)]
struct ScrollSizeInputs {
    size: [f32; 2],
    parent_size: [f32; 2],
    scale: f32,
}

/// Geometry owned by a ScrollingFrame before its next draw.
fn scroll_geometry(
    d: &Document, r: Ref, inputs: ScrollSizeInputs,
) -> ScrollGeometry {
    use rustudio_render::scene::{enum_u32, f32_of};
    let ScrollSizeInputs { size, parent_size, scale } = inputs;
    let cs = match crate::gui::eff_prop(d, r, "CanvasSize") {
        Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
        _ => [0.0, 0.0, 2.0, 0.0],
    };
    let raw = [cs[0] * parent_size[0] + cs[1] * scale, cs[2] * parent_size[1] + cs[3] * scale];
    let auto = enum_u32(crate::gui::eff_prop(d, r, "AutomaticCanvasSize")).unwrap_or(0);
    let nominal = [raw[0].max(size[0]), raw[1].max(size[1])];
    let canvas = if auto == 0 {
        nominal
    } else {
        let grown = crate::gui::grow_axes(d, r, size, scale, auto, size[0]);
        [
            if auto & 1 != 0 { nominal[0].max(grown[0]) } else { nominal[0] },
            if auto & 2 != 0 { nominal[1].max(grown[1]) } else { nominal[1] },
        ]
    };
    let direction = enum_u32(crate::gui::eff_prop(d, r, "ScrollingDirection")).unwrap_or(4);
    let vbar = direction != 1 && canvas[1] > size[1] + 0.5;
    let hbar = direction != 2 && canvas[0] > size[0] + 0.5;
    let thickness = f32_of(crate::gui::eff_prop(d, r, "ScrollBarThickness")).unwrap_or(12.0);
    let gutter = if thickness > 0.0 { (thickness + 1.0) * scale } else { 0.0 };
    let window = [
        (size[0] - if vbar { gutter } else { 0.0 }).max(0.0),
        (size[1] - if hbar { gutter } else { 0.0 }).max(0.0),
    ];
    let inset = |name, shown| match enum_u32(crate::gui::eff_prop(d, r, name)).unwrap_or(0) {
        2 => gutter,
        1 if shown => gutter,
        _ => 0.0,
    };
    let insets = [inset("VerticalScrollBarInset", vbar), inset("HorizontalScrollBarInset", hbar)];
    let content = [
        (if auto & 1 != 0 { size[0] } else { canvas[0] }).min(canvas[0] - insets[0]).max(0.0),
        (if auto & 2 != 0 { size[1] } else { canvas[1] }).min(canvas[1] - insets[1]).max(0.0),
    ];
    ScrollGeometry { canvas, window, content }
}

pub(crate) fn scrolling_prop(lua: &Lua, r: Ref, key: &str) -> mlua::Result<Value> {
    let mut w = world(lua)?;
    abs_scan(&mut w);
    let laid = w.input.gui_layout.get(&r)
        .filter(|_| !layout_needs_read(&w, r));
    let cached = laid.and_then(|b| if key == "AbsoluteCanvasSize" { b.canvas } else { b.window });
    let value = if let Some(v) = cached {
        v
    } else {
        let size = abs_now(&mut w, r).size;
        let scale = layout_scale(&mut w, r);
        let geom = scroll_geometry_now(&mut w, r, size, scale);
        if key == "AbsoluteCanvasSize" { geom.canvas } else { geom.window }
    };
    Ok(Value::UserData(lua.create_userdata(LVector2(glam::Vec2::from_array(value)))?))
}

fn scroll_geometry_now(w: &mut World, r: Ref, size: [f32; 2], scale: f32) -> ScrollGeometry {
    let basis = w.read_layout.get(&r).and_then(|l| l.scroll_basis)
        .or_else(|| w.input.gui_layout.get(&r)?.canvas_fit.map(|f| f.basis))
        .unwrap_or(size);
    let d = w.doc.as_ref().expect("checked by World::d");
    ReadLayout::entry(&mut w.read_layout, d, r).scroll_geometry(d, r, ScrollSizeInputs {
        size, parent_size: basis, scale,
    })
}

fn layout_scale(w: &mut World, mut r: Ref) -> f32 {
    let d = w.doc.as_ref().expect("checked by World::d");
    let mut scale = 1.0;
    while let Some(i) = d.dom.get_by_ref(r) {
        scale *= ReadLayout::entry(&mut w.read_layout, d, r).own_scale;
        if doc::is_a(&i.class, "LayerCollector") {
            break;
        }
        r = i.parent();
    }
    scale
}

/// `r` is (in) a LayerCollector: a ScreenGui, a widget, a SurfaceGui ….
fn layer_collector(w: &World, r: Ref) -> Option<Ref> {
    let d = w.d();
    let mut c = r;
    for _ in 0..64 {
        let i = d.dom.get_by_ref(c)?;
        if doc::is_a(&i.class, "LayerCollector") {
            return Some(c);
        }
        c = i.parent();
    }
    None
}

/// What every kept box read (`World::abs_memo`) and text measurement
/// (`World::text_memo`) depends on at once: the view, the simulated device
/// and the text faces measured with. Another one forgets them all.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct AbsMemoKey {
    view_size: [u32; 2],
    device: DeviceInput,
    text: u64,
}

/// A box read kept across frames (`abs_now`): what `abs_compute` worked
/// out and everything it read besides the document under its chain.
pub(crate) struct AbsMemo {
    b: AbsBox,
    /// `World::abs_clock` when it was worked out: a later stamp on one of
    /// `chain` is a change it may depend on (`stamp_change`).
    at: u64,
    /// The `World::abs_epoch` it was last found current in.
    seen: u64,
    /// The object and its ancestors up to its LayerCollector.
    chain: Box<[Ref]>,
    start: AbsStart,
    /// Drawn boxes read below the start (a UIPageLayout / UITableLayout
    /// child, a grid child's AutomaticSize) and whether that child was
    /// `layout_dirty`.
    deps: Vec<(Ref, Option<AbsBox>, bool)>,
    /// ScrollingFrames passed on the way down and the content box each was
    /// placed in (`ReadLayout::scroll_basis`, set again on a kept read).
    scroll_bases: Vec<(Ref, [f32; 2])>,
}

/// Where `abs_compute` builds down from: the chain index of the nearest
/// drawn ancestor above every change (0: the object's own drawn box, the
/// answer), its box, the content size its ScrollingFrame children scale
/// their canvas by, and whether that box is the root's own (`gui_rect`)
/// rather than a drawn one.
#[derive(Clone, Copy, PartialEq)]
struct AbsStart {
    idx: usize,
    b: AbsBox,
    basis: [f32; 2],
    rect: bool,
}

/// A TextBounds measured for a read (`text_bounds_kept`), for the box size
/// it was measured in, kept like `AbsMemo`.
pub(crate) struct TextMemo {
    size: [u32; 2],
    at: u64,
    t: Option<[f32; 2]>,
}

/// What `abs_compute` read, for `AbsMemo`.
#[derive(Default)]
struct AbsRecord {
    chain: Vec<Ref>,
    start: Option<AbsStart>,
    deps: Vec<(Ref, Option<AbsBox>, bool)>,
    scroll_bases: Vec<(Ref, [f32; 2])>,
}

/// Stamps kept before the kept reads start over (a bound on memory, not a
/// behaviour: a forgotten read is worked out again).
const ABS_STAMPS_MAX: usize = 1 << 16;

/// Forgets every kept box read and text measurement.
fn forget_abs_reads(w: &mut World) {
    w.abs_memo.clear();
    w.text_memo.clear();
    w.abs_stamps.clear();
    w.abs_holders.clear();
    w.abs_epoch += 1;
}

/// Brings the kept reads up to date with the view, the device, the text
/// faces (all forgotten when one changed) and the journal and drawn layout
/// (a new epoch: each kept read is checked again).
fn abs_memo_current(w: &mut World) {
    let key = AbsMemoKey {
        view_size: w.input.view_size.map(f32::to_bits),
        device: w.input.device,
        text: crate::gui::text_measure_gen(),
    };
    if w.abs_memo_key != Some(key) || w.abs_stamps.len() > ABS_STAMPS_MAX {
        forget_abs_reads(w);
        w.abs_memo_key = Some(key);
    }
    let epoch = (w.d().journal_end(), w.input.gui_layout_gen);
    if w.abs_epoch_key != epoch {
        w.abs_epoch_key = epoch;
        w.abs_epoch += 1;
    }
}

/// Whether a kept read is still what `abs_compute` would work out: nothing
/// on its chain changed since (`stamp_change`), it starts from the same
/// drawn box, and the drawn boxes it read below are the same.
fn abs_memo_holds(w: &World, m: &AbsMemo) -> bool {
    m.chain.iter().all(|x| w.abs_stamps.get(x).is_none_or(|&s| s <= m.at))
        && abs_start(w, &m.chain, m.start.rect.then_some(m.start.b)) == m.start
        && m.deps.iter().all(|&(x, b, dirty)| drawn_box(w, x) == b && w.layout_dirty.contains(&x) == dirty)
}

/// A GUI object's box for a script's read (`abs_compute`), kept across
/// frames while nothing it came from changed (`abs_memo_holds`): a script
/// polling the same undrawn objects reads each box at the cost of a check
/// up its ancestors, once a frame. (A drawn layout the host doesn't number,
/// `gui_layout_gen` 0, is written in place by tests: worked out every
/// time.)
pub(crate) fn abs_now(w: &mut World, r: Ref) -> AbsBox {
    let _styled = crate::gui::enter_styled(w.d().id);
    abs_scan(w);
    if w.input.gui_layout_gen == 0 {
        return abs_compute(w, r, None);
    }
    abs_memo_current(w);
    let epoch = w.abs_epoch;
    let kept = match w.abs_memo.get(&r) {
        Some(m) if m.seen == epoch => Some(false),
        Some(m) if abs_memo_holds(w, m) => Some(true),
        _ => None,
    };
    if let Some(checked) = kept {
        let World { abs_memo, read_layout, doc, .. } = w;
        let m = abs_memo.get_mut(&r).expect("checked above");
        if checked {
            // Checked once an epoch; the content boxes of the ScrollingFrames
            // it was placed in are noted as working it out would note them
            // (`read_layout` is emptied when the epoch moves).
            m.seen = epoch;
            let d = doc.as_ref().expect("checked by World::d");
            for &(x, basis) in &m.scroll_bases {
                ReadLayout::entry(read_layout, d, x).scroll_basis = Some(basis);
            }
        }
        let b = m.b;
        #[cfg(test)]
        assert_eq!(abs_compute(w, r, None), b, "a kept box read differs from working it out");
        return b;
    }
    let mut rec = AbsRecord::default();
    #[cfg(test)]
    ABS_WORKED_OUT.with(|n| n.set(n.get() + 1));
    let b = abs_compute(w, r, Some(&mut rec));
    if let Some(start) = rec.start {
        let d = w.doc.as_ref().expect("checked by World::d");
        for &x in &rec.chain {
            if d.dom.get_by_ref(x).is_some_and(|i| !doc::is_a(&i.class, "GuiBase2d")) {
                w.abs_holders.insert(x);
            }
        }
        w.abs_memo.insert(r, AbsMemo {
            b,
            at: w.abs_clock,
            seen: epoch,
            chain: rec.chain.into_boxed_slice(),
            start,
            deps: rec.deps,
            scroll_bases: rec.scroll_bases,
        });
    }
    b
}

#[cfg(test)]
thread_local! {
    /// Box reads `abs_now` worked out rather than kept.
    static ABS_WORKED_OUT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// TextBounds as a script reads it: the drawn text while it is current,
/// else measured now in the object's box (Studio lays it out on the read),
/// else (not measurable yet) estimated from the text length and TextSize.
pub(crate) fn text_bounds_read(w: &mut World, r: Ref) -> [f32; 2] {
    let _styled = crate::gui::enter_styled(w.d().id);
    let drawn = w.input.gui_layout.get(&r).and_then(|b| b.text);
    let measured = match drawn {
        Some(t) if !text_dirty(w, r) => Some(t),
        _ => {
            let b = abs_now(w, r);
            text_bounds_kept(w, r, b.size).or(drawn)
        }
    };
    if let Some(t) = measured {
        return t;
    }
    let d = w.d();
    let text = match crate::gui::eff_prop(d, r, "Text") {
        Some(Variant::String(s)) => s,
        _ => String::new(),
    };
    let size = rustudio_render::scene::f32_of(crate::gui::eff_prop(d, r, "TextSize")).unwrap_or(14.0);
    let width = text.chars().count() as f32 * size * mech::TEXT_WIDTH_PER_SIZE;
    [width, if text.is_empty() { 0.0 } else { size }]
}

/// `gui::text_bounds_now` for a read in a box of `size` (right after
/// `abs_now` read that box), kept until the object or one of its
/// UIComponents changes (`stamp_change`) or the faces do (`AbsMemoKey`).
fn text_bounds_kept(w: &mut World, r: Ref, size: [f32; 2]) -> Option<[f32; 2]> {
    if w.input.gui_layout_gen == 0 {
        return crate::gui::text_bounds_now(w.d(), r, size, 1.0);
    }
    let key = size.map(f32::to_bits);
    if let Some(m) = w.text_memo.get(&r) {
        if m.size == key && w.abs_stamps.get(&r).is_none_or(|&s| s <= m.at) {
            #[cfg(test)]
            assert_eq!(crate::gui::text_bounds_now(w.d(), r, size, 1.0), m.t, "a kept TextBounds differs from measuring it");
            return m.t;
        }
    }
    let t = crate::gui::text_bounds_now(w.d(), r, size, 1.0);
    w.text_memo.insert(r, TextMemo { size: key, at: w.abs_clock, t });
    t
}

/// Where `abs_compute` starts for `chain` (the object, then its ancestors
/// up to its LayerCollector): the nearest drawn ancestor above every change
/// since the layout was handed over, else the root's own box.
fn abs_start(w: &World, chain: &[Ref], root: Option<AbsBox>) -> AbsStart {
    let dirty_top = if w.abs_all {
        Some(chain.len() - 1)
    } else {
        chain.iter().rposition(|x| w.abs_dirty.contains(x) || w.layout_dirty.contains(x))
    };
    let layout = &w.input.gui_layout;
    let drawn = |x: Ref| layout.get(&x).map(|b| AbsBox { pos: b.pos, size: b.size, rot: b.rot });
    if dirty_top.is_none() {
        if let Some(b) = drawn(chain[0]) {
            return AbsStart { idx: 0, b, basis: b.size, rect: false };
        }
    }
    let from = dirty_top.map_or(1, |k| k + 1);
    let top = chain.len() - 1;
    let (idx, b, rect) = match (from..chain.len()).find_map(|k| drawn(chain[k]).map(|b| (k, b))) {
        Some((k, b)) => (k, b, false),
        None => {
            // The root's own box (`gui_rect`) as a kept read found it: it
            // depends on the view and the device (`AbsMemoKey`), the top
            // bar (forgotten when that moves) and the root's properties
            // (stamped), except a dock widget's, which is drawn.
            let kept = root.filter(|_| {
                !w.d()
                    .class_of(chain[top])
                    .is_some_and(|c| doc::is_a(&c, "PluginGui") || c.as_str() == "BillboardGui")
            });
            let b = kept.unwrap_or_else(|| {
                let (pos, size) = gui_rect(w, chain[top], 0);
                AbsBox { pos, size, rot: 0.0 }
            });
            (top, b, true)
        }
    };
    let basis = layout.get(&chain[idx]).and_then(|b| b.canvas_fit).map(|f| f.basis).unwrap_or(b.size);
    AbsStart { idx, b, basis, rect }
}

/// Lays `r` out from `abs_start` down; `rec` notes what it read.
fn abs_compute(w: &mut World, r: Ref, mut rec: Option<&mut AbsRecord>) -> AbsBox {
    abs_scan(w);
    let d = w.doc.as_ref().expect("checked by World::d");
    let mut chain: Vec<Ref> = Vec::with_capacity(16);
    let mut c = r;
    while let Some(i) = d.dom.get_by_ref(c) {
        chain.push(c);
        if doc::is_a(&i.class, "LayerCollector") || chain.len() > 64 {
            break;
        }
        c = i.parent();
    }
    if chain.is_empty() {
        let (pos, size) = gui_rect(w, r, 0);
        return AbsBox { pos, size, rot: 0.0 };
    }
    let start = abs_start(w, &chain, None);
    if let Some(rec) = rec.as_deref_mut() {
        rec.start = Some(start);
    }
    if start.idx == 0 {
        if let Some(rec) = rec {
            rec.chain = chain;
        }
        return start.b;
    }
    let layout = &w.input.gui_layout;
    let drawn = |x: Ref| layout.get(&x).map(|b| AbsBox { pos: b.pos, size: b.size, rot: b.rot });
    let (base_idx, mut cur) = (start.idx, start.b);
    // UIScale above: offsets of the objects below grow with it.
    let mut scale: f32 = chain[base_idx..].iter()
        .map(|&r| ReadLayout::entry(&mut w.read_layout, d, r).own_scale)
        .product();
    let mut cur_ref = chain[base_idx];
    let mut scroll_basis = start.basis;
    for k in (0..base_idx).rev() {
        let x = chain[k];
        let Some(class) = d.class_of(x) else { break };
        if !doc::is_a(&class, "GuiObject") {
            // Folders (and the like) hold GUI objects without a box of their own.
            continue;
        }
        let child_of = |p: Ref, cls: &str| {
            d.dom
                .get_by_ref(p)
                .and_then(|i| i.children().iter().copied().find(|k| d.class_of(*k).is_some_and(|c| doc::is_a(&c, cls))))
        };
        let auto = rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, x, "AutomaticSize")).unwrap_or(0);
        let u2 = |name: &str| match crate::gui::eff_prop(d, x, name) {
            Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
            _ => [0.0; 4],
        };
        // The parent's content box (inside its UIPadding), unturned.
        let (mut cpos, mut csize) = (cur.pos, cur.size);
        let parent_layout = ReadLayout::entry(&mut w.read_layout, d, cur_ref);
        if d.class_of(cur_ref).as_deref() == Some("ScrollingFrame") {
            let ScrollGeometry { canvas, window, content } = parent_layout.scroll_geometry(d, cur_ref, ScrollSizeInputs {
                size: cur.size, parent_size: scroll_basis, scale,
            });
            csize = content;
            if let Some(Variant::Vector2(p)) = d.prop(cur_ref, "CanvasPosition") {
                cpos[0] -= p.x.clamp(0.0, (canvas[0] - window[0]).max(0.0));
                cpos[1] -= p.y.clamp(0.0, (canvas[1] - window[1]).max(0.0));
            }
        }
        if let Some(pad) = parent_layout.padding {
            let u = |name: &str| match crate::gui::eff_prop(d, pad, name) {
                Some(Variant::UDim(u)) => [u.scale, u.offset as f32],
                _ => [0.0, 0.0],
            };
            let (l, rr, t, b) = (u("PaddingLeft"), u("PaddingRight"), u("PaddingTop"), u("PaddingBottom"));
            let (left, topp) = (l[0] * csize[0] + l[1] * scale, t[0] * csize[1] + t[1] * scale);
            let (x1, y1) = (cpos[0] + left, cpos[1] + topp);
            let (x2, y2) = (
                cpos[0] + csize[0] - rr[0] * csize[0] - rr[1] * scale,
                cpos[1] + csize[1] - b[0] * csize[1] - b[1] * scale,
            );
            cpos = [x1.min(x2), y1.min(y2)];
            csize = [(x2 - x1).abs(), (y2 - y1).abs()];
        }
        let placed = if d.dom.get_by_ref(x).is_some_and(|i| i.parent() == cur_ref) {
            parent_layout.resolve(d, cur_ref, csize, scale);
            parent_layout.slots.get(&x).map(|&rect| (rect, parent_layout.grid))
        } else {
            None
        };
        let child_layout = ReadLayout::entry(&mut w.read_layout, d, x);
        if class == "ScrollingFrame" {
            child_layout.scroll_basis = Some(csize);
            if let Some(rec) = rec.as_deref_mut() {
                rec.scroll_bases.push((x, csize));
            }
        }
        let own = child_layout.own_scale;
        // Page and table placement still comes from their drawn boxes.
        if placed.is_none() && w.read_layout[&cur_ref].drawn_only {
            if let Some(rec) = rec.as_deref_mut() {
                rec.deps.push((x, drawn(x), w.layout_dirty.contains(&x)));
            }
            if let Some(b) = drawn(x) {
                cur = b;
                cur_ref = x;
                scroll_basis = csize;
                scale *= own;
                continue;
            }
        }
        let s = u2("Size");
        let p = u2("Position");
        let (sw, sh) = match rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, x, "SizeConstraint")) {
            Some(1) => (csize[0], csize[0]),
            Some(2) => (csize[1], csize[1]),
            _ => (csize[0], csize[1]),
        };
        let mut size = [s[0] * sw + s[1] * scale, s[2] * sh + s[3] * scale];
        if let Some(c) = child_of(x, "UISizeConstraint") {
            let v = |n: &str, dflt: f32| match crate::gui::eff_prop(d, c, n) {
                Some(Variant::Vector2(v)) => [v.x, v.y],
                _ => [dflt, dflt],
            };
            let (mn, mx) = (v("MinSize", 0.0), v("MaxSize", f32::INFINITY));
            if mn[0] <= mx[0] {
                size[0] = size[0].clamp(crate::gui::constraint_bound(mn[0], scale), crate::gui::constraint_bound(mx[0], scale));
            }
            if mn[1] <= mx[1] {
                size[1] = size[1].clamp(crate::gui::constraint_bound(mn[1], scale), crate::gui::constraint_bound(mx[1], scale));
            }
        }
        if let Some(c) = child_of(x, "UIAspectRatioConstraint") {
            let ratio = rustudio_render::scene::f32_of(crate::gui::eff_prop(d, c, "AspectRatio")).unwrap_or(1.0).max(1e-3);
            if rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, c, "AspectType")) == Some(1) {
                if rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, c, "DominantAxis")) == Some(1) {
                    size[0] = size[1] * ratio;
                } else {
                    size[1] = size[0] / ratio;
                }
                if csize[0] > 0.0 && size[0] > csize[0] {
                    size[0] = csize[0];
                    size[1] = size[0] / ratio;
                }
                if csize[1] > 0.0 && size[1] > csize[1] {
                    size[1] = csize[1];
                    size[0] = size[1] * ratio;
                }
            } else if size[0] / size[1].max(1e-3) > ratio {
                size[0] = size[1] * ratio;
            } else {
                size[1] = size[0] / ratio;
            }
        }
        if auto != 0 && placed.is_none() {
            // Not laid out yet (a drawn box `continue`d above): sized by
            // its content now, by the walk's rules.
            let at = [p[0] * csize[0] + p[1] * scale, p[2] * csize[1] + p[3] * scale];
            if let Some(grown) = crate::gui::auto_grow_now(d, x, size, csize, at, scale) {
                size = grown;
            }
        }
        // (negative sizes are reported as they are, as in Studio)
        size = [size[0] * own, size[1] * own];
        let anchor = crate::gui::anchor_point(d, x);
        let (left, top) = if let Some((slot, grid)) = placed {
            size = [slot.width(), slot.height()];
            if grid && auto != 0 {
                if let Some(rec) = rec.as_deref_mut() {
                    rec.deps.push((x, drawn(x), w.layout_dirty.contains(&x)));
                }
            }
            if grid && auto != 0 && (drawn(x).is_none() || w.layout_dirty.contains(&x)) {
                size = crate::gui::grow_axes(d, x, size, scale, auto, size[0]);
            }
            (cpos[0] + slot.left(), cpos[1] + slot.top())
        } else {
            (
                cpos[0] + p[0] * csize[0] + p[1] * scale - anchor[0] * size[0],
                cpos[1] + p[2] * csize[1] + p[3] * scale - anchor[1] * size[1],
            )
        };
        // Its centre, unturned, then turned about the parent's centre.
        let (cx, cy) = (left + size[0] * 0.5, top + size[1] * 0.5);
        let (pcx, pcy) = (cur.pos[0] + cur.size[0] * 0.5, cur.pos[1] + cur.size[1] * 0.5);
        let (sn, cs) = cur.rot.to_radians().sin_cos();
        let (dx, dy) = (cx - pcx, cy - pcy);
        let (tx, ty) = (pcx + cs * dx - sn * dy, pcy + sn * dx + cs * dy);
        // (a UIListLayout / UIGridLayout's child doesn't turn: gui_walk)
        let rot = if placed.is_some() { 0.0 } else { rustudio_render::scene::f32_of(crate::gui::eff_prop(d, x, "Rotation")).unwrap_or(0.0) };
        cur = AbsBox { pos: [tx - size[0] * 0.5, ty - size[1] * 0.5], size, rot: cur.rot + rot };
        cur_ref = x;
        scroll_basis = csize;
        scale *= own;
    }
    if let Some(rec) = rec {
        rec.chain = chain;
    }
    cur
}

/// Whether `r`'s drawn text may be out of date (its text or box changed
/// since the layout was handed over), for TextBounds.
fn text_dirty(w: &mut World, r: Ref) -> bool {
    abs_scan(w);
    if w.abs_all {
        return true;
    }
    let d = w.d();
    let mut c = r;
    for _ in 0..64 {
        if w.abs_dirty.contains(&c) {
            return true;
        }
        match d.dom.get_by_ref(c) {
            Some(i) if !doc::is_a(&i.class, "LayerCollector") => c = i.parent(),
            _ => break,
        }
    }
    false
}

/// Properties that change a GUI object's box, its children's, or its text.
fn layout_props() -> &'static rustc_hash::FxHashSet<rbx_dom_weak::Ustr> {
    static PROPS: std::sync::OnceLock<rustc_hash::FxHashSet<rbx_dom_weak::Ustr>> = std::sync::OnceLock::new();
    PROPS.get_or_init(|| {
        [
            "Size", "Position", "AnchorPoint", "Rotation", "SizeConstraint", "AutomaticSize", "Scale",
            "AspectRatio", "AspectType", "DominantAxis", "MinSize", "MaxSize", "PaddingLeft", "PaddingRight",
            "PaddingTop", "PaddingBottom", "IgnoreGuiInset", "ScreenInsets", "CanvasSize", "CanvasPosition",
            "Text", "TextSize", "Font", "FontFace", "TextScaled", "TextWrapped", "RichText", "LineHeight",
            "MaxTextSize", "MinTextSize", "Padding", "FillDirection", "HorizontalAlignment", "VerticalAlignment",
            "SortOrder", "CellSize", "CellPadding", "LayoutOrder", "Visible", "Enabled", "Name",
            "FillDirectionMaxCells", "StartCorner", "HorizontalFlex", "VerticalFlex",
            "ItemLineAlignment", "Wraps", "FlexMode", "GrowRatio", "ShrinkRatio", "AutomaticCanvasSize",
            "ScrollBarThickness", "VerticalScrollBarInset", "HorizontalScrollBarInset",
            "VerticalScrollBarPosition", "ScrollingDirection", "MajorAxis",
            "FillEmptySpaceColumns", "FillEmptySpaceRows", "Circular",
        ]
        .into_iter()
        .map(rbx_dom_weak::ustr)
        .collect()
    })
}

/// Non-GUI properties with overlapping names (such as Part.Size and
/// Attachment.Position) cannot change a screen layout. A Name changes one
/// only through `name_sorts_siblings`.
fn mark_layout_roots(d: &Document, marks: &[doc::Mark], roots: &mut rustc_hash::FxHashSet<Ref>) {
    let props = layout_props();
    for mark in marks {
        let (r, tree) = match *mark {
            doc::Mark::Prop(r, name) if name.as_str() == "Name" => {
                if let Some(p) = name_sorts_siblings(d, r) {
                    roots.insert(p);
                }
                continue;
            }
            doc::Mark::Prop(r, name) if props.contains(&name) => (r, false),
            doc::Mark::Tree(r) => (r, true),
            _ => continue,
        };
        if tree {
            // A Folder or Model may contain a GUI, so a tree change is
            // checked against the listener's ancestry regardless of class.
            roots.insert(r);
        }
        let Some(instance) = d.dom.get_by_ref(r) else { continue };
        if doc::is_a(&instance.class, "UIComponent") {
            if instance.parent().is_some() {
                roots.insert(instance.parent());
            }
        } else if !tree && doc::is_a(&instance.class, "GuiBase2d") {
            roots.insert(r);
        }
    }
}

/// The parent whose children a renamed GUI object `r` moves among: one
/// whose UIListLayout / UIGridLayout / UIPageLayout / UITableLayout sorts
/// them by Name (SortOrder Name; the walk's `place_children` reads Name for
/// nothing else). A game renaming its hidden inventory items every few
/// seconds re-read ~1,500 undrawn boxes under them each time (~20 ms).
fn name_sorts_siblings(d: &Document, r: Ref) -> Option<Ref> {
    let i = d.dom.get_by_ref(r)?;
    if !doc::is_a(&i.class, "GuiBase2d") {
        return None;
    }
    let p = i.parent();
    let sorted = d.dom.get_by_ref(p)?.children().iter().any(|&k| {
        d.dom.get_by_ref(k).is_some_and(|k| doc::is_a(&k.class, "UIGridStyleLayout"))
            && rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, k, "SortOrder")).unwrap_or(2) == 0
    });
    sorted.then_some(p)
}

fn layout_ancestor_dirty(d: &Document, roots: &rustc_hash::FxHashSet<Ref>, mut r: Ref) -> bool {
    if roots.is_empty() {
        return false;
    }
    while let Some(instance) = d.dom.get_by_ref(r) {
        if roots.contains(&r) {
            return true;
        }
        r = instance.parent();
    }
    false
}

/// `layout_ancestor_dirty` for many refs against one `roots` while the tree
/// doesn't change: every ref a walk passes keeps the walk's answer.
#[derive(Default)]
struct AncestorDirty {
    memo: rustc_hash::FxHashMap<Ref, bool>,
    path: Vec<Ref>,
}

impl AncestorDirty {
    fn check(&mut self, d: &Document, roots: &rustc_hash::FxHashSet<Ref>, r: Ref) -> bool {
        if roots.is_empty() {
            return false;
        }
        self.path.clear();
        let mut cur = r;
        let found = loop {
            if let Some(&known) = self.memo.get(&cur) {
                break known;
            }
            let Some(instance) = d.dom.get_by_ref(cur) else { break false };
            if roots.contains(&cur) {
                break true;
            }
            self.path.push(cur);
            cur = instance.parent();
        };
        for &p in &self.path {
            self.memo.insert(p, found);
        }
        found
    }
}

/// Every ref `layout_ancestor_dirty` finds dirty: the roots in the tree and
/// everything under them. None once more than `limit` are found.
fn under_roots(d: &Document, roots: &rustc_hash::FxHashSet<Ref>, limit: usize) -> Option<rustc_hash::FxHashSet<Ref>> {
    let mut out = rustc_hash::FxHashSet::default();
    let mut stack: Vec<Ref> = Vec::new();
    for &x in roots {
        stack.push(x);
        while let Some(r) = stack.pop() {
            let Some(i) = d.dom.get_by_ref(r) else { continue };
            // (already found: its subtree was pushed then)
            if !out.insert(r) {
                continue;
            }
            if out.len() > limit {
                return None;
            }
            stack.extend_from_slice(i.children());
        }
    }
    Some(out)
}

/// Every r with `d.is_ancestor(r, x)` for some x of `of`: each chain is
/// walked up only until it meets one already walked.
fn strict_ancestors(d: &Document, of: impl Iterator<Item = Ref>) -> rustc_hash::FxHashSet<Ref> {
    let mut out = rustc_hash::FxHashSet::default();
    for x in of {
        let mut cur = d.dom.get_by_ref(x).map(|i| i.parent());
        while let Some(p) = cur {
            if p.is_none() || !out.insert(p) {
                break;
            }
            cur = d.dom.get_by_ref(p).map(|i| i.parent());
        }
    }
    out
}

fn layout_needs_read(w: &World, r: Ref) -> bool {
    w.abs_all
        || layout_ancestor_dirty(w.d(), &w.abs_dirty, r)
        || layout_ancestor_dirty(w.d(), &w.layout_dirty, r)
}

/// Notes on `stamps` that `x` changed at `clock`: its box, its text, or what
/// it holds; and, up from it, what that changes (`stamp_parent`). A kept
/// read (`AbsMemo`) depends on nothing else under its LayerCollector than
/// the objects on its chain and what they lay out.
fn stamp_change(d: &Document, stamps: &mut rustc_hash::FxHashMap<Ref, u64>, clock: u64, x: Ref) {
    stamps.insert(x, clock);
    match d.dom.get_by_ref(x) {
        Some(i) if !doc::is_a(&i.class, "LayerCollector") => stamp_parent(d, stamps, clock, i.parent()),
        _ => {}
    }
}

/// A child of `p` changed: stamps `p` when its children's boxes depend on
/// their siblings (a UIListLayout / UIGridLayout / UIPageLayout /
/// UITableLayout, a ScrollingFrame's AutomaticCanvasSize) or its own box
/// on its children (AutomaticSize, a Folder or other holder in between),
/// and goes on up from a box that changed.
fn stamp_parent(d: &Document, stamps: &mut rustc_hash::FxHashMap<Ref, u64>, clock: u64, mut p: Ref) {
    use rustudio_render::scene::enum_u32;
    for _ in 0..64 {
        let Some(pi) = d.dom.get_by_ref(p) else { return };
        if !doc::is_a(&pi.class, "GuiBase2d") {
            stamps.insert(p, clock);
            p = pi.parent();
            continue;
        }
        let grows = doc::is_a(&pi.class, "GuiObject") && enum_u32(crate::gui::eff_prop(d, p, "AutomaticSize")).unwrap_or(0) != 0;
        let lays_out = grows
            || (pi.class == "ScrollingFrame" && enum_u32(crate::gui::eff_prop(d, p, "AutomaticCanvasSize")).unwrap_or(0) != 0)
            || pi.children().iter().any(|&k| {
                d.dom.get_by_ref(k).is_some_and(|k| {
                    matches!(k.class.as_str(), "UIListLayout" | "UIGridLayout" | "UIPageLayout" | "UITableLayout")
                })
            });
        if lays_out {
            stamps.insert(p, clock);
        }
        if !grows {
            return;
        }
        p = pi.parent();
    }
}

/// Stamps what the journal's marks since `from` changed, for the kept
/// reads (`stamp_change`); forgets them all when the journal lost track.
fn stamp_marks(w: &mut World, from: u64) {
    if w.abs_memo.is_empty() && w.text_memo.is_empty() {
        return;
    }
    if w.d().marks_since(from).is_none() {
        forget_abs_reads(w);
        return;
    }
    w.abs_clock += 1;
    let World { doc, abs_stamps, abs_clock, abs_holders, .. } = w;
    let d = doc.as_ref().expect("checked by World::d");
    let clock = *abs_clock;
    let gui_holder = |r: Ref| d.dom.get_by_ref(r).is_some_and(|i| doc::is_a(&i.class, "GuiBase2d") || i.class == "Folder");
    let props = layout_props();
    for mark in d.marks_since(from).unwrap_or_default() {
        match *mark {
            doc::Mark::Prop(r, name) if props.contains(&name) => {
                let Some(i) = d.dom.get_by_ref(r) else { continue };
                if doc::is_a(&i.class, "UIComponent") {
                    if i.parent().is_some() {
                        stamp_change(d, abs_stamps, clock, i.parent());
                    }
                } else if doc::is_a(&i.class, "GuiBase2d") {
                    stamp_change(d, abs_stamps, clock, r);
                }
            }
            doc::Mark::Tree(r) => {
                let Some(i) = d.dom.get_by_ref(r) else { continue };
                if doc::is_a(&i.class, "UIComponent") {
                    abs_stamps.insert(r, clock);
                    if i.parent().is_some() {
                        stamp_change(d, abs_stamps, clock, i.parent());
                    }
                } else if doc::is_a(&i.class, "GuiBase2d")
                    || i.class == "Folder"
                    || abs_holders.contains(&r)
                    || gui_holder(i.parent())
                {
                    stamp_change(d, abs_stamps, clock, r);
                }
            }
            _ => {}
        }
    }
}

/// Reads the journal since the last look and notes what scripts changed
/// (see `World::abs_dirty`).
fn abs_scan(w: &mut World) {
    let end = w.d().journal_end();
    if end == w.abs_scan {
        return;
    }
    let from = w.abs_scan;
    stamp_marks(w, from);
    let World { doc, abs_dirty, abs_scan, abs_all, layout_dirty, read_layout, .. } = w;
    let d = doc.as_ref().expect("checked by World::d");
    if let Some(marks) = d.marks_since(*abs_scan) {
        mark_layout_roots(d, marks, abs_dirty);
        for mark in marks {
            let r = match *mark {
                doc::Mark::Prop(r, name) if layout_props().contains(&name) => r,
                doc::Mark::Tree(r) => r,
                _ => continue,
            };
            if let Some(i) = d.dom.get_by_ref(r) {
                if doc::is_a(&i.class, "GuiBase2d") || doc::is_a(&i.class, "UIComponent") {
                    // Changing a child's order invalidates its parent's placements.
                    let root = if matches!(*mark, doc::Mark::Prop(_, name) if name.as_str() == "LayoutOrder") {
                        i.parent()
                    } else {
                        r
                    };
                    invalidate_layout_ancestors(d, layout_dirty, read_layout, root);
                }
            }
        }
    } else {
        *abs_all = true;
        read_layout.clear();
    }
    *abs_scan = end;
}

/// Invalidates cached script layout reads (`abs_dirty`, `layout_dirty`, `read_layout`,
/// `abs_memo`, `text_memo`, `abs_fast_cache`) when StyleSheets mutate isolated styled
/// properties without writing to the DOM journal.
pub(crate) fn note_styled_marks(w: &mut World, marks: &[doc::Mark]) {
    if marks.is_empty() {
        return;
    }
    w.abs_fast_cache = None;
    w.abs_epoch += 1;
    w.styled_layout_marks.extend(marks.iter().cloned());
    if !w.abs_memo.is_empty() || !w.text_memo.is_empty() {
        w.abs_clock += 1;
        let World { doc, abs_stamps, abs_clock, .. } = w;
        if let Some(d) = doc.as_ref() {
            let clock = *abs_clock;
            let props = layout_props();
            for mark in marks {
                let (r, is_layout) = match *mark {
                    doc::Mark::Prop(r, name) => (r, props.contains(&name)),
                    doc::Mark::Tree(r) => (r, true),
                };
                if !is_layout {
                    continue;
                }
                let Some(i) = d.dom.get_by_ref(r) else { continue };
                if doc::is_a(&i.class, "UIComponent") {
                    if i.parent().is_some() {
                        stamp_change(d, abs_stamps, clock, i.parent());
                    }
                } else if doc::is_a(&i.class, "GuiBase2d") {
                    stamp_change(d, abs_stamps, clock, r);
                }
            }
        }
    }
    let World { doc, abs_dirty, layout_dirty, read_layout, .. } = w;
    let Some(d) = doc.as_ref() else { return };
    mark_layout_roots(d, marks, abs_dirty);
    for mark in marks {
        let r = match *mark {
            doc::Mark::Prop(r, name) if layout_props().contains(&name) => r,
            doc::Mark::Tree(r) => r,
            _ => continue,
        };
        if let Some(i) = d.dom.get_by_ref(r) {
            if doc::is_a(&i.class, "GuiBase2d") || doc::is_a(&i.class, "UIComponent") {
                let root = if matches!(*mark, doc::Mark::Prop(_, name) if name.as_str() == "LayoutOrder") {
                    i.parent()
                } else {
                    r
                };
                invalidate_layout_ancestors(d, layout_dirty, read_layout, root);
            }
        }
    }
}

/// A GUI child left `parent` (`whole`: one that may have shaped `parent`'s
/// own box or content, a UIComponent).
pub(crate) fn invalidate_layout_parent(w: &mut World, parent: Ref, whole: bool) {
    let World { doc, layout_dirty, read_layout, .. } = w;
    if let Some(d) = doc {
        invalidate_layout_ancestors(d, layout_dirty, read_layout, parent);
    }
    note_child_left(w, parent, whole);
    // (`layout_dirty` grew: kept reads are checked again)
    w.abs_epoch += 1;
}

/// A child left `parent`: the kept reads its siblings' boxes or `parent`'s
/// may depend on are checked again (`stamp_change`; `whole`: `parent`
/// itself changed).
pub(crate) fn note_child_left(w: &mut World, parent: Ref, whole: bool) {
    if w.abs_memo.is_empty() && w.text_memo.is_empty() {
        return;
    }
    let World { doc, abs_stamps, abs_clock, abs_holders, .. } = w;
    let Some(d) = doc else { return };
    if d.dom.get_by_ref(parent).is_some_and(|p| {
        doc::is_a(&p.class, "GuiBase2d") || p.class == "Folder" || abs_holders.contains(&parent)
    }) {
        *abs_clock += 1;
        if whole {
            stamp_change(d, abs_stamps, *abs_clock, parent);
        } else {
            stamp_parent(d, abs_stamps, *abs_clock, parent);
        }
    }
}

fn invalidate_layout_ancestors(
    d: &Document,
    dirty: &mut rustc_hash::FxHashSet<Ref>,
    cache: &mut rustc_hash::FxHashMap<Ref, ReadLayout>,
    mut r: Ref,
) {
    while let Some(i) = d.dom.get_by_ref(r) {
        if !doc::is_a(&i.class, "GuiBase2d") && !doc::is_a(&i.class, "UIComponent") && i.class != "Folder" {
            break;
        }
        dirty.insert(r);
        cache.remove(&r);
        if doc::is_a(&i.class, "LayerCollector") {
            break;
        }
        r = i.parent();
    }
}

/// A placement pass is shared by all the geometry and content-size reads of
/// a container until a relevant write invalidates it.
pub(crate) struct ReadLayout {
    basis: Option<([f32; 2], f32)>,
    slots: std::collections::HashMap<Ref, egui::Rect>,
    extents: Vec<(Ref, crate::gui::GuiBox)>,
    own_scale: f32,
    padding: Option<Ref>,
    grid: bool,
    list: bool,
    drawn_only: bool,
    scroll_basis: Option<[f32; 2]>,
    scroll: Option<(ScrollSizeInputs, ScrollGeometry)>,
}

impl ReadLayout {
    fn entry<'a>(
        cache: &'a mut rustc_hash::FxHashMap<Ref, Self>,
        d: &Document,
        parent: Ref,
    ) -> &'a mut Self {
        cache.entry(parent).or_insert_with(|| {
            let mut layout = Self {
                basis: None,
                slots: Default::default(),
                extents: Vec::new(),
                own_scale: 1.0,
                padding: None,
                grid: false,
                list: false,
                drawn_only: false,
                scroll_basis: None,
                scroll: None,
            };
            let mut ui_scale = false;
            for &r in d.dom.get_by_ref(parent).map_or(&[][..], |i| i.children()) {
                match d.class_of(r).as_deref() {
                    Some("UIListLayout") => layout.list = true,
                    Some("UIGridLayout") => layout.grid = true,
                    Some("UIPageLayout" | "UITableLayout") => layout.drawn_only = true,
                    Some("UIPadding") if layout.padding.is_none() => layout.padding = Some(r),
                    Some("UIScale") if !ui_scale => {
                        ui_scale = true;
                        layout.own_scale = rustudio_render::scene::f32_of(crate::gui::eff_prop(d, r, "Scale")).unwrap_or(1.0);
                    }
                    _ => {}
                }
            }
            layout
        })
    }

    fn scroll_geometry(&mut self, d: &Document, r: Ref, inputs: ScrollSizeInputs) -> ScrollGeometry {
        if let Some((previous, geometry)) = self.scroll {
            if previous == inputs {
                return geometry;
            }
        }
        let geometry = scroll_geometry(d, r, inputs);
        self.scroll = Some((inputs, geometry));
        geometry
    }

    fn resolve(&mut self, d: &Document, parent: Ref, size: [f32; 2], scale: f32) {
        if self.basis == Some((size, scale)) || !(self.grid || self.list && !self.drawn_only) {
            return;
        }
        (self.slots, self.extents) = crate::gui::layout_slots(d, parent, size, scale);
        self.basis = Some((size, scale));
    }
}

fn drawn_box(w: &World, r: Ref) -> Option<AbsBox> {
    w.input.gui_layout.get(&r).map(|b| AbsBox { pos: b.pos, size: b.size, rot: b.rot })
}

/// The inputs needed by the last AbsoluteContentSize calculation. The
/// child list detects removals as well as additions and moves. The drawn
/// boxes can change without a document mark, for example on window resize.
pub(crate) struct ContentDependencies {
    parent: Ref,
    children: Vec<Ref>,
    drawn: Vec<(Ref, AbsBox)>,
    drawn_self: Option<AbsBox>,
    widget_canvas: Option<(Ref, Option<[f32; 2]>)>,
}

impl ContentDependencies {
    fn dirty(
        &self,
        w: &World,
        lay: Ref,
        parent: Ref,
        children: &[Ref],
        roots: &rustc_hash::FxHashSet<Ref>,
    ) -> bool {
        self.parent != parent
            || self.children != children
            || layout_ancestor_dirty(w.d(), roots, parent)
            || (!roots.is_empty() && children.iter().any(|r| roots.contains(r)))
            || self.widget_canvas.is_some_and(|(r, old)| old != drawn_box(w, r).map(|b| b.size))
            || ((!w.input.gui_layout.is_empty() || !self.drawn.is_empty() || self.drawn_self.is_some())
                && (drawn_box(w, lay) != self.drawn_self
                    || !children.iter().filter_map(|&r| drawn_box(w, r).map(|b| (r, b)))
                        .eq(self.drawn.iter().copied())))
    }

    fn capture(w: &World, lay: Ref, parent: Ref, children: &[Ref]) -> Self {
        // A dock widget can be resized independently of the main viewport.
        let widget_canvas = layer_collector(w, parent)
            .filter(|r| w.d().class_of(*r).is_some_and(|c| doc::is_a(&c, "PluginGui")))
            .map(|r| (r, drawn_box(w, r).map(|b| b.size)));
        Self {
            parent,
            children: children.to_vec(),
            drawn: children.iter().filter_map(|&r| drawn_box(w, r).map(|b| (r, b))).collect(),
            drawn_self: drawn_box(w, lay),
            widget_canvas,
        }
    }
}

fn layout_parent_and_children(d: &Document, r: Ref) -> (Ref, &[Ref]) {
    let parent = d.dom.get_by_ref(r).map_or_else(Ref::none, |i| i.parent());
    (parent, d.dom.get_by_ref(parent).map_or(&[], |p| p.children()))
}

/// Fires Changed / GetPropertyChangedSignal for AbsolutePosition,
/// AbsoluteSize and AbsoluteRotation of every listened GuiBase2d whose box
/// moved since scripts last saw it, and for Camera.ViewportSize, after a new
/// GUI layout or view size. Roblox fires these as the screen resizes; layouts
/// that fit themselves to the screen (Place A's 720p HUD canvas: a UIScale set
/// from ScreenGui.AbsoluteSize) stayed at the size the window had when they
/// were made.
pub fn fire_layout_changes(lua: &Lua) -> mlua::Result<()> {
    let mut fires: Vec<(Ref, &'static str)> = Vec::new();
    let mut view_fire = None;
    let topbar_due;
    {
        let _s = rustudio_core::bench::scope("lc_scan");
        let mut w = world(lua)?;
        let _styled = crate::gui::enter_styled(w.d().id);
        let view = w.input.view_size;
        topbar_due = view[0] > 0.0;
        let mut all = false;
        if view[0] > 0.0 && w.viewport_seen != Some(view) {
            let old = w.viewport_seen.replace(view);
            let had = old.is_some();
            // The top bar set by Roblox's CoreScripts runs to the view's right
            // edge: it follows the new width now, so TopbarInset changes
            // before the boxes, as in Studio, not when the CoreScript next
            // sets it a frame later.
            if let (Some(old), Some(bar)) = (old, w.topbar_inset.as_mut()) {
                if (bar.max.x - old[0]).abs() < 0.5 {
                    bar.max.x = view[0];
                }
            }
            let d = w.d();
            let cam = d.workspace().and_then(|ws| match d.prop(ws, "CurrentCamera") {
                Some(Variant::Ref(c)) if d.exists(c) => Some(c),
                _ => None,
            });
            if let (true, Some(c)) = (had, cam) {
                view_fire = Some(c);
            }
            // Every box scaled from the screen may have moved.
            all = true;
        }
        let scope = rustudio_core::bench::scope("lc_marks");
        let mut layout_marks = Vec::new();
        let need_marks = !all && !(w.gui_listening.is_empty() && w.layout_listening.is_empty());
        let props = layout_props();
        // The kept reads note what changed since the last look first (the
        // Layout reader holds those marks until it reads them below).
        let from = w.abs_scan;
        stamp_marks(&mut w, from);
        let ok = w.dm().visit_marks_for(doc::Reader::Layout, |m| {
            if !need_marks {
                return;
            }
            match *m {
                doc::Mark::Tree(_) => layout_marks.push(m.clone()),
                doc::Mark::Prop(_, name) if props.contains(&name) => layout_marks.push(m.clone()),
                _ => {}
            }
        });
        if !ok {
            all = true;
        }
        let styled_marks = std::mem::take(&mut w.styled_layout_marks);
        if need_marks && !styled_marks.is_empty() {
            for m in styled_marks {
                match m {
                    doc::Mark::Tree(_) => layout_marks.push(m),
                    doc::Mark::Prop(_, name) if props.contains(&name) => layout_marks.push(m),
                    _ => {}
                }
            }
        }
        // script reads still detect any mutations that happen after it.
        // (The kept reads are checked again against the cleared marks.)
        w.abs_scan = w.d().journal_end();
        w.abs_dirty.clear();
        w.layout_dirty.clear();
        w.read_layout.clear();
        w.abs_all = false;
        w.abs_epoch += 1;
        let mut roots = rustc_hash::FxHashSet::default();
        if !all && !layout_marks.is_empty() {
            mark_layout_roots(w.d(), &layout_marks, &mut roots);
        }
        drop(scope);
        // When the player tracks `gui_layout_gen` (>0), an idle frame with no
        // new drawn layout, no layout-relevant marks, and no new listeners has
        // nothing to check. Tests that insert into `gui_layout` directly leave
        // `gui_layout_gen == 0` and always run the full pass.
        let layout_updated = w.input.gui_layout_gen == 0 || w.input.gui_layout_gen != w.layout_gen_seen;
        w.layout_gen_seen = w.input.gui_layout_gen;
        if !all && !layout_updated && roots.is_empty() && w.listen_new.is_empty() {
            return Ok(());
        }

        let listen_new = std::mem::take(&mut w.listen_new);
        let mut boxes = Vec::new();
        // Listened text objects whose TextBounds may have changed: the drawn
        // ones, and the undrawn ones whose box is checked below.
        let mut texts = Vec::new();
        let mut laid = std::mem::take(&mut w.abs_laid);
        // Undrawn listened GUIs (a game's hidden menus and stored templates:
        // ~3,000 GUIs listened in a large game) are checked against the
        // refs under this pass's layout roots, walked down from the roots;
        // walking up from each GUI read every one of its ancestors from the
        // tree (13 % of that game's gameplay thread). Roots too large to walk
        // within that many refs fall back to shared upward walks.
        let scope = rustudio_core::bench::scope("lc_under");
        let under = if all || roots.is_empty() {
            None
        } else {
            under_roots(w.d(), &roots, w.gui_listening.len())
        };
        drop(scope);
        let mut dirty_memo = AncestorDirty::default();
        // Undrawn boxes are worked out one by one (`abs_now`, and TextBounds
        // measured in them): at most GUI_UNDRAWN_READS_PER_PASS a pass, the
        // rest in the next passes (`listen_new`), their Changed as many
        // frames late. A game's ~2,200 listened GUIs at its start, every one
        // new, took 75-135 ms in one pass.
        let mut undrawn_left = mech::GUI_UNDRAWN_READS_PER_PASS;
        let mut deferred = Vec::new();
        let scope = rustudio_core::bench::scope("lc_listening");
        rustudio_core::bench::add("count: abs_listening", w.gui_listening.len() as f64, 1);
        for &r in &w.gui_listening {
            if let Some(now) = drawn_box(&w, r) {
                laid.insert(r);
                if w.abs_seen.get(&r) != Some(&now) {
                    boxes.push((r, Some(now)));
                }
                if w.text_listening.contains(&r) {
                    texts.push(r);
                }
            } else {
                let was_laid = laid.remove(&r);
                if all
                    || was_laid
                    || listen_new.contains(&r)
                    || match &under {
                        Some(under) => under.contains(&r),
                        None => dirty_memo.check(w.d(), &roots, r),
                    }
                {
                    if undrawn_left == 0 {
                        deferred.push(r);
                        continue;
                    }
                    undrawn_left -= 1;
                    boxes.push((r, None));
                    if w.text_listening.contains(&r) {
                        texts.push(r);
                    }
                }
            }
        }
        drop(scope);
        rustudio_core::bench::add("count: lc_deferred", deferred.len() as f64, 1);
        w.abs_laid = laid;
        w.listen_new.extend(deferred);
        let scope = rustudio_core::bench::scope("lc_boxes");
        let mut changed_boxes: rustc_hash::FxHashSet<Ref> = Default::default();
        for (r, drawn) in boxes {
            // A seeded zero box waits until it is inside a LayerCollector.
            if w.abs_seen.get(&r).is_some_and(|b| b.size == [0.0; 2] && b.pos == [0.0; 2])
                && layer_collector(&w, r).is_none()
            {
                continue;
            }
            let now = drawn.unwrap_or_else(|| abs_now(&mut w, r));
            if let Some(old) = w.abs_seen.insert(r, now) {
                if old != now {
                    changed_boxes.insert(r);
                }
                if old.pos != now.pos {
                    fires.push((r, "AbsolutePosition"));
                }
                if old.size != now.size {
                    fires.push((r, "AbsoluteSize"));
                }
                if old.rot != now.rot {
                    fires.push((r, "AbsoluteRotation"));
                }
            } else {
                changed_boxes.insert(r);
            }
        }
        drop(scope);
        let scope = rustudio_core::bench::scope("lc_texts");
        // TextBounds: Roblox fires its Changed / GetPropertyChangedSignal when
        // the text, font or box re-measures it (a pill sized from TextBounds
        // after a Text change stayed at its first width).
        for r in texts {
            // (as the boxes: a seeded zero waits until it is inside a LayerCollector)
            if w.text_seen.get(&r) == Some(&[0.0; 2]) && layer_collector(&w, r).is_none() {
                continue;
            }
            let now = text_bounds_read(&mut w, r);
            if w.text_seen.insert(r, now).is_some_and(|old| old != now) {
                fires.push((r, "TextBounds"));
            }
        }
        drop(scope);

        // ScrollingFrame.AbsoluteCanvasSize / AbsoluteWindowSize: Studio fires
        // Changed / GetPropertyChangedSignal when CanvasSize, AutomaticCanvasSize,
        // or the frame's own box changes either derived size (DeveloperFramework's
        // Grid / MaterialGrid resizes its wrapper from AbsoluteCanvasSize).
        // Skip ScrollingFrames untouched by this frame's layout/journal changes.
        // Strict ancestors of every layout root and changed box, built at most
        // once (testing each ScrollingFrame against each of them walked
        // ancestor chains per pair: scroll frames × changed boxes).
        let scope = rustudio_core::bench::scope("lc_scroll");
        let mut above: Option<rustc_hash::FxHashSet<Ref>> = None;
        let scroll_frames: Vec<Ref> = w.gui_listening.iter().copied()
            .filter(|r| {
                // (the class read only for the listened ScrollingFrames)
                if !w.scroll_listening.contains(r) || w.d().class_of(*r).as_deref() != Some("ScrollingFrame") {
                    return false;
                }
                if all
                    || w.input.gui_layout_gen == 0
                    || listen_new.contains(r)
                    || !w.scroll_seen.contains_key(r)
                    || changed_boxes.contains(r)
                    || roots.contains(r)
                    || layout_ancestor_dirty(w.d(), &roots, *r)
                    || (layout_updated
                        && w.input.gui_layout.get(r).is_some_and(|b| {
                            w.scroll_seen.get(r).is_none_or(|&(c, win)| {
                                b.canvas.is_some_and(|bc| bc != c)
                                    || b.window.is_some_and(|bw| bw != win)
                            })
                        }))
                {
                    return true;
                }
                let d = w.d();
                above
                    .get_or_insert_with(|| strict_ancestors(d, roots.iter().chain(changed_boxes.iter()).copied()))
                    .contains(r)
            })
            .collect();
        for r in scroll_frames {
            if w.scroll_seen.get(&r).is_some_and(|&(c, win)| c == [0.0; 2] && win == [0.0; 2])
                && layer_collector(&w, r).is_none()
            {
                continue;
            }
            let now = scrolling_sizes(&mut w, r);
            if let Some(old) = w.scroll_seen.insert(r, now) {
                if old.0 != now.0 {
                    fires.push((r, "AbsoluteCanvasSize"));
                }
                if old.1 != now.1 {
                    fires.push((r, "AbsoluteWindowSize"));
                }
            }
        }
        drop(scope);
        let scope = rustudio_core::bench::scope("lc_layouts");
        let layouts: Vec<Ref> = w.layout_listening.iter().copied().filter(|r| {
            let (parent, children) = layout_parent_and_children(w.d(), *r);
            all || roots.contains(r) || w.layout_content.get(r)
                .is_none_or(|deps| deps.dirty(&w, *r, parent, children, &roots))
        }).collect();
        for r in layouts {
            let (parent, children) = layout_parent_and_children(w.d(), r);
            let deps = ContentDependencies::capture(&w, r, parent, children);
            let size = content_size(&w, r);
            w.layout_content.insert(r, deps);
            let now = AbsBox { pos: [0.0; 2], size, rot: 0.0 };
            // The first layout arrives from a zero-size state.
            let old = w.abs_seen.insert(r, now).map_or([0.0; 2], |b| b.size);
            if old != size {
                fires.push((r, "AbsoluteContentSize"));
            }
        }
        drop(scope);
        // (nothing kept for instances gone or no longer listened to)
        if w.abs_seen.len() > w.listening.len() {
            let World { abs_seen, listening, .. } = &mut *w;
            abs_seen.retain(|r, _| listening.contains(r));
        }
        if w.scroll_seen.len() > w.listening.len() {
            let World { scroll_seen, listening, .. } = &mut *w;
            scroll_seen.retain(|r, _| listening.contains(r));
        }
        if w.text_seen.len() > w.listening.len() {
            let World { text_seen, listening, .. } = &mut *w;
            text_seen.retain(|r, _| listening.contains(r));
        }
        // Camera.ViewportSize, then GuiService.TopbarInset, then the boxes
        // (Studio's order when the view resizes or a device is switched).
        if let Some(c) = view_fire {
            let pname = Value::String(lua.create_string("ViewportSize")?);
            w.fire(c, "Changed", vec![pname]);
            w.fire(c, "Changed:ViewportSize", vec![]);
        }
    }
    if topbar_due {
        let _s = rustudio_core::bench::scope("lc_topbar");
        crate::runtime::domains::gui_input::step_topbar(lua);
    }
    rustudio_core::bench::add("count: lc_fires", fires.len() as f64, 1);
    let mut w = world(lua)?;
    for (r, name) in &fires {
        let pname = Value::String(lua.create_string(name)?);
        w.fire(*r, "Changed", vec![pname]);
        w.fire(*r, &format!("Changed:{name}"), vec![]);
    }
    Ok(())
}

/// Fires what a Device Simulator switch changes, before the frame's layout
/// changes (fire_layout_changes), in Studio's order (measured mid-Play): the
/// UserInputService flags that changed (MouseEnabled, KeyboardEnabled,
/// TouchEnabled, GamepadEnabled), PreferredInput, then GamepadDisconnected /
/// GamepadConnected for the device's own pad. PlayerGui.CurrentScreenOrientation
/// changes one frame later. LastInputTypeChanged does not fire.
pub fn fire_device_changes(lua: &Lua) -> mlua::Result<()> {
    let mut w = world(lua)?;
    let now = w.input.device;
    let pad_now = w.input.virtual_pad;
    let pad_was = w.pad_seen;
    w.pad_seen = pad_now;
    let orient_due = std::mem::take(&mut w.orientation_due);
    let Some(was) = w.device_seen.replace(now) else {
        // (the first frame: what scripts read is already the device's)
        return Ok(());
    };
    let d = w.d();
    let root = d.dom.root_ref();
    let uis = d.find_child(root, "UserInputService");
    let orient_target = d.find_child(root, "Players").and_then(|p| {
        let lp = match d.prop(p, "LocalPlayer") {
            Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
            _ => d.find_child(p, "Player"),
        };
        d.find_child(lp?, "PlayerGui")
    });
    let mut fires: Vec<(Ref, &'static str)> = Vec::new();
    // MouseEnabled / KeyboardEnabled as scripts were last told: a key on a
    // phone turns them on with Changed the first time only; the next touch
    // turns them off silently (measured), and a later device switch reports
    // against what was announced.
    let announced = w.kbm_seen.unwrap_or([was.flags.mouse, was.flags.keyboard]);
    let same_device = was.id == now.id && was.screen == now.screen && was.safe == now.safe && was.simulated == now.simulated;
    // One console (or other device with its own pad) for another, the pad
    // in the same slot: Studio drops it and plugs it back in, with
    // PreferredInput passing through KeyboardAndMouse (measured: Xbox to
    // PS4). Scripts read Gamepad in both Changed handlers (estimate: they
    // run after the frame's changes).
    let swap = pad_was.is_some() && pad_was == pad_now && was.own_pad && now.own_pad && was.id != now.id;
    if !same_device {
        w.kbm_quiet = false;
    } else if was.flip && !now.flip {
        w.kbm_quiet = true;
    }
    let quiet = w.kbm_quiet;
    let mut kbm = announced;
    if let Some(u) = uis {
        let (a, b) = (was.flags, now.flags);
        for (i, name, new) in [(0, "MouseEnabled", b.mouse), (1, "KeyboardEnabled", b.keyboard)] {
            if !quiet && new != announced[i] {
                kbm[i] = new;
                fires.push((u, name));
            }
        }
        for (name, old, new) in [
            ("TouchEnabled", a.touch, b.touch),
            ("GamepadEnabled", a.gamepad, b.gamepad),
        ] {
            if old != new {
                fires.push((u, name));
            }
        }
        if a.preferred != b.preferred {
            fires.push((u, "PreferredInput"));
        }
    }
    w.kbm_seen = Some(kbm);
    for (r, name) in &fires {
        let pname = Value::String(lua.create_string(name)?);
        w.fire(*r, "Changed", vec![pname]);
        w.fire(*r, &format!("Changed:{name}"), vec![]);
    }
    if let Some(u) = uis.filter(|_| pad_was != pad_now || swap) {
        let pad = |lua: &Lua, i: u8| {
            LEnumItem::from_name("UserInputType", &format!("Gamepad{}", i + 1))
                .and_then(|e| crate::ltypes::enum_value(lua, e).ok())
                .unwrap_or(Value::Nil)
        };
        let preferred = |w: &mut World| -> mlua::Result<()> {
            w.fire(u, "Changed", vec![Value::String(lua.create_string("PreferredInput")?)]);
            w.fire(u, "Changed:PreferredInput", vec![]);
            Ok(())
        };
        if swap {
            preferred(&mut *w)?;
        }
        if let Some(i) = pad_was {
            w.fire(u, "GamepadDisconnected", vec![pad(lua, i)]);
        }
        if swap {
            preferred(&mut *w)?;
        }
        if let Some(i) = pad_now {
            w.fire(u, "GamepadConnected", vec![pad(lua, i)]);
        }
    }
    if orient_due {
        if let Some(pg) = orient_target {
            let pname = Value::String(lua.create_string("CurrentScreenOrientation")?);
            w.fire(pg, "Changed", vec![pname]);
            w.fire(pg, "Changed:CurrentScreenOrientation", vec![]);
        }
    }
    if was.portrait != now.portrait {
        w.orientation_due = true;
    }
    Ok(())
}

/// UIListLayout / UIGridLayout / UITableLayout / UIPageLayout.AbsoluteContentSize:
/// the layout's own recorded extent from the last walk, else the bounding box of
/// its visible direct GuiObject siblings from their UDim2s.
pub(crate) fn content_size(w: &World, r: Ref) -> [f32; 2] {
    if let Some(b) = w.input.gui_layout.get(&r) {
        return b.size;
    }
    let d = w.d();
    let (_, children) = layout_parent_and_children(d, r);
    let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
    let mut any = false;
    for &k in children {
        if !d.class_of(k).is_some_and(|c| doc::is_a(&c, "GuiObject"))
            || matches!(crate::gui::eff_prop(d, k, "Visible"), Some(Variant::Bool(false)))
        {
            continue;
        }
        any = true;
        let (pos, size) = match w.input.gui_layout.get(&k) {
            Some(b) => (b.pos, b.size),
            None => gui_rect(w, k, 0),
        };
        for a in 0..2 {
            mn[a] = mn[a].min(pos[a]);
            mx[a] = mx[a].max(pos[a] + size[a]);
        }
    }
    if any { [mx[0] - mn[0], mx[1] - mn[1]] } else { [0.0; 2] }
}

fn content_size_now(w: &mut World, r: Ref) -> [f32; 2] {
    let (parent, _) = layout_parent_and_children(w.d(), r);
    if !matches!(w.d().class_of(r).as_deref(), Some("UIListLayout" | "UIGridLayout"))
        || parent.is_none()
    {
        return content_size(w, r);
    }
    abs_scan(w);
    if !layout_needs_read(w, parent) {
        if let Some(b) = drawn_box(w, r) {
            return b.size;
        }
    }
    let mut size = abs_now(w, parent).size;
    let scale = layout_scale(w, parent);
    if w.d().class_of(parent).as_deref() == Some("ScrollingFrame") {
        size = scroll_geometry_now(w, parent, size, scale).content;
    }
    let d = w.doc.as_ref().expect("checked by World::d");
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0], size[1]));
    let padded = crate::gui::read_padding(d, parent, rect, scale);
    let slots = ReadLayout::entry(&mut w.read_layout, d, parent);
    slots.resolve(d, parent, [padded.width(), padded.height()], scale);
    slots.extents.iter().find(|(lay, _)| *lay == r).map_or([0.0; 2], |(_, b)| b.size)
}

fn gui_rect(w: &World, r: Ref, depth: usize) -> ([f32; 2], [f32; 2]) {
    let d = w.d();
    let screen = if w.input.view_size[0] > 0.0 {
        w.input.view_size
    } else {
        [1265.0, 836.0]
    };
    let Some(i) = d.dom.get_by_ref(r) else {
        return ([0.0; 2], screen);
    };
    if depth <= 64 && !doc::is_a(&i.class, "GuiBase2d") && !i.parent().is_none() && i.class != "DataModel" && d.dom.get_by_ref(i.parent()).is_some_and(|p| doc::is_a(&p.class, "GuiBase2d") || p.class == "Folder") {
        // A Folder (or any non-GUI holder) between GUI objects has no box:
        // its children are laid out in the GUI object above it.
        return gui_rect(w, i.parent(), depth + 1);
    }
    if depth > 64 || !doc::is_a(&i.class, "GuiObject") {
        // The GUI's own canvas: a ScreenGui below the top bar inset (unless it
        // ignores it), a SurfaceGui its CanvasSize.
        // (no top bar in the edit DataModel: a ScreenGui there, in CoreGui
        // or StarterGui, is the whole view: )
        let inset = if w.mode == crate::runtime::RunMode::Edit { 0.0 } else { mech::GUI_TOP_INSET };
        // A plugin's dock widget: its panel's content, 0 x 0 while closed.
        if doc::is_a(&i.class, "PluginGui") {
            return ([0.0, 0.0], w.input.gui_layout.get(&r).filter(|_| matches!(d.prop(r, "Enabled"), Some(Variant::Bool(true)))).map_or([0.0, 0.0], |b| b.size));
        }
        return match i.class.as_str() {
            // None on a device with a notch: the whole screen, under it
            // (measured, iPhone 14 landscape: (-47, -58) 843x389).
            "ScreenGui" if inset > 0.0 && rustudio_render::scene::enum_u32(d.prop(r, "ScreenInsets")) == Some(0) => {
                let dev = &w.input.device;
                ([-dev.safe[0], -dev.safe[1] - inset], dev.screen_or(screen))
            }
            "ScreenGui" if matches!(rustudio_render::scene::enum_u32(d.prop(r, "ScreenInsets")), Some(0 | 1)) => {
                ([0.0, -inset], screen)
            }
            // TopbarSafeInsets: the bar's free area, GuiService.TopbarInset
            // (gui_input.rs roots; gui_input.luau topbar_inset).
            "ScreenGui" if inset > 0.0 && rustudio_render::scene::enum_u32(d.prop(r, "ScreenInsets")) == Some(3) => {
                let bar = w.topbar_inset(screen[0]);
                ([bar.min.x, bar.min.y - inset], (bar.max - bar.min).to_array())
            }
            "ScreenGui" => ([0.0, 0.0], [screen[0], screen[1] - inset]),
            "SurfaceGui" => match d.prop(r, "CanvasSize") {
                Some(Variant::Vector2(v)) => ([0.0, 0.0], [v.x, v.y]),
                _ => ([0.0, 0.0], [800.0, 600.0]),
            },
            // A BillboardGui's canvas comes from its drawn camera projection
            // once rendered; before first draw, use pixel Size or screen.
            "BillboardGui" => {
                if let Some(b) = w.input.gui_layout.get(&r) {
                    (b.pos, b.size)
                } else {
                    match d.prop(r, "Size") {
                        Some(Variant::UDim2(u)) if u.x.scale == 0.0 && u.y.scale == 0.0 => {
                            ([0.0, 0.0], [u.x.offset as f32, u.y.offset as f32])
                        }
                        _ => ([0.0, 0.0], screen),
                    }
                }
            }
            _ => ([0.0, 0.0], screen),
        };
    }
    let (mut ppos, mut psize) = gui_rect(w, i.parent(), depth + 1);
    // Children sit inside the parent's UIPadding (a ScreenGui's too).
    let pad = d.dom.get_by_ref(i.parent()).and_then(|p| {
        p.children().iter().copied().find(|c| d.class_of(*c).is_some_and(|k| k == "UIPadding"))
    });
    if let Some(pad) = pad {
        let u = |name: &str| match crate::gui::eff_prop(d, pad, name) {
            Some(Variant::UDim(u)) => [u.scale, u.offset as f32],
            _ => [0.0, 0.0],
        };
        let (l, rr, t, b) = (u("PaddingLeft"), u("PaddingRight"), u("PaddingTop"), u("PaddingBottom"));
        let (left, top) = (l[0] * psize[0] + l[1], t[0] * psize[1] + t[1]);
        ppos = [ppos[0] + left, ppos[1] + top];
        psize = [
            psize[0] - left - rr[0] * psize[0] - rr[1],
            psize[1] - top - b[0] * psize[1] - b[1],
        ];
    }
    let udim2 = |name: &str| match crate::gui::eff_prop(d, r, name) {
        Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
        _ => [0.0; 4],
    };
    let s = udim2("Size");
    let p = udim2("Position");
    let mut size = [s[0] * psize[0] + s[1], s[2] * psize[1] + s[3]];
    if rustudio_render::scene::enum_u32(crate::gui::eff_prop(d, r, "AutomaticSize")).unwrap_or(0) != 0 {
        let at = [p[0] * psize[0] + p[1], p[2] * psize[1] + p[3]];
        if let Some(grown) = crate::gui::auto_grow_now(d, r, size, psize, at, 1.0) {
            size = grown;
        }
    }
    let anchor = crate::gui::anchor_point(d, r);
    let pos = [
        ppos[0] + p[0] * psize[0] + p[1] - anchor[0] * size[0],
        ppos[1] + p[2] * psize[1] + p[3] - anchor[1] * size[1],
    ];
    (pos, size)
}

/// Read-side overrides: Mouse, Sound playback state, GUI layout, camera viewport.
/// A stored value, else `default` (for engine-owned properties the
/// reflection database has no default for).
fn stored_or(
    lua: &Lua,
    r: Ref,
    key: &str,
    default: impl FnOnce(&Lua) -> mlua::Result<Value>,
) -> mlua::Result<Option<Value>> {
    let v = world(lua)?
        .d()
        .dom
        .get_by_ref(r)
        .and_then(|i| i.properties.get(&rbx_dom_weak::ustr(key)).cloned());
    match v {
        Some(v) => {
            let enum_name = match key {
                "MouseBehavior" => Some("MouseBehavior"),
                "FloorMaterial" => Some("Material"),
                "CreatorType" => Some("CreatorType"),
                _ => None,
            };
            Ok(Some(variant_to_lua(lua, &v, enum_name)?))
        }
        None => Ok(Some(default(lua)?)),
    }
}

fn enum_item(lua: &Lua, en: &str, item: &str) -> mlua::Result<Value> {
    match LEnumItem::from_name(en, item) {
        Some(i) => crate::ltypes::enum_value(lua, i),
        None => Ok(Value::Nil),
    }
}

/// Client device and engine state the default player scripts read: the
/// simulated device's input (Device Simulator), else a desktop with keyboard
/// and mouse, no touch, gamepad or VR (Studio's Play).
fn device_prop(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let b = |v: bool| Ok(Some(Value::Boolean(v)));
    let flags = || world(lua).map(|w| w.input.device.flags);
    match (class, key) {
        ("UserInputService", "TouchEnabled") => b(flags()?.touch),
        ("UserInputService", "KeyboardEnabled") => b(flags()?.keyboard),
        ("UserInputService", "MouseEnabled") => b(flags()?.mouse),
        ("UserInputService", "GamepadEnabled") => b(flags()?.gamepad || world(lua)?.input.gamepad_mask() != 0),
        (
            "UserInputService",
            "VREnabled"
            | "AccelerometerEnabled"
            | "GyroscopeEnabled"
            | "OnScreenKeyboardVisible"
            | "ModalEnabled",
        ) => b(false),
        ("UserInputService", "PreferredInput") => {
            Ok(Some(enum_item(lua, "PreferredInput", flags()?.preferred.enum_name())?))
        }
        ("UserInputService", "MouseBehavior") => {
            stored_or(lua, r, key, |l| enum_item(l, "MouseBehavior", "Default"))
        }
        ("UserInputService", "MouseIconEnabled") => {
            stored_or(lua, r, key, |_| Ok(Value::Boolean(true)))
        }
        ("UserInputService", "MouseDeltaSensitivity") => {
            stored_or(lua, r, key, |_| Ok(Value::Number(1.0)))
        }
        ("UserInputService", "MouseIcon") => {
            stored_or(lua, r, key, |l| Ok(Value::String(l.create_string("")?)))
        }
        ("Lighting", "ClockTime") => Ok(Some(Value::Number(clock_hours(lua, r)? as f64))),
        ("GuiService", "IsModalDialog" | "IsWindows") => b(false),
        ("GuiService", "TouchControlsEnabled") => {
            stored_or(lua, r, key, |_| Ok(Value::Boolean(true)))
        }
        (
            "VRService",
            "VREnabled"
            | "ThirdPersonFollowCamEnabled"
            | "AvatarGestures"
            | "AutomaticScaling"
            | "FadeOutViewOnCollision",
        ) => b(false),
        ("VRService", "VRDeviceName") => Ok(Some(Value::String(lua.create_string("")?))),
        ("Camera", "NearPlaneZ") => Ok(Some(Value::Number(-0.1))),
        // Round 25: the cell box CopyRegion(MaxExtents) copies everything in,
        // and a TerrainRegion's size from its extents.
        ("Terrain", "MaxExtents") => {
            let v = |c: i16| crate::ltypes::LVector3int16([c; 3]);
            let r = crate::ltypes::LRegion3int16 { min: v(-32000), max: v(32000) };
            Ok(Some(Value::UserData(lua.create_userdata(r)?)))
        }
        ("Terrain" | "TerrainRegion", "IsSmooth") => b(true),
        // Saved, not scriptable: Studio says "ExtentsMin is not a valid
        // member of TerrainRegion" (round 26, region_probe.luau).
        ("TerrainRegion", "ExtentsMin" | "ExtentsMax") => {
            let full = world(lua)?.full_name(r);
            Err(rt_err(format!("{key} is not a valid member of TerrainRegion \"{full}\"")))
        }
        ("TerrainRegion", "SizeInCells") => {
            let w = world(lua)?;
            let ext = |k: &str| match w.d().prop(r, k) {
                Some(Variant::Vector3int16(v)) => Vec3::new(v.x as f32, v.y as f32, v.z as f32),
                _ => Vec3::ZERO,
            };
            // (Max inclusive; a freshly created TerrainRegion with no stored extents holds nothing)
            let has = w
                .d()
                .dom
                .get_by_ref(r)
                .is_some_and(|i| i.properties.contains_key(&ustr("ExtentsMax")));
            let size = if has { (ext("ExtentsMax") - ext("ExtentsMin") + Vec3::ONE).max(Vec3::ZERO) } else { Vec3::ZERO };
            drop(w);
            Ok(Some(vec3_value(lua, size)?))
        }
        ("Camera", "HeadScale") => stored_or(lua, r, key, |_| Ok(Value::Number(1.0))),
        ("Camera", "HeadLocked") => stored_or(lua, r, key, |_| Ok(Value::Boolean(true))),
        ("Terrain", "Decoration") => stored_or(lua, r, key, |_| Ok(Value::Boolean(false))),
        ("Terrain", "GrassLength") => stored_or(lua, r, key, |_| Ok(Value::Number(0.7))),
        ("Humanoid", "MoveDirection") => stored_or(lua, r, key, |l| {
            Ok(LVector3(Vec3::ZERO).into_value())
        }),
        // RootPart and the deprecated Torso share one getter in Studio
        // the rig's HumanoidRootPart, else
        // UpperTorso (R15) / Torso (R6). Old free-model NPCs test
        // `Humanoid.Torso ~= nil` to see they're alive (Place B's ZombieScript).
        ("Humanoid", "RootPart" | "Torso" | "LeftLeg" | "RightLeg") => {
            let found = {
                let w = world(lua)?;
                let d = w.d();
                let parent = d
                    .dom
                    .get_by_ref(r)
                    .map(|i| i.parent())
                    .unwrap_or_else(Ref::none);
                // RigType: R6 0, R15 1.
                let r15 = rustudio_render::scene::enum_u32(d.prop(r, "RigType")).unwrap_or(0) != 0;
                let part_named = |name: &str| {
                    d.dom.get_by_ref(parent).and_then(|p| {
                        p.children().iter().copied().find(|c| {
                            d.dom
                                .get_by_ref(*c)
                                .is_some_and(|i| i.name == name && doc::is_a(&i.class, "BasePart"))
                        })
                    })
                };
                match key {
                    "LeftLeg" => part_named(if r15 { "LeftUpperLeg" } else { "Left Leg" }),
                    "RightLeg" => part_named(if r15 { "RightUpperLeg" } else { "Right Leg" }),
                    _ => {
                        let fallback = if r15 { mech::ROOT_PART_FALLBACK_R15 } else { mech::ROOT_PART_FALLBACK_R6 };
                        part_named("HumanoidRootPart").or_else(|| part_named(fallback))
                    }
                }
            };
            Ok(Some(match found {
                Some(x) => inst_value(lua, x)?,
                None => Value::Nil,
            }))
        }
        (_, "MeshSize") if doc::is_a(class, "TriangleMeshPart") => {
            // Neither saved nor replicated (API dump: NotReplicated, CanLoad
            // false): it reads InitialSize, the size the mesh or union was
            // made at [verified: Studio 0.747 TriangleMeshPartProp.cpp
            // registers MeshSize with TriangleMeshPartProp::getInitialSize;
            // a map's resized unions read MeshSize 19.375 long at Size 9.86
            // to 25]. rustudio's own mesh parts keep a MeshSize; with neither,
            // Size (an estimate). Scripts read 0, 0, 0 for every union.
            let w = world(lua)?;
            let d = w.d();
            let v = |k: &str| rustudio_render::scene::vec3_of(d.prop(r, k)).filter(|v| v.max_element() > 0.0);
            let s = v("MeshSize").or_else(|| v("InitialSize")).or_else(|| v("Size")).unwrap_or(Vec3::ZERO);
            drop(d);
            drop(w);
            Ok(Some(vec3_value(lua, s)?))
        }
        (_, "CollisionGroupId") if doc::is_a(class, "BasePart") => {
            let id = crate::runtime::domains::world::groups::part_collision_group_id(lua, r)?;
            Ok(Some(Value::Integer(id as i64)))
        }
        (_, "Mass" | "AssemblyMass") if doc::is_a(class, "BasePart") => {
            // Plastic density × volume; a character's assembly is its whole
            // model (less Massless parts), other parts count alone.
            let w = world(lua)?;
            let d = w.d();
            let mass = |p: Ref| {
                let s = rustudio_render::scene::vec3_of(d.prop(p, "Size")).unwrap_or(Vec3::ONE);
                s.x * s.y * s.z * mech::PART_DENSITY
            };
            let mut m = mass(r);
            if key == "AssemblyMass" {
                let model = d
                    .dom
                    .get_by_ref(r)
                    .map(|i| i.parent())
                    .unwrap_or_else(Ref::none);
                let humanoid_model = d.dom.get_by_ref(model).is_some_and(|i| {
                    i.children()
                        .iter()
                        .any(|c| d.class_of(*c).is_some_and(|k| k == "Humanoid"))
                });
                if humanoid_model {
                    m = d
                        .dom
                        .descendants_of(model)
                        .filter(|i| {
                            doc::is_a(&i.class, "BasePart")
                                && !matches!(
                                    d.prop(i.referent(), "Massless"),
                                    Some(Variant::Bool(true))
                                )
                        })
                        .map(|i| mass(i.referent()))
                        .sum();
                }
            }
            Ok(Some(Value::Number(m as f64)))
        }
        // An unpublished place opened from a file, as in Studio: no place,
        // universe or creator ids (0) and version 0.
        ("DataModel", "PlaceId" | "GameId" | "CreatorId" | "PlaceVersion") => {
            stored_or(lua, r, key, |_| Ok(Value::Number(0.0)))
        }
        // DataModel.Workspace (API dump: a read-only property) is the
        // Workspace service whatever its Name. A game whose server renames
        // its Workspace (a GUID) left `game.Workspace` nil, and the chat's
        // ChatBoxContextMenu (`game.Workspace.CurrentCamera` as it loads)
        // failed with every chat module requiring it.
        ("DataModel", "Workspace") => {
            let ws = world(lua)?.d().workspace();
            ws.map(|ws| inst_value(lua, ws)).transpose()
        }
        ("Humanoid", "CameraOffset") => stored_or(lua, r, key, |l| {
            Ok(LVector3(Vec3::ZERO).into_value())
        }),
        ("Humanoid", "SeatPart") => stored_or(lua, r, key, |_| Ok(Value::Nil)),
        ("Humanoid", "FloorMaterial") => {
            stored_or(lua, r, key, |l| enum_item(l, "Material", "Plastic"))
        }
        ("Humanoid", "EvaluateStateMachine") => {
            stored_or(lua, r, key, |_| Ok(Value::Boolean(true)))
        }
        _ => Ok(None),
    }
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if class == "MeshPart" && matches!(key, "MeshContent" | "MeshId") {
        if let Some(em) = super::editable::linked_mesh(r) {
            return Ok(Some(if key == "MeshId" {
                Value::String(lua.create_string("")?)
            } else {
                super::editable::content_value(lua, &rbx_dom_weak::types::Content::from_referent(em))?
            }));
        }
    }
    if class.starts_with("Editable") {
        if let Some(v) = super::editable::prop_get(lua, r, class, key)? {
            return Ok(Some(v));
        }
    }
    if let Some(v) = device_prop(lua, r, class, key)? {
        return Ok(Some(v));
    }
    if matches!(
        key,
        "AbsoluteSize" | "AbsolutePosition" | "AbsoluteRotation"
    ) && doc::is_a(class, "GuiBase2d")
    {
        // Reuse the drawn box until a layout dependency changes.
        let b = {
            let mut w = world(lua)?;
            let b = abs_now(&mut w, r);
            // Preserve a seeded zero box on a listened, not-yet-drawn GuiObject so
            // the first layout pass still fires its initial AbsoluteSize/Position
            // signal (e.g., ScrollingFrame.AbsoluteWindowSize reads AbsoluteSize
            // internally during mount before the first draw).
            let keep_zero = w.gui_listening.contains(&r)
                && !w.input.gui_layout.contains_key(&r)
                && w.abs_seen
                    .get(&r)
                    .is_some_and(|s| s.size == [0.0; 2] && s.pos == [0.0; 2]);
            if !keep_zero {
                // (what the script saw: a later layout that differs fires Changed)
                w.abs_seen.insert(r, b);
            }
            b
        };
        return Ok(Some(match key {
            "AbsoluteSize" => Value::UserData(
                lua.create_userdata(LVector2(glam::Vec2::new(b.size[0], b.size[1])))?,
            ),
            "AbsolutePosition" => Value::UserData(
                lua.create_userdata(LVector2(glam::Vec2::new(b.pos[0], b.pos[1])))?,
            ),
            _ => Value::Number(b.rot as f64),
        }));
    }
    if key == "Localize" && doc::is_a(class, "GuiBase2d") {
        let v = world(lua)?
            .d()
            .prop(r, "AutoLocalize")
            .and_then(|v| match v {
                Variant::Bool(b) => Some(b),
                _ => None,
            })
            .unwrap_or(true);
        return Ok(Some(Value::Boolean(v)));
    }
    // UIListLayout / UIGridLayout / UITableLayout.AbsoluteContentSize: the
    // extent of the visible GuiObjects it lays out (its siblings).
    if key == "AbsoluteContentSize" && doc::is_a(class, "UIGridStyleLayout") {
        let size = {
            let mut w = world(lua)?;
            let size = content_size_now(&mut w, r);
            // (what the script saw: a later layout that differs fires Changed)
            w.abs_seen.insert(r, AbsBox { pos: [0.0; 2], size, rot: 0.0 });
            size
        };
        return Ok(Some(Value::UserData(lua.create_userdata(LVector2(glam::Vec2::new(size[0], size[1])))?)));
    }
    if key == "CanvasPosition" && class == "ScrollingFrame" {
        let clamped = {
            let w = world(lua)?;
            let raw = match w.d().prop(r, "CanvasPosition") {
                Some(Variant::Vector2(v)) => [v.x, v.y],
                _ => [0.0, 0.0],
            };
            if let Some(b) = w.input.gui_layout.get(&r).copied() {
                let cs = match w.d().prop(r, "CanvasSize") {
                    Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
                    _ => [0.0, 0.0, 2.0, 0.0],
                };
                if let Some(canvas) = b.canvas_for(cs).or(b.canvas) {
                    let win = b.window.unwrap_or(b.size);
                    let max_x = (canvas[0] - win[0]).max(0.0);
                    let max_y = (canvas[1] - win[1]).max(0.0);
                    Some([raw[0].clamp(0.0, max_x), raw[1].clamp(0.0, max_y)])
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some([cx, cy]) = clamped {
            return Ok(Some(Value::UserData(lua.create_userdata(LVector2(glam::Vec2::new(cx, cy)))?)));
        }
    }
    if key == "TextBounds" && matches!(class, "TextLabel" | "TextButton" | "TextBox") {
        let t = {
            let mut w = world(lua)?;
            let t = text_bounds_read(&mut w, r);
            // (what the script saw: a later layout that differs fires Changed)
            if w.text_listening.contains(&r) {
                w.text_seen.insert(r, t);
            }
            t
        };
        return Ok(Some(Value::UserData(lua.create_userdata(LVector2(glam::Vec2::new(t[0], t[1])))?)));
    }
    if key == "LocalTransparencyModifier"
        && (doc::is_a(class, "BasePart")
            || matches!(class, "Fire" | "Smoke" | "Sparkles" | "Explosion" | "ParticleEmitter" | "Beam" | "Trail"))
    {
        // Client-only (never saved): 0 until a script sets it.
        let v = rustudio_render::scene::f32_of(
            world(lua)?
                .d()
                .dom
                .get_by_ref(r)
                .and_then(|i| i.properties.get(&rbx_dom_weak::ustr(key)).cloned()),
        )
        .unwrap_or(0.0);
        return Ok(Some(Value::Number(v as f64)));
    }
    if class == "AnimationTrack"
        && matches!(
            key,
            "Speed"
                | "IsPlaying"
                | "Length"
                | "TimePosition"
                | "WeightCurrent"
                | "WeightTarget"
                | "Looped"
                | "Priority"
                | "Animation"
        )
    {
        // The library's track state (an animation that couldn't load has Length 0, as in Roblox).
        let get: mlua::Function = lua.globals().get("__rs_track_get")?;
        let v: Value = get.call((inst_value(lua, r)?, key))?;
        if !v.is_nil() {
            return Ok(Some(v));
        }
    }
    if class == "Camera" && key == "ViewportSize" {
        let v = world(lua)?.input.view_size;
        let v = if v[0] > 0.0 { v } else { [1265.0, 836.0] };
        return Ok(Some(Value::UserData(
            lua.create_userdata(LVector2(glam::Vec2::new(v[0], v[1])))?,
        )));
    }
    if doc::is_a(class, "Mouse") {
        let inp = world(lua)?.input.clone();
        let target_filter = world(lua).ok().and_then(|w| match w.d().prop(r, "TargetFilter") {
            Some(Variant::Ref(tf)) if tf.is_some() && w.d().exists(tf) => Some(tf),
            _ => None,
        });
        let ray_rot = |dir: Vec3| -> glam::Mat3 {
            let f = dir.normalize_or_zero();
            if f.length_squared() < 1e-6 {
                return glam::Mat3::IDENTITY;
            }
            let up = if f.y.abs() > 0.999 { Vec3::Z } else { Vec3::Y };
            let right = f.cross(up).normalize_or_zero();
            let true_up = right.cross(f).normalize_or_zero();
            glam::Mat3::from_cols(right, true_up, -f)
        };
        let rot = ray_rot(inp.mouse_ray.1);
        let (mouse_target, mouse_hit_pos) = if matches!(key, "Hit" | "hit" | "Target" | "target" | "TargetSurface")
            && inp.mouse_ray.1.length_squared() > 0.25
            && (target_filter.is_some() || inp.mouse_target.is_none())
        {
            let filter = Filter {
                list: FilterRefs::from_iter_refs(target_filter.into_iter()),
                ignore_water: true,
                ..Filter::none()
            };
            match cast(lua, inp.mouse_ray.0, inp.mouse_ray.1 * 10000.0, &filter)? {
                Some((part, pt, _, _)) => (Some(part), Some(pt)),
                None => (None, None),
            }
        } else {
            (inp.mouse_target, inp.mouse_hit.map(|h| h.pos))
        };
        let hit = Xform {
            pos: mouse_hit_pos.unwrap_or_else(|| inp.mouse_ray.0 + inp.mouse_ray.1 * 10000.0),
            rot,
        };
        return Ok(Some(match key {
            "Hit" | "hit" => cframe_value(lua, hit)?,
            // The face of Target the mouse is over (the hit's nearest face).
            "TargetSurface" => {
                let face = mouse_target.and_then(|t| {
                    let w = world(lua).ok()?;
                    let d = w.d();
                    let txf = rustudio_render::scene::xform_of(d, t)?;
                    let size = rustudio_render::scene::vec3_of(d.prop(t, "Size")).unwrap_or(Vec3::ONE);
                    let rel = (txf.rot.transpose() * (hit.pos - txf.pos))
                        / (size * 0.5).max(Vec3::splat(1e-4));
                    let a = rel.abs();
                    Some(if a.x >= a.y && a.x >= a.z {
                        if rel.x > 0.0 { "Right" } else { "Left" }
                    } else if a.y >= a.z {
                        if rel.y > 0.0 { "Top" } else { "Bottom" }
                    } else if rel.z > 0.0 {
                        "Back"
                    } else {
                        "Front"
                    })
                });
                enum_item(lua, "NormalId", face.unwrap_or("Top"))?
            }
            "Target" | "target" => match mouse_target {
                Some(t) => inst_value(lua, t)?,
                None => Value::Nil,
            },
            "Origin" => cframe_value(
                lua,
                Xform {
                    pos: inp.mouse_ray.0,
                    rot,
                },
            )?,
            "UnitRay" => Value::UserData(lua.create_userdata(crate::ltypes::LRay {
                origin: inp.mouse_ray.0,
                direction: inp.mouse_ray.1.normalize_or_zero(),
            })?),
            "X" => Value::Number(inp.mouse_xy[0] as f64),
            "Y" => Value::Number(inp.mouse_xy[1] as f64),
            "ViewSizeX" => Value::Number(inp.view_size[0] as f64),
            "ViewSizeY" => Value::Number(inp.view_size[1] as f64),
            _ => return Ok(None),
        }));
    }
    // Run-time properties with Roblox's documented values (round 12, from the
    // API-gap telemetry): what a game script reads in a Studio session.
    if class == "Tween" && matches!(key, "Instance" | "TweenInfo" | "PlaybackState") {
        let get: mlua::Function = lua.globals().get("__rs_tween_get")?;
        let v: Value = get.call((inst_value(lua, r)?, key))?;
        return Ok(Some(v));
    }
    if class == "StatsItem" && key == "DisplayName" {
        let name = world(lua)?
            .d()
            .dom
            .get_by_ref(r)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        return stored_or(lua, r, key, |l| Ok(Value::String(l.create_string(&name)?)));
    }
    if class == "Player" {
        let name = world(lua)?
            .d()
            .dom
            .get_by_ref(r)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        let v = match key {
            // An offline Studio session: no account age, nobody followed,
            // en-us; the display name is the name unless one was set.
            "AccountAge" | "FollowUserId" | "DataComplexity" => Some(Value::Number(0.0)),
            "DisplayName" => {
                return stored_or(lua, r, key, |l| Ok(Value::String(l.create_string(&name)?)))
            }
            "MembershipType" => {
                return stored_or(lua, r, key, |l| enum_item(l, "MembershipType", "None"))
            }
            "LocaleId" => Some(Value::String(lua.create_string("en-us")?)),
            "PartyId" => Some(Value::String(lua.create_string("")?)),
            "CanLoadCharacterAppearance" => {
                return stored_or(lua, r, key, |_| Ok(Value::Boolean(true)))
            }
            "HasVerifiedBadge" | "GameplayPaused" | "DataReady" | "HasRobloxSubscription" => {
                return stored_or(lua, r, key, |_| Ok(Value::Boolean(false)))
            }
            "userId" => return index_alias(lua, r, "UserId"),
            "User" => {
                let (game_id, uid, is_server) = {
                    let w = world(lua)?;
                    let d = w.d();
                    let gid = d
                        .dom
                        .get_by_ref(d.dom.root_ref())
                        .and_then(|i| i.properties.get(&"GameId".into()))
                        .and_then(|v| match v {
                            Variant::Int64(n) => Some(*n),
                            Variant::Int32(n) => Some(*n as i64),
                            _ => None,
                        })
                        .unwrap_or(0);
                    let uid = match d.prop(r, "UserId") {
                        Some(Variant::Int64(n)) => n,
                        Some(Variant::Int32(n)) => n as i64,
                        _ => 0,
                    };
                    (gid, uid, w.side == Side::Server)
                };
                return crate::runtime::domains::web_social::user::player_user(lua, game_id, uid, is_server)
                    .map(Some);
            }
            _ => None,
        };
        if v.is_some() {
            return Ok(v);
        }
    }
    if class == "Players" {
        match key {
            "NumPlayers" | "numPlayers" => {
                let n = {
                    let w = world(lua)?;
                    let d = w.d();
                    d.dom
                        .get_by_ref(r)
                        .map(|i| {
                            i.children()
                                .iter()
                                .filter(|c| d.class_of(**c).is_some_and(|k| k == "Player"))
                                .count()
                        })
                        .unwrap_or(0)
                };
                return Ok(Some(Value::Number(n as f64)));
            }
            "localPlayer" => return index_alias(lua, r, "LocalPlayer"),
            _ => {}
        }
    }
    if class == "DataModel" {
        let v = match key {
            // A Studio test session: no job id, no private server.
            "JobId" | "PrivateServerId" | "VIPServerId" => {
                Some(Value::String(lua.create_string("")?))
            }
            "PrivateServerOwnerId" | "VIPServerOwnerId" => Some(Value::Number(0.0)),
            "CreatorType" => {
                return stored_or(lua, r, key, |l| enum_item(l, "CreatorType", "User"))
            }
            "Genre" => return stored_or(lua, r, key, |l| enum_item(l, "Genre", "All")),
            "MatchmakingType" => Some(enum_item(lua, "MatchmakingType", "Default")?),
            _ => None,
        };
        if v.is_some() {
            return Ok(v);
        }
    }
    if class == "Humanoid" && matches!(key, "Sit" | "PlatformStand") {
        return stored_or(lua, r, key, |_| Ok(Value::Boolean(false)));
    }
    if class == "Humanoid" && matches!(key, "WalkToPoint" | "TargetPoint") {
        return stored_or(lua, r, key, |l| {
            Ok(LVector3(Vec3::ZERO).into_value())
        });
    }
    if class == "Humanoid" && key == "WalkToPart" {
        return stored_or(lua, r, key, |_| Ok(Value::Nil));
    }
    if class == "Model" && key == "WorldPivot" {
        let xf = {
            let w = world(lua)?;
            match w.d().dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr("WorldPivotData"))) {
                Some(Variant::OptionalCFrame(Some(cf))) => Xform::from_cframe(cf),
                _ => model_pivot(&w, r),
            }
        };
        return Ok(Some(cframe_value(lua, xf)?));
    }
    if doc::is_a(class, "Attachment") && matches!(key, "Rotation" | "WorldRotation") {
        // Rotation / WorldRotation use XYZ Euler order (unlike Orientation's YXZ)
        // and apply to Attachment subclasses including Bone.
        let w = world(lua)?;
        let d = w.d();
        let xf = if key == "WorldRotation" {
            rustudio_core::attachment::world(d, r, false)
                .unwrap_or_else(|| rustudio_core::attachment::local(d, r, false))
        } else {
            rustudio_core::attachment::local(d, r, false)
        };
        return Ok(Some(vec3_value(lua, xf.rotation_deg())?));
    }
    if doc::is_a(class, "BasePart")
        && matches!(
            key,
            "ExtentsCFrame" | "ExtentsSize" | "CenterOfMass" | "AssemblyCenterOfMass"
        )
    {
        // One part: its own box; its centre of mass is its centre.
        let xf = part_xform(lua, r)?;
        return Ok(Some(match key {
            "ExtentsSize" => vec3_value(lua, part_size(lua, r)?)?,
            "CenterOfMass" | "AssemblyCenterOfMass" => vec3_value(lua, xf.pos)?,
            _ => cframe_value(lua, xf)?,
        }));
    }
    if class == "Sound" {
        let w = world(lua)?;
        let edit = w.mode == RunMode::Edit;
        let is_playing = if edit {
            matches!(w.d().prop(r, "Playing"), Some(Variant::Bool(true)))
        } else {
            w.input.sound_playing.contains(&r)
        };
        return Ok(match key {
            "TimePosition" => Some(Value::Number(if edit { sound_set_time(&w, r) } else { sound_time(&w, r) })),
            "TimeLength" => {
                drop(w);
                Some(Value::Number(super::domains::media::sound_length(lua, r)?.unwrap_or(0.0)))
            }
            "IsPlaying" => Some(Value::Boolean(is_playing)),
            // Studio reports IsPaused whenever IsPlaying is false, even before
            // the sound first plays or after it ends.
            "IsPaused" => Some(Value::Boolean(!is_playing)),
            "IsLoaded" => {
                drop(w);
                Some(Value::Boolean(super::domains::media::sound_length(lua, r)?.is_some()))
            }
            _ => None,
        });
    }
    Ok(None)
}

/// A property under its canonical name, through the normal index.
fn index_alias(lua: &Lua, r: Ref, key: &str) -> mlua::Result<Option<Value>> {
    let v = match inst_value(lua, r)? {
        Value::UserData(u) => u.get::<Value>(key)?,
        _ => Value::Nil,
    };
    Ok(Some(v))
}

/// Writes newindex acts on and then still stores (returns false for).
pub fn write_acts(class: &str, key: &str) -> bool {
    matches!(
        (class, key),
        ("Humanoid", "Jump")
            | ("Humanoid", "WalkToPoint")
            | ("Humanoid", "PlatformStand")
            | ("Humanoid", "Torso" | "LeftLeg" | "RightLeg")
            | ("Model", "WorldPivot")
    )
}

/// Lighting.ClockTime and TimeOfDay are one value in Roblox (whole seconds
/// in [0, 24], mech::clock_time): writing either sets both.
pub(crate) fn set_clock(lua: &Lua, r: Ref, hours: f32) -> mlua::Result<()> {
    let t = mech::clock_time(hours);
    store_prop(lua, r, "ClockTime", Variant::Float32(t))?;
    store_prop(lua, r, "TimeOfDay", Variant::String(mech::format_time_of_day(t)))
}

/// Lighting's hours now: ClockTime, else the saved TimeOfDay, else 14.
pub(crate) fn clock_hours(lua: &Lua, r: Ref) -> mlua::Result<f32> {
    let w = world(lua)?;
    let d = w.d();
    Ok(rustudio_render::lighting::clock_hours(d.prop(r, "ClockTime"), d.prop(r, "TimeOfDay")))
}

/// Write-side hooks: returns true when handled here.
pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    // Model.WorldPivot (Roblox): with a PrimaryPart, its PivotOffset becomes
    // PrimaryPart.CFrame⁻¹ · pivot; without one, the model keeps the pivot
    // itself (WorldPivotData). Nothing moves. (model_pivot reads both.)
    if key == "WorldPivot" && doc::is_a(class, "Model") {
        let pivot = opt_ud::<LCFrame>(value)
            .ok_or_else(|| rt_err("Unable to assign property WorldPivot. CFrame expected"))?
            .0;
        store_prop(
            lua,
            r,
            "WorldPivotData",
            Variant::OptionalCFrame(Some(pivot.to_cframe())),
        )?;
        // Studio's setter then signals WorldPivot itself changed.
        let mut w = world(lua)?;
        w.fire(r, "Changed", vec![Value::String(lua.create_string("WorldPivot")?)]);
        w.fire(r, "Changed:WorldPivot", vec![]);
        return Ok(true);
    }
    if key == "CollisionGroup" && doc::is_a(class, "BasePart") {
        let s = match value {
            Value::String(s) => s.to_str()?.to_string(),
            _ => return Err(rt_err("Unable to assign property CollisionGroup. string expected")),
        };
        let old_id = crate::runtime::domains::world::groups::part_collision_group_id(lua, r)?;
        store_prop(lua, r, "CollisionGroup", Variant::String(s))?;
        let new_id = crate::runtime::domains::world::groups::part_collision_group_id(lua, r)?;
        let mut w = world(lua)?;
        w.fire(r, "Changed", vec![Value::String(lua.create_string("CollisionGroup")?)]);
        w.fire(r, "Changed:CollisionGroup", vec![]);
        if old_id != new_id {
            w.fire(r, "Changed", vec![Value::String(lua.create_string("CollisionGroupId")?)]);
            w.fire(r, "Changed:CollisionGroupId", vec![]);
        }
        return Ok(true);
    }
    match (class, key) {
        ("Lighting", "ClockTime") => {
            let h = num(value).ok_or_else(|| rt_err("ClockTime: number expected"))?;
            set_clock(lua, r, h as f32)?;
            Ok(true)
        }
        ("Lighting", "TimeOfDay") => {
            let h = match value {
                Value::String(s) => mech::parse_time_of_day(&s.to_str()?),
                _ => None,
            }
            .ok_or_else(|| rt_err("TimeOfDay: \"HH:MM:SS\" expected"))?;
            set_clock(lua, r, h)?;
            Ok(true)
        }
        ("Sound", "Playing") => {
            // Idempotent, unlike Play(): setting the value it already has
            // does nothing; false pauses (TimePosition is kept), true starts
            // from the current TimePosition without firing Played/Resumed.
            let on = matches!(value, Value::Boolean(true));
            let playing = {
                let w = world(lua)?;
                if w.mode == RunMode::Edit {
                    matches!(w.d().prop(r, "Playing"), Some(Variant::Bool(true)))
                } else {
                    w.input.sound_playing.contains(&r)
                }
            };
            if on == playing {
                return Ok(true);
            }
            let cmd = if on { SoundCmd::Resume } else { SoundCmd::Pause };
            sound_ev(lua, r, cmd, false)?;
            Ok(true)
        }
        ("Sound", "TimePosition") => {
            // Read back at once; while it plays the sound seeks there; the
            // next Play() starts there (stored). Changed fires when it moves.
            let parsed = match value {
                Value::Number(n) => Some(*n),
                Value::Integer(n) => Some(*n as f64),
                Value::String(s) => s.to_str().ok().and_then(|t| t.trim().parse::<f64>().ok()),
                _ => None,
            };
            let Some(t) = parsed else {
                return Err(rt_err(format!(
                    "Unable to assign property TimePosition. Number expected, got {}",
                    value.type_name()
                )));
            };
            let t = if t.is_finite() { t.max(0.0) } else { 0.0 };
            let mut w = world(lua)?;
            let old = if w.mode == RunMode::Edit { sound_set_time(&w, r) } else { sound_time(&w, r) };
            w.input.sound_pos.insert(r, t);
            if w.mode != RunMode::Edit && (w.input.sound_playing.contains(&r) || w.input.sound_paused.contains(&r)) {
                w.requests.sound_seeks.push((r, t));
            }
            if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                i.properties.insert(ustr("TimePosition"), Variant::Float64(t));
            }
            w.dm().mark_prop(r, ustr("TimePosition"));
            w.record(RepOp::Prop(r, "TimePosition".into()));
            if old != t {
                let name = Value::String(lua.create_string("TimePosition")?);
                w.fire(r, "Changed", vec![name]);
                w.fire(r, "Changed:TimePosition", vec![]);
            }
            Ok(true)
        }
        ("Humanoid", "PlatformStand") => {
            // Humanoid.PlatformStanding(active) when it changes (Roblox).
            let on = matches!(value, Value::Boolean(true));
            let was = matches!(world(lua)?.d().prop(r, "PlatformStand"), Some(Variant::Bool(true)));
            if on != was {
                world(lua)?.fire(r, "PlatformStanding", vec![Value::Boolean(on)]);
            }
            Ok(false)
        }
        ("Humanoid", "Jump") if matches!(value, Value::Boolean(true)) => {
            world(lua)?.requests.jumps.push(r);
            Ok(false)
        }
        ("AnimationTrack", "Looped" | "Priority" | "TimePosition") => {
            let set: mlua::Function = lua.globals().get("__rs_track_set")?;
            set.call::<bool>((inst_value(lua, r)?, key, value.clone()))
        }
        ("VehicleSeat", "ThrottleFloat" | "SteerFloat") => {
            let Some(raw) = num(value) else {
                return Err(rt_err(format!(
                    "Unable to assign property {key}. Number expected, got {}",
                    value.type_name()
                )));
            };
            let f = if raw.is_finite() { (raw as f32).clamp(-1.0, 1.0) } else { 0.0 };
            let int_key = if key == "ThrottleFloat" { "Throttle" } else { "Steer" };
            let i_val = if f.abs() >= 0.5 { f.signum() as i32 } else { 0 };
            let (old_f, old_i) = {
                let w = world(lua)?;
                let d = w.d();
                let of = match d.prop(r, key) {
                    Some(Variant::Float32(v)) => v,
                    Some(Variant::Int32(n)) => n as f32,
                    _ => 0.0,
                };
                let oi = match d.prop(r, int_key) {
                    Some(Variant::Int32(n)) => n,
                    Some(Variant::Float32(v)) => v as i32,
                    _ => 0,
                };
                (of, oi)
            };
            store_prop(lua, r, key, Variant::Float32(f))?;
            if old_i != i_val {
                store_prop(lua, r, int_key, Variant::Int32(i_val))?;
            }
            let mut w = world(lua)?;
            if (old_f - f).abs() > 1e-6 {
                let s = Value::String(lua.create_string(key)?);
                w.fire(r, "Changed", vec![s]);
                w.fire(r, &format!("Changed:{key}"), vec![]);
            }
            if old_i != i_val {
                let s = Value::String(lua.create_string(int_key)?);
                w.fire(r, "Changed", vec![s]);
                w.fire(r, &format!("Changed:{int_key}"), vec![]);
            }
            Ok(true)
        }
        ("VehicleSeat", "Throttle" | "Steer") => {
            let Some(raw) = num(value) else {
                return Err(rt_err(format!(
                    "Unable to assign property {key}. Number expected, got {}",
                    value.type_name()
                )));
            };
            let i_val = if raw.is_finite() {
                (raw.trunc() as i32).clamp(-1, 1)
            } else {
                0
            };
            let float_key = if key == "Throttle" { "ThrottleFloat" } else { "SteerFloat" };
            let f_val = i_val as f32;
            let (old_i, old_f) = {
                let w = world(lua)?;
                let d = w.d();
                let oi = match d.prop(r, key) {
                    Some(Variant::Int32(n)) => n,
                    Some(Variant::Float32(v)) => v as i32,
                    _ => 0,
                };
                let of = match d.prop(r, float_key) {
                    Some(Variant::Float32(v)) => v,
                    Some(Variant::Int32(n)) => n as f32,
                    _ => 0.0,
                };
                (oi, of)
            };
            store_prop(lua, r, key, Variant::Int32(i_val))?;
            if (old_f - f_val).abs() > 1e-6 {
                store_prop(lua, r, float_key, Variant::Float32(f_val))?;
            }
            let mut w = world(lua)?;
            if old_i != i_val {
                let s = Value::String(lua.create_string(key)?);
                w.fire(r, "Changed", vec![s]);
                w.fire(r, &format!("Changed:{key}"), vec![]);
            }
            if (old_f - f_val).abs() > 1e-6 {
                let s = Value::String(lua.create_string(float_key)?);
                w.fire(r, "Changed", vec![s]);
                w.fire(r, &format!("Changed:{float_key}"), vec![]);
            }
            Ok(true)
        }
        ("Humanoid", "Torso" | "LeftLeg" | "RightLeg") => {
            // Deprecated limb properties: Roblox validates BasePart or nil, then ignores the write (no store, no Changed).
            match value {
                Value::Nil => Ok(true),
                v => match opt_inst(v) {
                    Some(x) => {
                        let cls = world(lua)?.d().class_of(x).map(|c| c.to_string()).unwrap_or_default();
                        if doc::is_a(&cls, "BasePart") {
                            Ok(true)
                        } else {
                            Err(rt_err(format!("Expected BasePart got {cls} for Humanoid.{key}.")))
                        }
                    }
                    None => Err(rt_err(format!(
                        "Unable to assign property {key}. BasePart expected, got {}",
                        value.type_name()
                    ))),
                },
            }
        }
        ("Humanoid", "WalkToPoint") => {
            if let Some(p) = opt_ud::<LVector3>(value) {
                world(lua)?.requests.move_to.push((r, p.0));
            }
            Ok(false)
        }
        // GUI property clamps (matching Roblox studio style_clamps parity).
        ("ImageLabel" | "ImageButton" | "ViewportFrame", "ImageTransparency")
        | ("ScrollingFrame", "ScrollBarImageTransparency")
        | ("CanvasGroup", "GroupTransparency")
        | ("UIShadow" | "UIBlur", "Transparency") => {
            if let Some(v) = num(value) {
                let clamped = (v as f32).clamp(0.0, 1.0);
                store_prop(lua, r, key, Variant::Float32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("TextLabel" | "TextButton" | "TextBox", "LineHeight") => {
            if let Some(v) = num(value) {
                let clamped = (v as f32).clamp(0.0, 3.0);
                store_prop(lua, r, key, Variant::Float32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("TextLabel" | "TextButton" | "TextBox", "MaxVisibleGraphemes") => {
            if let Some(v) = num(value) {
                let clamped = if !v.is_finite() || v < -1.0 || v > i32::MAX as f64 {
                    -1
                } else {
                    (v.trunc() as i32).max(-1)
                };
                store_prop(lua, r, key, Variant::Int32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("TextLabel" | "TextButton" | "TextBox", "TextSize") => {
            if let Some(v) = num(value) {
                let clamped = if !v.is_finite() {
                    if v.is_sign_positive() { 100.0 } else { 1.0 }
                } else {
                    (v.trunc() as i32).clamp(1, 100) as f32
                };
                store_prop(lua, r, key, Variant::Float32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("ScrollingFrame", "ScrollBarThickness") => {
            if let Some(v) = num(value) {
                let clamped = if !v.is_finite() {
                    if v.is_sign_positive() { i32::MAX } else { 0 }
                } else {
                    (v.trunc() as i32).max(0)
                };
                store_prop(lua, r, key, Variant::Int32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("UITextSizeConstraint", "MinTextSize" | "MaxTextSize") => {
            if let Some(v) = num(value) {
                let clamped = if !v.is_finite() {
                    if v.is_sign_positive() { 100 } else { 1 }
                } else {
                    (v.trunc() as i32).clamp(1, 100)
                };
                store_prop(lua, r, key, Variant::Int32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("UIScale", "Scale") => {
            if let Some(v) = num(value) {
                let clamped = (v as f32).clamp(1e-7_f32, 1000.0_f32);
                store_prop(lua, r, key, Variant::Float32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        ("UIAspectRatioConstraint", "AspectRatio") => {
            if let Some(v) = num(value) {
                if !v.is_finite() || v <= 0.0 {
                    return Err(rt_err(
                        "UIAspectRatioConstraint.AspectRatio set to a non-positive value. Value must be a positive.",
                    ));
                }
            }
            Ok(false)
        }
        (_, "AnchorPoint") if doc::is_a(class, "GuiObject") => {
            if let Some(v) = opt_ud::<LVector2>(value) {
                let x = v.0.x.clamp(0.0, 1.0);
                let y = v.0.y.clamp(0.0, 1.0);
                store_prop(lua, r, key, Variant::Vector2(rbx_dom_weak::types::Vector2::new(x, y)))?;
                return Ok(true);
            }
            Ok(false)
        }
        (_, "BorderSizePixel") if doc::is_a(class, "GuiObject") => {
            if let Some(v) = num(value) {
                let clamped = if !v.is_finite() {
                    if v.is_sign_positive() { 100 } else { 0 }
                } else {
                    (v.trunc() as i32).clamp(0, 100)
                };
                store_prop(lua, r, key, Variant::Int32(clamped))?;
                return Ok(true);
            }
            Ok(false)
        }
        (_, "ZIndex") if doc::is_a(class, "GuiObject") => {
            if let Some(v) = num(value) {
                let z = if !v.is_finite() { 0 } else { v.trunc() as i32 };
                store_prop(lua, r, key, Variant::Int32(z))?;
                return Ok(true);
            }
            Ok(false)
        }
        (_, "Localize") if doc::is_a(class, "GuiBase2d") => {
            let b = match value {
                Value::Boolean(b) => *b,
                Value::Nil => false,
                _ => true,
            };
            store_prop(lua, r, "AutoLocalize", Variant::Bool(b))?;
            return Ok(true);
        }
        // Non-finite CFrame sanitization on BasePart.CFrame and JointInstance.C0/C1
        // (matching Roblox Studio cframe_stores / cframe_wire parity).
        (_, "CFrame") if doc::is_a(class, "BasePart") => {
            if let Some(cf) = opt_ud::<LCFrame>(value) {
                let xf = &cf.0;
                let finite = xf.pos.is_finite()
                    && xf.rot.x_axis.is_finite()
                    && xf.rot.y_axis.is_finite()
                    && xf.rot.z_axis.is_finite();
                if !finite {
                    let safe = Xform { pos: Vec3::new(0.0, -1_000_000.0, 0.0), rot: glam::Mat3::IDENTITY };
                    store_prop(lua, r, "CFrame", Variant::CFrame(safe.to_cframe()))?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        (_, "C0" | "C1") if doc::is_a(class, "JointInstance") => {
            if let Some(cf) = opt_ud::<LCFrame>(value) {
                let xf = &cf.0;
                let finite = xf.pos.is_finite()
                    && xf.rot.x_axis.is_finite()
                    && xf.rot.y_axis.is_finite()
                    && xf.rot.z_axis.is_finite();
                if !finite {
                    let safe = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
                    store_prop(lua, r, key, Variant::CFrame(safe.to_cframe()))?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// StarterGui:GetCore for a name no CoreScript registered (services.luau
/// LM.GetCore asks the registry first): the top bar's state, the chat's
/// settings, else nil.
/// Per-Lua-state StarterGui SetCore / GetCore state (adapted from
/// roblox-engine-emulator services/core_settings.rs).
#[derive(Default)]
struct CoreGuiState {
    doc_id: u64,
    chat_active: Option<Value>,
    chat_sent: std::collections::VecDeque<Value>,
    /// PointsNotificationsActive, BadgesNotificationsActive, ResetButtonCallback,
    /// DevConsoleVisible, AvatarContextMenuEnabled
    switches: [Option<bool>; 5],
    events: std::collections::HashMap<String, Ref>,
}

const CORE_SWITCHES: [(&str, bool); 5] = [
    ("PointsNotificationsActive", true),
    ("BadgesNotificationsActive", true),
    ("ResetButtonCallback", true),
    ("DevConsoleVisible", false),
    ("AvatarContextMenuEnabled", false),
];

const SET_CORE_NAMES: &[&str] = &[
    "ChatActive", "PointsNotificationsActive", "BadgesNotificationsActive", "ResetButtonCallback",
    "ChatMakeSystemMessage", "SendNotification", "TopbarEnabled", "DevConsoleVisible",
    "PromptSendFriendRequest", "PromptUnfriend", "PromptBlockPlayer", "PromptUnblockPlayer",
    "AvatarContextMenuEnabled", "AvatarContextMenuTarget", "AddAvatarContextMenuOption",
    "RemoveAvatarContextMenuOption", "AvatarContextMenuTheme", "CoreGuiChatConnections",
    "ChatWindowSize", "ChatWindowPosition", "ChatBarDisabled", "VREnableControllerModels",
    "VRLaserPointerMode",
];

const GET_CORE_NAMES: &[&str] = &[
    "PointsNotificationsActive", "BadgesNotificationsActive", "AvatarContextMenuEnabled",
    "ChatActive", "ChatWindowSize", "ChatWindowPosition", "ChatBarDisabled",
    "GetBlockedUserIds", "PlayerBlockedEvent", "PlayerUnblockedEvent", "PlayerMutedEvent",
    "PlayerUnmutedEvent", "PlayerFriendedEvent", "PlayerUnfriendedEvent", "DevConsoleVisible",
    "TopbarEnabled", "ResetButtonCallback", "AvatarContextMenuTarget",
];

const AVATAR_THEME_KEYS: [(&str, &str); 30] = [
    ("BackgroundImage", "string"), ("BackgroundTransparency", "number"),
    ("BackgroundColor", "Color3"), ("BackgroundImageScaleType", "EnumItem"),
    ("BackgroundImageSliceCenter", "Rect"), ("NameTagColor", "Color3"),
    ("NameUnderlineColor", "Color3"), ("ButtonFrameColor", "Color3"),
    ("ButtonFrameTransparency", "number"), ("ButtonColor", "Color3"),
    ("ButtonTransparency", "number"), ("ButtonHoverColor", "Color3"),
    ("ButtonHoverTransparency", "number"), ("ButtonUnderlineColor", "Color3"),
    ("ButtonImage", "string"), ("ButtonImageScaleType", "EnumItem"),
    ("ButtonImageSliceCenter", "Rect"), ("Font", "EnumItem"),
    ("TextColor", "Color3"), ("TextScale", "number"),
    ("ScrollLeftImage", "string"), ("ScrollRightImage", "string"),
    ("SelectedCharacterIndicator", "Instance"), ("Size", "UDim2"),
    ("MinSize", "Vector2"), ("MaxSize", "Vector2"),
    ("AspectRatio", "number"), ("AnchorPoint", "Vector2"),
    ("OnScreenPosition", "UDim2"), ("OffScreenPosition", "UDim2"),
];

fn with_core_gui<R>(lua: &Lua, f: impl FnOnce(&mut CoreGuiState) -> R) -> mlua::Result<R> {
    let doc_id = world(lua)?.d().id;
    if lua.app_data_ref::<CoreGuiState>().is_none() {
        lua.set_app_data(CoreGuiState { doc_id, ..Default::default() });
    }
    let mut st = lua.app_data_mut::<CoreGuiState>().expect("CoreGuiState");
    if st.doc_id != doc_id {
        *st = CoreGuiState { doc_id, ..Default::default() };
    }
    Ok(f(&mut st))
}

/// Formats a number with up to 20 significant digits as Roblox string parameter
/// casts write it (adapted from roblox-engine-emulator lua/convert.rs).
pub(crate) fn cast_number_text(number: f64) -> String {
    if number.is_nan() {
        return "NAN".into();
    }
    if number.is_infinite() {
        return if number > 0.0 { "INF" } else { "-INF" }.into();
    }
    let scientific = format!("{number:.19e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trimmed = |digits: &str| {
        if digits.contains('.') {
            digits.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            digits.to_string()
        }
    };
    if (-4..20).contains(&exponent) {
        trimmed(&format!("{number:.*}", (19 - exponent) as usize))
    } else {
        format!("{}e{}{:02}", trimmed(mantissa), if exponent < 0 { '-' } else { '+' }, exponent.abs())
    }
}
/// Formats a Vector3 with 9 significant digits per component as Roblox string
/// parameter casts write it (adapted from roblox-engine-emulator lua/convert.rs).
fn cast_f32_g9(x: f32) -> String {
    let n = x as f64;
    if n.is_nan() {
        return "NAN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "INF" } else { "-INF" }.into();
    }
    if n == 0.0 {
        return if n.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let scientific = format!("{n:.8e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trimmed = |digits: &str| {
        if digits.contains('.') {
            digits.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            digits.to_string()
        }
    };
    if (-4..9).contains(&exponent) {
        trimmed(&format!("{n:.*}", (8 - exponent) as usize))
    } else {
        format!("{}e{}{:02}", trimmed(mantissa), if exponent < 0 { '-' } else { '+' }, exponent.abs())
    }
}

/// Casts a Lua value to exact bytes for a Roblox string parameter, optionally
/// emitting the standard warning for non-string/non-number values (adapted from
/// roblox-engine-emulator lua/convert.rs).
pub(crate) fn cast_bytes_param(lua: &Lua, value: &Value, arg_idx: usize, warn_non_str: bool) -> mlua::Result<Vec<u8>> {
    if matches!(value, Value::Nil) {
        return Err(rt_err(format!("Argument {arg_idx} missing or nil")));
    }
    if let Value::String(s) = value {
        return Ok(s.as_bytes().to_vec());
    }
    if let Value::Number(n) = value {
        return Ok(cast_number_text(*n).into_bytes());
    }
    if let Value::Integer(n) = value {
        return Ok(cast_number_text(*n as f64).into_bytes());
    }
    let tf = crate::cmeta::type_name(value);
    if warn_non_str {
        let mut msg = format!("argument #{arg_idx} expects a string, but {tf} was passed");
        let mut frames = Vec::new();
        for level in 1usize..64 {
            let info = lua.inspect_stack(level, |d| {
                let line = d.current_line().unwrap_or(0);
                let src = d.source().source.map(|s| s.to_string()).unwrap_or_default();
                (src, line)
            });
            let Some((src, line)) = info else { break };
            if line > 0 && !src.is_empty() && src != "[C]" {
                let clean = src.strip_prefix('@').or_else(|| src.strip_prefix('=')).unwrap_or(&src);
                frames.push(format!("    Script '{clean}', Line {line}"));
            }
        }
        if !frames.is_empty() {
            msg.push_str("\nStack Begin\n");
            msg.push_str(&frames.join("\n"));
            msg.push_str("\nStack End");
        }
        world(lua)?.output.push((rustudio_core::log::Level::Warn, msg));
    }
    Ok(match value {
        Value::Boolean(b) => b.to_string().into_bytes(),
        Value::Table(_) => b"{}".to_vec(),
        Value::Function(_) => b"function".to_vec(),
        Value::Thread(_) => b"nil".to_vec(),
        Value::Buffer(b) => format!("buffer {{ Size = {} }}", b.len()).into_bytes(),
        Value::Vector(v) => format!("{}, {}, {}", cast_f32_g9(v.x()), cast_f32_g9(v.y()), cast_f32_g9(v.z())).into_bytes(),
        other => match tf.as_str() {
            "Instance" => b"Instance".to_vec(),
            "Enum" | "Enums" | "userdata" => b"nil".to_vec(),
            "RBXScriptSignal" => b"EventInstance".to_vec(),
            "EnumItem" => opt_ud::<crate::ltypes::LEnumItem>(other)
                .map(|e| e.name.as_bytes().to_vec())
                .unwrap_or_default(),
            _ => lua
                .globals()
                .get::<Function>("tostring")?
                .call::<mlua::String>(other.clone())
                .map(|s| s.as_bytes().to_vec())
                .unwrap_or_default(),
        },
    })
}

/// Casts a Lua value to a Roblox string parameter, optionally emitting the
/// standard warning for non-string/non-number values (adapted from
/// roblox-engine-emulator lua/convert.rs).
pub(crate) fn cast_string_param(lua: &Lua, value: &Value, arg_idx: usize, warn_non_str: bool) -> mlua::Result<String> {
    let bytes = cast_bytes_param(lua, value, arg_idx, warn_non_str)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Casts a Lua value to a Roblox int64 method argument (adapted from
/// roblox-engine-emulator lua/convert.rs int64_argument).
pub(crate) fn cast_int64_arg(value: &Value, arg_idx: usize) -> mlua::Result<i64> {
    let number = match value {
        Value::Nil => return Err(rt_err(format!("Argument {arg_idx} missing or nil"))),
        Value::Boolean(b) => return Ok(*b as i64),
        Value::Integer(n) => *n as f64,
        Value::Number(n) => *n,
        Value::String(s) => {
            let bytes = s.as_bytes();
            let is_space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r');
            let start = bytes.iter().position(|b| !is_space(b)).unwrap_or(bytes.len());
            let end = bytes.iter().rposition(|b| !is_space(b)).map_or(start, |i| i + 1);
            let trimmed = &bytes[start..end];
            let digits = trimmed.strip_prefix(b"-").unwrap_or(trimmed);
            let whole = !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
            return std::str::from_utf8(trimmed)
                .ok()
                .filter(|_| whole)
                .and_then(|t| t.parse::<i64>().ok())
                .ok_or_else(|| rt_err("Unable to cast string to int64"));
        }
        other => {
            return Err(rt_err(format!("Unable to cast {} to int64", cast_type_name(other))));
        }
    };
    if !number.is_finite() {
        return Ok(0);
    }
    let rounded = number.round();
    let least = i64::MIN as f64;
    Ok(if (least..-least).contains(&rounded) { rounded as i64 } else { i64::MIN })
}

fn set_core_refuse(lua: &Lua, text: &str) -> mlua::Result<()> {
    world(lua)?.output.push((
        rustudio_core::log::Level::Error,
        format!("SetCore: Unexpected error while invoking callback: {text}"),
    ));
    Ok(())
}

fn is_inst_class(lua: &Lua, v: &Value, class: &str) -> bool {
    opt_inst(v).is_some_and(|r| {
        world(lua)
            .ok()
            .and_then(|w| w.d().class_of(r))
            .is_some_and(|c| doc::is_a(c.as_str(), class))
    })
}

fn set_core_prompt(lua: &Lua, name: &str, val: &Value, themselves: &str) -> mlua::Result<()> {
    if !is_inst_class(lua, val, "Player") {
        set_core_refuse(lua, &format!("Invalid argument to {name}"))?;
    } else {
        let is_local = opt_inst(val).is_some_and(|p| {
            world(lua).ok().is_some_and(|w| {
                let d = w.d();
                d.find_child(d.dom.root_ref(), "Players")
                    .and_then(|ps| match d.prop(ps, "LocalPlayer") {
                        Some(Variant::Ref(lp)) => Some(lp),
                        _ => None,
                    })
                    == Some(p)
            })
        });
        if is_local {
            set_core_refuse(lua, &format!("{name}: {themselves}"))?;
        }
    }
    Ok(())
}

/// StarterGui:GetCore for a name no CoreScript registered (services.luau
/// LM.GetCore asks the registry first).
pub fn get_core_native(lua: &Lua, key: &Value) -> mlua::Result<Value> {
    let ks = cast_string_param(lua, key, 1, false)?;
    let server = world(lua)?.side == Side::Server;
    if !server && !GET_CORE_NAMES.contains(&ks.as_str()) {
        return Err(rt_err(format!("GetCore: {ks} has not been registered by the CoreScripts")));
    }
    if ks == "TopbarEnabled" {
        return Ok(Value::Boolean(!world(lua)?.topbar_off));
    }
    if !server {
        if let Some(idx) = CORE_SWITCHES.iter().position(|(n, _)| *n == ks) {
            let on = with_core_gui(lua, |st| st.switches[idx].unwrap_or(CORE_SWITCHES[idx].1))?;
            return Ok(Value::Boolean(on));
        }
        if ks == "ChatActive" {
            // The fallback chat UI's window, open or not, when that UI runs:
            // its topbar button and a touch start close it without SetCore.
            let live = lua
                .globals()
                .get::<Function>("__rs_pc_get_core")
                .ok()
                .and_then(|f| f.call::<Option<bool>>("ChatActive").ok().flatten());
            let stored = with_core_gui(lua, |st| st.chat_active.clone())?;
            if let Some(sent) = stored {
                let v = super::table_copy::materialize_value(lua, &sent)?;
                let on = !matches!(v, Value::Nil | Value::Boolean(false));
                if live.is_none_or(|l| l == on) {
                    return Ok(v);
                }
            }
            return Ok(Value::Boolean(live.unwrap_or(true)));
        }
        if ks.starts_with("Player") && ks.ends_with("Event") {
            let existing = with_core_gui(lua, |st| st.events.get(&ks).copied())?;
            let r = match existing {
                Some(r) if world(lua)?.d().exists(r) => r,
                _ => {
                    let r = create_any(lua, "BindableEvent")?;
                    world(lua)?.dm().rename(r, "Event");
                    with_core_gui(lua, |st| {
                        st.events.insert(ks.clone(), r);
                    })?;
                    r
                }
            };
            return inst_value(lua, r);
        }
        if ks == "GetBlockedUserIds" {
            return Ok(Value::Table(lua.create_table()?));
        }
    }
    if ks.starts_with("Chat") {
        if let Ok(f) = lua.globals().get::<Function>("__rs_pc_get_core") {
            if let Ok(v) = f.call::<Value>(ks) {
                return Ok(v);
            }
        }
    }
    Ok(Value::Nil)
}

/// Engine methods from METHODS; None when `name` isn't one of them.
pub fn call(
    lua: &Lua,
    name: &str,
    this: Ref,
    args: &MultiValue,
) -> Option<mlua::Result<MultiValue>> {
    let mask = match super::inst_class(lua, this) {
        Ok((class, _)) => super::domains::call_claims(class.as_str(), name, false, None),
        Err(_) => u16::MAX,
    };
    Some(call_inner(lua, name, this, args, mask))
}

/// `call` asking only the domains in `domains` (the method's route,
/// runtime_routes.rs).
pub fn call_routed(lua: &Lua, name: &str, this: Ref, args: &MultiValue, domains: u16) -> mlua::Result<MultiValue> {
    call_inner(lua, name, this, args, domains)
}

fn call_inner(lua: &Lua, name: &str, this: Ref, args: &MultiValue, domains: u16) -> mlua::Result<MultiValue> {
    // EditableMesh / EditableImage and AssetService's Editable* calls (editable.rs).
    if let Some(r) = super::editable::call(lua, name, this, args) {
        return r;
    }
    if let Some(r) = super::domains::call_masked(lua, name, this, args, domains) {
        return r;
    }
    match name {
        "BreakJoints" => {
            break_joints(lua, this)?;
            none()
        }
        "Shutdown" => {
            super::security::check_method_identity(lua, "DataModel", name)?;
            world(lua)?.shutdown_requested = true;
            none()
        }
        "MakeJoints" => {
            domains::world::part::make_surface_joints(lua, this)?;
            none()
        }
        "SetNetworkOwner"
        | "SetNetworkOwnershipAuto"
        | "ApplyAngularImpulse"
        | "ApplyDescription"
        | "ClearCharacterAppearance" => none(),
        "BindToClose" => {
            let Value::Function(f) = arg(args, 1) else {
                return Err(rt_err("Unable to cast value to function"));
            };
            let ident = super::security::current(lua);
            let mut w = world(lua)?;
            if w.side == Side::Client {
                return Err(rt_err("BindToClose can only be called on the server."));
            }
            if w.closing {
                return Err(rt_err("BindToClose failed because the model is already being closed."));
            }
            w.close_callbacks.push((f, ident));
            none()
        }
        "SetCore" => {
            // Adapted from roblox-engine-emulator (services/core_settings.rs):
            // Value is captured first (BindableEvent table copy rules), then name is cast.
            let sent = super::table_copy::capture_value(lua, &arg(args, 2), 2)?;
            let ks = cast_string_param(lua, &arg(args, 1), 1, true)?;
            if world(lua)?.side == Side::Server {
                world(lua)?.output.push((
                    rustudio_core::log::Level::Warn,
                    "StarterGui:SetCore must be called from a local script.".into(),
                ));
                return none();
            }
            if let Ok(f) = lua.globals().get::<Function>("__rs_core_set_core") {
                let val = super::table_copy::materialize_value(lua, &sent)?;
                if f.call::<bool>((ks.clone(), val))? {
                    return none();
                }
            }
            if !world(lua)?.core_scripts.scripts.is_empty() || !SET_CORE_NAMES.contains(&ks.as_str()) {
                return Err(rt_err(format!("SetCore: {ks} has not been registered by the CoreScripts")));
            }
            let val = super::table_copy::materialize_value(lua, &sent)?;
            match ks.as_str() {
                "TopbarEnabled" => match val {
                    Value::Boolean(on) => {
                        world(lua)?.topbar_off = !on;
                        if let Ok(f) = lua.globals().get::<Function>("__rs_pc_set_core") {
                            let _ = f.call::<()>((ks, Value::Boolean(on)));
                        }
                    }
                    _ => set_core_refuse(lua, "SetCore TopbarEnabled argument must be a boolean")?,
                },
                "ChatActive" => {
                    with_core_gui(lua, |st| st.chat_sent.push_back(sent))?;
                    let commit = lua.create_function(|lua, ()| {
                        let next = with_core_gui(lua, |st| {
                            if let Some(s) = st.chat_sent.pop_front() {
                                st.chat_active = Some(s.clone());
                                Some(s)
                            } else {
                                None
                            }
                        })?;
                        if let Some(s) = next {
                            if let Ok(f) = lua.globals().get::<Function>("__rs_pc_set_core") {
                                let v = super::table_copy::materialize_value(lua, &s)?;
                                let _ = f.call::<()>(("ChatActive", v));
                            }
                        }
                        Ok(())
                    })?;
                    let task: Table = lua.globals().get("task")?;
                    let defer: Function = task.get("defer")?;
                    defer.call::<()>(commit)?;
                }
                "AvatarContextMenuTarget" => {
                    if !matches!(val, Value::Nil) && !is_inst_class(lua, &val, "Player") {
                        set_core_refuse(lua, "AvatarContextMenuTarget argument must be a Player or nil")?;
                    }
                }
                "PromptSendFriendRequest" => {
                    set_core_prompt(lua, &ks, &val, "A user can not friend themselves!")?;
                }
                "PromptUnfriend" => {
                    set_core_prompt(lua, &ks, &val, "A user can not unfriend themselves!")?;
                }
                "PromptBlockPlayer" | "PromptUnblockPlayer" => {
                    set_core_prompt(lua, &ks, &val, "A user can not block themselves!")?;
                }
                "AddAvatarContextMenuOption" => match &val {
                    Value::Table(option) => {
                        let label: Value = option.raw_get(1)?;
                        let event: Value = option.raw_get(2)?;
                        if !matches!(label, Value::String(_)) {
                            set_core_refuse(lua, "AddAvatarContextMenuOption first argument must be a table or Enum.AvatarContextMenuOption")?;
                        } else if !is_inst_class(lua, &event, "BindableEvent") {
                            set_core_refuse(lua, "AddAvatarContextMenuOption second table entry must be a BindableEvent")?;
                        }
                    }
                    other => match opt_ud::<crate::ltypes::LEnumItem>(other) {
                        Some(e) if e.enum_type == "AvatarContextMenuOption" => {}
                        Some(_) => set_core_refuse(lua, "AddAvatarContextMenuOption given EnumItem is not valid")?,
                        None => set_core_refuse(lua, "AddAvatarContextMenuOption first argument must be a table or Enum.AvatarContextMenuOption")?,
                    },
                },
                "RemoveAvatarContextMenuOption" => match opt_ud::<crate::ltypes::LEnumItem>(&val) {
                    Some(e) if e.enum_type == "AvatarContextMenuOption" => {}
                    Some(_) => set_core_refuse(lua, "RemoveAvatarContextMenuOption given EnumItem is not valid")?,
                    None if matches!(val, Value::String(_)) => {}
                    None => set_core_refuse(lua, "RemoveAvatarContextMenuOption first argument must be a string or Enum.AvatarContextMenuOption")?,
                },
                "AvatarContextMenuTheme" => match &val {
                    Value::Table(theme) => {
                        for entry in theme.pairs::<Value, Value>() {
                            let (k, v) = entry?;
                            let key = k.to_string().unwrap_or_default();
                            let Some((_, expected)) = AVATAR_THEME_KEYS.iter().find(|(n, _)| *n == key) else {
                                set_core_refuse(lua, &format!("AvatarContextMenuTheme got invalid key: {key}"))?;
                                break;
                            };
                            let given = crate::cmeta::type_name(&v);
                            if given != *expected {
                                set_core_refuse(lua, &format!("AvatarContextMenuTheme wrong type for key {key}: {given}. Expected type {expected}"))?;
                                break;
                            }
                        }
                    }
                    _ => set_core_refuse(lua, "AvatarContextMenuTheme argument must be a table")?,
                },
                "CoreGuiChatConnections" => {
                    if let Value::Table(conns) = &val {
                        let is_tbl = |k: &str| -> mlua::Result<bool> {
                            Ok(matches!(conns.raw_get::<Value>(k)?, Value::Table(_)))
                        };
                        if !is_tbl("ChatWindow")? {
                            set_core_refuse(lua, "Table 'ChatWindow' must be provided!")?;
                        } else if is_tbl("SetCore")? != is_tbl("GetCore")? {
                            set_core_refuse(lua, "Both 'SetCore' and 'GetCore' must be tables if provided!")?;
                        }
                    }
                }
                "ChatMakeSystemMessage" | "ChatWindowPosition" | "ChatWindowSize" | "ChatBarDisabled" => {
                    if let Ok(f) = lua.globals().get::<Function>("__rs_pc_set_core") {
                        let _ = f.call::<()>((ks, val));
                    }
                }
                "SendNotification" | "VREnableControllerModels" | "VRLaserPointerMode" => {}
                other => {
                    if let Some(idx) = CORE_SWITCHES.iter().position(|(n, _)| *n == other) {
                        let on = match (other, &val) {
                            ("AvatarContextMenuEnabled", v) => Some(!matches!(v, Value::Nil | Value::Boolean(false))),
                            (_, Value::Boolean(b)) => Some(*b),
                            ("ResetButtonCallback", v) if is_inst_class(lua, v, "BindableEvent") => Some(true),
                            ("ResetButtonCallback", _) => {
                                world(lua)?.output.push((
                                    rustudio_core::log::Level::Warn,
                                    "ResetButtonCallback must be set to a BindableEvent or a boolean".into(),
                                ));
                                None
                            }
                            ("DevConsoleVisible", _) => {
                                set_core_refuse(lua, "DevConsoleVisible must be given a boolean value.")?;
                                None
                            }
                            _ => None,
                        };
                        if let Some(on) = on {
                            with_core_gui(lua, |st| st.switches[idx] = Some(on))?;
                        }
                    }
                }
            }
            none()
        }
        "GetModelCFrame" => {
            let (xf, _) = model_bounding_box(lua, this)?;
            one(cframe_value(lua, xf)?)
        }
        "GetModelSize" | "GetExtentsSize" => {
            let (_, size) = model_bounding_box(lua, this)?;
            one(vec3_value(lua, size)?)
        }
        "GetBoundingBox" => {
            let (xf, size) = model_bounding_box(lua, this)?;
            Ok(MultiValue::from_iter([
                cframe_value(lua, xf)?,
                vec3_value(lua, size)?,
            ]))
        }
        "TranslateBy" => {
            let v = vec3_arg(args, 1, "TranslateBy")?;
            let p = model_pivot(&*world(lua)?, this);
            pivot_to(
                lua,
                this,
                Xform {
                    pos: p.pos + v,
                    rot: p.rot,
                },
            )?;
            none()
        }
        "GetScale" => one(Value::Number(1.0)),
        "GetTouchingParts" => {
            let (root, this_collide, has_ti, xf, size, kind) = {
                let w = world(lua)?;
                let d = w.d();
                let root = query_root(d, this);
                let this_collide = !matches!(d.prop(this, "CanCollide"), Some(Variant::Bool(false)));
                let has_ti = d.dom.get_by_ref(this).is_some_and(|i| {
                    i.children().iter().any(|&c| d.class_of(c).as_deref() == Some("TouchTransmitter"))
                });
                let cls = d.class_of(this).unwrap_or_default();
                let sz = rustudio_render::scene::vec3_of(d.prop(this, "Size")).unwrap_or(Vec3::new(4.0, 1.0, 2.0));
                let cf = rustudio_render::scene::xform_of(d, this)
                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                let kind = rustudio_physics::query_shapes::kind_of(d, this, &cls);
                (root, this_collide, has_ti, cf, sz, kind)
            };
            let Some(root) = root else {
                return one(Value::Table(list(lua, Vec::new())?));
            };
            if !this_collide && !has_ti {
                return one(Value::Table(list(lua, Vec::new())?));
            }
            let probe_part = QPart {
                r: this,
                xf,
                size,
                box_offset: Vec3::ZERO,
                collide: true,
                query: true,
                touch: true,
                anchored: false,
                mesh: false,
                shape: kind,
                cvx: 0,
                initial: Vec3::ONE,
            };
            let (lo, hi) = part_aabb(&probe_part);
            let refs = overlap_in(
                lua,
                root,
                OverlapShape::Aabb(lo - Vec3::splat(0.01), hi + Vec3::splat(0.01)),
                &Filter::none(),
                usize::MAX,
                false,
            )?;
            let parts: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                let is_ws = d.workspace() == Some(root);
                let cache = lua.app_data_ref::<QueryCache>();
                refs.into_iter()
                    .filter(|&r| {
                        if r == this {
                            return false;
                        }
                        let q = if is_ws {
                            cache
                                .as_ref()
                                .and_then(|c| c.index.get(&r).and_then(|&i| c.parts.get(i)).copied())
                        } else {
                            d.class_of(r).and_then(|cls| world_root_part(d, r, &cls))
                        };
                        let Some(q) = q else { return false };
                        if !q.collide && !has_ti {
                            return false;
                        }
                        if q.cvx != 0 {
                            let scale = rustudio_physics::physics_mesh::scale(q.initial, q.size);
                            if let (Some(q_pieces), Some(q_hulls)) = (
                                rustudio_physics::physics_mesh::pieces(q.cvx),
                                rustudio_physics::physics_mesh::overlap_hull_shapes(q.cvx, scale),
                            ) {
                                return rustudio_physics::query_shapes::part_pieces(
                                    &xf, size, kind, &q.xf, scale, &q_pieces, &q_hulls,
                                );
                            }
                        }
                        rustudio_physics::query_shapes::part_part(&xf, size, kind, &q.xf, q.size, q.shape)
                    })
                    .collect()
            };
            one(Value::Table(list(lua, parts)?))
        }
        "GetConnectedParts" | "GetRootPart" => {
            if name == "GetRootPart" {
                one(inst_value(lua, this)?)
            } else {
                one(Value::Table(list(lua, vec![this])?))
            }
        }
        "GetNetworkOwner" => one(Value::Nil),
        "CanSetNetworkOwnership" => Ok(MultiValue::from_iter([Value::Boolean(true), Value::Nil])),
        "CanCollideWith" => {
            if args.len() < 2 {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let a1 = arg(args, 1);
            if matches!(a1, Value::Nil) {
                return Err(rt_err("CanCollideWith expects a BasePart argument."));
            }
            let Some(other) = opt_inst(&a1) else {
                return Err(rt_err("Unable to cast value to Object"));
            };
            let can = {
                let w = world(lua)?;
                let d = w.d();
                if !d.class_of(other).is_some_and(|c| doc::is_a(&c, "BasePart")) {
                    return Err(rt_err("CanCollideWith expects a BasePart argument."));
                }
                let wr_a = query_root(d, this);
                let wr_b = query_root(d, other);
                if wr_a.is_none() || wr_a != wr_b {
                    return Err(rt_err(
                        "CanCollideWith expects both parts to be descendants of the same WorldRoot.",
                    ));
                }
                if this == other {
                    false
                } else {
                    let cc = |r: Ref| !matches!(d.prop(r, "CanCollide"), Some(Variant::Bool(false)));
                    if !cc(this) || !cc(other) {
                        false
                    } else {
                        let same_asm = crate::runtime::domains::world::part::with_graph(d, |g| {
                            let asm = g.assembly(this);
                            asm.len() > 1 && asm.contains(&other)
                        });
                        if same_asm {
                            false
                        } else {
                            let nocollide = d.dom.descendants().any(|i| {
                                if i.class != "NoCollisionConstraint" {
                                    return false;
                                }
                                if matches!(i.properties.get(&ustr("Enabled")), Some(Variant::Bool(false))) {
                                    return false;
                                }
                                let p0 = match i.properties.get(&ustr("Part0")) {
                                    Some(Variant::Ref(r)) => *r,
                                    _ => Ref::none(),
                                };
                                let p1 = match i.properties.get(&ustr("Part1")) {
                                    Some(Variant::Ref(r)) => *r,
                                    _ => Ref::none(),
                                };
                                (p0 == this && p1 == other) || (p0 == other && p1 == this)
                            });
                            if nocollide {
                                false
                            } else {
                                let cg = |r: Ref| match d.prop(r, "CollisionGroup") {
                                    Some(Variant::String(s)) if !s.is_empty() => s,
                                    _ => "Default".to_string(),
                                };
                                let (ga, gb) = (cg(this), cg(other));
                                w.groups
                                    .lock()
                                    .map(|g| !g.uncollidable_with(&ga).iter().any(|x| x == &gb))
                                    .unwrap_or(true)
                            }
                        }
                    }
                }
            };
            one(Value::Boolean(can))
        }
        "Resize" => {
            // BasePart:Resize(normalId, deltaAmount) -> bool
            // Grows or shrinks the part along the local axis of `normalId` by
            // `deltaAmount`, shifting its CFrame by half the delta along that
            // face normal so the opposite face stays fixed (matching Studio).
            let normal_val = match opt_ud::<LEnumItem>(&arg(args, 1)) {
                Some(e) if e.enum_type == "NormalId" => e.value,
                _ => match arg(args, 1) {
                    Value::Integer(n) if (0..=5).contains(&n) => n as u32,
                    Value::Number(n) if (0.0..=5.0).contains(&n) => n as u32,
                    Value::String(s) => match s.to_str().ok().as_deref() {
                        Some("Right") => 0,
                        Some("Top") => 1,
                        Some("Back") => 2,
                        Some("Left") => 3,
                        Some("Bottom") => 4,
                        Some("Front") => 5,
                        _ => return Err(rt_err("Unable to cast value to Enum.NormalId")),
                    },
                    _ => return Err(rt_err("Unable to cast value to Enum.NormalId")),
                },
            };
            let delta = match arg(args, 2) {
                Value::Number(n) => n as f32,
                Value::Integer(n) => n as f32,
                other => return Err(rt_err(format!("Unable to cast {} to float", other.type_name()))),
            };
            let (class, is_ball, size, xf) = {
                let w = world(lua)?;
                let d = w.d();
                let cls = d.class_of(this).unwrap_or_default();
                let ball = cls == "Part"
                    && rustudio_render::scene::enum_u32(d.prop(this, "Shape")).unwrap_or(1) == 0;
                let sz = rustudio_render::scene::vec3_of(d.prop(this, "Size")).unwrap_or(Vec3::new(4.0, 1.0, 2.0));
                let cf = rustudio_render::scene::xform_of(d, this).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                (cls, ball, sz, cf)
            };
            let min_dim = if class == "TrussPart" { 2.0 } else { 0.001 };
            // Enum.NormalId: Right=0 (+X), Top=1 (+Y), Back=2 (+Z), Left=3 (-X), Bottom=4 (-Y), Front=5 (-Z)
            let (axis_idx, sign, local_n) = match normal_val {
                0 => (0, 1.0_f32, Vec3::X),
                1 => (1, 1.0_f32, Vec3::Y),
                2 => (2, 1.0_f32, Vec3::Z),
                3 => (0, -1.0_f32, -Vec3::X),
                4 => (1, -1.0_f32, -Vec3::Y),
                5 => (2, -1.0_f32, -Vec3::Z),
                _ => return one(Value::Boolean(false)),
            };
            let mut new_size = size;
            let cur = match axis_idx {
                0 => size.x,
                1 => size.y,
                _ => size.z,
            };
            if !delta.is_finite() {
                return one(Value::Boolean(false));
            }
            let target = (cur + delta).max(min_dim);
            let actual_delta = target - cur;
            if is_ball {
                new_size = Vec3::splat(target);
            } else {
                match axis_idx {
                    0 => new_size.x = target,
                    1 => new_size.y = target,
                    _ => new_size.z = target,
                }
            }
            let _ = sign;
            let new_xf = Xform {
                pos: xf.pos + xf.rot * (local_n * (actual_delta * 0.5)),
                rot: xf.rot,
            };
            store_prop(lua, this, "Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(new_size.x, new_size.y, new_size.z)))?;
            store_prop(lua, this, "CFrame", Variant::CFrame(new_xf.to_cframe()))?;
            one(Value::Boolean(true))
        }
        "GetVelocityAtPosition" => {
            let v = world(lua)?
                .velocities
                .get(&this)
                .copied()
                .unwrap_or(Vec3::ZERO);
            one(vec3_value(lua, v)?)
        }
        "Raycast" => {
            // Check arguments right-to-left (params, direction, origin), matching Roblox reflection.
            let params = cast_opt_raycast_params(lua, &arg(args, 3))?;
            let dir = cast_vec3(&arg(args, 2), 2)?;
            let origin = cast_vec3(&arg(args, 1), 1)?;
            let filter = match params {
                Some(ref p) => params_filter_groups(lua, p),
                None => Filter::none(),
            };
            match cast_in(lua, this, origin, dir, &filter)? {
                Some(hit) => one(raycast_result(lua, hit)?),
                None => one(Value::Nil),
            }
        }
        "CacheCurrentTerrain" => {
            let req_id = match arg(args, 1) {
                Value::String(s) => s.to_str()?.to_string(),
                _ => String::new(),
            };
            let _center = vec3_arg(args, 2, "CacheCurrentTerrain").ok();
            let _radius = num(&arg(args, 3));
            if lua.app_data_ref::<QueryCache>().is_none() {
                lua.set_app_data(QueryCache::default());
            }
            let id = {
                let mut qc = lua.app_data_mut::<QueryCache>().expect("QueryCache");
                if req_id.is_empty() {
                    qc.cached_terrain_seq += 1;
                    format!("terrain-cache-{}", qc.cached_terrain_seq)
                } else {
                    req_id
                }
            };
            // Snapshot current Terrain voxels (including any unflushed edit this frame).
            let snap = {
                let w = world(lua)?;
                if let Some((r, ref v)) = w.terrain_edit {
                    let bounds = v.world_bounds().map(|(lo, hi)| (Vec3::from(lo), Vec3::from(hi)));
                    rustudio_core::terrain::Voxels::decode(&v.encode())
                        .ok()
                        .map(|copy| (r, std::sync::Arc::new(copy), bounds))
                } else {
                    drop(w);
                    terrain_state(lua)?.map(|(r, v, b)| (r, v, Some(b)))
                }
            };
            if let Some((terrain, voxels, bounds)) = snap {
                if let Some(mut qc) = lua.app_data_mut::<QueryCache>() {
                    qc.cached_terrain.insert(
                        id.clone(),
                        CachedTerrain {
                            terrain,
                            voxels,
                            bounds,
                            tris: HashMap::new(),
                            water: HashMap::new(),
                            index: HashMap::new(),
                        },
                    );
                }
            }
            one(Value::String(lua.create_string(&id)?))
        }
        "ClearCachedTerrain" => {
            let id = match arg(args, 1) {
                Value::String(s) => s.to_str()?.to_string(),
                _ => String::new(),
            };
            let removed = lua
                .app_data_mut::<QueryCache>()
                .and_then(|mut qc| qc.cached_terrain.remove(&id))
                .is_some();
            one(Value::Boolean(removed))
        }
        "RaycastCachedTerrain" => {
            let id = match arg(args, 1) {
                Value::String(s) => s.to_str()?.to_string(),
                _ => String::new(),
            };
            let origin = vec3_arg(args, 2, "RaycastCachedTerrain")?;
            let dir = vec3_arg(args, 3, "RaycastCachedTerrain")?;
            let ignore_water = match arg(args, 4) {
                Value::Boolean(b) => b,
                _ => false,
            };
            let hit = raycast_cached_terrain(lua, &id, origin, dir, ignore_water)?;
            match hit {
                Some((r, pos, norm, dist, mat)) => {
                    if let Some(mut qc) = lua.app_data_mut::<QueryCache>() {
                        qc.terrain_material = Some(mat);
                    }
                    one(raycast_result(lua, (r, pos, norm, dist))?)
                }
                None => one(Value::Nil),
            }
        }
        // WorldRoot:Spherecast(position, radius, direction, params),
        // Blockcast(cframe, size, direction, params), Shapecast(part,
        // direction, params): the shape swept along `direction`.
        "Spherecast" | "Blockcast" | "Shapecast" => {
            let check_dir = |dir: Vec3| -> mlua::Result<bool> {
                if dir.x.is_infinite() || dir.y.is_infinite() || dir.z.is_infinite() {
                    return Err(rt_err("Invalid direction. Must contain finite values."));
                }
                let dlen = dir.length();
                if dlen > mech::SHAPECAST_MAX_DISTANCE {
                    return Err(rt_err(format!(
                        "Attempt to shapecast with distance {dlen:.6}. The maximum distance is {}.",
                        mech::SHAPECAST_MAX_DISTANCE as i32
                    )));
                }
                // NaN direction is not an error in Roblox; it returns nil.
                Ok(!dir.is_nan())
            };
            let probe: Option<(u8, Vec3, glam::Mat3)>;
            let (origin, grow, dir, params, skip_cast, self_part) = match name {
                "Spherecast" => {
                    let params = cast_opt_raycast_params(lua, &arg(args, 4))?;
                    let dir = cast_vec3(&arg(args, 3), 3)?;
                    let r = cast_f32_arg(&arg(args, 2), 2)?;
                    let o = cast_vec3(&arg(args, 1), 1)?;
                    if !r.is_finite() {
                        return Err(rt_err("Invalid Radius. Must contain finite values."));
                    }
                    if r < 0.0 {
                        return Err(rt_err(format!(
                            "Invalid Radius. Must be greater than or equal to 0, got {r:.6}."
                        )));
                    }
                    if r + r > mech::SHAPECAST_MAX_SIZE {
                        return Err(rt_err(format!(
                            "Attempt to spherecast with radius {r:.6}. The maximum radius is {:.6}.",
                            mech::SHAPECAST_MAX_SIZE * 0.5
                        )));
                    }
                    let dir_ok = check_dir(dir)?;
                    if !o.is_finite() {
                        return Err(rt_err("Invalid position. Must contain finite values."));
                    }
                    probe = Some((rustudio_physics::query_shapes::BALL, Vec3::splat(r + r), glam::Mat3::IDENTITY));
                    (o, Vec3::splat(r), dir, params, !dir_ok, None)
                }
                "Blockcast" => {
                    let params = cast_opt_raycast_params(lua, &arg(args, 4))?;
                    let dir = cast_vec3(&arg(args, 3), 3)?;
                    let side = cast_vec3(&arg(args, 2), 2)?;
                    let cf = cast_cframe(&arg(args, 1), 1)?;
                    if !side.is_finite() {
                        return Err(rt_err("Invalid size. Must contain finite values."));
                    }
                    if side.max_element() > mech::SHAPECAST_MAX_SIZE {
                        return Err(rt_err(format!(
                            "Attempt to shapecast with side length {:.6}. The maximum side length is {:.6}.",
                            side.max_element(),
                            mech::SHAPECAST_MAX_SIZE
                        )));
                    }
                    let dir_ok = check_dir(dir)?;
                    if !xform_is_finite(&cf) {
                        return Err(rt_err("Invalid CFrame. Must contain finite values."));
                    }
                    let h = side.abs() * 0.5;
                    let r = cf.rot;
                    let ext = r.x_axis.abs() * h.x + r.y_axis.abs() * h.y + r.z_axis.abs() * h.z;
                    probe = Some((rustudio_physics::query_shapes::BOX, side, r));
                    (cf.pos, ext, dir, params, !dir_ok, None)
                }
                _ => {
                    let size_ov = match arg(args, 5) {
                        Value::Nil => None,
                        ref v => Some(cast_vec3(v, 5)?),
                    };
                    let cf_ov = match arg(args, 4) {
                        Value::Nil => None,
                        ref v => Some(cast_cframe(v, 4)?),
                    };
                    let params = cast_opt_raycast_params(lua, &arg(args, 3))?;
                    let dir = cast_vec3(&arg(args, 2), 2)?;
                    let p_val = arg(args, 1);
                    let p = match &p_val {
                        Value::Nil => return Err(rt_err("Shapecast argument #1 expects a BasePart")),
                        _ => match opt_inst(&p_val) {
                            Some(r) => r,
                            None => return Err(rt_err("Unable to cast value to Object")),
                        },
                    };
                    let class = world(lua)?.d().class_of(p).map(|c| c.to_string()).unwrap_or_default();
                    if class == "Terrain" {
                        return Err(rt_err("Shapecasted part cannot be Terrain."));
                    }
                    if !doc::is_a(&class, "BasePart") {
                        return Err(rt_err("Shapecast argument #1 expects a BasePart"));
                    }
                    let xf = cf_ov.unwrap_or(part_xform(lua, p)?);
                    let size = match size_ov {
                        Some(s) => {
                            if s.x < 0.0 || s.y < 0.0 || s.z < 0.0 {
                                return Err(rt_err("Invalid sizeOverride. Must contain values greater than or equal to 0."));
                            }
                            s
                        }
                        None => part_size(lua, p)?,
                    };
                    if !size.is_finite() {
                        return Err(rt_err("Invalid size. Must contain finite values."));
                    }
                    if size.max_element() > mech::SHAPECAST_MAX_SIZE {
                        return Err(rt_err(format!(
                            "Attempt to shapecast with side length {:.6}. The maximum side length is {:.6}.",
                            size.max_element(),
                            mech::SHAPECAST_MAX_SIZE
                        )));
                    }
                    let dir_ok = check_dir(dir)?;
                    if !xform_is_finite(&xf) {
                        return Err(rt_err("Invalid CFrame. Must contain finite values."));
                    }
                    let kind = {
                        let w = world(lua)?;
                        rustudio_physics::query_shapes::kind_of(w.d(), p, &class)
                    };
                    probe = Some((kind, size, xf.rot));
                    let ball = kind == rustudio_physics::query_shapes::BALL;
                    let ext = if ball {
                        Vec3::splat(size.min_element() * 0.5)
                    } else {
                        let h = size * 0.5;
                        let r = xf.rot;
                        r.x_axis.abs() * h.x + r.y_axis.abs() * h.y + r.z_axis.abs() * h.z
                    };
                    (xf.pos, ext, dir, params, !dir_ok, Some(p))
                }
            };
            if skip_cast {
                return one(Value::Nil);
            }
            let mut filter = match params {
                Some(ref p) => params_filter_groups(lua, p),
                None => Filter::none(),
            };
            if let Some(p) = self_part {
                if !filter.include {
                    filter.list.insert(p);
                }
            }
            match cast_swept_in(lua, this, origin, dir, &filter, grow, probe)? {
                Some(hit) => one(raycast_result(lua, hit)?),
                None => one(Value::Nil),
            }
        }
        // BasePart helpers (Roblox docs), for one part at a time.
        "GetRenderCFrame" => one(cframe_value(lua, part_xform(lua, this)?)?),
        "GetClosestPointOnSurface" => {
            let a1 = arg(args, 1);
            if matches!(a1, Value::Nil) {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let p = opt_ud::<LVector3>(&a1).map(|v| v.0).ok_or_else(|| {
                rt_err(format!("Unable to cast {} to Vector3", cast_type_name(&a1)))
            })?;
            let xf = part_xform(lua, this)?;
            let size = part_size(lua, this)?;
            let shape = {
                let w = world(lua)?;
                let d = w.d();
                let cls = d.class_of(this).unwrap_or_default();
                rustudio_physics::query_shapes::kind_of(d, this, &cls)
            };
            let h = size * 0.5;
            let loc = xf.rot.transpose() * (p - xf.pos);
            let closest = match shape {
                rustudio_physics::query_shapes::BALL => {
                    let rad = h.min_element().max(0.0);
                    let len = loc.length();
                    if len > rad && len > 0.0 { loc * (rad / len) } else { loc }
                }
                rustudio_physics::query_shapes::CYLINDER => {
                    let rad = h.y.min(h.z).max(0.0);
                    let x = loc.x.clamp(-h.x, h.x);
                    let r2 = loc.y * loc.y + loc.z * loc.z;
                    let (y, z) = if r2 > rad * rad && r2 > 0.0 {
                        let k = rad / r2.sqrt();
                        (loc.y * k, loc.z * k)
                    } else {
                        (loc.y, loc.z)
                    };
                    Vec3::new(x, y, z)
                }
                rustudio_physics::query_shapes::WEDGE => {
                    let x = loc.x.clamp(-h.x, h.x);
                    // Wedge in YZ: y in [-hy, hy], z in [-hz, hz], and y/hy <= z/hz.
                    let mut y = loc.y;
                    let mut z = loc.z;
                    let n = glam::Vec2::new(h.z, -h.y);
                    if n.length_squared() > 0.0 && y * h.z - z * h.y > 0.0 {
                        // Project onto segment (-hy, -hz) .. (hy, hz).
                        let d2 = h.y * h.y + h.z * h.z;
                        let t = ((y * h.y + z * h.z) / d2).clamp(-1.0, 1.0);
                        y = t * h.y;
                        z = t * h.z;
                    } else {
                        y = y.clamp(-h.y, h.y);
                        z = z.clamp(-h.z, h.z);
                        if y * h.z - z * h.y > 0.0 {
                            let d2 = h.y * h.y + h.z * h.z;
                            let t = ((y * h.y + z * h.z) / d2).clamp(-1.0, 1.0);
                            y = t * h.y;
                            z = t * h.z;
                        }
                    }
                    Vec3::new(x, y, z)
                }
                rustudio_physics::query_shapes::CORNER_WEDGE => {
                    // Closest point on CornerWedge convex hull (5 vertices).
                    let verts = [
                        Vec3::new(-h.x, -h.y, -h.z),
                        Vec3::new(h.x, -h.y, -h.z),
                        Vec3::new(h.x, -h.y, h.z),
                        Vec3::new(-h.x, -h.y, h.z),
                        Vec3::new(h.x, h.y, -h.z),
                    ];
                    let inside = loc.x >= -h.x
                        && loc.x <= h.x
                        && loc.y >= -h.y
                        && loc.y <= h.y
                        && loc.z >= -h.z
                        && loc.z <= h.z
                        && (loc.y + h.y) * h.x <= (loc.x + h.x) * h.y
                        && (loc.y + h.y) * h.z <= (h.z - loc.z) * h.y;
                    if inside {
                        loc
                    } else {
                        let tris = [
                            (0, 1, 2), (0, 2, 3), // bottom
                            (1, 2, 4), // +X
                            (0, 1, 4), // -Z
                            (0, 3, 4), // slope -X
                            (2, 3, 4), // slope +Z
                        ];
                        let closest_tri = |p: Vec3, a: Vec3, b: Vec3, c: Vec3| -> Vec3 {
                            let ab = b - a;
                            let ac = c - a;
                            let ap = p - a;
                            let d1 = ab.dot(ap);
                            let d2 = ac.dot(ap);
                            if d1 <= 0.0 && d2 <= 0.0 { return a; }
                            let bp = p - b;
                            let d3 = ab.dot(bp);
                            let d4 = ac.dot(bp);
                            if d3 >= 0.0 && d4 <= d3 { return b; }
                            let vc = d1 * d4 - d3 * d2;
                            if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
                                return a + ab * (d1 / (d1 - d3));
                            }
                            let cp = p - c;
                            let d5 = ab.dot(cp);
                            let d6 = ac.dot(cp);
                            if d6 >= 0.0 && d5 <= d6 { return c; }
                            let vb = d5 * d2 - d1 * d6;
                            if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
                                return a + ac * (d2 / (d2 - d6));
                            }
                            let va = d3 * d6 - d5 * d4;
                            if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
                                return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
                            }
                            let denom = 1.0 / (va + vb + vc);
                            a + ab * (vb * denom) + ac * (vc * denom)
                        };
                        let mut best = verts[0];
                        let mut best_d2 = f32::INFINITY;
                        for (i, j, k) in tris {
                            let q = closest_tri(loc, verts[i], verts[j], verts[k]);
                            let d2 = (q - loc).length_squared();
                            if d2 < best_d2 {
                                best_d2 = d2;
                                best = q;
                            }
                        }
                        best
                    }
                }
                _ => loc.clamp(-h, h),
            };
            one(vec3_value(lua, xf.pos + xf.rot * closest)?)
        }
        "GetJoints" | "GetNoCollisionConstraints" => {
            // Joints / NoCollisionConstraints anywhere that name this part.
            let want_nc = name == "GetNoCollisionConstraints";
            let found: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .descendants()
                    .filter(|i| {
                        let is_joint = doc::is_a(&i.class, "JointInstance")
                            || matches!(i.class.as_str(), "WeldConstraint" | "NoCollisionConstraint")
                            || doc::is_a(&i.class, "Constraint");
                        let ok = if want_nc {
                            i.class == "NoCollisionConstraint"
                        } else {
                            is_joint && i.class != "NoCollisionConstraint"
                        };
                        ok && ["Part0", "Part1"].iter().any(|k| {
                            matches!(i.properties.get(&ustr(k)), Some(Variant::Ref(x)) if *x == this)
                        })
                    })
                    .map(|i| i.referent())
                    .collect()
            };
            one(Value::Table(list(lua, found)?))
        }
        "ApplyImpulseAtPosition" => {
            // The linear part of the impulse (no angular response yet).
            let imp = vec3_arg(args, 1, name)?;
            let mass = num(&index_alias(lua, this, "AssemblyMass")?.unwrap_or(Value::Nil))
                .unwrap_or(1.0)
                .max(1e-4) as f32;
            let v = world(lua)?.velocities.get(&this).copied().unwrap_or(Vec3::ZERO);
            world(lua)?.velocity_requests.push((this, v + imp / mass));
            none()
        }
        // Lighting:GetSunDirection / GetMoonDirection (unit vectors toward
        // them, from ClockTime and GeographicLatitude) and GetMoonPhase.
        "GetSunDirection" | "GetMoonDirection" => {
            let (clock, lat) = {
                let w = world(lua)?;
                let d = w.d();
                (
                    rustudio_render::lighting::clock_hours(d.prop(this, "ClockTime"), d.prop(this, "TimeOfDay")),
                    rustudio_render::scene::f32_of(d.prop(this, "GeographicLatitude")).unwrap_or(41.733),
                )
            };
            let s = rustudio_render::lighting::sun_direction(clock, lat);
            let dir = if name == "GetSunDirection" {
                s
            } else {
                rustudio_render::lighting::moon_direction(s)
            };
            one(vec3_value(lua, dir)?)
        }
        "GetMoonPhase" => one(Value::Number(mech::MOON_PHASE as f64)),
        "players" => {
            let kids: Vec<Ref> = {
                let all = children_of(lua, this)?;
                let w = world(lua)?;
                all.into_iter()
                    .filter(|c| w.d().class_of(*c).is_some_and(|k| k == "Player"))
                    .collect()
            };
            one(Value::Table(list(lua, kids)?))
        }
        "FindPartOnRay" | "FindPartOnRayWithIgnoreList" | "FindPartOnRayWithWhitelist" => {
            let (origin, dir, list, ignore_water) = match name {
                "FindPartOnRay" => {
                    let ignore_water = cast_opt_bool(&arg(args, 4))?;
                    let _terrain_cubes = cast_opt_bool(&arg(args, 3))?;
                    let ig_val = arg(args, 2);
                    let ig = match &ig_val {
                        Value::Nil => Vec::new(),
                        _ => match opt_inst(&ig_val) {
                            Some(r) => vec![r],
                            None => return Err(rt_err("Unable to cast value to Object")),
                        },
                    };
                    let (origin, dir) = cast_ray_arg(&arg(args, 1), 1)?;
                    (origin, dir, FilterRefs::from_iter_refs(ig), ignore_water)
                }
                "FindPartOnRayWithIgnoreList" => {
                    let ignore_water = cast_opt_bool(&arg(args, 4))?;
                    let _terrain_cubes = cast_opt_bool(&arg(args, 3))?;
                    let ig = cast_instance_list(&arg(args, 2), args.len() > 2)?;
                    let (origin, dir) = cast_ray_arg(&arg(args, 1), 1)?;
                    (origin, dir, FilterRefs::from_iter_refs(ig), ignore_water)
                }
                _ => {
                    let ignore_water = cast_opt_bool(&arg(args, 3))?;
                    let wl = cast_instance_list(&arg(args, 2), args.len() > 2)?;
                    let (origin, dir) = cast_ray_arg(&arg(args, 1), 1)?;
                    (origin, dir, FilterRefs::from_iter_refs(wl), ignore_water)
                }
            };
            let filter = Filter {
                list,
                include: name == "FindPartOnRayWithWhitelist",
                ignore_water,
                ..Filter::none()
            };
            match cast_in(lua, this, origin, dir, &filter)? {
                Some((r, p, n, _)) => {
                    let terrain = lua
                        .app_data_ref::<QueryCache>()
                        .and_then(|c| c.terrain_material)
                        .filter(|_| world(lua).is_ok_and(|w| w.d().class_of(r).is_some_and(|k| k == "Terrain")));
                    let mat = match (terrain, world(lua)?.d().prop(r, "Material")) {
                        (Some(m), _) => LEnumItem::from_name("Material", rustudio_core::terrain::material_name(m)),
                        (None, Some(Variant::Enum(e))) => LEnumItem::from_value("Material", e.to_u32()),
                        _ => None,
                    };
                    let mat = match mat {
                        Some(m) => crate::ltypes::enum_value(lua, m)?,
                        None => Value::Nil,
                    };
                    Ok(MultiValue::from_iter([
                        inst_value(lua, r)?,
                        vec3_value(lua, p)?,
                        vec3_value(lua, n)?,
                        mat,
                    ]))
                }
                // A miss: the ray's end, a zero normal and Material Air (Studio).
                None => Ok(MultiValue::from_iter([
                    Value::Nil,
                    vec3_value(lua, origin + dir)?,
                    vec3_value(lua, Vec3::ZERO)?,
                    match LEnumItem::from_name("Material", "Air") {
                        Some(m) => crate::ltypes::enum_value(lua, m)?,
                        None => Value::Nil,
                    },
                ])),
            }
        }
        "FindPartsInRegion3"
        | "FindPartsInRegion3WithIgnoreList"
        | "FindPartsInRegion3WithWhiteList" => {
            let (lo, hi) = region_box(&arg(args, 1))
                .ok_or_else(|| rt_err(format!("{name}: Region3 expected")))?;
            let listed = FilterRefs::from_iter_refs(refs_in(&arg(args, 2)));
            let filter = Filter {
                list: listed,
                include: name.ends_with("WhiteList"),
                ..Filter::none()
            };
            let max = num(&arg(args, 3)).map(|n| n as usize).unwrap_or(20);
            let parts = overlap_in(lua, this, OverlapShape::Aabb(lo, hi), &filter, max, false)?;
            one(Value::Table(list(lua, parts)?))
        }
        "GetPartBoundsInBox" => {
            let cf = cast_cframe(&arg(args, 1), 1)?;
            let size = cast_vec3(&arg(args, 2), 2)?;
            let params = cast_opt_overlap_params(lua, &arg(args, 3))?;
            if !xform_is_finite(&cf) {
                return one(Value::Table(lua.create_table()?));
            }
            // Clamp negative, NaN, or oversized extents to [0, 10000] per axis.
            let clamp_axis = |x: f32| if !x.is_finite() || x < 0.0 { 0.0 } else { x.min(10000.0) };
            let clamped = Vec3::new(clamp_axis(size.x), clamp_axis(size.y), clamp_axis(size.z));
            let filter = match params {
                Some(ref p) => params_filter_groups(lua, p),
                None => Filter::none(),
            };
            let parts = overlap_in(
                lua,
                this,
                OverlapShape::Obb(cf, clamped),
                &filter,
                filter.max_parts,
                true,
            )?;
            one(Value::Table(list(lua, parts)?))
        }
        "GetPartBoundsInRadius" => {
            let c = cast_vec3(&arg(args, 1), 1)?;
            let r = cast_f32_arg(&arg(args, 2), 2)?;
            let params = cast_opt_overlap_params(lua, &arg(args, 3))?;
            if !c.is_finite() {
                return one(Value::Table(lua.create_table()?));
            }
            let r = if r.is_nan() || r < 0.0 { 0.0 } else { r.min(5000.0) };
            let filter = match params {
                Some(ref p) => params_filter_groups(lua, p),
                None => Filter::none(),
            };
            let parts = overlap_in(
                lua,
                this,
                OverlapShape::Sphere(c, r),
                &filter,
                filter.max_parts,
                true,
            )?;
            one(Value::Table(list(lua, parts)?))
        }
        "GetPartsInPart" => {
            if args.len() <= 1 {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let p_val = arg(args, 1);
            let p = match &p_val {
                Value::Nil => return Err(rt_err("Part parameter must be BasePart")),
                _ => match opt_inst(&p_val) {
                    Some(r) => r,
                    None => return Err(rt_err("Unable to cast value to Object")),
                },
            };
            let (probe_kind, probe_cvx, is_workspace, xf, size) = {
                let w = world(lua)?;
                let d = w.d();
                let class = d
                    .class_of(p)
                    .filter(|c| doc::is_a(c, "BasePart"))
                    .ok_or_else(|| rt_err("Part parameter must be BasePart"))?;
                if class == "Terrain" {
                    return Err(rt_err("GetPartsInPart does not support Terrain."));
                }
                let _ = cast_opt_overlap_params(lua, &arg(args, 2))?;
                drop(w);
                let xf = part_xform(lua, p)?;
                let size = part_size(lua, p)?;
                let w = world(lua)?;
                let d = w.d();
                let probe_cvx = if class == "MeshPart" || doc::is_a(&class, "PartOperation") {
                    let fidelity = rustudio_physics::physics_mesh::fidelity(d, p);
                    if fidelity != Some(rustudio_physics::physics_mesh::FIDELITY_BOX) {
                        rustudio_physics::physics_mesh::of_part_id(d, p).and_then(|(geo, id)| {
                            match geo {
                                rustudio_physics::physics_mesh::Geometry::Pieces(pieces) if id != 0 => {
                                    let initial = rustudio_render::scene::vec3_of(d.prop(p, "InitialSize"))
                                        .or_else(|| rustudio_render::scene::vec3_of(d.prop(p, "MeshSize")))
                                        .filter(|v| v.max_element() > 0.0)
                                        .unwrap_or(size);
                                    let scale = rustudio_physics::physics_mesh::scale(initial, size);
                                    let hulls = rustudio_physics::physics_mesh::overlap_hull_shapes(id, scale)?;
                                    Some((scale, pieces, hulls))
                                }
                                _ => None,
                            }
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                (rustudio_physics::query_shapes::kind_of(d, p, &class), probe_cvx, d.workspace() == Some(this), xf, size)
            };
            let probe_box_offset = match &probe_cvx {
                Some((scale, pieces, _)) => pieces
                    .bounds()
                    .map(|(lo, hi)| {
                        let off = (lo + hi) * 0.5 * *scale;
                        if off.length_squared() < 1e-10 || !off.is_finite() { Vec3::ZERO } else { off }
                    })
                    .unwrap_or(Vec3::ZERO),
                None => Vec3::ZERO,
            };
            let probe_part = QPart {
                r: p,
                xf,
                size,
                box_offset: probe_box_offset,
                collide: true,
                query: true,
                touch: true,
                anchored: false,
                mesh: false,
                shape: 0,
                cvx: 0,
                initial: Vec3::ONE,
            };
            let (lo, hi) = QueryGrid::filed_box(&probe_part).unwrap_or_else(|| part_aabb(&probe_part));
            let params = arg(args, 2);
            let filter = match params {
                Value::Nil => Filter::none(),
                _ => params_filter_groups(lua, &params),
            };
            let max = filter.max_parts;
            let tol = filter.tolerance.max(0.0);
            let near = if is_workspace {
                let refs = overlap_in(lua, this, OverlapShape::Aabb(lo, hi), &filter, usize::MAX, false)?;
                let cache = lua.app_data_ref::<QueryCache>();
                refs.into_iter().filter_map(|r| {
                    let c = cache.as_ref()?;
                    c.index.get(&r).and_then(|i| c.parts.get(*i)).copied()
                }).collect::<Vec<_>>()
            } else {
                let w = world(lua)?;
                let d = w.d();
                let exp_lo = lo - Vec3::splat(tol);
                let exp_hi = hi + Vec3::splat(tol);
                world_model_parts(d, this)
                    .into_iter()
                    .filter(|q| {
                        q.r != p
                            && filter.can_hit_part(q)
                            && filter.passes(d, q.r)
                            && {
                                let (qlo, qhi) = part_aabb(q);
                                qlo.cmple(exp_hi).all() && qhi.cmpge(exp_lo).all()
                            }
                    })
                    .collect()
            };
            let mut parts = {
                let w = world(lua)?;
                let d = w.d();
                near.into_iter().filter(|q| {
                    if q.r == p || query_root(d, q.r) != Some(this) || !filter.can_hit_part(q) {
                        return false;
                    }
                    if let Some((p_scale, p_pieces, p_hulls)) = &probe_cvx {
                        if q.cvx != 0 {
                            let scale = rustudio_physics::physics_mesh::scale(q.initial, q.size);
                            if let (Some(q_pieces), Some(q_hulls)) = (
                                rustudio_physics::physics_mesh::pieces(q.cvx),
                                rustudio_physics::physics_mesh::overlap_hull_shapes(q.cvx, scale),
                            ) {
                                return rustudio_physics::query_shapes::pieces_pieces_tol(
                                    &xf, *p_scale, p_pieces, p_hulls, &q.xf, scale, &q_pieces, &q_hulls, tol,
                                );
                            }
                        }
                        return rustudio_physics::query_shapes::part_pieces_tol(
                            &q.xf, q.size, q.shape, &xf, *p_scale, p_pieces, p_hulls, tol,
                        );
                    }
                    if q.cvx != 0 {
                        let scale = rustudio_physics::physics_mesh::scale(q.initial, q.size);
                        if let (Some(q_pieces), Some(q_hulls)) = (
                            rustudio_physics::physics_mesh::pieces(q.cvx),
                            rustudio_physics::physics_mesh::overlap_hull_shapes(q.cvx, scale),
                        ) {
                            return rustudio_physics::query_shapes::part_pieces_tol(
                                &xf, size, probe_kind, &q.xf, scale, &q_pieces, &q_hulls, tol,
                            );
                        }
                    }
                    if q.mesh {
                        let id = if d.class_of(q.r).is_some_and(|c| doc::is_a(&c, "PartOperation")) {
                            rustudio_core::mesh::union_mesh(d, q.r).map(|m| m.id)
                        } else {
                            rustudio_render::scene::content_string(d.prop(q.r, "MeshId"))
                        };
                        return match id.and_then(|id| rustudio_core::mesh_bvh::for_mesh(&id)) {
                            Some(bvh) => rustudio_physics::query_shapes::obb_mesh_bvh(
                                &xf,
                                size + Vec3::splat(tol * 2.0),
                                &q.xf,
                                q.size,
                                &bvh,
                            ),
                            None => rustudio_physics::query_shapes::part_part_tol(
                                &xf,
                                size,
                                probe_kind,
                                &q.xf,
                                q.size,
                                rustudio_physics::query_shapes::BOX,
                                tol,
                            ),
                        };
                    }
                    rustudio_physics::query_shapes::part_part_tol(&xf, size, probe_kind, &q.xf, q.size, q.shape, tol)
                }).take(max).map(|q| q.r).collect::<Vec<_>>()
            };
            if is_workspace && parts.len() < max {
                let (plo, phi) = part_aabb(&probe_part);
                let qlo = plo - Vec3::splat(tol);
                let qhi = phi + Vec3::splat(tol);
                let hit_terrain = with_live_terrain(lua, |d, tr, v, (tlo, thi)| {
                    if tr == p {
                        return None;
                    }
                    if !terrain_can_overlap(d, tr, &filter) {
                        return None;
                    }
                    if tlo.x > qhi.x || thi.x < qlo.x
                        || tlo.y > qhi.y || thi.y < qlo.y
                        || tlo.z > qhi.z || thi.z < qlo.z
                    {
                        return None;
                    }
                    let centre = probe_part.box_xf().pos;
                    let inside = v.is_point_inside_solid(centre.to_array());
                    let hit = inside
                        || v.any_solid_surface_tri_in_box(qlo.to_array(), qhi.to_array(), |tri| {
                            let tri = tri.map(Vec3::from);
                            if let Some((p_scale, p_pieces, p_hulls)) = &probe_cvx {
                                rustudio_physics::query_shapes::pieces_overlaps_triangle(
                                    &xf, *p_scale, p_pieces, p_hulls, tri, tol,
                                )
                            } else {
                                rustudio_physics::query_shapes::part_overlaps_triangle(
                                    &xf, size, probe_kind, tri, tol,
                                )
                            }
                        });
                    hit.then_some(tr)
                })?;
                if let Some(Some(tr)) = hit_terrain {
                    parts.push(tr);
                }
            }
            one(Value::Table(list(lua, parts)?))
        }
        "GetServerTimeNow" => one(Value::Number(
            crate::runtime::fixed_epoch_time(lua).unwrap_or_else(rustudio_core::sim_clock::epoch_secs),
        )),
        "GetRealPhysicsFPS" => one(Value::Number(rustudio_physics::physics::step_rate().0 as f64)),
        "MoveTo" => {
            let target = vec3_arg(args, 1, "MoveTo")?;
            world(lua)?.requests.move_to.push((this, target));
            none()
        }
        // Studio 0.744 (Studio, client script): the tool is in the character
        // as EquipTool returns and back in the Backpack as UnequipTools
        // returns; Equipped / Unequipped fire after. The play session does
        // the rest (grip, server copy, events) from the request.
        "EquipTool" => {
            let tool = opt_inst(&arg(args, 1)).ok_or_else(|| rt_err("EquipTool: Tool expected"))?;
            equip_now(lua, this, Some(tool))?;
            world(lua)?.requests.equip.push((this, Some(tool)));
            none()
        }
        "UnequipTools" => {
            equip_now(lua, this, None)?;
            world(lua)?.requests.equip.push((this, None));
            none()
        }
        "ChangeState" => {
            if let Some(e) = opt_ud::<LEnumItem>(&arg(args, 1)) {
                let mut w = world(lua)?;
                if e.name == "Jumping" {
                    w.requests.jumps.push(this);
                } else {
                    w.requests.change_state.push((this, e.name.to_string()));
                }
            }
            none()
        }
        // Humanoid:SetStateEnabled / GetStateEnabled: crates/rustudio-engine/src/domains/anim.rs.
        // Seat:Sit(humanoid): the humanoid sits in this seat.
        "Sit" => {
            let h = opt_inst(&arg(args, 1)).ok_or_else(|| rt_err("Sit: Humanoid expected"))?;
            world(lua)?.requests.sits.push((this, h));
            none()
        }
        "HasAppearanceLoaded" | "IsLoaded" => one(Value::Boolean(true)),
        "SetCoreGuiEnabled" | "GetCoreGuiEnabled" => {
            // Adapted from roblox-engine-emulator (services/mod.rs install_starter_debris):
            // SetCoreGuiEnabled casts enabled (arg 2) first, then CoreGuiType (arg 1).
            let parse_core_gui = |v: &Value, idx: usize| -> mlua::Result<LEnumItem> {
                if matches!(v, Value::Nil) {
                    return Err(rt_err(format!("Argument {idx} missing or nil")));
                }
                let found = match v {
                    Value::UserData(_) => opt_ud::<LEnumItem>(v).filter(|e| e.enum_type == "CoreGuiType"),
                    Value::String(s) => s.to_str().ok().and_then(|t| LEnumItem::from_name("CoreGuiType", &t)),
                    Value::Integer(n) => u32::try_from(*n).ok().and_then(|u| LEnumItem::from_value("CoreGuiType", u)),
                    Value::Number(n) => n.is_finite().then(|| u32::try_from(n.trunc() as i64).ok().and_then(|u| LEnumItem::from_value("CoreGuiType", u))).flatten(),
                    _ => None,
                };
                found.ok_or_else(|| rt_err(format!("Unable to cast {} to CoreGuiType", cast_type_name(v))))
            };
            let on = if name == "SetCoreGuiEnabled" {
                let v = arg(args, 2);
                match &v {
                    Value::Nil => return Err(rt_err("Argument 2 missing or nil")),
                    Value::Boolean(b) => *b,
                    Value::Number(n) => *n != 0.0,
                    Value::Integer(n) => *n != 0,
                    Value::String(_) => return Err(rt_err("Unable to cast string to bool")),
                    other => return Err(rt_err(format!("Unable to cast {} to bool", cast_type_name(other)))),
                }
            } else {
                false
            };
            let ty = parse_core_gui(&arg(args, 1), 1)?;
            if world(lua)?.side != Side::Client {
                world(lua)?.output.push((
                    rustudio_core::log::Level::Warn,
                    format!("StarterGui:{name} must be called from a local script."),
                ));
                return if name == "GetCoreGuiEnabled" { one(Value::Boolean(false)) } else { none() };
            }
            let label = |v: u32| LEnumItem::from_value("CoreGuiType", v).map(|e| e.name.to_string());
            let mut w = world(lua)?;
            let ty_name = ty.name.to_string();
            if name == "GetCoreGuiEnabled" {
                return one(Value::Boolean(!w.core_gui_off.contains(&ty_name)));
            }
            let chat_was_off = w.core_gui_off.contains("Chat");
            let set = |w: &mut World, t: String| {
                if on {
                    w.core_gui_off.remove(&t);
                } else {
                    w.core_gui_off.insert(t);
                }
            };
            let ty_enum = enum_value(lua, ty.clone())?;
            if ty.value == mech::CORE_GUI_ALL {
                for v in 0..mech::CORE_GUI_TYPE_COUNT {
                    if let Some(t) = label(v) {
                        set(&mut w, t);
                    }
                }
            } else {
                set(&mut w, ty_name);
                let agree = (0..mech::CORE_GUI_TYPE_COUNT)
                    .filter(|v| *v != mech::CORE_GUI_ALL)
                    .filter_map(label)
                    .all(|t| w.core_gui_off.contains(&t) != on);
                if let Some(all) = label(mech::CORE_GUI_ALL) {
                    if agree && on {
                        w.core_gui_off.remove(&all);
                    } else {
                        w.core_gui_off.insert(all);
                    }
                }
            }
            if w.topbar_inset.is_none() && chat_was_off != w.core_gui_off.contains("Chat") {
                w.abs_all = true;
                w.abs_memo.clear();
            }
            w.fire(this, "CoreGuiChangedSignal", vec![ty_enum, Value::Boolean(on)]);
            none()
        }
        "GetAccessories" => {
            let parent = inst_meta(lua, this)?.2;
            let acc: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .get_by_ref(parent)
                    .map(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .filter(|c| {
                                d.class_of(*c)
                                    .is_some_and(|k| doc::is_a(&k, "Accoutrement"))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            one(Value::Table(list(lua, acc)?))
        }
        "AddAccessory" => {
            let acc = opt_inst(&arg(args, 1))
                .ok_or_else(|| rt_err("AddAccessory: Accessory expected"))?;
            let parent = inst_meta(lua, this)?.2;
            set_parent(lua, acc, parent)?;
            {
                // Welded to the matching body attachment, as Roblox does.
                let mut w = world(lua)?;
                let d = w.dm();
                crate::avatar::weld_accessory(&mut d.dom, parent, acc);
                d.mark_tree(acc);
            }
            none()
        }
        "RemoveAccessories" => {
            let parent = inst_meta(lua, this)?.2;
            let acc: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .get_by_ref(parent)
                    .map(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .filter(|c| {
                                d.class_of(*c)
                                    .is_some_and(|k| doc::is_a(&k, "Accoutrement"))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            for a in acc {
                destroy_inst(lua, a)?;
            }
            none()
        }
        "Play" | "Resume" | "Stop" | "Pause" => {
            let cmd = match name {
                "Play" => SoundCmd::Play,
                "Resume" => SoundCmd::Resume,
                "Stop" => SoundCmd::Stop,
                _ => SoundCmd::Pause,
            };
            sound(lua, this, cmd)?;
            none()
        }
        "SetListener" => {
            let a1 = arg(args, 1);
            if matches!(a1, Value::Nil) {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let mode = match &a1 {
                Value::UserData(_) => opt_ud::<LEnumItem>(&a1)
                    .filter(|e| e.enum_type == "ListenerType")
                    .map(|e| e.value),
                Value::String(s) => s
                    .to_str()
                    .ok()
                    .and_then(|t| LEnumItem::from_name("ListenerType", &t))
                    .map(|e| e.value),
                Value::Integer(n) => LEnumItem::from_value("ListenerType", *n as u32).map(|e| e.value),
                Value::Number(f) if *f >= 0.0 && f.fract() == 0.0 => {
                    LEnumItem::from_value("ListenerType", *f as u32).map(|e| e.value)
                }
                _ => None,
            }
            .ok_or_else(|| rt_err(format!("Unable to cast {} to ListenerType", cast_type_name(&a1))))?;
            let a2 = arg(args, 2);
            let cf = opt_ud::<LCFrame>(&a2).map(|x| x.0);
            let part = opt_inst(&a2);
            if mode == 1 && cf.is_none() {
                if matches!(a2, Value::Nil) {
                    return Err(rt_err("SoundService:SetListener called with an incorrect argument."));
                }
                return Err(rt_err(
                    "SoundService:SetListener value given is not a valid CFrame when given Enum.ListenerType.CFrame",
                ));
            }
            if mode >= 2 && part.is_none() {
                return Err(rt_err("SoundService:SetListener called with an incorrect argument."));
            }
            world(lua)?.input.sound_listener = Some((mode, cf, part));
            none()
        }
        "GetListener" => {
            let (mode, cf, part) = world(lua)?.input.sound_listener.unwrap_or((0, None, None));
            let ty = LEnumItem::from_value("ListenerType", mode)
                .ok_or_else(|| rt_err("ListenerType unavailable"))?;
            let listener = if let Some(cf) = cf {
                LCFrame(cf).into_lua(lua)?
            } else if let Some(part) = part {
                inst_value(lua, part)?
            } else {
                Value::Nil
            };
            Ok(MultiValue::from_vec(vec![
                Value::UserData(lua.create_userdata(ty)?),
                listener,
            ]))
        }
        "PlayLocalSound" => {
            let s =
                opt_inst(&arg(args, 1)).ok_or_else(|| rt_err("PlayLocalSound: Sound expected"))?;
            let w = world(lua)?;
            if w.side == Side::Server && w.mode != RunMode::Edit {
                return Err(rt_err("SoundService:PlayLocalSound only works on a client."));
            }
            drop(w);
            sound(lua, s, SoundCmd::PlayLocal)?;
            none()
        }
        "Activate" | "Deactivate" => {
            {
                let w = world(lua)?;
                let d = w.d();
                let parent_ref = d.dom.get_by_ref(this).map(|i| i.parent()).unwrap_or(Ref::none());
                let owned_by_player = parent_ref.is_some()
                    && d.find_child(d.dom.root_ref(), "Players")
                        .and_then(|ps| d.dom.get_by_ref(ps))
                        .is_some_and(|ps| {
                            ps.children().iter().any(|p| {
                                matches!(d.prop(*p, "Character"), Some(Variant::Ref(c)) if c == parent_ref)
                            })
                        });
                let requires_handle = !matches!(d.prop(this, "RequiresHandle"), Some(Variant::Bool(false)));
                let has_handle = d.dom.get_by_ref(this).is_some_and(|i| {
                    i.children().iter().any(|c| {
                        d.dom
                            .get_by_ref(*c)
                            .is_some_and(|ch| ch.name == "Handle" && rustudio_core::doc::is_a(&ch.class, "BasePart"))
                    })
                });
                if !owned_by_player
                    || matches!(d.prop(this, "Enabled"), Some(Variant::Bool(false)))
                    || (requires_handle && !has_handle)
                {
                    return none();
                }
            }
            let ev = if name == "Activate" {
                "Activated"
            } else {
                "Deactivated"
            };
            let mut w = world(lua)?;
            w.fire(this, ev, vec![]);
            if w.side == Side::Client && w.has_peer {
                w.outbox.push(RemoteMsg {
                    inst: this,
                    target: None,
                    kind: RemoteKind::ToolEvent(ev),
                    args: Vec::new(),
                });
            }
            none()
        }
        "AddTag" | "RemoveTag" | "HasTag" | "GetTags" => {
            // Instance:AddTag("t") or CollectionService:AddTag(inst, "t").
            // On CollectionService, a non-Instance first argument (or 1-arg Add/Remove/Has)
            // falls through to Instance's own tag method on CollectionService itself.
            let on_service = inst_meta(lua, this)?.0 == "CollectionService";
            if name == "GetTags" {
                let target = if on_service {
                    opt_inst(&arg(args, 1)).unwrap_or(this)
                } else {
                    this
                };
                let tags = tags_of(lua, target)?;
                return one(Value::Table(lua.create_sequence_from(tags)?));
            }
            if on_service {
                if args.len() < 2 {
                    return Err(rt_err("Argument 1 missing or nil"));
                }
                let a1 = arg(args, 1);
                if let Some(inst) = opt_inst(&a1) {
                    if args.len() >= 3 {
                        let a2 = arg(args, 2);
                        if matches!(a2, Value::Nil) {
                            return Err(rt_err("Argument 3 missing or nil"));
                        }
                        let tag = cast_string_param(lua, &a2, 2, true)?;
                        return match name {
                            "AddTag" => add_tag(lua, inst, &tag).and_then(|_| none()),
                            "RemoveTag" => remove_tag(lua, inst, &tag).and_then(|_| none()),
                            _ => one(Value::Boolean(tags_of(lua, inst)?.iter().any(|t| *t == tag))),
                        };
                    }
                    // 1-arg CollectionService:HasTag(inst): falls back to Instance:HasTag(self=CS, tag=inst)
                    let tag = cast_string_param(lua, &a1, 1, true)?;
                    return match name {
                        "AddTag" => add_tag(lua, this, &tag).and_then(|_| none()),
                        "RemoveTag" => remove_tag(lua, this, &tag).and_then(|_| none()),
                        _ => one(Value::Boolean(tags_of(lua, this)?.iter().any(|t| *t == tag))),
                    };
                }
                // Non-Instance arg1: nil is a no-op; anything else coerces as Instance's tag arg #1.
                if matches!(a1, Value::Nil) {
                    return if name == "HasTag" { one(Value::Boolean(false)) } else { none() };
                }
                let tag = cast_string_param(lua, &a1, 1, true)?;
                return match name {
                    "AddTag" => add_tag(lua, this, &tag).and_then(|_| none()),
                    "RemoveTag" => remove_tag(lua, this, &tag).and_then(|_| none()),
                    _ => one(Value::Boolean(tags_of(lua, this)?.iter().any(|t| *t == tag))),
                };
            }
            let tag = cast_string_param(lua, &arg(args, 1), 1, true)?;
            match name {
                "AddTag" => add_tag(lua, this, &tag).and_then(|_| none()),
                "RemoveTag" => remove_tag(lua, this, &tag).and_then(|_| none()),
                _ => one(Value::Boolean(tags_of(lua, this)?.iter().any(|t| *t == tag))),
            }
        }
        "GetTagged" => {
            let tag = cast_string_param(lua, &arg(args, 1), 1, true)?;
            let found = tagged(lua, &tag)?;
            one(Value::Table(list(lua, found)?))
        }
        "GetAllTags" => {
            let all = all_tags(lua)?;
            one(Value::Table(lua.create_sequence_from(all)?))
        }
        "GetInstanceAddedSignal" | "GetInstanceRemovedSignal" => {
            let tag = cast_string_param(lua, &arg(args, 1), 1, true)?;
            if tag.is_empty() {
                return Err(rt_err(format!("Empty tag string provided to {name}")));
            }
            let ev = if name == "GetInstanceAddedSignal" {
                format!("TagAdded:{tag}")
            } else {
                format!("TagRemoved:{tag}")
            };
            one(signal(lua, this, &ev)?)
        }
        "GetTeams" => {
            let kids: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                d.dom
                    .get_by_ref(this)
                    .map(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .filter(|c| d.class_of(*c).is_some_and(|k| k == "Team"))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            one(Value::Table(list(lua, kids)?))
        }
        "GetPlayers" => {
            // Team:GetPlayers(): the players on its TeamColor, not Neutral
            // [verified: matches Roblox].
            let found: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                let players = d.find_child(d.dom.root_ref(), "Players");
                players
                    .and_then(|p| d.dom.get_by_ref(p))
                    .map(|i| i.children().iter().copied().filter(|p| domains::players_chat::on_team(d, *p, this)).collect())
                    .unwrap_or_default()
            };
            one(Value::Table(list(lua, found)?))
        }
        "GetPlayerByUserId" => {
            let id = crate::runtime::domains::web_social::user::parse_user_arg(&arg(args, 1), 1)?;
            let found = {
                let w = world(lua)?;
                let d = w.d();
                d.dom.get_by_ref(this).and_then(|i| {
                    i.children().iter().copied().find(
                        |p| matches!(d.prop(*p, "UserId"), Some(Variant::Int64(u)) if u == id),
                    )
                })
            };
            one(opt_ref_value(lua, found)?)
        }
        "GetMouse" => {
            let existing = world(lua)?.input.mouse;
            let m = match existing {
                Some(m) if world(lua)?.d().exists(m) => m,
                _ => {
                    let m = create_any(lua, "PlayerMouse")?;
                    world(lua)?.input.mouse = Some(m);
                    m
                }
            };
            one(inst_value(lua, m)?)
        }
        "GetNetworkPing" => one(Value::Number(world(lua)?.network_ping)),
        "DistanceFromCharacter" => {
            let p = vec3_arg(args, 1, "DistanceFromCharacter")?;
            let at = character_root(world(lua)?.d(), this);
            one(Value::Number(
                at.map(|a| (a - p).length() as f64).unwrap_or(0.0),
            ))
        }
        "JSONEncode" => {
            one(Value::String(lua.create_string(json_encode(lua, &arg(args, 1))?)?))
        }
        "JSONDecode" => {
            let s = arg_str(args, 1, "string")?;
            let j: serde_json::Value =
                serde_json::from_str(&s).map_err(|_| rt_err("Can't parse JSON"))?;
            one(from_json(lua, &j)?)
        }
        "GenerateGUID" => {
            let g = guid();
            let wrap = !matches!(arg(args, 1), Value::Boolean(false));
            one(Value::String(lua.create_string(if wrap {
                g
            } else {
                g.trim_matches(['{', '}']).to_string()
            })?))
        }
        "UrlEncode" => {
            let v = arg(args, 1);
            let bytes: Vec<u8> = match &v {
                Value::String(s) => s.as_bytes().to_vec(),
                _ => cast_string_param(lua, &v, 1, true)?.into_bytes(),
            };
            let mut enc = String::with_capacity(bytes.len());
            for b in bytes {
                if b.is_ascii_alphanumeric() {
                    enc.push(b as char);
                } else {
                    use std::fmt::Write;
                    let _ = write!(enc, "%{b:02X}");
                }
            }
            one(Value::String(lua.create_string(enc)?))
        }
        "GetMouseLocation" => {
            let xy = world(lua)?.input.mouse_xy;
            one(Value::UserData(
                lua.create_userdata(LVector2(glam::Vec2::new(xy[0], xy[1])))?,
            ))
        }
        "IsMouseButtonPressed" => {
            let down = opt_ud::<LEnumItem>(&arg(args, 1))
                .filter(|e| e.enum_type == "UserInputType")
                .and_then(|e| match e.name.as_str() {
                    "MouseButton1" => Some(0),
                    "MouseButton2" => Some(1),
                    "MouseButton3" => Some(2),
                    _ => None,
                })
                .map(|i| world(lua).map(|w| w.input.mouse_buttons[i]).unwrap_or(false))
                .unwrap_or(false);
            one(Value::Boolean(down))
        }
        "GetKeysPressed" => {
            let mut keys: Vec<String> = world(lua)?.keys_down.iter().cloned().collect();
            keys.sort();
            let out = lua.create_table_with_capacity(keys.len(), 0)?;
            let make: Function = lua.globals().get("__rs_input_object")?;
            for (i, k) in keys.into_iter().enumerate() {
                let io: Value = make.call(("Begin", "Keyboard", k, 0.0f64, 0.0f64, 0.0f64))?;
                out.raw_set(i + 1, io)?;
            }
            one(Value::Table(out))
        }
        "RemoveDefaultLoadingScreen" => none(),
        "RegisterKeyframeSequence" | "RegisterActiveKeyframeSequence" => {
            // A temporary content id for the sequence (Studio hands out a hash id).
            let seq = opt_inst(&arg(args, 1))
                .ok_or_else(|| rt_err(format!("{name}: KeyframeSequence expected")))?;
            let id = format!("rbxtemp://{}", sound_key_of(seq));
            one(Value::String(lua.create_string(id)?))
        }
        "GetKeyframeSequenceAsync" => {
            let v = arg(args, 1);
            let id_str = match &v {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                Value::String(s) => s.to_str()?.to_string(),
                other => {
                    return Err(rt_err(format!(
                        "Unable to cast {} to ContentId",
                        cast_type_name(other)
                    )));
                }
            };
            if let Ok(validator) = lua.globals().get::<mlua::Function>("__rs_validate_anim_id") {
                validator.call::<Value>((id_str.as_str(), false))?;
            }
            let r = create_any(lua, "KeyframeSequence")?;
            one(inst_value(lua, r)?)
        }
        "CreateMeshPartAsync" => {
            // A MeshPart showing the mesh, sized to the mesh's own bounds.
            // A Content: a URI, or an EditableMesh (editable.rs snapshots it
            // as a generated mesh, sized to its bounds).
            let on_insert = inst_meta(lua, this)?.0 == "InsertService";
            let mut editable_size = None;
            // (an EditableMesh source: linked to the part, skinned when boned)
            let mut editable_src: Option<rbx_dom_weak::types::Content> = None;
            let content = match arg(args, 1) {
                Value::String(s) => s.to_str()?.to_string(),
                Value::Nil if on_insert => return Err(rt_err("Argument 1 missing or nil")),
                other if on_insert => {
                    return Err(rt_err(format!(
                        "Unable to cast {} to ContentId",
                        cast_type_name(&other)
                    )));
                }
                Value::Number(n) => format!("rbxassetid://{}", n as u64),
                Value::Integer(n) => format!("rbxassetid://{}", n as u64),
                v => match opt_ud::<super::editable::LContent>(&v) {
                    Some(c) => match super::editable::mesh_part_source(&c.0) {
                        Some(r) => {
                            let (id, size) = r?;
                            editable_size = Some(size);
                            editable_src = Some(c.0.clone());
                            id
                        }
                        None => c.0.as_uri().map(str::to_string).ok_or_else(|| rt_err("CreateMeshPartAsync: empty Content"))?,
                    },
                    None => return Err(rt_err("CreateMeshPartAsync: mesh id expected")),
                },
            };
            // Parse the mesh bytes once (for bounds, skinning, and CSGPHS v8 collision config).
            let parsed_mesh = rustudio_core::assets::generated(&content)
                .map(|b| (*b).clone())
                .or_else(|| {
                    rustudio_core::assets::asset_ref(&content)
                        .and_then(|a| rustudio_core::assets::local_asset_path(a.id))
                        .and_then(|p| std::fs::read(p).ok())
                })
                // Else any content (place-local files, cache, download):
                // Studio's call yields until the mesh is in.
                .or_else(|| rustudio_core::assets::content_blocking(&content).ok().map(|b| b.to_vec()))
                .and_then(|b| rustudio_core::mesh::parse(&b).ok());
            let size = editable_size.unwrap_or_else(|| {
                parsed_mesh
                    .as_ref()
                    .map(|m| (m.max - m.min).max(Vec3::splat(0.05)))
                    .unwrap_or(Vec3::ONE)
            });
            // AssetService takes an options table (CollisionFidelity,
            // RenderFidelity); InsertService the two enums in turn (API dump).
            let opts = arg(args, 2);
            let fidelity = |key: &str| -> Option<u32> {
                opt_ud::<LEnumItem>(&ud_value(&opts, key)).map(|e| e.value)
            };
            let (collision, render) = match opt_ud::<LEnumItem>(&opts) {
                Some(c) => (Some(c.value), opt_ud::<LEnumItem>(&arg(args, 3)).map(|e| e.value)),
                None => (fidelity("CollisionFidelity"), fidelity("RenderFidelity")),
            };
            let coll_fid = collision.unwrap_or(rustudio_physics::physics_mesh::FIDELITY_DEFAULT);
            let physical_config = if coll_fid == rustudio_physics::physics_mesh::FIDELITY_BOX {
                Some(rustudio_physics::physics_mesh::build_box_physical_config(size))
            } else {
                // On single-threaded wasm32, bake fast single-hull PhysicalConfigData
                // inline, but skip slow V-HACD for Default/Precise so anchored parts
                // use instant, triangle-exact `col::trimesh` in physics.rs.
                #[cfg(target_arch = "wasm32")]
                let compute_cfg = coll_fid == rustudio_physics::physics_mesh::FIDELITY_HULL;
                #[cfg(not(target_arch = "wasm32"))]
                let compute_cfg = true;
                compute_cfg
                    .then(|| {
                        // Reuse collision.rs's background-decomposed & disk-cached unit
                        // hulls when ready so CreateMeshPartAsync never re-runs V-HACD
                        // synchronously on the Lua thread.
                        let cached_hulls = if editable_src.is_none() {
                            match rustudio_physics::collision::hulls(&content, coll_fid) {
                                rustudio_physics::collision::Lookup::Ready(h) => Some(h),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some(h) = cached_hulls {
                            Some(rustudio_physics::physics_mesh::build_physical_config_from_hulls(
                                &h, size, coll_fid,
                            ))
                        } else {
                            parsed_mesh
                                .as_ref()
                                .map(|m| rustudio_physics::physics_mesh::build_physical_config(&m.positions, size, coll_fid))
                        }
                    })
                    .flatten()
            };
            let skinned = match &editable_src {
                Some(c) => super::editable::content_skinned(c),
                None => parsed_mesh.as_ref().is_some_and(|m| m.skin.is_some()),
            };
            let mesh_content = editable_src
                .clone()
                .unwrap_or_else(|| rbx_dom_weak::types::Content::from_uri(content.clone()));
            let r = create_any(lua, "MeshPart")?;
            {
                let mut w = world(lua)?;
                if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
                    i.properties
                        .insert(ustr("MeshId"), Variant::ContentId(content.clone().into()));
                    i.properties
                        .insert(ustr("MeshContent"), Variant::Content(mesh_content));
                    i.properties.insert(
                        ustr("Size"),
                        Variant::Vector3(Vector3::new(size.x, size.y, size.z)),
                    );
                    i.properties.insert(
                        ustr("MeshSize"),
                        Variant::Vector3(Vector3::new(size.x, size.y, size.z)),
                    );
                    i.properties.insert(
                        ustr("InitialSize"),
                        Variant::Vector3(Vector3::new(size.x, size.y, size.z)),
                    );
                    i.properties.insert(ustr("HasSkinnedMesh"), Variant::Bool(skinned));
                    if let Some(c) = collision {
                        i.properties.insert(
                            ustr("CollisionFidelity"),
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(c)),
                        );
                    }
                    if let Some(c) = render {
                        i.properties.insert(
                            ustr("RenderFidelity"),
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(c)),
                        );
                    }
                    if let Some(cfg) = &physical_config {
                        for (k, v) in cfg.dom_properties() {
                            i.properties.insert(k, v);
                        }
                    }
                }
            }
            if let Some(c) = &editable_src {
                super::editable::link(c, r, &content);
            }
            one(inst_value(lua, r)?)
        }
        "GetHumanoidDescriptionFromUserId" => {
            let uid = num(&arg(args, 1)).unwrap_or(-1.0);
            one(inst_value(lua, description_from_user_id(lua, uid)?)?)
        }
        "GetHumanoidDescriptionFromOutfitId" => {
            let oid = num(&arg(args, 1)).unwrap_or(-1.0);
            let r = create_any(lua, "HumanoidDescription")?;
            #[cfg(not(target_arch = "wasm32"))]
            if oid >= 1.0 {
                let outfit_id = oid as u64;
                let worn = crate::runtime::outside_budget(lua, || {
                    let info = crate::runtime::domains::avatar::web::fetch_outfit_avatar_cached(outfit_id)?;
                    Some(WornDescription::from_info(&info))
                });
                if let Some(worn) = worn {
                    let mut w = world(lua)?;
                    w.desc_rig.insert(r, worn.r15);
                    let d = w.dm();
                    let col = |v: [u8; 3]| Variant::Color3(rbx_types::Color3::new(v[0] as f32 / 255.0, v[1] as f32 / 255.0, v[2] as f32 / 255.0));
                    if let Some(i) = d.dom.get_by_ref_mut(r) {
                        for (k, v) in ["HeadColor", "TorsoColor", "LeftArmColor", "RightArmColor", "LeftLegColor", "RightLegColor"].into_iter().zip(worn.colors) {
                            i.properties.insert(ustr(k), col(v));
                        }
                        for (k, v) in worn.scales {
                            i.properties.insert(ustr(k), Variant::Float32(v));
                        }
                        let mut lists: Vec<(&'static str, Vec<String>)> = Vec::new();
                        let mut acc_blob: Vec<serde_json::Value> = Vec::new();
                        for (kind, id, meta) in &worn.items {
                            if let Some(p) = description_prop(kind) {
                                i.properties.insert(ustr(p), Variant::Int64(*id as i64));
                            } else {
                                if let Some(p) = accessory_prop(kind) {
                                    match lists.iter_mut().find(|(q, _)| *q == p) {
                                        Some((_, ids)) => ids.push(id.to_string()),
                                        None => lists.push((p, vec![id.to_string()])),
                                    }
                                }
                                if let Some((ty, layered)) = accessory_type_info(kind) {
                                    let entry = crate::runtime::domains::avatar::desc::Acc {
                                        asset_id: *id as i64,
                                        ty: ty.to_string(),
                                        layered,
                                        order: meta.order,
                                        puffiness: meta.puffiness,
                                        pos: meta.position,
                                        rot: meta.rotation,
                                        scale: meta.scale,
                                    };
                                    acc_blob.push(entry.to_json());
                                }
                            }
                        }
                        for (p, ids) in lists {
                            i.properties.insert(ustr(p), Variant::String(ids.join(",")));
                        }
                        if !acc_blob.is_empty() {
                            i.properties.insert(
                                ustr("AccessoryBlob"),
                                Variant::String(serde_json::Value::Array(acc_blob).to_string()),
                            );
                        }
                    }
                    d.mark_tree(r);
                }
            }
            one(inst_value(lua, r)?)
        }
        "CreateHumanoidModelFromDescription" | "CreateHumanoidModelFromUserId" => {
            // FromUserId is the model of the user's description, rigged as
            // their avatar is (Studio: CreateHumanoidModelFromUserId of an R6
            // account is byte for byte its R6 FromDescription model).
            let desc = if name == "CreateHumanoidModelFromDescription" {
                opt_inst(&arg(args, 1))
            } else {
                Some(description_from_user_id(lua, num(&arg(args, 1)).unwrap_or(-1.0))?)
            };
            let r15 = match arg(args, 2) {
                v @ Value::UserData(_) => opt_ud::<LEnumItem>(&v).is_none_or(|e| e.name != "R6"),
                _ if name == "CreateHumanoidModelFromUserId" => {
                    desc.and_then(|d| world(lua).ok()?.desc_rig.get(&d).copied()).unwrap_or(true)
                }
                _ => true,
            };
            let rig = if r15 {
                crate::rig::RigType::R15
            } else {
                crate::rig::RigType::R6
            };
            // The description's body colours and scales. A new
            // HumanoidDescription's colours are black: Studio's offline
            // lobby avatar (Place A, from Instance.new("HumanoidDescription")) has
            // every body part Color (0, 0, 0) (tools/fidelity place_a capture).
            let (colors, scales) = {
                let w = world(lua)?;
                let d = w.d();
                let color = |k: &str| match desc.and_then(|r| d.prop(r, k)) {
                    Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8),
                    Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
                    _ => [0, 0, 0],
                };
                let scale = |k: &str| match desc.and_then(|r| d.prop(r, k)) {
                    Some(Variant::Float32(v)) => v,
                    Some(Variant::Float64(v)) => v as f32,
                    _ => 1.0,
                };
                (
                    crate::rig::BodyColors {
                        head: color("HeadColor"),
                        torso: color("TorsoColor"),
                        left_arm: color("LeftArmColor"),
                        right_arm: color("RightArmColor"),
                        left_leg: color("LeftLegColor"),
                        right_leg: color("RightLegColor"),
                    },
                    crate::rig::Scales {
                        height: scale("HeightScale"),
                        width: scale("WidthScale"),
                        depth: scale("DepthScale"),
                        head: scale("HeadScale"),
                        body_type: match desc.and_then(|r| d.prop(r, "BodyTypeScale")) {
                            Some(Variant::Float32(v)) => v,
                            Some(Variant::Float64(v)) => v as f32,
                            _ => crate::rig::Scales::default().body_type,
                        },
                        proportion: match desc.and_then(|r| d.prop(r, "ProportionScale")) {
                            Some(Variant::Float32(v)) => v,
                            Some(Variant::Float64(v)) => v as f32,
                            _ => crate::rig::Scales::default().proportion,
                        },
                    },
                )
            };
            let (colors, scales) = if desc.is_some() {
                (colors, scales)
            } else {
                (Default::default(), Default::default())
            };
            // Roblox's rig has Status, Animator, (for R15) its 6 scale
            // NumberValues in Roblox order, and a cloned HumanoidDescription.
            let mut humanoid = InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_child(InstanceBuilder::new("Status").with_name("Status"))
                .with_child(InstanceBuilder::new("Animator").with_name("Animator"));
            if r15 {
                for (sname, sval) in [
                    ("BodyTypeScale", scales.body_type as f64),
                    ("BodyProportionScale", scales.proportion as f64),
                    ("BodyWidthScale", scales.width as f64),
                    ("BodyHeightScale", scales.height as f64),
                    ("BodyDepthScale", scales.depth as f64),
                    ("HeadScale", scales.head as f64),
                ] {
                    humanoid = humanoid.with_child(
                        InstanceBuilder::new("NumberValue")
                            .with_name(sname)
                            .with_property("Value", Variant::Float64(sval)),
                    );
                }
            }
            let r = crate::rig::insert_character_unscaled(
                &mut world(lua)?.dm().dom,
                Ref::none(),
                "Player",
                rig,
                &colors,
                &scales,
                humanoid,
            );
            if let Some(d) = desc {
                // Attach a clone of the description under Humanoid named "HumanoidDescription".
                {
                    let mut w = world(lua)?;
                    let doc = w.dm();
                    if let Some(hum) = doc.find_child(r, "Humanoid") {
                        let cloned = doc.dom.clone_within(d);
                        if let Some(ci) = doc.dom.get_by_ref_mut(cloned) {
                            ci.name = "HumanoidDescription".to_string();
                        }
                        doc.dom.transfer_within(cloned, hum);
                    }
                }
                let fit = crate::avatar::AvatarLook { scales, proportion: scales.proportion, body_type: scales.body_type, ..Default::default() };
                dress_body_from_description(lua, r, d, &fit)?;
            }
            {
                let mut w = world(lua)?;
                let do_upgrade = crate::rig::joint_upgrade(w.d());
                let dom = &mut w.dm().dom;
                let body: Vec<(Ref, bool)> = dom
                    .get_by_ref(r)
                    .map(|i| i.children().to_vec())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|c| {
                        let i = dom.get_by_ref(c)?;
                        rustudio_core::doc::is_a(&i.class, "BasePart").then(|| (c, crate::rig::studio_collides(&i.name, rig)))
                    })
                    .collect();
                for (c, on) in body {
                    if let Some(i) = dom.get_by_ref_mut(c) {
                        i.properties.insert(ustr("CanCollide"), Variant::Bool(on));
                        if i.class == "MeshPart" {
                            i.properties.insert(
                                ustr("CollisionFidelity"),
                                Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)),
                            );
                        }
                    }
                }
                if rig == crate::rig::RigType::R15 {
                    if do_upgrade {
                        crate::rig::upgrade_rig(dom, r);
                    }
                    crate::rig::apply_r15_scales(dom, r, &scales);
                }
            }
            // Its accessories, clothing and face by asset id.
            if let Some(d) = desc {
                dress_from_description(lua, r, d)?;
            }
            {
                let mut w = world(lua)?;
                let doc = w.dm();
                // Studio's models carry the Animate LocalScript (not Health),
                // placed before Body Colors.
                let bc = doc.find_named(r, "Body Colors");
                rustudio_core::default_scripts::insert_animate(doc, r, rig);
                if let Some(bc) = bc {
                    doc.dom.transfer_within(bc, r);
                }
                if rig == crate::rig::RigType::R6 {
                    // Studio's R6 model from a description: PrimaryPart Head.
                    if let Some(head) = doc.find_named(r, "Head") {
                        if let Some(m) = doc.dom.get_by_ref_mut(r) {
                            m.properties.insert(ustr("PrimaryPart"), Variant::Ref(head));
                        }
                    }
                }
            }
            one(inst_value(lua, r)?)
        }
        "GetLastInputType" => match LEnumItem::from_name("UserInputType", "Keyboard") {
            Some(i) => one(crate::ltypes::enum_value(lua, i)?),
            None => one(Value::Nil),
        },
        // The slots assigned by the Play session (GetNavigationGamepads is
        // handled in gui_input.luau so it respects SetNavigationGamepad).
        "GetConnectedGamepads" => {
            let n = world(lua)?.input.gamepad_mask();
            let t = lua.create_table()?;
            for i in (0..8).filter(|i| n & (1 << i) != 0) {
                if let Some(e) = LEnumItem::from_name("UserInputType", &format!("Gamepad{}", i + 1)) {
                    t.push(crate::ltypes::enum_value(lua, e)?)?;
                }
            }
            one(Value::Table(t))
        }
        "GetGamepadConnected" => {
            let n = world(lua)?.input.gamepad_mask();
            let slot = opt_ud::<LEnumItem>(&arg(args, 1))
                .and_then(|e| e.name.strip_prefix("Gamepad").and_then(|k| k.parse::<usize>().ok()));
            one(Value::Boolean(slot.is_some_and(|k| (1..=8).contains(&k) && n & (1 << (k - 1)) != 0)))
        }
        "FillBlock" | "FillBall" | "FillCylinder" | "FillWedge" | "FillRegion" | "Clear"
        | "ReplaceMaterial" | "SetMaterialColor" | "GetMaterialColor" | "WriteVoxels" | "ReadVoxels"
        | "WriteVoxelChannels" | "ReadVoxelChannels" | "CopyRegion" | "PasteRegion" | "CellCenterToWorld"
        | "CellCornerToWorld" | "WorldToCell" | "WorldToCellPreferSolid" | "WorldToCellPreferEmpty"
            if inst_meta(lua, this)?.0 == "Terrain" =>
        {
            terrain_call(lua, name, this, args)
        }
        "ConvertToSmooth"
            if matches!(inst_meta(lua, this)?.0.as_str(), "Terrain" | "TerrainRegion") =>
        {
            // Terrain and TerrainRegion are natively smooth (IsSmooth = true).
            none()
        }
        // StudioTestService:GetTestArgs: the arguments of a test run started
        // with ExecuteRunModeAsync / ExecutePlayModeAsync; a plain Play has
        // none (nil), which is what Place A's DevTest and Progression check for.
        "GetTestArgs" => none(),
        _ => {
            let class = inst_meta(lua, this)?.0;
            super::stubs::unimplemented_call(lua, this, &class, name, args)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared-walk helpers answer exactly as the per-ref walks they
    /// replace (`layout_ancestor_dirty`, `Document::is_ancestor`), in any
    /// order of asking, including refs outside the tree.
    #[test]
    fn ancestor_walk_helpers_match_the_per_ref_walks() {
        use rbx_dom_weak::InstanceBuilder;
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let a = d.dom.insert(root, InstanceBuilder::new("Folder"));
        let b = d.dom.insert(a, InstanceBuilder::new("Folder"));
        let c = d.dom.insert(b, InstanceBuilder::new("Frame"));
        let e = d.dom.insert(b, InstanceBuilder::new("Frame"));
        let f = d.dom.insert(root, InstanceBuilder::new("Folder"));
        let g = d.dom.insert(f, InstanceBuilder::new("Frame"));
        let gone = d.dom.insert(g, InstanceBuilder::new("Frame"));
        d.dom.destroy(gone);
        let all = [c, e, g, b, a, f, root, gone, Ref::none()];
        for roots in [vec![], vec![b], vec![f, c], vec![root], vec![gone]] {
            let set: rustc_hash::FxHashSet<Ref> = roots.iter().copied().collect();
            let mut memo = AncestorDirty::default();
            for &r in all.iter().chain(all.iter().rev()) {
                assert_eq!(memo.check(&d, &set, r), layout_ancestor_dirty(&d, &set, r), "{r:?} under {roots:?}");
            }
            let above = strict_ancestors(&d, roots.iter().copied());
            for &r in &all {
                assert_eq!(above.contains(&r), roots.iter().any(|x| d.is_ancestor(r, *x)), "{r:?} above {roots:?}");
            }
            let under = under_roots(&d, &set, usize::MAX).expect("no limit");
            for &r in &all {
                assert_eq!(under.contains(&r), layout_ancestor_dirty(&d, &set, r), "{r:?} under {roots:?}");
            }
        }
        // Past its limit it gives up (the caller walks upward instead).
        let set: rustc_hash::FxHashSet<Ref> = [root].into_iter().collect();
        assert!(under_roots(&d, &set, 3).is_none());
    }

    // The native GetDescendants gives the same Instances, in the same
    // breadth-first order, as walking GetChildren; empty and one-element
    // lists too, and a fresh table each call.
    // HttpService:JSONEncode/JSONDecode as Studio 0.748 answers them (each
    // expected string was read back from Studio's execute_luau). An FPS
    // framework JSON-encodes weapon stats holding Vector3s/CFrames on every
    // equip: Studio writes null there, an error aborted the equip.
    #[test]
    fn json_encode_matches_studio() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local H = game:GetService("HttpService")
            local function e(v) return H:JSONEncode(v) end
            local function eq(a, b) assert(a == b, tostring(a) .. " ~= " .. tostring(b)) end
            eq(e({Vector3.new(1, 2, 3)}), "[null]")
            eq(e({a = Vector3.new(1, 2, 3), b = 1}), '{"a":null,"b":1}')
            eq(e({a = CFrame.new()}), '{"a":null}')
            eq(e({a = Color3.new(1, 0, 0)}), '{"a":null}')
            eq(e({a = Enum.Material.Plastic}), '{"a":null}')
            eq(e({a = workspace}), '{"a":null}')
            eq(e({a = print}), '{"a":null}')
            eq(e({a = coroutine.create(print)}), '{"a":null}')
            eq(e({a = vector.create(1, 2, 3)}), '{"a":null}')
            eq(e(Vector3.new(1, 2, 3)), "null")
            eq(e(nil), "null")
            eq(e({a = 0/0}), '{"a":{"m":null,"t":"numeric","v":"nan"}}')
            eq(e({math.huge, -math.huge}),
                '[{"m":null,"t":"numeric","v":"inf"},{"m":null,"t":"numeric","v":"-inf"}]')
            eq(e({a = buffer.create(2)}), '{"a":{"m":null,"t":"buffer","base64":"AAA="}}')
            eq(e({1, 2, a = 3}), "[1,2]")
            eq(e({1, nil, 3}), "[1,null,3]")
            eq(e({[1.5] = 1}), '{"1":1}')
            eq(e({[2.7] = 1}), '{"2":1}')
            eq(e({}), "[]")
            eq(e({a = {}}), '{"a":[]}')
            eq(e("hi\n\"/é"), '"hi\\n\\"/é"')
            eq(e({1e15, 1e16, 123456789012, 0.1, -0}), "[1000000000000000,10000000000000000,123456789012,0.1,-0]")
            eq(e({1/3, 1e300, 1e-7, 2^53, 2^63, -1.5, 123.456, 1e20, 1e21, 5e-324}),
                "[0.3333333333333333,1e300,1e-7,9007199254740992,9223372036854776000,-1.5,123.456,100000000000000000000,1e21,5e-324]")
            local k = {}
            eq(e({[k] = 1}), '{"<Table> (' .. tostring(k) .. ')":1}')
            eq(e({[Vector3.new(1, 2, 3)] = 1}), '{"<Vector3> (1, 2, 3)":1}')
            eq(e({[workspace] = 1}), '{"<Instance> (Workspace)":1}')
            eq(e({[print] = 1}), '{"<Function> (' .. tostring(print) .. ')":1}')
            local s2 = {x = 1}
            eq(e({s2, s2}), '[{"x":1},{"x":1}]')
            local ok, err = pcall(e, {[true] = 1, x = 2})
            assert(not ok and string.find(err, "Invalid table key type used", 1, true), err)
            local c = {} c.self = c
            ok, err = pcall(e, c)
            assert(not ok and string.find(err, "tables cannot be cyclic", 1, true), err)
            local shared = {1}
            eq(e({a = shared, b = shared}), '{"a":[1],"b":[1]}')
            -- tagged values decode back
            local d = H:JSONDecode('{"a":{"m":null,"t":"numeric","v":"nan"},"b":{"m":null,"t":"numeric","v":"-inf"}}')
            assert(d.a ~= d.a and d.b == -math.huge)
            local b = H:JSONDecode('{"m":null,"t":"buffer","base64":"AAA="}')
            assert(typeof(b) == "buffer" and buffer.len(b) == 2)
            -- zbase64: zstd frame of "hello" (content size recorded)
            local z = H:JSONDecode('{"m":null,"t":"buffer","zbase64":"KLUv/SAFKQAAaGVsbG8="}')
            assert(typeof(z) == "buffer" and buffer.tostring(z) == "hello", typeof(z))
            local enc = game:GetService("EncodingService")
            local big = buffer.fromstring(string.rep("abc", 5000))
            local zz = enc:CompressBuffer(big, Enum.CompressionAlgorithm.Zstd, 3)
            local round = H:JSONDecode(`\{"m":null,"t":"buffer","zbase64":"{buffer.tostring(enc:Base64Encode(zz))}"}`)
            assert(buffer.tostring(round) == string.rep("abc", 5000))
            local arr = H:JSONDecode("[1,null,3]")
            assert(arr[1] == 1 and arr[2] == nil and arr[3] == 3)
            ok, err = pcall(H.JSONDecode, H, "{a:1}")
            assert(not ok and string.find(err, "Can't parse JSON", 1, true), err)
        "#).exec().unwrap();
    }

    #[test]
    fn cached_joint_assembly_poses_before_luau_reads_it() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua.load(include_str!("../../../tools/parity_probe/joint_offsets/cached_assembly.luau"))
            .exec().unwrap();
    }

    // A script's CFrame write moves the part's whole assembly at once, as
    // Studio 0.748's Play does (each expected position read back from
    // Studio's execute_luau on a client). An FPS view model sets its
    // AnimBase from the camera and reads the Grip / AimPart it carries in
    // the same frame to aim down the sights.
    #[test]
    fn cframe_write_carries_the_assembly_like_studio() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local f = Instance.new("Folder") f.Parent = workspace
            local function mk(anch, parent)
                local p = Instance.new("Part") p.Anchored = anch p.Size = Vector3.one p.Parent = parent or f
                return p
            end
            local function weld(a, b, cls)
                local w = Instance.new(cls or "Weld") w.Part0 = a w.Part1 = b
                if w:IsA("JointInstance") then w.C0 = CFrame.new(0, 0, -2) end
                w.Parent = a
                return w
            end
            local function near(p, x, y, z, what)
                local v = p.Position
                assert((v - Vector3.new(x, y, z)).Magnitude < 1e-3, what .. ": " .. tostring(v))
            end
            -- anchored root, welded child: the child follows a move and a turn
            local a = mk(true) a.CFrame = CFrame.new(0, 100, 0)
            local b = mk(false) b.CFrame = CFrame.new(0, 100, -2) weld(a, b)
            a.CFrame = CFrame.new(10, 100, 0)
            near(b, 10, 100, -2, "weld follows")
            a.CFrame = CFrame.new(10, 100, 0) * CFrame.Angles(0, math.rad(90), 0)
            near(b, 8, 100, 0, "weld turns")
            -- a chain through a Motor6D and a Weld
            local e = mk(true) e.CFrame = CFrame.new(0, 300, 0)
            local g = mk(false) g.CFrame = CFrame.new(1, 300, 0)
            local h = mk(false) h.CFrame = CFrame.new(1, 300, -3)
            local m1 = Instance.new("Motor6D") m1.Part0 = e m1.Part1 = g m1.C0 = CFrame.new(1, 0, 0) m1.Parent = e
            local m2 = Instance.new("Weld") m2.Part0 = g m2.Part1 = h m2.C0 = CFrame.new(0, 0, -3) m2.Parent = g
            e.CFrame = CFrame.new(0, 300, 0) * CFrame.Angles(0, math.rad(90), 0)
            near(h, -3, 300, -1, "chain")
            -- two Anchored parts welded: separate assemblies
            local a1 = mk(true) a1.CFrame = CFrame.new(0, 110, 0)
            local b1 = mk(true) b1.CFrame = CFrame.new(0, 110, -2) weld(a1, b1)
            a1.CFrame = CFrame.new(10, 110, 0)
            near(b1, 0, 110, -2, "anchored pair")
            -- moving the unanchored child moves the anchored root too
            local a2 = mk(true) a2.CFrame = CFrame.new(0, 120, 0)
            local b2 = mk(false) b2.CFrame = CFrame.new(0, 120, -2) weld(a2, b2, "Motor6D")
            b2.CFrame = CFrame.new(9, 120, -2)
            near(a2, 9, 120, 0, "root follows the child")
            -- a disabled weld joins nothing
            local a3 = mk(true) a3.CFrame = CFrame.new(0, 130, 0)
            local b3 = mk(false) b3.CFrame = CFrame.new(0, 130, -2)
            weld(a3, b3).Enabled = false
            a3.CFrame = CFrame.new(10, 130, 0)
            near(b3, 0, 130, -2, "disabled")
            -- Position and Orientation move only the part itself
            local a4 = mk(true) a4.CFrame = CFrame.new(0, 140, 0)
            local b4 = mk(false) b4.CFrame = CFrame.new(0, 140, -2) weld(a4, b4)
            a4.Position = Vector3.new(7, 140, 0)
            a4.Orientation = Vector3.new(0, 90, 0)
            near(b4, 0, 140, -2, "Position / Orientation")
            -- a WeldConstraint carries too
            local a6 = mk(true) a6.CFrame = CFrame.new(0, 150, 0)
            local b6 = mk(false) b6.CFrame = CFrame.new(0, 150, -3) weld(a6, b6, "WeldConstraint")
            a6.CFrame = CFrame.new(4, 150, 0)
            near(b6, 4, 150, -3, "WeldConstraint")
            -- an unanchored part between two Anchored ones stays
            local a10 = mk(true) a10.CFrame = CFrame.new(0, 190, 0)
            local b10 = mk(false) b10.CFrame = CFrame.new(0, 190, -2) weld(a10, b10)
            local c10 = mk(true) c10.CFrame = CFrame.new(0, 190, -4) weld(b10, c10)
            a10.CFrame = CFrame.new(1, 190, 0)
            near(b10, 0, 190, -2, "two anchors") near(c10, 0, 190, -4, "two anchors")
            -- outside Workspace nothing is joined
            local m = Instance.new("Model")
            local a8 = mk(true, m) a8.CFrame = CFrame.new(0, 170, 0)
            local b8 = mk(false, m) weld(a8, b8)
            a8.CFrame = CFrame.new(3, 170, 0)
            near(b8, 0, 0, 0, "outside Workspace")
            -- a part's PivotTo carries like its CFrame
            local a9 = mk(true) a9.CFrame = CFrame.new(0, 180, 0)
            local b9 = mk(false) b9.CFrame = CFrame.new(0, 180, -2) weld(a9, b9)
            a9:PivotTo(CFrame.new(2, 180, 0))
            near(b9, 2, 180, -2, "PivotTo")
        "#).exec().unwrap();
    }

    #[test]
    fn get_model_cframe_returns_bounding_box_center_not_primary_part_pos() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local tree = Instance.new("Model", workspace)
            local base = Instance.new("Part", tree)
            base.Name = "Base"
            base.Size = Vector3.new(2, 1, 2)
            base.CFrame = CFrame.new(0, 0.5, 0)
            local canopy = Instance.new("Part", tree)
            canopy.Name = "Canopy"
            canopy.Size = Vector3.new(10, 6, 10)
            canopy.CFrame = CFrame.new(0, 13, 0)
            tree.PrimaryPart = base

            -- Total Y span is [0, 16] => center Y = 8, extents Y = 16 (even though PrimaryPart is at Y = 0.5).
            local cf = tree:GetModelCFrame()
            local ext = tree:GetExtentsSize()
            local bcf, bsz = tree:GetBoundingBox()
            assert(math.abs(cf.Position.Y - 8) < 1e-3, "GetModelCFrame Y=" .. tostring(cf.Position.Y))
            assert(math.abs(ext.Y - 16) < 1e-3, "GetExtentsSize Y=" .. tostring(ext.Y))
            assert(math.abs(bcf.Position.Y - 8) < 1e-3, "GetBoundingBox Y=" .. tostring(bcf.Position.Y))
            assert(math.abs(bsz.Y - 16) < 1e-3, "GetBoundingBox size Y=" .. tostring(bsz.Y))
        "#).exec().unwrap();
    }

    #[test]
    fn get_descendants_matches_a_children_walk() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local root = Instance.new("Model", workspace)
            local function grow(p, depth)
                for i = 1, 3 do
                    local c = Instance.new(i == 2 and "Part" or "Folder", p)
                    c.Name = p.Name .. "." .. i
                    if depth > 0 then grow(c, depth - 1) end
                end
            end
            grow(root, 3)
            local function walk(p)
                local out = {}
                local function visit(node)
                    for _, c in ipairs(node:GetChildren()) do
                        out[#out + 1] = c
                        visit(c)
                    end
                end
                visit(p)
                return out
            end
            local d, w = root:GetDescendants(), walk(root)
            assert(#d == #w and #d == 120, "count " .. #d .. " vs " .. #w)
            for i = 1, #d do assert(rawequal(d[i], w[i]), "element " .. i) end
            local leaf = Instance.new("Folder", workspace)
            assert(#leaf:GetDescendants() == 0)
            local one = Instance.new("Part", leaf)
            local d1 = leaf:GetDescendants()
            assert(#d1 == 1 and rawequal(d1[1], one))
            d1[1] = nil
            assert(rawequal(leaf:GetDescendants()[1], one), "a fresh table each call")
        "#).exec().unwrap();
    }

    #[test]
    fn same_script_layout_reads_match_studio() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Edit);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();

        let fixture = include_str!("../../../checks/gui-midscript/probe.luau")
            .replace("task.wait(0.12)", "");
        let script = format!(
            "local out = {{}}\nlocal function print(s) table.insert(out, s) end\n{fixture}\nreturn table.concat(out, '\\n')"
        );
        let actual: String = rt.lua.load(&script).eval().unwrap();
        let snapshots = |s: &str| -> Vec<String> {
            s.lines()
                .filter(|line| !line.split('|').nth(1).unwrap_or_default().ends_with("frame"))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(snapshots(&actual), snapshots(include_str!("../../../checks/gui-midscript/studio-edit.txt")));
    }

    /// A Play client on a simulated device (Device Simulator), its view the
    /// device's safe area.
    fn device_client(id: &str, portrait: bool) -> Runtime {
        let mut d = Document::new_place();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let p = d.dom.insert(players, rbx_dom_weak::InstanceBuilder::new("Player").with_name("Local"));
        d.dom.insert(p, rbx_dom_weak::InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        set_device(&rt, Some(id), portrait);
        rt
    }

    /// What `Game::device_input` hands the client: iPhone 14's numbers are
    /// Studio's (measurements: 1914x718 panel, Fit to window).
    fn set_device(rt: &Runtime, id: Option<&str>, portrait: bool) {
        let mut w = world(&rt.lua).unwrap();
        let Some(d) = id.and_then(rustudio_core::devices::preset) else {
            w.input.device = DeviceInput::default();
            w.input.view_size = [1914.0, 718.0];
            return;
        };
        let o = if portrait { rustudio_core::devices::Orientation::Portrait } else { rustudio_core::devices::Orientation::Landscape };
        let [pw, ph] = d.points(o);
        let screen = [pw as f32 - 1.0, if d.id == "xbox" { ph as f32 } else { ph as f32 - 1.0 }];
        let s = d.safe_insets(o);
        w.input.view_size = [screen[0] - s.left - s.right, screen[1] - s.top - s.bottom];
        w.input.device = DeviceInput {
            flags: d.flags(),
            portrait,
            screen,
            safe: [s.left, s.top, s.right, s.bottom],
            display_size: d.display_size,
            simulated: true,
            flip: false,
            id: {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                d.id.hash(&mut h);
                h.finish() | 1
            },
            own_pad: d.native_gamepad(),
        };
    }

    #[test]
    fn simulated_devices_report_their_flags() {
        let rt = device_client("iphone_14", false);
        rt.lua.load(r#"
            local U = game:GetService("UserInputService"); local G = game:GetService("GuiService")
            assert(U.TouchEnabled and not U.KeyboardEnabled and not U.MouseEnabled and not U.GamepadEnabled)
            assert(U.PreferredInput == Enum.PreferredInput.Touch and not G:IsTenFootInterface())
        "#).exec().unwrap();
        set_device(&rt, Some("xbox"), false);
        rt.lua.load(r#"
            local U = game:GetService("UserInputService"); local G = game:GetService("GuiService")
            assert(U.GamepadEnabled and not U.TouchEnabled and U.PreferredInput == Enum.PreferredInput.Gamepad)
            assert(G:IsTenFootInterface())
        "#).exec().unwrap();
        set_device(&rt, None, false);
        rt.lua.load(r#"
            local U = game:GetService("UserInputService"); local G = game:GetService("GuiService")
            assert(U.KeyboardEnabled and U.MouseEnabled and not U.TouchEnabled and not U.GamepadEnabled)
            assert(U.PreferredInput == Enum.PreferredInput.KeyboardAndMouse and not G:IsTenFootInterface())
        "#).exec().unwrap();
    }

    #[test]
    fn screen_insets_follow_the_safe_area() {
        // every number: Studio's Play, measurements "Per-device probe"
        let rt = device_client("iphone_14", false);
        let probe = r#"
            local G = game:GetService("GuiService")
            local function gui(insets)
                local g = Instance.new("ScreenGui")
                g.ScreenInsets = insets
                g.Parent = workspace
                return g
            end
            local function box(g) return {g.AbsolutePosition.X, g.AbsolutePosition.Y, g.AbsoluteSize.X, g.AbsoluteSize.Y} end
            local function same(a, b, what)
                for i = 1, 4 do assert(a[i] == b[i], what .. ": " .. table.concat(a, ",")) end
            end
            local function rect(r) return {r.Min.X, r.Min.Y, r.Max.X, r.Max.Y} end
            same(box(gui(Enum.ScreenInsets.None)), EXPECT.none, "None")
            same(box(gui(Enum.ScreenInsets.DeviceSafeInsets)), EXPECT.device, "DeviceSafeInsets")
            same(box(gui(Enum.ScreenInsets.CoreUISafeInsets)), EXPECT.core, "CoreUISafeInsets")
            same(rect(G:GetInsetArea(Enum.ScreenInsets.None)), EXPECT.area_none, "GetInsetArea None")
            same(rect(G:GetInsetArea(Enum.ScreenInsets.DeviceSafeInsets)), EXPECT.area_device, "GetInsetArea DeviceSafeInsets")
            same(rect(G:GetInsetArea(Enum.ScreenInsets.CoreUISafeInsets)), EXPECT.area_core, "GetInsetArea CoreUISafeInsets")
            local a, b = G:GetGuiInset()
            assert(a == Vector2.new(0, 58) and b == Vector2.zero)
            assert(G.TopbarInset.Max == EXPECT.bar_max, tostring(G.TopbarInset.Max))
        "#;
        rt.lua.load(r#"EXPECT = { none = {-47, -58, 843, 389}, device = {0, -58, 749, 389}, core = {0, 0, 749, 331},
            area_none = {-47, -58, 796, 331}, area_device = {0, -58, 749, 331}, area_core = {0, 0, 749, 331},
            bar_max = Vector2.new(749, 58) }"#).exec().unwrap();
        rt.lua.load(probe).exec().unwrap();
        let rt = device_client("iphone_14", true);
        rt.lua.load(r#"EXPECT = { none = {0, -105, 389, 843}, device = {0, -58, 389, 762}, core = {0, 0, 389, 704},
            area_none = {0, -105, 389, 738}, area_device = {0, -58, 389, 704}, area_core = {0, 0, 389, 704},
            bar_max = Vector2.new(389, 58) }"#).exec().unwrap();
        rt.lua.load(probe).exec().unwrap();
    }

    #[test]
    fn viewport_points_use_the_whole_screen() {
        // measured, iPhone 14 portrait, FieldOfView 70 (Studio's Play)
        let rt = device_client("iphone_14", true);
        rt.lua.load(r#"
            local cam = workspace.CurrentCamera
            cam.FieldOfView = 70
            cam.CFrame = CFrame.new()
            local v = cam:WorldToViewportPoint(Vector3.new(0, 0, -50))
            assert(math.abs(v.X - 194.5) < 0.01 and math.abs(v.Y - 374.5) < 0.01, tostring(v))
            local s = cam:WorldToScreenPoint(Vector3.new(0, 0, -50))
            assert(math.abs(s.Y - 316.5) < 0.01, tostring(s))
            local up = cam:WorldToViewportPoint(Vector3.new(0, 10, -50))
            assert(math.abs(up.Y - 254.11) < 0.05, tostring(up))
            local ray = cam:ViewportPointToRay(194.5, 374.5)
            assert(ray.Direction:Dot(cam.CFrame.LookVector) > 0.99999, tostring(ray.Direction))
        "#).exec().unwrap();
    }

    #[test]
    fn orientation_and_display_size_follow_the_device() {
        let check = |rt: &Runtime, orient: &str, size: &str| {
            rt.lua.load(format!(r#"
                local pg = game:GetService("Players"):FindFirstChildOfClass("Player").PlayerGui
                assert(pg.CurrentScreenOrientation == Enum.ScreenOrientation.{orient}, tostring(pg.CurrentScreenOrientation))
                local s = game:GetService("GuiService").ViewportDisplaySize
                assert(s == Enum.DisplaySize.{size}, tostring(s))
            "#)).exec().unwrap();
        };
        let rt = device_client("iphone_14", false);
        check(&rt, "LandscapeRight", "Small"); // measured: Studio's landscape is LandscapeRight
        set_device(&rt, Some("iphone_14"), true);
        check(&rt, "Portrait", "Small");
        set_device(&rt, Some("xbox"), false);
        check(&rt, "LandscapeRight", "Large");
        set_device(&rt, None, false);
        check(&rt, "LandscapeLeft", "Medium"); // no device: unchanged
    }

    #[test]
    fn device_switch_fires_in_studios_order() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        set_device(&rt, None, false);
        let lua = &rt.lua;
        lua.load(r#"
            log, lastInput = {}, 0
            local U = game:GetService("UserInputService")
            for _, p in {"MouseEnabled", "KeyboardEnabled", "TouchEnabled", "GamepadEnabled", "PreferredInput"} do
                U:GetPropertyChangedSignal(p):Connect(function() table.insert(log, p) end)
            end
            workspace.CurrentCamera:GetPropertyChangedSignal("ViewportSize"):Connect(function() table.insert(log, "ViewportSize") end)
            game:GetService("GuiService"):GetPropertyChangedSignal("TopbarInset"):Connect(function() table.insert(log, "TopbarInset") end)
            local gui = Instance.new("ScreenGui", workspace)
            gui:GetPropertyChangedSignal("AbsoluteSize"):Connect(function() table.insert(log, "AbsoluteSize") end)
            U.LastInputTypeChanged:Connect(function() lastInput += 1 end)
        "#).exec().unwrap();
        let frame = |id: Option<&str>| {
            set_device(&rt, id, false);
            fire_device_changes(lua).unwrap();
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        };
        frame(None);
        frame(None);
        lua.load("log = {}").exec().unwrap();
        frame(Some("iphone_14"));
        lua.load(r#"
            local want = {"MouseEnabled", "KeyboardEnabled", "TouchEnabled", "PreferredInput", "ViewportSize", "TopbarInset", "AbsoluteSize"}
            assert(table.concat(log, " ") == table.concat(want, " "), table.concat(log, " "))
            assert(lastInput == 0)
        "#).exec().unwrap();
    }

    #[test]
    fn orientation_changes_a_frame_later() {
        let rt = device_client("iphone_14", false);
        let lua = &rt.lua;
        lua.load(r#"
            pg = game:GetService("Players"):FindFirstChildOfClass("Player").PlayerGui
            turns = {}
            pg:GetPropertyChangedSignal("CurrentScreenOrientation"):Connect(function() table.insert(turns, pg.CurrentScreenOrientation.Name) end)
        "#).exec().unwrap();
        let frame = |portrait: bool| {
            set_device(&rt, Some("iphone_14"), portrait);
            fire_device_changes(lua).unwrap();
            rt.dispatch();
        };
        frame(false);
        frame(true);
        lua.load(r#"assert(#turns == 0, table.concat(turns, " "))"#).exec().unwrap();
        frame(true);
        lua.load(r#"assert(#turns == 1 and turns[1] == "Portrait", table.concat(turns, " "))"#).exec().unwrap();
    }

    #[test]
    fn the_device_pad_connects_and_disconnects_gamepad1() {
        let rt = device_client("hd_1080", false);
        let lua = &rt.lua;
        lua.load(r#"
            pads = {}
            local U = game:GetService("UserInputService")
            U:GetPropertyChangedSignal("PreferredInput"):Connect(function() table.insert(pads, "PreferredInput=" .. U.PreferredInput.Name) end)
            U.GamepadConnected:Connect(function(g) table.insert(pads, "GamepadConnected " .. g.Name) end)
            U.GamepadDisconnected:Connect(function(g) table.insert(pads, "GamepadDisconnected " .. g.Name) end)
        "#).exec().unwrap();
        let frame = |id: &str, pad: Option<u8>| {
            set_device(&rt, Some(id), false);
            world(lua).unwrap().input.virtual_pad = pad;
            fire_device_changes(lua).unwrap();
            rt.dispatch();
        };
        frame("hd_1080", None);
        frame("xbox", Some(0));
        lua.load(r#"assert(table.concat(pads, ", ") == "PreferredInput=Gamepad, GamepadConnected Gamepad1", table.concat(pads, ", ")); pads = {}"#).exec().unwrap();
        // one console for another: the pad drops and comes back (measured order)
        frame("ps4", Some(0));
        lua.load(r#"assert(table.concat(pads, ", ") == "PreferredInput=Gamepad, GamepadDisconnected Gamepad1, PreferredInput=Gamepad, GamepadConnected Gamepad1", table.concat(pads, ", ")); pads = {}"#).exec().unwrap();
        frame("ps4", Some(0));
        lua.load(r#"assert(#pads == 0, table.concat(pads, ", "))"#).exec().unwrap();
        frame("iphone_14", None);
        lua.load(r#"assert(table.concat(pads, ", ") == "PreferredInput=Touch, GamepadDisconnected Gamepad1", table.concat(pads, ", "))"#).exec().unwrap();
    }

    #[test]
    fn touch_events_reach_scripts_in_order() {
        // one InputObject for the finger's life; Input* then Touch* (Roblox docs)
        let rt = device_client("iphone_14", false);
        rt.lua.load(r#"
            log = {}
            local U = game:GetService("UserInputService")
            local seen
            for _, n in {"InputBegan", "TouchStarted", "InputChanged", "TouchMoved", "InputEnded", "TouchEnded"} do
                U[n]:Connect(function(io)
                    seen = seen or io
                    assert(io == seen, n .. ": another InputObject")
                    assert(io.UserInputType == Enum.UserInputType.Touch)
                    table.insert(log, n .. "@" .. io.Position.X .. "," .. io.Position.Y)
                end)
            end
            U.TouchTap:Connect(function(ps) table.insert(log, "TouchTap@" .. ps[1].X .. "," .. ps[1].Y) end)
            U.TouchPinch:Connect(function(ps, scale, v, st) table.insert(log, "TouchPinch " .. st.Name .. " " .. #ps .. " " .. scale) end)
            __rs_touch_event("Began", 1, 10, 20, 0, 0, false)
            __rs_touch_event("Moved", 1, 12, 20, 2, 0, false)
            __rs_touch_event("Ended", 1, 12, 20, 0, 0, false)
            __rs_touch_event("Tap", nil, nil, nil, nil, nil, false, {12, 20})
            __rs_touch_event("Pinch", nil, nil, nil, nil, nil, false, {1, 2, 3, 4}, 2, 0, "Begin")
        "#).exec().unwrap();
        rt.dispatch();
        rt.lua.load(r#"
            local want = "InputBegan@10,20 TouchStarted@10,20 InputChanged@12,20 TouchMoved@12,20 InputEnded@12,20 TouchEnded@12,20 TouchTap@12,20 TouchPinch Begin 2 2"
            assert(table.concat(log, " ") == want, table.concat(log, " "))
        "#).exec().unwrap();
    }

    #[test]
    fn touch_keycodes_drive_input_actions() {
        // Roblox's Input Action System player scripts (InputContexts.rbxp):
        // the DynamicThumbstick's ViewportPosition action follows the finger
        // that began on its UIModifier, (-1, -1) once it lifts; TouchDelta
        // turns the camera with a free finger
        let rt = device_client("iphone_14", false);
        rt.lua.load(r#"
            local ctx = Instance.new("InputContext")
            ctx.Sink = true
            ctx.Priority = 300
            local thumb = Instance.new("InputAction", ctx)
            thumb.Type = Enum.InputActionType.ViewportPosition
            button = Instance.new("ImageButton")
            local tb = Instance.new("InputBinding", thumb)
            tb.KeyCode = Enum.KeyCode.TouchPosition
            tb.UIModifier = button
            local cam = Instance.new("InputContext")
            local rot = Instance.new("InputAction", cam)
            rot.Type = Enum.InputActionType.Direction2D
            local rb = Instance.new("InputBinding", rot)
            rb.KeyCode = Enum.KeyCode.TouchDelta
            ctx.Parent = workspace
            cam.Parent = workspace
            seen, turns = {}, 0
            thumb.StateChanged:Connect(function(v) table.insert(seen, v.X .. "," .. v.Y) end)
            rot.StateChanged:Connect(function(v) if v.Magnitude > 0 then turns += 1 end end)
        "#).exec().unwrap();
        // (the GUI domain finds the new contexts as it steps)
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            __rs_touch_event("Began", 1, 10, 20, 0, 0, true)
            __rs_touch_ui(button, __rs_touch_object(1))
            __rs_touch_event("Moved", 1, 30, 20, 20, 0, true)
            __rs_touch_event("Ended", 1, 30, 20, 0, 0, true)
            __rs_touch_event("Began", 2, 300, 100, 0, 0, false)
            __rs_touch_event("Moved", 2, 320, 100, 20, 0, false)
            __rs_touch_event("Ended", 2, 320, 100, 0, 0, false)
        "#).exec().unwrap();
        rt.dispatch();
        // (viewport positions start at the whole screen's corner: + (47, 58) on iPhone 14)
        rt.lua.load(r#"
            assert(table.concat(seen, " ") == "57,78 77,78 -1,-1", table.concat(seen, " "))
            assert(turns == 1, "TouchDelta turns " .. turns)
        "#).exec().unwrap();
    }

    #[test]
    fn keyboard_on_a_phone_flips_to_keyboard_and_back() {
        // measured (Studio, iPhone 14, Sessions 2-3): the first key announces
        // Mouse / KeyboardEnabled; a touch turns them off silently; the next
        // key announces only PreferredInput; a device switch reports against
        // what was announced
        let rt = device_client("iphone_14", false);
        let lua = &rt.lua;
        lua.load(r#"
            log = {}
            local U = game:GetService("UserInputService")
            for _, p in {"MouseEnabled", "KeyboardEnabled", "PreferredInput"} do
                U:GetPropertyChangedSignal(p):Connect(function() table.insert(log, p .. "=" .. tostring(U[p])) end)
            end
        "#).exec().unwrap();
        let frame = |flip: bool, id: &str| {
            set_device(&rt, Some(id), false);
            if flip {
                let mut w = world(lua).unwrap();
                w.input.device.flip = true;
                w.input.device.flags.keyboard = true;
                w.input.device.flags.mouse = true;
                w.input.device.flags.preferred = rustudio_core::devices::Preferred::KeyboardAndMouse;
            }
            fire_device_changes(lua).unwrap();
            rt.dispatch();
            let out: Vec<String> = lua.load("local l = log; log = {}; return l").eval().unwrap();
            out.join(" ")
        };
        frame(false, "iphone_14");
        assert_eq!(frame(true, "iphone_14"), "MouseEnabled=true KeyboardEnabled=true PreferredInput=Enum.PreferredInput.KeyboardAndMouse");
        assert_eq!(frame(false, "iphone_14"), "PreferredInput=Enum.PreferredInput.Touch");
        assert_eq!(frame(false, "iphone_14"), "");
        assert_eq!(frame(true, "iphone_14"), "PreferredInput=Enum.PreferredInput.KeyboardAndMouse");
        assert_eq!(frame(false, "iphone_14"), "PreferredInput=Enum.PreferredInput.Touch");
        assert_eq!(frame(false, "ipad_10th_generation"), "MouseEnabled=false KeyboardEnabled=false");
    }

    /// Issue #43: a script reading AbsoluteSize under a UIScale of 0 with a
    /// UISizeConstraint at its default (infinite) MaxSize panicked in `clamp`.
    #[test]
    fn absolute_size_under_zero_uiscale() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local screen = Instance.new("ScreenGui", workspace)
            local popup = Instance.new("Frame", screen)
            popup.Size = UDim2.fromOffset(100, 60)
            Instance.new("UIScale", popup).Scale = 0
            local inner = Instance.new("Frame", popup)
            inner.Size = UDim2.fromOffset(80, 40)
            Instance.new("UISizeConstraint", inner).MinSize = Vector2.new(10, 10)
            assert(inner.AbsoluteSize.X < 1e-4 and inner.AbsoluteSize.Y < 1e-4, tostring(inner.AbsoluteSize))
        "#).exec().unwrap();
    }

    /// A UITextSizeConstraint with MinTextSize over MaxTextSize: the walk
    /// draws the text at MinTextSize, but reading AbsoluteSize of an
    /// AutomaticSize label (and TextBounds) panicked in `clamp`.
    #[test]
    fn text_size_constraint_min_over_max_reads() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local screen = Instance.new("ScreenGui", workspace)
            local label = Instance.new("TextLabel", screen)
            label.AutomaticSize = Enum.AutomaticSize.XY
            label.Text = ""
            local c = Instance.new("UITextSizeConstraint", label)
            c.MaxTextSize = 20
            c.MinTextSize = 40
            local _ = label.AbsoluteSize, label.TextBounds
        "#).exec().unwrap();
    }

    #[test]
    fn layout_signals_follow_live_connections_and_waiters() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        lua.load(r#"
            screen = Instance.new("ScreenGui", workspace)
            holder = Instance.new("Frame", screen)
            frame = Instance.new("Frame", holder)
            layout = Instance.new("UIListLayout", holder)
            part = Instance.new("Part", workspace)
            part.AncestryChanged:Connect(function() end)
            size, pos, rotation, content, viewport = 0, 0, 0, 0, 0
            connection = frame:GetPropertyChangedSignal("AbsoluteSize"):Connect(function() size += 1 end)
            frame:GetPropertyChangedSignal("AbsolutePosition"):Once(function() pos += 1 end)
            task.spawn(function()
                frame:GetPropertyChangedSignal("AbsoluteRotation"):Wait()
                rotation += 1
            end)
            layoutConnection = layout:GetPropertyChangedSignal("AbsoluteContentSize"):Connect(function() content += 1 end)
            workspace.CurrentCamera:GetPropertyChangedSignal("ViewportSize"):Connect(function() viewport += 1 end)
        "#).exec().unwrap();
        let frame = opt_inst(&lua.globals().get::<Value>("frame").unwrap()).unwrap();
        for (view_scale, box_scale) in [(1.0, 1.0), (2.0, 2.0), (2.0, 3.0), (2.0, 3.0)] {
            let mut w = world(lua).unwrap();
            assert_eq!(w.gui_listening.len(), 1);
            assert_eq!(w.layout_listening.len(), 1);
            w.input.view_size = [800.0 * view_scale, 600.0];
            w.input.gui_layout.insert(frame, crate::gui::GuiBox {
                pos: [10.0 * box_scale, 0.0],
                size: [100.0 * box_scale, 50.0],
                rot: 15.0 * box_scale,
                ..Default::default()
            });
            drop(w);
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        }
        lua.load(r#"
            assert(size == 3 and pos == 1 and rotation == 1 and content == 3 and viewport == 1,
                string.format("%d %d %d %d %d", size, pos, rotation, content, viewport))
            connection:Disconnect()
            layoutConnection:Disconnect()
        "#).exec().unwrap();
        assert!(world(lua).unwrap().gui_listening.is_empty());
        assert!(world(lua).unwrap().layout_listening.is_empty());
        lua.load(r#"
            frame.Changed:Connect(function() end)
            layout.Changed:Connect(function() end)
            screen:Destroy()
        "#).exec().unwrap();
        assert!(world(lua).unwrap().gui_listening.is_empty());
        assert!(world(lua).unwrap().layout_listening.is_empty());
    }

    #[test]
    fn scrolling_frame_fires_absolute_canvas_and_window_size() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        lua.load(r#"
            screen = Instance.new("ScreenGui", workspace)
            sf = Instance.new("ScrollingFrame", screen)
            sf.Size = UDim2.new(0, 243, 0, 0)
            sf.CanvasSize = UDim2.new(0, 0, 0, 0)
            sf.VerticalScrollBarInset = Enum.ScrollBarInset.ScrollBar
            sf.ScrollBarThickness = 8
            canvas_fires, win_fires = {}, {}
            sf:GetPropertyChangedSignal("AbsoluteCanvasSize"):Connect(function()
                table.insert(canvas_fires, sf.AbsoluteCanvasSize)
            end)
            sf:GetPropertyChangedSignal("AbsoluteWindowSize"):Connect(function()
                table.insert(win_fires, sf.AbsoluteWindowSize)
            end)
        "#).exec().unwrap();
        fire_layout_changes(lua).unwrap();
        rt.dispatch();
        lua.load("sf.CanvasSize = UDim2.new(0, 0, 0, 302)").exec().unwrap();
        fire_layout_changes(lua).unwrap();
        rt.dispatch();
        lua.load(r#"
            assert(#canvas_fires == 2, "expected 2 AbsoluteCanvasSize fires, got " .. #canvas_fires)
            assert(canvas_fires[2].X == 243 and canvas_fires[2].Y == 302, tostring(canvas_fires[2]))
            assert(#win_fires == 2, "expected 2 AbsoluteWindowSize fires, got " .. #win_fires)
            -- ScrollBarThickness 8 + Studio's 1 px separator = 9 px gutter (243 - 9 = 234).
            assert(win_fires[2].X == 234 and win_fires[2].Y == 0, tostring(win_fires[2]))
        "#).exec().unwrap();
    }

    #[test]
    fn reading_absolute_size_before_first_draw_keeps_initial_change_signal() {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Edit);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        lua.load(r#"
            screen = Instance.new("ScreenGui", workspace)
            sf = Instance.new("ScrollingFrame", screen)
            sf.Size = UDim2.new(0, 245, 0, 497)
            abs_fires = 0
            sf:GetPropertyChangedSignal("AbsoluteSize"):Connect(function()
                abs_fires += 1
            end)
            -- Reading AbsoluteWindowSize internally reads AbsoluteSize before first draw;
            -- the first layout pass must still deliver AbsoluteSize Changed.
            local _ = sf.AbsoluteWindowSize
        "#).exec().unwrap();
        fire_layout_changes(lua).unwrap();
        rt.dispatch();
        lua.load(r#"
            assert(abs_fires == 1, "expected 1 AbsoluteSize fire, got " .. abs_fires)
        "#).exec().unwrap();
    }

    /// A pill sized from TextBounds (`Size = TextBounds.X + padding` on
    /// GetPropertyChangedSignal("TextBounds")) follows a later Text change,
    /// as in Roblox; resizing the box in the handler does not fire again.
    #[test]
    fn text_bounds_change_fires_after_text_change() {
        crate::gui::prime_text_measure();
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        w.input.view_size = [1280.0, 800.0];
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        lua.load(r#"
            screen = Instance.new("ScreenGui", workspace)
            label = Instance.new("TextLabel", screen)
            label.Size = UDim2.fromOffset(260, 30)
            label.TextSize = 20
            fires, changed = {}, 0
            local function fit() label.Size = UDim2.fromOffset(label.TextBounds.X + 28, 30) end
            label:GetPropertyChangedSignal("TextBounds"):Connect(function()
                table.insert(fires, label.TextBounds.X)
                fit()
            end)
            label.Changed:Connect(function(p) if p == "TextBounds" then changed += 1 end end)
            fit()
            first = label.TextBounds.X
        "#).exec().unwrap();
        fire_layout_changes(lua).unwrap();
        rt.dispatch();
        lua.load(r#"
            assert(#fires == 0, "fired with no change: " .. #fires)
            label.Text = "Meadow  ·  8 m"
        "#).exec().unwrap();
        for _ in 0..2 {
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        }
        lua.load(r#"
            assert(#fires == 1 and changed == 1, "fires " .. #fires .. " changed " .. changed)
            assert(fires[1] > first, fires[1] .. " vs " .. first)
            assert(math.abs(label.AbsoluteSize.X - (fires[1] + 28)) < 0.5, "pill " .. label.AbsoluteSize.X)
        "#).exec().unwrap();
    }

    /// Studio's ProximityPrompt sizes its BillboardGui from an AutomaticSize
    /// X frame's AbsoluteSize two RenderSteppeds after building it. With the
    /// Play worker the walk's boxes reach scripts a step later: an undrawn
    /// AutomaticSize object is measured on the read, not left 0 wide (which
    /// made the prompt 0 wide with a NaN SizeOffset, and invisible).
    #[test]
    fn undrawn_automatic_size_is_measured_on_read() {
        crate::gui::prime_text_measure();
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        w.input.view_size = [1280.0, 800.0];
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local ui = Instance.new("BillboardGui")
            ui.Size = UDim2.fromOffset(72, 72)
            local frame = Instance.new("Frame", ui)
            frame.Size = UDim2.fromScale(0, 1)
            frame.AutomaticSize = Enum.AutomaticSize.X
            local pad = Instance.new("UIPadding", frame)
            pad.PaddingRight = UDim.new(0, 24)
            local label = Instance.new("TextLabel", frame)
            label.Size = UDim2.fromScale(0, 1)
            label.AutomaticSize = Enum.AutomaticSize.X
            label.TextSize = 19
            label.Text = "Take blood bag"
            ui.Parent = workspace
            local text = label.TextBounds.X
            assert(text > 40, "measured text " .. text)
            assert(math.abs(label.AbsoluteSize.X - text) < 0.5, label.AbsoluteSize.X .. " vs " .. text)
            assert(label.AbsoluteSize.Y == 72, "label height " .. label.AbsoluteSize.Y)
            assert(math.abs(frame.AbsoluteSize.X - (text + 24)) < 0.5, "frame " .. frame.AbsoluteSize.X)
            assert(frame.AbsoluteSize.Y == 72, "frame height " .. frame.AbsoluteSize.Y)
            -- A plain Frame keeps its Size (scale 0 is 0 wide).
            local plain = Instance.new("Frame", ui)
            plain.Size = UDim2.fromScale(0, 1)
            assert(plain.AbsoluteSize.X == 0)
        "#).exec().unwrap();
    }

    /// Box reads and TextBounds of undrawn objects are kept across frames
    /// (`abs_now`, `text_bounds_kept`): read again with nothing changed, or
    /// after a change elsewhere, they are not worked out again; a change on
    /// an ancestor, on a sibling in the same UIListLayout, on the object's
    /// own Text or Font, on the view size, or on a drawn box above is in the
    /// next read. (Every kept read is also checked against working it out
    /// in tests.)
    #[test]
    fn kept_box_reads_follow_what_they_depend_on() {
        crate::gui::prime_text_measure();
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        w.input.view_size = [1000.0, 600.0];
        // (a host-numbered drawn layout, as Play hands over)
        w.input.gui_layout_gen = 1;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        let exec = |source: &str| lua.load(source).exec().unwrap();
        // A new frame: the host hands over the boxes it drew.
        let frame = |drawn: &[(&str, [f32; 4])]| {
            {
                let mut w = world(lua).unwrap();
                w.input.gui_layout_gen += 1;
                w.input.gui_layout.clear();
                for (name, b) in drawn {
                    let r = opt_inst(&lua.globals().get::<Value>(*name).unwrap()).unwrap();
                    w.input.gui_layout.insert(r, crate::gui::GuiBox {
                        pos: [b[0], b[1]],
                        size: [b[2], b[3]],
                        ..Default::default()
                    });
                }
            }
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        };
        let worked_out = || ABS_WORKED_OUT.with(|n| n.replace(0));
        exec(r#"
            screen = Instance.new("ScreenGui", workspace)
            outer = Instance.new("Frame", screen)
            outer.Size = UDim2.new(0.5, 0, 0, 300)
            outer.Position = UDim2.fromOffset(10, 20)
            list = Instance.new("Frame", outer)
            list.Size = UDim2.fromScale(1, 1)
            local layout = Instance.new("UIListLayout", list)
            layout.SortOrder = Enum.SortOrder.LayoutOrder
            a = Instance.new("TextLabel", list)
            a.Size = UDim2.new(1, 0, 0, 30)
            a.LayoutOrder = 1
            a.Text = "A"
            b = Instance.new("TextLabel", list)
            b.Size = UDim2.new(1, 0, 0, 50)
            b.LayoutOrder = 2
            b.Text = "Hello"
            other = Instance.new("Frame", screen)
            other.Size = UDim2.fromOffset(10, 10)
            function snap(o)
                return tostring(o.AbsolutePosition) .. " " .. tostring(o.AbsoluteSize) .. " " .. tostring(o.TextBounds)
            end
            s0 = snap(b)
            assert(b.AbsoluteSize.X == 500, s0)
            assert(b.AbsolutePosition.Y == a.AbsolutePosition.Y + 30, s0)
            assert(b.TextBounds.X > 0, s0)
        "#);
        frame(&[]);
        worked_out();
        exec("assert(snap(b) == s0, snap(b))");
        assert_eq!(worked_out(), 0, "kept across a frame");
        // A change beside it, outside any layout: still kept.
        exec("other.Position = UDim2.fromOffset(5, 5)");
        frame(&[]);
        worked_out();
        exec("assert(snap(b) == s0, snap(b))");
        assert_eq!(worked_out(), 0, "kept after an unrelated change");
        // An ancestor: in the read right after it, and after the frame.
        exec(r#"
            outer.Size = UDim2.new(0.5, 100, 0, 300)
            assert(b.AbsoluteSize.X == 600, snap(b))
        "#);
        frame(&[]);
        exec("assert(b.AbsoluteSize.X == 600, snap(b))");
        assert!(worked_out() > 0);
        // A sibling in the same UIListLayout moves below it.
        exec(r#"
            y = b.AbsolutePosition.Y
            a.LayoutOrder = 3
        "#);
        frame(&[]);
        exec("assert(b.AbsolutePosition.Y == y - 30, snap(b))");
        // Its own Text, then its Font: measured again (equal to a fresh
        // label's measurement with the same font).
        exec(r#"
            t = b.TextBounds
            b.Text = "Hello there, world"
        "#);
        frame(&[]);
        exec("assert(b.TextBounds.X > t.X, tostring(b.TextBounds))");
        let kept_text = || {
            let b = opt_inst(&lua.globals().get::<Value>("b").unwrap()).unwrap();
            world(lua).unwrap().text_memo.get(&b).map(|m| m.at)
        };
        let measured = kept_text();
        assert!(measured.is_some());
        exec("b.Font = Enum.Font.Arcade");
        frame(&[]);
        exec(r#"
            local twin = Instance.new("TextLabel")
            twin.Size = b.Size
            twin.Text = b.Text
            twin.Font = Enum.Font.Arcade
            twin.Parent = other
            assert(b.TextBounds == twin.TextBounds, tostring(b.TextBounds) .. " / " .. tostring(twin.TextBounds))
            twin:Destroy()
        "#);
        assert_ne!(kept_text(), measured, "measured again after its Font changed");
        // The view size: `outer` is half the screen wide.
        exec("x = b.AbsoluteSize.X");
        world(lua).unwrap().input.view_size = [800.0, 600.0];
        frame(&[]);
        exec("assert(b.AbsoluteSize.X == x - 100, snap(b))");
        // A drawn box above it, then the same box drawn elsewhere.
        frame(&[("outer", [30.0, 40.0, 700.0, 300.0])]);
        exec(r#"
            assert(b.AbsoluteSize.X == 700 and b.AbsolutePosition.X == 30, snap(b))
            y = b.AbsolutePosition.Y
        "#);
        frame(&[("outer", [30.0, 60.0, 700.0, 300.0])]);
        exec("assert(b.AbsolutePosition.Y == y + 20, snap(b))");
        // Moved under another parent.
        exec(r#"
            b.Parent = other
            b.Position = UDim2.new()
        "#);
        frame(&[("outer", [30.0, 60.0, 700.0, 300.0])]);
        exec("assert(b.AbsolutePosition == other.AbsolutePosition, snap(b) .. ' / ' .. tostring(other.AbsolutePosition))");
    }

    #[test]
    fn layout_notifications_coalesce_writes_and_follow_removed_children() {
        let rt = crate::runtime::Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        let exec = |source| lua.load(source).exec().unwrap();
        let pass = || {
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        };
        exec(r#"
            local screen = Instance.new("ScreenGui", workspace)
            local holder = Instance.new("Frame", screen)
            frame = Instance.new("Frame", holder)
            frame.Size = UDim2.fromOffset(10, 20)
            layout = Instance.new("UIListLayout", holder)
            light = Instance.new("PointLight", workspace)
            part = Instance.new("Part", workspace)
            sizes, contents = {}, {}
            frame:GetPropertyChangedSignal("AbsoluteSize"):Connect(function()
                table.insert(sizes, frame.AbsoluteSize.X)
            end)
            layout:GetPropertyChangedSignal("AbsoluteContentSize"):Connect(function()
                table.insert(contents, layout.AbsoluteContentSize.X)
            end)
        "#);
        pass();
        exec(r#"
            assert(table.concat(sizes, ",") == "10")
            assert(table.concat(contents, ",") == "10")
            for _, size in {20, 30, 40} do
                frame.Size = UDim2.fromOffset(size, 20)
            end
            assert(#sizes == 1 and #contents == 1)
        "#);
        pass();
        exec(r#"
            assert(table.concat(sizes, ",") == "10,40")
            assert(table.concat(contents, ",") == "10,40")
            light.Brightness = 2.25
            part.Size = Vector3.new(4, 5, 6)
        "#);
        pass();
        exec(r#"
            assert(#sizes == 2 and #contents == 2)
            frame.Parent = nil
        "#);
        pass();
        exec(r#"assert(table.concat(contents, ",") == "10,40,0")"#);
    }

    /// A renamed GUI object moves only among siblings a layout sorts by
    /// Name: renaming one of many listened items in a LayoutOrder list
    /// re-reads none of their boxes; in a Name-sorted list its siblings
    /// move and fire.
    #[test]
    fn renaming_moves_only_name_sorted_siblings() {
        let rt = crate::runtime::Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        w.input.view_size = [1000.0, 600.0];
        // (a host-numbered drawn layout, as Play hands over: reads are kept)
        w.input.gui_layout_gen = 1;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        let exec = |source: &str| lua.load(source).exec().unwrap();
        let pass = || {
            world(lua).unwrap().input.gui_layout_gen += 1;
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        };
        let worked_out = || ABS_WORKED_OUT.with(|n| n.replace(0));
        exec(r#"
            local screen = Instance.new("ScreenGui", workspace)
            list = Instance.new("Frame", screen)
            list.Size = UDim2.fromOffset(200, 600)
            layout = Instance.new("UIListLayout", list)
            layout.SortOrder = Enum.SortOrder.LayoutOrder
            items, moved = {}, 0
            for i = 1, 40 do
                local item = Instance.new("Frame")
                item.Name = string.format("Item%02d", i)
                item.Size = UDim2.fromOffset(200, 10)
                item.LayoutOrder = i
                item.Parent = list
                local icon = Instance.new("ImageLabel", item)
                icon.Size = UDim2.fromScale(1, 1)
                icon:GetPropertyChangedSignal("AbsolutePosition"):Connect(function() moved += 1 end)
                items[i] = item
            end
        "#);
        pass();
        pass();
        exec("moved = 0");
        worked_out();
        exec(r#"items[5].Name = "Renamed""#);
        pass();
        assert_eq!(worked_out(), 0, "a rename in a LayoutOrder list re-reads no box");
        exec("assert(moved == 0, moved)");
        exec("layout.SortOrder = Enum.SortOrder.Name");
        pass();
        exec(r#"
            moved = 0
            items[1].Name = "Last"
        "#);
        pass();
        // (Item02..Item40 move up a slot, Item01 moves down to before "Renamed")
        exec("assert(moved == 39, moved)");
    }

    /// A pass works out at most GUI_UNDRAWN_READS_PER_PASS undrawn listened
    /// boxes; the rest are worked out in the next passes, and each fires its
    /// first layout once.
    #[test]
    fn undrawn_reads_spread_over_passes() {
        let per_pass = mech::GUI_UNDRAWN_READS_PER_PASS;
        let rt = crate::runtime::Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = crate::runtime::Side::Client;
        w.input.view_size = [1000.0, 600.0];
        rt.enter(w);
        rt.bind_globals().unwrap();
        let lua = &rt.lua;
        let pass = || {
            fire_layout_changes(lua).unwrap();
            rt.dispatch();
        };
        let fired = || -> (i64, i64) { lua.load("return count, twice").eval().unwrap() };
        lua.load(format!(r#"
            local screen = Instance.new("ScreenGui", workspace)
            count, twice = 0, 0
            local seen = {{}}
            for i = 1, {} do
                local f = Instance.new("Frame", screen)
                f.Size = UDim2.fromOffset(10, 10)
                f:GetPropertyChangedSignal("AbsoluteSize"):Connect(function()
                    if seen[f] then twice += 1 end
                    seen[f] = true
                    count += 1
                end)
            end
        "#, per_pass + 50)).exec().unwrap();
        pass();
        assert_eq!(fired(), (per_pass as i64, 0), "the first pass");
        pass();
        assert_eq!(fired(), (per_pass as i64 + 50, 0), "the rest in the next");
        pass();
        assert_eq!(fired(), (per_pass as i64 + 50, 0), "each once");
    }

    /// Terrain's chunk triangle index answers rays and swept boxes exactly
    /// as a scan of every triangle in order does (nearest hit, the first
    /// triangle among equal distances; the same candidates in order).
    #[test]
    fn terrain_tri_index_matches_a_scan() {
        let mut seed = 12345u64;
        let mut rnd = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f32) / ((1u64 << 31) as f32)
        };
        // A bumpy grid surface (shared edges: equal distances) plus loose
        // triangles both ways round.
        let mut tris: Vec<([Vec3; 3], [u8; 3])> = Vec::new();
        let h = |x: i32, z: i32| ((x * 7 + z * 13) % 5) as f32 * 0.5;
        for x in 0..32 {
            for z in 0..32 {
                let p = |dx: i32, dz: i32| Vec3::new(((x + dx) * 4) as f32, h(x + dx, z + dz), ((z + dz) * 4) as f32);
                tris.push(([p(0, 0), p(0, 1), p(1, 0)], [1, 2, 3]));
                tris.push(([p(1, 0), p(0, 1), p(1, 1)], [4, 5, 6]));
            }
        }
        for _ in 0..400 {
            let c = Vec3::new(rnd() * 128.0, rnd() * 40.0 - 5.0, rnd() * 128.0);
            let t = [c, c + Vec3::new(rnd() * 9.0 - 4.5, rnd() * 9.0 - 4.5, rnd() * 9.0 - 4.5), c + Vec3::new(rnd() * 9.0 - 4.5, rnd() * 9.0 - 4.5, rnd() * 9.0 - 4.5)];
            tris.push((t, [7, 8, 9]));
        }
        let index = TriIndex::build(&tris);
        let scan = |o: Vec3, d: Vec3, t0: f32, t1: f32| {
            let mut best: Option<(f32, usize, Vec3)> = None;
            for (i, tri) in tris.iter().enumerate() {
                if let Some((dist, w)) = ray_triangle(o, d, &tri.0) {
                    if dist >= t0 && dist <= t1 && best.is_none_or(|(bd, ..)| dist < bd) {
                        best = Some((dist, i, w));
                    }
                }
            }
            best
        };
        let mut hits = 0;
        for k in 0..3000 {
            let o = Vec3::new(rnd() * 160.0 - 16.0, rnd() * 60.0 - 10.0, rnd() * 160.0 - 16.0);
            let d = match k % 4 {
                0 => Vec3::NEG_Y,
                1 => Vec3::new(rnd() - 0.5, -rnd(), rnd() - 0.5).normalize_or(Vec3::NEG_Y),
                2 => Vec3::new(rnd() - 0.5, rnd() - 0.5, rnd() - 0.5).normalize_or(Vec3::X),
                // through grid vertices and edges exactly
                _ => {
                    let o2 = Vec3::new((k % 33 * 4) as f32, 30.0, ((k / 33) % 33 * 4) as f32);
                    let got = index.ray(&tris, o2, Vec3::NEG_Y, 0.0, 100.0);
                    assert_eq!(got.map(|g| (g.0.to_bits(), g.1)), scan(o2, Vec3::NEG_Y, 0.0, 100.0).map(|g| (g.0.to_bits(), g.1)), "vertex ray {o2}");
                    continue;
                }
            };
            let (t0, t1) = if k % 7 == 0 { (5.0, 40.0) } else { (0.0, 300.0) };
            let got = index.ray(&tris, o, d, t0, t1);
            let want = scan(o, d, t0, t1);
            assert_eq!(got.map(|g| (g.0.to_bits(), g.1)), want.map(|g| (g.0.to_bits(), g.1)), "ray {o} {d}");
            hits += usize::from(want.is_some());
        }
        assert!(hits > 500, "{hits}");
        for _ in 0..500 {
            let lo = Vec3::new(rnd() * 140.0 - 10.0, rnd() * 30.0 - 10.0, rnd() * 140.0 - 10.0);
            let hi = lo + Vec3::new(rnd() * 30.0, rnd() * 30.0, rnd() * 30.0);
            let near = |p: &[Vec3; 3]| {
                let (tl, th) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
                tl.cmple(hi).all() && th.cmpge(lo).all()
            };
            let want: Vec<usize> = (0..tris.len()).filter(|i| near(&tris[*i].0)).collect();
            let got: Vec<usize> = index.in_box(lo, hi).into_iter().map(|i| i as usize).filter(|i| near(&tris[*i].0)).collect();
            assert_eq!(got, want);
        }
    }

    /// game.ItemChanged fires for changes while connected and not after; a
    /// DataModel listened to for something else makes no ItemChanged; a
    /// Position set through an attachment's frame still fires Changed.
    #[test]
    fn item_changed_only_while_connected() {
        let (out, _) = run(r#"
            local part = Instance.new("Part") part.Parent = workspace
            local att = Instance.new("Attachment") att.Parent = part
            local n, a = 0, 0
            game.DescendantAdded:Connect(function() end)
            part.Transparency = 0.2
            local c = game.ItemChanged:Connect(function(i, p) if i == part then n += 1 end end)
            att:GetPropertyChangedSignal("CFrame"):Connect(function() a += 1 end)
            part.Transparency = 0.5
            att.Position = Vector3.new(1, 2, 3)
            task.wait()
            print("ic1", n, a, tostring(att.Position))
            c:Disconnect()
            part.Transparency = 0.7
            task.wait()
            print("ic2", n)
        "#);
        assert!(out.iter().any(|l| l.starts_with("ic1 1 1 1, 2, 3  ")), "{out:?}");
        assert!(out.iter().any(|l| l.starts_with("ic2 1  ")), "{out:?}");
    }

    /// The query cache follows moved parts through a frame of Bone and
    /// Attachment writes (marks of non-parts passed over), and
    /// RaycastParams' fields are read as the script set them.
    #[test]
    fn query_cache_follows_parts_among_rig_writes() {
        let (out, _) = run(r#"
            local p = Instance.new("Part") p.Anchored = true p.Size = Vector3.new(4, 1, 4) p.Position = Vector3.new(300, 10, 0) p.Parent = workspace
            local q = Instance.new("Part") q.Anchored = true q.Size = Vector3.new(4, 1, 4) q.Position = Vector3.new(350, 10, 0) q.Parent = workspace
            local holder = Instance.new("Part") holder.Anchored = true holder.CanQuery = false holder.CanCollide = false holder.Parent = workspace
            local bones = {}
            for i = 1, 100 do local b = Instance.new("Bone") b.Parent = holder table.insert(bones, b) end
            local att = Instance.new("Attachment") att.Parent = holder
            -- (away from the place's SpawnLocation)
            local function ray(x, params) local r = workspace:Raycast(Vector3.new(x + 300, 20, 0), Vector3.new(0, -20, 0), params) return r and r.Instance.Name or "nil" end
            p.Name = "P" q.Name = "Q"
            local s = { ray(0), ray(50) }
            for f = 1, 3 do
                for _, b in bones do b.CFrame = CFrame.new(0, f, 0) end
                att.Position = Vector3.new(f, 0, 0)
                p.CFrame = CFrame.new(300, 10, 100 * f)
                table.insert(s, ray(0))
                p.CFrame = CFrame.new(300, 10, 0)
                q.Size = Vector3.new(4, 1, 0.1 * f)
                table.insert(s, ray(0) .. ray(50))
            end
            local ex = RaycastParams.new() ex.FilterType = Enum.RaycastFilterType.Exclude ex.FilterDescendantsInstances = { p }
            local inc = RaycastParams.new() inc.FilterType = Enum.RaycastFilterType.Include inc.FilterDescendantsInstances = { q }
            local g = RaycastParams.new() g.CollisionGroup = ""
            table.insert(s, ray(0, ex) .. ray(50, ex) .. ray(0, inc) .. ray(50, inc) .. ray(0, g))
            p.CanQuery = false p.CanCollide = false
            table.insert(s, ray(0))
            print(table.concat(s, " "))
        "#);
        assert!(out.iter().any(|l| l.starts_with("P Q nil PQ nil PQ nil PQ nilQnilQP nil  ")), "{out:?}");
    }

    /// The grid's index hints: a part moved to another place in the list
    /// (a removal's swap) and a new part taking its old place are both
    /// still found by rays.
    #[test]
    fn query_grid_hints_survive_list_swaps() {
        let (out, _) = run(r#"
            local function part(name, x)
                local p = Instance.new("Part") p.Name = name p.Anchored = true p.Size = Vector3.new(4, 1, 4)
                p.Position = Vector3.new(x, 10, 600) p.Parent = workspace
                return p
            end
            local function ray(x) local r = workspace:Raycast(Vector3.new(x, 20, 600), Vector3.new(0, -20, 0)) return r and r.Instance.Name or "nil" end
            local a, b, c = part("A", 300), part("B", 350), part("C", 400)
            local s = { ray(300), ray(350), ray(400) }
            a:Destroy()
            table.insert(s, ray(300) .. ray(350) .. ray(400))
            part("D", 450)
            table.insert(s, ray(350) .. ray(400) .. ray(450))
            print(table.concat(s, " "))
        "#);
        assert!(out.iter().any(|l| l.starts_with("A B C nilBC BCD  ")), "{out:?}");
    }

    /// A cast asks its filter before a part's exact shape: excluded parts
    /// of every shape (a ball, a wedge, a cylinder and a block, in a model
    /// under the cast, as a car's body sits over its wheels' casts) are
    /// passed over by rays, sphere, block and part casts, and an unfiltered
    /// cast still meets the nearest of them.
    #[test]
    fn casts_pass_over_excluded_parts_of_every_shape() {
        let (out, _) = run(r#"
            local function part(name, shape, y, parent)
                local p = Instance.new("Part") p.Name = name p.Anchored = true p.Shape = shape
                p.Size = Vector3.new(6, 2, 6) p.Position = Vector3.new(800, y, 0) p.Parent = parent
                return p
            end
            local floor = part("Floor", Enum.PartType.Block, 0, workspace)
            local body = Instance.new("Model") body.Parent = workspace
            local inner = Instance.new("Folder") inner.Parent = body
            part("Ball", Enum.PartType.Ball, 4, inner)
            part("Wedge", Enum.PartType.Wedge, 7, body)
            part("Cylinder", Enum.PartType.Cylinder, 10, inner)
            part("Block", Enum.PartType.Block, 13, body)
            local probe = Instance.new("Part") probe.Shape = Enum.PartType.Ball probe.Size = Vector3.new(1, 1, 1)
            probe.Anchored = true probe.Position = Vector3.new(800, 20, 0) probe.Parent = workspace
            local ex = RaycastParams.new() ex.FilterDescendantsInstances = { body, probe }
            local all = RaycastParams.new() all.FilterDescendantsInstances = { probe }
            local o, d = Vector3.new(800, 20, 0), Vector3.new(0, -30, 0)
            local function name(r) return r and r.Instance.Name or "nil" end
            local s = {}
            for _, params in { ex, all } do
                table.insert(s, name(workspace:Raycast(o, d, params)))
                table.insert(s, name(workspace:Spherecast(o, 0.5, d, params)))
                table.insert(s, name(workspace:Blockcast(CFrame.new(o), Vector3.new(1, 1, 1), d, params)))
                table.insert(s, name(workspace:Shapecast(probe, d, params)))
            end
            print(table.concat(s, " "))
        "#);
        assert!(out.iter().any(|l| l.starts_with("Floor Floor Floor Floor Block Block Block Block  ")), "{out:?}");
    }

    /// A part far out saturates its cell indices; the width must not wrap
    /// to a small count (that walked billions of cells: a live place freeze).
    #[test]
    fn query_grid_far_part_goes_big() {
        let (a, b) = QueryGrid::cells_range(Vec3::splat(-4.0e10), Vec3::splat(1.0), 0, true);
        assert_eq!(a[0], -QGRID_FAR as i32);
        assert!(QueryGrid::cells_in(a, b) > mech::QUERY_GRID_MAX_CELLS as i64);
        let (a, b) = QueryGrid::cells_range(Vec3::splat(-4.0e10), Vec3::splat(4.0e10), 0, true);
        assert!(QueryGrid::cells_in(a, b) > mech::QUERY_GRID_MAX_CELLS as i64);
        assert_eq!(QueryGrid::cells_in([0, 0, 0], [1, 1, 1]), 8);
    }

    fn run(src: &str) -> (Vec<String>, rustudio_core::terrain::Voxels) {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        let v = match rustudio_core::terrain::Voxels::from_dom(&w.d().dom) {
            Some(Ok(v)) => v,
            _ => rustudio_core::terrain::Voxels::empty(),
        };
        (w.output.into_iter().map(|(_, t)| t).collect(), v)
    }

    /// Queries never return a removed part (Laser Tag: castRays indexed
    /// `result.Instance.Parent` and hit "an Instance that no longer exists"):
    /// removed in the same frame by every route, and even a removal the
    /// change journal never saw (freed or moved out of the Workspace behind
    /// its back) is not returned by rays, sweeps or overlap queries.
    #[test]
    fn queries_never_return_removed_parts() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        for (r, _) in d.dom.get_by_ref(ws).unwrap().children().to_vec().into_iter().zip(0..) {
            if d.class_of(r).is_some_and(|c| c != "Camera") {
                d.dom.destroy(r);
            }
        }
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let first = r#"
local function f(r) return r and r.Instance:GetFullName() or "nil" end
local function wall(name, x)
    local m = Instance.new("Model") m.Name = name
    local p = Instance.new("Part") p.Name = "P" p.Anchored = true p.Size = Vector3.new(4, 4, 1)
    p.CFrame = CFrame.new(x, 0, -5) p.Parent = m
    m.Parent = workspace
    return m, p
end
local function cast(x)
    return f(workspace:Raycast(Vector3.new(x, 0, 0), Vector3.new(0, 0, -20))),
        f(workspace:Spherecast(Vector3.new(x, 0, 0), 0.4, Vector3.new(0, 0, -20))),
        f(workspace:Blockcast(CFrame.new(x, 0, 0), Vector3.one, Vector3.new(0, 0, -20))),
        #workspace:GetPartBoundsInRadius(Vector3.new(x, 0, -5), 1)
end
-- Every removal route, cast in the same frame.
local routes = {
    destroy = function(m, p) m:Destroy() end,
    parentNil = function(m, p) m.Parent = nil end,
    partNil = function(m, p) p.Parent = nil end,
    clear = function(m, p) m:ClearAllChildren() end,
    away = function(m, p) m.Parent = game:GetService("ReplicatedStorage") end,
}
local x = 0
for name, remove in routes do
    x += 10
    local m, p = wall(name, x)
    print("before", name, cast(x))
    remove(m, p)
    print("after", name, cast(x))
end
-- Two walls the journal won't hear about (the test removes them in Rust).
local _, g = wall("Ghost", 100)
local _, a = wall("Away", 110)
print("cached", cast(100), cast(110))
"#;
        let second = r#"
local function f(r) return r and r.Instance:GetFullName() or "nil" end
print("ghost", f(workspace:Raycast(Vector3.new(100, 0, 0), Vector3.new(0, 0, -20))),
    f(workspace:Spherecast(Vector3.new(100, 0, 0), 0.4, Vector3.new(0, 0, -20))),
    #workspace:GetPartBoundsInRadius(Vector3.new(100, 0, -5), 1))
print("away", f(workspace:Raycast(Vector3.new(110, 0, 0), Vector3.new(0, 0, -20))),
    #workspace:GetPartBoundsInRadius(Vector3.new(110, 0, -5), 1))
"#;
        let s1 = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("A").with_property("Source", first.to_string()));
        let s2 = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("B").with_property("Source", second.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s1);
        rt.step(1.0 / 60.0);
        let found = {
            // Behind the journal's back: no mark_tree.
            let mut w = rt.world_mut().unwrap();
            let doc = w.dm();
            let ws = doc.workspace().unwrap();
            let rs = doc.find_child(doc.dom.root_ref(), "ReplicatedStorage").unwrap();
            let named = |n: &str| {
                doc.dom.get_by_ref(ws)?.children().iter().copied().find(|c| doc.dom.get_by_ref(*c).is_some_and(|i| i.name == n))
            };
            match (named("Ghost"), named("Away")) {
                (Some(ghost), Some(away)) => {
                    doc.dom.destroy(ghost);
                    doc.dom.transfer_within(away, rs);
                    true
                }
                _ => false,
            }
        };
        if !found {
            panic!("{:?}", rt.leave().output);
        }
        rt.run_script(s2);
        rt.step(1.0 / 60.0);
        let out: Vec<String> = rt.leave().output.into_iter().map(|(_, t)| t.split("  —").next().unwrap_or("").trim().to_string()).collect();
        let text = out.join("\n");
        for name in ["destroy", "parentNil", "partNil", "clear", "away"] {
            let full = format!("Workspace.{name}.P");
            assert!(out.iter().any(|l| *l == format!("before {name} {full} {full} {full} 1")), "{name}: {text}");
            assert!(out.iter().any(|l| *l == format!("after {name} nil nil nil 0")), "{name}: {text}");
        }
        assert!(out.iter().any(|l| l.starts_with("cached Workspace.Ghost.P")), "{text}");
        assert!(out.iter().any(|l| *l == "ghost nil nil 0"), "{text}");
        assert!(out.iter().any(|l| *l == "away nil 0"), "{text}");
    }

    /// Camera:GetLargestCutoffDistance only reads the query cache: a part
    /// that left Workspace and came back elsewhere is found where it is now
    /// by later queries, never at its old spot (Roblox's queries see live
    /// parts only). Both queries cover more than QUERY_GRID_SCAN_CELLS
    /// cells, so they scan the whole part list.
    #[test]
    fn camera_cutoff_leaves_no_ghost_parts() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local p = Instance.new("Part")
            p.Anchored = true
            p.Size = Vector3.new(4, 4, 4)
            p.Position = Vector3.new(0, 5000, 0)
            p.Parent = workspace
            workspace:GetPartBoundsInBox(CFrame.new(0, 5000, 0), Vector3.one) -- p enters the query cache
            p.Parent = game:GetService("ReplicatedStorage")
            local cam = workspace.CurrentCamera
            cam.CFrame = CFrame.new(0, 5000, 60)
            cam.Focus = CFrame.new(0, 5000, 0)
            cam:GetLargestCutoffDistance({})
            p.Position = Vector3.new(3000, 5000, 0)
            p.Parent = workspace
            local hits = workspace:GetPartBoundsInBox(CFrame.new(0, 5000, 0), Vector3.new(1200, 1200, 1200))
            assert(not table.find(hits, p), "GetPartBoundsInBox found the part at its old position")
            -- Radius 200: each stretch of the sweep covers more than 4096 cells.
            local r = workspace:Spherecast(Vector3.new(0, 5300, 0), 200, Vector3.new(0, -400, 0))
            assert(r == nil or r.Instance ~= p, "Spherecast hit the part at its old position " .. tostring(r and r.Position))
            assert(table.find(workspace:GetPartBoundsInBox(CFrame.new(3000, 5000, 0), Vector3.one), p), "not found where it is")
        "#).exec().expect("no ghost");
        rt.leave();
    }

    /// typeof names RaycastParams / OverlapParams / CatalogSearchParams in a
    /// real Script, where sandboxing makes typeof the fastcall builtin
    /// (Studio 0.750: a Script and a LocalScript both print the three class
    /// names).
    #[test]
    fn query_params_typeof_in_scripts() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let src = r#"
local t = typeof
print("typeof", typeof(RaycastParams.new()), typeof(OverlapParams.new()), typeof(CatalogSearchParams.new()))
print("alias", t(RaycastParams.new()), t(OverlapParams.new()), t(CatalogSearchParams.new()))
"#;
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("S").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out: Vec<String> = rt.leave().output.into_iter().map(|(_, t)| t.split("  —").next().unwrap_or("").trim().to_string()).collect();
        for want in ["typeof RaycastParams OverlapParams CatalogSearchParams", "alias RaycastParams OverlapParams CatalogSearchParams"] {
            assert!(out.iter().any(|l| l == want), "missing {want:?} in {out:#?}");
        }
    }

    /// A query reads its params' filter as it is now: after AddToFilter,
    /// after a new FilterDescendantsInstances, and per params object (the
    /// engine reuses the last list it read while that list is unchanged).
    #[test]
    fn query_params_filter_follows_its_changes() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local function part(x)
                local p = Instance.new("Part")
                p.Anchored = true
                p.Size = Vector3.new(4, 1, 4)
                p.Position = Vector3.new(x, 500, 0)
                p.Parent = workspace
                return p
            end
            local a, b = part(100), part(110)
            local function hit(x, params)
                local r = workspace:Raycast(Vector3.new(x, 510, 0), Vector3.new(0, -20, 0), params)
                return r and r.Instance
            end
            local p = RaycastParams.new()
            p.FilterDescendantsInstances = { a }
            assert(hit(100, p) == nil and hit(110, p) == b, "exclude a")
            p:AddToFilter(b)
            assert(hit(110, p) == nil, "AddToFilter(b)")
            p.FilterDescendantsInstances = {}
            assert(hit(100, p) == a and hit(110, p) == b, "empty list")
            local q = RaycastParams.new()
            q.FilterType = Enum.RaycastFilterType.Include
            q.FilterDescendantsInstances = { b }
            p.FilterDescendantsInstances = { b }
            assert(hit(110, q) == b and hit(110, p) == nil and hit(100, q) == nil, "two params")
            local o = OverlapParams.new()
            o:AddToFilter({ a, { b } })
            assert(#workspace:GetPartBoundsInBox(CFrame.new(105, 500, 0), Vector3.new(30, 4, 4), o) == 0, "overlap exclude")
            -- Past four distinct Instances (a hash set, not the inline four).
            local many = {}
            for i = 1, 5 do
                table.insert(many, part(200 + i * 10))
            end
            local extra = part(300)
            local m = RaycastParams.new()
            m.FilterDescendantsInstances = many
            assert(hit(210, m) == nil and hit(250, m) == nil and hit(300, m) == extra, "five excluded")
            m:AddToFilter(extra)
            assert(hit(300, m) == nil and hit(230, m) == nil, "AddToFilter past four")
            assert(hit(110, q) == b and hit(300, m) == nil, "two params past four")
            m.FilterType = Enum.RaycastFilterType.Include
            assert(hit(240, m) == many[4] and hit(110, m) == nil, "include past four")
            m.FilterDescendantsInstances = { many[1] }
            assert(hit(210, m) == many[1] and hit(220, m) == nil, "back to one")
        "#).exec().expect("filters");
        rt.leave();
    }

    /// The engine's reuse of the last filter list it read doesn't keep that
    /// list's Instances: once the params are dropped, an unparented Instance
    /// in their filter is freed by the next collection, with no other query
    /// in between.
    #[test]
    fn query_params_filter_reuse_does_not_hold_instances() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let f = opt_inst(&rt.lua.load(r#"
            local f = Instance.new("Folder")
            local p = RaycastParams.new()
            p.FilterDescendantsInstances = { f }
            -- (The first query in a VM makes the engine's query cache.)
            for _ = 1, 2 do
                workspace:Raycast(Vector3.new(0, 510, 0), Vector3.new(0, -20, 0), p)
            end
            return f
        "#).eval::<Value>().expect("query"))
        .expect("folder");
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        let freed = rt.collect(&|_| false, 1000);
        assert!(freed.contains(&f), "the filtered Folder is still held");
        rt.leave();
    }

    /// Reusing a filter list of more than four Instances shares its set
    /// (no copy of it per query).
    #[test]
    fn query_params_large_filter_reuse_shares_its_set() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let p = rt.lua.load(r#"
            local p = RaycastParams.new()
            local list = {}
            for i = 1, 6 do
                table.insert(list, Instance.new("Folder"))
            end
            p.FilterDescendantsInstances = list
            _G.keep = list
            -- (The first query in a VM makes the engine's query cache.)
            workspace:Raycast(Vector3.new(0, 510, 0), Vector3.new(0, -20, 0))
            return p
        "#).eval::<Value>().expect("params");
        let fields = params_fields(&rt.lua, &p).expect("params fields");
        let set = |f: &FilterRefs| match f {
            FilterRefs::Large(s) => s.iter().next().map(|r| r as *const Ref),
            FilterRefs::Small(..) => None,
        };
        let (a, b) = (params_list_refs(&rt.lua, &fields), params_list_refs(&rt.lua, &fields));
        assert_eq!(a.len(), 6);
        assert!(set(&a).is_some() && set(&a) == set(&b), "the reused set was copied");
        // A query that adds to its filter (Shapecast excludes its own part)
        // copies on write: the cached set keeps its six refs.
        let mut own = a;
        let extra = Ref::new();
        own.insert(extra);
        assert!(own.contains(&extra) && own.len() == 7);
        let c = params_list_refs(&rt.lua, &fields);
        assert!(c.len() == 6 && !c.contains(&extra), "an insert changed the cached filter");
        rt.leave();
    }

    #[test]
    fn parts_in_part_uses_its_world_model_and_handles_unions() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Play));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local model = Instance.new("WorldModel", game:GetService("ServerStorage"))
            local other = Instance.new("WorldModel", workspace)
            local function part(class, parent)
                local p = Instance.new(class, parent)
                p.Position = Vector3.new(350, 1000, 0)
                return p
            end
            local probe = part("Part", model)
            local union = part("UnionOperation", model)
            part("Part", other)
            local outside = part("Part", workspace)
            local hits = model:GetPartsInPart(probe)
            assert(#hits == 1 and hits[1] == union)
            assert(#workspace:GetPartsInPart(outside) == 0)
            assert(#model:GetPartsInPart(outside) == 2)
            local params = OverlapParams.new()
            params.FilterType = Enum.RaycastFilterType.Include
            params.FilterDescendantsInstances = {model}
            hits = model:GetPartsInPart(probe, params)
            assert(#hits == 1 and hits[1] == union)
        "#).exec().unwrap();
    }

    /// Laser Tag's blaster parity (checks/laser-tag-parity/raycast): a
    /// CanCollide part is queried whatever its CanQuery (the spawn-door
    /// forcefields, the invisible containment walls); a MeshPart is queried
    /// by its stored collision pieces (PhysicalConfigData) — rays at the
    /// pieces, sweeps at the pieces pulled in 0.05 — and a Box one by its box.
    #[test]
    fn queries_canquery_rule_and_collision_pieces() {
        use rbx_dom_weak::types::{CFrame, Matrix3, SharedString, Vector3 as V3};
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        if let Some(sp) = d.find_child(ws, "SpawnLocation") {
            d.dom.destroy(sp);
        }
        let at = |x: f32| CFrame::new(V3::new(x, 0.0, 0.0), Matrix3::identity());
        let part = |name: &str, x: f32, cc: bool, cq: bool| {
            InstanceBuilder::new("Part")
                .with_name(name)
                .with_property("CFrame", at(x))
                .with_property("Size", V3::new(2.0, 2.0, 2.0))
                .with_property("Anchored", true)
                .with_property("CanCollide", cc)
                .with_property("CanQuery", cq)
        };
        d.dom.insert(ws, part("CollideNoQuery", 0.0, true, false));
        d.dom.insert(ws, part("Ghost", 10.0, false, false));
        let mesh = |name: &str, x: f32, blob: Vec<u8>| {
            InstanceBuilder::new("MeshPart")
                .with_name(name)
                .with_property("CFrame", at(x))
                .with_property("Size", V3::new(4.0, 2.0, 2.0))
                .with_property("InitialSize", V3::new(2.0, 2.0, 2.0))
                .with_property("Anchored", true)
                .with_property("PhysicalConfigData", SharedString::new(blob))
        };
        d.dom.insert(ws, mesh("Hull", 20.0, rustudio_physics::physics_mesh::cube_blob()));
        d.dom.insert(ws, mesh("BoxFidelity", 30.0, b"CSGPHS\0\0\0\0BLOCK".to_vec()));
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let src = r#"
local function f(r) return r and string.format("%s %.3f %.2f,%.2f,%.2f", r.Instance.Name, r.Distance, r.Normal.X, r.Normal.Y, r.Normal.Z) or "nil" end
for _, x in {0, 10, 20, 30} do
    print("ray", x, f(workspace:Raycast(Vector3.new(x, 10, 0), Vector3.new(0, -20, 0))))
    print("sphere", x, f(workspace:Spherecast(Vector3.new(x, 10, 0), 0.5, Vector3.new(0, -20, 0))))
end
-- Into the hull's side: its 4-stud width (scaled from InitialSize 2): x = 22,
-- the sweep meets x = 22 - 0.05.
print("side", f(workspace:Raycast(Vector3.new(25, 0, 0), Vector3.new(-20, 0, 0))))
print("sideS", f(workspace:Spherecast(Vector3.new(26, 0, 0), 0.5, Vector3.new(-20, 0, 0))))
-- From inside the hull: the whole part is skipped.
print("inside", f(workspace:Raycast(Vector3.new(20, 0, 0), Vector3.new(0, 20, 0))))
-- Touching only an edge of a box misses it; a ray into a corner gets the faces summed.
print("edge", f(workspace:Raycast(Vector3.new(3, 0, -1), Vector3.new(-1, 0, 1) * 10)))
print("corner", f(workspace:Raycast(Vector3.new(-3, 3, 3), Vector3.new(1, -1, -1) * 10)))
"#;
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out: Vec<String> = rt.leave().output.into_iter().map(|(_, t)| t).collect();
        let text = out.join("\n");
        for want in [
            "ray 0 CollideNoQuery 9.000 0.00,1.00,0.00",
            "sphere 0 CollideNoQuery 8.500",
            // Through the CanCollide = CanQuery = false part to the baseplate.
            "ray 10 Baseplate 10.000",
            "sphere 10 Baseplate 9.500",
            "ray 20 Hull 9.000 0.00,1.00,0.00",
            "sphere 20 Hull 8.550",
            "ray 30 BoxFidelity 9.000",
            "sphere 30 BoxFidelity 8.500",
            "side Hull 3.000 1.00,0.00,0.00",
            "sideS Hull 3.550 1.00,0.00,0.00",
            "inside nil",
            "edge nil",
            "corner CollideNoQuery 3.464 -0.58,0.58,0.58",
        ] {
            assert!(out.iter().any(|l| l.starts_with(want)), "{want} not in\n{text}");
        }
    }

    /// Read-only Terrain calls read the grid the world queries keep decoded
    /// (not a decode per call): they see this step's pending edits, the
    /// saved grid after the flush, and a later edit once it is saved.
    #[test]
    fn terrain_reads_follow_edits_through_the_shared_grid() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", r#"
local t = workspace.Terrain
local R = Region3.new(Vector3.new(0, 0, 0), Vector3.new(4, 4, 4))
local function at() return t:ReadVoxels(R, 4)[1][1][1].Name end
print("empty", at())
t:FillBlock(CFrame.new(2, 2, 2), Vector3.new(4, 4, 4), Enum.Material.Rock)
print("pending", at())
task.wait()
print("saved", at(), at(), tostring(t:WorldToCellPreferSolid(Vector3.new(2, 2, 2))))
t:FillBlock(CFrame.new(2, 2, 2), Vector3.new(4, 4, 4), Enum.Material.Grass)
task.wait()
print("changed", at(), t:ReadVoxelChannels(R, 4, {"SolidMaterial"}).SolidMaterial[1][1][1].Name)
"#.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..10 {
            rt.step(1.0 / 60.0);
        }
        let out: Vec<String> = rt.leave().output.into_iter().map(|(_, t)| t).collect();
        for want in ["empty Air", "pending Rock", "saved Rock Rock 0, 0, 0", "changed Grass Grass"] {
            assert!(out.iter().any(|l| l.starts_with(&format!("{want} "))), "{want} not in {out:?}");
        }
    }

    /// Round 25: CopyRegion / PasteRegion, ReadVoxelChannels /
    /// WriteVoxelChannels and the cell conversions.
    #[test]
    fn terrain_regions_and_channels() {
        let (out, v) = run(r#"
local t = workspace.Terrain
t:FillBlock(CFrame.new(6, 6, 6), Vector3.new(8, 8, 8), Enum.Material.Rock)
local r = t:CopyRegion(Region3int16.new(Vector3int16.new(0, 0, 0), Vector3int16.new(3, 3, 3)))
print(r.ClassName, tostring(r.SizeInCells), r.IsSmooth)
t:PasteRegion(r, Vector3int16.new(10, 0, 0), true)
local _, a = t:ReadVoxels(Region3.new(Vector3.new(0, 0, 0), Vector3.new(16, 16, 16)), 4)
local m, b = t:ReadVoxels(Region3.new(Vector3.new(40, 0, 0), Vector3.new(56, 16, 16)), 4)
local same, rock = true, 0
for x = 1, 4 do for y = 1, 4 do for z = 1, 4 do
	same = same and a[x][y][z] == b[x][y][z]
	if m[x][y][z] == Enum.Material.Rock then rock += 1 end
end end end
print("paste", same, rock)
t:WriteVoxelChannels(Region3.new(Vector3.new(0, 40, 0), Vector3.new(8, 44, 4)), 4, {
	SolidMaterial = {{{Enum.Material.Air}}, {{Enum.Material.Sand}}},
	SolidOccupancy = {{{0}}, {{0.5}}},
	LiquidOccupancy = {{{1}}, {{0.5}}},
})
local ch = t:ReadVoxelChannels(Region3.new(Vector3.new(0, 40, 0), Vector3.new(8, 44, 4)), 4, {"SolidMaterial", "LiquidOccupancy"})
print("channels", ch.SolidMaterial[1][1][1].Name, ch.SolidMaterial[2][1][1].Name, ch.LiquidOccupancy[1][1][1], ch.SolidOccupancy == nil, tostring(ch.Size))
print("cells", tostring(t:CellCenterToWorld(1, 2, 3)), tostring(t:CellCornerToWorld(1, 2, 3)), tostring(t:WorldToCell(Vector3.new(5, -1, 9))))
local empty = t:CopyRegion(Region3int16.new(Vector3int16.new(100, 100, 100), Vector3int16.new(101, 101, 101)))
t:PasteRegion(empty, Vector3int16.new(10, 0, 0), false)
t:PasteRegion(empty, Vector3int16.new(0, 0, 0), true)
local all = t:CopyRegion(t.MaxExtents)
print("max", tostring(all.SizeInCells))
"#);
        let text = out.join("\n");
        assert!(text.contains("TerrainRegion 4, 4, 4 true"), "{text}");
        assert!(text.contains("paste true 27"), "{text}");
        assert!(text.contains("channels Air Sand 1 true 2, 1, 1"), "{text}");
        assert!(text.contains("cells 6, 10, 14 4, 8, 12 1, -1, 2"), "{text}");
        assert!(text.contains("max 64001, 64001, 64001"), "{text}");
        let rock = rustudio_core::terrain::material_index("Rock").unwrap();
        // pasteEmptyCells cleared the original's 2³ corner; the copy stayed.
        assert_eq!(v.get(0, 0, 0).0, 0);
        assert_eq!(v.get(2, 2, 2).0, rock);
        assert_eq!(v.get(11, 1, 1).0, rock);
        assert_eq!(v.get(0, 10, 0).0, rustudio_core::terrain::WATER);
        assert!((v.water(1, 10, 0) - 0.5).abs() < 0.01, "shoreline water {}", v.water(1, 10, 0));
    }

    #[test]
    fn terrain_scriptable_api_parity() {
        let (out, v) = run(r#"
local T = workspace.Terrain
local M = Enum.Material
local V = Vector3.new
local C16 = Vector3int16.new
T:Clear()

-- 1. FillBlock + Air carving + CountCells
T:FillBlock(CFrame.new(8, 8, 8), V(16, 16, 16), M.Grass)
print("block_count", T:CountCells())
T:FillBlock(CFrame.new(8, 8, 8), V(8, 8, 8), M.Air)
print("block_carved_count", T:CountCells())

-- 2. FillBall + radius 0 no-op
T:Clear()
T:FillBall(V(100, 10, 0), 0, M.Rock)
print("ball_zero", T:CountCells())
T:FillBall(V(0, 0, 0), 8, M.Rock)
local bm, bo = T:ReadVoxels(Region3.new(V(-8, -8, -8), V(8, 8, 8)), 4)
print("ball_center", bm[3][3][3].Name, math.round(bo[3][3][3] * 100), tostring(bm.Size), tostring(bo.Size))

-- 3. FillCylinder: local Y axis (tall along Y, narrow along X/Z) and rotated along X
T:Clear()
T:FillCylinder(CFrame.new(8, 16, 8), 32, 4, M.Slate)
local cm, _ = T:ReadVoxels(Region3.new(V(0, 0, 0), V(16, 32, 16)), 4)
-- Center column x=2..3, z=2..3 is solid from y=1..8; far X (x=1, y=4, z=2) is Air.
print("cyl_y", cm[2][4][2].Name, cm[2][8][2].Name, cm[1][4][2].Name)
T:Clear()
T:FillCylinder(CFrame.new(16, 8, 8) * CFrame.Angles(0, 0, math.pi / 2), 32, 4, M.Brick)
local rcm, _ = T:ReadVoxels(Region3.new(V(0, 0, 0), V(32, 16, 16)), 4)
-- Rotated cylinder extends along X (x=1..8 at y=2..3, z=2..3), not Y (y=4 is Air).
print("cyl_rot_x", rcm[2][2][2].Name, rcm[7][2][2].Name, rcm[4][4][2].Name)

-- 4. FillWedge: matches WedgePart (high face at +Z, low edge at -Z, sloped face -Z/+Y)
T:Clear()
T:FillWedge(CFrame.new(8, 8, 8), V(16, 16, 16), M.Sandstone)
local wm, wo = T:ReadVoxels(Region3.new(V(0, 0, 0), V(16, 16, 16)), 4)
-- z=4 (+Z, back): bottom y=1 full, top y=4 on slope (~0.5).
-- z=1 (-Z, front): bottom y=1 on slope (~0.5), top y=4 Air (0).
print("wedge_orient", wm[2][1][4].Name, math.round(wo[2][1][4] * 100), wm[2][4][1].Name, math.round(wo[2][4][1] * 100), math.round(wo[2][1][1] * 100), math.round(wo[2][4][4] * 100))

-- 5. FillRegion: resolution validation (non-4 errors), unaligned ExpandToGrid, and Air clear
local ok_bad_res = pcall(function()
	T:FillRegion(Region3.new(V(0, 0, 0), V(8, 8, 8)), 2, M.Grass)
end)
print("fillregion_bad_res", ok_bad_res)
T:Clear()
T:FillRegion(Region3.new(V(0.5, 0.5, 0.5), V(7.5, 7.5, 7.5)), 4, M.Mud)
print("fillregion_count", T:CountCells())
T:FillRegion(Region3.new(V(0, 0, 0), V(4, 8, 8)), 4, M.Air)
print("fillregion_cleared", T:CountCells())

-- 6. ReplaceMaterial: resolution validation + exact occupancy preservation
local ok_rep_res = pcall(function()
	T:ReplaceMaterial(Region3.new(V(0, 0, 0), V(8, 8, 8)), 8, M.Mud, M.Snow)
end)
print("replace_bad_res", ok_rep_res)
T:Clear()
local reg_rep = Region3.new(V(0, 0, 0), V(12, 4, 4))
T:WriteVoxels(reg_rep, 4,
	{{{M.Grass}}, {{M.Grass}}, {{M.Rock}}},
	{{{0.25}}, {{0.75}}, {{0.5}}}
)
local _, occ_before = T:ReadVoxels(reg_rep, 4)
T:ReplaceMaterial(reg_rep, 4, M.Grass, M.Snow)
local mat_after, occ_after = T:ReadVoxels(reg_rep, 4)
local occ_exact = occ_before[1][1][1] == occ_after[1][1][1] and occ_before[2][1][1] == occ_after[2][1][1]
print("replace_exact", mat_after[1][1][1].Name, mat_after[2][1][1].Name, mat_after[3][1][1].Name, occ_exact)

-- 7. ReadVoxels / WriteVoxels round-trip, .Size validation, Air / occ<=0 clearing, and error preservation
local ok_bad_size = pcall(function()
	local bad_m = {{{M.Grass}}}
	bad_m.Size = V(2, 2, 2)
	T:WriteVoxels(Region3.new(V(0, 0, 0), V(4, 4, 4)), 4, bad_m, {{{1}}})
end)
print("write_bad_size", ok_bad_size)
local ok_read_bad_res = pcall(function()
	return T:ReadVoxels(reg_rep, 2)
end)
-- Previous terrain edits must survive a failed pcall in the same step!
print("read_bad_res_kept", ok_read_bad_res, T:CountCells())
local rm, ro = T:ReadVoxels(reg_rep, 4)
T:WriteVoxels(reg_rep, 4, rm, ro)
local rm2, ro2 = T:ReadVoxels(reg_rep, 4)
print("rw_roundtrip", rm2[1][1][1] == rm[1][1][1], ro2[1][1][1] == ro[1][1][1], ro2[2][1][1] == ro[2][1][1], tostring(rm2.Size))
-- Zero occupancy / Air clears cell
T:WriteVoxels(Region3.new(V(0, 0, 0), V(8, 4, 4)), 4, {{{M.Air}}, {{M.Snow}}}, {{{1}}, {{0}}})
local cm_clear, co_clear = T:ReadVoxels(Region3.new(V(0, 0, 0), V(8, 4, 4)), 4)
print("write_air_zero", cm_clear[1][1][1].Name, co_clear[1][1][1], cm_clear[2][1][1].Name, co_clear[2][1][1])

-- 8. ReadVoxelChannels / WriteVoxelChannels including LiquidMaterial
T:Clear()
local reg_ch = Region3.new(V(0, 0, 0), V(8, 4, 4))
T:WriteVoxelChannels(reg_ch, 4, {
	SolidMaterial = {{{M.Air}}, {{M.Sand}}},
	SolidOccupancy = {{{0}}, {{0.5}}},
	LiquidMaterial = {{{M.Water}}, {{M.Water}}},
	LiquidOccupancy = {{{1}}, {{0.5}}},
})
local ch1 = T:ReadVoxelChannels(reg_ch, 4, {"SolidMaterial", "SolidOccupancy", "LiquidMaterial", "LiquidOccupancy"})
print("ch_liquid", ch1.LiquidMaterial[1][1][1].Name, ch1.LiquidMaterial[2][1][1].Name, ch1.SolidMaterial[2][1][1].Name, tostring(ch1.Size))
-- Clearing liquid via LiquidMaterial = Air leaves solid intact.
T:WriteVoxelChannels(reg_ch, 4, {
	LiquidMaterial = {{{M.Air}}, {{M.Air}}},
})
local ch2 = T:ReadVoxelChannels(reg_ch, 4, {"SolidMaterial", "LiquidMaterial", "LiquidOccupancy"})
print("ch_liquid_cleared", ch2.SolidMaterial[1][1][1].Name, ch2.SolidMaterial[2][1][1].Name, ch2.LiquidMaterial[1][1][1].Name, ch2.LiquidMaterial[2][1][1].Name, ch2.LiquidOccupancy[2][1][1])
local ok_bad_lm = pcall(function()
	T:WriteVoxelChannels(reg_ch, 4, { LiquidMaterial = {{{M.Grass}}, {{M.Water}}} })
end)
print("ch_bad_lm", ok_bad_lm)

-- 9. CopyRegion / PasteRegion (pasteEmptyCells true/false) + empty TerrainRegion + ConvertToSmooth security
T:Clear()
T:FillRegion(Region3.new(V(0, 0, 0), V(4, 4, 4)), 4, M.Grass)
-- Region (0..1, 0..0, 0..0): cell (0,0,0) = Grass, cell (1,0,0) = Air.
local copied = T:CopyRegion(Region3int16.new(C16(0, 0, 0), C16(1, 0, 0)))
local ok_conv_script = pcall(function() copied:ConvertToSmooth() end)
print("convert_script_denied", ok_conv_script)
print("region_props", tostring(copied.SizeInCells), copied.IsSmooth, T.IsSmooth, tostring(T.MaxExtents.Min), tostring(T.MaxExtents.Max))
T:FillRegion(Region3.new(V(40, 0, 0), V(48, 4, 4)), 4, M.Rock)
-- pasteEmptyCells = false preserves Rock at cell (11, 0, 0)
T:PasteRegion(copied, C16(10, 0, 0), false)
local pm1, _ = T:ReadVoxels(Region3.new(V(40, 0, 0), V(48, 4, 4)), 4)
print("paste_keep_empty", pm1[1][1][1].Name, pm1[2][1][1].Name)
-- pasteEmptyCells = true overwrites cell (11, 0, 0) with Air
T:PasteRegion(copied, C16(10, 0, 0), true)
local pm2, _ = T:ReadVoxels(Region3.new(V(40, 0, 0), V(48, 4, 4)), 4)
print("paste_clear_empty", pm2[1][1][1].Name, pm2[2][1][1].Name)
-- Pasting a freshly created empty TerrainRegion does not erase target cells.
local blank = Instance.new("TerrainRegion")
T:PasteRegion(blank, C16(10, 0, 0), true)
local pm3, _ = T:ReadVoxels(Region3.new(V(40, 0, 0), V(44, 4, 4)), 4)
print("paste_blank", tostring(blank.SizeInCells), pm3[1][1][1].Name)

-- 10. WorldToCell* (negative coords + prefer solid / empty on boundaries)
T:Clear()
T:FillRegion(Region3.new(V(0, 0, 0), V(4, 4, 4)), 4, M.Grass)
T:FillRegion(Region3.new(V(-8, 0, 0), V(-4, 4, 4)), 4, M.Rock)
print("wtc_neg", tostring(T:WorldToCell(V(-0.1, -4, -4.1))), tostring(T:CellCenterToWorld(-1, -2, -3)), tostring(T:CellCornerToWorld(-1, -2, -3)))
print("wtc_prefer_pos", tostring(T:WorldToCellPreferSolid(V(2, 4, 2))), tostring(T:WorldToCellPreferEmpty(V(2, 4, 2))))
print("wtc_prefer_low", tostring(T:WorldToCellPreferSolid(V(2, 0, 2))), tostring(T:WorldToCellPreferEmpty(V(2, 0, 2))))
print("wtc_prefer_neg", tostring(T:WorldToCellPreferSolid(V(-4, 2, 2))), tostring(T:WorldToCellPreferEmpty(V(-4, 2, 2))))

-- 11. Legacy SetCell / GetCell / GetWaterCell
T:SetCell(5, 0, 0, Enum.CellMaterial.Granite, Enum.CellBlock.Solid, Enum.CellOrientation.NegZ)
local gcm, gcb, gco = T:GetCell(5, 0, 0)
print("legacy_cell", gcm.Name, gcb.Name, gco.Name)
T:FillRegion(Region3.new(V(24, 0, 0), V(28, 4, 4)), 4, M.Water)
local is_w, wf, wd = T:GetWaterCell(6, 0, 0)
local not_w = T:GetWaterCell(5, 0, 0)
print("legacy_water", is_w, wf.Name, wd.Name, not_w)

-- 12. SetMaterialColor / GetMaterialColor (valid + reject Air/Water)
local custom = Color3.fromRGB(12, 34, 56)
T:SetMaterialColor(M.Grass, custom)
local got = T:GetMaterialColor(M.Grass)
print("mat_color", math.round(got.R * 255), math.round(got.G * 255), math.round(got.B * 255))
local ok_air_col = pcall(function() return T:GetMaterialColor(M.Air) end)
local ok_water_col = pcall(function() T:SetMaterialColor(M.Water, custom) end)
print("mat_color_reject", ok_air_col, ok_water_col)
"#);
        let lines: Vec<&str> = out
            .iter()
            .map(|l| l.split("  —  ").next().unwrap_or_default())
            .collect();
        let text = lines.join("\n");
        for want in [
            "block_count 64",
            "block_carved_count 56",
            "ball_zero 0",
            "ball_center Rock 100 4, 4, 4 4, 4, 4",
            "cyl_y Slate Slate Air",
            "cyl_rot_x Brick Brick Air",
            "wedge_orient Sandstone 100 Air 0 50 50",
            "fillregion_bad_res false",
            "fillregion_count 8",
            "fillregion_cleared 4",
            "replace_bad_res false",
            "replace_exact Snow Snow Rock true",
            "write_bad_size false",
            "read_bad_res_kept false 3",
            "rw_roundtrip true true true 3, 1, 1",
            "write_air_zero Air 0 Air 0",
            "ch_liquid Water Water Sand 2, 1, 1",
            "ch_liquid_cleared Air Sand Air Air 0",
            "ch_bad_lm false",
            "convert_script_denied false",
            "region_props 2, 1, 1 true true -32000, -32000, -32000 32000, 32000, 32000",
            "paste_keep_empty Grass Rock",
            "paste_clear_empty Grass Air",
            "paste_blank 0, 0, 0 Grass",
            "wtc_neg -1, -1, -2 -2, -6, -10 -4, -8, -12",
            "wtc_prefer_pos 0, 0, 0 0, 1, 0",
            "wtc_prefer_low 0, 0, 0 0, -1, 0",
            "wtc_prefer_neg -2, 0, 0 -1, 0, 0",
            "legacy_cell Granite Solid NegZ",
            "legacy_water true None NegX false",
            "mat_color 12 34 56",
            "mat_color_reject false false",
        ] {
            assert!(lines.iter().any(|l| *l == want), "missing `{want}` in:\n{text}");
        }
        // Final flushed SmoothGrid reflects cell (5,0,0) = Slate and (6,0,0) = Water.
        assert_eq!(v.get(5, 0, 0).0, rustudio_core::terrain::material_index("Slate").unwrap());
        assert_eq!(v.get(6, 0, 0).0, rustudio_core::terrain::WATER);
        assert!(!text.contains("isn't supported"), "unexpected unimplemented warning:\n{text}");

        // Under Plugin identity, Terrain:ConvertToSmooth() and TerrainRegion:ConvertToSmooth() succeed.
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("P").with_property(
                "Source",
                r#"
local T = workspace.Terrain
local r = T:CopyRegion(Region3int16.new(Vector3int16.new(0, 0, 0), Vector3int16.new(1, 1, 1)))
local r1 = r:ConvertToSmooth()
local r2 = T:ConvertToSmooth()
print("plugin_convert", r1 == nil, r2 == nil, r.IsSmooth, T.IsSmooth)
"#.to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Edit));
        rt.bind_globals().unwrap();
        rt.run_script_as(s, 5);
        let pout: Vec<String> = rt
            .leave()
            .output
            .into_iter()
            .map(|(_, t)| t.split("  —  ").next().unwrap_or_default().to_string())
            .collect();
        assert!(pout.iter().any(|l| l == "plugin_convert true true true true"), "{pout:?}");
    }

    #[test]
    fn terrain_flush_marks_smooth_grid_and_material_colors_dirty() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let terrain = d.find_child(ws, "Terrain").unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                r#"
workspace.Terrain:FillRegion(Region3.new(Vector3.new(0, 0, 0), Vector3.new(8, 4, 4)), 4, Enum.Material.Grass)
workspace.Terrain:SetMaterialColor(Enum.Material.Grass, Color3.fromRGB(50, 100, 150))
"#.to_string(),
            ),
        );
        // Snapshot journal cursor before running so we observe only the script's marks.
        let cursor = d.journal_end();

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        // Leave without stepping: Runtime::leave must flush SmoothGrid too.
        let w = rt.leave();
        let list = w.d().marks_since(cursor).expect("journal marks available");
        let smooth_u = ustr("SmoothGrid");
        let colors_u = ustr("MaterialColors");
        assert!(
            list.iter().any(|m| matches!(m, doc::Mark::Prop(r, k) if *r == terrain && *k == smooth_u)),
            "expected Mark::Prop(terrain, SmoothGrid) in {list:?}"
        );
        assert!(
            list.iter().any(|m| matches!(m, doc::Mark::Prop(r, k) if *r == terrain && *k == colors_u)),
            "expected Mark::Prop(terrain, MaterialColors) in {list:?}"
        );
        let v = rustudio_core::terrain::Voxels::from_dom(&w.d().dom).unwrap().unwrap();
        assert_eq!(v.count(), 2);
        assert_eq!(v.get(0, 0, 0).0, rustudio_core::terrain::material_index("Grass").unwrap());
        assert_eq!(v.get(1, 0, 0).0, rustudio_core::terrain::material_index("Grass").unwrap());
    }

    /// Runs `src` as a Script for `steps` frames on an empty place (no
    /// Baseplate / SpawnLocation, as Studio's blank place) and returns its
    /// printed lines and the number of terrain chunks rays meshed.
    fn run_terrain_rays(src: &str, steps: usize) -> (Vec<String>, usize) {
        let mut d = Document::new_place();
        if let Some(ws) = d.workspace() {
            let parts: Vec<Ref> = d
                .dom
                .get_by_ref(ws)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|r| d.class_of(*r).is_some_and(|c| c != "Terrain" && c != "Camera"))
                .collect();
            for r in parts {
                d.dom.destroy(r);
            }
        }
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..steps {
            rt.step(1.0 / 60.0);
        }
        let meshed = rt.lua.app_data_ref::<QueryCache>().map(|c| c.terrain_tris.len()).unwrap_or(0);
        let w = rt.leave();
        let out = w
            .output
            .into_iter()
            .map(|(_, t)| t.split("  —  ").next().unwrap_or_default().to_string())
            .collect();
        (out, meshed)
    }

    const RAY_FMT: &str = r#"
local function f(n) return string.format("%.3f", n) end
local function v(x) return f(x.X)..","..f(x.Y)..","..f(x.Z) end
local function show(name, r)
    print(name.." "..(r and ((r.Instance and r.Instance.Name or "nil").." "..v(r.Position).." n="..v(r.Normal).." "..r.Material.Name.." d="..f(r.Distance)) or "nil"))
end
local T = workspace.Terrain
"#;

    fn has(out: &[String], line: &str) {
        assert!(out.iter().any(|l| l == line), "missing {line:?} in:\n{}", out.join("\n"));
    }

    /// Water terrain: Studio's rays hit it unless IgnoreWater, on the water
    /// mesh moved half a voxel down; from inside water they pass through.
    /// Numbers from an offline Studio (water_probe, 2026-11-11). Before, every
    /// ray went through water to the ground under it.
    #[test]
    fn terrain_rays_hit_water() {
        let src = format!(
            "{RAY_FMT}{}",
            r#"
T:FillBlock(CFrame.new(0, -8, 0), Vector3.new(32, 16, 32), Enum.Material.Water)
T:FillBlock(CFrame.new(200, -5, 0), Vector3.new(32, 10, 32), Enum.Material.Water)
T:FillBlock(CFrame.new(200, -20, 0), Vector3.new(32, 20, 32), Enum.Material.Sand)
task.wait() task.wait()
show("top", workspace:Raycast(Vector3.new(0, 50, 0.5), Vector3.new(0, -100, 0)))
show("edge", workspace:Raycast(Vector3.new(15, 50, 0.5), Vector3.new(0, -100, 0)))
show("side", workspace:Raycast(Vector3.new(50, -8, 0.5), Vector3.new(-100, 0, 0)))
show("below", workspace:Raycast(Vector3.new(0.5, -40, 0.5), Vector3.new(0, 100, 0)))
show("inside_up", workspace:Raycast(Vector3.new(0.5, -4, 0.5), Vector3.new(0, 100, 0)))
show("lake", workspace:Raycast(Vector3.new(200.5, 50, 1), Vector3.new(0, -100, 0)))
local p = RaycastParams.new() p.IgnoreWater = true
show("lake_ignore", workspace:Raycast(Vector3.new(200.5, 50, 1), Vector3.new(0, -100, 0), p))
show("lake_inside", workspace:Raycast(Vector3.new(200.5, -3, 1), Vector3.new(0, -100, 0)))
local h, pos, n, m = workspace:FindPartOnRay(Ray.new(Vector3.new(200.5, 50, 1), Vector3.new(0, -100, 0)))
print("fpor "..tostring(h).." "..v(pos).." "..m.Name)
h, pos, n, m = workspace:FindPartOnRay(Ray.new(Vector3.new(200.5, 50, 1), Vector3.new(0, -100, 0)), nil, false, true)
print("fpor_ign "..tostring(h).." "..v(pos).." "..m.Name)
h, pos, n, m = workspace:FindPartOnRayWithWhitelist(Ray.new(Vector3.new(200.5, 50, 1), Vector3.new(0, -100, 0)), {T}, true)
print("white_ign "..tostring(h).." "..v(pos).." "..m.Name)
h, pos, n, m = workspace:FindPartOnRayWithIgnoreList(Ray.new(Vector3.new(200.5, 50, 1), Vector3.new(0, -100, 0)), {T})
print("miss "..tostring(h).." "..v(pos).." "..v(n).." "..tostring(m and m.Name))
"#
        );
        let (out, _) = run_terrain_rays(&src, 6);
        has(&out, "top Terrain 0.000,0.000,0.500 n=0.000,1.000,0.000 Water d=50.000");
        has(&out, "edge Terrain 15.000,-1.500,0.500 n=0.447,0.894,0.000 Water d=51.500");
        has(&out, "side Terrain 18.000,-8.000,0.500 n=1.000,0.000,0.000 Water d=32.000");
        has(&out, "below Terrain 0.500,-20.000,0.500 n=0.000,-1.000,0.000 Water d=20.000");
        has(&out, "inside_up nil");
        has(&out, "lake Terrain 200.500,0.000,1.000 n=0.000,1.000,0.000 Water d=50.000");
        has(&out, "lake_ignore Terrain 200.500,-7.984,1.000 n=0.000,1.000,0.000 Sand d=57.984");
        has(&out, "lake_inside Terrain 200.500,-7.984,1.000 n=0.000,1.000,0.000 Sand d=4.984");
        has(&out, "fpor Terrain 200.500,0.000,1.000 Water");
        has(&out, "fpor_ign Terrain 200.500,-7.984,1.000 Sand");
        has(&out, "white_ign Terrain 200.500,-7.984,1.000 Sand");
        // A miss gives Material Air (it was nil).
        has(&out, "miss nil 200.500,-50.000,1.000 0.000,0.000,0.000 Air");
    }

    /// Spherecast / Blockcast / Shapecast meet terrain (they only saw parts):
    /// Studio's distances, materials and contact normals.
    #[test]
    fn shapecasts_hit_terrain() {
        let src = format!(
            "{RAY_FMT}{}",
            r#"
T:FillBlock(CFrame.new(0, -10, 0), Vector3.new(64, 20, 64), Enum.Material.Brick)
T:FillBall(Vector3.new(100, 0, 0), 10, Enum.Material.Rock)
T:FillBlock(CFrame.new(200, -5, 0), Vector3.new(32, 10, 32), Enum.Material.Water)
task.wait() task.wait()
local function d(name, r)
    print(name.." "..(r and (r.Instance.Name.." "..r.Material.Name.." d="..f(r.Distance).." y="..f(r.Position.Y).." n="..(string.format("%.2f,%.2f,%.2f", r.Normal.X, r.Normal.Y, r.Normal.Z):gsub("%-0%.00", "0.00"))) or "nil"))
end
d("sphere", workspace:Spherecast(Vector3.new(0.3, 20, 0.7), 2, Vector3.new(0, -100, 0)))
d("sphere_ball", workspace:Spherecast(Vector3.new(103, 30, 0.7), 2, Vector3.new(0, -100, 0)))
d("sphere_water", workspace:Spherecast(Vector3.new(200.5, 20, 1), 2, Vector3.new(0, -100, 0)))
d("block", workspace:Blockcast(CFrame.new(0.3, 20, 0.7), Vector3.new(4, 2, 4), Vector3.new(0, -100, 0)))
d("block_rot", workspace:Blockcast(CFrame.new(0.3, 20, 0.7) * CFrame.Angles(0.3, 0.2, 0.5), Vector3.new(4, 2, 4), Vector3.new(0, -100, 0)))
d("block_side", workspace:Blockcast(CFrame.new(60, -10, 0), Vector3.new(2, 2, 2), Vector3.new(-100, 0, 0)))
local b = Instance.new("Part") b.Shape = Enum.PartType.Ball b.Size = Vector3.new(3, 3, 3) b.Anchored = true b.CFrame = CFrame.new(0.3, 20, 0.7) b.Parent = workspace
d("shape", workspace:Shapecast(b, Vector3.new(0, -100, 0)))
b:Destroy()
d("sphere_inside", workspace:Spherecast(Vector3.new(0.3, -5, 0.7), 2, Vector3.new(0, -100, 0)))
d("sphere_touching", workspace:Spherecast(Vector3.new(0.3, 1, 0.7), 2, Vector3.new(0, -100, 0)))
local ex = RaycastParams.new() ex.FilterDescendantsInstances = {T}
d("sphere_excluded", workspace:Spherecast(Vector3.new(0.3, 20, 0.7), 2, Vector3.new(0, -100, 0), ex))
"#
        );
        let (out, _) = run_terrain_rays(&src, 6);
        has(&out, "sphere Terrain Brick d=18.000 y=0.000 n=0.00,1.00,0.00");
        has(&out, "sphere_ball Terrain Rock d=16.629 y=11.710 n=0.50,0.83,0.25");
        has(&out, "sphere_water Terrain Water d=18.000 y=0.000 n=0.00,1.00,0.00");
        has(&out, "block Terrain Brick d=19.000 y=0.000 n=0.00,1.00,0.00");
        has(&out, "block_rot Terrain Brick d=17.591 y=0.000 n=0.00,1.00,0.00");
        assert!(out.iter().any(|l| l.starts_with("block_side Terrain Brick d=27.000")), "{out:?}");
        has(&out, "shape Terrain Brick d=18.500 y=0.000 n=0.00,1.00,0.00");
        has(&out, "sphere_inside nil");
        has(&out, "sphere_touching nil");
        has(&out, "sphere_excluded nil");
    }

    /// Solid terrain against Studio: FillBlock / FillBall / WriteVoxels
    /// surfaces, include / exclude, rays from inside, long rays, far
    /// terrain, edits seen the frame after (not the same frame), and
    /// Mouse.Hit's terrain ray.
    #[test]
    fn terrain_rays_match_studio() {
        let src = format!(
            "{RAY_FMT}{}",
            r#"
T:FillBlock(CFrame.new(0, -10, 0), Vector3.new(64, 20, 64), Enum.Material.Grass)
T:FillBall(Vector3.new(100, 0, 0), 10, Enum.Material.Rock)
T:FillBlock(CFrame.new(20000, -10, 20000), Vector3.new(16, 20, 16), Enum.Material.Mud)
task.wait() task.wait()
show("center", workspace:Raycast(Vector3.new(0.3, 50, 0.7), Vector3.new(0, -100, 0)))
show("edge", workspace:Raycast(Vector3.new(31.5, 50, 5), Vector3.new(0, -100, 0)))
show("side", workspace:Raycast(Vector3.new(60, -10, 5.3), Vector3.new(-100, 0, 0)))
show("ball", workspace:Raycast(Vector3.new(105.3, 50, 2.1), Vector3.new(0, -100, 0)))
show("far", workspace:Raycast(Vector3.new(20001.3, 50, 20001.7), Vector3.new(0, -100, 0)))
show("long", workspace:Raycast(Vector3.new(0.3, 9000, 0.7), Vector3.new(0, -10000, 0)))
show("inside", workspace:Raycast(Vector3.new(0.3, -5, 0.7), Vector3.new(0, -100, 0)))
local inc = RaycastParams.new() inc.FilterType = Enum.RaycastFilterType.Include inc.FilterDescendantsInstances = {T}
show("include", workspace:Raycast(Vector3.new(0.3, 50, 0.7), Vector3.new(0, -100, 0), inc))
local exc = RaycastParams.new() exc.FilterDescendantsInstances = {T}
show("exclude", workspace:Raycast(Vector3.new(0.3, 50, 0.7), Vector3.new(0, -100, 0), exc))
show("edit_before", workspace:Raycast(Vector3.new(500.5, 50, 0.5), Vector3.new(0, -100, 0)))
T:FillBlock(CFrame.new(500, 0, 0), Vector3.new(8, 8, 8), Enum.Material.Ice)
show("edit_now", workspace:Raycast(Vector3.new(500.5, 50, 0.5), Vector3.new(0, -100, 0)))
task.wait()
show("edit_after", workspace:Raycast(Vector3.new(500.5, 50, 0.5), Vector3.new(0, -100, 0)))
"#
        );
        let (out, _) = run_terrain_rays(&src, 8);
        has(&out, "center Terrain 0.300,2.000,0.700 n=0.000,1.000,0.000 Grass d=48.000");
        has(&out, "edge Terrain 31.500,0.250,5.000 n=0.447,0.894,0.000 Grass d=49.750");
        has(&out, "side Terrain 34.000,-10.000,5.300 n=1.000,0.000,0.000 Grass d=26.000");
        has(&out, "ball Terrain 105.300,10.247,2.100 n=-0.097,0.995,0.037 Rock d=39.753");
        has(&out, "far Terrain 20001.301,2.000,20001.699 n=0.000,1.000,0.000 Mud d=48.000");
        has(&out, "long Terrain 0.300,2.000,0.700 n=0.000,1.000,0.000 Grass d=8998.000");
        has(&out, "inside nil");
        has(&out, "include Terrain 0.300,2.000,0.700 n=0.000,1.000,0.000 Grass d=48.000");
        has(&out, "exclude nil");
        has(&out, "edit_before nil");
        has(&out, "edit_now nil");
        assert!(out.iter().any(|l| l.starts_with("edit_after Terrain 500.500,5.13")), "{out:?}");
    }

    /// A long ray over sparse terrain meshes only the chunks next to stored
    /// voxels: on a big generated map every empty chunk along a 12000-stud
    /// ray was meshed (4.5 ms a ray on a 2.78M-voxel place, 1600 rays 7 s; Studio 17 ms).
    #[test]
    fn long_terrain_rays_skip_empty_chunks() {
        let src = format!(
            "{RAY_FMT}{}",
            r#"
T:FillBlock(CFrame.new(0, -10, 0), Vector3.new(16, 20, 16), Enum.Material.Grass)
T:FillBlock(CFrame.new(6000, 4000, 6000), Vector3.new(16, 20, 16), Enum.Material.Grass)
T:FillBlock(CFrame.new(-6000, -4000, -6000), Vector3.new(16, 20, 16), Enum.Material.Grass)
task.wait() task.wait()
for i = 0, 9 do
    show("r"..i, workspace:Raycast(Vector3.new(0.5 + i, 5000, 0.5), Vector3.new(0, -12000, 0)))
end
"#
        );
        let (out, meshed) = run_terrain_rays(&src, 6);
        has(&out, "r0 Terrain 0.500,2.000,0.500 n=0.000,1.000,0.000 Grass d=4998.000");
        assert!(meshed < 12, "{meshed} chunks meshed for one column");
    }

    /// The play mouse's terrain ray (Mouse.Hit / Mouse.Target), which only
    /// saw parts: Studio's Mouse.Hit lies on the surface Raycast meets,
    /// water included.
    #[test]
    fn mouse_ray_sees_terrain() {
        let mut d = Document::new_place();
        let rt = Runtime::new().unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                "workspace.Terrain:FillBlock(CFrame.new(400, -8, 300), Vector3.new(32, 16, 32), Enum.Material.Water)".to_string(),
            ),
        );
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        let hit = mouse_terrain_hit(&rt.lua, Vec3::new(400.3, 60.0, 330.7), Vec3::new(0.0, -60.0, -30.0).normalize(), 10000.0);
        let w = rt.leave();
        let (r, t) = hit.expect("mouse over the lake hits terrain");
        assert_eq!(w.d().class_of(r).map(|c| c.to_string()).as_deref(), Some("Terrain"));
        let p = Vec3::new(400.3, 60.0, 330.7) + Vec3::new(0.0, -60.0, -30.0).normalize() * t;
        assert!(p.y.abs() < 1e-3, "water surface at {p}");
    }

    /// Dev probe (ignored): runs the Luau file in $RUSTUDIO_PROBE as a
    /// Script and prints its output.
    #[test]
    #[ignore]
    fn probe_file() {
        let Ok(path) = std::env::var("RUSTUDIO_PROBE") else { return };
        let src = std::fs::read_to_string(path).unwrap();
        let mut d = match std::env::var("RUSTUDIO_PROBE_PLACE") {
            Ok(p) => Document::open(std::path::Path::new(&p)).unwrap(),
            Err(_) => Document::new_place(),
        };
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        if let Some(Ok(v)) = rustudio_core::terrain::Voxels::from_dom(&d.dom) {
            println!("probe: terrain {} voxels, bounds {:?}", v.count(), v.world_bounds());
        }
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..600 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        for (_, t) in w.output {
            println!("{t}");
        }
    }

    #[test]
    fn break_joints_uses_graph_and_big_aabb_culls_rays() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let src = r#"
            local ws = workspace
            -- Part inside a Model, plus an external Weld parented to Workspace touching it.
            local m = Instance.new("Model"); m.Name = "M"; m.Parent = ws
            local a = Instance.new("Part"); a.Name = "A"; a.Anchored = true; a.CFrame = CFrame.new(0, 5, 0); a.Parent = m
            local b = Instance.new("Part"); b.Name = "B"; b.Anchored = true; b.CFrame = CFrame.new(0, 8, 0); b.Parent = ws
            local w = Instance.new("Weld"); w.Name = "ExtWeld"; w.Part0 = b; w.Part1 = a; w.Parent = b
            local big = Instance.new("Part"); big.Name = "Huge"; big.Anchored = true; big.Size = Vector3.new(300, 10, 300); big.CFrame = CFrame.new(500, 0, 500); big.Parent = ws
            m:BreakJoints()
            assert(b:FindFirstChild("ExtWeld") == nil, "BreakJoints must remove external weld touching model part")
            -- Ray hitting the huge part (in QueryGrid.big) must hit; ray far away must miss.
            local h1 = ws:FindPartOnRayWithIgnoreList(Ray.new(Vector3.new(500, 20, 500), Vector3.new(0, -40, 0)), {})
            assert(h1 == big, "ray should hit huge part: " .. tostring(h1))
            local h2 = ws:FindPartOnRayWithIgnoreList(Ray.new(Vector3.new(-500, 20, -500), Vector3.new(0, -40, 0)), {})
            assert(h2 == nil, "distant ray should miss huge part: " .. tostring(h2))
            print("OK")
        "#;
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..5 {
            rt.step(1.0 / 60.0);
        }
        let w = rt.leave();
        assert!(w.output.iter().any(|(_, t)| t.contains("OK")), "output: {:?}", w.output);
        assert_eq!(w.output.len(), 1, "unexpected output/errors: {:?}", w.output);
    }

    #[test]
    fn resolve_load_asset_bytes_prefers_remote_model_over_ledger_fbx() {
        let fbx = b"Kaydara FBX Binary  \0\x1a\0";
        let rbxm = b"<roblox!\x89\xff\x0d\x0a\x1a\x0a";
        let png = b"\x89PNG\r\n\x1a\n";

        // 1. Uploaded FBX in ledger + remote converted .rbxm -> returns Model (not synthetic rbxtemp FBX).
        let mut remote_calls = 0;
        let got = resolve_load_asset_bytes(101, None, Some(fbx), None, || {
            remote_calls += 1;
            Ok(rbxm.to_vec())
        })
        .unwrap();
        assert_eq!(got, LoadedAssetBytes::Model(rbxm.to_vec()));
        assert_eq!(remote_calls, 1);

        // 2. Uploaded FBX in ledger + cached .rbxm -> returns cached Model without calling remote.
        let mut remote_calls = 0;
        let got = resolve_load_asset_bytes(102, None, Some(fbx), Some(rbxm), || {
            remote_calls += 1;
            Err("should not fetch".into())
        })
        .unwrap();
        assert_eq!(got, LoadedAssetBytes::Model(rbxm.to_vec()));
        assert_eq!(remote_calls, 0);

        // 3. Uploaded FBX in ledger + offline/refused -> falls back to ledger FBX.
        let got = resolve_load_asset_bytes(103, None, Some(fbx), None, || Err("signed out".into()))
            .unwrap();
        assert_eq!(got, LoadedAssetBytes::Fbx(fbx.to_vec()));

        // 4. Local-only FBX (RUSTUDIO_LOCAL_ASSETS / asset-sources.json) -> uses FBX directly.
        let mut remote_calls = 0;
        let got = resolve_load_asset_bytes(104, Some(fbx), None, None, || {
            remote_calls += 1;
            Ok(rbxm.to_vec())
        })
        .unwrap();
        assert_eq!(got, LoadedAssetBytes::Fbx(fbx.to_vec()));
        assert_eq!(remote_calls, 0);

        // 5. Ledger PNG skips PNG and fetches converted Model; offline errors cleanly.
        let got = resolve_load_asset_bytes(105, None, Some(png), None, || Ok(rbxm.to_vec()))
            .unwrap();
        assert_eq!(got, LoadedAssetBytes::Model(rbxm.to_vec()));
        assert!(resolve_load_asset_bytes(106, None, Some(png), None, || Err("signed out".into())).is_err());
    }

    #[test]
    fn create_mesh_part_async_writes_mesh_content_and_physical_config_data() {
        use rustudio_physics::physics_mesh::{
            self, Geometry, FIDELITY_BOX, FIDELITY_DEFAULT, FIDELITY_HULL, FIDELITY_PRECISE,
        };

        let mesh_id = "rbxtemp://test-create-meshpart-lprism";
        rustudio_core::assets::register_generated(
            mesh_id,
            rustudio_physics::collision::l_prism_obj().into_bytes(),
        );

        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let src = format!(
            r#"
            local AS = game:GetService("AssetService")
            local c = Content.fromUri("{mesh_id}")
            local fids = {{
                {{ "Box", Enum.CollisionFidelity.Box }},
                {{ "Hull", Enum.CollisionFidelity.Hull }},
                {{ "Default", Enum.CollisionFidelity.Default }},
                {{ "Precise", Enum.CollisionFidelity.PreciseConvexDecomposition }},
            }}
            for _, entry in fids do
                local mp = AS:CreateMeshPartAsync(c, {{ CollisionFidelity = entry[2] }})
                mp.Name = "MP_" .. entry[1]
                mp.Parent = workspace
                assert(mp.MeshId == "{mesh_id}", mp.MeshId)
                assert(mp.MeshContent.Uri == "{mesh_id}", tostring(mp.MeshContent.Uri))
            end
            local dst = Instance.new("MeshPart")
            dst.Name = "MP_Applied"
            dst.Parent = workspace
            dst:ApplyMesh(workspace.MP_Default)
            print("OK")
            "#
        );
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Edit));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            rt.step(1.0 / 60.0);
            if rt.lua.app_data_ref::<World>().is_some_and(|w| w.output.iter().any(|(_, t)| t.contains("OK"))) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let w = rt.leave();
        assert!(w.output.iter().any(|(_, t)| t.contains("OK")), "output: {:?}", w.output);

        let ws = w.d().workspace().unwrap();
        for (name, expected_fid) in [
            ("MP_Box", FIDELITY_BOX),
            ("MP_Hull", FIDELITY_HULL),
            ("MP_Default", FIDELITY_DEFAULT),
            ("MP_Precise", FIDELITY_PRECISE),
            ("MP_Applied", FIDELITY_DEFAULT),
        ] {
            let r = w
                .d()
                .find_named(ws, name)
                .unwrap_or_else(|| panic!("missing {name}"));
            let inst = w.d().dom.get_by_ref(r).unwrap();
            assert_eq!(
                inst.properties.get(&ustr("MeshId")),
                Some(&Variant::ContentId(mesh_id.into())),
                "{name} MeshId"
            );
            assert_eq!(
                inst.properties.get(&ustr("MeshContent")),
                Some(&Variant::Content(rbx_dom_weak::types::Content::from_uri(mesh_id))),
                "{name} MeshContent"
            );
            let Some(Variant::SharedString(ss)) = inst.properties.get(&ustr("PhysicalConfigData")) else {
                panic!("{name} missing PhysicalConfigData");
            };
            let decoded = physics_mesh::decode(ss.data()).expect("decode CSGPHS v8");
            if expected_fid == FIDELITY_BOX {
                assert!(matches!(decoded, Geometry::Block), "{name} should encode Block");
            } else {
                let Geometry::Pieces(p) = decoded else {
                    panic!("{name} expected Pieces");
                };
                assert_eq!(p.fidelity, expected_fid, "{name} fidelity");
                if expected_fid == FIDELITY_HULL {
                    assert_eq!(p.hulls.len(), 1);
                } else {
                    assert!(p.hulls.len() >= 2, "{name} expected >= 2 hulls, got {}", p.hulls.len());
                }
            }
            assert!(matches!(
                inst.properties.get(&ustr("UnscaledVolume")),
                Some(Variant::Float32(v)) if *v > 0.0
            ));
            assert!(matches!(
                inst.properties.get(&ustr("UnscaledCofm")),
                Some(Variant::Vector3(_))
            ));
            assert!(matches!(
                inst.properties.get(&ustr("UnscaledVolInertiaDiags")),
                Some(Variant::Vector3(_))
            ));
            assert!(matches!(
                inst.properties.get(&ustr("UnscaledVolInertiaOffDiags")),
                Some(Variant::Vector3(_))
            ));
        }
    }

    /// `GetPartsInPart` tests a MeshPart's stored `PhysicalConfigData` convex
    /// pieces rather than falling through to its bounding box: a probe inside
    /// a concave L-prism's empty notch must NOT overlap it, while a probe
    /// inside its solid arm must.
    #[test]
    fn get_parts_in_part_uses_physical_config_data_pieces() {
        let mesh_id = "rbxtemp://test-getpartsinpart-lprism";
        rustudio_core::assets::register_generated(
            mesh_id,
            rustudio_physics::collision::l_prism_obj().into_bytes(),
        );
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let src = format!(
            r#"
            local AS = game:GetService("AssetService")
            local mp = AS:CreateMeshPartAsync(Content.fromUri("{mesh_id}"), {{
                CollisionFidelity = Enum.CollisionFidelity.PreciseConvexDecomposition,
            }})
            mp.Name = "LPrism"
            mp.Anchored = true
            mp.Size = Vector3.new(20, 20, 10)
            mp.CFrame = CFrame.new(0, 50, 0)
            mp.Parent = workspace

            local ov = OverlapParams.new()
            ov.FilterType = Enum.RaycastFilterType.Include
            ov.FilterDescendantsInstances = {{ mp }}

            local probe = Instance.new("Part")
            probe.Anchored = true
            probe.CanCollide = false
            probe.Size = Vector3.new(2, 2, 2)

            -- Inside the empty upper-right notch (+5, +5, 0) of the 20x20x10 L-prism:
            -- inside the AABB, outside every convex hull piece.
            probe.CFrame = CFrame.new(5, 55, 0)
            local notchHits = #workspace:GetPartsInPart(probe, ov)

            -- Inside the solid lower-left arm (-5, -5, 0): must overlap.
            probe.CFrame = CFrame.new(-5, 45, 0)
            local solidHits = #workspace:GetPartsInPart(probe, ov)

            print("OVERLAP", notchHits, solidHits)
            "#
        );
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("T")
                .with_property("Source", src),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            rt.step(1.0 / 60.0);
            if rt.lua.app_data_ref::<World>().is_some_and(|w| w.output.iter().any(|(_, t)| t.contains("OVERLAP"))) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let w = rt.leave();
        assert!(
            w.output.iter().any(|(_, t)| t.contains("OVERLAP 0 1")),
            "expected notch=0 solid=1, got output: {:?}",
            w.output
        );
    }

    /// Setting `tool.Parent = Character` on either Client or Server requests
    /// that character's Humanoid to equip the tool, and moving it back to a
    /// Backpack requests unequip — matching `Humanoid:EquipTool` / `UnequipTools`.
    #[test]
    fn script_tool_parent_into_character_asks_to_equip_on_both_sides() {
        let run = |side: crate::runtime::Side| {
            let rt = Runtime::new().unwrap();
            let mut w = World::new(Document::new_place(), RunMode::Play);
            w.side = side;
            rt.enter(w);
            rt.bind_globals().unwrap();
            rt.lua.load(r#"
                character = Instance.new("Model", workspace)
                humanoid = Instance.new("Humanoid", character)
                backpack = Instance.new("Backpack", workspace)
                tool = Instance.new("Tool", backpack)
                other = Instance.new("Folder", workspace)
                tool.Parent = character
                tool.Parent = backpack
                tool.Parent = other
                tool.Parent = backpack
                Instance.new("Part", character).Parent = backpack
            "#).exec().unwrap();
            let g = |name: &str| opt_inst(&rt.lua.globals().get::<Value>(name).unwrap()).unwrap();
            let (humanoid, tool) = (g("humanoid"), g("tool"));
            let requests = std::mem::take(&mut world(&rt.lua).unwrap().requests.equip);
            (requests, humanoid, tool)
        };
        for side in [crate::runtime::Side::Client, crate::runtime::Side::Server] {
            let (requests, humanoid, tool) = run(side);
            assert_eq!(requests, vec![(humanoid, Some(tool)), (humanoid, None)], "side={side:?}");
        }
    }

    #[test]
    fn spatial_queries_full_parity() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            -- 1. Rotated GetPartBoundsInBox & GetPartBoundsInRadius (exact OBB, not AABB)
            local bar = Instance.new("Part", workspace)
            bar.Name = "RotBar"
            bar.Anchored = true
            bar.Size = Vector3.new(20, 2, 2)
            bar.CFrame = CFrame.new(0, 50, 0) * CFrame.Angles(0, math.rad(45), 0)

            -- (5, 50, 5) is inside bar's world AABB but far from the rotated bar (which lies along (1, 0, -1))
            assert(#workspace:GetPartBoundsInBox(CFrame.new(5, 50, 5), Vector3.new(1, 1, 1)) == 0, "rotated OBB box corner must miss")
            assert(#workspace:GetPartBoundsInBox(CFrame.new(5, 50, -5), Vector3.new(1, 1, 1)) == 1, "rotated OBB box body must hit")
            -- Rotated query box hitting an axis-aligned part only along its diagonal
            assert(#workspace:GetPartBoundsInBox(CFrame.new(5, 50, 5) * CFrame.Angles(0, math.rad(45), 0), Vector3.new(1, 1, 1)) == 0)
            -- Negative extents clamp to 0 cleanly even when rotated
            assert(#workspace:GetPartBoundsInBox(CFrame.new(0, 50, 0) * CFrame.Angles(0, math.rad(45), 0), Vector3.new(-2, 2, 2)) == 1, "negative extent must clamp to 0 and hit center")
            -- Sphere vs OBB
            assert(#workspace:GetPartBoundsInRadius(Vector3.new(5, 50, 5), 1.5) == 0, "sphere vs rotated OBB corner must miss")
            assert(#workspace:GetPartBoundsInRadius(Vector3.new(5, 50, -5), 0.5) == 1, "sphere vs rotated OBB body must hit")

            -- MaxParts on GetPartBoundsInRadius
            local p1 = Instance.new("Part", workspace); p1.Anchored = true; p1.Size = Vector3.new(2,2,2); p1.CFrame = CFrame.new(100, 50, 0)
            local p2 = Instance.new("Part", workspace); p2.Anchored = true; p2.Size = Vector3.new(2,2,2); p2.CFrame = CFrame.new(101, 50, 0)
            local p3 = Instance.new("Part", workspace); p3.Anchored = true; p3.Size = Vector3.new(2,2,2); p3.CFrame = CFrame.new(102, 50, 0)
            local mp = OverlapParams.new(); mp.MaxParts = 2
            assert(#workspace:GetPartBoundsInRadius(Vector3.new(101, 50, 0), 5, mp) == 2, "MaxParts must cap radius results")

            -- 2. OverlapParams.Tolerance expands query volume outward (0..=0.05)
            local target = Instance.new("Part", workspace)
            target.Name = "TolTarget"
            target.Anchored = true
            target.Size = Vector3.new(2, 2, 2)
            target.CFrame = CFrame.new(200, 50, 0)
            -- Box from x=201.03..203.03 leaves a 0.03 stud gap to target's +X face at 201.0
            local ov0 = OverlapParams.new(); ov0.Tolerance = 0.02
            local ov1 = OverlapParams.new(); ov1.Tolerance = 0.04
            assert(#workspace:GetPartBoundsInBox(CFrame.new(202.03, 50, 0), Vector3.new(2, 2, 2), ov0) == 0, "tol 0.02 must miss 0.03 gap")
            assert(#workspace:GetPartBoundsInBox(CFrame.new(202.03, 50, 0), Vector3.new(2, 2, 2), ov1) == 1, "tol 0.04 must hit 0.03 gap")
            assert(#workspace:GetPartBoundsInRadius(Vector3.new(202.03, 50, 0), 1.0, ov0) == 0, "radius tol 0.02 must miss")
            assert(#workspace:GetPartBoundsInRadius(Vector3.new(202.03, 50, 0), 1.0, ov1) == 1, "radius tol 0.04 must hit")
            local probe = Instance.new("Part"); probe.Size = Vector3.new(2, 2, 2); probe.CFrame = CFrame.new(202.03, 50, 0)
            assert(#workspace:GetPartsInPart(probe, ov0) == 0, "GetPartsInPart tol 0.02 must miss")
            assert(#workspace:GetPartsInPart(probe, ov1) == 1, "GetPartsInPart tol 0.04 must hit")
            assert(not pcall(function() ov0.Tolerance = 0.1 end), "Tolerance > 0.05 must error")
            assert(not pcall(function() ov0.Tolerance = -0.01 end), "Tolerance < 0 must error")

            -- 3. BruteForceAllSlow bypasses CanQuery=false AND RespectCanCollide, while keeping CollisionGroup & Filter
            local PS = game:GetService("PhysicsService")
            PS:RegisterCollisionGroup("Ghost")
            PS:CollisionGroupSetCollidable("Default", "Ghost", false)
            local hidden = Instance.new("Part", workspace)
            hidden.Name = "Hidden"
            hidden.Anchored = true
            hidden.CanCollide = false
            hidden.CanQuery = false
            hidden.Size = Vector3.new(4, 4, 4)
            hidden.CFrame = CFrame.new(300, 50, 0)
            local rp = RaycastParams.new(); rp.RespectCanCollide = true
            assert(workspace:Raycast(Vector3.new(300, 60, 0), Vector3.new(0, -20, 0), rp) == nil)
            rp.BruteForceAllSlow = true
            local rhit = workspace:Raycast(Vector3.new(300, 60, 0), Vector3.new(0, -20, 0), rp)
            assert(rhit ~= nil and rhit.Instance == hidden, "BruteForceAllSlow raycast must hit CanQuery=false + CanCollide=false even with RespectCanCollide")
            local op = OverlapParams.new(); op.RespectCanCollide = true; op.BruteForceAllSlow = true
            assert(#workspace:GetPartBoundsInBox(CFrame.new(300, 50, 0), Vector3.new(1, 1, 1), op) == 1, "BruteForceAllSlow overlap must hit")
            -- CollisionGroup still filters under BruteForceAllSlow
            hidden.CollisionGroup = "Ghost"
            assert(workspace:Raycast(Vector3.new(300, 60, 0), Vector3.new(0, -20, 0), rp) == nil, "CollisionGroup must still filter under BruteForceAllSlow")
            assert(#workspace:GetPartBoundsInBox(CFrame.new(300, 50, 0), Vector3.new(1, 1, 1), op) == 0, "CollisionGroup must still filter overlap under BruteForceAllSlow")

            -- 4. WorldModel isolation (even when WorldModel is parented under Workspace!)
            local wm = Instance.new("WorldModel", workspace)
            local wp = Instance.new("Part", wm)
            wp.Name = "WorldModelPart"
            wp.Anchored = true
            wp.Size = Vector3.new(4, 4, 4)
            wp.CFrame = CFrame.new(400, 50, 0)
            local wp2 = Instance.new("Part", wm)
            wp2.Anchored = true
            wp2.Size = Vector3.new(4, 4, 4)
            wp2.CFrame = CFrame.new(402, 50, 0)
            -- Workspace queries must NOT see WorldModel descendants
            assert(workspace:Raycast(Vector3.new(400, 60, 0), Vector3.new(0, -20, 0)) == nil, "workspace:Raycast must ignore WorldModel parts")
            assert(#workspace:GetPartBoundsInBox(CFrame.new(400, 50, 0), Vector3.new(2, 2, 2)) == 0, "workspace:GetPartBoundsInBox must ignore WorldModel parts")
            assert(#workspace:GetPartBoundsInRadius(Vector3.new(400, 50, 0), 2) == 0, "workspace:GetPartBoundsInRadius must ignore WorldModel parts")
            assert(workspace:IsRegion3Empty(Region3.new(Vector3.new(399, 49, -1), Vector3.new(401, 51, 1))), "workspace:IsRegion3Empty must ignore WorldModel")
            -- WorldModel queries MUST see its own parts (cast at x=399 so only wp is under the ray, not wp2 at x=400..404)
            local wh = wm:Raycast(Vector3.new(399, 60, 0), Vector3.new(0, -20, 0))
            assert(wh ~= nil and wh.Instance == wp, "WorldModel:Raycast must hit its part")
            local wsh = wm:Spherecast(Vector3.new(399, 60, 0), 0.5, Vector3.new(0, -20, 0))
            assert(wsh ~= nil and wsh.Instance == wp, "WorldModel:Spherecast must hit its part")
            local wbh = wm:Blockcast(CFrame.new(399, 60, 0), Vector3.new(1, 1, 1), Vector3.new(0, -20, 0))
            assert(wbh ~= nil and wbh.Instance == wp, "WorldModel:Blockcast must hit its part")
            local wfh = wm:FindPartOnRay(Ray.new(Vector3.new(399, 60, 0), Vector3.new(0, -20, 0)))
            assert(wfh == wp, "WorldModel:FindPartOnRay must hit its part")
            assert(#wm:GetPartBoundsInBox(CFrame.new(400, 50, 0), Vector3.new(1, 1, 1)) == 2, "WorldModel:GetPartBoundsInBox must hit both overlapping parts")
            assert(#wm:GetPartBoundsInRadius(Vector3.new(399, 50, 0), 0.5) == 1, "WorldModel:GetPartBoundsInRadius must hit wp")
            assert(not wm:IsRegion3Empty(Region3.new(Vector3.new(399, 49, -1), Vector3.new(401, 51, 1))), "WorldModel:IsRegion3Empty must see its part")
            assert(wm:ArePartsTouchingOthers({wp}), "WorldModel:ArePartsTouchingOthers must see wp2")
            assert(#wp:GetTouchingParts() == 1 and wp:GetTouchingParts()[1] == wp2, "BasePart:GetTouchingParts must work inside WorldModel")

            -- 5. Same-frame Terrain overlap in GetPartBoundsInBox / GetPartBoundsInRadius / GetPartsInPart
            local terrain = workspace.Terrain
            terrain:FillBlock(CFrame.new(500, 50, 0), Vector3.new(12, 12, 12), Enum.Material.Grass)
            local boxHits = workspace:GetPartBoundsInBox(CFrame.new(500, 50, 0), Vector3.new(2, 2, 2))
            assert(#boxHits == 1 and boxHits[1] == terrain, "same-frame Terrain must hit GetPartBoundsInBox")
            local radHits = workspace:GetPartBoundsInRadius(Vector3.new(500, 58, 0), 3)
            assert(#radHits == 1 and radHits[1] == terrain, "same-frame Terrain surface must hit GetPartBoundsInRadius")
            local missHits = workspace:GetPartBoundsInBox(CFrame.new(500, 75, 0), Vector3.new(2, 2, 2))
            assert(#missHits == 0, "air above Terrain must miss GetPartBoundsInBox")
            local tprobe = Instance.new("Part"); tprobe.Size = Vector3.new(2, 2, 2); tprobe.CFrame = CFrame.new(500, 50, 0)
            local pipHits = workspace:GetPartsInPart(tprobe)
            assert(#pipHits == 1 and pipHits[1] == terrain, "same-frame Terrain must hit GetPartsInPart")
        "#).exec().unwrap();
        let _ = rt.leave();
    }
}

/// Humanoid:EquipTool / UnequipTools in this DataModel at once: tools held
/// by the humanoid's character go to its player's Backpack (or where the
/// new tool came from), then `tool`, if any, into the character.
fn equip_now(lua: &Lua, humanoid: Ref, tool: Option<Ref>) -> mlua::Result<()> {
    let (model, held, backpack) = {
        let w = world(lua)?;
        let d = w.d();
        let Some(model) = d.dom.get_by_ref(humanoid).map(|h| h.parent()).filter(|m| m.is_some()) else {
            return Ok(());
        };
        if let Some(t) = tool {
            let ok = d.dom.get_by_ref(t).is_some_and(|i| rustudio_core::doc::is_a(&i.class, "BackpackItem"));
            if !ok || d.dom.get_by_ref(t).map(|i| i.parent()) == Some(model) {
                return Ok(());
            }
        }
        let held: Vec<Ref> = d
            .dom
            .get_by_ref(model)
            .map(|m| m.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter(|c| d.dom.get_by_ref(*c).is_some_and(|i| rustudio_core::doc::is_a(&i.class, "Tool")))
            .collect();
        // The player whose Character this is, and its Backpack.
        let players = d.dom.root().children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "Players"));
        let player = players.and_then(|ps| {
            d.dom.get_by_ref(ps)?.children().iter().copied().find(|p| matches!(d.prop(*p, "Character"), Some(Variant::Ref(m)) if m == model))
        });
        let backpack = player
            .and_then(|p| d.dom.get_by_ref(p)?.children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|i| i.class == "Backpack")))
            .or_else(|| tool.and_then(|t| d.dom.get_by_ref(t).map(|i| i.parent())).filter(|p| p.is_some()));
        (model, held, backpack)
    };
    let dest = backpack.unwrap_or_else(Ref::none);
    for t in held {
        set_parent(lua, t, dest)?;
    }
    if let Some(t) = tool {
        set_parent(lua, t, model)?;
    }
    Ok(())
}

/// A script setting a Tool's Parent: into a character with a
/// Humanoid it is that Humanoid's equip, from a character into a Backpack its
/// unequip, as when the Humanoid itself did it (`Humanoid:EquipTool` /
/// `UnequipTools`). The play session takes the request the same way: the
/// tool's Equipped / Unequipped fire on both sides and the hand holds it.
/// Roblox's Backpack CoreScript equips this way, not by EquipTool
/// (`EquipNewTool`: `tool.Parent = Character`, "Switch back to above line
/// after EquipTool is fixed", Studio 0.744 ExtraContent
/// CoreScripts/Modules/BackpackScript.lua; the CorePackages copy Play loads
/// has `UnequipTools` among its constants and no `EquipTool`). Read before
/// the move; None when it is neither.
pub(crate) fn script_tool_move(lua: &Lua, tool: Ref, new_parent: Ref) -> mlua::Result<Option<(Ref, Option<Ref>)>> {
    let w = world(lua)?;
    if w.mode == RunMode::Edit {
        return Ok(None);
    }
    let d = w.d();
    if !d.dom.get_by_ref(tool).is_some_and(|i| rustudio_core::doc::is_a(&i.class, "BackpackItem")) {
        return Ok(None);
    }
    let old = d.dom.get_by_ref(tool).map(|i| i.parent()).unwrap_or_else(Ref::none);
    if old == new_parent {
        return Ok(None);
    }
    let in_ws = |m: Ref| d.workspace().is_some_and(|ws| d.is_ancestor(ws, m));
    let humanoid_of = |m: Ref| {
        if !in_ws(m) {
            return None;
        }
        d.dom.get_by_ref(m).filter(|i| rustudio_core::doc::is_a(&i.class, "Model"))?.children().iter().copied().find(|c| d.class_of(*c).is_some_and(|k| k == "Humanoid"))
    };
    if let Some(h) = humanoid_of(new_parent) {
        if w.side == Side::Client {
            // Client Parent writes into Character only replicate to the server from the player's Backpack.
            let from_backpack = d.class_of(old).is_some_and(|k| k == "Backpack");
            if !from_backpack {
                return Ok(None);
            }
        }
        return Ok(Some((h, Some(tool))));
    }
    let to_backpack = d.class_of(new_parent).is_some_and(|k| k == "Backpack");
    Ok(humanoid_of(old).filter(|_| to_backpack).map(|h| (h, None)))
}

#[cfg(test)]
mod billboard_layout_tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rbx_dom_weak::types::{UDim, UDim2};

    #[test]
    fn billboard_gui_rect_uses_drawn_layout_on_descendant_dirty() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let bb = doc.dom.insert(
            ws,
            InstanceBuilder::new("BillboardGui").with_property(
                "Size",
                UDim2::new(UDim::new(9.4, 0), UDim::new(7.59, 0)),
            ),
        );
        let child = doc.dom.insert(
            bb,
            InstanceBuilder::new("Frame").with_property(
                "Size",
                UDim2::new(UDim::new(1.0, 0), UDim::new(0.25, 0)),
            ),
        );
        let scale = doc.dom.insert(
            child,
            InstanceBuilder::new("UIScale").with_property("Scale", 1.4f32),
        );
        let mut w = World::new(doc, RunMode::Run);
        w.input.device.screen = [1280.0, 720.0];
        w.input.gui_layout.insert(
            bb,
            crate::gui::GuiBox {
                pos: [500.0, 300.0],
                size: [150.0, 120.0],
                rot: 0.0,
                text: None,
                text_fits: true,
                canvas_fit: None,
                canvas: None,
                window: None,
            },
        );
        // Simulate UIScale.Scale mutating on hit, marking ancestors layout_dirty.
        w.layout_dirty.insert(scale);
        w.layout_dirty.insert(child);
        w.layout_dirty.insert(bb);
        let b = abs_now(&mut w, child);
        assert!(
            (b.size[0] - 210.0).abs() < 0.5 && (b.size[1] - 42.0).abs() < 0.5,
            "expected child sized against drawn BillboardGui [150, 120] * 1.4 = [210, 42], got {:?}",
            b.size
        );
    }
}
