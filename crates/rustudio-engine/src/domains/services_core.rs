//! Members only Roblox's CoreScripts call (core_scripts.rs runs them from
//! Studio's data model patch): ScriptContext:AddCoreScriptLocal, the
//! DataModel's fast-flag and engine-feature queries,
//! UserInputService:GetPlatform, GuiService:GetNotificationTypeList, and
//! MessageBusService / LocalStorageService (services_core.luau). Each is in
//! the API dump with RobloxScriptSecurity (or LocalUserSecurity: GetFast*,
//! GetEngineFeature); the runtime's security check refuses game scripts
//! before these run.
//!
//! Flag values: the values measured in Studio (`studio_fast_flag` /
//! `studio_fast_int`) first, then Roblox's served client flags when Play
//! loaded them (rustudio_core::client_flags), else the default a CoreScript
//! gives (`DefineFastFlag(name, default)`), and a flag nothing defined reads
//! false / 0 / "" (estimate: the engine's own C++ flags are unknown here).
//! Engine features answer false: they gate engine API newer than what
//! rustudio has, and the CoreScripts take their older path without them
//! (estimate).

use std::collections::HashMap;

use mlua::{Function, Lua, MultiValue, ObjectLike, Table, Value};
use rbx_dom_weak::types::Ref;
use rbx_dom_weak::InstanceBuilder;

use crate::runtime::*;

/// Loads services_core.luau (MessageBusService, LocalStorageService) with
/// the services chunk's helpers, plus `new_object(class)`: a parentless
/// engine-made instance (MessageBusService:Subscribe's MessageBusConnection).
pub(super) fn install(lua: &Lua, rs: &Table) -> mlua::Result<()> {
    rs.set(
        "new_object",
        lua.create_function(|lua, class: String| {
            let r = {
                let mut w = world(lua)?;
                let r = w.dm().dom.insert(Ref::none(), InstanceBuilder::new(class.as_str()).with_name(class.as_str()));
                w.orphans.insert(r);
                r
            };
            inst_value(lua, r)
        })?,
    )?;
    rs.set("guac_policy", lua.create_function(|lua, bundle: String| Ok(guac_policy(lua, &bundle)))?)?;
    rs.set(
        "app_storage_get",
        lua.create_function(|_, key: String| Ok(app_storage_get(&key)))?,
    )?;
    rs.set(
        "app_storage_set",
        lua.create_function(|_, (key, val): (String, String)| {
            app_storage_set(&key, &val);
            Ok(())
        })?,
    )?;
    rs.set(
        "app_storage_flush",
        lua.create_function(|_, ()| {
            app_storage_flush();
            Ok(())
        })?,
    )?;
    // The calling thread's identity, and f() on a new thread at identity `id`
    // (a GetCore handler runs at its registrant's: __rs_core_get_core).
    rs.set("identity", lua.create_function(|lua, ()| Ok(crate::runtime::security::current(lua)))?)?;
    rs.set(
        "spawn_as",
        lua.create_function(|lua, (id, f): (u8, Function)| {
            let th = crate::runtime::domains::assets_cloud::scene::create_thread(lua, f)?;
            crate::runtime::security::set(&th, id);
            crate::runtime::resume(lua, &th, Vec::new());
            Ok(())
        })?,
    )?;
    rs.set(
        "third_party_asset_allowed",
        lua.create_function(|lua, ()| {
            let allowed = world(lua)
                .ok()
                .and_then(|w| {
                    let d = w.d();
                    let asvc = d.find_child(d.dom.root_ref(), "AssetService")?;
                    match d.prop(asvc, "AllowInsertFreeAssets") {
                        Some(rbx_dom_weak::types::Variant::Bool(b)) => Some(b),
                        _ => None,
                    }
                })
                .unwrap_or(true);
            Ok(allowed)
        })?,
    )?;
    rs.set(
        "third_party_purchase_allowed",
        lua.create_function(|_, ()| Ok(rustudio_core::experience_security::third_party_sales_allowed()))?,
    )?;
    rs.set(
        "third_party_teleport_allowed",
        lua.create_function(|_, ()| Ok(rustudio_core::experience_security::third_party_teleports_allowed()))?,
    )?;
    let m: Table = lua.load(include_str!("services_core.luau")).set_name("=rustudio.services.core").call(rs.clone())?;
    lua.set_named_registry_value("svc_core_impl", m)
}

