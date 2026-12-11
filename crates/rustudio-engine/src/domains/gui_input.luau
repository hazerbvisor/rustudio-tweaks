-- rustudio engine domain gui_input (src/domains/gui_input.rs): GUI objects,
-- input services, the input action system, styles, haptics / VR / gamepad,
-- proximity prompts. Studio's behaviour measured in an offline Studio
-- (checks/parity/gui_input.md). Loaded once per runtime after the library.
local G = ...
local fire, log = G.fire, G.log
-- The current DataModel. The native helper sends changed roots since the
-- last refresh, including when the editor replaces the whole document.
local game = game
local workspace = workspace
local function refresh_game()
    local ok, g, w = pcall(G.world_roots)
    if ok then
        if g then game = g end
        if w then workspace = w end
    end
end

local methods, get, set = {}, {}, {}
local M = { methods = methods, get = get, set = set }
local LM = __rs_lua_methods -- library methods this domain takes over

-- A service, or nil when the DataModel's copy is gone (GetService can
-- hand back a destroyed one on a live client).
local function svc(name)
    if game == nil then refresh_game() end
    if game == nil then return nil end
    local ok, s = pcall(game.GetService, game, name)
    if ok and s and pcall(function() return s.Parent end) then return s end
    return game:FindFirstChildOfClass(name)
end
local function changed(inst, prop)
    fire(inst, "Changed", prop)
    fire(inst, "Changed:" .. prop)
end
local function enum(e, name) return Enum[e][name] end
local function f32(x) return Vector3.new(x, 0, 0).X end
local function isa(v, c) return typeof(v) == "Instance" and v:IsA(c) end
local function is_enum(v, e)
    if typeof(v) ~= "EnumItem" then return false end
    local ok, item = pcall(function() return Enum[e][v.Name] end)
    return ok and item == v
end
local function argerr(n, fn, want, got)
    error(string.format("invalid argument #%d to '%s' (%s expected, got %s)", n, fn, want, typeof(got)), 0)
end
-- Players.LocalPlayer (gui_input.rs local_player: read natively, as it is
-- asked every frame; svc + pcall cost ~1-1.8 ms a step in a large place).
local local_player = G.local_player
local KEY_NONE
for _, k in Enum.KeyCode:GetEnumItems() do
    if k.Value == 0 then KEY_NONE = k break end
end
local function input_object(fields)
    local t = { KeyCode = KEY_NONE, UserInputState = Enum.UserInputState.None, UserInputType = Enum.UserInputType.None,
        Position = Vector3.zero, Delta = Vector3.zero }
    for k, v in fields do t[k] = v end
    return G.new_input_object(t)
end
-- Visible all the way up and in an enabled LayerCollector.
local function shown(o)
    local cur = o
    while cur do
        if cur:IsA("GuiObject") then
            if not cur.Visible then return false end
        elseif cur:IsA("LayerCollector") then
            return cur.Enabled
        elseif not cur:IsA("Folder") then
            return false
        end
        cur = cur.Parent
    end
    return false
end

-------------------------------------------------------- descendant tracking
-- Instances this domain keeps up with (StyleLinks, input contexts, prompts,
-- haptic effects), found once and then through DescendantAdded.
local tracked = { StyleLink = {}, StyleQuery = {}, StyleRule = {}, InputContext = {}, ProximityPrompt = {}, HapticEffect = {}, Adorn = {} }
local tracking = false
local styles_dirty = true
local sheets_dirty = true
local links_dirty = true -- the StyleLinks or the trees they style changed: step_styles lists them again
local sel_err_dirty = setmetatable({}, { __mode = "k" })
local sel_err_all = false
__rs_styles_dirty = function()
    styles_dirty = true
end
local prompt_order = 0
local function track(i)
    local class = i.ClassName
    local set_ = tracked[class]
    if class == "ProximityPrompt" then
        if not set_[i] then
            prompt_order += 1
            set_[i] = prompt_order
        end
    elseif set_ then
        set_[i] = true
        if class == "StyleLink" or class == "StyleQuery" or class == "StyleRule" then
            styles_dirty = true
            links_dirty = true
            if class == "StyleRule" then
                sel_err_dirty[i] = true
                local p = i.Parent
                if p and p:IsA("StyleBase") then fire(p, "StyleRulesChanged") end
            end
        end
    end
    if i:IsA("HandleAdornment") or i:IsA("HandlesBase") then tracked.Adorn[i] = true end
end
local function start_tracking()
    if tracking then return end
    tracking = true
    local classes = G.is_edit()
        and { "StyleLink", "StyleQuery", "StyleRule", "HandleAdornment", "HandlesBase" }
        or { "StyleLink", "StyleQuery", "StyleRule", "InputContext", "ProximityPrompt", "HapticEffect", "HandleAdornment", "HandlesBase" }
    for _, d in G.find_classes(classes) do track(d) end
    -- Natively filtered DescendantAdded / Removing: no Lua call per instance.
    local added, removing = G.class_signals(classes)
    added:Connect(track)
    removing:Connect(function(i)
        local cn = i.ClassName
        local set_ = tracked[cn]
        if set_ then
            set_[i] = nil
            if cn == "StyleLink" or cn == "StyleQuery" or cn == "StyleRule" then
                styles_dirty = true
                links_dirty = true
                if cn == "StyleRule" then
                    sel_err_dirty[i] = nil
                    local p = i.Parent
                    if p and p:IsA("StyleBase") then fire(p, "StyleRulesChanged") end
                end
            end
        end
        tracked.Adorn[i] = nil
    end)
end

------------------------------------------------------------------ GuiService
local gs_state = {
    paused_notification = true, emotes_open = false, inspect_enabled = true, inspect_open = false,
    nav = true, groups = {},
    global_inset = { 0, 58, 0, 0 },
    open_menus = {},
    selected_core = nil,
    center_dialogs = {},
}
get["GuiService.CoreGuiNavigationEnabled"] = function() return gs_state.nav end
set["GuiService.CoreGuiNavigationEnabled"] = function(inst, _, v)
    if type(v) ~= "boolean" then error("Unable to assign property CoreGuiNavigationEnabled. bool expected, got " .. typeof(v), 0) end
    if gs_state.nav ~= v then gs_state.nav = v changed(inst, "CoreGuiNavigationEnabled") end
    return true
end
get["GuiService.PreferredTextSize"] = function()
    return (__rs_user_game_settings and __rs_user_game_settings.PreferredTextSize) or Enum.PreferredTextSize.Medium
end
get["GuiService.PreferredTransparency"] = function()
    local v = __rs_user_game_settings and __rs_user_game_settings.PreferredTransparency
    return type(v) == "number" and v or 1
end
get["GuiService.ReducedMotionEnabled"] = function()
    return (__rs_user_game_settings and __rs_user_game_settings.ReducedMotion) == true
end
-- Medium on a desktop; a simulated device's own size (measured per device).
get["GuiService.ViewportDisplaySize"] = function()
    local _, _, _, _, _, _, _, _, _, size = G.device()
    return Enum.DisplaySize[size]
end
get["GuiService.IsWindows"] = function() return true end
get["GuiService.CoreGuiFolder"] = function() return svc("CoreGui") end
get["GuiService.CoreEffectFolder"] = function() return svc("CoreGui") end
get["GuiService.DisplayScalingMode"] = function()
    local ok, v = pcall(function() return Enum.DisplayScalingMode.Auto end)
    return ok and v or nil
end
get["GuiService.ViewportSizeInMM"] = function() return Vector2.new(400, 225) end
get["GuiService.SelectedCoreObject"] = function() return gs_state.selected_core end
get["GuiService.SendCoreUiNotification"] = function() return gs_state.send_core_ui_notif end
set["GuiService.SendCoreUiNotification"] = function(_, _, v)
    if v ~= nil and type(v) ~= "function" then
        error("Unable to assign callback SendCoreUiNotification. Function expected, got " .. typeof(v), 0)
    end
    gs_state.send_core_ui_notif = v
    return true
end
set["GuiService.SelectedCoreObject"] = function(gs, _, v)
    if v ~= nil and not isa(v, "GuiObject") then
        error("Unable to assign property SelectedCoreObject. Object expected, got " .. typeof(v), 0)
    end
    local old = gs_state.selected_core
    if old == v then return true end
    if old and old.Parent then fire(old, "SelectionLost") end
    if v then fire(v, "SelectionGained") end
    gs_state.selected_core = v
    G.set_selected_core(gs, v)
    changed(gs, "SelectedCoreObject")
    return true
end

methods["GuiService.GetResolutionScale"] = function() return 1 end
methods["GuiService.GetSafeZoneOffsets"] = function() return { top = 0, bottom = 0, left = 0, right = 0 } end
methods["GuiService.GetHardwareSafeViewport"] = function()
    local w, h = G.view()
    return Vector2.new(w, h)
end
local topbar_seen
methods["GuiService.SetTopbarInset"] = function(gs, rect)
    if typeof(rect) ~= "Rect" then error("Unable to cast value to Rect", 0) end
    if G.set_topbar_inset(rect) then
        topbar_seen = G.topbar_inset()
        changed(gs, "TopbarInset")
    end
end
methods["GuiService.SetGlobalGuiInset"] = function(_, x1, y1, x2, y2)
    gs_state.global_inset = { tonumber(x1) or 0, tonumber(y1) or 0, tonumber(x2) or 0, tonumber(y2) or 0 }
end
local UNSUPPORTED_SETTINGS_ROWS = {
    ["Output DeviceFrame"] = true,
    ["HapticsFrame"] = true,
    ["In-game friends chat notificationsFrame"] = true,
}
local disabled_settings_rows = setmetatable({}, { __mode = "k" })
local settings_watch_connected = setmetatable({}, { __mode = "k" })
local function disable_settings_row(row)
    if not row or disabled_settings_rows[row] then return end
    disabled_settings_rows[row] = true
    local function dim(o)
        if not o then return end
        if o:IsA("GuiObject") then
            pcall(function() o.Interactable = false end)
            pcall(function() o.Active = false end)
            pcall(function() o.Selectable = false end)
            if o:IsA("TextLabel") or o:IsA("TextButton") then
                pcall(function() o.TextTransparency = math.max(o.TextTransparency, 0.55) end)
            elseif o:IsA("ImageLabel") or o:IsA("ImageButton") then
                pcall(function()
                    if o.Image ~= "" then
                        o.ImageTransparency = math.max(o.ImageTransparency, 0.72)
                    end
                end)
            end
        elseif o:IsA("UIStroke") then
            pcall(function() o.Transparency = math.max(o.Transparency, 0.65) end)
        end
    end
    dim(row)
    for _, d in row:GetDescendants() do
        dim(d)
    end
end
local function disable_unsupported_settings_rows()
    local cg = svc("CoreGui")
    if not cg then return end
    local rg = cg:FindFirstChild("RobloxGui")
    if not rg then return end
    local shield = rg:FindFirstChild("SettingsClippingShield")
    if not shield then return end
    local function scan(root)
        for _, d in root:GetDescendants() do
            if UNSUPPORTED_SETTINGS_ROWS[d.Name] and d:IsA("GuiObject") then
                disable_settings_row(d)
            end
        end
    end
    scan(shield)
    if not settings_watch_connected[shield] then
        settings_watch_connected[shield] = true
        shield.DescendantAdded:Connect(function(d)
            if UNSUPPORTED_SETTINGS_ROWS[d.Name] and d:IsA("GuiObject") then
                task.defer(disable_settings_row, d)
            end
        end)
    end
end
local function sync_core_menu()
    G.set_core_menu_open(next(gs_state.open_menus) ~= nil or gs_state.inspect_open)
end
methods["GuiService.SetMenuIsOpen"] = function(gs, open, menuName)
    local key = tostring(menuName or "default")
    local was = next(gs_state.open_menus) ~= nil or gs_state.inspect_open or G.menu_open()
    gs_state.open_menus[key] = (open == true) and true or nil
    sync_core_menu()
    if open == true then
        task.defer(disable_unsupported_settings_rows)
    end
    local now = next(gs_state.open_menus) ~= nil or gs_state.inspect_open or G.menu_open()
    if was ~= now then
        fire(gs, now and "MenuOpened" or "MenuClosed")
    end
end
methods["InputObject.IsModifierKeyDown"] = function(_, m)
    local uis = svc("UserInputService")
    local n = typeof(m) == "EnumItem" and m.Name or tostring(m)
    if n == "Shift" then return uis:IsKeyDown(Enum.KeyCode.LeftShift) or uis:IsKeyDown(Enum.KeyCode.RightShift) end
    if n == "Ctrl" then return uis:IsKeyDown(Enum.KeyCode.LeftControl) or uis:IsKeyDown(Enum.KeyCode.RightControl) end
    if n == "Alt" then return uis:IsKeyDown(Enum.KeyCode.LeftAlt) or uis:IsKeyDown(Enum.KeyCode.RightAlt) end
    return false
end
methods["GuiService.GetErrorMessage"] = function() return gs_state.error_msg or "" end
methods["GuiService.GetErrorCode"] = function() return gs_state.error_code or Enum.ConnectionError.OK end
methods["GuiService.GetErrorType"] = function() return gs_state.error_type or Enum.ConnectionError.OK end
methods["GuiService.ClearError"] = function()
    gs_state.error_msg = ""
    gs_state.error_code = Enum.ConnectionError.OK
    gs_state.error_type = Enum.ConnectionError.OK
    fire(svc("GuiService"), "ErrorMessageChanged")
end
function __rs_set_gui_error(code, msg)
    gs_state.error_msg = msg ~= nil and tostring(msg) or ""
    gs_state.error_code = code or Enum.ConnectionError.DisconnectLuaKick
    gs_state.error_type = Enum.ConnectionError.DisconnectErrors
    fire(svc("GuiService"), "ErrorMessageChanged")
end
methods["GuiService.BroadcastNotification"] = function() end
methods["GuiService.IsMemoryTrackerEnabled"] = function() return false end
methods["GuiService.GetAutoUIScaleHundredths"] = function() return 100 end
methods["GuiService.GetEffectiveUIScaleHundredths"] = function() return 100 end
methods["GuiService.GetRawScreenScale"] = function() return 1 end
methods["GuiService.GetScreenResolution"] = function()
    local w, h = G.view()
    return Vector2.new(w, h)
end
methods["GuiService.GetBrickCount"] = function() return 0 end
methods["GuiService.GetUiMessage"] = function() return "" end
methods["GuiService.GetErrorDetails"] = function() return {} end
methods["GuiService.GetGuiIsVisible"] = function() return true end
methods["GuiService.CloseStatsBasedOnInputString"] = function() return false end
methods["GuiService.ShowStatsBasedOnInputString"] = function() return false end
for _, n in {
    "ForceTenFootInterface", "AddKey", "RemoveKey", "AddSpecialKey", "RemoveSpecialKey",
    "SetHardwareSafeAreaInsets", "SetPurchasePromptIsShown", "SetSafeZoneOffsets", "SetUIScaleMultiplier",
    "SetUiMessage", "ToggleGuiIsVisibleForCaptures", "ToggleGuiIsVisibleIfAllowed",
    "OnNotificationDisplayed", "OnNotificationInteraction", "OpenBrowserWindow", "OpenNativeOverlay",
    "SendUIOcclusionMetricsForQueryRegion",
} do
    methods["GuiService." .. n] = function() end
end
methods["GuiService.ToggleFullscreen"] = function()
    local ok, ugs = pcall(function() return UserSettings():GetService("UserGameSettings") end)
    if ok and ugs then
        pcall(function() ugs.Fullscreen = not ugs.Fullscreen end)
    end
end
-- VRService CoreScript members
methods["VRService.IsVRAppBuild"] = function() return false end
methods["VRService.IsMaquettes"] = function() return false end
get["VRService.VRDeviceAvailable"] = function() return false end
get["VRService.VRDeviceName"] = function() return "" end
get["VRService.VRSessionState"] = function()
    local ok, v = pcall(function() return Enum.VRSessionState.Undefined end)
    return ok and v or nil
end
get["VRService.DidPointerHit"] = function() return false end
get["VRService.LaserDistance"] = function() return 0 end
get["VRService.PointerHitCFrame"] = function() return CFrame.new() end
get["VRService.QuestDisplayRefreshRate"] = function() return 0 end
get["VRService.QuestASWState"] = function() return false end
get["VRService.LaserPointer"] = function()
    local ok, v = pcall(function() return Enum.VRLaserPointerMode.Pointer end)
    return ok and v or nil
end
get["VRService.PresentationMode"] = function()
    local ok, v = pcall(function() return Enum.VRPresentationMode.Stereo end)
    return ok and v or nil
