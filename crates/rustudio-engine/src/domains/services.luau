-- Engine API domain "services": the parts written in Luau (see services.rs).
-- Behaviour measured against Studio 0.744 (offline Studio) in Run/Play; notes in
-- checks/parity/services.md. Called from Rust (services.rs `call`) through
-- the table this chunk returns, and from `__rs_lua_methods` for the methods
-- that yield or throw non-string errors.
local rs = ...
local M = {}
local LM = __rs_lua_methods

local function fail(msg) error(msg, 0) end
local function svc(name) return game:GetService(name) end

------------------------------------------------------------ LogService / Logger
-- Roblox LogService template rendering: `{{` -> `{`, `}}` -> `}`, `{key}` -> context[key].
-- Unclosed `{` or nested `{a{b}}` stays literal.
local function render(template, context)
	local has_ctx = type(context) == "table"
	local out = {}
	local i = 1
	local len = #template
	while i <= len do
		local c = string.sub(template, i, i)
		if c == "{" then
			if string.sub(template, i + 1, i + 1) == "{" then
				table.insert(out, "{")
				i += 2
			else
				local j = i + 1
				local nested = false
				while j <= len do
					local cj = string.sub(template, j, j)
					if cj == "{" then
						nested = true
					elseif cj == "}" then
						break
					end
					j += 1
				end
				if j <= len and not nested then
					local key = string.sub(template, i + 1, j - 1)
					local v = if has_ctx then context[key] else nil
					if v ~= nil then
						table.insert(out, tostring(v))
					else
						table.insert(out, string.sub(template, i, j))
					end
					i = j + 1
				elseif j <= len and nested then
					-- e.g. "{a{b}}": consume matching closing brace(s) literally
					local close = j
					if string.sub(template, close + 1, close + 1) == "}" then
						close += 1
					end
					table.insert(out, string.sub(template, i, close))
					i = close + 1
				else
					table.insert(out, string.sub(template, i, len))
					break
				end
			end
		elseif c == "}" then
			if string.sub(template, i + 1, i + 1) == "}" then
				table.insert(out, "}")
				i += 2
			else
				table.insert(out, "}")
				i += 1
			end
		else
			local next_b = string.find(template, "[{}]", i)
			if next_b then
				table.insert(out, string.sub(template, i, next_b - 1))
				i = next_b
			else
				table.insert(out, string.sub(template, i, len))
				break
			end
		end
	end
	return table.concat(out)
end

local function sanitize_ctx(context)
	if type(context) ~= "table" then return {} end
	local out = {}
	for k, v in context do
		local sk = tostring(k)
		local ty = typeof(v)
		if ty == "Instance" then
			if v.Parent then
				out[sk] = v:GetFullName()
			else
				out[sk] = v.Name
			end
		elseif ty == "table" then
			local mt = getmetatable(v)
			if mt and type(mt.__tostring) == "function" then
				out[sk] = {}
			else
				out[sk] = tostring(v)
			end
		elseif ty == "function" or ty == "thread" or ty == "userdata" then
			out[sk] = tostring(v)
		else
			out[sk] = v
		end
	end
	return out
end
local MESSAGE_TYPES = {
	[0] = "MessageOutput", [1] = "MessageInfo", [2] = "MessageWarning", [3] = "MessageError",
}
local function message_type(v)
	if typeof(v) == "EnumItem" then
		if not string.find(tostring(v), "^Enum%.MessageType%.") then fail("Unable to cast EnumItem to MessageType") end
		return v
	end
	if type(v) == "number" then
		local n = MESSAGE_TYPES[v]
		if not n then fail("Unable to cast double to MessageType") end
		return Enum.MessageType[n]
	end
	if type(v) == "string" then
		local ok, item = pcall(function() return Enum.MessageType[v] end)
		if not ok then fail("Unable to cast string to MessageType") end
		return item
	end
	fail("Argument 1 missing or nil")
end

local function message_arg(v, i)
	if v == nil then fail(string.format("Argument %d missing or nil", i)) end
	return tostring(v)
end

-- The calling script's frames as Studio prints them after an error.
local function stack_text(level)
	local lines = { "Stack Begin" }
	local l = level
	while true do
		local src, line, fname = debug.info(l, "sln")
		if src == nil then break end
		if src ~= "[C]" and not string.find(src, "rustudio.", 1, true) then
			src = string.gsub(src, "^[=@]", "")
			if fname and fname ~= "" then
				table.insert(lines, string.format("Script '%s', Line %d - function %s", src, line, fname))
			else
				table.insert(lines, string.format("Script '%s', Line %d", src, line))
			end
		end
		l += 1
	end
	table.insert(lines, "Stack End")
	return table.concat(lines, "\n")