/// GUAC bundles fetched this process (bundle name → its JSON object, None
/// when the fetch failed).
static GUAC: std::sync::Mutex<Option<HashMap<String, Option<String>>>> = std::sync::Mutex::new(None);

/// Held while a GUAC bundle is fetched (by a script's read or by
/// [`prefetch_guac`]): a read that misses the cache waits for a fetch
/// already under way instead of starting its own.
static GUAC_FETCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn guac_cached(bundle: &str) -> Option<Option<String>> {
    GUAC.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(bundle).cloned()
}

/// Fetches `bundle` into the cache unless it is there; the caller holds GUAC_FETCH.
fn guac_fill(bundle: &str) -> Option<String> {
    if let Some(v) = guac_cached(bundle) {
        return v;
    }
    let fetched = fetch_guac(bundle);
    GUAC.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(bundle.to_string(), fetched.clone());
    fetched
}

/// Fetches `bundle` on a thread of its own, so the CoreScripts' first read
/// (AppChatMain reads `app-policy` as StarterScript starts it: a frame
/// waited 145 ms on that request, measured) finds it in the cache. The
/// answer is the one the read would have fetched.
#[cfg(not(target_arch = "wasm32"))]
pub fn prefetch_guac(bundle: &'static str) {
    if cfg!(test) {
        return;
    }
    let _ = std::thread::Builder::new().name("guac-prefetch".into()).spawn(move || {
        let _held = GUAC_FETCH.lock().unwrap_or_else(|e| e.into_inner());
        guac_fill(bundle);
    });
}

/// Persistent `AppStorageService` key-value store across Play sessions so
/// dismissed CoreScript educational tooltips and preferences stay saved.
static APP_STORAGE: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

fn app_storage_init(map: &mut Option<HashMap<String, String>>) -> &mut HashMap<String, String> {
    map.get_or_insert_with(|| {
        #[cfg(not(target_arch = "wasm32"))]
        if !cfg!(test) {
            let path = rustudio_core::assets::cache_dir().join("core-app-storage.json");
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(parsed) = serde_json::from_str::<HashMap<String, String>>(&text) {
                    return parsed;
                }
            }
        }
        HashMap::new()
    })
}

fn app_storage_get(key: &str) -> String {
    let mut guard = APP_STORAGE.lock().unwrap_or_else(|e| e.into_inner());
    app_storage_init(&mut guard).get(key).cloned().unwrap_or_default()
}

fn app_storage_set(key: &str, val: &str) {
    let mut guard = APP_STORAGE.lock().unwrap_or_else(|e| e.into_inner());
    let map = app_storage_init(&mut guard);
    if map.get(key).is_some_and(|cur| cur == val) {
        return;
    }
    map.insert(key.to_string(), val.to_string());
    #[cfg(not(target_arch = "wasm32"))]
    if !cfg!(test) {
        let dir = rustudio_core::assets::cache_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("core-app-storage.json");
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let _ = std::fs::write(path, json);
        }
    }
}

fn app_storage_flush() {
    #[cfg(not(target_arch = "wasm32"))]
    if !cfg!(test) {
        let mut guard = APP_STORAGE.lock().unwrap_or_else(|e| e.into_inner());
        let map = app_storage_init(&mut guard);
        let dir = rustudio_core::assets::cache_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("core-app-storage.json");
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let _ = std::fs::write(path, json);
        }
    }
}

/// The GUAC bundle `bundle` (`app-policy`: the policy CoreScripts read through
/// MemStorageService as `GUAC:<UserId>:<bundle>`), as the player fetches it
/// [verified: RobloxPlayer 0.747 strings "guac-v2/v1/bundles/",
/// "rbxasset://guac/defaultConfigs/GuacDefaultPolicy-"]. Answered
/// anonymously (272 keys for app-policy). None when it can't be read; the
/// caller falls back to its offline default.
fn guac_policy(lua: &Lua, bundle: &str) -> Option<String> {
    if let Some(v) = guac_cached(bundle) {
        return v;
    }
    // Tests stay off the network: a bundle not set with set_guac_for_test is unreadable.
    if cfg!(test) {
        GUAC.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(bundle.to_string(), None);
        return None;
    }
    // (a prefetch under way: its answer)
    crate::runtime::outside_budget(lua, || {
        let _held = GUAC_FETCH.lock().unwrap_or_else(|e| e.into_inner());
        guac_fill(bundle)
    })
}

