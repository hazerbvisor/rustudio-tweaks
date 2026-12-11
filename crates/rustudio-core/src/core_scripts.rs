//! Roblox's CoreScripts and CorePackages from Studio's data model patch,
//! `ExtraContent/models/DataModelPatch/DataModelPatch.rbxm` (also in the CDN
//! package `extracontent-models.zip` that studio_content.rs downloads).
//!
//! The patch is one binary model (version-8d7a1009c17e4ff8: 17 MB, 4082
//! Folders, 47181 ModuleScripts, 2 LocalizationTables, 5 StringValues):
//!
//! - `PatchRoot.DataModelInstances.CoreGui.RobloxGui.Modules`: the CoreGui
//!   modules (TopBar, Settings, PlayerList, Chrome, Flags…),
//! - `PatchRoot.DataModelInstances.CorePackages.{Packages, Workspace}`: the
//!   CorePackages service's contents (Roact, React, UIBlox, ExpChat…),
//! - `PatchRoot.CoreScripts`: the scripts the engine starts by name:
//!   `StarterScript`, `LoadingScript`, `Connection`, `ServerStarterScript`,
//!   `CoreScripts/<Name>` (what `ScriptContext:AddCoreScriptLocal` runs), the
//!   `ServerCoreScripts/<Name>` and the `CoreScriptLocalization` tables,
//! - `PatchRoot.PlayerScripts`: the default PlayerModule (rustudio reads the
//!   text copy in `ExtraContent/scripts/PlayerScripts` instead).
//!
//! Every script's `Source` is a ProtectedString (binary property type
//! `0x1d`) holding compiled Luau bytecode (version 9, types version 3) with
//! no header and plain opcodes; rbx_binary skips that property type, so
//! [`decode`] turns those PROP chunks into plain strings first and keeps the
//! bytecode beside the tree.
//!
//! Where things go ([`install`]) follows the patch's own layout and the names
//! Roblox's clients report: errors name `CoreGui.RobloxGui.Modules.<…>`,
//! `CorePackages.Packages._Index.<…>`,
//! `CorePackages.Workspace.Packages._Workspace.<…>` and
//! `CoreGui.RobloxGui.CoreScripts/<Name>`, while the engine-started scripts
//! report bare chunk names (`Script 'StarterScript'`, `'LoadingScript'`,
//! `'Connection'`), and CoreScripts look up `CoreGui.CoreScriptLocalization`
//! (devforum.roblox.com/t/2659679 and /t/2584693).
//! A Folder in `DataModelInstances` names the instance at its path (the
//! CoreGui and CorePackages services, the engine's RobloxGui ScreenGui:
//! StarterScript waits for `CoreGui.RobloxGui` and reads its
//! `AbsoluteSize`); what is not there yet is moved in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

use crate::doc::Document;

/// The patch, relative to the Studio root.
pub const PATCH: &str = "ExtraContent/models/DataModelPatch/DataModelPatch.rbxm";

/// Studio's built-in plugins folder, relative to the Studio root.
pub const BUILTIN_PLUGINS_DIR: &str = "BuiltInPlugins/Optimized_Embedded_Signature";

/// Compiled Luau, as Roblox ships it.
pub type Bytecode = Arc<[u8]>;

/// Process-wide weak interner for compiled Luau bytecode blobs.
/// Studio's 58 built-in plugins each bundle identical copies of React, Roact,
/// DeveloperFramework, Foundation, Rodux, Cryo, etc. (~95% identical across
/// plugins), so sharing `Arc<[u8]>` cuts ~677 MB of duplicate bytecode down
/// to ~36 MB while freeing unused blobs automatically once dropped.
type BytecodeInternMap = HashMap<(u64, usize), Vec<Weak<[u8]>>>;
static BYTECODE_INTERN: Mutex<Option<BytecodeInternMap>> = Mutex::new(None);

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn intern_bytecode_in(map: &mut BytecodeInternMap, bytes: &[u8]) -> Bytecode {
    let key = (fnv1a_64(bytes), bytes.len());
    let bucket = map.entry(key).or_default();
    let mut live: Option<Bytecode> = None;
    bucket.retain(|w| match w.upgrade() {
        Some(arc) => {
            if live.is_none() && arc.as_ref() == bytes {
                live = Some(arc);
            }
            true
        }
        None => false,
    });
    if let Some(arc) = live {
        return arc;
    }
    let arc: Bytecode = Arc::from(bytes);
    bucket.push(Arc::downgrade(&arc));
    arc
}