end

local LEVEL = { MessageOutput = "print", MessageInfo = "info", MessageWarning = "warn", MessageError = "error" }

-- Logger objects (LogService:GetLogger): one per full path.
local loggers = {}
local logger_path = setmetatable({}, { __mode = "k" })

local function emit(logger, mtype, message, context)
	local text = render(message, context)
	local ctx = sanitize_ctx(context)
	-- A logger's MessageOut fires at once, on it and on every logger above it.
	if logger then
		local path = logger_path[logger]
		while path do
			local l = loggers[path]
			if l then rs.fire_sync(l, "MessageOut", text, mtype, ctx) end
			path = string.match(path, "^(.*)%.[^.]*$")
		end
	end
	rs.output(LEVEL[mtype.Name], text, ctx)
	return text, ctx
end

local function get_logger(parent_path, name)
	if type(name) ~= "string" then fail("missing argument #2 to 'GetLogger' (string expected)") end
	if name == "" then fail("Logger name cannot be empty") end
	if string.find(name, ".", 1, true) then fail("Logger name cannot contain '.'") end
	local path = if parent_path then parent_path .. "." .. name else name
	local l = loggers[path]
	if not l then
		l = rs.create_logger(name, path)
		loggers[path] = l
		logger_path[l] = path
	end
	return l
end

local function log_call(self, kind, a, b, c)
	local logger = if self.ClassName == "Logger" then self else nil
	if kind == "Log" then
		local mtype = message_type(a)
		emit(logger, mtype, message_arg(b, 2), c)
		return
	end
	local mtype = Enum.MessageType[({ Info = "MessageInfo", Warn = "MessageWarning", Output = "MessageOutput", Error = "MessageError" })[kind]]
	local text, ctx = emit(logger, mtype, message_arg(a, if logger then 2 else 1), b)
	if kind == "Error" and not logger then
		-- Studio LogService:Error raises a table; Logger:Error logs without throwing.
		local err = { message = text, stack = stack_text(3), template = a, context = ctx }
		error(setmetatable(err, { __tostring = function(e) return e.message end }), 0)
	end
end

function M.log(self, kind, ...)
	return log_call(self, kind, ...)
end
function M.GetLogger(self, name)
	local parent = if self.ClassName == "Logger" then logger_path[self] else nil
	return get_logger(parent, name)
end

-- LogService:Error / Logger:Error throw a table, so they can't go through
-- the Rust call path (which turns errors into strings).
do
	local prev = LM.Error
	LM.Error = function(self, ...)
		if (typeof(self) == "Instance" or typeof(self) == "Object") and (self.ClassName == "LogService" or self.ClassName == "Logger") then
			return log_call(self, "Error", ...)
		end
		if prev then return prev(self, ...) end
		fail("Error is not a valid member")
	end
end
-- StarterGui:GetCore runs on the caller's thread (it yields while a
-- CoreScript handler does: services_core.luau __rs_core_get_core). With
-- Roblox's CoreScripts running, a name none of them registered fails, as
-- SetCore's does (runtime_ext.rs) [verified: matches Roblox's error
-- "GetCore: %s has not been registered by the CoreScripts"]; without them
-- the engine answers (rs.get_core).
function LM.GetCore(self, name)
	if type(name) == "string" then
		local found, value = __rs_core_get_core(name)
		if found then return value end
		if rs.core_scripts_running() then
			fail(string.format("GetCore: %s has not been registered by the CoreScripts", name))
		end
	end
	return rs.get_core(name)
end
function LM.GetLogHistoryAsync(self, user)
	if user == nil then fail("Argument 1 missing or nil") end
	if typeof(user) == "Instance" then fail("Unable to cast Instance to User") end
	-- The User object belongs to the experience's own log upload backend,
	-- which a Play test doesn't have: the session's own history.
	task.wait()
	return self:GetLogHistory()
end

--------------------------------------------------------------- Instance members
local defaults = {}
local function default_instance(class)
	local d = defaults[class]
	if d == nil then
		local ok, inst = pcall(Instance.new, class)
		d = ok and inst or false
		defaults[class] = d
	end
	return d or nil
