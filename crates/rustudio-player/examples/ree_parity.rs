//! In-process differential parity runner comparing rustudio against expected
//! Roblox Studio outputs from `roblox-engine-emulator` (`tools/parity/`).
//!
//! Pass `--ree <path-to-ree-checkout>` or set `REE_PARITY_DIR` to the root of a
//! `roblox-engine-emulator` checkout.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbx_dom_weak::types::{CFrame, Enum, Variant, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::doc::Document;
use rustudio_core::log::Level;
use rustudio_engine::runtime::signal_timing::SignalMode;
use rustudio_engine::runtime::{security, RunMode, Runtime, Side, World};
use rustudio_player::game::Game;

const RESULT_PREFIX: &str = "@@WORKER_RESULT@@";
const PARITY_LINE_PREFIX: &str = "@@P@@";
const PARITY_LINE_SUFFIX: &str = "@@E@@";
const PARITY_DONE_MARKER: &str = "@@DONE@@";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Client,
    Server,
    Loopback,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Client => "client",
            Mode::Server => "server",
            Mode::Loopback => "loopback",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "client" => Some(Mode::Client),
            "server" => Some(Mode::Server),
            "loopback" => Some(Mode::Loopback),
            _ => None,
        }
    }
}

#[derive(Default, Debug, Clone)]
struct ProbeOpts {
    identity: Option<u8>,
    context: Option<String>,
    studio: Option<bool>,
    timeout: Option<f64>,
    clients: usize,
    players: usize,
    joints_off: bool,
    physics_on: bool,
    device: Option<String>,
    rendered: bool,
    topbar: Option<String>,
    capture: Option<String>,
    flag: Option<String>,
}

impl ProbeOpts {
    fn parse(src: &str) -> Self {
        let mut opts = Self {
            clients: 1,
            players: 1,
            ..Default::default()
        };
        for line in src.lines().take(8) {
            if let Some(pos) = line.find("--") {
                let after = line[pos + 2..].trim_start();
                if let Some(rest) = after.strip_prefix("parity:") {
                    for word in rest.split_whitespace() {
                        if let Some((k, v)) = word.split_once('=') {
                            match k {
                                "identity" => {
                                    // Roblox Studio identity 4 is the command bar (Plugin without
                                    // RobloxScript), which corresponds to rustudio's `COMMAND` (1)
                                    // (rustudio uses 4 for `CORE`/RobloxScript).
                                    opts.identity = v.parse::<u8>().ok().map(|id| match id {
                                        4 => security::COMMAND,
                                        other => other,
                                    });
                                }
                                "context" => opts.context = Some(v.to_string()),
                                "studio" => opts.studio = Some(v != "false"),
                                "timeout" => opts.timeout = v.parse().ok(),
                                "clients" => {
                                    if let Ok(n) = v.parse::<usize>() {
                                        opts.clients = n.max(1);
                                    }
                                }
                                "players" => {
                                    if let Ok(n) = v.parse::<usize>() {
                                        opts.players = n.max(1);
                                    }
                                }
                                "joints" => opts.joints_off = v == "off",
                                "physics" => opts.physics_on = v == "on",
                                "device" => opts.device = Some(v.to_string()),
                                "topbar" => opts.topbar = Some(v.to_string()),
                                "capture" => opts.capture = Some(v.to_string()),
                                "flag" => opts.flag = Some(v.to_string()),
                                _ => {}
                            }
                        } else {
                            match word {
                                "rendered" => opts.rendered = true,
                                "topbar" => opts.topbar = Some("default".to_string()),
                                _ => {}
                            }
                        }
                    }
                    break;
                }
            }
        }
        opts
    }

    fn is_server_probe(&self) -> bool {
        self.device.is_none()
            && !self.rendered
            && self.context.is_none()
            && self.topbar.is_none()
            && self.capture.as_deref() != Some("hand")
    }
}

#[derive(Debug, Clone)]
struct ProbeOutcome {
    mode: String,
    name: String,
    total: usize,
    same: usize,
    missing: usize,
    extra: usize,
    done: bool,
    status: String,
    elapsed_ms: u64,
    error: Option<String>,
    diff_lines: Vec<String>,
}

fn to_json_outcome(o: &ProbeOutcome) -> serde_json::Value {
    serde_json::json!({
        "mode": o.mode,
        "name": o.name,
        "total": o.total,
        "same": o.same,
        "missing": o.missing,
        "extra": o.extra,
        "done": o.done,
        "status": o.status,
        "elapsed_ms": o.elapsed_ms,
        "error": o.error,
        "diff": o.diff_lines,
    })
}