#[cfg(target_arch = "wasm32")]
fn fetch_guac(_bundle: &str) -> Option<String> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_guac(bundle: &str) -> Option<String> {
    if !bundle.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let mut r = rustudio_account::api::agent().get(&format!("https://apis.roblox.com/guac-v2/v1/bundles/{bundle}")).call().ok()?;
    if r.status() != 200 {
        return None;
    }
    let text = r.body_mut().read_to_string().ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()?.is_object().then_some(text)
}

#[cfg(test)]
pub fn set_guac_for_test(bundle: &str, json: &str) {
    GUAC.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(bundle.to_string(), Some(json.to_string()));
}

/// The fast flags defined in this DataModel (DefineFastFlag / Int / String).
#[derive(Default)]
pub(super) struct FastFlags(HashMap<String, Fast>);

#[derive(Clone)]
enum Fast {
    Flag(bool),
    Int(i64),
    Str(String),
}

fn name_arg(args: &MultiValue, method: &str) -> mlua::Result<String> {
    match arg(args, 1) {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        _ => Err(rt_err(format!("{method}: Argument 1 missing or nil"))),
    }
}

fn one(lua: &Lua, f: Fast) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_iter([match f {
        Fast::Flag(b) => Value::Boolean(b),
        Fast::Int(i) => crate::lua_int(i),
        Fast::Str(s) => Value::String(lua.create_string(s)?),
    }]))
}

fn studio_fast_flag(flag: &str) -> Option<bool> {
    match flag {
        // Measured live in Studio 0.747/0.748 (StudioAppSettings.json + StudioIxpSettings.json):
        // Chrome Unibar TopBar, ChatInputBarV2, BubbleChatConfiguration children, channel tabs,
        // SettingsHub Gallery tab, People grid view, and blue Resume button with focus nav.
        "EnableInGameMenuChrome"
        | "AddTopBarScrim"
        | "ExpChatNewInputBar4"
        | "SetUpBubbleChatConfigurationChildProperties"
        | "ExpChatAlignSystemMessageStyling"
        | "ExpChatChannelTabSizingUpdate2"
        | "ExpChatChannelTabRefactor2"
        | "ExpChatFixChannelTabsMidExperienceToggle"
        | "ExpChatUseChannelTabsStore6"
        // ChatInputBarV2: round custom send button, pill corners and truncation
        | "ExpChatInputBarV2CustomSendButton"
        | "ExpChatInputBarV2CornerAndTruncationFix"
        | "ExpChatPresetButtonOldInputBarV2"
        | "ExpChatPresetButtonGlobalTabFix"
        // SettingsHub: Gallery tab (Captures -> Gallery)
        | "IGMChangeCapturesToGallery"
        | "IGMChangeGalleryHeaderIcon"
        | "UpdateGalleryIcon"
        | "GalleryStopGap"
        | "EnableCapturesGalleryRetrievalCoreScript_v3"
        | "EnableCapturesGalleryRetrieval2"
        | "EnableSettingsHubUIDelegateRollout"
        | "EnableSystemScrimInSettingsHub"
        // SettingsHub: People tab grid/card layout
        | "RefactorPeoplePage9"
        | "AddPeoplePageCardLayout4"
        | "EnableSettingsHubCreateReactPage2"
        | "EnablePeoplePageButtonOnMount"
        | "NewPeoplePageIcons5"
        | "RenderPeoplePageOnTabSwitch"
        | "PeoplePageCardMenuUseVisibleProperty"
        | "FixPeoplePageCardTooltip"
        | "PeoplePagePostponeInitialRender"
        | "PeoplePageRemoveSkeletons"
        | "PeoplePageRemoveUseMemoElements"
        | "PeopleCardsEnableVirtualizedGrid"
        // SettingsHub: MenuButtons (blue Resume + focus navigation)
        | "RelocateMobileMenuButtons4"
        | "AddTraversalHistoryReactMenuButtons"
        | "MenuButtonsMountWithIEM"
        | "MenuButtonsCheckVisibilityBeforeMount"
        | "MenuButtonsCheckVisibilityBeforeMount2"
        | "MenuButtonsUseKeyImages"
        | "MenuButtonsDisconnectGamepadConnected"
        | "MenuButtonsReplaceUseEffect"
        | "MenuButtonsSkipAnimation"
        | "MenuButtonsIncreaseIconSize"
        | "RefactorMenuConfirmationButtons5"
        | "IEMFocusNavSupportNewButtons2"
        | "IEMFocusNavToButtons"
        | "IEMFocusNavPeoplePageToButtons"
        | "IEMTabFocusNav"
        // Built-in TerrainEditor: MaterialGrid forwards AutomaticSize/ScrollingDirection to its Grid pane.
        | "MaterialGridExtraProps2"
        // Studio 0.748 built-in plugin lazy startup flags (StudioAppSettings.json):
        // defer mounting React/Rodux trees until first user interaction via PluginLoaderBuilder.
        | "ImprovePluginSpeedPivotEditor"
        | "ImprovePluginSpeed_AssetManager"
        | "ImprovePluginSpeed_TagEditor"
        | "ImprovePluginSpeed_ManageCollaborators"
        | "FoundationLazyOverlayLoading"
        // Studio 0.748 GameSettings flags (StudioAppSettings.json + live Studio 0.748):
        // GameSettingsExperienceGuidelines is asserted by BrowserUtils.OpenExperienceQuestionnaire
        // (Additional Settings / CreatorHub page) and BasicInfoPage.Components.Guidelines.
        | "GameSettingsExperienceGuidelines"
        | "PruneGameSettings"
        | "RemoveGameSettingsMonetizationPage"
        | "RemoveGameSettingsPermissionsBanner"
        | "RemoveQuestionnaireFromGameSettings"
        | "EnableRestartServersRedirectInGameSettings"
        | "GameSettingsAddCreatorHubLinkToFooter"
        | "GameSettingsGameToExperience"
        | "GameSettingsEditableApiRemoveIdVerification"
        | "GameSettingsRenameOptions"
        | "EnableDeveloperAdsStatsApiMonetizationPageFix" => Some(true),
        "MenuButtonsUseGreyResumeButton"
        | "PeoplePageEnablePersonSignalStore"
        | "ChatTranslationShowFTUX" => Some(false),
        _ => None,
    }
}

