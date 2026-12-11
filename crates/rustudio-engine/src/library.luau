-- rustudio engine library: services and members written in Luau, following
-- the public Roblox docs. Loaded once per runtime after the prelude.
local create, fire = ...
local M = __rs_lua_methods
-- The running thread's identity (src/security.rs; the globals go after load).
local rs_identity = __rs_identity
local rs_call_action = __rs_call_action
local rs_get_script_owner = __rs_get_script_owner
local rs_spawn_with_identity = __rs_spawn_with_identity

-- Studio's micro-profiler markers (no profiler here). Their stack lives
-- for one resumption of a thread (__rs_profile: +1 / -1, false when there
-- was nothing open); an end after a yield warns as Studio does (Place B's
-- RbxCharacterSounds AtomicBinding, whose bound function waits).
pcall(function()
    function debug.profilebegin(label) __rs_profile(1, label) end
    function debug.profileend()
        if __rs_profile(-1) then return end
        local src, line = debug.info(2, "sl")
        warn(string.format("debug.profileEnd() - No active profile annotation. At: Stack Begin\nScript '%s', Line %d\nStack End",
            tostring(src), tonumber(line) or 0))
    end
end)

------------------------------------------------------------ legacy globals
ypcall = pcall
Spawn = spawn
Delay = delay
ElapsedTime = elapsedTime
function version() return "0.2.0 (rustudio)" end
-- A plugin's thread (identity 5) also prints its asset id: -2 for a local
-- plugin (measured in Studio 0.747).
local rs_plugin_asset = __rs_plugin_asset
function printidentity(prefix)
    local id = rs_identity()
    local label = if type(prefix) == "string" or type(prefix) == "number" then tostring(prefix) else "Current identity is"
    print(label .. " " .. id)
    if id == 5 then print("Current asset id is " .. rs_plugin_asset()) end
end
function LoadLibrary(name)
    error("LoadLibrary is no longer available in Roblox ('" .. tostring(name) .. "' can't be loaded)", 2)
end
-- settings(): Studio's GlobalSettings ("Global Settings") and its items,
-- Instances as in Studio (Vinegar 0.747: GetChildren in this order). The
-- Studio Settings dialog's members (Studio, Physics, Rendering, Network,
-- Diagnostics) read and write src/studio_settings.rs's store through
-- src/domains/services.rs. Made on first use, as UserSettings.
local SETTINGS_ITEMS = {
    {"GameSettings", "Game Options"}, {"LuaSettings", "Lua"}, {"DebugSettings", "Diagnostics"},
    {"PhysicsSettings", "Physics"}, {"Studio", "Studio"}, {"NetworkSettings", "Network"},
    {"RenderSettings", "Rendering"}, {"TaskScheduler", "Task Scheduler"},
}
local global_settings
local function make_settings()
    if global_settings ~= nil and not pcall(function() return global_settings.Name end) then
        global_settings = nil
    end
    if global_settings == nil then
        global_settings = create("GlobalSettings")
        global_settings.Name = "Global Settings"
        for _, it in SETTINGS_ITEMS do
            local o = create(it[1])
            o.Name = it[2]
            o.Parent = global_settings
        end
    end
    return global_settings
end
local function fake_signal()
    return { Connect = function() return { Disconnect = function() end, Connected = true } end, Wait = function() return task.wait() end }
end
-- A plain Luau signal for objects that aren't Instances.
local LuaSignal = {}
LuaSignal.__index = LuaSignal
local lua_signal_by_owner = {}
local lua_waiters_by_owner = {}
-- A userdata like the engine's signals (typeof "RBXScriptSignal").
function LuaSignal.new() return __rs_make_signal({ handlers = {}, waiters = {} }, LuaSignal) end
local function lua_signal_connect(self, fn, once)
    local ident = rs_identity()
    local owner = if rs_get_script_owner then rs_get_script_owner(fn) else 0
    local c = { Connected = true, fn = fn, ident = ident, owner = owner, once = once == true }
    local list = self.handlers
    function c.Disconnect()
        if not c.Connected then return end
        c.Connected = false
        local i = table.find(list, c)
        if i then table.remove(list, i) end
        if owner ~= 0 then
            local set = lua_signal_by_owner[owner]
            if set then
                set[c] = nil
                if next(set) == nil then lua_signal_by_owner[owner] = nil end
            end
        end
    end
    c.disconnect = c.Disconnect
    table.insert(list, c)
    if owner ~= 0 then
        local set = lua_signal_by_owner[owner]
        if not set then set = {}; lua_signal_by_owner[owner] = set end
        set[c] = true
    end
    return c
end
function LuaSignal:Connect(fn)
    return lua_signal_connect(self, fn, false)
end
LuaSignal.connect = LuaSignal.Connect
function LuaSignal:Once(fn)
    return lua_signal_connect(self, fn, true)
end
function LuaSignal:Wait()
    local th = coroutine.running()
    local owner = if rs_get_script_owner then rs_get_script_owner() else 0
    local w = { th = th, list = self.waiters, owner = owner }
    table.insert(self.waiters, w)
    if owner ~= 0 then
        local set = lua_waiters_by_owner[owner]
        if not set then set = {}; lua_waiters_by_owner[owner] = set end
        set[w] = true
    end
    return coroutine.yield()
end
function LuaSignal:Fire(...)
    for _, c in table.clone(self.handlers) do
        if c.Connected then
            if c.once then c.Disconnect() end
            if rs_spawn_with_identity then
                rs_spawn_with_identity("LuaSignal", c.ident, c.owner, c.fn, ...)
            else
                task.spawn(c.fn, ...)
            end
        end
    end
    local waiters = self.waiters
    if #waiters > 0 then
        self.waiters = {}
        for _, w in waiters do
            if w.owner ~= 0 then
                local set = lua_waiters_by_owner[w.owner]
                if set then
                    set[w] = nil
                    if next(set) == nil then lua_waiters_by_owner[w.owner] = nil end
                end
            end
            if coroutine.status(w.th) == "suspended" then
                task.spawn(w.th, ...)
            end
        end
    end
end

-- UserSettings():GetService("UserGameSettings"): the player's client
-- settings with Studio's defaults (MouseSensitivity measured in an offline Studio);
-- changes fire Changed / GetPropertyChangedSignal like an Instance. The
-- engine reads RotationType (shift-lock and first person turn the
-- character with the camera).
local ugs_values = {
    MouseSensitivity = 0.52,
    MouseSensitivityFirstPerson = Vector2.new(1, 1),
    MouseSensitivityThirdPerson = Vector2.new(1, 1),
    ComputerCameraMovementMode = Enum.ComputerCameraMovementMode.Default,
    ComputerMovementMode = Enum.ComputerMovementMode.Default,
    TouchCameraMovementMode = Enum.TouchCameraMovementMode.Default,
    TouchMovementMode = Enum.TouchMovementMode.Default,
    ControlMode = Enum.ControlMode.MouseLockSwitch,
    RotationType = Enum.RotationType.MovementRelative,
    SavedQualityLevel = Enum.SavedQualitySetting.Automatic,
    GraphicsQualityLevel = 0,
    QualityResetLevel = 0,
    FramerateCap = 0,
    MasterVolume = 1,
    MasterVolumeStudio = 1,
    PartyVoiceVolume = 1,
    VoiceChatVolume = 1,
    Fullscreen = false,
    GamepadCameraSensitivity = 0.2,
    CameraYInverted = false,
    IsUsingCameraYInverted = false,
    IsUsingGamepadCameraSensitivity = false,
    VREnabled = false,
    VRSmoothRotationEnabled = false,
    VRSmoothRotationEnabledCustomOption = false,
    VRThirdPersonFollowCamEnabled = false,
    VRThirdPersonFollowCamEnabledCustomOption = false,
    VRRotationIntensity = 1,
    VignetteEnabled = true,
    VignetteEnabledCustomOption = true,
    HasEverUsedVR = false,
    ChatVisible = true,
    PlayerListVisible = true,
    PerformanceStatsVisible = false,
    BadgeVisible = true,
    AllTutorialsDisabled = true,
    ChatTranslationEnabled = false,
    ChatTranslationFTUXShown = true,
    ChatTranslationToggleEnabled = true,
    ChatTranslationLocale = "en-us",
    DefaultCameraID = "",
    HapticStrength = 0,
    MaxQualityEnabled = false,
    MicroProfilerWebServerEnabled = false,
    MicroProfilerWebServerIP = "",
    MicroProfilerWebServerPort = 0,
    OnScreenProfilerEnabled = false,
    OnboardingsCompleted = "",
    PlayerHeight = 5,
    PlayerNamesEnabled = true,
    PreferredTextSize = Enum.PreferredTextSize.Medium,
    StudioPreferredTextSize = Enum.PreferredTextSize.Medium,
    PeoplePageLayout = (function()
        local ok, v = pcall(function() return Enum.PeoplePageLayout.Card end)
        return ok and v or nil
    end)(),
    PreferredTransparency = 1,
    ReadAloud = false,
    ReducedMotion = false,
    StartMaximized = false,
    StartScreenPosition = Vector2.zero,
    StartScreenSize = Vector2.new(1280, 720),
    UIScaleMultiplierHundredths = 100,
    UiNavigationKeyBindEnabled = true,
    UsedCoreGuiIsVisibleToggle = false,
    UsedCustomGuiIsVisibleToggle = false,
    UsedHideHudShortcut = false,
}
-- Studio's are Instances: a
-- UserSettings named "GlobalBasicSettings" holding the UserGameSettings;
-- their properties read and write `ugs_values` (src/domains/services.rs),
-- Changed fires as for any Instance. Made on first use (the library loads
-- before the runtime has a document).
local user_settings, user_game_settings
local function make_user_settings()
    -- Made again if the first one went away (destroyed or collected while
    -- unparented): UserSettings() always answers a live object.
    if user_settings ~= nil and not pcall(function() return user_settings.Name end) then
        user_settings = nil
    end
    if user_settings == nil then
        user_settings = create("UserSettings")
        user_settings.Name = "GlobalBasicSettings"
        user_game_settings = create("UserGameSettings")
        user_game_settings.Name = "GameSettings"
        user_game_settings.Parent = user_settings
    end
    return user_settings
end
__rs_user_game_settings = ugs_values
-- User feature flags as Studio answers them (offline Studio, UserSettings():
-- IsUserFeatureEnabled, 2026-11-01); unknown names error like Studio's.
local user_features = {
    UserAllowAbilityControls = true, UserAllowAbilityControlsBonus = true, UserAnimateRemoveEmoteChatHook = false,
    UserAnimationAbilityManagerFixed = false, UserClickToMoveSupportAgentCanClimb2 = true, UserCurrentCameraUpdate2 = true,
    UserDynamicThumbstickSafeAreaUpdate = true, UserExcludeNonCollidableForPathfinding = true, UserFixCameraFPError = true,
    UserFixOrbitalCameraAzimuth = true, UserFixStuckShiftLock = true, UserFixVRCameraGamepadReset = true,
    UserFixVRImmersionAutoRotate = false, UserPlayerConnectionMemoryLeak = true, UserPlayerScriptsSupportMicroGamepad = true,
    UserPlayerScriptsSupportTVRemoteKeycodes = true, UserPSFixCameraControllerReset = true, UserPSSinkUnknownTouchEvents = false,
    UserPSTextboxResetCameraInput = true, UserRaycastUpdateAPI2 = true, UserVRRecenterOnExternalTeleport = true,
    -- Round 19, asked by the corpus games' own PlayerModules (Place B, Place C
    -- Run, Place A); UserAllowDisableCustomAnims2 and UserPortraitPopperFix
    -- error in Studio too. UserNewPoppercam4 picks the Popper camera.
    UserAnimateScaleRun = true, UserBetterHandlingVehicleInputStates = true, UserClickToMoveFollowPathRefactor = true,
    UserFixMovementCameraStraightDown = true, UserFixZoomClampingIssues = true, UserMakeThumbstickDynamic = false,
    UserNavigationClickToMoveSkipPassedWaypoints = true, UserNewPoppercam4 = true, UserNoMoreKeyboardPan = true,
    UserNoUpdateOnLoop = true, UserPointerActionsInPlayerScripts = false, UserPoppercamLooseOpacityThreshold = true,
    UserTheMovementModeInquisition = true, UserThirdGamepadZoomStep = true, UserTouchSensitivityAdjust = true,
    -- Studio 0.747 (Vinegar, 2026-11-12: checks/humanoid-physics/feel), the
    -- flags its StarterPlayer.PlayerModule and Animate ask for.
    UserAbilitiesUserInterfaceA = true, UserAbilitiesUserInterfaceB = true, UserAbilitiesUserInterfaceC = false,
    UserCCLNoSwimAnimationsFix = true, UserControlModuleDisabledUpdate = false, UserDisableForceLocalHumanoidPrediction = true,
    UserDoubleJumpButtonFix = true, UserNavigationClickToMoveNoDirectPath = true, UserPSIASClickToMoveRelaxTeleport = true,
    UserPSUseBindToAnimation = true, UserPlayerScriptsBindActivateOnIAS = true, UserPlayerScriptsCCLIntegrationD = true,
    UserPlayerScriptsCCLIntegrationDGA = false, UserPlayerScriptsClassicThumbstickRenameUI = true,
    UserPlayerScriptsFixSAuthRenderStepMove = true, UserPlayerScriptsFixTouchJumpVisibility = true,
    UserPlayerScriptsImportWaitForAbilitiesFolder = false, UserPlayerScriptsPlayerControlState2 = true,
    UserPlayerScriptsPlayerControlState2GA = false, UserPlayerScriptsRefactor1 = true, UserPlayerScriptsRefactor2 = true,
    UserPlayerScriptsResetDTTouchOnCreate = true, UserPlayerScriptsTaskDeferSimulation = true,
    UserServerAuthorityDontSetAutoRotate = true, UserVRFixCameraCloseArticulation = true,
    UserVRSkipOcclusionInFirstPerson = true,
}
function M.IsUserFeatureEnabled(self, name)
    local v = user_features[name]
    if v == nil then error("Flag " .. tostring(name) .. " does not exist", 0) end
    return v
end
-- UserSettings():GetService / FindService and settings():GetService (only
-- UserSettings and GlobalSettings dispatch here): an item by class name.
function M.GetService(self, name)
    if global_settings ~= nil and self == global_settings then
        for _, c in global_settings:GetChildren() do
            if c.ClassName == name then return c end
        end
        return nil
    end
    if name == "UserGameSettings" then make_user_settings() return user_game_settings end
    return nil