/// The patch file of the Studio install default_scripts reads, when there.
pub fn patch_path() -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        let cached = PATCH_CACHE
            .lock()
            .ok()
            .is_some_and(|g| g.is_some());
        if cached || crate::studio_vfs::has_core_patch() {
            return Some(PathBuf::from("vfs://DataModelPatch.rbxm"));
        }
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::default_scripts::studio_dir()
        .map(|d| d.join(PATCH))
        .filter(|p| p.is_file())
}

/// Studio's BuiltInPlugins/Optimized_Embedded_Signature directory, when present
/// (`RUSTUDIO_BUILTIN_PLUGINS_DIR` overrides `default_scripts::studio_dir()`).
pub fn builtin_plugins_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RUSTUDIO_BUILTIN_PLUGINS_DIR") {
        if !p.is_empty() {
            let p = PathBuf::from(p);
            return p.is_dir().then_some(p);
        }
    }
    crate::default_scripts::studio_dir()
        .into_iter()
        .chain(crate::paths::installed_studio())
        .chain(crate::paths::windows_studio_install())
        .map(|d| d.join(BUILTIN_PLUGINS_DIR))
        .find(|p| p.is_dir())
}

/// The patch's tree, with every script's bytecode taken out of `Source`.
pub struct Patch {
    pub dom: WeakDom,
    pub bytecode: HashMap<Ref, Bytecode>,
}

/// What [`install`] put in a DataModel.
#[derive(Default, Clone)]
pub struct Installed {
    /// The compiled Source of every ModuleScript placed in the DataModel.
    pub modules: HashMap<Ref, Bytecode>,
    /// `PatchRoot.CoreScripts` by name: the scripts the engine starts
    /// (`StarterScript`) and `ScriptContext:AddCoreScriptLocal` runs.
    pub scripts: HashMap<String, Bytecode>,
}

/// Cached decoded patch keyed by (path, mtime, file size) so repeated Play
/// sessions skip reading and decoding the 17 MB DataModelPatch.rbxm.
struct CachedPatch {
    path: PathBuf,
    mtime: Option<SystemTime>,
    len: u64,
    patch: Patch,
}

static PATCH_CACHE: Mutex<Option<CachedPatch>> = Mutex::new(None);

#[cfg(any(target_os = "android", target_os = "ios"))]
fn mobile_low_ram() -> bool {
    #[cfg(target_os = "android")]
    {
        if crate::android_ffi::low_memory() {
            return true;
        }
        static LOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *LOW.get_or_init(|| {
            const FOUR_GIB_KB: u64 = 4 * 1024 * 1024;
            std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|s| {
                    s.lines().find_map(|line| {
                        let rest = line.strip_prefix("MemTotal:")?;
                        rest.split_whitespace().next()?.parse::<u64>().ok()
                    })
                })
                .is_some_and(|kb| kb <= FOUR_GIB_KB)
        })
    }
    #[cfg(target_os = "ios")]
    {
        crate::platform::ios_is_low_ram() || crate::ios_ffi::low_memory()
    }
}

/// Releases the decoded `DataModelPatch.rbxm` cache (~95 MB) to reclaim RAM
/// under mobile memory pressure or Android suspend.
#[cfg(not(target_arch = "wasm32"))]
pub fn clear_cache() {
    if let Ok(mut guard) = PATCH_CACHE.lock() {
        *guard = None;
    }
}

#[cfg(target_arch = "wasm32")]
pub fn clear_cache() {}

