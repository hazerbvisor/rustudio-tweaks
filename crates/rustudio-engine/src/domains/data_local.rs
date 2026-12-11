//! Legacy in-memory DataStores, isolated for explicit local testing.
pub const SOURCE: &str = r###"local local_mode, create, set_props = ...
local M = __rs_lua_methods
---------------------------------------------------------- DataStoreService
-- Explicit local test mode only; never used as a successful live backend.
local stores = {}
local warned_store = false
local function copy(v, depth)
    if type(v) ~= "table" or (depth or 0) > 32 then return v end
    local t = {}
    for k, x in pairs(v) do t[k] = copy(x, (depth or 0) + 1) end
    return t
end
local DataStore = {}
DataStore.__index = DataStore
-- Standard stores keep Studio's per-key record (value, version, times, user
-- ids, metadata) and answer with a DataStoreKeyInfo, as the cloud backend
-- (data_store.rs) does: ProfileStore's session start needs `key_info` from
-- UpdateAsync, and without it a game never spawned the player
-- (2026-11-21). Ordered stores return values only, as in Studio.
local entries = setmetatable({}, { __mode = "k" }) -- store -> key -> record
local infos = setmetatable({}, { __mode = "k" }) -- DataStoreKeyInfo -> {metadata, ids}
local version_n = 0
local function now_ms() if DateTime then return DateTime.now().UnixTimestampMillis end return math.floor(os.time() * 1000) end
local function ordered(self) return string.sub(self.name, 1, 8) == "ordered:" end
local function record(self, key)
    entries[self] = entries[self] or {}
    return entries[self][tostring(key)]
end
local function key_info(rec)
    if not rec or not create then return nil end
    local o = create("DataStoreKeyInfo")
    if set_props then set_props(o, { Version = rec.version, CreatedTime = rec.created, UpdatedTime = rec.updated }) end
    infos[o] = { metadata = copy(rec.metadata or {}), ids = copy(rec.ids or {}) }
    return o
end
local function write(self, key, value, ids, metadata)
    key = tostring(key)
    entries[self] = entries[self] or {}
    local rec = entries[self][key]
    local t = now_ms()
    version_n += 1
    local version = string.format("%016X.%010d.%016X.01", t, version_n, t)
    if rec then
        rec.version, rec.updated = version, t
    else
        rec = { version = version, created = t, updated = t }
        entries[self][key] = rec
    end
    rec.ids = copy(ids or {})
    rec.metadata = copy(metadata or {})
    self.data[key] = copy(value)
    return rec
end
local function options_metadata(options)
    if typeof(options) == "Instance" then
        local ok, m = pcall(function() return options:GetMetadata() end)
        if ok then return m end
    end
    return nil
end
local priorMetadata, priorUserIds = M.GetMetadata, M.GetUserIds
M.GetMetadata = function(self, ...)
    if infos[self] then return copy(infos[self].metadata) end
    if priorMetadata then return priorMetadata(self, ...) end
    error("DataStoreKeyInfo has no metadata", 0)
end
M.GetUserIds = function(self, ...)
    if infos[self] then return copy(infos[self].ids) end
    if priorUserIds then return priorUserIds(self, ...) end
    error("DataStoreKeyInfo has no user ids", 0)
end
function DataStore:GetAsync(key)
    local value = copy(self.data[tostring(key)])
    if ordered(self) or value == nil then return value end
    return value, key_info(record(self, key))
end
local function notify(self,key,value)
    local event=self.events and self.events[tostring(key)];if event then event:Fire(copy(value))end
end
function DataStore:SetAsync(key, value, ids, options)
    if ordered(self) then self.data[tostring(key)] = copy(value);notify(self,key,value);return end
    local rec = write(self, key, value, ids, options_metadata(options))
    notify(self,key,value)
    return rec.version
end
function DataStore:OnUpdate(key,callback)
    self.events=self.events or{};key=tostring(key)
    if not self.events[key]then self.events[key]=Instance.new('BindableEvent')end
    local connection=self.events[key].Event:Connect(function(v)callback(copy(v))end)
    if self.data[key]~=nil then local value=copy(self.data[key]);task.defer(function()if connection.Connected then callback(value)end end)end
    return connection
end
function DataStore:BatchGetAsync(keys)
    if string.sub(self.name,1,8)~='ordered:'then error('{"errorType":"BatchGetUnsupportedOperation","errorMessage":"BatchGetAsync is not supported.","callbackMessage":"BatchGetAsync is not supported."}',0)end
    if #keys==0 then error('OrderedDataStore BatchGetAsync keys array cannot be empty.',0)end
    if #keys>100 then error('OrderedDataStore BatchGetAsync exceeded the 100 key limit.',0)end
    local out={};for _,key in ipairs(keys)do if type(key)~='string'then error('513: Attribute keys format is invalid',0)end;if self.data[key]~=nil then out[key]={value=copy(self.data[key])}end end;return out
