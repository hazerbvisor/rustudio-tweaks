//! Script-execution benchmark: ns and user-space instructions per operation
//! for pure Luau, the Roblox API bridge (property reads and writes, methods,
//! datatypes) and the scheduler (event handlers, task.spawn / defer / wait,
//! RunService callbacks), in one offline Runtime with no network.
//!
//! ```sh
//! cargo test --profile agent -p rustudio-engine --lib luau_bench -- --ignored --nocapture
//! ```
//!
//! RUSTUDIO_LUAU_BENCH_FILTER=substring runs only matching cases;
//! RUSTUDIO_LUAU_BENCH_OUT=file.json also writes the table as JSON;
//! RUSTUDIO_LUAU_BENCH_MS=N sets the repetition length (default 20, longer
//! for profiling). Each case is run until one repetition takes at least
//! that long, then five times;
//! the minimum time and instruction count are reported, divided by the
//! operations done. Lua cases are `for i = 1, n do <op> end` loops, so
//! `empty_loop` is the per-iteration overhead included in each.

use crate::globals_parity::harness_env;
use crate::runtime::{RunMode, Runtime, World};
use mlua::{Function, Table, Value};
use rustudio_core::bench::instructions;
use rustudio_core::doc::Document;
use rustudio_core::time::Instant;

/// A fresh offline server Runtime with a Model of ten anchored Parts.
fn fresh() -> Runtime {
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(Document::new_place(), RunMode::Run));
    rt.bind_globals().unwrap();
    rt
}

/// `src`'s cases, as a script's code: `script` is an instance (signal
/// handlers' threads are attributed to, and reused for, a script's).
fn load(rt: &Runtime, src: &str) -> Table {
    let env = harness_env(&rt.lua).unwrap();
    let script: Value = rt.lua.load("local s = Instance.new('Folder') s.Name = 'BenchScript' s.Parent = game:GetService('ServerScriptService') return s").eval().unwrap();
    env.raw_set("script", script).unwrap();
    rt.lua.load(src).set_name("=bench").set_environment(env).call::<Table>(()).unwrap()
}

