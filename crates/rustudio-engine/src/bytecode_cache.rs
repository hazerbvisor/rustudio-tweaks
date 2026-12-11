//! Compiled scripts kept by source: a Play session compiles every
//! ModuleScript the server and the client each require, and a place with
//! data modules of tens of megabytes (a large ported place: 150 MB of
//! Luau, one module 47 MB) spent seconds compiling the same text twice per
//! Play and again on every run. Bytecode of sources over MIN_MEMORY is kept
//! for the process; over MIN_DISK (on Android: 4 KB) also in
//! <cache>/bytecode/, keyed by the source and the compiler (settings and
//! its output for a probe). RUSTUDIO_NO_BYTECODE_CACHE=1 turns it off.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// (1 KB: a Play compiles most ModuleScripts twice, once a side; below
/// this the hash costs what the compiler does.)
const MIN_MEMORY: usize = 1024;
/// On a phone every launch is a cold process and the compiler is slower
/// (a fighting game's 685 scripts, 7 MB of Luau, compiled again each
/// launch otherwise): nearly everything the memory cache keeps goes to
/// disk too (a few MB, one file a script, in the app's cache directory).
const MIN_DISK: usize = if cfg!(any(target_os = "android", target_os = "ios")) { 4 * 1024 } else { 256 * 1024 };
/// Bytecode held in memory at most (later sources compile as before).
const MEMORY_CAP: usize = if cfg!(any(target_os = "android", target_os = "ios", target_arch = "wasm32")) { 128 * 1024 * 1024 } else { 768 * 1024 * 1024 };

fn memory_cap() -> usize {
    if cfg!(target_os = "ios") && rustudio_core::platform::ios_is_low_ram() {
        32 * 1024 * 1024
    } else {
        MEMORY_CAP
    }
}

/// Luau optimization level: Studio on desktop compiles at `-O1` (no inlining)
/// so Output stack traces and the Script Profiler preserve every frame; mobile
/// builds use `-O2` for higher script throughput on ARM CPUs.
const OPT_LEVEL: u8 = if cfg!(any(target_os = "android", target_os = "ios")) { 2 } else { 1 };

/// The compiler every script runs through: Studio's options (runtime.rs
/// Runtime::new explains each).
pub fn compiler() -> mlua::chunk::Compiler {
    mlua::chunk::Compiler::new()
        .set_optimization_level(OPT_LEVEL)
        .set_debug_level(1)
        .set_vector_ctor("Vector3.new")
        .set_vector_type("Vector3")
        // (Roblox's list. Imports now resolve when a script loads (vendor
        // lvmload.cpp resolveImportSafe), so chains through these, which
        // scripts change, must stay run-time lookups: `_G.Config` set by
        // another script after this one loaded.)
        .set_mutable_globals(["Game", "Workspace", "_G", "game", "plugin", "script", "shared", "workspace"])
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_NO_BYTECODE_CACHE").is_none_or(|v| v == "0"))
}

/// What the bytecode depends on besides the source: the compiler settings
/// and the compiler itself, fingerprinted by its output for a probe chunk
/// (a Luau update that changes code generation or the bytecode version
/// changes it; rebuilding rustudio alone does not).
fn salt() -> &'static [u8] {
    static SALT: OnceLock<Vec<u8>> = OnceLock::new();
    SALT.get_or_init(|| {
        const PROBE: &str = r##"local t = {1, 2.5, "s", true, nil, x = {y = vector.create(1, 2, 3)}, [10] = -0.0}
local function f(a, ...) local s = `{a}:{select("#", ...)}` for i, v in ipairs(t) do s ..= tostring(v) end return s, #t end
local v = Vector3.new(1, 2, 3) local g = game:GetService("Workspace") workspace.Name = script.Name
return f(1, 2, 3), math.floor(v.X // 2) % 3, (if t[1] then 1 else 2) + bit32.band(7, 3), string.format("%d", 4)"##;
        let mut h = blake3::Hasher::new();
        h.update(if OPT_LEVEL == 2 {
            b"rustudio bytecode 3|O2 D1 Vector3.new Vector3 mutable globals _G|"
        } else {
            b"rustudio bytecode 2|O1 D1 Vector3.new Vector3 mutable globals _G|"
        });
        h.update(&compiler().compile(PROBE).unwrap_or_default());
        h.finalize().as_bytes().to_vec()
    })
}

