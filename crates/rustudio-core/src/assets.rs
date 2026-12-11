//! Assets for meshes, textures, decals and clothing: resolving content ids,
//! downloading cloud assets through the account crate (Open Cloud Asset
//! Delivery only), a disk cache, parsing, and GPU upload caches.
//!
//! Sources:
//! * `rbxassetid://N`, `rbxassetid://N?version=V`, `…/asset/?id=N`, or a bare
//!   number: a cloud asset, read from the disk cache or downloaded (needs a
//!   signed-in account or API key with `legacy-asset:manage`).
//! * `rbxasset://path`: inside the content folder the person chooses
//!   (RUSTUDIO_CONTENT_DIR, else ~/.local/share/rustudio/content).
//! * `file://` URLs and plain paths (relative ones next to the open file).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
#[allow(unused_imports)]
use crate::time::{Duration, Instant, SystemTime};

#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::api::{
    public_asset_batch, public_asset_typed, public_download_location, AssetDownloadError,
};

use glam::{Vec2, Vec3};

use crate::mesh;
use crate::texture::{self, Rgba};

// Shared by render, audio and script preload requests. 0 = None, 1 = Loading,
// 2 = Success, 3 = Failure; keys use one canonical asset URI.
static CONTENT_STATUS: std::sync::LazyLock<Mutex<HashMap<String, u8>>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
fn content_key(id: &str) -> String {
    match asset_ref(id) { Some(a) => format!("rbxassetid://{}{}",a.id,a.version.map(|v|format!("?version={v}")).unwrap_or_default()), None => id.to_string() }
}
/// Counts every change of a content status: who polls statuses (the
/// AssetFetchStatus signals, domains/assets_cloud.rs) looks again only when
/// this moved.
static CONTENT_STATUS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
pub fn content_status_generation() -> u64 {
    CONTENT_STATUS_GEN.load(std::sync::atomic::Ordering::Relaxed)
}
pub fn content_fetch_status(id: &str) -> u8 {
    if id.is_empty() {return 3}
    CONTENT_STATUS.lock().ok().and_then(|s|s.get(&content_key(id)).copied()).unwrap_or(0)
}
pub fn content_queue_size() -> usize {
    CONTENT_STATUS.lock().map(|s|s.values().filter(|v|**v==1).count()).unwrap_or(0)
}
static CONTENT_FAILURES: Mutex<(u64,Vec<(u64,String)>)> = Mutex::new((0,Vec::new()));
pub fn content_failures_since(cursor: u64) -> (u64,Vec<String>) {
    let f=CONTENT_FAILURES.lock().unwrap_or_else(|e|e.into_inner());
    (f.0,f.1.iter().filter(|(seq,_)|*seq>cursor).map(|(_,id)|id.clone()).collect())
}
pub fn content_track(id: &str, status: u8) {
    if let Ok(mut s)=CONTENT_STATUS.lock(){
        let old=s.insert(content_key(id),status);
        if old!=Some(status) {
            CONTENT_STATUS_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if status==3 && old!=Some(3) && asset_ref(id).is_some() {
            let mut f=CONTENT_FAILURES.lock().unwrap_or_else(|e|e.into_inner());
            f.0+=1;let seq=f.0;f.1.push((seq,id.to_string()));
            if f.1.len()>256 {f.1.remove(0);}
        }
    }
}
fn track_fetch(id: &str, result: &Fetch) {
    content_track(id,match result {Fetch::Ready(_)=>2,Fetch::Pending=>1,Fetch::Unavailable(_)=>3});
}

pub type SharedClient = Arc<Mutex<Option<rustudio_account::Client>>>;

pub fn content_dir() -> PathBuf {
    if let Ok(p) = std::env::var("RUSTUDIO_CONTENT_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let link = crate::paths::data().join("rustudio/content");
    if !link.exists() {
        // No link to a Studio install: Studio installed on this Mac, else
        // the copy rustudio downloaded.
        if let Some(d) = crate::paths::installed_studio().or_else(crate::studio_content::installed) {
            return d.join("content");
        }
    }
    link
}

/// The asset cache folder: RUSTUDIO_CACHE_DIR, else ~/.cache/rustudio.
pub fn cache_dir() -> PathBuf {
    if let Ok(p) = std::env::var("RUSTUDIO_CACHE_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    crate::paths::cache().join("rustudio")
}

/// `RUSTUDIO_OFFLINE=1` (FORK-PLAN §8.3): serve the disk cache and the
/// local asset store only — no download is scheduled or attempted, and no
/// session is waited for. Read on every call so a harness or a test can
/// toggle it; the launcher sets it before the player starts.
pub fn offline() -> bool {
    std::env::var_os("RUSTUDIO_OFFLINE").is_some_and(|v| v == "1")
}

fn offline_unavailable(id: u64) -> String {
    format!("offline (RUSTUDIO_OFFLINE=1): asset {id} is not in the cache or the local asset store")
}

/// An optional local asset store: a folder of `<id>` or `<id>.<ext>` files,
/// named by `RUSTUDIO_LOCAL_ASSETS`. Off unless that is set. Read only.
pub fn local_assets_dir() -> Option<PathBuf> {
    // (or the rustudio option: crates/rustudio-core/src/rustudio_settings.rs)
    crate::rustudio_settings::local_assets()
}

fn local_asset(id: u64) -> Option<Vec<u8>> {
    local_asset_path(id).and_then(|p| std::fs::read(p).ok())
}

/// The file behind an asset id on this machine: the local store
/// (`RUSTUDIO_LOCAL_ASSETS`, if set), then the rbxasset upload ledger
/// (~/.local/share/rbxasset/ledger.json: your uploads → their original files).
pub fn local_asset_path(id: u64) -> Option<PathBuf> {
    local_store_path(id).or_else(|| ledger_path(id))
}

/// The local store's entry for `id` (`local_assets_dir`). Used for images only
/// when Roblox's copy can't be had (`fetch_cached`): such a folder may hold
/// stand-ins of another size, and a smaller image drawn in place of a sprite
/// sheet puts every ImageRect frame in the wrong cell.
pub fn local_store_path(id: u64) -> Option<PathBuf> {
    if let Some(dir) = local_assets_dir() {
        for ext in [
            "",
            ".mesh",
            ".png",
            ".jpg",
            ".dds",
            ".wav",
            ".ogg",
            ".mp3",
            ".webm",
            ".rbxm",
            ".rbxmx",
            ".anim.rbxm",
            ".decal.rbxmx",
            ".fbx",
        ] {
            let p = dir.join(format!("{id}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Entry from rbxasset's upload ledger (`~/.local/share/rbxasset/ledger.json`).
pub fn upload_ledger_path(id: u64) -> Option<PathBuf> {
    let ledger = std::env::var("RUSTUDIO_ASSET_LEDGER")
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::paths::data().join("rbxasset/ledger.json"));
    static LEDGER: Mutex<Option<(PathBuf, std::time::SystemTime, HashMap<u64, PathBuf>)>> = Mutex::new(None);
    path_map(&LEDGER, &ledger, id)
}

/// Entry from rustudio's local `asset-sources.json` (`~/.local/share/rustudio/asset-sources.json`).
pub fn asset_source_path(id: u64) -> Option<PathBuf> {
    let sources = std::env::var("RUSTUDIO_ASSET_SOURCES")
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::paths::data().join("rustudio/asset-sources.json"));
    static SOURCES: Mutex<Option<(PathBuf, std::time::SystemTime, HashMap<u64, PathBuf>)>> = Mutex::new(None);
    path_map(&SOURCES, &sources, id)
}

/// Local-only asset source (`RUSTUDIO_LOCAL_ASSETS` or `asset-sources.json`),
/// excluding the `rbxasset` upload ledger so uploaded Roblox assets can be
/// fetched as Roblox's converted `.rbxm` first.
pub fn local_only_asset_path(id: u64) -> Option<PathBuf> {
    local_store_path(id).or_else(|| asset_source_path(id))
}

/// Non-blocking lookup of already-local or on-disk cached asset bytes.
pub fn cached_bytes(id: &str, doc_dir: Option<&std::path::Path>) -> Option<Vec<u8>> {
    if let Some(b) = generated(id) {
        return Some((*b).clone());
    }
    if let Some(a) = asset_ref(id) {
        if let Some(b) = local_asset(a.id) {
            return Some(b.to_vec());
        }
        if let Some(b) = read_cache_file(&cache_path(a)) {
            return Some(b);
        }
        return None;
    }
    let p = resolve(id, doc_dir)?;
    std::fs::read(p).ok()
}

/// An upload's source file on this machine: rbxasset's upload ledger
/// (`path` per entry), else rustudio's own `asset-sources.json`
/// (`{"<asset id>": "<file>"}`, ~/.local/share/rustudio/) for uploads whose
/// recorded source is gone (a /tmp upload copy) but an equivalent file
/// exists. Needed because Roblox refuses another creator's private models to
/// a collaborator's session (a live Team Create join), so the place's own
/// InsertService:LoadAsset packs can only come from disk.
fn ledger_path(id: u64) -> Option<PathBuf> {
    upload_ledger_path(id).or_else(|| asset_source_path(id))
}

/// One id → file map from a JSON file, reloaded when the file or path changes.
/// Takes either the ledger's shape (objects with `assetId` + `path`) or plain
/// `"id": "path"` pairs. Only files that exist count.
fn path_map(
    cache: &Mutex<Option<(PathBuf, std::time::SystemTime, HashMap<u64, PathBuf>)>>,
    file: &std::path::Path,
    id: u64,
) -> Option<PathBuf> {
    let mtime = std::fs::metadata(file).and_then(|m| m.modified()).ok()?;
    let mut guard = cache.lock().ok()?;
    if guard.as_ref().is_none_or(|(p, t, _)| p != file || *t != mtime) {
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        let mut map = HashMap::new();
        if let Some(obj) = json.as_object() {
            for (k, v) in obj {
                if let Some(path) = v.as_str() {
                    if let Ok(aid) = k.parse() {
                        map.insert(aid, PathBuf::from(path));
                    }
                    continue;
                }
                let aid = v.get("assetId").and_then(|a| {
                    a.as_u64()
                        .or_else(|| a.as_str().and_then(|s| s.parse().ok()))
                });
                if let (Some(aid), Some(path)) = (aid, v.get("path").and_then(|p| p.as_str())) {
                    map.insert(aid, PathBuf::from(path));
                }
            }
        }
        *guard = Some((file.to_path_buf(), mtime, map));
    }
    guard.as_ref()?.2.get(&id).filter(|p| p.is_file()).cloned()
}

/// Content made while the program runs (meshes and textures from imported
/// FBX models), under `rbxtemp://rustudio/...` ids.
static GENERATED: Mutex<Option<HashMap<String, Arc<Vec<u8>>>>> = Mutex::new(None);

pub fn register_generated(id: &str, bytes: Vec<u8>) {
    if let Ok(mut g) = GENERATED.lock() {
        g.get_or_insert_with(HashMap::new)
            .insert(id.to_string(), Arc::new(bytes));
    }
}

/// Release content whose owning Play DataModel has ended.
pub fn unregister_generated(id:&str){
    if let Ok(mut generated)=GENERATED.lock(){if let Some(generated)=generated.as_mut(){generated.remove(id);}}
}

pub fn generated(id: &str) -> Option<Arc<Vec<u8>>> {
    if !id.starts_with("rbxtemp://") {
        return None;
    }
    GENERATED.lock().ok()?.as_ref()?.get(id).cloned()
}

/// A cloud asset reference: id and optional version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AssetRef {
    pub id: u64,
    pub version: Option<u64>,
}

/// Parses the asset id forms Roblox content uses.
pub fn asset_ref(content: &str) -> Option<AssetRef> {
    let s = content.trim();
    let num = |t: &str| -> Option<u64> {
        t.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .ok()
    };
    let version = |t: &str| t.find("version=").and_then(|i| num(&t[i + 8..]));
    if let Some(rest) = s.strip_prefix("rbxassetid://") {
        return num(rest).map(|id| AssetRef {
            id,
            version: version(rest),
        });
    }
    // `?ID=` counts too (old models: `http://www.roblox.com/asset/?ID=94746105`).
    let lower = s.to_ascii_lowercase();
    if let Some(i) = lower.find("?id=").or_else(|| lower.find("&id=")) {
        if lower.contains("roblox.com") {
            return num(s[i + 4..].trim_ascii_start()).map(|id| AssetRef {
                id,
                version: version(s),
            });
        }
    }
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
        return s.parse().ok().map(|id| AssetRef { id, version: None });
    }
    if let Some(rest) = strip_rbxasset_prefix(s) {
        return legacy_content(rest).map(|id| AssetRef { id, version: None });
    }
    None
}

fn strip_rbxasset_prefix(s: &str) -> Option<&str> {
    if s.as_bytes()
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"rbxasset://"))
    {
        Some(&s[11..])
    } else {
        None
    }
}

/// Resolves `rel` under `base` case-insensitively segment by segment (needed on
/// Linux/Android where Roblox's classic `rbxasset://Textures/...` paths mix case
/// against Studio's lowercase `content/textures/...`).
fn resolve_case_insensitive(base: &Path, rel: &str) -> Option<PathBuf> {
    if !base.is_dir() {
        return None;
    }
    let mut cur = base.to_path_buf();
    for seg in rel.split(['/', '\\']).filter(|s| !s.is_empty() && *s != ".") {
        if seg == ".." {
            return None;
        }
        let exact = cur.join(seg);
        if exact.exists() {
            cur = exact;
            continue;
        }
        let found = std::fs::read_dir(&cur).ok()?.flatten().find(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(seg))
        })?;
        cur = found.path();
    }
    cur.is_file().then_some(cur)
}

/// The asset id Studio loads for an old built-in file that content/ no
/// longer ships (`rbxasset://fonts/sword.mesh` is asset 12221720): Studio's
/// LegacyContentTable, `assets/legacy-content.tsv`. Paths match without case
/// (Studio's content folder is on Windows). A file that is there locally
/// (content/ or PlatformContent/pc) still wins.
fn legacy_content(rest: &str) -> Option<u64> {
    static TABLE: std::sync::OnceLock<HashMap<String, u64>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| legacy_table(&content_dir()));
    legacy_lookup(table, rest)
}

/// The legacy table less the files `content` (or its PlatformContent/pc)
/// still has.
fn legacy_table(content: &Path) -> HashMap<String, u64> {
    let platform = content
        .canonicalize()
        .ok()
        .and_then(|c| c.parent().map(|p| p.join("PlatformContent/pc")));
    include_str!("../../../assets/legacy-content.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .filter(|(p, _)| !content.join(p).is_file() && !platform.as_ref().is_some_and(|d| d.join(p).is_file()))
        .filter_map(|(p, id)| Some((p.to_ascii_lowercase(), id.trim().parse().ok()?)))
        .collect()
}

fn normalize_rbxasset(rest: &str) -> String {
    rest.replace('\\', "/")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn legacy_lookup(table: &HashMap<String, u64>, rest: &str) -> Option<u64> {
    let key = normalize_rbxasset(rest).to_ascii_lowercase();
    if let Some(id) = table.get(&key) {
        return Some(*id);
    }
    // Old sounds were renamed to .mp3 when they left content/: Studio keeps
    // the .wav / .ogg names beside the table (`rbxasset://sounds/swordlunge.wav`,
    // the classic sword's lunge) and plays the .mp3's asset (911864442,
    // TimeLength 0.7837 in Studio 0.748, the same as that asset's length).
    let stem = key.strip_prefix("sounds/")?;
    let stem = stem.strip_suffix(".wav").or_else(|| stem.strip_suffix(".ogg"))?;
    table.get(&format!("sounds/{stem}.mp3")).copied()
}

/// A local file for a non-cloud content id.
pub fn resolve(id: &str, doc_dir: Option<&Path>) -> Option<PathBuf> {
    let id = id.trim();
    if let Some(rest) = strip_rbxasset_prefix(id) {
        let rest_norm = normalize_rbxasset(rest);
        let rest = rest_norm.as_str();
        // rbxasset:// names a file in the content folder, nothing outside it.
        if !Path::new(rest)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return None;
        }
        let p = content_dir().join(rest);
        // Like Studio: what isn't in content/ may be in StudioContent (built-in
        // plugin & DeveloperFramework UI textures), PlatformContent/pc (default
        // skybox, terrain), or ExtraContent beside it.
        if !p.exists() {
            if let Some(ci) = resolve_case_insensitive(&content_dir(), rest) {
                return Some(ci);
            }
            if let Some(alt) = content_dir()
                .canonicalize()
                .ok()
                .and_then(|c| c.parent().map(|s| s.to_path_buf()))
                .into_iter()
                .chain(crate::default_scripts::studio_dir())
                .chain(crate::paths::installed_studio())
                .chain(crate::paths::windows_studio_install())
                .flat_map(|s| [
                    s.join("content"),
                    s.join("StudioContent"),
                    s.join("PlatformContent/pc"),
                    s.join("ExtraContent"),
                ])
                .find_map(|root| {
                    let exact = root.join(rest);
                    if exact.is_file() {
                        Some(exact)
                    } else {
                        resolve_case_insensitive(&root, rest)
                    }
                })
            {
                return Some(alt);
            }
            // ... or in its ExtraContent, which the client serves under
            // rbxasset:// too (the CoreScripts' icon font,
            // rbxasset://LuaPackages/Packages/_Index/BuilderIcons/…, and
            // rbxasset://models/ServerCoreScripts.rbxm live there).
            if let Some(alt) = content_dir()
                .canonicalize()
                .ok()
                .and_then(|c| c.parent().map(|s| s.join("ExtraContent").join(rest)))
                .filter(|a| a.is_file())
                .or_else(|| {
                    crate::default_scripts::studio_dir()
                        .map(|s| s.join("ExtraContent").join(rest))
                        .filter(|a| a.is_file())
                })
            {
                return Some(alt);
            }
            // The retired death sound: Studio plays sounds/oof.ogg (its 2022
            // replacement) for it; rustudio plays the classic Oof once fetched.
            if matches!(rest.to_ascii_lowercase().as_str(), "sounds/uuhhh.mp3" | "sounds/uuhhh.wav") {
                let classic = crate::studio_content::classic_oof();
                if classic.is_file() && crate::rustudio_settings::classic_death_sound_use() {
                    return Some(classic);
                }
                crate::studio_content::fetch_classic_oof_once();
                let oof = content_dir().join("sounds/oof.ogg");
                if oof.is_file() {
                    return Some(oof);
                }
            }
            // An old built-in file Studio loads by asset id instead.
            if legacy_content(rest).is_some() {
                return None;
            }
        }
        return Some(p);
    }
    if let Some(rest) = id.strip_prefix("rbxlocaltheme://") {
        let rest_norm = normalize_rbxasset(rest);
        let name = rest_norm.trim_end_matches(".png");
        if name.is_empty()
            || !Path::new(name)
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return None;
        }
        let svg_roots: Vec<PathBuf> = [
            content_dir().join("studio_svg_textures/Shared"),
            content_dir().join("studio_svg_textures/Lua"),
        ]
        .into_iter()
        .chain(
            content_dir()
                .canonicalize()
                .ok()
                .and_then(|c| c.parent().map(|s| s.to_path_buf()))
                .into_iter()
                .chain(crate::default_scripts::studio_dir())
                .chain(crate::paths::installed_studio())
                .chain(crate::paths::windows_studio_install())
                .flat_map(|s| {
                    [
                        s.join("content/studio_svg_textures/Shared"),
                        s.join("content/studio_svg_textures/Lua"),
                    ]
                }),
        )
        .filter(|d| d.is_dir())
        .collect();
        for root in &svg_roots {
            for theme in ["Dark", "Light"] {
                for rel in [
                    format!("WidgetIcons/{theme}/Large/{name}.png"),
                    format!("WidgetIcons/{theme}/Standard/{name}.png"),
                    format!("InsertableObjects/{theme}/Large/{name}.png"),
                    format!("InsertableObjects/{theme}/Standard/{name}.png"),
                    format!("Ribbon/{theme}/Medium/Ribbon{name}.png"),
                    format!("Ribbon/{theme}/Large/Ribbon{name}.png"),
                    format!("Ribbon/{theme}/Standard/Ribbon{name}.png"),
                    format!("Ribbon/{theme}/Standard/Ribbon{name}Small.png"),
                    format!("Ribbon/{theme}/Medium/{name}.png"),
                    format!("Ribbon/{theme}/Large/{name}.png"),
                    format!("Ribbon/{theme}/Standard/{name}.png"),
                ] {
                    let p = root.join(rel);
                    if p.is_file() {
                        return Some(p);
                    }
                }
                if let Ok(rd) = std::fs::read_dir(root) {
                    for entry in rd.flatten() {
                        let cat = entry.path();
                        if !cat.is_dir() {
                            continue;
                        }
                        for size in ["Large", "Medium", "Standard"] {
                            for fname in [
                                format!("{name}.png"),
                                format!("Ribbon{name}.png"),
                                format!("Ribbon{name}Small.png"),
                            ] {
                                let p = cat.join(theme).join(size).join(fname);
                                if p.is_file() {
                                    return Some(p);
                                }
                            }
                        }
                    }
                }
            }
        }
        return None;
    }
    if let Some(rest) = id.strip_prefix("file://") {
        return Some(PathBuf::from(rest));
    }
    if id.contains("://") || asset_ref(id).is_some() {
        return None;
    }
    let p = PathBuf::from(id);
    if p.is_absolute() {
        Some(p)
    } else if let Some(d) = doc_dir {
        Some(d.join(p))
    } else {
        // Play's DataModel copies have no file: an opted-in place folder
        // (note_opened_place) still names where its relative content lives.
        let dirs = opted_in_folders().lock().ok()?.clone();
        dirs.iter().map(|d| d.join(&p)).find(|f| f.is_file())
    }
}

/// Reads a local/bundled content URI (`rbxasset://`, `rbxlocaltheme://`, `file://`,
/// or relative path) into bytes. On `wasm32`, serves from `studio_vfs`.
pub fn read_local_bytes(id: &str, doc_dir: Option<&Path>) -> Option<Arc<Vec<u8>>> {
    if let Some(b) = generated(id) {
        return Some(b);
    }
    if let Some(b) = crate::studio_vfs::read_uri(id) {
        return Some(b);
    }
    resolve(id, doc_dir).and_then(|p| std::fs::read(p).ok().map(Arc::new))
}

/// Reads a file relative to the Studio install root (e.g. `ReflectionMetadata.xml`,
/// `PlatformContent/pc/textures/studs.dds`, `content/fonts/BuilderSans-Regular.otf`).
pub fn read_studio_file(rel: &str) -> Option<Arc<Vec<u8>>> {
    if let Some(b) = crate::studio_vfs::read_studio(rel) {
        return Some(b);
    }
    let dir = crate::default_scripts::studio_dir()?;
    std::fs::read(dir.join(rel)).ok().map(Arc::new)
}

/// Reads a UTF-8 text file relative to the Studio install root.
pub fn read_studio_text(rel: &str) -> Option<String> {
    if let Some(t) = crate::studio_vfs::read_studio_text(rel) {
        return Some(t);
    }
    let dir = crate::default_scripts::studio_dir()?;
    std::fs::read_to_string(dir.join(rel)).ok()
}

pub enum Fetch {
    Ready(Arc<Vec<u8>>),
    Pending,
    Unavailable(String),
}

/// Texture-specific resolution errors. Raw model/mesh fetches are not changed.
#[derive(Debug, PartialEq, Eq)]
pub enum TextureResolveError {
    Refused(String),
    Unavailable(String),
    InvalidWrapper(String),
    CircularReference,
    NestedWrapper,
    InvalidImage,
    UnsupportedFormat(String),
}

impl std::fmt::Display for TextureResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(e) => write!(f, "texture asset refused: {e}"),
            Self::Unavailable(e) => write!(f, "texture asset unavailable: {e}"),
            Self::InvalidWrapper(e) => write!(f, "invalid Decal XML: {e}"),
            Self::CircularReference => f.write_str("circular Decal image reference"),
            Self::NestedWrapper => f.write_str("nested Decal image reference (one hop allowed)"),
            Self::InvalidImage => f.write_str("Decal target is not a PNG, JPEG, DDS, BMP or TGA image"),
            Self::UnsupportedFormat(head) => write!(f, "texture: unrecognised format (first bytes: {head})"),
        }
    }
}

fn texture_xml_head(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len());
    &bytes[start..]
}

fn texture_xml(bytes: &[u8]) -> bool {
    let bytes = texture_xml_head(bytes);
    (bytes.starts_with(b"<roblox") && !bytes.starts_with(b"<roblox!")) || bytes.starts_with(b"<?xml")
}

fn is_texture_wrapper(bytes: &[u8]) -> bool {
    bytes.starts_with(b"<roblox!") || texture_xml(bytes)
}

fn image_magic(bytes: &[u8]) -> bool {
    texture::is_supported_image(bytes)
}

/// Only accept explicit Roblox cloud ids in an asset wrapper, never a local
/// path, arbitrary URL, thumbnail, or a generated content URI.
fn decal_image_ref(uri: &str) -> Option<AssetRef> {
    let lower = uri.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("rbxassetid://") {
        let (id, version) = if let Some((id, version)) = rest.split_once("?version=").or_else(|| rest.split_once("&version=")) {
            (id, Some(version.parse::<u64>().ok()?))
        } else {
            (rest, None)
        };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let id = id.parse::<u64>().ok()?;
        return (id != 0).then_some(AssetRef { id, version });
    }
    let query = [
        "https://www.roblox.com/asset/?",
        "http://www.roblox.com/asset/?",
        "https://roblox.com/asset/?",
        "http://roblox.com/asset/?",
        "https://www.roblox.com/asset?",
        "http://www.roblox.com/asset?",
        "https://roblox.com/asset?",
        "http://roblox.com/asset?",
        "https://assetdelivery.roblox.com/v1/asset/?",
        "http://assetdelivery.roblox.com/v1/asset/?",
        "https://assetdelivery.roblox.com/v1/asset?",
        "http://assetdelivery.roblox.com/v1/asset?",
    ]
    .iter()
    .find_map(|prefix| lower.strip_prefix(*prefix))?;
    let mut id: Option<u64> = None;
    let mut version: Option<u64> = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        match k {
            "id" => id = Some(v.parse::<u64>().ok()?),
            "version" => version = Some(v.parse::<u64>().ok()?),
            _ => {}
        }
    }
    let id = id?;
    (id != 0).then_some(AssetRef { id, version })
}

fn texture_asset_uri(a: AssetRef) -> String {
    match a.version {
        Some(v) => format!("rbxassetid://{}?version={v}", a.id),
        None => format!("rbxassetid://{}", a.id),
    }
}

fn decal_xml_image(bytes: &[u8]) -> Result<AssetRef, TextureResolveError> {
    use rbx_dom_weak::types::Variant;
    let invalid = |why: &str| TextureResolveError::InvalidWrapper(why.to_string());
    if bytes.len() > 1024 * 1024 { return Err(invalid("wrapper exceeds 1 MiB")); }
    let dom = if bytes.starts_with(b"<roblox!") {
        crate::doc::Document::decode(bytes)
            .map_err(|e| TextureResolveError::InvalidWrapper(e))?
    } else {
        if bytes.windows(9).any(|w| w.eq_ignore_ascii_case(b"<!DOCTYPE")) {
            return Err(invalid("DTD is not allowed"));
        }
        rbx_xml::from_reader_default(std::io::Cursor::new(texture_xml_head(bytes)))
            .map_err(|e| TextureResolveError::InvalidWrapper(e.to_string()))?
    };
    let mut targets = dom.descendants().filter(|i| {
        matches!(
            i.class.as_str(),
            "Decal" | "Texture" | "Shirt" | "Pants" | "ShirtGraphic"
        )
    });
    let inst = targets.next().ok_or_else(|| invalid("no Decal instance"))?;
    if targets.next().is_some() { return Err(invalid("ambiguous Decal instances")); }
    // Reflection migrations may expose the legacy property or its Content twin.
    let prop_names: &[&str] = match inst.class.as_str() {
        "Shirt" => &["ShirtTemplate", "ShirtTemplateContent"],
        "Pants" => &["PantsTemplate", "PantsTemplateContent"],
        "ShirtGraphic" => &["Graphic", "TextureContent"],
        _ => &["Texture", "TextureContent", "ColorMap", "ColorMapContent"],
    };
    let mut target = None;
    for &name in prop_names {
        let Some(value) = inst.properties.get(&name.into()) else { continue; };
        let uri = match value {
            Variant::Content(c) => c.as_uri(),
            Variant::ContentId(c) => Some(c.as_str()),
            Variant::String(s) => Some(s.as_str()),
            _ => None,
        };
        let Some(uri) = uri.filter(|s| !s.trim().is_empty()) else { continue; };
        let a = decal_image_ref(uri).ok_or_else(|| invalid("not a Roblox image URI"))?;
        if target.is_some_and(|other| other != a) { return Err(invalid("conflicting image references")); }
        target = Some(a);
    }
    target.ok_or_else(|| invalid("missing image Content"))
}

/// A one-hop texture resolver. Keep the alias separately from raw asset bytes:
/// a Decal is still a model for InsertService and other raw-content consumers.
#[derive(Default)]
pub struct TextureResolver {
    aliases: HashMap<AssetRef, AssetRef>,
}

impl TextureResolver {
    /// Ready image bytes, None while the existing downloader is pending.
    /// The supplied fetch must use the normal authorized asset path.
    pub fn resolve(&mut self, id: &str, mut fetch: impl FnMut(&str) -> Fetch)
        -> Result<Option<Arc<Vec<u8>>>, TextureResolveError>
    {
        fn check_refusal(a: Option<AssetRef>) -> Result<(), TextureResolveError> {
            if let Some(why) = a.and_then(|a| refused(a.id)) {
                return Err(TextureResolveError::Refused(why));
            }
            Ok(())
        }
        fn read(id: &str, fetch: &mut impl FnMut(&str) -> Fetch)
            -> Result<Option<Arc<Vec<u8>>>, TextureResolveError>
        {
            let a = asset_ref(id);
            check_refusal(a)?;
            let result = fetch(id);
            check_refusal(a)?;
            match result {
                Fetch::Ready(b) => Ok(Some(b)),
                Fetch::Pending => Ok(None),
                Fetch::Unavailable(e) => {
                    let lower = e.to_ascii_lowercase();
                    if lower.contains("http 401") || lower.contains("http 403")
                        || lower.contains("authentication required") || lower.contains("not authorized")
                    {
                        Err(TextureResolveError::Refused(e))
                    } else {
                        Err(TextureResolveError::Unavailable(e))
                    }
                }
            }
        }
        let source = asset_ref(id);
        check_refusal(source)?;
        let target = match source.and_then(|a| self.aliases.get(&a).copied()) {
            Some(a) => a,
            None => {
                let Some(bytes) = read(id, &mut fetch)? else { return Ok(None); };
                if image_magic(&bytes) { return Ok(Some(bytes)); }
                if !is_texture_wrapper(&bytes) {
                    let head = bytes.iter().take(4).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
                    return Err(TextureResolveError::UnsupportedFormat(head));
                }
                let source = source.ok_or_else(|| TextureResolveError::InvalidWrapper("wrapper is not a cloud asset".into()))?;
                let target = decal_xml_image(&bytes)?;
                // Compare numeric ids even when the wrapper changes version.
                let mut visited = HashSet::from([source.id]);
                if !visited.insert(target.id) { return Err(TextureResolveError::CircularReference); }
                self.aliases.insert(source, target);
                target
            }
        };
        let Some(bytes) = read(&texture_asset_uri(target), &mut fetch)? else { return Ok(None); };
        if is_texture_wrapper(&bytes) { return Err(TextureResolveError::NestedWrapper); }
        if !image_magic(&bytes) { return Err(TextureResolveError::InvalidImage); }
        Ok(Some(bytes))
    }
}

/// Downloads cloud assets in the background into the disk cache.
pub struct AssetStore {
    client: Option<SharedClient>,
    /// Treat scripts as running whatever the live state (tests).
    pub scripts_running: bool,
    pending: HashSet<AssetRef>,
    failed: HashMap<AssetRef, String>,
    memory: HashMap<AssetRef, Arc<Vec<u8>>>,
    memory_bytes: usize,
    texture_resolver: TextureResolver,
    tx: Sender<(AssetRef, Result<(), String>)>,
    rx: Receiver<(AssetRef, Result<(), String>)>,
    /// Lines for the Output panel.
    pub messages: Vec<String>,
    /// Said once: Roblox wants a signed-in session for these downloads.
    auth_told: bool,
    /// Asked for while the session check was running, or failed before a
    /// sign-in: handed back from `poll` for the caches to retry.
    deferred: Vec<AssetRef>,
    /// Results `wait_pending` took off the channel, for the next `poll`.
    early: Vec<(AssetRef, Result<(), String>)>,
    /// Incremented whenever previously failed downloads become retryable
    /// (sign-in completes, `retry_ids` clears failures, etc.) so downstream
    /// image caches (Gui) drop stale `Img::Failed` entries.
    retry_epoch: u64,
}

impl Default for AssetStore {
    fn default() -> Self {
        let (tx, rx) = channel();
        AssetStore {
            client: None,
            scripts_running: false,
            pending: HashSet::new(),
            failed: HashMap::new(),
            memory: HashMap::new(),
            memory_bytes: 0,
            texture_resolver: TextureResolver::default(),
            tx,
            rx,
            messages: Vec::new(),
            auth_told: false,
            deferred: Vec::new(),
            early: Vec::new(),
            retry_epoch: 0,
        }
    }
}

/// The signed-in session for background loads (set with the asset store's).
static SESSION: Mutex<Option<SharedClient>> = Mutex::new(None);

pub fn session_client() -> Option<SharedClient> {
    SESSION.lock().ok()?.clone()
}

/// Whether a session is signed in (for downloads that wait).
pub fn signed_in() -> bool {
    session_client().is_some()
}

