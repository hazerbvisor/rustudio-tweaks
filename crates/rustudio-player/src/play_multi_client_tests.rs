//! End-to-end multi-client ("Server & Clients") integration tests covering
//! both classic Play and Server Authority (`Workspace.AuthorityMode = Server`).

use rbx_dom_weak::InstanceBuilder;
use rustudio_engine::runtime::Side;

use crate::game::Game;

fn tick(game: &mut Game, n: usize) {
    let ctx = egui::Context::default();
    for _ in 0..n {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }
}

fn eval_server(game: &mut Game, expr: &str) -> String {
    let code = format!("error('RES[' .. tostring({expr}) .. ']', 0)");
    let err = game.run_luau(Side::Server, &code).unwrap_or_default();
    err.split("RES[")
        .nth(1)
        .and_then(|s| s.rsplit_once(']').map(|(inner, _)| inner.to_string()))
        .unwrap_or(err)
}

fn eval_client(game: &mut Game, idx: usize, expr: &str) -> String {
    let code = format!("error('RES[' .. tostring({expr}) .. ']', 0)");
    let err = game.run_luau_client(idx, &code).unwrap_or_default();
    err.split("RES[")
        .nth(1)
        .and_then(|s| s.rsplit_once(']').map(|(inner, _)| inner.to_string()))
        .unwrap_or(err)
}

/// 3 clients join: distinct Player1..Player3 identities (`UserId -1..-3`),
/// each client has its own `Players.LocalPlayer`, sees all 3 players, and all
/// 3 characters spawn at non-overlapping positions.
#[test]
fn multi_client_join_identities_and_characters() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(3);
    tick(&mut game, 12);

    assert_eq!(game.play.as_ref().unwrap().client_count, 3);
    assert!(game.play.as_ref().unwrap().multi_client);

    let srv_players = eval_server(
        &mut game,
        r#"(function()
            local ps = game:GetService("Players"):GetPlayers()
            table.sort(ps, function(a, b) return a.Name < b.Name end)
            local out = {}
            for _, p in ps do
                table.insert(out, p.Name .. ":" .. tostring(p.UserId) .. ":" .. tostring(p.Character ~= nil))
            end
            return table.concat(out, ",")
        end)()"#,
    );
    assert_eq!(srv_players, "Player1:-1:true,Player2:-2:true,Player3:-3:true");

    for idx in 0..3 {
        let expected_name = format!("Player{}", idx + 1);
        let expected_uid = -(idx as i64 + 1);
        let lp = eval_client(
            &mut game,
            idx,
            r#"game:GetService("Players").LocalPlayer.Name .. ":" .. tostring(game:GetService("Players").LocalPlayer.UserId) .. ":" .. tostring(#game:GetService("Players"):GetPlayers())"#,
        );
        assert_eq!(lp, format!("{expected_name}:{expected_uid}:3"));
    }

    // Characters should not spawn on top of each other.
    let xs = eval_server(
        &mut game,
        r#"(function()
            local ps = game:GetService("Players")
            local p1 = ps.Player1.Character.HumanoidRootPart.Position
            local p2 = ps.Player2.Character.HumanoidRootPart.Position
            local p3 = ps.Player3.Character.HumanoidRootPart.Position
            return tostring((p1 - p2).Magnitude > 2) .. "|" .. tostring((p2 - p3).Magnitude > 2) .. "|" .. tostring((p1 - p3).Magnitude > 2)
        end)()"#,
    );
    assert_eq!(xs, "true|true|true");
}

/// FireClient routes ONLY to the target player, FireAllClients broadcasts to
/// every client, and FireServer passes the exact sending Player to OnServerEvent.
#[test]
fn multi_client_remote_event_routing() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    let root = game.doc.dom.root_ref();
    let rs = game
        .doc
        .find_child(root, "ReplicatedStorage")
        .unwrap_or_else(|| {
            game.doc
                .dom
                .insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"))
        });
    game.doc
        .dom
        .insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Bus"));

    game.start_play_multi_joined(3);
    tick(&mut game, 4);

    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            _G.srv_log = {}
            local bus = game:GetService("ReplicatedStorage").Bus
            bus.OnServerEvent:Connect(function(plr, tag)
                table.insert(_G.srv_log, plr.Name .. ":" .. tostring(tag))
            end)
            "#,
        ),
        None
    );

    for idx in 0..3 {
        assert_eq!(
            game.run_luau_client(
                idx,
                r#"
                _G.cli_log = {}
                local bus = game:GetService("ReplicatedStorage").Bus
                bus.OnClientEvent:Connect(function(msg)
                    table.insert(_G.cli_log, tostring(msg))
                end)
                "#,
            ),
            None
        );
    }

    // Server sends targeted FireClient to Player2 only, plus FireAllClients to everyone.
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local bus = game:GetService("ReplicatedStorage").Bus
            local ps = game:GetService("Players")
            bus:FireClient(ps.Player2, "only_p2")
            bus:FireAllClients("all_hi")
            "#,
        ),
        None
    );
    // Client 0 (Player1) and Client 2 (Player3) fire to Server.
    assert_eq!(
        game.run_luau_client(0, r#"game:GetService("ReplicatedStorage").Bus:FireServer("from_1")"#),
        None
    );
    assert_eq!(
        game.run_luau_client(2, r#"game:GetService("ReplicatedStorage").Bus:FireServer("from_3")"#),
        None
    );
    tick(&mut game, 3);

    assert_eq!(eval_client(&mut game, 0, r#"table.concat(_G.cli_log, ",")"#), "all_hi");
    assert_eq!(eval_client(&mut game, 1, r#"table.concat(_G.cli_log, ",")"#), "only_p2,all_hi");
    assert_eq!(eval_client(&mut game, 2, r#"table.concat(_G.cli_log, ",")"#), "all_hi");
    assert_eq!(
        eval_server(&mut game, r#"table.concat(_G.srv_log, ",")"#),
        "Player1:from_1,Player3:from_3"
    );
}

/// Concurrent InvokeServer from multiple clients returns each reply ONLY to
/// the invoking client, and InvokeClient targets ONLY the specified player.
#[test]
fn multi_client_remote_function_isolation() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    let root = game.doc.dom.root_ref();
    let rs = game
        .doc
        .find_child(root, "ReplicatedStorage")
        .unwrap_or_else(|| {
            game.doc
                .dom
                .insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"))
        });
    game.doc
        .dom
        .insert(rs, InstanceBuilder::new("RemoteFunction").with_name("Rpc"));

    game.start_play_multi_joined(2);
    tick(&mut game, 4);

    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local rpc = game:GetService("ReplicatedStorage").Rpc
            rpc.OnServerInvoke = function(plr, n)
                return plr.Name .. ":" .. tostring(n * 2)
            end
            "#,
        ),
        None
    );

    for idx in 0..2 {
        assert_eq!(
            game.run_luau_client(
                idx,
                &format!(
                    r#"
                    local rpc = game:GetService("ReplicatedStorage").Rpc
                    _G.client_invoked = 0
                    rpc.OnClientInvoke = function(msg)
                        _G.client_invoked += 1
                        return "reply_c{idx}_" .. tostring(msg)
                    end
                    task.spawn(function()
                        _G.srv_reply = rpc:InvokeServer({val})
                    end)
                    "#,
                    val = (idx + 1) * 10
                ),
            ),
            None
        );
    }
    tick(&mut game, 4);

    assert_eq!(eval_client(&mut game, 0, "_G.srv_reply"), "Player1:20");
    assert_eq!(eval_client(&mut game, 1, "_G.srv_reply"), "Player2:40");

    // Server calls InvokeClient(Player2, "ping") — only Client 1 answers.
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local rpc = game:GetService("ReplicatedStorage").Rpc
            local p2 = game:GetService("Players").Player2
            task.spawn(function()
                _G.p2_answer = rpc:InvokeClient(p2, "ping")
            end)
            "#,
        ),
        None
    );
    tick(&mut game, 4);

    assert_eq!(eval_server(&mut game, "_G.p2_answer"), "reply_c1_ping");
    assert_eq!(eval_client(&mut game, 0, "_G.client_invoked"), "0");
    assert_eq!(eval_client(&mut game, 1, "_G.client_invoked"), "1");
}

/// PlayerGui and Backpack stay private to each owning client, while
/// leaderstats and equipped Tools in Workspace replicate to all clients.
#[test]
fn multi_client_player_gui_and_backpack_isolation() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    let root = game.doc.dom.root_ref();
    let sp = game
        .doc
        .find_child(root, "StarterPack")
        .unwrap_or_else(|| {
            game.doc
                .dom
                .insert(root, InstanceBuilder::new("StarterPack").with_name("StarterPack"))
        });
    game.doc.dom.insert(
        sp,
        InstanceBuilder::new("Tool")
            .with_name("Sword")
            .with_child(InstanceBuilder::new("Part").with_name("Handle")),
    );
    let sg = game
        .doc
        .find_child(root, "StarterGui")
        .unwrap_or_else(|| {
            game.doc
                .dom
                .insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui"))
        });
    game.doc
        .dom
        .insert(sg, InstanceBuilder::new("ScreenGui").with_name("Hud"));

    game.start_play_multi_joined(2);
    tick(&mut game, 12);

    // Add a public leaderstats Folder under Player1 on the server.
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local p1 = game:GetService("Players").Player1
            local ls = Instance.new("Folder")
            ls.Name = "leaderstats"
            ls.Parent = p1
            "#,
        ),
        None
    );
    tick(&mut game, 3);

    let probe = r#"(function()
        local ps = game:GetService("Players")
        local p1, p2 = ps.Player1, ps.Player2
        return table.concat({
            tostring(p1:FindFirstChild("PlayerGui") ~= nil and p1.PlayerGui:FindFirstChild("Hud") ~= nil),
            tostring(p1:FindFirstChild("Backpack") ~= nil and p1.Backpack:FindFirstChild("Sword") ~= nil),
            tostring(p1:FindFirstChild("leaderstats") ~= nil),
            tostring(p2:FindFirstChild("PlayerGui") ~= nil and p2.PlayerGui:FindFirstChild("Hud") ~= nil),
            tostring(p2:FindFirstChild("Backpack") ~= nil and p2.Backpack:FindFirstChild("Sword") ~= nil),
        }, "|")
    end)()"#;

    assert_eq!(eval_client(&mut game, 0, probe), "true|true|true|false|true");
    assert_eq!(eval_client(&mut game, 1, probe), "false|true|true|true|true");

    // Equip Player1's Sword on the server: now BOTH clients see Sword in Player1's Character!
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local p1 = game:GetService("Players").Player1
            p1.Character.Humanoid:EquipTool(p1.Backpack.Sword)
            "#,
        ),
        None
    );
    tick(&mut game, 3);

    assert_eq!(
        eval_client(&mut game, 0, r#"workspace.Player1:FindFirstChild("Sword") ~= nil"#),
        "true"
    );
    assert_eq!(
        eval_client(&mut game, 1, r#"workspace.Player1:FindFirstChild("Sword") ~= nil"#),
        "true"
    );
}

/// Two characters move independently in physics and replicate their motion to
/// both clients.
#[test]
fn multi_client_independent_character_movement() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 15);

    let p1_start: f32 = eval_server(&mut game, "game.Players.Player1.Character.HumanoidRootPart.Position.X")
        .parse()
        .unwrap();
    let p2_start: f32 = eval_server(&mut game, "game.Players.Player2.Character.HumanoidRootPart.Position.X")
        .parse()
        .unwrap();

    // Client 0 walks -X (away from Player2), Client 1 walks +X (away from Player1)
    // so they move independently in opposite directions without bumping at X=0.
    assert_eq!(
        game.run_luau_client(
            0,
            r#"
            local c = game.Players.LocalPlayer.Character
            c.Humanoid:MoveTo(c.HumanoidRootPart.Position + Vector3.new(-25, 0, 0))
            "#,
        ),
        None
    );
    assert_eq!(
        game.run_luau_client(
            1,
            r#"
            local c = game.Players.LocalPlayer.Character
            c.Humanoid:MoveTo(c.HumanoidRootPart.Position + Vector3.new(25, 0, 0))
            "#,
        ),
        None
    );
    tick(&mut game, 35);

    let p1_srv: f32 = eval_server(&mut game, "game.Players.Player1.Character.HumanoidRootPart.Position.X")
        .parse()
        .unwrap();
    let p2_srv: f32 = eval_server(&mut game, "game.Players.Player2.Character.HumanoidRootPart.Position.X")
        .parse()
        .unwrap();
    assert!(
        p1_srv < p1_start - 3.0,
        "Player1 should have walked -X (start={p1_start}, now={p1_srv})"
    );
    assert!(
        p2_srv > p2_start + 3.0,
        "Player2 should have walked +X (start={p2_start}, now={p2_srv})"
    );

    // Cross-visibility: Client 0 sees Player2 moved -X, Client 1 sees Player1 moved +X!
    let p2_on_c0: f32 = eval_client(&mut game, 0, "workspace.Player2.HumanoidRootPart.Position.X")
        .parse()
        .unwrap();
    let p1_on_c1: f32 = eval_client(&mut game, 1, "workspace.Player1.HumanoidRootPart.Position.X")
        .parse()
        .unwrap();
    assert!((p2_on_c0 - p2_srv).abs() < 0.5, "c0 saw p2 at {p2_on_c0}, server at {p2_srv}");
    assert!((p1_on_c1 - p1_srv).abs() < 0.5, "c1 saw p1 at {p1_on_c1}, server at {p1_srv}");
}

