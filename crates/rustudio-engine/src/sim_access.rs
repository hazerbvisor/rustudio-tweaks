//! What a BindToSimulation / BindToAnimation callback may touch under
//! fixed simulation (Roblox's docs: only "Simulation Access" members).
//!
//! The rule, measured in Studio 0.749 (46 operations, no
//! exception):
//!
//! - Property reads always pass.
//! - Property writes pass when the property has SimulationAccess
//!   (api-dump.json), or when the instance is not in the DataModel yet (a
//!   new one before it is parented); otherwise `Writing to {Class}.{Property}
//!   is not allowed for simulation callbacks on Instances in the DataModel`,
//!   {Class} being the class that declares the property. A Parent write to
//!   an instance in the DataModel is one of these, even to the same parent.
//! - Method calls pass when the method has SimulationAccess or its
//!   api-dump ThreadSafety is Safe (GetPlayers, IsA, FindFirstChildOfClass,
//!   GetTagged, IsServer); otherwise `Function {Class}.{Method} is not
//!   allowed for simulation callbacks`. The ThreadSafety part is inferred:
//!   every member measured fits it.
//!
//! "Inside a callback" is the thread-local flag `Runtime::sim_binds` sets
//! around the callbacks (`runtime::in_simulation`): a `task.spawn` thread
//! started there runs inside it and is checked; a `task.defer` thread and
//! the rest of a callback that yielded run later and are not (measured in Studio 0.749). The
//! member's flags are worked out once per class and member
//! (`runtime_routes.rs` `Route::sim_write` / `sim_call`); rustudio's own
//! Lua acting for a script (`security::internal`) is never blamed. A class
//! or member the dump doesn't have, or no dump, is allowed.

use super::*;

/// Whether a simulation callback is running on this thread.
pub use super::in_simulation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Call,
}

/// A member a simulation callback may not use: its declaring class and its
/// name, as the dump spells them (for the message).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deny {
    pub class: &'static str,
    pub member: &'static str,
}

pub mod msg {
    /// Studio 0.749's message for a method without simulation access (measured in Studio 0.749).
    pub fn call_denied(decl_class: &str, method: &str) -> String {
        format!("Function {decl_class}.{method} is not allowed for simulation callbacks")
    }

    /// Studio 0.749's message for a property write without simulation
    /// access on an instance in the DataModel.
    pub fn write_denied(decl_class: &str, prop: &str) -> String {
        format!("Writing to {decl_class}.{prop} is not allowed for simulation callbacks on Instances in the DataModel")
    }

    /// Studio's message for a property write without simulation access on a
    /// non-Instance object.
    #[allow(dead_code)]
    pub fn write_denied_non_instance(decl_class: &str, prop: &str) -> String {
        format!("Writing to {decl_class}.{prop} is not allowed for simulation callbacks")
    }
}

/// Whether writing `name` (a property) on `class` is refused inside a
/// callback, and to whom it is attributed. None: allowed, or not a
/// property the dump has.
pub fn deny_write(class: &str, name: &str) -> Option<Deny> {
    let (decl, member, m) = rustudio_core::api::get()?.lookup_entry(class, name)?;
    (m.kind == rustudio_core::api::Kind::Property && !m.simulation_access).then_some(Deny { class: decl, member })
}

/// Whether calling the method `name` of `class` is refused inside a
/// callback. None: allowed, or not a method the dump has.
pub fn deny_call(class: &str, name: &str) -> Option<Deny> {
    let (decl, member, m) = rustudio_core::api::get()?.lookup_entry(class, name)?;
    (m.kind == rustudio_core::api::Kind::Function
        && !m.simulation_access
        && m.thread_safety != rustudio_core::api::ThreadSafety::Safe)
        .then_some(Deny { class: decl, member })
}

/// Studio + : an unparented instance (not in the
/// DataModel) may take non-SimulationAccess writes inside a simulation
/// callback unconditionally on the server, and on the client ONLY if it is
/// tracked as a speculative stitched instance (pre-existing unparented client
/// instances created outside simulation callbacks are denied!).
fn unparented_writable(lua: &Lua, r: Ref) -> bool {
    let Ok(w) = world(lua) else { return false };
    let d = w.d();
    let root = d.dom.root_ref();
    if r == root || d.is_ancestor(root, r) {
        return false;
    }
    match w.side {
        Side::Server => true,
        Side::Client => !w.authority.server || w.stitch.is_speculative(r),
    }
}