/// A session check is under way (set when it starts).
static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn session_checking(on: bool) {
    CHECKING.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub fn session_is_checking() -> bool {
    CHECKING.load(std::sync::atomic::Ordering::SeqCst)
}

/// The session check ended (from its worker thread): signed in or not.
pub fn session_ready(client: Option<SharedClient>) {
    let signed_in = client.is_some();
    if let Ok(mut g) = SESSION.lock() {
        *g = client;
    }
    if signed_in {
        forget_refusals();
    }
    session_checking(false);
}

// ------------------------------------------------------------ refusals

/// Assets delivery refused this process (private to their owner, deleted,
/// moderated): asking again costs a request and gets the same answer. A
/// place's preload lists name its owner's private animations by the
/// hundred; without this every PreloadAsync (the server's, then each
/// client's) and every play of them asked again. A login session can
/// change the answer, so it empties the list.
static REFUSED: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);

fn refused(id: u64) -> Option<String> {
    REFUSED.lock().ok()?.as_ref()?.get(&id).cloned()
}

fn note_refused(id: u64, why: &str) {
    if let Ok(mut g) = REFUSED.lock() {
        g.get_or_insert_with(HashMap::new).insert(id, why.to_string());
    }
}

/// A session arrived (or changed): what was private may be served now.
pub fn forget_refusals() {
    if let Ok(mut g) = REFUSED.lock() {
        *g = None;
    }
}

/// True if `id` is currently recorded in the process-wide refusal cache.
pub fn is_refused_id(id: u64) -> bool {
    refused(id).is_some()
}

/// Forgets cached refusals for specific asset IDs (e.g. when a newly uploaded
/// asset is re-inserted after Roblox moderation finishes). Returns `true` if
/// any refusal entry was removed.
pub fn forget_refusal_ids(ids: &[u64]) -> bool {
    if ids.is_empty() {
        return false;
    }
    let mut removed = false;
    if let Ok(mut g) = REFUSED.lock() {
        if let Some(map) = g.as_mut() {
            for id in ids {
                if map.remove(id).is_some() {
                    removed = true;
                }
            }
        }
    }
    removed
}

/// Notes a refusal and gives the error back as text.
#[cfg(not(target_arch = "wasm32"))]
fn download_error(id: u64, error: AssetDownloadError) -> String {
    if let AssetDownloadError::Refused(_) = &error {
        note_refused(id, &error.to_string());
    }
    error.to_string()
}

// ------------------------------------------------------- shared downloads

/// One download per asset at a time: a second asker for the same asset
/// (a preload and the first play of an animation; the server's and the
/// client's preloads of one list; a part's texture asked by the scene while
/// a script preloads it) waits for the first's bytes instead of asking
/// delivery again.
static INFLIGHT: LazyLock<Mutex<HashMap<AssetRef, Arc<Inflight>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Default)]
struct Inflight {
    done: Mutex<Option<Result<Arc<Vec<u8>>, String>>>,
    changed: Condvar,
}

/// Runs `download` (which also writes the cache file) unless another
/// thread is already downloading `a`, in which case its result is shared.
fn download_shared(a: AssetRef, download: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<Arc<Vec<u8>>, String> {
    let (slot, first) = {
        let mut m = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        match m.get(&a) {
            Some(slot) => (slot.clone(), false),
            None => {
                let slot = Arc::new(Inflight::default());
                m.insert(a, slot.clone());
                (slot, true)
            }
        }
    };
    if !first {
        let mut done = slot.done.lock().unwrap_or_else(|e| e.into_inner());
        while done.is_none() {
            done = slot.changed.wait(done).unwrap_or_else(|e| e.into_inner());
        }
        return done.clone().unwrap();
    }
    // Publishes on every exit, a panic in `download` included: nobody
    // waits forever on a download that never finished.
    struct Publish(AssetRef, Arc<Inflight>);
    impl Drop for Publish {
        fn drop(&mut self) {
            let mut done = self.1.done.lock().unwrap_or_else(|e| e.into_inner());
            if done.is_none() {
                *done = Some(Err("download did not finish".into()));
            }
            drop(done);
            self.1.changed.notify_all();
            if let Ok(mut m) = INFLIGHT.lock() {
                m.remove(&self.0);
            }
        }
    }
    let publish = Publish(a, slot.clone());
    let result = download().map(Arc::new);
    *slot.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
    drop(publish);
    result
}

/// How soon a download is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Something waits for it: a part on screen, a sound told to play, an
    /// animation a track was made for.
    Needed,
    /// ContentProvider:PreloadAsync, warming the cache: after everything
    /// needed, and never on more than a few of the download slots.
    Preload,
}

/// Preloads downloading at once, out of [`MAX_ASSET_DOWNLOADS`]: the rest
/// of the slots stay free for what is needed now.
#[cfg(target_os = "android")]
pub const MAX_PRELOAD_DOWNLOADS: usize = 5;
#[cfg(target_os = "ios")]
pub const MAX_PRELOAD_DOWNLOADS: usize = 3;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub const MAX_PRELOAD_DOWNLOADS: usize = 8;

struct Scheduler {
    state: Mutex<Queues>,
    changed: Condvar,
}

#[derive(Default)]
struct Queues {
    needed: std::collections::VecDeque<DownloadJob>,
    preload: std::collections::VecDeque<DownloadJob>,
    preload_active: usize,
    needed_streak: usize,
}

impl Scheduler {
    fn push(&self, priority: Priority, job: DownloadJob) {
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match priority {
            Priority::Needed => q.needed.push_back(job),
            Priority::Preload => q.preload.push_back(job),
        }
        drop(q);
        self.changed.notify_one();
    }

    /// The next job: a needed one, else a preload while fewer than
    /// [`MAX_PRELOAD_DOWNLOADS`] run — with a periodic fairness slot for
    /// preloads so `ContentProvider:PreloadAsync` (e.g. spawn-area meshes
    /// during a loading screen) cannot starve behind thousands of distant
    /// scene assets in `needed`.
    fn next(&self) -> (DownloadJob, Priority) {
        let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if q.needed_streak >= 4
                && q.preload_active < MAX_PRELOAD_DOWNLOADS
                && !q.preload.is_empty()
            {
                if let Some(job) = q.preload.pop_front() {
                    q.preload_active += 1;
                    q.needed_streak = 0;
                    return (job, Priority::Preload);
                }
            }
            if let Some(job) = q.needed.pop_front() {
                q.needed_streak = q.needed_streak.saturating_add(1);
                return (job, Priority::Needed);
            }
            if q.preload_active < MAX_PRELOAD_DOWNLOADS {
                if let Some(job) = q.preload.pop_front() {
                    q.preload_active += 1;
                    q.needed_streak = 0;
                    return (job, Priority::Preload);
                }
            }
            q = self.changed.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn finished(&self, priority: Priority) {
        if priority == Priority::Preload {
            let mut q = self.state.lock().unwrap_or_else(|e| e.into_inner());
            q.preload_active -= 1;
            drop(q);
            self.changed.notify_all();
        }
    }

    fn has_queued(&self) -> bool {
        let q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !q.needed.is_empty() || !q.preload.is_empty()
    }

    #[cfg(test)]
    fn queued(&self) -> (usize, usize) {
        let q = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (q.needed.len(), q.preload.len())
    }
}

/// Queues a download job for the asset workers.
pub fn schedule(priority: Priority, job: impl FnOnce() + Send + 'static) {
    LazyLock::force(&ASSET_WORKERS);
    SCHEDULER.push(priority, Box::new(job));
}

static SCHEDULER: LazyLock<Scheduler> = LazyLock::new(|| Scheduler {
    state: Mutex::new(Queues::default()),
    changed: Condvar::new(),
});

/// How long ContentProvider:PreloadAsync waits for its list, in seconds
/// (RUSTUDIO_PRELOAD_DEADLINE overrides; domains/assets_cloud.rs). Roblox
/// waits for each asset to arrive or time out; a place that preloads 2000
/// assets from the server script that then starts its game would wait
/// minutes on a slow link. What is still queued at the deadline is
/// reported TimedOut and goes on downloading.
pub fn preload_deadline() -> f64 {
    std::env::var("RUSTUDIO_PRELOAD_DEADLINE")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(20.0)
}

/// A download held open (tests): every asker of `a` waits on it until
/// [`DownloadHold::release`] hands them the bytes, as a slow link would.
#[doc(hidden)]
pub struct DownloadHold(AssetRef, Arc<Inflight>);

#[doc(hidden)]
pub fn hold_download(a: AssetRef) -> DownloadHold {
    let slot = Arc::new(Inflight::default());
    INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).insert(a, slot.clone());
    DownloadHold(a, slot)
}

impl DownloadHold {
    pub fn release(self, result: Result<Vec<u8>, String>) {
        *self.1.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.map(Arc::new));
        self.1.changed.notify_all();
        if let Ok(mut m) = INFLIGHT.lock() {
            m.remove(&self.0);
        }
    }
}

/// ContentProvider:PreloadAsync's fetch of one content id, after what the
/// scene and the scripts need now; `done` gets true once the bytes are
/// cached (false: can't be had). One queued download serves every asker
/// of the same id (the server's preload, then the client's).
pub fn preload_content(id: &str, done: Arc<Mutex<Option<bool>>>) {
    static WAITERS: Mutex<Option<HashMap<String, Vec<Arc<Mutex<Option<bool>>>>>>> = Mutex::new(None);
    let key = content_key(id);
    {
        let mut g = WAITERS.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        if let Some(list) = map.get_mut(&key) {
            list.push(done);
            return;
        }
        map.insert(key.clone(), vec![done]);
    }
    let finish = move |key: &str, ok: bool| {
        let waiters = WAITERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|m| m.remove(key))
            .unwrap_or_default();
        for w in waiters {
            *w.lock().unwrap_or_else(|e| e.into_inner()) = Some(ok);
        }
    };
    #[cfg(target_arch = "wasm32")]
    {
        if !place_content_ok(id) {
            content_track(id, 3);
            finish(&key, false);
            return;
        }
        if generated(id).is_some() || crate::studio_vfs::read_uri(id).is_some() {
            content_track(id, 2);
            finish(&key, true);
            return;
        }
        if let Some(a) = asset_ref(id) {
            if a.version.is_none() && crate::studio_vfs::read_rbx_asset(a.id).is_some() {
                content_track(id, 2);
                finish(&key, true);
                return;
            }
            let id_owned = id.to_string();
            wasm_queue_fetch(
                a,
                Priority::Preload,
                session_client(),
                Box::new(move |r| {
                    let ok = r.is_ok();
                    content_track(&id_owned, if ok { 2 } else { 3 });
                    finish(&key, ok);
                }),
            );
            return;
        }
        content_track(id, 3);
        finish(&key, false);
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let id = id.to_string();
        schedule(Priority::Preload, move || {
            let ok = script_content_blocking(&id).is_ok();
            finish(&key, ok);
        });
    }
}

/// Async content prefetch for `wasm32` (used by layered clothing `wrap.rs` and
/// hidden surface removal `hsr.rs` before running CPU fitting on prefetched bytes).
#[cfg(target_arch = "wasm32")]
pub async fn prefetch_content_async(id: &str) -> Result<(), String> {
    if generated(id).is_some() || crate::studio_vfs::read_uri(id).is_some() {
        return Ok(());
    }
    let Some(a) = asset_ref(id) else {
        if id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://") {
            let mut waited = 0u32;
            while (crate::studio_vfs::is_bg_loading() || !crate::studio_vfs::is_loaded()) && waited < 300 {
                crate::studio_vfs::sleep_ms(50).await;
                waited += 1;
                if crate::studio_vfs::read_uri(id).is_some() {
                    return Ok(());
                }
            }
            return if crate::studio_vfs::read_uri(id).is_some() {
                Ok(())
            } else {
                Err(format!("{id}: not in loaded web Studio bundle"))
            };
        }
        return Err(format!("{id} is not a local or cloud asset id"));
    };
    if a.version.is_none() && crate::studio_vfs::read_rbx_asset(a.id).is_some() {
        return Ok(());
    }
    // Wait briefly if session validation is still running on startup.
    let mut waited_sess = 0u32;
    while session_client().is_none() && CHECKING.load(std::sync::atomic::Ordering::SeqCst) && waited_sess < 100 {
        crate::studio_vfs::sleep_ms(50).await;
        waited_sess += 1;
    }
    let done: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
    let done_cb = done.clone();
    wasm_queue_fetch(
        a,
        Priority::Needed,
        session_client(),
        Box::new(move |r| {
            if let Ok(mut g) = done_cb.lock() {
                *g = Some(r);
            }
        }),
    );
    loop {
        if let Ok(mut g) = done.lock() {
            if let Some(r) = g.take() {
                return r;
            }
        }
        crate::studio_vfs::sleep_ms(16).await;
    }
}

/// Shared 3-stage bounded-concurrency, deduplicated async asset fetcher for `wasm32`:
/// 1. Fast local check (`studio_vfs`, browser Cache API, optional `./rbx-assets/<id>.bin`).
/// 2. Coalesced 100-item `POST assetdelivery.roblox.com/v2/assets/batch` URL resolver
///    (reusing in-memory location + terminal-refusal caches, avoiding single-item storms).
/// 3. Bounded-concurrency CDN byte download (`6` mobile / `16` desktop).
#[cfg(target_arch = "wasm32")]
fn wasm_queue_fetch(
    a: AssetRef,
    priority: Priority,
    client: Option<SharedClient>,
    on_done: Box<dyn FnOnce(Result<(), String>)>,
) {
    use rustudio_account::web::web_http::{
        self, BatchItemResult,
    };
    use std::cell::RefCell;
    use std::collections::VecDeque;

    type Callback = Box<dyn FnOnce(Result<(), String>)>;

    struct CacheJob {
        a: AssetRef,
        priority: Priority,
        client: Option<SharedClient>,
    }

    struct ResolveJob {
        a: AssetRef,
        priority: Priority,
        cookie: Option<String>,
        place_id: u64,
        cache_key: String,
    }

    struct DownloadJob {
        a: AssetRef,
        location: Option<String>,
        cookie: Option<String>,
        place_id: u64,
        cache_key: String,
    }

    struct WebPipeline {
        inflight: HashMap<AssetRef, Vec<Callback>>,
        cache_needed: VecDeque<CacheJob>,
        cache_preload: VecDeque<CacheJob>,
        resolve_needed: VecDeque<ResolveJob>,
        resolve_preload: VecDeque<ResolveJob>,
        download_needed: VecDeque<DownloadJob>,
        download_preload: VecDeque<DownloadJob>,
        active_cache_workers: usize,
        resolver_running: bool,
        active_download_workers: usize,
    }

    thread_local! {
        static PIPELINE: RefCell<WebPipeline> = RefCell::new(WebPipeline {
            inflight: HashMap::new(),
            cache_needed: VecDeque::new(),
            cache_preload: VecDeque::new(),
            resolve_needed: VecDeque::new(),
            resolve_preload: VecDeque::new(),
            download_needed: VecDeque::new(),
            download_preload: VecDeque::new(),
            active_cache_workers: 0,
            resolver_running: false,
            active_download_workers: 0,
        });
    }

    fn finish_asset(a: AssetRef, result: Result<(), String>) {
        content_track(
            &format!(
                "rbxassetid://{}{}",
                a.id,
                a.version.map(|v| format!("?version={v}")).unwrap_or_default()
            ),
            if result.is_ok() { 2 } else { 3 },
        );
        let callbacks = PIPELINE.with(|p| p.borrow_mut().inflight.remove(&a).unwrap_or_default());
        for cb in callbacks {
            cb(result.clone());
        }
    }

    fn ensure_download_workers() {
        let max_dl = if crate::rustudio_settings::mobile_ui() { 6 } else { 16 };
        let to_spawn = PIPELINE.with(|p| {
            let mut p = p.borrow_mut();
            let pending = p.download_needed.len() + p.download_preload.len();
            let target = pending.min(max_dl);
            let need = target.saturating_sub(p.active_download_workers);
            p.active_download_workers += need;
            need
        });
        for _ in 0..to_spawn {
            wasm_bindgen_futures::spawn_local(async move {
                loop {
                    let job = PIPELINE.with(|p| {
                        let mut p = p.borrow_mut();
                        let next = p
                            .download_needed
                            .pop_front()
                            .or_else(|| p.download_preload.pop_front());
                        if next.is_none() {
                            p.active_download_workers = p.active_download_workers.saturating_sub(1);
                        }
                        next
                    });
                    let Some(job) = job else { return };

                    let fetched = match job.location.as_deref() {
                        Some(loc) => {
                            web_http::download_resolved_location(
                                job.a.id,
                                job.a.version,
                                loc,
                                job.cookie.as_deref(),
                                job.place_id,
                            )
                            .await
                        }
                        None => {
                            match web_http::download_single_v2_or_v1(
                                job.a.id,
                                job.a.version,
                                job.cookie.as_deref(),
                                job.place_id,
                            )
                            .await
                            {
                                Ok(b) => Ok(b),
                                Err(e)
                                    if job.cookie.is_some()
                                        && job.a.version.is_none()
                                        && e.is_auth_required() =>
                                {
                                    web_http::download_single_v2_or_v1(job.a.id, None, None, 0).await
                                }
                                Err(e) => Err(e),
                            }
                        }
                    };

                    let result = match fetched {
                        Ok(bytes) if !bytes.is_empty() => {
                            let arc = Arc::new(bytes);
                            crate::studio_vfs::insert_rbx_asset(job.a.id, arc.clone());
                            let put_key = job.cache_key;
                            wasm_bindgen_futures::spawn_local(async move {
                                web_http::asset_cache_put(&put_key, &arc).await;
                            });
                            Ok(())
                        }
                        Ok(_) => Err(format!("asset {}: empty response", job.a.id)),
                        Err(e) => Err(format!("asset {}: {}", job.a.id, e.into_error())),
                    };
                    finish_asset(job.a, result);
                }
            });
        }
    }

    fn enqueue_download(priority: Priority, job: DownloadJob) {
        PIPELINE.with(|p| {
            let mut p = p.borrow_mut();
            match priority {
                Priority::Needed => p.download_needed.push_back(job),
                Priority::Preload => p.download_preload.push_back(job),
            }
        });
        ensure_download_workers();
    }

    fn ensure_resolver() {
        let should_start = PIPELINE.with(|p| {
            let mut p = p.borrow_mut();
            if p.resolver_running || (p.resolve_needed.is_empty() && p.resolve_preload.is_empty()) {
                false
            } else {
                p.resolver_running = true;
                true
            }
        });
        if !should_start {
            return;
        }

        wasm_bindgen_futures::spawn_local(async move {
            const MAX_BATCH: usize = 100;
            const MAX_DOWNLOAD_BACKLOG: usize = 200;

            loop {
                // Keep resolved signed URLs fresh by pausing pre-resolution when
                // the download queue already has plenty of ready CDN work.
                loop {
                    let backlog = PIPELINE.with(|p| {
                        let p = p.borrow();
                        p.download_needed.len() + p.download_preload.len()
                    });
                    if backlog < MAX_DOWNLOAD_BACKLOG {
                        break;
                    }
                    web_http::sleep_ms(25).await;
                }

                // Coalesce concurrent cache-misses into a single up-to-100 batch.
                // Skip waiting once 100 items are ready or no cache checks remain in flight.
                for _ in 0..4 {
                    let (ready_len, cache_busy) = PIPELINE.with(|p| {
                        let p = p.borrow();
                        (
                            p.resolve_needed.len() + p.resolve_preload.len(),
                            p.active_cache_workers > 0
                                || !p.cache_needed.is_empty()
                                || !p.cache_preload.is_empty(),
                        )
                    });
                    if ready_len >= MAX_BATCH || (!cache_busy && ready_len > 0) {
                        break;
                    }
                    web_http::sleep_ms(5).await;
                }

                // Drain up to 100 items sharing the same auth bucket (Needed first).
                let batch: Vec<ResolveJob> = PIPELINE.with(|p| {
                    let mut p = p.borrow_mut();
                    let Some(first) = p
                        .resolve_needed
                        .pop_front()
                        .or_else(|| p.resolve_preload.pop_front())
                    else {
                        p.resolver_running = false;
                        return Vec::new();
                    };
                    let bucket_cookie = first.cookie.clone();
                    let bucket_place = first.place_id;
                    let mut out = Vec::with_capacity(MAX_BATCH);
                    out.push(first);

                    let mut drain_matching = |q: &mut VecDeque<ResolveJob>| {
                        let mut deferred = VecDeque::new();
                        while out.len() < MAX_BATCH {
                            let Some(item) = q.pop_front() else { break };
                            if item.cookie == bucket_cookie && item.place_id == bucket_place {
                                out.push(item);
                            } else {
                                deferred.push_back(item);
                            }
                        }
                        while let Some(item) = deferred.pop_back() {
                            q.push_front(item);
                        }
                    };
                    drain_matching(&mut p.resolve_needed);
                    drain_matching(&mut p.resolve_preload);
                    out
                });

                if batch.is_empty() {
                    return;
                }

                let cookie = batch[0].cookie.clone();
                let place_id = batch[0].place_id;
                let keys: Vec<(u64, Option<u64>)> =
                    batch.iter().map(|j| (j.a.id, j.a.version)).collect();
                let outcomes = web_http::resolve_asset_locations_batch(
                    &keys,
                    cookie.as_deref(),
                    place_id,
                )
                .await;

                let mut public_retry: Vec<ResolveJob> = Vec::new();
                for (job, outcome) in batch.into_iter().zip(outcomes.into_iter()) {
                    match outcome {
                        BatchItemResult::Location(url) => {
                            enqueue_download(
                                job.priority,
                                DownloadJob {
                                    a: job.a,
                                    location: Some(url),
                                    cookie: job.cookie,
                                    place_id: job.place_id,
                                    cache_key: job.cache_key,
                                },
                            );
                        }
                        BatchItemResult::Refused {
                            auth_required: true,
                            ..
                        } if job.cookie.is_some() && job.a.version.is_none() => {
                            public_retry.push(job);
                        }
                        BatchItemResult::Refused {
                            status,
                            message,
                            ..
                        } => {
                            finish_asset(
                                job.a,
                                Err(format!("asset {}: HTTP {status}: {message}", job.a.id)),
                            );
                        }
                        BatchItemResult::Unavailable {
                            rate_limited: true,
                            ..
                        } => {
                            finish_asset(job.a, Err(format!("asset {}: HTTP 429", job.a.id)));
                        }
                        BatchItemResult::Unavailable {
                            rate_limited: false,
                            ..
                        } => {
                            enqueue_download(
                                job.priority,
                                DownloadJob {
                                    a: job.a,
                                    location: None,
                                    cookie: job.cookie,
                                    place_id: job.place_id,
                                    cache_key: job.cache_key,
                                },
                            );
                        }
                    }
                }

                // If the session cookie expired (HTTP 401 / auth_required), retry all
                // affected unversioned assets together in one anonymous batch call.
                if !public_retry.is_empty() {
                    let pub_keys: Vec<(u64, Option<u64>)> =
                        public_retry.iter().map(|j| (j.a.id, None)).collect();
                    let pub_outcomes =
                        web_http::resolve_asset_locations_batch(&pub_keys, None, 0).await;
                    for (job, outcome) in public_retry.into_iter().zip(pub_outcomes.into_iter()) {
                        match outcome {
                            BatchItemResult::Location(url) => {
                                enqueue_download(
                                    job.priority,
                                    DownloadJob {
                                        a: job.a,
                                        location: Some(url),
                                        cookie: None,
                                        place_id: 0,
                                        cache_key: job.cache_key,
                                    },
                                );
                            }
                            BatchItemResult::Refused {
                                status,
                                message,
                                ..
                            } => {
                                finish_asset(
                                    job.a,
                                    Err(format!("asset {}: HTTP {status}: {message}", job.a.id)),
                                );
                            }
                            BatchItemResult::Unavailable {
                                rate_limited: true,
                                ..
                            } => {
                                finish_asset(job.a, Err(format!("asset {}: HTTP 429", job.a.id)));
                            }
                            BatchItemResult::Unavailable {
                                rate_limited: false,
                                ..
                            } => {
                                enqueue_download(
                                    job.priority,
                                    DownloadJob {
                                        a: job.a,
                                        location: None,
                                        cookie: None,
                                        place_id: 0,
                                        cache_key: job.cache_key,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        });
    }

    let already_queued = PIPELINE.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(cbs) = p.inflight.get_mut(&a) {
            cbs.push(on_done);
            if priority == Priority::Needed {
                if let Some(pos) = p.cache_preload.iter().position(|j| j.a == a) {
                    if let Some(mut item) = p.cache_preload.remove(pos) {
                        item.priority = Priority::Needed;
                        p.cache_needed.push_back(item);
                    }
                } else if let Some(pos) = p.resolve_preload.iter().position(|j| j.a == a) {
                    if let Some(mut item) = p.resolve_preload.remove(pos) {
                        item.priority = Priority::Needed;
                        p.resolve_needed.push_back(item);
                    }
                } else if let Some(pos) = p.download_preload.iter().position(|j| j.a == a) {
                    if let Some(item) = p.download_preload.remove(pos) {
                        p.download_needed.push_back(item);
                    }
                }
            }
            return true;
        }
        p.inflight.insert(a, vec![on_done]);
        let job = CacheJob { a, priority, client };
        match priority {
            Priority::Needed => p.cache_needed.push_back(job),
            Priority::Preload => p.cache_preload.push_back(job),
        }
        false
    });
    if already_queued {
        return;
    }

    let max_cache_workers = if crate::rustudio_settings::mobile_ui() { 24 } else { 64 };
    let can_spawn = PIPELINE.with(|p| {
        let mut p = p.borrow_mut();
        if p.active_cache_workers < max_cache_workers {
            p.active_cache_workers += 1;
            true
        } else {
            false
        }
    });
    if !can_spawn {
        return;
    }

    wasm_bindgen_futures::spawn_local(async move {
        loop {
            let job = PIPELINE.with(|p| {
                let mut p = p.borrow_mut();
                let next = p
                    .cache_needed
                    .pop_front()
                    .or_else(|| p.cache_preload.pop_front());
                if next.is_none() {
                    p.active_cache_workers = p.active_cache_workers.saturating_sub(1);
                }
                next
            });
            let Some(job) = job else { return };
            let a = job.a;

            if a.version.is_none() && crate::studio_vfs::read_rbx_asset(a.id).is_some() {
                finish_asset(a, Ok(()));
                continue;
            }

            let cache_key = match a.version {
                Some(v) => format!("asset/{}_v{v}", a.id),
                None => format!("asset/{}", a.id),
            };
            if let Some(bytes) = web_http::asset_cache_get(&cache_key).await {
                crate::studio_vfs::insert_rbx_asset(a.id, Arc::new(bytes));
                finish_asset(a, Ok(()));
                continue;
            }

            if a.version.is_none() && crate::studio_vfs::has_local_rbx_asset(a.id).await {
                let url = format!("./rbx-assets/{}.bin", a.id);
                if let Some(bytes) = crate::studio_vfs::fetch_url_bytes(&url)
                    .await
                    .ok()
                    .filter(|b| !b.is_empty())
                {
                    crate::studio_vfs::insert_rbx_asset(a.id, Arc::new(bytes));
                    finish_asset(a, Ok(()));
                    continue;
                }
            }

            let downloader = job
                .client
                .as_ref()
                .and_then(|c| c.lock().ok())
                .and_then(|g| g.as_ref().map(|c| c.session.downloader()));
            let (cookie, place_id) = match downloader {
                Some(d) => {
                    let ck = d.cookie_value();
                    if ck.is_empty() {
                        (None, 0)
                    } else {
                        (Some(ck), rustudio_account::session::place_context())
                    }
                }
                None => (None, 0),
            };

            if cookie.is_none() && a.version.is_some() {
                finish_asset(
                    a,
                    Err(format!("asset {}: sign in to download versioned asset", a.id)),
                );
                continue;
            }

            // Fast-path synchronous location/refusal cache hit skips batching entirely.
            if let Some(cached) =
                web_http::cached_asset_outcome(a.id, a.version, cookie.as_deref(), place_id)
            {
                match cached {
                    BatchItemResult::Location(url) => {
                        enqueue_download(
                            job.priority,
                            DownloadJob {
                                a,
                                location: Some(url),
                                cookie,
                                place_id,
                                cache_key,
                            },
                        );
                        continue;
                    }
                    BatchItemResult::Refused {
                        auth_required: false,
                        status,
                        message,
                    } => {
                        finish_asset(a, Err(format!("asset {}: HTTP {status}: {message}", a.id)));
                        continue;
                    }
                    _ => {}
                }
            }

            PIPELINE.with(|p| {
                let mut p = p.borrow_mut();
                let rj = ResolveJob {
                    a,
                    priority: job.priority,
                    cookie,
                    place_id,
                    cache_key,
                };
                match job.priority {
                    Priority::Needed => p.resolve_needed.push_back(rj),
                    Priority::Preload => p.resolve_preload.push_back(rj),
                }
            });
            ensure_resolver();
        }
    });
}

/// Waits (up to `max`) for a session check that is still running, so a
/// download made right at Play start sees the session (LoadAsset in a
/// server script's first frame). Offline never waits: nothing will be
/// downloaded.
pub fn wait_for_session(max: std::time::Duration) -> bool {
    if offline() {
        return false;
    }
    let t0 = crate::time::Instant::now();
    while CHECKING.load(std::sync::atomic::Ordering::SeqCst) && t0.elapsed() < max {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    signed_in()
}

/// Whether an asset can be had: already on disk, or a session can fetch it
/// (never in offline mode: there the cache and the local store are all).
pub fn reachable(id: u64) -> bool {
    cache_path(AssetRef { id, version: None }).exists()
        || local_asset_path(id).is_some()
        || (!offline() && session_client().is_some())
}

/// A public asset's bytes, blocking: the disk cache, the local asset store,
/// else public asset delivery (anonymous; docs/MATERIALS.md), saved to the cache.
/// For background threads (material packs, animations, avatar parts).
pub fn public_cached(id: u64) -> Result<Arc<Vec<u8>>, String> {
    let key=format!("rbxassetid://{id}");
    content_track(&key,1);
    let result=fetch_cached(id,true);
    content_track(&key,if result.is_ok(){2}else{3});
    result
}

/// Roblox's own copy of an asset (disk cache, else download), skipping the
/// local store: the upload ledger holds an upload's source file (a decal's
/// .png), not the asset Roblox made of it (a Model holding the Decal).
pub fn remote_cached(id: u64) -> Result<Arc<Vec<u8>>, String> {
    let key=format!("rbxassetid://{id}");
    content_track(&key,1);
    let result=fetch_cached(id,false);
    content_track(&key,if result.is_ok(){2}else{3});
    result
}

fn fetch_cached(id: u64, local: bool) -> Result<Arc<Vec<u8>>, String> {
    if let Some(b) = crate::studio_vfs::read_rbx_asset(id) {
        return Ok(b);
    }
    let a = AssetRef { id, version: None };
    if let Some(b) = read_cache_file(&cache_path(a)) {
        return Ok(Arc::new(b));
    }
    // The upload ledger's source files first (the person's own uploads);
    // the local store only after Roblox's copy (see `local_store_path`).
    if let Some(b) = local.then(|| ledger_path(id).and_then(|p| std::fs::read(p).ok())).flatten() {
        return Ok(Arc::new(b));
    }
    if offline() {
        // The local store is all that is left: no download, no session wait.
        let bytes = local
            .then(|| local_store_path(id).and_then(|p| std::fs::read(p).ok()))
            .flatten();
        return match bytes {
            Some(b) => Ok(Arc::new(b)),
            None => Err(offline_unavailable(id)),
        };
    }
    let fetched = match refused(id) {
        Some(why) => Err(why),
        None => download_shared(a, || {
            if let Some(b) = read_cache_file(&cache_path(a)) {
                return Ok(b);
            }
            let b = download_asset_bytes(id)?;
            write_cache(a, &b);
            Ok(b)
        }),
    };
    match fetched {
        Ok(b) => Ok(b),
        Err(e) => {
            if let Some(b) = local.then(|| local_store_path(id).and_then(|p| std::fs::read(p).ok())).flatten() {
                return Ok(Arc::new(b));
            }
            Err(e)
        }
    }
}

/// Reads a non-empty cached asset file (empty files from interrupted writes
/// are treated as a cache miss rather than poisoning texture decoding).
fn read_cache_file(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok().filter(|b| !b.is_empty())
}

/// Atomically writes a non-empty asset file into the disk cache via a sibling
/// temporary file and rename so concurrent readers on Windows/Unix never read
/// a partially written or truncated 0-byte file.
fn write_cache_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("asset.bin");
    let tmp = path.with_file_name(format!("{name}.{pid}.{seq}.tmp"));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            // On Windows, a racing reader/writer can briefly block replace when
            // the destination is already populated with non-empty data.
            if read_cache_file(path).is_some() {
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

/// Saves downloaded bytes under the asset's cache path.
fn write_cache(a: AssetRef, bytes: &[u8]) {
    let _ = write_cache_file(&cache_path(a), bytes);
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "ios", target_os = "android")))]
const MAX_ASSET_DOWNLOADS: usize = 8;
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "ios", target_os = "android"))))]
const MAX_ASSET_DOWNLOADS: usize = 32;
#[cfg(not(target_arch = "wasm32"))]
const ASSET_BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
#[cfg(not(target_arch = "wasm32"))]
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

#[cfg(not(target_arch = "wasm32"))]
fn retry_after_delay(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    let delay = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        // Retry-After can also be an HTTP date.
        let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
        SystemTime::from(date)
            .duration_since(now)
            .unwrap_or_default()
    };
    Some(delay.min(MAX_RETRY_AFTER))
}

#[cfg(not(target_arch = "wasm32"))]
type DownloadResult = Result<Vec<u8>, AssetDownloadError>;
type DownloadJob = Box<dyn FnOnce() + Send>;