fn studio_fast_int(flag: &str) -> Option<i64> {
    match flag {
        // Measured live in Studio 0.748 (StudioAppSettings.json):
        "RelocateMobileMenuButtonsVariant" => Some(2),
        // CoreScripts React work slice. Roblox ships 15 ms (live client and
        // Studio settings), but our Luau runs that much work slower, and at
        // 144 Hz a 15 ms slice drops frames when menus mount. Use React's
        // upstream 5 ms slice: same UI, the work spreads over more frames.
        "ReactSchedulerYieldInterval2" => Some(5),
        // Built-in Toolbox & TerrainEditor FastInt defaults (measured live in Studio 0.748:
        // returning 0 breaks Toolbox Essential section limit=0 / modulo-by-zero insert yielding,
        // and SmoothTerrainMaxCppRegion < selection volume forces TerrainEditor RegionTransform
        // out of LiveEdit into simpleMove, which pastes without clearing the source region):
        "ToolboxHomeViewInitialPageSize" => Some(30),
        "ToolboxAutocompleteDropdownSize" => Some(6),
        "ToolboxYieldInsertPerInstanceModulus" => Some(500),
        "ToolboxAssetDependencyGrantEventTimeout" => Some(5),
        "ToolboxMaxManualRetryAttempts" => Some(3),
        "SmoothTerrainMaxCppRegion" => Some(67_108_864),
        "SmoothTerrainMaxLuaRegion" => Some(4_194_304),
        "TerrainEditorMaxImportVolumeMegaVoxels" => Some(256),
        _ => None,
    }
}