end
function DataStore:UpdateAsync(key, fn)
    local current = copy(self.data[tostring(key)])
    if ordered(self) then
        local new = fn(current)
        if new ~= nil then self.data[tostring(key)] = copy(new);notify(self,key,new) end
        return new
    end
    local rec = record(self, key)
    local new, ids, metadata = fn(current, current ~= nil and key_info(rec) or nil)
    -- nil cancels the update: nothing is written, nothing comes back.
    if new == nil then return nil end
    rec = write(self, key, new, ids, metadata)
    notify(self,key,new)
    return copy(new), key_info(rec)
end
function DataStore:IncrementAsync(key, delta)
    local v = (tonumber(self.data[tostring(key)]) or 0) + (tonumber(delta) or 1)
    self.data[tostring(key)] = v;notify(self,key,v)
    return v
end
function DataStore:RemoveAsync(key)
    local old = self.data[tostring(key)]
    local rec = not ordered(self) and record(self, key) or nil
    self.data[tostring(key)] = nil;notify(self,key,nil)
    if rec then entries[self][tostring(key)] = nil end
    if ordered(self) or old == nil then return old end
    return old, key_info(rec)
end
function DataStore:GetSortedAsync(ascending, page_size)
    local rows = {}
    for k, v in pairs(self.data) do table.insert(rows, { key = k, value = v }) end
    table.sort(rows, function(a, b)
        local x, y = tonumber(a.value) or 0, tonumber(b.value) or 0
        if ascending then return x < y end
        return x > y
    end)
    -- A real DataStorePages through the shared Pages (src/domains/pages.rs).
    local size, pages = tonumber(page_size) or 50, {}
    for i = 1, #rows, size do
        local page = {}
        for j = i, math.min(i + size - 1, #rows) do table.insert(page, rows[j]) end
        table.insert(pages, page)
    end
    return __rs_pages_list("DataStorePages", pages)
end
for _, mname in { "GetAsync", "SetAsync", "OnUpdate", "BatchGetAsync", "UpdateAsync", "IncrementAsync", "RemoveAsync", "GetSortedAsync" } do
    local prior = M[mname]
    local impl = DataStore[mname]
    M[mname] = function(self, ...)
        local st = stores[self]
        if st then return impl(st, ...) end
        if prior then return prior(self, ...) end
        error("Unsupported " .. mname .. " receiver", 0)
    end
end
local function coerce_store_str(v)
    local t = typeof(v)
    if t == "string" then return v end
    if t == "number" or t == "boolean" then return tostring(v) end
    if t == "table" then return "{}" end
    if t == "Instance" then return "Instance" end
    if t == "EnumItem" then return v.Name end
    return tostring(v)
end
local function get_store(self, name, scope, ordered, options, is_global)
    if not is_global then
        if name == nil then error("Argument 1 missing or nil", 0) end
        name = coerce_store_str(name)
        if #name == 0 then error("DataStore name can't be empty string", 0) end
        if #name > 50 then error("DataStore name is too long", 0) end
        if scope == nil then
            scope = "global"
        else
            scope = coerce_store_str(scope)
            if #scope == 0 then error("DataStore scope can't be empty string", 0) end
            if #scope > 50 then error("DataStore scope is too long", 0) end
        end
        if options ~= nil then
            if typeof(options) ~= "Instance" then error("Unable to cast value to Object", 0) end
            if not options:IsA("DataStoreOptions") then error("510: Options instance not of type DataStoreOptions", 0) end
        end
    else
        name = ""
        scope = "global"
    end
    local ok_rs, rs = pcall(function() return game:GetService("RunService") end)
    if ok_rs and rs and not rs:IsServer() then
        error("DataStore can't be accessed from client", 0)
    end
    if not warned_store then
        warned_store = true
        warn("DataStores in rustudio keep data in memory for this play session only")
    end
    local all = (options and options.AllScopes) == true
    local key = (ordered and "ordered:" or "standard:") .. (is_global and "__global" or name) .. "\0" .. scope .. "\0" .. tostring(all)
    if stores[key] then return stores[key] end
    if create then
        local obj = create(ordered and "OrderedDataStore" or "DataStore")
        obj.Name = name
        if typeof(self) == "Instance" then
            pcall(function() obj.Parent = self end)
        end
        stores[key] = obj
        stores[obj] = setmetatable({ name = (ordered and "ordered:" or "") .. name, scope = scope, ordered = ordered, data = {} }, DataStore)
        return obj
    end
    local tbl = setmetatable({ name = name, data = {} }, DataStore)
    stores[key] = tbl
    return tbl
end
-- Like Studio: an unpublished place (PlaceId 0) can't use DataStores.
-- The message has no position, as an engine error (Studio: "DataStore
-- unavailable: You must publish …" from a pcall).
local function published()
    if local_mode then return end
    if (tonumber(game.PlaceId) or 0) == 0 then
        error("You must publish this place to the web to access DataStore.", 0)
    end
    error("rustudio: session DataStore backend is not implemented", 0)
end
function M.GetDataStore(self, name, scope, options) published() return get_store(self, name, scope, false, options, false) end
function M.GetGlobalDataStore(self) published() return get_store(self, nil, nil, false, nil, true) end
function M.GetOrderedDataStore(self, name, scope) published() return get_store(self, name, scope, true, nil, false) end
"###;