/// Server Authority multi-client:
/// - `otherPlayer:GetCameraState()` errors on a client with Studio's exact message;
/// - Each client's `ControlState` / `InputAction` streams ONLY to its own server Player;
/// - Per-client Aurora misprediction detection triggers independently without cross-talk.
#[test]
fn multi_client_server_authority_isolation_and_prediction() {
    let mut game = Game::new(None);
    rustudio_core::authority::set_server(&mut game.doc);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 12);

    // 1. GetCameraState on another Player errors with Studio's exact string.
    let cam_check = eval_client(
        &mut game,
        0,
        r#"(function()
            local ps = game:GetService("Players")
            local ok_self = pcall(function() return ps.LocalPlayer:GetCameraState() end)
            local ok_other, err_other = pcall(function() return ps.Player2:GetCameraState() end)
            return tostring(ok_self) .. "|" .. tostring(ok_other) .. "|" .. tostring(err_other)
        end)()"#,
    );
    assert!(
        cam_check.starts_with("true|false|")
            && cam_check.contains("GetCameraState can only be called on the local player from the client"),
        "unexpected cam_check: {cam_check}"
    );

    // 2. Per-client ControlState isolation: Client 0 sets Field("Dir") = (+1, 0, 0),
    //    Client 1 sets Field("Dir") = (0, 0, -1); Server reads distinct states per Player.
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local ps = game:GetService("Players")
            for _, p in ps:GetPlayers() do
                local cs = Instance.new("ControlState")
                cs.Name = "MoveCtrl"
                cs.Owner = p
                cs:AddVector3Field("Dir")
                cs.Parent = p
            end
            "#,
        ),
        None
    );
    tick(&mut game, 3);

    assert_eq!(
        game.run_luau_client(
            0,
            r#"
            local cs = game.Players.LocalPlayer:WaitForChild("MoveCtrl")
            cs:AddVector3Field("Dir")
            cs:SetField("Dir", Vector3.new(1, 0, 0))
            "#,
        ),
        None
    );
    assert_eq!(
        game.run_luau_client(
            1,
            r#"
            local cs = game.Players.LocalPlayer:WaitForChild("MoveCtrl")
            cs:AddVector3Field("Dir")
            cs:SetField("Dir", Vector3.new(0, 0, -1))
            "#,
        ),
        None
    );
    tick(&mut game, 4);

    let dirs = eval_server(
        &mut game,
        r#"(function()
            local ps = game:GetService("Players")
            local d1 = ps.Player1.MoveCtrl:GetState().Dir
            local d2 = ps.Player2.MoveCtrl:GetState().Dir
            return string.format("%.0f,%.0f,%.0f|%.0f,%.0f,%.0f", d1.X, d1.Y, d1.Z, d2.X, d2.Y, d2.Z)
        end)()"#,
    );
    assert_eq!(dirs, "1,0,0|0,0,-1");

    // 3. Independent prediction/misprediction: only Client 0 diverges on a
    //    predicted NumberValue; Client 0 gets Misprediction+Rollback, Client 1 gets 0!
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local nv = Instance.new("NumberValue")
            nv.Name = "Score"
            nv.Value = 10
            nv.Parent = workspace
            "#,
        ),
        None
    );
    tick(&mut game, 3);

    assert_eq!(
        game.run_luau_client(
            0,
            r#"
            local rs = game:GetService("RunService")
            rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
            _G.mis = 0
            rs.Misprediction:Connect(function() _G.mis += 1 end)
            rs:BindToSimulation(function()
                workspace.Score.Value = 999
            end, Enum.StepFrequency.Hz60)
            "#,
        ),
        None
    );
    assert_eq!(
        game.run_luau_client(
            1,
            r#"
            local rs = game:GetService("RunService")
            rs:SetPredictionMode(workspace.Score, Enum.PredictionMode.On)
            _G.mis = 0
            rs.Misprediction:Connect(function() _G.mis += 1 end)
            rs:BindToSimulation(function()
                workspace.Score.Value = 10
            end, Enum.StepFrequency.Hz60)
            "#,
        ),
        None
    );
    tick(&mut game, 4);

    let mis0: i32 = eval_client(&mut game, 0, "_G.mis").parse().unwrap_or(-1);
    let mis1: i32 = eval_client(&mut game, 1, "_G.mis").parse().unwrap_or(-1);
    assert!(mis0 >= 1, "Client 0 should have detected misprediction, got {mis0}");
    assert_eq!(mis1, 0, "Client 1 agreed with server and must not mispredict, got {mis1}");
}