end
methods["GuiService.AddCenterDialog"] = function(_, dialog, dialogType, showFn, hideFn)
    local list = gs_state.center_dialogs
    local prev = list[#list]
    if prev and prev.hide then pcall(prev.hide) end
    table.insert(list, { dialog = dialog, kind = dialogType, show = showFn, hide = hideFn })
    if showFn then pcall(showFn) end
end
methods["GuiService.RemoveCenterDialog"] = function(_, dialog)
    local list = gs_state.center_dialogs
    for i = #list, 1, -1 do
        if list[i].dialog == dialog then
            local removed = table.remove(list, i)
            if removed.hide then pcall(removed.hide) end
            if i == #list + 1 and list[#list] and list[#list].show then
                pcall(list[#list].show)
            end
            break
        end
    end
end

get["GuiObject.Transparency"] = function(o)
    return o.BackgroundTransparency
end
set["GuiObject.Transparency"] = function(o, _, v)
    local n = tonumber(v)
    if n == nil then error("Unable to assign property Transparency. number expected, got " .. typeof(v), 0) end
    o.BackgroundTransparency = n
    if o:IsA("TextLabel") or o:IsA("TextButton") or o:IsA("TextBox") then
        o.TextTransparency = n
    end
    return true
end

get["GuiService.TopbarInset"] = G.topbar_inset
local function step_topbar()
    if not G.is_client() or G.is_edit() then return end
    local rect = G.topbar_inset()
    if rect == topbar_seen then return end
    local first = topbar_seen == nil
    topbar_seen = rect
    if first then return end
    local gs = svc("GuiService")
    if gs then changed(gs, "TopbarInset") end
end

methods["GuiService.AddSelectionParent"] = function(_, name, parent)
    gs_state.groups[tostring(name)] = { parent }
end
methods["GuiService.AddSelectionTuple"] = function(_, name, ...)
    gs_state.groups[tostring(name)] = { ... }
end
methods["GuiService.RemoveSelectionGroup"] = function(_, name) gs_state.groups[tostring(name)] = nil end
methods["GuiService.SendNotification"] = function() error("GuiService:SendNotification is not yet enabled!", 0) end
methods["GuiService.DismissNotification"] = function() error("GuiService:DismissNotification is not yet enabled!", 0) end
methods["GuiService.GetGameplayPausedNotificationEnabled"] = function() return gs_state.paused_notification end
methods["GuiService.SetGameplayPausedNotificationEnabled"] = function(_, on) gs_state.paused_notification = on == true end
methods["GuiService.SetEmotesMenuOpen"] = function(self, open)
    local v = open == true
    if gs_state.emotes_open ~= v then
        gs_state.emotes_open = v
        fire(self, "EmotesMenuOpenChanged", v)
    end
end
LM.GetEmotesMenuOpen = function() return gs_state.emotes_open end
methods["GuiService.SetInspectMenuEnabled"] = function(self, on)
    local v = on == true
    if gs_state.inspect_enabled ~= v then
        gs_state.inspect_enabled = v
        fire(self, "InspectMenuEnabledChangedSignal", v)
    end
end
LM.GetInspectMenuEnabled = function() return gs_state.inspect_enabled end
-- The inspect menu (drawn by game_menu.rs). Studio opens it whatever
-- SetInspectMenuEnabled says (that only hides the player list's button):
-- MenuOpened and MenuIsOpen at the call, MenuClosed when it closes. It
-- lists the avatar's worn items with their prices (read-only lookups).
local inspect_seq = 0
local function close_inspect()
    if not gs_state.inspect_open then return end
    gs_state.inspect_open = false
    sync_core_menu()
    inspect_seq += 1
    G.inspect_set(nil)
    fire(svc("GuiService"), "MenuClosed")
end
local function open_inspect(title_fn, desc_fn)
    local was = gs_state.inspect_open
    gs_state.inspect_open = true
    sync_core_menu()
    inspect_seq += 1
    local seq = inspect_seq
    G.inspect_set({ title = "", robux = 0, items = {}, loading = true })
    if not was then fire(svc("GuiService"), "MenuOpened") end
    task.spawn(function()
        local title = select(2, pcall(title_fn)) or ""
        if seq ~= inspect_seq then return end
        G.inspect_set({ title = tostring(title) .. "'s Avatar", robux = 0, items = {}, loading = true })
        local ok, desc = pcall(desc_fn)
        local ids = {}
        if ok and type(desc) == "table" then
            for _, id in desc do table.insert(ids, id) end
        elseif ok and typeof(desc) == "Instance" then
            local function add(id) id = tonumber(id) if id and id > 0 and not table.find(ids, id) then table.insert(ids, id) end end
            for _, a in desc:GetAccessories(true) do add(a.AssetId) end
            for _, p in { "Shirt", "Pants", "GraphicTShirt", "Face", "Head", "Torso", "LeftArm", "RightArm", "LeftLeg", "RightLeg",
                "IdleAnimation", "WalkAnimation", "RunAnimation", "JumpAnimation", "FallAnimation", "ClimbAnimation", "SwimAnimation" } do
                add(desc[p])
            end
        end
        local items, total = {}, 0
        local mps = svc("MarketplaceService")
        for _, id in ids do
            if seq ~= inspect_seq then return end
            local okp, info = pcall(function() return mps:GetProductInfoAsync(id) end)
            if okp and type(info) == "table" then
                local price = info.IsForSale and tonumber(info.PriceInRobux) or nil
                if price then total += price end
                table.insert(items, { name = tostring(info.Name), price = price })
            end
        end
        if seq ~= inspect_seq then return end
        G.inspect_set({ title = tostring(title) .. "'s Avatar", robux = total, items = items, loading = false })
    end)
end
local function open_inspect_for_user(id)
    local players = svc("Players")
    local local_player = players:GetPlayerByUserId(id)
    if id <= 0 and local_player then
        open_inspect(function() return local_player.DisplayName end, function()
            local ch = local_player.Character
            local hum = ch and ch:FindFirstChildOfClass("Humanoid")
            if hum then return hum:GetAppliedDescription() end
            return {}
        end)
        return
    end
    open_inspect(function()
        local p = players:GetPlayerByUserId(id)
        if p then return p.DisplayName end
        return players:GetNameFromUserIdAsync(id)
    end, function()
        -- The worn assets, as the avatar API lists them.
        local job = G.web_get("https://avatar.roblox.com/v2/avatar/users/" .. math.floor(id) .. "/avatar")
        local status, text
        repeat
            task.wait()
            status, text = G.textgen_poll(job)
        until status ~= nil
        if status ~= 200 then error(text) end
        local data = svc("HttpService"):JSONDecode(text)
        local ids = {}
        for _, a in data.assets or {} do table.insert(ids, a.id) end
        return ids
    end)
end
methods["GuiService.InspectPlayerFromUserIdWithCtx"] = function(_, id, ctx)
    id = tonumber(id)
    local local_player = id ~= nil and svc("Players"):GetPlayerByUserId(id) or nil
    if id == nil or (id <= 0 and not local_player) then error("GuiService:InspectPlayerFromUserIdWithCtx - Got invalid userId.", 0) end
    local gs = svc("GuiService")
    local ctx_str = ctx ~= nil and tostring(ctx) or ""
    if id > 0 and gs and G.has_handler(gs, "InspectPlayerFromUserIdWithCtxRequest") then
        fire(gs, "InspectPlayerFromUserIdWithCtxRequest", math.floor(id), ctx_str)
    elseif id > 0 and gs and G.has_handler(gs, "InspectPlayerFromUserIdRequest") then
        fire(gs, "InspectPlayerFromUserIdRequest", math.floor(id))
    else
        open_inspect_for_user(id)
    end
end
methods["GuiService.InspectPlayerFromUserId"] = function(_, id)
    id = tonumber(id)
    local local_player = id ~= nil and svc("Players"):GetPlayerByUserId(id) or nil
    if id == nil or (id <= 0 and not local_player) then error("GuiService:InspectPlayerFromUserId - Got invalid userId.", 0) end
    local gs = svc("GuiService")
    if id > 0 and gs and G.has_handler(gs, "InspectPlayerFromUserIdWithCtxRequest") then
        fire(gs, "InspectPlayerFromUserIdWithCtxRequest", math.floor(id), "developer")
    elseif id > 0 and gs and G.has_handler(gs, "InspectPlayerFromUserIdRequest") then
        fire(gs, "InspectPlayerFromUserIdRequest", math.floor(id))
    else
        open_inspect_for_user(id)
    end
end
methods["GuiService.InspectPlayerFromHumanoidDescription"] = function(_, desc, name)
    if not isa(desc, "HumanoidDescription") then error("Unable to cast value to Object", 0) end
    local gs = svc("GuiService")
    if gs and G.has_handler(gs, "InspectPlayerFromHumanoidDescriptionRequest") then
        fire(gs, "InspectPlayerFromHumanoidDescriptionRequest", desc, tostring(name))
    else
        open_inspect(function() return tostring(name) end, function() return desc end)
    end
end
methods["GuiService.CloseInspectMenu"] = function()
    local gs = svc("GuiService")
    if gs and G.has_handler(gs, "CloseInspectMenuRequest") then
        fire(gs, "CloseInspectMenuRequest")
    end
    close_inspect()
end
get["GuiService.MenuIsOpen"] = function() return next(gs_state.open_menus) ~= nil or gs_state.inspect_open or G.menu_open() end
local function step_inspect()
    if G.inspect_closed() then close_inspect() end
end

-- GetInsetArea: the screen less what the given insets keep clear, in GUI
-- coordinates (Studio's Play: the 58 px top bar is above y = 0).
methods["GuiService.GetInsetArea"] = function(_, insets)
    if not is_enum(insets, "ScreenInsets") then
        error("Unable to cast " .. typeof(insets) .. " to token", 0)
    end
    local w, h = G.view()
    local inset = (G.is_client() and not G.is_edit()) and 58 or 0
    if insets == Enum.ScreenInsets.CoreUISafeInsets then
        return Rect.new(0, 0, w, h - inset)
    end
    -- TopbarSafeInsets: the bar's free area (TopbarInset), above y = 0.
    if insets == Enum.ScreenInsets.TopbarSafeInsets and inset > 0 then
        local bar = G.topbar_inset()
        return Rect.new(bar.Min.X, bar.Min.Y - inset, bar.Max.X, bar.Max.Y - inset)
    end
    -- None: the whole screen, under a simulated device's notch too
    -- (measured, iPhone 14 portrait: (0, -105, 389, 738)).
    if insets == Enum.ScreenInsets.None and inset > 0 then
        local _, _, sw, sh, l, t = G.device()
        return Rect.new(-l, -t - inset, sw - l, sh - t - inset)
    end
    return Rect.new(0, -inset, w, h - inset)
end

local function selectable(o)
    return isa(o, "GuiObject") and o.Selectable and shown(o) and o.AbsoluteSize.X > 0 and o.AbsoluteSize.Y > 0
end
-- The first selectable object under `parent`, top-most then left-most.
local function first_selectable(parent)
    local best, by, bx
    for _, d in parent:GetDescendants() do
        if selectable(d) then
            local p = d.AbsolutePosition
            if not best or p.Y < by or (p.Y == by and p.X < bx) then
                best, by, bx = d, p.Y, p.X
            end
        end
    end
    return best
end
methods["GuiService.Select"] = function(self, parent)
    if typeof(parent) ~= "Instance" or not parent:FindFirstAncestorWhichIsA("BasePlayerGui") then
        error("Calling GuiService:Select() on an instance that is not a descendant of a BasePlayerGui", 0)
    end
    local pick = first_selectable(parent)
    if pick then self.SelectedObject = pick end
end

-- SelectedObject: SelectionLost on the old one, SelectionGained on the new,
-- the property's Changed, then SelectionChanged(amISelected, previous, new)
-- up through every GuiBase2d holding either (Studio's order). A selection
-- that can't be selected warns and moves to a selectable descendant.
local selected = nil
set["GuiService.SelectedObject"] = function(gs, _, v)
    if v ~= nil and not isa(v, "GuiObject") then
        error("Unable to assign property SelectedObject. Object expected, got " .. typeof(v), 0)
    end
    local old = gs.SelectedObject
    if old == v then return true end
    local invalid = v ~= nil and not v.Selectable
    if invalid then log("warn", "Setting GuiService.SelectedObject to invalid GuiObject") end
    if old and old.Parent then fire(old, "SelectionLost") end
    if v then fire(v, "SelectionGained") end
    __rs_set_raw(gs, "SelectedObject", v)
    selected = v
    local done = {}
    local function up(from)
        local cur = from
        while cur and cur ~= game do
            if cur:IsA("GuiBase2d") and not done[cur] then
                done[cur] = true
                fire(cur, "SelectionChanged", cur == v, old, v)
            end
            cur = cur.Parent
        end
    end
    if v then up(v) end
    if old then up(old) end
    if invalid then
        local pick = first_selectable(v)
        if pick then gs.SelectedObject = pick else gs.SelectedObject = nil end
    end
    return true
end

------------------------------------------------------------ UserInputService
get["UserInputService.OnScreenKeyboardPosition"] = function() return Vector2.zero end
get["UserInputService.OnScreenKeyboardSize"] = function() return Vector2.zero end
get["UserInputService.UserHeadCFrame"] = function() return CFrame.new() end
methods["UserInputService.GetUserCFrame"] = function(_, t)
    if typeof(t) ~= "EnumItem" then error("Unable to cast " .. typeof(t) .. " to token", 0) end
    return CFrame.new()
end
methods["UserInputService.RecenterUserHeadCFrame"] = function() end
-- No accelerometer or gyroscope (Studio's warnings, an empty InputObject).
local function check_device_client(name)
    local ok, rs = pcall(function() return game:GetService("RunService") end)
    if ok and rs and rs:IsServer() and not rs:IsClient() then
        error(name .. " data can only be used from local scripts", 0)
    end
end
methods["UserInputService.GetDeviceAcceleration"] = function()
    check_device_client("GetDeviceAcceleration")
    log("warn", "Trying to get acceleration data on a device without a accelerometer.")
    return input_object({ UserInputType = Enum.UserInputType.Accelerometer, UserInputState = Enum.UserInputState.Change })
end
LM.GetDeviceGravity = function()
    check_device_client("GetDeviceGravity")
    log("warn", "Trying to get gravity data on a device without a accelerometer.")
    return input_object({ UserInputType = Enum.UserInputType.Accelerometer, UserInputState = Enum.UserInputState.Change })
end
LM.GetDeviceRotation = function()
    check_device_client("GetDeviceRotation")
    log("warn", "Trying to get rotation data on a device without a gyroscope.")
    return input_object({ UserInputType = Enum.UserInputType.Gyro, UserInputState = Enum.UserInputState.Change }), CFrame.new()
end
methods["UserInputService.GetMouseButtonsPressed"] = function()
    local b1, b2, b3 = G.buttons()
    local _, _, mx, my = G.view()
    local out = {}
    for i, down in { b1, b2, b3 } do
        if down then
            table.insert(out, input_object({ UserInputType = Enum.UserInputType["MouseButton" .. i],
                UserInputState = Enum.UserInputState.Begin, Position = Vector3.new(mx, my - 58, 0) }))
        end
    end
    return out
end
-- Every pad slot is a navigation gamepad until a script says otherwise
-- (Studio 0.750: GetNavigationGamepads lists Gamepad1…Gamepad8, connected
-- or not).
local nav_pads = {}
for i = 1, 8 do nav_pads[Enum.UserInputType["Gamepad" .. i]] = true end
methods["UserInputService.SetNavigationGamepad"] = function(_, pad, on)
    if typeof(pad) ~= "EnumItem" then error("Unable to cast " .. typeof(pad) .. " to token", 0) end
    nav_pads[pad] = on == true or nil
end
LM.IsNavigationGamepad = function(_, pad) return nav_pads[pad] == true end
LM.GetNavigationGamepads = function()
    local out = {}
    for p in nav_pads do table.insert(out, p) end
    table.sort(out, function(a, b) return a.Value < b.Value end)
    return out
end

-- VirtualInput: Studio's scriptable input source (typeof "Object"). Its
-- sends go through the same path as the player's input.
local function send(state, uit, key, x, y, z, dx, dy)
    G.require_serial_input()
    if __rs_input_event then
        task.spawn(__rs_input_event, state, uit, key, x or 0, y or 0, z or 0, dx or 0, dy or 0, false)
    end
end
local vi_methods = {}
function vi_methods:SendKey(down, key)
    if typeof(key) ~= "EnumItem" then error("Unable to cast " .. typeof(key) .. " to token", 0) end
    send(down and "Begin" or "End", "Keyboard", key.Name)
end
function vi_methods:SendMouseButton(pos, button, down)
    if typeof(pos) ~= "Vector2" then error("Unable to cast " .. typeof(pos) .. " to Vector2", 0) end
    if typeof(button) ~= "EnumItem" then error("Unable to cast " .. typeof(button) .. " to token", 0) end
    send(down and "Begin" or "End", button.Name, "Unknown", pos.X, pos.Y)
end
function vi_methods:SendMouseDelta(d)
    if svc("UserInputService").MouseBehavior == Enum.MouseBehavior.Default then
        error("VirtualInput::SendMouseDelta: cursor is not locked.", 0)
    end
    send("Change", "MouseMovement", "Unknown", 0, 0, 0, d.X, d.Y)
end
function vi_methods:SendMousePosition(pos)
    if typeof(pos) ~= "Vector2" then error("Unable to cast " .. typeof(pos) .. " to Vector2", 0) end
    send("Change", "MouseMovement", "Unknown", pos.X, pos.Y)
end
function vi_methods:SendPointerAction(pos, action)
    G.require_serial_input()
    action = type(action) == "table" and action or {}
    fire(svc("UserInputService"), "PointerAction", tonumber(action.Wheel) or 0,
        typeof(action.Pan) == "Vector2" and action.Pan or Vector2.zero, tonumber(action.Pinch) or 0, false)
end
local focused -- the TextBox with the keyboard (forward)
function vi_methods:SendTextInput(text)
    G.require_serial_input()
    if focused and focused.Parent then
        focused.Text = focused.Text .. tostring(text)
    end
end
function vi_methods:IsA(c) return c == "VirtualInput" or c == "Object" end
for _, n in { "SendKey", "SendMouseButton", "SendMouseDelta", "SendMousePosition", "SendPointerAction", "SendTextInput" } do
    methods["VirtualInput." .. n] = vi_methods[n]
end
methods["UserInputService.CreateVirtualInput"] = function()
    return G.make_object("VirtualInput", vi_methods)
end

--------------------------------------------------------- ContextActionService
methods["ContextActionService.BindActionToInputTypes"] = function(self, name, fn, touch, ...)
    return self:BindAction(name, fn, touch, ...)
end
methods["ContextActionService.BindCoreAction"] = function(self, name, fn, touch, ...)
    return LM.BindCoreAction(self, name, fn, touch, ...)
end
methods["ContextActionService.BindCoreActionAtPriority"] = function(self, name, fn, touch, priority, ...)
    return LM.BindCoreActionAtPriority(self, name, fn, touch, priority, ...)
end
methods["ContextActionService.UnbindCoreAction"] = function(self, name)
    return LM.UnbindCoreAction(self, name)
end
methods["ContextActionService.GetBoundCoreActionInfo"] = function(self, name)
    return LM.GetBoundCoreActionInfo(self, name)
end
methods["ContextActionService.GetAllBoundCoreActionInfo"] = function(self)
    return LM.GetAllBoundCoreActionInfo(self)
end
methods["ContextActionService.FireActionButtonFoundSignal"] = function(self, name, button)
    return LM.FireActionButtonFoundSignal(self, name, button)
end
local equipped_tool = nil
methods["ContextActionService.GetCurrentLocalToolIcon"] = function()
    if equipped_tool and equipped_tool.Parent then return equipped_tool.TextureId end
    return ""
end
local function step_tools()
    local p = local_player()
    local char = p and p.Character
    local tool = char and char:FindFirstChildOfClass("Tool")
    if tool ~= equipped_tool then
        local cas = svc("ContextActionService")
        if equipped_tool then fire(cas, "LocalToolUnequipped", equipped_tool) end
        equipped_tool = tool
        if tool then fire(cas, "LocalToolEquipped", tool) end
    end
end

------------------------------------------------------------ GuiObject state
local function compute_gui_state(o)
    if not o.Interactable then return Enum.GuiState.NonInteractable end
    local hovered, pressed = G.hover_state(o)
    if pressed then return Enum.GuiState.Press end
    if hovered then return Enum.GuiState.Hover end
    return Enum.GuiState.Idle
end
local last_gui_state = setmetatable({}, { __mode = "k" })
local function check_gui_state(o)
    if not o or not pcall(function() return o.Parent end) then return end
    local now = compute_gui_state(o)
    if last_gui_state[o] ~= now then
        last_gui_state[o] = now
        changed(o, "GuiState")
    end
end
M.check_gui_state = check_gui_state
get["GuiObject.GuiState"] = function(o)
    local now = compute_gui_state(o)
    last_gui_state[o] = now
    return now
end
set["GuiObject.Interactable"] = function(o, _, v)
    if type(v) ~= "boolean" then
        error("Unable to assign property Interactable. bool expected, got " .. typeof(v), 0)
    end
    __rs_set_raw(o, "Interactable", v)
    check_gui_state(o)
    return true
end
local sinks = setmetatable({}, { __mode = "k" })
get["GuiObject.InputSink"] = function(o) return sinks[o] or Enum.InputSink.None end
set["GuiObject.InputSink"] = function(o, _, v)
    if typeof(v) == "number" or typeof(v) == "string" then
        for _, e in Enum.InputSink:GetEnumItems() do
            if e.Value == v or e.Name == v then v = e end
        end
    end
    if not is_enum(v, "InputSink") then
        error("Unable to assign property InputSink. EnumItem expected, got " .. typeof(v), 0)
    end
    if (sinks[o] or Enum.InputSink.None) ~= v then
        sinks[o] = v
        changed(o, "InputSink")
    end
    return true
end

------------------------------------------------- GetGuiObjectsAtPosition
-- Every GuiObject drawn at (x, y) in GUI coordinates (AbsolutePosition's),
-- top-most first: ScreenGuis by DisplayOrder, ZIndexBehavior's order inside
-- each, clipped by ClipsDescendants and ScrollingFrames. The walk is Rust
-- (gui_input.rs objects_at): a big PlayerGui made it a long frame in Luau.
local function objects_at(guis, x, y)
    return G.objects_at(guis, x, y)
end
local function screen_guis(pg)
    local list, idx = {}, {}
    for i, c in pg:GetChildren() do
        if c:IsA("ScreenGui") and c.Enabled then
            table.insert(list, c)
            idx[c] = i
        end
    end
    table.sort(list, function(a, b)
        if a.DisplayOrder ~= b.DisplayOrder then return a.DisplayOrder > b.DisplayOrder end
        return idx[a] > idx[b]
    end)
    return list
end
local function check_xy(x, y)
    if tonumber(x) == nil then error("Unable to cast " .. typeof(x) .. " to int", 0) end
    if tonumber(y) == nil then error("Unable to cast " .. typeof(y) .. " to int", 0) end
    return math.floor(tonumber(x)), math.floor(tonumber(y))
end
methods["BasePlayerGui.GetGuiObjectsAtPosition"] = function(self, x, y)
    x, y = check_xy(x, y)
    return objects_at(screen_guis(self), x, y)
end
-- A ScreenGui's own answer: Studio gives an empty list for the PlayerGui's
-- ScreenGuis (measured); other LayerCollectors answer for themselves.
methods["LayerCollector.GetGuiObjectsAtPosition"] = function(self, x, y)
    x, y = check_xy(x, y)
    if self:IsA("ScreenGui") and self:FindFirstAncestorWhichIsA("BasePlayerGui") then return {} end
    if not self.Enabled then return {} end
    return objects_at({ self }, x, y)
end
methods["LayerCollector.GetLayoutNodeTree"] = function(self)
    local function node(o)
        local t = { Instance = o, Children = {} }
        for _, c in o:GetChildren() do
            if c:IsA("GuiObject") then table.insert(t.Children, node(c)) end
        end
        return t
    end
    return node(self)
end

----------------------------------------------------------------- PlayerGui
local topbar = {}
-- A simulated device's orientation (measured: Portrait, or LandscapeRight
-- in landscape); LandscapeLeft with none.
get["PlayerGui.CurrentScreenOrientation"] = function()
    local portrait, simulated = G.device()
    if portrait then return Enum.ScreenOrientation.Portrait end
    return simulated and Enum.ScreenOrientation.LandscapeRight or Enum.ScreenOrientation.LandscapeLeft
end
methods["PlayerGui.GetTopbarTransparency"] = function(self) return topbar[self] or 0.5 end
methods["PlayerGui.SetTopbarTransparency"] = function(self, v)
    v = tonumber(v)
    if v == nil then error("Unable to cast value to float", 0) end
    v = f32(v)
    if topbar[self] ~= v then
        topbar[self] = v
        fire(self, "TopbarTransparencyChangedSignal", v)
    end
end
get["CoreGui.Version"] = function() return 0 end

--------------------------------------------------------------- Text objects
local function content(o)
    if o.RichText then return G.content_text(o.Text) end
    return o.Text
end
for _, c in { "TextLabel", "TextButton", "TextBox" } do
    get[c .. ".ContentText"] = content
    get[c .. ".OpenTypeFeaturesError"] = function() return "" end
end
get["TextLabel.LocalizedText"] = function(o) return o.Text end
get["TextButton.LocalizedText"] = function(o) return o.Text end
get["ImageLabel.IsLoaded"] = function(o) return G.image_loaded(o.Image) end
get["ImageButton.IsLoaded"] = function(o) return G.image_loaded(o.Image) end

------------------------------------------------------------------ TextBox
-- CaptureFocus: ClearTextOnFocus empties it (only when TextEditable), the
-- cursor goes to the end (or clicked glyph), Focused then UserInputService.TextBoxFocused.
-- ReleaseFocus: cursor and selection to -1, FocusLost(submitted, input) then
-- TextBoxFocusReleased.
local cursor, selstart = setmetatable({}, { __mode = "k" }), setmetatable({}, { __mode = "k" })
local last_text = nil
local function set_cursor(box, v)
    if (cursor[box] or 1) == v then return end
    cursor[box] = v
    G.sync_tb_sel(box, v, nil)
    changed(box, "CursorPosition")
end
local function set_sel(box, v)
    if (selstart[box] or -1) == v then return end
    selstart[box] = v
    G.sync_tb_sel(box, nil, v)
    changed(box, "SelectionStart")
end
get["TextBox.CursorPosition"] = function(box)
    local v = cursor[box]
    if v == nil then return 1 end
    return v
end
get["TextBox.SelectionStart"] = function(box)
    local v = selstart[box]
    if v == nil then return -1 end
    return v
end
local function int_arg(prop, v)
    v = tonumber(v)
    if v == nil then error("Unable to assign property " .. prop .. ". int expected", 0) end
    return math.floor(v)
end
set["TextBox.CursorPosition"] = function(box, _, v)
    v = int_arg("CursorPosition", v)
    local n = #box.Text
    if focused == box then v = math.clamp(v, 1, n + 1) else v = math.clamp(v, -1, n + 1) end
    set_cursor(box, v)
    return true
end
set["TextBox.SelectionStart"] = function(box, _, v)
    v = int_arg("SelectionStart", v)
    local n = #box.Text
    set_sel(box, math.clamp(v, -1, n + 1))
    return true
end
-- A TextBox in a plugin's dock widget: UserInputService doesn't hear of it
-- (Studio 0.747: checks/plugins/widgets/captures/studio-widgets.txt).
-- (Play's plugin copies too: their widgets are plugin GUIs as well)
local function in_widget(box)
    return box:FindFirstAncestorWhichIsA("PluginGui") ~= nil
end
local function gain(box, click_pos)
    local cleared = false
    if box.ClearTextOnFocus and box.TextEditable and box.Text ~= "" then
        box.Text = ""
        cleared = true
    end
    focused = box
    last_text = box.Text
    local n = #last_text
    local target = (not cleared and click_pos ~= nil) and math.clamp(click_pos, 1, n + 1) or (n + 1)
    local old_c = cursor[box]
    if old_c == nil then old_c = 1 end
    local old_s = selstart[box]
    if old_s == nil then old_s = -1 end
    cursor[box] = target
    selstart[box] = -1
    G.sync_tb_sel(box, target, -1)
    if old_c ~= target then changed(box, "CursorPosition") end
    if old_s ~= -1 then changed(box, "SelectionStart") end
    check_gui_state(box)
    fire(box, "Focused")
    if not in_widget(box) then fire(svc("UserInputService"), "TextBoxFocused", box) end
end
local function lose(box, enter, input)
    if focused ~= box then return end
    focused = nil
    local old_c = cursor[box]
    if old_c == nil then old_c = 1 end
    local old_s = selstart[box]
    if old_s == nil then old_s = -1 end
    cursor[box] = -1
    selstart[box] = -1
    G.sync_tb_sel(box, -1, -1)
    if old_c ~= -1 then changed(box, "CursorPosition") end
    if old_s ~= -1 then changed(box, "SelectionStart") end
    check_gui_state(box)
    fire(box, "FocusLost", enter == true, input)
    if not in_widget(box) then fire(svc("UserInputService"), "TextBoxFocusReleased", box) end
end
methods["TextBox.CaptureFocus"] = function(box)
    if focused == box or not G.is_client() then return end
    if not box:IsDescendantOf(game) or not box:FindFirstAncestorWhichIsA("LayerCollector") then return end
    if focused then
        G.set_focus(nil)
        lose(focused, false, nil)
    end
    G.set_focus(box)
    gain(box, nil)
end
methods["TextBox.ReleaseFocus"] = function(box, submitted)
    if focused ~= box then return end
    G.set_focus(nil)
    lose(box, submitted, nil)
end
methods["TextBox.IsFocused"] = function(box) return focused == box end
-- (moved here from runtime_ext.rs, which answered nil)
methods["UserInputService.GetFocusedTextBox"] = function() return focused end
local function step_focus()
    for _, e in G.focus_events() do
        if e.gained then
            if focused and focused ~= e.box then lose(focused, false, nil) end
            if focused ~= e.box then
                local click_pos = G.take_focus_click(e.box)
                gain(e.box, click_pos)
            end
        else
            local io
            if e.button == 0 then
                io = input_object({ UserInputType = Enum.UserInputType.Keyboard, UserInputState = Enum.UserInputState.Begin,
                    KeyCode = e.enter and Enum.KeyCode.Return or Enum.KeyCode.Escape })
                if e.enter and svc("UserInputService").TouchEnabled then
                    fire(e.box, "ReturnPressedFromOnScreenKeyboard")
                end
            elseif e.button then
                io = input_object({ UserInputType = Enum.UserInputType["MouseButton" .. e.button],
                    UserInputState = Enum.UserInputState.Begin, Position = Vector3.new(e.x, e.y, 0) })
            end
            lose(e.box, e.enter, io)
        end
    end
    if focused then
        if not focused:IsDescendantOf(game) then
            local box = focused
            G.set_focus(nil)
            lose(box, false, nil)
        elseif focused.Text ~= last_text then
            -- Script mutated Text while focused: clamp cursor/selection to new length
            -- without jumping CursorPosition to end (matches Studio 12a/12b).
            last_text = focused.Text
            local max_pos = #last_text + 1
            local c = cursor[focused] or 1
            if c > max_pos then set_cursor(focused, max_pos) end
            local s = selstart[focused] or -1
            if s > max_pos then set_sel(focused, max_pos) end
        end
    end
end

-- Applies a single UI-side TextBox edit/navigation commit in Studio's exact order:
-- all fields updated first, then CursorPosition -> SelectionStart -> Text signals.
function M.apply_textbox_edit(box, new_text, new_cur, new_sel)
    local old_c = cursor[box]
    if old_c == nil then old_c = 1 end
    local old_s = selstart[box]
    if old_s == nil then old_s = -1 end
    local text_changed = false
    if new_text ~= nil and box.Text ~= new_text then
        G.set_text_silent(box, new_text)
        if focused == box then last_text = new_text end
        text_changed = true
    end
    local cur_changed = false
    if new_cur ~= nil and old_c ~= new_cur then
        cursor[box] = new_cur
        cur_changed = true
    end
    local sel_changed = false
    if new_sel ~= nil and old_s ~= new_sel then
        selstart[box] = new_sel
        sel_changed = true
    end
    if cur_changed then changed(box, "CursorPosition") end
    if sel_changed then changed(box, "SelectionStart") end
    if text_changed then changed(box, "Text") end
end

------------------------------------------------------------- ScrollingFrame
-- The wheel scrolls in whole steps here: no fling to slow down.
methods["ScrollingFrame.GetScrollVelocity"] = function() return Vector2.zero end
methods["ScrollingFrame.ResetScrollVelocity"] = function() end

-------------------------------------------------------------- UIGridLayout
local function grid_cells(g)
    local parent = g.Parent
    if not isa(parent, "GuiBase2d") then return Vector2.zero, Vector2.new(g.CellSize.X.Offset, g.CellSize.Y.Offset) end
    local s = parent.AbsoluteSize
    local cs, cp = g.CellSize, g.CellPadding
    local cw, ch = cs.X.Scale * s.X + cs.X.Offset, cs.Y.Scale * s.Y + cs.Y.Offset
    local px, py = cp.X.Scale * s.X + cp.X.Offset, cp.Y.Scale * s.Y + cp.Y.Offset
    local n = 0
    for _, c in parent:GetChildren() do
        if c:IsA("GuiObject") and c.Visible then n += 1 end
    end
    if n == 0 then return Vector2.zero, Vector2.new(cw, ch) end
    local vertical = g.FillDirection == Enum.FillDirection.Vertical
    local fit = vertical and math.floor((s.Y + py) / math.max(ch + py, 1e-3)) or math.floor((s.X + px) / math.max(cw + px, 1e-3))
    local per = math.max(fit, 1)
    if g.FillDirectionMaxCells > 0 then per = math.min(per, g.FillDirectionMaxCells) end
    local lines = math.ceil(n / per)
    local along = math.min(per, n)
    if vertical then return Vector2.new(lines, along), Vector2.new(cw, ch) end
    return Vector2.new(along, lines), Vector2.new(cw, ch)
end
get["UIGridLayout.AbsoluteCellCount"] = function(g)
    local x, _, _, _, cx, cy = G.layout(g)
    if x ~= nil and cx >= 0 then return Vector2.new(cx, cy) end
    return (grid_cells(g))
end
get["UIGridLayout.AbsoluteCellSize"] = function(g)
    local x, _, _, _, _, _, _, _, wx, wy = G.layout(g)
    if x ~= nil and wx >= 0 then return Vector2.new(wx, wy) end
    return select(2, grid_cells(g))
end
local sort_fns = setmetatable({}, { __mode = "k" })
local sort_conns = setmetatable({}, { __mode = "k" })
local function sync_custom_sort(lay)
    local fn = sort_fns[lay]
    if not fn then
        G.set_custom_sort(lay, nil)
        return
    end
    local parent = lay.Parent
    if not parent then
        G.set_custom_sort(lay, nil)
        return
    end
    local list = {}
    for _, c in parent:GetChildren() do
        if c:IsA("GuiObject") then table.insert(list, c) end
    end
    if #list > 1 then
        pcall(function()
            table.sort(list, function(a, b)
                return fn(a, b) == true
            end)
        end)
    end
    G.set_custom_sort(lay, list)
end
local function watch_custom_sort(lay)
    local prev = sort_conns[lay]
    if prev then
        for _, c in prev do pcall(function() c:Disconnect() end) end
        sort_conns[lay] = nil
    end
    if not sort_fns[lay] then return end
    local conns = {}
    table.insert(conns, lay:GetPropertyChangedSignal("Parent"):Connect(function()
        watch_custom_sort(lay)
        sync_custom_sort(lay)
    end))
    local parent = lay.Parent
    if parent then
        table.insert(conns, parent.ChildAdded:Connect(function(ch)
            sync_custom_sort(lay)
            if ch:IsA("GuiObject") then
                pcall(function()
                    table.insert(conns, ch:GetPropertyChangedSignal("Name"):Connect(function() sync_custom_sort(lay) end))
                    table.insert(conns, ch:GetPropertyChangedSignal("LayoutOrder"):Connect(function() sync_custom_sort(lay) end))
                end)
            end
        end))
        table.insert(conns, parent.ChildRemoved:Connect(function() sync_custom_sort(lay) end))
    end
    sort_conns[lay] = conns
end
methods["UIGridStyleLayout.ApplyLayout"] = function(self)
    if sort_fns[self] then sync_custom_sort(self) end
end
methods["UIGridStyleLayout.SetCustomSortFunction"] = function(self, fn)
    if fn ~= nil and type(fn) ~= "function" then error("Unable to cast value to function", 0) end
    sort_fns[self] = fn
    watch_custom_sort(self)
    sync_custom_sort(self)
end

-------------------------------------------------------------- UIPageLayout
-- Pages are the parent's visible GuiObjects in SortOrder. Jumps set
-- CurrentPage at once; when Animated the view tweens over TweenTime and
-- Stopped(page) fires at its end (not when not animated). JumpToIndex is
-- 0-based and wraps (Studio: 10 of 3 pages is the second).
local pl_state = setmetatable({}, { __mode = "k" })
local function pages_of(pl)
    local parent = pl.Parent
    local list = {}
    if not parent then return list end
    for _, c in parent:GetChildren() do
        if c:IsA("GuiObject") and c.Visible then table.insert(list, c) end
    end
    local idx = {}
    for i, c in list do idx[c] = i end
    if pl.SortOrder == Enum.SortOrder.Name then
        table.sort(list, function(a, b) return a.Name < b.Name end)
    elseif pl.SortOrder == Enum.SortOrder.Custom and sort_fns[pl] then
        local fn = sort_fns[pl]
        pcall(function()
            table.sort(list, function(a, b) return fn(a, b) == true end)
        end)
    elseif pl.SortOrder == Enum.SortOrder.LayoutOrder then
        table.sort(list, function(a, b)
            if a.LayoutOrder ~= b.LayoutOrder then return a.LayoutOrder < b.LayoutOrder end
            return idx[a] < idx[b]
        end)
    end
    return list
end
local function current_page(pl)
    local st = pl_state[pl]
    local pages = pages_of(pl)
    if st and st.page and table.find(pages, st.page) then return st.page, pages end
    return pages[1], pages
end
get["UIPageLayout.CurrentPage"] = function(pl) return (current_page(pl)) end
local tweening = {}
local function go(pl, page, dir)
    local cur, pages = current_page(pl)
    if page == nil or page == cur then return end
    dir = dir or 0
    local st = pl_state[pl] or {}
    pl_state[pl] = st
    st.page = page
    changed(pl, "CurrentPage")
    if pl.Animated and pl.TweenTime > 0 then
        local intermediates = {}
        local fi, ti = table.find(pages, cur), table.find(pages, page)
        if fi and ti and math.abs(ti - fi) > 1 then
            local step = ti > fi and 1 or -1
            for k = fi + step, ti - step, step do
                table.insert(intermediates, pages[k])
            end
        end
        tweening[pl] = {
            from = cur,
            to = page,
            t = 0,
            dir = dir,
            entered = false,
            intermediates = intermediates,
            mid_entered = {},
            mid_left = {},
        }
        G.set_page(pl, cur, page, 0, dir)
    else
        tweening[pl] = nil
        G.set_page(pl, page, page, 1, dir)
        -- Studio fires PageLeave(cur) and PageEnter(page) in layout order of
        -- the pages when Animated is false, and does not fire Stopped.
        for _, p in pages do
            if p == cur then
                fire(pl, "PageLeave", cur)
            elseif p == page then
                fire(pl, "PageEnter", page)
            end
        end
    end
end
local function step_pages(dt)
    for _, ev in G.page_scrolls() do
        local pl = ev.layout
        local ok_input = pl and pl.Parent and ((ev.touch and pl.TouchInputEnabled) or (not ev.touch and pl.ScrollWheelInputEnabled))
        if ok_input then
            if ev.dir > 0 then
                methods["UIPageLayout.Next"](pl)
            elseif ev.dir < 0 then
                methods["UIPageLayout.Previous"](pl)
            end
        end
    end
    for pl, tw in tweening do
        tw.t += dt
        local dur = math.max(pl.TweenTime, 1e-3)
        local a = math.min(tw.t / dur, 1)
        local mids = tw.intermediates or {}
        local n_mids = #mids
        if n_mids > 0 then
            local total = n_mids + 1
            for k = 1, n_mids do
                local enter_at = (k - 0.5) / total
                local leave_at = (k + 0.5) / total
                if a >= enter_at and not tw.mid_entered[k] then
                    tw.mid_entered[k] = true
                    fire(pl, "PageEnter", mids[k])
                end
                if a >= leave_at and not tw.mid_left[k] then
                    tw.mid_left[k] = true
                    fire(pl, "PageLeave", mids[k])
                end
            end
            if not tw.entered and a >= (n_mids / total) then
                tw.entered = true
                fire(pl, "PageEnter", tw.to)
            end
        elseif not tw.entered and a > 0 then
            tw.entered = true
            fire(pl, "PageEnter", tw.to)
        end
        local ok, alpha = pcall(function() return svc("TweenService"):GetValue(a, pl.EasingStyle, pl.EasingDirection) end)
        G.set_page(pl, tw.from, tw.to, ok and alpha or a, tw.dir)
        if a >= 1 then
            for k = 1, n_mids do
                if not tw.mid_entered[k] then
                    tw.mid_entered[k] = true
                    fire(pl, "PageEnter", mids[k])
                end
                if not tw.mid_left[k] then
                    tw.mid_left[k] = true
                    fire(pl, "PageLeave", mids[k])
                end
            end
            if not tw.entered then
                tw.entered = true
                fire(pl, "PageEnter", tw.to)
            end
            tweening[pl] = nil
            fire(pl, "Stopped", tw.to)
            fire(pl, "PageLeave", tw.from)
        end
    end
end
methods["UIPageLayout.JumpTo"] = function(pl, page)
    if not isa(page, "GuiObject") then
        error((typeof(page) == "Instance" and page.ClassName or typeof(page)) .. " passed to PageLayout JumpTo is not a GuiObject", 0)
    end
    local _, pages = current_page(pl)
    if table.find(pages, page) then go(pl, page, 0) end
end
methods["UIPageLayout.JumpToIndex"] = function(pl, i)
    i = tonumber(i)
    if i == nil then error("Unable to cast value to int", 0) end
    local _, pages = current_page(pl)
    if #pages == 0 then return end
    go(pl, pages[(math.floor(i) % #pages) + 1], 0)
end
local function shift(pl, d)
    local cur, pages = current_page(pl)
    if not cur then return end
    local i = table.find(pages, cur) + d
    if i < 1 or i > #pages then
        if not pl.Circular then return end
        i = (i - 1) % #pages + 1
    end
    go(pl, pages[i], d)
end
methods["UIPageLayout.Next"] = function(pl) shift(pl, 1) end
methods["UIPageLayout.Previous"] = function(pl) shift(pl, -1) end

------------------------------------------------------------ UIDragDetector
local dd_constraints = setmetatable({}, { __mode = "k" })
local dd_style = setmetatable({}, { __mode = "k" })
methods["UIDragDetector.AddConstraintFunction"] = function(self, priority, fn)
    if tonumber(priority) == nil then error("Unable to cast value to int", 0) end
    if type(fn) ~= "function" then error("Unable to cast value to function", 0) end
    -- A real RBXScriptConnection, its Disconnect removing the function.
    local holder = Instance.new("BindableEvent")
    local conn = holder.Event:Connect(fn)
    local list = dd_constraints[self] or {}
    dd_constraints[self] = list
    table.insert(list, { priority = tonumber(priority), fn = fn, conn = conn })
    table.sort(list, function(a, b) return a.priority > b.priority end)
    return conn
end
methods["UIDragDetector.SetDragStyleFunction"] = function(self, fn)
    if fn ~= nil and type(fn) ~= "function" then error("Unable to cast value to function", 0) end
    dd_style[self] = fn
end
methods["UIDragDetector.GetReferencePosition"] = function(self)
    local ref = self.ReferenceUIInstance
    if isa(ref, "GuiObject") then return ref.Position end
    local p = self.Parent
    if isa(p, "GuiObject") then return p.Position end
    return UDim2.new()
end
methods["UIDragDetector.GetReferenceRotation"] = function(self)
    local ref = self.ReferenceUIInstance
    if isa(ref, "GuiObject") then return ref.Rotation end
    local p = self.Parent
    if isa(p, "GuiObject") then return p.Rotation end
    return 0
end

-- Dragging (the viewport reports presses / moves / releases on objects
-- that are Draggable or hold an enabled UIDragDetector). Draggable:
-- DragBegin(Position at the start), the object follows the mouse,
-- DragStopped(x, y). UIDragDetector: DragStart / DragContinue / DragEnd
-- (input position), DragUDim2 / DragRotation, its DragStyle (TranslatePlane,
-- TranslateLine along DragAxis, Rotate, Scriptable through the style
-- function), constraint functions by priority, ResponseStyle (Offset /
-- Scale move the object; Custom* leave it to scripts) and BoundingUI.
local drag = nil
local function detector_of(o)
    for _, c in o:GetChildren() do
        if c:IsA("UIDragDetector") and c.Enabled then return c end
    end
    return nil
end
local function run_constraints(dd, v)
    for _, e in dd_constraints[dd] or {} do
        if e.conn.Connected then
            local ok, r = pcall(e.fn, v)
            if ok and r ~= nil then v = r end
        end
    end
    return v
end
local function drag_step(kind, x, y)
    if kind == 0 then
        local o = drag.obj
        drag.start_pos = o.Position
        drag.start_rot = o.Rotation
        drag.start_abs = o.AbsolutePosition
        drag.x0, drag.y0 = x, y
        drag.last_x, drag.last_y = x, y
        drag.rem_x, drag.rem_y = 0, 0
        local dd = detector_of(o)
        drag.dd = dd
        if dd then
            drag.prev_udim2 = dd.DragUDim2
            drag.prev_rot = dd.DragRotation
            fire(dd, "DragStart", Vector2.new(x, y))
        elseif o.Draggable then
            fire(o, "DragBegin", o.Position)
        end
        return
    end
    local o, dd = drag.obj, drag.dd
    if not o.Parent then return end
    local dx, dy = x - drag.x0, y - drag.y0
    if dd then
        local style = dd.DragStyle
        local rs = dd.ResponseStyle
        local use_scale = rs == Enum.UIDragDetectorResponseStyle.Scale or rs == Enum.UIDragDetectorResponseStyle.CustomScale
        local is_relative = dd.DragRelativity == Enum.UIDragDetectorDragRelativity.Relative
        local ps = o.Parent:IsA("GuiBase2d") and o.Parent.AbsoluteSize or Vector2.one
        local ref = dd.ReferenceUIInstance
        local has_ref = ref and ref:IsA("GuiObject")
        -- Resolve drag space rotation (Parent / LayerCollector / Reference).
        local space_rot = 0
        local space = dd.DragSpace
        if space == Enum.UIDragDetectorDragSpace.Reference and has_ref then
            space_rot = ref.AbsoluteRotation
        elseif space == Enum.UIDragDetectorDragSpace.Parent and o.Parent:IsA("GuiObject") then
            space_rot = o.Parent.AbsoluteRotation
        end
        local ldx, ldy = dx, dy
        if space_rot ~= 0 then
            local rad = math.rad(-space_rot)
            local cs, sn = math.cos(rad), math.sin(rad)
            ldx, ldy = dx * cs - dy * sn, dx * sn + dy * cs
        end
        local du, rot = UDim2.fromOffset(ldx, ldy), 0
        if style == Enum.UIDragDetectorDragStyle.TranslateLine then
            local axis = dd.DragAxis
            local m = axis.Magnitude > 0 and axis.Unit or Vector2.xAxis
            local along = ldx * m.X + ldy * m.Y
            du = UDim2.fromOffset(m.X * along, m.Y * along)
        elseif style == Enum.UIDragDetectorDragStyle.Rotate then
            local pivot_obj = has_ref and ref or o
            local c = pivot_obj.AbsolutePosition + pivot_obj.AbsoluteSize / 2
            local a0 = math.atan2(drag.y0 - c.Y, drag.x0 - c.X)
            local a1 = math.atan2(y - c.Y, x - c.X)
            rot = math.deg(a1 - a0)
            du = UDim2.new()
        elseif style == Enum.UIDragDetectorDragStyle.Scriptable then
            local fn = dd_style[dd]
            local ok, r = pcall(function() return fn and fn(Vector2.new(x, y)) end)
            if ok and typeof(r) == "UDim2" then du = r - drag.start_pos
            elseif ok and type(r) == "number" then rot = r - drag.start_rot du = UDim2.new() end
        end
        if style == Enum.UIDragDetectorDragStyle.Rotate or (style == Enum.UIDragDetectorDragStyle.Scriptable and rot ~= 0) then
            local base_rot = is_relative and 0 or (drag.prev_rot or 0)
            local total_rot = base_rot + rot
            local min_a, max_a = dd.MinDragAngle, dd.MaxDragAngle
            if min_a < max_a then
                total_rot = math.clamp(total_rot, min_a, max_a)
            end
            total_rot = run_constraints(dd, total_rot)
            pcall(function() dd.DragRotation = total_rot end)
            rot = total_rot - base_rot
        else
            if use_scale then
                du = UDim2.fromScale(du.X.Offset / math.max(ps.X, 1), du.Y.Offset / math.max(ps.Y, 1))
            end
            local base_u = is_relative and UDim2.new() or (drag.prev_udim2 or UDim2.new())
            local total_u = base_u + du
            -- Clamp against MinDragTranslation / MaxDragTranslation when min < max on an axis.
            local lo_u, hi_u = dd.MinDragTranslation, dd.MaxDragTranslation
            local cur_px_x = total_u.X.Scale * ps.X + total_u.X.Offset
            local cur_px_y = total_u.Y.Scale * ps.Y + total_u.Y.Offset
            local lo_px_x = lo_u.X.Scale * ps.X + lo_u.X.Offset
            local hi_px_x = hi_u.X.Scale * ps.X + hi_u.X.Offset
            local lo_px_y = lo_u.Y.Scale * ps.Y + lo_u.Y.Offset
            local hi_px_y = hi_u.Y.Scale * ps.Y + hi_u.Y.Offset
            local clamped_x = lo_px_x < hi_px_x and math.clamp(cur_px_x, lo_px_x, hi_px_x) or cur_px_x
            local clamped_y = lo_px_y < hi_px_y and math.clamp(cur_px_y, lo_px_y, hi_px_y) or cur_px_y
            if clamped_x ~= cur_px_x or clamped_y ~= cur_px_y then
                local fx, fy = clamped_x - cur_px_x, clamped_y - cur_px_y
                total_u = total_u + (use_scale and UDim2.fromScale(fx / math.max(ps.X, 1), fy / math.max(ps.Y, 1)) or UDim2.fromOffset(fx, fy))
            end
            total_u = run_constraints(dd, total_u)
            pcall(function() dd.DragUDim2 = total_u end)
            du = total_u - base_u
        end
        if rs == Enum.UIDragDetectorResponseStyle.Offset or rs == Enum.UIDragDetectorResponseStyle.Scale then
            if style == Enum.UIDragDetectorDragStyle.Rotate then
                o.Rotation = drag.start_rot + rot
            else
                local np = drag.start_pos + du
                local b = dd.BoundingUI
                if b and b:IsA("GuiObject") then
                    local bp, bs = b.AbsolutePosition, b.AbsoluteSize
                    local du_px_x = du.X.Scale * ps.X + du.X.Offset
                    local du_px_y = du.Y.Scale * ps.Y + du.Y.Offset
                    local cx, cy = 0, 0
                    if dd.BoundingBehavior == Enum.UIDragDetectorBoundingBehavior.HitPoint then
                        local want_x = drag.x0 + du_px_x
                        local want_y = drag.y0 + du_px_y
                        cx = math.clamp(want_x, bp.X, bp.X + bs.X) - want_x
                        cy = math.clamp(want_y, bp.Y, bp.Y + bs.Y) - want_y
                    else
                        -- EntireObject / Automatic: account for rotated object AABB.
                        local os = o.AbsoluteSize
                        local rot_rad = math.rad(o.AbsoluteRotation)
                        local ac, as = math.abs(math.cos(rot_rad)), math.abs(math.sin(rot_rad))
                        local bw = os.X * ac + os.Y * as
                        local bh = os.X * as + os.Y * ac
                        local pad_x = (bw - os.X) * 0.5
                        local pad_y = (bh - os.Y) * 0.5
                        local want_x = drag.start_abs.X + du_px_x - pad_x
                        local want_y = drag.start_abs.Y + du_px_y - pad_y
                        local max_x = math.max(bp.X, bp.X + bs.X - bw)
                        local max_y = math.max(bp.Y, bp.Y + bs.Y - bh)
                        cx = math.clamp(want_x, bp.X, max_x) - want_x
                        cy = math.clamp(want_y, bp.Y, max_y) - want_y
                    end
                    if cx ~= 0 or cy ~= 0 then
                        np = np + (use_scale and UDim2.fromScale(cx / math.max(ps.X, 1), cy / math.max(ps.Y, 1)) or UDim2.fromOffset(cx, cy))
                    end
                end
                o.Position = np
            end
        end
        fire(dd, kind == 2 and "DragEnd" or "DragContinue", Vector2.new(x, y))
    elseif o.Draggable then
        if kind == 1 then
            -- Match Studio's `GuiObject::handleDrag`: incremental integer-offset delta
            -- on the current `o.Position` with fractional remainder accumulator.
            if x ~= drag.last_x or y ~= drag.last_y then
                local ax = (drag.rem_x or 0) + (x - drag.last_x)
                local ay = (drag.rem_y or 0) + (y - drag.last_y)
                local ix = math.modf(ax)
                local iy = math.modf(ay)
                drag.rem_x = ax - ix
                drag.rem_y = ay - iy
                local cur = o.Position
                o.Position = UDim2.new(cur.X.Scale, cur.X.Offset + ix, cur.Y.Scale, cur.Y.Offset + iy)
                drag.last_x, drag.last_y = x, y
            end
        else
            local ix = math.modf(x)
            local iy = math.modf(y)
            fire(o, "DragStopped", ix, iy)
        end
    end
end
local function step_drags()
    for _, e in G.drags() do
        if e.kind == 0 then drag = { obj = e.obj } end
        if drag and drag.obj == e.obj then
            local ok, err = pcall(drag_step, e.kind, e.x, e.y)
            if not ok then log("error", tostring(err)) end
            if e.kind == 2 then drag = nil end
        end
    end
    if drag and not G.drag_held() then
        local _, _, mx, my = G.view()
        pcall(drag_step, 2, mx, my - 58)
        drag = nil
    end
end

------------------------------------------------------- 3D handle adornments
-- The mouse ray against HandleAdornments (their shape at Adornee * CFrame,
-- SizeRelativeOffset), Handles (a sphere per face at half size + 2 studs
-- out) and ArcHandles (two spheres per axis on a ring of radius |half
-- size| + 2: Z's on ±Y, Y's on ±X, X's on ±Z). The nearest one under the
-- mouse is hovered (parts in front hide those not AlwaysOnTop). Studio's
-- order: MouseEnter, MouseButton1Down, MouseDrag while held (Handles:
-- studs along the face's axis since the press; ArcHandles: angle in
-- radians and radius change on the ring's plane), MouseButton1Up on the
-- pressed one, MouseLeave; hovering keeps changing while dragging.
local HANDLE_R = 0.55
local function adornee_cf(a)
    local ad = a.Adornee
    if isa(ad, "BasePart") then return ad.CFrame, ad.Size end
    if isa(ad, "Bone") then return ad.TransformedWorldCFrame, Vector3.zero end
    if isa(ad, "Attachment") then return ad.WorldCFrame, Vector3.zero end
    if isa(ad, "Model") then
        local ok, cf, size = pcall(function() return ad:GetBoundingBox() end)
        if ok then return cf, size end
    end
    return nil
end
local function ray_sphere(o, d, c, r)
    local oc = o - c
    local b = oc:Dot(d)
    local cc = oc:Dot(oc) - r * r
    local h = b * b - cc
    if h < 0 then return nil end
    local t = -b - math.sqrt(h)
    if t < 0 then t = -b + math.sqrt(h) end
    return t >= 0 and t or nil
end
local function ray_box(o, d, cf, size)
    local lo = cf:PointToObjectSpace(o)
    local ld = cf:VectorToObjectSpace(d)
    local h = size / 2
    local tmin, tmax = -math.huge, math.huge
    for _, ax in { "X", "Y", "Z" } do
        local oo, dd, hh = lo[ax], ld[ax], h[ax]
        if math.abs(dd) < 1e-9 then
            if oo < -hh or oo > hh then return nil end
        else
            local t1, t2 = (-hh - oo) / dd, (hh - oo) / dd
            if t1 > t2 then t1, t2 = t2, t1 end
            tmin, tmax = math.max(tmin, t1), math.min(tmax, t2)
            if tmin > tmax then return nil end
        end
    end
    if tmax < 0 then return nil end
    return math.max(tmin, 0)
end
local function ray_cylinder(o, d, cf, r, inner, h, angle_deg)
    if r <= 1e-5 or angle_deg <= 1e-4 then return nil end
    local inner_r = math.clamp(inner or 0, 0, r)
    local full = angle_deg >= 359.9
    local sweep = math.rad(math.clamp(angle_deg, 0, 360))
    local lo = cf:PointToObjectSpace(o)
    local ld = cf:VectorToObjectSpace(d)
    local hz = math.max(h or 0, 0) * 0.5
    local best = nil
    local function in_arc(x, y)
        if full then return true end
        local a = math.atan2(y, x)
        if a < 0 then a = a + math.pi * 2 end
        return a <= sweep
    end
    local function consider(t)
        if t and t >= 0 and (not best or t < best) then best = t end
    end
    -- Z caps (z = +/- hz): check radial annulus inner_r <= rho <= r.
    if math.abs(ld.Z) > 1e-8 then
        for _, zc in { -hz, hz } do
            local t = (zc - lo.Z) / ld.Z
            if t >= 0 then
                local px, py = lo.X + ld.X * t, lo.Y + ld.Y * t
                local r2 = px * px + py * py
                if r2 <= r * r + 1e-6 and r2 >= inner_r * inner_r - 1e-6 and in_arc(px, py) then
                    consider(t)
                end
            end
        end
    end
    -- Outer and (if hollow) inner cylindrical walls: x^2 + y^2 = rad^2, |z| <= hz.
    if hz > 1e-6 then
        local a = ld.X * ld.X + ld.Y * ld.Y
        if a > 1e-10 then
            local b = 2 * (lo.X * ld.X + lo.Y * ld.Y)
            local lo2 = lo.X * lo.X + lo.Y * lo.Y
            local radii = inner_r > 1e-5 and { r, inner_r } or { r }
            for _, rad in radii do
                local disc = b * b - 4 * a * (lo2 - rad * rad)
                if disc >= 0 then
                    local sq = math.sqrt(disc)
                    for _, t in { (-b - sq) / (2 * a), (-b + sq) / (2 * a) } do
                        if t >= 0 then
                            local pz = lo.Z + ld.Z * t
                            if math.abs(pz) <= hz + 1e-5 then
                                local px, py = lo.X + ld.X * t, lo.Y + ld.Y * t
                                if in_arc(px, py) then consider(t) end
                            end
                        end
                    end
                end
            end
        end
    end
    return best
end
local FACES = { Right = Vector3.xAxis, Left = -Vector3.xAxis, Top = Vector3.yAxis, Bottom = -Vector3.yAxis, Back = Vector3.zAxis, Front = -Vector3.zAxis }
local AXIS_VEC = { X = Vector3.xAxis, Y = Vector3.yAxis, Z = Vector3.zAxis }
-- Distance along the ray to `a` and which part of it (face / axis name).
local adorn_hit
do
    local ARC_SPOTS = { X = { Vector3.zAxis, -Vector3.zAxis }, Y = { Vector3.xAxis, -Vector3.xAxis }, Z = { Vector3.yAxis, -Vector3.yAxis } }
    local ARC_BASIS = {
        X = { Vector3.yAxis, Vector3.zAxis },
        Y = { Vector3.xAxis, Vector3.zAxis },
        Z = { Vector3.xAxis, Vector3.yAxis },
    }
    local function handle_radius(dist, base)
        return math.max(base or HANDLE_R, math.max(dist or 0, 0) * 0.035)
    end
    local function ray_segment(o, d, a, b, base_r)
        local v = b - a
        local w = o - a
        local b_dot = d:Dot(v)
        local c_dot = v:Dot(v)
        local d_dot = d:Dot(w)
        local e_dot = v:Dot(w)
        local s, t
        if c_dot < 1e-10 then
            s = 0
            t = math.max(0, -d_dot)
        else
            local denom = c_dot - b_dot * b_dot
            if denom > 1e-10 then
                s = math.clamp((e_dot - b_dot * d_dot) / denom, 0, 1)
            else
                s = 0
            end
            t = math.max(0, b_dot * s - d_dot)
            s = math.clamp((b_dot * t + e_dot) / c_dot, 0, 1)
            t = math.max(0, b_dot * s - d_dot)
        end
        local delta = (o + d * t) - (a + v * s)
        local rad = handle_radius(t, base_r)
        if delta:Dot(delta) <= rad * rad then
            return t
        end
        return nil
    end
    local function ray_ring(o, d, center, axis_world, u_world, v_world, radius, base_r)
        local best = nil
        local denom = d:Dot(axis_world)
        if math.abs(denom) > 1e-4 then
            local t_plane = (center - o):Dot(axis_world) / denom
            if t_plane >= 0 then
                local p = o + d * t_plane
                local radial = p - center
                local rm = radial.Magnitude
                if rm > 1e-6 then
                    local q = center + radial * (radius / rm)
                    local tq = math.max(0, (q - o):Dot(d))
                    local delta = (o + d * tq) - q
                    local rad = handle_radius(tq, base_r)
                    if delta:Dot(delta) <= rad * rad then
                        best = tq
                    end
                end
            end
        end
        -- Grazing / edge-on ring fallback (e.g. viewing the Y ring from the side):
        -- test chords around the circle so near-parallel rays still hit the ring.
        if not best or math.abs(denom) < 0.35 then
            local segs = 24
            local prev = center + u_world * radius
            for i = 1, segs do
                local ang = (i / segs) * math.pi * 2
                local cur = center + (u_world * math.cos(ang) + v_world * math.sin(ang)) * radius
                local t = ray_segment(o, d, prev, cur, base_r)
                if t and (not best or t < best) then
                    best = t
                end
                prev = cur
            end
        end
        return best
    end
    adorn_hit = function(a, o, d)
        if not a.Visible then return nil end
        local cf, size = adornee_cf(a)
        if not cf then return nil end
        if a:IsA("Handles") then
            local best, which
            local is_move = a.Style == Enum.HandlesStyle.Movement
            for name, n in FACES do
                if a.Faces[name] then
                    local half = math.abs(n:Dot(size)) / 2
                    local base_p = cf:PointToWorldSpace(n * (half + 0.15))
                    local tip_c = cf:PointToWorldSpace(n * (half + 2))
                    local seg_end = is_move and cf:PointToWorldSpace(n * (half + 2.85)) or tip_c
                    local tip_r = handle_radius((tip_c - o).Magnitude, HANDLE_R)
                    local t = ray_sphere(o, d, tip_c, tip_r)
                    local ts = ray_segment(o, d, base_p, seg_end, HANDLE_R * 0.75)
                    if ts and (not t or ts < t) then t = ts end
                    if t and (not best or t < best) then best, which = t, name end
                end
            end
            return best, which
        elseif a:IsA("ArcHandles") then
            local radius = (size / 2).Magnitude + 2
            local center = cf.Position
            local best, which
            for name, spots in ARC_SPOTS do
                if a.Axes[name] then
                    local axis_w = cf:VectorToWorldSpace(AXIS_VEC[name]).Unit
                    local basis = ARC_BASIS[name]
                    local u_w = cf:VectorToWorldSpace(basis[1]).Unit
                    local v_w = cf:VectorToWorldSpace(basis[2]).Unit
                    local t = ray_ring(o, d, center, axis_w, u_w, v_w, radius, HANDLE_R * 0.75)
                    for _, n in spots do
                        local sp = cf:PointToWorldSpace(n * radius)
                        local ts = ray_sphere(o, d, sp, handle_radius((sp - o).Magnitude, HANDLE_R))
                        if ts and (not t or ts < t) then t = ts end
                    end
                    if t and (not best or t < best) then best, which = t, name end
                end
            end
            return best, which
        end
        local base = cf * CFrame.new(size * a.SizeRelativeOffset / 2) * a.CFrame
        if a:IsA("SphereHandleAdornment") then return ray_sphere(o, d, base.Position, a.Radius) end
        if a:IsA("BoxHandleAdornment") or a:IsA("ImageHandleAdornment") then
            local s = a.Size
            if a:IsA("ImageHandleAdornment") then s = Vector3.new(s.X, s.Y, 0.05) end
            return ray_box(o, d, base, s)
        end
        if a:IsA("CylinderHandleAdornment") then
            return ray_cylinder(o, d, base, a.Radius, a.InnerRadius, a.Height, a.Angle)
        end
        if a:IsA("ConeHandleAdornment") then
            return ray_box(o, d, base * CFrame.new(0, 0, -a.Height / 2), Vector3.new(a.Radius * 2, a.Radius * 2, a.Height))
        end
        if a:IsA("PyramidHandleAdornment") then
            return ray_box(o, d, base * CFrame.new(0, 0, -a.Height / 2), Vector3.new(a.Size, a.Size, a.Height))
        end
        if a:IsA("LineHandleAdornment") then
            return ray_box(o, d, base * CFrame.new(0, 0, -a.Length / 2), Vector3.new(0.2, 0.2, a.Length))
        end
        return nil
    end
end
local hover_a, hover_part = nil, nil
local press = nil
local function enum_of(a, part)
    if part == nil then return nil end
    if a:IsA("Handles") then return Enum.NormalId[part] end
    return Enum.Axis[part]
end
local function adorn_fire(a, ev, part, ...)
    if a:IsA("HandleAdornment") then fire(a, ev) else fire(a, ev, enum_of(a, part), ...) end
end
-- Where the ray passes the axis line through p along n: studs along n.
local function along_axis(o, d, p, n)
    local w = o - p
    local b = d:Dot(n)
    local denom = 1 - b * b
    if denom < 1e-6 then return nil end
    return (w:Dot(n) - b * w:Dot(d)) / denom
end
local function ring_point(o, d, c, n)
    local dn = d:Dot(n)
    if math.abs(dn) < 1e-6 then return nil end
    local t = (c - o):Dot(n) / dn
    if t < 0 then return nil end
    return o + d * t
end
local function step_adorns()
    if next(tracked.Adorn) == nil then
        if hover_a or press then G.set_adorn_hot(false) end
        hover_a = nil press = nil
        return
    end
    local o, d = G.mouse_ray()
    if d.Magnitude < 0.5 then return end
    local best, ba, bp
    for a in tracked.Adorn do
        if a.Parent and (a:IsA("HandlesBase") or G.adorn_interactive(a)) then
            local ok, t, part = pcall(adorn_hit, a, o, d)
            if ok and t and (not best or t < best) then
                local hidden = false
                if not (a:IsA("HandlesBase") or a.AlwaysOnTop) then
                    local params = RaycastParams.new()
                    params.FilterType = Enum.RaycastFilterType.Exclude
                    local ex = {}
                    local p = local_player()
                    if p and p.Character then table.insert(ex, p.Character) end
                    if a.Adornee then table.insert(ex, a.Adornee) end
                    params.FilterDescendantsInstances = ex
                    local r = workspace:Raycast(o, d * t, params)
                    hidden = r ~= nil and r.Distance < t - 0.01
                end
                if not hidden then best, ba, bp = t, a, part end
            end
        end
    end
    if ba ~= hover_a or bp ~= hover_part then
        if hover_a and hover_a.Parent then adorn_fire(hover_a, "MouseLeave", hover_part) end
        hover_a, hover_part = ba, bp
        if ba then adorn_fire(ba, "MouseEnter", bp) end
    end
    local function begin()
        local a, part = hover_a, hover_part
        press = { a = a, part = part }
        local cf, size = adornee_cf(a)
        if cf and a:IsA("Handles") then
            local n = cf:VectorToWorldSpace(FACES[part])
            press.p, press.n = cf.Position, n
            press.t0 = along_axis(o, d, cf.Position, n)
        elseif cf and a:IsA("ArcHandles") then
            local n = cf:VectorToWorldSpace(AXIS_VEC[part])
            press.c, press.n = cf.Position, n
            press.radius = (size / 2).Magnitude + 2
            local q = ring_point(o, d, cf.Position, n)
            press.v0 = q and (q - cf.Position)
        end
        adorn_fire(a, "MouseButton1Down", part)
    end
    local function finish()
        if press.a.Parent then adorn_fire(press.a, "MouseButton1Up", press.part) end
        press = nil
    end
    for _, e in G.mouse_edges() do
        if e.button == 1 then
            if e.down and not e.gui and hover_a and not press then begin()
            elseif not e.down and press then finish() end
        end
    end
    if press and G.buttons() then
        local a = press.a
        if a.Parent and press.n then
            if press.t0 then
                local t = along_axis(o, d, press.p, press.n)
                if t and t ~= press.last then
                    press.last = t
                    adorn_fire(a, "MouseDrag", press.part, t - press.t0)
                end
            elseif press.v0 then
                local q = ring_point(o, d, press.c, press.n)
                if q then
                    local v = q - press.c
                    local key = v.X .. "," .. v.Y .. "," .. v.Z
                    if key ~= press.last then
                        press.last = key
                        local ang = math.atan2(press.v0:Cross(v):Dot(press.n), press.v0:Dot(v))
                        adorn_fire(a, "MouseDrag", press.part, ang, v.Magnitude - press.radius)
                    end
                end
            end
        end
    elseif press and not G.buttons() then
        finish()
    end
    local held = (press and press.a) or hover_a
    G.set_adorn_hot(hover_a ~= nil or press ~= nil, held ~= nil and held:IsA("HandlesBase"))
end

-------------------------------------------------------------------- Styles
-- StyleRule properties / transitions, StyleSheet derives, StyleQuery
-- conditions, and the engine applying them: every StyleLink's sheet styles
-- the descendants of the link's parent (rules by Priority, later wins;
-- "$token" values are the sheet's attributes; a property no rule sets any
-- more gets back the value it had).
-- Strong tables (pruned on tree mutations in prune()): inst_value interns
-- userdata in a weak-value table, so __mode = "k" would let GC wipe a live
-- StyleRule's properties as soon as Lua drops its local reference!
local rule_props = {}
local rule_trans = {}
-- Bumped when rule properties / transitions (props_gen) or query
-- conditions (query_gen) change: step_styles works out wants again.
local props_gen, query_gen = 0, 0
local sheet_derives = {}
local query_conds = {}
local pseudo_kids = {} -- parent_inst → { [ClassName] = child_inst }
local function props_of(r)
    local t = rule_props[r]
    if not t then t = {} rule_props[r] = t end
    return t
end
local function copy(t)
    local o = {}
    for k, v in t do o[k] = v end
    return o
end
do
    -- Returns (ok, clear_silently, stored_val).
    local function check_style_value(v)
        if v == nil then return true, false, nil end
        local t = type(v)
        local tf = typeof(v)
        if tf == "Content" then
            if v.SourceType == Enum.ContentSourceType.Uri then
                return true, false, v.Uri
            end
            log("warn", "Only Content with type Uri is supported as a StyleRule property value")
            return false, false, nil
        elseif t == "function" then
            log("warn", "Type `Function` is not supported as a StyleRule property value")
            return false, false, nil
        elseif t == "thread" or tf == "userdata" or tf == "Enum" or tf == "Enums" then
            return true, true, nil
        elseif tf == "RBXScriptSignal" then
            log("warn", "Type `EventInstance` is not supported as a StyleRule property value")
            return false, false, nil
        elseif tf == "DateTime" then
            log("warn", "Type `DateTime` is not supported as a StyleRule property value")
            return false, false, nil
        elseif t == "table" then
            local kind = (#v > 0 or next(v) == nil) and "Array" or "Dictionary"
            log("warn", "Type `" .. kind .. "` is not supported as a StyleRule property value")
            return false, false, nil
        elseif tf == "Instance" then
            log("warn", "Type `Instance` is not supported as a StyleRule property value")
            return false, false, nil
        end
        return true, false, v
    end
    methods["StyleRule.GetProperties"] = function(r) return copy(props_of(r)) end
    methods["StyleRule.GetProperty"] = function(r, name) return props_of(r)[tostring(name)] end
    methods["StyleRule.SetProperty"] = function(r, name, v)
        if type(name) ~= "string" then error("Unable to cast value to std::string", 0) end
        local ok, clear, sv = check_style_value(v)
        if not ok then return end
        props_of(r)[name] = if clear then nil else sv
        props_gen += 1
        styles_dirty = true
    end
    methods["StyleRule.SetProperties"] = function(r, t)
        if type(t) ~= "table" then error("Unable to cast value to Dictionary", 0) end
        local p = {}
        for k, v in t do
            local ok, clear, sv = check_style_value(v)
            if ok and not clear then p[tostring(k)] = sv end
        end
        rule_props[r] = p
        props_gen += 1
        styles_dirty = true
    end
end
do
local function trans_of(r)
    local t = rule_trans[r]
    if not t then t = {} rule_trans[r] = t end
    return t
end
local function norm_tween(v)
    if v == nil then return nil end
    return TweenInfo.new(G.style_f32(v.Time), v.EasingStyle, v.EasingDirection, v.RepeatCount, v.Reverses, G.style_f32(v.DelayTime))
end
local function check_tween(v)
    if v == nil or typeof(v) == "TweenInfo" then return true end
    local tn = ({ number = "double", string = "string", boolean = "bool" })[type(v)] or typeof(v)
    log("warn", "Type `" .. tn .. "` is not supported as a StyleRule property transition")
    return false
end
methods["StyleRule.GetDefaultPropertyTransition"] = function(r) return trans_of(r)["*"] end
methods["StyleRule.SetDefaultPropertyTransition"] = function(r, v)
    if check_tween(v) then trans_of(r)["*"] = norm_tween(v) props_gen += 1 styles_dirty = true end
end
methods["StyleRule.GetPropertyTransitions"] = function(r) return copy(trans_of(r)) end
methods["StyleRule.SetPropertyTransition"] = function(r, name, v)
    if check_tween(v) then trans_of(r)[tostring(name)] = norm_tween(v) props_gen += 1 styles_dirty = true end
end
methods["StyleRule.SetPropertyTransitions"] = function(r, t)
    if type(t) ~= "table" then error("Unable to cast value to Dictionary", 0) end
    local o = {}
    for k, v in t do
        if check_tween(v) then o[tostring(k)] = norm_tween(v) end
    end
    rule_trans[r] = o
    props_gen += 1
    styles_dirty = true
end
end
local rule_sel_err_cache = setmetatable({}, { __mode = "k" })
get["StyleRule.SelectorError"] = function(r)
    local cached = rule_sel_err_cache[r]
    if cached ~= nil then
        return cached
    end
    return ""
end

local function rules_of(base)
    local list, idx = {}, {}
    for i, c in base:GetChildren() do
        if c:IsA("StyleRule") then table.insert(list, c) idx[c] = i end
    end
    table.sort(list, function(a, b)
        if a.Priority ~= b.Priority then return a.Priority < b.Priority end
        return idx[a] < idx[b]
    end)
    return list
end
methods["StyleBase.GetStyleRules"] = function(base) return rules_of(base) end
methods["StyleBase.InsertStyleRule"] = function(base, rule, priority)
    if not isa(rule, "StyleRule") then
        error("InsertStyleRule(): Expected StyleRule, got nil", 0)
    end
    if priority ~= nil then rule.Priority = tonumber(priority) or 0 end
    local already = (rule.Parent == base)
    rule.Parent = base
    styles_dirty = true
    sheets_dirty = true
    if already then fire(base, "StyleRulesChanged") end
end
methods["StyleBase.SetStyleRules"] = function(base, rules)
    if type(rules) ~= "table" then error("Expected table argument, got " .. typeof(rules), 0) end
    local n = 0
    for k in rules do
        if type(k) == "number" and k > n then n = k end
    end
    for i = 1, n do
        local r = rules[i]
        if not isa(r, "StyleRule") then
            local got = if r == nil then "nil" elseif typeof(r) == "Instance" then r.ClassName else typeof(r)
            error("Expected StyleRule at index " .. (i - 1) .. ", got " .. got, 0)
        end
    end
    local existing = rules_of(base)
    if #existing > 0 then log("warn", "Unparenting existing styles in SetStyles().") end
    local keep = {}
    for i = 1, n do keep[rules[i]] = true end
    for _, r in existing do
        if not keep[r] then r.Parent = nil end
    end
    for i = 1, n do
        local r = rules[i]
        r.Priority = i - 1
        r.Parent = base
    end
    styles_dirty = true
    sheets_dirty = true
    fire(base, "StyleRulesChanged")
end
methods["StyleSheet.GetDerives"] = function(s)
    local derives, idx = {}, {}
    for i, c in s:GetChildren() do
        if c:IsA("StyleDerive") and c.StyleSheet then
            table.insert(derives, c)
            idx[c] = i
        end
    end
    table.sort(derives, function(a, b)
        if a.Priority ~= b.Priority then return a.Priority < b.Priority end
        return idx[a] < idx[b]
    end)
    local out, seen = {}, {}
    for _, c in derives do
        local ds = c.StyleSheet
        if ds and not seen[ds] then
            seen[ds] = true
            table.insert(out, ds)
        end
    end
    for _, d in (sheet_derives[s] or {}) do
        if not seen[d] then seen[d] = true table.insert(out, d) end
    end
    return out
end
methods["StyleSheet.SetDerives"] = function(s, list)
    if type(list) ~= "table" then error("Expected table argument, got " .. typeof(list), 0) end
    local n = 0
    for k in list do
        if type(k) == "number" and k > n then n = k end
    end
    for i = 1, n do
        local d = list[i]
        if not isa(d, "StyleSheet") then
            local got = if d == nil then "nil" elseif typeof(d) == "Instance" then d.ClassName else typeof(d)
            error("Expected StyleSheet at index " .. (i - 1) .. ", got " .. got, 0)
        end
    end
    for _, c in s:GetChildren() do
        if c:IsA("StyleDerive") then c.Parent = nil end
    end
    for i = 1, n do
        local drv = Instance.new("StyleDerive")
        drv.StyleSheet = list[i]
        drv.Priority = i - 1
        drv.Parent = s
    end
    sheet_derives[s] = nil
    styles_dirty = true
    sheets_dirty = true
end
local function conds_of(q)
    local t = query_conds[q]
    if not t then t = {} query_conds[q] = t end
    return t
end
methods["StyleQuery.GetCondition"] = function(q, name) return conds_of(q)[tostring(name)] end
methods["StyleQuery.GetConditions"] = function(q) return copy(conds_of(q)) end
do
    local QUERY_CONDITIONS = { MinSize = true, MaxSize = true, AspectRatioRange = true, PreferredInput = true, PreferredTextSize = true, ReducedMotionEnabled = true, ViewportDisplaySize = true }
    local function check_query_value(v)
        if v == nil then return true, false end
        local t = type(v)
        local tf = typeof(v)
        if t == "function" then
            log("warn", "Type `Function` is not supported as a StyleQuery condition value")
            return false, false
        elseif t == "thread" or tf == "userdata" or tf == "Enum" or tf == "Enums" then
            return true, true
        elseif tf == "DateTime" then
            log("warn", "Type `DateTime` is not supported as a StyleQuery condition value")
            return false, false
        elseif t == "table" then
            local kind = (#v > 0 or next(v) == nil) and "Array" or "Dictionary"
            log("warn", "Type `" .. kind .. "` is not supported as a StyleQuery condition value")
            return false, false
        elseif tf == "Instance" then
            log("warn", "Type `Instance` is not supported as a StyleQuery condition value")
            return false, false
        end
        return true, false
    end
    methods["StyleQuery.SetCondition"] = function(q, name, v)
        if q == nil then error("Argument 1 missing or nil", 0) end
        local key = tostring(name)
        if not QUERY_CONDITIONS[key] then return end
        local ok, clear = check_query_value(v)
        if not ok then return end
        conds_of(q)[key] = if clear then nil else v
        query_gen += 1
        styles_dirty = true
        sheets_dirty = true
    end
    methods["StyleQuery.SetConditions"] = function(q, t)
        if q == nil then error("Argument 1 missing or nil", 0) end
        if type(t) ~= "table" then
            local tn = type(t) == "number" and "double" or type(t) == "boolean" and "bool" or typeof(t)
            error("Unable to cast " .. tn .. " to Dictionary", 0)
        end
        local o = {}
        for k, v in t do
            if type(k) ~= "string" then error("Unable to cast Array to Dictionary", 0) end
            if QUERY_CONDITIONS[k] then
                local ok, clear = check_query_value(v)
                if ok and not clear then o[k] = v end
            end
        end
        query_conds[q] = o
        query_gen += 1
        styles_dirty = true
        sheets_dirty = true
    end
end
-- Active when its size conditions hold for the given size (MinSize / MaxSize /
-- AspectRatioRange).
local function query_active(q, screen)
    if not screen then return false end
    for k, v in conds_of(q) do
        if k == "MinSize" and typeof(v) == "Vector2" then
            if screen.X < v.X or screen.Y < v.Y then return false end
        elseif k == "MaxSize" and typeof(v) == "Vector2" then
            if screen.X >= v.X or screen.Y >= v.Y then return false end
        elseif k == "AspectRatioRange" and typeof(v) == "NumberRange" then
            local ar = screen.X / screen.Y
            if ar == ar then
                if ar < v.Min or ar >= v.Max then return false end
            end
        elseif k == "ReducedMotionEnabled" and type(v) == "boolean" then
            if v ~= (get["GuiService.ReducedMotionEnabled"]() == true) then return false end
        elseif k == "PreferredInput" and typeof(v) == "EnumItem" and v.EnumType == Enum.PreferredInput then
            if v ~= svc("UserInputService").PreferredInput then return false end
        elseif k == "PreferredTextSize" and typeof(v) == "EnumItem" and v.EnumType == Enum.PreferredTextSize then
            if v ~= get["GuiService.PreferredTextSize"]() then return false end
        elseif k == "ViewportDisplaySize" and typeof(v) == "EnumItem" and v.EnumType == Enum.DisplaySize then
            if v ~= get["GuiService.ViewportDisplaySize"]() then return false end
        end
    end
    return true
end
-- A query is active against its GuiBase2d parent's size while inside the DataModel.
get["StyleQuery.IsActive"] = function(q)
    local parent = q.Parent
    if not parent or not parent:IsA("GuiBase2d") or not q:IsDescendantOf(game) then return false end
    return query_active(q, parent.AbsoluteSize)
end

local NO_TOKEN = {}
local styled = {} -- inst → { prop → original value }
local style_targets = {} -- inst → { prop → value } last applied
local style_overridden = setmetatable({}, { __mode = "k" }) -- inst → { prop → last script override }
local step_styles_defaults = {} -- ClassName → { _inst, prop → { default } }
local function resolve_token(v, sheets)
    if type(v) ~= "string" then return v end
    local name = string.match(v, "^[ \t\n\r]*%$([%w_%-]+)[ \t\n\r]*$")
    if not name then return v end
    local cur = v
    local seen = {}
    while name do
        if seen[name] then return v end
        seen[name] = true
        local found = nil
        for _, s in sheets do
            local a = s:GetAttribute(name)
            if a ~= nil then
                found = a
                break
            end
        end
        if found == nil then return v end
        cur = found
        name = if type(cur) == "string" then string.match(cur, "^[ \t\n\r]*%$([%w_%-]+)[ \t\n\r]*$") else nil
    end
    return cur
end
local function collect_rules(sheet, out, sheets_out, seen)
    if seen[sheet] then return end
    seen[sheet] = true
    table.insert(sheets_out, sheet)
    local derives, idx = {}, {}
    for i, d in sheet:GetChildren() do
        if d:IsA("StyleDerive") and d.StyleSheet then
            table.insert(derives, d)
            idx[d] = i
        end
    end
    table.sort(derives, function(a, b)
        if a.Priority ~= b.Priority then return a.Priority < b.Priority end
        return idx[a] < idx[b]
    end)
    for _, d in derives do
        collect_rules(d.StyleSheet, out, sheets_out, seen)
    end
    for _, d in sheet_derives[sheet] or {} do collect_rules(d, out, sheets_out, seen) end
    local function add(base, parent_rule, depth)
        for _, r in rules_of(base) do
            table.insert(out, { rule = r, parent = parent_rule, depth = depth })
            add(r, r, depth + 1)
        end
        for _, c in base:GetChildren() do
            if c:IsA("StyleQuery") then
                add(c, parent_rule, depth)
            end
        end
    end
    add(sheet, nil, 0)
end
local last_style_rev, last_style_w, last_style_h, last_hover_sig = -1, -1, -1, -1
local styles_need_hover = false
local watched_sheets = {}
local function hidden_plugin_gui(inst)
    if not G.is_edit() then return false end
    local cur = inst
    while cur do
        if cur:IsA("PluginGui") then return not cur.Enabled end
        cur = cur.Parent
    end
    return false
end
local sheet_cache = {} -- persistent StyleSheet → { rules, sheets, anchored, order, rank, specs, tok }; cleared only on sheet mutations
-- StyleLink → its root's matches, kept across restyles (`state`, native:
-- only subtrees that changed match again) and what the link wants set:
-- { state, root, mm, spec_gen, props_gen, need_hover,
--   node_rules = { inst → rule seqs }, pk_rules = { pseudo child → rule seqs },
--   pseudo = { host → { ClassName → pseudo child } },
--   want = { inst → { prop → value } }, want_tr = { inst → { prop → TweenInfo } } }
local match_cache = setmetatable({}, { __mode = "k" })
-- What every link wants, merged in link order (a later link wins): the
-- values the sheets set now. Only instances whose wants changed are merged
-- and applied again in a restyle.
-- (the restyle's own state and helpers live in this block: the chunk's
-- main function has at most 200 locals)
local step_styles
local prune_styles -- drops destroyed instances from the restyle's tables (prune())
do
local merged = {} -- inst → { prop → value }
local merged_tr = {} -- inst → { prop → TweenInfo }
local pending_dirty = {} -- inst → true: a styled property written since the last restyle
local pending_all = true -- the journal lost track: every styled property is read again
local names_gen = -1 -- the props_gen G.style_prop_names was given
local last_ran = {} -- the links the last restyle ran, in order
local active_links -- G.style_links' answer, kept until links_dirty
local watched_tree, watched_sheet_list = {}, {} -- what style_watch_reset watches
local style_tweens = setmetatable({}, { __mode = "k" }) -- inst → { prop → Tween } a transition the sheet started
local pseudo_owner = setmetatable({}, { __mode = "k" }) -- pseudo child the sheet made → { host, ClassName }
local function get_prop(o, k) return o[k] end
local function set_prop(o, k, v) o[k] = v end
local function eq_val(a, b) return a == b end
local function get_parent(o) return o.Parent end
local function destroy_inst(o) o:Destroy() end
local function lerp_styled(a, b, t)
    local ta = typeof(a)
    if ta == "number" and typeof(b) == "number" then
        return a + (b - a) * t
    elseif ta == "Color3" and typeof(b) == "Color3" then
        return Color3.new(a.R + (b.R - a.R) * t, a.G + (b.G - a.G) * t, a.B + (b.B - a.B) * t)
    elseif ta == "Vector2" and typeof(b) == "Vector2" then
        return Vector2.new(a.X + (b.X - a.X) * t, a.Y + (b.Y - a.Y) * t)
    elseif ta == "UDim" and typeof(b) == "UDim" then
        return UDim.new(a.Scale + (b.Scale - a.Scale) * t, math.round(a.Offset + (b.Offset - a.Offset) * t))
    elseif ta == "UDim2" and typeof(b) == "UDim2" then
        return UDim2.new(
            a.X.Scale + (b.X.Scale - a.X.Scale) * t, math.round(a.X.Offset + (b.X.Offset - a.X.Offset) * t),
            a.Y.Scale + (b.Y.Scale - a.Y.Scale) * t, math.round(a.Y.Offset + (b.Y.Offset - a.Y.Offset) * t)
        )
    end
    -- Non-tweenable types switch past midpoint (credit: roblox-engine-emulator src/styles/transition.rs).
    return if t > 0.5 then b else a
end
local function start_style_transition(inst, info, k, from_val, to_val)
    local dur = math.max(0, G.style_f32(info.Time))
    local delay = G.style_f32(info.DelayTime)
    local ts = style_tweens[inst]
    local prev = ts and ts[k]
    local back = from_val
    local shortening = 1.0
    if prev then
        local ok_b, reversed = pcall(eq_val, to_val, prev.back)
        if ok_b and reversed then
            shortening = math.clamp(math.abs(prev.progress * prev.shortening + 1.0 - prev.shortening), 0.0, 1.0)
            dur = G.style_f32(dur * shortening)
            if delay < 0 then
                delay = delay * shortening
            end
            back = prev.to
        end
    end
    if dur <= 0 or -delay >= dur then
        if ts then ts[k] = nil end
        return to_val, false
    end
    if not ts then ts = {} style_tweens[inst] = ts end
    local start_elapsed = if delay < 0 then -delay else 0
    local waiting = delay > 0
    local init_val = from_val
    local progress = 0.0
    if not waiting and start_elapsed > 0 then
        local alpha = G.style_f32(start_elapsed / dur)
        local eased = svc("TweenService"):GetValue(alpha, info.EasingStyle, info.EasingDirection)
        progress = eased
        init_val = lerp_styled(from_val, to_val, eased)
    end
    ts[k] = {
        from = from_val,
        to = to_val,
        back = back,
        shortening = shortening,
        progress = progress,
        elapsed = start_elapsed,
        waited = 0.0,
        waiting = waiting,
        delay = delay,
        dur = dur,
        style = info.EasingStyle,
        dir = info.EasingDirection,
    }
    return init_val, true
end
local defer_style_sigs = false
local pending_style_sigs = {}
local function step_style_transitions(dt)
    if dt <= 0 then return end
    local delta = G.style_f32(dt)
    local ts_svc = nil
    local sync_si, sync_sk, sync_sv
    for inst, map in style_tweens do
        local changed_props = nil
        local vals = styled[inst]
        if not vals then
            style_tweens[inst] = nil
            continue
        end
        for k, tr in map do
            local next_v
            local done = false
            if tr.waiting then
                tr.waited = G.style_f32(tr.waited + delta)
                if tr.waited >= tr.delay then
                    tr.waiting = false
                end
                next_v = tr.from
            else
                tr.elapsed = G.style_f32(tr.elapsed + delta)
                if tr.dur <= 0 or tr.elapsed >= tr.dur then
                    tr.progress = 1.0
                    next_v = tr.to
                    done = true
                else
                    if not ts_svc then ts_svc = svc("TweenService") end
                    local alpha = G.style_f32(tr.elapsed / tr.dur)
                    local eased = ts_svc:GetValue(alpha, tr.style, tr.dir)
                    tr.progress = eased
                    next_v = lerp_styled(tr.from, tr.to, eased)
                end
            end
            local ok_eq, same = pcall(eq_val, vals[k], next_v)
            if not (ok_eq and same) then
                vals[k] = next_v
                if pseudo_owner[inst] then pcall(set_prop, inst, k, next_v) end
                if not sync_si then sync_si, sync_sk, sync_sv = {}, {}, {} end
                table.insert(sync_si, inst)
                table.insert(sync_sk, k)
                table.insert(sync_sv, next_v)
                if not changed_props then changed_props = {} end
                table.insert(changed_props, k)
            end
            if done then
                map[k] = nil
            end
        end
        if changed_props then
            if defer_style_sigs then
                table.insert(pending_style_sigs, { inst, changed_props })
            else
                fire(inst, "StyledPropertiesChanged")
                for _, k in changed_props do
                    fire(inst, "StyledProp:" .. k)
                end
            end
        end
        if next(map) == nil then
            style_tweens[inst] = nil
        end
    end
    if sync_si then
        G.style_sync_overlay(sync_si, sync_sk, sync_sv, nil, nil)
    end
end
__rs_get_styled_signal = function(self, prop)
    return G.styled_prop_signal(self, prop)
end
local function tween_running(tw)
    return tw ~= nil
end
local function is_default_prop(inst, k, cur)
    local cn = inst.ClassName
    local cd = step_styles_defaults[cn]
    if cd == nil then
        local ok_n, dummy = pcall(Instance.new, cn)
        cd = ok_n and { _inst = dummy } or false
        step_styles_defaults[cn] = cd
    end
    if not cd then return false end
    local dv = cd[k]
    if dv == nil then
        local ok_d, v = pcall(get_prop, cd._inst, k)
        dv = ok_d and { v } or false
        cd[k] = dv
    end
    if not dv then return false end
    local ok_eq, eq = pcall(eq_val, cur, dv[1])
    return ok_eq and eq
end
local function style_watch_roots(links)
    local tree_roots, sheet_roots = {}, {}
    for link in links do
        table.insert(tree_roots, link)
        if link.Parent and not hidden_plugin_gui(link) then
            table.insert(tree_roots, link.Parent)
        end
    end
    for sheet in watched_sheets do table.insert(sheet_roots, sheet) end
    return tree_roots, sheet_roots
end
local function same_list(a, b)
    if #a ~= #b then return false end
    for i, v in a do
        if b[i] ~= v then return false end
    end
    return true
end
local function get_or_make_pseudo(parent, key)
    local map = pseudo_kids[parent]
    local pk = map and map[key]
    local cls, pname = string.match(key, "^([^#]+)#(.+)$")
    if not cls then cls = key end
    if pk then
        if pname then return pk end
        local ok_p, pp = pcall(get_parent, pk)
        if ok_p and pp == parent then return pk end
        map[key] = nil
    end
    if not pname then
        local existing = parent:FindFirstChildOfClass(cls)
        if existing then return existing end
    end
    local ok_n, inst = pcall(Instance.new, cls)
    if not ok_n or not inst then return nil end
    pcall(function()
        inst.Name = pname or ("__rs_pseudo_" .. cls)
        inst.Archivable = false
        if not pname then
            inst.Parent = parent
        end
    end)
    pseudo_kids[parent] = pseudo_kids[parent] or {}
    pseudo_kids[parent][key] = inst
    pseudo_owner[inst] = { parent, key }
    return inst
end
local function inst_has_active_styles(inst)
    if styled[inst] or pseudo_kids[inst] then return true end
    if active_links then
        for _, al in active_links do
            if inst == al.root or inst:IsDescendantOf(al.root) then return true end
        end
    end
    return false
end
__rs_get_styled = function(self, prop, selector)
    if type(prop) ~= "string" then error("Argument 1 missing or nil", 0) end
    if selector ~= nil then
        if type(selector) ~= "string" then selector = tostring(selector) end
        local kind, cls, pname, err = G.style_pseudo_target(self, inst_has_active_styles(self), selector)
        if err then error(err, 0) end
        if kind == "pseudo" then
            local key = pname and (cls .. "#" .. pname) or cls
            local map = pseudo_kids[self]
            local pk = map and map[key]
            if not pk then
                error("GetStyled: Selector segment '" .. key .. "' not found (pseudo-instance does not exist)", 0)
            end
            if prop == "Name" or prop == "Parent" or prop == "ClassName" then
                error("GetStyled(): Property " .. prop .. " does not support styling", 0)
            end
            if not G.style_member_kind(cls, prop) then
                error("GetStyled: Property '" .. prop .. "' not found on class '" .. cls .. "'", 0)
            end
            return pk[prop]
        end
    end
    local ok, own_val = pcall(get_prop, self, prop)
    if not ok then
        local msg = tostring(own_val)
        local m, cap = string.match(msg, "The current thread cannot read '([^']+)' %(lacking capability ([^)]+)%)")
        if m and cap then
            error("The current thread cannot call GetStyled() on '" .. m .. "' (lacking capability " .. cap .. ")", 0)
        end
        error(string.format("GetStyled(): No such property named `%s`", prop), 0)
    end
    if not G.style_member_kind(self.ClassName, prop) then
        error(string.format("GetStyled(): No such property named `%s`", prop), 0)
    end
    if prop == "Parent" then
        return nil
    end
    local map = styled[self]
    if map then
        -- If script explicitly set own property to a non-default value, own wins in GetStyled().
        local canon = G.style_prop_target(self.ClassName, prop) or prop
        local sv = map[canon]
        if sv ~= nil then
            local ok_c, own_canon = pcall(get_prop, self, canon)
            if not ok_c or is_default_prop(self, canon, own_canon) then
                if prop == "BackgroundColor" and canon == "BackgroundColor3" then
                    return BrickColor.new(sv)
                elseif prop == "TextColor" and canon == "TextColor3" then
                    return BrickColor.new(sv)
                elseif prop == "Font" and canon == "FontFace" then
                    local enum_f = G.style_font_to_enum(sv)
                    return if enum_f ~= nil then enum_f else own_val
                end
                return sv
            end
        end
    end
    return own_val
end
-- A link's want for one instance: the properties of the rules it matches
-- (as a node and as a pseudo child), in sheet order (Priority, then
-- position; later wins), "$token"s resolved from the sheets.
local function set_want(c, inst)
    local mm = c.mm
    local a, b = c.node_rules[inst], c.pk_rules[inst]
    local list = a or b
    if a and b then
        list = table.clone(a)
        table.move(b, 1, #b, #list + 1, list)
    end
    if not list then
        c.want[inst], c.want_tr[inst] = nil, nil
        return
    end
    local rules, rank, tok, sheets = mm.rules, mm.rank, mm.tok, mm.sheets
    if #list > 1 then
        if list == a or list == b then list = table.clone(list) end
        table.sort(list, function(x, y) return rank[x] < rank[y] end)
    end
    local t, ttr
    for _, seq in list do
        local r = rules[seq].rule
        local props = rule_props[r]
        if props and next(props) then
            local tr = rule_trans[r]
            local def_tr = tr and tr["*"]
            local cls = inst.ClassName
            for k, v in props do
                local tk = G.style_prop_target(cls, k)
                if not tk then continue end
                local val = v
                if type(v) == "string" and string.find(v, "$", 1, true) then
                    val = tok[v]
                    if val == nil then
                        val = resolve_token(v, sheets)
                        tok[v] = val
                    end
                end
                if val ~= nil then
                    local ok_cast, ck, cval = G.style_cast_prop(inst, k, val)
                    if ok_cast then
                        if not t then t = {} end
                        t[ck] = cval
                        local tw = (tr and tr[k]) or (tr and tr[ck]) or def_tr
                        if tw then
                            if not ttr then ttr = {} end
                            ttr[ck] = tw
                        elseif ttr then
                            ttr[ck] = nil
                        end
                    elseif ck ~= nil then
                        log("warn", "Failed to apply StyleRule property '" .. k .. "' from '" .. r.Name .. "': " .. tostring(ck))
                    end
                end
            end
        end
    end
    c.want[inst], c.want_tr[inst] = t, ttr
end
-- A link that stops running: what it wanted is merged again without it.
local function drop_link(c, cand, released)
    for inst in c.want do cand[inst] = true end
    for host, map in c.pseudo do
        for cls in map do table.insert(released, { host, cls }) end
    end
end
local query_active_prev = setmetatable({}, { __mode = "k" })
local empty_queries = {}
local function check_one_sel_err(r)
    local err = G.style_selector_error(r)
    local prev = rule_sel_err_cache[r]
    if prev ~= nil and prev ~= err then
        fire(r, "Changed", "SelectorError")
        fire(r, "Changed:SelectorError")
    end
    rule_sel_err_cache[r] = err
end
local function flush_sel_err()
    if sel_err_all then
        sel_err_all = false
        table.clear(sel_err_dirty)
        for r in tracked.StyleRule do
            check_one_sel_err(r)
        end
    elseif next(sel_err_dirty) ~= nil then
        for r in sel_err_dirty do
            if tracked.StyleRule[r] then
                check_one_sel_err(r)
            end
        end
        table.clear(sel_err_dirty)
    end
end
function step_styles(style_rev, w, h, hover_sig)
    -- Build active StyleQuery map only when at least one StyleQuery exists.
    local active_queries = empty_queries
    if next(tracked.StyleQuery) ~= nil then
        active_queries = {}
        for q in tracked.StyleQuery do
            local act = get["StyleQuery.IsActive"](q)
            local prev = query_active_prev[q]
            if prev ~= nil and prev ~= act then
                fire(q, "Changed", "IsActive")
                fire(q, "Changed:IsActive")
                styles_dirty = true
            end
            query_active_prev[q] = act
            if act then
                local p = q.Parent
                if p then
                    local m = active_queries[p]
                    if not m then m = {} active_queries[p] = m end
                    m[q.Name] = true
                end
            end
        end
    end
    local need = styles_dirty
        or w ~= last_style_w
        or h ~= last_style_h
        or (styles_need_hover and hover_sig ~= last_hover_sig)
    -- Fast idle return before touching StyleRule errors, links, or the DOM journal.
    if not need and style_rev == last_style_rev then
        flush_sel_err()
        return
    end
    -- Roots whose matches may have changed since the last restyle, each
    -- with the instances under it that changed (`true`: all of them).
    local dirty_roots, dirty_all = {}, false
    local function note_dirty(changed, dr)
        if changed then links_dirty = true end
        if dr == true then dirty_all = true elseif dr then dirty_roots = dr end
    end
    local watch_changed = false
    if style_rev ~= last_style_rev then
        local changed, sc, dr, sr_all, sr_list = G.style_watch_changed()
        watch_changed = changed
        if sc then sheets_dirty = true end
        if sr_all then
            sel_err_all = true
        elseif sr_list then
            for _, r in sr_list do sel_err_dirty[r] = true end
        end
        note_dirty(changed, dr)
    end
    flush_sel_err()
    local links = tracked.StyleLink
    if next(links) == nil and next(styled) == nil then
        if next(watched_sheets) or next(match_cache) then
            table.clear(watched_sheets)
            table.clear(sheet_cache)
            table.clear(match_cache)
            table.clear(merged)
            table.clear(merged_tr)
            table.clear(last_ran)
            watched_tree, watched_sheet_list = {}, {}
            G.style_watch_reset({}, {})
        end
        active_links = nil
        styles_dirty = false
        sheets_dirty = false
        last_style_rev = style_rev
        return
    end
    if not need and not watch_changed then
        last_style_rev = style_rev
        G.style_props_discard()
        return
    end
    -- Scripts' writes to the properties the sheets set (an override, or a
    -- reset to the class default that hands the property back), seen the
    -- pass they happen; the sheets' own transitions don't count.
    if names_gen ~= props_gen then
        names_gen = props_gen
        local seen, list = {}, {}
        for _, p in rule_props do
            for k in p do
                if not seen[k] then seen[k] = true table.insert(list, k) end
            end
        end
        G.style_prop_names(list)
    end
    -- Clear journal (separate styled storage is unaffected by direct writes).
    G.style_props_discard()
    -- (style_watch_reset again: sheets' rules or every root may have changed)
    local rewatch = sheets_dirty or dirty_all
    if sheets_dirty then
        table.clear(sheet_cache)
        for _, c in match_cache do c.stale = true end
        sheets_dirty = false
        links_dirty = true
    end
    if w ~= last_style_w or h ~= last_style_h then dirty_all = true end
    if dirty_all then links_dirty = true end
    styles_dirty = false
    last_style_rev, last_style_w, last_style_h, last_hover_sig = style_rev, w, h, hover_sig
    styles_need_hover = false
    -- Rules per sheet, cached across restyles until a sheet/rule/derive/query changes.
    local function sheet_rules(sheet)
        local mm = sheet_cache[sheet]
        if mm then return mm end
        local rules, sheets = {}, {}
        G.profile_step(3, collect_rules, sheet, rules, sheets, {})
        local anchored = false
        local rule_idx = {}
        for i, e in rules do
            local r = e.rule
            rule_idx[r] = i
            e.seq = i
            e.sel = r.Selector or ""
            e.query = r:FindFirstAncestorWhichIsA("StyleQuery")
            e.priority = r.Priority
            if e.parent == nil and e.sel ~= "" and G.style_selector_anchored(e.sel) then
                anchored = true
            end
        end
        for _, e in rules do
            if e.parent then e.parent_idx = rule_idx[e.parent] end
        end
        local order = table.clone(rules)
        table.sort(order, function(a, b)
            if a.priority ~= b.priority then return a.priority < b.priority end
            return a.seq < b.seq
        end)
        local rank = table.create(#rules)
        for i, e in order do rank[e.seq] = i end
        -- The matcher's view of each rule, shared by every link to this sheet;
        -- `active` / `emit` are refreshed when queries or properties change.
        local specs = table.create(#rules)
        for i, e in rules do
            specs[i] = { sel = e.sel, parent = e.parent_idx, active = true, emit = false }
        end
        local has_query = false
        for _, e in rules do if e.query then has_query = true end end
        mm = { rules = rules, sheets = sheets, anchored = anchored, order = order, rank = rank, specs = specs, tok = {}, has_query = has_query }
        sheet_cache[sheet] = mm
        return mm
    end
    -- A link is redundant when another link to the same sheet styles the
    -- same parent or an ancestor: that pass matches this subtree too and
    -- sets the same values (unless a top-level selector is anchored to the
    -- root with ">" or "&"). Worked out again only when links, the trees
    -- they are in or the sheets changed.
    local links_redone = links_dirty or not active_links
    if links_redone then
        links_dirty = false
        G.profile_step(11, function()
        local list = {}
        for link in links do
            if not hidden_plugin_gui(link) then table.insert(list, link) end
        end
        active_links = G.style_links(list)
        for _, a in active_links do
            a.skip = a.covered and not sheet_rules(a.sheet).anchored
        end
        end)
    end
    local focused_list = {}
    if focused then table.insert(focused_list, focused) end
    if selected then table.insert(focused_list, selected) end
    if gs_state.selected_core then table.insert(focused_list, gs_state.selected_core) end
    local spec_key = props_gen .. ":" .. query_gen .. ":" .. w .. "x" .. h .. ":" .. tostring(get["GuiService.ReducedMotionEnabled"]())
    local cand = {} -- instances whose merged want may have changed
    local released = {} -- { host, ClassName } pseudo children a link stopped wanting
    local ran, ran_set = {}, {}
    table.clear(watched_sheets)
    G.profile_step(6, function()
    for _, al in active_links do
        local sheet, root = al.sheet, al.root
        local mm = sheet_rules(sheet)
        for _, item in mm.sheets do watched_sheets[item] = true end
        if not al.skip and not ran_set[al.link] then
            table.insert(ran, al.link)
            ran_set[al.link] = true
            if mm.spec_key ~= spec_key or mm.has_query then
                mm.spec_key = spec_key
                local changed = false
                local specs = mm.specs
                for i, e in mm.rules do
                    local s = specs[i]
                    local q = e.query
                    local active = not q or get["StyleQuery.IsActive"](q)
                    local props = rule_props[e.rule]
                    local emit = props ~= nil and next(props) ~= nil
                    if s.active ~= active or s.emit ~= emit then
                        s.active, s.emit, changed = active, emit, true
                    end
                end
                if changed then mm.spec_gen = (mm.spec_gen or 0) + 1 end
            end
            local c = match_cache[al.link]
            if dirty_all or not c or c.stale or c.root ~= root or c.mm ~= mm or c.spec_gen ~= mm.spec_gen then
                if c then drop_link(c, cand, released) end
                c = {
                    state = G.style_match_new(), root = root, mm = mm, spec_gen = mm.spec_gen, props_gen = props_gen,
                    node_rules = {}, pk_rules = {}, pseudo = {}, want = {}, want_tr = {},
                }
                match_cache[al.link] = c
            end
            local tops = dirty_roots[root]
            if tops then
                -- A pseudo child the sheet made, destroyed or moved away: made again.
                for _, t in tops do
                    local own = pseudo_owner[t]
                    local map = own and c.pseudo[own[1]]
                    if map and map[own[2]] == t then
                        local ok_p, pp = pcall(get_parent, t)
                        if not (ok_p and pp == own[1]) then
                            local rl = c.pk_rules[t]
                            c.pk_rules[t] = nil
                            set_want(c, t)
                            cand[t] = true
                            local pk = get_or_make_pseudo(own[1], own[2])
                            map[own[2]] = pk
                            if pk then
                                c.pk_rules[pk] = rl
                                set_want(c, pk)
                                cand[pk] = true
                            end
                        end
                    end
                end
            end
            local ch_i, ch_r, ph_h, ph_c, ph_r, nh = G.style_match_update(c.state, root, mm.specs, focused_list, tops, active_queries)
            c.need_hover = nh
            if nh then styles_need_hover = true end
            for i, inst in ch_i do
                c.node_rules[inst] = ch_r[i] or nil
                set_want(c, inst)
                cand[inst] = true
            end
            if ph_h[1] then
                G.profile_step(10, function()
                for i, host in ph_h do
                    local cls, rl = ph_c[i], ph_r[i]
                    local map = c.pseudo[host]
                    local pk = map and map[cls]
                    if rl then
                        if not pk then
                            pk = get_or_make_pseudo(host, cls)
                            if pk then
                                if not map then map = {} c.pseudo[host] = map end
                                map[cls] = pk
                            end
                        end
                    elseif map then
                        map[cls] = nil
                        if next(map) == nil then c.pseudo[host] = nil end
                        table.insert(released, { host, cls })
                    end
                    if pk then
                        c.pk_rules[pk] = rl or nil
                        set_want(c, pk)
                        cand[pk] = true
                    end
                end
                end)
            end
            if c.props_gen ~= props_gen then
                -- Rule properties or transitions changed: every want again.
                c.props_gen = props_gen
                for inst in c.want do cand[inst] = true end
                table.clear(c.want)
                table.clear(c.want_tr)
                for inst in c.node_rules do set_want(c, inst) end
                for pk in c.pk_rules do set_want(c, pk) end
                for inst in c.want do cand[inst] = true end
            end
        end
    end
    for _, link in last_ran do
        if not ran_set[link] then
            local c = match_cache[link]
            if c then
                drop_link(c, cand, released)
                match_cache[link] = nil
            end
        end
    end
    if not same_list(ran, last_ran) then
        -- Another link order merges differently: every want again.
        for _, link in ran do
            for inst in match_cache[link].want do cand[inst] = true end
        end
        for inst in merged do cand[inst] = true end
    end
    last_ran = ran
    for inst in pending_dirty do cand[inst] = true end
    if pending_all then
        for inst in merged do cand[inst] = true end
        for inst in styled do cand[inst] = true end
    end
    for inst in cand do
        local m, mtr
        for _, link in ran do
            local c = match_cache[link]
            local p = c.want[inst]
            if p then
                if not m then m = {} end
                local ptr = c.want_tr[inst]
                for k, v in p do
                    m[k] = v
                    local tw = ptr and ptr[k]
                    if tw then
                        if not mtr then mtr = {} end
                        mtr[k] = tw
                    elseif mtr then
                        mtr[k] = nil
                    end
                end
            end
        end
        merged[inst], merged_tr[inst] = m, mtr
    end
    end)
    -- Apply, remembering originals; restore what nothing sets any more.
    -- Apply into separate per-instance styled value table (never mutating own DOM properties
    -- on normal instances, so Changed / GetPropertyChangedSignal do not fire; pseudo-children
    -- receive direct writes so layout/rendering sees them).
    local sync_si, sync_sk, sync_sv
    local sync_di, sync_dk
    G.profile_step(8, function()
    for inst in cand do
        local props = merged[inst]
        local vals = styled[inst]
        local last = style_targets[inst]
        local inst_tr = merged_tr[inst]
        local is_pseudo = pseudo_owner[inst] ~= nil
        local changed_props = nil
        if props then
            if not vals then vals = {} styled[inst] = vals end
            if not last then last = {} style_targets[inst] = last end
            for k, val in props do
                local prev_target = last[k]
                local ok_eq, same_target = false, false
                if prev_target ~= nil then
                    ok_eq, same_target = pcall(eq_val, prev_target, val)
                end
                if not (ok_eq and same_target) then
                    last[k] = val
                    local tw = inst_tr and inst_tr[k]
                    local prev_styled = vals[k]
                    if prev_styled == nil then
                        local ok_c, cur = pcall(get_prop, inst, k)
                        if ok_c then prev_styled = cur end
                    end
                    local next_v = val
                    if tw and prev_styled ~= nil then
                        next_v = start_style_transition(inst, tw, k, prev_styled, val)
                    else
                        local ts = style_tweens[inst]
                        if ts then ts[k] = nil end
                    end
                    local ok_veq, same_v = false, false
                    if prev_styled ~= nil then
                        ok_veq, same_v = pcall(eq_val, prev_styled, next_v)
                    end
                    vals[k] = next_v
                    if is_pseudo then pcall(set_prop, inst, k, next_v) end
                    if not sync_si then sync_si, sync_sk, sync_sv = {}, {}, {} end
                    table.insert(sync_si, inst)
                    table.insert(sync_sk, k)
                    table.insert(sync_sv, next_v)
                    if not (ok_veq and same_v) then
                        if not changed_props then changed_props = {} end
                        table.insert(changed_props, k)
                    end
                end
            end
        end
        if vals then
            for k, prev_v in vals do
                if not props or props[k] == nil then
                    local ts = style_tweens[inst]
                    if ts then ts[k] = nil end
                    vals[k] = nil
                    if last then last[k] = nil end
                    if not sync_di then sync_di, sync_dk = {}, {} end
                    table.insert(sync_di, inst)
                    table.insert(sync_dk, k)
                    local ok_c, own_v = pcall(get_prop, inst, k)
                    if is_pseudo and inst.Parent then
                        local cd = step_styles_defaults[inst.ClassName]
                        if cd and cd[k] then pcall(set_prop, inst, k, cd[k][1]) end
                    end
                    local ok_eq, same = false, false
                    if ok_c then
                        ok_eq, same = pcall(eq_val, prev_v, own_v)
                    end
                    if not (ok_eq and same) then
                        if not changed_props then changed_props = {} end
                        table.insert(changed_props, k)
                    end
                end
            end
            if next(vals) == nil then
                styled[inst] = nil
                style_targets[inst] = nil
            end
        end
        -- Fire StyledPropertiesChanged on every restyled instance, then individual signals.
        if defer_style_sigs then
            table.insert(pending_style_sigs, { inst, changed_props })
        else
            fire(inst, "StyledPropertiesChanged")
            if changed_props then
                for _, k in changed_props do
                    fire(inst, "StyledProp:" .. k)
                end
            end
        end
    end
    end)
    -- Pseudo-children no link wants any more.
    for _, pr in released do
        local host, cls = pr[1], pr[2]
        local kept = false
        for _, link in ran do
            local map = match_cache[link].pseudo[host]
            if map and map[cls] then
                kept = true
                break
            end
        end
        local map = pseudo_kids[host]
        local pk = map and map[cls]
        if pk and not kept then
            pcall(destroy_inst, pk)
            map[cls] = nil
            styled[pk] = nil
            style_targets[pk] = nil
            merged[pk], merged_tr[pk] = nil, nil
            if not sync_di then sync_di, sync_dk = {}, {} end
            table.insert(sync_di, pk)
            table.insert(sync_dk, "")
            if next(map) == nil then pseudo_kids[host] = nil end
        end
    end
    if sync_si or sync_di then
        G.style_sync_overlay(sync_si, sync_sk, sync_sv, sync_di, sync_dk)
    end
    G.style_props_discard()
    table.clear(pending_dirty)
    pending_all = false
    for sheet in sheet_cache do
        if not watched_sheets[sheet] then sheet_cache[sheet] = nil end
    end
    -- (the sheets' own marks from this restyle, pseudo children made, are
    -- read by the next pass like any other; members joining a root are
    -- added by style_watch_changed)
    if links_redone or rewatch then
        local tree_roots, sheet_roots = style_watch_roots(links)
        if rewatch or not (same_list(tree_roots, watched_tree) and same_list(sheet_roots, watched_sheet_list)) then
            watched_tree, watched_sheet_list = tree_roots, sheet_roots
            G.style_watch_reset(tree_roots, sheet_roots)
        end
    end
end
-- Styles again after the frame's scripts, before it is drawn: what they
-- built or changed this frame shows styled in the same frame (a list's new
-- rows flashed in their class defaults for one frame otherwise).
function M.restyle(dt)
    if not tracking then start_tracking() end
    defer_style_sigs = G.is_client() and not G.is_edit()
    if dt and dt > 0 then
        step_style_transitions(dt)
    end
    local _, style_rev, vw, vh, hover_sig = G.style_state()
    G.profile_step(2, step_styles, style_rev, vw, vh, hover_sig)
    defer_style_sigs = false
end
function M.flush_style_signals()
    if #pending_style_sigs == 0 then return end
    local list = pending_style_sigs
    pending_style_sigs = {}
    for _, entry in list do
        local inst, changed_props = entry[1], entry[2]
        fire(inst, "StyledPropertiesChanged")
        if changed_props then
            for _, k in changed_props do
                fire(inst, "StyledProp:" .. k)
            end
        end
    end
end
function M._step_style_transitions(dt)
    step_style_transitions(dt)
    return next(style_tweens) ~= nil
end
function prune_styles()
    G.drop_gone(merged, merged_tr, pending_dirty)
end
end

---------------------------------------------------------- ParticleEmitter2D
-- Emit(n) adds n particles now, Clear() removes them (drawn by
-- src/gui_fx.rs, which also runs Rate).
methods["ParticleEmitter2D.Emit"] = function(self, n)
    n = n == nil and 16 or tonumber(n)
    if n == nil then error("Unable to cast value to int", 0) end
    if n >= 1 then G.p2d(self, math.floor(n)) end
end
methods["ParticleEmitter2D.Clear"] = function(self) G.p2d(self, 0) end

-------------------------------------------------------- Input action system
-- InputContext (Enabled, Priority, Sink) > InputAction (Type, Enabled) >
-- InputBinding (KeyCode or Up/Down/Left/Right/Forward/Backward, modifiers,
-- Scale, or a GuiButton held down: UIButton, UIModifier). An action's state
-- starts at its type's zero; Bool actions fire Pressed / Released, every
-- change fires StateChanged(state).
-- Strong (pruned in prune() when an action is destroyed): inst_value interns
-- userdata in a weak-value table, so with __mode = "k" an action no script
-- held a reference to lost its state at the next collection. A held key
-- read back as nothing (a car game looks its actions up by name each step:
-- the throttle cut out while W was still down).
local action_state = {}
-- The context and GUI membership a held press was fired under.
local action_press = {}
local action_type = setmetatable({}, { __mode = "k" })
local function zero_of(t)
    if t == Enum.InputActionType.Bool then return false end
    if t == Enum.InputActionType.Direction1D then return 0 end
    if t == Enum.InputActionType.Direction2D then return Vector2.zero end
    if t == Enum.InputActionType.Direction3D then return Vector3.zero end
    if t == Enum.InputActionType.ViewportPosition then return Vector2.new(-1, -1) end
    return false
end
local function state_of(a)
    local s = action_state[a]
    if s == nil then return zero_of(a.Type) end
    return s
end
local function action_live(a)
    if not a.Enabled then return false end
    local p = a.Parent
    while p ~= nil do
        if isa(p, "InputContext") then
            return p.Enabled and not G.is_destroyed(p)
        end
        p = p.Parent
    end
    return a:IsDescendantOf(game)
end
local function under_gui(a)
    local p = a.Parent
    while p ~= nil do
        if isa(p, "InputContext") then
            return p:FindFirstAncestorWhichIsA("BasePlayerGui") ~= nil
        end
        p = p.Parent
    end
    return false
end

local function set_state(a, v)
    local old = state_of(a)
    if old == v then return end
    action_state[a] = v
    if a.Type == Enum.InputActionType.Bool then
        fire(a, v and "Pressed" or "Released")
    end
    fire(a, "StateChanged", v)
end
methods["InputAction.GetState"] = function(a)
    local r = action_press[a]
    local c = a.Parent
    while c ~= nil and not isa(c, "InputContext") do c = c.Parent end
    if not action_live(a) or (r and (c ~= r.ctx or under_gui(a) ~= r.gui)) then return zero_of(a.Type) end
    return state_of(a)
end
-- Server Authority (input_stream.rs): "input actions that are under a
-- player node are replicated from the client to the server" (Roblox's
-- docs). The client's actions under its Player with a state of their own,
-- out; the server's copy of one takes the client's state, in (firing its
-- Pressed / Released / StateChanged on a change: estimate).
__rs_ias_owned_states = function()
    local lp = game:GetService("Players").LocalPlayer
    local out = {}
    if lp == nil then return out end
    for a in action_state do
        if a.Parent ~= nil and a:IsDescendantOf(lp) then
            table.insert(out, { a, methods["InputAction.GetState"](a) })
        end
    end
    return out
end
__rs_ias_set_remote_state = function(a, v)
    if a.Parent == nil or not a:IsDescendantOf(game:GetService("Players")) then return end
    set_state(a, v)
end
local function fire_action(a, v, who)
    if v == nil then error("Argument 1 missing or nil", 0) end
    local t = a.Type
    local want, ok
    if t == Enum.InputActionType.Bool then
        want, ok = "bool", type(v) == "boolean"
    elseif t == Enum.InputActionType.Direction1D then
        want, ok = "number", type(v) == "number"
        if ok then v = f32(v) end
    elseif t == Enum.InputActionType.Direction2D or t == Enum.InputActionType.ViewportPosition then
        want, ok = "Vector2", typeof(v) == "Vector2"
    else
        want, ok = "Vector3", typeof(v) == "Vector3"
    end
    if not ok then
        error(who .. ":Fire() on InputActionType." .. t.Name .. " should be called with a " .. want .. " state", 0)
    end
    if not action_live(a) then return end
    local c = a.Parent
    while c ~= nil and not isa(c, "InputContext") do c = c.Parent end
    action_press[a] = v ~= zero_of(a.Type) and { ctx = c, gui = under_gui(a) } or nil
    set_state(a, v)
end
methods["InputAction.Fire"] = function(a, v) fire_action(a, v, "Action") end
methods["InputBinding.Fire"] = function(b, v)
    if b.Type ~= Enum.InputBindingType.Scriptable then
        error("InputBinding:Fire() can only be called when Type is Scriptable", 0)
    end
    local a = b.Parent
    while a ~= nil and not isa(a, "InputAction") do a = a.Parent end
    if a ~= nil then fire_action(a, v, "InputBinding") end
end
-- Type changes reset the state to the new type's zero (Released first when
-- a Bool action takes over from a non-zero state).
set["InputAction.Type"] = function(a, _, v)
    local before_t = a.Type
    local before = state_of(a)
    if typeof(v) ~= "EnumItem" then return false end
    if v == before_t then return false end
    __rs_set_raw(a, "Type", v)
    action_state[a] = nil
    local z = zero_of(v)
    if before ~= z then
        if v == Enum.InputActionType.Bool and before ~= zero_of(before_t) then fire(a, "Released") end
        fire(a, "StateChanged", z)
    end
    return true
end
local function reset(a)
    local z = zero_of(a.Type)
    if state_of(a) ~= z then set_state(a, z) end
end
set["InputAction.Enabled"] = function(a, _, v)
    if v == false then reset(a) end
    return false
end
set["InputContext.Enabled"] = function(ctx, _, v)
    if v == false then
        for _, a in ctx:GetChildren() do
            if a:IsA("InputAction") then reset(a) end
        end
    end
    return false
end
local last_device = "Keyboard"
local function binding_device(b)
    local k = b.KeyCode
    if k ~= KEY_NONE and k.Name:find("^Button") or k.Name:find("^Thumbstick") or k.Name:find("^DPad") then return "Gamepad" end
    return "Keyboard"
end
get["InputAction.PreferredBinding"] = function(a)
    local first
    for _, b in a:GetChildren() do
        if b:IsA("InputBinding") then
            first = first or b
            if binding_device(b) == last_device then return b end
        end
    end
    return first
end
get["InputActionLabel.ResolvedText"] = function() return "" end
get["InputActionLabel.ResolvedImageContent"] = function() return Content.none end
-- Held keys / buttons per binding, for the action's value (GuiButtons
-- held down by the pointer are keyed by the instance).
local held = {}
local pad_values = {}
local sticks = {}
local function mods_ok(b)
    local uis = svc("UserInputService")
    for _, m in { b.PrimaryModifier, b.SecondaryModifier } do
        if m ~= KEY_NONE and not uis:IsKeyDown(m) then return false end
    end
    return true
end
local function binding_value(a, b)
    local t = a.Type
    local s = b.Scale
    local function h(k) return k ~= KEY_NONE and held[k] == true end
    if t == Enum.InputActionType.Bool then
        -- UIButton: "a GuiButton press/release" (create.roblox.com/docs/input/
        -- input-action-system). UIModifier as a second button held with it,
        -- like PrimaryModifier for keys, is an estimate (the docs don't say).
        return (h(b.KeyCode) and mods_ok(b)) or (h(b.UIButton) and (b.UIModifier == nil or h(b.UIModifier)))
    elseif t == Enum.InputActionType.Direction1D then
        local v = 0
        if h(b.KeyCode) then v = 1 end
        if h(b.Up) then v += 1 end
        if h(b.Down) then v -= 1 end
        return v * s
    elseif t == Enum.InputActionType.Direction2D then
        local v = Vector2.new((h(b.Right) and 1 or 0) - (h(b.Left) and 1 or 0), (h(b.Up) and 1 or 0) - (h(b.Down) and 1 or 0))
        local stick = sticks[b.KeyCode]
        if stick and stick.Magnitude > b.Deadzone.Min then
            local range = b.Deadzone.Max - b.Deadzone.Min
            local magnitude = if range > 0 then math.min(1, (stick.Magnitude - b.Deadzone.Min) / range) else 1
            v += stick.Unit * magnitude ^ b.ResponseCurve
        end
        if b.ClampMagnitudeToOne and v.Magnitude > 1 then v = v.Unit end
        return v * b.Vector2Scale * s
    elseif t == Enum.InputActionType.Direction3D then
        local v = Vector3.new((h(b.Right) and 1 or 0) - (h(b.Left) and 1 or 0), (h(b.Up) and 1 or 0) - (h(b.Down) and 1 or 0),
            (h(b.Backward) and 1 or 0) - (h(b.Forward) and 1 or 0))
        if b.ClampMagnitudeToOne and v.Magnitude > 1 then v = v.Unit end
        return v * b.Vector3Scale * s
    end
    return nil
end
local function binding_uses(b, key)
    if b.Type == Enum.InputBindingType.Scriptable then return false end
    if typeof(key) == "Instance" then return b.UIButton == key or b.UIModifier == key end
    for _, k in { b.KeyCode, b.Up, b.Down, b.Left, b.Right, b.Forward, b.Backward } do
        if k == key then return true end
    end
    return false
end
-- This frame's mouse motion and wheel input, added to held keys and sticks.
local analog = setmetatable({}, { __mode = "k" })
local function keys_value(a)
    local t = a.Type
    local value = zero_of(t)
    if t == Enum.InputActionType.ViewportPosition then return value end
    for _, b in a:GetChildren() do
        if b:IsA("InputBinding") and b.Type ~= Enum.InputBindingType.Scriptable then
            local v = binding_value(a, b)
            if t == Enum.InputActionType.Bool then
                value = value or v
            elseif v ~= nil then
                value += v
            end
        end
    end
    return value
end
-- Re-evaluate an action on a relevant input change, keeping other held bindings.
local function actions_input(key, down)
    held[key] = down or nil
    local ctxs = {}
    for c in tracked.InputContext do
        if c.Enabled and c:IsDescendantOf(game) then table.insert(ctxs, c) end
    end
    table.sort(ctxs, function(a, b) return a.Priority > b.Priority end)
    for _, ctx in ctxs do
        local took = false
        for _, a in ctx:GetChildren() do
            if a:IsA("InputAction") and a.Enabled and a.Type ~= Enum.InputActionType.ViewportPosition then
                for _, b in a:GetChildren() do
                    if b:IsA("InputBinding") and binding_uses(b, key) then
                        local value = keys_value(a)
                        if analog[a] ~= nil then value += analog[a] end
                        set_state(a, value)
                        took = true
                        break
                    end
                end
            end
        end
        if took and ctx.Sink then return true end
    end
    return false
end

local function gamepad_input(state, pad, key, x, y)
    local kc = Enum.KeyCode[key]
    if not kc then return end
    local values = pad_values[pad]
    if not values then
        values = {}
        pad_values[pad] = values
    end
    if key == "Thumbstick1" or key == "Thumbstick2" then
        local stick = Vector2.new(x, y)
        values[kc] = if stick == Vector2.zero then nil else stick
        local strongest = Vector2.zero
        for _, other in pad_values do
            if other[kc] and other[kc].Magnitude > strongest.Magnitude then strongest = other[kc] end
        end
        sticks[kc] = strongest
        actions_input(kc, false)
    elseif state == "Begin" or state == "End" then
        values[kc] = state == "Begin" or nil
        local down = false
        for _, other in pad_values do
            if other[kc] then down = true; break end
        end
        actions_input(kc, down)
    end
end
-- The analog key codes (measured in Studio 0.747 with a real mouse,
-- checks/humanoid-physics/feel/traces/studio-ias.log): a binding on
-- MouseDelta gives its action, for the frame the mouse moved in, the raw
-- motion in pixels × Scale × Vector2Scale ÷ that frame's dt (a rate: the
-- PlayerModule multiplies by dt again), and only while the mouse is locked
-- (the motion UserInputService:GetMouseDelta reports); MouseWheel gives
-- 0.5 a notch × Scale ÷ dt; the next frame the action is back at what its
-- keys hold. MousePosition gives a ViewportPosition action the pointer.
local frame_dt = 1 / 60
-- A ViewportPosition action's value is in viewport coordinates (the top
-- of the window is y = 0): the PlayerModule's DynamicThumbstick adds
-- GuiService:GetInsetArea(Enum.ScreenInsets.None).Min to it to get the
-- GUI-coordinate position it compares with AbsolutePositions, and that
-- Min is (0, -58) in Studio's Play (GetInsetArea above).
local function viewport_pos(x, y)
    local inset = (G.is_client() and not G.is_edit()) and 58 or 0
    -- (a simulated device: from its whole screen's corner, notch included)
    local _, _, _, _, l, t = G.device()
    return Vector2.new(x + l, y + inset + t)
end
local function analog_input(kind, x, y)
    local key = Enum.KeyCode[kind]
    for c in tracked.InputContext do
        if c.Enabled and c:IsDescendantOf(game) then
            for _, a in c:GetChildren() do
                if a:IsA("InputAction") and a.Enabled then
                    for _, b in a:GetChildren() do
                        if b:IsA("InputBinding") and b.Type ~= Enum.InputBindingType.Scriptable and b.KeyCode == key then
                            local t = a.Type
                            if kind == "MousePosition" then
                                if t == Enum.InputActionType.ViewportPosition then set_state(a, viewport_pos(x, y)) end
                            elseif t == Enum.InputActionType.Direction2D then
                                analog[a] = (analog[a] or Vector2.zero) + Vector2.new(x, y) * b.Vector2Scale * b.Scale / frame_dt
                                set_state(a, keys_value(a) + analog[a])
                            elseif t == Enum.InputActionType.Direction1D then
                                analog[a] = (analog[a] or 0) + x * b.Scale / frame_dt
                                set_state(a, keys_value(a) + analog[a])
                            end
                        end
                    end
                end
            end
        end
    end
end
-- A new frame of input: last frame's analog input is over.
local function analog_frame(dt)
    if type(dt) == "number" and dt > 0 then frame_dt = dt end
    for a in analog do
        analog[a] = nil
        if a.Parent ~= nil then set_state(a, keys_value(a)) end
    end
end
local mouse_keys = { MouseButton1 = "MouseLeftButton", MouseButton2 = "MouseRightButton", MouseButton3 = "MouseMiddleButton" }
-- A GuiButton pressed (MouseButton1Down) or let go (MouseButton1Up) drives
-- the actions bound to it through UIButton / UIModifier, with the same
-- context Priority and Sink as keys (an estimate: the docs give Sink for
-- KeyCodes only). A press whose button is hidden, destroyed or moved out of
-- the game before it's let go gets no MouseButton1Up: it ends when the left
-- mouse button comes up, or when the button leaves the game (estimates).
local function ui_button_input(btn, down)
    if typeof(btn) ~= "Instance" or (held[btn] == true) == down then return end
    actions_input(btn, down)
end
local function release_ui_buttons(gone_only)
    for k in held do
        if typeof(k) == "Instance" then
            local ok, inside = true, false
            if gone_only then ok, inside = pcall(function() return k:IsDescendantOf(game) end) end
            if not (ok and inside) then actions_input(k, false) end
        end
    end
end
local function step_ui_buttons()
    if next(held) ~= nil then release_ui_buttons(true) end
end

------------------------------------------------------- Mouse / UIS extras
-- The legacy Mouse's KeyDown / KeyUp (lower-case character), Move,
-- WheelForward / WheelBackward and Idle; UserInputService.JumpRequest.
local mouse_moved = false
local prompt_key
local function on_input(state, uit, key, x, y, z, gpe, dx, dy, pointer)
    local mouse = G.mouse()
    local tool_mouse = G.tool_mouse()
    local function fire_mice(ev, ...)
        if mouse then fire(mouse, ev, ...) end
        if tool_mouse and tool_mouse ~= mouse then fire(tool_mouse, ev, ...) end
    end
    if uit == "Keyboard" then
        local kc = Enum.KeyCode[key]
        if kc and (state == "Begin" or state == "End") then
            local down = state == "Begin"
            -- Never swallow a release of a key we already tracked as held,
            -- even if focus/hover shifted onto GUI before the key came up.
            if not gpe or (not down and held[kc]) then
                actions_input(kc, down)
                if prompt_key then prompt_key(kc, down) end
            end
        end
        if (mouse or tool_mouse) and not gpe and (state == "Begin" or state == "End") then
            local kc2 = Enum.KeyCode[key]
            local ch = kc2 and kc2.Value < 256 and string.char(kc2.Value):lower() or key:lower()
            fire_mice(state == "Begin" and "KeyDown" or "KeyUp", ch)
        end
        if key == "Space" and state == "Begin" and not gpe then
            fire(svc("UserInputService"), "JumpRequest")
        end
        last_device = "Keyboard"
    elseif mouse_keys[uit] then
        if state == "Begin" or state == "End" then
            local kc = Enum.KeyCode[mouse_keys[uit]]
            local down = state == "Begin"
            if not gpe or (not down and held[kc]) then
                actions_input(kc, down)
            end
        end
        if uit == "MouseButton1" and state == "End" then release_ui_buttons(false) end
        last_device = "Keyboard"
    elseif uit == "MouseMovement" then
        mouse_moved = true
        fire_mice("Move")
        if not gpe then
            analog_input("MousePosition", x, y)
            if (dx or 0) ~= 0 or (dy or 0) ~= 0 then analog_input("MouseDelta", dx, dy) end
        end
    elseif uit == "MouseWheel" then
        fire_mice((z or 0) > 0 and "WheelForward" or "WheelBackward")
        -- (InputActions get the wheel as PointerAction does, half of Position.Z
        -- a notch: an estimate kept from before the two were told apart.)
        if not gpe and (z or 0) ~= 0 then analog_input("MouseWheel", pointer or z, 0) end
    elseif uit:find("^Gamepad") then
        -- The device table moves with each event, so a press and release in
        -- one frame are each seen by the scripts their events run (held
        -- whether or not the GUI took the press: IsGamepadButtonDown).
        local slot = tonumber(uit:match("^Gamepad(%d)$"))
        if slot then G.gamepad_event(slot, key, state, x or 0, y or 0) end
        if not gpe then gamepad_input(state, uit, key, x, y) end
        last_device = "Gamepad"
    end
end
do
    local inner = __rs_input_event
    if inner then
        __rs_input_event = function(state, uit, key, x, y, z, dx, dy, gpe, pointer)
            local ok, err = pcall(on_input, state, uit, key, x, y, z, gpe, dx, dy, pointer)
            if not ok then log("error", "gui_input: " .. tostring(err)) end
            return inner(state, uit, key, x, y, z, dx, dy, gpe, pointer)
        end
    end
    local frame_end = __rs_input_frame_end
    __rs_input_frame_end = function(dt)
        local ok, err = pcall(analog_frame, dt)
        if not ok then log("error", "gui_input: " .. tostring(err)) end
        if frame_end then return frame_end(dt) end
    end
end
-- Fingers (mouse-as-touch on a simulated phone or tablet) for the input
-- action system's touch KeyCodes, as Roblox's Input Action System player
-- scripts use them (InputContexts.rbxp): TouchPosition with a UIModifier
-- follows a finger that began on that GuiObject (the DynamicThumbstick's
-- ThumbstickAction, a ViewportPosition, (-1, -1) once it lifts; its
-- context's Sink keeps that finger from lower contexts); TouchPosition with
-- none follows any free finger (Bool: held); TouchDelta is a free finger's
-- motion, as MouseDelta's rate (the touch camera); TouchPinch the change of
-- two free fingers' distance (zoom). Which fingers count as free (not over
-- a GUI that took them, not sunk by a UIModifier binding) and the pinch's
-- units are estimates: the docs don't give them.
do -- (its own scope: the chunk is near Luau's 200 locals)
local fingers = {}
local finger_order = {}
local INACTIVE = Vector2.new(-1, -1)
local function each_touch_binding(fn)
    for c in tracked.InputContext do
        if c.Enabled and c:IsDescendantOf(game) then
            for _, a in c:GetChildren() do
                if a:IsA("InputAction") and a.Enabled then
                    for _, b in a:GetChildren() do
                        if b:IsA("InputBinding") and b.Type ~= Enum.InputBindingType.Scriptable then
                            local k = b.KeyCode
                            if k == Enum.KeyCode.TouchPosition or k == Enum.KeyCode.TouchDelta or k == Enum.KeyCode.TouchPinch then
                                fn(c, a, b, k)
                            end
                        end
                    end
                end
            end
        end
    end
end
local function free_fingers()
    local out = {}
    for _, io in finger_order do
        local f = fingers[io]
        if f and not f.gpe and not f.sunk then table.insert(out, io) end
    end
    return out
end
local function position_value(a, f)
    if a.Type == Enum.InputActionType.ViewportPosition then return viewport_pos(f.pos.X, f.pos.Y) end
    if a.Type == Enum.InputActionType.Bool then return true end
    return nil
end
local function touch_actions(kind, io, gpe)
    if kind == "Began" then
        fingers[io] = { pos = Vector2.new(io.Position.X, io.Position.Y), gpe = gpe, owns = {} }
        table.insert(finger_order, io)
        local f = fingers[io]
        if not gpe then
            each_touch_binding(function(_, a, b, k)
                if k == Enum.KeyCode.TouchPosition and b.UIModifier == nil and not next(f.owns) then
                    local v = position_value(a, f)
                    if v ~= nil then f.owns[a] = true; set_state(a, v) end
                end
            end)
        end
        return
    end
    local f = fingers[io]
    if not f then return end
    local old = f.pos
    f.pos = Vector2.new(io.Position.X, io.Position.Y)
    if kind == "Moved" then
        for a in f.owns do
            local v = position_value(a, f)
            if v ~= nil and a.Type ~= Enum.InputActionType.Bool then set_state(a, v) end
        end
        local free = free_fingers()
        local d = f.pos - old
        each_touch_binding(function(_, a, b, k)
            if k == Enum.KeyCode.TouchDelta and #free == 1 and free[1] == io and a.Type == Enum.InputActionType.Direction2D then
                analog[a] = (analog[a] or Vector2.zero) + d * b.Vector2Scale * b.Scale / frame_dt
                set_state(a, keys_value(a) + analog[a])
            elseif k == Enum.KeyCode.TouchPinch and #free == 2 and (free[1] == io or free[2] == io) and a.Type == Enum.InputActionType.Direction1D then
                local other = fingers[free[1] == io and free[2] or free[1]]
                local change = (f.pos - other.pos).Magnitude - (old - other.pos).Magnitude
                analog[a] = (analog[a] or 0) + change * b.Scale / frame_dt
                set_state(a, keys_value(a) + analog[a])
            end
        end)
    elseif kind == "Ended" then
        for a in f.owns do
            if a.Parent ~= nil then set_state(a, a.Type == Enum.InputActionType.ViewportPosition and INACTIVE or zero_of(a.Type)) end
        end
        fingers[io] = nil
        for i, o in finger_order do
            if o == io then table.remove(finger_order, i) break end
        end
    end
end
-- A finger's InputBegan on a GuiObject (the GUI's own Touch event): the
-- TouchPosition bindings whose UIModifier it is take that finger.
local function touch_ui(obj, io)
    local f = fingers[io]
    if not f then return end
    each_touch_binding(function(c, a, b, k)
        if k == Enum.KeyCode.TouchPosition and b.UIModifier == obj and not f.owns[a] then
            local v = position_value(a, f)
            if v ~= nil then
                f.owns[a] = true
                if c.Sink then f.sunk = true end
                set_state(a, v)
            end
        end
    end)
end
do
    local inner = __rs_touch_event
    if inner then
        __rs_touch_event = function(kind, id, x, y, dx, dy, gpe, ...)
            local r = inner(kind, id, x, y, dx, dy, gpe, ...)
            if kind == "Began" or kind == "Moved" or kind == "Ended" then
                local io = __rs_touch_object(id)
                local ok, err = pcall(touch_actions, kind, io, gpe or false)
                if not ok then log("error", "gui_input touch: " .. tostring(err)) end
            end
            return r
        end
    end
    __rs_touch_ui = function(obj, io)
        local ok, err = pcall(touch_ui, obj, io)
        if not ok then log("error", "gui_input touch: " .. tostring(err)) end
    end
end
end

local function step_mouse()
    local mouse = G.mouse()
    local tool_mouse = G.tool_mouse()
    if not mouse_moved then
        if mouse then fire(mouse, "Idle") end
        if tool_mouse and tool_mouse ~= mouse then fire(tool_mouse, "Idle") end
    end
    mouse_moved = false
end

-------------------------------------------------------- Gamepad / haptics
methods["GamepadService.EnableGamepadCursor"] = function(self, obj)
    if obj ~= nil and typeof(obj) ~= "Instance" then error("Unable to cast value to Object", 0) end
    -- No cursor without a gamepad (Studio: GamepadCursorEnabled stays false).
    if G.gamepads() > 0 then
        __rs_set_raw(self, "GamepadCursorEnabled", true)
        if isa(obj, "GuiObject") then svc("GuiService").SelectedObject = obj end
    end
end
methods["GamepadService.DisableGamepadCursor"] = function(self)
    if self.GamepadCursorEnabled then __rs_set_raw(self, "GamepadCursorEnabled", false) end
end
local function pad_index(t)
    if typeof(t) ~= "EnumItem" then return nil end
    local n = t.Name:match("^Gamepad(%d)$")
    return n and tonumber(n)
end
local function pad_connected(t)
    local i = pad_index(t)
    return i ~= nil and i >= 1 and i <= 8 and bit32.btest(G.gamepads(), bit32.lshift(1, i - 1))
end
-- (a block: the chunk is near Luau's 200-local limit)
do
    local function pad_device(pad)
        local i = pad_index(pad)
        return i and i >= 1 and i <= 8 and G.gamepad(i) or nil
    end
    LM.IsGamepadButtonDown = function(_, pad, key)
        local d = pad_device(pad)
        return d ~= nil and typeof(key) == "EnumItem" and d.held[key.Name] == true
    end
    LM.GamepadSupports = function(_, pad, key)
        local d = pad_device(pad)
        if d == nil or typeof(key) ~= "EnumItem" then return false end
        return table.find(d.keys, key.Name) ~= nil
    end
    -- The device's inputs in its own order: Studio 0.750 lists its mapping's
    -- elements, so each thumbstick comes once per axis (20 on a standard pad);
    -- a disconnected slot has none.
    LM.GetSupportedGamepadKeyCodes = function(_, pad)
        local d = pad_device(pad)
        local out = {}
        if d then
            for _, name in d.keys do table.insert(out, Enum.KeyCode[name]) end
        end
        return out
    end
    -- GetGamepadState: Studio 0.750 answers the same 24 InputObjects, in this
    -- order, for any gamepad slot (connected or not), kept across calls; inputs
    -- the pad doesn't have (or a disconnected slot) read End at the origin.
    local GAMEPAD_STATE_KEYS = {
        "ButtonStart", "ButtonA", "ButtonSelect", "ButtonB", "ButtonX", "ButtonY", "ButtonL1", "ButtonR1",
        "ButtonL2", "ButtonR2", "ButtonL3", "ButtonUp", "ButtonR3", "ButtonLeft", "DPadUp", "DPadDown",
        "DPadLeft", "DPadRight", "Thumbstick1", "Thumbstick2", "ButtonCenter", "ButtonBack", "ButtonDown", "ButtonRight",
    }
    local gamepad_states = {}
    LM.GetGamepadState = function(_, pad)
        local i = pad_index(pad)
        if not i or i < 1 or i > 8 then return {} end
        local objs = gamepad_states[pad]
        if not objs then
            objs = {}
            for _, name in GAMEPAD_STATE_KEYS do
                table.insert(objs, input_object({ UserInputType = pad, KeyCode = Enum.KeyCode[name], UserInputState = Enum.UserInputState.End }))
            end
            gamepad_states[pad] = objs
        end
        local d = G.gamepad(i)
        local out = table.create(#objs)
        for k, io in objs do
            local name = GAMEPAD_STATE_KEYS[k]
            local state, pos = Enum.UserInputState.End, Vector3.zero
            local xy = d and d.axes[name]
            if xy then
                pos = Vector3.new(xy[1], xy[2], 0)
                if pos ~= Vector3.zero then state = Enum.UserInputState.Change end
            elseif d and d.held[name] then
                state = Enum.UserInputState.Begin
            end
            io.UserInputState = state
            io.Position = pos
            out[k] = io
        end
        return out
    end
end
methods["HapticService.IsVibrationSupported"] = function(_, t)
    if typeof(t) ~= "EnumItem" then error("Unable to cast value to token", 0) end
    return pad_connected(t)
end
methods["HapticService.IsMotorSupported"] = function(_, t, motor)
    if typeof(t) ~= "EnumItem" or typeof(motor) ~= "EnumItem" then error("Unable to cast value to token", 0) end
    return pad_connected(t) and (motor == Enum.VibrationMotor.Large or motor == Enum.VibrationMotor.Small)
end
local motors = {}
methods["HapticService.SetMotor"] = function(_, t, motor, ...)
    if typeof(t) ~= "EnumItem" or typeof(motor) ~= "EnumItem" then error("Unable to cast value to token", 0) end
    if select("#", ...) == 0 then
        log("error", "Error in HapticService:SetMotor no values found for vibration.")
        return
    end
    motors[t.Name .. "/" .. motor.Name] = table.pack(...)
end
methods["HapticService.GetMotor"] = function(_, t, motor)
    if typeof(t) ~= "EnumItem" or typeof(motor) ~= "EnumItem" then error("Unable to cast value to token", 0) end
    local v = motors[t.Name .. "/" .. motor.Name]
    if not v then return end
    return table.unpack(v, 1, v.n)
end
-- HapticEffect: in the DataModel, a play ends after its type's length
-- (Studio: UIHover 35 ms, UIClick 55, UINotification 0.4 s, collision 0.3,
-- explosion 0.8, Custom at once); Looped plays until Stop.
local effect_len = { UIHover = 0.035, UIClick = 0.055, UINotification = 0.4, GameplayCollision = 0.3, GameplayExplosion = 0.8, Custom = 0 }
local playing_fx = {}
local fx_keys = setmetatable({}, { __mode = "k" })
methods["HapticEffect.Play"] = function(fx)
    if not fx:IsDescendantOf(game) then return end
    if fx.Looped then playing_fx[fx] = math.huge return end
    playing_fx[fx] = G.time() + (effect_len[fx.Type.Name] or 0)
end
methods["HapticEffect.Stop"] = function(fx) playing_fx[fx] = nil end
methods["HapticEffect.SetWaveformKeys"] = function(fx, keys)
    if fx.Type ~= Enum.HapticEffectType.Custom then error("Cannot modify non-custom haptic effect!", 0) end
    if type(keys) ~= "table" then error("Variant cast failed", 0) end
    for _, k in keys do
        if typeof(k) ~= "FloatCurveKey" then error("Variant cast failed", 0) end
    end
    fx_keys[fx] = copy(keys)
end
local function step_fx()
    local now = G.time()
    for fx, at in playing_fx do
        if now >= at then
            playing_fx[fx] = nil
            if fx.Parent then fire(fx, "Ended") end
        end
    end
end

------------------------------------------------------------------- VRService
local touchpad = {}
methods["VRService.GetTouchpadMode"] = function(_, pad)
    if typeof(pad) ~= "EnumItem" then error("Unable to cast value to token", 0) end
    return touchpad[pad] or Enum.VRTouchpadMode.VirtualThumbstick
end
methods["VRService.SetTouchpadMode"] = function(vr, pad, mode)
    if typeof(pad) ~= "EnumItem" or typeof(mode) ~= "EnumItem" then error("Unable to cast value to token", 0) end
    if (touchpad[pad] or Enum.VRTouchpadMode.VirtualThumbstick) ~= mode then
        touchpad[pad] = mode
        fire(vr, "TouchpadModeChanged", pad, mode)
    end
end
local gui_input_cf = Enum.UserCFrame.Head
get["VRService.GuiInputUserCFrame"] = function() return gui_input_cf end
set["VRService.GuiInputUserCFrame"] = function(vr, _, v)
    if not is_enum(v, "UserCFrame") then
        error("Unable to assign property GuiInputUserCFrame. EnumItem expected, got " .. typeof(v), 0)
    end
    if v ~= gui_input_cf then gui_input_cf = v changed(vr, "GuiInputUserCFrame") end
    return true
end

------------------------------------------------------------ Dialog
local dialog_use = setmetatable({}, { __mode = "k" })
get["Dialog.InUse"] = function(d) return dialog_use[d] == true end
set["Dialog.InUse"] = function(d, _, v)
    v = v == true
    if (dialog_use[d] == true) ~= v then dialog_use[d] = v changed(d, "InUse") end
    return true
end
local dialog_players = setmetatable({}, { __mode = "k" })
methods["Dialog.GetCurrentPlayers"] = function(d)
    local out = {}
    for p in dialog_players[d] or {} do
        if p.Parent then table.insert(out, p) end
    end
    return out
end

------------------------------------------------------- BillboardGui distance
get["BillboardGui.CurrentDistance"] = function(b)
    if not G.is_client() then return 0 end
    local x, y, z, ok = G.camera()
    if not ok then return 0 end
    local a = b.Adornee or b.Parent
    local pos
    if isa(a, "BasePart") then pos = a.Position
    elseif isa(a, "Attachment") then pos = a.WorldPosition
    elseif isa(a, "Model") then
        local okp, piv = pcall(function() return a:GetPivot() end)
        pos = okp and piv.Position or nil
    end
    if not pos then return 0 end
    return f32((pos - Vector3.new(x, y, z)).Magnitude)
end

LM.CaptureSnapshotAsync = function(self)
    if typeof(self) ~= "Instance" or not self:IsA("ViewportFrame") then
        error("Expected ':' not '.' calling member function CaptureSnapshotAsync", 0)
    end
    local id = G.vf_snap_start(self)
    local res
    for _ = 1, 180 do
        task.wait()
        res = G.vf_snap_poll(id)
        if res ~= nil then break end
    end
    return res or ""
end

------------------------------------------------------- TextGenerator
-- Studio generates through the place's universe (/user/cloud/v2/
-- universes/{id}:generateText) with the user's session; it must be in the
-- DataModel first.
LM.GenerateTextAsync = function(self, request)
    if typeof(self) ~= "Instance" or not self:IsA("TextGenerator") then
        error("Expected ':' not '.' calling member function GenerateTextAsync", 0)
    end
    if not self:IsDescendantOf(game) then error("TextGenerator must be parented into the DataModel.", 0) end
    if type(request) ~= "table" then error("Unable to cast value to Dictionary", 0) end
    local up = request.UserPrompt
    if type(up) ~= "string" then error("UserPrompt should be a string.", 0) end
    local body = { userPrompt = up, systemPrompt = self.SystemPrompt, temperature = self.Temperature }
    if request.ContextToken ~= nil then
        if type(request.ContextToken) ~= "string" then error("ContextToken should be a string.", 0) end
        body.contextToken = request.ContextToken
    end
    if request.MaxTokens ~= nil then
        if type(request.MaxTokens) ~= "number" then
            error("MaxTokens should be a number. Non-integral values will be rounded to the nearest integer.", 0)
        end
        local n = math.floor(request.MaxTokens + 0.5)
        if n < 1 then error("The value of MaxTokens must be at least 1.", 0) end
        body.maxTokens = n
    end
    if request.JsonSchema ~= nil then
        if type(request.JsonSchema) ~= "string" then error("JsonSchema should be a string.", 0) end
        body.responseFormatType = "JSON_SCHEMA"
        body.jsonSchemaStr = request.JsonSchema
    end
    local http = svc("HttpService")
    local id = G.textgen_start(game.GameId, http:JSONEncode(body))
    local status, text
    repeat
        task.wait()
        status, text = G.textgen_poll(id)
    until status ~= nil
    if status == 0 then error("Error while making HTTP request: " .. tostring(text), 0) end
    if status < 200 or status >= 300 then
        error("Error while making HTTP request: " .. G.http_error(status), 0)
    end
    local ok, r = pcall(function() return http:JSONDecode(text) end)
    if not ok or type(r) ~= "table" then error("Cannot parse response.", 0) end
    if type(r.generatedText) ~= "string" then error("Response does not include generated text.", 0) end
    if type(r.contextToken) ~= "string" then error("Response does not include a context token.", 0) end
    if r.model == nil then error("Response does not include the model.", 0) end
    return { GeneratedText = r.generatedText, ContextToken = r.contextToken, Model = r.model }
end

---------------------------------------------------------- ProximityPrompt
-- The client shows each enabled prompt in range (MaxActivationDistance from
-- the character, line of sight when asked), by Exclusivity; its key holds
-- it. Hold: PromptButtonHoldBegan, then at HoldDuration PromptButtonHoldEnded
-- and Triggered, TriggerEnded at release (an early release: HoldEnded only).
-- Each fires on the prompt, then ProximityPromptService (with the prompt),
-- on the client and the server (sent as an engine message).
local shown_prompts = {}
local holds = {}
local function prompt_pos(p)
    local a = p.Parent
    if isa(a, "BasePart") then return a.Position end
    if isa(a, "Attachment") then return a.WorldPosition end
    if isa(a, "Model") then
        local ok, piv = pcall(function() return a:GetPivot() end)
        return ok and piv.Position or nil
    end
    return nil
end
local function both(p, ev, svc_ev, player)
    fire(p, ev, player)
    local pps = svc("ProximityPromptService")
    if pps then fire(pps, svc_ev, p, player) end
end
local function send_server(p, kind)
    if G.send then G.send(p, kind) end
end
local function hold_begin(p)
    local player = local_player()
    if not player or holds[p] then return end
    if p.HoldDuration > 0 then
        holds[p] = { t0 = G.time(), done = false }
        both(p, "PromptButtonHoldBegan", "PromptButtonHoldBegan", player)
        send_server(p, "PromptButtonHoldBegan")
    else
        holds[p] = { t0 = G.time(), done = true }
        both(p, "Triggered", "PromptTriggered", player)
        send_server(p, "Triggered")
    end
end
local function hold_end(p)
    local h = holds[p]
    if not h then return end
    holds[p] = nil
    local player = local_player()
    if h.done then
        both(p, "TriggerEnded", "PromptTriggerEnded", player)
        send_server(p, "TriggerEnded")
    else
        both(p, "PromptButtonHoldEnded", "PromptButtonHoldEnded", player)
        send_server(p, "PromptButtonHoldEnded")
    end
end
methods["ProximityPrompt.InputHoldBegin"] = function(p)
    if G.is_client() then hold_begin(p) end
end
methods["ProximityPrompt.InputHoldEnd"] = function(p)
    if G.is_client() then hold_end(p) end
end
prompt_key = function(kc, down)
    for p in shown_prompts do
        if p.KeyboardKeyCode == kc then
            if down then hold_begin(p) else hold_end(p) end
        end
    end
end
-- Legacy Dialogs: Studio's MainBotChatScript2 with stand-ins for what only
-- CoreGui has. Measured (offline Studio): InUse goes true on the client then the
-- server (GetCurrentPlayers then lists the player), DialogChoiceSelected
-- (player, choice) fires on the client only, InUse false at the end.
local dialog_set = {}
local dialog_added, dialog_removed
local function dialog_track(i)
    if i:IsA("Dialog") and not dialog_set[i] then
        dialog_set[i] = true
        dialog_added:Fire(i)
    end
end
local dialog_ui_started = false
local function start_dialog_ui()
    if dialog_ui_started then return end
    local p = local_player()
    local pg = p and p:FindFirstChildOfClass("PlayerGui")
    if not pg then return end
    dialog_ui_started = true
    dialog_added, dialog_removed = Instance.new("BindableEvent"), Instance.new("BindableEvent")
    -- RobloxGui stand-in: Studio's has ControlFrame.BottomLeftControl at
    -- (0, 0, 1, -46), 130 × 46.
    local rg = Instance.new("ScreenGui")
    rg.Name = "RobloxGui"
    rg.ResetOnSpawn = false
    rg.DisplayOrder = 100000
    local cf = Instance.new("Frame")
    cf.Name = "ControlFrame"
    cf.Size = UDim2.fromScale(1, 1)
    cf.BackgroundTransparency = 1
    cf.Parent = rg
    local bl = Instance.new("Frame")
    bl.Name = "BottomLeftControl"
    bl.Position = UDim2.new(0, 0, 1, -46)
    bl.Size = UDim2.fromOffset(130, 46)
    bl.BackgroundTransparency = 1
    bl.Parent = cf
    local holder = Instance.new("ScreenGui")
    holder.Name = "DialogBubbles"
    holder.ResetOnSpawn = false
    holder.Parent = pg
    rg.Parent = pg
    local rrs = {}
    local remote = {}
    function remote:FireServer(dialog, on)
        if G.send then G.send(dialog, "SetDialogInUse", on == true) end
    end
    function rrs:WaitForChild() return remote end
    for _, d in G.find_classes({ "Dialog" }) do dialog_track(d) end
    local dialog_added_sig, dialog_removing_sig = G.class_signals({ "Dialog" })
    dialog_added_sig:Connect(dialog_track)
    dialog_removing_sig:Connect(function(i)
        if dialog_set[i] then dialog_set[i] = nil dialog_removed:Fire(i) end
    end)
    local D = {
        coregui = holder,
        robloxgui = rg,
        rrs = rrs,
        analytics = { TrackEvent = function() end },
        tenfoot = { IsEnabled = function() return false end },
        utility = { IsSmallTouchScreen = function() return false end },
        -- GameTranslator: the text as written (no localization table here).
        translator = { TranslateAndRegister = function(_, label, _, text) label.Text = text end },
        signal = function(dialog, player, choice)
            fire(dialog, "DialogChoiceSelected", player, choice)
        end,
        chat_local = function(...) svc("Chat"):Chat(...) end,
        item_added = dialog_added.Event,
        item_removed = dialog_removed.Event,
        dialogs = function()
            local out = {}
            for d in dialog_set do table.insert(out, d) end
            return out
        end,
        -- GuiService:GetClosestDialogToPosition: the nearest dialog on a part.
        closest = function(_, pos)
            local best, bd
            for d in dialog_set do
                local part = d.Parent
                if part and part:IsA("BasePart") and d:IsDescendantOf(workspace) then
                    local dist = (part.Position - pos).Magnitude
                    if not bd or dist < bd then best, bd = d, dist end
                end
            end
            return best
        end,
    }
    local ok, f = pcall(G.dialog_ui)
    if ok and f then
        task.spawn(f, D)
    elseif not ok then
        log("warn", "Dialog UI: " .. tostring(f))
    end
end

local prompt_ui_state = { started = false, fallback = false }
function prompt_ui_state.start_fallback()
    if prompt_ui_state.fallback then return end
    prompt_ui_state.fallback = true
    local pps = svc("ProximityPromptService")
    if not pps then return end
    local uis = svc("UserInputService")
    local tween_svc = svc("TweenService")
    local run_svc = svc("RunService")

    local BG_COLOR = Color3.new(0.07, 0.07, 0.07)
    local CONTENT_COLOR = Color3.new(1, 1, 1)
    local SECONDARY_COLOR = Color3.new(0.7, 0.7, 0.7)
    local PROMPT_FONT = Enum.Font.GothamMedium
    local TWEEN_QUICK = TweenInfo.new(0.06, Enum.EasingStyle.Linear, Enum.EasingDirection.Out)
    local TWEEN_OUT_HALF = TweenInfo.new(0.5, Enum.EasingStyle.Quad, Enum.EasingDirection.Out)
    local TWEEN_FAST = TweenInfo.new(0.2, Enum.EasingStyle.Quad, Enum.EasingDirection.Out)
    local PROGRESS_FUZZ = 0.01

    local key_text_map = {
        [Enum.KeyCode.LeftControl] = "Ctrl",
        [Enum.KeyCode.RightControl] = "Ctrl",
        [Enum.KeyCode.LeftAlt] = "Alt",
        [Enum.KeyCode.RightAlt] = "Alt",
        [Enum.KeyCode.LeftShift] = "Shift",
        [Enum.KeyCode.RightShift] = "Shift",
        [Enum.KeyCode.Return] = "Enter",
        [Enum.KeyCode.Space] = "Space",
        [Enum.KeyCode.Tab] = "Tab",
        [Enum.KeyCode.Backspace] = "Bksp",
        [Enum.KeyCode.PageUp] = "PgUp",
        [Enum.KeyCode.PageDown] = "PgDn",
        [Enum.KeyCode.Home] = "Home",
        [Enum.KeyCode.End] = "End",
        [Enum.KeyCode.Insert] = "Ins",
        [Enum.KeyCode.Delete] = "Del",
        [Enum.KeyCode.F1] = "F1", [Enum.KeyCode.F2] = "F2", [Enum.KeyCode.F3] = "F3",
        [Enum.KeyCode.F4] = "F4", [Enum.KeyCode.F5] = "F5", [Enum.KeyCode.F6] = "F6",
        [Enum.KeyCode.F7] = "F7", [Enum.KeyCode.F8] = "F8", [Enum.KeyCode.F9] = "F9",
        [Enum.KeyCode.F10] = "F10", [Enum.KeyCode.F11] = "F11", [Enum.KeyCode.F12] = "F12",
    }
    local key_font_size = {
        [Enum.KeyCode.LeftControl] = 12, [Enum.KeyCode.RightControl] = 12,
        [Enum.KeyCode.LeftAlt] = 12, [Enum.KeyCode.RightAlt] = 12,
        [Enum.KeyCode.LeftShift] = 10, [Enum.KeyCode.RightShift] = 10,
        [Enum.KeyCode.Return] = 10, [Enum.KeyCode.Space] = 9,
        [Enum.KeyCode.Tab] = 11, [Enum.KeyCode.Backspace] = 10,
        [Enum.KeyCode.F10] = 12, [Enum.KeyCode.F11] = 12, [Enum.KeyCode.F12] = 12,
        [Enum.KeyCode.PageUp] = 8, [Enum.KeyCode.PageDown] = 8,
        [Enum.KeyCode.Home] = 8, [Enum.KeyCode.End] = 10,
        [Enum.KeyCode.Insert] = 10, [Enum.KeyCode.Delete] = 10,
    }

    local entries = {} -- [prompt] = { cleanup }

    local function get_screen_gui()
        local player = local_player()
        if not player then return nil end
        local pg = player:FindFirstChildOfClass("PlayerGui")
        if not pg then return nil end
        local sg = pg:FindFirstChild("ProximityPrompts")
        if sg and sg:IsA("ScreenGui") then
            return sg
        end
        sg = Instance.new("ScreenGui")
        sg.Name = "ProximityPrompts"
        sg.ResetOnSpawn = false
        sg.IgnoreGuiInset = true
        sg.Parent = pg
        return sg
    end

    local function key_label_for(kc)
        if not kc then return "", 14 end
        local mapped = key_text_map[kc]
        local txt = mapped
        if not txt and uis then
            local ok, s = pcall(function() return uis:GetStringForKeyCode(kc) end)
            if ok and type(s) == "string" and s ~= "" then
                txt = s
            end
        end
        if not txt or txt == "" then
            txt = kc.Name or ""
        end
        local sz = key_font_size[kc] or (#txt > 2 and 10 or 14)
        return txt, sz
    end

    local function create_progress_half(parent, left_side, fade_out, fade_in)
        local half = Instance.new("Frame")
        half.Size = UDim2.fromScale(0.5, 1)
        half.Position = UDim2.fromScale(left_side and 0 or 0.5, 0)
        half.BackgroundTransparency = 1
        half.ClipsDescendants = true
        half.Visible = false
        half.Parent = parent

        local ring = Instance.new("Frame")
        ring.BackgroundTransparency = 1
        ring.Size = UDim2.fromOffset(52, 52)
        ring.Position = UDim2.fromOffset(left_side and 3 or -26, 3)
        ring.Parent = half

        local corner = Instance.new("UICorner")
        corner.CornerRadius = UDim.new(0.5, 0)
        corner.Parent = ring

        local stroke = Instance.new("UIStroke")
        stroke.Color = CONTENT_COLOR
        stroke.Thickness = 3
        stroke.Transparency = 0
        stroke.Parent = ring

        local grad = Instance.new("UIGradient")
        grad.Transparency = NumberSequence.new({
            NumberSequenceKeypoint.new(0, 0),
            NumberSequenceKeypoint.new(0.5, 0),
            NumberSequenceKeypoint.new(0.5 + PROGRESS_FUZZ, 1),
            NumberSequenceKeypoint.new(1, 1),
        })
        grad.Rotation = left_side and 180 or 0
        grad.Parent = stroke

        if tween_svc then
            table.insert(fade_out, tween_svc:Create(stroke, TWEEN_QUICK, { Transparency = 1 }))
            table.insert(fade_in, tween_svc:Create(stroke, TWEEN_QUICK, { Transparency = 0 }))
        end
        return grad, half
    end

    local function create_circular_progress(fade_out, fade_in)
        local bar = Instance.new("Frame")
        bar.Name = "CircularProgressBar"
        bar.Size = UDim2.fromOffset(58, 58)
        bar.AnchorPoint = Vector2.new(0.5, 0.5)
        bar.Position = UDim2.fromScale(0.5, 0.5)
        bar.BackgroundTransparency = 1

        local left_grad, left_half = create_progress_half(bar, true, fade_out, fade_in)
        local right_grad, right_half = create_progress_half(bar, false, fade_out, fade_in)

        local progress = Instance.new("NumberValue")
        progress.Name = "Progress"
        progress.Parent = bar
        progress.Changed:Connect(function(value)
            local angle = math.clamp(value * 360, 0, 360)
            left_half.Visible = progress.Value > 0.5
            left_grad.Rotation = math.clamp(angle, 180, 360)
            right_half.Visible = progress.Value > PROGRESS_FUZZ
            right_grad.Rotation = math.clamp(angle, 0, 180)
        end)

        return bar
    end

    local function remove_prompt(prompt)
        local e = entries[prompt]
        if not e then return end
        entries[prompt] = nil
        e.cleanup()
    end

    local function show_prompt(prompt, input_type)
        if not isa(prompt, "ProximityPrompt") then return end
        if prompt.Style ~= Enum.ProximityPromptStyle.Default then return end
        if not prompt.Parent then return end
        local sg = get_screen_gui()
        if not sg then return end
        if entries[prompt] then
            remove_prompt(prompt)
        end

        local hold_begin_tweens = {}
        local hold_end_tweens = {}
        local fade_out_tweens = {}
        local fade_in_tweens = {}

        local prompt_ui = Instance.new("BillboardGui")
        prompt_ui.Name = "Prompt"
        prompt_ui.AlwaysOnTop = true

        local frame = Instance.new("Frame")
        frame.BackgroundColor3 = BG_COLOR
        frame.BackgroundTransparency = 1
        frame.BorderSizePixel = 0
        frame.AnchorPoint = Vector2.new(0.5, 0)
        frame.Position = UDim2.fromScale(0.5, 0)
        frame.Size = UDim2.fromScale(0, 1)
        frame.AutomaticSize = Enum.AutomaticSize.X
        frame.Parent = prompt_ui

        local padding = Instance.new("UIPadding")
        padding.Parent = frame

        local corner = Instance.new("UICorner")
        corner.Parent = frame

        local input_frame = Instance.new("Frame")
        input_frame.Name = "InputFrame"
        input_frame.Size = UDim2.fromScale(1, 1)
        input_frame.BackgroundTransparency = 1
        input_frame.SizeConstraint = Enum.SizeConstraint.RelativeYY
        input_frame.Parent = frame

        local resizeable = Instance.new("Frame")
        resizeable.Size = UDim2.fromScale(1, 1)
        resizeable.Position = UDim2.fromScale(0.5, 0.5)
        resizeable.AnchorPoint = Vector2.new(0.5, 0.5)
        resizeable.BackgroundTransparency = 1
        resizeable.Parent = input_frame

        local scaler = Instance.new("UIScale")
        scaler.Parent = resizeable

        local scale_factor = input_type == Enum.ProximityPromptInputType.Touch and 1.6 or 1.33
        if tween_svc then
            table.insert(hold_begin_tweens, tween_svc:Create(scaler, TWEEN_FAST, { Scale = scale_factor }))
            table.insert(hold_end_tweens, tween_svc:Create(scaler, TWEEN_FAST, { Scale = 1 }))
        end

        local list_layout = Instance.new("UIListLayout")
        list_layout.FillDirection = Enum.FillDirection.Horizontal
        list_layout.Padding = UDim.new(-0.25, 0)
        list_layout.Parent = frame
        if tween_svc then
            table.insert(hold_begin_tweens, tween_svc:Create(list_layout, TWEEN_FAST, { Padding = UDim.new(-0.25, 0) }))
            table.insert(hold_end_tweens, tween_svc:Create(list_layout, TWEEN_FAST, { Padding = UDim.new(0, 0) }))
            table.insert(fade_out_tweens, tween_svc:Create(list_layout, TWEEN_FAST, { Padding = UDim.new(-0.25, 0) }))
            table.insert(fade_in_tweens, tween_svc:Create(list_layout, TWEEN_FAST, { Padding = UDim.new(0, 0) }))
        else
            list_layout.Padding = UDim.new(0, 0)
        end

        local text_frame = Instance.new("Frame")
        text_frame.Name = "TextFrame"
        text_frame.Size = UDim2.fromScale(0, 1)
        text_frame.AutomaticSize = Enum.AutomaticSize.X
        text_frame.BackgroundTransparency = 1
        text_frame.Parent = frame

        local action_text = Instance.new("TextLabel")
        action_text.Name = "ActionText"
        action_text.Font = PROMPT_FONT
        action_text.TextSize = 19
        action_text.BackgroundTransparency = 1
        action_text.TextTransparency = 1
        action_text.TextColor3 = CONTENT_COLOR
        action_text.TextXAlignment = Enum.TextXAlignment.Left
        action_text.Size = UDim2.fromScale(0, 1)
        action_text.AutomaticSize = Enum.AutomaticSize.X
        action_text.Parent = text_frame

        local object_text = Instance.new("TextLabel")
        object_text.Name = "ObjectText"
        object_text.Font = PROMPT_FONT
        object_text.TextSize = 14
        object_text.BackgroundTransparency = 1
        object_text.TextTransparency = 1
        object_text.TextColor3 = SECONDARY_COLOR
        object_text.TextXAlignment = Enum.TextXAlignment.Left
        object_text.Size = UDim2.fromScale(0, 1)
        object_text.AutomaticSize = Enum.AutomaticSize.X
        object_text.Parent = text_frame

        if tween_svc then
            table.insert(hold_begin_tweens, tween_svc:Create(action_text, TWEEN_FAST, { TextTransparency = 1 }))
            table.insert(hold_end_tweens, tween_svc:Create(action_text, TWEEN_FAST, { TextTransparency = 0 }))
            table.insert(fade_out_tweens, tween_svc:Create(action_text, TWEEN_FAST, { TextTransparency = 1 }))
            table.insert(fade_in_tweens, tween_svc:Create(action_text, TWEEN_FAST, { TextTransparency = 0 }))

            table.insert(hold_begin_tweens, tween_svc:Create(object_text, TWEEN_FAST, { TextTransparency = 1 }))
            table.insert(hold_end_tweens, tween_svc:Create(object_text, TWEEN_FAST, { TextTransparency = 0 }))
            table.insert(fade_out_tweens, tween_svc:Create(object_text, TWEEN_FAST, { TextTransparency = 1 }))
            table.insert(fade_in_tweens, tween_svc:Create(object_text, TWEEN_FAST, { TextTransparency = 0 }))

            table.insert(hold_begin_tweens, tween_svc:Create(frame, TWEEN_FAST, { BackgroundTransparency = 1 }))
            table.insert(hold_end_tweens, tween_svc:Create(frame, TWEEN_FAST, { BackgroundTransparency = 0.2 }))
            table.insert(fade_out_tweens, tween_svc:Create(frame, TWEEN_FAST, { BackgroundTransparency = 1 }))
            table.insert(fade_in_tweens, tween_svc:Create(frame, TWEEN_FAST, { BackgroundTransparency = 0.2 }))
        else
            action_text.TextTransparency = 0
            object_text.TextTransparency = 0
            frame.BackgroundTransparency = 0.2
        end

        local round_frame = Instance.new("Frame")
        round_frame.Name = "RoundFrame"
        round_frame.Size = UDim2.fromOffset(48, 48)
        round_frame.AnchorPoint = Vector2.new(0.5, 0.5)
        round_frame.Position = UDim2.fromScale(0.5, 0.5)
        round_frame.BackgroundColor3 = CONTENT_COLOR
        round_frame.BackgroundTransparency = 1
        round_frame.BorderSizePixel = 0
        round_frame.Parent = resizeable

        local round_corner = Instance.new("UICorner")
        round_corner.CornerRadius = UDim.new(0.5, 0)
        round_corner.Parent = round_frame

        if tween_svc then
            table.insert(fade_out_tweens, tween_svc:Create(round_frame, TWEEN_QUICK, { BackgroundTransparency = 1 }))
            table.insert(fade_in_tweens, tween_svc:Create(round_frame, TWEEN_QUICK, { BackgroundTransparency = 0.5 }))
        else
            round_frame.BackgroundTransparency = 0.5
        end

        local is_touch = input_type == Enum.ProximityPromptInputType.Touch
        local is_gamepad = input_type == Enum.ProximityPromptInputType.Gamepad
        local button_text = nil
        if is_touch then
            -- Touch tap indicator: crisp circular ring + center dot (no external texture needed).
            local touch_ring = Instance.new("Frame")
            touch_ring.Name = "ButtonImage"
            touch_ring.BackgroundTransparency = 1
            touch_ring.Size = UDim2.fromOffset(24, 24)
            touch_ring.AnchorPoint = Vector2.new(0.5, 0.5)
            touch_ring.Position = UDim2.fromScale(0.5, 0.5)
            touch_ring.Parent = resizeable

            local ring_corner = Instance.new("UICorner")
            ring_corner.CornerRadius = UDim.new(0.5, 0)
            ring_corner.Parent = touch_ring

            local ring_stroke = Instance.new("UIStroke")
            ring_stroke.Color = CONTENT_COLOR
            ring_stroke.Thickness = 2
            ring_stroke.Transparency = 1
            ring_stroke.Parent = touch_ring

            local touch_dot = Instance.new("Frame")
            touch_dot.Name = "TouchDot"
            touch_dot.Size = UDim2.fromOffset(8, 8)
            touch_dot.AnchorPoint = Vector2.new(0.5, 0.5)
            touch_dot.Position = UDim2.fromScale(0.5, 0.5)
            touch_dot.BackgroundColor3 = CONTENT_COLOR
            touch_dot.BackgroundTransparency = 1
            touch_dot.BorderSizePixel = 0
            touch_dot.Parent = touch_ring

            local dot_corner = Instance.new("UICorner")
            dot_corner.CornerRadius = UDim.new(0.5, 0)
            dot_corner.Parent = touch_dot

            if tween_svc then
                table.insert(fade_out_tweens, tween_svc:Create(ring_stroke, TWEEN_QUICK, { Transparency = 1 }))
                table.insert(fade_in_tweens, tween_svc:Create(ring_stroke, TWEEN_QUICK, { Transparency = 0 }))
                table.insert(fade_out_tweens, tween_svc:Create(touch_dot, TWEEN_QUICK, { BackgroundTransparency = 1 }))
                table.insert(fade_in_tweens, tween_svc:Create(touch_dot, TWEEN_QUICK, { BackgroundTransparency = 0 }))
            else
                ring_stroke.Transparency = 0
                touch_dot.BackgroundTransparency = 0
            end
        else
            local keycap = Instance.new("Frame")
            keycap.Name = "ButtonImage"
            keycap.BackgroundTransparency = 1
            keycap.Size = UDim2.fromOffset(26, 28)
            keycap.AnchorPoint = Vector2.new(0.5, 0.5)
            keycap.Position = UDim2.fromScale(0.5, 0.5)
            keycap.Parent = resizeable

            local keycap_corner = Instance.new("UICorner")
            keycap_corner.CornerRadius = is_gamepad and UDim.new(0.5, 0) or UDim.new(0, 5)
            keycap_corner.Parent = keycap

            local keycap_stroke = Instance.new("UIStroke")
            keycap_stroke.Color = CONTENT_COLOR
            keycap_stroke.Thickness = 2
            keycap_stroke.Transparency = 1
            keycap_stroke.Parent = keycap
            if tween_svc then
                table.insert(fade_out_tweens, tween_svc:Create(keycap_stroke, TWEEN_QUICK, { Transparency = 1 }))
                table.insert(fade_in_tweens, tween_svc:Create(keycap_stroke, TWEEN_QUICK, { Transparency = 0 }))
            else
                keycap_stroke.Transparency = 0
            end

            button_text = Instance.new("TextLabel")
            button_text.Name = "ButtonText"
            button_text.AutoLocalize = false
            button_text.Position = UDim2.fromOffset(0, -1)
            button_text.Size = UDim2.fromScale(1, 1)
            button_text.Font = PROMPT_FONT
            button_text.BackgroundTransparency = 1
            button_text.TextTransparency = 1
            button_text.TextColor3 = CONTENT_COLOR
            button_text.TextXAlignment = Enum.TextXAlignment.Center
            button_text.Parent = resizeable
            if tween_svc then
                table.insert(fade_out_tweens, tween_svc:Create(button_text, TWEEN_QUICK, { TextTransparency = 1 }))
                table.insert(fade_in_tweens, tween_svc:Create(button_text, TWEEN_QUICK, { TextTransparency = 0 }))
            else
                button_text.TextTransparency = 0
            end
        end

        local conns = {}

        if is_touch or prompt.ClickablePrompt then
            local button = Instance.new("TextButton")
            button.BackgroundTransparency = 1
            button.TextTransparency = 1
            button.Text = ""
            button.Size = UDim2.fromScale(1, 1)
            button.ZIndex = 10
            button.Selectable = false
            button.Parent = prompt_ui

            local button_down = false
            table.insert(conns, button.InputBegan:Connect(function(input)
                if (input.UserInputType == Enum.UserInputType.Touch or input.UserInputType == Enum.UserInputType.MouseButton1)
                    and input.UserInputState ~= Enum.UserInputState.Change
                then
                    prompt:InputHoldBegin()
                    button_down = true
                end
            end))
            table.insert(conns, button.InputEnded:Connect(function(input)
                if input.UserInputType == Enum.UserInputType.Touch or input.UserInputType == Enum.UserInputType.MouseButton1 then
                    if button_down then
                        button_down = false
                        prompt:InputHoldEnd()
                    end
                end
            end))
            prompt_ui.Active = true
        end

        if prompt.HoldDuration > 0 then
            local circle_bar = create_circular_progress(fade_out_tweens, fade_in_tweens)
            circle_bar.Parent = resizeable
            if tween_svc then
                local hold_info = TweenInfo.new(prompt.HoldDuration, Enum.EasingStyle.Linear, Enum.EasingDirection.Out)
                table.insert(hold_begin_tweens, tween_svc:Create(circle_bar.Progress, hold_info, { Value = 1 }))
                table.insert(hold_end_tweens, tween_svc:Create(circle_bar.Progress, TWEEN_OUT_HALF, { Value = 0 }))
            end
            table.insert(conns, prompt.PromptButtonHoldBegan:Connect(function()
                for _, tw in ipairs(hold_begin_tweens) do tw:Play() end
            end))
            table.insert(conns, prompt.PromptButtonHoldEnded:Connect(function()
                for _, tw in ipairs(hold_end_tweens) do tw:Play() end
            end))
        end

        table.insert(conns, prompt.Triggered:Connect(function()
            for _, tw in ipairs(fade_out_tweens) do tw:Play() end
        end))
        table.insert(conns, prompt.TriggerEnded:Connect(function()
            for _, tw in ipairs(fade_in_tweens) do tw:Play() end
        end))

        local alive = true
        local function update_ui()
            if not alive then return end
            if prompt.Parent == nil or prompt.Style ~= Enum.ProximityPromptStyle.Default then
                remove_prompt(prompt)
                return
            end
            local prompt_height = 72
            local prompt_width = 72
            local text_padding_right = 24
            local action_y_offset = 0
            local obj_str = prompt.ObjectText or ""
            local act_str = prompt.ActionText or ""
            if obj_str ~= "" then
                action_y_offset = 9
            end
            action_text.Text = act_str
            object_text.Text = obj_str
            if button_text then
                local kc = is_gamepad and prompt.GamepadKeyCode or prompt.KeyboardKeyCode
                local ktxt, ksz = key_label_for(kc)
                button_text.Text = ktxt
                button_text.TextSize = ksz
            end

            text_padding_right = text_padding_right - action_y_offset
            if act_str ~= "" or obj_str ~= "" then
                padding.PaddingRight = UDim.new(0, text_padding_right)
            else
                padding.PaddingRight = UDim.new(0, 0)
            end

            action_text.Position = UDim2.new(0, 0, 0, action_y_offset)
            object_text.Position = UDim2.new(0, 0, 0, -10)

            prompt_ui.Adornee = prompt.Parent
            prompt_ui.Enabled = prompt.Enabled
            prompt_ui.Size = UDim2.fromOffset(prompt_width, prompt_height)
            local off = prompt.UIOffset
            prompt_ui.SizeOffset = Vector2.new(off.X / prompt_width, off.Y / prompt_height)

            task.defer(function()
                if run_svc then
                    run_svc.RenderStepped:Wait()
                    run_svc.RenderStepped:Wait()
                end
                if not alive or prompt_ui.Parent == nil then return end
                local abs_w = frame.AbsoluteSize.X
                if abs_w > 0 then
                    prompt_width = abs_w
                end
                prompt_ui.Size = UDim2.fromOffset(prompt_width, prompt_height)
                local o = prompt.UIOffset
                prompt_ui.SizeOffset = Vector2.new(o.X / prompt_width, o.Y / prompt_height)
            end)
        end

        table.insert(conns, prompt.Changed:Connect(update_ui))
        table.insert(conns, prompt.AncestryChanged:Connect(function()
            if prompt.Parent == nil then
                remove_prompt(prompt)
            else
                prompt_ui.Adornee = prompt.Parent
            end
        end))

        entries[prompt] = {
            cleanup = function()
                if not alive then return end
                alive = false
                for _, c in conns do
                    pcall(function() c:Disconnect() end)
                end
                for _, tw in ipairs(fade_out_tweens) do
                    pcall(function() tw:Play() end)
                end
                pcall(function() prompt_ui:Destroy() end)
            end,
        }

        update_ui()
        if entries[prompt] then
            prompt_ui.Parent = sg
            for _, tw in ipairs(fade_in_tweens) do
                tw:Play()
            end
        end
    end

    pps.PromptShown:Connect(function(prompt, input_type)
        show_prompt(prompt, input_type)
    end)
    pps.PromptHidden:Connect(function(prompt)
        remove_prompt(prompt)
    end)
end
local function preferred_prompt(candidate, current)
    return not current or candidate.alignment > current.alignment
        or (candidate.alignment == current.alignment and candidate.order < current.order)
end
local function prompt_clear(prompt, character, origin, direction)
    local params = RaycastParams.new()
    params.FilterType = Enum.RaycastFilterType.Exclude
    local excluded = {character}
    local holder = prompt.Parent
    if isa(holder, "Attachment") then holder = holder.Parent end
    if holder then table.insert(excluded, holder) end
    while true do
        params.FilterDescendantsInstances = excluded
        local hit = workspace:Raycast(origin, direction, params)
        if not hit then return true end
        local part = hit.Instance
        if not isa(part, "BasePart") or isa(part, "Terrain") or part.Transparency <= 0.95 then
            return false
        end
        table.insert(excluded, part)
    end
end
function prompt_ui_state.input_type()
    local uis = svc("UserInputService")
    if not uis then
        return Enum.ProximityPromptInputType.Keyboard
    end
    local ok, last = pcall(function() return uis:GetLastInputType() end)
    if ok and last then
        local name = last.Name or ""
        if string.sub(name, 1, 7) == "Gamepad" then
            return Enum.ProximityPromptInputType.Gamepad
        end
        if last == Enum.UserInputType.Touch then
            return Enum.ProximityPromptInputType.Touch
        end
    end
    if uis.TouchEnabled and (not uis.KeyboardEnabled or not uis.MouseEnabled) then
        return Enum.ProximityPromptInputType.Touch
    end
    return Enum.ProximityPromptInputType.Keyboard
end
local function step_prompts()
    if not dialog_ui_started then start_dialog_ui() end
    if not prompt_ui_state.started and local_player() then
        prompt_ui_state.started = true
        local ok, f = pcall(G.prompt_ui)
        if ok and f then
            task.spawn(function()
                local run_ok, run_err = xpcall(f, function(e) return tostring(e) end)
                if not run_ok then
                    log("warn", "ProximityPrompt UI: " .. tostring(run_err))
                    prompt_ui_state.start_fallback()
                end
            end)
        else
            if not ok then
                log("warn", "ProximityPrompt UI: " .. tostring(f))
            end
            prompt_ui_state.start_fallback()
        end
    end
    local now = G.time()
    for p, h in holds do
        if not h.done and now - h.t0 >= p.HoldDuration then
            h.done = true
            local player = local_player()
            both(p, "PromptButtonHoldEnded", "PromptButtonHoldEnded", player)
            send_server(p, "PromptButtonHoldEnded")
            both(p, "Triggered", "PromptTriggered", player)
            send_server(p, "Triggered")
        end
    end
    local player = local_player()
    local char = player and player.Character
    local root = char and (char:FindFirstChild("HumanoidRootPart") or char.PrimaryPart)
    local want = {}
    local camera = workspace.CurrentCamera
    if root and camera then
        local origin = root.Position
        local view = camera.CFrame
        local best_key, best_all = {}, nil
        local cands = G.prompts_in_reach(tracked.ProximityPrompt, workspace, origin)
        for i = 1, #cands, 3 do
            local p, order, pos = cands[i], cands[i + 1], cands[i + 2]
            -- UIOffset only positions the drawn widget. Eligibility
            -- and priority use the projected world attachment.
            local _, on_screen = camera:WorldToViewportPoint(pos)
            local sightline = pos - view.Position
            if on_screen and (not p.RequiresLineOfSight or prompt_clear(p, char, view.Position, sightline)) then
                local ex = p.Exclusivity
                local c = { p = p, order = order, alignment = view.LookVector:Dot(sightline.Unit) }
                if ex == Enum.ProximityPromptExclusivity.AlwaysShow then
                    want[p] = true
                elseif ex == Enum.ProximityPromptExclusivity.OneGlobally then
                    if preferred_prompt(c, best_all) then best_all = c end
                else
                    local k = p.KeyboardKeyCode
                    if preferred_prompt(c, best_key[k]) then best_key[k] = c end
                end
            end
        end
        for _, c in best_key do want[c.p] = true end
        if best_all then want[best_all.p] = true end
    end
    local pps = svc("ProximityPromptService")
    if pps and not pps.Enabled then want = {} end
    local input_type = prompt_ui_state.input_type()
    for p in shown_prompts do
        if not want[p] or shown_prompts[p] ~= input_type then
            shown_prompts[p] = nil
            if not want[p] and holds[p] then hold_end(p) end
            if pps then fire(pps, "PromptHidden", p) end
            fire(p, "PromptHidden")
        end
    end
    for p in want do
        if not shown_prompts[p] then
            shown_prompts[p] = input_type
            if pps then fire(pps, "PromptShown", p, input_type) end
            fire(p, "PromptShown", input_type)
        end
    end
end
-- The server hears the client's prompt input (gui_input.rs engine_message).
function M.remote_in(p, player, kind, ...)
    if kind == "SetDialogInUse" and typeof(p) == "Instance" and p:IsA("Dialog") then
        local on = ...
        local set_ = dialog_players[p] or {}
        dialog_players[p] = set_
        set_[player] = on and true or nil
        p.InUse = on == true
        return
    end
    if typeof(p) ~= "Instance" or not p:IsA("ProximityPrompt") then return end
    local svc_ev = ({ Triggered = "PromptTriggered", TriggerEnded = "PromptTriggerEnded",
        PromptButtonHoldBegan = "PromptButtonHoldBegan", PromptButtonHoldEnded = "PromptButtonHoldEnded" })[kind]
    if svc_ev then both(p, kind, svc_ev, player) end
end

---------------------------------------------------------------------- step
-- Drops tracked instances that were destroyed: natively (G.drop_gone), not
-- a Lua call and pcall closure per key (a tree that changes every frame
-- runs this every frame).
local drop_gone = G.drop_gone
local function prune()
    for _, set_ in tracked do drop_gone(set_) end
    drop_gone(shown_prompts, holds, dialog_set, playing_fx, tweening)
    if hover_a and not pcall(function() return hover_a.Parent end) then hover_a = nil end
    if press and not pcall(function() return press.a.Parent end) then press = nil end
    if focused and not pcall(function() return focused.Parent end) then focused = nil G.set_focus(nil) end
    if equipped_tool and not pcall(function() return equipped_tool.Parent end) then equipped_tool = nil end
    drop_gone(styled, style_targets, rule_props, rule_trans, sheet_derives, query_conds, pseudo_kids)
    -- A pressed action that is no longer live, or whose context changed or
    -- moved into or out of a BasePlayerGui, releases here, firing Released
    -- and StateChanged.
    local held = {}
    for a, s in action_state do
        local r = action_press[a]
        local c = a.Parent
        while c ~= nil and not isa(c, "InputContext") do c = c.Parent end
        if s ~= zero_of(a.Type) and (not action_live(a) or (r and (c ~= r.ctx or under_gui(a) ~= r.gui))) then held[#held + 1] = a end
    end
    -- Its press record goes with it: a key pressed later is a new press,
    -- not one tied to the context it was fired under.
    for _, a in held do
        action_press[a] = nil
        set_state(a, zero_of(a.Type))
    end
    -- Entries of actions that left the DOM (destroyed with their context)
    -- drop only after the release above has fired their Released.
    drop_gone(action_state, action_press)
    prune_styles()
end

local last_prune_rev = -1
local function step_all(dt)
    G.profile_step(24, refresh_game)
    local tree_rev, style_rev, vw, vh, hover_sig = G.style_state()
    if tree_rev ~= last_prune_rev then
        last_prune_rev = tree_rev
        G.profile_step(1, prune)
    end
    G.profile_step(12, step_fx)
    if not G.is_client() then
        G.profile_step(14, start_tracking)
        local has_tr = M._step_style_transitions(dt)
        G.profile_step(2, step_styles, style_rev, vw, vh, hover_sig)
        return styles_dirty or has_tr
    end
    local edit = G.is_edit()
    if not edit then G.profile_step(13, step_inspect) end
    G.profile_step(14, start_tracking)
    if not edit then G.profile_step(15, step_topbar) end
    G.profile_step(16, step_focus)
    if not edit then G.profile_step(17, step_tools) end
    G.profile_step(18, step_pages, dt)
    G.profile_step(19, step_drags)
    G.profile_step(20, step_adorns)
    G.profile_step(21, step_mouse)
    if not edit then G.profile_step(22, step_prompts) end
    local has_tr = false
    if edit then
        has_tr = M._step_style_transitions(dt)
        G.profile_step(2, step_styles, style_rev, vw, vh, hover_sig)
    end
    G.profile_step(23, step_ui_buttons)
    return styles_dirty
        or has_tr
        or next(playing_fx) ~= nil
        or next(tweening) ~= nil
        or active_drag ~= nil
        or hover_a ~= nil
        or press ~= nil
        or mouse_moved
        or focused ~= nil
        or next(tracked.Adorn) ~= nil
end

-- The Play server's plugin widgets (plugin_host/widgets_ui.rs, GUI
-- channel 2): their TextBoxes gain and lose focus, as a client's do in
-- step_all (the server has no game GUI of its own to step).
__rs_plugin_gui_step = function()
    if G.is_client() then return end
    local ok, err = pcall(step_focus)
    if not ok then log("error", "gui_input: " .. tostring(err)) end
end

-- Focus changes queued by this frame's presses, fired before the frame's GUI
-- events (a press elsewhere ends typing first: a TextBox's FocusLost comes
-- before the pressed button's Activated, as Studio; Argon reads its port box
-- on FocusLost and connects on Activated).
-- GuiService.TopbarInset's change, right after Camera.ViewportSize's
-- (runtime_ext.rs fire_layout_changes).
function M.step_topbar()
    refresh_game()
    local ok, err = pcall(step_topbar)
    if not ok then log("error", "gui_input topbar: " .. tostring(err)) end
end

function M.focus_now()
    if not G.is_client() then return end
    local ok, err = xpcall(step_focus, debug.traceback)
    if not ok then log("error", "gui_input focus: " .. tostring(err):gsub("\n", " | ")) end
end

-- A GuiButton's MouseButton1Down (down) or MouseButton1Up, fired by Play's
-- GUI events (crates/rustudio-player/src/play_game.rs): its UIButton bindings.
function M.ui_button(btn, down)
    if not G.is_client() then return end
    local ok, err = pcall(ui_button_input, btn, down)
    if not ok then log("error", "gui_input: " .. tostring(err)) end
end

function M.clear_invalid_selection(clear_core, clear_game)
    local gs = svc("GuiService")
    if not gs then return end
    if clear_core then
        if gs_state.selected_core ~= nil then
            set["GuiService.SelectedCoreObject"](gs, "SelectedCoreObject", nil)
        else
            G.set_selected_core(gs, nil)
        end
    end
    if clear_game then
        if gs.SelectedObject ~= nil then
            set["GuiService.SelectedObject"](gs, "SelectedObject", nil)
        else
            selected = nil
            __rs_set_raw(gs, "SelectedObject", nil)
        end
    end
end

function M.step(dt)
    local ok, res = xpcall(step_all, debug.traceback, dt)
    if not ok then
        log("error", "gui_input step: " .. tostring(res):gsub("\n", " | "))
        return true
    end
    return res == true
end

return M