// Only queued jobs (`schedule`) use these workers; they take needed
// downloads before preloads. Blocking callers use the same download
// permits directly, including when waiting out a shared pause.
static ASSET_WORKERS: LazyLock<()> = LazyLock::new(|| {
    #[cfg(not(target_arch = "wasm32"))]
    for i in 0..MAX_ASSET_DOWNLOADS {
        let _ = std::thread::Builder::new().name(format!("asset-download-{i}")).spawn(move || loop {
            let (job, priority) = SCHEDULER.next();
            {
                let _p = crate::profiler::scope("asset_download", crate::profiler::Cat::Assets);
                job();
            }
            SCHEDULER.finished(priority);
        });
    }
});

#[cfg(not(target_arch = "wasm32"))]
static ASSET_DOWNLOADS: LazyLock<AssetDownloads> =
    LazyLock::new(|| AssetDownloads::new(ASSET_BACKOFF));

/// Separate permit pool for CDN content downloads (`tr.rbxcdn.com`) so a 429
/// backoff on `assetdelivery.roblox.com/v2/assets/batch` never pauses active
/// CDN downloads, and slow CDN bodies never starve batch URL resolution.
#[cfg(not(target_arch = "wasm32"))]
static CDN_DOWNLOADS: LazyLock<AssetDownloads> =
    LazyLock::new(|| AssetDownloads::new(ASSET_BACKOFF));

#[cfg(not(target_arch = "wasm32"))]
struct AssetDownloads {
    state: Mutex<DownloadState>,
    changed: Condvar,
    backoff: [Duration; ASSET_BACKOFF.len()],
}

#[cfg(not(target_arch = "wasm32"))]
struct DownloadState {
    active: usize,
    not_before: Instant,
}

#[cfg(not(target_arch = "wasm32"))]
struct DownloadPermit<'a> {
    downloads: &'a AssetDownloads,
    pause_until: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DownloadPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.downloads.state.lock().unwrap();
        if let Some(until) = self.pause_until {
            state.not_before = state.not_before.max(until);
        }
        state.active -= 1;
        self.downloads.changed.notify_all();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl AssetDownloads {
    fn new(backoff: [Duration; ASSET_BACKOFF.len()]) -> Self {
        Self {
            state: Mutex::new(DownloadState {
                active: 0,
                not_before: Instant::now(),
            }),
            changed: Condvar::new(),
            backoff,
        }
    }

    fn acquire(&self, ready_at: Instant) -> DownloadPermit<'_> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.active == MAX_ASSET_DOWNLOADS {
                state = self.changed.wait(state).unwrap();
                continue;
            }
            let wait = state
                .not_before
                .max(ready_at)
                .saturating_duration_since(Instant::now());
            if wait.is_zero() {
                state.active += 1;
                return DownloadPermit {
                    downloads: self,
                    pause_until: None,
                };
            }
            (state, _) = self.changed.wait_timeout(state, wait).unwrap();
        }
    }

    fn retry(&self, download: impl FnMut() -> DownloadResult) -> DownloadResult {
        self.retry_typed(download)
    }

    fn retry_typed<T>(
        &self,
        mut download: impl FnMut() -> Result<T, AssetDownloadError>,
    ) -> Result<T, AssetDownloadError> {
        let mut ready_at = Instant::now();
        for attempt in 0..=self.backoff.len() {
            let mut permit = self.acquire(ready_at);
            let result = download();
            let Err(AssetDownloadError::Transient {
                status,
                retry_after,
                ..
            }) = &result
            else {
                return result;
            };
            // Even a 429 on the last attempt pauses everyone else.
            let backoff = self.backoff[attempt.min(self.backoff.len() - 1)];
            let delay = retry_after
                .as_ref()
                .and_then(|header| header.to_str().ok())
                .and_then(|value| retry_after_delay(value, SystemTime::now()))
                .map_or(backoff, |delay| backoff.max(delay));
            ready_at = Instant::now() + delay;
            if *status == 429 {
                permit.pause_until = Some(ready_at);
            }
            if attempt == self.backoff.len() {
                return result;
            }
        }
        unreachable!()
    }

    #[cfg(test)]
    fn editor_download(
        &self,
        version: Option<u64>,
        account: Option<impl FnMut() -> DownloadResult>,
        public: impl FnMut() -> DownloadResult,
    ) -> DownloadResult {
        match account.map(|download| self.retry(download)) {
            Some(Ok(bytes)) => Ok(bytes),
            Some(Err(error @ AssetDownloadError::Transient { .. })) => Err(error),
            Some(Err(error)) if version.is_some() => Err(error),
            Some(Err(error)) => self.retry(public).map_err(|public| {
                let both = rustudio_account::Error::new(format!("{error}; {public}"));
                match public {
                    AssetDownloadError::Transient { status, retry_after, .. } => {
                        AssetDownloadError::Transient { status, retry_after, error: both }
                    }
                    AssetDownloadError::Refused(_) => AssetDownloadError::Refused(both),
                    AssetDownloadError::Other(_) => AssetDownloadError::Other(both),
                }
            }),
            None if version.is_some() => Err(AssetDownloadError::Other(rustudio_account::Error::new(
                "sign in (Account) to download asset versions",
            ))),
            None => self.retry(public),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_BATCH_RESOLVE: usize = 100;
#[cfg(not(target_arch = "wasm32"))]
const BATCH_COALESCE_WINDOW: Duration = Duration::from_millis(8);

/// How long batch resolution stays off after the batch endpoint answers 429.
/// Asset delivery's `POST /v2/assets/batch` can refuse a caller outright
/// (`x-ratelimit-limit: 0`, measured 2026-12-07 for anonymous requests, and
/// a signed-in session got only 429s for 30+ minutes): asking again every
/// few seconds only keeps every download paused, while the single-asset
/// endpoints still answer.
#[cfg(not(target_arch = "wasm32"))]
const BATCH_COOLDOWN: Duration = Duration::from_secs(600);

/// Whether batch resolution is worth trying: closed for [`BATCH_COOLDOWN`]
/// after the endpoint rate-limits, so downloads go one by one meanwhile.
#[cfg(not(target_arch = "wasm32"))]
struct BatchGate(Mutex<Option<Instant>>);

#[cfg(not(target_arch = "wasm32"))]
impl BatchGate {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn open(&self) -> bool {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.is_none_or(|until| Instant::now() >= until)
    }

    fn close(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + BATCH_COOLDOWN);
    }
}

#[cfg(not(target_arch = "wasm32"))]
static AUTH_BATCH_GATE: BatchGate = BatchGate::new();
#[cfg(not(target_arch = "wasm32"))]
static PUBLIC_BATCH_GATE: BatchGate = BatchGate::new();

/// Resolves `a` through `batcher` while `gate` is open. `Ok(Some)` is a CDN
/// location; `Ok(None)` means fall back to single-asset delivery (batching
/// rate-limited, a server error, or an unexpected answer); a refusal
/// (private, deleted, moderated) is final.
#[cfg(not(target_arch = "wasm32"))]
fn batch_location(
    gate: &BatchGate,
    batcher: &LocationBatcher,
    a: AssetRef,
    fetch_batch: impl FnMut(&[(u64, Option<u64>)]) -> Result<Vec<Result<String, AssetDownloadError>>, AssetDownloadError>,
) -> Result<Option<String>, AssetDownloadError> {
    if !gate.open() {
        return Ok(None);
    }
    match batcher.resolve(a, fetch_batch) {
        Ok(loc) => Ok(Some(loc)),
        Err(e @ AssetDownloadError::Refused(_)) => Err(e),
        Err(AssetDownloadError::Transient { status: 429, .. }) => {
            gate.close();
            Ok(None)
        }
        Err(_) => Ok(None),
    }
}
#[cfg(not(target_arch = "wasm32"))]
const LOCATION_CACHE_TTL: Duration = Duration::from_secs(300);
#[cfg(not(target_arch = "wasm32"))]
const LOCATION_CACHE_MAX: usize = 8192;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LocationKey {
    asset: AssetRef,
    authed: bool,
    place_context: u64,
}

#[cfg(not(target_arch = "wasm32"))]
struct LocationCache {
    entries: Mutex<HashMap<LocationKey, (String, Instant)>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl LocationCache {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, key: LocationKey) -> Option<String> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((url, at)) = map.get(&key) {
            if at.elapsed() < LOCATION_CACHE_TTL {
                return Some(url.clone());
            }
            map.remove(&key);
        }
        None
    }

    fn contains_fresh(&self, key: LocationKey) -> bool {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key)
            .is_some_and(|(_, at)| at.elapsed() < LOCATION_CACHE_TTL)
    }

    fn insert(&self, key: LocationKey, url: String) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= LOCATION_CACHE_MAX && !map.contains_key(&key) {
            map.retain(|_, (_, at)| at.elapsed() < LOCATION_CACHE_TTL);
            if map.len() >= LOCATION_CACHE_MAX {
                // Drop ~1/4 of entries to keep insertions O(1) amortized.
                let drop_n = LOCATION_CACHE_MAX / 4;
                let victims: Vec<LocationKey> = map.keys().take(drop_n).copied().collect();
                for v in victims {
                    map.remove(&v);
                }
            }
        }
        map.insert(key, (url, Instant::now()));
    }

    fn remove(&self, key: LocationKey) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&key);
    }
}

#[cfg(not(target_arch = "wasm32"))]
static RESOLVED_LOCATIONS: LazyLock<LocationCache> = LazyLock::new(LocationCache::new);

#[cfg(not(target_arch = "wasm32"))]
fn current_place_context() -> u64 {
    rustudio_account::session::PLACE_CONTEXT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
type BatchSlot = Arc<(Mutex<Option<Result<String, AssetDownloadError>>>, Condvar)>;

#[cfg(not(target_arch = "wasm32"))]
struct BatchItem {
    asset: AssetRef,
    done: BatchSlot,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct BatchState {
    pending: Vec<BatchItem>,
    leader_active: bool,
}

/// Leader-follower coalescer for `POST /v2/assets/batch`: concurrent workers
/// share a single HTTP batch request (up to `MAX_BATCH_RESOLVE` assets per
/// POST, ~4 ms upstream, 1 rate-limit token instead of 64) and then download
/// from Roblox's CDN in parallel.
#[cfg(not(target_arch = "wasm32"))]
struct LocationBatcher {
    state: Mutex<BatchState>,
    changed: Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
impl LocationBatcher {
    fn new() -> Self {
        Self {
            state: Mutex::new(BatchState::default()),
            changed: Condvar::new(),
        }
    }

    fn publish(slot: &BatchSlot, result: Result<String, AssetDownloadError>) {
        let (lock, cv) = &**slot;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        cv.notify_all();
    }

    fn resolve(
        &self,
        asset: AssetRef,
        mut fetch_batch: impl FnMut(&[(u64, Option<u64>)]) -> Result<Vec<Result<String, AssetDownloadError>>, AssetDownloadError>,
    ) -> Result<String, AssetDownloadError> {
        let done: BatchSlot = Arc::new((Mutex::new(None), Condvar::new()));
        let become_leader = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.pending.push(BatchItem { asset, done: done.clone() });
            if s.pending.len() >= MAX_BATCH_RESOLVE {
                self.changed.notify_one();
            }
            if !s.leader_active {
                s.leader_active = true;
                true
            } else {
                false
            }
        };

        if become_leader {
            // Drain everything queued (in chunks of MAX_BATCH_RESOLVE) before
            // relinquishing leadership so no item can ever be stranded.
            struct LeaderGuard<'a> {
                batcher: &'a LocationBatcher,
                in_flight: Vec<BatchItem>,
            }
            impl Drop for LeaderGuard<'_> {
                fn drop(&mut self) {
                    for item in self.in_flight.drain(..) {
                        LocationBatcher::publish(
                            &item.done,
                            Err(AssetDownloadError::Other(rustudio_account::Error::new(
                                "batch resolution did not finish",
                            ))),
                        );
                    }
                    let mut s = self.batcher.state.lock().unwrap_or_else(|e| e.into_inner());
                    s.leader_active = false;
                    // Publish errors to any leftover waiters only if unwinding.
                    if std::thread::panicking() {
                        for item in s.pending.drain(..) {
                            LocationBatcher::publish(
                                &item.done,
                                Err(AssetDownloadError::Other(rustudio_account::Error::new(
                                    "batch resolution panicked",
                                ))),
                            );
                        }
                    }
                }
            }

            let mut guard = LeaderGuard { batcher: self, in_flight: Vec::new() };
            loop {
                let batch = {
                    let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if s.pending.is_empty() {
                        s.leader_active = false;
                        break;
                    }
                    // When more downloads are queued on the scheduler (or other
                    // workers are piling in), wait briefly so concurrent workers
                    // coalesce into one batch POST.
                    if s.pending.len() < MAX_BATCH_RESOLVE && (s.pending.len() > 1 || SCHEDULER.has_queued()) {
                        let deadline = Instant::now() + BATCH_COALESCE_WINDOW;
                        while s.pending.len() < MAX_BATCH_RESOLVE {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            let (next, _) = self
                                .changed
                                .wait_timeout(s, rem)
                                .unwrap_or_else(|e| e.into_inner());
                            s = next;
                        }
                    }
                    let take = s.pending.len().min(MAX_BATCH_RESOLVE);
                    s.pending.drain(..take).collect::<Vec<_>>()
                };
                guard.in_flight = batch;
                let keys: Vec<(u64, Option<u64>)> =
                    guard.in_flight.iter().map(|it| (it.asset.id, it.asset.version)).collect();
                // One try: on a 429 or a server error every item falls back to
                // single-asset delivery (`batch_location`), which has its own
                // retries. Retrying here would pause every download in the
                // shared limiter for the batch endpoint's sake.
                let resolved = fetch_batch(&keys);
                let items = std::mem::take(&mut guard.in_flight);
                match resolved {
                    Ok(results) => {
                        let mut res_iter = results.into_iter();
                        for item in items {
                            let res = res_iter.next().unwrap_or_else(|| {
                                Err(AssetDownloadError::Other(rustudio_account::Error::new(
                                    "asset missing from batch response",
                                )))
                            });
                            Self::publish(&item.done, res);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        for item in items {
                            let cloned = match &err {
                                AssetDownloadError::Transient { status, retry_after, .. } => {
                                    AssetDownloadError::Transient {
                                        status: *status,
                                        retry_after: retry_after.clone(),
                                        error: rustudio_account::Error::new(msg.clone()),
                                    }
                                }
                                AssetDownloadError::Refused(_) => {
                                    AssetDownloadError::Refused(rustudio_account::Error::new(msg.clone()))
                                }
                                AssetDownloadError::Other(_) => {
                                    AssetDownloadError::Other(rustudio_account::Error::new(msg.clone()))
                                }
                            };
                            Self::publish(&item.done, Err(cloned));
                        }
                    }
                }
            }
            // Leadership already cleared cleanly in the loop exit.
            std::mem::forget(guard);
        }

        let (lock, cv) = &*done;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        while g.is_none() {
            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.take().unwrap()
    }
}

#[cfg(not(target_arch = "wasm32"))]
static AUTH_BATCHER: LazyLock<LocationBatcher> = LazyLock::new(LocationBatcher::new);
#[cfg(not(target_arch = "wasm32"))]
static PUBLIC_BATCHER: LazyLock<LocationBatcher> = LazyLock::new(LocationBatcher::new);

/// Downloads one asset using pre-resolved CDN URLs (from place DOM pre-scan)
/// or coalesced `POST /v2/assets/batch` URL resolution + parallel CDN download,
/// falling back to single-asset delivery when the batch endpoint is rate-limited
/// or answers unexpectedly.
#[cfg(not(target_arch = "wasm32"))]
fn download_with_session_batched(
    d: &rustudio_account::Session,
    a: AssetRef,
) -> DownloadResult {
    let key = LocationKey {
        asset: a,
        authed: true,
        place_context: current_place_context(),
    };
    if let Some(cached_loc) = RESOLVED_LOCATIONS.get(key) {
        match CDN_DOWNLOADS.retry(|| d.download_asset_location(a.id, &cached_loc)) {
            Ok(bytes) => return Ok(bytes),
            Err(_) => {
                // Signed CDN URL may have expired; evict and re-resolve once.
                RESOLVED_LOCATIONS.remove(key);
            }
        }
    }
    match batch_location(&AUTH_BATCH_GATE, &AUTH_BATCHER, a, |items| d.resolve_asset_batch(items))? {
        Some(loc) => {
            RESOLVED_LOCATIONS.insert(key, loc.clone());
            CDN_DOWNLOADS.retry(|| d.download_asset_location(a.id, &loc))
        }
        None => ASSET_DOWNLOADS.retry(|| d.download_asset_typed(a.id, a.version)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn download_public_batched(id: u64) -> DownloadResult {
    let a = AssetRef { id, version: None };
    let key = LocationKey {
        asset: a,
        authed: false,
        place_context: 0,
    };
    if let Some(cached_loc) = RESOLVED_LOCATIONS.get(key) {
        match CDN_DOWNLOADS.retry(|| public_download_location(id, &cached_loc)) {
            Ok(bytes) => return Ok(bytes),
            Err(_) => {
                RESOLVED_LOCATIONS.remove(key);
            }
        }
    }
    match batch_location(&PUBLIC_BATCH_GATE, &PUBLIC_BATCHER, a, public_asset_batch)? {
        Some(loc) => {
            RESOLVED_LOCATIONS.insert(key, loc.clone());
            CDN_DOWNLOADS.retry(|| public_download_location(id, &loc))
        }
        None => ASSET_DOWNLOADS.retry(|| public_asset_typed(id)),
    }
}

/// Walks `doc` in priority order (`Workspace`, `StarterGui`, `Lighting`,
/// `StarterPlayer`, `ReplicatedStorage`, `SoundService`, then remaining
/// services) and collects all unique remote `AssetRef`s referenced by content
/// properties. Pure in-memory scan (no disk or network I/O).
pub fn collect_document_asset_refs(doc: &crate::doc::Document) -> Vec<AssetRef> {
    use rbx_dom_weak::types::Variant;
    let mut seen: HashSet<AssetRef> = HashSet::new();
    let mut out: Vec<AssetRef> = Vec::new();
    let mut visited_inst: HashSet<rbx_dom_weak::types::Ref> = HashSet::new();

    let mut push_uri = |uri: &str| {
        if let Some(a) = asset_ref(uri) {
            if seen.insert(a) {
                out.push(a);
            }
        }
    };
    let mut scan_inst = |r: rbx_dom_weak::types::Ref| {
        if !visited_inst.insert(r) {
            return;
        }
        let Some(inst) = doc.dom.get_by_ref(r) else {
            return;
        };
        for (_, v) in &inst.properties {
            match v {
                Variant::ContentId(c) => push_uri(c.as_str()),
                Variant::Content(c) => {
                    if let Some(uri) = c.as_uri() {
                        push_uri(uri);
                    }
                }
                Variant::Font(f) => push_uri(&f.family),
                Variant::String(s)
                    if s.contains("rbxassetid://") || s.contains("roblox.com/asset") =>
                {
                    push_uri(s);
                }
                _ => {}
            }
        }
    };

    let root = doc.dom.root_ref();
    let priority_services = [
        "Workspace",
        "StarterGui",
        "Lighting",
        "StarterPlayer",
        "ReplicatedStorage",
        "SoundService",
    ];
    for svc_name in priority_services {
        if let Some(svc) = doc.find_child(root, svc_name) {
            for r in doc.subtree(svc) {
                scan_inst(r);
            }
        }
    }
    for inst in doc.dom.descendants() {
        scan_inst(inst.referent());
    }
    out
}

/// Pre-scans `doc` on place open and resolves all uncached remote asset IDs in
/// full 100-ID `POST /v2/assets/batch` requests on a dedicated background
/// thread, populating [`RESOLVED_LOCATIONS`] so asset download workers go
/// straight to parallel CDN fetches without trickling small batches.
#[cfg(target_arch = "wasm32")]
pub fn prescan_document_assets(_doc: &crate::doc::Document) {}

#[cfg(not(target_arch = "wasm32"))]
pub fn prescan_document_assets(doc: &crate::doc::Document) {
    if offline() || std::env::var_os("RUSTUDIO_NO_PRESCAN").is_some() {
        return;
    }
    let all = collect_document_asset_refs(doc);
    if all.is_empty() {
        return;
    }
    let authed = session_client()
        .and_then(|c| c.lock().ok().map(|g| g.is_some()))
        .unwrap_or(false);
    let place_ctx = if authed { current_place_context() } else { 0 };
    let uncached: Vec<AssetRef> = all
        .into_iter()
        .filter(|&a| {
            if refused(a.id).is_some() || local_store_path(a.id).is_some() {
                return false;
            }
            let key = LocationKey {
                asset: a,
                authed,
                place_context: place_ctx,
            };
            if RESOLVED_LOCATIONS.contains_fresh(key) {
                return false;
            }
            !cache_path(a).metadata().is_ok_and(|m| m.len() > 0)
        })
        .collect();
    if uncached.len() < 4 {
        return;
    }
    static PRESCAN_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static PRESCAN_TX: LazyLock<Mutex<Sender<(u64, Vec<AssetRef>)>>> = LazyLock::new(|| {
        let (tx, rx) = channel::<(u64, Vec<AssetRef>)>();
        let _ = std::thread::Builder::new()
            .name("asset-prescan".into())
            .spawn(move || {
                while let Ok((gen, assets)) = rx.recv() {
                    if PRESCAN_GEN.load(std::sync::atomic::Ordering::Acquire) != gen {
                        continue;
                    }
                    let downloader = session_client().and_then(|c| {
                        c.lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|cl| cl.session.downloader()))
                    });
                    let authed = downloader.is_some();
                    let gate = if authed { &AUTH_BATCH_GATE } else { &PUBLIC_BATCH_GATE };
                    let place_ctx = if authed { current_place_context() } else { 0 };
                    let mut resolved_ok = 0usize;
                    let mut batches = 0usize;
                    for chunk in assets.chunks(MAX_BATCH_RESOLVE) {
                        if PRESCAN_GEN.load(std::sync::atomic::Ordering::Acquire) != gen
                            || offline()
                            || !gate.open()
                        {
                            break;
                        }
                        let pending: Vec<AssetRef> = chunk
                            .iter()
                            .copied()
                            .filter(|&a| {
                                let key = LocationKey {
                                    asset: a,
                                    authed,
                                    place_context: place_ctx,
                                };
                                !RESOLVED_LOCATIONS.contains_fresh(key)
                                    && !cache_path(a).metadata().is_ok_and(|m| m.len() > 0)
                            })
                            .collect();
                        if pending.is_empty() {
                            continue;
                        }
                        let keys: Vec<(u64, Option<u64>)> =
                            pending.iter().map(|a| (a.id, a.version)).collect();
                        let res = match &downloader {
                            Some(d) => d.resolve_asset_batch(&keys),
                            None => public_asset_batch(&keys),
                        };
                        batches += 1;
                        match res {
                            Ok(list) => {
                                for (a, item) in pending.into_iter().zip(list.into_iter()) {
                                    if let Ok(url) = item {
                                        RESOLVED_LOCATIONS.insert(
                                            LocationKey {
                                                asset: a,
                                                authed,
                                                place_context: place_ctx,
                                            },
                                            url,
                                        );
                                        resolved_ok += 1;
                                    }
                                }
                            }
                            Err(AssetDownloadError::Transient { status: 429, .. }) => {
                                gate.close();
                                break;
                            }
                            Err(_) => {
                                // Stop pre-scanning on persistent transient error; on-demand
                                // workers will still resolve visible assets as needed.
                                break;
                            }
                        }
                    }
                    if batches > 0 {
                        log::info!(
                            "asset prescan: pre-resolved {resolved_ok}/{} uncached assets in {batches} batch(es)",
                            assets.len()
                        );
                    }
                }
            });
        Mutex::new(tx)
    });
    let gen = PRESCAN_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    if let Ok(tx) = PRESCAN_TX.lock() {
        let _ = tx.send((gen, uncached));
    }
}

/// Roblox's copy of an asset: Studio's login session, else public asset
/// delivery (waiting a little for a session check still running).
#[cfg(target_arch = "wasm32")]
fn download_asset_bytes(id: u64) -> Result<Vec<u8>, String> {
    Err(format!("asset {id}: remote Roblox asset proxy not configured yet"))
}

#[cfg(not(target_arch = "wasm32"))]
fn download_asset_bytes(id: u64) -> Result<Vec<u8>, String> {
    // Prefer Studio's login session. Its downloader preserves Roblox-Place-Id,
    // which asset delivery requires for assets private to the current place.
    let public = || download_public_batched(id);
    let result = if let Some(c) = session_client() {
        let downloader = {
            let guard = c.lock().map_err(|_| "account busy".to_string())?;
            guard.as_ref().map(|c| c.session.downloader())
        };
        match downloader {
            Some(d) => download_with_session_batched(&d, AssetRef { id, version: None }),
            None => public(),
        }
    } else {
        match public() {
            Err(error @ (AssetDownloadError::Refused(_) | AssetDownloadError::Other(_))) => {
                let session = wait_for_session(Duration::from_secs(30))
                    .then(session_client)
                    .flatten();
                let Some(c) = session else {
                    return Err(download_error(id, error));
                };
                let d = {
                    let guard = c.lock().map_err(|_| "account busy".to_string())?;
                    match guard.as_ref() {
                        Some(c) => c.session.downloader(),
                        None => return Err(download_error(id, error)),
                    }
                };
                download_with_session_batched(&d, AssetRef { id, version: None })
            }
            result => result,
        }
    };
    result.map_err(|error| download_error(id, error))
}

/// Any content id's bytes, blocking (background threads): generated
/// meshes, local files (rbxasset://, paths), else a public asset.
pub fn content_blocking(id: &str) -> Result<Arc<Vec<u8>>, String> {
    content_tracked(id, true)
}

// ------------------------------------------------- place content in Play

/// Play/Run sessions alive (each holds a [`ScriptsRunning`]).
static SCRIPTS_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held while a place's scripts run (a Play/Run session): place content then
/// loads only Roblox content, see [`place_content_ok`].
pub struct ScriptsRunning(());
impl ScriptsRunning {
    pub fn new() -> Self {
        SCRIPTS_RUNNING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ScriptsRunning(())
    }
}
impl Drop for ScriptsRunning {
    fn drop(&mut self) {
        SCRIPTS_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
pub fn scripts_running() -> bool {
    SCRIPTS_RUNNING.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// RUSTUDIO_ALLOW_LOCAL_CONTENT=1: local development, place properties may
/// name files on this computer in Play too (scripts can then read them back
/// through audio analysis or captures, so only for your own places).
pub fn local_content_opt_in() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RUSTUDIO_ALLOW_LOCAL_CONTENT").is_ok_and(|v| v == "1"))
}

/// Whether `id` names a file on this computer (`file://`, an absolute or a
/// relative path) rather than Roblox content (asset ids, `rbxasset://` in
/// the content folder, engine-generated `rbxtemp://`).
pub fn is_local_path(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty() && (id.starts_with("file://") || (!id.contains("://") && asset_ref(id).is_none()))
}

/// The marker that opts one folder's files in as place content during Play.
pub const LOCAL_CONTENT_MARKER: &str = ".rustudio-local-content";

/// Folders of opened places that carry [`LOCAL_CONTENT_MARKER`] (canonical).
fn opted_in_folders() -> &'static std::sync::Mutex<Vec<PathBuf>> {
    static DIRS: std::sync::OnceLock<std::sync::Mutex<Vec<PathBuf>>> = std::sync::OnceLock::new();
    DIRS.get_or_init(Default::default)
}

/// Called when a place file opens: if its folder holds [`LOCAL_CONTENT_MARKER`]
/// (e.g. a converted level with its meshes/ and textures/ beside it), files
/// inside that folder stay loadable while Play runs. Only that folder: a place
/// saved straight into the home folder without the marker exposes nothing.
pub fn note_opened_place(path: &Path) {
    // Canonicalise the file first: a bare "level.rbxlx" has an empty parent.
    let Some(dir) = path.canonicalize().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else { return };
    if dir.join(LOCAL_CONTENT_MARKER).is_file() {
        let mut dirs = opted_in_folders().lock().unwrap_or_else(|e| e.into_inner());
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
}

/// `id`'s file when it lies inside an opted-in place folder (relative ids
/// resolve against those folders; Play's DataModel copies have no file path).
fn opted_in_file(id: &str) -> Option<PathBuf> {
    let dirs = opted_in_folders().lock().ok()?.clone();
    if dirs.is_empty() || !is_local_path(id) {
        return None;
    }
    let direct = resolve(id, None).into_iter();
    let relative = dirs.iter().filter_map(|d| resolve(id, Some(d)));
    direct.chain(relative).filter_map(|p| p.canonicalize().ok())
        .find(|p| p.is_file() && dirs.iter().any(|d| p.starts_with(d)))
}

/// Whether place content (a property's image, mesh or sound) may load given
/// whether scripts are running. Roblox never loads local files for a place;
/// rustudio's editor does (docs/MECHANICS.md), but not while scripts run: what is
/// rendered or played can be read back (CaptureService +
/// CreateEditableImageAsync, GetWaveformAsync, AudioAnalyzer, raycasts and
/// unions against a mesh). Checked before any cache keyed by id (#16).
pub fn place_content_allowed(id: &str, running: bool) -> bool {
    !running || !is_local_path(id) || local_content_opt_in() || opted_in_file(id).is_some()
}

/// [`place_content_allowed`] for the live Play state.
pub fn place_content_ok(id: &str) -> bool {
    place_content_allowed(id, scripts_running())
}

const LOCAL_IN_PLAY: &str = "local files aren't place content while scripts run (RUSTUDIO_ALLOW_LOCAL_CONTENT=1 allows them)";

/// [`content_blocking`] for a running script that gets back what it loads
/// (EditableImage pixels, EditableMesh vertices, video frames): Roblox content
/// only. `file://` and plain paths would let a place's scripts read the
/// person's own files. One exception (rustudio only; Roblox has no local files):
/// a file inside the folder of an opened place that carries
/// [`LOCAL_CONTENT_MARKER`], named as its MeshId / TextureId would name it
/// (a path relative to that folder, or absolute inside it). The same folders
/// already load as place content in Play; nothing else on disk is reachable
/// (`..` out of the folder and symlinks pointing out are refused by the
/// canonical-prefix check in [`opted_in_file`]).
pub fn script_content_blocking(id: &str) -> Result<Arc<Vec<u8>>, String> {
    if is_local_path(id) {
        if let Some(p) = opted_in_file(id) {
            content_track(id, 1);
            let r = std::fs::read(&p).map(Arc::new).map_err(|e| format!("{}: {e}", p.display()));
            content_track(id, if r.is_ok() { 2 } else { 3 });
            return r;
        }
    }
    content_tracked(id, false)
}

fn content_tracked(id: &str, paths: bool) -> Result<Arc<Vec<u8>>, String> {
    content_track(id,1);
    let result=content_blocking_inner(id, paths);
    content_track(id,if result.is_ok(){2}else{3});
    result
}
fn content_blocking_inner(id: &str, paths: bool) -> Result<Arc<Vec<u8>>, String> {
    if paths && !place_content_ok(id) {
        return Err(format!("{id}: {LOCAL_IN_PLAY}"));
    }
    if let Some(b) = generated(id) {
        return Ok(b);
    }
    if let Some(b) = crate::studio_vfs::read_uri(id) {
        return Ok(b);
    }
    if let Some(a) = asset_ref(id) {
        return public_cached(a.id);
    }
    match resolve(id, None) {
        Some(p) if paths || id.trim().starts_with("rbxasset://") => std::fs::read(&p)
            .map(Arc::new)
            .map_err(|e| format!("{}: {e}", p.display())),
        _ => Err(format!("{id} is not a local or cloud asset id")),
    }
}

/// Non-blocking [`public_cached`]: Ready once the bytes are on disk (or in
/// the local store), Pending while a background thread downloads them.
/// Scripts use it so an asset load never stalls a frame (Roblox loads
/// animations the same way: a track's Length is 0 until its asset arrives).
pub fn public_prefetch(id: u64) -> Fetch {
    let key=format!("rbxassetid://{id}");
    content_track(&key,1);
    let result=public_prefetch_inner(id);
    // A fast worker may already have completed before Pending is returned.
    if !matches!(&result,Fetch::Pending){track_fetch(&key,&result);}
    result
}
fn public_prefetch_inner(id: u64) -> Fetch {
    if offline() {
        // No background download is scheduled; cache and local store only.
        return match fetch_cached(id, true) {
            Ok(b) => Fetch::Ready(b),
            Err(e) => Fetch::Unavailable(e),
        };
    }
    use std::sync::Mutex;
    enum PrefetchState {
        Pending,
        Ready,
        Failed {
            err: String,
            attempts: u8,
            at: crate::time::Instant,
            permanent: bool,
        },
    }
    static STATES: Mutex<Option<HashMap<u64, PrefetchState>>> = Mutex::new(None);
    #[cfg(target_arch = "wasm32")]
    if let Some(b) = crate::studio_vfs::read_rbx_asset(id) {
        return Fetch::Ready(b);
    }
    let a = AssetRef { id, version: None };
    // (a local store file isn't "on disk" here: Roblox's copy comes first)
    if cache_path(a).exists() || ledger_path(id).is_some() {
        return match public_cached(id) {
            Ok(b) => Fetch::Ready(b),
            Err(e) => Fetch::Unavailable(e),
        };
    }
    let is_permanent = |e: &str| {
        e.contains("HTTP 403")
            || e.contains("HTTP 404")
            || e.contains("HTTP 401")
            || e.contains("HTTP 400")
            || e.contains("not found")
            || e.contains("private")
    };
    let mut g = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    let mut prev_attempts: u8 = 0;
    match map.get(&id) {
        Some(PrefetchState::Failed { err, attempts, at, permanent }) => {
            if *permanent || *attempts >= 3 || at.elapsed() < std::time::Duration::from_secs(2) {
                return Fetch::Unavailable(err.clone());
            }
            prev_attempts = *attempts;
        }
        Some(PrefetchState::Ready) => {
            #[cfg(target_arch = "wasm32")]
            if let Some(b) = crate::studio_vfs::read_rbx_asset(id) {
                return Fetch::Ready(b);
            }
            return match public_cached(id) {
                Ok(b) => Fetch::Ready(b),
                Err(e) => Fetch::Unavailable(e),
            };
        }
        Some(PrefetchState::Pending) => return Fetch::Pending,
        None => {}
    }
    #[cfg(target_arch = "wasm32")]
    {
        map.insert(id, PrefetchState::Pending);
        drop(g);
        let client = session_client();
        wasm_queue_fetch(
            a,
            Priority::Needed,
            client,
            Box::new(move |r| {
                if let Ok(mut g) = STATES.lock() {
                    let st = match r {
                        Ok(()) => PrefetchState::Ready,
                        Err(e) => PrefetchState::Failed {
                            permanent: is_permanent(&e),
                            err: e,
                            attempts: prev_attempts.saturating_add(1),
                            at: crate::time::Instant::now(),
                        },
                    };
                    g.get_or_insert_with(HashMap::new).insert(id, st);
                }
            }),
        );
        return Fetch::Pending;
    }
    // --fixed-dt: fetched here and now, so a script polling for it (the
    // animation library's task.wait loop) waits the same frames every run.
    if crate::sim_clock::on() {
        drop(g);
        let r = public_cached(id);
        content_track(&format!("rbxassetid://{id}"), if r.is_ok() { 2 } else { 3 });
        if let Ok(mut g) = STATES.lock() {
            let st = match &r {
                Ok(_) => PrefetchState::Ready,
                Err(e) => PrefetchState::Failed {
                    permanent: is_permanent(e),
                    err: e.clone(),
                    attempts: prev_attempts.saturating_add(1),
                    at: crate::time::Instant::now(),
                },
            };
            g.get_or_insert_with(HashMap::new).insert(id, st);
        }
        return match r {
            Ok(b) => Fetch::Ready(b),
            Err(e) => Fetch::Unavailable(e),
        };
    }
    map.insert(id, PrefetchState::Pending);
    drop(g);
    // On the asset workers, ahead of preloads (a track was made for this
    // clip, a sound was told to play): a thread per id made a client
    // warming 1400 animations spawn 1400 threads.
    schedule(Priority::Needed, move || {
        let r = public_cached(id).map(|_| ());
        content_track(&format!("rbxassetid://{id}"), if r.is_ok() { 2 } else { 3 });
        if let Ok(mut g) = STATES.lock() {
            let st = match r {
                Ok(()) => PrefetchState::Ready,
                Err(e) => PrefetchState::Failed {
                    permanent: is_permanent(&e),
                    err: e,
                    attempts: prev_attempts.saturating_add(1),
                    at: crate::time::Instant::now(),
                },
            };
            g.get_or_insert_with(HashMap::new).insert(id, st);
        }
    });
    Fetch::Pending
}

/// Roblox's thumbnails batch endpoint: POST a JSON array of
/// `{requestId, targetId, type, size, format, isCircular}`; each answer has a
/// `state` (Completed, Pending, Blocked, Error, …) and an `imageUrl` on the
/// CDN. It takes every rbxthumb type by the same name (Asset,
/// BundleThumbnail, Look, GameThumbnail, …), not only the ones with a GET
/// endpoint of their own [verified: matches Roblox; the endpoint answered
/// BundleThumbnail, Look, Asset and AvatarHeadShot items, 2026-12].
const THUMBNAILS_BATCH_URL: &str = "https://thumbnails.roblox.com/v1/batch";

/// Web images by cache key (rbxthumb:// thumbnails, Roblox CDN URLs): the
/// bytes, an error (kept for the run), or None while a download runs.
type WebImages = HashMap<String, Option<Result<Arc<Vec<u8>>, String>>>;
static WEB_IMAGES: Mutex<Option<WebImages>> = Mutex::new(None);

/// A known web image's state; else, the copy under `disk` if there is one.
/// None: not asked for yet.
fn web_image_known(key: &str, disk: &Path) -> Option<Fetch> {
    let mut g = WEB_IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(key) {
        Some(Some(Ok(b))) => return Some(Fetch::Ready(b.clone())),
        Some(Some(Err(e))) => return Some(Fetch::Unavailable(e.clone())),
        Some(None) => return Some(Fetch::Pending),
        None => {}
    }
    let b = std::fs::read(disk).ok().filter(|b| !b.is_empty())?;
    let b = Arc::new(b);
    map.insert(key.to_string(), Some(Ok(b.clone())));
    Some(Fetch::Ready(b))
}

/// Records a web image's download as running (true) unless it already is.
fn web_image_begin(key: &str) -> bool {
    let mut g = WEB_IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    if map.contains_key(key) {
        return false;
    }
    map.insert(key.to_string(), None);
    true
}

fn web_image_done(key: String, disk: &Path, r: Result<Vec<u8>, String>) {
    if let Ok(bytes) = &r {
        if let Some(parent) = disk.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(disk, bytes);
    }
    if let Ok(mut g) = WEB_IMAGES.lock() {
        g.get_or_insert_with(HashMap::new).insert(key, Some(r.map(Arc::new)));
    }
}

/// Native: a web image from memory or disk, else downloaded by `job` on a
/// thread of its own (Pending until it ends).
#[cfg(not(target_arch = "wasm32"))]
fn web_image(key: String, disk: PathBuf, job: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static) -> Fetch {
    if let Some(known) = web_image_known(&key, &disk) {
        return known;
    }
    if web_image_begin(&key) {
        std::thread::spawn(move || {
            let r = job();
            web_image_done(key, &disk, r);
        });
    }
    Fetch::Pending
}

/// An `rbxthumb://type=…&id=…&w=…&h=…` URI as one thumbnails batch item.
#[derive(Debug, Clone, PartialEq)]
struct ThumbRequest {
    kind: String,
    id: u64,
    username: Option<String>,
    w: u32,
    h: u32,
}

/// What the batch endpoint said about one item.
#[derive(Debug, PartialEq)]
enum ThumbAnswer {
    /// The image's CDN URL (a Blocked or in-review item's is Roblox's
    /// placeholder image, shown as Roblox shows it).
    Image(String),
    /// Not rendered yet: ask again later.
    Pending,
    /// The size isn't one this type is rendered at (errorCode 3).
    InvalidSize,
    Failed(String),
}

/// Whether `uri` is a thumbnail URI (`rbxthumb://...` or a legacy
/// `https://www.roblox.com/*-thumbnail/image?...` / `Thumbs/*.ashx?...` URL
/// used by older Roblox plugins like Load Character Lite).
fn is_thumb_uri(uri: &str) -> bool {
    uri.starts_with("rbxthumb://") || parse_legacy_roblox_thumb(uri).is_some()
}

/// Parses Roblox's legacy web thumbnail URLs (e.g.
/// `https://www.roblox.com/bust-thumbnail/image?userId=24243319&width=420&height=420&format=png`)
/// into a `ThumbRequest` for `thumbnails.roblox.com/v1/batch`.
fn parse_legacy_roblox_thumb(uri: &str) -> Option<ThumbRequest> {
    let rest = uri
        .strip_prefix("https://")
        .or_else(|| uri.strip_prefix("http://"))?;
    let (authority, path_and_query) = rest.split_once('/')?;
    if authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    if host != "roblox.com" && host != "www.roblox.com" && host != "web.roblox.com" {
        return None;
    }
    let (raw_path, query) = path_and_query.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    let path = raw_path.trim_matches('/').to_ascii_lowercase();
    let kind = match path.as_str() {
        "bust-thumbnail/image" => "AvatarBust",
        "headshot-thumbnail/image" => "AvatarHeadShot",
        "avatar-thumbnail/image" | "thumbs/avatar.ashx" => "Avatar",
        "asset-thumbnail/image" | "thumbs/asset.ashx" => "Asset",
        "outfit-thumbnail/image" => "Outfit",
        _ => return None,
    };
    let mut id: u64 = 0;
    let mut username: Option<String> = None;
    let mut w: u32 = 150;
    let mut h: u32 = 150;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "userid" | "assetid" | "useroutfitid" | "id" => {
                if let Ok(parsed) = v.trim().parse::<u64>() {
                    id = parsed;
                }
            }
            "username" => {
                let u = v.trim();
                if !u.is_empty() {
                    username = Some(u.to_string());
                }
            }
            "width" | "w" | "x" => {
                if let Ok(parsed) = v.trim().parse::<u32>() {
                    w = parsed;
                }
            }
            "height" | "h" | "y" => {
                if let Ok(parsed) = v.trim().parse::<u32>() {
                    h = parsed;
                }
            }
            _ => {}
        }
    }
    if id == 0 && username.is_none() {
        return None;
    }
    Some(ThumbRequest {
        kind: kind.to_string(),
        id,
        username,
        w: w.max(1),
        h: h.max(1),
    })
}

impl ThumbRequest {
    fn parse(uri: &str) -> Result<ThumbRequest, String> {
        if let Some(req) = parse_legacy_roblox_thumb(uri) {
            return Ok(req);
        }
        let rest = uri.strip_prefix("rbxthumb://").ok_or("not an rbxthumb uri")?;
        let mut req = ThumbRequest { kind: String::new(), id: 0, username: None, w: 150, h: 150 };
        for pair in rest.split('&') {
            let Some((k, v)) = pair.split_once('=') else { continue };
            match k {
                "type" => req.kind = v.to_string(),
                "id" => req.id = v.parse().unwrap_or(0),
                "w" => req.w = v.parse().unwrap_or(150),
                "h" => req.h = v.parse().unwrap_or(150),
                _ => {}
            }
        }
        if req.id == 0 || req.kind.is_empty() {
            return Err(format!("invalid rbxthumb id ({}:{})", req.kind, req.id));
        }
        Ok(req)
    }

    /// The size asked for first: the URI's own.
    fn size(&self) -> String {
        format!("{}x{}", self.w, self.h)
    }

    /// The square size asked for when the URI's isn't one the type renders:
    /// the smallest standard square at least as large.
    fn fallback_size(&self) -> String {
        let valid: &[u32] = match self.kind.as_str() {
            "AvatarHeadShot" | "AvatarBust" => &[48, 60, 75, 100, 110, 150, 180, 352, 420, 720],
            "Avatar" | "Outfit" => &[30, 48, 60, 75, 100, 110, 140, 150, 180, 250, 352, 420, 720],
            _ => &[50, 150, 256, 420, 512],
        };
        let want = self.w.max(self.h);
        let sz = valid.iter().copied().find(|&v| v >= want).unwrap_or(valid[valid.len() - 1]);
        format!("{sz}x{sz}")
    }

    fn key(&self) -> String {
        if self.id == 0 {
            if let Some(u) = &self.username {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                u.to_ascii_lowercase().hash(&mut h);
                return format!("{}_u{:016x}_{}", self.kind, h.finish(), self.size());
            }
        }
        format!("{}_{}_{}", self.kind, self.id, self.size())
    }

    fn body(&self, size: &str) -> String {
        serde_json::json!([{
            "requestId": "0",
            "targetId": self.id,
            "type": self.kind,
            "size": size,
            "format": "Png",
            "isCircular": false,
        }])
        .to_string()
    }
}

fn thumb_answer(body: &str) -> ThumbAnswer {
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return ThumbAnswer::Failed(e.to_string()),
    };
    let Some(item) = v.pointer("/data/0") else {
        return ThumbAnswer::Failed("no thumbnail in the answer".into());
    };
    let state = item.get("state").and_then(|s| s.as_str()).unwrap_or("");
    if state == "Pending" {
        return ThumbAnswer::Pending;
    }
    if let Some(url) = item.get("imageUrl").and_then(|u| u.as_str()).filter(|u| !u.is_empty()) {
        return ThumbAnswer::Image(url.to_string());
    }
    if item.get("errorCode").and_then(|c| c.as_u64()) == Some(3) {
        return ThumbAnswer::InvalidSize;
    }
    let why = item.get("errorMessage").and_then(|m| m.as_str()).unwrap_or("");
    ThumbAnswer::Failed(format!("thumbnail {state}: {why}"))
}

/// Whether `uri` is an http(s) URL on Roblox's CDN (`rbxcdn.com` or a
/// subdomain: the `tr.rbxcdn.com` image URLs the thumbnails API hands the
/// app, which sets them on ImageLabels as they are). The player loads
/// those; other web URLs aren't content [verified: matches Roblox].
fn rbx_cdn_url(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://")) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    host == "rbxcdn.com" || host.ends_with(".rbxcdn.com")
}

/// An image's bytes from a CDN URL (anonymous, up to 8 MiB).
#[cfg(not(target_arch = "wasm32"))]
fn download_web_image(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let mut r = agent.get(url).call().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("image HTTP {}", r.status().as_u16()));
    }
    r.body_mut().with_config().limit(8 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())
}