/// View switching (`Server | Player1 | Player2`) swaps `game.doc` cleanly,
/// Output lines carry `[Server]`, `[Player1]`, `[Player2]` tags, and `stop_play`
/// restores the edit DataModel.
#[test]
fn multi_client_view_switching_and_output_tags() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    let edit_doc_id = game.doc.id;
    game.start_play_multi_joined(2);
    tick(&mut game, 4);

    assert_eq!(game.run_luau(Side::Server, r#"print("srv_hello")"#), None);
    assert_eq!(game.run_luau_client(0, r#"print("p1_hello")"#), None);
    assert_eq!(game.run_luau_client(1, r#"print("p2_hello")"#), None);

    assert!(game.log.iter().any(|l| l.text.contains("[Server] srv_hello")));
    assert!(game.log.iter().any(|l| l.text.contains("[Player1] p1_hello")));
    assert!(game.log.iter().any(|l| l.text.contains("[Player2] p2_hello")));

    let local_player_in_front_doc = |g: &Game| -> Option<String> {
        let ps = g.doc.find_child(g.doc.dom.root_ref(), "Players")?;
        let Variant::Ref(lp) = g.doc.prop(ps, "LocalPlayer")? else { return None };
        g.doc.dom.get_by_ref(lp).map(|i| i.name.clone())
    };
    use rbx_dom_weak::types::Variant;

    game.show_play_client(0, &mut ());
    assert_eq!(local_player_in_front_doc(&game).as_deref(), Some("Player1"));

    game.show_play_client(1, &mut ());
    assert_eq!(local_player_in_front_doc(&game).as_deref(), Some("Player2"));

    game.show_play_side(Side::Server, &mut ());
    assert_eq!(local_player_in_front_doc(&game), None);

    game.stop_play(&mut ());
    assert!(!game.is_playing());
    assert_eq!(game.doc.id, edit_doc_id);
}

/// Threaded PlayWorker multi-client session: starts 2 clients on the gameplay
/// worker, switches between Server / Player1 / Player2, runs Luau on each
/// client, and stops cleanly.
#[test]
fn multi_client_threaded_worker_switches_and_runs_luau() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_threaded(2, &mut (), false, None);
    assert!(game.has_play_worker());
    tick(&mut game, 35);

    let p = game.play.as_ref().unwrap();
    assert_eq!(p.client_count, 2);
    assert!(p.multi_client);

    assert_eq!(
        eval_client(&mut game, 0, "game:GetService('Players').LocalPlayer.Name"),
        "Player1"
    );
    assert_eq!(
        eval_client(&mut game, 1, "game:GetService('Players').LocalPlayer.Name"),
        "Player2"
    );

    game.show_play_client(1, &mut ());
    assert_eq!(game.play.as_ref().unwrap().viewed_client, 1);
    assert_eq!(game.play.as_ref().unwrap().showing, Side::Client);

    game.show_play_side(Side::Server, &mut ());
    assert_eq!(game.play.as_ref().unwrap().showing, Side::Server);

    game.stop_play(&mut ());
    assert!(!game.is_playing());
}

/// Classic network ownership isolation: `part:SetNetworkOwner(Player2)` gives
/// ownership to Player2; Player1's local CFrame/velocity writes to that part
/// do NOT hijack it on the Server or on Player2.
#[test]
fn multi_client_network_ownership_isolation() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 12);

    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local p = Instance.new("Part")
            p.Name = "OwnedBox"
            p.Size = Vector3.new(2, 2, 2)
            p.Position = Vector3.new(0, 6, -10)
            p.Anchored = false
            p.Parent = workspace
            p:SetNetworkOwner(game.Players.Player2)
            "#,
        ),
        None
    );
    tick(&mut game, 4);

    assert_eq!(
        eval_server(&mut game, "workspace.OwnedBox:GetNetworkOwner().Name"),
        "Player2"
    );

    // Client 0 (Player1, NOT the owner) tries to teleport/launch OwnedBox locally.
    assert_eq!(
        game.run_luau_client(
            0,
            r#"
            local p = workspace:WaitForChild("OwnedBox")
            p.CFrame = CFrame.new(500, 500, 500)
            p.AssemblyLinearVelocity = Vector3.new(999, 0, 0)
            "#,
        ),
        None
    );
    tick(&mut game, 6);

    // Server and Player2 must NOT be hijacked by Player1's unowned write.
    let srv_x: f32 = eval_server(&mut game, "workspace.OwnedBox.Position.X")
        .parse()
        .unwrap();
    let c1_x: f32 = eval_client(&mut game, 1, "workspace.OwnedBox.Position.X")
        .parse()
        .unwrap();
    assert!(srv_x.abs() < 10.0, "Server OwnedBox was hijacked by Player1: x={srv_x}");
    assert!(c1_x.abs() < 10.0, "Player2 OwnedBox was hijacked by Player1: x={c1_x}");
}

#[test]
fn multi_client_animations_replicate_to_other_clients_without_echo() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 12);

    // Register the same KeyframeSequence clip on Client 0, Client 1, and Server
    // (rbxtemp://clip/1 is per-VM; real animations share rbxassetid:// assets).
    // Include both R6 (Torso -> Right Arm) and R15 (LowerTorso -> UpperTorso -> RightUpperArm)
    // Pose chains so whichever rig type spawns gets a 60 deg Motor6D.Transform.
    let register_clip = r#"(function()
        local kfs = Instance.new("KeyframeSequence")
        kfs.Loop = true
        for _, t in ipairs({0, 1}) do
            local kf = Instance.new("Keyframe")
            kf.Time = t
            local root = Instance.new("Pose")
            root.Name = "HumanoidRootPart"
            root.Weight = 1
            local lt = Instance.new("Pose")
            lt.Name = "LowerTorso"
            lt.Weight = 1
            lt.CFrame = CFrame.Angles(0, 0, math.rad(60))
            lt.Parent = root
            local ut = Instance.new("Pose")
            ut.Name = "UpperTorso"
            ut.Weight = 1
            ut.CFrame = CFrame.Angles(0, 0, math.rad(60))
            ut.Parent = lt
            local rua = Instance.new("Pose")
            rua.Name = "RightUpperArm"
            rua.Weight = 1
            rua.CFrame = CFrame.Angles(0, 0, math.rad(60))
            rua.Parent = ut
            local torso = Instance.new("Pose")
            torso.Name = "Torso"
            torso.Weight = 1
            torso.CFrame = CFrame.Angles(0, 0, math.rad(60))
            torso.Parent = root
            local rarm = Instance.new("Pose")
            rarm.Name = "Right Arm"
            rarm.Weight = 1
            rarm.CFrame = CFrame.Angles(0, 0, math.rad(60))
            rarm.Parent = torso
            root.Parent = kf
            kf.Parent = kfs
        end
        return game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(kfs)
    end)()"#;
    let id_srv = eval_server(&mut game, register_clip);
    let id_c0 = eval_client(&mut game, 0, register_clip);
    let anim_id = eval_client(&mut game, 1, register_clip);
    assert_eq!(id_srv, anim_id);
    assert_eq!(id_c0, anim_id);
    assert!(!anim_id.is_empty(), "expected registered clip id");

    // Client 1 (Player2) plays the animation on its own character's Animator.
    assert_eq!(
        game.run_luau_client(
            1,
            &format!(
                r#"
                local lp = game.Players.LocalPlayer
                local anim = Instance.new("Animation")
                anim.AnimationId = {anim_id:?}
                local animator = lp.Character.Humanoid:FindFirstChildOfClass("Animator")
                local track = animator:LoadAnimation(anim)
                track.Priority = Enum.AnimationPriority.Action4
                track:Play(0, 1, 1)
                _G.p2Track = track
                "#
            ),
        ),
        None
    );

    // Step enough frames for Client 1 -> Server -> Client 0 replication + PreAnimation pose.
    tick(&mut game, 6);

    // 1. Client 0 (Player1) MUST see Player2's animation track playing AND rotated Motor6D.Transform.
    let c0_matches: usize = eval_client(
        &mut game,
        0,
        &format!(
            r#"(function()
                local animator = workspace.Player2.Humanoid:FindFirstChildOfClass("Animator")
                local n = 0
                for _, t in ipairs(animator:GetPlayingAnimationTracks()) do
                    if t.Animation and t.Animation.AnimationId == {anim_id:?} then
                        n += 1
                    end
                end
                return n
            end)()"#
        ),
    )
    .parse()
    .unwrap();
    assert_eq!(c0_matches, 1, "Client 0 should mirror Player2's playing track");

    let c0_max_angle: f32 = eval_client(
        &mut game,
        0,
        r#"(function()
            local best = 0
            for _, d in ipairs(workspace.Player2:GetDescendants()) do
                if d:IsA("Motor6D") or d:IsA("AnimationConstraint") then
                    local _, angle = d.Transform:ToAxisAngle()
                    if angle > best then best = angle end
                end
            end
            return best
        end)()"#,
    )
    .parse()
    .unwrap();
    let c1_max_angle: f32 = eval_client(
        &mut game,
        1,
        r#"(function()
            local best = 0
            for _, d in ipairs(workspace.Player2:GetDescendants()) do
                if d:IsA("Motor6D") or d:IsA("AnimationConstraint") then
                    local _, angle = d.Transform:ToAxisAngle()
                    if angle > best then best = angle end
                end
            end
            return best
        end)()"#,
    )
    .parse()
    .unwrap();
    assert!(
        c0_max_angle > 0.5 && c1_max_angle > 0.5,
        "Client 0 and Client 1 should pose Player2's joints from replicated track, got c0={c0_max_angle} c1={c1_max_angle}"
    );

    // 2. Client 1 (Player2, the originator) MUST NOT receive a duplicated echoed track.
    let c1_matches: usize = eval_client(
        &mut game,
        1,
        &format!(
            r#"(function()
                local animator = game.Players.LocalPlayer.Character.Humanoid:FindFirstChildOfClass("Animator")
                local n = 0
                for _, t in ipairs(animator:GetPlayingAnimationTracks()) do
                    if t.Animation and t.Animation.AnimationId == {anim_id:?} then
                        n += 1
                    end
                end
                return n
            end)()"#
        ),
    )
    .parse()
    .unwrap();
    assert_eq!(c1_matches, 1, "Originating client must not get an echoed duplicate track");

    // 3. Stopping the track on Client 1 stops it on Client 0 as well.
    assert_eq!(game.run_luau_client(1, "_G.p2Track:Stop(0)"), None);
    tick(&mut game, 6);
    let c0_after_stop: usize = eval_client(
        &mut game,
        0,
        &format!(
            r#"(function()
                local animator = workspace.Player2.Humanoid:FindFirstChildOfClass("Animator")
                local n = 0
                for _, t in ipairs(animator:GetPlayingAnimationTracks()) do
                    if t.Animation and t.Animation.AnimationId == {anim_id:?} then
                        n += 1
                    end
                end
                return n
            end)()"#
        ),
    )
    .parse()
    .unwrap();
    assert_eq!(c0_after_stop, 0, "Client 0 should stop Player2's mirrored track when Player2 stops it");

    // 4. A server-started animation on Player2 replicates to BOTH Client 0 and Client 1.
    let srv_anim_id = eval_server(
        &mut game,
        r#"(function()
            local kfs = Instance.new("KeyframeSequence")
            kfs.Loop = true
            local kf = Instance.new("Keyframe")
            kf.Time = 0
            local root = Instance.new("Pose")
            root.Name = "HumanoidRootPart"
            root.Weight = 1
            local p = Instance.new("Pose")
            p.Name = "Head"
            p.Weight = 1
            p.CFrame = CFrame.Angles(0, math.rad(45), 0)
            p.Parent = root
            root.Parent = kf
            kf.Parent = kfs
            local id = game:GetService("AnimationClipProvider"):RegisterAnimationClip(kfs)
            local anim = Instance.new("Animation")
            anim.AnimationId = id
            local animator = workspace.Player2.Humanoid:FindFirstChildOfClass("Animator")
            local track = animator:LoadAnimation(anim)
            track.Priority = Enum.AnimationPriority.Action4
            track:Play(0, 1, 1)
            return id
        end)()"#,
    );
    tick(&mut game, 6);

    for (idx, label) in [(0, "Client 0"), (1, "Client 1")] {
        let count: usize = eval_client(
            &mut game,
            idx,
            &format!(
                r#"(function()
                    local animator = workspace.Player2.Humanoid:FindFirstChildOfClass("Animator")
                    local n = 0
                    for _, t in ipairs(animator:GetPlayingAnimationTracks()) do
                        if t.Animation and t.Animation.AnimationId == {srv_anim_id:?} then
                            n += 1
                        end
                    end
                    return n
                end)()"#
            ),
        )
        .parse()
        .unwrap();
        assert_eq!(count, 1, "{label} should receive server-started animation on Player2");
    }
}

