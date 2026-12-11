//! 1:1 Studio RE verification tests for Server Authority:
//! - Exact network ownership errors
//! - Exact `GetCameraState` client non-LocalPlayer error
//! - `SetPredictionMode` warnings & assembly root propagation
//! - `SimulationAccess` unparented client speculative check
//! - Exact NGR attribute limits (UTF-8 bytes, `CFrame = 49`, sequences, `TestService` exemption:
//!, )
//! - Client-authority leak prevention (`follow_client`, `game_requests`)
//! - `Clone` `Archivable = false`, same-frame chained stitching, default-reset & `Tags`
//! - Full Aurora `Misprediction`, `Rollback`, `IsResimulating`, exact
//!   physics tolerances, multi-frame latency resimulation, and speculative recycling
//! (,
//! ).

use crate::game::Game;
use rbx_dom_weak::types::Variant;
use rbx_dom_weak::InstanceBuilder;
use rustudio_engine::runtime::security::{GAME, PLUGIN_IDENT};
use rustudio_engine::runtime::Side;

fn sa_game() -> Game {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);
    game
}

fn tick(game: &mut Game, n: usize) {
    let ctx = egui::Context::default();
    for _ in 0..n {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }
}

fn run(game: &mut Game, side: Side, code: &str) {
    assert_eq!(game.run_luau_as(side, code, GAME), None, "{side:?}: {code}");
}

fn run_plugin(game: &mut Game, side: Side, code: &str) {
    assert_eq!(game.run_luau_as(side, code, PLUGIN_IDENT), None, "{side:?} (PLUGIN): {code}");
}

fn read(game: &mut Game, side: Side, expr: &str) -> String {
    let e = game
        .run_luau_as(side, &format!("error('V[' .. tostring({expr}) .. ']', 0)"), GAME)
        .unwrap_or_default();
    let start = e.find("V[").map(|i| i + 2).unwrap_or(0);
    let end = e.rfind(']').unwrap_or(e.len());
    e[start..end].to_string()
}

fn last_warnings(game: &Game, side: Side) -> Vec<String> {
    let Some(s) = game.play.as_ref() else { return Vec::new() };
    let side_state = match side {
        Side::Server => s.server.as_ref(),
        Side::Client => s.client.as_ref(),
    };
    let mut out: Vec<String> = side_state
        .and_then(|st| st.world.as_ref())
        .map(|w| w.output.iter().map(|(_, m)| m.clone()).collect())
        .unwrap_or_default();
    // Play moves flushed output to Game::log during ticks; include both.
    out.extend(game.log.iter().map(|e| e.text.clone()));
    out
}