/// Reads (or reuses the process-wide decoded cache of) `path` and installs it
/// into `doc`. Returns `(installed, from_cache)`.
pub fn install_cached(doc: &mut Document, path: &Path) -> Result<(Installed, bool), String> {
    #[cfg(target_arch = "wasm32")]
    {
        // On wasm32 (especially iOS Safari's strict ~1 GB Jetsam ceiling), avoid
        // holding a second ~95 MB decoded WeakDom in PATCH_CACHE alongside the
        // client DataModel: keep only the 17 MB compressed bytes in studio_vfs,
        // decode straight into a temporary Patch, and move it into `doc`.
        let _ = path;
        let patch = crate::studio_vfs::with_core_patch(decode)
            .ok_or_else(|| "DataModelPatch.rbxm not loaded yet".to_string())??;
        let installed = install(doc, patch)?;
        return Ok((installed, false));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        if mobile_low_ram() {
            // On <= 4 GiB Android and <= 3 GiB iOS devices, avoid pinning a
            // second ~95 MB decoded WeakDom in PATCH_CACHE alongside the live
            // client DataModel: take any prefetched patch directly (zero
            // 51k-node clone), else decode straight into `doc`.
            let taken = {
                let mut guard = PATCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                let matches = guard.as_ref().is_some_and(|c| c.path == path);
                if matches { guard.take().map(|c| c.patch) } else { None }
            };
            let (patch, hit) = match taken {
                Some(p) => (p, true),
                None => (read(path)?, false),
            };
            let installed = install(doc, patch)?;
            return Ok((installed, hit));
        }
        let mut guard = PATCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let hit = fill_cache(&mut guard, path)?;
        let cached = guard.as_ref().expect("just populated");
        let installed = install_cloned(doc, &cached.patch)?;
        Ok((installed, hit))
    }
}

/// Puts `path` decoded in the cache unless it is there already. Returns
/// whether it was.
#[cfg(not(target_arch = "wasm32"))]
fn fill_cache(cache: &mut Option<CachedPatch>, path: &Path) -> Result<bool, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mtime = meta.modified().ok();
    let len = meta.len();
    let hit = cache.as_ref().is_some_and(|c| c.path == path && c.mtime == mtime && c.len == len);
    if !hit {
        let mut patch = read(path)?;
        patch.dom.share_properties();
        *cache = Some(CachedPatch { path: path.to_path_buf(), mtime, len, patch });
    }
    Ok(hit)
}

/// Decodes `path` into the process-wide cache on a thread of its own, so
/// the first Play's [`install_cached`] finds it decoded instead of spending
/// ~0.4 s on it (measured) while a frame waits: started while a player
/// window makes its GPU device, or an editor draws its first frames. The
/// install waits for a decode under way (the cache's lock is held through
/// it).
#[cfg(not(target_arch = "wasm32"))]
pub fn prefetch(path: PathBuf) {
    let _ = std::thread::Builder::new().name("corescripts-decode".into()).spawn(move || {
        let mut guard = PATCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let _ = fill_cache(&mut guard, &path);
    });
}

pub fn read(path: &Path) -> Result<Patch, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    decode(&bytes)
}

const PROTECTED_STRING: u8 = 0x1d;
const INT32_PROP: u8 = 0x03;
const BC_PROP: &str = "__rs_bc";