fn studio_engine_feature(feature: &str) -> bool {
    matches!(
        feature,
        // Measured live in Studio 0.747/0.748
        "InGameChromeSignalAPI"
            | "EnablePerBubbleCustomization"
            | "EnableDisplayBubble"
            | "EnableChatInputBarConfigurationAutocompleteEnabled"
            | "EnableBubbleChatFromChatService"
            | "DeviceSafeInsetsSupportLuaApp"
            | "GuiHidingApiSupport"
            | "CoreAttributes"
            | "AvatarChatServiceEnabled"
            | "AddPeoplePageLayoutSettings"
            | "CoreScriptGalleryRetrieval"
            | "InGameMenuStateStorageKey"
    )
}

/// The DataModel's PlaceId (a `_PlaceFilter` flag's test).
fn place_id(lua: &Lua) -> mlua::Result<i64> {
    let w = world(lua)?;
    let d = w.d();
    Ok(match d.prop(d.dom.root_ref(), "PlaceId") {
        Some(rbx_dom_weak::types::Variant::Int64(i)) => i,
        _ => 0,
    })
}

/// Roblox's served value of fast flag `name`, of `like`'s kind
/// (rustudio_core::client_flags, loaded when the CoreScripts start).
fn served_flag(lua: &Lua, name: &str, like: &Fast) -> mlua::Result<Option<Fast>> {
    let Some(f) = rustudio_core::client_flags::current() else { return Ok(None) };
    let place = place_id(lua)?;
    Ok(match like {
        Fast::Flag(_) => f.flag(name, place).map(Fast::Flag),
        Fast::Int(_) => f.int(name, place).map(Fast::Int),
        Fast::Str(_) => f.string(name, place).map(Fast::Str),
    })
}

/// A flag's value when nothing defined it: Studio's measured value, else
/// Roblox's served one.
fn known_flag(lua: &Lua, name: &str, like: &Fast) -> mlua::Result<Option<Fast>> {
    let studio = match like {
        Fast::Flag(_) => studio_fast_flag(name).map(Fast::Flag),
        Fast::Int(_) => studio_fast_int(name).map(Fast::Int),
        Fast::Str(_) => None,
    };
    match studio {
        Some(v) => Ok(Some(v)),
        None => served_flag(lua, name, like),
    }
}

pub(super) fn get_global_flag(lua: &Lua, method: &str, flag: &str) -> mlua::Result<MultiValue> {
    let defined = super::state(lua)?.fast_flags.0.get(flag).cloned();
    if method == "GetFFlag" {
        let b = match defined {
            Some(Fast::Flag(b)) => b,
            _ => matches!(known_flag(lua, flag, &Fast::Flag(false))?, Some(Fast::Flag(true))),
        };
        return Ok(MultiValue::from_iter([Value::Boolean(b)]));
    }
    let s = match defined {
        Some(Fast::Str(s)) => s,
        Some(Fast::Int(i)) => i.to_string(),
        Some(Fast::Flag(b)) => b.to_string(),
        None => if let Some(i) = studio_fast_int(flag) {
            i.to_string()
        } else if let Some(s) = rustudio_core::client_flags::current().and_then(|f| {
            use rustudio_core::client_flags::Kind;
            let place = place_id(lua).unwrap_or(0);
            [Kind::Str, Kind::Int, Kind::Flag].iter().find_map(|k| f.raw(*k, flag, place)).map(|s| s.to_string())
        }) {
            s
        } else {
            match flag {
                "InGameGlobalGuiInset" => "36".to_string(),
                "FriendRequestNotificationThrottle" => "5".to_string(),
                "NewDevConsoleMaxGraphCount" => "60".to_string(),
                "NewDevConsoleMaxLogCount" | "NewDevConsoleMaxHttpCount" => "500".to_string(),
                "StudioSearchWithoutInsertionTimeSeconds" => "60".to_string(),
                "FileMaxSizeBytes" => "20971520".to_string(),
                // The player's compiled-in default (engine_flags.rs `engine_variable`).
                _ => rustudio_core::engine_flags::engine_variable(flag).unwrap_or_default().to_string(),
            }
        },
    };
    Ok(MultiValue::from_iter([Value::String(lua.create_string(s)?)]))
}