/// Fetches a Roblox CDN image URL, cached in memory and under
/// `cache_dir()/thumbs/`.
fn fetch_cdn_image(uri: &str) -> Fetch {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut h);
    let key = format!("cdn_{:016x}", h.finish());
    let disk = cache_dir().join("thumbs").join(format!("{key}.img"));
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(known) = web_image_known(&key, &disk) {
            return known;
        }
        if web_image_begin(&key) {
            let url = uri.to_string();
            wasm_bindgen_futures::spawn_local(async move {
                let r = async {
                    use rustudio_account::web::web_http::rbx_fetch;
                    let resp = rbx_fetch("GET", &url, None, None, None, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    if !(200..300).contains(&resp.status) {
                        return Err(format!("image HTTP {}", resp.status));
                    }
                    Ok(resp.bytes)
                }
                .await;
                web_image_done(key, &disk, r);
            });
        }
        Fetch::Pending
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let url = uri.to_string();
        web_image(key, disk, move || download_web_image(&rustudio_account::api::agent(), &url))
    }
}

/// Fetches a `rbxthumb://type=...&id=...&w=...&h=...` image through Roblox's
/// thumbnails batch API, cached in memory and under `cache_dir()/thumbs/`.
/// A Pending thumbnail is asked for again (`THUMB_PENDING_RETRIES` times,
/// waits doubling from `THUMB_PENDING_WAIT_S`), as Roblox retries
/// [verified: matches Roblox; the counts are estimates].
#[cfg(target_arch = "wasm32")]
async fn resolve_rbxthumb_batched(kind: &str, id: u64, size: &str) -> Result<ThumbAnswer, String> {
    use std::cell::RefCell;
    use std::rc::Rc;

    const MAX_BATCH: usize = 100;
    type Slot = Rc<RefCell<Option<Result<ThumbAnswer, String>>>>;
    struct Pending {
        kind: String,
        id: u64,
        size: String,
        slot: Slot,
    }

    thread_local! {
        static QUEUE: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
        static SCHEDULED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    let slot: Slot = Rc::new(RefCell::new(None));
    let is_leader = QUEUE.with(|q| {
        q.borrow_mut().push(Pending {
            kind: kind.to_string(),
            id,
            size: size.to_string(),
            slot: slot.clone(),
        });
        SCHEDULED.with(|s| {
            if s.get() {
                false
            } else {
                s.set(true);
                true
            }
        })
    });

    if is_leader {
        crate::studio_vfs::sleep_ms(25).await;
        loop {
            let batch: Vec<Pending> = QUEUE.with(|q| {
                let mut list = q.borrow_mut();
                if list.is_empty() {
                    return Vec::new();
                }
                let take = list.len().min(MAX_BATCH);
                list.drain(..take).collect()
            });
            if batch.is_empty() {
                SCHEDULED.with(|s| s.set(false));
                break;
            }

            let payload: Vec<serde_json::Value> = batch
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    serde_json::json!({
                        "requestId": i.to_string(),
                        "targetId": p.id,
                        "type": p.kind,
                        "size": p.size,
                        "format": "Png",
                        "isCircular": false,
                    })
                })
                .collect();
            let body = serde_json::Value::Array(payload).to_string();
            let resp = rustudio_account::web::web_http::rbx_fetch(
                "POST",
                THUMBNAILS_BATCH_URL,
                None,
                None,
                Some("application/json"),
                Some(body.as_bytes()),
            )
            .await
            .map_err(|e| e.to_string());

            let mut answers: Vec<Result<ThumbAnswer, String>> = match resp {
                Ok(r) if (200..300).contains(&r.status) => {
                    let parsed: Result<serde_json::Value, _> = serde_json::from_slice(&r.bytes);
                    match parsed {
                        Ok(v) => {
                            let mut out: Vec<Result<ThumbAnswer, String>> = (0..batch.len())
                                .map(|_| Ok(ThumbAnswer::Failed("no thumbnail in the answer".into())))
                                .collect();
                            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                                for (pos, item) in arr.iter().enumerate() {
                                    let idx = item
                                        .get("requestId")
                                        .and_then(|r| r.as_str())
                                        .and_then(|s| s.parse::<usize>().ok())
                                        .filter(|&i| i < batch.len())
                                        .unwrap_or(pos);
                                    if idx >= batch.len() {
                                        continue;
                                    }
                                    let state = item.get("state").and_then(|s| s.as_str()).unwrap_or("");
                                    let ans = if state == "Pending" {
                                        ThumbAnswer::Pending
                                    } else if let Some(url) = item
                                        .get("imageUrl")
                                        .and_then(|u| u.as_str())
                                        .filter(|u| !u.is_empty())
                                    {
                                        ThumbAnswer::Image(url.to_string())
                                    } else if item.get("errorCode").and_then(|c| c.as_u64()) == Some(3) {
                                        ThumbAnswer::InvalidSize
                                    } else {
                                        let why = item.get("errorMessage").and_then(|m| m.as_str()).unwrap_or("");
                                        ThumbAnswer::Failed(format!("thumbnail {state}: {why}"))
                                    };
                                    out[idx] = Ok(ans);
                                }
                            }
                            out
                        }
                        Err(e) => (0..batch.len()).map(|_| Err(e.to_string())).collect(),
                    }
                }
                Ok(r) => (0..batch.len()).map(|_| Err(format!("HTTP {}", r.status))).collect(),
                Err(e) => (0..batch.len()).map(|_| Err(e.clone())).collect(),
            };

            for (item, ans) in batch.into_iter().zip(answers.drain(..)) {
                *item.slot.borrow_mut() = Some(ans);
            }
        }
    } else {
        for _ in 0..2000 {
            if let Some(res) = slot.borrow_mut().take() {
                return res;
            }
            crate::studio_vfs::sleep_ms(5).await;
        }
        return Err("thumbnail batch timed out".into());
    }

    let out = slot
        .borrow_mut()
        .take()
        .unwrap_or_else(|| Err("thumbnail batch missing result".into()));
    out
}

fn fetch_rbxthumb(uri: &str) -> Fetch {
    let req = match ThumbRequest::parse(uri) {
        Ok(r) => r,
        Err(e) => return Fetch::Unavailable(e),
    };
    let key = req.key();
    let disk = cache_dir().join("thumbs").join(format!("{key}.png"));
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(known) = web_image_known(&key, &disk) {
            return known;
        }
        if web_image_begin(&key) {
            let cache_key = format!("thumb/{key}");
            wasm_bindgen_futures::spawn_local(async move {
                let r = async {
                    use rustudio_account::web::web_http::{asset_cache_get, asset_cache_put, rbx_fetch};
                    if let Some(hit) = asset_cache_get(&cache_key).await {
                        return Ok(hit);
                    }
                    let mut size = req.size();
                    let mut wait = crate::mech::THUMB_PENDING_WAIT_S;
                    let mut tries = 0;
                    loop {
                        match resolve_rbxthumb_batched(&req.kind, req.id, &size).await? {
                            ThumbAnswer::Image(url) => {
                                let img = rbx_fetch("GET", &url, None, None, None, None).await.map_err(|e| e.to_string())?;
                                if !(200..300).contains(&img.status) {
                                    return Err(format!("image HTTP {}", img.status));
                                }
                                let put_key = cache_key.clone();
                                let put_bytes = img.bytes.clone();
                                wasm_bindgen_futures::spawn_local(async move {
                                    asset_cache_put(&put_key, &put_bytes).await;
                                });
                                return Ok(img.bytes);
                            }
                            ThumbAnswer::InvalidSize if size != req.fallback_size() => size = req.fallback_size(),
                            ThumbAnswer::Pending if tries < crate::mech::THUMB_PENDING_RETRIES => {
                                tries += 1;
                                crate::studio_vfs::sleep_ms((wait * 1000.0) as u32).await;
                                wait *= 2.0;
                            }
                            ThumbAnswer::Pending => return Err("thumbnail not ready".into()),
                            ThumbAnswer::InvalidSize => return Err(format!("{size} is not a {} thumbnail size", req.kind)),
                            ThumbAnswer::Failed(e) => return Err(e),
                        }
                    }
                }
                .await;
                web_image_done(key, &disk, r);
            });
        }
        Fetch::Pending
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        web_image(key, disk, move || {
            let mut req = req;
            if req.id == 0 {
                if let Some(u) = req.username.as_deref() {
                    req.id = rustudio_account::avatar::user_id_for(u).map_err(|e| e.to_string())?;
                }
            }
            let agent = rustudio_account::api::agent();
            let mut size = req.size();
            let mut wait = crate::mech::THUMB_PENDING_WAIT_S;
            let mut tries = 0;
            loop {
                let mut resp = agent
                    .post(THUMBNAILS_BATCH_URL)
                    .header("Content-Type", "application/json")
                    .send(req.body(&size))
                    .map_err(|e| e.to_string())?;
                if !resp.status().is_success() {
                    return Err(format!("HTTP {}", resp.status().as_u16()));
                }
                let body = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
                match thumb_answer(&body) {
                    ThumbAnswer::Image(url) => return download_web_image(&agent, &url),
                    ThumbAnswer::InvalidSize if size != req.fallback_size() => size = req.fallback_size(),
                    ThumbAnswer::Pending if tries < crate::mech::THUMB_PENDING_RETRIES => {
                        tries += 1;
                        std::thread::sleep(std::time::Duration::from_secs_f32(wait));
                        wait *= 2.0;
                    }
                    ThumbAnswer::Pending => return Err("thumbnail not ready".into()),
                    ThumbAnswer::InvalidSize => return Err(format!("{size} is not a {} thumbnail size", req.kind)),
                    ThumbAnswer::Failed(e) => return Err(e),
                }
            }
        })
    }
}

/// MarketplaceService:GetProductInfo's catalog record, non-blocking like
/// [`public_prefetch`]: Ready with the JSON body, Pending while a background
/// thread asks the web, or the error Roblox raises (the HTTP status). Kind is
/// Enum.InfoType's name; only Asset and GamePass have public endpoints.
/// Roblox's reply for an asset is economy's details record, field for field
/// (Name, Creator, AssetTypeId, IsForSale, …).
pub fn product_info(id: u64, kind: &str) -> Fetch {
    type States = HashMap<(u64, String), Option<Result<Arc<Vec<u8>>, String>>>;
    static STATES: Mutex<Option<States>> = Mutex::new(None);
    let key = (id, kind.to_string());
    let mut g = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(&key) {
        Some(Some(Ok(b))) => return Fetch::Ready(b.clone()),
        Some(Some(Err(e))) => return Fetch::Unavailable(e.clone()),
        Some(None) => return Fetch::Pending,
        None => {}
    }
    let url = match kind {
        "Asset" => format!("https://economy.roblox.com/v2/assets/{id}/details"),
        "GamePass" => format!("https://apis.roblox.com/game-passes/v1/game-passes/{id}/product-info"),
        // Developer products, bundles, subscriptions: their endpoints need
        // the experience's universe; an empty record, as before round 26.
        _ => return Fetch::Ready(Arc::new(b"{}".to_vec())),
    };
    #[cfg(target_arch = "wasm32")]
    {
        map.insert(key.clone(), None);
        drop(g);
        wasm_bindgen_futures::spawn_local(async move {
            let r = (async {
                let resp = rustudio_account::web::web_http::rbx_fetch("GET", &url, None, None, None, None)
                    .await
                    .map_err(|e| e.to_string())?;
                if !(200..300).contains(&resp.status) {
                    return Err(format!("HTTP {}", resp.status));
                }
                Ok(Arc::new(resp.bytes))
            })
            .await;
            if let Ok(mut g) = STATES.lock() {
                g.get_or_insert_with(HashMap::new).insert(key, Some(r));
            }
        });
        Fetch::Pending
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        map.insert(key.clone(), None);
        std::thread::spawn(move || {
            let r = (|| {
                let mut r = rustudio_account::api::agent()
                    .get(&url)
                    .call()
                    .map_err(|e| e.to_string())?;
                let status = r.status();
                if !status.is_success() {
                    return Err(format!(
                        "HTTP {} ({})",
                        status.as_u16(),
                        status.canonical_reason().unwrap_or("Error")
                    ));
                }
                let body = r.body_mut().read_to_string().map_err(|e| e.to_string())?;
                Ok(Arc::new(body.into_bytes()))
            })();
            if let Ok(mut g) = STATES.lock() {
                g.get_or_insert_with(HashMap::new).insert(key, Some(r));
            }
        });
        Fetch::Pending
    }
}

pub fn cache_path(a: AssetRef) -> PathBuf {
    let v = a
        .version
        .map(|v| v.to_string())
        .unwrap_or_else(|| "latest".into());
    cache_dir()
        .join("assets")
        .join(format!("{}_v{v}.bin", a.id))
}

impl AssetStore {
    /// Gives the store the account's client (None when signed out).
    pub fn set_client(&mut self, client: Option<SharedClient>) {
        let had = self.client.is_some();
        if had != client.is_some() {
            if let Ok(mut g) = SESSION.lock() {
                *g = client.clone();
            }
        }
        self.client = client;
        if !had && self.client.is_some() {
            // Retry what failed only because nobody was signed in.
            forget_refusals();
            self.deferred.extend(self.failed.drain().map(|(a, _)| a));
            self.auth_told = false;
            self.retry_epoch = self.retry_epoch.wrapping_add(1);
        }
    }

    /// Monotonic counter bumped whenever previously failed assets may now succeed.
    pub fn retry_epoch(&self) -> u64 {
        self.retry_epoch
    }

    /// The bytes of a cloud asset: from memory, the disk cache, or a
    /// background download.
    pub fn fetch(&mut self, a: AssetRef) -> Fetch {
        let key=format!("rbxassetid://{}{}",a.id,a.version.map(|v|format!("?version={v}")).unwrap_or_default());
        content_track(&key,1);
        let result=self.fetch_inner(a);
        if !matches!(&result,Fetch::Pending){track_fetch(&key,&result);}
        result
    }
    /// Clears cached download failures and process-wide refusals for specific
    /// asset IDs (and any Decal alias targets they point to) so re-inserting a
    /// freshly uploaded asset after moderation finishes retries immediately.
    pub fn retry_ids(&mut self, ids: &[u64]) -> bool {
        if ids.is_empty() {
            return false;
        }
        let mut all: HashSet<u64> = ids.iter().copied().collect();
        for (&src, &dst) in &self.texture_resolver.aliases {
            if all.contains(&src.id) {
                all.insert(dst.id);
            }
        }
        let all_vec: Vec<u64> = all.iter().copied().collect();
        let forgot_refusal = forget_refusal_ids(&all_vec);
        let before = self.failed.len();
        self.failed.retain(|a, _| !all.contains(&a.id));
        self.texture_resolver
            .aliases
            .retain(|src, dst| !all.contains(&src.id) && !all.contains(&dst.id));
        let changed = self.failed.len() != before || forgot_refusal;
        if changed {
            self.retry_epoch = self.retry_epoch.wrapping_add(1);
        }
        changed
    }

    /// True if `id` (or its resolved Decal target) is currently cached as failed or refused.
    pub fn is_failed_id(&self, id: u64) -> bool {
        if self.failed.keys().any(|a| a.id == id) || refused(id).is_some() {
            return true;
        }
        self.texture_resolver.aliases.iter().any(|(src, dst)| {
            src.id == id && (self.failed.keys().any(|a| a.id == dst.id) || refused(dst.id).is_some())
        })
    }

    /// True if `id` (or its resolved Decal target) currently has an in-flight download.
    pub fn is_pending_id(&self, id: u64) -> bool {
        if self.pending.iter().any(|a| a.id == id) || self.deferred.iter().any(|a| a.id == id) {
            return true;
        }
        self.texture_resolver.aliases.iter().any(|(src, dst)| {
            src.id == id
                && (self.pending.iter().any(|a| a.id == dst.id)
                    || self.deferred.iter().any(|a| a.id == dst.id))
        })
    }

    /// Drops in-memory raw asset bytes so caches can be trimmed under mobile
    /// memory pressure (re-fetched or read from `studio_vfs` on demand).
    pub fn trim_memory(&mut self) {
        self.memory.clear();
        self.memory_bytes = 0;
    }

    /// Bytes currently retained in `AssetStore::memory`.
    pub fn memory_bytes(&self) -> usize {
        self.memory_bytes
    }