/// Only the currently viewed client's Audio outputs audible sound; background
/// clients and Server view are local-muted while still keeping playback state
/// and cleanup ticking every frame.
#[test]
fn multi_client_audio_mutes_non_viewed_clients_and_server_view() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 6);

    // Attach silent Audio instances to both clients so we can verify per-slot
    // local mute state without requiring a physical audio output device.
    {
        let s = game.play.as_mut().unwrap();
        s.game.init_silent_audio();
        if let Some(slot) = s.client_slots.get_mut(1).and_then(|o| o.as_mut()) {
            slot.game.init_silent_audio();
        }
    }
    tick(&mut game, 2);

    let muted_state = |g: &Game| -> (bool, bool) {
        let s = g.play.as_ref().unwrap();
        let active = s.active_client;
        let active_m = s.game.is_audio_local_muted().unwrap();
        let other_idx = 1 - active;
        let other_m = s.client_slots[other_idx]
            .as_ref()
            .unwrap()
            .game
            .is_audio_local_muted()
            .unwrap();
        if active == 0 {
            (active_m, other_m)
        } else {
            (other_m, active_m)
        }
    };

    // Viewing Player1: Client 0 audible, Client 1 muted.
    assert_eq!(muted_state(&game), (false, true));

    // Switch to Player2: Client 0 muted, Client 1 audible.
    game.show_play_client(1, &mut ());
    assert_eq!(muted_state(&game), (true, false));

    // Switch to Server: both clients muted.
    game.show_play_side(Side::Server, &mut ());
    assert_eq!(muted_state(&game), (true, true));

    // Switch back to Player1: Client 0 audible again, Client 1 muted.
    game.show_play_client(0, &mut ());
    assert_eq!(muted_state(&game), (false, true));
}

/// Moving the Server free camera with WASD must NOT move any player character,
/// and switching from a client to Server view while holding W must cleanly
/// release W so the character stops walking.
#[test]
fn multi_client_server_view_camera_keys_do_not_move_player() {
    if rustudio_core::default_scripts::studio_dir().is_none() {
        return;
    }
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 15);

    // Switch to Server view, then hold W as if flying the Server camera.
    game.show_play_side(Side::Server, &mut ());
    let pos_before = |g: &mut Game, name: &str| -> (f32, f32) {
        let s = eval_server(
            g,
            &format!("workspace.{name}.HumanoidRootPart.Position.X .. ',' .. workspace.{name}.HumanoidRootPart.Position.Z"),
        );
        let (x, z) = s.split_once(',').unwrap();
        (x.parse().unwrap(), z.parse().unwrap())
    };
    let p1_start = pos_before(&mut game, "Player1");
    let p2_start = pos_before(&mut game, "Player2");

    let press_w = |g: &mut Game, pressed: bool| {
        g.phys.ingest(&egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::W,
                physical_key: Some(egui::Key::W),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        });
    };
    press_w(&mut game, true);
    tick(&mut game, 30);

    let p1_after = pos_before(&mut game, "Player1");
    let p2_after = pos_before(&mut game, "Player2");
    let d1 = ((p1_after.0 - p1_start.0).powi(2) + (p1_after.1 - p1_start.1).powi(2)).sqrt();
    let d2 = ((p2_after.0 - p2_start.0).powi(2) + (p2_after.1 - p2_start.1).powi(2)).sqrt();
    assert!(d1 < 0.25, "Player1 moved while holding W in Server view: d1={d1}");
    assert!(d2 < 0.25, "Player2 moved while holding W in Server view: d2={d2}");

    // Now switch to Player1 while holding W (Player1 starts walking), then switch
    // to Server view while W is still held: Player1 must release W and stop.
    game.show_play_client(0, &mut ());
    tick(&mut game, 25);
    let p1_walked = pos_before(&mut game, "Player1");
    let walked_dist = ((p1_walked.0 - p1_start.0).powi(2) + (p1_walked.1 - p1_start.1).powi(2)).sqrt();
    assert!(walked_dist > 1.0, "Player1 should walk when W is held in Client view, got {walked_dist}");

    game.show_play_side(Side::Server, &mut ());
    tick(&mut game, 10);
    let p1_after_switch = pos_before(&mut game, "Player1");
    tick(&mut game, 30);
    let p1_later = pos_before(&mut game, "Player1");
    let drift = ((p1_later.0 - p1_after_switch.0).powi(2) + (p1_later.1 - p1_after_switch.1).powi(2)).sqrt();
    assert!(drift < 0.5, "Player1 kept walking after switching to Server view: drift={drift}");
    press_w(&mut game, false);
}

/// In multi-window "Server & Clients" mode (`multi_window = true`), the Main
/// Studio window stays on `Side::Server` while OS focus (`focused_client`)
/// routes keyboard movement and audio exclusively to the focused Client window
/// (or to neither when the Main Server window is focused).
#[test]
fn multi_client_multi_window_focus_routes_input_and_audio() {
    if rustudio_core::default_scripts::studio_dir().is_none() {
        return;
    }
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 15);

    // Put the session into multi-window Server & Clients state (Main window = Server).
    game.show_play_side(Side::Server, &mut ());
    {
        let s = game.play.as_mut().unwrap();
        s.multi_window = true;
        s.focused_client = Some(0);
        s.game.init_silent_audio();
        if let Some(slot) = s.client_slots.get_mut(1).and_then(|o| o.as_mut()) {
            slot.game.init_silent_audio();
        }
    }
    game.sync_audio_mutes();
    assert!(game.is_multi_window());
    assert!(!game.play_game_input(), "Main Server window must not treat itself as a Client viewport");

    let muted_state = |g: &Game| -> (bool, bool) {
        let s = g.play.as_ref().unwrap();
        let active = s.active_client;
        let active_m = s.game.is_audio_local_muted().unwrap();
        let other_idx = 1 - active;
        let other_m = s.client_slots[other_idx]
            .as_ref()
            .unwrap()
            .game
            .is_audio_local_muted()
            .unwrap();
        if active == 0 {
            (active_m, other_m)
        } else {
            (other_m, active_m)
        }
    };
    let pos_xz = |g: &mut Game, name: &str| -> (f32, f32) {
        let s = eval_server(
            g,
            &format!("workspace.{name}.HumanoidRootPart.Position.X .. ',' .. workspace.{name}.HumanoidRootPart.Position.Z"),
        );
        let (x, z) = s.split_once(',').unwrap();
        (x.parse().unwrap(), z.parse().unwrap())
    };
    let dist = |a: (f32, f32), b: (f32, f32)| -> f32 {
        ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt()
    };
    let press_w = |g: &mut Game, pressed: bool| {
        g.phys.ingest(&egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::W,
                physical_key: Some(egui::Key::W),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        });
    };

    // 1. Client 0 window focused: Client 0 audible, Client 1 muted; W moves only Player1.
    assert_eq!(muted_state(&game), (false, true));
    let p1_0 = pos_xz(&mut game, "Player1");
    let p2_0 = pos_xz(&mut game, "Player2");
    press_w(&mut game, true);
    tick(&mut game, 25);
    let p1_1 = pos_xz(&mut game, "Player1");
    let p2_1 = pos_xz(&mut game, "Player2");
    assert!(dist(p1_0, p1_1) > 1.0, "Player1 should walk when Client 0 window is focused");
    assert!(dist(p2_0, p2_1) < 0.25, "Player2 must not walk when Client 0 window is focused");

    // 2. Focus switches to Client 1 window: Client 0 muted & releases W; Client 1 audible & walks.
    game.set_focused_client(Some(1));
    assert_eq!(muted_state(&game), (true, false));
    tick(&mut game, 10);
    let p1_settled = pos_xz(&mut game, "Player1");
    tick(&mut game, 25);
    let p1_2 = pos_xz(&mut game, "Player1");
    let p2_2 = pos_xz(&mut game, "Player2");
    assert!(dist(p1_settled, p1_2) < 0.5, "Player1 should stop after focus left Client 0 window");
    assert!(dist(p2_1, p2_2) > 1.0, "Player2 should walk when Client 1 window is focused");

    // 3. Focus switches to Main (Server) window: BOTH clients muted & W moves neither player.
    game.set_focused_client(None);
    assert_eq!(muted_state(&game), (true, true));
    tick(&mut game, 10);
    let p1_s = pos_xz(&mut game, "Player1");
    let p2_s = pos_xz(&mut game, "Player2");
    tick(&mut game, 25);
    assert!(dist(p1_s, pos_xz(&mut game, "Player1")) < 0.5, "Player1 moved while Server window focused");
    assert!(dist(p2_s, pos_xz(&mut game, "Player2")) < 0.5, "Player2 moved while Server window focused");
    press_w(&mut game, false);
}