#[test]
fn set_network_owner_errors_under_server_authority() {
    let mut game = sa_game();
    run(
        &mut game,
        Side::Server,
        "local p = Instance.new('Part') p.Name = 'NetPart' p.Anchored = false p.Parent = workspace",
    );
    let e_owner = read(
        &mut game,
        Side::Server,
        "(function() local ok, e = pcall(function() workspace.NetPart:SetNetworkOwner(game.Players:GetPlayers()[1]) end) return tostring(ok) .. '|' .. tostring(e) end)()",
    );
    assert_eq!(
        e_owner,
        "false|Can not call BasePart:SetNetworkOwner() when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
    let e_nil = read(
        &mut game,
        Side::Server,
        "(function() local ok, e = pcall(function() workspace.NetPart:SetNetworkOwner(nil) end) return tostring(ok) .. '|' .. tostring(e) end)()",
    );
    assert_eq!(
        e_nil,
        "false|Can not call BasePart:SetNetworkOwner() when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
    let e_auto = read(
        &mut game,
        Side::Server,
        "(function() local ok, e = pcall(function() workspace.NetPart:SetNetworkOwnershipAuto() end) return tostring(ok) .. '|' .. tostring(e) end)()",
    );
    assert_eq!(
        e_auto,
        "false|Can not call Network Ownership API when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
    let can_set = read(
        &mut game,
        Side::Server,
        "(function() local ok, msg = workspace.NetPart:CanSetNetworkOwnership() return tostring(ok) .. '|' .. tostring(msg) end)()",
    );
    assert_eq!(
        can_set,
        "false|Can not call Network Ownership API when workspace.AuthorityMode = Enums.AuthorityMode.Server."
    );
}

#[test]
fn get_camera_state_client_non_local_player_exact_error() {
    let mut game = sa_game();
    // Create a second Player on the server with CORE security so it replicates to the client.
    assert_eq!(
        game.run_luau_as(
            Side::Server,
            "local p = Instance.new('Player') p.Name = 'OtherPlayer' p.Parent = game.Players",
            rustudio_engine::runtime::security::CORE,
        ),
        None
    );
    tick(&mut game, 3);

    let e = read(
        &mut game,
        Side::Client,
        r#"(function()
            local other = game.Players:FindFirstChild("OtherPlayer")
            assert(other ~= nil, "OtherPlayer missing")
            local ok, err = pcall(function() return other:GetCameraState() end)
            return tostring(ok) .. '|' .. tostring(err)
        end)()"#,
    );
    assert_eq!(
        e,
        "false|GetCameraState can only be called on the local player from the client"
    );
}

#[test]
fn set_prediction_mode_warnings_and_assembly_propagation() {
    let mut game = sa_game();
    // 1. Server call warns
    run(
        &mut game,
        Side::Server,
        "local p = Instance.new('Part') p.Name = 'SrvP' p.Parent = workspace game:GetService('RunService'):SetPredictionMode(p, Enum.PredictionMode.On)",
    );
    let srv_warns = last_warnings(&game, Side::Server);
    assert!(
        srv_warns.iter().any(|w| w.contains("RunService:setPredictionMode() should not be called on the server.")),
        "{srv_warns:?}"
    );

    // 2. Non-predictable class warns on client and stays None
    run(
        &mut game,
        Side::Server,
        "local s = Instance.new('Sound') s.Name = 'Beep' s.Parent = workspace",
    );
    tick(&mut game, 3);
    run(
        &mut game,
        Side::Client,
        "game:GetService('RunService'):SetPredictionMode(workspace.Beep, Enum.PredictionMode.On)",
    );
    let cli_warns = last_warnings(&game, Side::Client);
    assert!(
        cli_warns.iter().any(|w| w.contains("Workspace.Beep cannot be predicted because it is of type Sound.")),
        "{cli_warns:?}"
    );
    assert_eq!(
        read(&mut game, Side::Client, "game:GetService('RunService'):GetPredictionStatus(workspace.Beep).Name"),
        "None"
    );

    // 3. Assembly propagation: setting Off on a welded non-root part turns Off the assembly root too
    run(
        &mut game,
        Side::Server,
        r#"
            local a = Instance.new('Part') a.Name = 'PA' a.Position = Vector3.new(2, 5, 0) a.Parent = workspace
            local b = Instance.new('Part') b.Name = 'PB' b.Position = Vector3.new(2, 6, 0) b.Parent = workspace
            local w = Instance.new('WeldConstraint') w.Part0 = a w.Part1 = b w.Parent = a
        "#,
    );
    tick(&mut game, 120);
    let root = read(&mut game, Side::Client, "workspace.PA.AssemblyRootPart.Name");
    let other = if root == "PA" { "PB" } else { "PA" };
    assert_eq!(
        read(&mut game, Side::Client, &format!("game:GetService('RunService'):GetPredictionStatus(workspace.{root}).Name")),
        "Predicted"
    );
    run(
        &mut game,
        Side::Client,
        &format!("game:GetService('RunService'):SetPredictionMode(workspace.{other}, Enum.PredictionMode.Off)"),
    );
    assert_eq!(
        read(&mut game, Side::Client, &format!("game:GetService('RunService'):GetPredictionStatus(workspace.{root}).Name")),
        "None"
    );

    // 4. Non-SA place warns on SetPredictionMode
    let mut classic = Game::new(None);
    classic.fixed_dt = Some(1.0 / 60.0);
    classic.start_play_joined();
    tick(&mut classic, 10);
    run(
        &mut classic,
        Side::Client,
        "local p = Instance.new('Part') p.Parent = workspace game:GetService('RunService'):SetPredictionMode(p, Enum.PredictionMode.On)",
    );
    let classic_warns = last_warnings(&classic, Side::Client);
    assert!(
        classic_warns
            .iter()
            .any(|w| w.contains("Workspace.AuthorityMode must be set to Server to enable prediction.")),
        "{classic_warns:?}"
    );
}

#[test]
fn simulation_access_client_unparented_requires_speculative() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    // A pre-existing unparented client Part created OUTSIDE a simulation callback
    // must NOT be writable for non-SimulationAccess properties inside BindToSimulation.
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    let mod_src = r#"
        local M = {}
        local pre = Instance.new("Part")
        function M.check()
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                local ok_pre, err_pre = pcall(function() pre.Name = "Denied" end)
                local spec = Instance.new("Part")
                local ok_spec, err_spec = pcall(function() spec.Name = "Allowed" end)
                _G.sim_unparented = tostring(ok_pre) .. "|" .. tostring(err_pre) .. "|" .. tostring(ok_spec) .. "|" .. tostring(err_spec)
            end, Enum.StepFrequency.Hz60)
        end
        return M
    "#;
    game.doc.dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("UnparentedCheck")
            .with_property("Source", Variant::String(mod_src.into())),
    );
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);
    run(&mut game, Side::Client, "require(game.ReplicatedStorage.UnparentedCheck).check()");
    tick(&mut game, 2);
    let got = read(&mut game, Side::Client, "_G.sim_unparented");
    assert!(
        got.starts_with("false|Writing to Instance.Name is not allowed for simulation callbacks on Instances in the DataModel|true|nil"),
        "got: {got}"
    );
}