    fn insert_memory(&mut self, a: AssetRef, b: Arc<Vec<u8>>) {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            const IOS_ASSET_MEMORY_CAP: usize = 32 << 20;
            const IOS_ASSET_ENTRY_CAP: usize = 2 << 20;
            if b.len() > IOS_ASSET_ENTRY_CAP {
                return;
            }
            if self.memory_bytes.saturating_add(b.len()) > IOS_ASSET_MEMORY_CAP {
                self.trim_memory();
            }
        }
        let added = b.len();
        if let Some(prev) = self.memory.insert(a, b) {
            self.memory_bytes = self.memory_bytes.saturating_sub(prev.len());
        }
        self.memory_bytes = self.memory_bytes.saturating_add(added);
    }

    fn fetch_inner(&mut self, a: AssetRef) -> Fetch {
        if let Some(b) = self.memory.get(&a) {
            return Fetch::Ready(b.clone());
        }
        if let Some(b) = crate::studio_vfs::read_rbx_asset(a.id) {
            #[cfg(target_arch = "wasm32")]
            if crate::rustudio_settings::mobile_ui() {
                return Fetch::Ready(b);
            }
            self.insert_memory(a, b.clone());
            return Fetch::Ready(b);
        }
        // Downloading: its bytes reach the disk cache only when it's done.
        // (Asked first: every part waiting on it asks again each time any
        // asset arrives, and the disk cache read and local asset lookup
        // below were ~100k instructions per ask in Place B.)
        if self.pending.contains(&a) {
            return Fetch::Pending;
        }
        if let Some(b) = read_cache_file(&cache_path(a)) {
            let b = Arc::new(b);
            self.insert_memory(a, b.clone());
            return Fetch::Ready(b);
        }
        // The person's own upload's source file; the local store only once
        // Roblox's copy failed (`poll`, `local_store_path`).
        if let Some(b) = ledger_path(a.id).and_then(|p| std::fs::read(p).ok()) {
            let b = Arc::new(b);
            self.insert_memory(a, b.clone());
            return Fetch::Ready(b);
        }
        if let Some(why) = self.failed.get(&a) {
            return Fetch::Unavailable(why.clone());
        }
        if offline() {
            // F2: the local store is the only source besides the cache; no
            // download is scheduled and no session is waited for.
            if a.version.is_none() {
                if let Some(bytes) = local_store_path(a.id).and_then(|p| std::fs::read(p).ok()) {
                    let b = Arc::new(bytes);
                    self.insert_memory(a, b.clone());
                    return Fetch::Ready(b);
                }
            }
            let why = offline_unavailable(a.id);
            self.failed.insert(a, why.clone());
            return Fetch::Unavailable(why);
        }
        if a.version.is_none() {
            if let Some(why) = refused(a.id) {
                self.failed.insert(a, why.clone());
                return Fetch::Unavailable(why);
            }
        }
        // The session check is still running: wait for it rather than
        // fail anonymously (most assets need the session).
        if self.client.is_none() && CHECKING.load(std::sync::atomic::Ordering::SeqCst) {
            if !self.deferred.contains(&a) {
                self.deferred.push(a);
            }
            return Fetch::Pending;
        }
        // Try the account first when signed in. Unversioned assets can
        // also use anonymous delivery after a non-transient refusal.
        // The check's worker sets SESSION a frame before `set_client` runs.
        #[cfg(target_arch = "wasm32")]
        {
            let client = self.client.clone().or_else(session_client);
            self.pending.insert(a);
            let tx = self.tx.clone();
            wasm_queue_fetch(
                a,
                Priority::Needed,
                client,
                Box::new(move |result| {
                    let _ = tx.send((a, result));
                }),
            );
            return Fetch::Pending;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let client = self.client.clone().or_else(session_client);
            self.pending.insert(a);
            let tx = self.tx.clone();
            schedule(Priority::Needed, move || {
                let result = download_shared(a, || {
                    // (a preload may have cached it while this job queued)
                    if let Some(bytes) = read_cache_file(&cache_path(a)) {
                        return Ok(bytes);
                    }
                    // Copy the session out so downloads run side by side.
                    let downloader =
                        client.and_then(|client| Some(client.lock().ok()?.as_ref()?.session.downloader()));
                    let res = match downloader {
                        Some(d) => match download_with_session_batched(&d, a) {
                            Ok(bytes) => Ok(bytes),
                            Err(error @ AssetDownloadError::Transient { .. }) => Err(error),
                            Err(error) if a.version.is_some() => Err(error),
                            Err(error) => download_public_batched(a.id).map_err(|public| {
                                let both = rustudio_account::Error::new(format!("{error}; {public}"));
                                match public {
                                    AssetDownloadError::Transient { status, retry_after, .. } => {
                                        AssetDownloadError::Transient { status, retry_after, error: both }
                                    }
                                    AssetDownloadError::Refused(_) => AssetDownloadError::Refused(both),
                                    AssetDownloadError::Other(_) => AssetDownloadError::Other(both),
                                }
                            }),
                        },
                        None if a.version.is_some() => Err(AssetDownloadError::Other(
                            rustudio_account::Error::new("sign in (Account) to download asset versions"),
                        )),
                        None => download_public_batched(a.id),
                    };
                    let bytes = res.map_err(|error| download_error(a.id, error))?;
                    write_cache_file(&cache_path(a), &bytes).map_err(|e| e.to_string())?;
                    Ok(bytes)
                })
                .map(|_| ());
                content_track(
                    &format!(
                        "rbxassetid://{}{}",
                        a.id,
                        a.version.map(|v| format!("?version={v}")).unwrap_or_default()
                    ),
                    if result.is_ok() { 2 } else { 3 },
                );
                let _ = tx.send((a, result));
            });
            Fetch::Pending
        }
    }

    /// Finished downloads since last call (callers retry those ids).
    pub fn poll(&mut self) -> Vec<AssetRef> {
        let mut done = Vec::new();
        if !self.deferred.is_empty() && !CHECKING.load(std::sync::atomic::Ordering::SeqCst) {
            done.append(&mut self.deferred);
        }
        let mut got = std::mem::take(&mut self.early);
        got.extend(self.rx.try_iter());
        let mut changed: HashSet<AssetRef> = done.iter().copied().collect();
        changed.extend(got.iter().map(|(a, _)| *a));
        for (a, r) in got {
            self.pending.retain(|p| *p != a);
            match r {
                Ok(()) => {
                    self.messages.push(format!("Downloaded asset {}", a.id));
                    done.push(a);
                }
                Err(e) => {
                    if let Some(b) = a
                        .version
                        .is_none()
                        .then(|| local_store_path(a.id).and_then(|p| std::fs::read(p).ok()))
                        .flatten()
                    {
                        self.insert_memory(a, Arc::new(b));
                        done.push(a);
                        continue;
                    }
                    if !self.auth_told && self.client.is_none() && (e.contains("Authentication required") || e.contains("not authorized")) {
                        self.auth_told = true;
                        self.messages.push(
                            "Roblox only gives most assets to a signed-in session: sign in (Account) \
                             to see this place's meshes and textures. Until then they're left out, \
                             as Studio shows assets it can't load."
                                .to_string(),
                        );
                    }
                    self.messages
                        .push(format!("Asset {} could not be downloaded: {e}", a.id));
                    self.failed.insert(a, e);
                }
            }
        }
        // The scene waits on the URI in the material, not the target Image id.
        if !changed.is_empty() {
            for (&source, target) in &self.texture_resolver.aliases {
                if changed.contains(target) && !done.contains(&source) {
                    done.push(source);
                }
            }
        }
        done
    }

    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Downloads asked for and not finished.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// --fixed-dt (crates/rustudio-core/src/sim_clock.rs): waits until every download in flight
    /// has finished (at most `max`), so an asset asked for in one frame is
    /// handed out by the next `poll`, however slow the network or machine.
    pub fn wait_pending(&mut self, max: std::time::Duration) {
        let until = crate::time::Instant::now() + max;
        let mut left: HashSet<AssetRef> = self.pending.clone();
        for (a, _) in &self.early {
            left.remove(a);
        }
        while !left.is_empty() {
            let now = crate::time::Instant::now();
            if now >= until {
                break;
            }
            match self.rx.recv_timeout(until - now) {
                Ok(r) => {
                    left.remove(&r.0);
                    self.early.push(r);
                }
                Err(_) => break,
            }
        }
    }

    /// Why a cloud asset isn't here (round 23's asset report): the
    /// download error, "downloading", or None when it is (or wasn't asked).
    pub fn why_not(&self, id: &str) -> Option<String> {
        let a = asset_ref(id)?;
        if let Some(e) = self.failed.get(&a) {
            return Some(e.clone());
        }
        self.pending.contains(&a).then(|| "still downloading".to_string())
    }

    /// Whether place content `id` may load now ([`place_content_allowed`]):
    /// callers with a cache keyed by id ask before looking in it.
    pub fn allows(&self, id: &str) -> bool {
        place_content_allowed(id, self.scripts_running || scripts_running())
    }

    /// Bytes for any content id (cloud or local; local only while no
    /// scripts run).
    pub fn content(&mut self, id: &str, doc_dir: Option<&Path>) -> Fetch {
        if !self.allows(id) {
            return Fetch::Unavailable(format!("{id}: {LOCAL_IN_PLAY}"));
        }
        let result=self.content_inner(id,doc_dir);
        track_fetch(id,&result);
        result
    }
    /// Image bytes only. Raw content() stays suitable for models and meshes.
    pub fn texture_content(&mut self, id: &str, doc_dir: Option<&Path>) -> Fetch {
        if !self.allows(id) {
            return Fetch::Unavailable(format!("{id}: {LOCAL_IN_PLAY}"));
        }
        // Move out the alias map while the resolver calls the existing store.
        let source = asset_ref(id);
        let mut resolver = std::mem::take(&mut self.texture_resolver);
        let previous = source.and_then(|a| resolver.aliases.get(&a).copied());
        let resolved = resolver.resolve(id, |uri| self.content(uri, doc_dir));
        if let Some(target) = source.and_then(|a| resolver.aliases.get(&a).copied()) {
            if previous != Some(target) {
                self.messages.push(format!("Texture {id}: resolving Decal to {}", texture_asset_uri(target)));
            }
        }
        self.texture_resolver = resolver;
        let result = match resolved {
            Ok(Some(bytes)) => Fetch::Ready(bytes),
            Ok(None) => Fetch::Pending,
            Err(e) => Fetch::Unavailable(e.to_string()),
        };
        track_fetch(id, &result);
        result
    }

    fn content_inner(&mut self, id: &str, doc_dir: Option<&Path>) -> Fetch {
        if let Some(b) = generated(id) {
            return Fetch::Ready(b);
        }
        if let Some(b) = crate::studio_vfs::read_uri(id) {
            return Fetch::Ready(b);
        }
        if is_thumb_uri(id) {
            return fetch_rbxthumb(id);
        }
        if rbx_cdn_url(id) {
            return fetch_cdn_image(id);
        }
        if let Some(a) = asset_ref(id) {
            return self.fetch(a);
        }
        #[cfg(target_arch = "wasm32")]
        if id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://") {
            if crate::studio_vfs::is_bg_loading() || !crate::studio_vfs::is_loaded() {
                return Fetch::Pending;
            }
            if id.starts_with("rbxasset://sounds/") && crate::studio_vfs::ensure_sounds_loading() {
                return Fetch::Pending;
            }
            if (id.starts_with("rbxlocaltheme://")
                || id.to_ascii_lowercase().starts_with("rbxasset://studio_svg_textures/"))
                && crate::studio_vfs::ensure_svg_textures_loading()
            {
                return Fetch::Pending;
            }
            return Fetch::Unavailable(format!("{id}: not in loaded web Studio bundle"));
        }
        match resolve(id, doc_dir) {
            Some(p) => match std::fs::read(&p) {
                Ok(b) => Fetch::Ready(Arc::new(b)),
                Err(e) => Fetch::Unavailable(format!("{}: {e}", p.display())),
            },
            None => Fetch::Unavailable(format!("{id} is not a local or cloud asset id")),
        }
    }
}

/// A mesh normalised to the unit box (-0.5..0.5) so it can be stretched to
/// any size, plus its original extent.
#[derive(Debug, Clone, Copy)]
pub struct LoadedMesh {
    pub index: u32,
    pub extent: Vec3,
    /// The centre of the mesh's own bounds (what the unit box was centred on).
    pub center: Vec3,
}

/// Parses mesh bytes and normalises them into the unit box.
pub fn load_mesh(bytes: &[u8]) -> Result<(Vec<Vec3>, Vec<Vec3>, Vec<Vec2>, Vec3, Vec<glam::Vec4>), String> {
    let (p,n,u,e,c,_,_) = load_mesh_projected(bytes)?;
    Ok((p,n,u,e,c))
}

/// `load_mesh` plus each corner's projection plane and the centre of the
/// mesh's own bounds (what the unit box is centred on).
fn load_mesh_projected(bytes: &[u8]) -> Result<(Vec<Vec3>, Vec<Vec3>, Vec<Vec2>, Vec3, Vec<glam::Vec4>, Vec<glam::Vec4>, Vec3), String> {
    normalize_mesh(mesh::parse(bytes)?)
}

fn normalize_mesh(m: mesh::MeshData) -> Result<(Vec<Vec3>, Vec<Vec3>, Vec<Vec2>, Vec3, Vec<glam::Vec4>, Vec<glam::Vec4>, Vec3), String> {
    if m.positions.is_empty() {
        return Err("the mesh has no triangles".into());
    }
    let extent = (m.max - m.min).max(Vec3::splat(1e-4));
    let center = (m.max + m.min) * 0.5;
    if std::env::var_os("RUSTUDIO_MESH_DENSITY_TRACE").is_some() {
        eprintln!("MESH_BOUNDS {:?}..{:?} extent={:?} authored_uvs={} projection_tags={}", m.min, m.max, extent, m.uvs.len(), m.projection_tags.len());
    }
    let positions = m.positions.iter().map(|p| (*p - center) / extent).collect();
    // Normals are pre-scaled by the extent; the shader divides by the drawn size.
    let normals = m.normals.iter().map(|n| *n * extent).collect();
    let planes = (0..m.positions.len()).map(|i| extent.extend(m.projection_tags.get(i).copied().unwrap_or(0) as f32)).collect();
    let colors = m.gpu_colors();
    Ok((positions, normals, m.uvs, extent, colors, planes, center))
}

/// Uploads a mesh made ready on the asset workers (vertex::Prepared).
pub type MeshUpload<'a> = dyn FnMut(&crate::vertex::Prepared) -> u32 + 'a;
/// Uploads an image; the second argument is the texture slot it replaces
/// (`None`: a new one), so the slot itself stays with the renderer.
pub type TextureUpload<'a> = dyn FnMut(&Rgba, Option<u32>) -> u32 + 'a;

/// A mesh parsed, normalised and laid out for its upload on the asset
/// workers, waiting for the upload.
struct ParsedMesh {
    prepared: crate::vertex::Prepared,
    extent: Vec3,
    center: Vec3,
    /// Every corner's UV is (0, 0).
    uvless: bool,
    /// The mesh file carries skinning data.
    skinned: bool,
}
type Parsed = Result<ParsedMesh, String>;

fn smooth_angle_from_id(id: &str) -> f32 {
    let Some(pos) = id.find("#smooth=") else {
        return 0.0;
    };
    let rest = &id[pos + "#smooth=".len()..];
    let digits = rest.split('#').next().unwrap_or("");
    digits.parse::<u32>().map(|t| (t as f32 * 0.1).clamp(0.0, 180.0)).unwrap_or(0.0)
}

/// Parses `bytes` for upload; `colors` false drops the per-corner colours.
/// The corners are laid out (and shared through an index) here, on the
/// asset workers: done at upload, a large mesh's hashing held the render
/// thread for tens of ms.
fn parse_for_upload(bytes: &[u8], smooth_deg: f32, colors: bool) -> Parsed {
    let (mut mesh, lods) = mesh::parse_with_lods(bytes)
        .or_else(|_| mesh::parse(bytes).map(|mesh| (mesh, mesh::MeshLods::default())))?;
    if smooth_deg > 0.0 {
        mesh::apply_smoothing_angle(&mut mesh, smooth_deg);
    }
    let skinned = mesh.skin.is_some();
    let (pos, nrm, uv, extent, mut corner_colors, planes, center) = normalize_mesh(mesh)?;
    if !colors {
        corner_colors.clear();
    }
    let uvless = uv.iter().all(|t| *t == Vec2::ZERO);
    let corners = crate::vertex::corners(&pos, &nrm, &uv, &corner_colors, &planes);
    drop((pos, nrm, uv, corner_colors, planes));
    Ok(ParsedMesh { prepared: crate::vertex::Prepared::new(corners, lods), extent, center, uvless, skinned })
}

/// Positions, normals and UVs of a mesh made from another's bytes
/// (`MeshCache::derived`).
pub type DerivedMesh = (Vec<Vec3>, Vec<Vec3>, Vec<Vec2>);

/// Loaded meshes by content id (None = failed for good). Meshes are parsed
/// on the asset workers (asset_work.rs) and uploaded under a per-frame
/// budget; until then a part's mesh is pending.
#[derive(Default)]
pub struct MeshCache {
    entries: HashMap<String, Option<LoadedMesh>>,
    /// Per id: its bytes are in a Roblox mesh format (mesh::studio_format).
    roblox_format: HashMap<String, bool>,
    /// Why an entry is None (fetch or parse error).
    reasons: HashMap<String, String>,
    /// Loaded ids whose mesh carries no UVs (every corner at 0,0): a
    /// SolidMesh union stores none (its UV array is empty in all 5658 of
    /// a game's solid mesh holders), so there are none to keep.
    uvless: std::collections::HashSet<String>,
    /// Loaded ids whose mesh file contains skinning data (bones & weights).
    skinned: std::collections::HashSet<String>,
    /// Messages for the Output panel (one per new failure).
    pub messages: Vec<String>,
    /// Parses running on the asset workers and finished ones not uploaded
    /// yet, keyed like `entries`.
    parses: crate::asset_work::Jobs<Parsed>,
    /// Meshes made from another mesh's bytes (`derived`): key → index
    /// (None: nothing to make), and their jobs.
    derived: HashMap<String, Option<u32>>,
    deriving: crate::asset_work::Jobs<Option<DerivedMesh>>,
    /// This frame's upload time and bytes, and whether one waits for the next.
    upload_ms: f32,
    upload_bytes: usize,
    deferred: bool,
}

impl MeshCache {
    /// (parsing or waiting to upload, asked for so far).
    pub fn counts(&self) -> (usize, usize) {
        (self.parses.len() + self.deriving.len(), self.entries.len())
    }

    /// `id`'s mesh; `colors` false: without its vertex colours when the
    /// mesh is in a Roblox format (a SpecialMesh's, scene.rs
    /// MeshAsset::vertex_colors: Studio drops them), cached apart. Decided
    /// by the bytes, once per id: a local file only rustudio can read (OBJ)
    /// keeps its colours (the exception noted at MeshAsset::vertex_colors).
    pub fn get_colored(
        &mut self,
        id: &str,
        colors: bool,
        doc_dir: Option<&Path>,
        store: &mut AssetStore,
        upload: &mut MeshUpload,
    ) -> Option<LoadedMesh> {
        if colors {
            return self.get(id, doc_dir, store, upload);
        }
        let roblox = match self.roblox_format.get(id) {
            Some(r) => *r,
            None => match store.content(id, doc_dir) {
                Fetch::Ready(bytes) => {
                    let r = crate::mesh::studio_format(&bytes);
                    self.roblox_format.insert(id.to_string(), r);
                    r
                }
                Fetch::Pending => return None,
                // (`get` records the failure)
                Fetch::Unavailable(_) => true,
            },
        };
        if !roblox {
            return self.get(id, doc_dir, store, upload);
        }
        // (loaded apart from a MeshPart's coloured copy of the same mesh)
        self.load(&format!("{id}#novc"), id, false, doc_dir, store, upload)
    }

    pub fn get(
        &mut self,
        id: &str,
        doc_dir: Option<&Path>,
        store: &mut AssetStore,
        upload: &mut MeshUpload,
    ) -> Option<LoadedMesh> {
        if let Some(spec) = id.strip_prefix("rustudio-truss:") {
            if let Some(cached) = self.entries.get(id) { return *cached; }
            let fields: Vec<_> = spec.split(':').collect();
            if fields.len() != 4 { return None; }
            let size = Vec3::new(
                f32::from_bits(u32::from_str_radix(fields[0], 16).ok()?),
                f32::from_bits(u32::from_str_radix(fields[1], 16).ok()?),
                f32::from_bits(u32::from_str_radix(fields[2], 16).ok()?),
            );
            let (p, n, uv) = crate::truss::generate(size, fields[3].parse().ok()?);
            let prepared = crate::vertex::Prepared::new(crate::vertex::corners(&p, &n, &uv, &[], &[]), mesh::MeshLods::default());
            let mesh = LoadedMesh { index: upload(&prepared), extent: size, center: Vec3::ZERO };
            self.entries.insert(id.to_owned(), Some(mesh));
            bump_mesh_generation();
            return Some(mesh);
        }
        self.load(id, id, true, doc_dir, store, upload)
    }

    /// The mesh of `id` cached as `key`: loaded, parsing (None; its part is
    /// redone when `poll` sees it finish), or parsed and uploaded now when
    /// this frame's budget allows.
    fn load(
        &mut self,
        key: &str,
        id: &str,
        colors: bool,
        doc_dir: Option<&Path>,
        store: &mut AssetStore,
        upload: &mut MeshUpload,
    ) -> Option<LoadedMesh> {
        if !store.allows(id) {
            return None;
        }
        if let Some(e) = self.entries.get(key) {
            return *e;
        }
        let parsed = match self.parses.take(key) {
            Some(p) => p,
            None if self.parses.running(key) => return None,
            None => match store.content(id, doc_dir) {
                Fetch::Pending => return None,
                Fetch::Unavailable(why) => {
                    if asset_ref(id).is_none() {
                        self.messages.push(format!(
                            "Mesh {id} not loaded ({why}); showing a placeholder"
                        ));
                    }
                    self.reasons.insert(id.to_string(), format!("not fetched: {why}"));
                    self.entries.insert(key.to_string(), None);
                    bump_mesh_generation();
                    return None;
                }
                // (A union with UsePartColor: its own Color, not its children's.)
                Fetch::Ready(bytes) if sync_decode() => {
                    parse_for_upload(&bytes, smooth_angle_from_id(id), colors && !id.contains("#partcolor"))
                }
                Fetch::Ready(bytes) => {
                    let smooth = smooth_angle_from_id(id);
                    let colors = colors && !id.contains("#partcolor");
                    self.parses.start(key, move || parse_for_upload(&bytes, smooth, colors));
                    return None;
                }
            },
        };
        if self.over_budget() && !sync_decode() {
            self.parses.put_back(key.to_string(), parsed);
            self.deferred = true;
            return None;
        }
        let loaded = match parsed {
            Ok(m) => {
                if m.uvless {
                    self.uvless.insert(id.to_string());
                }
                if m.skinned {
                    self.skinned.insert(id.to_string());
                }
                let t0 = crate::time::Instant::now();
                let index = upload(&m.prepared);
                self.uploaded(t0, m.prepared.bytes());
                Some(LoadedMesh { index, extent: m.extent, center: m.center })
            }
            Err(e) => {
                self.messages
                    .push(format!("Mesh {id} not loaded: {e}; showing a placeholder"));
                self.reasons.insert(id.to_string(), format!("not decoded: {e}"));
                None
            }
        };
        self.entries.insert(key.to_string(), loaded);
        bump_mesh_generation();
        loaded
    }

    /// A mesh made from `id`'s bytes by `build` (classic clothing's UVs on
    /// a body mesh …), made on the asset workers: Some(Some(index)) made,
    /// Some(None) nothing to make (`build` gave nothing, or the bytes can't
    /// be had), None while it is on its way.
    pub fn derived(
        &mut self,
        key: &str,
        id: &str,
        doc_dir: Option<&Path>,
        store: &mut AssetStore,
        build: impl FnOnce(&[u8]) -> Option<DerivedMesh> + Send + 'static,
        upload: &mut dyn FnMut(&[Vec3], &[Vec3], &[Vec2]) -> u32,
    ) -> Option<Option<u32>> {
        if let Some(e) = self.derived.get(key) {
            return Some(*e);
        }
        let made = match self.deriving.take(key) {
            Some(m) => m,
            None if self.deriving.running(key) => return None,
            None => match store.content(id, doc_dir) {
                Fetch::Pending => return None,
                Fetch::Unavailable(_) => {
                    self.derived.insert(key.to_string(), None);
                    return Some(None);
                }
                Fetch::Ready(bytes) if sync_decode() => build(&bytes),
                Fetch::Ready(bytes) => {
                    self.deriving.start(key, move || build(&bytes));
                    return None;
                }
            },
        };
        if self.over_budget() && !sync_decode() {
            self.deriving.put_back(key.to_string(), made);
            self.deferred = true;
            return None;
        }
        let index = made.map(|(p, n, uv)| {
            let t0 = crate::time::Instant::now();
            let index = upload(&p, &n, &uv);
            self.uploaded(t0, p.len() * 32);
            index
        });
        self.derived.insert(key.to_string(), index);
        Some(index)
    }

    fn over_budget(&self) -> bool {
        self.upload_ms > crate::mech::MESH_UPLOAD_BUDGET_MS || self.upload_bytes >= crate::mech::MESH_UPLOAD_BUDGET_BYTES
    }

    fn uploaded(&mut self, t0: crate::time::Instant, bytes: usize) {
        self.upload_ms += t0.elapsed().as_secs_f32() * 1000.0;
        self.upload_bytes += bytes;
    }

    /// Collects the workers' finished meshes and starts the frame's upload
    /// budget; true when one can be uploaded (the caller bumps its asset
    /// generation so the parts waiting on them are redone).
    pub fn poll(&mut self) -> bool {
        self.upload_ms = 0.0;
        self.upload_bytes = 0;
        let parsed = self.parses.poll();
        let derived = self.deriving.poll();
        std::mem::take(&mut self.deferred) | parsed | derived
    }

    /// A live EditableMesh copy (runtime/editable.rs): built from the mesh
    /// itself the first time, then patched in place by the viewport. None
    /// when `id` isn't live (or its mesh is gone: then its bytes hold it).
    pub fn live(&mut self, id: &str, upload: &mut dyn FnMut(&[crate::vertex::Vertex]) -> u32) -> Option<LoadedMesh> {
        if !crate::editable_source::is_live(id) {
            return None;
        }
        if let Some(Some(m)) = self.entries.get(id) {
            return Some(*m);
        }
        let (verts, extent) = crate::editable_source::live_build(id)?;
        if verts.is_empty() {
            return None;
        }
        let m = LoadedMesh { index: upload(&verts), extent, center: Vec3::ZERO };
        self.entries.insert(id.to_string(), Some(m));
        bump_mesh_generation();
        Some(m)
    }

    /// Whether `id`'s loaded mesh has UVs of its own (not all at 0,0).
    pub fn authored_uvs(&self, id: &str) -> bool {
        !self.uvless.contains(id)
    }

    /// Whether `id`'s loaded mesh file contains skinning data (bones & weights).
    pub fn has_skin(&self, id: &str) -> bool {
        self.skinned.contains(id)
    }

    /// Meshes asked for so far (loaded or failed).
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// The loaded mesh of `id`, if any.
    pub fn loaded(&self, id: &str) -> Option<LoadedMesh> {
        self.entries.get(id).copied().flatten()
    }

    /// Drops `id` so it loads again (a parse of its old bytes still running
    /// is dropped when it finishes).
    pub fn forget(&mut self, id: &str) {
        self.entries.remove(id);
        self.parses.forget(id);
        bump_mesh_generation();
        self.uvless.remove(id);
    }

    /// Forget entries for assets that just finished downloading.
    pub fn retry(&mut self, done: &[AssetRef]) {
        self.entries
            .retain(|id, _| asset_ref(id).is_none_or(|a| !done.contains(&a)));
        bump_mesh_generation();
    }

    /// Drops failed `rbxasset://` / `rbxlocaltheme://` entries after a
    /// background Studio pack finishes loading into `studio_vfs`.
    pub fn retry_local(&mut self) {
        self.entries.retain(|id, v| {
            v.is_some() || !(id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://"))
        });
        bump_mesh_generation();
    }

    /// Loaded (Ok), failed (Err with why), or never asked for (None).
    pub fn state(&self, id: &str) -> Option<Result<(), String>> {
        // (or its copy without vertex colours, `get_colored`)
        match self.entries.get(id).or_else(|| self.entries.get(&format!("{id}#novc")))? {
            Some(_) => Some(Ok(())),
            None => Some(Err(self.reasons.get(id).cloned().unwrap_or_else(|| "failed".into()))),
        }
    }

    /// Whether asking for mesh `id` again can get further: false while its
    /// download or parse is still running (a part waiting on it is left
    /// alone until then, as `TextureCache::can_progress`). Covers the copy
    /// without vertex colours (`get_colored`) too.
    pub fn can_progress(&self, id: &str, store: &AssetStore) -> bool {
        let novc = format!("{id}#novc");
        let keys = [id, novc.as_str()];
        if keys.iter().any(|k| self.entries.contains_key(*k) || self.parses.finished(k)) {
            return true;
        }
        if keys.iter().any(|k| self.parses.running(k)) {
            return false;
        }
        !asset_ref(id).is_some_and(|a| store.pending.contains(&a))
    }
}

/// RUSTUDIO_SYNC_DECODE=1 (and --fixed-dt) decodes in the requesting frame.
/// Texture upload time per frame before further uploads wait a frame.
const UPLOAD_BUDGET_MS: f32 = 6.0;

/// Texture bytes (level 0 and mip chain) uploaded per frame before further
/// uploads wait a frame. With the mip chains made on the decode workers an
/// upload is only a copy, so the time budget alone let a map load push
/// hundreds of MB through the upload staging memory in a few frames.
/// RUSTUDIO_UPLOAD_BUDGET_MB overrides it (0: no byte budget).
const UPLOAD_BUDGET_BYTES: usize = 16 << 20;

fn upload_budget_bytes() -> usize {
    static B: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *B.get_or_init(|| parse_upload_budget(std::env::var("RUSTUDIO_UPLOAD_BUDGET_MB").ok().as_deref()))
}

/// At least 1 byte: a budget of 0 would hold every texture back for good
/// (the first upload of a frame starts at 0 bytes), e.g. "1e-9" or "nan".
fn parse_upload_budget(v: Option<&str>) -> usize {
    match v.and_then(|v| v.trim().parse::<f64>().ok()) {
        Some(mb) if mb.is_nan() => UPLOAD_BUDGET_BYTES,
        Some(mb) if mb <= 0.0 => usize::MAX,
        Some(mb) => ((mb * 1048576.0) as usize).max(1),
        None => UPLOAD_BUDGET_BYTES,
    }
}

/// RUSTUDIO_SYNC_DECODE=1 (and --fixed-dt): texture decodes, mesh parses
/// and composites are made in the frame that asks, not on the workers.
pub fn sync_decode() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Fixed-step captures must not race wall-clock workers. Decode and upload
    // in the requesting frame, rather than blocking workers whose memory
    // budget can only be released by subsequent render passes.
    crate::sim_clock::on()
        || *ON.get_or_init(|| std::env::var_os("RUSTUDIO_SYNC_DECODE").is_some())
}

/// A texture on the GPU plus its pixels (clothing compositing reads them).
/// A texture on the GPU. Its pixels are not kept in memory after the upload
/// (a place's few hundred 1024² images held 4 MB each for good): what needs
/// them again asks [`TextureCache::pixels`].
#[derive(Clone, Copy)]
pub struct LoadedTexture {
    pub index: u32,
    pub width: u32,
    pub height: u32,
}

/// Released pixels kept around for the next composite that shares them.
const LOOSE_PIXELS_BYTES: usize = 192 << 20;

fn loose_pixels_limit() -> usize {
    #[cfg(target_arch = "wasm32")]
    if crate::rustudio_settings::mobile_ui() {
        return 8 << 20;
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        return 16 << 20;
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    LOOSE_PIXELS_BYTES
}

/// A composite made on the asset workers ([`TextureCache::composite`]):
/// the image and its sRGB mip chain and, for a SurfaceAppearance, its
/// emissive mask and packed normal / roughness / metalness map (width,
/// height, level 0 and its data mip chain: `texture::data_mip_chain`).
pub struct Composite {
    pub image: Rgba,
    pub mips: Option<Vec<u8>>,
    pub mask: Option<Arc<Rgba>>,
    pub packed: Option<(u32, u32, Vec<u8>)>,
}

impl Composite {
    /// A plain composite image, its mip chain made here (on the worker).
    pub fn new(image: Rgba) -> Self {
        Composite { mips: texture::mip_chain_for(&image), image, mask: None, packed: None }
    }
}

/// Uploads a composite; the second argument is the texture slot it replaces.
pub type CompositeUpload<'a> = dyn FnMut(&Composite, Option<u32>) -> u32 + 'a;

/// Where a composite is ([`TextureCache::composite`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Composed {
    /// Made and on the GPU.
    Ready(u32),
    /// Being made on the asset workers (or waiting for its upload); the
    /// slot of the one it replaces while that is still shown.
    Pending(Option<u32>),
    /// Nothing to make from its inputs.
    Failed,
}

impl Composed {
    /// The texture to draw now.
    pub fn index(self) -> Option<u32> {
        match self {
            Composed::Ready(i) | Composed::Pending(Some(i)) => Some(i),
            _ => None,
        }
    }

    pub fn pending(self) -> bool {
        matches!(self, Composed::Pending(_))
    }
}

/// An image's pixels for a composite made on the asset workers: the kept
/// pixels, or its file's bytes, decoded there.
#[derive(Clone)]
pub enum PixelSource {
    Pixels(Arc<Rgba>),
    Bytes(Arc<Vec<u8>>),
}

impl PixelSource {
    pub fn get(&self) -> Option<Arc<Rgba>> {
        match self {
            PixelSource::Pixels(p) => Some(p.clone()),
            PixelSource::Bytes(b) => texture::decode(b).ok().map(Arc::new),
        }
    }
}
/// Maximum background decodes in flight + waiting to upload at once.
/// Prevents large place loads (thousands of textures) from flooding the
/// decode channel, blowing past `WAITING_LIMIT`'s 15 s timeout, spiking host
/// RAM by 1+ GiB, and thrashing expired decode results in a loop.
const MAX_INFLIGHT_DECODES: usize = 32;