/// Calling `render_client_window` on a focused Client viewport must not
/// deadlock `egui::Context` and must capture physical keys & PlayKeyboard
/// cleanly into `ClientWindowState`.
#[test]
fn multi_client_render_client_window_focused_does_not_deadlock() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 4);

    {
        let s = game.play.as_mut().unwrap();
        s.multi_window = true;
        s.focused_client = Some(0);
        s.client_windows = vec![
            crate::play::ClientWindowState::new(1, "Player1".into()),
            crate::play::ClientWindowState::new(2, "Player2".into()),
        ];
    }

    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        focused: true,
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
        events: vec![egui::Event::Key {
            key: egui::Key::W,
            physical_key: Some(egui::Key::W),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let started = rustudio_core::sim_clock::now();
    let mut out = ctx.run_ui(raw, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            game.render_client_window(ui, 0, started, 1.0 / 60.0);
        });
    });
    out.textures_delta.clear();

    let win0 = &game.play.as_ref().unwrap().client_windows[0];
    assert!(win0.phys.iter().any(|k| k == egui::Key::W), "focused client window should capture W");
    assert!(win0.pending_keyboard.is_some(), "focused client window should capture PlayKeyboard");
}

/// Regression test for multi-window "Server & Clients" mode:
/// 1. `step_join` must NOT flip the Main Studio window (`s.showing`) to `Side::Client`,
///    so the Server window never displays a client's `PlayerGui`/`CoreGui` and
///    `sources.main` never steals `Client 0`'s `Reader::RenderSnapshot` journal.
/// 2. Both `client_windows[0].doc` (Player1) and `client_windows[1].doc` (Player2)
///    receive live incremental snapshots with their own `LocalPlayer` and `PlayerGui`.
/// 3. Switching OS focus across Player1, Player2, and Server keeps `s.showing == Side::Server`
///    and keeps `game.doc.id` stable (no `Body::Replace` / scene rebuild hitch).
#[test]
fn multi_client_multi_window_server_stays_server_and_both_windows_sync() {
    let mut game = Game::new(None);
    // Add a StarterGui ScreenGui so both players receive a real PlayerGui child.
    {
        let root = game.doc.dom.root_ref();
        let sg = game.doc.find_child(root, "StarterGui").unwrap();
        game.doc.dom.insert(
            sg,
            rbx_dom_weak::InstanceBuilder::new("ScreenGui").with_name("TestHud"),
        );
    }
    game.fixed_dt = Some(1.0 / 60.0);
    game.play_shows_client = true;
    game.start_play_multi_threaded(2, &mut (), false, None);
    let _ = game.on_play_worker(|g| {
        g.play_shows_client = false;
        g.server_front();
        if let Some(s) = g.play.as_mut() {
            s.multi_window = true;
            s.showing = Side::Server;
            s.focused_client = Some(0);
        }
        g.sync_audio_mutes();
        g.shown_front();
    });

    let ctx = egui::Context::default();
    let step = |g: &mut Game, focus: Option<usize>| {
        if let Some(s) = g.play.as_mut() {
            s.focused_client = focus;
        }
        g.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    };

    // Tick past PLAY_JOIN_DELAY_S (0.35s = 21 frames) + initial spawns.
    for _ in 0..40 {
        step(&mut game, Some(0));
    }

    // 1. Main window stayed on Server, with no LocalPlayer or Client GUI.
    let s = game.play.as_ref().expect("playing");
    assert!(s.multi_window);
    assert_eq!(s.showing, Side::Server, "step_join must not flip multi-window Server to Side::Client");
    assert_eq!(s.client_windows.len(), 2);
    let server_doc_id = game.doc.id;
    let server_players = game.doc.find_child(game.doc.dom.root_ref(), "Players").unwrap();
    assert!(
        game.doc.prop(server_players, "LocalPlayer").is_none()
            || matches!(
                game.doc.prop(server_players, "LocalPlayer"),
                Some(rbx_dom_weak::types::Variant::Ref(r)) if r.is_none()
            ),
        "Server document must not have a LocalPlayer"
    );

    // 2. Both Player1 and Player2 OS windows received their own LocalPlayer + TestHud.
    for (idx, expected_name) in [(0, "Player1"), (1, "Player2")] {
        let win = &s.client_windows[idx];
        let players = win.doc.find_child(win.doc.dom.root_ref(), "Players").expect("client Players");
        let lp = match win.doc.prop(players, "LocalPlayer") {
            Some(rbx_dom_weak::types::Variant::Ref(r)) if r.is_some() => r,
            other => panic!("{expected_name} window missing LocalPlayer: {other:?}"),
        };
        let lp_name = win.doc.dom.get_by_ref(lp).map(|i| i.name.as_str());
        assert_eq!(lp_name, Some(expected_name), "client window {idx} has wrong LocalPlayer");
        let pg = win.doc.find_child(lp, "PlayerGui").expect("client PlayerGui");
        let pg_children: Vec<_> = win.doc.dom.get_by_ref(pg).unwrap().children().iter()
            .filter_map(|r| win.doc.dom.get_by_ref(*r).map(|i| i.name.as_str()))
            .collect();
        assert!(
            pg_children.contains(&"TestHud"),
            "{expected_name} window must receive replicated TestHud in PlayerGui (pg_children={pg_children:?})"
        );
    }

    // 3. Explicit show_play_side(Side::Client) is ignored in multi-window mode,
    //    and OS focus switches never swap or replace the Main Server document.
    game.show_play_side(Side::Client, &mut ());
    assert_eq!(game.play.as_ref().unwrap().showing, Side::Server);
    for focus in [Some(1), None, Some(0), Some(1)] {
        for _ in 0..5 {
            step(&mut game, focus);
        }
        assert_eq!(game.play.as_ref().unwrap().showing, Side::Server);
        assert_eq!(
            game.doc.id, server_doc_id,
            "focus switch to {focus:?} must not trigger Body::Replace on Main Server doc"
        );
    }

    game.stop_play(&mut ());
}

/// Regression test: in multi-window mode, each Client OS window has its own
/// `Effects` state so a distant Server camera culling emitters beyond
/// `FX_MAX_DIST` never wipes or flickers particles in a Client window.
#[test]
fn multi_client_window_effects_isolated_from_server_camera_culling() {
    let mut game = Game::new(None);
    {
        let ws = game.doc.workspace().unwrap();
        let part = game.doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("EmitterHost")
                .with_property("Anchored", rbx_dom_weak::types::Variant::Bool(true))
                .with_property(
                    "CFrame",
                    rbx_dom_weak::types::Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, 5.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );
        game.doc.dom.insert(
            part,
            rbx_dom_weak::InstanceBuilder::new("ParticleEmitter")
                .with_name("Spark")
                .with_property("Rate", rbx_dom_weak::types::Variant::Float32(60.0))
                .with_property("Enabled", rbx_dom_weak::types::Variant::Bool(true)),
        );
    }
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_threaded(2, &mut (), false, None);
    let _ = game.on_play_worker(|g| {
        g.play_shows_client = false;
        g.server_front();
        if let Some(s) = g.play.as_mut() {
            s.multi_window = true;
            s.showing = Side::Server;
            s.focused_client = Some(0);
        }
        g.sync_audio_mutes();
        g.shown_front();
    });
    let ctx = egui::Context::default();
    for _ in 0..30 {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }

    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    let near_cam = rustudio_render::camera::Camera {
        pos: glam::Vec3::new(0.0, 5.0, 15.0),
        ..Default::default()
    };
    let far_cam = rustudio_render::camera::Camera {
        pos: glam::Vec3::new(0.0, 5.0, 50_000.0),
        ..Default::default()
    };
    let mut dummy_tex = |_id: &str| Some(egui::TextureId::Managed(0));

    // Step Client 0's per-window effects with a close camera, alternating with
    // Server's effects far beyond FX_MAX_DIST (which clears Server's emitter).
    for _ in 0..10 {
        let win0 = &mut game.play.as_mut().unwrap().client_windows[0];
        win0.effects.frame(rustudio_render::effects::FrameIn {
            doc: &mut win0.doc,
            cam: &near_cam,
            rect,
            dt: 1.0 / 60.0,
            quality: None,
            texture: &mut dummy_tex,
            light: &game.lighting.fx,
            glass: &[],
            server: None,
        });
        game.effects.frame(rustudio_render::effects::FrameIn {
            doc: &mut game.doc,
            cam: &far_cam,
            rect,
            dt: 1.0 / 60.0,
            quality: None,
            texture: &mut dummy_tex,
            light: &game.lighting.fx,
            glass: &[],
            server: None,
        });
    }
    let client_draws = game.play.as_mut().unwrap().client_windows[0]
        .effects
        .drawn()
        .map_or(0, |f| f.draws.len());
    let server_draws = game.effects.drawn().map_or(0, |f| f.draws.len());
    assert!(
        client_draws > 0,
        "Client 0 window must keep live particles even when Server camera culls emitters beyond FX_MAX_DIST"
    );
    assert_eq!(server_draws, 0, "Distant Server camera should still cull its own effects");

    game.stop_play(&mut ());
}