end

local function same(a, b)
	if a == b then return true end
	-- NaN-free numbers compare by ==; Enum / datatypes by their own __eq.
	return false
end

-- (exists, read_only) for a property of the class, from Studio's API dump.
local function prop_check(self, fname, prop)
	if type(prop) ~= "string" then fail("Argument 1 missing or nil") end
	local kind, ro = rs.member(self.ClassName, prop)
	if kind ~= "Property" then
		fail(string.format("Invalid argument to %s(): Class %s has no property named `%s`", fname, self.ClassName, prop))
	end
	return ro
end

function M.IsPropertyModified(self, prop)
	local ro = prop_check(self, "IsPropertyModified", prop)
	if ro then
		fail(string.format("Invalid argument to IsPropertyModified(): %s.%s is read-only", self.ClassName, prop))
	end
	local cap = rs.prop_cap(self.ClassName, prop, false)
	if cap then
		fail(string.format("The current thread cannot call IsPropertyModified() on %s.%s (lacking capability %s)", self.ClassName, prop, cap))
	end
	local d = default_instance(self.ClassName)
	if not d then return false end
	if prop == "Name" then return self.Name ~= d.Name end
	if prop == "Parent" then return self.Parent ~= nil end
	local ok1, cur = pcall(function() return self[prop] end)
	local ok2, def = pcall(function() return d[prop] end)
	if not (ok1 and ok2) then return false end
	return not same(cur, def)
end

function M.ResetPropertyToDefault(self, prop)
	if self.ClassName == "Path" then
		fail("ResetPropertyToDefault() cannot be used on Path instances")
	end
	local ro = prop_check(self, "ResetPropertyToDefault", prop)
	local cap = rs.prop_cap(self.ClassName, prop, true)
	if cap then
		fail(string.format("The current thread cannot call ResetPropertyToDefault() on %s.%s (lacking capability %s)", self.ClassName, prop, cap))
	end
	if ro then
		fail(string.format("Invalid argument to ResetPropertyToDefault(): %s.%s is read-only", self.ClassName, prop))
	end
	if prop == "Parent" then self.Parent = nil return end
	if self.ClassName == "Player" and prop == "FrustumStreaming" then fail("Variant cast failed") end
	local d = default_instance(self.ClassName)
	if not d then return end
	local ok, def = pcall(function() return d[prop] end)
	if ok then
		self[prop] = def
		if __rs_styles_dirty then __rs_styles_dirty() end
	end
end

-- No StyleSheet applies to the instance: its styled value is its own.
function M.GetStyled(self, prop, selector)
	if type(prop) ~= "string" then fail("Argument 1 missing or nil") end
	local cap = rs.prop_cap(self.ClassName, prop, false)
	if cap then
		fail(string.format("The current thread cannot call GetStyled() on '%s' (lacking capability %s)", prop, cap))
	end
	if __rs_get_styled then
		return __rs_get_styled(self, prop, selector)
	end
	if rs.member(self.ClassName, prop) ~= "Property" then
		fail(string.format("GetStyled(): No such property named `%s`", prop))
	end
	return self[prop]
end
function M.GetStyledPropertyChangedSignal(self, prop)
	if type(prop) ~= "string" then fail("Argument 1 missing or nil") end
	if __rs_get_styled_signal then
		return __rs_get_styled_signal(self, prop)
	end
	if rs.member(self.ClassName, prop) ~= "Property" then
		fail(prop .. " is not a valid property name.")
	end
	return self:GetPropertyChangedSignal(prop)
end


---------------------------------------------------------------- RunService binds
-- BindToSimulation / BindToAnimation.
-- Classic places (no fixed simulation): run inside the physics step, between
-- PreSimulation and PostSimulation (animation binds first, then simulation
-- binds, each by priority, lowest first), at most once a rendered frame; the
-- callback gets the step's nominal period (Hz30 → 1/30). Studio 0.749 runs
-- them there too, about once per rendered frame (measured in Studio 0.749).
-- Fixed simulation (UseFixedSimulation, AuthorityMode Server): Play calls
-- run_binds once per 60 Hz simulation frame and kind (Runtime::sim_binds).
local HZ = { [0] = 60, [1] = 30, [2] = 15, [3] = 10, [4] = 5, [5] = 1 }
local binds = { anim = {}, sim = {} }
local bind_seq = 0
local bind_hooked = false
-- The last simulation frame run_binds ran (a binding made during or after
-- it is due from the next one).
local last_frame = -1