/// A property write with the member's cached flags (`Route::sim_write`).
pub(crate) fn check_write(lua: &Lua, r: Ref, deny: Option<&Deny>) -> mlua::Result<()> {
    let Some(d) = deny else { return Ok(()) };
    if security::internal(lua) || unparented_writable(lua, r) {
        return Ok(());
    }
    Err(rt_err(msg::write_denied(d.class, d.member)))
}

/// A method call with the member's cached flags (`Route::sim_call`).
pub(crate) fn check_call(lua: &Lua, deny: Option<&Deny>) -> mlua::Result<()> {
    let Some(d) = deny else { return Ok(()) };
    if security::internal(lua) {
        return Ok(());
    }
    Err(rt_err(msg::call_denied(d.class, d.member)))
}

/// Ok unless a simulation callback is running and this access isn't
/// allowed there (the general form; the hot paths use the routes' cached
/// flags through `check_write` / `check_call`).
pub fn check(lua: &Lua, r: Ref, class: &str, member: &str, access: Access) -> mlua::Result<()> {
    if !in_simulation() {
        return Ok(());
    }
    match access {
        Access::Read => Ok(()),
        Access::Write => check_write(lua, r, deny_write(class, member).as_ref()),
        Access::Call => check_call(lua, deny_call(class, member).as_ref()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BindKind, RunMode, Runtime, World};
    use rustudio_core::doc::Document;

    /// A Server Authority server world with the fixed simulation on, a
    /// part "P" (anchored) and a HingeConstraint "H" in the Workspace.
    fn world() -> Runtime {
        let mut doc = Document::new_place();
        rustudio_core::authority::set_server(&mut doc);
        let rt = Runtime::new().unwrap();
        let mut w = World::new(doc, RunMode::Run);
        w.sim.fixed = true;
        rt.enter(w);
        rt.bind_globals().unwrap();
        script(&rt, r#"
            local p = Instance.new("Part") p.Name = "P" p.Anchored = true p.Parent = workspace
            local h = Instance.new("HingeConstraint") h.Name = "H" h.Parent = workspace
        "#);
        rt
    }

    /// Runs `code` as a place script (not rustudio's own Lua).
    fn script(rt: &Runtime, code: &str) {
        rt.lua.load(code).set_name("@ServerScriptService.Script").exec().unwrap();
        rt.dispatch();
    }

    /// Binds `body` (a function body; `R(label, fn)` records whether `fn`
    /// errors and its message) and runs one simulation frame.
    fn in_callback(rt: &Runtime, body: &str) -> String {
        script(rt, &format!(r#"
            _G.out = {{}}
            local function R(label, f)
                local ok, e = pcall(f)
                table.insert(_G.out, label .. "=" .. (if ok then "ok" else tostring(e)))
            end
            local once = false
            game:GetService("RunService"):BindToSimulation(function()
                if once then return end
                once = true
                {body}
            end, Enum.StepFrequency.Hz60)
        "#));
        rt.sim_binds(BindKind::Simulation, 0);
        rt.step(1.0 / 60.0);
        out(rt)
    }

    fn out(rt: &Runtime) -> String {
        rt.lua.load("return table.concat(_G.out, '; ')").eval::<String>().unwrap()
    }

    #[test]
    fn writes_without_simulation_access_error_in_a_callback() {
        let rt = world();
        let got = in_callback(&rt, r#"R("Color", function() workspace.P.Color = Color3.new(1, 0, 0) end)"#);
        assert_eq!(got, "Color=Writing to BasePart.Color is not allowed for simulation callbacks on Instances in the DataModel");
        script(&rt, "workspace.P.Color = Color3.new(1, 0, 0)"); // outside: fine
        rt.leave();
    }

    #[test]
    fn simulation_access_writes_pass() {
        let rt = world();
        let got = in_callback(&rt, r#"
            local p = workspace.P
            R("CFrame", function() p.CFrame = p.CFrame end)
            R("Anchored", function() p.Anchored = true end)
            R("SetAttribute", function() p:SetAttribute("a", 1) end)
            R("AngularVelocity", function() workspace.H.AngularVelocity = 3 end)
        "#);
        assert_eq!(got, "CFrame=ok; Anchored=ok; SetAttribute=ok; AngularVelocity=ok");
        rt.leave();
    }

    #[test]
    fn a_new_instance_takes_any_write_until_parented() {
        let rt = world();
        let got = in_callback(&rt, r#"
            local n = Instance.new("Part")
            R("Name", function() n.Name = "New" end)
            R("Size", function() n.Size = Vector3.one end)
            R("Parent", function() n.Parent = workspace end)
            R("Name after", function() n.Name = "Again" end)
        "#);
        assert_eq!(
            got,
            "Name=ok; Size=ok; Parent=ok; Name after=Writing to Instance.Name is not allowed for simulation callbacks on Instances in the DataModel"
        );
        rt.leave();
    }

    #[test]
    fn unsafe_methods_error() {
        let rt = world();
        let got = in_callback(&rt, r#"
            local p = workspace.P
            R("GetService", function() game:GetService("Lighting") end)
            R("WaitForChild", function() workspace:WaitForChild("P") end)
            R("AddTag", function() p:AddTag("x") end)
            R("ClearAllChildren", function() p:ClearAllChildren() end)
            R("Destroy", function() p:Destroy() end)
            R("Destroy as a value", function() local f = p.Destroy f(p) end)
        "#);
        let want = [
            "GetService=Function ServiceProvider.GetService is not allowed for simulation callbacks",
            "WaitForChild=Function Instance.WaitForChild is not allowed for simulation callbacks",
            "AddTag=Function Instance.AddTag is not allowed for simulation callbacks",
            "ClearAllChildren=Function Instance.ClearAllChildren is not allowed for simulation callbacks",
            "Destroy=Function Instance.Destroy is not allowed for simulation callbacks",
            "Destroy as a value=Function Instance.Destroy is not allowed for simulation callbacks",
        ];
        assert_eq!(got, want.join("; "));
        script(&rt, "assert(workspace:FindFirstChild('P') and not workspace.P:HasTag('x'))");
        rt.leave();
    }

    #[test]
    fn safe_methods_and_reads_pass() {
        let rt = world();
        script(&rt, r#"_G.RS = game:GetService("RunService") _G.CS = game:GetService("CollectionService")"#);
        let got = in_callback(&rt, r#"
            local p = workspace.P
            R("reads", function() local _ = p.Color, p.Name, p.Parent, p.Transparency, workspace.CurrentCamera end)
            R("IsServer", function() assert(_G.RS:IsServer() ~= nil) end)
            R("GetPlayers", function() game.Players:GetPlayers() end)
            R("IsA", function() assert(p:IsA("BasePart")) end)
            R("FindFirstChildOfClass", function() workspace:FindFirstChildOfClass("Terrain") end)
            R("FindFirstChild", function() assert(workspace:FindFirstChild("P")) end)
            R("GetTagged", function() _G.CS:GetTagged("x") end)
            R("Raycast", function() workspace:Raycast(Vector3.new(0, 50, 0), Vector3.new(0, -100, 0)) end)
            R("QueryDescendants", function() workspace:QueryDescendants("Part") end)
        "#);
        assert_eq!(
            got,
            "reads=ok; IsServer=ok; GetPlayers=ok; IsA=ok; FindFirstChildOfClass=ok; FindFirstChild=ok; GetTagged=ok; Raycast=ok; QueryDescendants=ok"
        );
        rt.leave();
    }

    #[test]
    fn reparenting_an_existing_instance_errors() {
        let rt = world();
        let got = in_callback(&rt, r#"
            R("same parent", function() workspace.P.Parent = workspace end)
            R("elsewhere", function() workspace.P.Parent = game.ReplicatedStorage end)
            R("Clone + parent", function() local c = workspace.P:Clone() c.Parent = workspace end)
        "#);
        let denied = "Writing to Instance.Parent is not allowed for simulation callbacks on Instances in the DataModel";
        assert_eq!(got, format!("same parent={denied}; elsewhere={denied}; Clone + parent=ok"));
        rt.leave();
    }

    /// On a Server Authority client a copy made by Clone inside a callback is
    /// speculative, so it takes any write until parented: a Humanoid's copy
    /// as well as a Part's (the engine's rule for every Clone; Roblox's
    /// Humanoid case not measured).
    #[test]
    fn a_humanoid_cloned_on_the_client_is_speculative() {
        let mut doc = Document::new_place();
        rustudio_core::authority::set_server(&mut doc);
        let rt = Runtime::new().unwrap();
        let mut w = World::new(doc, RunMode::Run);
        w.sim.fixed = true;
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        script(&rt, r#"
            local p = Instance.new("Part") p.Name = "P" p.Anchored = true p.Parent = workspace
            local m = Instance.new("Model") m.Name = "M" m.Parent = workspace
            Instance.new("Humanoid").Parent = m
        "#);
        let got = in_callback(&rt, r#"
            R("Humanoid", function() local c = workspace.M.Humanoid:Clone() c.Name = "Copy" end)
            R("Part", function() local c = workspace.P:Clone() c.Name = "Copy" end)
        "#);
        assert_eq!(got, "Humanoid=ok; Part=ok");
        rt.leave();
    }

    /// A Humanoid copy that resimulation recycles (the rolled-back
    /// speculative one, same Ref) starts like a fresh Clone: none of the
    /// discarded prediction's SetStateEnabled or ChangeState carries over.
    #[test]
    fn a_recycled_humanoid_clone_starts_fresh() {
        let mut doc = Document::new_place();
        rustudio_core::authority::set_server(&mut doc);
        let rt = Runtime::new().unwrap();
        let mut w = World::new(doc, RunMode::Run);
        w.sim.fixed = true;
        w.side = crate::runtime::Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        script(&rt, r#"
            local m = Instance.new("Model") m.Name = "M" m.Parent = workspace
            local h = Instance.new("Humanoid") h.EvaluateStateMachine = false h.Parent = m
            _G.copies = {}
            game:GetService("RunService"):BindToSimulation(function()
                table.insert(_G.copies, workspace.M.Humanoid:Clone())
            end, Enum.StepFrequency.Hz60)
        "#);
        rt.sim_binds(BindKind::Simulation, 5);
        script(&rt, r#"
            local c = _G.copies[1]
            c:SetStateEnabled(Enum.HumanoidStateType.Jumping, false)
            c:ChangeState(Enum.HumanoidStateType.Running)
            assert(not c:GetStateEnabled(Enum.HumanoidStateType.Jumping) and c:GetState() == Enum.HumanoidStateType.Running)
        "#);
        let gone = rt.world_mut().unwrap().stitch.rollback_to(5);
        assert_eq!(gone.len(), 1);
        rt.sim_binds(BindKind::Simulation, 5);
        script(&rt, r#"
            local old, c = _G.copies[1], _G.copies[2]
            assert(c == old, "not recycled")
            local fresh = workspace.M.Humanoid:Clone()
            local J = Enum.HumanoidStateType.Jumping
            assert(c:GetStateEnabled(J) == fresh:GetStateEnabled(J), "GetStateEnabled(Jumping) kept: " .. tostring(c:GetStateEnabled(J)))
            assert(c:GetState() == fresh:GetState(), "GetState kept: " .. tostring(c:GetState()))
        "#);
        rt.leave();
    }

    /// Studio 0.749: a callback may yield (the rest runs later, unchecked); a
    /// task.spawn thread runs inside it and is checked, a task.defer thread
    /// runs later and isn't.
    #[test]
    fn yields_spawned_and_deferred_threads() {
        let rt = world();
        let got = in_callback(&rt, r#"
            local p = workspace.P
            task.spawn(function() R("spawn", function() p.Color = Color3.new(0, 1, 0) end) end)
            task.defer(function() R("defer", function() p.Color = Color3.new(0, 0, 1) end) end)
            R("before wait", function() p.Name = "Q" end)
            task.wait()
            R("after wait", function() p.Name = "Q" end)
        "#);
        rt.step(1.0 / 60.0);
        let got = format!("{got} | {}", out(&rt));
        assert!(got.contains("spawn=Writing to BasePart.Color"), "{got}");
        assert!(got.contains("before wait=Writing to Instance.Name"), "{got}");
        assert!(got.contains("defer=ok"), "{got}");
        assert!(got.contains("after wait=ok"), "{got}");
        rt.leave();
    }

    /// Outside a callback nothing is checked, and the flag is off again
    /// after one (an erroring callback included).
    #[test]
    fn the_flag_is_only_set_inside() {
        let rt = world();
        script(&rt, r#"
            game:GetService("RunService"):BindToSimulation(function() error("boom") end, Enum.StepFrequency.Hz60)
        "#);
        rt.sim_binds(BindKind::Simulation, 0);
        assert!(!super::in_simulation());
        script(&rt, "workspace.P.Name = 'Free'; game:GetService('Lighting')");
        rt.leave();
    }
}
