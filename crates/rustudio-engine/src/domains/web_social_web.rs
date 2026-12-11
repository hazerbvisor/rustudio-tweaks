//! Async browser (`wasm32`) backend for Roblox web/social read APIs:
//! PolicyService, MarketplaceService, BadgeService, GroupService, UserService,
//! TextService, and SocialService. Talks to Roblox via the `/__rbx/` relay
//! (`rustudio_account::web::web_http::rbx_fetch`) without blocking the main thread.

use super::*;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub const LUA_METHODS: &[(&str, &str)] = &[
    ("GetPolicyInfoForPlayerAsync", "PolicyService"),
    ("GetProductInfo", "MarketplaceService"),
    ("GetProductInfoAsync", "MarketplaceService"),
    ("PlayerOwnsAsset", "MarketplaceService"),
    ("PlayerOwnsAssetAsync", "MarketplaceService"),
    ("PlayerOwnsBundle", "MarketplaceService"),
    ("PlayerOwnsBundleAsync", "MarketplaceService"),
    ("UserOwnsGamePassAsync", "MarketplaceService"),
    ("PlayerHasPass", "MarketplaceService"),
    ("GetDeveloperProductsAsync", "MarketplaceService"),
    ("GetBadgeInfoAsync", "BadgeService"),
    ("UserHasBadgeAsync", "BadgeService"),
    ("UserHasBadge", "BadgeService"),
    ("CheckUserBadgesAsync", "BadgeService"),
    ("GetUserBadgesAsync", "BadgeService"),
    ("GetGroupInfoAsync", "GroupService"),
    ("GetGroupsAsync", "GroupService"),
    ("GetAlliesAsync", "GroupService"),
    ("GetEnemiesAsync", "GroupService"),
    ("GetRolesInGroupAsync", "GroupService"),
    ("GetUserInfosByUserIdsAsync", "UserService"),
    ("FilterStringAsync", "TextService"),
    ("FilterAndTranslateStringAsync", "TextService"),
    ("CanSendGameInviteAsync", "SocialService"),
    ("CanSendCallInviteAsync", "SocialService"),
];

#[derive(Default)]
struct Jobs {
    next: u64,
    pending: HashMap<u64, Receiver<Result<String, String>>>,
}

thread_local! {
    static CACHED_CSRF: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn id_arg(a: &Table, i: usize) -> mlua::Result<u64> {
    let v = a.get::<i64>(i)?;
    u64::try_from(v).map_err(|_| rt_err("Invalid id"))
}

fn session_cookie() -> Option<String> {
    rustudio_core::assets::session_client()
        .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|cl| cl.session.downloader().cookie_value())))
}

fn status_err(code: u16) -> String {
    let reason = match code {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Error",
    };
    format!("HTTP {code} ({reason})")
}