/// Reads a binary model whose script sources are ProtectedStrings.
pub fn decode(file: &[u8]) -> Result<Patch, String> {
    let (rewritten, sources) = protected_to_marks(file)?;
    let mut dom = rbx_binary::from_reader(&rewritten[..]).map_err(|e| e.to_string())?;
    drop(rewritten);
    let mut bytecode = HashMap::with_capacity(sources.len());
    let key = rbx_dom_weak::ustr(BC_PROP);
    let refs: Vec<Ref> = dom.descendants().map(|i| i.referent()).collect();
    for r in refs {
        let Some(i) = dom.get_by_ref_mut(r) else { continue };
        let index = match i.properties.get(&key) {
            Some(Variant::Int32(n)) if *n >= 0 => Some(*n as usize),
            _ => None,
        };
        if let Some(n) = index {
            i.properties.remove(&key);
            if let Some(b) = sources.get(n) {
                bytecode.insert(r, b.clone());
            }
        }
    }
    Ok(Patch { dom, bytecode })
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if n > self.0.len() {
            return Err("binary model truncated".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

/// Copies the file with each `Source` PROP chunk of ProtectedStrings
/// replaced by an uncompressed chunk of plain strings `SOURCE_MARK<n>`,
/// `n` indexing the returned bytecode.
fn protected_to_marks(file: &[u8]) -> Result<(Vec<u8>, Vec<Bytecode>), String> {
    if !file.starts_with(b"<roblox!") || file.len() < 32 {
        return Err("not a binary Roblox model".into());
    }
    let mut out = Vec::with_capacity(file.len());
    out.extend_from_slice(&file[..32]);
    let mut counts: HashMap<u32, usize> = HashMap::new();
    let mut sources = Vec::new();
    let mut rest = Bytes(&file[32..]);
    loop {
        let header = rest.take(16)?;
        let name: [u8; 4] = header[..4].try_into().unwrap();
        let compressed = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        let payload = rest.take(if compressed == 0 { len } else { compressed })?;
        let data = || -> Result<Vec<u8>, String> {
            if compressed == 0 {
                Ok(payload.to_vec())
            } else if payload.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
                zstd::bulk::decompress(payload, len).map_err(|e| e.to_string())
            } else {
                lz4_flex::block::decompress(payload, len).map_err(|e| e.to_string())
            }
        };
        let mut replaced = None;
        let mut drop_chunk = false;
        match &name {
            // Built-in plugin .rbxm files under Optimized_Embedded_Signature
            // carry Roblox's script-hash (HASH) and embedded-signature (SIGN)
            // chunks, which rbx_binary does not parse.
            b"HASH" | b"SIGN" => {
                drop_chunk = true;
            }
            b"INST" => {
                let data = data()?;
                let mut b = Bytes(&data);
                let type_id = b.u32()?;
                b.string()?;
                b.take(1)?;
                counts.insert(type_id, b.u32()? as usize);
            }
            b"PROP" => {
                let data = data()?;
                let mut b = Bytes(&data);
                let type_id = b.u32()?;
                let prop = b.string()?;
                if prop == b"Source" && b.0.first() == Some(&PROTECTED_STRING) {
                    b.take(1)?;
                    let n = counts.get(&type_id).copied().ok_or("PROP chunk before its INST chunk")?;
                    // Encode the source index as a Roblox Int32 array (zig-zag + byte-interleaved)
                    // to avoid 49k heap String allocations and UTF-8 parsing in rbx_binary.
                    let base = sources.len();
                    sources.reserve(n);
                    {
                        let mut guard = BYTECODE_INTERN.lock().unwrap_or_else(|e| e.into_inner());
                        let intern = guard.get_or_insert_with(HashMap::new);
                        for _ in 0..n {
                            sources.push(intern_bytecode_in(intern, b.string()?));
                        }
                    }
                    let mark_prop = BC_PROP.as_bytes();
                    let mut body = Vec::with_capacity(9 + mark_prop.len() + n * 4);
                    body.extend_from_slice(&type_id.to_le_bytes());
                    body.extend_from_slice(&(mark_prop.len() as u32).to_le_bytes());
                    body.extend_from_slice(mark_prop);
                    body.push(INT32_PROP);
                    for shift in [24u32, 16, 8, 0] {
                        for k in 0..n {
                            let v = (base + k) as i32;
                            let zz = ((v << 1) ^ (v >> 31)) as u32;
                            body.push(((zz >> shift) & 0xff) as u8);
                        }
                    }
                    replaced = Some(body);
                }
            }
            _ => {}
        }
        if !drop_chunk {
            match replaced {
                Some(body) => {
                    out.extend_from_slice(&name);
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&body);
                }
                None => {
                    out.extend_from_slice(header);
                    out.extend_from_slice(payload);
                }
            }
        }
        if &name == b"END\0" {
            return Ok((out, sources));
        }
    }
}

fn named(dom: &WeakDom, parent: Ref, name: &str) -> Option<Ref> {
    dom.get_by_ref(parent)?
        .children()
        .iter()
        .copied()
        .find(|c| dom.get_by_ref(*c).is_some_and(|i| i.name == name))
}

fn ensure_roblox_gui(doc: &mut Document, core_gui: Ref) {
    let rg = named(&doc.dom, core_gui, "RobloxGui").unwrap_or_else(|| {
        doc.dom.insert(
            core_gui,
            InstanceBuilder::new("ScreenGui")
                .with_name("RobloxGui")
                .with_property("ResetOnSpawn", false)
                .with_property("ZIndexBehavior", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1))),
        )
    });
    // Roblox's C++ engine creates RobloxGui.ControlFrame.BottomLeftControl;
    // StarterScript.lua waits on them for touch devices before starting
    // ExperienceChatMain, InspectAndBuy, SystemScrim, etc.
    let cf = named(&doc.dom, rg, "ControlFrame").unwrap_or_else(|| {
        doc.dom.insert(
            rg,
            InstanceBuilder::new("Frame")
                .with_name("ControlFrame")
                .with_property("BackgroundTransparency", 1.0_f32)
                .with_property("BorderSizePixel", 0_i32),
        )
    });
    if named(&doc.dom, cf, "BottomLeftControl").is_none() {
        doc.dom.insert(
            cf,
            InstanceBuilder::new("Frame")
                .with_name("BottomLeftControl")
                .with_property("BackgroundTransparency", 1.0_f32)
                .with_property("BorderSizePixel", 0_i32),
        );
    }
}