fn from_json_outcome(v: &serde_json::Value) -> Option<ProbeOutcome> {
    Some(ProbeOutcome {
        mode: v.get("mode")?.as_str()?.to_string(),
        name: v.get("name")?.as_str()?.to_string(),
        total: v.get("total")?.as_u64()? as usize,
        same: v.get("same")?.as_u64()? as usize,
        missing: v.get("missing")?.as_u64()? as usize,
        extra: v.get("extra")?.as_u64()? as usize,
        done: v.get("done")?.as_bool()?,
        status: v.get("status")?.as_str()?.to_string(),
        elapsed_ms: v.get("elapsed_ms")?.as_u64()?,
        error: v.get("error").and_then(|e| e.as_str()).map(String::from),
        diff_lines: v
            .get("diff")
            .and_then(|d| d.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

fn read_expected(ree: &Path, mode: Mode, name: &str) -> Option<Vec<String>> {
    let base = ree.join("tools/parity/expected");
    let path = match mode {
        Mode::Client => base.join(format!("{name}.txt")),
        Mode::Server => base.join("server").join(format!("{name}.txt")),
        Mode::Loopback => base.join("loopback").join(format!("{name}.txt")),
    };
    let text = std::fs::read_to_string(path).ok()?;
    let norm = text.replace("\r\n", "\n");
    let mut lines: Vec<&str> = norm.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    Some(
        lines
            .into_iter()
            .filter(|l| !l.starts_with("# "))
            .map(String::from)
            .collect(),
    )
}

fn list_probes(ree: &Path, mode: Mode) -> Vec<String> {
    let dir = match mode {
        Mode::Client | Mode::Server => ree.join("tools/parity/probes"),
        Mode::Loopback => ree.join("tools/parity/probes/loopback"),
    };
    let mut names = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return names;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(stem) = fname.strip_suffix(".luau") else {
            continue;
        };
        if mode == Mode::Server {
            let Ok(src) = std::fs::read_to_string(&p) else {
                continue;
            };
            if !ProbeOpts::parse(&src).is_server_probe() {
                continue;
            }
        }
        if read_expected(ree, mode, stem).is_some() {
            names.push(stem.to_string());
        }
    }
    names.sort();
    names
}

fn ensure_combined_assets(ree: &Path) -> PathBuf {
    let out = std::env::temp_dir().join("rustudio-ree-parity-assets");
    let _ = std::fs::create_dir_all(&out);
    for sub in ["tools/parity/animations", "tools/parity/clips"] {
        let src_dir = ree.join(sub);
        if let Ok(rd) = std::fs::read_dir(&src_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("rbxmx") {
                    if let Some(name) = p.file_name() {
                        let dst = out.join(name);
                        if !dst.exists() {
                            #[cfg(unix)]
                            let _ = std::os::unix::fs::symlink(&p, &dst);
                            #[cfg(not(unix))]
                            let _ = std::fs::copy(&p, &dst);
                        }
                    }
                }
            }
        }
    }
    out
}

fn build_single_body(prelude: &str, probe_src: &str) -> String {
    let harness_print = format!(
        r#"local __ParityLines, __ParityRealPrint = {{}}, print
local function print(...)
	local Parts = table.pack(...)
	for Index = 1, Parts.n do
		Parts[Index] = tostring(Parts[Index])
	end
	table.insert(__ParityLines, table.concat(Parts, " ", 1, Parts.n))
end"#
    );
    let harness_flush = format!(
        r#"for _, Line in __ParityLines do
	__ParityRealPrint("{PARITY_LINE_PREFIX}" .. Line .. "{PARITY_LINE_SUFFIX}")
end
__ParityRealPrint("{PARITY_DONE_MARKER}")"#
    );
    format!(
        "{harness_print}\n{prelude}\nP.base = debug.info(1, \"l\") local __ParityOk, __ParityError = pcall(function()\n{probe_src}\nend)\nif not __ParityOk then\n\tprint(\"probe-error \" .. P.err(__ParityError))\nend\n{harness_flush}\n"
    )
}

fn build_loopback_side(
    prelude: &str,
    loopback_helpers: &str,
    probe_src: &str,
    side: &str,
    clients: usize,
    extra_dummy_players: bool,
) -> String {
    let norm = probe_src.replace("\r\n", "\n");
    let mut section = "both";
    let mut kept = Vec::new();
    for line in norm.split('\n') {
        let trimmed = line.trim_end();
        if trimmed == "--- server" {
            section = "server";
            kept.push(line);
        } else if trimmed == "--- client" {
            section = "client";
            kept.push(line);
        } else if section == "both" || section == side {
            kept.push(line);
        } else {
            kept.push("");
        }
    }
    let header = if clients > 1 {
        format!("local __LoopbackClients = {clients}\n")
    } else {
        String::new()
    };
    let collect = r#"local __LoopbackLines, __LoopbackRealPrint = {}, print
local function print(...)
	local Parts = table.pack(...)
	for Index = 1, Parts.n do
		Parts[Index] = tostring(Parts[Index])
	end
	table.insert(__LoopbackLines, table.concat(Parts, " ", 1, Parts.n))
end"#;
    let dummy_guard = if side == "client" && extra_dummy_players {
        format!("if game:GetService(\"Players\").LocalPlayer.UserId > {clients} then return end\n")
    } else {
        String::new()
    };
    let emit_print = format!(
        "local function __ParityEmit(line) __LoopbackRealPrint(\"{PARITY_LINE_PREFIX}\" .. tostring(line) .. \"{PARITY_LINE_SUFFIX}\") end"
    );
    let done = if side == "client" {
        if clients > 1 {
            format!("if P.client == 1 then __LoopbackRealPrint(\"{PARITY_DONE_MARKER}\") end")
        } else {
            format!("__LoopbackRealPrint(\"{PARITY_DONE_MARKER}\")")
        }
    } else {
        String::new()
    };
    format!(
        "{dummy_guard}{header}{collect}\n{prelude}\n{loopback_helpers}\n{emit_print}\nP.base = debug.info(1, \"l\") local __ParityOk, __ParityError = pcall(function()\n{}\nend)\nif not __ParityOk then\n\tprint(\"probe-error \" .. P.err(__ParityError))\nend\n__LoopbackFinish(__LoopbackLines, __ParityEmit)\n{done}\n",
        kept.join("\n")
    )
}

fn strip_side_tag(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix('[') {
        if let Some(end) = rest.find("] ") {
            return &rest[end + 2..];
        }
    }
    line
}

fn extract_parity_line(body: &str, lines: &mut Vec<String>, done: &mut bool) {
    if body.starts_with(PARITY_DONE_MARKER) {
        *done = true;
    } else if let Some(rest) = body.strip_prefix(PARITY_LINE_PREFIX) {
        let payload = rest
            .rsplit_once(PARITY_LINE_SUFFIX)
            .map_or(rest, |(left, _)| left);
        if !payload.contains('\n') {
            lines.push(payload.to_string());
        } else {
            for part in payload.split('\n') {
                lines.push(part.to_string());
            }
        }
    }
}

fn drain_parity_logs(
    log: &mut Vec<rustudio_core::log::LogLine>,
    lines: &mut Vec<String>,
    done: &mut bool,
) {
    for entry in log.drain(..) {
        if entry.level != Level::Info {
            continue;
        }
        let body = strip_side_tag(&entry.text);
        extract_parity_line(body, lines, done);
    }
}

fn drain_world_output(
    out: &mut Vec<(Level, String)>,
    lines: &mut Vec<String>,
    done: &mut bool,
) {
    for (level, text) in out.drain(..) {
        if level != Level::Info {
            continue;
        }
        extract_parity_line(&text, lines, done);
    }
}

fn make_parity_doc(
    include_baseplate: bool,
    joints_off: bool,
    load_string: bool,
    character_auto_loads: bool,
) -> Document {
    let mut doc = Document::empty();
    doc.ensure_services();
    let root = doc.dom.root_ref();
    if let Some(r) = doc.dom.get_by_ref_mut(root) {
        r.name = "Game".to_string();
    }
    if !character_auto_loads {
        if let Some(players) = doc.find_child(root, "Players") {
            if let Some(i) = doc.dom.get_by_ref_mut(players) {
                i.properties.insert(ustr("CharacterAutoLoads"), Variant::Bool(false));
            }
        }
    }
    if let Some(ws) = doc.workspace() {
        if let Some(i) = doc.dom.get_by_ref_mut(ws) {
            // SignalBehavior = Deferred (2)
            i.properties.insert(
                ustr("SignalBehavior2"),
                Variant::Enum(Enum::from_u32(2)),
            );
        }
        if include_baseplate {
            doc.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name("Baseplate")
                    .with_property("Anchored", true)
                    .with_property("Size", Vector3::new(512.0, 4.0, 512.0))
                    .with_property(
                        "CFrame",
                        CFrame::new(
                            Vector3::new(0.0, -2.0, 0.0),
                            CFrame::identity().orientation,
                        ),
                    ),
            );
        }
    }
    if joints_off {
        if let Some(sp) = doc.find_child(root, "StarterPlayer") {
            if let Some(i) = doc.dom.get_by_ref_mut(sp) {
                i.properties.insert(
                    ustr("AvatarJointUpgrade_SerializedRollout"),
                    Variant::Enum(Enum::from_u32(1)),
                );
            }
        }
    }
    if load_string {
        if let Some(sss) = doc.find_child(root, "ServerScriptService") {
            if let Some(i) = doc.dom.get_by_ref_mut(sss) {
                i.properties
                    .insert(ustr("LoadStringEnabled"), Variant::Bool(true));
            }
        }
    }
    doc
}

fn run_edit_probe(code: &str, opts: &ProbeOpts, wall_limit: Duration) -> (Vec<String>, bool, Option<String>) {
    let started = Instant::now();
    let mut doc = make_parity_doc(false, false, false, false);
    let sss = doc.find_child(doc.dom.root_ref(), "ServerScriptService").unwrap_or_else(|| doc.dom.root_ref());
    let script_ref = doc.dom.insert(
        sss,
        InstanceBuilder::new("Script")
            .with_name("Probe")
            .with_property("Source", Variant::String(code.to_string())),
    );
    let rt = match Runtime::new() {
        Ok(r) => r,
        Err(e) => return (Vec::new(), false, Some(format!("Runtime::new failed: {e}"))),
    };
    let mut w = World::new(doc, RunMode::Edit);
    w.side = Side::Client;
    w.signal_mode = SignalMode::Deferred;
    rt.enter(w);
    if let Err(e) = rt.bind_globals().and_then(|()| {
        rustudio_engine::runtime::domains::services::wrap_post_bind(&rt.lua)
    }) {
        return (Vec::new(), false, Some(format!("bind_globals failed: {e}")));
    }
    let ident = opts.identity.unwrap_or(security::PLUGIN_IDENT);
    let err = security::with_main_identity(&rt.lua, ident, || {
        let env = rustudio_engine::globals_parity::harness_env(&rt.lua)?;
        if let Ok(sv) = rustudio_engine::runtime::inst_value(&rt.lua, script_ref) {
            let _ = env.set("script", sv);
        }
        let f = rt.lua.load(code).set_name("=ServerScriptService.Probe").set_environment(env).into_function()?;
        let th = rustudio_engine::runtime::domains::assets_cloud::scene::create_thread(&rt.lua, f)?;
        security::set(&th, ident);
        security::set_script(&rt.lua, &th, Some(script_ref));
        th.resume::<mlua::MultiValue>(()).map(|_| ())
    })
    .err()
    .map(|e| rustudio_engine::runtime::describe_error(&e));
    rustudio_engine::runtime::domains::services::flush_output(&rt.lua);
    rt.dispatch();

    let mut lines = Vec::new();
    let mut done = false;
    let mut out_cursor = 0usize;
    let collect_out = |rt: &Runtime, out_cursor: &mut usize, lines: &mut Vec<String>, done: &mut bool| {
        if let Some(w) = rt.world_mut() {
            if w.output.len() > *out_cursor {
                let mut tmp = w.output[*out_cursor..].to_vec();
                *out_cursor = w.output.len();
                drain_world_output(&mut tmp, lines, done);
            }
        }
    };
    collect_out(&rt, &mut out_cursor, &mut lines, &mut done);

    let dt = 1.0 / 60.0;
    let max_steps = 300 * 60;
    let rs_ref = rt
        .world_mut()
        .and_then(|w| w.d().find_child(w.d().dom.root_ref(), "RunService"));
    for _ in 0..max_steps {
        if done || started.elapsed() >= wall_limit {
            break;
        }
        rustudio_core::sim_clock::advance();
        rt.advance_time(dt);
        if let Some(rs) = rs_ref {
            rt.fire(rs, "RenderStepped", vec![mlua::Value::Number(dt)]);
            rt.fire(rs, "PreRender", vec![mlua::Value::Number(dt)]);
            rt.dispatch();
            rt.fire(rs, "Heartbeat", vec![mlua::Value::Number(dt)]);
            rt.dispatch();
        }
        let _ = rustudio_engine::runtime::domains::services::step(&rt.lua, dt);
        rt.dispatch();
        rt.step_timers_body(dt);
        rt.dispatch();
        collect_out(&rt, &mut out_cursor, &mut lines, &mut done);
    }
    let _ = rt.leave();
    (lines, done, err)
}

fn configure_game_for_opts(game: &mut Game, opts: &ProbeOpts) {
    game.fixed_dt = Some(1.0 / 60.0);
    game.show_core_gui = false;
    if opts.device.as_deref() == Some("phone") {
        game.viewport_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(844.0, 390.0));
    } else if opts.device.as_deref() == Some("desktop") || opts.rendered {
        game.viewport_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
    } else if opts.topbar.is_some() {
        game.viewport_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 720.0));
    }
}

