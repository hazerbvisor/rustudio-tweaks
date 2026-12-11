//! UserService:GetUserFromGlobalUserIdAsync in a Play session, forced
//! signed out: a named cookie file that does not exist, in a new empty
//! directory, a scratch account config and no keyring. A call that gets as
//! far as the private-users request then fails in the worker with "<cookie
//! file> holds no Roblox session" before the POST is sent. The Play cases run
//! in a child process that alone gets those variables (the parent's
//! environment is never changed), and the parent removes the directory only
//! after the child has exited.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustudio_engine::runtime::security::GAME;
use rustudio_engine::runtime::Side;
use rustudio_player::game::Game;

/// Set only in the child process that runs the Play cases, to the scratch
/// directory its signed-out environment lives in.
const CHILD: &str = "RUSTUDIO_USERSERVICE_TEST_CHILD";
const COOKIE: &str = "no-such-cookie";
const CONFIG: &str = "account.toml";

/// A joined Play session; `universe_id` 0 leaves the place unpublished
/// (GameId 0).
fn game(universe_id: u64) -> Game {
    let mut game = Game::new(None);
    if universe_id > 0 {
        game.doc.cloud = Some(rustudio_account::CloudOrigin { place_id: 5, universe_id, ..Default::default() });
    }
    game.start_play_joined();
    assert!(game.is_playing());
    tick(&mut game, 5);
    game
}

fn tick(game: &mut Game, n: usize) {
    let ctx = egui::Context::default();
    for _ in 0..n {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
    }
}

/// CR and LF as `\r` / `\n`: the harness keeps only an error's first line.
fn escape_lines(s: &str) -> String {
    s.replace('\r', "\\r").replace('\n', "\\n")
}

fn read(game: &mut Game, side: Side, expr: &str) -> String {
    let e = game
        .run_luau_as(
            side,
            &format!("error('V[' .. tostring({expr}):gsub('\\r', '\\\\r'):gsub('\\n', '\\\\n') .. ']', 0)"),
            GAME,
        )
        .unwrap_or_default();
    let start = e.find("V[").map(|i| i + 2).unwrap_or(0);
    let end = e.rfind(']').unwrap_or(e.len());
    e[start..end].to_string()
}

/// Calls `GetUserFromGlobalUserIdAsync(args)` on `side` in a spawned thread
/// and returns "ok:<value>" or "err:<message>", or "pending" if the call
/// never finished.
fn call(game: &mut Game, side: Side, args: &str) -> String {
    let code = format!(
        "_G.us=nil;task.spawn(function() local ok,e=pcall(function() return game:GetService('UserService'):GetUserFromGlobalUserIdAsync({args}) end);_G.us=(ok and 'ok:' or 'err:')..tostring(e) end)"
    );
    assert_eq!(game.run_luau_as(side, &code, GAME), None, "{side:?}: {code}");
    // (generous: the signed-out failure is immediate, but CI runners are slow)
    let t = Instant::now();
    loop {
        let r = read(game, side, "_G.us");
        if r != "nil" || t.elapsed() > Duration::from_secs(30) {
            return if r == "nil" { "pending".into() } else { r };
        }
        tick(game, 1);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs the Play cases below in a child process with a signed-out
/// environment of its own, then removes that environment's directory.
#[test]
fn get_user_from_global_user_id_async_in_play() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("rustudio_userservice_{}_{stamp}", std::process::id()));
    // create_dir, not create_dir_all: a directory left from another run (and
    // any cookie file in it) is an error, not reused.
    std::fs::create_dir(&dir).unwrap();
    // Removed however this test ends, after the child has exited.
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(dir.clone());
    // The account loaders read these with std::env::var and fall back to the
    // real cookie and config paths if a value is not Unicode.
    let Some(dir_s) = dir.to_str() else {
        panic!("temp path {} is not Unicode; refusing to run signed out", dir.display());
    };
    let (cookie, config) = (dir.join(COOKIE), dir.join(CONFIG));
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "play_cases_signed_out", "--ignored", "--nocapture", "--test-threads=1"])
        .env(CHILD, dir_s)
        .env("RUSTUDIO_COOKIE_FILE", &cookie)
        .env("RUSTUDIO_ACCOUNT_CONFIG", &config)
        .env("RUSTUDIO_NO_KEYRING", "1")
        .env_remove("RUSTUDIO_ACCOUNT_ID")
        .output()
        .unwrap();
    drop(scratch);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "Play cases failed:\n{text}");
    assert!(text.contains("1 passed"), "the Play cases did not run:\n{text}");
    assert!(!dir.exists(), "{} should be removed", dir.display());
}

/// Roblox's signature is GetUserFromGlobalUserIdAsync(userId: int64) (the
/// API dump lists that one parameter); the universe is the game's GameId and
/// extra arguments are ignored. A server call gets to the private-users
/// request, and the request's own failure is what the call reports, not a
/// stale request handle ("Unknown web request"). A LocalScript call, a
/// userId of 0 and a place with no universe (GameId 0) fail before any
/// request is made. Runs only in the child process started above.
#[test]
#[ignore = "run by get_user_from_global_user_id_async_in_play in a signed-out child process"]
fn play_cases_signed_out() {
    let Ok(dir) = std::env::var(CHILD) else {
        return;
    };
    // Refuse to start Play unless the environment is exactly the signed-out
    // one the parent set up: overrides under its scratch directory, naming
    // files that don't exist, no keyring and no account ID.
    let dir = PathBuf::from(dir);
    let (cookie, config) = (dir.join(COOKIE), dir.join(CONFIG));
    for (var, want) in [("RUSTUDIO_COOKIE_FILE", &cookie), ("RUSTUDIO_ACCOUNT_CONFIG", &config)] {
        assert_eq!(std::env::var(var).ok().map(PathBuf::from).as_ref(), Some(want), "{var}");
        let missing = std::fs::symlink_metadata(want).err().map(|e| e.kind());
        assert_eq!(missing, Some(std::io::ErrorKind::NotFound), "{} must not exist", want.display());
    }
    assert_eq!(std::env::var("RUSTUDIO_NO_KEYRING").as_deref(), Ok("1"));
    assert!(std::env::var_os("RUSTUDIO_ACCOUNT_ID").is_none());
    // The worker's error names the cookie file it read: the fixture's.
    let signed_out = escape_lines(&format!("{} holds no Roblox session", cookie.display()));

    let mut published = game(9);
    let r = call(&mut published, Side::Server, "1");
    assert!(r.contains(&signed_out), "GetUserFromGlobalUserIdAsync(1) with GameId 9 should report the request's failure ({signed_out:?}); got {r:?}");
    let r = call(&mut published, Side::Server, "2, 'x'");
    assert!(r.contains(&signed_out), "a nonnumeric extra argument should be ignored and the request's own error surface; got {r:?}");
    let r = call(&mut published, Side::Client, "1");
    assert!(
        r.contains("UserService: GetUserFromGlobalUserIdAsync can only be called from the server"),
        "a client call should be rejected before any request; got {r:?}"
    );
    let r = call(&mut published, Side::Server, "0");
    assert!(r.contains("UserService: Invalid userId"), "userId 0 should be rejected; got {r:?}");
    published.stop_play(&mut ());

    let mut unpublished = game(0);
    let r = call(&mut unpublished, Side::Server, "1");
    unpublished.stop_play(&mut ());
    assert!(r.contains("requires a valid universeId"), "GameId 0 should be rejected; got {r:?}");
}