/// (ns, instructions) per op of `run(n)` doing `n * per` operations.
fn measure(mut run: impl FnMut(u64), per: u64) -> (f64, f64) {
    let secs = std::env::var("RUSTUDIO_LUAU_BENCH_MS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(20.0) / 1000.0;
    let mut n = 64u64;
    loop {
        let t0 = Instant::now();
        run(n);
        if t0.elapsed().as_secs_f64() >= secs || n >= 1 << 26 {
            break;
        }
        n *= 2;
    }
    let (mut best_t, mut best_i) = (f64::MAX, f64::MAX);
    for _ in 0..5 {
        let i0 = instructions();
        let t0 = Instant::now();
        run(n);
        let t = t0.elapsed().as_secs_f64();
        let i = instructions().saturating_sub(i0) as f64;
        let ops = (n * per) as f64;
        best_t = best_t.min(t * 1e9 / ops);
        best_i = best_i.min(i / ops);
    }
    (best_t, best_i)
}

/// Ten parts as a loaded place has them: their CFrame, Size, Color and
/// Transparency stored (a part only Instance.new made reads class defaults).
const SETUP: &str = r#"
local m = Instance.new("Model")
m.Name = "M"
for i = 1, 10 do
    local p = Instance.new("Part")
    p.Name = "P" .. i
    p.Anchored = true
    p.Size = Vector3.new(2, 1, 4)
    p.CFrame = CFrame.new(i * 3, 5, 0)
    p.Color = Color3.new(1, 0.5, 0)
    p.Transparency = 0.25
    p.Parent = m
end
m.Parent = workspace
m.P1:SetAttribute("A", 5)
local g = Instance.new("ScreenGui")
g.Name = "G"
local f = Instance.new("Frame")
f.Name = "F"
f.Size = UDim2.fromScale(1, 1)
f.Parent = g
local l = Instance.new("TextLabel")
l.Name = "L"
l.Size = UDim2.new(0, 100, 0, 20)
l.Parent = f
g.Parent = game:GetService("StarterGui")
-- A map's ground: 1024 × 16 × 1024 studs of terrain (256 × 4 × 256 cells).
workspace.Terrain:FillBlock(CFrame.new(0, -8, 0), Vector3.new(1024, 16, 1024), Enum.Material.Grass)
"#;

/// Pure Luau and API cases: name, then `function(n)` that does n ops.
const CASES: &str = r#"
local m = workspace.M
local p = m.P1
local RS = game:GetService("RunService")
local v, w = Vector3.new(1, 2, 3), Vector3.new(0.5, -1, 2)
local cf, cf2 = CFrame.new(1, 2, 3), CFrame.Angles(0.1, 0.2, 0.3)
local v2a, v2b = Vector2.new(3, 4), Vector2.new(-1, 2)
local c3a, c3b = Color3.new(1, 0.5, 0), Color3.new(0, 0.25, 1)
local u2a, u2b = UDim2.new(0.5, 10, 0.25, 20), UDim2.new(0.25, -5, 0.5, 10)
local keys = {}
for i = 1, 16 do keys[i] = "k" .. i end
local Class = {}
Class.__index = Class
function Class.get(self) return self.x end
local obj = setmetatable({x = 1}, Class)
local str = "hello world, hello luau"
local function noop() end
local be = Instance.new("BindableEvent")
local hits = 0
for _ = 1, 10 do be.Event:Connect(function() hits += 1 end) end
local sink
-- React-lua shaped: a GUI tree whose props a reconciler writes, prop
-- values made once (as elements carry them).
local gui = game:GetService("StarterGui").G
local lbl = gui.F.L
local sizes = {UDim2.new(0, 100, 0, 20), UDim2.new(0, 120, 0, 24)}
local c = {}
-- A loaded list of 100 instances and of 100 numbers (an LOD module's
-- "loaded" set): table.find of a value that isn't there compares all 100.
local inst_list, num_list = {}, {}
for i = 1, 100 do inst_list[i] = Instance.new("Folder") num_list[i] = i end
local other = m.P2
local TS = game:GetService("TweenService")
local fade = TweenInfo.new(0.5, Enum.EasingStyle.Sine, Enum.EasingDirection.Out)
local fade_goal = {Transparency = 1}
local T = workspace.Terrain
local R16 = Region3.new(Vector3.new(0, -16, 0), Vector3.new(16, 0, 16))

c.empty_loop = function(n) for i = 1, n do end end
c.arith = function(n) local s = 0 for i = 1, n do s = s + i * 0.5 - (i % 7) end sink = s end
c.table_array = function(n) local t = table.create(256, 0) local s = 0 for i = 1, n do t[i % 256 + 1] = i s += t[(i * 7) % 256 + 1] end sink = s end
c.table_hash = function(n) local h = {} for i = 1, n do h[keys[i % 16 + 1]] = i end sink = h end
c.table_insert = function(n) local t = {} for i = 1, n do table.insert(t, i) if #t >= 64 then table.clear(t) end end sink = t end
c.table_sort_32 = function(n) local src = {} for i = 1, 32 do src[i] = (i * 7919) % 32 end
    for i = 1, n do local t = table.clone(src) table.sort(t, function(a, b) return a > b end) end end
c.closure_call = function(n) local s = 0 for i = 1, n do local f = function() return i end s += f() end sink = s end
c.lua_method = function(n) local s = 0 for i = 1, n do s += obj:get() end sink = s end
c.pcall = function(n) for i = 1, n do pcall(noop) end end
c.string_concat = function(n) local x for i = 1, n do x = "a" .. i end sink = x end
c.string_format = function(n) local x for i = 1, n do x = string.format("%d:%s", i, "x") end sink = x end
c.string_sub_find = function(n) local s = 0 for i = 1, n do s += #string.sub(str, 2, 5) + (string.find(str, "lua", 1, true) or 0) end sink = s end
c.math = function(n) local s = 0 for i = 1, n do s += math.sin(i) + math.floor(i * 0.5) + math.sqrt(i) end sink = s end
c.typeof = function(n) local s for i = 1, n do s = typeof(v) end sink = s end
c.vector3_new = function(n) local x for i = 1, n do x = Vector3.new(i, 2, 3) end sink = x end
c.vector3_math = function(n) local x = v for i = 1, n do x = x + w * 0.5 end sink = x end
c.vector3_magnitude = function(n) local s = 0 for i = 1, n do s += v.Magnitude end sink = s end
c.vector3_x = function(n) local s = 0 for i = 1, n do s += v.X end sink = s end
c.vector3_unit = function(n) local x for i = 1, n do x = v.Unit end sink = x end
c.vector3_dot = function(n) local s = 0 for i = 1, n do s += v:Dot(w) end sink = s end
c.vector3_cross = function(n) local x for i = 1, n do x = v:Cross(w) end sink = x end
c.cframe_new = function(n) local x for i = 1, n do x = CFrame.new(i, 2, 3) end sink = x end
c.cframe_angles = function(n) local x for i = 1, n do x = CFrame.Angles(0, i * 0.01, 0) end sink = x end
c.cframe_mul = function(n) local x = cf for i = 1, n do x = cf * cf2 end sink = x end
c.cframe_position = function(n) local x for i = 1, n do x = cf.Position end sink = x end
c.cframe_point_to_world = function(n) local x for i = 1, n do x = cf:PointToWorldSpace(v) end sink = x end
c.cframe_lookat = function(n) local x for i = 1, n do x = CFrame.lookAt(v, w) end sink = x end
c.color3_new = function(n) local x for i = 1, n do x = Color3.new(1, 0.5, 0) end sink = x end
c.udim2_new = function(n) local x for i = 1, n do x = UDim2.new(0, i, 1, 0) end sink = x end

c.get_position = function(n) local x for i = 1, n do x = p.Position end sink = x end
c.get_cframe = function(n) local x for i = 1, n do x = p.CFrame end sink = x end
c.get_size = function(n) local x for i = 1, n do x = p.Size end sink = x end
c.get_name = function(n) local x for i = 1, n do x = p.Name end sink = x end
c.get_parent = function(n) local x for i = 1, n do x = p.Parent end sink = x end
c.get_anchored = function(n) local x for i = 1, n do x = p.Anchored end sink = x end
c.get_transparency = function(n) local x for i = 1, n do x = p.Transparency end sink = x end
c.get_color = function(n) local x for i = 1, n do x = p.Color end sink = x end
c.get_material = function(n) local x for i = 1, n do x = p.Material end sink = x end
c.get_default_cframe = function(n) local q = Instance.new("Part") local x for i = 1, n do x = q.CFrame end sink = x end
c.get_child_by_dot = function(n) local x for i = 1, n do x = m.P5 end sink = x end
c.set_position = function(n) for i = 1, n do p.Position = v end end
c.set_cframe = function(n) for i = 1, n do p.CFrame = cf end end
c.set_transparency = function(n) for i = 1, n do p.Transparency = (i % 2) * 0.5 end end
c.set_name = function(n) for i = 1, n do p.Name = "P1" end end
c.find_first_child = function(n) local x for i = 1, n do x = m:FindFirstChild("P5") end sink = x end
c.find_first_child_of_class = function(n) local x for i = 1, n do x = m:FindFirstChildOfClass("Part") end sink = x end
c.wait_for_child_present = function(n) local x for i = 1, n do x = m:WaitForChild("P5") end sink = x end
c.get_children_10 = function(n) local x for i = 1, n do x = m:GetChildren() end sink = x end
c.get_descendants_10 = function(n) local x for i = 1, n do x = m:GetDescendants() end sink = x end
c.is_a = function(n) local x for i = 1, n do x = p:IsA("BasePart") end sink = x end
c.instance_eq = function(n) local x for i = 1, n do x = p == other end sink = x end
c.table_find_100_instances = function(n) local x for i = 1, n do x = table.find(inst_list, p) end sink = x end
c.table_find_100_numbers = function(n) local x for i = 1, n do x = table.find(num_list, 0.5) end sink = x end
c.tween_create = function(n) local x for i = 1, n do x = TS:Create(p, fade, fade_goal) end sink = x end
c.read_voxels_4x4x4 = function(n) local x for i = 1, n do x = T:ReadVoxels(R16, 4) end sink = x end
c.get_attribute = function(n) local x for i = 1, n do x = p:GetAttribute("A") end sink = x end
c.set_attribute = function(n) for i = 1, n do p:SetAttribute("B", i) end end
c.get_pivot = function(n) local x for i = 1, n do x = m:GetPivot() end sink = x end
c.pivot_to_10 = function(n) for i = 1, n do m:PivotTo(cf) end end
c.get_service = function(n) local x for i = 1, n do x = game:GetService("RunService") end sink = x end
c.instance_new_destroy = function(n) for i = 1, n do Instance.new("Folder"):Destroy() end end
c.bindable_fire_10 = function(n) for i = 1, n do be:Fire(i) end end
c.task_spawn = function(n) for i = 1, n do task.spawn(noop) end end
c.alloc_table_closure = function(n) local x for i = 1, n do local props = {Text = "a", Size = i, [1] = i} x = function() return props end end sink = x end
c.alloc_element = function(n) local x for i = 1, n do x = {type = "TextLabel", props = {Text = "a", LayoutOrder = i, children = {}}, key = i} end sink = x end
c.recursion_depth_32 = function(n) local function rec(d) if d == 0 then return 0 end return rec(d - 1) + 1 end
    local s = 0 for i = 1, n do s += rec(32) end sink = s end
c.task_spawn_closure = function(n) local s = 0 for i = 1, n do task.spawn(function() s += i end) end sink = s end
c.connect_disconnect = function(n) for i = 1, n do be.Event:Connect(noop):Disconnect() end end
c.changed_signal_get = function(n) local x for i = 1, n do x = lbl:GetPropertyChangedSignal("Text") end sink = x end
c.changed_signal_connect_disconnect = function(n) for i = 1, n do lbl:GetPropertyChangedSignal("Text"):Connect(noop):Disconnect() end end
c.gui_set_text = function(n) for i = 1, n do lbl.Text = i % 2 == 0 and "a" or "b" end end
c.gui_set_size = function(n) for i = 1, n do lbl.Size = sizes[i % 2 + 1] end end
c.gui_set_position = function(n) for i = 1, n do lbl.Position = sizes[i % 2 + 1] end end
c.gui_set_visible = function(n) for i = 1, n do lbl.Visible = i % 2 == 0 end end
c.gui_get_text = function(n) local x for i = 1, n do x = lbl.Text end sink = x end
c.gui_get_absolute_size = function(n) local x for i = 1, n do x = lbl.AbsoluteSize end sink = x end
c.instance_new_frame_destroy = function(n) for i = 1, n do local f = Instance.new("Frame") f.Size = sizes[1] f.Parent = gui.F f:Destroy() end end
c.instance_new_part_destroy = function(n) for i = 1, n do Instance.new("Part"):Destroy() end end
c.wait_for_child_gui = function(n) local x for i = 1, n do x = gui.F:WaitForChild("L") end sink = x end
c.color3_from_rgb = function(n) local x for i = 1, n do x = Color3.fromRGB(i % 256, 128, 0) end sink = x end
c.udim2_from_offset = function(n) local x for i = 1, n do x = UDim2.fromOffset(i, 20) end sink = x end
c.vector2_new = function(n) local x for i = 1, n do x = Vector2.new(i, 2) end sink = x end
c.vector2_math = function(n) local x = v2a for i = 1, n do x = x + v2b * 0.5 end sink = x end
c.vector2_dot = function(n) local s = 0 for i = 1, n do s += v2a:Dot(v2b) end sink = s end
c.vector2_magnitude = function(n) local s = 0 for i = 1, n do s += v2a.Magnitude end sink = s end
c.color3_lerp = function(n) local x for i = 1, n do x = c3a:Lerp(c3b, 0.5) end sink = x end
c.color3_to_hsv = function(n) local h, s, v for i = 1, n do h, s, v = c3a:ToHSV() end sink = h end
c.color3_r = function(n) local s = 0 for i = 1, n do s += c3a.R end sink = s end
c.udim2_add = function(n) local x for i = 1, n do x = u2a + u2b end sink = x end
c.udim2_lerp = function(n) local x for i = 1, n do x = u2a:Lerp(u2b, 0.5) end sink = x end
c.udim_new = function(n) local x for i = 1, n do x = UDim.new(0.5, i) end sink = x end
c.rect_new = function(n) local x for i = 1, n do x = Rect.new(0, 0, i, 20) end sink = x end
c.number_range_new = function(n) local x for i = 1, n do x = NumberRange.new(0, i) end sink = x end
c.brickcolor_new = function(n) local x for i = 1, n do x = BrickColor.new(21) end sink = x end
c.task_delay_cancel_1000 = function(n)
    local ths = table.create(1000)
    for _ = 1, n do
        for j = 1, 1000 do ths[j] = task.delay(10, noop) end
        for j = 1, 1000 do task.cancel(ths[j]) end
    end
end
c.signal_connect_fire_disconnect_100 = function(n)
    local e = Instance.new("BindableEvent")
    local conns = table.create(100)
    for _ = 1, n do
        for j = 1, 100 do conns[j] = e.Event:Connect(noop) end
        e:Fire()
        for j = 1, 100 do conns[j]:Disconnect() end
    end
end
return c
"#;

/// The same pure-Luau loops compiled to native code (`--!native`).
const NATIVE: &str = r#"--!native
local v, w = Vector3.new(1, 2, 3), Vector3.new(0.5, -1, 2)
local keys = {}
for i = 1, 16 do keys[i] = "k" .. i end
local sink
local c = {}
c.native_arith = function(n) local s = 0 for i = 1, n do s = s + i * 0.5 - (i % 7) end sink = s end
c.native_table_array = function(n) local t = table.create(256, 0) local s = 0 for i = 1, n do t[i % 256 + 1] = i s += t[(i * 7) % 256 + 1] end sink = s end
c.native_table_hash = function(n) local h = {} for i = 1, n do h[keys[i % 16 + 1]] = i end sink = h end
c.native_math = function(n) local s = 0 for i = 1, n do s += math.sin(i) + math.floor(i * 0.5) + math.sqrt(i) end sink = s end
c.native_vector3_math = function(n) local x = v for i = 1, n do x = x + w * 0.5 end sink = x end
return c
"#;

/// Scheduler cases driven from Rust: (name, Lua setup returning the work
/// per frame, ops per frame).
const SCHED: &[(&str, &str, u64)] = &[
    (
        "heartbeat_handler_x100",
        r#"local s = 0 for _ = 1, 100 do game:GetService("RunService").Heartbeat:Connect(function(dt) s += dt end) end return {}"#,
        100,
    ),
    (
        "renderstepped_handler_x100",
        r#"local s = 0 for _ = 1, 100 do game:GetService("RunService").RenderStepped:Connect(function(dt) s += dt end) end return {}"#,
        100,
    ),
    (
        "task_defer_x100",
        r#"local function f() end return {frame = function() for _ = 1, 100 do task.defer(f) end end}"#,
        100,
    ),
    (
        "task_wait_resume_x100",
        r#"for _ = 1, 100 do task.spawn(function() while true do task.wait() end end) end return {}"#,
        100,
    ),
    (
        "changed_handler_x10",
        r#"local p = workspace.M.P2 local s = 0
        for _ = 1, 10 do p:GetPropertyChangedSignal("Transparency"):Connect(function() s += 1 end) end
        local t = 0 return {frame = function() t = 0.5 - t p.Transparency = t end}"#,
        10,
    ),
    (
        "task_defer_closure_x100",
        r#"local s = 0 return {frame = function() for i = 1, 100 do task.defer(function() s += i end) end end}"#,
        100,
    ),
    (
        "gui_changed_handler_x10",
        r#"local l = game:GetService("StarterGui").G.F.L local s = 0
        for _ = 1, 10 do l:GetPropertyChangedSignal("Text"):Connect(function() s += 1 end) end
        local t = false return {frame = function() t = not t l.Text = t and "a" or "b" end}"#,
        10,
    ),
];

/// React-lua from Studio's data model patch (CorePackages), as the
/// CoreScripts and the app use it: a legacy root over a list of 50 rows,
/// each a TextLabel whose Text and Visible follow one state value.
/// `react_update_50` is one setState (50 Text and 25 Visible writes);
/// `react_mount_unmount_50` mounts and unmounts the whole list.
const REACT: &str = r#"
local CorePackages = game:GetService("CorePackages")
local React = require(CorePackages.Packages.React)
local ReactRoblox = require(CorePackages.Packages.ReactRoblox)
local e = React.createElement
local function Row(props)
    return e("TextLabel", {
        Size = UDim2.new(1, 0, 0, 20),
        Position = UDim2.fromOffset(0, props.i * 20),
        Text = props.text,
        Visible = props.visible,
        BackgroundTransparency = 1,
        LayoutOrder = props.i,
    })
end
local function rows(n)
    local kids = {}
    for i = 1, 50 do kids["r" .. i] = e(Row, {i = i, text = "item " .. i .. " " .. n, visible = (i + n) % 2 == 0}) end
    return e("Frame", {Size = UDim2.fromScale(1, 1)}, kids)
end
local set
local function List()
    local n, setN = React.useState(0)
    set = setN
    return rows(n)
end
local function Static() return rows(0) end
local function holder(name)
    local sg = Instance.new("ScreenGui")
    sg.Name = name
    sg.Parent = game:GetService("StarterGui")
    return sg
end
local root = ReactRoblox.createLegacyRoot(holder("ReactList"))
root:render(e(List))
local other = holder("ReactMount")
local tick = 0
local c = {}
c.react_update_50 = function(n) for _ = 1, n do tick += 1 set(tick) end end
c.react_mount_unmount_50 = function(n)
    for _ = 1, n do
        local r = ReactRoblox.createLegacyRoot(other)
        r:render(e(Static))
        r:unmount()
    end
end
return c
"#;

/// The REACT cases at CoreScript identity in a Runtime holding Studio's
/// data model patch; None (skipped) without a Studio install.
fn react_cases(filter: &str, report: &mut dyn FnMut(&str, (f64, f64))) {
    if !["react_update_50", "react_mount_unmount_50"].iter().any(|n| n.contains(filter)) {
        return;
    }
    let Some(path) = rustudio_core::core_scripts::patch_path() else {
        println!("react_*: skipped (no Studio data model patch)");
        return;
    };
    let mut doc = Document::new_place();
    let installed = rustudio_core::core_scripts::install_cached(&mut doc, &path).unwrap().0;
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(doc, RunMode::Run));
    rt.bind_globals().unwrap();
    crate::runtime::world(&rt.lua).unwrap().core_scripts = installed;
    let core = crate::runtime::security::CORE;
    let cases = crate::runtime::security::with_main_identity(&rt.lua, core, || load(&rt, REACT));
    rt.dispatch();
    for name in ["react_update_50", "react_mount_unmount_50"] {
        if !name.contains(filter) {
            continue;
        }
        let f: Function = cases.get(name).unwrap();
        let r = crate::runtime::security::with_main_identity(&rt.lua, core, || {
            measure(
                |n| {
                    f.call::<()>(n).unwrap();
                    rt.dispatch();
                },
                1,
            )
        });
        report(name, r);
    }
    let out = rt.leave().output;
    assert!(out.iter().all(|(l, _)| *l != rustudio_core::log::Level::Error), "react: {out:?}");
}