local function run_binds_classic(list, dt_frame)
	-- Snapshot, so a bind that unbinds itself doesn't skip the next one.
	for _, b in table.clone(list) do
		if not b.conn.Connected then
			local i = table.find(list, b)
			if i then table.remove(list, i) end
		else
			b.acc += dt_frame
			local period = 1 / b.hz
			if b.acc + 1e-6 >= period then
				b.acc = math.min(b.acc - period, period)
				task.spawn(b.fn, period)
			end
		end
	end
end

local function sort_binds(list)
	table.sort(list, function(a, b)
		if a.priority ~= b.priority then return a.priority < b.priority end
		return a.seq < b.seq
	end)
end

function M.on_sim_step(dt)
	run_binds_classic(binds.anim, dt)
	run_binds_classic(binds.sim, dt)
end

-- One simulation frame's callbacks of one kind ("anim" / "sim"): each whose
-- StepFrequency period divides the frame number, lowest priority first; at
-- equal priority the faster frequency first (Hz60 before Hz30 …) and, at the
-- same frequency, the binding made later first (Studio 0.749: six
-- frequencies bound Hz60 to Hz1 ran Hz60 to Hz1; two Hz60 bindings ran the
-- second first; the two rules together are inferred from those runs), with
-- deltaTime = period / 60. Each runs in its own thread like
-- task.spawn: an error is reported like a script's and the binding stays
-- (measured), a yield lets the others run, a Disconnect inside stops the next
-- call (measured).
function M.run_binds(kind, frame)
	last_frame = frame
	local list = binds[kind]
	if #list == 0 then return end
	local due = {}
	for i = #list, 1, -1 do
		local b = list[i]
		if not b.conn.Connected then
			table.remove(list, i)
		elseif frame >= b.from and frame % b.every == 0 then
			table.insert(due, b)
		end
	end
	table.sort(due, function(x, y)
		if x.priority ~= y.priority then return x.priority < y.priority end
		if x.every ~= y.every then return x.every < y.every end
		return x.seq > y.seq
	end)
	for _, b in due do
		if b.conn.Connected then
			task.spawn(b.fn, b.every / 60)
		end
	end
end

local function bind(self, kind, fname, fn, freq, priority)
	if type(fn) ~= "function" then
		fail(string.format("Unable to cast %s to Function", if fn == nil then "nil" elseif type(fn) == "number" then "double" else type(fn)))
	end
	local hz, fv = 30, 1
	if freq ~= nil then
		local v
		if typeof(freq) == "EnumItem" then
			if not string.find(tostring(freq), "^Enum%.StepFrequency%.") then fail("Unable to cast EnumItem to StepFrequency") end
			v = freq.Value
		elseif type(freq) == "number" then
			v = freq
		elseif type(freq) == "string" then
			local ok, item = pcall(function() return Enum.StepFrequency[freq] end)
			if not ok then fail(string.format('Unable to cast string "%s" to StepFrequency', freq)) end
			v = item.Value
		else
			fail("Unable to cast " .. typeof(freq) .. " to StepFrequency")
		end
		hz = HZ[v] or fail("Unable to cast double to StepFrequency")
		fv = v
	end
	local p = 2000
	if priority ~= nil then
		p = tonumber(priority) or fail("Unable to cast " .. typeof(priority) .. " to int")
		p = math.floor(p)
	end
	if not bind_hooked then
		bind_hooked = true
		__rs_new_signal(self, "__svc_sim"):Connect(M.on_sim_step)
		rs.hook_sim()
	end
	bind_seq += 1
	-- The returned connection is a real one (on a private signal): its
	-- Disconnect / Connected are the bind's.
	local conn = __rs_new_signal(self, "__svc_bind" .. bind_seq):Connect(fn)
	local b = {
		fn = fn, hz = hz, priority = p, seq = bind_seq, acc = 1 / hz, conn = conn,
		every = rs.sim_period(fv), from = last_frame + 1,
	}
	local list = binds[kind]
	table.insert(list, b)
	sort_binds(list)
	return conn
end
function M.BindToSimulation(self, fn, freq, priority) return bind(self, "sim", "BindToSimulation", fn, freq, priority) end
function M.BindToAnimation(self, fn, freq, priority) return bind(self, "anim", "BindToAnimation", fn, freq, priority) end