fn max_inflight_decodes() -> usize {
    #[cfg(target_arch = "wasm32")]
    if crate::rustudio_settings::mobile_ui() {
        return 4;
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        return 6;
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    MAX_INFLIGHT_DECODES
}

#[derive(Default)]
pub struct TextureCache {
    entries: HashMap<String, Option<LoadedTexture>>,
    /// Why an entry is None (fetch or decode error).
    reasons: HashMap<String, String>,
    /// Composites (clothing / SurfaceAppearance): key → GPU index.
    composites: HashMap<String, u32>,
    /// Composites being made on the asset workers, and made ones waiting
    /// for their upload.
    composing: crate::asset_work::Jobs<Option<Composite>>,
    /// The assets each composite is made from: one downloaded again is made
    /// again (`retry`), into the same slot (`stale`, shown meanwhile).
    composite_inputs: HashMap<String, Vec<AssetRef>>,
    stale: HashMap<String, u32>,
    /// Composites with nothing to make from their inputs.
    composite_failed: std::collections::HashSet<String>,
    pub messages: Vec<String>,
    /// Decodes running on worker threads, and finished ones not yet uploaded.
    decoding: std::collections::HashSet<String>,
    decoded: HashMap<String, (texture::Decoded, u64)>,
    decode_frame: u64,
    /// Upload time spent this frame (mip chain + GPU copy), and whether a
    /// decoded texture was held back for the next frame by that budget.
    upload_ms: f32,
    upload_bytes: usize,
    deferred: bool,
    decode_chan: Option<(
        std::sync::mpsc::Sender<(String, texture::Decoded)>,
        std::sync::mpsc::Receiver<(String, texture::Decoded)>,
    )>,
    /// EditableImage textures and composites made from them, by key without
    /// generations (runtime/editable.rs): the generation they hold. A newer
    /// one is uploaded into the same GPU slot.
    editable_gens: HashMap<String, u64>,
    editable_composites: HashMap<String, (String, u32)>,
    /// Decoded pixels still wanted after their upload: of ids a composite is
    /// about to be made from (`pinned`), and released ones kept while recently
    /// wanted or under LOOSE_PIXELS_BYTES (`loose`).
    pixels: HashMap<String, Arc<Rgba>>,
    pinned: std::collections::HashSet<String>,
    last_wanted: HashMap<String, u64>,
    loose: std::collections::VecDeque<String>,
    loose_set: std::collections::HashSet<String>,
    loose_bytes: usize,
}

impl TextureCache {
    /// (decoding or waiting to upload, asked for so far).
    pub fn counts(&self) -> (usize, usize) {
        (self.decoding.len() + self.decoded.len(), self.entries.len())
    }

    /// Total CPU pixel bytes currently held in `TextureCache::pixels` (pinned + loose).
    pub fn pixels_bytes(&self) -> usize {
        self.pixels.values().map(|p| p.pixels.len()).sum()
    }

    /// An EditableImage's pixels (`rbxtemp://rustudio/editable/img/<n>@<gen>`),
    /// re-uploaded in place when they changed.
    fn editable_image(&mut self, id: &str, upload: &mut TextureUpload) -> Option<LoadedTexture> {
        let (base, gen) = crate::editable_source::image_key(id)?;
        let held = self.editable_gens.get(base).copied();
        if held.is_some_and(|h| h >= gen) {
            if let Some(Some(t)) = self.entries.get(base) {
                return Some(t.clone());
            }
        }
        let Some((now, img)) = crate::editable_source::image_pixels(id) else {
            return self.entries.get(base).cloned().flatten();
        };
        let reuse = self.entries.get(base).and_then(|t| t.map(|t| t.index));
        let index = upload(&img, reuse);
        let t = LoadedTexture { index, width: img.width, height: img.height };
        self.entries.insert(base.to_string(), Some(t));
        self.editable_gens.insert(base.to_string(), now.max(gen));
        Some(t)
    }

    pub fn image(
        &mut self,
        id: &str,
        doc_dir: Option<&Path>,
        store: &mut AssetStore,
        upload: &mut TextureUpload,
    ) -> Option<LoadedTexture> {
        if id.starts_with("rbxtemp://rustudio/editable/") {
            return self.editable_image(id, upload);
        }
        if !store.allows(id) {
            return None;
        }
        if let Some(e) = self.entries.get(id) {
            return *e;
        }
        if self.decoding.contains(id) {
            return None;
        }
        let decoded = match self.decoded.remove(id) {
            Some((d, _)) => Some(d),
            None => match store.texture_content(id, doc_dir) {
                Fetch::Pending => return None,
                Fetch::Unavailable(why) => {
                    if !is_thumb_uri(id) {
                        self.messages
                            .push(format!("Texture {id} not loaded ({why})"));
                    }
                    self.reasons.insert(id.to_string(), format!("not fetched: {why}"));
                    self.entries.insert(id.to_string(), None);
                    return None;
                }
                // Decoded (with the mip chain) on the decode workers, the
                // part redone on arrival, matching Roblox's async image
                // decoding. Small images were decoded here, their mips made at
                // upload (`sd_texture` reached tens of ms of a frame as
                // characters arrived).
                Fetch::Ready(bytes) if sync_decode() => Some(texture::decode(&bytes).map(|i| (i, None, None))),
                Fetch::Ready(bytes) => {
                    if self.decoding.len() + self.decoded.len() >= max_inflight_decodes() {
                        self.deferred = true;
                        return None;
                    }
                    let (tx, _) = self.decode_chan.get_or_insert_with(std::sync::mpsc::channel);
                    texture::decode_async(bytes, tx.clone(), id.to_string());
                    self.decoding.insert(id.to_string());
                    return None;
                }
            },
        };
        if decoded.is_some()
            && (self.upload_ms > UPLOAD_BUDGET_MS || self.upload_bytes >= upload_budget_bytes())
            && !sync_decode()
        {
            // Over this frame's budget: upload it next frame.
            if let Some(d) = decoded {
                self.decoded.insert(id.to_string(), (d, self.decode_frame));
            }
            self.deferred = true;
            return None;
        }
        let loaded = match decoded {
            None => None,
            Some(result) => match result {
                Ok((img, mips, _waiting)) => {
                    let t0 = crate::time::Instant::now();
                    // (the chain holds level 0 too; made in add_texture otherwise)
                    self.upload_bytes += mips.as_ref().map_or(img.pixels.len() * 4 / 3, |m| m.len());
                    let index = crate::texture::with_mips(&img.pixels, mips, || upload(&img, None));
                    self.upload_ms += t0.elapsed().as_secs_f32() * 1000.0;
                    let t = LoadedTexture { index, width: img.width, height: img.height };
                    if self.pinned.contains(id) {
                        self.pixels.insert(id.to_string(), Arc::new(img));
                    }
                    Some(t)
                }
                Err(e) => {
                    self.messages.push(format!("Texture {id} not loaded: {e}"));
                    self.reasons.insert(id.to_string(), format!("not decoded: {e}"));
                    None
                }
            },
        };
        self.entries.insert(id.to_string(), loaded);
        loaded
    }

    /// Keep `id`'s pixels when it is uploaded: a composite will be made from
    /// them (ask before `image`; `release_pixels` once it is made).
    pub fn want_pixels(&mut self, id: &str) {
        if !self.pinned.contains(id) {
            self.pinned.insert(id.to_string());
        }
        if let Some(f) = self.last_wanted.get_mut(id) {
            *f = self.decode_frame;
        } else {
            self.last_wanted.insert(id.to_string(), self.decode_frame);
        }
    }

    fn queue_loose(&mut self, id: &str) {
        if self.loose_set.contains(id) {
            return;
        }
        if let Some(px) = self.pixels.get(id) {
            self.loose_bytes += px.pixels.len();
            self.loose_set.insert(id.to_string());
            self.loose.push_back(id.to_string());
        }
    }

    fn evict_loose(&mut self) {
        let mut checked = 0;
        let max_checks = self.loose.len();
        while checked < max_checks {
            let Some(id) = self.loose.pop_front() else {
                self.loose_bytes = 0;
                break;
            };
            checked += 1;
            let age = self
                .last_wanted
                .get(&id)
                .map_or(u64::MAX, |f| self.decode_frame.saturating_sub(*f));
            // Keep shared composite inputs alive for a few frames so other
            // waiting parts don't thrash re-decoding them when one part finishes.
            if self.pinned.contains(&id) || age <= 4 {
                self.loose.push_back(id);
                continue;
            }
            if self.loose_bytes <= loose_pixels_limit() && age <= 12 {
                self.loose.push_back(id);
                continue;
            }
            self.loose_set.remove(&id);
            if let Some(px) = self.pixels.remove(&id) {
                self.loose_bytes = self.loose_bytes.saturating_sub(px.pixels.len());
            }
            self.last_wanted.remove(&id);
        }
        if self.loose.is_empty() {
            self.loose_bytes = 0;
        }
    }

    /// Immediately drops all non-pinned CPU pixel copies (called before heavy
    /// allocations like Play mode startup on mobile browsers).
    pub fn evict_all_loose(&mut self) {
        self.pixels.retain(|id, _| self.pinned.contains(id));
        self.last_wanted.retain(|id, _| self.pinned.contains(id));
        self.loose.clear();
        self.loose_set.clear();
        self.loose_bytes = 0;
    }

    /// The composite is made: the pixels wait a while for another one that
    /// shares them, then go.
    pub fn release_pixels<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        for id in ids {
            if self.pinned.remove(id) {
                self.queue_loose(id);
            }
        }
        if self.loose_bytes > loose_pixels_limit() {
            self.evict_loose();
        }
    }

    /// True when this frame has already spent its texture upload budget (used to
    /// spread SurfaceAppearance composite uploads across frames).
    pub fn over_upload_budget(&self) -> bool {
        (self.upload_ms > UPLOAD_BUDGET_MS || self.upload_bytes >= upload_budget_bytes())
            && !sync_decode()
    }

    /// Mark that a composite upload was deferred to the next frame by the upload budget.
    pub fn defer_upload(&mut self) {
        self.deferred = true;
    }

    /// Account for a composite's GPU upload against this frame's upload budget.
    pub fn record_upload(&mut self, bytes: usize, ms: f32) {
        self.upload_bytes += bytes;
        self.upload_ms += ms;
    }

    /// Fetch and decode an image's CPU pixels without uploading a standalone GPU
    /// texture (for SurfaceAppearance / emissive composite inputs). Uses the same
    /// async decode pool and failure tracking as `image()`.
    pub fn fetch_pixels(
        &mut self,
        id: &str,
        doc_dir: Option<&Path>,
        store: &mut AssetStore,
    ) -> Option<Arc<Rgba>> {
        if id.starts_with("rbxtemp://rustudio/editable/") {
            return crate::editable_source::image_pixels(id).map(|(_, img)| Arc::new(img));
        }
        if !store.allows(id) || self.failed(id) {
            return None;
        }
        if let Some(px) = self.pixels.get(id) {
            if let Some(f) = self.last_wanted.get_mut(id) {
                *f = self.decode_frame;
            }
            return Some(px.clone());
        }
        if self.decoding.contains(id) {
            return None;
        }
        let decoded = match self.decoded.remove(id) {
            Some((d, _)) => d,
            None => match store.texture_content(id, doc_dir) {
                Fetch::Pending => return None,
                Fetch::Unavailable(why) => {
                    if !is_thumb_uri(id) {
                        self.messages.push(format!("Texture {id} not loaded ({why})"));
                    }
                    self.reasons.insert(id.to_string(), format!("not fetched: {why}"));
                    self.entries.insert(id.to_string(), None);
                    return None;
                }
                Fetch::Ready(bytes) if bytes.len() <= 16 * 1024 || sync_decode() => {
                    texture::decode(&bytes).map(|i| (i, None, None))
                }
                Fetch::Ready(bytes) => {
                    if self.decoding.len() + self.decoded.len() >= max_inflight_decodes() {
                        self.deferred = true;
                        return None;
                    }
                    let (tx, _) = self.decode_chan.get_or_insert_with(std::sync::mpsc::channel);
                    texture::decode_async(bytes, tx.clone(), id.to_string());
                    self.decoding.insert(id.to_string());
                    return None;
                }
            },
        };
        match decoded {
            Ok((img, _mips, _waiting)) => {
                let px = Arc::new(img);
                self.pixels.insert(id.to_string(), px.clone());
                if !self.pinned.contains(id) {
                    self.queue_loose(id);
                    if self.loose_bytes > loose_pixels_limit() {
                        self.evict_loose();
                    }
                }
                Some(px)
            }
            Err(e) => {
                self.messages.push(format!("Texture {id} not loaded: {e}"));
                self.reasons.insert(id.to_string(), format!("not decoded: {e}"));
                self.entries.insert(id.to_string(), None);
                None
            }
        }
    }

    /// A loaded texture's pixels for a composite: the kept ones, else its
    /// file's bytes (decoded on the asset worker making the composite).
    pub fn pixel_source(&mut self, id: &str, doc_dir: Option<&Path>, store: &mut AssetStore) -> Option<PixelSource> {
        if id.starts_with("rbxtemp://rustudio/editable/") {
            return crate::editable_source::image_pixels(id).map(|(_, img)| PixelSource::Pixels(Arc::new(img)));
        }
        if let Some(px) = self.pixels.get(id) {
            return Some(PixelSource::Pixels(px.clone()));
        }
        match store.texture_content(id, doc_dir) {
            Fetch::Ready(bytes) => Some(PixelSource::Bytes(bytes)),
            _ => None,
        }
    }

    /// Collects finished background decodes; true when any arrived (the
    /// caller bumps its asset generation so waiting parts are redone).
    pub fn poll_decoded(&mut self) -> bool {
        self.decode_frame += 1;
        if !self.loose.is_empty() {
            self.evict_loose();
        }
        // Completed results for parts that left the scene must release their
        // Waiting tokens. Otherwise they permanently consume the worker budget.
        // Give arrivals several render passes to be requested; upload-budget
        // deferrals refresh their age in image(), so live textures keep waiting.
        self.decoded.retain(|_, (_, frame)| self.decode_frame - *frame <= 3);
        self.upload_ms = 0.0;
        self.upload_bytes = 0;
        let mut any = std::mem::take(&mut self.deferred) | self.composing.poll();
        let Some((_, rx)) = &self.decode_chan else { return any };
        while let Ok((id, r)) = rx.try_recv() {
            self.decoding.remove(&id);
            self.decoded.insert(id, (r, self.decode_frame));
            any = true;
        }
        any
    }

    /// Decodes still running.
    pub fn decoding(&self) -> bool {
        !self.decoding.is_empty()
    }

    /// Loaded (Ok), failed (Err with why), or never asked for (None).
    pub fn state(&self, id: &str) -> Option<Result<(), String>> {
        match self.entries.get(id)? {
            Some(_) => Some(Ok(())),
            None => Some(Err(self.reasons.get(id).cloned().unwrap_or_else(|| "failed".into()))),
        }
    }

    /// Failed for good (not fetched or not decoded): a part showing it has
    /// nothing to wait for (Studio draws it without, and doesn't ask again).
    pub fn failed(&self, id: &str) -> bool {
        matches!(self.entries.get(id), Some(None))
    }

    /// Whether asking for `id` again can get further: false while its
    /// download or decode is still running (a part waiting on it is left
    /// alone until then).
    pub fn can_progress(&self, id: &str, store: &AssetStore) -> bool {
        if self.entries.contains_key(id) || self.decoded.contains_key(id) {
            return true;
        }
        if self.decoding.contains(id) {
            return false;
        }
        if self.decoding.len() + self.decoded.len() >= max_inflight_decodes() {
            return false;
        }
        !asset_ref(id).is_some_and(|a| {
            store.pending.contains(&a) || store.texture_resolver.aliases.get(&a)
                .is_some_and(|target| store.pending.contains(target))
        })
    }

    /// The composite `key`, if it is made already.
    pub fn composite_index(&self, key: &str) -> Option<u32> {
        if let Some(i) = self.composites.get(key) {
            return Some(*i);
        }
        let base = crate::editable_source::strip_generations(key)?;
        self.editable_composites.get(&base).filter(|(full, _)| full == key).map(|(_, i)| *i)
    }

    /// A composite made from `inputs` (asset ids) by `build` on the asset
    /// workers, then uploaded within this frame's texture budget: Pending
    /// until then (the part is redone when it arrives, `poll_decoded`).
    /// EditableImage composites (and RUSTUDIO_SYNC_DECODE) are made here.
    pub fn composite(
        &mut self,
        key: &str,
        inputs: &[&str],
        build: impl FnOnce() -> Option<Composite> + Send + 'static,
        upload: &mut CompositeUpload,
    ) -> Composed {
        if let Some(i) = self.composites.get(key) {
            return Composed::Ready(*i);
        }
        // Made from an EditableImage: one GPU slot per composite, whatever
        // the generation (the old one is replaced, not leaked).
        let stripped = crate::editable_source::strip_generations(key);
        if stripped.is_some() || sync_decode() {
            let mut reuse = self.stale.remove(key);
            if let Some(base) = &stripped {
                if let Some((full, i)) = self.editable_composites.get(base) {
                    if full == key {
                        return Composed::Ready(*i);
                    }
                    reuse = Some(*i);
                }
            }
            let Some(c) = build() else { return Composed::Failed };
            let i = self.upload_composite(c, reuse, upload);
            match stripped {
                Some(base) => {
                    self.editable_composites.insert(base, (key.to_string(), i));
                }
                None => {
                    self.composites.insert(key.to_string(), i);
                }
            }
            return Composed::Ready(i);
        }
        if self.composite_failed.contains(key) {
            return Composed::Failed;
        }
        let stale = self.stale.get(key).copied();
        match self.composing.take(key) {
            Some(Some(c)) => {
                if self.upload_ms > UPLOAD_BUDGET_MS || self.upload_bytes >= upload_budget_bytes() {
                    self.composing.put_back(key.to_string(), Some(c));
                    self.deferred = true;
                    return Composed::Pending(stale);
                }
                let reuse = self.stale.remove(key);
                let i = self.upload_composite(c, reuse, upload);
                self.composites.insert(key.to_string(), i);
                Composed::Ready(i)
            }
            Some(None) => {
                self.composite_failed.insert(key.to_string());
                Composed::Failed
            }
            None => {
                if !self.composing.running(key) {
                    self.composite_inputs.insert(key.to_string(), inputs.iter().filter_map(|id| asset_ref(id)).collect());
                    self.composing.start(key, build);
                }
                Composed::Pending(stale)
            }
        }
    }

    fn upload_composite(&mut self, mut c: Composite, reuse: Option<u32>, upload: &mut CompositeUpload) -> u32 {
        let t0 = crate::time::Instant::now();
        self.upload_bytes += c.mips.as_ref().map_or(c.image.pixels.len() * 4 / 3, |m| m.len())
            + c.packed.as_ref().map_or(0, |p| p.2.len())
            + c.mask.as_ref().map_or(0, |m| m.pixels.len());
        let mips = c.mips.take();
        let i = crate::texture::with_mips(&c.image.pixels, mips, || upload(&c, reuse));
        self.upload_ms += t0.elapsed().as_secs_f32() * 1000.0;
        i
    }

    /// Forgets entries for assets that just finished downloading; the
    /// composites made from one are made again (shown as they were until
    /// then, and uploaded into the same slot).
    pub fn retry(&mut self, done: &[AssetRef]) {
        self.entries
            .retain(|id, _| asset_ref(id).is_none_or(|a| !done.contains(&a)));
        if done.is_empty() {
            return;
        }
        let redo: Vec<String> = self
            .composite_inputs
            .iter()
            .filter(|(_, inputs)| inputs.iter().any(|a| done.contains(a)))
            .map(|(k, _)| k.clone())
            .collect();
        for key in redo {
            if let Some(i) = self.composites.remove(&key) {
                self.stale.insert(key.clone(), i);
            }
            self.composite_failed.remove(&key);
            self.composing.forget(&key);
        }
    }

    /// Forgets failed entries matching any cloud asset ID in `ids` so a
    /// re-inserted or newly approved asset can be fetched and decoded again.
    pub fn retry_ids(&mut self, ids: &[u64]) -> bool {
        if ids.is_empty() {
            return false;
        }
        let set: HashSet<u64> = ids.iter().copied().collect();
        let before = self.entries.len();
        self.entries.retain(|id, v| {
            v.is_some() || asset_ref(id).is_none_or(|a| !set.contains(&a.id))
        });
        self.reasons.retain(|id, _| {
            asset_ref(id).is_none_or(|a| !set.contains(&a.id))
        });
        let had_failed_comp = !self.composite_failed.is_empty();
        self.composite_failed.clear();
        let stale_keys: Vec<String> = self
            .composites
            .keys()
            .filter(|k| {
                self.composite_inputs
                    .get(*k)
                    .is_some_and(|ins| ins.iter().any(|a| set.contains(&a.id)))
                    || k.strip_prefix("surface-pack|")
                        .and_then(|rest| rest.split('|').next())
                        .and_then(|p| p.parse::<u64>().ok())
                        .is_some_and(|p| set.contains(&p))
            })
            .cloned()
            .collect();
        let mut comp_removed = false;
        for key in stale_keys {
            if let Some(slot) = self.composites.remove(&key) {
                self.stale.insert(key.clone(), slot);
                comp_removed = true;
            }
            self.composing.forget(&key);
        }
        self.entries.len() != before || had_failed_comp || comp_removed
    }

    /// True if any cached texture entry for cloud asset `id` is currently failed.
    pub fn is_failed_id(&self, id: u64) -> bool {
        self.entries
            .iter()
            .any(|(uri, v)| v.is_none() && asset_ref(uri).is_some_and(|a| a.id == id))
    }

    /// Forgets failed `rbxasset://` / `rbxlocaltheme://` entries once new files
    /// arrive in the web Studio VFS (e.g. `studio-extra` or `content-textures2`).
    pub fn retry_local(&mut self) {
        self.entries.retain(|id, v| {
            v.is_some() || !(id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://"))
        });
        self.reasons.retain(|id, _| {
            !(id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://"))
        });
        self.composite_failed.clear();
    }
}

// ------------------------------------------------------------------ clothing

/// The classic clothing template is 585×559; regions are (x, y, w, h).
pub const TEMPLATE_W: f32 = 585.0;
pub const TEMPLATE_H: f32 = 559.0;

/// Template regions for one box: front (−Z), back (+Z), +X side, −X side, top, bottom.
#[derive(Debug, Clone, Copy)]
pub struct BoxRegions {
    pub front: [f32; 4],
    pub back: [f32; 4],
    pub px: [f32; 4],
    pub nx: [f32; 4],
    pub top: [f32; 4],
    pub bottom: [f32; 4],
}

pub const TORSO: BoxRegions = BoxRegions {
    front: [231.0, 74.0, 128.0, 128.0],
    back: [427.0, 74.0, 128.0, 128.0],
    px: [165.0, 74.0, 64.0, 128.0],
    nx: [361.0, 74.0, 64.0, 128.0],
    top: [231.0, 8.0, 128.0, 64.0],
    bottom: [231.0, 204.0, 128.0, 64.0],
};

/// The character's right limb (+X side): right arm on shirts, right leg on pants.
pub const RIGHT_LIMB: BoxRegions = BoxRegions {
    front: [217.0, 355.0, 64.0, 128.0],
    back: [85.0, 355.0, 64.0, 128.0],
    px: [151.0, 355.0, 64.0, 128.0],
    nx: [19.0, 355.0, 64.0, 128.0],
    top: [217.0, 289.0, 64.0, 64.0],
    bottom: [217.0, 485.0, 64.0, 64.0],
};

pub const LEFT_LIMB: BoxRegions = BoxRegions {
    front: [308.0, 355.0, 64.0, 128.0],
    back: [440.0, 355.0, 64.0, 128.0],
    px: [506.0, 355.0, 64.0, 128.0],
    nx: [374.0, 355.0, 64.0, 128.0],
    top: [308.0, 289.0, 64.0, 64.0],
    bottom: [308.0, 485.0, 64.0, 64.0],
};

/// Which clothing image a body part uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClothingLayer {
    /// Pants under the shirt (torso parts).
    Torso,
    Shirt,
    Pants,
}

/// A body part's template mapping: regions, the vertical slice [t0, t1] of
/// the side regions (R15 parts split a limb), and the image to use.
#[derive(Debug, Clone, Copy)]
pub struct ClothingRole {
    pub regions: BoxRegions,
    pub t0: f32,
    pub t1: f32,
    pub layer: ClothingLayer,
}

/// The template role of a body part by its R6 / R15 name.
pub fn clothing_role(part: &str) -> Option<ClothingRole> {
    use ClothingLayer::*;
    let r = |regions, t0, t1, layer| {
        Some(ClothingRole {
            regions,
            t0,
            t1,
            layer,
        })
    };
    match part {
        "Torso" => r(TORSO, 0.0, 1.0, Torso),
        "UpperTorso" => r(TORSO, 0.0, 0.8, Torso),
        "LowerTorso" => r(TORSO, 0.8, 1.0, Torso),
        "Right Arm" => r(RIGHT_LIMB, 0.0, 1.0, Shirt),
        "Left Arm" => r(LEFT_LIMB, 0.0, 1.0, Shirt),
        "Right Leg" => r(RIGHT_LIMB, 0.0, 1.0, Pants),
        "Left Leg" => r(LEFT_LIMB, 0.0, 1.0, Pants),
        "RightUpperArm" => r(RIGHT_LIMB, 0.0, 0.4, Shirt),
        "RightLowerArm" => r(RIGHT_LIMB, 0.4, 0.85, Shirt),
        "RightHand" => r(RIGHT_LIMB, 0.85, 1.0, Shirt),
        "LeftUpperArm" => r(LEFT_LIMB, 0.0, 0.4, Shirt),
        "LeftLowerArm" => r(LEFT_LIMB, 0.4, 0.85, Shirt),
        "LeftHand" => r(LEFT_LIMB, 0.85, 1.0, Shirt),
        "RightUpperLeg" => r(RIGHT_LIMB, 0.0, 0.4, Pants),
        "RightLowerLeg" => r(RIGHT_LIMB, 0.4, 0.85, Pants),
        "RightFoot" => r(RIGHT_LIMB, 0.85, 1.0, Pants),
        "LeftUpperLeg" => r(LEFT_LIMB, 0.0, 0.4, Pants),
        "LeftLowerLeg" => r(LEFT_LIMB, 0.4, 0.85, Pants),
        "LeftFoot" => r(LEFT_LIMB, 0.85, 1.0, Pants),
        _ => None,
    }
}

/// A unit box whose faces map into the clothing template regions.
pub fn template_box(role: &ClothingRole) -> (Vec<Vec3>, Vec<Vec3>, Vec<Vec2>) {
    let h = 0.5;
    let mut pos = Vec::new();
    let mut nrm = Vec::new();
    let mut uvs = Vec::new();
    let to_uv = |rect: [f32; 4], s: f32, t: f32| {
        Vec2::new(
            (rect[0] + s * rect[2]) / TEMPLATE_W,
            (rect[1] + t * rect[3]) / TEMPLATE_H,
        )
    };
    let side_t = |t: f32| role.t0 + t * (role.t1 - role.t0);
    // (normal, region, s(p), t(p)) per face, same orientation as the renderer's box UVs.
    type Face = (Vec3, [f32; 4], fn(Vec3) -> f32, fn(Vec3) -> f32, bool);
    let faces: [Face; 6] = [
        (
            Vec3::NEG_Z,
            role.regions.front,
            |p| 0.5 - p.x,
            |p| 0.5 - p.y,
            true,
        ),
        (
            Vec3::Z,
            role.regions.back,
            |p| p.x + 0.5,
            |p| 0.5 - p.y,
            true,
        ),
        (Vec3::X, role.regions.px, |p| 0.5 - p.z, |p| 0.5 - p.y, true),
        (
            Vec3::NEG_X,
            role.regions.nx,
            |p| p.z + 0.5,
            |p| 0.5 - p.y,
            true,
        ),
        (
            Vec3::Y,
            role.regions.top,
            |p| 0.5 - p.x,
            |p| 0.5 - p.z,
            false,
        ),
        (
            Vec3::NEG_Y,
            role.regions.bottom,
            |p| 0.5 - p.x,
            |p| p.z + 0.5,
            false,
        ),
    ];
    for (n, rect, fs, ft, side) in faces {
        // Two axes spanning the face.
        let (u, v) = if n.x.abs() > 0.5 {
            (Vec3::Z, Vec3::Y)
        } else if n.y.abs() > 0.5 {
            (Vec3::X, Vec3::Z)
        } else {
            (Vec3::X, Vec3::Y)
        };
        let c = n * h;
        let corners = [
            c - u * h - v * h,
            c + u * h - v * h,
            c + u * h + v * h,
            c - u * h + v * h,
        ];
        // Outward winding.
        let (a, b, cc, d) = if (corners[1] - corners[0])
            .cross(corners[2] - corners[0])
            .dot(n)
            > 0.0
        {
            (corners[0], corners[1], corners[2], corners[3])
        } else {
            (corners[0], corners[3], corners[2], corners[1])
        };
        for p in [a, b, cc, a, cc, d] {
            let t = ft(p);
            let t = if side { side_t(t) } else { t };
            pos.push(p);
            nrm.push(n);
            uvs.push(to_uv(rect, fs(p), t));
        }
    }
    (pos, nrm, uvs)
}

/// Where a point on a body part's unit box (-0.5..0.5) with outward normal
/// `n` lands in the clothing template (the same faces as `template_box`).
pub fn template_uv(role: &ClothingRole, n: Vec3, p: Vec3) -> Vec2 {
    let p = p.clamp(Vec3::splat(-0.5), Vec3::splat(0.5));
    let a = n.abs();
    let r = &role.regions;
    let (rect, s, t, side) = if a.x >= a.y && a.x >= a.z {
        if n.x > 0.0 {
            (r.px, 0.5 - p.z, 0.5 - p.y, true)
        } else {
            (r.nx, p.z + 0.5, 0.5 - p.y, true)
        }
    } else if a.y >= a.z {
        if n.y > 0.0 {
            (r.top, 0.5 - p.x, 0.5 - p.z, false)
        } else {
            (r.bottom, 0.5 - p.x, p.z + 0.5, false)
        }
    } else if n.z < 0.0 {
        (r.front, 0.5 - p.x, 0.5 - p.y, true)
    } else {
        (r.back, p.x + 0.5, 0.5 - p.y, true)
    };
    let t = if side { role.t0 + t * (role.t1 - role.t0) } else { t };
    Vec2::new(
        (rect[0] + s * rect[2]) / TEMPLATE_W,
        (rect[1] + t * rect[3]) / TEMPLATE_H,
    )
}

/// Body part meshes (R6: Studio's shipped ones and package CharacterMeshes;
/// R15 MeshParts) are UV-mapped to Roblox's composited clothing atlases,
/// not to the 585×559 template; those atlases are the template's box faces
/// laid out again. So each triangle of such a mesh (positions in its unit
/// box) is box-projected onto the template by its own face normal: all
/// three corners land in one template region, never smeared across two.
pub fn body_template_uvs(part: &str, positions: &[Vec3]) -> Option<Vec<Vec2>> {
    let role = clothing_role(part)?;
    let mut out = Vec::with_capacity(positions.len());
    for tri in positions.chunks(3) {
        if tri.len() < 3 {
            out.extend(tri.iter().map(|_| Vec2::ZERO));
            continue;
        }
        // Outward: the positions are centred, so the face points away
        // from the middle of the box.
        let mut n = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
        if n.dot(tri[0] + tri[1] + tri[2]) < 0.0 {
            n = -n;
        }
        out.extend(tri.iter().map(|p| template_uv(&role, n, *p)));
    }
    Some(out)
}

/// A mesh's positions / normals / UVs as uploaded (normalized to its unit box).
pub fn mesh_for_upload(bytes: &[u8]) -> Option<(Vec<Vec3>, Vec<Vec3>, Vec<Vec2>)> {
    let (p, n, uv, _, _, _, _) = load_mesh_projected(bytes).ok()?;
    Some((p, n, uv))
}

// ------------------------------------------------------------- R15 composit
//
// Studio composites an R15 character's classic clothing on the GPU into one
// 916 × 568 atlas, and the R15 body MeshParts sample their own cell of it
// with their own mesh UVs (Studio 0.744):
// - layer list Studio: a CompositQuad body-colour fill per cell
//   (Studio: type 1 → TexCompFS, blend One/Zero), then the Pants layer
//   (), the Shirt layer (), the T-shirt (), each through
//   avatar/compositing/R15Composit*Base.mesh (Studio: type 0 →
//   TexCompPMAFS, blend One/InvSrcAlpha, colour = the clothing's Color3);
// - draw Studio: TexCompOversampleVS (pos·scale + offset in an ortho
//   over the target, uv as authored), linear filter, LOD bias −10 (mip 0);
// - cells Studio (table Studio, 1/916 and 1/568 at Studio):
//   UpperTorso/LowerTorso (0,0,388,272), left arm (388,0), right arm
//   (652,0), left leg (388,284), right leg (652,284), each 264 × 284; rows
//   counted from the top as the body meshes' UVs are (the GL draws sit at
//   y = 568 − y − h).

/// The R15 clothing atlas Studio composites (Studio: 1/916, 1/568).
pub const R15_ATLAS_W: u32 = 916;
pub const R15_ATLAS_H: u32 = 568;

/// An R15 body part's cell of the atlas (x, y, w, h in atlas pixels).
pub fn r15_cell(part: &str) -> Option<[f32; 4]> {
    Some(match part {
        "UpperTorso" | "LowerTorso" => [0.0, 0.0, 388.0, 272.0],
        "LeftUpperArm" | "LeftLowerArm" | "LeftHand" => [388.0, 0.0, 264.0, 284.0],
        "RightUpperArm" | "RightLowerArm" | "RightHand" => [652.0, 0.0, 264.0, 284.0],
        "LeftUpperLeg" | "LeftLowerLeg" | "LeftFoot" => [388.0, 284.0, 264.0, 284.0],
        "RightUpperLeg" | "RightLowerLeg" | "RightFoot" => [652.0, 284.0, 264.0, 284.0],
        _ => return None,
    })
}

/// The groups whose first part colours each cell (Studio checks the
/// parts in this order, Studio: a MeshPart with a loadable TextureID;
/// none such → the first part present): torso, left arm, right arm, left
/// leg, right leg.
pub const R15_CELL_GROUPS: [&[&str]; 5] = [
    &["UpperTorso", "LowerTorso"],
    &["LeftUpperArm", "LeftLowerArm", "LeftHand"],
    &["RightUpperArm", "RightLowerArm", "RightHand"],
    &["LeftUpperLeg", "LeftLowerLeg", "LeftFoot"],
    &["RightUpperLeg", "RightLowerLeg", "RightFoot"],
];

/// What an R15 character's atlas is made of besides the clothing images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct R15Look {
    /// Body colour per cell group (R15_CELL_GROUPS), sRGB bytes.
    pub cell_colors: [[u8; 3]; 5],
    /// Shirt / Pants Color3 (multiplies the template).
    pub shirt_color: [f32; 3],
    pub pants_color: [f32; 3],
}

impl R15Look {
    /// A cache key for the composite.
    pub fn key(&self) -> String {
        format!("{:?}{:?}{:?}", self.cell_colors, self.shirt_color, self.pants_color)
    }
}

/// An R15 body part mesh's UVs moved into its atlas cell (Studio with
/// the normalise flag: (x + pad) / 916, (y + pad) / 568, (w − 2 pad) / 916,
/// (h − 2 pad) / 568; pad 0 for body cells).
pub fn r15_atlas_uvs(part: &str, uvs: &[Vec2]) -> Option<Vec<Vec2>> {
    let [x, y, w, h] = r15_cell(part)?;
    let (aw, ah) = (R15_ATLAS_W as f32, R15_ATLAS_H as f32);
    Some(uvs.iter().map(|uv| Vec2::new((x + uv.x * w) / aw, (y + uv.y * h) / ah)).collect())
}

/// Studio's three R15 composit meshes (torso, left arm, right arm): pixel
/// positions (x, y up) and template UVs, as triangle lists.
struct CompositMeshes {
    torso: (Vec<Vec3>, Vec<Vec2>),
    left: (Vec<Vec3>, Vec<Vec2>),
    right: (Vec<Vec3>, Vec<Vec2>),
}

fn composit_meshes() -> Option<&'static CompositMeshes> {
    use std::sync::atomic::{AtomicU8, Ordering};
    static M: std::sync::OnceLock<CompositMeshes> = std::sync::OnceLock::new();
    // 0 = unchecked, 1 = missing (vfs not loaded), 2 = missing (vfs loaded), 3 = ready
    static STATE: AtomicU8 = AtomicU8::new(0);
    let state = STATE.load(Ordering::Acquire);
    if state == 3 {
        return M.get();
    }
    let vfs_loaded = crate::studio_vfs::is_loaded();
    if (state == 1 && !vfs_loaded) || state == 2 {
        return None;
    }
    let load = |n: &str| {
        let bytes = read_studio_file(&format!("content/avatar/compositing/{n}"))?;
        let m = crate::mesh::parse(&bytes).ok()?;
        Some((m.positions, m.uvs))
    };
    let Some(torso) = load("R15CompositTorsoBase.mesh") else {
        STATE.store(if vfs_loaded { 2 } else { 1 }, Ordering::Release);
        return None;
    };
    let Some(left) = load("R15CompositLeftArmBase.mesh") else {
        STATE.store(if vfs_loaded { 2 } else { 1 }, Ordering::Release);
        return None;
    };
    let Some(right) = load("R15CompositRightArmBase.mesh") else {
        STATE.store(if vfs_loaded { 2 } else { 1 }, Ordering::Release);
        return None;
    };
    let _ = M.set(CompositMeshes { torso, left, right });
    STATE.store(3, Ordering::Release);
    M.get()
}

/// Whether Studio's R15 compositing meshes are installed and readable.
/// When false, R15 classic clothing falls back to direct template UV projection.
pub fn has_r15_composit_meshes() -> bool {
    composit_meshes().is_some()
}

/// The 916 × 568 atlas being composited: RGBA8 rows from the top, as the
/// GPU target holds them (premultiplied by the PMA layers).
struct Target {
    px: Vec<u8>,
}