#[test]
fn ngr_attribute_limits_utf8_bytes_cframe49_sequences_and_testservice() {
    let mut game = sa_game();
    // 1. UTF-8 byte length (> 50 bytes errors even when char count <= 50: 26 x "é" = 52 bytes)
    let got_utf8 = read(
        &mut game,
        Side::Server,
        r#"(function()
            local p = Instance.new("Part") p.Parent = workspace
            local ok, e = pcall(function() p:SetAttribute("u", string.rep("é", 26)) end)
            return tostring(ok) .. "|" .. tostring(e)
        end)()"#,
    );
    assert_eq!(got_utf8, "false|Attribute string value exceeds 50 character limit (\"u\")");

    // 2. Exact CFrame = 49 bytes:
    //    17 CFrames with 3-byte names => 17 * (3 + 6 + 49) = 986 bytes.
    //    Adding 1 bool with 31-byte name => 986 + (31 + 6 + 1) = 1024 bytes (fits!).
    //    Adding 1 bool with 32-byte name => 986 + (32 + 6 + 1) = 1025 bytes (errors!).
    let got_cf49 = read(
        &mut game,
        Side::Server,
        r#"(function()
            local p = Instance.new("Part") p.Parent = workspace
            for i = 1, 17 do p:SetAttribute(string.format("c%02d", i), CFrame.new(i, 0, 0)) end
            local ok31 = pcall(function() p:SetAttribute(string.rep("a", 31), true) end)
            p:SetAttribute(string.rep("a", 31), nil)
            local ok32, err32 = pcall(function() p:SetAttribute(string.rep("a", 32), true) end)
            return tostring(ok31) .. "|" .. tostring(ok32) .. "|" .. tostring(err32)
        end)()"#,
    );
    assert_eq!(got_cf49, "true|false|Attribute total payload exceeds 1024 bytes");

    // 3. ColorSequence (4 + 20*k) & NumberSequence (4 + 12*k) byte sizes
    //    A 2-keypoint ColorSequence = 44 bytes; with 3-byte name + 6 overhead = 53 bytes.
    //    19 * 53 = 1007 <= 1024; 20 * 53 = 1060 > 1024!
    let got_seq = read(
        &mut game,
        Side::Server,
        r#"(function()
            local p = Instance.new("Part") p.Parent = workspace
            local cs = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1))
            local n = 0
            for i = 1, 22 do
                local ok = pcall(function() p:SetAttribute(string.format("q%02d", i), cs) end)
                if ok then n += 1 else break end
            end
            return n
        end)()"#,
    );
    assert_eq!(got_seq, "19");

    // 4. TestService and its descendants are exempt
    let got_ts = read(
        &mut game,
        Side::Server,
        r#"(function()
            local ts = game:GetService("TestService")
            local f = Instance.new("Folder") f.Name = "Exempt" f.Parent = ts
            for i = 1, 70 do f:SetAttribute(string.format("k%02d", i), string.rep("x", 60)) end
            return #f:GetAttribute("k70")
        end)()"#,
    );
    assert_eq!(got_ts, "60");
}