/// Puts the patch in a client DataModel: `DataModelInstances` into the
/// services they name (CoreGui gets its `RobloxGui` ScreenGui first, as the
/// engine makes it), the `CoreScriptLocalization` tables under CoreGui, and
/// `PatchRoot.CoreScripts` aside by name.
pub fn install(doc: &mut Document, mut patch: Patch) -> Result<Installed, String> {
    let patch_root = named(&patch.dom, patch.dom.root_ref(), "PatchRoot").ok_or("the patch has no PatchRoot")?;
    // (A patch without DataModelInstances: its root's children stand for
    // the services.)
    let instances = named(&patch.dom, patch_root, "DataModelInstances").unwrap_or(patch_root);
    let root = doc.dom.root_ref();
    let service = |doc: &mut Document, class: &str| {
        doc.find_child(root, class)
            .unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new(class).with_name(class)))
    };
    let core_gui = service(doc, "CoreGui");
    ensure_roblox_gui(doc, core_gui);
    let tops: Vec<Ref> = patch.dom.get_by_ref(instances).map(|i| i.children().to_vec()).unwrap_or_default();
    let mut touched = vec![core_gui];
    for top in tops {
        let name = patch.dom.get_by_ref(top).map(|i| i.name.clone()).unwrap_or_default();
        if !crate::doc::is_service(&name) {
            return Err(format!("DataModelInstances.{name} is not a service"));
        }
        let target = service(doc, &name);
        merge(&mut patch.dom, top, doc, target);
        // CorePackages holds ~45k pure ModuleScripts/Folders with no render/physics/GUI nodes.
        if name != "CorePackages" {
            touched.push(target);
        }
    }
    let mut installed = Installed::default();
    if let Some(scripts) = named(&patch.dom, patch_root, "CoreScripts") {
        let kids = patch.dom.get_by_ref(scripts).map(|i| i.children().to_vec()).unwrap_or_default();
        for k in kids {
            let Some(i) = patch.dom.get_by_ref(k) else { continue };
            if i.class == "LocalizationTable" {
                patch.dom.transfer(k, &mut doc.dom, core_gui);
            } else if let Some(b) = patch.bytecode.remove(&k) {
                installed.scripts.insert(i.name.clone(), b);
            }
        }
    }
    installed.modules = patch.bytecode.into_iter().filter(|(r, _)| doc.dom.get_by_ref(*r).is_some()).collect();
    for r in touched {
        doc.mark_tree(r);
    }
    Ok(installed)
}