impl Target {
    /// One triangle rasterized like the GPU does it (pixel centres, top-left
    /// fill rule), `shade` giving the source colour at a pixel from the
    /// interpolated uv and `blend` writing it.
    fn triangle(&mut self, p: [Vec2; 3], uv: [Vec2; 3], shade: &dyn Fn(Vec2) -> [f32; 4], pma: bool) {
        let (w, h) = (R15_ATLAS_W as i32, R15_ATLAS_H as i32);
        let area = (p[1] - p[0]).perp_dot(p[2] - p[0]);
        if area == 0.0 {
            return;
        }
        // Counter-clockwise either way: flip to a positive area.
        let (p, uv) = if area < 0.0 { ([p[0], p[2], p[1]], [uv[0], uv[2], uv[1]]) } else { (p, uv) };
        let area = area.abs();
        let min = p[0].min(p[1]).min(p[2]);
        let max = p[0].max(p[1]).max(p[2]);
        let x0 = (min.x - 0.5).ceil().max(0.0) as i32;
        let y0 = (min.y - 0.5).ceil().max(0.0) as i32;
        let x1 = ((max.x - 0.5).floor() as i32).min(w - 1);
        let y1 = ((max.y - 0.5).floor() as i32).min(h - 1);
        // Top-left rule: with rows down and a positive perp-dot area the
        // winding is clockwise on screen, so a top edge runs +x and a left
        // edge runs −y; pixels exactly on those edges are the triangle's.
        let owns = |a: Vec2, b: Vec2| {
            let e = b - a;
            (e.y == 0.0 && e.x > 0.0) || e.y < 0.0
        };
        let edges = [(p[1], p[2], owns(p[1], p[2])), (p[2], p[0], owns(p[2], p[0])), (p[0], p[1], owns(p[0], p[1]))];
        for y in y0..=y1.max(y0 - 1) {
            for x in x0..=x1.max(x0 - 1) {
                let c = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let mut l = [0f32; 3];
                let mut inside = true;
                for (k, (a, b, own)) in edges.iter().enumerate() {
                    let e = (*b - *a).perp_dot(c - *a);
                    if e < 0.0 || (e == 0.0 && !own) {
                        inside = false;
                        break;
                    }
                    l[k] = e / area;
                }
                if !inside {
                    continue;
                }
                let t = uv[0] * l[0] + uv[1] * l[1] + uv[2] * l[2];
                let s = shade(t);
                let o = ((y * w + x) * 4) as usize;
                let d = &mut self.px[o..o + 4];
                for k in 0..4 {
                    let dst = d[k] as f32 / 255.0;
                    let v = if pma { s[k] + dst * (1.0 - s[3]) } else { s[k] };
                    d[k] = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
}

/// Bilinear, clamped to the edge, at mip 0 (TexComp's LOD bias −10), the
/// image's straight RGBA in 0..1.
fn sample_bilinear(im: &Rgba, uv: Vec2) -> [f32; 4] {
    let (w, h) = (im.width.max(1) as i64, im.height.max(1) as i64);
    let x = uv.x * w as f32 - 0.5;
    let y = uv.y * h as f32 - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |xi: i64, yi: i64| {
        let (xi, yi) = (xi.clamp(0, w - 1), yi.clamp(0, h - 1));
        let o = ((yi * w + xi) * 4) as usize;
        let p = im.pixels.get(o..o + 4).unwrap_or(&[0, 0, 0, 0]);
        [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
    };
    let (x0, y0) = (x0 as i64, y0 as i64);
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
    let mut out = [0f32; 4];
    for k in 0..4 {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bot = c[k] + (d[k] - c[k]) * fx;
        out[k] = (top + (bot - top) * fy) / 255.0;
    }
    out
}

/// Composites an R15 character's clothing atlas as Studio does: the five
/// cells filled with their body colours, then Pants, then Shirt through the
/// R15 composit meshes. None when Studio's composit meshes aren't installed.
pub fn r15_composite(look: &R15Look, shirt: Option<&Rgba>, pants: Option<&Rgba>) -> Option<Rgba> {
    let meshes = composit_meshes()?;
    let (w, h) = (R15_ATLAS_W, R15_ATLAS_H);
    let mut t = Target { px: vec![0; (w * h * 4) as usize] };
    // Body colours: CompositQuad (0..1024, uv 0..1) scaled to the cell,
    // replace (Studio, TexCompFS with a white texture × (colour, 1)).
    let cells: [[f32; 4]; 5] = [
        [0.0, 0.0, 388.0, 272.0],
        [388.0, 0.0, 264.0, 284.0],
        [652.0, 0.0, 264.0, 284.0],
        [388.0, 284.0, 264.0, 284.0],
        [652.0, 284.0, 264.0, 284.0],
    ];
    for (cell, col) in cells.iter().zip(look.cell_colors) {
        let c = [col[0] as f32 / 255.0, col[1] as f32 / 255.0, col[2] as f32 / 255.0, 1.0];
        let [x, y, cw, ch] = *cell;
        let q = [Vec2::new(x, y), Vec2::new(x + cw, y), Vec2::new(x + cw, y + ch), Vec2::new(x, y + ch)];
        let shade = move |_: Vec2| c;
        t.triangle([q[0], q[1], q[2]], [Vec2::ZERO; 3], &shade, false);
        t.triangle([q[0], q[2], q[3]], [Vec2::ZERO; 3], &shade, false);
    }
    // A clothing layer: mesh pixels (y up) at a GL offset, so atlas row
    // = 568 − (offset y + mesh y); TexCompPMAFS: (rgb·a·colour, a), over.
    let mut layer = |mesh: &(Vec<Vec3>, Vec<Vec2>), off: Vec2, im: &Rgba, col: [f32; 3]| {
        let shade = |uv: Vec2| {
            let s = sample_bilinear(im, uv);
            [s[0] * s[3] * col[0], s[1] * s[3] * col[1], s[2] * s[3] * col[2], s[3]]
        };
        for (tri, tuv) in mesh.0.chunks_exact(3).zip(mesh.1.chunks_exact(3)) {
            let p = |v: Vec3| Vec2::new(off.x + v.x, h as f32 - (off.y + v.y));
            t.triangle([p(tri[0]), p(tri[1]), p(tri[2])], [tuv[0], tuv[1], tuv[2]], &shade, true);
        }
    };
    if let Some(im) = pants {
        layer(&meshes.torso, Vec2::new(0.0, 296.0), im, look.pants_color);
        layer(&meshes.right, Vec2::new(652.0, 0.0), im, look.pants_color);
        layer(&meshes.left, Vec2::new(388.0, 0.0), im, look.pants_color);
    }
    if let Some(im) = shirt {
        layer(&meshes.torso, Vec2::new(0.0, 296.0), im, look.shirt_color);
        layer(&meshes.right, Vec2::new(652.0, 284.0), im, look.shirt_color);
        layer(&meshes.left, Vec2::new(388.0, 284.0), im, look.shirt_color);
    }
    Some(Rgba { width: w, height: h, pixels: t.px })
}

/// Shirt over pants (alpha "over"), for torso parts.
pub fn composite_over(under: Option<&Rgba>, over: Option<&Rgba>) -> Option<Rgba> {
    match (under, over) {
        (None, None) => None,
        (Some(u), None) => Some(u.clone()),
        (None, Some(o)) => Some(o.clone()),
        (Some(u), Some(o)) => {
            let (w, h) = (o.width, o.height);
            let mut out = o.clone();
            for y in 0..h {
                for x in 0..w {
                    // Sample the under-image at the same relative position.
                    let ux = (x as u64 * u.width as u64 / w.max(1) as u64) as u32;
                    let uy = (y as u64 * u.height as u64 / h.max(1) as u64) as u32;
                    let ui = ((uy * u.width + ux) * 4) as usize;
                    let oi = ((y * w + x) * 4) as usize;
                    let (Some(us), Some(os)) =
                        (u.pixels.get(ui..ui + 4), out.pixels.get(oi..oi + 4))
                    else {
                        continue;
                    };
                    let (us, os) = ([us[0], us[1], us[2], us[3]], [os[0], os[1], os[2], os[3]]);
                    let oa = os[3] as f32 / 255.0;
                    let ua = us[3] as f32 / 255.0;
                    let a = oa + ua * (1.0 - oa);
                    let mut px = [0u8; 4];
                    for c in 0..3 {
                        let v = if a > 0.0 {
                            (os[c] as f32 * oa + us[c] as f32 * ua * (1.0 - oa)) / a
                        } else {
                            0.0
                        };
                        px[c] = v.round().clamp(0.0, 255.0) as u8;
                    }
                    px[3] = (a * 255.0).round() as u8;
                    out.pixels[oi..oi + 4].copy_from_slice(&px);
                }
            }
            Some(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rate_limited_batch_falls_back_and_stays_off() {
        let gate = BatchGate::new();
        let batcher = LocationBatcher::new();
        let a = AssetRef { id: 42, version: None };
        let calls = std::cell::Cell::new(0);
        let limited = |_: &[(u64, Option<u64>)]| {
            calls.set(calls.get() + 1);
            Err(AssetDownloadError::Transient {
                status: 429,
                retry_after: None,
                error: rustudio_account::Error::new("asset 42: asset batch returned HTTP 429"),
            })
        };
        // a 429 is a fall-back to single-asset delivery, not a failure
        assert!(matches!(batch_location(&gate, &batcher, a, limited), Ok(None)));
        assert_eq!(calls.get(), 1, "one batch POST, no retries pausing every download");
        // and the endpoint is not asked again during the cooldown
        assert!(matches!(batch_location(&gate, &batcher, a, limited), Ok(None)));
        assert_eq!(calls.get(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn batch_location_keeps_refusals_and_locations() {
        let gate = BatchGate::new();
        let batcher = LocationBatcher::new();
        let a = AssetRef { id: 7, version: None };
        let ok = batch_location(&gate, &batcher, a, |items: &[(u64, Option<u64>)]| {
            Ok(items.iter().map(|_| Ok("https://cdn/7".to_string())).collect())
        });
        assert_eq!(ok.unwrap().as_deref(), Some("https://cdn/7"));
        let refused = batch_location(&gate, &batcher, a, |items: &[(u64, Option<u64>)]| {
            Ok(items
                .iter()
                .map(|_| Err(AssetDownloadError::Refused(rustudio_account::Error::new("private"))))
                .collect())
        });
        assert!(matches!(refused, Err(AssetDownloadError::Refused(_))));
        // a server error falls back without closing the gate
        let flaky = batch_location(&gate, &batcher, a, |_: &[(u64, Option<u64>)]| {
            Err(AssetDownloadError::Transient {
                status: 503,
                retry_after: None,
                error: rustudio_account::Error::new("503"),
            })
        });
        assert!(matches!(flaky, Ok(None)));
        assert!(gate.open());
    }

    fn texture_wrapper(uri: &str) -> Arc<Vec<u8>> {
        Arc::new(format!(r#"<roblox version="4"><Item class="Decal" referent="RBX0"><Properties><string name="Name">Decal</string><Content name="Texture"><url>{uri}</url></Content></Properties></Item></roblox>"#).into_bytes())
    }

    fn texture_test_png() -> Arc<Vec<u8>> {
        use image::ImageEncoder;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[10, 20, 30, 255], 1, 1, image::ExtendedColorType::Rgba8).unwrap();
        Arc::new(png)
    }

    #[test]
    fn texture_resolver_decodes_image_from_decal() {
        let wrapper = texture_wrapper("rbxassetid://90000001002");
        let png = texture_test_png();
        // Reproduce the original failure, then run the new resolver.
        assert!(texture::decode(&wrapper).unwrap_err().contains("3c 72 6f 62"));
        let mut resolver = TextureResolver::default();
        let mut calls = Vec::new();
        let bytes = resolver.resolve("rbxassetid://90000001001", |id| {
            calls.push(id.to_string());
            match id {
                "rbxassetid://90000001001" => Fetch::Ready(wrapper.clone()),
                "rbxassetid://90000001002" => Fetch::Ready(png.clone()),
                _ => panic!("unexpected asset {id}"),
            }
        }).unwrap().unwrap();
        assert_eq!(calls, ["rbxassetid://90000001001", "rbxassetid://90000001002"]);
        assert_eq!(texture::decode(&bytes).unwrap().pixels, [10, 20, 30, 255]);
        assert!(texture_xml(&wrapper)); // original XML was not overwritten
    }

    #[test]
    fn texture_resolver_direct_image_and_pending_alias() {
        let png = texture_test_png();
        let mut resolver = TextureResolver::default();
        let bytes = resolver.resolve("rbxassetid://90000001003", |_| Fetch::Ready(png.clone())).unwrap().unwrap();
        assert!(Arc::ptr_eq(&bytes, &png));
        let wrapper = texture_wrapper("rbxassetid://90000001005");
        assert!(resolver.resolve("rbxassetid://90000001004", |id| {
            if id.ends_with("1004") { Fetch::Ready(wrapper.clone()) } else { Fetch::Pending }
        }).unwrap().is_none());
        let bytes = resolver.resolve("rbxassetid://90000001004", |id| {
            assert_eq!(id, "rbxassetid://90000001005");
            Fetch::Ready(png.clone())
        }).unwrap().unwrap();
        assert!(Arc::ptr_eq(&bytes, &png));
    }

    #[test]
    fn texture_resolver_rejects_cycles_nested_and_unsafe_targets() {
        let mut resolver = TextureResolver::default();
        let cycle = texture_wrapper("rbxassetid://90000001006?version=1");
        assert_eq!(resolver.resolve("rbxassetid://90000001006", |_| Fetch::Ready(cycle.clone())).unwrap_err(), TextureResolveError::CircularReference);
        let wrapper = texture_wrapper("rbxassetid://90000001008");
        assert_eq!(resolver.resolve("rbxassetid://90000001007", |_| Fetch::Ready(wrapper.clone())).unwrap_err(), TextureResolveError::NestedWrapper);
        for uri in ["file:///etc/passwd", "https://example.org/roblox.com?id=1", "rbxthumb://type=Asset", "rbxassetid://123garbage"] {
            assert!(decal_image_ref(uri).is_none());
        }
        let unsafe_xml = texture_wrapper("file:///etc/passwd");
        assert!(matches!(resolver.resolve("rbxassetid://90000001009", |_| Fetch::Ready(unsafe_xml.clone())), Err(TextureResolveError::InvalidWrapper(_))));
    }

    #[test]
    fn texture_resolver_does_not_substitute_thumbnails_on_failure() {
        let mut resolver = TextureResolver::default();
        let wrapper = texture_wrapper("rbxassetid://90000001011");
        let mut calls = 0;
        let result = resolver.resolve("rbxassetid://90000001010", |id| {
            calls += 1;
            if id.ends_with("1010") { Fetch::Ready(wrapper.clone()) }
            else { Fetch::Unavailable("HTTP 403".into()) }
        });
        assert_eq!(result.unwrap_err(), TextureResolveError::Refused("HTTP 403".into()));
        assert_eq!(calls, 2);
    }

    #[test]
    fn rbxasset_case_insensitive_and_retry_epoch() {
        // Mixed-case rbxasset:// scheme and asset path resolve via case-insensitive fallback.
        assert_eq!(strip_rbxasset_prefix("RBXASSET://Textures/foo.png"), Some("Textures/foo.png"));
        assert_eq!(strip_rbxasset_prefix("rbxasset://textures/foo.png"), Some("textures/foo.png"));
        assert!(asset_ref("RBXASSET://Textures/foo.png").is_none());

        let tmp = std::env::temp_dir().join(format!("rustudio_test_ci_{}", std::process::id()));
        let sub = tmp.join("textures").join("tools");
        let _ = std::fs::create_dir_all(&sub);
        let file = sub.join("Hammer.png");
        std::fs::write(&file, b"png").unwrap();
        // On a case-insensitive filesystem (Windows, macOS) the queried
        // spelling already exists and comes back as is; elsewhere the walk
        // returns the stored spelling. Either way it is that same file.
        let found = resolve_case_insensitive(&tmp, "Textures/Tools/hammer.PNG").unwrap();
        assert_eq!(std::fs::read(&found).unwrap(), b"png");
        if !tmp.join("Textures").exists() {
            assert_eq!(found, file);
        }
        let _ = std::fs::remove_dir_all(&tmp);

        // retry_ids bumps retry_epoch so UI caches drop stale Img::Failed entries.
        let mut store = AssetStore::default();
        store.failed.insert(asset_ref("rbxassetid://12345").unwrap(), "HTTP 500".into());
        let e0 = store.retry_epoch();
        assert!(store.retry_ids(&[12345]));
        assert!(store.retry_epoch() > e0);
    }

    #[test]
    fn texture_resolver_poll_notifies_original_uri() {
        let mut store = AssetStore::default();
        let a = AssetRef { id: 90000001012, version: None };
        let b = AssetRef { id: 90000001013, version: None };
        store.texture_resolver.aliases.insert(a, b);
        store.early.push((b, Ok(())));
        let done = store.poll();
        assert!(done.contains(&a));
        assert!(done.contains(&b));
    }


    #[test]
    fn texture_resolver_store_pending_then_ready() {
        let mut store = AssetStore::default();
        let source = AssetRef { id: 90000001021, version: None };
        let target = AssetRef { id: 90000001022, version: None };
        let uri = texture_asset_uri(source);
        let xml = texture_wrapper(&texture_asset_uri(target));
        store.memory.insert(source, xml.clone());
        store.pending.insert(target);
        let mut cache = TextureCache::default();
        assert!(matches!(store.texture_content(&uri, None), Fetch::Pending));
        assert!(!cache.can_progress(&uri, &store));
        assert!(cache.fetch_pixels(&uri, None, &mut store).is_none());
        store.memory.insert(target, texture_test_png());
        store.early.push((target, Ok(())));
        let done = store.poll();
        cache.retry(&done);
        assert!(done.contains(&source));
        assert!(cache.can_progress(&uri, &store));
        assert_eq!(cache.fetch_pixels(&uri, None, &mut store).unwrap().pixels, [10, 20, 30, 255]);
        assert!(matches!(store.content(&uri, None), Fetch::Ready(b) if Arc::ptr_eq(&b, &xml)));
    }

    #[test]
    fn texture_resolver_handles_legacy_url_and_bom() {
        let mut bytes = b"\xef\xbb\xbf  \n".to_vec();
        bytes.extend_from_slice(&texture_wrapper("http://www.roblox.com/asset?id=90000001023"));
        assert_eq!(decal_xml_image(&bytes).unwrap(), AssetRef { id: 90000001023, version: None });
        assert!(matches!(TextureResolver::default().resolve("rbxassetid://90000001024", |_| Fetch::Ready(Arc::new(b"not an image".to_vec()))), Err(TextureResolveError::UnsupportedFormat(_))));
    }

    #[test]
    fn texture_resolver_handles_binary_decal_and_assetdelivery_uri() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let d = dom.insert(
            root,
            InstanceBuilder::new("Decal")
                .with_property("Texture", rbx_dom_weak::types::ContentId::from("https://assetdelivery.roblox.com/v1/asset/?id=90000001099")),
        );
        let mut bin = Vec::new();
        rbx_binary::to_writer(&mut bin, &dom, &[d]).unwrap();
        assert!(bin.starts_with(b"<roblox!"));
        let png = texture_test_png();
        let mut resolver = TextureResolver::default();
        let got = resolver
            .resolve("rbxassetid://90000001098", |id| {
                if id.ends_with("1098") {
                    Fetch::Ready(Arc::new(bin.clone()))
                } else {
                    assert_eq!(id, "rbxassetid://90000001099");
                    Fetch::Ready(png.clone())
                }
            })
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&got, &png));
    }

    #[test]
    fn texture_resolver_handles_classic_clothing_wrappers() {
        let cases = [
            (
                "Shirt",
                "ShirtTemplate",
                90000001201u64,
                90000001202u64,
            ),
            (
                "Pants",
                "PantsTemplate",
                90000001203u64,
                90000001204u64,
            ),
            (
                "ShirtGraphic",
                "Graphic",
                90000001205u64,
                90000001206u64,
            ),
        ];
        let png = texture_test_png();
        for (class, prop, catalog_id, image_id) in cases {
            let xml = format!(
                r#"<roblox version="4"><Item class="{class}"><Properties><Content name="{prop}"><url>http://www.roblox.com/asset/?id={image_id}</url></Content></Properties></Item></roblox>"#
            )
            .into_bytes();
            assert_eq!(
                decal_xml_image(&xml).unwrap(),
                AssetRef { id: image_id, version: None },
                "failed for {class}.{prop}"
            );
            let mut resolver = TextureResolver::default();
            let got = resolver
                .resolve(&format!("rbxassetid://{catalog_id}"), |id| {
                    if id == format!("rbxassetid://{catalog_id}") {
                        Fetch::Ready(Arc::new(xml.clone()))
                    } else {
                        assert_eq!(id, format!("rbxassetid://{image_id}"));
                        Fetch::Ready(png.clone())
                    }
                })
                .unwrap()
                .unwrap();
            assert!(Arc::ptr_eq(&got, &png), "wrong image bytes for {class}.{prop}");
        }
    }

    #[test]
    fn retry_ids_clears_refusal_and_failed_texture() {
        let id = 90000001105u64;
        let a = AssetRef { id, version: None };
        let uri = texture_asset_uri(a);
        note_refused(id, "Asset is moderated");
        let mut store = AssetStore::default();
        store.failed.insert(a, "Asset is moderated".into());
        let mut cache = TextureCache::default();
        cache.entries.insert(uri.clone(), None);
        assert!(cache.failed(&uri));
        assert!(store.retry_ids(&[id]));
        assert!(cache.retry_ids(&[id]));
        assert!(refused(id).is_none());
        assert!(!store.failed.contains_key(&a));
        assert!(!cache.failed(&uri));
    }

    #[test]
    fn empty_cache_file_is_ignored_and_write_is_atomic() {
        let dir = std::env::temp_dir().join(format!("rustudio-cache-test-{}", std::process::id()));
        let path = dir.join("test_asset.bin");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(&path, b"").unwrap();
        assert!(read_cache_file(&path).is_none());
        write_cache_file(&path, b"hello").unwrap();
        assert_eq!(read_cache_file(&path).as_deref(), Some(&b"hello"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The unit box is centred on the mesh's bounds; their centre comes
    /// back so a CharacterMesh can sit by the mesh's own origin.
    #[test]
    fn loaded_mesh_keeps_its_bounds_centre() {
        let v1 = b"version 1.01\n1\n[0,1,0][0,0,1][0,0,0][2,1,0][0,0,1][1,0,0][0,3,1][0,0,1][0,1,0]";
        let (pos, _, _, extent, _, _, center) = load_mesh_projected(v1).unwrap();
        assert!((center - Vec3::new(1.0, 2.0, 0.5)).length() < 1e-5, "{center:?}");
        assert!((extent - Vec3::new(2.0, 2.0, 1.0)).length() < 1e-5, "{extent:?}");
        assert!((pos[0] - Vec3::new(-0.5, -0.5, -0.5)).length() < 1e-5, "{:?}", pos[0]);
    }

    fn transient(status: u16, retry_after: Option<&str>) -> AssetDownloadError {
        AssetDownloadError::Transient {
            status,
            retry_after: retry_after.map(|value| value.parse().unwrap()),
            error: rustudio_account::Error::new(format!("HTTP {status}")),
        }
    }

    #[test]
    fn download_retries_then_succeeds() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        let mut tries = 0;
        let result = downloads.retry(|| {
            tries += 1;
            match tries {
                1 => Err(transient(502, None)),
                2 => Err(transient(503, None)),
                _ => Ok(vec![42]),
            }
        });
        assert_eq!(result.unwrap(), vec![42]);
        assert_eq!(tries, 3);
    }

    #[test]
    fn download_gives_up_after_last_try() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        let mut tries = 0;
        let result = downloads.retry(|| {
            tries += 1;
            Err(transient(503, None))
        });
        assert!(matches!(
            result,
            Err(AssetDownloadError::Transient { status: 503, .. })
        ));
        assert_eq!(tries, ASSET_BACKOFF.len() + 1);
    }

    #[test]
    fn download_retry_after_pauses_the_whole_queue() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        std::thread::scope(|scope| {
            let (send, receive) = channel();
            let downloads = &downloads;
            let retry = scope.spawn(move || {
                let mut tries = 0;
                let mut pause_started = None;
                downloads
                    .retry(|| {
                        tries += 1;
                        if tries <= ASSET_BACKOFF.len() {
                            return Err(transient(429, None));
                        }
                        pause_started = Some(Instant::now());
                        Err(transient(429, Some("1")))
                    })
                    .unwrap_err();
                // The terminal 429 must still pause an unrelated download.
                send.send(pause_started.unwrap()).unwrap();
            });
            let start = receive.recv_timeout(Duration::from_secs(5)).unwrap();
            downloads
                .retry(|| {
                    assert!(start.elapsed() >= Duration::from_secs(1));
                    Ok(vec![])
                })
                .unwrap();
            retry.join().unwrap();
        });
    }

    #[test]
    fn download_retry_honors_retry_after_and_clamps_it() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        let start = Instant::now();
        let mut tries = 0;
        downloads
            .retry(|| {
                tries += 1;
                if tries == 1 {
                    return Err(transient(503, Some("1")));
                }
                assert!(start.elapsed() >= Duration::from_secs(1));
                Ok(vec![])
            })
            .unwrap();
        assert_eq!(tries, 2);
        assert_eq!(
            retry_after_delay("120", SystemTime::UNIX_EPOCH),
            Some(MAX_RETRY_AFTER)
        );
        assert_eq!(
            retry_after_delay("Thu, 01 Jan 1970 00:00:02 GMT", SystemTime::UNIX_EPOCH),
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn editor_download_does_not_fall_back_after_a_transient_failure() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        for status in [429, 502, 503] {
            let mut tries = 0;
            let error = downloads
                .editor_download(
                    None,
                    Some(|| {
                        tries += 1;
                        Err(transient(status, None))
                    }),
                    || panic!("transient failure must not use public delivery"),
                )
                .unwrap_err();
            assert_eq!(error.to_string(), format!("HTTP {status}"));
            assert_eq!(tries, ASSET_BACKOFF.len() + 1);
        }
    }

    #[test]
    fn editor_download_falls_back_on_auth_refusal_only_for_unversioned_assets() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        let auth = || Err(rustudio_account::Error::new("Authentication required").into());
        assert_eq!(
            downloads
                .editor_download(None, Some(auth), || Ok(vec![42]))
                .unwrap(),
            vec![42]
        );
        assert_eq!(
            downloads
                .editor_download(Some(3), Some(auth), || panic!(
                    "versioned asset used public delivery"
                ))
                .unwrap_err()
                .to_string(),
            "Authentication required"
        );
    }

    #[test]
    fn needed_downloads_go_before_preloads_which_keep_slots_free() {
        let scheduler = Scheduler {
            state: Mutex::new(Queues::default()),
            changed: Condvar::new(),
        };
        let order = Arc::new(Mutex::new(Vec::new()));
        let note = |what: &'static str| {
            let order = order.clone();
            Box::new(move || order.lock().unwrap().push(what)) as DownloadJob
        };
        for _ in 0..MAX_PRELOAD_DOWNLOADS + 1 {
            scheduler.push(Priority::Preload, note("preload"));
        }
        scheduler.push(Priority::Needed, note("needed"));
        assert_eq!(scheduler.queued(), (1, MAX_PRELOAD_DOWNLOADS + 1));
        let (job, priority) = scheduler.next();
        assert_eq!(priority, Priority::Needed);
        job();
        assert_eq!(*order.lock().unwrap(), ["needed"]);
        // Preloads take at most MAX_PRELOAD_DOWNLOADS slots while running.
        for _ in 0..MAX_PRELOAD_DOWNLOADS {
            let (job, priority) = scheduler.next();
            assert_eq!(priority, Priority::Preload);
            job();
        }
        std::thread::scope(|scope| {
            let (send, receive) = channel();
            let scheduler = &scheduler;
            scope.spawn(move || {
                let (job, priority) = scheduler.next();
                job();
                send.send(priority).unwrap();
            });
            assert!(
                receive.recv_timeout(Duration::from_millis(200)).is_err(),
                "a fifth preload started while four were running"
            );
            // A needed download still goes through at once.
            scheduler.push(Priority::Needed, note("needed-late"));
            let (job, priority) = scheduler.next();
            assert_eq!(priority, Priority::Needed);
            job();
            scheduler.finished(Priority::Preload);
            assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), Priority::Preload);
        });
        assert_eq!(order.lock().unwrap().len(), MAX_PRELOAD_DOWNLOADS + 3);
    }

    /// Until a second asker holds the in-flight slot (the map's, the
    /// downloader's and its publisher's references, plus one).
    fn wait_for_waiter(a: AssetRef) {
        let t0 = Instant::now();
        loop {
            let waiting = INFLIGHT.lock().unwrap().get(&a).map(Arc::strong_count).unwrap_or(0) >= 4;
            if waiting || t0.elapsed() > Duration::from_secs(5) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn one_download_serves_every_asker_of_an_asset() {
        let a = AssetRef { id: 7_000_000_001, version: Some(1) };
        let downloads = std::sync::atomic::AtomicUsize::new(0);
        let gate = (Mutex::new(false), Condvar::new());
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                download_shared(a, || {
                    downloads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _open = gate.1.wait_while(gate.0.lock().unwrap(), |open| !*open).unwrap();
                    Ok(vec![1, 2, 3])
                })
            });
            // The second asker arrives while the first downloads.
            while !INFLIGHT.lock().unwrap().contains_key(&a) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let second = scope.spawn(|| download_shared(a, || panic!("downloaded twice")));
            wait_for_waiter(a);
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
            assert_eq!(*first.join().unwrap().unwrap(), vec![1, 2, 3]);
            assert_eq!(*second.join().unwrap().unwrap(), vec![1, 2, 3]);
        });
        assert_eq!(downloads.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!INFLIGHT.lock().unwrap().contains_key(&a));
        // A download that panics still answers its waiters.
        let b = AssetRef { id: 7_000_000_002, version: Some(1) };
        let gate = (Mutex::new(false), Condvar::new());
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                std::panic::catch_unwind(|| {
                    download_shared(b, || {
                        let _open = gate.1.wait_while(gate.0.lock().unwrap(), |open| !*open).unwrap();
                        panic!("boom")
                    })
                })
                .unwrap_err()
            });
            while !INFLIGHT.lock().unwrap().contains_key(&b) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let second = scope.spawn(|| download_shared(b, || Ok(vec![])));
            wait_for_waiter(b);
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
            first.join().unwrap();
            assert_eq!(second.join().unwrap().unwrap_err(), "download did not finish");
        });
    }

    #[test]
    fn refusals_are_remembered_until_a_session_arrives() {
        let id = 7_000_000_003;
        assert_eq!(refused(id), None);
        let refusal = AssetDownloadError::Refused(rustudio_account::Error::new(
            "asset 7000000003: public asset delivery: Authentication required to access Asset.",
        ));
        assert_eq!(
            download_error(id, refusal),
            "asset 7000000003: public asset delivery: Authentication required to access Asset."
        );
        assert!(refused(id).is_some());
        // Other failures (the link was down) are asked again.
        download_error(7_000_000_004, AssetDownloadError::Other(rustudio_account::Error::new("io")));
        assert_eq!(refused(7_000_000_004), None);
        download_error(7_000_000_005, transient(429, None));
        assert_eq!(refused(7_000_000_005), None);
        forget_refusals();
        assert_eq!(refused(id), None);
    }

    #[test]
    fn preloads_wait_while_the_preload_slots_are_busy() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        for _ in 0..MAX_PRELOAD_DOWNLOADS {
            let gate = gate.clone();
            schedule(Priority::Preload, move || {
                let _open = gate.1.wait_while(gate.0.lock().unwrap(), |open| !*open).unwrap();
            });
        }
        let id = "rbxtemp://rustudio/preload-slots-test";
        register_generated(id, vec![1]);
        let done = Arc::new(Mutex::new(None));
        preload_content(id, done.clone());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(*done.lock().unwrap(), None, "a preload ran on a busy slot: {:?}", SCHEDULER.queued());
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let t0 = Instant::now();
        while done.lock().unwrap().is_none() && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*done.lock().unwrap(), Some(true));
        unregister_generated(id);
    }

    #[test]
    fn preload_content_answers_every_asker_through_the_workers() {
        let id = "rbxtemp://rustudio/preload-content-test";
        register_generated(id, vec![9; 16]);
        let first = Arc::new(Mutex::new(None));
        let second = Arc::new(Mutex::new(None));
        preload_content(id, first.clone());
        preload_content(id, second.clone());
        let t0 = Instant::now();
        while (first.lock().unwrap().is_none() || second.lock().unwrap().is_none())
            && t0.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*first.lock().unwrap(), Some(true));
        assert_eq!(*second.lock().unwrap(), Some(true));
        assert_eq!(content_fetch_status(id), 2);
        unregister_generated(id);
        let missing = Arc::new(Mutex::new(None));
        preload_content("rbxtemp://rustudio/preload-content-missing", missing.clone());
        let t0 = Instant::now();
        while missing.lock().unwrap().is_none() && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*missing.lock().unwrap(), Some(false));
    }

    #[test]
    fn download_concurrency_is_capped_across_callers() {
        let downloads = AssetDownloads::new([Duration::ZERO; ASSET_BACKOFF.len()]);
        let (entered_tx, entered_rx) = channel();
        let release = (Mutex::new(false), Condvar::new());
        let active = std::sync::atomic::AtomicUsize::new(0);
        let peak = std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::Relaxed;

        std::thread::scope(|scope| {
            for index in 0..2 * MAX_ASSET_DOWNLOADS {
                let download = || {
                    let count = active.fetch_add(1, Relaxed) + 1;
                    peak.fetch_max(count, Relaxed);
                    entered_tx.send(()).unwrap();
                    let _released = release
                        .1
                        .wait_while(release.0.lock().unwrap(), |released| !*released)
                        .unwrap();
                    active.fetch_sub(1, Relaxed);
                    Ok(vec![])
                };
                let downloads = &downloads;
                scope.spawn(move || {
                    if index % 2 == 0 {
                        downloads
                            .editor_download(None, Some(download), || unreachable!())
                            .unwrap();
                    } else {
                        downloads.retry(download).unwrap();
                    }
                });
            }

            let filled = (0..MAX_ASSET_DOWNLOADS)
                .all(|_| entered_rx.recv_timeout(Duration::from_secs(5)).is_ok());
            let exceeded = filled && entered_rx.recv_timeout(Duration::from_millis(50)).is_ok();
            *release.0.lock().unwrap() = true;
            release.1.notify_all();
            assert!(filled, "cap was never reached");
            assert!(
                !exceeded,
                "another caller started while all permits were held"
            );
        });
        assert_eq!(peak.load(Relaxed), MAX_ASSET_DOWNLOADS);
        assert_eq!(entered_rx.try_iter().count(), MAX_ASSET_DOWNLOADS);
    }

    #[test]
    fn abandoned_decode_results_expire_but_recent_results_survive() {
        let mut cache = TextureCache::default();
        let (tx, rx) = std::sync::mpsc::channel();
        cache.decode_chan = Some((tx.clone(), rx));
        cache.decoding.insert("old-area".into());
        tx.send(("old-area".into(), Err("fixture".into()))).unwrap();
        assert!(cache.poll_decoded());
        assert!(!cache.decoding());
        for _ in 0..3 {
            cache.poll_decoded();
            assert!(cache.decoded.contains_key("old-area"));
        }
        tx.send(("new-area".into(), Err("fixture".into()))).unwrap();
        cache.poll_decoded();
        assert!(!cache.decoded.contains_key("old-area"));
        assert!(cache.decoded.contains_key("new-area"));
        assert!(!cache.entries.contains_key("old-area"));
        // Expiration also runs when there are no new completions.
        for _ in 0..4 {
            cache.poll_decoded();
        }
        assert!(cache.decoded.is_empty());
    }

    #[test]
    fn upload_deferred_results_do_not_expire_while_requested() {
        if sync_decode() { return; }
        let mut cache = TextureCache::default();
        let mut store = AssetStore::default();
        cache.decoded.insert("rbxassetid://987654321".into(), (Err("fixture".into()), 0));
        for _ in 0..10 {
            cache.poll_decoded();
            cache.upload_ms = UPLOAD_BUDGET_MS + 1.0;
            assert!(cache.image("rbxassetid://987654321", None, &mut store, &mut |_, _| panic!("over budget")).is_none());
            assert!(cache.decoded.contains_key("rbxassetid://987654321"));
        }
        cache.poll_decoded();
        cache.image("rbxassetid://987654321", None, &mut store, &mut |_, _| panic!("failed decode"));
        assert!(cache.decoded.is_empty());
        assert!(cache.failed("rbxassetid://987654321"));
    }

    #[test]
    fn collect_document_asset_refs_prioritizes_workspace_and_deduplicates() {
        use rbx_dom_weak::{InstanceBuilder, types::{ContentId, Variant}};
        let mut doc = crate::doc::Document::new_place();
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        let rs = doc.find_child(doc.dom.root_ref(), "ReplicatedStorage").unwrap();

        let _mp = doc.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("HeroMesh")
                .with_property("MeshId", Variant::ContentId(ContentId::from("rbxassetid://111111")))
                .with_property("TextureID", Variant::ContentId(ContentId::from("rbxassetid://222222"))),
        );
        let _decal = doc.insert(
            rs,
            InstanceBuilder::new("Decal")
                .with_name("StoredDecal")
                .with_property("Texture", Variant::ContentId(ContentId::from("rbxassetid://333333"))),
        );
        let _dup = doc.insert(
            rs,
            InstanceBuilder::new("Decal")
                .with_name("DupDecal")
                .with_property("Texture", Variant::ContentId(ContentId::from("rbxassetid://111111"))),
        );

        let refs = collect_document_asset_refs(&doc);
        let ids: Vec<u64> = refs.iter().map(|a| a.id).collect();
        assert_eq!(ids.iter().filter(|&&id| id == 111111).count(), 1);
        assert!(ids.contains(&222222));
        assert!(ids.contains(&333333));
        let pos_ws = ids.iter().position(|&id| id == 111111).unwrap();
        let pos_rs = ids.iter().position(|&id| id == 333333).unwrap();
        assert!(pos_ws < pos_rs, "Workspace assets should precede ReplicatedStorage: {ids:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn location_cache_stores_returns_and_evicts() {
        let cache = LocationCache::new();
        let key = LocationKey {
            asset: AssetRef { id: 424242, version: None },
            authed: true,
            place_context: 99,
        };
        assert!(!cache.contains_fresh(key));
        cache.insert(key, "https://tr.rbxcdn.com/test".into());
        assert!(cache.contains_fresh(key));
        assert_eq!(cache.get(key).as_deref(), Some("https://tr.rbxcdn.com/test"));
        cache.remove(key);
        assert!(cache.get(key).is_none());
    }

    #[test]
    fn inflight_decode_cap_prioritizes_ready_results() {
        let mut cache = TextureCache::default();
        let store = AssetStore::default();
        for i in 0..MAX_INFLIGHT_DECODES {
            cache.decoded.insert(format!("rbxassetid://100{i}"), (Err("fixture".into()), 0));
        }
        // Already-decoded ids can still progress so the queue drains.
        assert!(cache.can_progress("rbxassetid://1000", &store));
        // Unstarted ids wait until an inflight/decoded slot frees up.
        assert!(!cache.can_progress("rbxassetid://999999", &store));
        cache.decoded.remove("rbxassetid://1000");
        assert!(cache.can_progress("rbxassetid://999999", &store));
    }

    /// A part waiting on its mesh is left alone while the mesh downloads or
    /// parses; the parse lays the corners out for the GPU on the workers, so
    /// the upload gets them ready-made.
    #[test]
    fn a_mesh_waiting_on_its_download_or_parse_cannot_progress() {
        let a = AssetRef { id: 90000001201, version: None };
        let uri = format!("rbxassetid://{}", a.id);
        let mut store = AssetStore::default();
        let mut meshes = MeshCache::default();
        store.pending.insert(a);
        assert!(!meshes.can_progress(&uri, &store));
        store.pending.remove(&a);
        let v1 = b"version 1.01\n1\n[0,1,0][0,0,1][0,0,0][2,1,0][0,0,1][1,0,0][0,3,1][0,0,1][0,1,0]";
        store.memory.insert(a, Arc::new(v1.to_vec()));
        assert!(meshes.can_progress(&uri, &store));
        let mut uploaded: Vec<crate::vertex::Prepared> = Vec::new();
        let mut upload = |p: &crate::vertex::Prepared| {
            uploaded.push(p.clone());
            7
        };
        let mut got = meshes.get(&uri, None, &mut store, &mut upload);
        if !sync_decode() {
            assert!(got.is_none());
            assert!(!meshes.can_progress(&uri, &store), "parsing: nothing to do yet");
            let t0 = std::time::Instant::now();
            while !meshes.can_progress(&uri, &store) && t0.elapsed().as_secs() < 10 {
                meshes.poll();
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(meshes.can_progress(&uri, &store), "parsed: ready to upload");
            got = meshes.get(&uri, None, &mut store, &mut upload);
        }
        assert_eq!(got.map(|m| m.index), Some(7));
        assert_eq!(uploaded.len(), 1);
        assert_eq!(uploaded[0].count, 3);
        assert_eq!(uploaded[0].corners.len(), 3, "a triangle stays a corner list");
        assert!(meshes.can_progress(&uri, &store));
    }

    #[test]
    fn upload_budget_parse() {
        assert_eq!(parse_upload_budget(None), UPLOAD_BUDGET_BYTES);
        assert_eq!(parse_upload_budget(Some("x")), UPLOAD_BUDGET_BYTES);
        assert_eq!(parse_upload_budget(Some("nan")), UPLOAD_BUDGET_BYTES);
        assert_eq!(parse_upload_budget(Some("0")), usize::MAX);
        assert_eq!(parse_upload_budget(Some("-3")), usize::MAX);
        assert_eq!(parse_upload_budget(Some(" 2 ")), 2 << 20);
        assert_eq!(parse_upload_budget(Some("1e-9")), 1);
    }

    #[test]
    fn rbxthumb_uris_become_batch_items_of_their_own_type_and_size() {
        let look = ThumbRequest::parse("rbxthumb://type=Look&id=4977126752321798286&w=300&h=450").unwrap();
        assert_eq!(look, ThumbRequest { kind: "Look".into(), id: 4977126752321798286, username: None, w: 300, h: 450 });
        assert_eq!(look.size(), "300x450");
        let body: serde_json::Value = serde_json::from_str(&look.body("300x450")).unwrap();
        assert_eq!(body[0]["type"], "Look");
        assert_eq!(body[0]["targetId"], 4977126752321798286u64);
        assert_eq!(body[0]["size"], "300x450");
        assert_eq!(body[0]["format"], "Png");
        let bundle = ThumbRequest::parse("rbxthumb://type=BundleThumbnail&id=192&w=150&h=150").unwrap();
        assert_eq!(bundle.key(), "BundleThumbnail_192_150x150");
        // A size the type isn't rendered at falls back to a standard square.
        assert_eq!(ThumbRequest::parse("rbxthumb://type=Asset&id=1&w=100&h=100").unwrap().fallback_size(), "150x150");
        assert_eq!(ThumbRequest::parse("rbxthumb://type=AvatarHeadShot&id=1&w=100&h=100").unwrap().fallback_size(), "100x100");
        assert!(ThumbRequest::parse("rbxthumb://type=Asset&w=150&h=150").is_err());
        assert!(ThumbRequest::parse("rbxthumb://id=5").is_err());

        // Legacy Roblox web thumbnail URLs (e.g. AlreadyPro Load Character Lite).
        let bust = ThumbRequest::parse(
            "https://www.roblox.com/bust-thumbnail/image?userId=24243319&width=420&height=420&format=png",
        )
        .unwrap();
        assert_eq!(bust, ThumbRequest { kind: "AvatarBust".into(), id: 24243319, username: None, w: 420, h: 420 });
        assert!(is_thumb_uri(
            "https://www.roblox.com/bust-thumbnail/image?userId=24243319&width=420&height=420&format=png"
        ));
        let head = ThumbRequest::parse(
            "https://roblox.com/headshot-thumbnail/image?userId=1&width=150&height=150&format=png",
        )
        .unwrap();
        assert_eq!(head.kind, "AvatarHeadShot");
        let ashx = ThumbRequest::parse(
            "http://www.roblox.com/Thumbs/Avatar.ashx?x=180&y=180&Format=Png&userId=156",
        )
        .unwrap();
        assert_eq!(ashx, ThumbRequest { kind: "Avatar".into(), id: 156, username: None, w: 180, h: 180 });
        let by_name = ThumbRequest::parse(
            "https://www.roblox.com/headshot-thumbnail/image?username=Builderman&width=150&height=150&format=png",
        )
        .unwrap();
        assert_eq!(by_name, ThumbRequest { kind: "AvatarHeadShot".into(), id: 0, username: Some("Builderman".into()), w: 150, h: 150 });
        assert!(!is_thumb_uri("https://evilroblox.com/bust-thumbnail/image?userId=1&width=420&height=420"));
    }

    #[test]
    fn thumbnail_batch_answers() {
        let completed = r#"{"data":[{"requestId":"0","errorCode":0,"errorMessage":"","targetId":192,"state":"Completed","imageUrl":"https://tr.rbxcdn.com/x/150/150/Avatar/Png/noFilter","version":"TN3"}]}"#;
        assert_eq!(thumb_answer(completed), ThumbAnswer::Image("https://tr.rbxcdn.com/x/150/150/Avatar/Png/noFilter".into()));
        // Blocked items carry Roblox's placeholder image.
        let blocked = r#"{"data":[{"requestId":"0","state":"Blocked","imageUrl":"https://tr.rbxcdn.com/blocked"}]}"#;
        assert_eq!(thumb_answer(blocked), ThumbAnswer::Image("https://tr.rbxcdn.com/blocked".into()));
        let pending = r#"{"data":[{"requestId":"0","state":"Pending","imageUrl":null}]}"#;
        assert_eq!(thumb_answer(pending), ThumbAnswer::Pending);
        let size = r#"{"data":[{"requestId":"a","errorCode":3,"errorMessage":"The requested size is invalid.","state":"Error","imageUrl":null}]}"#;
        assert_eq!(thumb_answer(size), ThumbAnswer::InvalidSize);
        let error = r#"{"data":[{"requestId":"a","errorCode":1,"errorMessage":"nope","state":"Error","imageUrl":null}]}"#;
        assert_eq!(thumb_answer(error), ThumbAnswer::Failed("thumbnail Error: nope".into()));
        assert!(matches!(thumb_answer(r#"{"data":[]}"#), ThumbAnswer::Failed(_)));
    }

    #[test]
    fn only_roblox_cdn_urls_are_web_content() {
        assert!(rbx_cdn_url("https://tr.rbxcdn.com/180DAY-966ee01eb6ac7dbbadc1dfb2c7973815/150/150/Image/Png/noFilter"));
        assert!(rbx_cdn_url("http://t0.rbxcdn.com/abc"));
        assert!(rbx_cdn_url("https://TR.RBXCDN.COM:443/abc"));
        assert!(!rbx_cdn_url("https://example.org/tr.rbxcdn.com/abc"));
        assert!(!rbx_cdn_url("https://rbxcdn.com.example.org/abc"));
        assert!(!rbx_cdn_url("https://evilrbxcdn.com/abc"));
        assert!(!rbx_cdn_url("https://tr.rbxcdn.com@example.org/abc"));
        assert!(!rbx_cdn_url("rbxassetid://5"));
    }

    #[test]
    fn asset_id_forms() {
        assert_eq!(
            asset_ref("rbxassetid://12345"),
            Some(AssetRef {
                id: 12345,
                version: None
            })
        );
        assert_eq!(
            asset_ref("http://www.roblox.com/asset/?id=987&version=3"),
            Some(AssetRef {
                id: 987,
                version: Some(3)
            })
        );
        assert_eq!(
            asset_ref("42"),
            Some(AssetRef {
                id: 42,
                version: None
            })
        );
        assert_eq!(asset_ref("rbxasset://fonts/x.mesh"), None);
        assert_eq!(
            asset_ref("http://www.roblox.com/asset/?id= 276090533"),
            Some(AssetRef { id: 276090533, version: None })
        );
    }

    #[test]
    fn legacy_content_maps_to_asset_ids() {
        // Studio's LegacyContentTable: these files left content/ long ago.
        // (Against an empty content folder: a Studio content download that
        // still ships one of them, as the Windows one does SwordTexture.png,
        // wins over the table.)
        let empty = std::env::temp_dir().join(format!("rustudio-legacy-empty-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&empty);
        let table = legacy_table(&empty);
        let id = |s: &str| legacy_lookup(&table, s.strip_prefix("rbxasset://").unwrap());
        assert_eq!(id("rbxasset://fonts/sword.mesh"), Some(12221720));
        assert_eq!(id("rbxasset://Fonts/Torso.mesh"), Some(12221758));
        assert_eq!(id("rbxasset://fonts//leftarm.mesh"), Some(12221505));
        assert_eq!(id("rbxasset://fonts//torso.mesh"), Some(12221758));
        assert_eq!(asset_ref("rbxasset://fonts//leftarm.mesh").map(|a| a.id), Some(12221505));
        assert_eq!(resolve("rbxasset://fonts//leftarm.mesh", None), None);
        assert_eq!(id("rbxasset://textures/SwordTexture.png"), Some(12224218));
        assert_eq!(id("rbxasset://textures/rocketlaunchertex.png"), Some(12224070));
        assert_eq!(id("rbxasset://fonts/clonewand.mesh"), Some(12221344));
        // Old .wav / .ogg sound names play the renamed .mp3's asset (Studio
        // 0.748: `rbxasset://sounds/swordlunge.wav` loads, TimeLength 0.7837 =
        // asset 911864442's length).
        assert_eq!(id("rbxasset://sounds/swordlunge.wav"), Some(911864442));
        assert_eq!(id("rbxasset://sounds/swordlunge.mp3"), Some(911864442));
        assert_eq!(id("rbxasset://sounds/Unsheath.WAV"), Some(911865819));
        assert_eq!(id("rbxasset://sounds/grass.ogg"), Some(911780223));
        assert_eq!(asset_ref("rbxasset://sounds/swordslash.wav").map(|a| a.id), Some(911865258));
        assert_eq!(id("rbxasset://sounds/nosuchsound.wav"), None);
        assert_eq!(id("rbxasset://textures/swordlunge.wav"), None);
        // A file the content folder has is not mapped.
        let _ = std::fs::create_dir_all(empty.join("fonts"));
        let _ = std::fs::write(empty.join("fonts/sword.mesh"), b"x");
        assert_eq!(legacy_lookup(&legacy_table(&empty), "fonts/sword.mesh"), None);
        let _ = std::fs::remove_dir_all(&empty);
        // Old models spell the query `?ID=`.
        assert_eq!(asset_ref("http://www.roblox.com/asset/?ID=94746105").map(|a| a.id), Some(94746105));
    }

    /// #16: while scripts run, a place's images and meshes come only from
    /// Roblox content (a local file rendered could be captured and read
    /// back), even when Edit already cached them; Roblox ids, the content
    /// folder and generated images still load, and Edit keeps local files.
    #[test]
    fn local_place_content_is_not_loaded_while_scripts_run() {
        let dir = std::env::temp_dir().join(format!("rustudio-play-content-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("private.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(1, 1, image::Rgba([12, 34, 56, 255])))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let bytes = png.into_inner();
        std::fs::write(&path, &bytes).unwrap();
        let locals = [format!("file://{}", path.display()), path.display().to_string(), "private.png".to_string()];
        let mut store = AssetStore::default();
        let mut textures = TextureCache::default();
        let mut up = |_: &Rgba, _: Option<u32>| 7u32;
        // Edit: local files render (and land in the texture cache).
        for id in &locals {
            assert!(matches!(store.content(id, Some(&dir)), Fetch::Ready(b) if *b == bytes), "{id}");
            // (decoded on the asset workers: Pending until it arrives)
            let mut loaded = None;
            for _ in 0..500 {
                loaded = textures.image(id, Some(&dir), &mut store, &mut up);
                if loaded.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                textures.poll_decoded();
            }
            assert!(loaded.is_some(), "{id}");
        }
        // Play: neither a fresh load nor the cache gives them.
        store.scripts_running = true;
        for id in &locals {
            assert!(matches!(store.content(id, Some(&dir)), Fetch::Unavailable(_)), "{id}");
            assert!(textures.image(id, Some(&dir), &mut store, &mut up).is_none(), "{id}");
            assert!(!store.allows(id), "{id}");
        }
        // Generated (capture) images and Roblox ids still do.
        let id = "rbxtemp://rustudio/test-play-content.png";
        register_generated(id, bytes.clone());
        let fetched = matches!(store.content(id, None), Fetch::Ready(b) if *b == bytes);
        let mut decoded = false;
        for _ in 0..500 {
            decoded = textures.image(id, None, &mut store, &mut up).is_some();
            if decoded {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            textures.poll_decoded();
        }
        let generated_ok = fetched && decoded;
        unregister_generated(id);
        assert!(generated_ok);
        for id in ["rbxassetid://12345", "rbxasset://textures/white.png", "http://www.roblox.com/asset/?id=5", "12345"] {
            assert!(store.allows(id), "{id}");
        }
        // Back in Edit: the cached texture is there again.
        store.scripts_running = false;
        assert!(textures.image(&locals[0], Some(&dir), &mut store, &mut up).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F2: `RUSTUDIO_OFFLINE=1` serves the cache and the local store and
    /// never schedules a download or waits for a session.
    #[test]
    fn offline_mode_serves_cache_and_local_store_only() {
        let root = std::env::temp_dir().join(format!("rustudio-offline-{}", std::process::id()));
        let cache = root.join("cache");
        let store = root.join("store");
        std::fs::create_dir_all(cache.join("assets")).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        std::env::set_var("RUSTUDIO_CACHE_DIR", &cache);
        std::env::set_var("RUSTUDIO_LOCAL_ASSETS", &store);
        std::env::set_var("RUSTUDIO_OFFLINE", "1");

        let id = 987_654_321u64;
        let plain = AssetRef { id, version: None };

        // Nothing on disk: Unavailable at once, no download attempted.
        assert!(matches!(public_prefetch(id), Fetch::Unavailable(why) if why.contains("offline")));
        let mut assets = AssetStore::default();
        assert!(matches!(assets.fetch(plain), Fetch::Unavailable(why) if why.contains("offline")));
        assert!(assets.why_not(&format!("rbxassetid://{id}")).is_some_and(|why| why.contains("offline")));

        // The local store serves an unversioned id, through both paths.
        std::fs::write(store.join(format!("{id}.png")), b"local bytes").unwrap();
        assert!(matches!(public_prefetch(id), Fetch::Ready(b) if b.as_slice() == b"local bytes"));
        let mut assets = AssetStore::default();
        assert!(matches!(assets.fetch(plain), Fetch::Ready(b) if b.as_slice() == b"local bytes"));

        // A versioned id comes from the cache.
        std::fs::write(cache.join("assets").join(format!("{id}_v3.bin")), b"cached bytes").unwrap();
        let versioned = AssetRef { id, version: Some(3) };
        assert!(matches!(assets.fetch(versioned), Fetch::Ready(b) if b.as_slice() == b"cached bytes"));

        // A session check in flight is not waited for.
        session_checking(true);
        let start = std::time::Instant::now();
        assert!(!wait_for_session(std::time::Duration::from_secs(5)));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        session_checking(false);

        std::env::remove_var("RUSTUDIO_OFFLINE");
        std::env::remove_var("RUSTUDIO_LOCAL_ASSETS");
        std::env::remove_var("RUSTUDIO_CACHE_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn place_content_policy() {
        for id in ["file:///tmp/a.png", "/tmp/a.png", "a.png", "meshes/a.obj", " /x.wav "] {
            assert!(is_local_path(id), "{id}");
            assert!(place_content_allowed(id, false), "{id}");
            assert!(!place_content_allowed(id, true) || local_content_opt_in(), "{id}");
        }
        for id in ["rbxassetid://1", "rbxasset://sounds/x.wav", "rbxtemp://rustudio/x", "1234", "rbxthumb://type=Asset&id=1&w=150&h=150", ""] {
            assert!(!is_local_path(id), "{id}");
            assert!(place_content_allowed(id, true), "{id}");
        }
    }

    #[test]
    fn marked_place_folder_is_play_content() {
        // canonicalize: macOS temp dirs sit behind the /var → /private/var link.
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("rs-local-content-{}", std::process::id()));
        let marked = root.join("marked");
        let plain = root.join("plain");
        std::fs::create_dir_all(marked.join("meshes")).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(marked.join(LOCAL_CONTENT_MARKER), "").unwrap();
        // Not meshes/a.obj: place_content_policy runs in parallel and checks that name.
        std::fs::write(marked.join("meshes/marked-a.obj"), "v 0 0 0").unwrap();
        std::fs::write(plain.join("b.obj"), "v 0 0 0").unwrap();
        std::fs::write(marked.join("level.rbxlx"), "").unwrap();
        std::fs::write(plain.join("other.rbxlx"), "").unwrap();
        note_opened_place(&marked.join("level.rbxlx"));
        note_opened_place(&plain.join("other.rbxlx"));
        assert!(place_content_allowed("meshes/marked-a.obj", true));
        let abs = format!("file://{}", marked.join("meshes/marked-a.obj").display());
        assert!(place_content_allowed(&abs, true));
        assert_eq!(resolve("meshes/marked-a.obj", None), Some(marked.join("meshes/marked-a.obj")));
        // Unmarked folders, and escapes out of a marked one, stay blocked.
        assert!(!place_content_allowed(&format!("file://{}", plain.join("b.obj").display()), true)
            || local_content_opt_in());
        assert!(!place_content_allowed("../plain/b.obj", true) || local_content_opt_in());
        // Scripts (CreateEditableMeshAsync / ImageAsync) read the marked
        // folder's files, by relative or absolute path, and nothing else.
        assert_eq!(script_content_blocking("meshes/marked-a.obj").unwrap().as_slice(), b"v 0 0 0");
        assert!(script_content_blocking(&abs).is_ok());
        assert!(script_content_blocking("../plain/b.obj").is_err());
        assert!(script_content_blocking(&format!("file://{}", plain.join("b.obj").display())).is_err());
        assert!(script_content_blocking("meshes/../../plain/b.obj").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_local_ids_only() {
        assert!(resolve("rbxassetid://12345", None).is_none());
        assert!(resolve("http://example.com/x.mesh", None).is_none());
        assert_eq!(
            resolve("file:///tmp/a.obj", None),
            Some(PathBuf::from("/tmp/a.obj"))
        );
        assert!(resolve("rbxasset://fonts/x.mesh", None)
            .unwrap()
            .ends_with("fonts/x.mesh"));
        assert_eq!(
            resolve("meshes/a.obj", Some(Path::new("/w"))),
            Some(PathBuf::from("/w/meshes/a.obj"))
        );
    }

    #[test]
    fn rbxasset_ids_stay_in_the_content_folder() {
        for id in [
            "rbxasset://../../secret.png",
            "rbxasset:///../secret.png",
            "rbxasset://textures/../../secret.png",
        ] {
            assert_eq!(resolve(id, None), None, "{id}");
        }
        assert!(resolve("rbxasset://textures/./a.png", None).is_some());
    }

    #[test]
    fn loads_obj_into_unit_box() {
        let (pos, _, uvs, extent, _) =
            load_mesh(b"v 0 0 0\nv 4 0 0\nv 0 2 0\nvt 0 0\nvt 1 0\nvt 0 1\nf 1/1 2/2 3/3\n")
                .unwrap();
        assert_eq!(pos.len(), 3);
        assert_eq!(uvs.len(), 3);
        assert!((extent - Vec3::new(4.0, 2.0, 1e-4)).length() < 1e-3);
        assert!(pos
            .iter()
            .all(|v| v.x.abs() <= 0.5001 && v.y.abs() <= 0.5001));
    }

    #[test]
    fn template_box_front_maps_into_torso_front() {
        let role = clothing_role("Torso").unwrap();
        let (pos, _, uvs) = template_box(&role);
        assert_eq!(pos.len(), 36);
        // The front face's top-left texel (as seen from the front) is the region's corner.
        let i = pos
            .iter()
            .position(|p| {
                (p.z + 0.5).abs() < 1e-6 && (p.x - 0.5).abs() < 1e-6 && (p.y - 0.5).abs() < 1e-6
            })
            .unwrap();
        assert!((uvs[i] - Vec2::new(231.0 / TEMPLATE_W, 74.0 / TEMPLATE_H)).length() < 1e-5);
    }
}

/// A mesh's triangles in its unit box (-0.5..0.5, stretched to a part's
/// Size), read straight from local files (generated, local store / ledger,
/// disk cache, content folder) for ray tests; None when it isn't here.
/// A mesh's bounds size (its unit-box triangles × this = mesh space).
pub fn mesh_extent(id: &str) -> Option<Vec3> {
    static CACHE: Mutex<Option<HashMap<String, Vec3>>> = Mutex::new(None);
    if let Some(hit) = CACHE.lock().ok()?.get_or_insert_with(HashMap::new).get(id) {
        return Some(*hit);
    }
    mesh_triangles(id)?;
    let bytes: Option<Vec<u8>> = generated(id)
        .map(|b| b.to_vec())
        .or_else(|| match asset_ref(id) {
            Some(a) => local_asset(a.id).or_else(|| std::fs::read(cache_path(a)).ok()),
            None => resolve(id, None).and_then(|p| std::fs::read(p).ok()),
        });
    let ext = bytes.and_then(|b| mesh::parse(&b).ok()).map(|m| (m.max - m.min).max(Vec3::splat(1e-4)))?;
    if let Ok(mut g) = CACHE.lock() {
        g.get_or_insert_with(HashMap::new).insert(id.to_string(), ext);
    }
    Some(ext)
}

static MESH_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Bumped whenever a loaded mesh, a mesh's outline triangles or a skinning
/// base appears, changes or is forgotten: what an outline drawn from them
/// depends on beyond the document and the renderer's draws.
pub fn mesh_generation() -> u64 {
    MESH_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

pub fn bump_mesh_generation() {
    MESH_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

static MESH_TRIANGLES_CACHE: Mutex<Option<HashMap<String, Option<Arc<Vec<[Vec3; 3]>>>>>> = Mutex::new(None);

/// Total bytes held in the global parsed mesh triangle cache.
pub fn mesh_triangles_bytes() -> usize {
    MESH_TRIANGLES_CACHE
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref().map(|m| {
                m.values()
                    .flatten()
                    .map(|v| v.len() * std::mem::size_of::<[Vec3; 3]>())
                    .sum()
            })
        })
        .unwrap_or(0)
}

/// Drops cached parsed mesh triangles under mobile/iOS memory pressure (re-parsed on demand from disk cache).
pub fn clear_mesh_triangles_cache() {
    if let Ok(mut g) = MESH_TRIANGLES_CACHE.lock() {
        if let Some(map) = g.as_mut() {
            map.clear();
        }
    }
}

pub fn mesh_triangles(id: &str) -> Option<Arc<Vec<[Vec3; 3]>>> {
    if !place_content_ok(id) {
        return None;
    }
    if let Some(hit) = MESH_TRIANGLES_CACHE.lock().ok()?.get_or_insert_with(HashMap::new).get(id) {
        return hit.clone();
    }
    let bytes: Option<Vec<u8>> =
        generated(id)
            .map(|b| b.to_vec())
            .or_else(|| crate::studio_vfs::read_uri(id).map(|b| (*b).clone()))
            .or_else(|| match asset_ref(id) {
                Some(a) => crate::studio_vfs::read_rbx_asset(a.id)
                    .map(|b| (*b).clone())
                    .or_else(|| local_asset(a.id))
                    .or_else(|| std::fs::read(cache_path(a)).ok()),
                None => resolve(id, None).and_then(|p| std::fs::read(p).ok()),
            });
    let tris = bytes.and_then(|b| mesh::parse(&b).ok()).map(|m| {
        let ext = (m.max - m.min).max(Vec3::splat(1e-4));
        let c = (m.max + m.min) * 0.5;
        Arc::new(
            m.positions
                .chunks_exact(3)
                .map(|t| [(t[0] - c) / ext, (t[1] - c) / ext, (t[2] - c) / ext])
                .collect::<Vec<_>>(),
        )
    });
    // A mesh can still be downloading when decals first ask for geometry.
    // Retain successful parses only, so the overlay can follow the mesh once
    // its bytes arrive instead of permanently keeping the box fallback.
    if tris.is_some() {
        if let Ok(mut g) = MESH_TRIANGLES_CACHE.lock() {
            let map = g.get_or_insert_with(HashMap::new);
            #[cfg(any(target_os = "ios", target_os = "android"))]
            {
                const IOS_TRIS_CAP: usize = 16 << 20;
                let cur: usize = map
                    .values()
                    .flatten()
                    .map(|v| v.len() * std::mem::size_of::<[Vec3; 3]>())
                    .sum();
                if cur > IOS_TRIS_CAP {
                    map.clear();
                }
            }
            map.insert(id.to_string(), tris.clone());
        }
        bump_mesh_generation();
    }
    tris
}

/// Normalized mesh triangles along with optional per-triangle sRGB color (from
/// CSG vertex colors when `UsePartColor` is false). Used by CSG operations so
/// nested unions preserve each source face's color.
pub fn mesh_colored_triangles(id: &str) -> Option<Vec<([Vec3; 3], Option<[f32; 3]>)>> {
    if !place_content_ok(id) {
        return None;
    }
    let bytes: Vec<u8> = generated(id)
        .map(|b| b.to_vec())
        .or_else(|| crate::studio_vfs::read_uri(id).map(|b| (*b).clone()))
        .or_else(|| match asset_ref(id) {
            Some(a) => crate::studio_vfs::read_rbx_asset(a.id)
                .map(|b| (*b).clone())
                .or_else(|| local_asset(a.id))
                .or_else(|| std::fs::read(cache_path(a)).ok()),
            None => resolve(id, None).and_then(|p| std::fs::read(p).ok()),
        })?;
    let m = mesh::parse(&bytes).ok()?;
    let ext = (m.max - m.min).max(Vec3::splat(1e-4));
    let c = (m.max + m.min) * 0.5;
    let use_vcol = !id.contains("#partcolor") && m.colors.len() == m.positions.len();
    let mut out = Vec::with_capacity(m.positions.len() / 3);
    for (ti, t) in m.positions.chunks_exact(3).enumerate() {
        let tri = [(t[0] - c) / ext, (t[1] - c) / ext, (t[2] - c) / ext];
        let col = if use_vcol {
            let v0 = m.colors[ti * 3];
            let v1 = m.colors[ti * 3 + 1];
            let v2 = m.colors[ti * 3 + 2];
            if v0.w > 0.0 || v1.w > 0.0 || v2.w > 0.0 {
                let avg = (v0 + v1 + v2) / 3.0;
                Some([avg.x.clamp(0.0, 1.0), avg.y.clamp(0.0, 1.0), avg.z.clamp(0.0, 1.0)])
            } else {
                None
            }
        } else {
            None
        };
        out.push((tri, col));
    }
    Some(out)
}

/// Nearest hit of a ray (origin, dir; dir's length is the unit) with
/// triangles: the ray parameter t.
/// Nearest triangle hit along a ray: distance and the triangle's normal,
/// turned to face the ray (Roblox reports the surface normal of the hit).
pub fn ray_triangles_normal(origin: Vec3, dir: Vec3, tris: &[[Vec3; 3]]) -> Option<(f32, Vec3)> {
    let mut best: Option<(f32, Vec3)> = None;
    for t in tris {
        let e1 = t[1] - t[0];
        let e2 = t[2] - t[0];
        let p = dir.cross(e2);
        let det = e1.dot(p);
        if det.abs() < 1e-12 {
            continue;
        }
        let inv = 1.0 / det;
        let s = origin - t[0];
        let u = s.dot(p) * inv;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        let q = s.cross(e1);
        let v = dir.dot(q) * inv;
        if v < 0.0 || u + v > 1.0 {
            continue;
        }
        let tt = e2.dot(q) * inv;
        if tt > 0.0 && best.is_none_or(|(b, _)| tt < b) {
            let n = e1.cross(e2).normalize_or_zero();
            best = Some((tt, if n.dot(dir) > 0.0 { -n } else { n }));
        }
    }
    best
}