----------------------------------------------------------- TweenService.SmoothDamp
-- Studio's own (from Studio, scalar / vector /
-- CFrame): Unity's critically damped spring, except that an
-- overshoot lands on the target with zero velocity. smoothTime < 1e-4 gives
-- (target, zero); dt < 1e-5 gives (current, velocity) unchanged. All in
-- single precision.
local function f32(x) return (string.unpack("f", string.pack("f", x))) end
local function decay(omega, dt)
	local x = f32(omega * dt)
	return f32(1 / (((x * 0.235 + 0.48) * x + 1) * x + 1))
end

local function damp_scalar(cur, target, vel, smooth, max_speed, dt)
	local omega = f32(2 / smooth)
	local max_change = f32(smooth * max_speed)
	local change = math.clamp(f32(cur - target), -max_change, max_change)
	local temp = f32(f32(change * omega + vel) * dt)
	local e = decay(omega, dt)
	local out = f32((temp + change) * e + (cur - change))
	vel = f32((vel - temp * omega) * e)
	if (out - target) * (target - cur) > 0 then
		return target, 0
	end
	return out, vel
end

-- Vectors as {x, y, z} component lists (Vector2: z = 0).
local function damp_vec(cur, target, vel, smooth, max_speed, dt)
	local omega = f32(2 / smooth)
	local max_change = f32(smooth * max_speed)
	local ch = { cur[1] - target[1], cur[2] - target[2], cur[3] - target[3] }
	local len2 = ch[1] * ch[1] + ch[2] * ch[2] + ch[3] * ch[3]
	if max_change * max_change < len2 then
		local k = max_change / math.sqrt(len2)
		ch = { ch[1] * k, ch[2] * k, ch[3] * k }
	end
	local e = decay(omega, dt)
	local out, nv = {}, {}
	for i = 1, 3 do
		local temp = f32((ch[i] * omega + vel[i]) * dt)
		out[i] = f32((temp + ch[i]) * e + (cur[i] - ch[i]))
		nv[i] = f32((vel[i] - temp * omega) * e)
	end
	local over = (out[1] - target[1]) * (target[1] - cur[1]) + (target[2] - cur[2]) * (out[2] - target[2])
		+ (out[3] - target[3]) * (target[3] - cur[3])
	if over > 0 then
		return { target[1], target[2], target[3] }, { 0, 0, 0 }
	end
	return out, nv
end

-- Quaternions {x, y, z, w}.
local function quat_of(cf)
	local _, _, _, m00, m01, m02, m10, m11, m12, m20, m21, m22 = cf:GetComponents()
	local tr = m00 + m11 + m22
	local x, y, z, w
	if tr > 0 then
		local s = math.sqrt(tr + 1) * 2
		w = 0.25 * s; x = (m21 - m12) / s; y = (m02 - m20) / s; z = (m10 - m01) / s
	elseif m00 > m11 and m00 > m22 then
		local s = math.sqrt(1 + m00 - m11 - m22) * 2
		w = (m21 - m12) / s; x = 0.25 * s; y = (m01 + m10) / s; z = (m02 + m20) / s
	elseif m11 > m22 then
		local s = math.sqrt(1 + m11 - m00 - m22) * 2
		w = (m02 - m20) / s; x = (m01 + m10) / s; y = 0.25 * s; z = (m12 + m21) / s
	else
		local s = math.sqrt(1 + m22 - m00 - m11) * 2
		w = (m10 - m01) / s; x = (m02 + m20) / s; y = (m12 + m21) / s; z = 0.25 * s
	end
	return { x, y, z, w }
end
local function qmul(a, b)
	local ax, ay, az, aw = a[1], a[2], a[3], a[4]
	local bx, by, bz, bw = b[1], b[2], b[3], b[4]
	return {
		aw * bx + ax * bw + ay * bz - az * by,
		aw * by - ax * bz + ay * bw + az * bx,
		aw * bz + ax * by - ay * bx + az * bw,
		aw * bw - ax * bx - ay * by - az * bz,
	}
end
-- Rotation vector of a quaternion, the shorter way round (w < 0 flips).
local function qlog(q)
	if q[4] < 0 then q = { -q[1], -q[2], -q[3], -q[4] } end
	local s = math.sqrt(q[1] * q[1] + q[2] * q[2] + q[3] * q[3])
	if s < 1e-12 then return { 2 * q[1], 2 * q[2], 2 * q[3] } end
	local k = 2 * math.atan2(s, math.clamp(q[4], -1, 1)) / s
	return { q[1] * k, q[2] * k, q[3] * k }