/// Clones a cached [`Patch`] into `doc` without mutating the cached tree.
fn install_cloned(doc: &mut Document, patch: &Patch) -> Result<Installed, String> {
    let patch_root = named(&patch.dom, patch.dom.root_ref(), "PatchRoot").ok_or("the patch has no PatchRoot")?;
    let instances = named(&patch.dom, patch_root, "DataModelInstances").unwrap_or(patch_root);
    let root = doc.dom.root_ref();
    let service = |doc: &mut Document, class: &str| {
        doc.find_child(root, class)
            .unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new(class).with_name(class)))
    };
    let core_gui = service(doc, "CoreGui");
    ensure_roblox_gui(doc, core_gui);
    let mut installed = Installed {
        modules: HashMap::with_capacity(patch.bytecode.len()),
        scripts: HashMap::new(),
    };
    doc.dom.reserve(patch.dom.len());
    let mut touched = vec![core_gui];
    if let Some(inst_node) = patch.dom.get_by_ref(instances) {
        for &top in inst_node.children() {
            let Some(ti) = patch.dom.get_by_ref(top) else { continue };
            if !crate::doc::is_service(&ti.name) {
                return Err(format!("DataModelInstances.{} is not a service", ti.name));
            }
            let target = service(doc, &ti.name);
            merge_cloned(&patch.dom, &patch.bytecode, top, doc, target, &mut installed.modules);
            if ti.name != "CorePackages" {
                touched.push(target);
            }
        }
    }
    if let Some(scripts) = named(&patch.dom, patch_root, "CoreScripts") {
        if let Some(sn) = patch.dom.get_by_ref(scripts) {
            for &k in sn.children() {
                let Some(i) = patch.dom.get_by_ref(k) else { continue };
                if i.class == "LocalizationTable" {
                    clone_subtree(&patch.dom, &patch.bytecode, k, doc, core_gui, &mut installed.modules);
                } else if let Some(b) = patch.bytecode.get(&k) {
                    installed.scripts.insert(i.name.clone(), b.clone());
                }
            }
        }
    }
    for r in touched {
        doc.mark_tree(r);
    }
    Ok(installed)
}

fn clone_subtree(
    src_dom: &WeakDom,
    src_bc: &HashMap<Ref, Bytecode>,
    src: Ref,
    doc: &mut Document,
    dst_parent: Ref,
    out_modules: &mut HashMap<Ref, Bytecode>,
) {
    let Some(i) = src_dom.get_by_ref(src) else { return };
    let b = InstanceBuilder::new(i.class)
        .with_name(i.name.as_str())
        .with_prop_map(i.properties.clone());
    let new_r = doc.dom.insert(dst_parent, b);
    if let Some(bc) = src_bc.get(&src) {
        out_modules.insert(new_r, bc.clone());
    }
    for &c in i.children() {
        clone_subtree(src_dom, src_bc, c, doc, new_r, out_modules);
    }
}

fn merge_cloned(
    src_dom: &WeakDom,
    src_bc: &HashMap<Ref, Bytecode>,
    src: Ref,
    doc: &mut Document,
    dst: Ref,
    out_modules: &mut HashMap<Ref, Bytecode>,
) {
    let Some(sn) = src_dom.get_by_ref(src) else { return };
    for &k in sn.children() {
        let Some(i) = src_dom.get_by_ref(k) else { continue };
        match (i.class.as_str(), named(&doc.dom, dst, &i.name)) {
            ("Folder", Some(existing)) => merge_cloned(src_dom, src_bc, k, doc, existing, out_modules),
            _ => clone_subtree(src_dom, src_bc, k, doc, dst, out_modules),
        }
    }
}