pub(super) fn call(lua: &Lua, owner: &str, name: &str, args: &MultiValue) -> mlua::Result<MultiValue> {
    // RunService:setThrottleFramerateEnabled / getThrottleFramerateEnabled:
    // CoreScripts throttle the frame rate while their page isn't focused;
    // the host paces frames by the flag (runtime::THROTTLE_FRAMERATE).
    match (owner, name) {
        ("RunService", "setThrottleFramerateEnabled") => {
            let on = matches!(arg(args, 1), Value::Boolean(true));
            crate::runtime::THROTTLE_FRAMERATE.store(on, std::sync::atomic::Ordering::Relaxed);
            return Ok(MultiValue::new());
        }
        ("RunService", "getThrottleFramerateEnabled") => {
            let on = crate::runtime::THROTTLE_FRAMERATE.load(std::sync::atomic::Ordering::Relaxed);
            return Ok(MultiValue::from_iter([Value::Boolean(on)]));
        }
        _ => {}
    }
    if matches!(
        owner,
        "MessageBusService"
            | "MessageBusConnection"
            | "LocalStorageService"
            | "LinkingService"
            | "StarterGui"
            | "RunService"
            | "IXPService"
            | "MemStorageService"
            | "MemStorageConnection"
            | "RbxAnalyticsService"
            | "SessionService"
            | "ExperienceService"
            | "AppUpdateService"
            | "PolicyService"
            | "SafetyService"
            | "PermissionsService"
            | "UserGameSettings"
            | "ThirdPartyUserService"
            | "NotificationService"
            | "AdService"
            | "AchievementService"
            | "Animator"
            | "CaptureService"
            | "HttpService"
            | "HttpRequest"
            | "AvatarEditorService"
            | "GenericChallengeService"
            | "AvatarChatService"
            | "VideoCaptureService"
            | "CoreGui"
            | "EventIngestService"
            | "SocialService"
            | "GroupService"
            | "AvatarCreationService"
            | "MarketplaceService"
            | "PlayerScripts"
            | "TelemetryService"
            | "AudioFocusService"
            | "SoundService"
            | "MaterialService"
            | "ScriptProfilerService"
    ) {
        let m: Table = lua.named_registry_value("svc_core_impl")?;
        if let Ok(f) = m.get::<Function>(format!("{owner}.{name}")) {
            return f.call(args.clone());
        }
    }
    match name {
        "GetTextSize" => {
            if world(lua).is_ok_and(|w| w.side == Side::Server) {
                let v2_new: Function = lua.globals().get::<Table>("Vector2")?.get("new")?;
                return Ok(MultiValue::from_iter([v2_new.call::<Value>((0.0, 0.0))?]));
            }
            let text = match arg(args, 1) {
                Value::String(s) => s.to_str()?.to_string(),
                _ => return Err(rt_err("GetTextSize: Argument 1 missing or nil")),
            };
            let size = match arg(args, 2) {
                Value::Integer(n) => n as f32,
                Value::Number(n) => n as f32,
                _ => return Err(rt_err("GetTextSize: Argument 2 missing or nil")),
            };
            let font_name = match arg(args, 3) {
                Value::UserData(u) => u.get::<String>("Name").unwrap_or_else(|_| "SourceSans".into()),
                Value::Table(t) => t.get::<String>("Name").unwrap_or_else(|_| "SourceSans".into()),
                Value::String(s) => s.to_str().map(|x| x.to_string()).unwrap_or_else(|_| "SourceSans".into()),
                _ => "SourceSans".into(),
            };
            let frame_w = match arg(args, 4) {
                Value::UserData(u) => u.get::<f64>("X").unwrap_or(0.0) as f32,
                Value::Table(t) => t.get::<f64>("X").unwrap_or(0.0) as f32,
                _ => 0.0,
            };
            let fk = crate::gui::legacy_face_key(&font_name);
            let [w, h] = crate::gui::measure_text_string(&text, size, &fk, frame_w, false);
            let v2_new: Function = lua.globals().get::<Table>("Vector2")?.get("new")?;
            Ok(MultiValue::from_iter([v2_new.call::<Value>((w as f64, h as f64))?]))
        }
        "GetTextBoundsAsync" => {
            if world(lua).is_ok_and(|w| w.side == Side::Server) {
                return Err(rt_err("Typesetting is not enabled in this DataModel"));
            }
            let p = opt_inst(&arg(args, 1))
                .ok_or_else(|| rt_err("GetTextBoundsAsync: GetTextBoundsParams expected"))?;
            let (text, size, fk, width, rich) = {
                let w = world(lua)?;
                let d = w.d();
                let text = match d.prop(p, "Text") {
                    Some(rbx_dom_weak::types::Variant::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let raw_size = match d.prop(p, "Size") {
                    Some(rbx_dom_weak::types::Variant::Float32(n)) => n,
                    Some(rbx_dom_weak::types::Variant::Float64(n)) => n as f32,
                    Some(rbx_dom_weak::types::Variant::Int32(n)) => n as f32,
                    _ => 20.0,
                };
                let size = if !raw_size.is_finite() || raw_size < 1.0 {
                    1.0
                } else {
                    raw_size.min(100.0)
                };
                let width = match d.prop(p, "Width") {
                    Some(rbx_dom_weak::types::Variant::Float32(n)) => n,
                    Some(rbx_dom_weak::types::Variant::Float64(n)) => n as f32,
                    Some(rbx_dom_weak::types::Variant::Int32(n)) => n as f32,
                    _ => 0.0,
                };
                let rich = matches!(d.prop(p, "RichText"), Some(rbx_dom_weak::types::Variant::Bool(true)));
                let fk = match d.prop(p, "Font") {
                    Some(rbx_dom_weak::types::Variant::Font(f)) => {
                        let wt = match f.weight {
                            rbx_dom_weak::types::FontWeight::Thin => 100,
                            rbx_dom_weak::types::FontWeight::ExtraLight => 200,
                            rbx_dom_weak::types::FontWeight::Light => 300,
                            rbx_dom_weak::types::FontWeight::Regular => 400,
                            rbx_dom_weak::types::FontWeight::Medium => 500,
                            rbx_dom_weak::types::FontWeight::SemiBold => 600,
                            rbx_dom_weak::types::FontWeight::Bold => 700,
                            rbx_dom_weak::types::FontWeight::ExtraBold => 800,
                            rbx_dom_weak::types::FontWeight::Heavy => 900,
                            _ => 400,
                        };
                        let italic = matches!(f.style, rbx_dom_weak::types::FontStyle::Italic);
                        crate::gui::normalize_face_key(&f.family, wt, italic)
                    }
                    _ => crate::gui::legacy_face_key("SourceSans"),
                };
                (text, size, fk, width, rich)
            };
            let [w, h] = crate::gui::measure_text_string(&text, size, &fk, width, rich);
            let v2_new: Function = lua.globals().get::<Table>("Vector2")?.get("new")?;
            Ok(MultiValue::from_iter([v2_new.call::<Value>((w as f64, h as f64))?]))
        }
        "GetTextSizeOffsetAsync" => Ok(MultiValue::from_iter([Value::Number(0.0)])),
        "OpenScreenshotsFolder" => Ok(MultiValue::new()),
        "GetMaxQualityLevel" => Ok(MultiValue::from_iter([Value::Integer(22)])),
        "AddCoreScriptLocal" => {
            let script = name_arg(args, name)?;
            let parent = opt_inst(&arg(args, 2)).unwrap_or(Ref::none());
            if start_core_script(lua, &script, parent)?.is_none() {
                return Err(rt_err(format!("AddCoreScriptLocal: no CoreScript named '{script}'")));
            }
            Ok(MultiValue::new())
        }
        "LoadLocalAsset" => {
            let uri = name_arg(args, name)?;
            let bytes = if let Some(b) = rustudio_core::studio_vfs::read_uri(&uri) {
                b.as_ref().clone()
            } else {
                #[cfg(target_arch = "wasm32")]
                {
                    return Err(rt_err(format!("LoadLocalAsset {uri}: not in loaded web Studio bundle")));
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let path = rustudio_core::assets::resolve(&uri, None)
                        .ok_or_else(|| rt_err(format!("LoadLocalAsset: could not resolve '{uri}'")))?;
                    std::fs::read(&path).map_err(|e| rt_err(format!("LoadLocalAsset {uri}: {e}")))?
                }
            };
            let mut dom = rustudio_core::doc::Document::decode(&bytes)
                .map_err(|e| rt_err(format!("LoadLocalAsset {uri}: {e}")))?;
            let first = dom
                .root()
                .children()
                .first()
                .copied()
                .ok_or_else(|| rt_err(format!("LoadLocalAsset {uri}: empty model")))?;
            let (r, holder) = {
                let mut w = world(lua)?;
                let holder = w.dm().dom.insert(Ref::none(), InstanceBuilder::new("Folder").with_name("_tmp_local_asset"));
                dom.transfer(first, &mut w.dm().dom, holder);
                w.orphans.insert(first);
                (first, holder)
            };
            set_parent(lua, r, Ref::none())?;
            if let Ok(mut w) = world(lua) {
                w.dm().dom.destroy(holder);
            }
            Ok(MultiValue::from_iter([inst_value(lua, r)?]))
        }
        "GetLocalFileContents" => {
            let uri = name_arg(args, name)?;
            let bytes = if let Some(b) = rustudio_core::studio_vfs::read_uri(&uri) {
                b.as_ref().clone()
            } else {
                #[cfg(target_arch = "wasm32")]
                {
                    return Err(rt_err(format!("GetLocalFileContents {uri}: not in loaded web Studio bundle")));
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let path = rustudio_core::assets::resolve(&uri, None)
                        .ok_or_else(|| rt_err(format!("GetLocalFileContents: could not resolve '{uri}'")))?;
                    std::fs::read(&path).map_err(|e| rt_err(format!("GetLocalFileContents {uri}: {e}")))?
                }
            };
            Ok(MultiValue::from_iter([Value::String(lua.create_string(bytes)?)]))
        }
        "DefineFastFlag" | "DefineFastInt" | "DefineFastString" => {
            let flag = name_arg(args, name)?;
            let default = match (name, arg(args, 2)) {
                ("DefineFastFlag", Value::Boolean(b)) => Fast::Flag(b),
                ("DefineFastInt", Value::Integer(i)) => Fast::Int(i as i64),
                ("DefineFastInt", Value::Number(n)) => Fast::Int(n as i64),
                ("DefineFastString", Value::String(s)) => Fast::Str(s.to_str()?.to_string()),
                _ => return Err(rt_err(format!("{name}: Argument 2 missing or nil"))),
            };
            let known = known_flag(lua, &flag, &default)?;
            let v = super::state(lua)?.fast_flags.0.entry(flag).or_insert(known.unwrap_or(default)).clone();
            one(lua, v)
        }
        "GetFastFlag" | "GetFastInt" | "GetFastString" => {
            let flag = name_arg(args, name)?;
            let defined = super::state(lua)?.fast_flags.0.get(&flag).cloned();
            let kind = match name {
                "GetFastFlag" => Fast::Flag(false),
                "GetFastInt" => Fast::Int(0),
                _ => Fast::Str(String::new()),
            };
            let defined = match defined {
                Some(v) => Some(v),
                None => known_flag(lua, &flag, &kind)?,
            };
            let v = match (name, defined) {
                ("GetFastFlag", Some(v @ Fast::Flag(_)))
                | ("GetFastInt", Some(v @ Fast::Int(_)))
                | ("GetFastString", Some(v @ Fast::Str(_))) => v,
                (_, _) => kind,
            };
            one(lua, v)
        }
        // A flag's served version: rustudio serves none.
        "SetFlagVersion" => {
            name_arg(args, name)?;
            Ok(MultiValue::new())
        }
        // No Roblox play session behind a local Play (estimate: empty).
        "GetPlaySessionId" => Ok(MultiValue::from_iter([Value::String(lua.create_string("")?)])),
        // Studio's client answers the platform Studio runs on; rustudio
        // answers Windows off macOS, the platform whose Studio it follows
        // elsewhere (estimate).
        "GetPlatform" => {
            let platform = if cfg!(target_os = "macos") { 1 } else { 0 };
            Ok(MultiValue::from_iter([super::enum_val(lua, "Platform", platform)?]))
        }
        // The app's notification types by name. Only the two Roblox's own
        // test double (Modules/TestHelpers/MockGuiService.lua) lists are known.
        "GetNotificationTypeList" => {
            let t = lua.create_table()?;
            t.set("NATIVE_EXIT", 35)?;
            t.set("RESTART_APP", 41)?;
            Ok(MultiValue::from_iter([Value::Table(t)]))
        }
        // "GetEngineFeature"
        _ => {
            let feat = name_arg(args, name)?;
            Ok(MultiValue::from_iter([Value::Boolean(studio_engine_feature(&feat))]))
        }
    }
}