end
local function qexp(v)
	local a = math.sqrt(v[1] * v[1] + v[2] * v[2] + v[3] * v[3])
	if a < 1e-12 then return { v[1] * 0.5, v[2] * 0.5, v[3] * 0.5, 1 } end
	local k = math.sin(a / 2) / a
	return { v[1] * k, v[2] * k, v[3] * k, math.cos(a / 2) }
end

local SMOOTH_TYPES = { number = true, Vector2 = true, Vector3 = true, CFrame = true }
local function smooth_unsupported(v)
	fail(string.format("Unsupported type (%s) for argument #1 in TweenService.SmoothDamp. SmoothDamp supports number, Vector2, Vector3, and CFrame.", typeof(v)))
end
local function cast(v, ty)
	if typeof(v) ~= ty then
		local from = if type(v) == "number" then "double" elseif v == nil then "nil" else typeof(v)
		fail(string.format("Unable to cast %s to %s", from, if ty == "number" then "float" else ty))
	end
	return v
end
local function v3(v) return { v.X, v.Y, v.Z } end
local function v2(v) return { v.X, v.Y, 0 } end

function M.SmoothDamp(self, cur, target, vel, smooth, max_speed, dt)
	local ty = typeof(cur)
	if not SMOOTH_TYPES[ty] then smooth_unsupported(cur) end
	cast(target, ty)
	-- Roblox's CFrame SmoothDamp also accepts a Vector3 velocity (used by
	-- Roblox's official FPS / Laser Tag AimAdjuster template, which initializes
	-- `subjectVelocity = Vector3.zero`), treating it as linear velocity with
	-- zero initial angular velocity.
	if not (ty == "CFrame" and typeof(vel) == "Vector3") then
		cast(vel, ty)
	end
	if type(smooth) ~= "number" then fail("Argument 4 missing or nil") end
	max_speed = if max_speed == nil then math.huge else (tonumber(max_speed) or fail("Unable to cast to float"))
	dt = if dt == nil then rs.frame_dt() else (tonumber(dt) or fail("Unable to cast to float"))
	smooth, max_speed, dt = f32(smooth), f32(max_speed), f32(dt)
	if smooth < f32(1e-4) then
		local zero = if ty == "number" then 0 elseif ty == "Vector2" then Vector2.zero elseif ty == "Vector3" then Vector3.zero else CFrame.new()
		return target, zero
	end
	if dt < f32(1e-5) then return cur, vel end
	if ty == "number" then
		return damp_scalar(f32(cur), f32(target), f32(vel), smooth, max_speed, dt)
	elseif ty == "Vector2" then
		local o, v = damp_vec(v2(cur), v2(target), v2(vel), smooth, max_speed, dt)
		return Vector2.new(o[1], o[2]), Vector2.new(v[1], v[2])
	elseif ty == "Vector3" then
		local o, v = damp_vec(v3(cur), v3(target), v3(vel), smooth, max_speed, dt)
		return Vector3.new(o[1], o[2], o[3]), Vector3.new(v[1], v[2], v[3])
	end
	-- CFrame: the position damps as a Vector3. The rotation damps the
	-- rotation vector of cur·conj(target) toward zero, the result being
	-- exp(v)·target; its angular velocity is kept in the velocity CFrame's
	-- first matrix row (R00, R01, R02), the rest of that matrix passed
	-- through untouched (so an identity CFrame velocity starts at (1, 0, 0),
	-- while a Vector3 velocity supplies linear velocity with (0, 0, 0) angular).
	local vc
	if typeof(vel) == "Vector3" then
		vc = { vel.X, vel.Y, vel.Z, 0, 0, 0, 0, 1, 0, 0, 0, 1 }
	else
		vc = { vel:GetComponents() }
	end
	local tq = quat_of(target)
	local rel = qmul(quat_of(cur), { -tq[1], -tq[2], -tq[3], tq[4] })
	local rv, av = damp_vec(qlog(rel), { 0, 0, 0 }, { vc[4], vc[5], vc[6] }, smooth, max_speed, dt)
	local q = qmul(qexp(rv), tq)
	local n = math.sqrt(q[1] * q[1] + q[2] * q[2] + q[3] * q[3] + q[4] * q[4])
	local po, pv = damp_vec(v3(cur.Position), v3(target.Position), { vc[1], vc[2], vc[3] }, smooth, max_speed, dt)
	local out = CFrame.new(po[1], po[2], po[3], q[1] / n, q[2] / n, q[3] / n, q[4] / n)
	local nvel = CFrame.new(pv[1], pv[2], pv[3], av[1], av[2], av[3], vc[7], vc[8], vc[9], vc[10], vc[11], vc[12])
	return out, nvel