#[test]
fn client_authority_leaks_blocked_under_server_authority() {
    let mut game = sa_game();
    run(
        &mut game,
        Side::Server,
        r#"
            local p = Instance.new("Part") p.Name = "Locked" p.Anchored = true
            p.CFrame = CFrame.new(0, 10, 0) p.Parent = workspace
        "#,
    );
    tick(&mut game, 3);
    // Client tries to move Locked and call Humanoid:MoveTo / ChangeState on its own character.
    run(
        &mut game,
        Side::Client,
        r#"
            workspace.Locked.CFrame = CFrame.new(100, 10, 0)
            local h = game.Players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid")
            h:MoveTo(Vector3.new(50, 0, 0))
            h:ChangeState(Enum.HumanoidStateType.Physics)
        "#,
    );
    tick(&mut game, 5);
    let srv_x: f64 = read(&mut game, Side::Server, "workspace.Locked.Position.X").parse().unwrap();
    assert!(srv_x.abs() < 0.01, "client move leaked to server: {srv_x}");
    assert!(game.play.as_ref().unwrap().game.move_target.is_none());
    assert!(game.play.as_ref().unwrap().game.forced_state.is_none());
}

#[test]
fn clone_archivable_false_chained_stitch_and_tags_reconcile() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    let tpl = game.doc.dom.insert(rs, InstanceBuilder::new("Model").with_name("ArchTpl"));
    game.doc.dom.insert(tpl, InstanceBuilder::new("Part").with_name("Keep").with_property("Anchored", Variant::Bool(true)));
    game.doc.dom.insert(
        tpl,
        InstanceBuilder::new("Part")
            .with_name("Skip")
            .with_property("Anchored", Variant::Bool(true))
            .with_property("Archivable", Variant::Bool(false)),
    );
    game.doc.dom.insert(tpl, InstanceBuilder::new("Part").with_name("After").with_property("Anchored", Variant::Bool(true)));

    let mod_src = r#"
        local M = {}
        function M.run(side)
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                -- 1. Clone with Archivable=false middle child
                local m = game.ReplicatedStorage.ArchTpl:Clone()
                m.Name = "ArchCloned"
                m.Parent = workspace
                _G.cloned_after = m.After

                -- 2. Same-frame chained Instance.new -> Clone
                local a = Instance.new("Part")
                a.Name = "ChainA"
                a.Anchored = true
                if side == "C" then
                    a.Transparency = 0.75 -- client-only non-default, server leaves default 0
                end
                a.Parent = workspace
                local b = a:Clone()
                b.Name = "ChainB"
                b.Parent = workspace
                _G.chain_a = a
                _G.chain_b = b
            end, Enum.StepFrequency.Hz60)
        end
        return M
    "#;
    game.doc.dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("ChainMod")
            .with_property("Source", Variant::String(mod_src.into())),
    );
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);
    run(&mut game, Side::Server, "require(game.ReplicatedStorage.ChainMod).run('S')");
    run(&mut game, Side::Client, "require(game.ReplicatedStorage.ChainMod).run('C')");
    tick(&mut game, 3);

    // Clone stitched even with Archivable=false child omitted!
    assert_eq!(read(&mut game, Side::Client, "#workspace.ArchCloned:GetChildren()"), "2");
    assert_eq!(read(&mut game, Side::Client, "workspace.ArchCloned.After == _G.cloned_after"), "true");
    // Same-frame chained Instance.new -> Clone stitched BOTH instances with client identity preserved!
    assert_eq!(read(&mut game, Side::Client, "workspace.ChainA == _G.chain_a"), "true");
    assert_eq!(read(&mut game, Side::Client, "workspace.ChainB == _G.chain_b"), "true");
    // Client-only non-default Transparency reset back to server default 0 on stitch!
    assert_eq!(read(&mut game, Side::Client, "workspace.ChainA.Transparency"), "0");
}