/// Starting Server & Clients with 0 players runs Server-only (with IsRunMode == false),
/// and live late-joining via `add_play_client` creates Player1 / Player2 with proper
/// `PlayerAdded` notifications and private container (`PlayerGui`/`Backpack`) isolation.
#[test]
fn multi_client_zero_players_and_live_late_join() {
    let mut game = Game::new(None);
    {
        let root = game.doc.dom.root_ref();
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("ServerJoinLog")
                .with_property(
                    "Source",
                    r#"
                    local Players = game:GetService("Players")
                    local RunService = game:GetService("RunService")
                    local log = Instance.new("StringValue")
                    log.Name = "ServerJoinLog"
                    log.Value = tostring(RunService:IsServer()) .. ":" .. tostring(RunService:IsRunMode()) .. ":" .. tostring(#Players:GetPlayers())
                    log.Parent = game:GetService("ReplicatedStorage")
                    Players.PlayerAdded:Connect(function(p)
                        log.Value = log.Value .. "|+" .. p.Name .. ":" .. tostring(p.UserId)
                        local pg = p:FindFirstChild("PlayerGui")
                        if pg then
                            local secret = Instance.new("ScreenGui")
                            secret.Name = "Secret_" .. p.Name
                            secret.Parent = pg
                        end
                    end)
                    "#,
                ),
        );
        let sp = game.doc.find_child(root, "StarterPlayer").unwrap();
        let sps = game
            .doc
            .find_child(sp, "StarterPlayerScripts")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"))
            });
        game.doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("ClientJoinLog")
                .with_property(
                    "Source",
                    r#"
                    local Players = game:GetService("Players")
                    local me = Players.LocalPlayer
                    local v = Instance.new("StringValue")
                    v.Name = "SeenJoins"
                    v.Value = me.Name
                    v.Parent = me
                    Players.PlayerAdded:Connect(function(p)
                        v.Value = v.Value .. "|+" .. p.Name
                    end)
                    "#,
                ),
        );
    }
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi(0, &mut (), false, None);
    tick(&mut game, 30);

    assert_eq!(game.play.as_ref().unwrap().client_count, 0);
    let log0 = eval_server(&mut game, "game:GetService('ReplicatedStorage').ServerJoinLog.Value");
    assert_eq!(
        log0, "true:false:0",
        "0-player Server & Clients must have IsServer=true, IsRunMode=false, 0 players"
    );

    // Late-join Player1.
    let idx1 = game.add_play_client(&mut ()).expect("add Player1");
    assert_eq!(idx1, 0);
    tick(&mut game, 12);
    let log1 = eval_server(&mut game, "game:GetService('ReplicatedStorage').ServerJoinLog.Value");
    assert!(log1.contains("|+Player1:-1"), "Server PlayerAdded must fire for late-joined Player1: {log1}");

    // Late-join Player2 after Player1 already has Secret_Player1 in PlayerGui.
    let idx2 = game.add_play_client(&mut ()).expect("add Player2");
    assert_eq!(idx2, 1);
    tick(&mut game, 12);
    let log2 = eval_server(&mut game, "game:GetService('ReplicatedStorage').ServerJoinLog.Value");
    assert!(log2.contains("|+Player2:-2"), "Server PlayerAdded must fire for late-joined Player2: {log2}");

    // Player1's LocalScript must have observed Player2's late-join via Players.PlayerAdded.
    let p1_seen = eval_client(
        &mut game,
        0,
        "game:GetService('Players').LocalPlayer.SeenJoins.Value",
    );
    assert!(
        p1_seen.contains("|+Player2"),
        "Existing Player1 client must receive Players.PlayerAdded(Player2), got: {p1_seen}"
    );

    // Privacy isolation: Player2 must see Player1, its own Secret_Player2, and NOT Player1's PlayerGui/Secret_Player1.
    let p2_check = eval_client(
        &mut game,
        1,
        r#"(function()
            local Players = game:GetService("Players")
            local p1 = Players:FindFirstChild("Player1")
            local me = Players.LocalPlayer
            local own_secret = me:FindFirstChild("PlayerGui") and me.PlayerGui:FindFirstChild("Secret_Player2") ~= nil
            local leaked_pg = p1 and p1:FindFirstChild("PlayerGui") ~= nil
            return tostring(p1 ~= nil) .. ":" .. tostring(own_secret) .. ":" .. tostring(leaked_pg)
        end)()"#,
    );
    assert_eq!(
        p2_check, "true:true:false",
        "Late-joining Player2 must see Player1 and its own PlayerGui, but NOT Player1's private PlayerGui"
    );

    game.stop_play(&mut ());
}

/// Live client disconnect (`remove_play_client`) fires `CharacterRemoving` and
/// `Players.PlayerRemoving` on Server and surviving clients, destroys the
/// departed Player & Character, releases `NetworkOwnership`, fails pending
/// `InvokeClient` calls with `"Player disconnected"`, and uses monotonic
/// naming (`Player3`) when a new client joins afterward.
#[test]
fn multi_client_live_disconnect_lifecycle() {
    let mut game = Game::new(None);
    {
        let root = game.doc.dom.root_ref();
        let rs = game.doc.find_child(root, "ReplicatedStorage").unwrap();
        game.doc.dom.insert(
            rs,
            InstanceBuilder::new("RemoteFunction").with_name("SlowPing"),
        );
        let ws = game.doc.workspace().unwrap();
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("OwnedPart")
                .with_property("Anchored", rbx_dom_weak::types::Variant::Bool(false))
                .with_property(
                    "CFrame",
                    rbx_dom_weak::types::Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, 20.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("DisconnectTestServer")
                .with_property(
                    "Source",
                    r#"
                    local Players = game:GetService("Players")
                    local RS = game:GetService("ReplicatedStorage")
                    local log = Instance.new("StringValue")
                    log.Name = "DisconnectLog"
                    log.Value = ""
                    log.Parent = RS

                    Players.PlayerAdded:Connect(function(p)
                        p.CharacterRemoving:Connect(function(c)
                            log.Value = log.Value .. "|char_rem:" .. p.Name
                        end)
                        if p.Name == "Player1" then
                            workspace:WaitForChild("OwnedPart"):SetNetworkOwner(p)
                            task.spawn(function()
                                local ok, err = pcall(function()
                                    return RS.SlowPing:InvokeClient(p, "hello")
                                end)
                                log.Value = log.Value .. "|invoke:" .. tostring(ok) .. ":" .. tostring(err)
                            end)
                        end
                    end)
                    Players.PlayerRemoving:Connect(function(p)
                        log.Value = log.Value .. "|plr_rem:" .. p.Name
                    end)
                    "#,
                ),
        );
        let sp = game.doc.find_child(root, "StarterPlayer").unwrap();
        let sps = game
            .doc
            .find_child(sp, "StarterPlayerScripts")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"))
            });
        game.doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("DisconnectTestClient")
                .with_property(
                    "Source",
                    r#"
                    local Players = game:GetService("Players")
                    local me = Players.LocalPlayer
                    local v = Instance.new("StringValue")
                    v.Name = "RemLog"
                    v.Value = ""
                    v.Parent = me
                    Players.PlayerRemoving:Connect(function(p)
                        v.Value = v.Value .. "|rem:" .. p.Name
                    end)
                    "#,
                ),
        );
    }
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 15);

    // Disconnect Player1 (slot 0) while Player2 stays connected.
    assert!(game.remove_play_client(0, &mut ()));
    tick(&mut game, 5);

    assert_eq!(game.play.as_ref().unwrap().client_count, 1);
    assert_eq!(game.play.as_ref().unwrap().client_names, vec!["Player2".to_string()]);

    let srv_log = eval_server(&mut game, "game:GetService('ReplicatedStorage').DisconnectLog.Value");
    assert!(srv_log.contains("|char_rem:Player1"), "CharacterRemoving must fire: {srv_log}");
    assert!(srv_log.contains("|plr_rem:Player1"), "Server PlayerRemoving must fire: {srv_log}");
    assert!(
        srv_log.contains("|invoke:false:Player disconnected"),
        "Pending InvokeClient must fail on disconnect: {srv_log}"
    );

    // Player1 must be gone from Server Players and Workspace, and OwnedPart owner cleared.
    let srv_after = eval_server(
        &mut game,
        r#"(function()
            local Players = game:GetService("Players")
            local p1 = Players:FindFirstChild("Player1")
            local c1 = workspace:FindFirstChild("Player1")
            local owner = workspace.OwnedPart:GetNetworkOwner()
            return tostring(p1 == nil) .. ":" .. tostring(c1 == nil) .. ":" .. tostring(owner ~= nil and owner.Name == "Player1")
        end)()"#,
    );
    assert_eq!(srv_after, "true:true:false", "Departed Player1 & character & ownership must be cleaned up");

    // Surviving Player2 (now slot 0) must have received PlayerRemoving(Player1) and removed Player1.
    let p2_after = eval_client(
        &mut game,
        0,
        r#"(function()
            local Players = game:GetService("Players")
            local rem = Players.LocalPlayer.RemLog.Value
            local p1 = Players:FindFirstChild("Player1")
            return rem .. "|" .. tostring(p1 == nil)
        end)()"#,
    );
    assert!(p2_after.contains("|rem:Player1"), "Surviving Player2 must fire PlayerRemoving(Player1): {p2_after}");
    assert!(p2_after.ends_with("|true"), "Surviving Player2 must replicate removal of Player1: {p2_after}");

    // Adding a new client now assigns monotonic Player3 (UserId -3).
    let idx3 = game.add_play_client(&mut ()).expect("add Player3");
    assert_eq!(idx3, 1);
    assert_eq!(game.play.as_ref().unwrap().client_names, vec!["Player2".to_string(), "Player3".to_string()]);
    assert_eq!(game.play.as_ref().unwrap().client_user_ids, vec![-2, -3]);

    // Disconnect both remaining clients down to 0 — Server must keep ticking cleanly.
    assert!(game.remove_play_client(1, &mut ()));
    assert!(game.remove_play_client(0, &mut ()));
    assert_eq!(game.play.as_ref().unwrap().client_count, 0);
    tick(&mut game, 5);
    assert!(game.play.is_some(), "Server session must stay alive at 0 clients");

    game.stop_play(&mut ());
}