end

------------------------------------------------------------ CustomEvent(Receiver)
-- A receiver follows its Source CustomEvent; values are clamped to 0..1.
local event_value = setmetatable({}, { __mode = "k" })
function M.custom_event_set(self, v)
	if type(v) ~= "number" then fail("Argument 1 missing or nil") end
	v = math.clamp(v, 0, 1)
	event_value[self] = v
	for _, r in self:GetAttachedReceivers() do
		rs.fire(r, "SourceValueChanged", v)
	end
end
function M.custom_event_value(ev)
	return if ev then (event_value[ev] or 0) else 0
end

------------------------------------------------------------ AnalyticsService
-- The calls are fire-and-forget telemetry: a Play test sends nothing, but
-- Studio still checks the player, logging (not throwing) when it isn't one.
function M.analytics_player(player)
	if typeof(player) ~= "Instance" or not player:IsA("Player") then
		rs.output("error", "AnalyticsService: instance must be a Player object.")
		return false
	end
	return true
end
function LM.GetPlayerSegmentsAsync(self, player)
	if player == nil then fail("Argument 1 missing or nil") end
	if typeof(player) ~= "Instance" or not player:IsA("Player") then fail("Unable to cast value to Object") end
	task.wait()
	-- Segments come from the published experience's analytics backend: a
	-- local Play test has none.
	return {}
end

------------------------------------------------------------ CollectionService
-- TagAdded: a tag coming into use in the DataModel for the first time
-- (services.rs `step` passes the tags touched).
local known_tags = nil
function M.tag_check(added, removed)
	local cs = game:GetService("CollectionService")
	if known_tags == nil then
		known_tags = {}
		for _, t in cs:GetAllTags() do known_tags[t] = true end
		for _, t in added do known_tags[t] = nil end
	end
	for _, t in added do
		if not known_tags[t] then
			known_tags[t] = true
			rs.fire(cs, "TagAdded", t)
		end
	end
	-- Studio keeps a tag once it has been used: removing it from its last
	-- instance doesn't fire TagRemoved (checked in a Run test).
	local _ = removed
end

-- CollectionService:CreateCollection / GetCollections / CollectionHandle
-- (adapted from `roblox-engine-emulator` `src/lua/services.luau`).
local col_handles = setmetatable({}, { __mode = "k" })
local col_list = {}
local col_next_id = 0
local col_callbacks = { OnAdded = true, OnRemoved = true, OnChanged = true, OnItemAdded = true, OnItemRemoved = true }

local function col_compute(entry)
	local members = {}
	local order = {}
	local root = entry.root
	local ctx = { root = root }
	for _, d in root:GetDescendants() do
		if q_any(d, entry.sels, root, ctx) then
			members[d] = true
			table.insert(order, d)
		end
	end
	return members, order
end

local function col_refresh_one(entry)
	if entry.dead then return end
	if rs.is_destroyed(entry.root) then
		entry.dead = true
		entry.members = {}
		entry.count = 0
		return
	end
	local next_m, next_order = col_compute(entry)
	local prev_m = entry.members
	local added, removed = {}, {}
	for _, inst in next_order do
		if not prev_m[inst] then table.insert(added, inst) end
	end
	for inst in prev_m do
		if not next_m[inst] then table.insert(removed, inst) end
	end
	entry.members = next_m
	entry.count = #next_order
	if #added > 0 or #removed > 0 then
		local cbs = entry.cbs
		if cbs.OnAdded then
			for _, inst in added do task.spawn(cbs.OnAdded, inst) end
		end
		if cbs.OnItemAdded then
			for _, inst in added do task.spawn(cbs.OnItemAdded, inst) end
		end
		if cbs.OnRemoved then
			for _, inst in removed do task.spawn(cbs.OnRemoved, inst) end
		end
		if cbs.OnItemRemoved then
			for _, inst in removed do task.spawn(cbs.OnItemRemoved, inst) end
		end
		if cbs.OnChanged then
			task.spawn(cbs.OnChanged)
		end
	end
