//! Engine API domain: players_chat (Player, Players, StarterPlayer, Teams,
//! the legacy Chat service, TextChatService and its whole TextChat stack,
//! LocalizationService / LocalizationTable / Translator, PlayerViewService).
//! See crates/rustudio-engine/src/domains/mod.rs for the hook contract and
//! checks/parity/players_chat.md for what was measured in Studio.
//!
//! Studio-mode behaviour, where Roblox's backend can't be used for real:
//! - Bans (Players:BanAsync / UnbanAsync) validate their config exactly as
//!   Studio does and then skip the request, printing Studio's "will succeed
//!   on production game servers" line; GetBanHistoryAsync prints its line
//!   and fails as in a test environment. Nothing is ever sent to Roblox.
//! - Groups / friends / user lookups go through the signed-in login session
//!   (players_chat_web.rs), read-only, yielding like Studio.
//! - Chat isn't filtered (Studio has no filter); chat never leaves the
//!   machine: SendAsync crosses from the client runtime to the server one
//!   inside the Play session (play_game.rs) and back.
//! - Legacy DataPersistence (Player:SaveX / LoadX) warns it's deprecated
//!   and keeps nothing, as Studio.
#![allow(unused_imports, unused_variables)]


use mlua::{Function, Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};

use crate::runtime::*;

#[path = "players_chat_web.rs"]
mod web;
#[path = "players_chat_loc.rs"]
pub mod loc;

const LUAU: &str = include_str!("players_chat.luau");
const LUAU_UI: &str = include_str!("players_chat_ui.luau");

pub const METHODS: &[(&str, &str)] = &[
    // Player (Rust: no yield)
    ("AddReplicationFocus", "Player"),
    ("RemoveReplicationFocus", "Player"),
    ("ClearCachedAvatarAppearance", "Player"),
    ("GetCameraState", "Player"),
    ("GetData", "Player"),
    ("GetJoinData", "Player"),
    ("IsVerified", "Player"),
    ("PromptAgeCheck", "Player"),
    ("SetSuperSafeChat", "Player"),
    ("LoadCharacterAppearance", "Player"),
    ("LoadBoolean", "Player"),
    ("LoadNumber", "Player"),
    ("LoadString", "Player"),
    ("LoadInstance", "Player"),
    ("SaveBoolean", "Player"),
    ("SaveNumber", "Player"),
    ("SaveString", "Player"),
    ("SaveInstance", "Player"),
    ("loadBoolean", "Player"),
    ("loadNumber", "Player"),
    ("loadString", "Player"),
    ("loadInstance", "Player"),
    ("saveBoolean", "Player"),
    ("saveNumber", "Player"),
    ("saveString", "Player"),
    ("saveInstance", "Player"),
    ("WaitForDataReady", "Player"),
    ("waitForDataReady", "Player"),
    // Players
    ("GetPlayerFromCharacter", "Players"),
    ("getPlayerFromCharacter", "Players"),
    ("playerFromCharacter", "Players"),
    ("GetUserThumbnailAsync", "Players"),
    ("GetProfileConfigurationFromUserIdAsync", "Players"),
    // Teams
    ("RebalanceTeams", "Teams"),
    // PlayerViewService
    ("GetDeviceCameraCFrame", "PlayerViewService"),
    // LocalizationTable / Translator / LocalizationService (players_chat_loc.rs)
    ("GetContents", "LocalizationTable"),
    ("SetContents", "LocalizationTable"),
    ("GetEntries", "LocalizationTable"),
    ("SetEntries", "LocalizationTable"),
    ("GetString", "LocalizationTable"),
    ("GetTranslator", "LocalizationTable"),
    ("SetEntry", "LocalizationTable"),
    ("SetEntryValue", "LocalizationTable"),
    ("SetEntryKey", "LocalizationTable"),
    ("SetEntrySource", "LocalizationTable"),
    ("SetEntryContext", "LocalizationTable"),
    ("SetEntryExample", "LocalizationTable"),
    ("RemoveEntry", "LocalizationTable"),
    ("RemoveEntryValue", "LocalizationTable"),
    ("RemoveKey", "LocalizationTable"),
    ("RemoveTargetLocale", "LocalizationTable"),
    ("FormatByKey", "Translator"),
    ("Translate", "Translator"),
    ("RobloxOnlyTranslate", "Translator"),
    ("GetTableEntries", "LocalizationService"),
    ("GetCorescriptLocalizations", "LocalizationService"),
    ("GetIsLoadingInternalTranslations", "LocalizationService"),
    ("SetRobloxLocaleId", "LocalizationService"),
    ("IsLoadingInternalTranslationsSettingChanged", "LocalizationService"),
    ("StartTextScraper", "LocalizationService"),
    ("StopTextScraper", "LocalizationService"),
    // Player / Players CoreScript members
    ("GetFriendStatus", "Player"),
    ("HasBlockedPlayer", "Player"),
    ("HasSpawnEffectPlayed", "Player"),
    ("GetBlockListInitialized", "Player"),
    ("SetBlockListInitialized", "Player"),
    ("AddToBlockList", "Player"),
    ("UpdatePlayerBlocked", "Player"),
    ("RequestFriendship", "Player"),
    ("RevokeFriendship", "Player"),
    ("GetUnder13", "Player"),
    ("GetGlobalUserId", "Player"),
    ("GetCanManageAsync", "Player"),
    ("GetSeatRequested", "Player"),
    ("GetToolRequested", "Player"),
    ("NotifyAgeCheckPassed", "Player"),
    ("SetChatTranslationSettingsLocaleId", "Player"),
    ("SetExperienceSettingsLocaleId", "Player"),
    ("SetHasRobloxSubscription", "Player"),
    ("SetMembershipType", "Player"),
    ("SetModerationAccessKey", "Player"),
    ("Chat", "Players"),
    ("TeamChat", "Players"),
    ("WhisperChat", "Players"),
    ("ReportAbuse", "Players"),
    ("ReportAbuseV3", "Players"),
    ("ReportAvatarAbuse", "Players"),
    ("ReportChatAbuse", "Players"),
    ("SetChatStyle", "Players"),
    ("SetLocalPlayerInfo", "Players"),
    // TextChatService CoreScript members
    ("ChatIsLoaded", "TextChatService"),
    ("GetTextChannelWindows", "TextChatService"),
    ("HasAllocatedUniverseChatContext", "TextChatService"),
    ("IsProtectedChatEnabled", "TextChatService"),
    ("SendEnableChatButtonClicked", "TextChatService"),
    ("SendEnableChatButtonShown", "TextChatService"),
    ("SendExpChatLoadSuccess", "TextChatService"),
    ("SendExpChatMessageClientRendered", "TextChatService"),
    ("SendExpChatWindowScroll", "TextChatService"),
    ("SendExpChatWindowStatusChange", "TextChatService"),
    ("SendTextChatCommandClientSent", "TextChatService"),
    ("setModerationModeEnabled", "TextChatService"),
    ("CanUsersWhisperAsync", "TextChatService"),
    ("GetChatableUserCountAsync", "TextChatService"),
    ("GetPresetsAsync", "TextChatService"),
    ("OnUserChatSettingUpdateAsync", "TextChatService"),
    ("SetAbsolutePosition", "ChannelTabsConfiguration"),
    ("SetAbsoluteSize", "ChannelTabsConfiguration"),
    // Legacy Chat CoreScript members
    ("ChatLocal", "Chat"),
    ("GetShouldUseLuaChat", "Chat"),
    ("ReconcileCommunicationAccess", "Chat"),
    ("RequestModerationModeEnabled", "Chat"),
];

/// Written in Luau (players_chat.luau) because they yield or run callbacks.
pub const LUA_METHODS: &[(&str, &str)] = &[
    ("Kick", "Player"),
    ("LoadCharacter", "Player"),
    ("LoadCharacterAsync", "Player"),
    ("LoadCharacterBlocking", "Player"),
    ("LoadCharacterWithHumanoidDescription", "Player"),
    ("LoadCharacterWithHumanoidDescriptionAsync", "Player"),
    ("LoadCharacterWithAvatarRulesAsync", "Player"),
    ("RequestStreamAroundAsync", "Player"),
    ("IsInGroup", "Player"),
    ("IsInGroupAsync", "Player"),
    ("GetRankInGroup", "Player"),
    ("GetRankInGroupAsync", "Player"),
    ("GetRoleInGroup", "Player"),
    ("GetRoleInGroupAsync", "Player"),
    ("IsFriendsWith", "Player"),
    ("IsFriendsWithAsync", "Player"),
    ("IsBestFriendsWith", "Player"),
    ("GetFriendsOnline", "Player"),
    ("GetFriendsOnlineAsync", "Player"),
    ("GetFriendsInServerAsync", "Player"),
    ("GetFriendsInUniverseAsync", "Player"),
    ("GetFriendsWhoPlayedAsync", "Player"),
    ("GetUserIdFromNameAsync", "Players"),
    ("GetNameFromUserIdAsync", "Players"),
    ("GetFriendsAsync", "Players"),
    ("GetCharacterAppearanceAsync", "Players"),
    ("GetCharacterAppearanceInfoAsync", "Players"),
    ("GetHumanoidDescriptionFromUserId", "Players"),
    ("GetHumanoidDescriptionFromUserIdAsync", "Players"),
    ("GetHumanoidDescriptionFromOutfitId", "Players"),
    ("GetHumanoidDescriptionFromOutfitIdAsync", "Players"),
    ("CreateHumanoidModelFromDescription", "Players"),
    ("CreateHumanoidModelFromDescriptionAsync", "Players"),
    ("CreateHumanoidModelFromUserId", "Players"),
    ("CreateHumanoidModelFromUserIdAsync", "Players"),
    ("BanAsync", "Players"),
    ("UnbanAsync", "Players"),
    ("GetBanHistoryAsync", "Players"),
    ("RegisterChatCallback", "Chat"),
    ("InvokeChatCallback", "Chat"),
    ("SetBubbleChatSettings", "Chat"),
    ("CanUserChatAsync", "Chat"),
    ("CanUsersChatAsync", "Chat"),
    ("FilterStringAsync", "Chat"),
    ("FilterStringForBroadcast", "Chat"),
    ("FilterStringForPlayerAsync", "Chat"),
    ("Chat", "Chat"),
    ("CanUserChatAsync", "TextChatService"),
    ("CanUsersChatAsync", "TextChatService"),
    ("CanUsersDirectChatAsync", "TextChatService"),
    ("GetChatGroupsAsync", "TextChatService"),
    ("DisplayBubble", "TextChatService"),
    ("SendAsync", "TextChannel"),
    ("SendInternalAsync", "TextChannel"),
    ("SendDictatedSpeechAsync", "TextChannel"),
    ("SendPresetAsync", "TextChannel"),
    ("DisplaySystemMessage", "TextChannel"),
    ("AddUserAsync", "TextChannel"),
    ("SetDirectChatRequester", "TextChannel"),
    ("DeriveNewMessageProperties", "ChatWindowConfiguration"),
    ("GetTranslatorForPlayerAsync", "LocalizationService"),
    ("GetTranslatorForPlayer", "LocalizationService"),
    ("GetTranslatorForLocaleAsync", "LocalizationService"),
    ("GetCountryRegionForPlayerAsync", "LocalizationService"),
];

pub const EVENTS: &[(&str, &str)] = &[
    ("Chatted", "Chat"),
    ("BubbleChatSettingsChanged", "Chat"),
    ("PlayerChatAvailabilityStatusChanged", "Chat"),
    ("ReconcileCommunicationAccessCompleted", "Chat"),
    ("TimeoutChatAttempt", "Chat"),
    ("SendingMessage", "TextChatService"),
    ("MessageReceived", "TextChatService"),
    ("BubbleDisplayed", "TextChatService"),
    ("MessageReceived", "TextChannel"),
    ("Triggered", "TextChatCommand"),
    // Never fired in a Studio Play test (no membership / subscription
    // changes happen there), as in Studio.
    ("PlayerMembershipChanged", "Players"),
    // (Studio didn't fire it on a respawn in its Play test either.)
    ("EmotesLoaded", "Player"),
    ("UserSubscriptionStatusChanged", "Players"),
    ("AutoTranslateWillRun", "LocalizationService"),
    ("FriendStatusChanged", "Player"),
    ("BlockListChanged", "Player"),
    ("CloudEditSelectionChanged", "Player"),
    ("InstancePinned", "Player"),
    ("InstanceUnpinned", "Player"),
    ("SimulationRadiusChanged", "Player"),
    ("StreamingPinComplete", "Player"),
    ("FriendRequestEvent", "Players"),
    ("PlayerChatted", "Players"),
    ("PlayerConnecting", "Players"),
    ("PlayerDisconnecting", "Players"),
    ("PlayerRejoining", "Players"),
    ("PromptAgeCheckRequested", "Players"),
    // TextChatService CoreScript events
    ("ChatActionReceived", "TextChatService"),
    ("CoreMessageReceived", "TextChatService"),
    ("ExpChatFeatureValueChanged", "TextChatService"),
    ("OnIncomingMessageEvent", "TextChatService"),
    ("SendingUniverseChatMessage", "TextChatService"),
    ("TextChannelWindowAdded", "TextChatService"),
    ("TextChannelWindowRemoved", "TextChatService"),
    ("UniverseChatChannelAllocated", "TextChatService"),
    ("UniverseChatMessageReceived", "TextChatService"),
    ("UserMessageIntentSent", "TextChatService"),
];

/// Pops the oldest pending `Player:Kick` request `(player_ref, message)` from
/// this VM's `World`, for `play_game.rs` to disconnect the player.
pub fn take_kick(lua: &Lua) -> Option<(Option<Ref>, String)> {
    let mut world = lua.app_data_mut::<crate::runtime::World>()?;
    if world.kicks.is_empty() {
        None
    } else {
        Some(world.kicks.remove(0))
    }
}

fn one(v: Value) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![v]))
}

fn none() -> mlua::Result<MultiValue> {
    Ok(MultiValue::new())
}

/// `Enum.<e>.<item>`, resolved natively (the item `Enum` indexing gives,
/// from the same canonical cache); compiling a chunk per read was ~2 % of
/// a large game's gameplay thread through the chat CoreScripts.
fn enum_val(lua: &Lua, e: &str, item: &str) -> mlua::Result<Value> {
    match crate::ltypes::LEnumItem::from_name(e, item) {
        Some(it) => crate::ltypes::enum_value(lua, it),
        None => lua.load(format!("return Enum.{e}.{item}")).eval(),
    }
}

fn color(lua: &Lua, r: f32, g: f32, b: f32) -> mlua::Result<Value> {
    variant_to_lua(lua, &Variant::Color3(rbx_dom_weak::types::Color3::new(r, g, b)), None)
}

/// `Player:GetCameraState()` under Server Authority: `{ CFrame,
/// FieldOfView, ViewportSize }`. The server answers the camera the player's
/// client last sent (input_stream.rs), identity / 70 / (1, 1) before the
/// first one (measured, Studio 0.749); a client answers its
/// own camera, for its LocalPlayer only (another player: estimate, not
/// measured in a solo Play).
fn camera_state(lua: &Lua, this: Ref) -> mlua::Result<MultiValue> {
    let (side, server) = {
        let w = world(lua)?;
        (w.side, w.authority.server)
    };
    if !server {
        return Err(rt_err("GetCameraState requires Server Authority to be enabled"));
    }
    let state = if side == Side::Server {
        world(lua)?.camera_states.get(&this).copied().unwrap_or_default()
    } else {
        let local = {
            let w = world(lua)?;
            let d = w.d();
            d.find_child(d.dom.root_ref(), "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
                Some(Variant::Ref(r)) => Some(r),
                _ => None,
            })
        };
        if local != Some(this) {
            return Err(rt_err("GetCameraState can only be called on the local player from the client"));
        }
        crate::input_stream::client_camera(lua).unwrap_or_default()
    };
    let t = lua.create_table()?;
    t.set("CFrame", LCFrame(state.cframe))?;
    t.set("FieldOfView", state.fov as f64)?;
    t.set("ViewportSize", vec2(lua, state.viewport.to_array())?)?;
    one(Value::Table(t))
}

fn vec2(lua: &Lua, v: [f32; 2]) -> mlua::Result<Value> {
    Ok(Value::UserData(lua.create_userdata(LVector2(glam::Vec2::new(v[0], v[1])))?))
}