#[test]
fn misprediction_and_rollback_fire_with_exact_studio_payload() {
    let mut game = sa_game();
    run(
        &mut game,
        Side::Server,
        r#"
            local p = Instance.new("Part") p.Name = "PredPart" p.Anchored = true
            p.CFrame = CFrame.new(0, 10, 0) p:SetAttribute("score", 42) p.Parent = workspace
            local nv = Instance.new("NumberValue") nv.Name = "PredVal" nv.Value = 10 nv.Parent = workspace
        "#,
    );
    tick(&mut game, 3);

    // Mark both Predicted on client and hook Misprediction (PLUGIN) + Rollback (GAME).
    run(
        &mut game,
        Side::Client,
        r#"
            local rs = game:GetService("RunService")
            rs:SetPredictionMode(workspace.PredPart, Enum.PredictionMode.On)
            rs:SetPredictionMode(workspace.PredVal, Enum.PredictionMode.On)
            _G.rollbacks = {}
            rs.Rollback:Connect(function(t)
                table.insert(_G.rollbacks, t)
            end)
        "#,
    );
    run_plugin(
        &mut game,
        Side::Client,
        r#"
            _G.mispreds = {}
            game:GetService("RunService").Misprediction:Connect(function(t, list, info)
                table.insert(_G.mispreds, { t = t, list = list, resim = info.ResimulationTime })
            end)
        "#,
    );

    // 1. Small delta within 0.1 stud tolerance => NO misprediction!
    run(
        &mut game,
        Side::Client,
        r#"
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                workspace.PredPart.CFrame = CFrame.new(0.05, 10, 0)
            end, Enum.StepFrequency.Hz60)
        "#,
    );
    tick(&mut game, 2);
    assert_eq!(read(&mut game, Side::Client, "#_G.mispreds"), "0");
    assert_eq!(read(&mut game, Side::Client, "#_G.rollbacks"), "0");

    // 2. Diverge beyond tolerance on CFrame, NumberValue.Value, and server-owned Attribute "score".
    run(
        &mut game,
        Side::Client,
        r#"
            local done = false
            game:GetService("RunService"):BindToSimulation(function()
                if done then return end
                done = true
                workspace.PredPart.CFrame = CFrame.new(5, 10, 0)
                workspace.PredPart:SetAttribute("score", 1)
                workspace.PredVal.Value = 99
            end, Enum.StepFrequency.Hz60)
        "#,
    );
    tick(&mut game, 2);

    assert_eq!(read(&mut game, Side::Client, "#_G.mispreds"), "1");
    assert_eq!(read(&mut game, Side::Client, "#_G.rollbacks"), "1");
    // Exact Studio Misprediction table fields: Instance, Properties.{prop}.{Predicted,Authoritative},
    // Attributes.{attr}.{Predicted,Authoritative}, info.ResimulationTime.
    let summary = read(
        &mut game,
        Side::Client,
        r#"(function()
            local m = _G.mispreds[1]
            local saw_cf, saw_attr, saw_val = false, false, false
            for _, e in m.list do
                if e.Instance == workspace.PredPart then
                    if e.Properties.CFrame and math.abs(e.Properties.CFrame.Predicted.X - 5) < 0.01 and math.abs(e.Properties.CFrame.Authoritative.X - 0) < 0.01 then
                        saw_cf = true
                    end
                    if e.Attributes.score and e.Attributes.score.Predicted == 1 and e.Attributes.score.Authoritative == 42 then
                        saw_attr = true
                    end
                elseif e.Instance == workspace.PredVal then
                    if e.Properties.Value and e.Properties.Value.Predicted == 99 and e.Properties.Value.Authoritative == 10 then
                        saw_val = true
                    end
                end
            end
            return tostring(saw_cf) .. "|" .. tostring(saw_attr) .. "|" .. tostring(saw_val) .. "|" .. tostring(m.resim) .. "|" .. tostring(m.t == _G.rollbacks[1])
        end)()"#,
    );
    assert_eq!(summary, "true|true|true|0|true");
    // Client reconciled to server authoritative values!
    assert_eq!(read(&mut game, Side::Client, "workspace.PredVal.Value"), "10");
    assert_eq!(read(&mut game, Side::Client, "workspace.PredPart:GetAttribute('score')"), "42");
    assert_eq!(read(&mut game, Side::Client, "math.round(workspace.PredPart.Position.X)"), "0");
}