#[test]
#[ignore]
fn luau_bench() {
    let filter = std::env::var("RUSTUDIO_LUAU_BENCH_FILTER").unwrap_or_default();
    let mut rows: Vec<(String, f64, f64)> = Vec::new();
    let mut report = |name: &str, (ns, ins): (f64, f64)| {
        println!("{name:<32} {ns:>10.1} ns/op {ins:>10.0} instr/op");
        rows.push((name.to_string(), ns, ins));
    };

    let rt = fresh();
    load(&rt, &format!("{SETUP} return {{}}"));
    // (The terrain SETUP filled is saved, as a place's terrain is.)
    rt.step(1.0 / 60.0);
    for src in [CASES, NATIVE] {
        let cases = load(&rt, src);
        let mut list: Vec<(String, Function)> = cases.pairs::<String, Function>().map(Result::unwrap).collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, f) in list {
            if !name.contains(&filter) {
                continue;
            }
            report(&name, measure(|n| f.call::<()>(n).unwrap(), 1));
            rt.dispatch();
        }
    }
    let out = rt.leave().output;
    assert!(out.iter().all(|(l, _)| *l != rustudio_core::log::Level::Error), "{out:?}");

    for (name, setup, per) in SCHED {
        if !name.contains(&filter) {
            continue;
        }
        let rt = fresh();
        load(&rt, &format!("{SETUP} return {{}}"));
        let t = load(&rt, setup);
        let frame: Option<Function> = t.get("frame").ok();
        let rs = rt.lua.load("return game:GetService('RunService')").call::<Value>(()).unwrap();
        let rs = crate::runtime::opt_inst(&rs).unwrap();
        let event = name.split('_').next().map(|e| match e {
            "heartbeat" => "Heartbeat",
            "renderstepped" => "RenderStepped",
            _ => "",
        });
        report(
            name,
            measure(
                |n| {
                    for _ in 0..n {
                        if let Some(f) = &frame {
                            f.call::<()>(()).unwrap();
                        }
                        match event {
                            Some(e) if !e.is_empty() => {
                                rt.fire(rs, e, vec![Value::Number(1.0 / 60.0)]);
                                rt.dispatch();
                            }
                            _ if name.starts_with("task_wait") => rt.step(1.0 / 60.0),
                            _ => rt.dispatch(),
                        }
                    }
                },
                *per,
            ),
        );
        let out = rt.leave().output;
        assert!(out.iter().all(|(l, _)| *l != rustudio_core::log::Level::Error), "{name}: {out:?}");
    }
    react_cases(&filter, &mut report);

    if let Ok(path) = std::env::var("RUSTUDIO_LUAU_BENCH_OUT") {
        let json: serde_json::Map<String, serde_json::Value> = rows
            .iter()
            .map(|(n, ns, i)| (n.clone(), serde_json::json!({"ns": (ns * 10.0).round() / 10.0, "instr": i.round()})))
            .collect();
        std::fs::write(path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
    }
}