struct Memory {
    map: HashMap<[u8; 32], Arc<Vec<u8>>>,
    bytes: usize,
}

fn memory() -> &'static Mutex<Memory> {
    static M: OnceLock<Mutex<Memory>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(Memory { map: HashMap::new(), bytes: 0 }))
}

fn dir() -> PathBuf {
    rustudio_core::assets::cache_dir().join("bytecode")
}

/// Bytecode for a script's source, compiled once per process (and kept on
/// disk for big sources). None: compile it the usual way (small, a syntax
/// error, or the cache is off).
pub fn get(source: &str) -> Option<Arc<Vec<u8>>> {
    // (A Source holding bytecode already is loaded as such by mlua.)
    if !enabled() || source.len() < MIN_MEMORY || source.as_bytes()[0] < 0x09 {
        return None;
    }
    let mut h = blake3::Hasher::new();
    h.update(salt());
    h.update(source.as_bytes());
    let key: [u8; 32] = *h.finalize().as_bytes();
    if let Some(b) = memory().lock().ok()?.map.get(&key) {
        return Some(b.clone());
    }
    let disk = !cfg!(target_arch = "wasm32") && source.len() >= MIN_DISK;
    let file = disk.then(|| {
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        dir().join(format!("{hex}.luauc"))
    });
    let from_disk = file
        .as_ref()
        .and_then(|f| std::fs::read(f).ok())
        .filter(|b| b.first().is_some_and(|v| *v != 0));
    let bytes = match from_disk {
        Some(b) => b,
        None => {
            // A failed compile (or Luau's error bytecode, first byte 0) goes
            // the usual way, for the usual message.
            let b = compiler().compile(source).ok().filter(|b| b.first().is_some_and(|v| *v != 0))?;
            if let Some(file) = file {
                let _ = std::fs::create_dir_all(dir());
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
                    if std::fs::write(&tmp, &b).is_ok() {
                        let _ = std::fs::rename(&tmp, &file);
                    }
                }
            }
            b
        }
    };
    let b = Arc::new(bytes);
    if let Ok(mut m) = memory().lock() {
        if m.bytes + b.len() <= memory_cap() {
            m.bytes += b.len();
            m.map.insert(key, b.clone());
        }
    }
    Some(b)
}

/// Drops the in-memory bytecode cache (disk cache entries remain intact).
/// Used under mobile memory pressure / Android suspend.
pub fn clear_memory() {
    if let Ok(mut m) = memory().lock() {
        m.map.clear();
        m.map.shrink_to_fit();
        m.bytes = 0;
    }
}

/// Compiles all cache-eligible scripts in `doc` on a low-priority background
/// thread so pressing Play hits warm bytecode instead of compiling on startup.
pub fn prewarm_doc(doc: &rustudio_core::doc::Document) {
    if cfg!(target_arch = "wasm32") || !enabled() {
        return;
    }
    let mut sources: Vec<String> = Vec::new();
    for inst in doc.dom.descendants() {
        if !matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
            continue;
        }
        if let Some(rbx_dom_weak::types::Variant::String(src)) = doc.prop(inst.referent(), "Source") {
            if src.len() >= MIN_MEMORY && src.as_bytes()[0] >= 0x09 {
                sources.push(src.clone());
            }
        }
    }
    if sources.is_empty() {
        return;
    }
    static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let my_gen = GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    let _ = std::thread::Builder::new()
        .name("luau-prewarm".into())
        .spawn(move || {
            for src in sources {
                if GEN.load(std::sync::atomic::Ordering::Acquire) != my_gen {
                    break;
                }
                let _ = get(&src);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o2_compiler_caches_and_clears_memory() {
        let mut src = String::from("local sum = 0\n");
        for i in 0..140 {
            src.push_str(&format!("sum += {i}\n"));
        }
        src.push_str("return sum\n");
        assert!(src.len() >= MIN_MEMORY);
        let b1 = get(&src).expect("should compile and cache");
        let b2 = get(&src).expect("should hit memory cache");
        assert!(Arc::ptr_eq(&b1, &b2));
        clear_memory();
        let b3 = get(&src).expect("should recompile after clear_memory");
        assert_eq!(&*b1, &*b3);
    }
}