/// Threaded multi-window mode preserves stable `client_id` across disconnects,
/// forwards Explorer/Properties edits made to an inspected Client window's doc,
/// and supports live add/remove through the worker thread.
#[test]
fn multi_client_threaded_add_remove_and_client_window_edits() {
    let mut game = Game::new(None);
    {
        let root = game.doc.dom.root_ref();
        let sg = game.doc.find_child(root, "StarterGui").unwrap();
        game.doc.dom.insert(
            sg,
            InstanceBuilder::new("ScreenGui")
                .with_name("InspectHud")
                .with_property("Enabled", rbx_dom_weak::types::Variant::Bool(true)),
        );
    }
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_threaded(2, &mut (), false, None);
    let _ = game.on_play_worker(|g| {
        g.play_shows_client = false;
        g.server_front();
        if let Some(s) = g.play.as_mut() {
            s.multi_window = true;
            s.showing = Side::Server;
            s.focused_client = Some(0);
        }
        g.sync_audio_mutes();
        g.shown_front();
    });

    let ctx = egui::Context::default();
    for _ in 0..42 {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }

    {
        let s = game.play.as_ref().unwrap();
        assert_eq!(s.client_windows.len(), 2);
        assert_eq!(s.client_windows[0].client_id, 1);
        assert_eq!(s.client_windows[1].client_id, 2);
    }

    // Simulate inspecting & editing Player2's `InspectHud.Enabled = false` in Properties.
    {
        let win2 = &mut game.play.as_mut().unwrap().client_windows[1];
        let players = win2.doc.find_child(win2.doc.dom.root_ref(), "Players").unwrap();
        let lp = match win2.doc.prop(players, "LocalPlayer") {
            Some(rbx_dom_weak::types::Variant::Ref(r)) if r.is_some() => r,
            other => panic!("missing Player2 LocalPlayer: {other:?}"),
        };
        let pg = win2.doc.find_child(lp, "PlayerGui").unwrap();
        let hud = win2.doc.find_named(pg, "InspectHud").expect("InspectHud");
        win2.doc
            .dom
            .get_by_ref_mut(hud)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("Enabled"), rbx_dom_weak::types::Variant::Bool(false));
        win2.doc.mark_prop(hud, rbx_dom_weak::ustr("Enabled"));
    }
    game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);

    // Player2's live worker VM saw Enabled == false; Player1 still has Enabled == true.
    let p2_enabled = eval_client(
        &mut game,
        1,
        "tostring(game:GetService('Players').LocalPlayer.PlayerGui.InspectHud.Enabled)",
    );
    let p1_enabled = eval_client(
        &mut game,
        0,
        "tostring(game:GetService('Players').LocalPlayer.PlayerGui.InspectHud.Enabled)",
    );
    assert_eq!(p2_enabled, "false", "Client window doc edit must apply live to Player2");
    assert_eq!(p1_enabled, "true", "Client window doc edit must not leak to Player1");

    // Disconnect Player1 via worker; Player2 must keep stable client_id == 2!
    assert!(game.remove_play_client(0, &mut ()));
    {
        let s = game.play.as_ref().unwrap();
        assert_eq!(s.client_count, 1);
        assert_eq!(s.client_windows.len(), 1);
        assert_eq!(s.client_windows[0].client_id, 2);
        assert_eq!(s.client_windows[0].name, "Player2");
    }

    // Add Player3 via worker; gets stable client_id == 3 and opens focused.
    let added = game.add_play_client(&mut ()).expect("add Player3 via worker");
    assert_eq!(added, 1);
    {
        let s = game.play.as_ref().unwrap();
        assert_eq!(s.client_count, 2);
        assert_eq!(s.client_windows.len(), 2);
        assert_eq!(s.client_windows[0].client_id, 2);
        assert_eq!(s.client_windows[1].client_id, 3);
        assert_eq!(s.client_windows[1].name, "Player3");
    }

    game.stop_play(&mut ());
}

/// `--luau client:N` parses 1-based targets cleanly, dispatches to the right
/// client on the default threaded Play worker, and errors cleanly when N exceeds
/// active clients.
#[test]
fn multi_client_harness_luau_client_targeting() {
    use crate::run_harness::{HarnessAction, HarnessInput, RunHarness};

    assert!(matches!(
        HarnessAction::parse_luau("server", "return".into()),
        Ok(HarnessAction::Luau(true, _))
    ));
    assert!(matches!(
        HarnessAction::parse_luau("client", "return".into()),
        Ok(HarnessAction::Luau(false, _))
    ));
    assert!(matches!(
        HarnessAction::parse_luau("client:2", "return".into()),
        Ok(HarnessAction::LuauClient(2, _))
    ));
    assert!(HarnessAction::parse_luau("client:0", "return".into()).is_err());
    assert!(HarnessAction::parse_luau("client:abc", "return".into()).is_err());

    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.allow_multi_window = false;
    game.start_play_multi_threaded(2, &mut (), false, None);
    assert!(game.has_play_worker());
    tick(&mut game, 35);

    let now = rustudio_core::sim_clock::now();
    let mut harness = RunHarness {
        input: HarnessInput {
            actions: vec![
                (0.0, HarnessAction::parse_luau("server", "_G.srv = 'ok'".into()).unwrap()),
                (0.0, HarnessAction::parse_luau("client:1", "_G.tag = 'p1:' .. game:GetService('Players').LocalPlayer.Name".into()).unwrap()),
                (0.0, HarnessAction::parse_luau("client:2", "_G.tag = 'p2:' .. game:GetService('Players').LocalPlayer.Name".into()).unwrap()),
            ],
            ..Default::default()
        },
        shot_after: None,
        log_out: None,
        started: now,
        screenshot: None,
        screenshot_requested: false,
        start_play: false,
        bench: None,
        profile: None,
        camera: None,
        shots: Vec::new(),
        shot_next: 0,
        shot_lines: Vec::new(),
        from_play: false,
        play_started: Some(now),
        play_game_time: Some(1.0),
        frame_ms: Vec::new(),
        last_frame: None,
        no_ui: true,
        no_render: true,
        show_core_gui: false,
        show_core_gui_explicit: true,
        end_after: None,
        fail_on_error: false,
        result: None,
        end_value: None,
        run_frames: Vec::new(),
        run_last: None,
        run_playing: true,
        finished: false,
        held: 0.0,
    };

    assert_eq!(harness.tick_before_shot(&mut game, 16.0), None);
    assert!(harness.input.actions.is_empty());
    assert_eq!(eval_server(&mut game, "_G.srv"), "ok");
    assert_eq!(eval_client(&mut game, 0, "_G.tag"), "p1:Player1");
    assert_eq!(eval_client(&mut game, 1, "_G.tag"), "p2:Player2");

    // Out-of-range client index reports a clean error instead of running on another client.
    let err = game.run_luau_client(2, "return 1").expect("out-of-range client should error");
    assert!(err.contains("client:3 does not exist"), "unexpected error: {err}");

    game.stop_play(&mut ());
}