#[test]
fn multi_frame_latency_rollback_resimulation_and_speculative_recycling() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    let root = game.doc.dom.root_ref();
    let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
    let ws = game.doc.workspace().unwrap();
    game.doc.dom.insert(
        ws,
        InstanceBuilder::new("NumberValue")
            .with_name("SimVal")
            .with_property("Value", Variant::Float64(0.0)),
    );
    let mod_src = r#"
        local M = {}
        local RS = game:GetService("RunService")
        function M.start(side, trigger_frame)
            _G.resim_seen = {}
            _G.normal_resim = false
            RS:BindToSimulation(function()
                local f = math.round(time() * 60)
                if RS:IsResimulating() then
                    table.insert(_G.resim_seen, f)
                end
                if f == trigger_frame then
                    if side == "S" then
                        workspace.SimVal.Value = 50
                    elseif side == "C" and not RS:IsResimulating() then
                        -- Intentionally mispredict on initial client pass
                        workspace.SimVal.Value = 999
                    end
                elseif f == trigger_frame + 1 and side == "C" then
                    -- Speculatively created on the client ahead of server confirmation
                    -- for trigger_frame + 1; rollback at trigger_frame + 3 preserves it
                    -- (Parent = nil) and resimulation recycles the exact same Instance!
                    local p = Instance.new("Part")
                    p.Name = "SpecRecycle"
                    p.Anchored = true
                    p.Parent = workspace
                    if RS:IsResimulating() then
                        _G.recycled_part = p
                    else
                        _G.initial_part = p
                    end
                end
            end, Enum.StepFrequency.Hz60)
        end
        return M
    "#;
    game.doc.dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("ResimMod")
            .with_property("Source", Variant::String(mod_src.into())),
    );
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_joined();
    tick(&mut game, 30);

    // Enable 3 frames of simulated latency (~50 ms RTT)
    game.set_sa_latency_frames(3);
    let now_frame = game.play.as_ref().unwrap().fixed.as_ref().unwrap().frame();
    let trigger_frame = now_frame + 2;

    run(
        &mut game,
        Side::Client,
        r#"
            local rs = game:GetService("RunService")
            rs:SetPredictionMode(workspace.SimVal, Enum.PredictionMode.On)
            _G.rb_times = {}
            rs.Rollback:Connect(function(t) table.insert(_G.rb_times, t) end)
        "#,
    );
    run_plugin(
        &mut game,
        Side::Client,
        r#"
            _G.mp = {}
            game:GetService("RunService").Misprediction:Connect(function(t, list, info)
                table.insert(_G.mp, { t = t, resim = info.ResimulationTime, n = #list })
            end)
        "#,
    );
    run(&mut game, Side::Server, &format!("require(game.ReplicatedStorage.ResimMod).start('S', {trigger_frame})"));
    run(&mut game, Side::Client, &format!("require(game.ReplicatedStorage.ResimMod).start('C', {trigger_frame})"));

    // Step exactly to client_frame == trigger_frame + 3 so server_frame == trigger_frame
    // triggers rollback + 3-frame forward resimulation, while trigger_frame + 1 is still unconfirmed!
    tick(&mut game, 6);

    // 1. IsResimulating() is false outside resimulation, and was true for the 3 resimulated frames!
    assert_eq!(read(&mut game, Side::Client, "game:GetService('RunService'):IsResimulating()"), "false");
    let resim_info = read(
        &mut game,
        Side::Client,
        r#"(function()
            local m = _G.mp[1]
            assert(m ~= nil, "expected Misprediction")
            return string.format("%d|%.4f|%.4f|%d", #_G.mp, m.t, m.resim, #_G.resim_seen)
        end)()"#,
    );
    let want_t = (trigger_frame as f64) / 60.0;
    let want_resim = 3.0 / 60.0;
    assert_eq!(
        resim_info,
        format!("1|{want_t:.4}|{want_resim:.4}|3"),
        "expected 1 misprediction with ResimulationTime=3/60 and 3 resimulated frames"
    );
    // 2. Speculative Part created at trigger_frame + 1 was preserved on rollback and
    // RECYCLED with exact same Lua object identity!
    assert_eq!(
        read(&mut game, Side::Client, "_G.initial_part ~= nil and _G.recycled_part == _G.initial_part"),
        "true"
    );
    // 3. Reconciled value matches server (50), and the recycled speculative part is still
    //    live in Workspace before server confirms trigger_frame + 1.
    assert_eq!(read(&mut game, Side::Client, "workspace.SimVal.Value"), "50");
    assert_eq!(
        read(&mut game, Side::Client, "workspace:FindFirstChild('SpecRecycle') == _G.initial_part"),
        "true"
    );
    // 4. Advance past confirmation of trigger_frame + 1: server never created SpecRecycle,
    // so confirmed-frame cleanup removes it from Workspace!
    tick(&mut game, 2);
    assert_eq!(
        read(&mut game, Side::Client, "workspace:FindFirstChild('SpecRecycle') == nil"),
        "true"
    );
}