end
M.FindService = M.GetService
-- settings() wants the Plugin capability, which game scripts lack (Adonis
-- kicks a client whose pcall(settings) succeeds, "Tampering with Client
-- [read rt0001]"). src/security.rs replaces this with a C function that
-- checks the calling thread's identity; this one only hands it the value.
function settings() return make_settings() end
function UserSettings() return make_user_settings() end
-- The Stats service (created on first use, as GetService does).
function stats() return game:GetService("Stats") end
-- Roblox's collectgarbage takes only "count" and wants its argument.
do
    local cg = collectgarbage
    function collectgarbage(opt, ...)
        if opt == nil then error("missing argument #1 to 'collectgarbage' (string expected)", 2) end
        return cg(opt, ...)
    end
end

------------------------------------------------------------------- Debris
function M.AddItem(self, item, lifetime)
    lifetime = tonumber(lifetime) or 10
    delay(lifetime, function()
        if item and item.Parent ~= nil then
            pcall(item.Destroy, item)
        end
    end)
end

------------------------------------------------------------- TweenService
local PI = math.pi
local function bounce_out(t)
    if t < 1 / 2.75 then return 7.5625 * t * t
    elseif t < 2 / 2.75 then t -= 1.5 / 2.75; return 7.5625 * t * t + 0.75
    elseif t < 2.5 / 2.75 then t -= 2.25 / 2.75; return 7.5625 * t * t + 0.9375
    else t -= 2.625 / 2.75; return 7.5625 * t * t + 0.984375 end
end
local ease_in = {
    Linear = function(t) return t end,
    Sine = function(t) return 1 - math.cos(t * PI / 2) end,
    Quad = function(t) return t * t end,
    Cubic = function(t) return t * t * t end,
    Quart = function(t) return t ^ 4 end,
    Quint = function(t) return t ^ 5 end,
    Exponential = function(t) return t == 0 and 0 or 2 ^ (10 * (t - 1)) end,
    Circular = function(t) return 1 - math.sqrt(math.max(0, 1 - t * t)) end,
    Back = function(t) local s = 1.70158; return t * t * ((s + 1) * t - s) end,
    Elastic = function(t)
        if t == 0 or t == 1 then return t end
        return -(2 ^ (10 * (t - 1))) * math.sin((t - 1.075) * (2 * PI) / 0.3)
    end,
    Bounce = function(t) return 1 - bounce_out(1 - t) end,
}
local function ease(alpha, style, direction)
    local f = ease_in[style] or ease_in.Quad
    alpha = math.clamp(alpha, 0, 1)
    if style == "Linear" then return alpha end
    if direction == "In" then return f(alpha)
    elseif direction == "InOut" then
        if alpha < 0.5 then return f(alpha * 2) / 2 end
        return 1 - f((1 - alpha) * 2) / 2
    end
    return 1 - f(1 - alpha) -- Out (the default)
end

-- TweenService runs natively (src/domains/anim_tween.rs): Create, Play /
-- Pause / Cancel, PlaybackState / Instance / TweenInfo, the frame step.
-- `ease` above stays for pose easing (its Elastic period is 0.3).
M.GetValue = function(self, alpha, style, direction) return __rs_tween_ease(alpha, style, direction) end
function M.Create(self, ...)
    -- Frame events (and with them the tween step) go to RunService.
    game:GetService("RunService")
    return __rs_tween_create(...)
end

-- GuiObject:TweenPosition / TweenSize / TweenSizeAndPosition (Roblox docs):
-- (end, easingDirection = Out, easingStyle = Quad, time = 1, override =
-- false, callback(Enum.TweenStatus)). A running GUI tween of the object is
-- only replaced when `override` is true; returns whether it started.
local gui_tweens = setmetatable({}, { __mode = "k" })
local function gui_cast_name(v)
    local t = typeof(v)
    if t == "number" then return "double"
    elseif t == "boolean" then return "bool"
    elseif t == "table" then return if #v > 0 or next(v) == nil then "Array" else "Dictionary"
    elseif t == "function" then return "Function"
    elseif t == "CFrame" then return "CoordinateFrame"
    elseif t == "Enum" or t == "Enums" or t == "thread" or t == "userdata" then return "null"
    else return t end
end
local function gui_tween(obj, method_name, goals, dir, style, t, override, cb)
    if cb ~= nil and type(cb) ~= "function" then
        local cn = gui_cast_name(cb)
        if cn ~= "null" then
            error("Unable to cast " .. cn .. " to Function", 0)
        end
        cb = nil
    end
    if override ~= nil then
        if type(override) == "boolean" then
            -- ok
        elseif type(override) == "string" and (override:lower() == "true" or override:lower() == "false") then
            override = override:lower() == "true"
        else
            error("Unable to cast " .. gui_cast_name(override) .. " to bool", 0)
        end
    end
    local dur = 1
    if t ~= nil then
        if type(t) == "number" then
            dur = t
        else
            error("Unable to cast " .. gui_cast_name(t) .. " to float", 0)
        end
    end
    local function enum_of(e, v, default)
        if v == nil then return default end
        if typeof(v) == "EnumItem" then
            if tostring(v.EnumType) ~= e then
                error("Unable to cast " .. tostring(v.EnumType) .. " to " .. e, 0)
            end
            return v
        end
        if type(v) == "string" then
            local ok, item = pcall(function() return Enum[e][v] end)
            if ok and item then return item end
            error("Unable to cast string to " .. e, 0)
        end
        error("Unable to cast " .. gui_cast_name(v) .. " to " .. e, 0)
    end
    local style_item = enum_of("EasingStyle", style, Enum.EasingStyle.Quad)
    local dir_item = enum_of("EasingDirection", dir, Enum.EasingDirection.Out)
    if style_item == Enum.EasingStyle.Spring or style_item == Enum.EasingStyle.Bezier then
        error("GuiObject:" .. method_name .. " does not support Enum.EasingStyle.Spring or Enum.EasingStyle.Bezier", 0)
    end
    if not obj:IsDescendantOf(game) then
        error("Can only tween objects in the workspace", 0)
    end
    local running = gui_tweens[obj]
    if running and not running.done then
        if not override then return false end
        running.tween:Cancel()
    end
    local info = TweenInfo.new(dur, style_item, dir_item)
    local tw = game:GetService("TweenService"):Create(obj, info, goals)
    local rec = { tween = tw, done = false }
    gui_tweens[obj] = rec
    tw.Completed:Connect(function(state)
        rec.done = true
        if type(cb) == "function" then
            task.spawn(cb, state == Enum.PlaybackState.Completed and Enum.TweenStatus.Completed or Enum.TweenStatus.Canceled)
        end
    end)
    tw:Play()
    return true
end
function M.TweenPosition(self, pos, dir, style, t, override, cb)
    return gui_tween(self, "TweenPosition", { Position = pos }, dir, style, t, override, cb)
end
M.TweenPositionInternal = M.TweenPosition
function M.TweenSize(self, size, dir, style, t, override, cb)
    return gui_tween(self, "TweenSize", { Size = size }, dir, style, t, override, cb)
end
M.TweenSizeInternal = M.TweenSize
function M.TweenSizeAndPosition(self, size, pos, dir, style, t, override, cb)
    return gui_tween(self, "TweenSizeAndPosition", { Size = size, Position = pos }, dir, style, t, override, cb)
end
M.TweenSizeAndPositionInternal = M.TweenSizeAndPosition

-- Humanoid:GetLimb(part) → Enum.Limb (R6 and R15 names), GetBodyPartR15(part) →
-- Enum.BodyPartR15, GetMoveVelocity() = MoveDirection × WalkSpeed.
local limbs = {
    Head = "Head",
    Torso = "Torso", UpperTorso = "Torso", LowerTorso = "Torso",
    ["Left Arm"] = "LeftArm", LeftUpperArm = "LeftArm", LeftLowerArm = "LeftArm", LeftHand = "LeftArm",
    ["Right Arm"] = "RightArm", RightUpperArm = "RightArm", RightLowerArm = "RightArm", RightHand = "RightArm",
    ["Left Leg"] = "LeftLeg", LeftUpperLeg = "LeftLeg", LeftLowerLeg = "LeftLeg", LeftFoot = "LeftLeg",
    ["Right Leg"] = "RightLeg", RightUpperLeg = "RightLeg", RightLowerLeg = "RightLeg", RightFoot = "RightLeg",
}
function M.GetLimb(self, part)
    return Enum.Limb[limbs[part and part.Name or ""] or "Unknown"]
end
function M.GetBodyPartR15(self, part)
    local ok, e = pcall(function() return Enum.BodyPartR15[part.Name] end)
    return ok and e or Enum.BodyPartR15.Unknown
end
function M.GetMoveVelocity(self)
    return self.MoveDirection * self.WalkSpeed
end
-- Instance:GetActor(): the nearest Actor ancestor (or itself), else nil.
function M.GetActor(self)
    local cur = self
    while cur do
        if cur:IsA("Actor") then return cur end
        cur = cur.Parent
    end
    return nil
end

-- Actor messaging. One Luau state per side here, so a parallel handler
-- runs like a serial one (task.desynchronize / synchronize are no-ops);
-- either kind runs at the next resumption point after SendMessage.
local actor_topics = setmetatable({}, { __mode = "k" })
local function actor_copy(v, seen)
    local tv = type(v)
    if tv == "function" or tv == "thread" then return nil end
    if tv == "userdata" then
        local tof = typeof(v)
        if tof == "userdata" then return nil end
        return v
    end
    if tv ~= "table" then return v end
    if seen[v] then error("tables cannot be cyclic", 0) end
    seen[v] = true
    local out = {}
    local arr_n = #v
    local has_dict = false
    for k in v do
        local tk = type(k)
        if tk == "boolean" or tk == "function" or tk == "thread" then
            error("Invalid table key type used", 0)
        end
        if tk ~= "number" or k < 1 or k > arr_n or k ~= math.floor(k) then
            has_dict = true
        end
    end
    if arr_n > 0 and not has_dict then
        for i = 1, arr_n do
            out[i] = actor_copy(v[i], seen)
        end
    elseif arr_n > 0 then
        -- mixed table: Roblox SendMessage keeps array indices only
        for i = 1, arr_n do
            out[i] = actor_copy(v[i], seen)
        end
    else
        for k, val in v do
            local nk = k
            if type(k) == "number" then
                if k == math.floor(k) and k >= 1 then
                    nk = k
                else
                    nk = tostring(math.floor(k))
                end
            elseif typeof(k) == "Instance" then
                nk = "<Instance> (" .. tostring(k) .. ")"
            elseif type(k) ~= "string" then
                nk = tostring(k)
            end
            local cv = actor_copy(val, seen)
            if cv ~= nil then out[nk] = cv end
        end
    end
    seen[v] = nil
    return out
end
local function bind_message(actor, topic, fn)
    if fn == nil then error("Argument 2 missing or nil", 0) end
    if type(fn) ~= "function" then error("Unable to cast " .. typeof(fn) .. " to Function", 0) end
    if topic == nil then error("Argument 1 missing or nil", 0) end
    topic = tostring(topic)
    local topics = actor_topics[actor]
    if not topics then topics = {}; actor_topics[actor] = topics end
    local list = topics[topic]
    if not list then list = {}; topics[topic] = list end
    local c = { Connected = true, fn = fn }
    function c.Disconnect() c.Connected = false; local i = table.find(list, c); if i then table.remove(list, i) end end
    c.disconnect = c.Disconnect
    table.insert(list, c)
    return c
end
function M.BindToMessage(self, topic, fn) return bind_message(self, topic, fn) end
function M.BindToMessageParallel(self, topic, fn) return bind_message(self, topic, fn) end
function M.SendMessage(self, topic, ...)
    if topic == nil then error("Argument 1 missing or nil", 0) end
    if not self:IsDescendantOf(game) then
        error("Actor:SendMessage may only be called on Actors attached to the DataModel.", 0)
    end
    topic = tostring(topic)
    local raw = table.pack(...)
    -- Validate all arguments upfront (e.g. cyclic tables, invalid key types)
    local validated = table.create(raw.n)
    for i = 1, raw.n do
        validated[i] = actor_copy(raw[i], {})
    end
    local actor = self
    task.defer(function()
        local list = actor_topics[actor] and actor_topics[actor][topic]
        if not list then return end
        for _, c in table.clone(list) do
            if c.Connected then
                local delivery = table.create(raw.n)
                for i = 1, raw.n do
                    delivery[i] = actor_copy(validated[i], {})
                end
                task.spawn(c.fn, table.unpack(delivery, 1, raw.n))
            end
        end
    end)
end
-- (Named: Studio's read "synchronize"/"desynchronize" in debug.info.)
if not task.synchronize then function task.synchronize() end end
if not task.desynchronize then function task.desynchronize() end end

------------------------------------------------------------ AnimationTrack
-- Tracks play KeyframeSequences (registered with KeyframeSequenceProvider,
-- or an animation asset: the local asset store, the cache, else public asset
-- delivery in the background) and write each joint's Motor6D.Transform every
-- frame before physics, as Roblox's Animator does. Priorities layer from
-- Core up: each level's tracks blend by weight (normalised when they add up
-- past 1) and cover the levels below by their total weight (up to all of
-- it). Play / Stop / AdjustWeight fade over fadeTime (0.1 s default). A
-- track whose asset is still downloading has Length 0 and starts once it
-- arrives; one that can't be loaded stays at Length 0 and moves nothing.
local registered, reg_seq = {}, 0 -- "rbxtemp://kfs/n" → KeyframeSequence
local sequences = {} -- AnimationId → parsed sequence, or false

function M.RegisterKeyframeSequence(self, kfs)
    if not game:GetService("RunService"):IsStudio() then
        error("Usage error: RegisterKeyframeSequence can only be called in Studio.", 2)
    end
    if typeof(kfs) ~= "Instance" or not kfs:IsA("KeyframeSequence") then
        error("RegisterKeyframeSequence: KeyframeSequence expected", 2)
    end
    reg_seq += 1
    local id = "rbxtemp://kfs/" .. reg_seq
    registered[id] = kfs
    return id
end
function M.RegisterAnimationClip(self, clip)
    if not game:GetService("RunService"):IsStudio() then
        error("Usage error: RegisterAnimationClip can only be called in Studio.", 2)
    end
    if typeof(clip) ~= "Instance" or not clip:IsA("AnimationClip") then
        error("RegisterAnimationClip: AnimationClip expected", 2)
    end
    reg_seq += 1
    local id = "rbxtemp://clip/" .. reg_seq
    registered[id] = clip
    return id
end
function M.RegisterActiveKeyframeSequence(self, kfs)
    if not game:GetService("RunService"):IsStudio() then
        error("Usage error: RegisterActiveKeyframeSequence can only be used in Solo mode.", 2)
    end
    return M.RegisterKeyframeSequence(self, kfs)
end
-- The anim domain (src/domains/anim_lib.luau) registers and looks up ids too.
function __rs_anim_register(id, clip) registered[id] = clip; sequences[id] = nil; __rs_anim_forget(id) end
function __rs_anim_registered(id) return registered[id] end

-- FloatCurve's wire records: u16 mode, f32 value/left/right; a version-1
-- time array follows, in 1/2400 second ticks (Studio 0.746). The record
-- block is version 2 as Studio saves it today and version 1 in older clips
-- (the 2024 Laser Tag blaster animations), laid out the same; Studio plays
-- both, with the stored tangents whatever the flags say.
local function curve_keys(curve)
    local ok, data = pcall(function() return curve.ValuesAndTimes end)
    if not ok or type(data) ~= "string" or #data < 16 then return {} end
    local b = buffer.fromstring(data)
    local n = buffer.readu32(b, 4)
    local version = buffer.readu32(b, 0)
    if (version ~= 1 and version ~= 2) or n > (#data - 16) / 18 then return {} end
    local times = 8 + n * 14
    if buffer.readu32(b, times) ~= 1 or buffer.readu32(b, times + 4) ~= n then return {} end
    local keys = {}
    for i = 0, n - 1 do
        local off = 8 + i * 14
        table.insert(keys, {t = buffer.readi32(b, times + 8 + i * 4) / 2400,
            mode = bit32.band(buffer.readu16(b, off), 0xff), v = buffer.readf32(b, off + 2),
            left = buffer.readf32(b, off + 6), right = buffer.readf32(b, off + 10)})
    end
    return keys
end
local function curve_value(keys, t)
    if #keys == 0 then return 0 end
    if t <= keys[1].t then return keys[1].v end
    for i = 1, #keys - 1 do
        local a, b = keys[i], keys[i + 1]
        if t < b.t then
            if a.mode == 0 then return a.v end
            local dt = b.t - a.t
            local u = (t - a.t) / dt
            if a.mode == 1 then return a.v + (b.v - a.v) * u end
            local u2, u3 = u * u, u * u * u
            return (2*u3-3*u2+1)*a.v + (u3-2*u2+u)*dt*a.right
                + (-2*u3+3*u2)*b.v + (u3-u2)*dt*b.left
        end
    end
    return keys[#keys].v
end
local function marker_frames(curve)
    local ok, data = pcall(function() return curve.ValuesAndTimes end)
    if not ok or type(data) ~= "string" or #data < 16 then return {} end
    local b, values, offset = buffer.fromstring(data), {}, 9
    local version = buffer.readu32(b, 0)
    if version ~= 1 and version ~= 2 then return {} end
    local n = buffer.readu32(b, 4)
    if n > #data - 16 then return {} end
    for _ = 1, n do
        local finish = string.find(data, "\0", offset, true)
        if not finish then return {} end
        table.insert(values, string.sub(data, offset, finish - 1))
        offset = finish + 1
    end
    local timeoff = offset - 1
    if timeoff + 8 + n * 4 > #data or buffer.readu32(b, timeoff) ~= 1
        or buffer.readu32(b, timeoff + 4) ~= n then return {} end
    -- A clip converted from a KeyframeSequence keeps its named keyframes as
    -- a NamedKeyframeEvent curve: Studio fires them as KeyframeReached
    -- (Laser Tag's Equip "End"), not as markers.
    local named = curve.Name == "NamedKeyframeEvent"
    local frames = {}
    for i, value in values do
        local t = buffer.readi32(b, timeoff + 8 + (i-1)*4) / 2400
        if named then
            table.insert(frames, {t = t, name = value, markers = {}})
        else
            table.insert(frames, {t = t, name = "Keyframe", markers = {{curve.Name, value}}})
        end
    end
    return frames
end
local function parse_curve(clip)
    local joints, frames, facs, length = {}, {}, {}, 0
    for _, folder in clip:GetDescendants() do
        if folder:IsA("MarkerCurve") then
            for _, frame in marker_frames(folder) do
                table.insert(frames, frame)
                length = math.max(length, frame.t)
            end
        elseif folder:IsA("Folder") and folder.Name == "FaceControls" then
            for _, channel in folder:GetChildren() do
                if channel:IsA("FloatCurve") then
                    local keys = curve_keys(channel)
                    if #keys > 0 then
                        length = math.max(length, keys[#keys].t)
                        facs[channel.Name] = keys
                    end
                end
            end
        elseif folder:IsA("Folder") then
            local channels = {}
            for _, channel in folder:GetChildren() do
                if channel:IsA("RotationCurve") then
                    -- Its quaternion keys (anim domain); length from the last.
                    local keys = __rs_anim_rotation_list and __rs_anim_rotation_list(channel)
                    if keys and #keys > 0 then
                        length = math.max(length, keys[#keys].t)
                        channels[channel.Name] = {quat = keys}
                    end
                elseif channel:IsA("Vector3Curve") or channel:IsA("EulerRotationCurve") then
                    local axes = {}
                    for _, axis in channel:GetChildren() do
                        if axis:IsA("FloatCurve") then
                            axes[axis.Name] = curve_keys(axis)
                            local keys = axes[axis.Name]
                            if #keys > 0 then length = math.max(length, keys[#keys].t) end
                        end
                    end
                    channels[channel.Name] = {axes = axes, rotation = channel:IsA("EulerRotationCurve"),
                        order = channel:IsA("EulerRotationCurve") and channel.RotationOrder or nil}
                end
            end
            if next(channels) then
                local parent = if folder.Parent:IsA("Folder") then folder.Parent.Name else ""
                local children = joints[parent] or {}
                children[folder.Name] = {curves = channels}
                joints[parent] = children
            end
        end
    end
    -- Studio 0.744 names a curve clip's end "End": Laser Tag's Equip and
    -- Reload (empty NamedKeyframeEvent curves) fire KeyframeReached("End")
    -- as they finish, before Stopped; KeyframeSequences don't.
    if length > 0 then table.insert(frames, {t = length, name = "End", markers = {}}) end
    table.sort(frames, function(a,b) return a.t < b.t end)
    return {joints = joints, frames = frames, facs = facs, length = length, loop = clip.Loop, priority = clip.Priority, curve = true}
end

local function parse_sequence(kfs)
    if kfs:IsA("CurveAnimation") then return parse_curve(kfs) end
    -- Native extraction keeps each Pose under its parent Pose name.
    local joints, frames, length = __rs_kfs_parts(kfs)
    for _, children in joints do
        for _, list in children do table.sort(list, function(x, y) return x.t < y.t end) end
    end
    table.sort(frames, function(x, y) return x.t < y.t end)
    -- Also extract NumberPose FACS channels under Keyframes (matching Studio).
    local facs = {}
    local numbers_linear = true
    local function walk_number_poses(parent, t)
        for _, child in parent:GetChildren() do
            if child:IsA("NumberPose") then
                local style = child.EasingStyle
                if style ~= Enum.PoseEasingStyle.Linear then
                    numbers_linear = false
                end
                if child.Weight > 0 then
                    local mode = if style == Enum.PoseEasingStyle.Constant then 0 elseif style == Enum.PoseEasingStyle.Cubic or style == Enum.PoseEasingStyle.CubicV2 then 2 else 1
                    local list = facs[child.Name]
                    if not list then list = {}; facs[child.Name] = list end
                    table.insert(list, { t = t, mode = mode, v = child.Value, left = 0, right = 0, style = style.Name, dir = child.EasingDirection.Name })
                end
            elseif child:IsA("PoseBase") or child:IsA("Folder") then
                walk_number_poses(child, t)
            end
        end
    end
    for _, kf in kfs:GetChildren() do
        if kf:IsA("Keyframe") then
            walk_number_poses(kf, kf.Time)
        end
    end
    for _, list in facs do
        table.sort(list, function(a, b) return a.t < b.t end)
    end
    return { joints = joints, frames = frames, facs = facs, length = length, loop = kfs.Loop, priority = kfs.Priority, numbers_linear = numbers_linear }
end

-- The sequence for an AnimationId: parsed, nil + true while its asset is
-- still downloading, or nil when it can't be had.
local function load_sequence(id)
    if sequences[id] ~= nil then return sequences[id] or nil end
    local kfs = registered[id]
    local owned_model = nil
    local temporary = string.find(id, "rbxtemp", 1, true)
    local n = tonumber(string.match(id, "(%d+)%s*$"))
    if not kfs and not temporary then
        if n then
            local state = __rs_asset_ready(n)
            if state == false then return nil, true end
            if state == true then
                -- Decoded natively (anim domain): Studio's Animator loads its
                -- clips on either side, without InsertService. The decode
                -- runs on a worker: nil, true until it is done.
                local ok, model, decoding = pcall(__rs_anim_asset, n)
                if ok and decoding then return nil, true end
                if ok and model then
                    owned_model = model
                    kfs = model:FindFirstChildWhichIsA("KeyframeSequence", true)
                        or model:FindFirstChildWhichIsA("CurveAnimation", true)
                    if model:IsA("AnimationClip") then kfs = model end
                end
            end
        end
    end
    local seq = kfs and parse_sequence(kfs) or false
    -- The clip's authoring rig, for retargeting (anim_retarget.rs).
    if seq then
        local rig = kfs:FindFirstChildOfClass("AnimationRigData")
        if rig and owned_model then rig.Parent = nil end
        seq.rig = rig
    end
    if owned_model then
        pcall(function() owned_model:Destroy() end)
    end
    -- KeyframeSequences are converted straight into Rust `Seq` by anim_tracks.rs
    -- and never read back from Lua; only keep curves or registered entries.
    -- Never permanently poison `sequences[id] = false` on network/download failure
    -- so subsequent LoadAnimation calls can retry after transient errors.
    if seq and not seq.curve and not registered[id] then
        return seq
    end
    if seq then
        sequences[id] = seq
    end
    -- Roblox's Output line for a clip that didn't come (not public, not
    -- the signed-in account's, or no such asset): the track then never
    -- plays and never fires Stopped, and the game waits on it — LBG's
    -- cutscenes end at the camera rig clip's Stopped.
    if not seq and not temporary then
        if n then
            warn("Failed to load animation with sanitized ID rbxassetid://" .. n
                .. ": Animation failed to load, assetId: https://assetdelivery.roblox.com/v1/asset?id="
                .. n .. "&serverplaceid=" .. game.PlaceId)
        else
            warn("Failed to load animation - sanitized ID: " .. tostring(id))
        end
    end
    return seq or nil
end

-- The track step, poses, blending and events run natively
-- (src/domains/anim_tracks.rs); it loads sequences through `__rs_anim_load`
-- and samples CurveAnimation joints through `__rs_anim_sample`.
__rs_anim_load = load_sequence
function __rs_anim_is_registered(id) return registered[id] ~= nil end
local function curve_pose(list, t)
    local position, rotation = Vector3.zero, CFrame.new()
    for name, c in list.curves do
        if c.quat then
            if name == "Rotation" then rotation = __rs_anim_rotation_value(c.quat, t) or rotation end
            continue
        end
        local a = c.axes
        local x, y, z = curve_value(a.X or {}, t), curve_value(a.Y or {}, t), curve_value(a.Z or {}, t)
        if name == "Position" then position = Vector3.new(x, y, z)
        elseif name == "Rotation" and c.rotation then rotation = CFrame.fromEulerAngles(x, y, z, c.order) end
    end
    return CFrame.new(position) * rotation
end
-- Studio 0.744's Animator doesn't evaluate a CurveAnimation's curves at the
-- track's time: it samples them every 1/30 s and lerps the poses between
-- those samples (Animator:StepAnimations probe on Laser Tag's Reload:
-- LeftArm at 0.05 s is CFrame:Lerp of the 1/30 and 2/30 s poses to 1e-5,
-- not the curve value there).
local CURVE_RATE = 30
function __rs_anim_sample(list, t)
    local k = math.floor(t * CURVE_RATE + 1e-6)
    local t0 = k / CURVE_RATE
    local u = (t - t0) * CURVE_RATE
    if u <= 1e-6 then return curve_pose(list, t0) end
    return curve_pose(list, t0):Lerp(curve_pose(list, (k + 1) / CURVE_RATE), u)
end

-- The model a Humanoid / Animator / AnimationController animates.
local function rig_of(owner)
    local p = owner.Parent
    if owner:IsA("Animator") and p and (p:IsA("Humanoid") or p:IsA("AnimationController")) then p = p.Parent end
    return p
end

-- Humanoid / AnimationController:LoadAnimation go through their Animator,
-- made on first use as Roblox does.
local function animator_of(owner)
    if owner:IsA("Animator") then return owner end
    local a = owner:FindFirstChildOfClass("Animator")
    if not a then
        a = create("Animator")
        a.Parent = owner
    end
    return a
end

-- Adapted from `roblox-engine-emulator` (`src/content_id.rs`): validate an animation ContentId.
local function validate_anim_id(uri, for_load)
    if uri == "" then
        if for_load then
            error("LoadAnimation requires the asset id to not be empty", 0)
        end
        error("Invalid animation id '<error: null id>': ", 0)
    end
    if string.sub(uri, 1, 13) == "rbxassetid://" then
        local rest = string.sub(uri, 14)
        if rest == "" then return nil end
        local digits = string.match(rest, "^(%d+)")
        if not digits then
            error("Invalid animation id '<error:  assetid does not start with a number>': ", 0)
        end
        return tonumber(string.sub(digits, 1, 19))
    end
    local low = string.lower(uri)
    if string.sub(low, 1, 7) == "http://" or string.sub(low, 1, 8) == "https://" or string.sub(uri, 1, 10) == "rbxhttp://" then
        local at = string.find(low, "id=", 1, true)
        if not at then
            error("Invalid animation id '<error: id not found in first 128 char for http AssetId>': ", 0)
        end
        local named = string.match(string.sub(uri, at + 3), "^(%d+)")
        if not named then
            error("Invalid animation id '<error:  assetid does not start with a number>': ", 0)
        end
        local last_eq = string.match(uri, ".*()=")
        local final_d = last_eq and string.match(string.sub(uri, last_eq + 1), "^(%d+)")
        if not final_d then
            error("Invalid animation id 'rbxassetid://" .. string.sub(named, 1, 19) .. "': ", 0)
        end
        return tonumber(string.sub(final_d, 1, 19))
    end
    if string.sub(uri, 1, 11) == "rbxasset://" then
        error("Invalid animation id '<error: rbxasset:// file not found>': ", 0)
    elseif string.sub(uri, 1, 10) == "rbxtemp://" then
        if (__rs_anim_registered and __rs_anim_registered(uri))
            or string.sub(uri, 1, 14) == "rbxtemp://kfs/"
            or string.sub(uri, 1, 15) == "rbxtemp://clip/"
        then
            return nil
        end
        error("Invalid animation id '<error: rbxtemp:// not allowed>': ", 0)
    elseif string.sub(uri, 1, 7) == "file://" then
        error("Invalid animation id '<error: file:// not allowed>': ", 0)
    end
    error("Invalid animation id '<error: unknown AssetId protocol>': ", 0)
end
__rs_validate_anim_id = validate_anim_id

function M.LoadAnimation(self, anim)
    if typeof(anim) ~= "Instance" or not anim:IsA("Animation") then
        error("LoadAnimation requires an Animation object", 2)
    end
    local aid = anim.AnimationId
    if type(aid) ~= "string" then aid = tostring(aid or "") end
    if aid == "" then
        error("LoadAnimation requires the asset id to not be empty", 0)
    end
    if game:GetService("RunService"):IsClient() then
        validate_anim_id(aid, true)
    end
    local animator = animator_of(self)
    -- Frame events (and with them the Animator step) go to RunService.
    game:GetService("RunService")
    local track = create("AnimationTrack")
    track.Name = anim.Name
    __rs_track_new(track, anim, animator, rig_of(animator), aid)
    return track
end

function M.GetPlayingAnimationTracks(self)
    local owner = if self:IsA("Animator") then self else self:FindFirstChildOfClass("Animator")
    if not owner then return {} end
    return __rs_track_playing(owner)
end

-- Play / Pause / Cancel / Stop are shared by Tweens and AnimationTracks.
function M.Play(self, fade, weight, speed)
    if __rs_tween_play(self) then return end
    local ok, anim, rig = __rs_track_play(self, tonumber(fade), tonumber(weight), tonumber(speed))
    if not ok then
        warn(string.format("Failed to play animation: %s. AnimationTrack limit of 256 tracks exceeded for '%s', new animations will not be played.", anim.AnimationId, rig and rig.Name or ""))
    end
end

function M.Pause(self) __rs_tween_pause(self) end

function M.Cancel(self) __rs_tween_cancel(self) end

function M.Stop(self, fade) __rs_track_stop(self, tonumber(fade)) end

function M.AdjustSpeed(self, speed) __rs_track_speed(self, tonumber(speed)) end
function M.AdjustWeight(self, weight, fade) __rs_track_weight(self, tonumber(weight), tonumber(fade)) end
function M.GetMarkerReachedSignal(self, name)
    return __rs_new_signal(self, "MarkerReached:" .. tostring(name))
end
function M.GetTimeOfKeyframe(self, name)
    local t = __rs_track_keyframe_time(self, tostring(name))
    if t then return t end
    -- Studio 0.744's messages (a curve clip has no keyframes to look up).
    if t == false then error("Invalid operation for this animation format.", 2) end
    error("Could not find a keyframe by that name!", 2)
end

------------------------------------------------------------- ParticleEmitter
-- Emit(count = 16) and Clear() as Roblox's API has them: handed to the
-- viewport's particle simulation (src/effects.rs, round 25).
function M.Emit(self, count)
    __rs_particles(self, math.max(0, math.floor(tonumber(count) or 16)))
end
function M.Clear(self)
    __rs_particles(self, -1)
end
function M.FastForward(self, numFrames)
    local n = math.floor(tonumber(numFrames) or 0)
    if n > 0 then
        __rs_particles_ff(self, n)
    end
end

----------------------------------------------------- LocalizationService
-- (Translators and LocalizationTables: src/domains/players_chat*.)

------------------------------------------------------------ TextService
-- FilterStringAsync gives a TextFilterResult; Studio doesn't filter, so
-- each Get…Async gives the text back (an admin script filters every UI string
-- through it: "attempt to index nil with 'GetNonChatStringForUserAsync'").
local filtered = setmetatable({}, { __mode = "k" }) -- result → text
M.FilterStringAsync = function(self, text, from_user_id)
    if type(text) ~= "string" then error("Argument 1 missing or nil", 2) end
    if tonumber(from_user_id) == nil then error("Argument 2 missing or nil", 2) end
    local r = create("TextFilterResult")
    filtered[r] = text
    return r
end
local function filtered_text(self) return filtered[self] or "" end
M.GetNonChatStringForUserAsync = filtered_text
M.GetNonChatStringForBroadcastAsync = filtered_text
M.GetChatForUserAsync = filtered_text

------------------------------------------------------- MarketplaceService
-- GetProductInfo(id, infoType = Asset) yields until Roblox's catalog
-- answers (round 26): its record as a table (Name, Creator, AssetTypeId,
-- …), or an error with the HTTP status. It used to return {}, so Place B
-- Newer's music GUI set its title to nil.
local function product_info(self, id, info_type)
    local n = tonumber(id)
    if not n then
        error("Argument 1 missing or nil", 2)
    end
    local kind = typeof(info_type) == "EnumItem" and info_type.Name or "Asset"
    while true do
        local body, err = __rs_product_info(n, kind)
        if body then
            return game:GetService("HttpService"):JSONDecode(body)
        elseif body == nil then
            error(err, 0)
        end
        task.wait()
    end
end
M.GetProductInfo = product_info
M.GetProductInfoAsync = product_info

-- DataStoreService is installed by domains/data.rs.

------------------------------------------------------------ PhysicsService
-- Collision groups live in the engine (one table per Play session, shared by
-- the server, the client and the physics, as Roblox replicates them):
-- parts in groups set not to collide pass through each other, and raycasts
-- and box queries with a CollisionGroup skip those groups.
local function group_list() return __rs_cg("list") end
function M.RegisterCollisionGroup(self, name) __rs_cg("register", tostring(name)) end
local collisionGroupWarnings = {}
local function collisionGroupWarning(method, replacement)
    if collisionGroupWarnings[method] then return end
    collisionGroupWarnings[method] = true
    warn(method .. " is deprecated, please use " .. replacement
        .. " instead. More info: https://devforum.roblox.com/t/updates-to-collision-groups/1990215")
end
function M.CreateCollisionGroup(self, name)
    collisionGroupWarning("CreateCollisionGroup", "RegisterCollisionGroup")
    return __rs_cg("register", tostring(name))
end
function M.UnregisterCollisionGroup(self, name) __rs_cg("unregister", tostring(name)) end
M.RemoveCollisionGroup = M.UnregisterCollisionGroup
function M.RenameCollisionGroup(self, from, to) __rs_cg("rename", tostring(from), tostring(to)) end
function M.CollisionGroupSetCollidable(self, a, b, on)
    __rs_cg("set", tostring(a), tostring(b), on and true or false)
end
function M.CollisionGroupsAreCollidable(self, a, b) return __rs_cg("collidable", tostring(a), tostring(b)) end
function M.IsCollisionGroupRegistered(self, name) return __rs_cg("registered", tostring(name)) end
function M.GetRegisteredCollisionGroups(self)
    local out = {}
    for i, g in group_list() do out[i] = { name = g.name, mask = g.mask } end
    return out
end
M.GetCollisionGroups = function(self)
    local out = {}
    for i, g in group_list() do out[i] = { name = g.name, id = g.id, mask = g.mask } end
    return out
end
function M.GetCollisionGroupId(self, name) return __rs_cg("id", tostring(name)) end
function M.SetPartCollisionGroup(self, part, name)
    collisionGroupWarning("SetPartCollisionGroup", "BasePart.CollisionGroup")
    part.CollisionGroup = name
end
-- Roblox allows 32 collision groups (Default included).
function M.GetMaxCollisionGroups(self) return 32 end
function M.GetCollisionGroupName(self, id)
    if not collisionGroupWarnings.GetCollisionGroupName then
        collisionGroupWarnings.GetCollisionGroupName = true
        warn("GetCollisionGroupName is deprecated. More info: https://devforum.roblox.com/t/updates-to-collision-groups/1990215")
    end
    return __rs_cg("name", tostring(math.floor(tonumber(id) or -1)))
end
function M.CollisionGroupContainsPart(self, name, part)
    return part.CollisionGroup == name
end

------------------------------------------------------ ContextActionService
-- Adapted from roblox-engine-emulator (services/context_actions.rs):
-- Bindings stay in one priority-ordered list (lowest priority first, bind
-- order among ties; stackOrder is the 1-based position in that list, and
-- input/cover walks from the top down).
local actions = {} -- name -> binding (quick lookup)
local action_list = {} -- ordered list: lowest priority first, newest last among ties
local core_actions = {}
local action_seq = 0
local action_buttons = {}
local cas_activators = {} -- UserInputType -> { KeyCode, ... }
local CAS_NOT_BOUND = "ContextActionService could not find the function passed in, doing nothing."
local CAS_INVALID_HOTKEY = "ContextActionService:BindAction called with an invalid hotkey (should be either Enum.KeyCode, Enum.UserInputType or string)"
-- Enum.PlayerActions -> keys (Roblox's default bindings).
local player_action_keys = {
    CharacterForward = { "W", "Up" },
    CharacterBackward = { "S", "Down" },
    CharacterLeft = { "A" },
    CharacterRight = { "D" },
    CharacterJump = { "Space" },
}
local cas_gamepad_keys = {}
for _, k in {
    "ButtonX", "ButtonY", "ButtonA", "ButtonB", "ButtonR1", "ButtonL1", "ButtonR2", "ButtonL2",
    "ButtonR3", "ButtonL3", "ButtonStart", "ButtonSelect", "DPadLeft", "DPadRight", "DPadUp",
    "DPadDown", "Thumbstick1", "Thumbstick2", "ButtonCenter", "ButtonBack", "ButtonUp",
    "ButtonDown", "ButtonLeft", "ButtonRight",
} do
    cas_gamepad_keys[k] = true
end
local function cas_is_server()
    if __rs_get_identity and __rs_get_identity() >= 3 then return false end
    local ok, rs = pcall(game.GetService, game, "RunService")
    return ok and rs ~= nil and rs:IsServer()
end
local function cas_cast_name(v)
    local t = type(v)
    if t == "number" then return "double" end
    if t == "boolean" then return "bool" end
    if t == "string" then return "string" end
    if t == "function" then return "Function" end
    if t == "table" then
        if #v > 0 or next(v) == nil then return "Array" end
        return "Dictionary"
    end
    local tf = typeof(v)
    if tf == "Instance" then return "Instance" end
    if tf == "CFrame" then return "CoordinateFrame" end
    if tf == "EnumItem" then
        return string.match(tostring(v), "^Enum%.([^%.]+)%.") or "EnumItem"
    end
    if tf == "RBXScriptSignal" then return "EventInstance" end
    if tf == "userdata" or tf == "Enum" or tf == "Enums" or tf == "thread" then return "null" end
    return tf
end
local function cas_cast_text(v)
    local t = type(v)
    if t == "string" then return v end
    if t == "number" or t == "boolean" then return tostring(v) end
    if t == "table" then return "{}" end
    if t == "function" then return "function" end
    if t == "thread" then return "nil" end
    if t == "buffer" then return "buffer { Size = " .. buffer.len(v) .. " }" end
    local tf = typeof(v)
    if tf == "Instance" then return "Instance" end
    if tf == "Enum" or tf == "Enums" or tf == "userdata" then return "nil" end
    if tf == "RBXScriptSignal" then return "EventInstance" end
    if tf == "EnumItem" then return v.Name end
    return tostring(v)
end
local function cas_string_arg(v, idx, quiet)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    local t = type(v)
    if t == "string" then return v end
    if t == "number" then return tostring(v) end
    if not quiet then
        warn("argument #" .. idx .. " expects a string, but " .. typeof(v) .. " was passed")
    end
    return cas_cast_text(v)
end
local function cas_bool_arg(v, idx)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    local t = type(v)
    if t == "boolean" then return v end
    if t == "number" then return v ~= 0 end
    if t == "string" then
        local lo = string.lower(v)
        if lo == "true" then return true end
        if lo == "false" then return false end
    end
    error("Unable to cast " .. cas_cast_name(v) .. " to bool", 0)
end
local function cas_int_arg(v, idx)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    local n
    local t = type(v)
    if t == "boolean" then
        n = v and 1 or 0
    elseif t == "number" then
        n = v
    elseif t == "string" then
        n = tonumber(v)
        if n == nil then error("Unable to cast string to int", 0) end
    else
        error("Unable to cast " .. cas_cast_name(v) .. " to int", 0)
    end
    if n ~= n then return -2147483648 end
    local whole = if n >= 0 then math.floor(n + 0.5) else math.ceil(n - 0.5)
    if whole >= -2147483648 and whole <= 2147483647 then
        return whole
    end
    return -2147483648
end
local function cas_fn_arg(v, idx)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    if type(v) == "function" then return v end
    if cas_cast_name(v) == "null" then return false end
    error("Unable to cast " .. cas_cast_name(v) .. " to Function", 0)
end
local function cas_enum_arg(v, idx, enum_name)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    local enum_obj = Enum[enum_name]
    if typeof(v) == "EnumItem" then
        if v.EnumType == enum_obj then return v end
        error("Unable to cast " .. cas_cast_name(v) .. " to " .. enum_name, 0)
    end
    if type(v) == "string" then
        local ok, item = pcall(function() return enum_obj[v] end)
        if ok and item ~= nil then return item end
        error("Unable to cast string to " .. enum_name, 0)
    end
    if type(v) == "number" then
        if v == v and v >= -2147483648 and v <= 2147483647 then
            local iv = if v >= 0 then math.floor(v) else math.ceil(v)
            for _, item in enum_obj:GetEnumItems() do
                if item.Value == iv then return item end
            end
        end
        error("Unable to cast double to " .. enum_name, 0)
    end
    error("Unable to cast " .. cas_cast_name(v) .. " to " .. enum_name, 0)
end
local function cas_parse_udim2_str(s)
    local function split_parts(str)
        local out = {}
        local start = 1
        while true do
            local i = string.find(str, "[,;]", start)
            if not i then
                table.insert(out, string.sub(str, start))
                break
            end
            table.insert(out, string.sub(str, start, i - 1))
            start = i + 1
        end
        return out
    end
    local axes = {}
    if string.find(s, "{", 1, true) then
        local rest = s
        for _ = 1, 2 do
            local open = string.find(rest, "{", 1, true)
            if not open then return nil end
            local close = string.find(rest, "}", open + 1, true)
            if not close then return nil end
            local grp = split_parts(string.sub(rest, open + 1, close - 1))
            if #grp < 2 then return nil end
            table.insert(axes, grp[1])
            table.insert(axes, grp[2])
            rest = string.sub(rest, close + 1)
        end
    else
        axes = split_parts(s)
        if #axes < 4 then return nil end
    end
    local function lead_num(part)
        local m = string.match(part, "^%s*([+-]?%d*%.?%d+[eE]?[+-]?%d*)")
        return (m and tonumber(m)) or 0
    end
    local function lead_int(part)
        local m = string.match(part, "^%s*([+-]?%d+)")
        return (m and tonumber(m)) or 0
    end
    return UDim2.new(lead_num(axes[1]), lead_int(axes[2]), lead_num(axes[3]), lead_int(axes[4]))
end
local function cas_udim2_arg(v, idx)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    if typeof(v) == "UDim2" then return v end
    if type(v) == "string" then
        local parsed = cas_parse_udim2_str(v)
        if parsed then return parsed end
    end
    error("Unable to cast " .. cas_cast_name(v) .. " to UDim2", 0)
end
local function cas_hotkey(v)
    if type(v) == "string" then return v end
    if typeof(v) == "EnumItem" then
        local et = v.EnumType
        if et == Enum.KeyCode or et == Enum.UserInputType or et == Enum.PlayerActions then
            return v
        end
    end
    return nil
end
local function cas_type_has_key(uit, kc)
    local is_gp = cas_gamepad_keys[kc.Name] == true
    if uit == Enum.UserInputType.Keyboard then
        return not is_gp
    end
    return is_gp and string.sub(uit.Name, 1, 7) == "Gamepad"
end
local function cas_action_has_key(pa, kc)
    local keys = player_action_keys[pa.Name]
    if not keys then return false end
    for _, kname in keys do
        if kc.Name == kname then return true end
    end
    return false
end
local function cas_covers(new_in, bound_in)
    if new_in == bound_in then return true end
    if typeof(new_in) ~= "EnumItem" or typeof(bound_in) ~= "EnumItem" then return false end
    local nt, bt = new_in.EnumType, bound_in.EnumType
    if nt == Enum.UserInputType and bt == Enum.KeyCode then
        return cas_type_has_key(new_in, bound_in)
    elseif nt == Enum.KeyCode and bt == Enum.UserInputType then
        return cas_type_has_key(bound_in, new_in)
    elseif nt == Enum.PlayerActions and bt == Enum.KeyCode then
        return cas_action_has_key(new_in, bound_in)
    elseif nt == Enum.KeyCode and bt == Enum.PlayerActions then
        return cas_action_has_key(bound_in, new_in)
    end
    return false
end
local function action_matches(k, input)
    if typeof(k) ~= "EnumItem" then
        return type(k) == "string" and #k == 1 and string.byte(k, 1) == input.KeyCode.Value
            and (input.UserInputType == Enum.UserInputType.Keyboard or string.sub(input.UserInputType.Name, 1, 7) == "Gamepad")
            and input.KeyCode.Value ~= 0
    end
    if k == input.KeyCode or k == input.UserInputType then return true end
    local keys = player_action_keys[k.Name]
    if keys and k.EnumType == Enum.PlayerActions then
        for _, name in keys do
            if input.KeyCode.Name == name then return true end
        end
    end
    return false
end
local function action_rank(a)
    for i = 1, #action_list do
        if action_list[i] == a then return i end
    end
    return a.seq
end
local function action_info_table(a, rank)
    if not a then return {} end
    local t = {
        priorityLevel = a.priority,
        stackOrder = rank or action_rank(a),
    }
    if #a.inputs > 0 then
        t.inputTypes = table.clone(a.inputs)
    end
    if a.touch then
        t.createTouchButton = true
    end
    if a.title and a.title ~= "" then t.title = a.title end
    if a.description and a.description ~= "" then t.description = a.description end
    if a.image and a.image ~= "" then t.image = a.image end
    return t
end
local function fire_cas(self, ev, ...)
    if self then
        pcall(rs_fire, self, ev, ...)
    end
end
local function cas_run_callback(a, name, state, io)
    if type(a.fn) ~= "function" then return false end
    local ok, r = rs_call_action(a.ident, a.owner or 0, a.fn, name, state, io)
    if not ok then
        local msg = type(r) == "string" and r or ""
        local raw_err = if string.match(msg, "^table: 0x%x+$") then "Error occurred, no output from Luau." else msg
        local suffix = if raw_err == "Error occurred, no output from Luau." then "" else raw_err
        task.spawn(function() error(raw_err, 0) end)
        if M.__rs_log_error then
            M.__rs_log_error("ContextActionService: Unexpected error while invoking callback: " .. suffix)
        end
        return false
    end
    return r == Enum.ContextActionResult.Pass
end
local function cas_cancel(a)
    if type(a.fn) ~= "function" then return end
    local io = create("InputObject")
    local kc_none = Enum.KeyCode.Unknown
    io.KeyCode = kc_none
    io.UserInputType = Enum.UserInputType.None
    io.UserInputState = Enum.UserInputState.Cancel
    io.Position = Vector3.zero
    io.Delta = Vector3.zero
    cas_run_callback(a, a.name, Enum.UserInputState.Cancel, io)
end
-- `skip`: the action of the name being bound again, which cas_unbind
-- cancels once (Studio 0.750: exactly one Cancel to the old callback).
-- The top action on the input is the covered one, even when it is `skip`.
local function cas_cover(input, skip)
    for i = #action_list, 1, -1 do
        local b = action_list[i]
        for j = 1, #b.inputs do
            if cas_covers(input, b.inputs[j]) then
                if b ~= skip then cas_cancel(b) end
                return
            end
        end
    end
end
local function cas_unbind(self, name)
    local old = actions[name]
    if not old then return false end
    actions[name] = nil
    action_buttons[name] = nil
    local old_rank = 0
    for i = 1, #action_list do
        if action_list[i] == old then
            old_rank = i
            table.remove(action_list, i)
            break
        end
    end
    cas_cancel(old)
    fire_cas(self, "BoundActionRemoved", name, action_info_table(old, old_rank))
    return true
end
local function cas_bind(self, at_priority, name_arg, fn_arg, touch_arg, ...)
    local priority, inputs_start
    if at_priority then
        priority = cas_int_arg((select(1, ...)), 4)
        inputs_start = 2
    else
        priority = Enum.ContextActionPriority.Medium.Value
        inputs_start = 1
    end
    local touch = cas_bool_arg(touch_arg, 3)
    local fn = cas_fn_arg(fn_arg, 2)
    local name = cas_string_arg(name_arg, 1, false)
    if cas_is_server() then
        error("ContextActionService:BindAction can only be called from a local script", 0)
    end
    if name == "" then
        error("ContextActionService:BindAction called with an empty actionName", 0)
    end
    local n_var = select("#", ...)
    local inputs = {}
    for i = inputs_start, n_var do
        local v = select(i, ...)
        local hk = cas_hotkey(v)
        if hk == nil then
            error(CAS_INVALID_HOTKEY, 0)
        end
        cas_cover(hk, actions[name])
        table.insert(inputs, hk)
    end
    cas_unbind(self, name)
    -- A Cancel callback that bound this name again: this bind replaces
    -- that entry too (one action per name), so none is left behind.
    local rebound = actions[name]
    if rebound then
        for i = 1, #action_list do
            if action_list[i] == rebound then
                table.remove(action_list, i)
                break
            end
        end
    end
    action_seq += 1
    local owner = if rs_get_script_owner and type(fn) == "function" then rs_get_script_owner(fn) else 0
    local entry = {
        name = name,
        fn = fn,
        inputs = inputs,
        priority = priority,
        seq = action_seq,
        touch = touch,
        ident = rs_identity(),
        owner = owner,
    }
    local insert_at = #action_list + 1
    for i = 1, #action_list do
        if action_list[i].priority > priority then
            insert_at = i
            break
        end
    end
    table.insert(action_list, insert_at, entry)
    actions[name] = entry
    action_buttons[name] = nil
    fire_cas(self, "BoundActionAdded", name, touch, action_info_table(entry, insert_at))
end
local function bind_core_in(name, fn, touch, priority, ...)
    action_seq += 1
    local owner = if rs_get_script_owner and type(fn) == "function" then rs_get_script_owner(fn) else 0
    core_actions[name] = { name = name, fn = fn, inputs = { ... }, priority = priority, seq = action_seq, touch = touch, ident = rs_identity(), owner = owner }
    return core_actions[name]
end
function M.BindAction(self, name, fn, touch, ...)
    cas_bind(self, false, name, fn, touch, ...)
end
function M.BindActionAtPriority(self, name, fn, touch, ...)
    cas_bind(self, true, name, fn, touch, ...)
end
function M.UnbindAction(self, name)
    local key = cas_string_arg(name, 1, false)
    cas_unbind(self, key)
end
function M.UnbindAllActions(self)
    local prev = action_list
    action_list = {}
    actions = {}
    table.clear(action_buttons)
    table.clear(cas_activators)
    for i = 1, #prev do
        local old = prev[i]
        fire_cas(self, "BoundActionRemoved", old.name, action_info_table(old, i))
    end
end
function M.BindCoreAction(self, name, fn, touch, ...)
    bind_core_in(name, fn, touch, Enum.ContextActionPriority.Medium.Value, ...)
end
function M.BindCoreActionAtPriority(self, name, fn, touch, priority, ...)
    bind_core_in(name, fn, touch, tonumber(priority) or Enum.ContextActionPriority.Medium.Value, ...)
end
function M.UnbindCoreAction(self, name) core_actions[name] = nil end
function M.GetBoundCoreActionInfo(self, name)
    return action_info_table(core_actions[name])
end
function M.GetAllBoundCoreActionInfo(self)
    local out = {}
    for name in core_actions do out[name] = M.GetBoundCoreActionInfo(self, name) end
    return out
end
function M.GetBoundActionInfo(self, name)
    local key = cas_string_arg(name, 1, false)
    local a = actions[key]
    if not a then return {} end
    return action_info_table(a)
end
function M.GetAllBoundActionInfo(self)
    local out = {}
    for i = 1, #action_list do
        local a = action_list[i]
        out[a.name] = action_info_table(a, i)
    end
    return out
end
function M.FireActionButtonFoundSignal(self, name, button)
    if name ~= nil then
        action_buttons[name] = button
    end
end
function M.GetButton(self, name)
    local key = cas_string_arg(name, 1, true)
    local a = actions[key]
    if not a then
        warn(CAS_NOT_BOUND)
        return nil
    end
    if action_buttons[key] == nil and a.touch then
        fire_cas(self, "GetActionButtonEvent", key)
    end
    return action_buttons[key]
end
local function set_action_text(self, name_arg, val_arg, key)
    local val = cas_string_arg(val_arg, 2, false)
    local name = cas_string_arg(name_arg, 1, false)
    local a = actions[name]
    if not a then
        warn(CAS_NOT_BOUND)
        return
    end
    a[key] = (val ~= "") and val or nil
    fire_cas(self, "BoundActionChanged", name, key, action_info_table(a))
end
function M.SetTitle(self, name, title) set_action_text(self, name, title, "title") end
function M.SetDescription(self, name, desc) set_action_text(self, name, desc, "description") end
function M.SetImage(self, name, img) set_action_text(self, name, img, "image") end
function M.SetPosition(self, name, pos)
    local udim2 = cas_udim2_arg(pos, 2)
    local key = cas_string_arg(name, 1, false)
    local a = actions[key]
    if not a then
        warn(CAS_NOT_BOUND)
        return
    end
    a.position = udim2
    fire_cas(self, "BoundActionChanged", key, "position", action_info_table(a))
end
function M.BindActivate(self, uit_arg, ...)
    local uit = cas_enum_arg(uit_arg, 1, "UserInputType")
    if cas_is_server() then
        error("ContextActionService:BindActivate can only be called from a local script", 0)
    end
    if uit == Enum.UserInputType.None then
        error("ContextActionService:BindActivate called with Enum.UserInputType.None, must be some other input type.", 0)
    end
    local n = select("#", ...)
    local keys = {}
    for i = 1, n do
        local v = select(i, ...)
        if typeof(v) ~= "EnumItem" or v.EnumType ~= Enum.KeyCode then
            error("ContextActionService:BindActivate called with an invalid keyCode (should be Enum.KeyCode)", 0)
        end
        table.insert(keys, v)
    end
    local list = cas_activators[uit]
    if not list then
        list = {}
        cas_activators[uit] = list
    elseif #list > 0 then
        table.remove(list)
    end
    for _, k in keys do table.insert(list, k) end
end
function M.UnbindActivate(self, uit_arg, kc_arg)
    if kc_arg ~= nil then
        cas_enum_arg(kc_arg, 2, "KeyCode")
    end
    local uit = cas_enum_arg(uit_arg, 1, "UserInputType")
    if cas_is_server() then
        error("ContextActionService:UnbindActivate can only be called from a local script", 0)
    end
    if uit == Enum.UserInputType.None then
        error("ContextActionService:UnbindActivate called with Enum.UserInputType.None, must be some other input type.", 0)
    end
    local list = cas_activators[uit]
    if list and #list > 0 then
        table.remove(list)
    end
end

-- Runs the bound actions for one input; true when one sank it.
local took = {} -- InputObject -> the actions that took its Begin
local function is_continuous_input(input)
    local uit = input.UserInputType
    return uit == Enum.UserInputType.MouseMovement or uit == Enum.UserInputType.MouseWheel
end
local function run_actions(input, state)
    local continuous = is_continuous_input(input)
    local list = {}
    if continuous or state == Enum.UserInputState.Begin or not took[input] then
        local core_list = {}
        for name, a in core_actions do
            for _, k in a.inputs do
                if action_matches(k, input) then
                    table.insert(core_list, { name = name, a = a, core = true })
                    break
                end
            end
        end
        table.sort(core_list, function(x, y)
            if x.a.priority ~= y.a.priority then return x.a.priority > y.a.priority end
            return x.a.seq > y.a.seq
        end)
        for _, e in core_list do table.insert(list, e) end
        for i = #action_list, 1, -1 do
            local a = action_list[i]
            for _, k in a.inputs do
                if action_matches(k, input) then
                    table.insert(list, { name = a.name, a = a, core = false })
                    break
                end
            end
        end
    else
        list = took[input]
    end
    local got, sunk = {}, false
    for _, e in list do
        local alive = if e.core then core_actions[e.name] == e.a else actions[e.name] == e.a
        if alive then
            local passed = cas_run_callback(e.a, e.name, state, input)
            table.insert(got, e)
            if not passed then
                sunk = true
                break
            end
        end
    end
    if continuous then
        took[input] = nil
    elseif state == Enum.UserInputState.Begin then
        took[input] = got
    elseif state == Enum.UserInputState.End or state == Enum.UserInputState.Cancel then
        took[input] = nil
    end
    return sunk
end

-------------------------------------------------------------- InputObject
-- One InputObject per key / button / device, reused for its Begin, Change
-- and End like Roblox's (CameraInput keys tables by them).
-- Real Instance subclass (typeof == "Instance", IsA("InputObject") and
-- IsA("Instance"), compatible with raw Instance.__index and native
-- Changed / GetPropertyChangedSignal).
local input_objects = {}
-- KeyCode 0 (Unknown) for mouse input, whatever the reflection data calls it.
local keycode_unknown = nil
for _, k in Enum.KeyCode:GetEnumItems() do
    if k.Value == 0 then keycode_unknown = k break end
end
local function new_input_object(fields)
    local io = create("InputObject")
    io.KeyCode = keycode_unknown
    io.UserInputType = Enum.UserInputType.None
    io.UserInputState = Enum.UserInputState.None
    io.Position = Vector3.zero
    io.Delta = Vector3.zero
    for k, v in fields or {} do io[k] = v end
    return io
end
__rs_new_input_object = new_input_object
local mouse_delta = Vector2.zero
-- The kind of input the player last used (UserInputService's
-- GetLastInputType / LastInputTypeChanged). Before any input Roblox
-- answers with the device's own kind: Touch on a phone or tablet
-- (TouchEnabled), Keyboard on a computer. The PlayerModule's ControlModule
-- reads it once, as it starts, to pick its controls: Touch gets the
-- thumbstick and TouchGui's JumpButton before a finger has landed, and
-- games look for that JumpButton when they build their own touch buttons.
-- Decided on first use: the library loads before the DataModel.
local last_input_type = nil
local function last_input()
    if last_input_type == nil then
        local ok, touch = pcall(function() return game:GetService("UserInputService").TouchEnabled end)
        last_input_type = (ok and touch == true) and "Touch" or "Keyboard"
    end
    return last_input_type
end
-- Shared per-(UserInputType, KeyCode) InputObject so GuiObject.InputBegan /
-- InputChanged / InputEnded and UserInputService.InputBegan / InputChanged /
-- InputEnded receive the exact same InputObject instance (matching Roblox).
function __rs_input_object(state, uit, key, x, y, z, dx, dy)
    local id = uit .. "/" .. key
    local io = input_objects[id]
    if not io then
        local ok, kc = pcall(function() return Enum.KeyCode[key] end)
        io = new_input_object({ UserInputType = Enum.UserInputType[uit], KeyCode = ok and kc or keycode_unknown })
        input_objects[id] = io
    end
    io.UserInputState = Enum.UserInputState[state]
    io.Position = Vector3.new(x or 0, y or 0, z or 0)
    if dx ~= nil then
        io.Delta = Vector3.new(dx, dy or 0, 0)
    end
    return io
end
-- Called by the engine (in its own thread) for every input on the client:
-- the bound actions first, then UserInputService's events.
function __rs_input_event(state, uit, key, x, y, z, dx, dy, gpe, pointer)
    -- Mouse motion reaches scripts scaled by UserGameSettings.MouseSensitivity
    -- (Studio 0.747: 10 px of motion with sensitivity 0.52 is Delta 5.2, and
    -- UserInputService:GetMouseDelta() the same:
    -- checks/humanoid-physics/feel/traces/studio-ias.log); the input action
    -- system's MouseDelta takes the raw pixels (domains/gui_input.luau).
    if uit == "MouseMovement" then
        local sens = tonumber(ugs_values.MouseSensitivity) or 1
        dx, dy = dx * sens, dy * sens
        mouse_delta = Vector2.new(dx, dy)
    end
    local io = __rs_input_object(state, uit, key, x, y, z, dx, dy)
    local uis = game:GetService("UserInputService")
    local sunk = false
    if not gpe then sunk = run_actions(io, io.UserInputState) end
    local ev = state == "Begin" and "InputBegan" or state == "End" and "InputEnded" or "InputChanged"
    -- UserInputService.LastInputTypeChanged: the kind of input the player
    -- last used changed (Roblox: keyboard / mouse movement / a button…).
    if uit ~= last_input() then
        last_input_type = uit
        fire(uis, "LastInputTypeChanged", Enum.UserInputType[uit])
    end
    fire(uis, ev, io, gpe or false)
    if uit == "MouseWheel" then
        -- (pointer: the wheel as PointerAction gets it, half of Position.Z)
        fire(uis, "PointerAction", pointer or z, Vector2.zero, 0, gpe or false)
    end
    return sunk
end
-- Mouse-as-touch on a simulated phone or tablet (crates/rustudio-player/src/touch.rs):
-- one InputObject per finger for its whole life, shared by the GUI's and
-- UserInputService's events (the PlayerModule's thumbstick keeps the one
-- its frame's InputBegan gave it and watches TouchMoved / TouchEnded for it).
local touch_objects = {}
local touch_done = {}
function __rs_touch_object(id, state, x, y, dx, dy)
    local io = touch_objects[id]
    if not io then
        io = new_input_object({ UserInputType = Enum.UserInputType.Touch, KeyCode = keycode_unknown })
        touch_objects[id] = io
    end
    if state then io.UserInputState = Enum.UserInputState[state] end
    if x then io.Position = Vector3.new(x, y, 0) end
    if dx then io.Delta = Vector3.new(dx, dy, 0) end
    return io
end
local function v2_list(flat)
    local out = {}
    for i = 1, #flat, 2 do table.insert(out, Vector2.new(flat[i], flat[i + 1])) end
    return out
end
local GESTURE = { Begin = "Begin", Change = "Change", End = "End" }
-- kind: Began / Moved / Ended (a finger), or a gesture: Tap, LongPress, Pan,
-- Swipe, Pinch, Rotate (Roblox's UserInputService signatures).
function __rs_touch_event(kind, id, x, y, dx, dy, gpe, a, b, c, d)
    local uis = game:GetService("UserInputService")
    gpe = gpe or false
    if kind == "Began" or kind == "Moved" or kind == "Ended" then
        local state = kind == "Began" and "Begin" or kind == "Moved" and "Change" or "End"
        local io = __rs_touch_object(id, state, x, y, dx, dy)
        if last_input() ~= "Touch" then
            last_input_type = "Touch"
            fire(uis, "LastInputTypeChanged", Enum.UserInputType.Touch)
        end
        if not gpe then run_actions(io, io.UserInputState) end
        fire(uis, kind == "Began" and "InputBegan" or kind == "Moved" and "InputChanged" or "InputEnded", io, gpe)
        fire(uis, kind == "Began" and "TouchStarted" or kind == "Moved" and "TouchMoved" or "TouchEnded", io, gpe)
        if kind == "Ended" then table.insert(touch_done, id) end
    elseif kind == "Tap" then
        local positions = v2_list(a)
        fire(uis, "TouchTap", positions, gpe)
        if positions[1] then fire(uis, "TouchTapInWorld", positions[1], gpe) end
    elseif kind == "LongPress" then
        fire(uis, "TouchLongPress", v2_list(a), Enum.UserInputState[GESTURE[b]], gpe)
    elseif kind == "Pan" then
        fire(uis, "TouchPan", v2_list(a), Vector2.new(b[1], b[2]), Vector2.new(c[1], c[2]), Enum.UserInputState[GESTURE[d]], gpe)
    elseif kind == "Swipe" then
        fire(uis, "TouchSwipe", Enum.SwipeDirection[a], b, gpe)
    elseif kind == "Pinch" then
        fire(uis, "TouchPinch", v2_list(a), b, c, Enum.UserInputState[GESTURE[d]], gpe)
    elseif kind == "Rotate" then
        fire(uis, "TouchRotate", v2_list(a), b, c, Enum.UserInputState[GESTURE[d]], gpe)
    end
end
-- (a lifted finger's object goes once the frame's GUI events had it)
local function drop_done_touches()
    for _, id in touch_done do touch_objects[id] = nil end
    table.clear(touch_done)
end
function __rs_input_frame_end()
    mouse_delta = Vector2.zero
    drop_done_touches()
end
function M.GetLastInputType(self) return Enum.UserInputType[last_input()] end
-- The game window gaining / losing focus (UserInputService.WindowFocused /
-- WindowFocusReleased), sent by the play session when it changes.
local window_focused = true
function __rs_window_focus(on)
    if on == window_focused then return end
    window_focused = on
    fire(game:GetService("UserInputService"), on and "WindowFocused" or "WindowFocusReleased")
end
function M.GetMouseDelta(self) return mouse_delta end
function M.GetGamepadState() return {} end
function M.GetNavigationGamepads() return {} end
function M.GetSupportedGamepadKeyCodes() return {} end
function M.IsGamepadButtonDown() return false end
function M.GamepadSupports() return false end
function M.IsNavigationGamepad() return false end
local KEYPAD_STRINGS = {
    [256] = "0", [257] = "1", [258] = "2", [259] = "3", [260] = "4",
    [261] = "5", [262] = "6", [263] = "7", [264] = "8", [265] = "9",
    [266] = ".", [267] = "/", [268] = "*", [269] = "-", [270] = "+", [272] = "=",
}
local KEY_ABBREV = {
    Backspace = "Bksp", Tab = "Tab", Return = "Enter", Pause = "Pause",
    Escape = "Esc", Space = "Space", Delete = "Del", Insert = "Ins",
    Home = "Home", End = "End", PageUp = "PgUp", PageDown = "PgDn",
    Up = "Up", Down = "Down", Left = "Left", Right = "Right",
    CapsLock = "Caps", NumLock = "NumLock", ScrollLock = "ScrLk",
    LeftShift = "LShift", RightShift = "RShift",
    LeftControl = "LCtrl", RightControl = "RCtrl",
    LeftAlt = "LAlt", RightAlt = "RAlt",
    LeftMeta = "LMeta", RightMeta = "RMeta",
    LeftSuper = "LSuper", RightSuper = "RSuper",
    Print = "PrtSc",
    F1 = "F1", F2 = "F2", F3 = "F3", F4 = "F4", F5 = "F5", F6 = "F6",
    F7 = "F7", F8 = "F8", F9 = "F9", F10 = "F10", F11 = "F11", F12 = "F12",
    F13 = "F13", F14 = "F14", F15 = "F15",
    KeypadEnter = "NumEnter",
}
function M.GetStringForKeyCode(self, k, fmt)
    if typeof(k) ~= "EnumItem" or k.EnumType ~= Enum.KeyCode then return "" end
    local abbrev = fmt ~= nil and typeof(fmt) == "EnumItem"
        and fmt.EnumType == Enum.KeyCodeStringFormat
        and fmt == Enum.KeyCodeStringFormat.Abbreviated
    local name = k.Name
    if abbrev and KEY_ABBREV[name] then
        return KEY_ABBREV[name]
    end
    local v = k.Value
    if v >= 32 and v <= 126 then
        local ch = string.char(v)
        if v >= 97 and v <= 122 then return string.upper(ch) end
        return ch
    end
    if KEYPAD_STRINGS[v] then return KEYPAD_STRINGS[v] end
    return ""
end
function M.GetImageForKeyCode() return "" end
function M.GetDeviceRotation() return Vector3.zero, CFrame.new() end
function M.GetDeviceGravity() return nil end

------------------------------------------------- VRService / GuiService
function M.GetUserCFrame() return CFrame.new() end
function M.GetUserCFrameEnabled() return false end
function M.RecenterUserHeadCFrame() end
function M.RequestNavigation() end
-- Consoles (a simulated Xbox / PlayStation) are ten-foot.
function M.IsTenFootInterface()
    local _, _, _, _, _, _, ten_foot = __rs_view_frame()
    return ten_foot == true
end
-- Studio's Play reports a 58 px top bar (Studio, GuiService:GetGuiInset());
-- the edit DataModel has none (plugins: src/plugin_host/widgets_ui.rs).
local function edit_dm()
    local ok, e = pcall(function() return game:GetService("RunService"):IsEdit() end)
    return ok and e
end
function M.GetGuiInset()
    if edit_dm() then return Vector2.zero, Vector2.zero end
    return Vector2.new(0, 58), Vector2.zero
end
function M.GetEmotesMenuOpen() return false end
function M.GetInspectMenuEnabled() return false end
-- PlayerScripts: the camera / movement mode lists shown in the settings menu.
__rs_ps_modes = {
    ComputerCamera = {},
    ComputerMovement = {},
    TouchCamera = {},
    TouchMovement = {},
}
local function reg_ps_mode(self, bucket, event_name, mode)
    if mode == nil then return end
    local list = __rs_ps_modes[bucket]
    for _, v in ipairs(list) do
        if v == mode then return end
    end
    table.insert(list, mode)
    fire(self, event_name, mode)
end
function M.RegisterComputerCameraMovementMode(self, mode)
    reg_ps_mode(self, "ComputerCamera", "ComputerCameraMovementModeRegistered", mode)
end
function M.RegisterComputerMovementMode(self, mode)
    reg_ps_mode(self, "ComputerMovement", "ComputerMovementModeRegistered", mode)
end
function M.RegisterTouchCameraMovementMode(self, mode)
    reg_ps_mode(self, "TouchCamera", "TouchCameraMovementModeRegistered", mode)
end
function M.RegisterTouchMovementMode(self, mode)
    reg_ps_mode(self, "TouchMovement", "TouchMovementModeRegistered", mode)
end
function M.ClearComputerCameraMovementModes() table.clear(__rs_ps_modes.ComputerCamera) end
function M.ClearComputerMovementModes() table.clear(__rs_ps_modes.ComputerMovement) end
function M.ClearTouchCameraMovementModes() table.clear(__rs_ps_modes.TouchCamera) end
function M.ClearTouchMovementModes() table.clear(__rs_ps_modes.TouchMovement) end

-------------------------------------------------------------------- Camera
-- Rays and projections from the camera's CFrame, FieldOfView (vertical) and
-- ViewportSize; "Screen" coordinates start under the 58 px top bar.
local INSET = 58
-- On a simulated device the projection spans the whole screen, notch and
-- all, and viewport points start at the safe area's corner (measured,
-- iPhone 14 portrait: a point straight ahead is at (389/2, 843/2 - 47)).
local function cam_basis(cam)
    local vs = cam.ViewportSize
    local th = math.tan(math.rad(cam.FieldOfView) / 2)
    local sw, sh, sl, st = __rs_view_frame()
    if sw and sw > 0 and (sl ~= 0 or st ~= 0 or sw ~= vs.X or sh ~= vs.Y) then
        return cam.CFrame, vs, th, sw / math.max(sh, 1), Vector2.new(sw, sh), Vector2.new(sl, st)
    end
    return cam.CFrame, vs, th, vs.X / math.max(vs.Y, 1), vs, Vector2.zero
end
-- ProjectionType Orthographic (Studio with SupportOrthoCameraApi): half the
-- view's width and height in studs from OrthographicSize / Mode and
-- ViewStretch; rays start on the camera plane and run along LookVector.
-- Without that flag (a client's scripts outside Studio) Enum.ProjectionType doesn't
-- exist and every camera is perspective: the item is looked up once.
local ORTHO
local function ortho_half(cam, vs)
    if ORTHO == nil then
        local ok, item = pcall(function() return Enum.ProjectionType.Orthographic end)
        ORTHO = ok and item or false
    end
    if not ORTHO or cam.ProjectionType ~= ORTHO then return nil end
    local a = vs.X / math.max(vs.Y, 1)
    local s = cam.OrthographicSize / 2
    local m = cam.OrthographicMode
    local h = s
    if m == Enum.OrthographicMode.Horizontal or (m == Enum.OrthographicMode.MaxAxis and a >= 1) then
        h = s / a
    elseif m == Enum.OrthographicMode.Diagonal then
        h = s / math.sqrt(1 + a * a)
    end
    return h * a * cam.ViewStretch, h
end
local function cam_inset(vs)
    if edit_dm() then return 0 end
    if vs.X <= 1 and vs.Y <= 1 then return 0 end
    local ok, gs = pcall(game.GetService, game, "GuiService")
    if ok and gs then
        local ok2, tl = pcall(function() return gs:GetGuiInset() end)
        if ok2 and tl then return tl.Y end
    end
    return INSET
end
local function cam_float_arg(v, idx)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    local t = type(v)
    if t == "number" then return v end
    if t == "boolean" then return v and 1 or 0 end
    if t == "string" then
        local n = tonumber(v)
        if n ~= nil then return n end
        error("Unable to cast string to float", 0)
    end
    error("Unable to cast " .. cas_cast_name(v) .. " to float", 0)
end
local function cam_vec3_arg(v, idx)
    if v == nil then error("Argument " .. idx .. " missing or nil", 0) end
    if typeof(v) == "Vector3" then return v end
    error("Unable to cast " .. cas_cast_name(v) .. " to Vector3", 0)
end
function M.ViewportPointToRay(self, x, y, depth)
    local d = if depth ~= nil then cam_float_arg(depth, 3) else 0
    local ny_in = cam_float_arg(y, 2)
    local nx_in = cam_float_arg(x, 1)
    local cf, vs, th, asp, full, off = cam_basis(self)
    local ow, oh = ortho_half(self, vs)
    if ow then
        local o = cf.Position + cf.RightVector * ((2 * nx_in / vs.X - 1) * ow) + cf.UpVector * ((1 - 2 * ny_in / vs.Y) * oh)
        return Ray.new(o + cf.LookVector * d, cf.LookVector)
    end
    local fx = math.max(1, math.floor(full.X + 0.5))
    local fy = math.max(1, math.floor(full.Y + 0.5))
    local focal = (fy * 0.5) / th
    local lx = ((nx_in + off.X) - fx * 0.5) / focal
    local ly = (fy * 0.5 - (ny_in + off.Y)) / focal
    local local_dir = Vector3.new(lx, ly, -1).Unit
    local dir = cf:VectorToWorldSpace(local_dir)
    local near = -self.NearPlaneZ
    local origin = cf.Position + dir * (near / -local_dir.Z + d)
    return Ray.new(origin, dir)
end
function M.ScreenPointToRay(self, x, y, depth)
    local d = if depth ~= nil then cam_float_arg(depth, 3) else 0
    local ny_in = cam_float_arg(y, 2)
    local nx_in = cam_float_arg(x, 1)
    local ins = cam_inset(self.ViewportSize)
    return M.ViewportPointToRay(self, nx_in, ny_in + ins, d)
end
function M.WorldToViewportPoint(self, p)
    local pt = cam_vec3_arg(p, 1)
    local cf, vs, th, asp, full, off = cam_basis(self)
    local lp = cf:PointToObjectSpace(pt)
    local z = -lp.Z
    local ow, oh = ortho_half(self, vs)
    if ow then
        local x = (lp.X / ow + 1) / 2 * vs.X
        local y = (1 - lp.Y / oh) / 2 * vs.Y
        return Vector3.new(x, y, z), z > 0 and x >= 0 and x <= vs.X and y >= 0 and y <= vs.Y
    end
    local fx = math.max(1, math.floor(full.X + 0.5))
    local fy = math.max(1, math.floor(full.Y + 0.5))
    local x = (lp.X / (z * th * (fx / fy)) + 1) / 2 * fx - off.X
    local y = (1 - lp.Y / (z * th)) / 2 * fy - off.Y
    return Vector3.new(x, y, z), z > 0 and x >= 0 and x <= vs.X and y >= 0 and y <= vs.Y
end
function M.WorldToScreenPoint(self, p)
    local pt = cam_vec3_arg(p, 1)
    local v, on = M.WorldToViewportPoint(self, pt)
    local ins = cam_inset(self.ViewportSize)
    return Vector3.new(v.X, v.Y - ins, v.Z), on
end
function M.GetRenderCFrame(self) return self.CFrame end
function M.GetPartsObscuringTarget(self, ...)
    local n_args = select("#", ...)
    if n_args < 2 then
        error("Argument 2 missing or nil", 0)
    end
    local points, ignore = select(1, ...), select(2, ...)
    if type(ignore) ~= "table" then
        error("Expected table argument, got " .. type(ignore), 0)
    end
    local clean_ignore = {}
    for i = 1, #ignore do
        local item = ignore[i]
        if item ~= nil then
            if typeof(item) ~= "Instance" then
                error("Unable to cast value to Object", 0)
            end
            table.insert(clean_ignore, item)
        end
    end
    if points == nil then
        error("Argument 1 missing or nil", 0)
    end
    if type(points) ~= "table" or (#points == 0 and next(points) ~= nil) then
        error("Unable to cast " .. cas_cast_name(points) .. " to Array", 0)
    end
    -- Parts hit between the camera and each point (Invisicam).
    local params = RaycastParams.new()
    params.FilterType = Enum.RaycastFilterType.Exclude
    params.FilterDescendantsInstances = clean_ignore
    local out, seen = {}, {}
    local from = self.CFrame.Position
    for _, p in points do
        if typeof(p) ~= "Vector3" then continue end
        local origin = from
        for _ = 1, 16 do
            local r = workspace:Raycast(origin, p - origin, params)
            if not r then break end
            if not seen[r.Instance] then seen[r.Instance] = true; table.insert(out, r.Instance) end
            origin = r.Position + (p - origin).Unit * 0.01
        end
    end
    return out
end

------------------------------------------------- Player:Move / Humanoid:Move
-- Humanoid:Move sets MoveDirection (at most length 1); relative to the
-- camera it turns with the camera's heading. Player:Move moves its character.
local move_warned = {} -- by UserId
local function parse_vec3_str(s)
    local parts = {}
    local start = 1
    while true do
        local i = string.find(s, "[,;]", start)
        if not i then
            table.insert(parts, string.sub(s, start))
            break
        end
        table.insert(parts, string.sub(s, start, i - 1))
        start = i + 1
    end
    if #parts < 3 then return nil end
    local function lead(p)
        local m = string.match(p, "^%s*([+-]?%d*%.?%d+[eE]?[+-]?%d*)")
        return (m and tonumber(m)) or 0
    end
    return Vector3.new(lead(parts[1]), lead(parts[2]), lead(parts[3]))
end
local player_move_warned = setmetatable({}, { __mode = "k" })
function M.Move(self, dir_arg, rel_arg)
    -- Adapted from roblox-engine-emulator (world/humanoid.rs move_in).
    local relative = false
    if rel_arg ~= nil then
        local rt = type(rel_arg)
        if rt == "boolean" then
            relative = rel_arg
        elseif rt == "number" then
            relative = rel_arg ~= 0
        elseif rt == "string" then
            local lo = string.lower(rel_arg)
            if lo == "true" then relative = true
            elseif lo == "false" then relative = false
            else error("Unable to cast string to bool", 0) end
        else
            error("Unable to cast " .. cas_cast_name(rel_arg) .. " to bool", 0)
        end
    end
    local dir
    if dir_arg == nil then
        error("Argument 1 missing or nil", 0)
    elseif typeof(dir_arg) == "Vector3" then
        dir = dir_arg
    elseif type(dir_arg) == "string" then
        dir = parse_vec3_str(dir_arg)
        if dir == nil then
            error("Unable to cast string to Vector3", 0)
        end
    else
        error("Unable to cast " .. cas_cast_name(dir_arg) .. " to Vector3", 0)
    end
    local h = self
    if self:IsA("Player") then
        local ch = self.Character
        h = ch and ch:FindFirstChildOfClass("Humanoid")
        if not h then
            if not ch then
                if not player_move_warned[self] then
                    player_move_warned[self] = true
                    warn("Player:Move called, but player currently has no character.")
                end
            else
                warn("Player:Move called, but player currently has no humanoid.")
            end
            return
        end
    end
    if not h:IsDescendantOf(game) then return end
    if relative then
        local cam = workspace.CurrentCamera
        if cam then
            if h:GetState() == Enum.HumanoidStateType.Swimming then
                dir = cam.CFrame:VectorToWorldSpace(dir)
            else
                local look = cam.CFrame.LookVector
                local sq = look.X * look.X + look.Z * look.Z
                if sq <= 0 then
                    dir = Vector3.zero
                else
                    local inv = 1 / math.sqrt(sq)
                    local fx, fz = look.X * inv, look.Z * inv
                    local rx = -fz * dir.X + fx * -dir.Z
                    local rz = fx * dir.X + fz * -dir.Z
                    dir = Vector3.new(if rx == 0 then 0 else rx, 0, if rz == 0 then 0 else rz)
                end
            end
        end
    end
    local dx, dy, dz = dir.X, dir.Y, dir.Z
    if dx ~= dx or dy ~= dy or dz ~= dz or math.abs(dx) == math.huge or math.abs(dy) == math.huge or math.abs(dz) == math.huge then
        dir = Vector3.zero
    else
        dx = math.clamp(dx, -1e6, 1e6)
        dy = math.clamp(dy, -1e6, 1e6)
        dz = math.clamp(dz, -1e6, 1e6)
        local sq = dx * dx + dy * dy + dz * dz
        if sq <= 1e-5 then
            dir = Vector3.zero
        else
            local v = Vector3.new(dx, dy, dz).Unit
            dir = Vector3.new(if v.X == 0 then 0 else v.X, if v.Y == 0 then 0 else v.Y, if v.Z == 0 then 0 else v.Z)
        end
    end
    local old = h.MoveDirection
    if old ~= dir then
        __rs_set_raw(h, "MoveDirection", dir)
    end
end

-- WorldRoot:BulkMoveTo: each part to its CFrame (the mode only changes which
-- events Roblox fires; Changed fires here either way).
local function bulk_cast_name(v)
    local t = typeof(v)
    if t == "number" then return "double"
    elseif t == "boolean" then return "bool"
    elseif t == "function" then return "Function"
    elseif t == "EnumItem" then return tostring(v.EnumType)
    elseif t == "table" then
        local n = #v
        local count = 0
        for _ in pairs(v) do count += 1 end
        if count > n then return "Dictionary" end
        return "Array"
    end
    return t
end

local function is_dict_table(t)
    local n = #t
    local count = 0
    for k in pairs(t) do
        count += 1
        if type(k) ~= "number" or k < 1 or k > n or k ~= math.floor(k) then
            return true
        end
    end
    return count > n
end

function M.BulkMoveTo(self, parts, cframes, mode)
    if mode ~= nil then
        local mt = typeof(mode)
        if mt == "EnumItem" then
            if mode.EnumType ~= Enum.BulkMoveMode then
                error("Unable to cast " .. tostring(mode.EnumType) .. " to BulkMoveMode", 0)
            end
        elseif mt == "string" then
            if mode ~= "FireAllEvents" and mode ~= "FireCFrameChanged" then
                error("Unable to cast string to BulkMoveMode", 0)
            end
        elseif mt == "number" then
            local iv = math.floor(mode)
            if iv ~= 0 and iv ~= 1 then
                error("Unable to cast double to BulkMoveMode", 0)
            end
        else
            error("Unable to cast " .. bulk_cast_name(mode) .. " to BulkMoveMode", 0)
        end
    end
    if cframes == nil then
        error("Argument 2 missing or nil", 0)
    end
    if type(cframes) ~= "table" then
        error("Unable to cast " .. bulk_cast_name(cframes) .. " to Array", 0)
    end
    if is_dict_table(cframes) then
        error("Unable to cast Dictionary to Array", 0)
    end
    if type(parts) ~= "table" then
        error("Expected table argument, got " .. type(parts), 0)
    end
    local np = #parts
    local nc = #cframes
    for i = 1, np do
        local p = parts[i]
        if p ~= nil and typeof(p) ~= "Instance" then
            error("Unable to cast value to Object", 0)
        end
    end
    if np ~= nc then
        error(string.format("Length of part list (%d) and length of CFrame list (%d) do not match.", np, nc), 0)
    end
    for i = 1, nc do
        local cf = cframes[i]
        if typeof(cf) ~= "CFrame" then
            error(string.format("CFrame list must only contain CFrames, cframeList[%d] is a %s.", i, bulk_cast_name(cf)), 0)
        end
    end
    for i = 1, np do
        local p = parts[i]
        if p ~= nil and p:IsA("BasePart") then
            p.CFrame = cframes[i]
        end
    end
end

-- The Content datatype (asset references): kept as its URI string here;
-- Content properties take strings.
Content = {
    none = "",
    fromUri = function(uri) return tostring(uri) end,
    fromAssetId = function(id) return "rbxassetid://" .. tostring(id) end,
}

------------------------------------------------- SharedTableRegistry
-- SharedTable itself is src/sharedtable.rs. One Luau state per side here,
-- so a SharedTable is shared by reference across every script and Actor of
-- that side; the registry hands out the same object by name.
local shared_tables = {}
function M.GetSharedTable(self, name)
    local t = shared_tables[name]
    if not t then t = SharedTable.new(); shared_tables[name] = t end
    return t
end
function M.SetSharedTable(self, name, t) shared_tables[name] = t end

---------------------------------------------------------------- RunService
-- Bound functions run every frame in priority order (lowest first), before
-- RenderStepped's own connections; one that yields doesn't hold up the rest.
local render_steps, render_order, render_conn, render_ran = {}, {}, nil, false
local function render_sort()
    render_order = table.clone(render_steps)
    table.sort(render_order, function(a, b)
        if a.p ~= b.p then return a.p < b.p end
        if a.name ~= b.name then return a.name < b.name end
        return a.n < b.n
    end)
end
local function run_render_steps(dt)
    local snap = render_order
    for _, e in snap do
        if e.active then
            if rs_spawn_with_identity then
                rs_spawn_with_identity(e.name, e.ident, 0, e.fn, dt)
            else
                task.spawn(e.fn, dt)
            end
        end
    end
end
__rs_run_render_steps = function(dt)
    if #render_order > 0 then
        render_ran = true
        run_render_steps(dt)
    end
end
local render_seq = 0
function M.BindToRenderStep(self, name, priority, fn)
    render_seq += 1
    local p = if typeof(priority) == "EnumItem" then priority.Value else tonumber(priority)
    local ident = if __rs_get_identity then __rs_get_identity() else 2
    local owner = if rs_get_script_owner then rs_get_script_owner(fn) else 0
    local entry = { name = name, p = p or 0, n = render_seq, fn = fn, ident = ident, owner = owner, active = true }
    table.insert(render_steps, entry)
    render_sort()
    if not render_conn then
        render_conn = self.RenderStepped:Connect(function(dt)
            if render_ran then
                render_ran = false
                return
            end
            run_render_steps(dt)
        end)
    end
end
function M.UnbindFromRenderStep(self, name)
    local removed = 0
    for i = #render_steps, 1, -1 do
        if render_steps[i].name == name then
            render_steps[i].active = false
            table.remove(render_steps, i)
            removed += 1
        end
    end
    if removed >= 2 then
        warn("RunService:UnbindFromRenderStep removed different functions with same reference name " .. tostring(name) .. " " .. removed .. " times.")
    end
    if removed > 0 then
        render_sort()
    end
end

------------------------------------------------------------ seats
-- What Roblox does when a Humanoid sits in a Seat / VehicleSeat (the engine
-- decides when, see play.rs update_seat): a SeatWeld from the seat to the
-- HumanoidRootPart, Seat.Occupant, Humanoid.SeatPart and Humanoid.Sit.
-- The weld as Studio builds it: C0 = (0, Seat.Size.Y × 0.5, 0)
-- and C1 = (0, y, 0), both turned by the basis look (0, -1, 0) / up (0, 0, -1)
-- (Angles(-π/2, 0, 0)). R6: y = -(max(root.Size.Y, 0.05) × 0.5 + 0.5).
-- R15: y = root RootRigAttachment.Y - LowerTorso RootRigAttachment.Y
-- + LowerTorso LeftHipRigAttachment.Y + LeftUpperLeg LeftHipRigAttachment.Z
-- - LeftUpperLeg.Size.Z × 0.5 (the thigh lies flat, so its Z is its height).
local function seat_att(part, name)
    local a = part and part:FindFirstChild(name)
    return if a and a:IsA("Attachment") then a.Position else Vector3.zero
end
function __rs_seat(humanoid, seat, root)
    local turn = CFrame.Angles(-math.pi / 2, 0, 0)
    local y
    if humanoid.RigType == Enum.HumanoidRigType.R6 then
        y = -(math.max(root.Size.Y, 0.05) * 0.5 + 0.5)
    else
        local char = humanoid.Parent
        local lower = char and char:FindFirstChild("LowerTorso")
        local leg = char and char:FindFirstChild("LeftUpperLeg")
        y = seat_att(root, "RootRigAttachment").Y
        if lower then
            y = y - seat_att(lower, "RootRigAttachment").Y + seat_att(lower, "LeftHipRigAttachment").Y
        end
        if leg then
            y = y + seat_att(leg, "LeftHipRigAttachment").Z - leg.Size.Z * 0.5
        end
    end
    local c0 = CFrame.new(0, seat.Size.Y * 0.5, 0) * turn
    local c1 = CFrame.new(0, y, 0) * turn
    -- Move the character's root to the seat first (CFrame write carries the
    -- welded character assembly once) so activating SeatWeld does not pull
    -- an unanchored vehicle toward the character's old position.
    root.CFrame = seat.CFrame * c0 * c1:Inverse()
    local w = Instance.new("Weld")
    w.Name = "SeatWeld"
    w.Part0 = seat
    w.Part1 = root
    w.C0 = c0
    w.C1 = c1
    __rs_seated(humanoid, seat)
    w.Parent = seat
end
-- A SeatWeld already under the seat holds the humanoid (one a script or
-- the server made): what a Seat does for any Weld named SeatWeld
-- added under it whose Part1 is a humanoid's body part: Occupant, SeatPart
-- and Sit [verified: matches Roblox: the name "SeatWeld", IsA Weld].
function __rs_seated(humanoid, seat)
    __rs_set_raw(seat, "Occupant", humanoid)
    __rs_set_raw(humanoid, "SeatPart", seat)
    humanoid.Sit = true
end
function __rs_unseat(humanoid, seat)
    if seat then
        for _, w in seat:GetChildren() do
            if w.Name == "SeatWeld" and w:IsA("Weld") then w:Destroy() end
        end
        if seat.Occupant == humanoid then __rs_set_raw(seat, "Occupant", nil) end
        if seat:IsA("VehicleSeat") then
            seat.Throttle = 0
            seat.ThrottleFloat = 0
            seat.Steer = 0
            seat.SteerFloat = 0
        end
    end
    __rs_set_raw(humanoid, "SeatPart", nil)
    humanoid.Sit = false
end

-------------------------------------- RaycastParams / OverlapParams / CatalogSearchParams
-- Adapted from roblox-engine-emulator (lua/prelude.luau).
function M.__rs_install_params()
    local params_data = {
        RaycastParams = setmetatable({}, { __mode = "k" }),
        OverlapParams = setmetatable({}, { __mode = "k" }),
        CatalogSearchParams = setmetatable({}, { __mode = "k" }),
    }
    local orig_typeof = typeof
    typeof = function(v)
        local t = orig_typeof(v)
        if t == "userdata" then
            if params_data.RaycastParams[v] ~= nil then return "RaycastParams" end
            if params_data.OverlapParams[v] ~= nil then return "OverlapParams" end
            if params_data.CatalogSearchParams[v] ~= nil then return "CatalogSearchParams" end
        end
        return t
    end
    local filter_lists = {
        FilterDescendantsInstances = true,
        ExcludeInstances = true,
        IncludeInstances = true,
    }
    local function list_copy(v)
        if type(v) ~= "table" then return v end
        local n = #v
        local out = table.create(n)
        for i = 1, n do out[i] = v[i] end
        return out
    end
    local function params_list_read(list, value, limit)
        local path = {}
        local function read(tbl, depth)
            if depth > limit then
                return "Tables are too deeply nested"
            elseif path[tbl] then
                return "Tables cannot be cyclic"
            end
            path[tbl] = true
            for i = 1, rawlen(tbl) do
                local item = rawget(tbl, i)
                local kind = typeof(item)
                if kind == "Instance" then
                    list[#list + 1] = item
                elseif kind == "table" then
                    local why = read(item, depth + 1)
                    if why then return why end
                elseif item ~= nil then
                    return "Invalid value type; table must only contain Instances and other tables"
                end
            end
            path[tbl] = nil
            return nil
        end
        return read(value, 1)
    end
    local function float32(n)
        return (string.unpack("f", string.pack("f", n)))
    end
    local function fixed_f(n)
        if n ~= n then
            return if string.byte(string.pack(">d", n), 1) >= 128 then "-nan(ind)" else "nan"
        end
        return string.format("%f", n)
    end
    local function number_of(v)
        if type(v) == "number" then return v end
        if type(v) == "string" then return tonumber(v) end
        return nil
    end
    local function integer_trunc(n, bits)
        local whole = if n >= 0 then math.floor(n) else math.ceil(n)
        local least = -2 ^ (bits - 1)
        if whole >= least and whole < 2 ^ (bits - 1) then
            return whole
        end
        return least
    end
    local function number_expected(v)
        return "invalid argument #3 (number expected, got " .. typeof(v) .. ")"
    end
    local function bounded_float(name, least)
        return function(v)
            local n = number_of(v)
            if n == nil then error(number_expected(v), 3) end
            n = float32(n)
            if not (n >= least and n < math.huge) then
                error(name .. " must be finite and greater than or equal to " .. least .. ", got " .. fixed_f(n), 0)
            end
            return n
        end
    end
    local function truth(v) return not not v end
    local params_casts = {
        CollisionGroup = function(v)
            if type(v) == "number" then return tostring(v) end
            if type(v) ~= "string" then
                error("invalid argument #3 (string expected, got " .. typeof(v) .. ")", 3)
            end
            return v
        end,
        FilterType = function(v)
            if typeof(v) == "EnumItem" then
                if v.EnumType == Enum.RaycastFilterType then return v end
                local en = string.match(tostring(v), "^Enum%.([^%.]+)%.") or "EnumItem"
                error("Invalid type '" .. en .. "' for enum 'RaycastFilterType'", 0)
            end
            error("Invalid value for enum 'RaycastFilterType'", 0)
        end,
        IgnoreWater = truth,
        RespectCanCollide = truth,
        BruteForceAllSlow = truth,
        Margin = bounded_float("Margin", 0),
        SizeGradient = bounded_float("SizeGradient", -1),
        Tolerance = function(v)
            local n = number_of(v)
            if n == nil then error(number_expected(v), 3) end
            n = float32(n)
            if not (n >= 0 and n <= 0.0501) then
                error("Tolerance outside bounds: Expected 0 - 0.050000, got " .. fixed_f(n), 0)
            end
            return n
        end,
        MaxParts = function(v)
            local n = number_of(v)
            return if n then integer_trunc(n, 32) else 0
        end,
    }
    local function params_equal(type_name)
        return function(left, right)
            local stored = params_data[type_name]
            local a, b = stored[left], stored[right]
            if a == nil or b == nil then return false end
            for _, pair in { { a, b }, { b, a } } do
                for k, v in pair[1] do
                    local o = pair[2][k]
                    if type(v) == "table" and type(o) == "table" then
                        if #v ~= #o then return false end
                        for i = 1, #v do
                            if v[i] ~= o[i] then return false end
                        end
                    elseif v ~= o then
                        return false
                    end
                end
            end
            return true
        end
    end
    local function params_text(type_name, fields)
        return function(data)
            return function()
                local parts = {}
                for _, field in fields do
                    local name, val = field[1], data[field[1]]
                    if val == nil then val = field[2] end
                    local text
                    if field[3] then
                        text = if val ~= field[2] then string.format("%d", val) else nil
                    elseif type(val) == "table" and name == "FilterDescendantsInstances" then
                        text = if #val == 0 then "{}" elseif #val == 1 then "{" .. tostring(val[1]) .. "}" else "{" .. #val .. " instances...}"
                    elseif type(val) == "table" then
                        local names = {}
                        for _, item in val do
                            table.insert(names, if typeof(item) == "EnumItem" then tostring(item.Value) else tostring(item))
                        end
                        text = table.concat(names, ",")
                    elseif type(val) == "number" then
                        text = string.format("%.9g", val)
                    elseif typeof(val) == "EnumItem" then
                        text = val.Name
                    else
                        text = tostring(val)
                    end
                    if text then
                        table.insert(parts, name .. "=" .. text)
                    end
                end
                return type_name .. "{" .. table.concat(parts, ", ") .. "}"
            end
        end
    end
    local function make_filter_params_type(type_name, fields, text_fn)
        local known = { FilterType = true, ExcludeInstances = true, IncludeInstances = true }
        for k in fields do known[k] = true end
        local stored = params_data[type_name]
        local eq_fn = params_equal(type_name)
        local add_to_filter = function(self, added)
            local data = stored[self]
            if data == nil then
                error("invalid argument #1 to 'AddToFilter' (" .. type_name .. " expected, got " .. typeof(self) .. ")", 2)
            end
            local list = data.FilterDescendantsInstances
            local kind = typeof(added)
            if kind == "Instance" then
                list[#list + 1] = added
            elseif kind == "table" then
                local why = params_list_read(list, added, 298)
                if why then error(why, 0) end
            else
                error("Expected a table or Instance", 0)
            end
        end
        return {
            new = function()
                local data = table.clone(fields)
                data.FilterType = Enum.RaycastFilterType.Exclude
                data.FilterDescendantsInstances = {}
                local idx_fn = function(_, key)
                    if type(key) ~= "string" then
                        error("invalid argument #2 (string expected, got " .. typeof(key) .. ")", 2)
                    end
                    if key == "AddToFilter" then return add_to_filter end
                    if not known[key] then
                        error(key .. " is not a valid member of " .. type_name, 0)
                    end
                    local v = data[key]
                    return if filter_lists[key] then list_copy(v) else v
                end
                local newidx_fn = function(_, key, val)
                    if type(key) ~= "string" then
                        error("invalid argument #2 (string expected, got " .. typeof(key) .. ")", 2)
                    end
                    if not known[key] then
                        error(key .. " is not a valid member of " .. type_name, 0)
                    end
                    if filter_lists[key] then
                        if val == nil and key ~= "FilterDescendantsInstances" then
                            data[key] = nil
                            return
                        end
                        local list = {}
                        data[key] = list
                        if type(val) ~= "table" then
                            error("Invalid value type; expected a table", 0)
                        end
                        local why = params_list_read(list, val, 297)
                        if why then error(why, 0) end
                        return
                    end
                    local cast = params_casts[key]
                    data[key] = if cast then cast(val) else val
                end
                local obj = newproxy(true)
                local mt = getmetatable(obj)
                mt.__type = type_name
                mt.__metatable = "The metatable is locked"
                mt.__index = idx_fn
                mt.__newindex = newidx_fn
                mt.__tostring = text_fn(data)
                mt.__eq = eq_fn
                stored[obj] = data
                return obj
            end,
        }
    end
    RaycastParams = table.freeze(make_filter_params_type(
        "RaycastParams",
        {
            FilterDescendantsInstances = {},
            IgnoreWater = false,
            RespectCanCollide = false,
            CollisionGroup = "Default",
            BruteForceAllSlow = false,
            Margin = 0,
            SizeGradient = 0,
        },
        params_text("RaycastParams", {
            { "IgnoreWater", false },
            { "Margin", 0 },
            { "SizeGradient", 0 },
            { "BruteForceAllSlow", false },
            { "RespectCanCollide", false },
            { "CollisionGroup", "Default" },
            { "FilterDescendantsInstances", {} },
        })
    ))
    OverlapParams = table.freeze(make_filter_params_type(
        "OverlapParams",
        {
            FilterDescendantsInstances = {},
            MaxParts = 0,
            Tolerance = 0,
            RespectCanCollide = false,
            CollisionGroup = "Default",
            BruteForceAllSlow = false,
        },
        params_text("OverlapParams", {
            { "MaxParts", 0 },
            { "Tolerance", 0 },
            { "BruteForceAllSlow", false },
            { "RespectCanCollide", false },
            { "CollisionGroup", "Default" },
            { "FilterDescendantsInstances", {} },
        })
    ))
    local function whole_cast(bits)
        return function(v)
            local n = number_of(v)
            if n == nil then error(number_expected(v), 3) end
            return integer_trunc(n, bits)
        end
    end
    local catalog_casts = {
        MinPrice = whole_cast(32),
        MaxPrice = whole_cast(32),
        CreatorId = whole_cast(64),
    }
    local catalog_fields_def
    local catalog_text_fn
    CatalogSearchParams = table.freeze({
        new = function()
            if not catalog_fields_def then
                catalog_fields_def = {
                    { "SearchKeyword", "" },
                    { "MinPrice", 0, true },
                    { "MaxPrice", 2147483647, true },
                    { "CategoryFilter", Enum.CatalogCategoryFilter.None },
                    { "SortType", Enum.CatalogSortType.Relevance },
                    { "SortAggregation", Enum.CatalogSortAggregation.AllTime },
                    { "SalesTypeFilter", Enum.SalesTypeFilter.All },
                    { "CreatorName", "" },
                    { "Limit", 30 },
                    { "CreatorId", 0, true },
                    { "CreatorType", Enum.CreatorTypeFilter.All },
                    { "BundleTypes", {} },
                    { "AssetTypes", {} },
                    { "IncludeOffSale", false },
                }
                catalog_text_fn = params_text("CatalogSearchParams", catalog_fields_def)
            end
            local data, known = {}, {}
            for _, f in catalog_fields_def do
                known[f[1]] = true
                data[f[1]] = if type(f[2]) == "table" then {} else f[2]
            end
            local idx_fn = function(_, key)
                if type(key) ~= "string" then
                    error("invalid argument #2 (string expected, got " .. typeof(key) .. ")", 2)
                end
                if not known[key] then
                    error(key .. " is not a valid member of CatalogSearchParams", 0)
                end
                return data[key]
            end
            local newidx_fn = function(_, key, val)
                if type(key) ~= "string" then
                    error("invalid argument #2 (string expected, got " .. typeof(key) .. ")", 2)
                end
                if not known[key] then
                    error(key .. " is not a valid member of CatalogSearchParams", 0)
                end
                local cast = catalog_casts[key]
                data[key] = if cast then cast(val) else val
            end
            local obj = newproxy(true)
            local mt = getmetatable(obj)
            mt.__type = "CatalogSearchParams"
            mt.__metatable = "The metatable is locked"
            mt.__index = idx_fn
            mt.__newindex = newidx_fn
            mt.__tostring = catalog_text_fn(data)
            mt.__eq = params_equal("CatalogSearchParams")
            params_data.CatalogSearchParams[obj] = data
            return obj
        end,
    })
    return params_data
end

-- Teardown hook called from runtime::stop_script_callbacks when scripts stop:
-- disconnects LuaSignal handlers/waiters and unbinds RunService:BindToRenderStep
-- entries owned by any stopped script slot.
return function(slots)
    local stopped = {}
    for _, slot in slots do
        stopped[slot] = true
        local conns = lua_signal_by_owner[slot]
        if conns then
            lua_signal_by_owner[slot] = nil
            for c in conns do
                c.Disconnect()
            end
        end
        local waiters = lua_waiters_by_owner[slot]
        if waiters then
            lua_waiters_by_owner[slot] = nil
            for w in waiters do
                local i = table.find(w.list, w)
                if i then table.remove(w.list, i) end
            end
        end
    end
    local removed_step = false
    for i = #render_steps, 1, -1 do
        local e = render_steps[i]
        if e.owner and stopped[e.owner] then
            e.active = false
            table.remove(render_steps, i)
            removed_step = true
        end
    end
    if removed_step then
        render_sort()
    end
end