fn run_single_probe(
    ree: &Path,
    prelude: &str,
    mode: Mode,
    name: &str,
    wall_limit: Duration,
) -> (Vec<String>, bool, Option<String>) {
    let path = ree.join("tools/parity/probes").join(format!("{name}.luau"));
    let Ok(src) = std::fs::read_to_string(&path) else {
        return (Vec::new(), false, Some(format!("missing probe {}", path.display())));
    };
    let opts = ProbeOpts::parse(&src);
    let code = build_single_body(prelude, &src);

    if mode == Mode::Client && opts.context.as_deref() == Some("edit") {
        return run_edit_probe(&code, &opts, wall_limit);
    }

    rustudio_core::sim_clock::set_active(opts.timeout.is_none());
    let started = Instant::now();
    let mut game = Game::new(None);
    game.doc = make_parity_doc(false, false, mode == Mode::Server, false);
    configure_game_for_opts(&mut game, &opts);

    let ident = opts.identity.unwrap_or(security::GAME);
    let ctx = egui::Context::default();

    let err = match mode {
        Mode::Server => {
            // Roblox Studio server captures run as a Script in a play session
            // with a connected player (matching `Players:GetPlayers()[1]`).
            game.start_play_multi_joined_with_user_ids(&[1]);
            game.log.clear();
            game.run_luau_as(Side::Server, &code, ident)
        }
        Mode::Client => {
            game.start_play_joined();
            // Let the initial character spawn settle before launching the probe
            // (matches Roblox Studio's playing client, where the character and
            // default camera have already spawned before the probe runs).
            for _ in 0..8 {
                rustudio_core::sim_clock::advance();
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
            game.log.clear();
            game.run_luau_as(Side::Client, &code, ident)
        }
        Mode::Loopback => unreachable!(),
    };

    let mut lines = Vec::new();
    let mut done = false;
    drain_parity_logs(&mut game.log, &mut lines, &mut done);

    let max_steps = 300 * 60;
    for _ in 0..max_steps {
        if done || started.elapsed() >= wall_limit {
            break;
        }
        rustudio_core::sim_clock::advance();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        drain_parity_logs(&mut game.log, &mut lines, &mut done);
    }
    game.stop_play(&mut ());
    (lines, done, err)
}

fn run_loopback_probe(
    ree: &Path,
    prelude: &str,
    loopback_helpers: &str,
    name: &str,
    wall_limit: Duration,
) -> (Vec<String>, bool, Option<String>) {
    let path = ree
        .join("tools/parity/probes/loopback")
        .join(format!("{name}.luau"));
    let Ok(src) = std::fs::read_to_string(&path) else {
        return (Vec::new(), false, Some(format!("missing probe {}", path.display())));
    };
    let opts = ProbeOpts::parse(&src);
    let clients = opts.clients.max(1);
    let total_players = opts.players.max(clients);
    let extra_dummy = total_players > clients;

    let server_code = build_loopback_side(prelude, loopback_helpers, &src, "server", clients, false);
    let client_code = build_loopback_side(
        prelude,
        loopback_helpers,
        &src,
        "client",
        clients,
        extra_dummy,
    );

    let include_baseplate = name == "character_tools" || name == "character_spawn";
    rustudio_core::sim_clock::set_active(opts.timeout.is_none());
    let started = Instant::now();
    let mut game = Game::new(None);
    game.doc = make_parity_doc(include_baseplate, opts.joints_off, true, true);
    configure_game_for_opts(&mut game, &opts);

    // Put server script in ServerScriptService (starts before players join)
    // and client script in StarterPlayerScripts (runs on every client on join).
    let root = game.doc.dom.root_ref();
    let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
    game.doc.dom.insert(
        sss,
        InstanceBuilder::new("Script")
            .with_name("__ParityServer")
            .with_property("Source", Variant::String(server_code)),
    );
    let sp = game.doc.find_child(root, "StarterPlayer").unwrap();
    let _ = rustudio_core::default_scripts::insert_player_scripts(&mut game.doc);
    let sps = game.doc.find_child(sp, "StarterPlayerScripts").unwrap();
    game.doc.dom.insert(
        sps,
        InstanceBuilder::new("LocalScript")
            .with_name("__ParityClient")
            .with_property("Source", Variant::String(client_code)),
    );

    let user_ids: Vec<i64> = (1..=total_players as i64).collect();
    if total_players == 1 {
        game.start_play_multi_joined_with_user_ids(&user_ids);
    } else {
        game.start_play_multi_joined_with_user_ids(&user_ids);
    }

    let mut lines = Vec::new();
    let mut done = false;
    drain_parity_logs(&mut game.log, &mut lines, &mut done);

    let ctx = egui::Context::default();
    let max_steps = 120 * 60;
    for _ in 0..max_steps {
        if done || started.elapsed() >= wall_limit {
            break;
        }
        rustudio_core::sim_clock::advance();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        drain_parity_logs(&mut game.log, &mut lines, &mut done);
    }
    game.stop_play(&mut ());
    (lines, done, None)
}

/// Exact LCS line diff matching `tools/parity/run.mjs::diffLines`.
fn diff_lines(expected: &[String], actual: &[String], want_diff: bool) -> (usize, usize, Vec<String>) {
    let n = expected.len();
    let m = actual.len();
    let mut start = 0;
    while start < n && start < m && expected[start] == actual[start] {
        start += 1;
    }
    if start == n && start == m {
        return (n, 0, Vec::new());
    }
    // Trim matching suffix too to shrink DP table on large outputs.
    let mut end_n = n;
    let mut end_m = m;
    while end_n > start && end_m > start && expected[end_n - 1] == actual[end_m - 1] {
        end_n -= 1;
        end_m -= 1;
    }
    let suffix_same = n - end_n;
    let rn = end_n - start;
    let rm = end_m - start;

    // Guard against gigantic DP tables (> 50M cells) with a greedy fallback.
    if rn.saturating_mul(rm) > 50_000_000 {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for s in &actual[start..end_m] {
            *counts.entry(s.as_str()).or_insert(0) += 1;
        }
        let mut mid_same = 0usize;
        for s in &expected[start..end_n] {
            if let Some(c) = counts.get_mut(s.as_str()) {
                if *c > 0 {
                    *c -= 1;
                    mid_same += 1;
                }
            }
        }
        let same = start + mid_same + suffix_same;
        let extra = m.saturating_sub(same);
        let mut diff_out = Vec::new();
        if want_diff {
            for s in expected[start..end_n].iter().take(40) {
                diff_out.push(format!("- {s}"));
            }
            for s in actual[start..end_m].iter().take(40) {
                diff_out.push(format!("+ {s}"));
            }
        }
        return (same, extra, diff_out);
    }

    let stride = rm + 1;
    let mut table = vec![0u32; (rn + 1) * stride];
    for i in (0..rn).rev() {
        let row = i * stride;
        let next_row = (i + 1) * stride;
        for j in (0..rm).rev() {
            table[row + j] = if expected[start + i] == actual[start + j] {
                table[next_row + j + 1] + 1
            } else {
                table[next_row + j].max(table[row + j + 1])
            };
        }
    }
    let mid_same = table[0] as usize;
    let same = start + mid_same + suffix_same;
    let extra = m.saturating_sub(same);
    let mut diff_out = Vec::new();
    if want_diff {
        let mut i = 0usize;
        let mut j = 0usize;
        while i < rn || j < rm {
            if i < rn && j < rm && expected[start + i] == actual[start + j] {
                i += 1;
                j += 1;
            } else if j < rm
                && (i == rn || table[i * stride + j + 1] >= table[(i + 1) * stride + j])
            {
                diff_out.push(format!("+ {}", actual[start + j]));
                j += 1;
            } else {
                diff_out.push(format!("- {}", expected[start + i]));
                i += 1;
            }
        }
    }
    (same, extra, diff_out)
}

fn evaluate_probe(
    ree: &Path,
    prelude: &str,
    loopback_helpers: &str,
    mode: Mode,
    name: &str,
    wall_limit: Duration,
    want_diff: bool,
) -> ProbeOutcome {
    let started = Instant::now();
    let expected = read_expected(ree, mode, name).unwrap_or_default();
    let (actual, done, err) = match mode {
        Mode::Client | Mode::Server => run_single_probe(ree, prelude, mode, name, wall_limit),
        Mode::Loopback => run_loopback_probe(ree, prelude, loopback_helpers, name, wall_limit),
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let (same, extra, diff_lines) = diff_lines(&expected, &actual, want_diff);
    let total = expected.len();
    let missing = total.saturating_sub(same);
    let status = if !done {
        if started.elapsed() >= wall_limit {
            "timeout".to_string()
        } else {
            "incomplete".to_string()
        }
    } else if missing == 0 && extra == 0 {
        "pass".to_string()
    } else {
        "diff".to_string()
    };
    ProbeOutcome {
        mode: mode.as_str().to_string(),
        name: name.to_string(),
        total,
        same,
        missing,
        extra,
        done,
        status,
        elapsed_ms,
        error: err,
        diff_lines,
    }
}

fn worker_loop(ree: &Path, wall_timeout_s: f64, want_diff: bool) {
    rustudio_core::sim_clock::enable(1.0 / 60.0);
    let prelude = std::fs::read_to_string(ree.join("tools/parity/prelude.luau"))
        .expect("read prelude.luau");
    let loopback_helpers = std::fs::read_to_string(ree.join("tools/parity/loopback.luau"))
        .expect("read loopback.luau");
    let wall_limit = Duration::from_secs_f64(wall_timeout_s);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((m, name)) = trimmed.split_once('\t') else {
            continue;
        };
        let Some(mode) = Mode::parse(m) else {
            continue;
        };
        let outcome = evaluate_probe(
            ree,
            &prelude,
            &loopback_helpers,
            mode,
            name,
            wall_limit,
            want_diff,
        );
        let payload = to_json_outcome(&outcome).to_string();
        let _ = writeln!(stdout, "{RESULT_PREFIX}{payload}");
        let _ = stdout.flush();
    }
}

struct WorkerProc {
    child: Child,
    stdin: ChildStdin,
    stdout_rx: std::sync::mpsc::Receiver<Option<String>>,
}

impl WorkerProc {
    fn spawn(exe: &Path, ree: &Path, assets_dir: &Path, wall_timeout_s: f64, want_diff: bool) -> Self {
        let mut cmd = Command::new(exe);
        cmd.arg("--worker-loop")
            .arg("--ree")
            .arg(ree)
            .arg("--wall-timeout")
            .arg(format!("{wall_timeout_s}"));
        if want_diff {
            cmd.arg("--diff");
        }
        cmd.env("RUSTUDIO_LOCAL_ASSETS", assets_dir)
            .env("RUSTUDIO_OFFLINE", "1")
            .env("RUSTUDIO_CORE_SCRIPTS", "0")
            .env("RUSTUDIO_LOCAL_DATASTORE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn worker subprocess");
        let stdin = child.stdin.take().unwrap();
        let stdout: ChildStdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if let Some(rest) = l.strip_prefix(RESULT_PREFIX) {
                            if tx.send(Some(rest.to_string())).is_err() {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(None);
        });
        Self {
            child,
            stdin,
            stdout_rx: rx,
        }
    }

    fn run_one(
        &mut self,
        mode: Mode,
        name: &str,
        expected_total: usize,
        hard_timeout: Duration,
    ) -> Result<ProbeOutcome, ProbeOutcome> {
        let started = Instant::now();
        if writeln!(self.stdin, "{}\t{}", mode.as_str(), name).is_err()
            || self.stdin.flush().is_err()
        {
            return Err(ProbeOutcome {
                mode: mode.as_str().to_string(),
                name: name.to_string(),
                total: expected_total,
                same: 0,
                missing: expected_total,
                extra: 0,
                done: false,
                status: "crash".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                error: Some("worker stdin closed".to_string()),
                diff_lines: Vec::new(),
            });
        }
        match self.stdout_rx.recv_timeout(hard_timeout) {
            Ok(Some(json_str)) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&json_str) {
                    if let Some(o) = from_json_outcome(&v) {
                        return Ok(o);
                    }
                }
                Err(ProbeOutcome {
                    mode: mode.as_str().to_string(),
                    name: name.to_string(),
                    total: expected_total,
                    same: 0,
                    missing: expected_total,
                    extra: 0,
                    done: false,
                    status: "crash".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    error: Some("invalid worker JSON".to_string()),
                    diff_lines: Vec::new(),
                })
            }
            Ok(None) => Err(ProbeOutcome {
                mode: mode.as_str().to_string(),
                name: name.to_string(),
                total: expected_total,
                same: 0,
                missing: expected_total,
                extra: 0,
                done: false,
                status: "crash".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                error: Some("worker exited/crashed".to_string()),
                diff_lines: Vec::new(),
            }),
            Err(_) => Err(ProbeOutcome {
                mode: mode.as_str().to_string(),
                name: name.to_string(),
                total: expected_total,
                same: 0,
                missing: expected_total,
                extra: 0,
                done: false,
                status: "timeout".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                error: Some(format!("exceeded wall timeout {:.1}s", hard_timeout.as_secs_f64())),
                diff_lines: Vec::new(),
            }),
        }
    }

    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn matches_filter(name: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters.iter().any(|f| {
        if let Some(exact) = f.strip_prefix('=') {
            name == exact
        } else {
            name.contains(f.as_str())
        }
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut mode_arg = "client".to_string();
    let mut filters: Vec<String> = Vec::new();
    let mut want_diff = false;
    let mut jobs: usize = 8;
    let mut wall_timeout_s: f64 = 15.0;
    let mut json_out: Option<PathBuf> = None;
    let mut ree: Option<PathBuf> = std::env::var_os("REE_PARITY_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut top_n: usize = 40;
    let mut is_worker_loop = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 1;
                mode_arg = args[i].clone();
            }
            "--filter" => {
                i += 1;
                for part in args[i].split(',') {
                    if !part.is_empty() {
                        filters.push(part.to_string());
                    }
                }
            }
            "--diff" => want_diff = true,
            "--jobs" => {
                i += 1;
                jobs = args[i].parse().unwrap_or(8).max(1);
            }
            "--wall-timeout" => {
                i += 1;
                wall_timeout_s = args[i].parse().unwrap_or(15.0);
            }
            "--json" => {
                i += 1;
                json_out = Some(PathBuf::from(&args[i]));
            }
            "--ree" => {
                i += 1;
                ree = Some(PathBuf::from(&args[i]));
            }
            "--top" => {
                i += 1;
                top_n = args[i].parse().unwrap_or(40);
            }
            "--worker-loop" => is_worker_loop = true,
            other => {
                if !other.starts_with('-') {
                    filters.push(other.to_string());
                } else {
                    eprintln!("unknown option: {other}");
                    std::process::exit(2);
                }
            }
        }
        i += 1;
    }

    let Some(ree) = ree else {
        eprintln!("usage: ree_parity --ree <path-to-roblox-engine-emulator> [options]");
        eprintln!("  or set REE_PARITY_DIR=<path-to-roblox-engine-emulator>");
        eprintln!("options: --mode client|server|loopback|all --filter <name> --diff --jobs <n> --wall-timeout <s> --json <file> --top <n>");
        std::process::exit(2);
    };

    if is_worker_loop {
        worker_loop(&ree, wall_timeout_s, want_diff);
        return;
    }

    let modes: Vec<Mode> = match mode_arg.as_str() {
        "client" => vec![Mode::Client],
        "server" => vec![Mode::Server],
        "loopback" => vec![Mode::Loopback],
        "all" => vec![Mode::Client, Mode::Server, Mode::Loopback],
        other => {
            eprintln!("unknown --mode {other} (expected client|server|loopback|all)");
            std::process::exit(2);
        }
    };

    let assets_dir = ensure_combined_assets(&ree);
    let mut tasks: Vec<(Mode, String, usize)> = Vec::new();
    for &m in &modes {
        for name in list_probes(&ree, m) {
            if matches_filter(&name, &filters) {
                let total = read_expected(&ree, m, &name).map_or(0, |v| v.len());
                tasks.push((m, name, total));
            }
        }
    }

    if tasks.is_empty() {
        eprintln!("no probes matched");
        std::process::exit(1);
    }

    let started = Instant::now();
    let exe = std::env::current_exe().expect("current_exe");
    let worker_count = jobs.min(tasks.len()).max(1);
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(tasks)));
    let results = Arc::new(Mutex::new(Vec::<ProbeOutcome>::new()));
    let hard_timeout = Duration::from_secs_f64(wall_timeout_s + 5.0);

    let mut handles = Vec::new();
    for _ in 0..worker_count {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        let exe = exe.clone();
        let ree = ree.clone();
        let assets_dir = assets_dir.clone();
        handles.push(std::thread::spawn(move || {
            let mut worker = WorkerProc::spawn(&exe, &ree, &assets_dir, wall_timeout_s, want_diff);
            loop {
                let next = queue.lock().unwrap().pop_front();
                let Some((mode, name, expected_total)) = next else {
                    break;
                };
                match worker.run_one(mode, &name, expected_total, hard_timeout) {
                    Ok(outcome) => {
                        results.lock().unwrap().push(outcome);
                    }
                    Err(failed) => {
                        results.lock().unwrap().push(failed);
                        worker.kill();
                        worker = WorkerProc::spawn(&exe, &ree, &assets_dir, wall_timeout_s, want_diff);
                    }
                }
            }
            worker.kill();
        }));
    }
    for h in handles {
        let _ = h.join();
    }

    let mut all = results.lock().unwrap().clone();
    all.sort_by(|a, b| a.mode.cmp(&b.mode).then_with(|| a.name.cmp(&b.name)));

    // Per-mode summary
    let mut by_mode: BTreeMap<String, Vec<&ProbeOutcome>> = BTreeMap::new();
    for o in &all {
        by_mode.entry(o.mode.clone()).or_default().push(o);
    }

    for (m, items) in &by_mode {
        let n_probes = items.len();
        let n_pass = items.iter().filter(|o| o.status == "pass").count();
        let n_timeout = items.iter().filter(|o| o.status == "timeout").count();
        let n_crash = items.iter().filter(|o| o.status == "crash").count();
        let n_incomplete = items.iter().filter(|o| o.status == "incomplete").count();
        let total_lines: usize = items.iter().map(|o| o.total).sum();
        let same_lines: usize = items.iter().map(|o| o.same).sum();
        let pct = if total_lines > 0 {
            100.0 * (same_lines as f64) / (total_lines as f64)
        } else {
            100.0
        };
        println!(
            "[{m}] probes: {n_pass}/{n_probes} pass ({:.1}%) | lines: {same_lines}/{total_lines} ({pct:.2}%) | timeout={n_timeout} crash={n_crash} incomplete={n_incomplete}",
            100.0 * (n_pass as f64) / (n_probes.max(1) as f64)
        );
    }
    println!("elapsed: {:.2}s", started.elapsed().as_secs_f64());

    if want_diff {
        for o in &all {
            if o.status != "pass" {
                println!(
                    "\n=== {}:{} [{}: {}/{} same, -{} +{}, {}ms] ===",
                    o.mode, o.name, o.status, o.same, o.total, o.missing, o.extra, o.elapsed_ms
                );
                if let Some(err) = &o.error {
                    println!("  error: {err}");
                }
                for line in o.diff_lines.iter().take(120) {
                    println!("  {line}");
                }
                if o.diff_lines.len() > 120 {
                    println!("  ... ({} more diff lines)", o.diff_lines.len() - 120);
                }
            }
        }
    } else if top_n > 0 {
        let mut ranked: Vec<&ProbeOutcome> = all.iter().filter(|o| o.missing > 0 || o.status != "pass").collect();
        ranked.sort_by(|a, b| b.missing.cmp(&a.missing).then_with(|| a.name.cmp(&b.name)));
        if !ranked.is_empty() {
            println!("\nTop {} missing-line probes:", top_n.min(ranked.len()));
            for (idx, o) in ranked.iter().take(top_n).enumerate() {
                let pct = if o.total > 0 {
                    100.0 * (o.same as f64) / (o.total as f64)
                } else {
                    0.0
                };
                println!(
                    "  {:>2}. [{:<8}] {:<36} missing={:<5} ({:>5}/{:<5} {:>5.1}%) {:<10} {}ms",
                    idx + 1,
                    o.mode,
                    o.name,
                    o.missing,
                    o.same,
                    o.total,
                    pct,
                    o.status,
                    o.elapsed_ms
                );
            }
        }
    }

    if let Some(path) = json_out {
        let mut mode_summaries = serde_json::Map::new();
        for (m, items) in &by_mode {
            let total_lines: usize = items.iter().map(|o| o.total).sum();
            let same_lines: usize = items.iter().map(|o| o.same).sum();
            let pass = items.iter().filter(|o| o.status == "pass").count();
            mode_summaries.insert(
                m.clone(),
                serde_json::json!({
                    "probes": items.len(),
                    "pass": pass,
                    "total_lines": total_lines,
                    "same_lines": same_lines,
                    "line_pct": if total_lines > 0 { 100.0 * (same_lines as f64) / (total_lines as f64) } else { 100.0 },
                }),
            );
        }
        let doc = serde_json::json!({
            "summary": mode_summaries,
            "probes": all.iter().map(to_json_outcome).collect::<Vec<_>>(),
        });
        if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()) {
            eprintln!("failed to write {}: {e}", path.display());
        }
    }
}