fn json_to_lua(lua: &Lua, v: &serde_json::Value) -> mlua::Result<Value> {
    use serde_json::Value as J;
    Ok(match v {
        J::Null => Value::Nil,
        J::Bool(b) => Value::Boolean(*b),
        J::Number(n) => Value::Number(n.as_f64().unwrap_or(0.0)),
        J::String(s) => Value::String(lua.create_string(s)?),
        J::Array(a) => {
            let t = lua.create_table()?;
            for x in a {
                t.raw_push(json_to_lua(lua, x)?)?;
            }
            Value::Table(t)
        }
        J::Object(o) => {
            let t = lua.create_table()?;
            for (k, x) in o {
                t.raw_set(k.as_str(), json_to_lua(lua, x)?)?;
            }
            Value::Table(t)
        }
    })
}

/// A property the domain answers: what's stored, else Studio's default.
fn stored_or(lua: &Lua, r: Ref, key: &str, enum_name: Option<&str>, dflt: impl FnOnce() -> mlua::Result<Value>) -> mlua::Result<Option<Value>> {
    let v = world(lua)?.d().prop(r, key);
    match v {
        Some(v) => Ok(Some(variant_to_lua(lua, &v, enum_name)?)),
        None => dflt().map(Some),
    }
}

/// The value players_chat.luau keeps for a TextChat object (`P[inst][key]`).
fn lua_prop(lua: &Lua, r: Ref, key: &str) -> mlua::Result<Option<Value>> {
    let get: Function = lua.globals().get("__rs_pc_get")?;
    let (found, v): (bool, Value) = get.call((inst_value(lua, r)?, key))?;
    Ok(found.then_some(v))
}

fn side_name(lua: &Lua) -> mlua::Result<&'static str> {
    let w = world(lua)?;
    Ok(if w.mode == RunMode::Run {
        "Run"
    } else {
        w.side.label()
    })
}

fn deprecated_persistence(lua: &Lua) -> mlua::Result<()> {
    world(lua)?.output.push((
        rustudio_core::log::Level::Warn,
        "DataPersistence is deprecated, please use DataStoreService instead.".into(),
    ));
    Ok(())
}

fn character_of(lua: &Lua, player: Ref) -> mlua::Result<Option<Ref>> {
    Ok(match world(lua)?.d().prop(player, "Character") {
        Some(Variant::Ref(c)) if !c.is_none() => Some(c),
        _ => None,
    })
}

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if let Some(r) = loc::call(lua, name, this, args) {
        return Some(r);
    }
    if !METHODS.iter().any(|(m, _)| *m == name) {
        return None;
    }
    let class = inst_meta(lua, this).map(|m| m.0).unwrap_or_default();
    if !METHODS.iter().any(|(m, b)| *m == name && rustudio_core::doc::is_a(&class, b)) {
        return None;
    }
    Some(call_inner(lua, name, this, args))
}

fn call_inner(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    match name {
        "AddReplicationFocus" | "RemoveReplicationFocus" => {
            let part = opt_inst(&arg(args, 1));
            let is_part = part.is_some_and(|p| {
                world(lua)
                    .ok()
                    .and_then(|w| w.d().class_of(p).map(|c| rustudio_core::doc::is_a(&c, "BasePart")))
                    .unwrap_or(false)
            });
            let streaming = {
                let w = world(lua)?;
                let d = w.d();
                d.workspace().and_then(|ws| d.prop(ws, "StreamingEnabled"))
            };
            if world(lua)?.side == Side::Client && !is_part {
                return Err(rt_err("Invalid replication focus"));
            }
            if !matches!(streaming, Some(Variant::Bool(true))) {
                return Err(rt_err(format!("Workspace.StreamingEnabled is false, cannot {name}")));
            }
            if !is_part {
                return Err(rt_err("Invalid replication focus"));
            }
            // One machine: every part is already streamed in.
            none()
        }
        "ClearCachedAvatarAppearance" | "PromptAgeCheck" => none(),
        "SetSuperSafeChat" => none(),
        "GetCameraState" => camera_state(lua, this),
        "GetData" => Err(rt_err("Player:GetData() is not yet enabled!")),
        // A Play joined without a teleport has no data; after a play-testing
        // teleport: SourcePlaceId, SourceGameId, TeleportData, Members (play_teleport.rs).
        "GetJoinData" => match crate::play_teleport::arrival() {
            Some(a) => one(crate::runtime::ext::from_json(lua, &a.join_data())?),
            None => one(Value::Table(lua.create_table()?)),
        },
        "IsVerified" => {
            if world(lua)?.side == Side::Client {
                return Err(rt_err("isVerified() can only be called by the backend server"));
            }
            one(Value::Boolean(false))
        }
        "LoadCharacterAppearance" => {
            // Puts the asset on the character (Accessory / clothing / body
            // colors), as Roblox's appearance loader does.
            let Some(item) = opt_inst(&arg(args, 1)) else {
                return Err(rt_err("Argument 1 missing or nil"));
            };
            if let Some(ch) = character_of(lua, this)? {
                let set: Function = lua.load("return function(i, c) i.Parent = c end").eval()?;
                set.call::<()>((inst_value(lua, item)?, inst_value(lua, ch)?))?;
            }
            none()
        }
        "LoadBoolean" | "loadBoolean" => {
            deprecated_persistence(lua)?;
            one(Value::Boolean(false))
        }
        "LoadNumber" | "loadNumber" => {
            deprecated_persistence(lua)?;
            one(Value::Number(0.0))
        }
        "LoadString" | "loadString" => {
            deprecated_persistence(lua)?;
            one(Value::String(lua.create_string("")?))
        }
        "LoadInstance" | "loadInstance" => {
            deprecated_persistence(lua)?;
            one(Value::Nil)
        }
        "SaveBoolean" | "SaveNumber" | "SaveString" | "SaveInstance" | "saveBoolean" | "saveNumber"
        | "saveString" | "saveInstance" => {
            deprecated_persistence(lua)?;
            none()
        }
        "WaitForDataReady" | "waitForDataReady" => one(Value::Boolean(true)),
        "GetIsLoadingInternalTranslations" | "HasBlockedPlayer" | "GetUnder13" => one(Value::Boolean(false)),
        "GetBlockListInitialized" | "GetCanManageAsync" => one(Value::Boolean(true)),
        "GetFriendStatus" => one(enum_val(lua, "FriendStatus", "NotFriend")?),
        "GetGlobalUserId" => {
            let uid = match world(lua)?.d().prop(this, "UserId") {
                Some(Variant::Int64(n)) => n,
                Some(Variant::Int32(n)) => n as i64,
                _ => 0,
            };
            one(crate::lua_int(uid))
        }
        "GetSeatRequested" | "GetToolRequested" => one(Value::Nil),
        "SetRobloxLocaleId"
        | "IsLoadingInternalTranslationsSettingChanged"
        | "StartTextScraper"
        | "StopTextScraper"
        | "SetBlockListInitialized"
        | "AddToBlockList"
        | "UpdatePlayerBlocked"
        | "RequestFriendship"
        | "RevokeFriendship"
        | "NotifyAgeCheckPassed"
        | "SetChatTranslationSettingsLocaleId"
        | "SetExperienceSettingsLocaleId"
        | "SetHasRobloxSubscription"
        | "SetMembershipType"
        | "SetModerationAccessKey"
        | "TeamChat"
        | "WhisperChat"
        | "ReportAbuse"
        | "ReportAbuseV3"
        | "ReportAvatarAbuse"
        | "ReportChatAbuse"
        | "SetChatStyle"
        | "SetLocalPlayerInfo" => none(),
        "Chat" => none(),
        "ChatIsLoaded"
        | "SendEnableChatButtonClicked"
        | "SendEnableChatButtonShown"
        | "SendExpChatLoadSuccess"
        | "SendExpChatMessageClientRendered"
        | "SendExpChatWindowScroll"
        | "SendExpChatWindowStatusChange"
        | "SendTextChatCommandClientSent"
        | "ChatLocal"
        | "ReconcileCommunicationAccess"
        | "RequestModerationModeEnabled" => none(),
        "GetShouldUseLuaChat" => one(Value::Boolean(true)),
        "SetAbsolutePosition" | "SetAbsoluteSize" => {
            let v = opt_ud::<LVector2>(&arg(args, 1)).map(|u| u.0).unwrap_or(glam::Vec2::ZERO);
            let k = if name == "SetAbsolutePosition" { "AbsolutePosition" } else { "AbsoluteSize" };
            if let Ok(f) = lua.globals().get::<Function>("__rs_pc_set_layout") {
                let _ = f.call::<()>(("ChannelTabsConfiguration", k, v.x as f64, v.y as f64));
            }
            none()
        }
        "GetTextChannelWindows" | "GetPresetsAsync" => one(Value::Table(lua.create_table()?)),
        "HasAllocatedUniverseChatContext" | "IsProtectedChatEnabled" | "setModerationModeEnabled" => {
            one(Value::Boolean(false))
        }
        "HasSpawnEffectPlayed" => {
            let played = world(lua)
                .ok()
                .and_then(|w| w.d().prop(this, "InternalSpawnEffectPlayed"))
                .is_some_and(|v| matches!(v, Variant::Bool(true)));
            one(Value::Boolean(played))
        }
        "CanUsersWhisperAsync" | "OnUserChatSettingUpdateAsync" => one(Value::Boolean(true)),
        "GetChatableUserCountAsync" => {
            let n = {
                let w = world(lua)?;
                let d = w.d();
                d.find_child(d.dom.root_ref(), "Players")
                    .and_then(|p| d.dom.get_by_ref(p))
                    .map(|i| i.children().iter().filter(|c| d.class_of(**c).as_deref() == Some("Player")).count())
                    .unwrap_or(1)
            };
            one(crate::lua_int(n as i64))
        }
        "GetPlayerFromCharacter" | "getPlayerFromCharacter" | "playerFromCharacter" => {
            let found = opt_inst(&arg(args, 1)).and_then(|ch| {
                let w = world(lua).ok()?;
                let d = w.d();
                let kids = d.dom.get_by_ref(this)?.children().to_vec();
                kids.into_iter().find(|p| {
                    d.class_of(*p).is_some_and(|c| c == "Player")
                        && matches!(d.prop(*p, "Character"), Some(Variant::Ref(c)) if c == ch)
                })
            });
            one(opt_ref_value(lua, found)?)
        }
        "GetUserThumbnailAsync" => {
            let id = crate::runtime::domains::web_social::user::parse_user_arg(&arg(args, 1), 1)?;
            let kind = opt_ud::<LEnumItem>(&arg(args, 2)).ok_or_else(|| rt_err("Argument 2 missing or nil"))?;
            let size = opt_ud::<LEnumItem>(&arg(args, 3)).ok_or_else(|| rt_err("Argument 3 missing or nil"))?;
            let t = match kind.name.as_str() {
                "HeadShot" => "AvatarHeadShot",
                "AvatarBust" => "AvatarBust",
                "AvatarThumbnail" => "Avatar",
                other => other,
            };
            let (w, h) = size
                .name
                .strip_prefix("Size")
                .and_then(|s| s.split_once('x'))
                .unwrap_or(("420", "420"));
            // Return isReady = true so plugins (e.g. Load Character Lite/Pro)
            // that gate on `isReady` or spin on `repeat ... until isReady`
            // immediately render the rbxthumb:// URL.
            let url = format!("rbxthumb://type={t}&id={id}&w={w}&h={h}");
            Ok(MultiValue::from_vec(vec![
                Value::String(lua.create_string(url)?),
                Value::Boolean(true),
            ]))
        }
        "GetHumanoidDescriptionFromUserIdAsync"
        | "GetHumanoidDescriptionFromOutfitIdAsync"
        | "CreateHumanoidModelFromDescriptionAsync"
        | "CreateHumanoidModelFromUserIdAsync" => {
            let base = name.trim_end_matches("Async");
            crate::runtime::ext::call(lua, base, this, args).unwrap_or_else(|| Err(rt_err(format!("{name} is not available"))))
        }
        "GetCharacterAppearanceAsync" => {
            let uid = match arg(args, 1) {
                Value::Number(n) if n >= 0.0 => n as u64,
                Value::Integer(n) if n >= 0 => n as u64,
                _ => return Err(rt_err("Argument 1 missing or nil")),
            };
            let m = character_appearance_model(lua, uid)?;
            one(inst_value(lua, m)?)
        }
        "GetCharacterAppearanceInfoAsync" => {
            let uid = match arg(args, 1) {
                Value::Number(n) => n as i64,
                Value::Integer(n) => n as i64,
                _ => return Err(rt_err("Argument 1 missing or nil")),
            };
            let t = lua.create_table()?;
            let assets = lua.create_table()?;
            let bc = lua.create_table()?;
            let scales = lua.create_table()?;
            let emotes = lua.create_table()?;
            // Fetch live v2 avatar JSON for any positive UserId (works signed-in
            // or signed-out, in both Edit and Play modes), falling back to the
            // cached local AvatarLook or a negative test player's live description.
            #[cfg(not(target_arch = "wasm32"))]
            let fetched_info: Option<rustudio_account::avatar::AvatarInfo> = if uid >= 1 {
                let u = uid as u64;
                crate::runtime::outside_budget(lua, || {
                    crate::runtime::domains::avatar::web::fetch_user_avatar_cached(u)
                })
            } else {
                None
            };
            #[cfg(target_arch = "wasm32")]
            let fetched_info: Option<rustudio_account::avatar::AvatarInfo> = None;

            if let Some(info) = fetched_info {
                for (k, c) in [
                    ("headColorId", info.colors[0]),
                    ("torsoColorId", info.colors[1]),
                    ("leftArmColorId", info.colors[2]),
                    ("rightArmColorId", info.colors[3]),
                    ("leftLegColorId", info.colors[4]),
                    ("rightLegColorId", info.colors[5]),
                ] {
                    bc.set(k, nearest_brick(c) as u16 as f64)?;
                }
                scales.set("height", info.height)?;
                scales.set("width", info.width)?;
                scales.set("depth", info.depth)?;
                scales.set("head", info.head)?;
                scales.set("bodyType", info.body_type)?;
                scales.set("proportion", info.proportion)?;
                t.set("playerAvatarType", if info.r15 { "R15" } else { "R6" })?;
                for a in &info.assets {
                    let entry = lua.create_table()?;
                    entry.set("id", a.id as f64)?;
                    entry.set("name", a.name.as_str())?;
                    let at = lua.create_table()?;
                    at.set("id", a.type_id as f64)?;
                    let type_name = crate::avatar::asset_type_name(&a.type_name, a.type_id);
                    at.set("name", type_name.as_str())?;
                    entry.set("assetType", at)?;
                    let meta = lua.create_table()?;
                    let pos = lua.create_table()?;
                    pos.set("X", a.meta.position[0])?;
                    pos.set("Y", a.meta.position[1])?;
                    pos.set("Z", a.meta.position[2])?;
                    meta.set("position", pos)?;
                    let rot = lua.create_table()?;
                    rot.set("X", a.meta.rotation[0])?;
                    rot.set("Y", a.meta.rotation[1])?;
                    rot.set("Z", a.meta.rotation[2])?;
                    meta.set("rotation", rot)?;
                    let sc = lua.create_table()?;
                    sc.set("X", a.meta.scale[0])?;
                    sc.set("Y", a.meta.scale[1])?;
                    sc.set("Z", a.meta.scale[2])?;
                    meta.set("scale", sc)?;
                    if let Some(o) = a.meta.order {
                        meta.set("order", o)?;
                    }
                    if let Some(p) = a.meta.puffiness {
                        meta.set("puffiness", p)?;
                    }
                    entry.set("meta", meta)?;
                    assets.raw_push(entry)?;
                }
            } else if let Some(l) = world(lua)?.avatar.clone().filter(|l| l.user_id as i64 == uid) {
                for (k, c) in [
                    ("headColorId", l.colors.head),
                    ("torsoColorId", l.colors.torso),
                    ("leftArmColorId", l.colors.left_arm),
                    ("rightArmColorId", l.colors.right_arm),
                    ("leftLegColorId", l.colors.left_leg),
                    ("rightLegColorId", l.colors.right_leg),
                ] {
                    bc.set(k, nearest_brick(c) as u16 as f64)?;
                }
                scales.set("height", l.scales.height)?;
                scales.set("width", l.scales.width)?;
                scales.set("depth", l.scales.depth)?;
                scales.set("head", l.scales.head)?;
                scales.set("bodyType", l.scales.body_type)?;
                scales.set("proportion", l.scales.proportion)?;
                t.set("playerAvatarType", if l.r15 { "R15" } else { "R6" })?;
                let push_asset = |id: u64, kind: &str| -> mlua::Result<()> {
                    if id == 0 {
                        return Ok(());
                    }
                    let entry = lua.create_table()?;
                    entry.set("id", id as f64)?;
                    entry.set("name", "")?;
                    let at = lua.create_table()?;
                    at.set("id", 0.0)?;
                    at.set("name", kind)?;
                    entry.set("assetType", at)?;
                    assets.raw_push(entry)?;
                    Ok(())
                };
                if let Some(id) = l.shirt_id { push_asset(id, "Shirt")?; }
                if let Some(id) = l.pants_id { push_asset(id, "Pants")?; }
                if let Some(id) = l.tshirt_id { push_asset(id, "TShirt")?; }
                if let Some(id) = l.face_id { push_asset(id, "Face")?; }
                if let Some(id) = l.head_id { push_asset(id, "Head")?; }
                for (kind, id) in &l.body_part_ids {
                    push_asset(*id, kind)?;
                }
                for (kind, id) in &l.accessory_ids {
                    push_asset(*id, kind)?;
                }
                for (kind, id, _) in &l.animations {
                    push_asset(*id, kind)?;
                }
            } else {
                t.set("playerAvatarType", "R15")?;
            }
            t.set("assets", assets)?;
            t.set("bodyColors", bc)?;
            t.set("scales", scales)?;
            t.set("emotes", emotes)?;
            t.set("defaultShirtApplied", false)?;
            t.set("defaultPantsApplied", false)?;
            one(Value::Table(t))
        }
        "GetProfileConfigurationFromUserIdAsync" => {
            let t = lua.create_table()?;
            one(Value::Table(t))
        }
        "RebalanceTeams" => {
            rebalance_teams(lua, this)?;
            none()
        }
        "GetDeviceCameraCFrame" => {
            if world(lua)?.side == Side::Server {
                return Err(rt_err("GetDeviceCameraCFrame must be called from the client"));
            }
            if opt_inst(&arg(args, 1)).is_none() {
                return Err(rt_err("No player specified"));
            }
            // No head-tracking device: the identity CFrame, as Studio.
            let cf: Value = lua.load("return CFrame.new()").eval()?;
            one(cf)
        }
        _ => none(),
    }
}