/// Regression test: in multi-window Server & Clients mode, each Client window
/// must sync its own 3D `win.scene` from `win.doc` so LocalScript changes
/// (hiding `LightingChanger`/zone boxes with `Transparency = 1`, moving local
/// parts, or spawning `ClientParts`) appear in that Client's window while the
/// Server viewport continues showing the Server DataModel's parts.
#[test]
fn multi_window_client_scene_reflects_local_script_hide_move_and_spawn() {
    let mut game = Game::new(None);
    {
        let root = game.doc.dom.root_ref();
        let ws = game.doc.find_child(root, "Workspace").expect("Workspace");
        game.doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("LightingChanger")
                .with_property("Anchored", rbx_dom_weak::types::Variant::Bool(true))
                .with_property("Transparency", rbx_dom_weak::types::Variant::Float32(0.5))
                .with_property(
                    "CFrame",
                    rbx_dom_weak::types::Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, 5.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );
        game.doc.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("ClientMover")
                .with_property("Anchored", rbx_dom_weak::types::Variant::Bool(true))
                .with_property(
                    "CFrame",
                    rbx_dom_weak::types::Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(2.0, 5.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );
        let sp = game.doc.find_child(root, "StarterPlayer").expect("StarterPlayer");
        let sps = game.doc.find_child(sp, "StarterPlayerScripts").expect("StarterPlayerScripts");
        game.doc.dom.insert(
            sps,
            rbx_dom_weak::InstanceBuilder::new("LocalScript")
                .with_name("HideAndMoveLocal")
                .with_property(
                    "Source",
                    rbx_dom_weak::types::Variant::String(
                        "local lc = workspace:WaitForChild('LightingChanger')\n\
                         lc.Transparency = 1\n\
                         local mv = workspace:WaitForChild('ClientMover')\n\
                         mv.CFrame = CFrame.new(50, 20, 0)\n\
                         local p = Instance.new('Part')\n\
                         p.Name = 'LocalOnlyBox'\n\
                         p.Anchored = true\n\
                         p.CFrame = CFrame.new(-10, 5, 0)\n\
                         p.Parent = workspace\n"
                            .into(),
                    ),
                ),
        );
    }
    game.fixed_dt = Some(1.0 / 60.0);
    game.allow_multi_window = true;
    game.start_play_multi_threaded(2, &mut (), false, None);
    let _ = game.on_play_worker(|g| {
        g.play_shows_client = false;
        g.server_front();
        if let Some(s) = g.play.as_mut() {
            s.multi_window = true;
            s.showing = Side::Server;
            s.focused_client = Some(0);
        }
        g.sync_audio_mutes();
        g.shown_front();
    });
    let ctx = egui::Context::default();
    for _ in 0..30 {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }

    // Sync Server scene from Server's `game.doc`: LightingChanger is still visible (alpha 0.5),
    // ClientMover is still at x=2, and LocalOnlyBox does not exist on Server.
    game.scene.sync(&mut game.doc);
    let s_ws = game.doc.find_child(game.doc.dom.root_ref(), "Workspace").expect("server ws");
    let s_lc = game.doc.find_named(s_ws, "LightingChanger").expect("server LightingChanger");
    let s_mv = game.doc.find_named(s_ws, "ClientMover").expect("server ClientMover");
    assert!(game.doc.find_named(s_ws, "LocalOnlyBox").is_none());
    let s_lc_sp = game.scene.get(s_lc).expect("server LightingChanger in server scene");
    assert!((s_lc_sp.draw.alpha - 0.5).abs() < 0.05, "server alpha={}", s_lc_sp.draw.alpha);
    let s_mv_sp = game.scene.get(s_mv).expect("server ClientMover in server scene");
    assert!((s_mv_sp.xf.pos.x - 2.0).abs() < 0.1, "server mover x={}", s_mv_sp.xf.pos.x);

    // Sync Client 0's per-window scene from `win.doc`: LightingChanger is hidden (alpha 0),
    // ClientMover moved to x=50, and LocalOnlyBox exists in Client's scene.
    let win0 = &mut game.play.as_mut().unwrap().client_windows[0];
    win0.scene.sync(&mut win0.doc);
    let c_ws = win0.doc.find_child(win0.doc.dom.root_ref(), "Workspace").expect("client ws");
    let c_lc = win0.doc.find_named(c_ws, "LightingChanger").expect("client LightingChanger");
    let c_mv = win0.doc.find_named(c_ws, "ClientMover").expect("client ClientMover");
    let c_local = win0.doc.find_named(c_ws, "LocalOnlyBox").expect("client LocalOnlyBox");
    let c_lc_hidden = win0.scene.get(c_lc).is_none_or(|sp| sp.draw.alpha <= 0.01);
    assert!(c_lc_hidden, "Client LightingChanger must be hidden in win.scene");
    let c_mv_sp = win0.scene.get(c_mv).expect("client ClientMover in win.scene");
    assert!((c_mv_sp.xf.pos.x - 50.0).abs() < 0.1, "client mover x={}", c_mv_sp.xf.pos.x);
    let c_local_sp = win0.scene.get(c_local).expect("client LocalOnlyBox in win.scene");
    assert!((c_local_sp.xf.pos.x - (-10.0)).abs() < 0.1, "client local box x={}", c_local_sp.xf.pos.x);

    game.stop_play(&mut ());
}

/// Regression test for single-threaded / WASM multi-window "Server & Clients"
/// mode: both Player1 (`idx = 0`) and Player2 (`idx = 1`) must receive right-click
/// camera grab (`mouse_behavior == 2`, `win.game_grab.is_some()`), rotate their
/// own `win.cam`, and update `viewed_client` / `last_pointer` when focus moves
/// between clients through `render_client_window_opts` + `play_tick`.
#[test]
fn multi_client_direct_both_players_orbit_camera_via_client_windows() {
    if rustudio_core::default_scripts::studio_dir().is_none() {
        return;
    }
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 20);
    game.show_play_side(Side::Server, &mut ());
    {
        let s = game.play.as_mut().unwrap();
        s.multi_window = true;
        s.showing = Side::Server;
        s.focused_client = Some(0);
        s.client_windows = vec![
            crate::play::ClientWindowState::new(1, "Player1".into()),
            crate::play::ClientWindowState::new(2, "Player2".into()),
        ];
    }
    let ctx = egui::Context::default();
    let started = rustudio_core::sim_clock::now();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    let render_and_tick = |g: &mut Game, idx: usize, events: Vec<egui::Event>| {
        let raw = egui::RawInput {
            focused: true,
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                g.render_client_window_opts(ui, idx, started, 1.0 / 60.0, true, true);
            });
        });
        out.textures_delta.clear();
        g.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    };

    // Sync initial snapshots into both ClientWindowStates.
    game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);

    for idx in [0usize, 1usize] {
        game.play.as_mut().unwrap().focused_client = Some(idx);
        let center = egui::pos2(400.0, 300.0);
        // Hover once so egui registers pointer inside viewport.
        render_and_tick(&mut game, idx, vec![egui::Event::PointerMoved(center)]);
        let fwd_before = game.play.as_ref().unwrap().client_windows[idx].cam.forward();

        // Press RMB inside client viewport.
        render_and_tick(
            &mut game,
            idx,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Secondary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        // Tick a couple frames while holding RMB so Lua sets MouseBehavior = LockCurrentPosition (2).
        for _ in 0..3 {
            render_and_tick(&mut game, idx, vec![egui::Event::PointerMoved(center)]);
        }
        assert_eq!(
            game.play.as_ref().unwrap().client_windows[idx].mouse_behavior,
            2,
            "Player{} should enter MouseBehavior.LockCurrentPosition on RMB",
            idx + 1
        );
        assert_eq!(
            game.play.as_ref().unwrap().viewed_client,
            idx,
            "direct multi-window focus must advance viewed_client to Player{}",
            idx + 1
        );

        // Drag mouse with raw MouseMoved deltas (simulating HTML5 Pointer Lock / raw mouse input).
        for step in 1..=6 {
            let p = egui::pos2(center.x + (step as f32) * 15.0, center.y);
            render_and_tick(
                &mut game,
                idx,
                vec![
                    egui::Event::PointerMoved(p),
                    egui::Event::MouseMoved(egui::vec2(25.0, 0.0)),
                ],
            );
        }
        let win = &game.play.as_ref().unwrap().client_windows[idx];
        assert!(
            win.game_grab.is_some(),
            "Player{} should hold game_grab during RMB orbit",
            idx + 1
        );
        let fwd_after = win.cam.forward();
        let dot = fwd_before.dot(fwd_after).clamp(-1.0, 1.0);
        let angle_deg = dot.acos().to_degrees();
        assert!(
            angle_deg > 5.0,
            "Player{} camera should rotate on RMB drag (before={fwd_before:?}, after={fwd_after:?}, angle={angle_deg:.2} deg)",
            idx + 1
        );

        // Release RMB.
        render_and_tick(
            &mut game,
            idx,
            vec![egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Secondary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        render_and_tick(&mut game, idx, vec![egui::Event::PointerMoved(center)]);
        assert_eq!(
            game.play.as_ref().unwrap().client_windows[idx].mouse_behavior,
            0,
            "Player{} should release MouseBehavior after RMB up",
            idx + 1
        );
    }
    game.stop_play(&mut ());
}

/// Each client of a Server & Clients session sends its own character's
/// Humanoid MoveDirection and Jump to the server, and resets its own
/// PlayerGui when its own Character changes, before its CharacterAdded
/// fires; another client's PlayerGui is left alone.
#[test]
fn multi_client_owner_props_and_gui_reset_are_per_client() {
    let mut game = Game::new(None);
    game.fixed_dt = Some(1.0 / 60.0);
    game.start_play_multi_joined(2);
    tick(&mut game, 30);
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            _G.moves, _G.jumps = {}, {}
            for _, p in game:GetService("Players"):GetPlayers() do
                local hum = p.Character.Humanoid
                _G.moves[p.Name], _G.jumps[p.Name] = 0, 0
                hum:GetPropertyChangedSignal("MoveDirection"):Connect(function() _G.moves[p.Name] += 1 end)
                hum:GetPropertyChangedSignal("Jump"):Connect(function()
                    if hum.Jump then _G.jumps[p.Name] += 1 end
                end)
            end
            "#,
        ),
        None
    );
    for (idx, dir) in [(0, "Vector3.new(1, 0, 0)"), (1, "Vector3.new(0, 0, -1)")] {
        let code = format!(
            r#"
            local hum = game.Players.LocalPlayer.Character.Humanoid
            game:GetService("RunService").RenderStepped:Connect(function() hum:Move({dir}) end)
            "#
        );
        assert_eq!(game.run_luau_client(idx, &code), None);
    }
    assert_eq!(game.run_luau_client(1, "game.Players.LocalPlayer.Character.Humanoid.Jump = true"), None);
    tick(&mut game, 5);
    assert_eq!(
        game.run_luau(
            Side::Server,
            r#"
            local ps = game:GetService("Players")
            local m1 = ps.Player1.Character.Humanoid.MoveDirection
            local m2 = ps.Player2.Character.Humanoid.MoveDirection
            assert(m1.X > 0.99, "Player1 MoveDirection " .. tostring(m1))
            assert(m2.Z < -0.99, "Player2 MoveDirection " .. tostring(m2))
            assert(_G.moves.Player1 >= 1 and _G.moves.Player2 >= 1, "MoveDirection Changed on the server")
            assert(_G.jumps.Player1 == 0, "Player1 never jumped: " .. _G.jumps.Player1)
            assert(_G.jumps.Player2 >= 1, "Player2's Jump reached the server")
            "#,
        ),
        None
    );

    for idx in 0..2 {
        assert_eq!(
            game.run_luau_client(
                idx,
                r#"
                local lp = game:GetService("Players").LocalPlayer
                _G.adds = 0
                lp.CharacterAdded:Connect(function()
                    _G.adds += 1
                    local g = Instance.new("ScreenGui"); g.Name = "Hud" .. _G.adds; g.Parent = lp.PlayerGui
                end)
                local old = Instance.new("ScreenGui"); old.Name = "Old"; old.Parent = lp.PlayerGui
                "#,
            ),
            None
        );
    }
    assert_eq!(game.run_luau(Side::Server, "game:GetService('Players').Player2:LoadCharacter()"), None);
    tick(&mut game, 30);
    assert_eq!(
        game.run_luau_client(
            1,
            r#"
            local pg = game:GetService("Players").LocalPlayer.PlayerGui
            assert(_G.adds == 1, "Player2 CharacterAdded " .. _G.adds)
            assert(pg:FindFirstChild("Hud1"), "the HUD Player2's CharacterAdded made went")
            assert(pg:FindFirstChild("Old") == nil, "Player2's old GUI survived its respawn")
            "#,
        ),
        None
    );
    assert_eq!(
        game.run_luau_client(
            0,
            r#"
            local pg = game:GetService("Players").LocalPlayer.PlayerGui
            assert(_G.adds == 0, "Player1 CharacterAdded " .. _G.adds)
            assert(pg:FindFirstChild("Old"), "Player1's GUI went with Player2's respawn")
            "#,
        ),
        None
    );
}