end

function M.collections_step()
	local alive = 0
	for id, entry in col_list do
		if entry.dead then
			col_list[id] = nil
		else
			col_refresh_one(entry)
			if entry.dead then
				col_list[id] = nil
			else
				alive += 1
			end
		end
	end
	if alive == 0 then
		rs.mark_collections(false)
	end
end

local function col_self(name, ...)
	local h = (...)
	local entry = col_handles[h]
	if entry then return entry end
	if select("#", ...) == 0 then
		error("missing argument #1 to '" .. name .. "' (CollectionHandle expected)", 3)
	end
	error("invalid argument #1 to '" .. name .. "' (CollectionHandle expected, got " .. typeof(h) .. ")", 3)
end

local col_methods = {
	GetCount = function(...)
		local entry = col_self("GetCount", ...)
		if entry.dead then fail("Collection does not exist") end
		return entry.count
	end,
	Destroy = function(...)
		local entry = col_self("Destroy", ...)
		if entry.dead then fail("Collection does not exist") end
		entry.dead = true
		entry.members = {}
		entry.count = 0
		col_list[entry.id] = nil
	end,
}

function M.CreateCollection(self, ...)
	local nargs = select("#", ...)
	local query, root = ...
	if root == nil then
		root = workspace
	elseif typeof(root) ~= "Instance" then
		fail("Unable to cast value to Object")
	end
	if nargs < 1 or query == nil then
		fail("Argument 1 missing or nil")
	end
	local qstr
	if type(query) == "string" then
		qstr = query
	elseif type(query) == "number" then
		qstr = tostring(query)
	elseif type(query) == "table" then
		qstr = "*"
	else
		qstr = tostring(query)
	end
	local ok, sels = pcall(q_parse, qstr)
	if not ok then
		fail(sels)
	end
	col_next_id += 1
	local id = col_next_id
	local entry = {
		id = id,
		query = qstr,
		root = root,
		sels = sels,
		members = {},
		count = 0,
		dead = false,
		cbs = {},
		handle = nil,
	}
	local members, order = col_compute(entry)
	entry.members = members
	entry.count = #order
	local handle = newproxy(true)
	local mt = getmetatable(handle)
	mt.__type = "CollectionHandle"
	mt.__tostring = function() return "Collection" end
	mt.__metatable = "The metatable is locked"
	mt.__index = function(_, key)
		if type(key) ~= "string" then
			error("invalid argument #2 (string expected, got " .. typeof(key) .. ")", 2)
		end
		if key == "Query" then
			if entry.dead then fail("Collection does not exist") end
			return entry.query
		elseif key == "Root" then
			if entry.dead then fail("Collection does not exist") end
			return entry.root
		end
		local m = col_methods[key]
		if m == nil then
			fail(key .. " is not a valid member of CollectionHandle")
		end
		return m
	end
	mt.__newindex = function(_, key, val)
		if key == "Query" or key == "Root" then
			fail("Collection." .. key .. " is read-only and cannot be written to")
		elseif type(val) ~= "function" then
			fail("Expected function, got " .. typeof(val))
		elseif type(key) ~= "string" or string.sub(key, 1, 2) ~= "On" then
			fail(tostring(key) .. " is not a valid signal name, must start with 'On'")
		elseif not col_callbacks[key] then
			fail(key .. " cannot be assigned to")
		elseif entry.cbs[key] then
			fail("Callback " .. key .. " already assigned")
		end
		if entry.dead then fail("Collection does not exist") end
		entry.cbs[key] = val
	end
	entry.handle = handle
	col_handles[handle] = entry
	col_list[id] = entry
	rs.mark_collections(true)
	return handle
end

function M.GetCollections(self, ...)
	if select("#", ...) < 1 then fail("Argument 1 missing or nil") end
	local inst = ...
	if inst == nil then return {} end
	if typeof(inst) ~= "Instance" then fail("Unable to cast value to Object") end
	local out = {}
	for _, entry in col_list do
		if not entry.dead and entry.members[inst] then
			table.insert(out, entry.handle)
		end
	end
	return out
end

------------------------------------------------------------ yielding misc
function LM.SavePlace(self, filter)
	task.wait()
	fail("Game:SavePlace placeID is not valid!")
end
function LM.RequestLimitedAsync(self, options)
	fail("RequestLimitedAsync is disabled")
end

return M