/// Builds the Roblox `CharacterAppearance` `Model` returned by
/// `Players:GetCharacterAppearanceAsync(userId)`:
/// `IsR15` (BoolValue), `Body Colors` (BodyColors), R15 scale `NumberValue`s,
/// and all worn `Accessory` / `Shirt` / `Pants` / `Shirt Graphic` / `face` /
/// `Mesh` / `R15ArtistIntent` / `R6` instances.
fn character_appearance_model(lua: &Lua, uid: u64) -> mlua::Result<Ref> {
    use rbx_dom_weak::types::{BrickColor, Color3};
    use rbx_dom_weak::{ustr, InstanceBuilder};

    let own = world(lua)?.avatar.clone().filter(|l| l.user_id == uid);
    let mut r15 = own.as_ref().map(|l| l.r15).unwrap_or(true);
    let mut colors: [[u8; 3]; 6] = own
        .as_ref()
        .map(|l| {
            let c = &l.colors;
            [c.head, c.torso, c.left_arm, c.right_arm, c.left_leg, c.right_leg]
        })
        .unwrap_or([[245, 205, 48], [13, 105, 172], [245, 205, 48], [245, 205, 48], [164, 189, 71], [164, 189, 71]]);
    let mut scales: [(&'static str, f64); 6] = own
        .as_ref()
        .map(|l| {
            [
                ("BodyHeightScale", f64::from(l.scales.height)),
                ("BodyWidthScale", f64::from(l.scales.width)),
                ("BodyDepthScale", f64::from(l.scales.depth)),
                ("HeadScale", f64::from(l.scales.head)),
                ("BodyProportionScale", f64::from(l.proportion)),
                ("BodyTypeScale", f64::from(l.body_type)),
            ]
        })
        .unwrap_or([
            ("BodyHeightScale", 1.0),
            ("BodyWidthScale", 1.0),
            ("BodyDepthScale", 1.0),
            ("HeadScale", 1.0),
            ("BodyProportionScale", 0.0),
            ("BodyTypeScale", 0.0),
        ]);

    let mut fetched_assets: Vec<(String, Vec<u8>)> = Vec::new();
    #[cfg(not(target_arch = "wasm32"))]
    if uid >= 1 {
        let info_opt = crate::runtime::outside_budget(lua, || -> Option<rustudio_account::avatar::AvatarInfo> {
            crate::runtime::domains::avatar::web::fetch_user_avatar_cached(uid)
        });
        if let Some(info) = info_opt {
            r15 = info.r15;
            colors = info.colors;
            scales = [
                ("BodyHeightScale", f64::from(info.height)),
                ("BodyWidthScale", f64::from(info.width)),
                ("BodyDepthScale", f64::from(info.depth)),
                ("HeadScale", f64::from(info.head)),
                ("BodyProportionScale", f64::from(info.proportion)),
                ("BodyTypeScale", f64::from(info.body_type)),
            ];
            let wanted: Vec<(String, u64)> = info
                .assets
                .iter()
                .filter_map(|a| {
                    let kind = crate::avatar::asset_type_name(&a.type_name, a.type_id);
                    if crate::avatar::is_animation_pack(&kind) {
                        None
                    } else {
                        Some((kind, a.id))
                    }
                })
                .collect();
            fetched_assets = crate::runtime::outside_budget(lua, || {
                let mut out = Vec::new();
                for (kind, id) in wanted {
                    if let Some(bytes) = crate::runtime::domains::avatar::web::fetch_asset_format_cached(id, None) {
                        out.push((kind, (*bytes).clone()));
                    }
                }
                out
            });
        }
    }

    let model = crate::runtime::ext::create_any(lua, "Model")?;
    let mut w = world(lua)?;
    let d = w.dm();
    if let Some(m) = d.dom.get_by_ref_mut(model) {
        m.name = "CharacterAppearance".into();
    }
    d.insert(
        model,
        InstanceBuilder::new("BoolValue")
            .with_name("IsR15")
            .with_property("Value", Variant::Bool(r15)),
    );
    let col3 = |rgb: [u8; 3]| {
        Variant::Color3(Color3::new(
            f32::from(rgb[0]) / 255.0,
            f32::from(rgb[1]) / 255.0,
            f32::from(rgb[2]) / 255.0,
        ))
    };
    let bc = |rgb: [u8; 3]| Variant::BrickColor(nearest_brick(rgb));
    d.insert(
        model,
        InstanceBuilder::new("BodyColors")
            .with_name("Body Colors")
            .with_property("HeadColor3", col3(colors[0]))
            .with_property("TorsoColor3", col3(colors[1]))
            .with_property("LeftArmColor3", col3(colors[2]))
            .with_property("RightArmColor3", col3(colors[3]))
            .with_property("LeftLegColor3", col3(colors[4]))
            .with_property("RightLegColor3", col3(colors[5]))
            .with_property("HeadColor", bc(colors[0]))
            .with_property("TorsoColor", bc(colors[1]))
            .with_property("LeftArmColor", bc(colors[2]))
            .with_property("RightArmColor", bc(colors[3]))
            .with_property("LeftLegColor", bc(colors[4]))
            .with_property("RightLegColor", bc(colors[5])),
    );
    for (name, val) in scales {
        d.insert(
            model,
            InstanceBuilder::new("NumberValue")
                .with_name(name)
                .with_property("Value", Variant::Float64(val)),
        );
    }

    const R15_PARTS: &[&str] = &[
        "Head", "UpperTorso", "LowerTorso", "LeftUpperArm", "LeftLowerArm", "LeftHand",
        "RightUpperArm", "RightLowerArm", "RightHand", "LeftUpperLeg", "LeftLowerLeg",
        "LeftFoot", "RightUpperLeg", "RightLowerLeg", "RightFoot",
    ];
    let mut loose_r15_folder: Option<Ref> = None;
    for (kind, bytes) in fetched_assets {
        let Ok(mut tmp) = rustudio_core::doc::Document::decode(&bytes) else {
            continue;
        };
        let top = tmp.root().children().to_vec();
        for c in top {
            let (class, cname, child_count) = match tmp.get_by_ref(c) {
                Some(inst) => (inst.class.as_str().to_string(), inst.name.clone(), inst.children().len()),
                None => continue,
            };
            if class == "Folder" && cname == "R6" && child_count == 0 {
                continue;
            }
            if class == "MeshPart" {
                if R15_PARTS.contains(&cname.as_str()) {
                    let folder = *loose_r15_folder.get_or_insert_with(|| {
                        d.insert(model, InstanceBuilder::new("Folder").with_name("R15ArtistIntent"))
                    });
                    tmp.transfer(c, &mut d.dom, folder);
                }
                continue;
            }
            if let Some(ti) = tmp.get_by_ref_mut(c) {
                match class.as_str() {
                    "Shirt" => ti.name = "Shirt".into(),
                    "Pants" => ti.name = "Pants".into(),
                    "ShirtGraphic" => ti.name = "Shirt Graphic".into(),
                    "Decal" if kind == "Face" => ti.name = "face".into(),
                    "SpecialMesh" if kind == "Head" => ti.name = "Mesh".into(),
                    _ => {}
                }
            }
            tmp.transfer(c, &mut d.dom, model);
        }
    }
    Ok(model)
}

/// Teams:RebalanceTeams: players of AutoAssignable teams spread so the
/// counts differ by at most one.
fn rebalance_teams(lua: &Lua, teams: Ref) -> mlua::Result<()> {
    let f: Function = lua
        .load(
            r#"return function(teams)
    local list = {}
    for _, t in teams:GetChildren() do
        if t:IsA("Team") and t.AutoAssignable then table.insert(list, t) end
    end
    if #list == 0 then return end
    local players = {}
    for _, p in game:GetService("Players"):GetPlayers() do
        if p.Team and table.find(list, p.Team) then table.insert(players, p) end
    end
    for i, p in players do
        local t = list[(i - 1) % #list + 1]
        if p.Team ~= t then p.Team = t end
    end
end"#,
        )
        .eval()?;
    f.call::<()>(inst_value(lua, teams)?)
}

/// Studio's values for the Chat / TextChat objects' plain properties (measured
/// in Studio Edit + Play; the generated stubs answer zeros), used until set.
fn studio_default(lua: &Lua, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let rgb = |r: f32, g: f32, b: f32| color(lua, r / 255.0, g / 255.0, b / 255.0);
    let builder_med = || -> mlua::Result<Value> {
        lua.load(r#"return Font.new("rbxasset://fonts/families/BuilderSans.json", Enum.FontWeight.Medium)"#).eval()
    };
    let builder_bold = || -> mlua::Result<Value> {
        lua.load(r#"return Font.new("rbxasset://fonts/families/BuilderSans.json", Enum.FontWeight.Bold)"#).eval()
    };
    let gotham_med = || -> mlua::Result<Value> {
        lua.load(r#"return Font.new("rbxasset://fonts/families/GothamSSm.json", Enum.FontWeight.Medium)"#).eval()
    };
    let vec3_zero = || -> mlua::Result<Value> {
        variant_to_lua(lua, &Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0)), None)
    };
    let s = |v: &str| Ok(Value::String(lua.create_string(v)?));
    let n = |v: f64| Ok(Value::Number(v));
    let b = |v: bool| Ok(Value::Boolean(v));
    let v: mlua::Result<Value> = match (class, key) {
        // Legacy Chat
        ("Chat", "BubbleChatEnabled") => b(false),
        ("Chat", "LoadDefaultChat") => b(true),
        ("Chat", "IsAutoMigrated") => b(false),
        ("Chat", "ModerationMode") => s(""),
        // Player CoreScript chat defaults (Studio overrides rbx_reflection defaults)
        ("Player", "ChatAvailabilityStatus") => s("AllUsers"),
        ("Player", "ChatMode") => enum_val(lua, "ChatMode", "TextAndMenu"),
        ("Player", "ThirdPartyTextChatRestrictionStatus") => enum_val(lua, "ChatRestrictionStatus", "NotRestricted"),
        ("Player", "UnfilteredChat") => b(false),
        ("Player", "VoiceChatVolume") => n(1.0),
        // TextChatService translation defaults (disabled in local Studio sessions so
        // ExpChat does not inject the auto-translation banner into the chat window)
        ("TextChatService", "ChatTranslationEnabled") => b(false),
        ("TextChatService", "ChatTranslationToggleEnabled") => b(false),
        ("TextChatService", "ChatTranslationFTUXShown") => b(true),
        // BubbleChatConfiguration (measured in Studio)
        ("BubbleChatConfiguration", "AdorneeName") => s("HumanoidRootPart"),
        ("BubbleChatConfiguration", "BackgroundColor3") => rgb(250.0, 250.0, 250.0),
        ("BubbleChatConfiguration", "BackgroundTransparency") => n(0.1),
        ("BubbleChatConfiguration", "BubbleDuration") => n(15.0),
        ("BubbleChatConfiguration", "BubblesSpacing") => n(6.0),
        ("BubbleChatConfiguration", "Enabled") => b(true),
        ("BubbleChatConfiguration", "Font") => enum_val(lua, "Font", "BuilderSansMedium"),
        ("BubbleChatConfiguration", "FontFace") => builder_med(),
        ("BubbleChatConfiguration", "LocalPlayerStudsOffset") => vec3_zero(),
        ("BubbleChatConfiguration", "MaxBubbles") => n(3.0),
        ("BubbleChatConfiguration", "MaxDistance") => n(100.0),
        ("BubbleChatConfiguration", "MinimizeDistance") => n(40.0),
        ("BubbleChatConfiguration", "TailVisible") => b(true),
        ("BubbleChatConfiguration", "TextColor3") => rgb(57.0, 59.0, 61.0),
        ("BubbleChatConfiguration", "TextSize") => n(20.0),
        ("BubbleChatConfiguration", "VerticalStudsOffset") => n(0.0),
        // ChatWindowConfiguration (measured in Studio)
        ("ChatWindowConfiguration", "BackgroundColor3") => rgb(25.0, 27.0, 29.0),
        ("ChatWindowConfiguration", "BackgroundTransparency") => n(0.3),
        ("ChatWindowConfiguration", "Enabled") => b(true),
        ("ChatWindowConfiguration", "FontFace") => builder_med(),
        ("ChatWindowConfiguration", "HeightScale" | "WidthScale") => n(1.0),
        ("ChatWindowConfiguration", "HorizontalAlignment") => enum_val(lua, "HorizontalAlignment", "Left"),
        ("ChatWindowConfiguration", "TextChannelDisplayMode") => enum_val(lua, "TextChannelDisplayMode", "AllTextChannels"),
        ("ChatWindowConfiguration", "TextColor3") => rgb(255.0, 255.0, 255.0),
        ("ChatWindowConfiguration", "TextSize") => n(18.0),
        ("ChatWindowConfiguration", "TextStrokeColor3") => rgb(0.0, 0.0, 0.0),
        ("ChatWindowConfiguration", "TextStrokeTransparency") => n(0.5),
        ("ChatWindowConfiguration", "VerticalAlignment") => enum_val(lua, "VerticalAlignment", "Top"),
        // ChatInputBarConfiguration (measured in Studio)
        ("ChatInputBarConfiguration", "AutocompleteEnabled") => b(true),
        ("ChatInputBarConfiguration", "BackgroundColor3") => rgb(25.0, 27.0, 29.0),
        ("ChatInputBarConfiguration", "BackgroundTransparency") => n(0.2),
        ("ChatInputBarConfiguration", "Enabled") => b(true),
        ("ChatInputBarConfiguration", "FontFace") => builder_med(),
        ("ChatInputBarConfiguration", "KeyboardKeyCode") => enum_val(lua, "KeyCode", "Slash"),
        ("ChatInputBarConfiguration", "PlaceholderColor3") => rgb(178.0, 178.0, 178.0),
        ("ChatInputBarConfiguration", "TextColor3") => rgb(255.0, 255.0, 255.0),
        ("ChatInputBarConfiguration", "TextSize") => n(18.0),
        ("ChatInputBarConfiguration", "TextStrokeColor3") => rgb(0.0, 0.0, 0.0),
        ("ChatInputBarConfiguration", "TextStrokeTransparency") => n(0.5),
        // ChannelTabsConfiguration (measured in Studio)
        ("ChannelTabsConfiguration", "BackgroundColor3") => rgb(25.0, 27.0, 29.0),
        ("ChannelTabsConfiguration", "BackgroundTransparency") => n(0.0),
        ("ChannelTabsConfiguration", "Enabled") => b(false),
        ("ChannelTabsConfiguration", "FontFace") => builder_bold(),
        ("ChannelTabsConfiguration", "HoverBackgroundColor3") => rgb(125.0, 125.0, 125.0),
        ("ChannelTabsConfiguration", "SelectedTabTextColor3") => rgb(255.0, 255.0, 255.0),
        ("ChannelTabsConfiguration", "TextColor3") => rgb(175.0, 175.0, 175.0),
        ("ChannelTabsConfiguration", "TextSize") => n(18.0),
        ("ChannelTabsConfiguration", "TextStrokeColor3") => rgb(0.0, 0.0, 0.0),
        ("ChannelTabsConfiguration", "TextStrokeTransparency") => n(1.0),
        // TextChatCommand / TextSource / TextChannel / TextChatService
        ("TextChatCommand", "Enabled" | "AutocompleteVisible") => b(true),
        ("TextChatCommand", "PrimaryAlias" | "SecondaryAlias") => s(""),
        ("TextSource", "CanSend") => b(true),
        ("TextSource", "UserId") => n(0.0),
        ("TextChannel", "AddPlayersOnJoin") => b(false),
        ("TextChatService", "CreateDefaultCommands" | "CreateDefaultTextChannels") => b(true),
        ("TextChatService", "HasSeenDeprecationDialog" | "IsLegacyChatDisabled") => b(false),
        ("TextChatService", "PlatformIntegratedChat") => enum_val(lua, "RolloutState", "Disabled"),
        ("TextChatService", "ChatVersion") => enum_val(lua, "ChatVersion", "LegacyChatService"),
        // Player CoreScript properties
        ("Player", "AppearanceDidLoad") => b(true),
        ("Player", "Guest" | "Teleported" | "TeleportedIn" | "VREnabled") => b(false),
        ("Player", "OsPlatform" | "PlatformName") => s("Windows"),
        ("Player", "VRDevice") => s(""),
        ("LocalizationService", "ForcePlayModeGameLocaleId" | "ForcePlayModeRobloxLocaleId" | "RobloxForcePlayModeGameLocaleId" | "RobloxForcePlayModeRobloxLocaleId") => s(""),
        ("LocalizationService", "IsTextScraperRunning") => b(false),
        // MessageProperties defaults (measured in Studio)
        ("TextChatMessageProperties" | "BubbleChatMessageProperties" | "ChatWindowMessageProperties", "PrefixText" | "Translation" | "Text") => s(""),
        ("BubbleChatMessageProperties", "BackgroundColor3") => rgb(250.0, 250.0, 250.0),
        ("BubbleChatMessageProperties", "BackgroundTransparency") => n(0.1),
        ("BubbleChatMessageProperties", "FontFace") => gotham_med(),
        ("BubbleChatMessageProperties", "TailVisible") => b(true),
        ("BubbleChatMessageProperties", "TextColor3") => rgb(57.0, 59.0, 61.0),
        ("BubbleChatMessageProperties", "TextSize") => n(16.0),
        ("ChatWindowMessageProperties", "FontFace") => builder_med(),
        ("ChatWindowMessageProperties", "TextColor3") => rgb(255.0, 255.0, 255.0),
        ("ChatWindowMessageProperties", "TextSize") => n(18.0),
        ("ChatWindowMessageProperties", "TextStrokeColor3") => rgb(0.0, 0.0, 0.0),
        ("ChatWindowMessageProperties", "TextStrokeTransparency") => n(0.5),
        _ => return Ok(None),
    };
    v.map(Some)
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if let Some(v) = loc::prop_get(lua, r, class, key)? {
        return Ok(Some(v));
    }
    let explicitly_stored = world(lua)?
        .d()
        .dom
        .get_by_ref(r)
        .is_some_and(|i| i.properties.contains_key(&rbx_dom_weak::ustr(key)));
    if !explicitly_stored {
        if let Some(v) = studio_default(lua, class, key)? {
            return Ok(Some(v));
        }
    }
    match (class, key) {
        // Play's local player carries the account's (play.rs create_player);
        // a Player without them reads as Studio's offline answer.
        ("Player", "MembershipType") => stored_or(lua, r, key, Some("MembershipType"), || enum_val(lua, "MembershipType", "None")),
        ("Player", "AccountAge") => stored_or(lua, r, key, None, || Ok(Value::Number(0.0))),
        ("Player", "CharacterAppearanceId") => stored_or(lua, r, key, None, || {
            Ok(match world(lua)?.d().prop(r, "UserId") {
                Some(Variant::Int64(u)) => Value::Number(u as f64),
                _ => Value::Number(0.0),
            })
        }),
        ("Player", "AgeChecked" | "ageChecked") => stored_or(lua, r, "AgeChecked", Some("AgeCheckStatus"), || enum_val(lua, "AgeCheckStatus", "Unchecked")),
        ("Player", "FrustumStreaming" | "frustumStreaming") => stored_or(lua, r, "FrustumStreaming", Some("FrustumStreamingMode"), || enum_val(lua, "FrustumStreamingMode", "Default")),
        ("Player", "DeviceTrustLevel" | "deviceTrustLevel") => Ok(Some(enum_val(lua, "PlayerDeviceTrustLevel", "Pending")?)),
        ("Player", "HasRobloxSubscription" | "hasRobloxSubscription") => stored_or(lua, r, "HasRobloxSubscription", None, || Ok(Value::Boolean(false))),
        ("Player", "User" | "user") => {
            let (game_id, uid, is_server) = {
                let w = world(lua)?;
                let d = w.d();
                let gid = match d.prop(d.dom.root_ref(), "GameId") {
                    Some(Variant::Int64(n)) => n,
                    Some(Variant::Int32(n)) => n as i64,
                    _ => 0,
                };
                let uid = match d.prop(r, "UserId") {
                    Some(Variant::Int64(n)) => n,
                    _ => 0,
                };
                (gid, uid, w.side == Side::Server)
            };
            Ok(Some(crate::runtime::domains::web_social::user::player_user(lua, game_id, uid, is_server)?))
        }
        ("Player", "ChatAvailabilityStatus") => stored_or(lua, r, key, None, || Ok(Value::String(lua.create_string("AllUsers")?))),
        ("Player", "ChatMode") => stored_or(lua, r, key, Some("ChatMode"), || enum_val(lua, "ChatMode", "TextAndMenu")),
        ("Player", "ThirdPartyTextChatRestrictionStatus") => stored_or(lua, r, key, Some("ChatRestrictionStatus"), || enum_val(lua, "ChatRestrictionStatus", "NotRestricted")),
        ("Player", "UnfilteredChat") => stored_or(lua, r, key, None, || Ok(Value::Boolean(false))),
        ("Player", "VoiceChatVolume") => stored_or(lua, r, key, None, || Ok(Value::Number(1.0))),
        ("Players", "BubbleChat") => stored_or(lua, r, key, None, || Ok(Value::Boolean(false))),
        ("Players", "ClassicChat") => stored_or(lua, r, key, None, || Ok(Value::Boolean(true))),
        // A local / unpublished place's server size in Studio.
        ("Players", "MaxPlayers") => stored_or(lua, r, key, None, || Ok(Value::Number(12.0))),
        ("Players", "PreferredPlayers") => stored_or(lua, r, key, None, || Ok(Value::Number(0.0))),
        ("StarterPlayer", "LoadCharacterLayeredClothing ") | ("StarterPlayer", "LoadCharacterLayeredClothing") => {
            stored_or(lua, r, "LoadCharacterLayeredClothing", Some("LoadCharacterLayeredClothing"), || {
                enum_val(lua, "LoadCharacterLayeredClothing", "Default")
            })
        }
        ("TextChatService", "ChatTranslationEnabled") => stored_or(lua, r, key, None, || Ok(Value::Boolean(false))),
        ("TextChatService", "ChatTranslationToggleEnabled") => stored_or(lua, r, key, None, || Ok(Value::Boolean(false))),
        ("TextChatService", "ChatTranslationFTUXShown") => stored_or(lua, r, key, None, || Ok(Value::Boolean(true))),
        ("Team", "ChildOrder") => {
            let idx = {
                let w = world(lua)?;
                let d = w.d();
                let stored_i = match d.prop(r, "ChildOrder") {
                    Some(Variant::Int32(n)) => Some(n as i64),
                    Some(Variant::Int64(n)) => Some(n),
                    _ => None,
                };
                if let Some(n) = stored_i {
                    n
                } else {
                    let parent = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or(Ref::none());
                    d.dom
                        .get_by_ref(parent)
                        .and_then(|p| {
                            p.children()
                                .iter()
                                .filter(|&&c| d.dom.get_by_ref(c).is_some_and(|i| i.class == "Team"))
                                .position(|&c| c == r)
                        })
                        .unwrap_or(0) as i64
                }
            };
            Ok(Some(crate::lua_int(idx)))
        }
        ("TextChannel", "DirectChatRequester") => Ok(Some(lua_prop(lua, r, key)?.unwrap_or(Value::Nil))),
        ("TextChannel", "IsDefaultTextChannel") => {
            let nm = world(lua)?.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
            Ok(Some(Value::Boolean(nm == "RBXGeneral" || nm == "RBXSystem" || nm.starts_with("RBXTeam"))))
        }
        ("TextChatMessage", _) => {
            let mapped = match key {
                "PrefixTextInternal" => "PrefixText",
                "TextInternal" | "OriginalText" | "RewrittenText" => "Text",
                "TranslationInternal" | "RewrittenTranslation" => "Translation",
                _ => key,
            };
            if let Some(v) = lua_prop(lua, r, mapped)? {
                return Ok(Some(v));
            }
            let v = match key {
                "MessageId" | "Metadata" | "PrefixText" | "Text" | "Translation"
                | "PrefixTextInternal" | "TextInternal" | "TranslationInternal"
                | "OriginalText" | "RewrittenText" | "RewrittenTranslation"
                | "ChatActionType" | "PresetChatVersion" | "PresetId" => Value::String(lua.create_string("")?),
                "ForModeration" | "IsHiddenMessage" | "IsHistorical" | "WasRewritten" => Value::Boolean(false),
                "Status" => enum_val(lua, "TextChatMessageStatus", "Unknown")?,
                "Timestamp" => lua.load("return DateTime.fromUnixTimestamp(0)").eval()?,
                "TextChannel" | "TextSource" | "BubbleChatMessageProperties" | "ChatWindowMessageProperties" => Value::Nil,
                _ => return Ok(None),
            };
            Ok(Some(v))
        }
        ("TextChatMessageProperties" | "BubbleChatMessageProperties" | "ChatWindowMessageProperties", "PrefixText" | "Translation" | "Text") => {
            stored_or(lua, r, key, None, || Ok(Value::String(lua.create_string("")?)))
        }
        ("ChatWindowMessageProperties", "PrefixTextProperties") => {
            let v = match world(lua)?.d().prop(r, key) {
                Some(Variant::Ref(x)) if !x.is_none() => Some(x),
                _ => None,
            };
            Ok(Some(opt_ref_value(lua, v)?))
        }
        ("ChatInputBarConfiguration" | "ChatWindowConfiguration" | "ChannelTabsConfiguration", "AbsolutePosition" | "AbsoluteSize" | "AbsolutePositionWrite" | "AbsoluteSizeWrite") => {
            if world(lua)?.side != Side::Client {
                return Ok(Some(vec2(lua, [0.0, 0.0])?));
            }
            if class == "ChannelTabsConfiguration" {
                let enabled = match world(lua)?.d().prop(r, "Enabled") {
                    Some(Variant::Bool(b)) => b,
                    _ => false,
                };
                if !enabled {
                    return Ok(Some(vec2(lua, [0.0, 0.0])?));
                }
            }
            let rk = key.trim_end_matches("Write");
            let (x, y): (f32, f32) = lua
                .globals()
                .get::<Function>("__rs_pc_layout")
                .and_then(|f| f.call((class, rk)))
                .unwrap_or((0.0, 0.0));
            Ok(Some(vec2(lua, [x, y])?))
        }
        ("ChatInputBarConfiguration", "IsFocused" | "IsFocusedWrite") => {
            if world(lua)?.side != Side::Client {
                return Ok(Some(Value::Boolean(false)));
            }
            let f: bool = lua
                .globals()
                .get::<Function>("__rs_pc_layout")
                .and_then(|f| f.call((class, "IsFocused")))
                .unwrap_or(false);
            Ok(Some(Value::Boolean(f)))
        }
        // The default chat's TextBox is in CoreGui: scripts get nil unless a custom one was set.
        ("ChatInputBarConfiguration", "TextBox" | "TargetTextChannel") => {
            let v = match world(lua)?.d().prop(r, key) {
                Some(Variant::Ref(x)) if !x.is_none() => Some(x),
                _ => None,
            };
            Ok(Some(opt_ref_value(lua, v)?))
        }
        _ => Ok(None),
    }
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    if loc::newindex(lua, r, class, key, value)? {
        return Ok(true);
    }
    match (class, key) {
        // Setting Player.Team [verified: matches Roblox]: the team
        // is only a way to set TeamColor and Neutral; the Team itself follows
        // from those (`relink_team`, run by their stores).
        ("Player", "Team") => {
            let new_team = match value {
                Value::Nil => Ref::none(),
                v => {
                    let tr = opt_inst(v).ok_or_else(|| {
                        rt_err(format!("Unable to assign property Team. Object expected, got {}", v.type_name()))
                    })?;
                    let is_team = world(lua)?.d().class_of(tr).is_some_and(|c| c == "Team");
                    if !is_team {
                        return Err(rt_err("Unable to assign property Team. Team expected"));
                    }
                    tr
                }
            };
            let team_color = {
                let w = world(lua)?;
                let d = w.d();
                let parent_class = |x: Ref| d.dom.get_by_ref(x).and_then(|i| d.class_of(i.parent()));
                if parent_class(r).is_none_or(|c| c != "Players") {
                    let name = d.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
                    return Err(rt_err(format!("Failed to set {name}'s team because the player left the game")));
                }
                if new_team.is_some() && parent_class(new_team).is_none_or(|c| c != "Teams") {
                    return Err(rt_err("Setting Player.Team failed because team must be a child of the Teams service"));
                }
                new_team.is_some().then(|| team_brick_color(d, new_team)).flatten()
            };
            match team_color {
                Some(bc) => {
                    store_prop(lua, r, "TeamColor", Variant::BrickColor(bc))?;
                    store_prop(lua, r, "Neutral", Variant::Bool(false))?;
                }
                None => store_prop(lua, r, "Neutral", Variant::Bool(true))?,
            }
            Ok(true)
        }
        ("TextChannel" | "TextChatService", "OnIncomingMessage")
        | ("TextChannel", "ShouldDeliverCallback")
        | ("TextChatService", "OnBubbleAdded" | "OnChatWindowAdded") => {
            set_callback(lua, r, key, value.clone())?;
            Ok(true)
        }
        ("ChatInputBarConfiguration" | "ChatWindowConfiguration", "AbsolutePositionWrite" | "AbsoluteSizeWrite") => {
            let v = opt_ud::<LVector2>(value).map(|u| u.0).unwrap_or(glam::Vec2::ZERO);
            let k = key.trim_end_matches("Write");
            if let Ok(f) = lua.globals().get::<Function>("__rs_pc_set_layout") {
                let _ = f.call::<()>((class, k, v.x as f64, v.y as f64));
            }
            Ok(true)
        }
        ("ChatInputBarConfiguration", "IsFocusedWrite") => {
            let b = matches!(value, Value::Boolean(true));
            if let Ok(f) = lua.globals().get::<Function>("__rs_pc_set_layout") {
                let _ = f.call::<()>((class, "IsFocused", b, 0.0));
            }
            Ok(true)
        }
        ("TextChannel", "DirectChatRequester")
        | ("TextSource", "UserId")
        | ("ChatInputBarConfiguration", "IsFocused" | "AbsolutePosition" | "AbsoluteSize")
        | ("ChatWindowConfiguration", "AbsolutePosition" | "AbsoluteSize")
        | ("ChannelTabsConfiguration", "AbsolutePosition" | "AbsoluteSize") => {
            Err(rt_err(format!("Unable to assign property {key}. Property is read only")))
        }
        ("Player", "DeviceTrustLevel") => {
            let _ = lua_to_variant("DeviceTrustLevel", value, rbx_dom_weak::types::VariantType::Enum, Some("PlayerDeviceTrustLevel"), None)?;
            Err(rt_err("Unable to assign property DeviceTrustLevel. Property is read only"))
        }
        ("Player", "FrustumStreaming") => {
            let v = lua_to_variant("FrustumStreaming", value, rbx_dom_weak::types::VariantType::Enum, Some("FrustumStreamingMode"), None)?;
            store_prop(lua, r, "FrustumStreaming", v)?;
            Ok(true)
        }
        ("BubbleChatConfiguration", "Font") => {
            // Sync legacy Enum.Font writes to FontFace as Studio does.
            if opt_ud::<LEnumItem>(value).is_some() {
                let _ = lua
                    .load("local i, e = ... pcall(function() i.FontFace = Font.fromEnum(e) end)")
                    .call::<()>((inst_value(lua, r)?, value.clone()));
            }
            Ok(false)
        }
        ("TextChatMessage", _) => {
            let set: Function = lua.globals().get("__rs_pc_set")?;
            set.call::<()>((inst_value(lua, r)?, key, value.clone()))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn write_acts(class: &str, key: &str) -> bool {
    matches!(
        (class, key),
        ("Player", "Team")
            | ("TextChannel" | "TextChatService", "OnIncomingMessage")
            | ("TextChannel", "ShouldDeliverCallback")
            | ("TextChatService", "OnBubbleAdded" | "OnChatWindowAdded")
            | ("BubbleChatConfiguration", "Font")
            | ("TextChatMessage", _)
            | ("LocalizationTable", "Root")
            | ("ChatInputBarConfiguration" | "ChatWindowConfiguration", "AbsolutePositionWrite" | "AbsoluteSizeWrite")
            | ("ChatInputBarConfiguration", "IsFocusedWrite")
    )
}

fn team_brick_color(d: &rustudio_core::doc::Document, r: Ref) -> Option<rbx_dom_weak::types::BrickColor> {
    match d.prop(r, "TeamColor") {
        Some(Variant::BrickColor(bc)) => Some(bc),
        Some(Variant::Int32(n)) => rbx_dom_weak::types::BrickColor::from_number(n as u16),
        None => Some(rbx_dom_weak::types::BrickColor::MediumStoneGrey),
        _ => None,
    }
}

/// A service by its class among the DataModel's children.
fn service_of(d: &rustudio_core::doc::Document, class: &str) -> Option<Ref> {
    let root = d.dom.root_ref();
    d.dom.get_by_ref(root)?.children().iter().copied().find(|c| d.class_of(*c).is_some_and(|k| k == class))
}

/// The first Team in Teams with that colour [verified: matches Roblox].
fn find_team_by_color(d: &rustudio_core::doc::Document, bc: rbx_dom_weak::types::BrickColor) -> Option<Ref> {
    let inst = d.dom.get_by_ref(service_of(d, "Teams")?)?;
    inst.children().iter().copied().find(|c| {
        d.class_of(*c).is_some_and(|k| k == "Team") && team_brick_color(d, *c) == Some(bc)
    })
}

/// Whether `player` is on `team` as `Team:GetPlayers` counts it
/// [verified: matches Roblox]: not Neutral, same TeamColor.
pub(crate) fn on_team(d: &rustudio_core::doc::Document, player: Ref, team: Ref) -> bool {
    !matches!(d.prop(player, "Neutral"), Some(Variant::Bool(true)))
        && team_brick_color(d, player).is_some_and(|bc| team_brick_color(d, team) == Some(bc))
}

/// The Team a player is on [verified: matches Roblox]: none while
/// Neutral, else the first Team with its TeamColor.
/// Player.Team isn't replicated (API dump: NotReplicated); a client works
/// it out from the TeamColor and Neutral it is sent.
fn team_of(d: &rustudio_core::doc::Document, player: Ref) -> Ref {
    if matches!(d.prop(player, "Neutral"), Some(Variant::Bool(true))) {
        return Ref::none();
    }
    team_brick_color(d, player).and_then(|bc| find_team_by_color(d, bc)).unwrap_or_else(Ref::none)
}

/// Relinking a player's team [verified: matches Roblox]: when the Team the
/// player's TeamColor and Neutral now name isn't the one it was on, the old
/// team fires PlayerRemoved, the new one PlayerAdded, then the player's
/// Changed("Team"). Roblox runs it after a TeamColor or Neutral write
/// (the server's replicated ones included) and for every player when a
/// Team enters or leaves Teams or changes its TeamColor. Only players in
/// Players.
pub(crate) fn relink_team(lua: &Lua, player: Ref) -> mlua::Result<()> {
    let (old, new) = {
        let w = world(lua)?;
        let d = w.d();
        let in_players = d.dom.get_by_ref(player).is_some_and(|i| d.class_of(i.parent()).is_some_and(|c| c == "Players"));
        if !in_players {
            return Ok(());
        }
        // (A Team destroyed since is still the one it leaves.)
        let old = match d.prop(player, "Team") {
            Some(Variant::Ref(t)) => t,
            _ => Ref::none(),
        };
        (old, team_of(d, player))
    };
    if old == new {
        return Ok(());
    }
    let pv = inst_value(lua, player)?;
    {
        let mut w = world(lua)?;
        if old.is_some() {
            w.fire(old, "PlayerRemoved", vec![pv.clone()]);
        }
        if new.is_some() {
            w.fire(new, "PlayerAdded", vec![pv]);
        }
    }
    store_prop(lua, player, "Team", Variant::Ref(new))
}

/// Relinks every player's team [verified: matches Roblox].
pub(crate) fn relink_all_teams(lua: &Lua) -> mlua::Result<()> {
    let players: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        service_of(d, "Players")
            .and_then(|p| d.dom.get_by_ref(p))
            .map(|i| i.children().iter().copied().filter(|c| d.class_of(*c).is_some_and(|k| k == "Player")).collect())
            .unwrap_or_default()
    };
    for p in players {
        relink_team(lua, p)?;
    }
    Ok(())
}

/// What a store of `name` on `r` (a `class`) relinks: a player's own
/// TeamColor / Neutral, or every player for a Team's TeamColor.
pub(crate) fn team_link_after_store(lua: &Lua, r: Ref, class: &str, name: &str) -> mlua::Result<()> {
    match (class, name) {
        ("Player", "TeamColor" | "Neutral") => relink_team(lua, r),
        ("Team", "TeamColor") => relink_all_teams(lua),
        _ => Ok(()),
    }
}

/// A Team entering or leaving Teams [verified: matches Roblox] relinks
/// every player, as does Teams or Players arriving whole; a Player
/// entering Players takes the
/// team its TeamColor and Neutral name [estimate: with Team.PlayerAdded, as
/// for any later change].
pub(crate) fn team_link_after_parent(lua: &Lua, r: Ref, old: Ref, new_parent: Ref) -> mlua::Result<()> {
    let (team_moved, player_in) = {
        let w = world(lua)?;
        let d = w.d();
        let is = |x: Ref, c: &str| x.is_some() && d.class_of(x).is_some_and(|k| k == c);
        match d.class_of(r) {
            Some(k) if k == "Team" => (is(old, "Teams") || is(new_parent, "Teams"), false),
            Some(k) if k == "Teams" || k == "Players" => (new_parent.is_some(), false),
            Some(k) if k == "Player" => (false, is(new_parent, "Players")),
            _ => return Ok(()),
        }
    };
    if team_moved {
        relink_all_teams(lua)?;
    } else if player_in {
        relink_team(lua, r)?;
    }
    Ok(())
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let r = lua.create_table()?;
    r.set("stream_around", lua.create_function(|lua, (player, position): (Value, Value)| {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let player = opt_inst(&player).ok_or_else(|| rt_err("Player expected"))?;
        let position = opt_ud::<LVector3>(&position)
            .ok_or_else(|| rt_err("Unable to cast value to Vector3"))?.0;
        let mut w = world(lua)?;
        let complete = Arc::new(AtomicBool::new(!w.has_peer));
        if w.has_peer {
            w.stream_requests.push(crate::replicate::StreamRequest {
                player, position, complete: complete.clone(),
            });
        }
        drop(w);
        lua.create_function(move |_, ()| Ok(complete.load(Ordering::Relaxed)))
    })?)?;
    r.set(
        "fire",
        lua.create_function(|lua, args: MultiValue| {
            let mut it = args.into_iter();
            let inst = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("fire: instance expected"))?;
            let name = match it.next() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => return Err(rt_err("fire: event name expected")),
            };
            world(lua)?.fire(inst, &name, it.collect());
            flush_immediate(lua);
            Ok(())
        })?,
    )?;
    for (fn_name, core_only) in [("fire_game", false), ("fire_core", true)] {
        r.set(
            fn_name,
            lua.create_function(move |lua, args: MultiValue| {
                let mut it = args.into_iter();
                let inst = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("fire: instance expected"))?;
                let name = match it.next() {
                    Some(Value::String(s)) => s.to_str()?.to_string(),
                    _ => return Err(rt_err("fire: event name expected")),
                };
                let rest: Vec<Value> = it.collect();
                fire_filtered(lua, inst, &name, &rest, core_only);
                Ok(())
            })?,
        )?;
    }
    r.set(
        "create",
        lua.create_function(|lua, class: String| {
            let r = crate::runtime::ext::create_any(lua, &class)?;
            inst_value(lua, r)
        })?,
    )?;
    r.set("side", lua.create_function(|lua, ()| side_name(lua))?)?;
    // The chat step's per-frame reads, natively (players_chat.luau
    // `source_of`, `server_sources`): every frame it looked through each
    // channel's children for each player (an Instance made for every child,
    // per player), and through all of TextChatService's descendants.
    // `text_source_of(channel, user_id)`: the first child that IsA
    // TextSource with that UserId, in child order (`GetChildren`).
    r.set(
        "text_source_of",
        lua.create_function(|lua, (ch, uid): (Value, Value)| {
            // (`s.UserId == uid`: only a number can equal it)
            let uid = match uid {
                Value::Number(n) => n,
                Value::Integer(n) => n as f64,
                _ => return Ok(Value::Nil),
            };
            let Some(ch) = opt_inst(&ch) else { return Ok(Value::Nil) };
            let found = {
                let w = world(lua)?;
                let d = w.d();
                d.dom.get_by_ref(ch).and_then(|i| {
                    i.children().iter().copied().find(|c| {
                        d.dom.get_by_ref(*c).is_some_and(|ci| rustudio_core::doc::is_a(&ci.class, "TextSource"))
                            && match d.prop(*c, "UserId") {
                                Some(Variant::Int64(n)) => n as f64 == uid,
                                Some(Variant::Int32(n)) => n as f64 == uid,
                                Some(Variant::Float64(n)) => n == uid,
                                Some(Variant::Float32(n)) => n as f64 == uid,
                                // (unset: the property's default, 0)
                                None => uid == 0.0,
                                _ => false,
                            }
                    })
                })
            };
            match found {
                Some(r) => inst_value(lua, r),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    // `text_channels(root)`: its descendants that IsA TextChannel, in
    // `GetDescendants` order.
    r.set(
        "text_channels",
        lua.create_function(|lua, root: Value| {
            let refs: Vec<Ref> = match opt_inst(&root) {
                Some(root) => {
                    let w = world(lua)?;
                    let d = w.d();
                    d.dom
                        .descendants_of(root)
                        .filter(|i| i.referent() != root && rustudio_core::doc::is_a(&i.class, "TextChannel"))
                        .map(|i| i.referent())
                        .collect()
                }
                None => Vec::new(),
            };
            let t = lua.create_table_with_capacity(refs.len(), 0)?;
            for (i, r) in refs.into_iter().enumerate() {
                t.raw_set(i + 1, inst_value(lua, r)?)?;
            }
            Ok(t)
        })?,
    )?;
    r.set(
        "load_character",
        lua.create_function(|lua, p: Value| {
            if let Some(p) = opt_inst(&p) {
                world(lua)?.load_character.push(p);
            }
            Ok(())
        })?,
    )?;
    r.set(
        "kick",
        lua.create_function(|lua, (p, msg): (Value, String)| {
            let pref = opt_inst(&p);
            // A player who already left (not in Players) can't be kicked:
            // nothing happens, as in Roblox.
            if let Some(r) = pref {
                let gone = world(lua)?.d().dom.get_by_ref(r).is_none_or(|i| i.parent().is_none());
                if gone {
                    return Ok(());
                }
            }
            world(lua)?.kicks.push((pref, msg.clone()));
            world(lua)?.output.push((
                rustudio_core::log::Level::Info,
                if msg.is_empty() {
                    "You have been kicked by this experience or its moderators.".to_string()
                } else {
                    format!("You have been kicked by this experience or its moderators. Moderation message:  {msg}")
                },
            ));
            Ok(())
        })?,
    )?;
    r.set(
        "pages",
        lua.create_function(|lua, (inst, rows, size): (Value, Table, usize)| {
            let Some(r) = opt_inst(&inst) else { return Ok(()) };
            let mut pages = Vec::new();
            let mut cur = lua.create_table()?;
            for v in rows.sequence_values::<Value>() {
                cur.raw_push(v?)?;
                if cur.raw_len() >= size.max(1) {
                    pages.push(std::mem::replace(&mut cur, lua.create_table()?));
                }
            }
            if cur.raw_len() > 0 || pages.is_empty() {
                pages.push(cur);
            }
            super::pages::register_list(lua, r, pages, None)
        })?,
    )?;
    r.set(
        "web",
        lua.create_function(|lua, (kind, a, b): (String, Value, Value)| {
            let int = |v: &Value| match v {
                Value::Number(n) => *n as i64,
                Value::Integer(n) => *n as i64,
                _ => 0,
            };
            let text = |v: &Value| match v {
                Value::String(s) => s.to_string_lossy().to_string(),
                _ => String::new(),
            };
            // Local Studio test players (Server & Clients: Player1=-1, Player2=-2, ...)
            // have no Roblox web account; answer immediately without hitting Roblox APIs
            // or waiting on a signed-in session.
            match kind.as_str() {
                "groups" | "friends_online" | "friends" if int(&a) <= 0 => {
                    return Ok((0, Value::Table(lua.create_table()?)));
                }
                "friend" if int(&a) <= 0 || int(&b) <= 0 => {
                    return Ok((0, Value::Boolean(false)));
                }
                // Unauthenticated/offline Play sessions: Roblox's public groups endpoint
                // answers empty membership instead of HTTP 401.
                "groups" if rustudio_core::assets::session_client().is_none() => {
                    return Ok((0, Value::Table(lua.create_table()?)));
                }
                _ => {}
            }
            let poll_res = match kind.as_str() {
                "groups" => web::poll(&format!("groups:{}", int(&a)), web::groups(int(&a))),
                "friend" => web::poll(&format!("friend:{}:{}", int(&a), int(&b)), web::friend_status(int(&a), int(&b))),
                "friends_online" => web::poll(&format!("online:{}", int(&a)), web::friends_online(int(&a))),
                "friends" => web::poll(&format!("friends:{}", int(&a)), web::friends(int(&a))),
                "id_by_name" => web::poll_public(&format!("id:{}", text(&a).to_lowercase()), web::user_id_from_name(text(&a))),
                "name_by_id" => web::poll_public(&format!("name:{}", int(&a)), web::name_from_user_id(int(&a))),
                _ => return Err(rt_err(format!("unknown lookup {kind}"))),
            };
            Ok(match poll_res {
                web::Poll::Ready(v) => (0, json_to_lua(lua, &v)?),
                web::Poll::Failed(e) => (1, Value::String(lua.create_string(e)?)),
                web::Poll::Pending => (2, Value::Nil),
            })
        })?,
    )?;
    r.set(
        "core_gui",
        lua.create_function(|lua, ()| {
            let cg = {
                let mut w = world(lua)?;
                let d = w.dm();
                let root = d.dom.root_ref();
                match d.find_child(root, "CoreGui") {
                    Some(r) => r,
                    None => d.insert(root, rbx_dom_weak::InstanceBuilder::new("CoreGui").with_name("CoreGui")),
                }
            };
            inst_value(lua, cg)
        })?,
    )?;
    r.set(
        "core_gui_enabled",
        lua.create_function(|lua, name: String| {
            Ok(!world(lua)?.core_gui_off.contains(&name))
        })?,
    )?;
    r.set(
        "is_focused",
        lua.create_function(|_, inst: Value| {
            Ok(opt_inst(&inst).is_some_and(|r| crate::gui::share().focus == Some(r)))
        })?,
    )?;
    r.set(
        "gui_box",
        lua.create_function(|lua, inst: Value| {
            if let Some(r) = opt_inst(&inst) {
                if let Some(b) = world(lua)?.input.gui_layout.get(&r).copied() {
                    return Ok((b.pos[0], b.pos[1], b.size[0], b.size[1]));
                }
            }
            Ok((0.0f32, 0.0f32, 0.0f32, 0.0f32))
        })?,
    )?;
    r.set(
        "viewport_size",
        lua.create_function(|lua, ()| {
            let s = world(lua)?.input.view_size;
            Ok((s[0], s[1]))
        })?,
    )?;
    r.set(
        "core_scripts_active",
        lua.create_function(|lua, ()| Ok(world(lua).is_ok_and(|w| !w.core_scripts.scripts.is_empty())))?,
    )?;
    r.set(
        "mark_dirty",
        lua.create_function(|lua, ()| {
            if let Some(mut st) = lua.app_data_mut::<PlayersChatStep>() {
                st.dirty = true;
            }
            Ok(())
        })?,
    )?;
    r.set(
        "toggle_pause_menu",
        lua.create_function(|_, ()| {
            crate::gui::share().toggle_pause_menu_req = true;
            Ok(())
        })?,
    )?;
    r.set(
        "toggle_emotes",
        lua.create_function(|_, ()| {
            crate::gui::share().toggle_emotes_req = true;
            Ok(())
        })?,
    )?;
    r.set(
        "emote_notice",
        lua.create_function(|_, msg: String| {
            crate::gui::share().emote_notice = Some(msg);
            Ok(())
        })?,
    )?;
    // Non-blocking background prefetch helpers for Players avatar/character APIs
    // so InspectAndBuy / scripts never freeze the gameplay worker on HTTP or disk I/O.
    r.set(
        "prefetch_user",
        lua.create_function(|lua, (uid, skip_own): (Value, bool)| {
            let Some(u) = num(&uid).filter(|n| *n >= 1.0).map(|n| n as u64) else {
                return Ok(0.0f64);
            };
            if skip_own && world(lua)?.avatar.as_ref().is_some_and(|l| l.user_id == u) {
                return Ok(0.0f64);
            }
            Ok(crate::runtime::domains::avatar::web::start_prefetch_user_avatar(u) as f64)
        })?,
    )?;
    r.set(
        "prefetch_outfit",
        lua.create_function(|_, oid: Value| {
            let Some(o) = num(&oid).filter(|n| *n >= 1.0).map(|n| n as u64) else {
                return Ok(0.0f64);
            };
            Ok(crate::runtime::domains::avatar::web::start_prefetch_outfit_avatar(o) as f64)
        })?,
    )?;
    r.set(
        "prefetch_desc_assets",
        lua.create_function(|lua, (desc_v, rig_v): (Value, Value)| {
            let Some(desc) = opt_inst(&desc_v) else {
                return Ok(0.0f64);
            };
            let r15 = match rig_v {
                v @ Value::UserData(_) => opt_ud::<LEnumItem>(&v).is_none_or(|e| e.name != "R6"),
                _ => true,
            };
            let mut reqs: Vec<(u64, Option<String>)> = Vec::new();
            {
                use crate::runtime::domains::avatar::desc::{body_part_id, BODY_PARTS};
                let w = world(lua)?;
                let d = w.d();
                for part in BODY_PARTS {
                    let id = body_part_id(&d.dom, desc, part);
                    if id > 0 {
                        if part == "Head" && r15 {
                            reqs.push((id as u64, Some("avatar_meshpart_head".to_string())));
                        }
                        reqs.push((id as u64, None));
                    }
                }
            }
            if let Ok(accs) = crate::runtime::domains::avatar::desc::accessories(lua, desc) {
                for a in accs {
                    if a.asset_id > 0 {
                        if r15 {
                            reqs.push((a.asset_id as u64, Some("avatar_meshpart_accessory".to_string())));
                        }
                        reqs.push((a.asset_id as u64, None));
                    }
                }
            }
            Ok(crate::runtime::domains::avatar::web::start_prefetch_assets(reqs) as f64)
        })?,
    )?;
    r.set(
        "prefetch_user_assets",
        lua.create_function(|lua, (uid_v, appearance_only): (Value, bool)| {
            let Some(u) = num(&uid_v).filter(|n| *n >= 1.0).map(|n| n as u64) else {
                return Ok(0.0f64);
            };
            let mut reqs: Vec<(u64, Option<String>)> = Vec::new();
            let own = (!appearance_only)
                .then(|| world(lua).ok()?.avatar.clone().filter(|l| l.user_id == u))
                .flatten();
            if let Some(look) = own {
                let r15 = look.r15;
                if let Some(hid) = look.head_id.filter(|&id| id > 0) {
                    if r15 {
                        reqs.push((hid, Some("avatar_meshpart_head".to_string())));
                    }
                    reqs.push((hid, None));
                }
                for (_, id) in &look.body_part_ids {
                    if *id > 0 {
                        reqs.push((*id, None));
                    }
                }
                for (_, id) in &look.accessory_ids {
                    if *id > 0 {
                        if r15 {
                            reqs.push((*id, Some("avatar_meshpart_accessory".to_string())));
                        }
                        reqs.push((*id, None));
                    }
                }
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(Some(info)) = crate::runtime::domains::avatar::web::cached_user_avatar(u) {
                    let r15 = info.r15;
                    for a in &info.assets {
                        if a.id == 0 {
                            continue;
                        }
                        let kind = crate::avatar::asset_type_name(&a.type_name, a.type_id);
                        if crate::avatar::is_animation_pack(&kind) {
                            continue;
                        }
                        if !appearance_only && r15 {
                            if kind == "Head" || kind == "DynamicHead" {
                                reqs.push((a.id, Some("avatar_meshpart_head".to_string())));
                            } else if !matches!(kind.as_str(), "Torso" | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg" | "Shirt" | "Pants" | "ShirtGraphic" | "TShirt" | "Face") {
                                reqs.push((a.id, Some("avatar_meshpart_accessory".to_string())));
                            }
                        }
                        reqs.push((a.id, None));
                    }
                }
            }
            Ok(crate::runtime::domains::avatar::web::start_prefetch_assets(reqs) as f64)
        })?,
    )?;
    r.set(
        "prefetch_poll",
        lua.create_function(|_, job: f64| {
            Ok(crate::runtime::domains::avatar::web::poll_prefetch(job as u64))
        })?,
    )?;
    r.set(
        "call_players",
        lua.create_function(|lua, (this, name, rest): (Value, String, MultiValue)| {
            let Some(r) = opt_inst(&this) else {
                return Err(rt_err("Expected ':' not '.' calling member function"));
            };
            let mut argv: Vec<Value> = Vec::with_capacity(1 + rest.len());
            argv.push(this);
            argv.extend(rest);
            let mv = MultiValue::from_vec(argv);
            if let Some(res) = call(lua, &name, r, &mv) {
                res
            } else if let Some(res) = crate::runtime::ext::call(lua, &name, r, &mv) {
                res
            } else {
                Err(rt_err(format!("{name} is not available")))
            }
        })?,
    )?;
    let r_ui = r.clone();
    r.set(
        "load_ui",
        lua.create_function(move |lua, api: Value| {
            lua.load(LUAU_UI)
                .set_name("=rustudio.players_chat_ui")
                .call::<Value>((r_ui.clone(), api))
        })?,
    )?;
    let methods: Table = lua.globals().get("__rs_lua_methods")?;
    lua.load(LUAU)
        .set_name("=rustudio.players_chat")
        .call::<()>((methods.clone(), r))?;
    // LocalizationService's translators (yield in Roblox: one frame here).
    let loc_fn = lua.create_function(|lua, (scope, locale): (Value, String)| {
        loc::new_translator(lua, None, &locale)
    })?;
    lua.globals().set("__rs_pc_translator", loc_fn)?;
    lua.load(
        r#"
local M = __rs_lua_methods
local function player_locale(p)
    local ok, l = pcall(function() return p.LocaleId end)
    return ok and l or "en-us"
end
M.GetTranslatorForPlayerAsync = function(self, player)
    if player == nil then error("Argument 1 missing or nil", 0) end
    if typeof(player) ~= "Instance" then error("Unable to cast value to Object", 0) end
    task.wait()
    -- (Studio, measured: an unpublished place has no cloud tables.)
    if game.GameId == 0 then error("Publishing the game is required to use GetTranslatorForPlayerAsync API.", 0) end
    if not player:IsA("Player") then error("Instance was not a player", 0) end
    return __rs_pc_translator(nil, player_locale(player))
end
M.GetTranslatorForPlayer = function(self, player)
    if player == nil then error("Player cannot be nil", 0) end
    if typeof(player) ~= "Instance" then error("Unable to cast value to Object", 0) end
    if not player:IsA("Player") then error("Instance was not a player", 0) end
    return __rs_pc_translator(nil, player_locale(player))
end
M.GetTranslatorForLocaleAsync = function(self, locale)
    if locale == nil then error("Argument 1 missing or nil", 0) end
    local s
    if type(locale) == "string" then s = locale
    elseif type(locale) == "table" then s = "{}"
    else s = tostring(locale) end
    if #s < 2 then error("Too few characters in locale id!", 0) end
    task.wait()
    return __rs_pc_translator(nil, s)
end
-- The player's country from their locale (Studio's test player: US).
M.GetCountryRegionForPlayerAsync = function(self, player)
    if player == nil then error("Argument 1 missing or nil", 0) end
    if typeof(player) ~= "Instance" then error("Unable to cast value to Object", 0) end
    if not player:IsA("Player") then error("Instance was not a player", 0) end
    task.wait()
    local l = player_locale(player)
    local region = l:match("%-(%a%a)$")
    return region and region:upper() or "US"
end
"#,
    )
    .set_name("=rustudio.players_chat.loc")
    .exec()?;
    Ok(())
}

struct PlayersChatStep {
    step_fn: Option<mlua::RegistryKey>,
    /// True while client fallback UI, pending whisper, or initial setup/sync
    /// requires per-frame stepping even with no DOM marks.
    wants_tick: bool,
    /// Explicitly dirtied from Luau (e.g., pending whisper queued).
    dirty: bool,
    doc_id: u64,
    last_core_scripts: bool,
    /// Snapshot of `Players` / `Teams` direct children so raw `dom.destroy` or
    /// `dom.insert` calls that bypass `mark_tree` are still detected immediately.
    players_ref: Option<Ref>,
    teams_ref: Option<Ref>,
    last_players_children: Vec<Ref>,
    last_teams_children: Vec<Ref>,
    scratch_marks: Vec<doc::Mark>,
}

impl Default for PlayersChatStep {
    fn default() -> Self {
        Self {
            step_fn: None,
            wants_tick: true,
            dirty: true,
            doc_id: 0,
            last_core_scripts: false,
            players_ref: None,
            teams_ref: None,
            last_players_children: Vec::new(),
            last_teams_children: Vec::new(),
            scratch_marks: Vec::new(),
        }
    }
}

fn find_service_ref(d: &Document, cached: &mut Option<Ref>, class: &str) -> Option<Ref> {
    if let Some(r) = *cached {
        if d.dom.get_by_ref(r).is_some_and(|i| i.class == class && i.parent() == d.dom.root_ref()) {
            return Some(r);
        }
        *cached = None;
    }
    let found = d
        .dom
        .root()
        .children()
        .iter()
        .copied()
        .find(|&c| d.dom.get_by_ref(c).is_some_and(|i| i.class == class));
    *cached = found;
    found
}

/// True if `r` is deleted/unparented, the DataModel root, or inside one of the
/// services `players_chat.luau`'s step inspects (`Players`, `Teams`,
/// `TextChatService`, `CoreGui`).
fn is_chat_relevant_ref(d: &Document, r: Ref) -> bool {
    let root = d.dom.root_ref();
    if r == root {
        return true;
    }
    let Some(mut cur) = d.dom.get_by_ref(r) else {
        return true;
    };
    for _ in 0..128 {
        let parent = cur.parent();
        if parent == root {
            return matches!(
                cur.class.as_str(),
                "Players" | "Teams" | "TextChatService" | "CoreGui"
            );
        }
        let Some(p) = d.dom.get_by_ref(parent) else {
            return true;
        };
        cur = p;
    }
    true
}

pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    // No chat session in the edit DataModel (the plugin host's VM): the
    // channels, commands and TextSources are made by Play.
    if world(lua).map_or(true, |w| w.mode == RunMode::Edit) {
        return Ok(());
    }
    if lua.app_data_ref::<PlayersChatStep>().is_none() {
        lua.set_app_data(PlayersChatStep::default());
    }
    let should_run = {
        let mut st = lua.app_data_mut::<PlayersChatStep>().expect("players_chat step state");
        let mut w = world(lua)?;
        let core_scripts = !w.core_scripts.scripts.is_empty();
        let d = w.dm();
        let mut dirty = st.dirty || st.doc_id != d.id || st.last_core_scripts != core_scripts;
        if st.doc_id != d.id {
            st.players_ref = None;
            st.teams_ref = None;
            st.last_players_children.clear();
            st.last_teams_children.clear();
        }
        st.doc_id = d.id;
        st.last_core_scripts = core_scripts;
        let players_children: &[Ref] = find_service_ref(d, &mut st.players_ref, "Players")
            .and_then(|r| d.dom.get_by_ref(r))
            .map_or(&[], |i| i.children());
        if players_children != st.last_players_children.as_slice() {
            st.last_players_children.clear();
            st.last_players_children.extend_from_slice(players_children);
            dirty = true;
        }
        let teams_children: &[Ref] = find_service_ref(d, &mut st.teams_ref, "Teams")
            .and_then(|r| d.dom.get_by_ref(r))
            .map_or(&[], |i| i.children());
        if teams_children != st.last_teams_children.as_slice() {
            st.last_teams_children.clear();
            st.last_teams_children.extend_from_slice(teams_children);
            dirty = true;
        }
        st.scratch_marks.clear();
        let ok = d.visit_marks_for(doc::Reader::PlayersChat, |&m| st.scratch_marks.push(m));
        if !ok {
            dirty = true;
        } else if !dirty && !st.wants_tick {
            for &m in &st.scratch_marks {
                match m {
                    doc::Mark::Prop(r, name) => {
                        if name.as_str() != "Name" || is_chat_relevant_ref(d, r) {
                            dirty = true;
                            break;
                        }
                    }
                    doc::Mark::Tree(r) => {
                        if is_chat_relevant_ref(d, r) {
                            dirty = true;
                            break;
                        }
                    }
                }
            }
        }
        st.scratch_marks.clear();
        if st.scratch_marks.capacity() > 1024 {
            st.scratch_marks.shrink_to(1024);
        }
        st.dirty = false;
        dirty || st.wants_tick
    };
    if !should_run {
        return Ok(());
    }
    let f: Option<Function> = {
        let cached = lua
            .app_data_ref::<PlayersChatStep>()
            .and_then(|st| st.step_fn.as_ref().and_then(|k| lua.registry_value::<Function>(k).ok()));
        match cached {
            Some(f) => Some(f),
            None => match lua.globals().get::<Function>("__rs_pc_step") {
                Ok(f) => {
                    if let Ok(key) = lua.create_registry_value(f.clone()) {
                        if let Some(mut st) = lua.app_data_mut::<PlayersChatStep>() {
                            st.step_fn = Some(key);
                        }
                    }
                    Some(f)
                }
                Err(_) => None,
            },
        }
    };
    if let Some(f) = f {
        match f.call::<Value>(dt) {
            Ok(v) => {
                let wants_tick = matches!(v, Value::Boolean(true));
                if let Some(mut st) = lua.app_data_mut::<PlayersChatStep>() {
                    st.wants_tick = wants_tick;
                }
            }
            Err(e) => {
                if let Some(mut st) = lua.app_data_mut::<PlayersChatStep>() {
                    st.wants_tick = true;
                }
                world(lua)?.output.push((rustudio_core::log::Level::Error, crate::runtime::error_message(&e)));
            }
        }
    }
    Ok(())
}

// ------------------------------------------------- play session (play_game.rs)

/// The signed-in account's identity fields for Play's local player.
#[derive(Clone, Copy, Debug, Default)]
pub struct Identity {
    pub account_age: i32,
    pub verified: bool,
    pub premium: bool,
}

/// Starts fetching `uid`'s account identity in the background without blocking.
pub fn prefetch_account_identity(uid: i64) {
    let _ = web::poll(&format!("identity:{uid}"), web::identity(uid));
}

/// Fetches `uid`'s identity through the login session (waits up to `max`;
/// kept for the process). None when signed out or unreachable.
pub fn account_identity(uid: i64, max: std::time::Duration) -> Option<Identity> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = max;
        return match web::poll(&format!("identity:{uid}"), web::identity(uid)) {
            web::Poll::Ready(v) => Some(Identity {
                account_age: v["AccountAge"].as_i64().unwrap_or(0) as i32,
                verified: v["HasVerifiedBadge"].as_bool().unwrap_or(false),
                premium: v["Premium"].as_bool().unwrap_or(false),
            }),
            web::Poll::Failed(_) | web::Poll::Pending => None,
        };
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let t0 = rustudio_core::time::Instant::now();
        loop {
            match web::poll(&format!("identity:{uid}"), web::identity(uid)) {
                web::Poll::Ready(v) => {
                    return Some(Identity {
                        account_age: v["AccountAge"].as_i64().unwrap_or(0) as i32,
                        verified: v["HasVerifiedBadge"].as_bool().unwrap_or(false),
                        premium: v["Premium"].as_bool().unwrap_or(false),
                    })
                }
                web::Poll::Failed(_) => return None,
                web::Poll::Pending if t0.elapsed() < max => std::thread::sleep(std::time::Duration::from_millis(20)),
                web::Poll::Pending => return None,
            }
        }
    }
}

/// A line or command the local player sent (TextChannel:SendAsync, whisper,
/// or legacy chat), to carry to the server runtime.
pub struct Outgoing {
    pub kind: String,
    pub channel: Option<Ref>,
    pub text: String,
    pub raw_text: String,
    pub metadata: String,
    pub id: String,
    pub target_uid: i64,
}

/// The client's queued SendAsync / chat messages.
pub fn take_outgoing(lua: &Lua) -> Vec<Outgoing> {
    let Ok(t) = lua.globals().get::<Table>("__rs_pc_outbox") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in t.clone().sequence_values::<Table>().flatten() {
        let kind: String = v.get("kind").unwrap_or_else(|_| "msg".to_string());
        let channel = v.get::<Value>("channel").ok().and_then(|c| opt_inst(&c));
        let text: String = v.get("text").unwrap_or_default();
        let raw_text: String = v.get("raw_text").unwrap_or_else(|_| text.clone());
        out.push(Outgoing {
            kind,
            channel,
            text,
            raw_text,
            metadata: v.get("metadata").unwrap_or_default(),
            id: v.get("id").unwrap_or_default(),
            target_uid: v.get("target_uid").unwrap_or(0),
        });
    }
    let _ = t.clear();
    out
}

/// The server runtime receives a message: Player.Chatted, commands,
/// ShouldDeliverCallback. Returns the user ids it's delivered to.
pub fn server_receive(lua: &Lua, player: Ref, channel: Option<Ref>, m: &Outgoing) -> Vec<i64> {
    let f: Function = match lua.globals().get("__rs_pc_server_receive") {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let res = (|| -> mlua::Result<Vec<i64>> {
        let ch_val = match channel {
            Some(c) => inst_value(lua, c)?,
            None => Value::Nil,
        };
        let ids: Table = f.call((
            inst_value(lua, player)?,
            ch_val,
            m.kind.as_str(),
            m.text.as_str(),
            m.raw_text.as_str(),
            m.metadata.as_str(),
            m.id.as_str(),
            m.target_uid,
        ))?;
        Ok(ids.sequence_values::<i64>().flatten().collect())
    })();
    match res {
        Ok(v) => v,
        Err(e) => {
            if let Ok(mut w) = world(lua) {
                w.output.push((rustudio_core::log::Level::Error, crate::runtime::error_message(&e)));
            }
            Vec::new()
        }
    }
}

/// The client runtime receives a delivered message (MessageReceived, the
/// CoreGui window line, and the BubbleChat BillboardGui).
pub fn client_receive(lua: &Lua, channel: Option<Ref>, sender: i64, m: &Outgoing) {
    let Ok(f) = lua.globals().get::<Function>("__rs_pc_client_receive") else {
        return;
    };
    let r = (|| -> mlua::Result<()> {
        let ch_val = match channel {
            Some(c) => inst_value(lua, c)?,
            None => Value::Nil,
        };
        f.call::<()>((
            ch_val,
            sender,
            m.kind.as_str(),
            m.text.as_str(),
            m.raw_text.as_str(),
            m.metadata.as_str(),
            m.id.as_str(),
        ))
    })();
    if let Err(e) = r {
        if let Ok(mut w) = world(lua) {
            w.output.push((rustudio_core::log::Level::Error, crate::runtime::error_message(&e)));
        }
    }
}

/// Programmatic chat input (e.g. emote wheel "/e wave"): goes through
/// TextChatService's target channel or legacy chat.
pub fn chat_input(lua: &Lua, text: &str) -> bool {
    let Ok(f) = lua.globals().get::<Function>("__rs_pc_chat_input") else {
        return false;
    };
    f.call::<bool>(text).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_core::doc::Document;

    #[test]
    fn text_chat_defaults_and_callbacks_match_studio() {
        let mut doc = Document::new_place();
        doc.ensure_services();
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().expect("globals");
        // Step server setup once to create configs, default channels & commands
        step(&rt.lua, 1.0 / 60.0).expect("step");
        let res: String = rt
            .lua
            .load(
                r#"
                local T = game:GetService("TextChatService")
                local C = game:GetService("Chat")
                assert(T.ChatVersion == Enum.ChatVersion.TextChatService, "ChatVersion")
                assert(T.CreateDefaultTextChannels == true, "CreateDefaultTextChannels")
                assert(T.CreateDefaultCommands == true, "CreateDefaultCommands")
                assert(T.ChatTranslationEnabled == false, "ChatTranslationEnabled")
                assert(C.LoadDefaultChat == true, "LoadDefaultChat")
                assert(C.BubbleChatEnabled == false, "BubbleChatEnabled")

                local cwc = T:FindFirstChildOfClass("ChatWindowConfiguration")
                local cib = T:FindFirstChildOfClass("ChatInputBarConfiguration")
                local ctc = T:FindFirstChildOfClass("ChannelTabsConfiguration")
                local bcc = T:FindFirstChildOfClass("BubbleChatConfiguration")
                assert(cwc and cib and ctc and bcc, "all 4 configs")
                assert(cwc.TextSize == 18 and cwc.FontFace.Family:find("BuilderSans", 1, true), "cwc defaults")
                assert(cib.TextSize == 18 and cib.KeyboardKeyCode == Enum.KeyCode.Slash, "cib defaults")
                assert(ctc.Enabled == false and ctc.BackgroundTransparency == 0 and ctc.TextStrokeTransparency == 1, "ctc defaults")
                assert(bcc.TextSize == 20 and bcc.MaxBubbles == 3 and bcc.MinimizeDistance == 40 and bcc.MaxDistance == 100, "bcc defaults")
                assert(bcc:FindFirstChildOfClass("UIGradient") and bcc:FindFirstChildOfClass("ImageLabel")
                    and bcc:FindFirstChildOfClass("UICorner") and bcc:FindFirstChildOfClass("UIPadding"), "bcc children")

                -- ChatWindowMessageProperties is NotCreatable; DeriveNewMessageProperties copies CWC
                assert(not pcall(function() return Instance.new("ChatWindowMessageProperties") end), "cwmp not creatable")
                local derived = cwc:DeriveNewMessageProperties()
                assert(derived.TextSize == 18 and derived.PrefixTextProperties == nil, "derived")
                local bmp = Instance.new("BubbleChatMessageProperties")
                assert(bmp.TextSize == 16 and bmp.TailVisible == true, "bmp defaults")

                -- Read-only guards
                assert(not pcall(function() cib.IsFocused = true end), "IsFocused ro")
                assert(not pcall(function() cwc.AbsoluteSize = Vector2.zero end), "AbsoluteSize ro")

                -- Default channels & 9 default commands
                local tcf = T:FindFirstChild("TextChannels")
                local cmdf = T:FindFirstChild("TextChatCommands")
                assert(tcf and tcf:FindFirstChild("RBXGeneral") and tcf:FindFirstChild("RBXSystem"), "default channels")
                assert(cmdf and #cmdf:GetChildren() == 9, "9 default commands")

                -- Legacy Chat callbacks & SetBubbleChatSettings validation
                assert(not pcall(function() C:SetBubbleChatSettings(123) end), "bad bcs")
                C:RegisterChatCallback(Enum.ChatCallbackType.OnServerReceivingMessage, function(x) return x + 1 end)
                assert(C:InvokeChatCallback(Enum.ChatCallbackType.OnServerReceivingMessage, 9) == 10, "chat cb")
                return "ok"
                "#,
            )
            .eval()
            .expect("luau chat unit test");
        assert_eq!(res, "ok");
    }

    /// A player's message comes with the default PrefixText the Roblox
    /// client gives it: the sender's DisplayName and a colon in its name
    /// colour as rich text, the colour its Name hashes to (Roblox's classic
    /// palette) or, on a team, the team's colour. ExpChat draws it as it is.
    #[test]
    fn message_prefix_is_the_sender_name_in_its_colour() {
        let mut doc = Document::new_place();
        doc.ensure_services();
        let root = doc.dom.root_ref();
        let players = doc.find_child(root, "Players").unwrap();
        let teams = doc.find_child(root, "Teams").unwrap();
        let red = doc.dom.insert(
            teams,
            rbx_dom_weak::InstanceBuilder::new("Team")
                .with_name("Red")
                .with_property("TeamColor", Variant::BrickColor(rbx_dom_weak::types::BrickColor::ReallyRed)),
        );
        let player = |name: &str, display: &str, id: i64| {
            rbx_dom_weak::InstanceBuilder::new("Player")
                .with_name(name)
                .with_property("DisplayName", display.to_string())
                .with_property("UserId", Variant::Int64(id))
        };
        doc.dom.insert(players, player("Builderman", "Builder", 156));
        doc.dom.insert(
            players,
            player("Teamed", "OnRed", 157)
                .with_property("Team", Variant::Ref(red))
                .with_property("TeamColor", Variant::BrickColor(rbx_dom_weak::types::BrickColor::ReallyRed))
                .with_property("Neutral", false),
        );
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().expect("globals");
        step(&rt.lua, 1.0 / 60.0).expect("step");
        let res: String = rt
            .lua
            .load(
                r#"
                local T = game:GetService("TextChatService")
                local general = T:FindFirstChild("TextChannels"):FindFirstChild("RBXGeneral")
                local got = {}
                T.MessageReceived:Connect(function(m) table.insert(got, m.PrefixText) end)
                __rs_pc_client_receive(general, 156, "text", "hi", "hi", "", "m1")
                __rs_pc_client_receive(general, 157, "text", "hi", "hi", "", "m2")
                return table.concat(got, "|")
                "#,
            )
            .eval()
            .expect("messages");
        assert_eq!(res, r##"<font color="#6b327c">Builder:</font>|<font color="#ff0000">OnRed:</font>"##);
    }

    #[test]
    fn player_team_and_team_color_sync() {
        let mut doc = Document::new_place();
        doc.ensure_services();
        let teams = doc.find_child(doc.dom.root_ref(), "Teams").unwrap();
        let players = doc.find_child(doc.dom.root_ref(), "Players").unwrap();
        let red_bc = rbx_dom_weak::types::BrickColor::ReallyRed;
        let blu_bc = rbx_dom_weak::types::BrickColor::ReallyBlue;
        let spec_bc = rbx_dom_weak::types::BrickColor::White;
        doc.dom.insert(
            teams,
            rbx_dom_weak::InstanceBuilder::new("Team")
                .with_name("RED")
                .with_property("TeamColor", Variant::BrickColor(red_bc)),
        );
        doc.dom.insert(
            teams,
            rbx_dom_weak::InstanceBuilder::new("Team")
                .with_name("BLU")
                .with_property("TeamColor", Variant::BrickColor(blu_bc)),
        );
        let spec = doc.dom.insert(
            teams,
            rbx_dom_weak::InstanceBuilder::new("Team")
                .with_name("Spectator")
                .with_property("TeamColor", Variant::BrickColor(spec_bc)),
        );
        doc.dom.insert(
            players,
            rbx_dom_weak::InstanceBuilder::new("Player")
                .with_name("P1")
                .with_property("Team", Variant::Ref(spec))
                .with_property("TeamColor", Variant::BrickColor(spec_bc))
                .with_property("Neutral", Variant::Bool(false)),
        );
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().expect("globals");
        let res: String = rt
            .lua
            .load(
                r#"
                local P = game:GetService("Players"):FindFirstChild("P1")
                local T = game:GetService("Teams")
                local log = {}
                T.RED.PlayerAdded:Connect(function(p) table.insert(log, "+RED:" .. p.Name) end)
                T.RED.PlayerRemoved:Connect(function(p) table.insert(log, "-RED:" .. p.Name) end)
                T.Spectator.PlayerRemoved:Connect(function(p) table.insert(log, "-Spec:" .. p.Name) end)
                local teamChanged = 0
                P:GetPropertyChangedSignal("Team"):Connect(function() teamChanged += 1 end)

                -- Setting TeamColor while not Neutral updates Team and fires Team signals
                P.TeamColor = BrickColor.new(1, 0, 0)
                assert(P.Team == T.RED, "TeamColor -> Team RED")
                assert(#T.RED:GetPlayers() == 1 and T.RED:GetPlayers()[1] == P, "RED GetPlayers")
                assert(teamChanged == 1, "Team signal fired")

                -- Setting Team updates TeamColor and Neutral
                P.Team = T.BLU
                assert(P.TeamColor == T.BLU.TeamColor and P.Neutral == false, "Team -> TeamColor BLU")
                assert(#T.RED:GetPlayers() == 0 and #T.BLU:GetPlayers() == 1, "BLU GetPlayers")

                -- Setting Neutral = true clears Team; setting Neutral = false restores Team from TeamColor
                P.Neutral = true
                assert(P.Team == nil, "Neutral true clears Team")
                P.TeamColor = BrickColor.new(1, 0, 0)
                assert(P.Team == nil, "TeamColor while Neutral stays nil")
                P.Neutral = false
                assert(P.Team == T.RED, "Neutral false resolves Team from TeamColor")

                -- Setting Team = nil sets Neutral = true
                P.Team = nil
                assert(P.Neutral == true and P.Team == nil, "Team nil sets Neutral")
                return table.concat(log, ",")
                "#,
            )
            .eval()
            .expect("team sync test");
        assert!(res.contains("-Spec:P1") && res.contains("+RED:P1") && res.contains("-RED:P1"), "got {res}");
    }

    /// A client's players follow the TeamColor and Neutral the server sends
    /// (Player.Team isn't replicated), and every player is relinked when a
    /// Team enters or leaves Teams or changes colour, with Team.PlayerAdded /
    /// PlayerRemoved and Changed("Team"), as Roblox relinks them.
    #[test]
    fn replicated_team_colors_move_players_between_teams() {
        use rbx_dom_weak::types::BrickColor;
        let mut doc = Document::new_place();
        doc.ensure_services();
        let root = doc.dom.root_ref();
        let teams = doc.find_child(root, "Teams").unwrap();
        let players = doc.find_child(root, "Players").unwrap();
        let lobby = doc.find_child(root, "ReplicatedStorage").unwrap();
        let team = |name: &str, bc: BrickColor| {
            rbx_dom_weak::InstanceBuilder::new("Team").with_name(name).with_property("TeamColor", Variant::BrickColor(bc))
        };
        doc.dom.insert(teams, team("Citizens", BrickColor::White));
        doc.dom.insert(teams, team("Police", BrickColor::BrightBlue));
        // As a networked server sends them: White and Neutral are the defaults,
        // so a Citizen comes with Neutral false alone.
        let citizen = doc.dom.insert(lobby, rbx_dom_weak::InstanceBuilder::new("Player").with_name("Citizen").with_property("Neutral", false));
        let loner = doc.dom.insert(lobby, rbx_dom_weak::InstanceBuilder::new("Player").with_name("Loner"));
        let rt = Runtime::new().expect("runtime");
        let mut w = World::new(doc, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().expect("globals");
        rt.apply_parent(citizen, players);
        rt.apply_parent(loner, players);
        let check = |code: &str| -> String { rt.lua.load(code).eval::<String>().unwrap_or_else(|e| panic!("{e}")) };
        assert_eq!(
            check(
                r#"
                local P, T = game:GetService("Players"), game:GetService("Teams")
                assert(P.Citizen.Team == T.Citizens, "a White, not Neutral player is a Citizen")
                assert(P.Loner.Team == nil and P.Loner.Neutral, "Neutral by default")
                assert(#T.Citizens:GetPlayers() == 1 and #T.Police:GetPlayers() == 0, "GetPlayers")
                _G.log = {}
                for _, t in T:GetTeams() do
                    t.PlayerAdded:Connect(function(p) table.insert(_G.log, "+" .. t.Name .. ":" .. p.Name) end)
                    t.PlayerRemoved:Connect(function(p) table.insert(_G.log, "-" .. t.Name .. ":" .. p.Name) end)
                end
                P.Citizen.Changed:Connect(function(k) if k == "Team" then table.insert(_G.log, "Team=" .. tostring(P.Citizen.Team)) end end)
                return "ok"
                "#
            ),
            "ok"
        );
        let log = |rt: &Runtime| -> String {
            rt.dispatch();
            rt.lua.load("local s = table.concat(_G.log, ',') _G.log = {} return s").eval().unwrap()
        };
        rt.apply_prop(citizen, "TeamColor", Variant::BrickColor(BrickColor::BrightBlue));
        assert_eq!(log(&rt), "-Citizens:Citizen,+Police:Citizen,Team=Police");
        rt.apply_prop(citizen, "Neutral", Variant::Bool(true));
        assert_eq!(log(&rt), "-Police:Citizen,Team=nil");
        rt.apply_prop(citizen, "Neutral", Variant::Bool(false));
        assert_eq!(log(&rt), "+Police:Citizen,Team=Police");
        // A Team of the same colour added later doesn't take the player (the
        // first one in Teams does); the first one leaving hands it over.
        assert_eq!(
            check(
                r#"
                local P, T = game:GetService("Players"), game:GetService("Teams")
                local swat = Instance.new("Team")
                swat.Name = "Swat"
                swat.TeamColor = BrickColor.new("Bright blue")
                swat.PlayerAdded:Connect(function(p) table.insert(_G.log, "+Swat:" .. p.Name) end)
                swat.PlayerRemoved:Connect(function(p) table.insert(_G.log, "-Swat:" .. p.Name) end)
                swat.Parent = T
                assert(P.Citizen.Team == T.Police, "still Police")
                assert(#swat:GetPlayers() == 1, "GetPlayers counts by colour")
                T.Police.Parent = nil
                assert(P.Citizen.Team == swat, "Swat once Police left")
                return "ok"
                "#
            ),
            "ok"
        );
        assert_eq!(log(&rt), "-Police:Citizen,+Swat:Citizen,Team=Swat");
        // A Team changing its colour lets go of the player.
        check(r#"game:GetService("Teams").Swat.TeamColor = BrickColor.new("Lime green") return """#);
        assert_eq!(log(&rt), "-Swat:Citizen,Team=nil");
    }

    /// Setting Player.Team sets TeamColor and Neutral (as in Roblox), with
    /// its two errors.
    #[test]
    fn setting_team_needs_players_and_teams() {
        let mut doc = Document::new_place();
        doc.ensure_services();
        let root = doc.dom.root_ref();
        let players = doc.find_child(root, "Players").unwrap();
        doc.dom.insert(players, rbx_dom_weak::InstanceBuilder::new("Player").with_name("P"));
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().expect("globals");
        let res: String = rt
            .lua
            .load(
                r#"
                local P = game:GetService("Players").P
                local loose = Instance.new("Team")
                local ok, e = pcall(function() P.Team = loose end)
                assert(not ok and e:find("team must be a child of the Teams service"), tostring(e))
                loose.TeamColor = BrickColor.new("Really red")
                loose.Parent = game:GetService("Teams")
                P.Team = loose
                assert(P.Team == loose and P.Neutral == false and P.TeamColor == loose.TeamColor, "on the team")
                P.Parent = nil
                ok, e = pcall(function() P.Team = nil end)
                assert(not ok and e:find("Failed to set P's team because the player left the game"), tostring(e))
                return "ok"
                "#,
            )
            .eval()
            .expect("set team");
        assert_eq!(res, "ok");
    }

    /// A kick belongs to the VM / World that made it: a stopping Play's kick
    /// (e.g. PlayerRemoving -> session end -> Kick) or a parallel test VM must
    /// not leak into another session.
    #[test]
    fn kicks_stay_in_their_own_world() {
        let session = || {
            let mut doc = Document::new_place();
            doc.ensure_services();
            let rt = Runtime::new().expect("runtime");
            rt.enter(World::new(doc, RunMode::Play));
            rt.bind_globals().expect("globals");
            rt
        };
        let old = session();
        let new = session();
        // (command-bar identity: a game script can't create a Player)
        crate::runtime::security::with_main_identity(&old.lua, crate::runtime::security::COMMAND, || {
            old.lua
                .load(
                    r#"
                    local players = game:GetService("Players")
                    local p1 = Instance.new("Player")
                    p1.Parent = players
                    p1:Kick("from the old session")
                    local p2 = Instance.new("Player")
                    p2.Parent = players
                    p2:Kick("second kick")
                    "#,
                )
                .exec()
        })
        .expect("kick in old session");

        assert_eq!(take_kick(&new.lua), None, "a separate World starts with no kick");

        let first = take_kick(&old.lua).expect("first kick present in old World");
        assert!(first.0.is_some(), "kicked Player Ref preserved");
        assert_eq!(first.1, "from the old session");

        let second = take_kick(&old.lua).expect("second kick preserved in FIFO order");
        assert!(second.0.is_some(), "second Player Ref preserved");
        assert_ne!(first.0, second.0, "distinct Player Refs");
        assert_eq!(second.1, "second kick");

        assert_eq!(take_kick(&old.lua), None, "queue drained");
        assert_eq!(take_kick(&new.lua), None, "other World remains unaffected");
    }
}

#[cfg(test)]
mod removed_player_tests {
    use rbx_dom_weak::types::{Enum, Variant};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;
    use rustudio_core::log::Level;

    use crate::runtime::*;

    /// Replication's delete removes a Player that left from the server
    /// side's DataModel outright (no Destroy, no Lua). The server's chat
    /// step still drops that player's TextSources, without touching the
    /// removed Player ("attempt to use an Instance that no longer exists"
    /// every frame before).
    #[test]
    fn chat_sources_of_a_removed_player_go_without_errors() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d.find_child(root, "Players").unwrap_or_else(|| d.dom.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let player = d.dom.insert(
            players,
            InstanceBuilder::new("Player").with_name("Leaver").with_property("UserId", Variant::Int64(42)),
        );
        let tcs = d
            .find_child(root, "TextChatService")
            .unwrap_or_else(|| d.dom.insert(root, InstanceBuilder::new("TextChatService").with_name("TextChatService")));
        if let Some(i) = d.dom.get_by_ref_mut(tcs) {
            i.properties.insert("ChatVersion".into(), Variant::Enum(Enum::from_u32(1)));
            i.properties.insert("CreateDefaultTextChannels".into(), Variant::Bool(true));
        }
        // A game's own channel, a folder down, that adds players as they join
        // (`server_sources` finds it among the service's descendants).
        let folder = d.dom.insert(tcs, InstanceBuilder::new("Folder").with_name("Custom"));
        d.dom.insert(folder, InstanceBuilder::new("TextChannel").with_name("Lobby").with_property("AddPlayersOnJoin", Variant::Bool(true)));
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Server;
        rt.enter(w);
        rt.bind_globals().unwrap();
        for _ in 0..5 {
            rt.step(1.0 / 60.0);
        }
        let sources = |rt: &Runtime| {
            let w = rt.world_mut().unwrap();
            let d = w.d();
            d.dom.descendants().filter(|i| i.class == "TextSource").count()
        };
        assert_eq!(sources(&rt), 3, "RBXSystem, RBXGeneral and Lobby sources for the player");
        // (found again every frame, never made twice)
        for _ in 0..5 {
            rt.step(1.0 / 60.0);
        }
        assert_eq!(sources(&rt), 3);
        rt.world_mut().unwrap().dm().dom.destroy(player);
        for _ in 0..5 {
            rt.step(1.0 / 60.0);
        }
        assert_eq!(sources(&rt), 0);
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
    }

    #[test]
    fn core_can_write_chat_translation_enabled_while_user_scripts_cannot() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        d.dom.insert(root, InstanceBuilder::new("TextChatService").with_name("TextChatService"));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Play));
        rt.bind_globals().unwrap();

        // Normal game script (GAME identity): read-only.
        let user_ok: bool = rt
            .lua
            .load(
                r#"
                local T = game:GetService("TextChatService")
                local ok, err = pcall(function() T.ChatTranslationEnabled = false end)
                assert(not ok and tostring(err):find("lacking capability PluginOrOpenCloud", 1, true), tostring(err))
                return true
                "#,
            )
            .eval()
            .expect("user script read-only check");
        assert!(user_ok);

        // CoreScript (CORE / RobloxScriptSecurity identity): writable.
        let core_ok: bool = crate::runtime::security::with_main_identity(&rt.lua, crate::runtime::security::CORE, || {
            rt.lua
                .load(
                    r#"
                    local T = game:GetService("TextChatService")
                    T.ChatTranslationEnabled = false
                    assert(T.ChatTranslationEnabled == false, "expected false after CoreScript write")
                    T.ChatTranslationEnabled = true
                    assert(T.ChatTranslationEnabled == true, "expected true after CoreScript write")
                    return true
                    "#,
                )
                .eval()
                .expect("CoreScript write should succeed")
        });
        assert!(core_ok);
    }

    /// Regression test: fallback ExperienceChat (`players_chat_ui.luau`) fade loop
    /// must hold `BackgroundTransparency` and message `TextTransparency` completely
    /// steady once active (`want_bg == 1`, `bg_alpha == 1`), rather than oscillating
    /// on alternating frames due to `if want_bg > bg_alpha ... else bg_alpha -= fade`.
    #[test]
    fn fallback_chat_ui_transparency_does_not_flicker_while_active() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        d.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
        let tcs = d.dom.insert(
            root,
            InstanceBuilder::new("TextChatService")
                .with_name("TextChatService")
                .with_property("CreateDefaultTextChannels", Variant::Bool(true)),
        );
        d.dom.insert(tcs, InstanceBuilder::new("ChatWindowConfiguration").with_name("ChatWindowConfiguration"));
        d.dom.insert(tcs, InstanceBuilder::new("ChatInputBarConfiguration").with_name("ChatInputBarConfiguration"));
        let players = d
            .find_child(root, "Players")
            .unwrap_or_else(|| d.dom.insert(root, InstanceBuilder::new("Players").with_name("Players")));
        let lp = d.dom.insert(
            players,
            InstanceBuilder::new("Player")
                .with_name("Tester")
                .with_property("UserId", Variant::Int64(1)),
        );
        if let Some(i) = d.dom.get_by_ref_mut(players) {
            i.properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        }
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        w.input.view_size = [1024.0, 768.0];
        rt.enter(w);
        rt.bind_globals().unwrap();
        // Activate chat via SetCore("ChatActive", true) and step until fully faded in.
        rt.lua
            .load(r#"__rs_pc_set_core("ChatActive", true)"#)
            .exec()
            .unwrap();
        for _ in 0..20 {
            rt.step(1.0 / 30.0);
        }
        let read_bg_t = |rt: &Runtime| -> f64 {
            crate::runtime::security::with_main_identity(&rt.lua, crate::runtime::security::CORE, || {
                rt.lua
                    .load(
                        r#"
                        local ec = game:GetService("CoreGui"):FindFirstChild("ExperienceChat")
                        assert(ec, "ExperienceChat mounted")
                        local al = ec:FindFirstChild("appLayout")
                        assert(al, "appLayout mounted")
                        return al.BackgroundTransparency
                        "#,
                    )
                    .eval()
                    .unwrap()
            })
        };
        let first = read_bg_t(&rt);
        assert!(
            (first - 0.3).abs() < 1e-4,
            "expected steady active chat BackgroundTransparency ~0.3, got {first}"
        );
        for frame in 0..10 {
            rt.step(1.0 / 30.0);
            let cur = read_bg_t(&rt);
            assert!(
                (cur - first).abs() < 1e-5,
                "chat BackgroundTransparency flickered on frame {frame}: {first} -> {cur}"
            );
        }
    }

    /// Regression for #154: when `ensure_ui()` returns nil (e.g. before
    /// `LocalPlayer` joins or while CoreScripts own ExperienceChat), `client_setup`
    /// and `__rs_pc_layout` must look up `CoreGui` via `R.core_gui()` rather than
    /// `game:GetService("CoreGui")` (which returns nil in non-core identity and
    /// spammed `attempt to index nil with 'FindFirstChild'` every frame).
    #[test]
    fn client_chat_step_does_not_index_nil_core_gui_without_fallback_ui() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        d.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
        let tcs = d.dom.insert(
            root,
            InstanceBuilder::new("TextChatService")
                .with_name("TextChatService")
                .with_property("CreateDefaultTextChannels", Variant::Bool(true)),
        );
        d.dom.insert(tcs, InstanceBuilder::new("ChatWindowConfiguration").with_name("ChatWindowConfiguration"));
        d.dom.insert(tcs, InstanceBuilder::new("ChatInputBarConfiguration").with_name("ChatInputBarConfiguration"));
        let tc = d.dom.insert(tcs, InstanceBuilder::new("Folder").with_name("TextChannels"));
        d.dom.insert(tc, InstanceBuilder::new("TextChannel").with_name("RBXGeneral"));

        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        w.input.view_size = [1024.0, 768.0];
        rt.enter(w);
        rt.bind_globals().unwrap();

        for _ in 0..5 {
            rt.step(1.0 / 30.0);
        }
        let (sx, sy): (f64, f64) = rt
            .lua
            .load(r#"return __rs_pc_layout("ChatWindowConfiguration", "AbsoluteSize")"#)
            .eval()
            .unwrap();
        assert_eq!((sx, sy), (0.0, 0.0));
        let errs: Vec<String> = rt
            .world_mut()
            .unwrap()
            .output
            .iter()
            .filter(|(lvl, _)| matches!(lvl, crate::runtime::Level::Error))
            .map(|(_, text)| text.clone())
            .collect();
        assert!(errs.is_empty(), "unexpected client errors: {errs:#?}");
    }

    /// GetCore("ChatActive") answers whether the fallback chat window is open
    /// now, also when the chat UI closed it itself (its topbar button, a touch
    /// start) rather than SetCore (as before #147).
    #[test]
    fn get_core_chat_active_follows_the_fallback_chat_ui() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        d.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
        let tcs = d.dom.insert(
            root,
            InstanceBuilder::new("TextChatService")
                .with_name("TextChatService")
                .with_property("CreateDefaultTextChannels", Variant::Bool(true)),
        );
        d.dom.insert(tcs, InstanceBuilder::new("ChatWindowConfiguration").with_name("ChatWindowConfiguration"));
        d.dom.insert(tcs, InstanceBuilder::new("ChatInputBarConfiguration").with_name("ChatInputBarConfiguration"));
        let players = d.find_child(root, "Players").unwrap();
        let lp = d.dom.insert(
            players,
            InstanceBuilder::new("Player").with_name("Tester").with_property("UserId", Variant::Int64(1)),
        );
        if let Some(i) = d.dom.get_by_ref_mut(players) {
            i.properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        }
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        w.input.view_size = [1024.0, 768.0];
        rt.enter(w);
        rt.bind_globals().unwrap();
        // The chat UI's own close path (what its topbar button calls).
        rt.lua.load(r#"__rs_pc_set_core("ChatActive", false)"#).exec().unwrap();
        rt.step(1.0 / 30.0);
        let active: Option<bool> = rt
            .lua
            .load(r#"return game:GetService("StarterGui"):GetCore("ChatActive")"#)
            .eval()
            .unwrap();
        assert_eq!(active, Some(false));
    }
}