const DEFAULT_POLICY_JSON: &str = r#"{"areAdsAllowed":true,"arePaidRandomItemsRestricted":false,"allowedExternalLinkReferences":[],"isEligibleToPurchaseSubscription":false,"isPaidItemTradingAllowed":true,"isSubjectToChinaPolicies":false,"isContentSharingAllowed":true}"#;

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(Jobs::default());
    lua.globals().set(
        "__ws_filter_text",
        lua.create_function(|lua, inst: Value| {
            let r = opt_inst(&inst).ok_or_else(|| rt_err("Instance expected"))?;
            state(lua)?.raw_get::<Value>(format!("filter:{r:?}:text"))
        })?,
    )?;
    lua.globals().set(
        "__ws_filter",
        lua.create_function(|lua, (text, user, translated): (String, i64, bool)| {
            if world(lua)?.side != Side::Server {
                return Err(rt_err("Must only be called from server scripts"));
            }
            let connected = world(lua)?.d().dom.descendants().any(|i| {
                i.class.as_str() == "Player"
                    && matches!(i.properties.get(&"UserId".into()), Some(rbx_dom_weak::types::Variant::Int64(id)) if *id == user)
            });
            if !connected {
                return Err(rt_err("The sender must be connected to the current server"));
            }
            let source = crate::runtime::ext::create_any(lua, "TextFilterResult")?;
            state(lua)?.raw_set(format!("filter:{source:?}:text"), text)?;
            if !translated {
                return inst_value(lua, source);
            }
            let r = crate::runtime::ext::create_any(lua, "TextFilterTranslatedResult")?;
            state(lua)?.raw_set(format!("filter:{r:?}:SourceText"), inst_value(lua, source)?)?;
            inst_value(lua, r)
        })?,
    )?;

    lua.globals().set(
        "__ws_begin",
        lua.create_function(|lua, (name, a): (String, Table)| -> mlua::Result<u64> {
            struct Req {
                method: &'static str,
                url: String,
                body: Option<Vec<u8>>,
                fallback_json: Option<&'static str>,
            }
            let req = match name.as_str() {
                "GetPolicyInfoForPlayerAsync" => Req {
                    method: "GET",
                    url: "https://apis.roblox.com/player-policy-service/v1/player-policy-client".into(),
                    body: None,
                    fallback_json: Some(DEFAULT_POLICY_JSON),
                },
                "GetProductInfo" | "GetProductInfoAsync" => {
                    let id = id_arg(&a, 1)?;
                    let kind: String = a.get(2)?;
                    match kind.as_str() {
                        "Asset" => Req {
                            method: "GET",
                            url: format!("https://economy.roblox.com/v2/assets/{id}/details"),
                            body: None,
                            fallback_json: None,
                        },
                        "GamePass" => Req {
                            method: "POST",
                            url: "https://apis.roblox.com/game-passes/v1/game-passes:batchGet".into(),
                            body: Some(serde_json::to_vec(&serde_json::json!({"gamePassIds":[id],"passView":"Price"})).unwrap()),
                            fallback_json: None,
                        },
                        "Bundle" => Req {
                            method: "GET",
                            url: format!("https://catalog.roblox.com/v1/bundles/{id}/details"),
                            body: None,
                            fallback_json: None,
                        },
                        "Product" => Req {
                            method: "GET",
                            url: format!("https://apis.roblox.com/developer-products/v1/developer-products/batch?productIds={id}"),
                            body: None,
                            fallback_json: None,
                        },
                        _ => return Err(rt_err("Unsupported product information type")),
                    }
                }
                "PlayerOwnsAsset" | "PlayerOwnsAssetAsync" | "PlayerOwnsBundle" | "PlayerOwnsBundleAsync" => {
                    let user = id_arg(&a, 1)?;
                    let id = id_arg(&a, 2)?;
                    let kind = if name.contains("Bundle") { "Bundle" } else { "asset" };
                    Req {
                        method: "GET",
                        url: format!("https://inventory.roblox.com/v1/users/{user}/items/{kind}/{id}/is-owned"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "UserOwnsGamePassAsync" => {
                    let user = id_arg(&a, 1)?;
                    let pass = id_arg(&a, 2)?;
                    Req {
                        method: "POST",
                        url: "https://apis.roblox.com/game-passes/v1/game-passes:batchGetOwnership".into(),
                        body: Some(
                            serde_json::to_vec(&serde_json::json!({"ownershipIdentifiers":[{"userId":user,"gamePassId":pass}]})).unwrap(),
                        ),
                        fallback_json: None,
                    }
                }
                "GetDeveloperProductsAsync" => {
                    let universe = id_arg(&a, 1)?;
                    let cursor: String = a.get(2).unwrap_or_default();
                    let url = if cursor.is_empty() {
                        format!("https://apis.roblox.com/developer-products/v2/universes/{universe}/developerproducts?limit=50")
                    } else {
                        format!("https://apis.roblox.com/developer-products/v2/universes/{universe}/developerproducts?limit=50&cursor={cursor}")
                    };
                    Req { method: "GET", url, body: None, fallback_json: None }
                }
                "GetBadgeInfoAsync" => {
                    let id = id_arg(&a, 1)?;
                    Req {
                        method: "GET",
                        url: format!("https://badges.roblox.com/v1/badges/{id}"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "UserHasBadgeAsync" => {
                    let user = id_arg(&a, 1)?;
                    let badge = id_arg(&a, 2)?;
                    Req {
                        method: "GET",
                        url: format!("https://badges.roblox.com/v1/users/{user}/badges/{badge}/awarded-date"),
                        body: None,
                        fallback_json: Some("{}"),
                    }
                }
                "CheckUserBadgesAsync" | "GetUserBadgesAsync" => {
                    let user = id_arg(&a, 1)?;
                    let badges: Vec<i64> = a.get::<Table>(2)?.sequence_values::<i64>().collect::<mlua::Result<_>>()?;
                    let list = badges.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                    Req {
                        method: "GET",
                        url: format!("https://badges.roblox.com/v1/users/{user}/badges/awarded-dates?badgeIds={list}"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "GetGroupInfoAsync" => {
                    let id = id_arg(&a, 1)?;
                    Req {
                        method: "GET",
                        url: format!("https://groups.roblox.com/v0/groups/{id}"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "GetGroupsAsync" => {
                    let user = id_arg(&a, 1)?;
                    Req {
                        method: "GET",
                        url: format!("https://groups.roblox.com/v0/users/{user}/groups"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "GetAlliesAsync" | "GetEnemiesAsync" => {
                    let group = id_arg(&a, 1)?;
                    let page = id_arg(&a, 2)?;
                    let kind = if name == "GetAlliesAsync" { "Ally" } else { "Enemy" };
                    Req {
                        method: "GET",
                        url: format!("https://groups.roblox.com/v0/groups/{group}/relationships?relationshipType={kind}&page={page}"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "GetRolesInGroupAsync" => {
                    let user = id_arg(&a, 1)?;
                    let group = id_arg(&a, 2)?;
                    Req {
                        method: "GET",
                        url: format!("https://groups.roblox.com/v2/groups/{group}/users?userIds={user}"),
                        body: None,
                        fallback_json: None,
                    }
                }
                "GetUserInfosByUserIdsAsync" => {
                    let ids: Vec<u64> = a.get::<Table>(1)?.sequence_values::<u64>().collect::<mlua::Result<_>>()?;
                    Req {
                        method: "POST",
                        url: "https://users.roblox.com/v1/users".into(),
                        body: Some(serde_json::to_vec(&serde_json::json!({"userIds":ids,"excludeBannedUsers":true})).unwrap()),
                        fallback_json: None,
                    }
                }
                _ => return Err(rt_err(format!("{name} is not supported on web"))),
            };

            let (tx, rx) = mpsc::channel();
            let mut jobs = lua.app_data_mut::<Jobs>().unwrap();
            jobs.next += 1;
            let token = jobs.next;
            jobs.pending.insert(token, rx);
            drop(jobs);

            wasm_bindgen_futures::spawn_local(async move {
                let cookie = session_cookie();
                let ct = req.body.as_ref().map(|_| "application/json");
                let cached_csrf = if req.method == "POST" {
                    CACHED_CSRF.with(|c| c.borrow().clone())
                } else {
                    None
                };
                let res = rustudio_account::web::web_http::rbx_fetch(
                    req.method,
                    &req.url,
                    cookie.as_deref(),
                    cached_csrf.as_deref(),
                    ct,
                    req.body.as_deref(),
                )
                .await;
                let resp = match res {
                    Ok(mut r) => {
                        if r.status == 403 && req.method == "POST" {
                            if let Some(csrf) = r.csrf.clone() {
                                CACHED_CSRF.with(|c| *c.borrow_mut() = Some(csrf.clone()));
                                if let Ok(r2) = rustudio_account::web::web_http::rbx_fetch(
                                    req.method,
                                    &req.url,
                                    cookie.as_deref(),
                                    Some(&csrf),
                                    ct,
                                    req.body.as_deref(),
                                )
                                .await
                                {
                                    r = r2;
                                }
                            }
                        } else if let Some(csrf) = r.csrf.clone() {
                            CACHED_CSRF.with(|c| *c.borrow_mut() = Some(csrf));
                        }
                        if (200..300).contains(&r.status) {
                            let text = r.text();
                            if text.trim().is_empty() {
                                Ok("{}".to_string())
                            } else {
                                Ok(text)
                            }
                        } else if let Some(fb) = req.fallback_json {
                            if r.status == 401 || r.status == 403 || r.status == 404 {
                                Ok(fb.to_string())
                            } else {
                                Err(status_err(r.status))
                            }
                        } else {
                            Err(status_err(r.status))
                        }
                    }
                    Err(e) => {
                        if let Some(fb) = req.fallback_json {
                            Ok(fb.to_string())
                        } else {
                            Err(e.to_string())
                        }
                    }
                };
                let _ = tx.send(resp);
            });
            Ok(token)
        })?,
    )?;

    lua.globals().set(
        "__ws_poll",
        lua.create_function(|lua, token: u64| -> mlua::Result<(bool, Value, Value)> {
            let mut jobs = lua.app_data_mut::<Jobs>().unwrap();
            let Some(rx) = jobs.pending.get(&token) else {
                return Ok((true, Value::Nil, Value::String(lua.create_string("request missing")?)));
            };
            match rx.try_recv() {
                Ok(Ok(body)) => {
                    jobs.pending.remove(&token);
                    Ok((true, Value::String(lua.create_string(&body)?), Value::Nil))
                }
                Ok(Err(err)) => {
                    jobs.pending.remove(&token);
                    Ok((true, Value::Nil, Value::String(lua.create_string(&err)?)))
                }
                Err(TryRecvError::Empty) => Ok((false, Value::Nil, Value::Nil)),
                Err(TryRecvError::Disconnected) => {
                    jobs.pending.remove(&token);
                    Ok((true, Value::Nil, Value::String(lua.create_string("request cancelled")?)))
                }
            }
        })?,
    )?;

    lua.load(
        r#"
local M = __rs_lua_methods
for _, method in {'CanSendGameInviteAsync', 'CanSendCallInviteAsync'} do
    M[method] = function(self, player)
        if typeof(player) ~= 'Instance' then error('Argument 1 missing or nil', 2) end
        local client = game:GetService('RunService'):IsClient()
        if method == 'CanSendGameInviteAsync' and not client then
            error('SocialService:CanSendGameInviteAsync Must be called from a local script.', 0)
        end
        if client and player ~= game:GetService('Players').LocalPlayer then
            error('SocialService:' .. method .. ' Must prompt the LocalPlayer when called from a local script.', 0)
        end
        task.wait()
        return true
    end
end
local function __ws_cast_user_int64(u)
    if u == nil then error('Argument 1 missing or nil', 0) end
    local tu = typeof(u)
    if tu == 'boolean' then return u and 1 or 0 end
    if tu == 'number' then
        if u ~= u or u == math.huge or u == -math.huge or u >= 9223372036854775808 or u < -9223372036854775808 then
            return -9223372036854775808
        end
        return if u >= 0 then math.floor(u + 0.5) else math.ceil(u - 0.5)
    end
    if tu == 'string' then
        local tr = string.match(u, '^%s*(.-)%s*$')
        local neg, dig = string.match(tr, '^(%-?)(%d+)$')
        if not dig then error('Unable to cast string to int64', 0) end
        local st = string.gsub(dig, '^0+', '')
        local lim = if neg == '-' then '9223372036854775808' else '9223372036854775807'
        if #st > #lim or (#st == #lim and st > lim) then error('Unable to cast string to int64', 0) end
        return tonumber(neg .. (if st == '' then '0' else st))
    end
    if tu == 'table' then
        for k in pairs(u) do
            if type(k) ~= 'number' or k < 1 or k ~= math.floor(k) then error('Unable to cast Dictionary to int64', 0) end
        end
        error('Unable to cast Array to int64', 0)
    end
    if tu == 'function' then error('Unable to cast Function to int64', 0) end
    if tu == 'EnumItem' then error('Unable to cast ' .. tostring(u.EnumType) .. ' to int64', 0) end
    error('Unable to cast ' .. tu .. ' to int64', 0)
end
M.GetNonChatStringForBroadcastAsync = function(self) return __ws_filter_text(self) end
M.GetNonChatStringForUserAsync = function(self, user)
    local uid = __ws_cast_user_int64(user)
    if not game:GetService('Players'):GetPlayerByUserId(uid) then
        error('The target user must be connected to the current server', 0)
    end
    return __ws_filter_text(self)
end
M.GetChatForUserAsync = function(self, user)
    local uid = __ws_cast_user_int64(user)
    if not game:GetService('Players'):GetPlayerByUserId(uid) then
        error('The target user must be connected to the current server', 0)
    end
    return __ws_filter_text(self)
end
local function filter(text, user, translated)
    local ok, r = pcall(__ws_filter, text, user, translated)
    if ok then return r end
    error((string.match(string.gsub(tostring(r), '^runtime error: ', ''), '^[^\n]*')), 0)
end
M.FilterStringAsync = function(self, text, user) return filter(text, user, false) end
M.FilterAndTranslateStringAsync = function(self, text, user, locales) return filter(text, user, true) end

local function fetch(name, ...)
    local args = {...}
    local token = __ws_begin(name, args)
    while true do
        local done, body, err = __ws_poll(token)
        if done then
            if err then
                if name == 'UserOwnsGamePassAsync' then
                    err = 'MarketplaceService::userOwnsGamePassAsync - GetGamePassOwnership failed: HTTP request failed with status code: ' .. (string.match(err, '^HTTP (%d+)') or err)
                elseif name == 'GetBadgeInfoAsync' and string.match(err, '^HTTP 404') then
                    err = 'badgeId is invalid or does not exist.'
                elseif name == 'UserHasBadgeAsync' then
                    err = string.match(err, '^HTTP 429') and 'UserHasBadgeAsync: Too many requests' or 'UserHasBadgeAsync: Internal error.'
                elseif name == 'GetUserBadgesAsync' and string.match(err, '^HTTP 404') then
                    err = 'GetUserBadgesAsync: User is invalid or does not exist.'
                elseif name == 'GetProductInfo' or name == 'GetProductInfoAsync' then
                    err = 'MarketplaceService:getProductInfo() failed because ' .. err
                elseif name == 'GetGroupInfoAsync' or name == 'GetGroupsAsync' or name == 'GetRolesInGroupAsync' then
                    err = 'GroupService:' .. name .. '() failed because ' .. err
                elseif name == 'GetUserInfosByUserIdsAsync' then
                    err = 'UserService: Request Failed because ' .. err
                end
                error(err, 0)
            end
            return game:GetService('HttpService'):JSONDecode(body)
        end
        task.wait()
    end
end

local function canonical(value)
    if type(value) ~= 'table' then return value end
    local out = {}
    for k, v in value do
        local key = type(k) == 'string' and (string.upper(string.sub(k, 1, 1)) .. string.sub(k, 2)) or k
        out[key] = canonical(v)
    end
    return out
end

local function clone_policy(value)
    if type(value) ~= 'table' then return value end
    local out = {}
    for k, v in value do out[k] = clone_policy(v) end
    return out
end

local policies = setmetatable({}, { __mode = 'k' })
M.GetPolicyInfoForPlayerAsync = function(self, player)
    if typeof(player) ~= 'Instance' or not player:IsA('Player') then
        error('Argument 1 missing or nil', 2)
    end
    if policies[player] then return clone_policy(policies[player]) end
    local v = fetch('GetPolicyInfoForPlayerAsync')
    local result = {}
    if type(v) == 'table' then
        for key, value in v do
            result[string.upper(string.sub(key, 1, 1)) .. string.sub(key, 2)] = value
        end
    end
    policies[player] = result
    return clone_policy(result)
end

local function product(self, id, kind)
    id = tonumber(id)
    if id == nil then error('Argument 1 missing or nil', 2) end
    id = math.floor(id)
    if id <= 0 then error('MarketplaceService:GetProductInfo() ' .. tostring(id) .. ' is not a valid assetId', 0) end
    local name = (kind and kind.Name) or 'Asset'
    if name == 'Subscription' then
        error('MarketplaceService:GetProductInfo() does not support InfoType INFO_SUBSCRIPTION', 0)
    end
    local v = fetch('GetProductInfo', id, name)
    if name == 'Product' then
        for _, entry in v.developerProducts or {} do
            if entry.ProductId == id or entry.productId == id then return canonical(entry) end
        end
        error('MarketplaceService::getProductInfo - GetDeveloperProductInfo failed: Item not found in batch response.', 0)
    elseif name == 'GamePass' then
        local pass
        for _, entry in v.gamePasses or {} do
            if entry.id == id then pass = entry; break end
        end
        if not pass then
            error('MarketplaceService::getProductInfo - GetGamePassInfo failed: Item not found in batch response.', 0)
        end
        local c = pass.creator or {}
        return {
            AssetId = 0,
            AssetTypeId = 0,
            TargetId = pass.id,
            ProductId = pass.productId,
            ProductType = 'Game Pass',
            Name = pass.displayName or pass.name,
            Description = pass.displayDescription or '',
            IconImageAssetId = pass.displayIconImageAssetId or 0,
            Created = pass.created,
            Updated = pass.updated,
            PriceInRobux = pass.price,
            UserBasePriceInRobux = pass.userBasePriceInRobux or 0,
            PriceDiscountDetails = canonical(pass.priceDiscountDetails or {}),
            Creator = { Id = c.deprecatedId, CreatorTargetId = c.creatorId, CreatorType = c.creatorType, Name = c.name },
            IsNew = false,
            IsForSale = pass.isForSale == true,
            IsPublicDomain = false,
            IsLimited = false,
            IsLimitedUnique = false,
            Sales = 0,
            MinimumMembershipLevel = 0,
        }
    elseif name == 'Bundle' then
        local items = {}
        local types = {}
        for _, item in Enum.AssetType:GetEnumItems() do types[item.Value] = item.Name end
        for _, x in v.items or {} do
            table.insert(items, { Id = x.id, Name = x.name, Type = x.type, AssetType = types[x.assetType] })
        end
        return {
            Id = v.id,
            Name = v.name,
            Description = v.description,
            BundleType = v.bundleType,
            Items = items,
            UserBasePriceInRobux = v.userBasePriceInRobux or 0,
            PriceDiscountDetails = canonical(v.priceDiscountDetails or {}),
        }
    end
    return canonical(v)
end
M.GetProductInfo = product
M.GetProductInfoAsync = product

for _, name in {'PlayerOwnsAsset', 'PlayerOwnsAssetAsync', 'PlayerOwnsBundle', 'PlayerOwnsBundleAsync'} do
    M[name] = function(self, player, id)
        if typeof(player) ~= 'Instance' or not player:IsA('Player') then
            error('Argument 1 missing or nil', 2)
        end
        local numeric_user, numeric_id = tonumber(player.UserId), tonumber(id)
        if not numeric_user or not numeric_id or numeric_user <= 0 or numeric_id <= 0 then return false end
        return fetch(name, numeric_user, numeric_id) == true
    end
end

local pass_cache = {}
M.UserOwnsGamePassAsync = function(self, user, id)
    local numeric_user, numeric_id = tonumber(user), tonumber(id)
    if not numeric_user or not numeric_id or numeric_user <= 0 or numeric_id <= 0 then return false end
    local cache_key = tostring(numeric_user) .. ':' .. tostring(numeric_id)
    local cached = pass_cache[cache_key]
    if cached ~= nil then return cached end
    local v = fetch('UserOwnsGamePassAsync', numeric_user, numeric_id)
    local owned = false
    if type(v) == 'table' then
        if v.ownerships then
            for _, entry in v.ownerships do
                if entry.userId == numeric_user and entry.gamePassId == numeric_id then
                    owned = entry.owned == true
                    break
                end
            end
        else
            for _, entry in v.ownershipIdentifiers or {} do
                if entry.userId == numeric_user and entry.gamePassId == numeric_id then
                    owned = true
                    break
                end
            end
        end
    end
    pass_cache[cache_key] = owned
    return owned
end
M.PlayerHasPass = function(self, player, id)
    return M.UserOwnsGamePassAsync(game:GetService('MarketplaceService'), player.UserId, id)
end

local function make_pager(next_page, class)
    return __rs_pages_new(class or 'StandardPages', next_page)
end
M.GetDeveloperProductsAsync = function(self)
    local cursor = ''
    local seen = {}
    return make_pager(function()
        local v = fetch('GetDeveloperProductsAsync', game.GameId, cursor)
        local next_cursor = v.nextPageCursor or ''
        if next_cursor ~= '' and seen[next_cursor] then error('Repeated developer product page cursor', 0) end
        seen[next_cursor] = true
        cursor = next_cursor
        return v.developerProducts or {}, cursor == ''
    end)
end
for _, name in {'GetAlliesAsync', 'GetEnemiesAsync'} do
    M[name] = function(self, id)
        local index = 1
        return make_pager(function()
            local v = fetch(name, id, index)
            index += 1
            return v.Groups or {}, v.FinalPage == true
        end)
    end
end

M.GetBadgeInfoAsync = function(self, id)
    id = tonumber(id)
    if id == nil then error('Argument 1 missing or nil', 2) end
    id = math.floor(id)
    if id <= 0 then error('Invalid badgeId', 0) end
    local v = fetch('GetBadgeInfoAsync', id)
    return {
        Name = v.name,
        Description = v.description,
        IconImageId = v.iconImageId,
        IsEnabled = v.enabled,
        AwardCount = v.statistics and v.statistics.awardedCount,
        PastDayAwardCount = v.statistics and v.statistics.pastDayAwardedCount,
        Rarity = v.statistics and v.statistics.winRatePercentage,
    }
end
M.UserHasBadgeAsync = function(self, user, id)
    local numeric_user, numeric_id = tonumber(user), tonumber(id)
    if not numeric_user or not numeric_id or numeric_user <= 0 or numeric_id <= 0 then return false end
    local v = fetch('UserHasBadgeAsync', numeric_user, numeric_id)
    return type(v) == 'table' and v.awardedDate ~= nil
end
M.UserHasBadge = M.UserHasBadgeAsync
M.GetUserBadgesAsync = function(self, user, ids)
    if tonumber(user) and tonumber(user) <= 0 then error('GetUserBadgesAsync: User is invalid or does not exist.', 0) end
    if #ids == 0 then return {} end
    if #ids > 100 then error('GetUserBadgesAsync: Cannot query more than 100 badges.', 0) end
    local out = {}
    for _, v in (fetch('GetUserBadgesAsync', user, ids).data or {}) do
        if type(v.badgeId) == 'number' and type(v.awardedDate) == 'string' then
            local date = DateTime.fromIsoDate(v.awardedDate)
            if date then table.insert(out, { BadgeId = v.badgeId, AwardedDate = date }) end
        end
    end
    return out
end
M.CheckUserBadgesAsync = function(self, user, ids)
    if #ids > 10 then error('CheckUserBadgesAsync: Cannot query more than 10 badges.', 0) end
    if #ids == 0 then return {} end
    local out = {}
    for _, v in (fetch('CheckUserBadgesAsync', user, ids).data or {}) do
        table.insert(out, v.badgeId)
    end
    return out
end

M.GetGroupInfoAsync = function(self, id)
    id = tonumber(id)
    if id == nil then error('Argument 1 missing or nil', 2) end
    id = math.floor(id)
    if id <= 0 then error('GroupService:GetGroupInfoAsync() argument is not a valid groupId', 0) end
    return fetch('GetGroupInfoAsync', id)
end
M.GetGroupsAsync = function(self, id) return fetch('GetGroupsAsync', id) end
M.GetRolesInGroupAsync = function(self, user, group)
    user = tonumber(user); group = tonumber(group)
    if not user or not group or user <= 0 or group <= 0 then
        error('GroupService:GetRolesInGroupAsync() requires positive userId and groupId', 0)
    end
    local response = fetch('GetRolesInGroupAsync', user, group)
    local roles = {}
    if response.data and response.data[1] then
        for _, r in response.data[1].roles or {} do
            table.insert(roles, { Id = r.id, Name = r.name, Rank = r.rank })
        end
    end
    return { Roles = roles, IsMember = #roles > 0 }
end
M.GetUserInfosByUserIdsAsync = function(self, ids)
    for _, id in ids do
        if type(id) ~= 'number' then error('UserService: invalid userId(s) given. Please make sure they are of number type', 0) end
    end
    local out = {}
    for _, v in (fetch('GetUserInfosByUserIdsAsync', ids).data or {}) do
        table.insert(out, { Id = v.id, Username = v.name, DisplayName = v.displayName, HasVerifiedBadge = v.hasVerifiedBadge == true })
    end
    return out
end
"#,
    )
    .set_name("web_social_web")
    .exec()
}