/// Moves `src`'s children under `dst`: a Folder whose name is already a
/// child there stands for that child and merges into it.
fn merge(patch: &mut WeakDom, src: Ref, doc: &mut Document, dst: Ref) {
    let kids = patch.get_by_ref(src).map(|i| i.children().to_vec()).unwrap_or_default();
    for k in kids {
        let Some(i) = patch.get_by_ref(k) else { continue };
        match (i.class.as_str(), named(&doc.dom, dst, &i.name)) {
            ("Folder", Some(existing)) => merge(patch, k, doc, existing),
            _ => patch.transfer(k, &mut doc.dom, dst),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path_of(d: &Document, mut r: Ref) -> String {
        let mut parts = Vec::new();
        while r != d.dom.root_ref() {
            let Some(i) = d.dom.get_by_ref(r) else { break };
            parts.push(i.name.clone());
            r = i.parent();
        }
        parts.reverse();
        parts.join(".")
    }

    /// A small model with ProtectedString sources, in the patch's layout,
    /// written the way Roblox writes it (rbx_binary, then the Source chunk
    /// switched to type 0x1d with raw bytecode).
    fn tiny_patch() -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let pr = dom.insert(root, InstanceBuilder::new("Folder").with_name("PatchRoot"));
        let dmi = dom.insert(pr, InstanceBuilder::new("Folder").with_name("DataModelInstances"));
        let cg = dom.insert(dmi, InstanceBuilder::new("Folder").with_name("CoreGui"));
        let rg = dom.insert(cg, InstanceBuilder::new("Folder").with_name("RobloxGui"));
        let modules = dom.insert(rg, InstanceBuilder::new("Folder").with_name("Modules"));
        let module = |name: &str, n: u8| InstanceBuilder::new("ModuleScript").with_name(name).with_property("Source", format!("#{n}"));
        dom.insert(modules, module("TopBar", 1));
        let cp = dom.insert(dmi, InstanceBuilder::new("Folder").with_name("CorePackages"));
        let pk = dom.insert(cp, InstanceBuilder::new("Folder").with_name("Packages"));
        dom.insert(pk, module("Roact", 2));
        let cs = dom.insert(pr, InstanceBuilder::new("Folder").with_name("CoreScripts"));
        dom.insert(cs, module("StarterScript", 3));
        dom.insert(cs, module("CoreScripts/ExperienceChatMain", 4));
        dom.insert(cs, InstanceBuilder::new("LocalizationTable").with_name("CoreScriptLocalization"));
        let tops: Vec<Ref> = dom.root().children().to_vec();
        let mut bin = Vec::new();
        rbx_binary::to_writer(&mut bin, &dom, &tops).unwrap();
        // Uncompress every chunk, then make the Source chunk ProtectedString
        // with bytecode [9, 3, n, 0xff] (not UTF-8).
        let mut out = bin[..32].to_vec();
        let mut rest = &bin[32..];
        loop {
            let name: [u8; 4] = rest[..4].try_into().unwrap();
            let c = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(rest[8..12].try_into().unwrap()) as usize;
            let payload = &rest[16..16 + if c == 0 { len } else { c }];
            rest = &rest[16 + payload.len()..];
            let mut data = match c {
                0 => payload.to_vec(),
                _ if payload.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) => zstd::bulk::decompress(payload, len).unwrap(),
                _ => lz4_flex::block::decompress(payload, len).unwrap(),
            };
            if &name == b"PROP" && data[8..14] == *b"Source" {
                let mut b = data[..14].to_vec();
                b.push(PROTECTED_STRING);
                let mut s = Bytes(&data[15..]);
                while !s.0.is_empty() {
                    let text = s.string().unwrap();
                    let n = text[1] - b'0';
                    b.extend_from_slice(&4u32.to_le_bytes());
                    b.extend_from_slice(&[9, 3, n, 0xff]);
                }
                data = b;
            }
            out.extend_from_slice(&name);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&data);
            if &name == b"END\0" {
                return out;
            }
        }
    }

    #[test]
    fn installs_the_patch_where_roblox_runs_it() {
        let patch = decode(&tiny_patch()).unwrap();
        assert_eq!(patch.bytecode.len(), 4);
        let mut d = Document::empty();
        let installed = install(&mut d, patch).unwrap();
        let root = d.dom.root_ref();
        let cg = d.find_child(root, "CoreGui").unwrap();
        let rg = crate::default_scripts::child_named(&d, cg, "RobloxGui").unwrap();
        assert_eq!(d.class_of(rg).map(|c| c.to_string()).as_deref(), Some("ScreenGui"));
        assert!(crate::default_scripts::child_named(&d, cg, "CoreScriptLocalization").is_some());
        let cp = d.find_child(root, "CorePackages").unwrap();
        let mut modules: Vec<(String, u8)> = installed
            .modules
            .iter()
            .map(|(r, b)| (path_of(&d, *r), b[2]))
            .collect();
        modules.sort();
        assert_eq!(
            modules,
            vec![("CoreGui.RobloxGui.Modules.TopBar".into(), 1), ("CorePackages.Packages.Roact".into(), 2)]
        );
        assert!(d.dom.get_by_ref(cp).is_some());
        // The script sources are out of the tree.
        let source = rbx_dom_weak::ustr("Source");
        assert!(installed.modules.keys().all(|r| !d.dom.get_by_ref(*r).unwrap().properties.contains_key(&source)));
        let mut scripts: Vec<(&str, u8)> = installed.scripts.iter().map(|(k, b)| (k.as_str(), b[2])).collect();
        scripts.sort();
        assert_eq!(scripts, vec![("CoreScripts/ExperienceChatMain", 4), ("StarterScript", 3)]);
    }

    #[test]
    fn studio_patch_has_the_core_scripts() {
        let Some(path) = patch_path() else { return }; // no Studio install on this machine
        let patch = read(&path).unwrap();
        let mut d = Document::empty();
        let installed = install(&mut d, patch).unwrap();
        // Luau bytecode version 3..=14, what the vendored Luau loads.
        for b in installed.scripts.values().chain(installed.modules.values()) {
            assert!((3..=14).contains(&b[0]), "bytecode version {}", b[0]);
        }
        assert!(installed.scripts.contains_key("StarterScript"));
        assert!(installed.scripts.contains_key("CoreScripts/ExperienceChatMain"));
        let root = d.dom.root_ref();
        let cg = d.find_child(root, "CoreGui").unwrap();
        let rg = crate::default_scripts::child_named(&d, cg, "RobloxGui").unwrap();
        let control_frame = crate::default_scripts::child_named(&d, rg, "ControlFrame").expect("RobloxGui.ControlFrame");
        assert!(
            crate::default_scripts::child_named(&d, control_frame, "BottomLeftControl").is_some(),
            "RobloxGui.ControlFrame.BottomLeftControl must exist for mobile StarterScript"
        );
        let modules = crate::default_scripts::child_named(&d, rg, "Modules").unwrap();
        assert!(crate::default_scripts::child_named(&d, modules, "TopBar").is_some());
        let cp = d.find_child(root, "CorePackages").unwrap();
        for name in ["Packages", "Workspace"] {
            assert!(crate::default_scripts::child_named(&d, cp, name).is_some(), "CorePackages.{name}");
        }
        assert!(installed.modules.len() > 10_000);
    }

    #[test]
    fn decode_strips_embedded_signature_and_hash_chunks() {
        let base = tiny_patch();
        // Splice synthetic HASH and SIGN chunks before END\0, like Studio's
        // BuiltInPlugins/Optimized_Embedded_Signature/*.rbxm files.
        let end_pos = base.len() - (16 + 9); // END\0 header (16) + "</roblox>" (9)
        let mut signed = Vec::with_capacity(base.len() + 64);
        signed.extend_from_slice(&base[..end_pos]);
        for (tag, payload) in [(b"HASH", b"fake-hash-bytes".as_slice()), (b"SIGN", b"fake-signature-bytes".as_slice())] {
            signed.extend_from_slice(tag);
            signed.extend_from_slice(&0u32.to_le_bytes());
            signed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            signed.extend_from_slice(&0u32.to_le_bytes());
            signed.extend_from_slice(payload);
        }
        signed.extend_from_slice(&base[end_pos..]);
        let patch = decode(&signed).unwrap();
        assert_eq!(patch.bytecode.len(), 4);
    }

    #[test]
    fn decode_interns_identical_protected_bytecode() {
        let bin = tiny_patch();
        let p1 = decode(&bin).unwrap();
        let p2 = decode(&bin).unwrap();
        assert_eq!(p1.bytecode.len(), 4);
        assert_eq!(p2.bytecode.len(), 4);
        for b1 in p1.bytecode.values() {
            assert!(
                p2.bytecode.values().any(|b2| Arc::ptr_eq(b1, b2)),
                "expected identical bytecode to share one Arc allocation"
            );
        }
    }

    #[test]
    fn cached_install_reuses_decoded_patch() {
        let Some(path) = patch_path() else { return };
        let t0 = crate::time::Instant::now();
        let mut d1 = Document::empty();
        let (i1, hit1) = install_cached(&mut d1, &path).unwrap();
        let cold_ms = t0.elapsed().as_millis();
        let t1 = crate::time::Instant::now();
        let mut d2 = Document::empty();
        let (i2, hit2) = install_cached(&mut d2, &path).unwrap();
        let warm_ms = t1.elapsed().as_millis();
        eprintln!("core_scripts::install_cached: cold={cold_ms}ms (hit={hit1}), warm={warm_ms}ms (hit={hit2})");
        assert!(hit2, "second install_cached must reuse cached decoded patch");
        assert_eq!(i1.modules.len(), i2.modules.len());
        assert_eq!(i1.scripts.len(), i2.scripts.len());
    }
}
