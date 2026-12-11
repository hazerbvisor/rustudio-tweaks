//! Roblox's default player and character scripts, inserted at Play the way
//! Studio does it (checked in an offline Studio: the client's PlayerScripts and the
//! character after Play start, source lengths matched file by file).
//!
//! Nothing is copied into rustudio: the scripts are read at Play start from
//! the Studio install (read only), found as `RUSTUDIO_STUDIO_DIR`, else an
//! up-to-date Studio on this machine (Vinegar's newest version folder: it
//! updates itself, so its scripts are the ones Studio runs today), else the
//! folder the default content link (`~/.local/share/rustudio/content`) points
//! into, else the copy rustudio downloaded from Roblox's CDN
//! (`~/.local/share/rustudio/studio`, see studio_content.rs), else
//! `~/.local/share/rustudio/studio`.
//!
//! Which player scripts a place gets is `Workspace.PlayerScriptsUseInput-
//! ActionSystem` (Enum.RolloutState Default / Disabled / Enabled), read as
//! Roblox's client reads it today (`input_action_system_on`):
//!
//! - Enabled — the Input Action System layout (checked in Vinegar's Studio
//!   0.747 at Play): `StarterPlayer.PlayerModule` (ModuleScript tree with
//!   CameraModule, ControlModule, PlayerModuleInternal …, the Scripts
//!   PlayerScriptsLoader (RunContext Client) and InputSetup (RunContext
//!   Server), and the `InputContexts` folder of InputContext / InputAction /
//!   InputBinding objects the modules read their input from), and
//!   StarterPlayerScripts.`RbxCharacterSounds`. The tree is the install's
//!   own project file, `ExtraContent/scripts/PlayerScripts/PlayerScripts.rbxp`.
//!   Studio 0.748 and later reference an external `InputContexts.rbxp` subtree.
//!   `StarterPlayer.CreateDefaultPlayerModule` false (a forked module) leaves
//!   the PlayerModule out.
//! - Default and Disabled — the classic layout, the one every place without
//!   the opt-in gets in Roblox's client: the rollout's phase 1 (through
//!   2026; phase 2 — Default meaning Enabled — early 2027; devforum "Input
//!   Action System: PlayerScripts rollout", t/4678416) resolves Default to
//!   Disabled, so a live Baseplate's `Player.PlayerScripts` holds
//!   `PlayerScriptsLoader`, `PlayerModule` and `RbxCharacterSounds`, and
//!   games `require(PlayerScripts.PlayerModule):GetControls()`.
//!   StarterPlayerScripts gets `PlayerScriptsLoader` (LocalScript),
//!   `PlayerModule` (ModuleScript tree: CameraModule, ControlModule,
//!   CommonUtils — `OldPlayerScripts.rbxp`'s tree) and `RbxCharacterSounds`
//!   (LocalScript + AtomicBinding), from
//!   `ExtraContent/scripts/PlayerScripts/StarterPlayerScripts` and
//!   `StarterPlayerScriptsCommon`; the client copies them into
//!   `Player.PlayerScripts` at join (play.rs). The same layout serves an
//!   install without the project file. `mech::PLAYER_SCRIPTS_DEFAULT_IAS` is
//!   where Default flips when Roblox's phase 2 comes.
//! - Each new character gets `Health` (Script,
//!   `content/avatar/scripts/humanoidHealthRegenScript.rbxmx`) and `Animate`
//!   (LocalScript with its animation values: R15
//!   `content/avatar/scripts/humanoidAnimateR15_DEPRECATED_20260813.rbxm`,
//!   R6 `content/avatar/scripts/humanoidAnimatePlayEmote.rbxm`).
//!
//! A place's own script of the same name in the destination wins. In the
//! Input Action System layout a custom module in StarterPlayerScripts can
//! coexist with the default module under StarterPlayer. A place that forked
//! the old character `Sound` script (StarterCharacterScripts) keeps its
//! sounds and gets no RbxCharacterSounds (`own_character_sounds`).

use std::path::{Path, PathBuf};

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

use crate::doc::Document;
use crate::rig_type::RigType;

const VFS_STUDIO_ROOT: &str = "/__studio_vfs__";

/// The Studio install the default scripts are read from.
pub fn studio_dir() -> Option<PathBuf> {
    if crate::studio_vfs::is_loaded() {
        return Some(PathBuf::from(VFS_STUDIO_ROOT));
    }
    let has = |p: &Path| p.join("ExtraContent/scripts/PlayerScripts").is_dir();
    if let Ok(p) = std::env::var("RUSTUDIO_STUDIO_DIR") {
        let p = PathBuf::from(p);
        return has(&p).then_some(p);
    }
    // Vinegar's Studio (kept current by Vinegar): its newest version folder.
    if let Some(home) = std::env::var_os("HOME") {
        let versions = PathBuf::from(home).join(".var/app/org.vinegarhq.Vinegar/data/vinegar/versions");
        if let Ok(rd) = std::fs::read_dir(&versions) {
            let newest = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| has(p))
                .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
            if let Some(p) = newest {
                return Some(p);
            }
        }
    }
    // The person's content link usually points at Studio's own content/.
    if let Ok(target) = std::fs::canonicalize(crate::paths::data().join("rustudio/content")) {
        if let Some(root) = target.parent() {
            if has(root) {
                return Some(root.to_path_buf());
            }
        }
    }
    // Roblox Studio installed on this Mac (RobloxStudio.app).
    if let Some(d) = crate::paths::installed_studio() {
        return Some(d);
    }
    // Studio's content downloaded by rustudio itself (studio_content.rs).
    if let Some(d) = crate::studio_content::installed() {
        if has(&d) {
            return Some(d);
        }
    }
    let bundled = crate::paths::data().join("rustudio/studio");
    has(&bundled).then_some(bundled)
}

const PLAYER_SCRIPTS: &str = "ExtraContent/scripts/PlayerScripts";

/// A child by name (Document::find_child matches the class).
pub fn child_named(doc: &Document, parent: Ref, name: &str) -> Option<Ref> {
    let p = doc.dom.get_by_ref(parent)?;
    p.children()
        .iter()
        .copied()
        .find(|c| doc.dom.get_by_ref(*c).is_some_and(|i| i.name == name))
}

/// Whether the place brought its own character sounds, so Roblox's
/// RbxCharacterSounds stays out: a `RbxCharacterSounds` of its own in
/// StarterPlayerScripts (Roblox's rule: a same-named object there replaces
/// the default) or in StarterCharacterScripts (a game that put it there
/// meant the same, and both would play every sound twice), or a fork of the
/// old character `Sound` script in StarterCharacterScripts or its
/// StarterCharacter — "you won't get the new system if you forked the old
/// one" (Roblox staff, devforum "Sound script changes", t/373132).
pub fn own_character_sounds(doc: &Document, sp: Ref, sps: Ref) -> bool {
    if child_named(doc, sps, "RbxCharacterSounds").is_some() {
        return true;
    }
    let scs = doc.find_child(sp, "StarterCharacterScripts");
    let starter = child_named(doc, sp, "StarterCharacter");
    scs.is_some_and(|scs| ["RbxCharacterSounds", "Sound"].iter().any(|n| child_named(doc, scs, n).is_some()))
        || starter.is_some_and(|m| child_named(doc, m, "Sound").is_some())
}

fn vfs_rel(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    s.strip_prefix(VFS_STUDIO_ROOT)
        .map(|r| r.trim_start_matches('/').to_string())
}

fn read(path: &Path) -> Option<String> {
    if let Some(rel) = vfs_rel(path) {
        return crate::studio_vfs::read_studio_text(&rel);
    }
    std::fs::read_to_string(path).ok()
}

fn script(class: &str, name: &str, source: String) -> InstanceBuilder {
    InstanceBuilder::new(class)
        .with_name(name)
        .with_property("Source", Variant::String(source))
}

/// A Rojo-style folder of `.lua` files: `X.lua` next to a folder `X` is a
/// ModuleScript with the folder's contents as children; a folder alone is a
/// Folder. `*.spec.lua` test files are left out (Studio leaves them out too).
fn module_children(dir: &Path) -> Vec<InstanceBuilder> {
    if let Some(rel) = vfs_rel(dir) {
        let entries = crate::studio_vfs::list_dir(&rel);
        let mut out = Vec::new();
        for (file, is_dir) in &entries {
            if !is_dir {
                let Some(stem) = file.strip_suffix(".lua") else {
                    continue;
                };
                if stem.ends_with(".spec") {
                    continue;
                }
                let child_path = dir.join(file);
                let Some(src) = read(&child_path) else { continue };
                let mut b = script("ModuleScript", stem, src);
                let sub = dir.join(stem);
                if crate::studio_vfs::has_studio_dir(&vfs_rel(&sub).unwrap_or_default()) {
                    b = b.with_children(module_children(&sub));
                }
                out.push(b);
            } else if !entries.iter().any(|(f, d)| !d && f == &format!("{file}.lua")) {
                out.push(
                    InstanceBuilder::new("Folder")
                        .with_name(file)
                        .with_children(module_children(&dir.join(file))),
                );
            }
        }
        return out;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    let mut out = Vec::new();
    for p in &entries {
        let Some(file) = p.file_name().and_then(|f| f.to_str()) else {
            continue;
        };
        if p.is_file() {
            let Some(stem) = file.strip_suffix(".lua") else {
                continue;
            };
            if stem.ends_with(".spec") {
                continue;
            }
            let Some(src) = read(p) else { continue };
            let mut b = script("ModuleScript", stem, src);
            let sub = dir.join(stem);
            if sub.is_dir() {
                b = b.with_children(module_children(&sub));
            }
            out.push(b);
        } else if p.is_dir() && !dir.join(format!("{file}.lua")).is_file() {
            out.push(
                InstanceBuilder::new("Folder")
                    .with_name(file)
                    .with_children(module_children(p)),
            );
        }
    }
    out
}

/// The PlayerModule tree (StarterPlayerScripts/PlayerModule.module*).
fn player_module(root: &Path) -> Option<InstanceBuilder> {
    let base = root.join(PLAYER_SCRIPTS).join("StarterPlayerScripts");
    let src = read(&base.join("PlayerModule.module.lua"))?;
    Some(
        script("ModuleScript", "PlayerModule", src)
            .with_children(module_children(&base.join("PlayerModule.module"))),
    )
}

/// An instance of the install's PlayerScripts project (PlayerScripts.rbxp).
struct Node {
    name: String,
    class: String,
    props: Vec<(String, Variant)>,
    children: Vec<Node>,
}

impl Node {
    fn new(name: &str, class: &str) -> Node {
        Node { name: name.to_string(), class: class.to_string(), props: Vec::new(), children: Vec::new() }
    }

    fn set(&mut self, k: &str, v: Variant) {
        self.props.retain(|(n, _)| n != k);
        self.props.push((k.to_string(), v));
    }

    fn builder(self) -> InstanceBuilder {
        let mut b = InstanceBuilder::new(self.class.as_str()).with_name(self.name.as_str());
        for (k, v) in self.props {
            b = b.with_property(k.as_str(), v);
        }
        b.with_children(self.children.into_iter().map(Node::builder))
    }
}

/// A script file as Studio's project makes it (the live tree, see the module
/// docs): `X.client.lua` a Script with RunContext Client, `X.server.lua` a
/// Script with RunContext Server, `X.lua` a ModuleScript. (stem, class, RunContext)
fn script_kind(file: &str) -> Option<(&str, &'static str, Option<u32>)> {
    let stem = file.strip_suffix(".lua").or_else(|| file.strip_suffix(".luau"))?;
    if stem.ends_with(".spec") {
        return None;
    }
    if let Some(s) = stem.strip_suffix(".client") {
        Some((s, "Script", Some(2)))
    } else if let Some(s) = stem.strip_suffix(".server") {
        Some((s, "Script", Some(1)))
    } else {
        Some((stem, "ModuleScript", None))
    }
}

fn script_node(name: &str, class: &str, run_context: Option<u32>, source: String) -> Node {
    let mut n = Node::new(name, class);
    n.set("Source", Variant::String(source));
    if let Some(rc) = run_context {
        n.set("RunContext", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(rc)));
    }
    n
}

/// A file or folder of the project as an instance: a folder with an
/// `init*.lua` is that script with the rest as children, else a Folder.
fn path_node(p: &Path, name: &str) -> Option<Node> {
    if let Some(rel) = vfs_rel(p) {
        if crate::studio_vfs::read_studio(&rel).is_some() {
            let (_, class, rc) = script_kind(p.file_name()?.to_str()?)?;
            return Some(script_node(name, class, rc, read(p)?));
        }
        if !crate::studio_vfs::has_studio_dir(&rel) {
            return None;
        }
        let entries = crate::studio_vfs::list_dir(&rel);
        let init = entries.iter().find_map(|(f, is_dir)| {
            if *is_dir { return None; }
            let (stem, class, rc) = script_kind(f)?;
            (stem == "init").then(|| (p.join(f), class, rc))
        });
        let mut node = match &init {
            Some((file, class, rc)) => script_node(name, class, *rc, read(file)?),
            None => Node::new(name, "Folder"),
        };
        for (f, is_dir) in &entries {
            let child_path = p.join(f);
            if init.as_ref().is_some_and(|(fp, _, _)| fp == &child_path) {
                continue;
            }
            let child = if *is_dir {
                path_node(&child_path, f)
            } else {
                script_kind(f).and_then(|(stem, _, _)| path_node(&child_path, stem))
            };
            node.children.extend(child);
        }
        return Some(node);
    }
    if p.is_file() {
        let (_, class, rc) = script_kind(p.file_name()?.to_str()?)?;
        return Some(script_node(name, class, rc, read(p)?));
    }
    let rd = std::fs::read_dir(p).ok()?;
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    let init = entries.iter().find_map(|e| {
        let f = e.file_name()?.to_str()?;
        let (stem, class, rc) = script_kind(f)?;
        (e.is_file() && stem == "init").then(|| (e.clone(), class, rc))
    });
    let mut node = match &init {
        Some((file, class, rc)) => script_node(name, class, *rc, read(file)?),
        None => Node::new(name, "Folder"),
    };
    for e in &entries {
        if init.as_ref().is_some_and(|(f, _, _)| f == e) {
            continue;
        }
        let Some(f) = e.file_name().and_then(|f| f.to_str()) else { continue };
        let child = if e.is_dir() {
            path_node(e, f)
        } else {
            script_kind(f).and_then(|(stem, _, _)| path_node(e, stem))
        };
        node.children.extend(child);
    }
    Some(node)
}

/// Read the instance tree from a Studio project, including standalone subtrees.
fn project_tree(path: &Path) -> Result<serde_json::Value, String> {
    let source = if let Some(rel) = vfs_rel(path) {
        crate::studio_vfs::read_studio_text(&rel)
            .ok_or_else(|| format!("{}: not in studio bundle", path.display()))?
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?
    };
    let mut json: serde_json::Value =
        serde_json::from_str(&source).map_err(|e| format!("{}: {e}", path.display()))?;
    json.pointer_mut("/instanceHierarchy/tree")
        .filter(|tree| tree.is_object())
        .map(std::mem::take)
        .ok_or_else(|| format!("{}: missing instanceHierarchy.tree", path.display()))
}

/// Resolve a project node's source before applying its local overrides.
fn project_node(
    name: &str,
    j: &serde_json::Value,
    base: &Path,
    includes: usize,
) -> Result<Node, String> {
    let mut node = match j.get("$path") {
        Some(p) => {
            let path = base.join(p.as_str().ok_or_else(|| format!("{name}: invalid $path"))?);
            if path.extension().is_some_and(|ext| ext == "rbxp") {
                if includes >= 32 {
                    return Err(format!("{}: too many nested project references", path.display()));
                }
                let tree = project_tree(&path)?;
                project_node(name, &tree, path.parent().unwrap_or(base), includes + 1)?
            } else {
                path_node(&path, name)
                    .ok_or_else(|| format!("{}: cannot load project node {name}", path.display()))?
            }
        }
        None => Node::new(
            name,
            if name == "StarterPlayerScripts" { "StarterPlayerScripts" } else { "Folder" },
        ),
    };
    apply_project(&mut node, j, base, includes)?;
    Ok(node)
}

fn apply_project(
    node: &mut Node,
    j: &serde_json::Value,
    base: &Path,
    includes: usize,
) -> Result<(), String> {
    let o = j.as_object().ok_or_else(|| format!("{}: expected a project node", node.name))?;
    if let Some(c) = o.get("$className").and_then(|c| c.as_str()) {
        node.class = c.to_string();
    }
    if let Some(props) = o.get("$properties").and_then(|p| p.as_object()) {
        for (k, v) in props {
            if let Ok((name, val)) = crate::project_values::resolve(&node.class, k, v) {
                node.set(&name, val);
            }
        }
    }
    for (k, v) in o {
        if k.starts_with('$') {
            continue;
        }
        match node.children.iter_mut().find(|c| c.name == *k) {
            Some(child) if v.get("$path").is_some() => *child = project_node(k, v, base, includes)?,
            Some(child) => apply_project(child, v, base, includes)?,
            None => node.children.push(project_node(k, v, base, includes)?),
        }
    }
    Ok(())
}

/// Studio's current player scripts: what PlayerScripts.rbxp puts under
/// StarterPlayer (PlayerModule, StarterPlayerScripts' children).
fn project_starter_player(path: &Path, base: &Path) -> Result<Node, String> {
    let tree = project_tree(path)?;
    let starter = tree.get("StarterPlayer")
        .ok_or_else(|| format!("{}: missing StarterPlayer", path.display()))?;
    let sp = project_node("StarterPlayer", starter, base, 0)?;
    let has_loader = sp.children.iter().any(|module| {
        module.name == "PlayerModule" && module.class == "ModuleScript"
            && module.children.iter().any(|loader| {
                loader.name == "PlayerScriptsLoader" && loader.class == "Script"
            })
    });
    if !has_loader {
        return Err(format!("{}: missing PlayerModule or PlayerScriptsLoader", path.display()));
    }
    Ok(sp)
}

/// Workspace.PlayerScriptsUseInputActionSystem (Enum.RolloutState Default
/// 0, Disabled 1, Enabled 2) asks for the Input Action System player
/// scripts: Enabled, or Default once Roblox's rollout makes Default mean
/// that (`mech::PLAYER_SCRIPTS_DEFAULT_IAS`; see the module docs).
pub(crate) fn input_action_system_on(doc: &Document) -> bool {
    // AuthorityMode Server plays with them whatever the file says
    // (authority.rs).
    if crate::authority::mode(doc) == crate::authority::Mode::Server {
        return true;
    }
    let state = doc
        .workspace()
        .and_then(|ws| crate::doc::enum_u32(doc.prop(ws, "PlayerScriptsUseInputActionSystem")))
        .unwrap_or(0);
    match state {
        2 => true,
        1 => false,
        _ => crate::mech::PLAYER_SCRIPTS_DEFAULT_IAS,
    }
}

/// AuthorityMode Server: the PlayerModule's `ServerAuthority` scripts
/// (ServerAuthorityServer, ServerAuthorityClient), disabled in Roblox's
/// project file, run. Measured in Studio 0.749: both read
/// `Enabled = true` at Play on both sides.
fn enable_server_authority(doc: &mut Document, module: Ref) {
    let Some(sa) = child_named(doc, module, "ServerAuthority") else { return };
    let scripts: Vec<Ref> = doc.dom.get_by_ref(sa).map(|i| i.children().to_vec()).unwrap_or_default();
    for r in scripts {
        if let Some(i) = doc.dom.get_by_ref_mut(r) {
            if i.class == "Script" || i.class == "LocalScript" {
                i.properties.insert(rbx_dom_weak::ustr("Enabled"), Variant::Bool(true));
                i.properties.remove(&rbx_dom_weak::ustr("Disabled"));
            }
        }
    }
}

/// Installs the default player scripts into the StarterPlayer tree. Returns
/// the names inserted.
pub fn insert_player_scripts(doc: &mut Document) -> Result<Vec<&'static str>, String> {
    let Some(root_dir) = studio_dir() else {
        if crate::authority::mode(doc) == crate::authority::Mode::Server {
            let mut added = insert_own_loader(doc);
            added.extend(insert_server_authority_fallback(doc));
            return Ok(added);
        }
        return Ok(insert_fallback_player_scripts(doc));
    };
    insert_player_scripts_from(doc, &root_dir)
}

/// Minimal built-in fallback `PlayerModule` used when Roblox Studio content is
/// unavailable (offline, mobile first launch while Studio content downloads).
/// Exposes `:GetControls()` (`:Enable()/:Disable()/:GetMoveVector()`) and
/// `:GetCameras()`, drives `Humanoid:Move()` from keyboard + touch thumbstick/jump,
/// and provides a basic follow camera while `CameraType == Custom`.
const FALLBACK_PLAYER_MODULE: &str = r#"-- rustudio built-in fallback PlayerModule when Studio content is unavailable.
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local UserInputService = game:GetService("UserInputService")

local player = Players.LocalPlayer
local controlsEnabled = true
local moveVector = Vector3.zero
local touchX, touchY = 0, 0
local touchJump = false
local thumbTouch = nil
local touchGui = nil

local function getHumanoid()
	local ch = player and player.Character
	return ch and ch:FindFirstChildOfClass("Humanoid") or nil
end

local Controls = {}
function Controls:GetMoveVector()
	if not controlsEnabled then
		return Vector3.zero
	end
	return moveVector
end
function Controls:IsEnabled()
	return controlsEnabled
end
function Controls:Enable(enablePlayerControls)
	if enablePlayerControls == false then
		self:Disable()
		return
	end
	controlsEnabled = true
	if touchGui then
		touchGui.Enabled = true
	end
end
function Controls:Disable()
	if controlsEnabled then
		controlsEnabled = false
		moveVector = Vector3.zero
		touchX, touchY = 0, 0
		touchJump = false
		thumbTouch = nil
		local hum = getHumanoid()
		if hum then
			hum:Move(Vector3.zero, false)
		end
	end
	if touchGui then
		touchGui.Enabled = false
	end
end
function Controls:GetActiveController()
	return self
end
function Controls:GetClickToMoveController()
	return self
end

local Cameras = {}
function Cameras:GetActiveCameraController()
	return self
end
function Cameras:GetActiveTransparencyController()
	return nil
end

local PlayerModule = {}
function PlayerModule.new()
	return setmetatable({ controls = Controls, cameras = Cameras }, { __index = PlayerModule })
end
function PlayerModule:GetControls()
	return self.controls
end
function PlayerModule:GetCameras()
	return self.cameras
end
function PlayerModule:GetClickToMoveController()
	return self.controls
end

if player then
	local function setupTouchGui()
		if not UserInputService.TouchEnabled then
			return
		end
		local pg = player:FindFirstChildOfClass("PlayerGui") or player:WaitForChild("PlayerGui", 10)
		if not pg then
			return
		end
		if pg:FindFirstChild("TouchGui") then
			touchGui = pg:FindFirstChild("TouchGui")
			return
		end
		local sg = Instance.new("ScreenGui")
		sg.Name = "TouchGui"
		sg.ResetOnSpawn = false
		sg.DisplayOrder = 0
		sg.Enabled = controlsEnabled

		local outer = Instance.new("Frame")
		outer.Name = "DynamicThumbstickFrame"
		outer.Size = UDim2.fromOffset(120, 120)
		outer.Position = UDim2.new(0, 24, 1, -144)
		outer.BackgroundColor3 = Color3.new(0, 0, 0)
		outer.BackgroundTransparency = 0.65
		outer.BorderSizePixel = 0
		outer.Active = true
		outer.Parent = sg

		local outerCorner = Instance.new("UICorner")
		outerCorner.CornerRadius = UDim.new(0.5, 0)
		outerCorner.Parent = outer

		local knob = Instance.new("Frame")
		knob.Name = "ThumbstickKnob"
		knob.Size = UDim2.fromOffset(52, 52)
		knob.AnchorPoint = Vector2.new(0.5, 0.5)
		knob.Position = UDim2.fromScale(0.5, 0.5)
		knob.BackgroundColor3 = Color3.new(1, 1, 1)
		knob.BackgroundTransparency = 0.35
		knob.BorderSizePixel = 0
		knob.Parent = outer

		local knobCorner = Instance.new("UICorner")
		knobCorner.CornerRadius = UDim.new(0.5, 0)
		knobCorner.Parent = knob

		local maxR = 44
		local function updateStick(pos)
			local center = outer.AbsolutePosition + outer.AbsoluteSize * 0.5
			local dx = pos.X - center.X
			local dy = pos.Y - center.Y
			local mag = math.sqrt(dx * dx + dy * dy)
			if mag > maxR then
				dx = dx * (maxR / mag)
				dy = dy * (maxR / mag)
			end
			knob.Position = UDim2.new(0.5, dx, 0.5, dy)
			touchX = dx / maxR
			touchY = -dy / maxR
		end

		outer.InputBegan:Connect(function(input)
			if input.UserInputType == Enum.UserInputType.Touch and not thumbTouch and controlsEnabled then
				thumbTouch = input
				updateStick(input.Position)
			end
		end)
		UserInputService.InputChanged:Connect(function(input)
			if input == thumbTouch then
				if controlsEnabled then
					updateStick(input.Position)
				end
			end
		end)
		UserInputService.InputEnded:Connect(function(input)
			if input == thumbTouch then
				thumbTouch = nil
				touchX, touchY = 0, 0
				knob.Position = UDim2.fromScale(0.5, 0.5)
			end
		end)

		local jumpBtn = Instance.new("TextButton")
		jumpBtn.Name = "JumpButton"
		jumpBtn.Size = UDim2.fromOffset(72, 72)
		jumpBtn.Position = UDim2.new(1, -96, 1, -112)
		jumpBtn.BackgroundColor3 = Color3.new(0, 0, 0)
		jumpBtn.BackgroundTransparency = 0.5
		jumpBtn.TextColor3 = Color3.new(1, 1, 1)
		jumpBtn.Text = "Jump"
		jumpBtn.TextSize = 15
		jumpBtn.Font = Enum.Font.GothamMedium
		jumpBtn.BorderSizePixel = 0
		jumpBtn.AutoButtonColor = false
		jumpBtn.Parent = sg

		local jumpCorner = Instance.new("UICorner")
		jumpCorner.CornerRadius = UDim.new(0.5, 0)
		jumpCorner.Parent = jumpBtn

		jumpBtn.InputBegan:Connect(function(input)
			if (input.UserInputType == Enum.UserInputType.Touch or input.UserInputType == Enum.UserInputType.MouseButton1) and controlsEnabled then
				touchJump = true
			end
		end)
		jumpBtn.InputEnded:Connect(function(input)
			if input.UserInputType == Enum.UserInputType.Touch or input.UserInputType == Enum.UserInputType.MouseButton1 then
				touchJump = false
			end
		end)

		sg.Parent = pg
		touchGui = sg
	end
	task.spawn(setupTouchGui)

	local camYaw, camPitch, camDist = 0, 0.35, 12
	local mouseDrag = false
	local camTouch = nil
	local camTouchLast = nil

	UserInputService.InputBegan:Connect(function(input, gpe)
		if gpe then return end
		if input.UserInputType == Enum.UserInputType.MouseButton2 then
			mouseDrag = true
		elseif input.UserInputType == Enum.UserInputType.Touch and input ~= thumbTouch and not camTouch then
			camTouch = input
			camTouchLast = input.Position
		end
	end)
	UserInputService.InputEnded:Connect(function(input)
		if input.UserInputType == Enum.UserInputType.MouseButton2 then
			mouseDrag = false
		elseif input == camTouch then
			camTouch = nil
			camTouchLast = nil
		end
	end)
	UserInputService.InputChanged:Connect(function(input, gpe)
		if mouseDrag and input.UserInputType == Enum.UserInputType.MouseMovement then
			camYaw -= input.Delta.X * 0.006
			camPitch = math.clamp(camPitch + input.Delta.Y * 0.006, -1.2, 1.35)
		elseif input == camTouch and camTouchLast then
			local delta = input.Position - camTouchLast
			camTouchLast = input.Position
			camYaw -= delta.X * 0.008
			camPitch = math.clamp(camPitch + delta.Y * 0.008, -1.2, 1.35)
		elseif not gpe and input.UserInputType == Enum.UserInputType.MouseWheel then
			camDist = math.clamp(camDist - input.Position.Z * 1.5, 4, 40)
		end
	end)

	RunService:BindToRenderStep("ControlScriptRenderstep", Enum.RenderPriority.Input.Value, function()
		local ch = player.Character
		local hum = ch and ch:FindFirstChildOfClass("Humanoid")
		if controlsEnabled and hum then
			local kx, ky = 0, 0
			local jump = touchJump
			if not UserInputService:GetFocusedTextBox() then
				if UserInputService:IsKeyDown(Enum.KeyCode.W) or UserInputService:IsKeyDown(Enum.KeyCode.Up) then ky += 1 end
				if UserInputService:IsKeyDown(Enum.KeyCode.S) or UserInputService:IsKeyDown(Enum.KeyCode.Down) then ky -= 1 end
				if UserInputService:IsKeyDown(Enum.KeyCode.D) or UserInputService:IsKeyDown(Enum.KeyCode.Right) then kx += 1 end
				if UserInputService:IsKeyDown(Enum.KeyCode.A) or UserInputService:IsKeyDown(Enum.KeyCode.Left) then kx -= 1 end
				if UserInputService:IsKeyDown(Enum.KeyCode.Space) then jump = true end
			end
			local mx = kx + touchX
			local my = ky + touchY
			local mag = math.sqrt(mx * mx + my * my)
			if mag > 1 then
				mx /= mag
				my /= mag
			end
			moveVector = Vector3.new(mx, 0, -my)
			hum:Move(moveVector, true)
			if jump then
				hum.Jump = true
			end
		end

		local cam = workspace.CurrentCamera
		if not cam or cam.CameraType ~= Enum.CameraType.Custom then
			return
		end
		local root = ch and (ch:FindFirstChild("HumanoidRootPart") or ch.PrimaryPart or ch:FindFirstChild("Torso") or ch:FindFirstChild("UpperTorso"))
		if not root then
			return
		end
		local focus = root.Position + Vector3.new(0, 1.5, 0)
		local rot = CFrame.Angles(0, camYaw, 0) * CFrame.Angles(-camPitch, 0, 0)
		local pos = focus + (rot * Vector3.new(0, 0, camDist))
		cam.Focus = CFrame.new(focus)
		cam.CFrame = CFrame.lookAt(pos, focus)
	end)
end

return PlayerModule.new()
"#;

/// Built-in fallback player scripts for classic places when `studio_dir()` is
/// `None` (mobile / offline). Ensures `PlayerScripts.PlayerModule` always
/// exists with `:GetControls()` / `:GetCameras()`, basic movement + touch
/// controls, and follow camera so Playtest and cutscene scripts never soft-lock.
pub fn insert_fallback_player_scripts(doc: &mut Document) -> Vec<&'static str> {
    let root = doc.dom.root_ref();
    let sp = doc.find_child(root, "StarterPlayer").unwrap_or_else(|| {
        doc.dom.insert(
            root,
            InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer"),
        )
    });
    let sps = doc
        .find_child(sp, "StarterPlayerScripts")
        .unwrap_or_else(|| {
            doc.dom.insert(
                sp,
                InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"),
            )
        });
    let mut added = Vec::new();
    let create_default = doc.prop(sp, "CreateDefaultPlayerModule") != Some(Variant::Bool(false));
    if create_default
        && child_named(doc, sps, "PlayerModule").is_none()
        && child_named(doc, sp, "PlayerModule").is_none()
    {
        let r = doc.dom.insert(
            sps,
            script("ModuleScript", "PlayerModule", FALLBACK_PLAYER_MODULE.to_string()),
        );
        doc.mark_tree(r);
        added.push("PlayerModule");
    }
    if child_named(doc, sps, "PlayerModule").is_some()
        && child_named(doc, sps, "PlayerScriptsLoader").is_none()
    {
        let r = doc.dom.insert(
            sps,
            script("LocalScript", "PlayerScriptsLoader", PLAYER_SCRIPTS_LOADER.to_string()),
        );
        doc.mark_tree(r);
        added.push("PlayerScriptsLoader");
    }
    added
}

/// Roblox's PlayerScriptsLoader in rustudio's words: the client puts this
/// LocalScript next to PlayerModule, and all it does is require the module
/// once, which starts its CameraModule and ControlModule. Used when Studio's
/// content (the real loader) isn't at hand but a PlayerModule is: a place
/// with its own fork of the module in StarterPlayerScripts got no loader at
/// all without the content, nothing required the fork, and its camera and
/// controls never ran while the engine's keyboard stand-in moved the character.
pub const PLAYER_SCRIPTS_LOADER: &str = "\
-- rustudio: stands in for Roblox's PlayerScriptsLoader, which the client\n\
-- adds beside PlayerModule. Requiring the module once starts its camera\n\
-- and control modules.\n\
local playerModule = script.Parent:WaitForChild(\"PlayerModule\")\n\
require(playerModule)\n";

/// Without Studio's content: the loader for a place's own PlayerModule in
/// StarterPlayerScripts (the names Roblox's client checks), when none is
/// there. A place without a module gets nothing (the stand-in controls).
fn insert_own_loader(doc: &mut Document) -> Vec<&'static str> {
    let root = doc.dom.root_ref();
    let Some(sps) = doc
        .find_child(root, "StarterPlayer")
        .and_then(|sp| doc.find_child(sp, "StarterPlayerScripts"))
    else {
        return Vec::new();
    };
    if child_named(doc, sps, "PlayerModule").is_none() || child_named(doc, sps, "PlayerScriptsLoader").is_some() {
        return Vec::new();
    }
    let r = doc.dom.insert(sps, script("LocalScript", "PlayerScriptsLoader", PLAYER_SCRIPTS_LOADER.to_string()));
    doc.mark_tree(r);
    vec!["PlayerScriptsLoader"]
}

const SA_FALLBACK_PLAYER_MODULE: &str = "\
-- rustudio built-in fallback PlayerModule when Studio content is unavailable
-- in an AuthorityMode = Server place (mobile / standalone desktop).
local PlayerModule = {}
local Controls = {}
function Controls:GetMoveVector() return Vector3.zero end
function Controls:Enable() end
function Controls:Disable() end
local Cameras = {}
function Cameras:GetActiveCameraController() return nil end
function PlayerModule.new()
\treturn setmetatable({ controls = Controls, cameras = Cameras }, { __index = PlayerModule })
end
function PlayerModule:GetControls() return self.controls end
function PlayerModule:GetCameras() return self.cameras end
return PlayerModule.new()
";

const SA_FALLBACK_INPUT_SETUP: &str = "\
local Players = game:GetService(\"Players\")
local template = script.Parent:FindFirstChild(\"InputContexts\")
if not template then return end
local function setup(player)
\tif not player:FindFirstChild(\"InputContexts\") then
\t\tlocal copy = template:Clone()
\t\tcopy.Parent = player
\tend
end
Players.PlayerAdded:Connect(setup)
for _, p in Players:GetPlayers() do
\tsetup(p)
end
";

const SA_FALLBACK_SERVER: &str = "\
local Players = game:GetService(\"Players\")
local RunService = game:GetService(\"RunService\")

local function declareFields(cs)
\tcs:AddVector3Field(\"Move\", Vector3.zero, 1)
\tcs:AddBoolField(\"Jump\", false)
\tcs:AddBoolField(\"RotateToLookDirection\", false)
\tcs:AddUnitVector3Field(\"LookDirection\", Vector3.new(0, 0, -1))
end

local function attachCharacter(player, character)
\tif not character then return end
\tlocal cs = character:FindFirstChildWhichIsA(\"ControlState\")
\tif not cs then
\t\tcs = Instance.new(\"ControlState\")
\t\tcs.Name = \"ControlState\"
\t\tcs.Owner = player
\t\tdeclareFields(cs)
\t\tcs.Parent = character
\telse
\t\tif cs.Owner ~= player then
\t\t\tcs.Owner = player
\t\tend
\t\tdeclareFields(cs)
\tend
end

local function setupPlayer(player)
\tplayer.CharacterAdded:Connect(function(ch)
\t\tattachCharacter(player, ch)
\tend)
\tif player.Character then
\t\tattachCharacter(player, player.Character)
\tend
end

Players.PlayerAdded:Connect(setupPlayer)
for _, p in Players:GetPlayers() do
\tsetupPlayer(p)
end

RunService:BindToAnimation(function()
\tfor _, player in Players:GetPlayers() do
\t\tlocal ch = player.Character
\t\tif not ch then continue end
\t\tlocal cs = ch:FindFirstChildWhichIsA(\"ControlState\")
\t\tlocal hum = ch:FindFirstChildOfClass(\"Humanoid\")
\t\tif not (cs and hum) then continue end
\t\tlocal st = cs:GetState()
\t\tlocal move = st.Move
\t\tif typeof(move) == \"Vector3\" then
\t\t\thum:Move(move, false)
\t\tend
\t\tif st.Jump == true then
\t\t\thum.Jump = true
\t\tend
\tend
end, Enum.StepFrequency.Hz60, 100)
";

const SA_FALLBACK_CLIENT: &str = "\
local Players = game:GetService(\"Players\")
local RunService = game:GetService(\"RunService\")
local UserInputService = game:GetService(\"UserInputService\")

local player = Players.LocalPlayer
if not player then return end

local function declareFields(cs)
\tcs:AddVector3Field(\"Move\", Vector3.zero, 1)
\tcs:AddBoolField(\"Jump\", false)
\tcs:AddBoolField(\"RotateToLookDirection\", false)
\tcs:AddUnitVector3Field(\"LookDirection\", Vector3.new(0, 0, -1))
end

local declared = setmetatable({}, { __mode = \"k\" })
local function ensureDeclared(cs)
\tif cs and not declared[cs] then
\t\tdeclared[cs] = true
\t\tdeclareFields(cs)
\tend
end

local function readMove2D()
\tlocal ctxFolder = player:FindFirstChild(\"InputContexts\")
\tlocal charCtx = ctxFolder and ctxFolder:FindFirstChild(\"CharacterContext\")
\tlocal moveAct = charCtx and charCtx:FindFirstChild(\"MoveAction\")
\tif moveAct and moveAct:IsA(\"InputAction\") then
\t\tlocal v = moveAct:GetState()
\t\tif typeof(v) == \"Vector2\" and v.Magnitude > 1e-3 then
\t\t\treturn v.X, v.Y
\t\tend
\tend
\tif UserInputService:GetFocusedTextBox() then
\t\treturn 0, 0
\tend
\tlocal x, y = 0, 0
\tif UserInputService:IsKeyDown(Enum.KeyCode.W) or UserInputService:IsKeyDown(Enum.KeyCode.Up) then y += 1 end
\tif UserInputService:IsKeyDown(Enum.KeyCode.S) or UserInputService:IsKeyDown(Enum.KeyCode.Down) then y -= 1 end
\tif UserInputService:IsKeyDown(Enum.KeyCode.D) or UserInputService:IsKeyDown(Enum.KeyCode.Right) then x += 1 end
\tif UserInputService:IsKeyDown(Enum.KeyCode.A) or UserInputService:IsKeyDown(Enum.KeyCode.Left) then x -= 1 end
\treturn x, y
end

local function readJump()
\tlocal ctxFolder = player:FindFirstChild(\"InputContexts\")
\tlocal charCtx = ctxFolder and ctxFolder:FindFirstChild(\"CharacterContext\")
\tlocal jumpAct = charCtx and charCtx:FindFirstChild(\"JumpAction\")
\tif jumpAct and jumpAct:IsA(\"InputAction\") and jumpAct:GetState() == true then
\t\treturn true
\tend
\tif UserInputService:GetFocusedTextBox() then
\t\treturn false
\tend
\treturn UserInputService:IsKeyDown(Enum.KeyCode.Space)
end

RunService:BindToAnimation(function()
\tlocal ch = player.Character
\tif not ch then return end
\tlocal cs = ch:FindFirstChildWhichIsA(\"ControlState\")
\tif not cs then return end
\tensureDeclared(cs)
\tlocal mx, my = readMove2D()
\tlocal cam = workspace.CurrentCamera
\tlocal look = Vector3.new(0, 0, -1)
\tif cam then
\t\tlocal lv = cam.CFrame.LookVector
\t\tlocal flat = Vector3.new(lv.X, 0, lv.Z)
\t\tif flat.Magnitude > 1e-4 then
\t\t\tlook = flat.Unit
\t\tend
\tend
\tlocal right = Vector3.new(-look.Z, 0, look.X)
\tlocal moveWorld = right * mx + look * my
\tif moveWorld.Magnitude > 1 then
\t\tmoveWorld = moveWorld.Unit
\tend
\tcs:UpdateFields({
\t\tMove = moveWorld,
\t\tJump = readJump(),
\t\tRotateToLookDirection = false,
\t\tLookDirection = look,
\t})
end, Enum.StepFrequency.Hz60, 100)

-- Minimal follow camera when CameraType is Custom and no Studio CameraModule is installed.
local camYaw, camPitch, camDist = 0, 0.35, 12
local dragging = false
UserInputService.InputBegan:Connect(function(input, gpe)
\tif not gpe and input.UserInputType == Enum.UserInputType.MouseButton2 then
\t\tdragging = true
\tend
end)
UserInputService.InputEnded:Connect(function(input)
\tif input.UserInputType == Enum.UserInputType.MouseButton2 then
\t\tdragging = false
\tend
end)
UserInputService.InputChanged:Connect(function(input, gpe)
\tif gpe then return end
\tif dragging and input.UserInputType == Enum.UserInputType.MouseMovement then
\t\tcamYaw -= input.Delta.X * 0.006
\t\tcamPitch = math.clamp(camPitch + input.Delta.Y * 0.006, -1.2, 1.35)
\telseif input.UserInputType == Enum.UserInputType.MouseWheel then
\t\tcamDist = math.clamp(camDist - input.Position.Z * 1.5, 4, 40)
\tend
end)
RunService:BindToRenderStep(\"cameraRenderUpdate\", Enum.RenderPriority.Camera.Value, function()
\tlocal cam = workspace.CurrentCamera
\tif not cam or cam.CameraType ~= Enum.CameraType.Custom then return end
\tlocal ch = player.Character
\tlocal root = ch and (ch:FindFirstChild(\"HumanoidRootPart\") or ch.PrimaryPart)
\tif not root then return end
\tlocal focus = root.Position + Vector3.new(0, 1.5, 0)
\tlocal rot = CFrame.Angles(0, camYaw, 0) * CFrame.Angles(-camPitch, 0, 0)
\tlocal pos = focus + (rot * Vector3.new(0, 0, camDist))
\tcam.Focus = CFrame.new(focus)
\tcam.CFrame = CFrame.lookAt(pos, focus)
end)
";

/// Built-in Server Authority `StarterPlayer.PlayerModule` fallback used when
/// `studio_dir()` is `None` (mobile / standalone desktop without Studio content).
/// Creates `InputContexts`, `ServerAuthorityServer`, and `ServerAuthorityClient`
/// so `ControlState` creation, client->server input streaming, and server-side
/// character control work cleanly without Roblox Studio installed.
pub fn insert_server_authority_fallback(doc: &mut Document) -> Vec<&'static str> {
    let root = doc.dom.root_ref();
    let sp = doc.find_child(root, "StarterPlayer").unwrap_or_else(|| {
        doc.dom.insert(root, InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer"))
    });
    if doc.prop(sp, "CreateDefaultPlayerModule") == Some(Variant::Bool(false))
        || child_named(doc, sp, "PlayerModule").is_some()
    {
        return Vec::new();
    }
    let enum_val = |ty: &str, name: &str| {
        Variant::Enum(rbx_dom_weak::types::Enum::from_u32(
            crate::doc::enum_item_value(ty, name).unwrap_or(0),
        ))
    };
    let run_ctx = |v: u32| Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v));

    let move_action = InstanceBuilder::new("InputAction")
        .with_name("MoveAction")
        .with_property("Type", enum_val("InputActionType", "Direction2D"))
        .with_property("Enabled", true)
        .with_child(
            InstanceBuilder::new("InputBinding")
                .with_name("KeyboardPrimaryBinding")
                .with_property("Up", enum_val("KeyCode", "W"))
                .with_property("Down", enum_val("KeyCode", "S"))
                .with_property("Left", enum_val("KeyCode", "A"))
                .with_property("Right", enum_val("KeyCode", "D")),
        )
        .with_child(
            InstanceBuilder::new("InputBinding")
                .with_name("KeyboardSecondaryBinding")
                .with_property("Up", enum_val("KeyCode", "Up"))
                .with_property("Down", enum_val("KeyCode", "Down"))
                .with_property("Left", enum_val("KeyCode", "Left"))
                .with_property("Right", enum_val("KeyCode", "Right")),
        )
        .with_child(
            InstanceBuilder::new("InputBinding")
                .with_name("GamepadBinding")
                .with_property("KeyCode", enum_val("KeyCode", "Thumbstick1")),
        );

    let jump_action = InstanceBuilder::new("InputAction")
        .with_name("JumpAction")
        .with_property("Type", enum_val("InputActionType", "Bool"))
        .with_property("Enabled", true)
        .with_child(
            InstanceBuilder::new("InputBinding")
                .with_name("KeyboardBinding")
                .with_property("KeyCode", enum_val("KeyCode", "Space")),
        )
        .with_child(
            InstanceBuilder::new("InputBinding")
                .with_name("GamepadBinding")
                .with_property("KeyCode", enum_val("KeyCode", "ButtonA")),
        );

    let input_contexts = InstanceBuilder::new("Folder")
        .with_name("InputContexts")
        .with_child(
            InstanceBuilder::new("InputContext")
                .with_name("CharacterContext")
                .with_property("Enabled", true)
                .with_property("Priority", 1000i32)
                .with_child(move_action)
                .with_child(jump_action),
        );

    let server_authority = InstanceBuilder::new("Folder")
        .with_name("ServerAuthority")
        .with_child(
            script("Script", "ServerAuthorityServer", SA_FALLBACK_SERVER.to_string())
                .with_property("RunContext", run_ctx(1))
                .with_property("Enabled", true),
        )
        .with_child(
            script("Script", "ServerAuthorityClient", SA_FALLBACK_CLIENT.to_string())
                .with_property("RunContext", run_ctx(2))
                .with_property("Enabled", true),
        );

    let pm = script("ModuleScript", "PlayerModule", SA_FALLBACK_PLAYER_MODULE.to_string())
        .with_child(
            script("Script", "PlayerScriptsLoader", "require(script.Parent)\n".to_string())
                .with_property("RunContext", run_ctx(2))
                .with_property("Enabled", true),
        )
        .with_child(
            script("Script", "InputSetup", SA_FALLBACK_INPUT_SETUP.to_string())
                .with_property("RunContext", run_ctx(1))
                .with_property("Enabled", true),
        )
        .with_child(input_contexts)
        .with_child(server_authority);

    let r = doc.dom.insert(sp, pm);
    doc.mark_tree(r);
    vec!["PlayerModule"]
}

fn insert_player_scripts_from(doc: &mut Document, root_dir: &Path) -> Result<Vec<&'static str>, String> {
    let root = doc.dom.root_ref();
    let sp = doc.find_child(root, "StarterPlayer").unwrap_or_else(|| {
        doc.dom.insert(
            root,
            InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer"),
        )
    });
    let sps = doc
        .find_child(sp, "StarterPlayerScripts")
        .unwrap_or_else(|| {
            doc.dom.insert(
                sp,
                InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"),
            )
        });
    let base = root_dir.join(PLAYER_SCRIPTS);
    let mut added = Vec::new();
    // The Input Action System layout: StarterPlayer.PlayerModule (see the
    // module docs). CreateDefaultPlayerModule false: the place forked it.
    let create_default = doc.prop(sp, "CreateDefaultPlayerModule") != Some(Variant::Bool(false));
    if input_action_system_on(doc) {
        let project = base.join("PlayerScripts.rbxp");
        let present = if let Some(rel) = vfs_rel(&project) {
            crate::studio_vfs::read_studio(&rel).is_some()
        } else {
            project.try_exists().map_err(|e| format!("{}: {e}", project.display()))?
        };
        if present {
            let tree = project_starter_player(&project, &base)?;
            for child in tree.children {
                if child.name == "StarterPlayerScripts" {
                    for c in child.children {
                        if c.name == "RbxCharacterSounds" && own_character_sounds(doc, sp, sps) {
                            continue;
                        }
                        if child_named(doc, sps, &c.name).is_none() {
                            added.push(if c.name == "RbxCharacterSounds" { "RbxCharacterSounds" } else { "StarterPlayerScripts" });
                            let r = doc.dom.insert(sps, c.builder());
                            doc.mark_tree(r);
                        }
                    }
                } else if child_named(doc, sp, &child.name).is_none()
                    && (create_default || child.name != "PlayerModule")
                {
                    added.push(if child.name == "PlayerModule" { "PlayerModule" } else { "StarterPlayer" });
                    let is_module = child.name == "PlayerModule";
                    let r = doc.dom.insert(sp, child.builder());
                    if is_module && crate::authority::mode(doc) == crate::authority::Mode::Server {
                        enable_server_authority(doc, r);
                    }
                    doc.mark_tree(r);
                }
            }
            return Ok(added);
        }
    }
    let mut add = |doc: &mut Document, name: &'static str, b: Option<InstanceBuilder>| {
        if child_named(doc, sps, name).is_some() {
            return;
        }
        if let Some(b) = b {
            let r = doc.dom.insert(sps, b);
            doc.mark_tree(r);
            added.push(name);
        }
    };
    add(
        doc,
        "PlayerScriptsLoader",
        read(&base.join("StarterPlayerScripts/PlayerScriptsLoader.lua"))
            .map(|s| script("LocalScript", "PlayerScriptsLoader", s)),
    );
    add(doc, "PlayerModule", player_module(root_dir));
    // Studio's loader file missing (a partial content folder) with a
    // module to load: rustudio's own loader.
    if child_named(doc, sps, "PlayerModule").is_some() {
        add(doc, "PlayerScriptsLoader", Some(script("LocalScript", "PlayerScriptsLoader", PLAYER_SCRIPTS_LOADER.to_string())));
    }
    let sounds = read(&base.join("StarterPlayerScriptsCommon/RbxCharacterSounds.lua")).map(|s| {
        let mut b = script("LocalScript", "RbxCharacterSounds", s);
        if let Some(ab) =
            read(&base.join("StarterPlayerScriptsCommon/RbxCharacterSounds/AtomicBinding.lua"))
        {
            b = b.with_child(script("ModuleScript", "AtomicBinding", ab));
        }
        b
    });
    if !own_character_sounds(doc, sp, sps) {
        add(doc, "RbxCharacterSounds", sounds);
    }
    Ok(added)
}

/// Reads a model file (binary or XML) into its own DOM.
fn read_model(path: &Path) -> Option<WeakDom> {
    let bytes = if let Some(rel) = vfs_rel(path) {
        crate::studio_vfs::read_studio(&rel)?.as_ref().clone()
    } else {
        std::fs::read(path).ok()?
    };
    Document::decode(&bytes).ok()
}

/// Moves the model file's top-level instance named `name` into `parent`.
fn insert_model(doc: &mut Document, path: &Path, name: &str, parent: Ref) -> Option<Ref> {
    let mut tmp = read_model(path)?;
    let top = tmp
        .root()
        .children()
        .iter()
        .copied()
        .find(|r| tmp.get_by_ref(*r).is_some_and(|i| i.name == name))?;
    tmp.transfer(top, &mut doc.dom, parent);
    doc.mark_tree(top);
    Some(top)
}

/// Default AvatarAbilities v1.1.0 library asset (DFStringRbxAvatarAbilitiesStudioBeta2ContentUri
/// from Roblox's live client flags, matching Studio's Character Controller Library).
const AVATAR_ABILITIES_FALLBACK_URI: &str = "rbxassetid://90046778086349";

const AVATAR_ABILITIES_SERVER_FALLBACK: &str = "require(\"@rbx/AvatarAbilities\").initializeServer()\n";

const ABILITY_MANAGER_SERVER_INIT_FALLBACK: &str = "\
local AvatarAbilities = require(\"@rbx/AvatarAbilities\")\n\
local actor = script.Parent\n\
local character = actor.Parent\n\
AvatarAbilities.initializeCharacter(character)\n";

const ABILITY_MANAGER_CLIENT_INIT_FALLBACK: &str = "\
local Players = game:GetService(\"Players\")\n\
local AvatarAbilities = require(\"@rbx/AvatarAbilities\")\n\
local actor = script.Parent\n\
local character = actor.Parent\n\
while not (character and character:IsA(\"Model\")) do\n\
\tlocal _, newParent = actor.AncestryChanged:Wait()\n\
\tcharacter = newParent\n\
end\n\
local player = Players:GetPlayerFromCharacter(character)\n\
while not player do\n\
\ttask.wait()\n\
\tplayer = Players:GetPlayerFromCharacter(character)\n\
end\n\
AvatarAbilities.initializeCharacter(character)\n";

/// Whether the place opted into Roblox's Luau Character Controller Library
/// (`AvatarAbilityRules.CharacterControllerMode == LuaCharacterController` (1)
/// or `StarterPlayer.LuaCharacterController == LuaCharacterController` (3)).
pub fn lua_character_controller_on(doc: &Document) -> bool {
    let root = doc.dom.root_ref();
    if let Some(avs) = doc.find_child(root, "AvatarSettings") {
        for r in doc.dom.descendants_of(avs) {
            if r.class == "AvatarAbilityRules" {
                if crate::doc::enum_u32(doc.prop(r.referent(), "CharacterControllerMode")) == Some(1) {
                    return true;
                }
            }
        }
    }
    if let Some(sp) = doc.find_child(root, "StarterPlayer") {
        if crate::doc::enum_u32(doc.prop(sp, "LuaCharacterController")) == Some(3) {
            return true;
        }
    }
    false
}

/// Whether any script in the place requires `@rbx/AvatarAbilities` or the place
/// enables the Luau Character Controller Library.
pub fn uses_rbx_avatar_abilities(doc: &Document) -> bool {
    if lua_character_controller_on(doc) {
        return true;
    }
    let root = doc.dom.root_ref();
    doc.dom.descendants_of(root).any(|inst| {
        matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript")
            && matches!(
                inst.properties.get(&crate::ukey!("Source")),
                Some(Variant::String(s)) if s.contains("@rbx/AvatarAbilities")
            )
    })
}

/// Mounts `PlatformLibraries.rbx.AvatarAbilities` (and `AvatarAbilitiesServerScript`
/// in `ServerScriptService` when LuaCharacterController is enabled) before Play
/// replicates the DataModel to clients.
pub fn insert_platform_libraries(doc: &mut Document) -> Result<Vec<&'static str>, String> {
    let lcc = lua_character_controller_on(doc);
    if !lcc && !uses_rbx_avatar_abilities(doc) {
        return Ok(Vec::new());
    }
    let root = doc.dom.root_ref();
    let pl = doc.find_child(root, "PlatformLibraries").unwrap_or_else(|| {
        let r = doc.dom.insert(
            root,
            InstanceBuilder::new("PlatformLibraries").with_name("PlatformLibraries"),
        );
        doc.mark_tree(r);
        r
    });
    let rbx_folder = child_named(doc, pl, "rbx").unwrap_or_else(|| {
        let r = doc.dom.insert(pl, InstanceBuilder::new("Folder").with_name("rbx"));
        doc.mark_tree(r);
        r
    });
    let mut added = Vec::new();
    if child_named(doc, rbx_folder, "AvatarAbilities").is_none() {
        let place_id = match doc.prop(root, "PlaceId") {
            Some(Variant::Int64(n)) => n,
            _ => 0,
        };
        let uri = crate::client_flags::current()
            .and_then(|f| f.string("RbxAvatarAbilitiesStudioBeta2ContentUri", place_id))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| AVATAR_ABILITIES_FALLBACK_URI.to_string());
        let bytes = crate::assets::content_blocking(&uri)
            .map_err(|e| format!("AvatarAbilities ({uri}): {e}"))?;
        let mut tmp = Document::decode(&bytes)
            .map_err(|e| format!("AvatarAbilities ({uri}): decode failed: {e}"))?;
        let top = tmp
            .root()
            .children()
            .iter()
            .copied()
            .find(|r| tmp.get_by_ref(*r).is_some_and(|i| i.name == "AvatarAbilities"))
            .or_else(|| tmp.root().children().first().copied())
            .ok_or_else(|| format!("AvatarAbilities ({uri}): empty model"))?;
        if let Some(i) = tmp.get_by_ref_mut(top) {
            i.name = "AvatarAbilities".to_string();
        }
        tmp.transfer(top, &mut doc.dom, rbx_folder);
        doc.mark_tree(top);
        added.push("PlatformLibraries.rbx.AvatarAbilities");
    }
    if lcc {
        let sss = doc.find_child(root, "ServerScriptService").unwrap_or_else(|| {
            let r = doc.dom.insert(
                root,
                InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"),
            );
            doc.mark_tree(r);
            r
        });
        if child_named(doc, sss, "AvatarAbilitiesServerScript").is_none() {
            let from_studio = studio_dir().and_then(|dir| {
                insert_model(
                    doc,
                    &dir.join("content/avatar/abilities/AvatarAbilitiesServerScript.rbxm"),
                    "AvatarAbilitiesServerScript",
                    sss,
                )
            });
            if from_studio.is_none() {
                let r = doc.dom.insert(
                    sss,
                    script(
                        "Script",
                        "AvatarAbilitiesServerScript",
                        AVATAR_ABILITIES_SERVER_FALLBACK.to_string(),
                    ),
                );
                doc.mark_tree(r);
            }
            added.push("AvatarAbilitiesServerScript");
        }
    }
    Ok(added)
}

/// Inserts `AbilityManagerActor` into a newly spawned character when the place
/// uses Roblox's Luau Character Controller Library (`AvatarAbilities`).
fn insert_ability_manager_actor(doc: &mut Document, character: Ref) -> bool {
    if child_named(doc, character, "AbilityManagerActor").is_some() {
        return false;
    }
    if let Some(root_dir) = studio_dir() {
        if insert_model(
            doc,
            &root_dir.join("content/avatar/abilities/AbilityManagerActor.rbxm"),
            "AbilityManagerActor",
            character,
        )
        .is_some()
        {
            return true;
        }
    }
    let actor = doc.dom.insert(
        character,
        InstanceBuilder::new("Actor")
            .with_name("AbilityManagerActor")
            .with_child(script(
                "Script",
                "ServerInitialize",
                ABILITY_MANAGER_SERVER_INIT_FALLBACK.to_string(),
            ))
            .with_child(script(
                "LocalScript",
                "ClientInitialize",
                ABILITY_MANAGER_CLIENT_INIT_FALLBACK.to_string(),
            )),
    );
    doc.mark_tree(actor);
    true
}

/// Adds Health and Animate to a new character (after StarterCharacterScripts
/// were copied in, so a place's own Health / Animate stays). Returns the names added.
pub fn insert_character_scripts(
    doc: &mut Document,
    character: Ref,
    rig: RigType,
) -> Vec<&'static str> {
    let mut added = Vec::new();
    if lua_character_controller_on(doc) && insert_ability_manager_actor(doc, character) {
        added.push("AbilityManagerActor");
    }
    let Some(root_dir) = studio_dir() else {
        return added;
    };
    let avatar = root_dir.join("content/avatar/scripts");
    if child_named(doc, character, "Health").is_none()
        && insert_model(
            doc,
            &avatar.join("humanoidHealthRegenScript.rbxmx"),
            "Health",
            character,
        )
        .is_some()
    {
        added.push("Health");
    }
    let animate = if crate::authority::mode(doc) == crate::authority::Mode::Server {
        insert_server_authority_animate(doc, &root_dir, character, rig)
    } else {
        insert_animate(doc, character, rig)
    };
    if animate {
        added.push("Animate");
    }
    added
}

/// AuthorityMode Server: the character's Animate is Roblox's
/// server-authority one (measured in Studio 0.749): a ModuleScript
/// `Animate` (`content/avatar/scripts/humanoidAnimateSAuth/
/// humanoidAnimateSAuth.lua`) started by two Scripts under it,
/// `RunAnimate.Server` (RunContext Server) and `RunAnimate.Client`
/// (RunContext Client), with the classic Animate's configuration children
/// (cheer … wave, mood with their Animations, PlayEmote,
/// ScaleDampeningPercent) and a `MoodsEnabled` StringValue (its value is an
/// estimate: the script never reads it).
fn insert_server_authority_animate(doc: &mut Document, root_dir: &Path, character: Ref, rig: RigType) -> bool {
    if child_named(doc, character, "Animate").is_some() {
        return false;
    }
    let dir = root_dir.join("content/avatar/scripts/humanoidAnimateSAuth");
    let (Some(main), Some(server), Some(client)) = (
        read(&dir.join("humanoidAnimateSAuth.lua")),
        read(&dir.join("RunAnimate.Server.lua")),
        read(&dir.join("RunAnimate.Client.lua")),
    ) else {
        // (An install without it: the classic Animate.)
        return insert_animate(doc, character, rig);
    };
    if !insert_animate(doc, character, rig) {
        return false;
    }
    let Some(animate) = child_named(doc, character, "Animate") else { return false };
    if let Some(i) = doc.dom.get_by_ref_mut(animate) {
        i.class = rbx_dom_weak::ustr("ModuleScript");
        let source = rbx_dom_weak::ustr("Source");
        i.properties.retain(|k, _| *k == source || k.as_str() == "Name");
        i.properties.insert(source, Variant::String(main));
    }
    let run_context = |v: u32| Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v));
    for (name, source, ctx) in [("RunAnimate.Server", server, 1), ("RunAnimate.Client", client, 2)] {
        let r = doc.dom.insert(animate, script("Script", name, source).with_property("RunContext", run_context(ctx)));
        doc.mark_tree(r);
    }
    if child_named(doc, animate, "MoodsEnabled").is_none() {
        let r = doc.dom.insert(
            animate,
            InstanceBuilder::new("StringValue")
                .with_name("MoodsEnabled")
                .with_property("Value", Variant::String("Moods are currently disabled for server authority".into())),
        );
        doc.mark_tree(r);
    }
    doc.mark_tree(animate);
    true
}

/// Adds the Animate LocalScript for `rig` to a character that has none
/// (Studio's CreateHumanoidModelFromDescription models carry it, without
/// Health). True when it was added.
pub fn insert_animate(doc: &mut Document, character: Ref, rig: RigType) -> bool {
    let Some(root_dir) = studio_dir() else {
        return false;
    };
    let animate = match rig {
        RigType::R15 => "humanoidAnimateR15_DEPRECATED_20260813.rbxm",
        RigType::R6 => "humanoidAnimatePlayEmote.rbxm",
    };
    child_named(doc, character, "Animate").is_none()
        && insert_model(doc, &root_dir.join("content/avatar/scripts").join(animate), "Animate", character).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A place whose Workspace.PlayerScriptsUseInputActionSystem is `state`
    /// (Enum.RolloutState Default 0, Disabled 1, Enabled 2).
    fn place_with_flag(state: u32) -> Document {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        d.dom.insert(
            root,
            InstanceBuilder::new("Workspace").with_name("Workspace").with_property(
                "PlayerScriptsUseInputActionSystem",
                rbx_dom_weak::types::Enum::from_u32(state),
            ),
        );
        d
    }

    /// An install with both layouts: the Input Action System project
    /// (PlayerScripts.rbxp + its InputContexts.rbxp) and the classic folders.
    fn install_with_both_layouts(root: &Path) {
        let base = root.join(PLAYER_SCRIPTS);
        let w = |p: PathBuf, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        w(base.join("StarterPlayer/PlayerModule/init.lua"), "return {}");
        w(base.join("StarterPlayer/PlayerModule/PlayerScriptsLoader.client.lua"), "return");
        w(base.join("StarterPlayerScripts/PlayerScriptsLoader.lua"), "-- loader");
        w(base.join("StarterPlayerScripts/PlayerModule.module.lua"), "return {}");
        w(base.join("StarterPlayerScripts/PlayerModule.module/CameraModule.lua"), "return {}");
        w(base.join("StarterPlayerScripts/PlayerModule.module/ControlModule.lua"), "return {}");
        w(base.join("StarterPlayerScriptsCommon/RbxCharacterSounds.lua"), "-- sounds");
        w(base.join("StarterPlayerScriptsCommon/RbxCharacterSounds/AtomicBinding.lua"), "return {}");
        w(base.join("PlayerScripts.rbxp"), r#"{
            "instanceHierarchy": {"tree": {"StarterPlayer": {
                "$path": "StarterPlayer",
                "StarterPlayerScripts": {"RbxCharacterSounds": {"$className": "LocalScript",
                    "$path": "StarterPlayerScriptsCommon/RbxCharacterSounds.lua",
                    "AtomicBinding": {"$path": "StarterPlayerScriptsCommon/RbxCharacterSounds/AtomicBinding.lua"}}},
                "PlayerModule": {"InputContexts": {"$path": "InputContexts.rbxp"}}
            }}}
        }"#);
        w(base.join("InputContexts.rbxp"), r#"{
            "instanceHierarchy": {"tree": {"$className": "Folder",
                "CharacterContext": {"$className": "InputContext",
                    "Jump": {"$className": "InputAction",
                        "Keyboard": {"$className": "InputBinding", "$properties": {"KeyCode": "Space"}}}}
            }}
        }"#);
    }

    /// No Studio content: a place's own PlayerModule in StarterPlayerScripts
    /// still gets a PlayerScriptsLoader, rustudio's, so the fork runs; a place
    /// without a module, or with its own loader, gets nothing; a second call
    /// adds nothing.
    #[test]
    fn own_player_module_gets_a_loader_without_studio_content() {
        let mut d = Document::new_place();
        assert!(insert_own_loader(&mut d).is_empty());
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
        d.dom.insert(sps, InstanceBuilder::new("ModuleScript").with_name("PlayerModule"));
        assert_eq!(insert_own_loader(&mut d), vec!["PlayerScriptsLoader"]);
        let loader = child_named(&d, sps, "PlayerScriptsLoader").unwrap();
        assert_eq!(d.class_of(loader).as_deref(), Some("LocalScript"));
        assert!(matches!(d.prop(loader, "Source"), Some(Variant::String(s)) if s.contains("require(playerModule)")));
        assert!(insert_own_loader(&mut d).is_empty());
        let mut own = Document::new_place();
        let sp = own.find_child(own.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = own.find_child(sp, "StarterPlayerScripts").unwrap();
        own.dom.insert(sps, InstanceBuilder::new("ModuleScript").with_name("PlayerModule"));
        own.dom.insert(sps, InstanceBuilder::new("LocalScript").with_name("PlayerScriptsLoader"));
        assert!(insert_own_loader(&mut own).is_empty());
    }

    /// Which layout a place gets is Workspace.PlayerScriptsUseInputActionSystem:
    /// Default (a new place, or no Workspace at all) and Disabled are the
    /// classic PlayerScriptsLoader + PlayerModule + RbxCharacterSounds in
    /// StarterPlayerScripts, as Roblox's client gives every place without the
    /// opt-in (rollout phase 1); Enabled is StarterPlayer.PlayerModule, left
    /// out when CreateDefaultPlayerModule is false.
    #[test]
    fn player_scripts_layout_follows_the_rollout_flag() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("rustudio-player-layout-{}-{unique}", std::process::id()));
        install_with_both_layouts(&root);
        let classic = ["PlayerScriptsLoader", "PlayerModule", "RbxCharacterSounds"];
        let check = |mut d: Document, expect: &[&str], classic_tree: bool| {
            let added = insert_player_scripts_from(&mut d, &root).unwrap();
            assert_eq!(added, expect);
            let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
            let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
            let n = |p: Ref, name: &str| child_named(&d, p, name);
            let class = |r: Ref| d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
            assert_eq!(n(sps, "PlayerScriptsLoader").is_some(), classic_tree);
            assert_eq!(n(sp, "PlayerModule").is_some(), !classic_tree && expect.contains(&"PlayerModule"));
            if classic_tree && expect.contains(&"PlayerModule") {
                let pm = n(sps, "PlayerModule").unwrap();
                assert_eq!(class(pm), "ModuleScript");
                assert!(n(pm, "CameraModule").is_some() && n(pm, "ControlModule").is_some());
                assert_eq!(class(n(sps, "PlayerScriptsLoader").unwrap()), "LocalScript");
            }
            if !classic_tree && expect.contains(&"PlayerModule") {
                let pm = n(sp, "PlayerModule").unwrap();
                assert_eq!(class(n(pm, "PlayerScriptsLoader").unwrap()), "Script");
                assert!(n(n(pm, "InputContexts").unwrap(), "CharacterContext").is_some());
            }
            let sounds = n(sps, "RbxCharacterSounds").unwrap();
            assert!(n(sounds, "AtomicBinding").is_some());
            // A second call adds nothing.
            assert!(insert_player_scripts_from(&mut d, &root).unwrap().is_empty());
        };
        check(Document::empty(), &classic, true);
        check(place_with_flag(0), &classic, true);
        check(place_with_flag(1), &classic, true);
        check(place_with_flag(2), &["PlayerModule", "RbxCharacterSounds"], false);
        // Enabled, the default module turned off: the place brings its own.
        let mut d = place_with_flag(2);
        let root_ref = d.dom.root_ref();
        d.dom.insert(
            root_ref,
            InstanceBuilder::new("StarterPlayer")
                .with_name("StarterPlayer")
                .with_property("CreateDefaultPlayerModule", false),
        );
        check(d, &["RbxCharacterSounds"], false);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A place with character sounds of its own gets no RbxCharacterSounds,
    /// in either layout: its own RbxCharacterSounds in StarterPlayerScripts
    /// or StarterCharacterScripts, or a fork of the old character `Sound`
    /// script in StarterCharacterScripts or its StarterCharacter (Roblox:
    /// "you won't get the new system if you forked the old one").
    #[test]
    fn own_character_sounds_keep_roblox_s_out() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("rustudio-own-sounds-{}-{unique}", std::process::id()));
        install_with_both_layouts(&root);
        let place = |flag: u32, holder: &str, name: &str| {
            let mut d = place_with_flag(flag);
            let root_ref = d.dom.root_ref();
            let folder = |n: &str| {
                let class = if n == "StarterCharacter" { "Model" } else { n };
                let mut b = InstanceBuilder::new(class).with_name(n);
                if n == holder {
                    let script_class = if name == "Sound" { "Script" } else { "LocalScript" };
                    b = b.with_child(InstanceBuilder::new(script_class).with_name(name));
                }
                b
            };
            d.dom.insert(
                root_ref,
                InstanceBuilder::new("StarterPlayer")
                    .with_name("StarterPlayer")
                    .with_child(folder("StarterPlayerScripts"))
                    .with_child(folder("StarterCharacterScripts"))
                    .with_child(folder("StarterCharacter")),
            );
            d
        };
        let roblox_sounds = |d: &Document| {
            let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
            let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
            child_named(d, sps, "RbxCharacterSounds").filter(|r| child_named(d, *r, "AtomicBinding").is_some())
        };
        for flag in [0, 2] {
            for (holder, name) in [
                ("StarterPlayerScripts", "RbxCharacterSounds"),
                ("StarterCharacterScripts", "RbxCharacterSounds"),
                ("StarterCharacterScripts", "Sound"),
                ("StarterCharacter", "Sound"),
            ] {
                let mut d = place(flag, holder, name);
                let added = insert_player_scripts_from(&mut d, &root).unwrap();
                assert!(!added.contains(&"RbxCharacterSounds"), "{flag} {holder}.{name}: {added:?}");
                assert!(roblox_sounds(&d).is_none(), "{flag} {holder}.{name}");
            }
            // Without any of its own: Roblox's.
            let mut d = place(flag, "StarterCharacterScripts", "Health");
            let added = insert_player_scripts_from(&mut d, &root).unwrap();
            assert!(added.contains(&"RbxCharacterSounds"), "{flag}: {added:?}");
            assert!(roblox_sounds(&d).is_some(), "{flag}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn custom_player_module_coexists_with_the_input_action_system() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("rustudio-custom-player-{unique}"));
        let base = root.join(PLAYER_SCRIPTS);
        let module = base.join("StarterPlayer/PlayerModule");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("init.lua"), "return 'default'").unwrap();
        std::fs::write(module.join("PlayerScriptsLoader.client.lua"), "return").unwrap();
        std::fs::write(
            base.join("PlayerScripts.rbxp"),
            r#"{"instanceHierarchy":{"tree":{"StarterPlayer":{"$path":"StarterPlayer"}}}}"#,
        )
        .unwrap();
        std::fs::create_dir(base.join("StarterPlayerScripts")).unwrap();
        std::fs::write(
            base.join("StarterPlayerScripts/PlayerScriptsLoader.lua"),
            "return",
        )
        .unwrap();

        let mut doc = Document::new_place();
        let starter = doc.find_child(doc.dom.root_ref(), "StarterPlayer").unwrap();
        let scripts = doc.find_child(starter, "StarterPlayerScripts").unwrap();
        let custom = doc.dom.insert(
            scripts,
            script("ModuleScript", "PlayerModule", "return 'custom'".into()),
        );

        let mut legacy = doc.clone_for_play("legacy".into());
        let workspace = legacy.workspace().unwrap();
        legacy.dom.get_by_ref_mut(workspace).unwrap().properties.insert(
            "PlayerScriptsUseInputActionSystem".into(),
            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
        );
        let modern_ws = doc.workspace().unwrap();
        doc.dom.get_by_ref_mut(modern_ws).unwrap().properties.insert(
            "PlayerScriptsUseInputActionSystem".into(),
            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)),
        );
        let legacy_added = insert_player_scripts_from(&mut legacy, &root);
        let modern_added = insert_player_scripts_from(&mut doc, &root);
        std::fs::remove_dir_all(root).unwrap();

        assert_eq!(legacy_added.unwrap(), ["PlayerScriptsLoader"]);
        let legacy_starter = legacy.find_child(legacy.dom.root_ref(), "StarterPlayer").unwrap();
        assert!(child_named(&legacy, legacy_starter, "PlayerModule").is_none());
        assert_eq!(modern_added.unwrap(), ["PlayerModule"]);
        assert_eq!(child_named(&doc, scripts, "PlayerModule"), Some(custom));
        assert!(child_named(&doc, scripts, "PlayerScriptsLoader").is_none());
        let default_module = child_named(&doc, starter, "PlayerModule").unwrap();
        assert!(child_named(&doc, default_module, "PlayerScriptsLoader").is_some());
    }

    #[test]
    fn project_imports_input_contexts_with_properties_and_rejects_missing_sources() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("rustudio-player-project-{}-{unique}", std::process::id()));
        let base = root.join(PLAYER_SCRIPTS);
        let module = base.join("StarterPlayer/PlayerModule");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("init.lua"), "return {}").unwrap();
        std::fs::write(module.join("PlayerScriptsLoader.client.lua"), "return").unwrap();
        std::fs::write(base.join("PlayerScripts.rbxp"), r#"{
            "instanceHierarchy": {"tree": {"StarterPlayer": {
                "$path": "StarterPlayer",
                "PlayerModule": {
                    "InputContexts": {"$path": "input/InputContexts.rbxp",
                        "CharacterContext": {"$properties": {"Priority": 250}}}
                }
            }}}
        }"#).unwrap();

        let mut doc = place_with_flag(2);
        let err = insert_player_scripts_from(&mut doc, &root).unwrap_err();
        let sp = doc.find_child(doc.dom.root_ref(), "StarterPlayer").unwrap();
        assert!(err.contains("InputContexts.rbxp"));
        assert!(child_named(&doc, sp, "PlayerModule").is_none());

        let input = base.join("input");
        std::fs::create_dir(&input).unwrap();
        std::fs::write(input.join("InputContexts.rbxp"), r#"{
            "instanceHierarchy": {"tree": {"$className": "Folder",
                "CharacterContext": {"$className": "InputContext",
                    "$properties": {"Priority": 150, "Sink": true},
                    "Move": {"$className": "InputAction",
                        "$properties": {"Type": "Direction2D", "Enabled": false},
                        "Keyboard": {"$className": "InputBinding",
                            "$properties": {"Up": "W"}},
                        "Gamepad": {"$className": "InputBinding",
                            "$properties": {"KeyCode": "Thumbstick1", "Vector2Scale": [2, -3]}}
                    }
                }
            }}
        }"#).unwrap();
        let result = insert_player_scripts_from(&mut doc, &root);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(result.unwrap(), vec!["PlayerModule"]);
        let child = |r, name| child_named(&doc, r, name).unwrap();
        let pm = child(sp, "PlayerModule");
        let ctx = child(child(pm, "InputContexts"), "CharacterContext");
        assert_eq!(doc.prop(ctx, "Priority"), Some(Variant::Int32(250)));
        assert_eq!(doc.prop(ctx, "Sink"), Some(Variant::Bool(true)));
        let action = child(ctx, "Move");
        assert_eq!(doc.prop(action, "Enabled"), Some(Variant::Bool(false)));
        let enum_of = |r, prop| crate::doc::enum_u32(doc.prop(r, prop));
        let key = |name| crate::doc::enum_item_value("KeyCode", name);
        assert_eq!(enum_of(child(action, "Keyboard"), "Up"), key("W"));
        let gamepad = child(action, "Gamepad");
        assert_eq!(enum_of(gamepad, "KeyCode"), key("Thumbstick1"));
        assert_eq!(doc.prop(gamepad, "Vector2Scale"), Some(Variant::Vector2(
            rbx_dom_weak::types::Vector2::new(2.0, -3.0),
        )));
    }

    #[test]
    fn default_scripts_from_studio_folder() {
        let Some(_) = studio_dir() else { return }; // no Studio install on this machine
        fn len(d: &Document, r: Ref) -> usize {
            match d.prop(r, "Source") {
                Some(Variant::String(s)) => s.len(),
                _ => 0,
            }
        }
        // A new place (PlayerScriptsUseInputActionSystem Default): the
        // classic PlayerScripts, what Roblox's client gives it today.
        let mut d = Document::empty();
        let added = insert_player_scripts(&mut d).unwrap();
        assert_eq!(added, vec!["PlayerScriptsLoader", "PlayerModule", "RbxCharacterSounds"]);
        {
            let root = d.dom.root_ref();
            let sp = d.find_child(root, "StarterPlayer").unwrap();
            let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
            let n = |p: Ref, name: &str| child_named(&d, p, name);
            let class = |r: Ref| d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
            assert!(n(sp, "PlayerModule").is_none());
            assert_eq!(class(n(sps, "PlayerScriptsLoader").unwrap()), "LocalScript");
            let pm = n(sps, "PlayerModule").unwrap();
            assert_eq!(class(pm), "ModuleScript");
            let cam = n(pm, "CameraModule").unwrap();
            assert!(n(cam, "ZoomController").and_then(|z| n(z, "Popper")).is_some());
            assert!(n(cam, "VRCameraTeleportDetector.spec").is_none());
            assert_eq!(class(n(pm, "ControlModule").unwrap()), "ModuleScript");
            // (A Folder in this layout: OldPlayerScripts.rbxp's CommonUtils.)
            let utils = n(pm, "CommonUtils").unwrap();
            assert_eq!(class(utils), "Folder");
            assert_eq!(class(n(utils, "CharacterUtil").unwrap()), "ModuleScript");
            assert!(n(pm, "InputContexts").is_none() && n(pm, "PlayerScriptsLoader").is_none());
            assert!(n(n(sps, "RbxCharacterSounds").unwrap(), "AtomicBinding").is_some());
            assert!(len(&d, pm) > 100 && len(&d, cam) > 20_000);
            assert!(insert_player_scripts(&mut d).unwrap().is_empty());
        }
        // The flag Enabled: the Input Action System layout.
        let mut d = place_with_flag(2);
        let added = insert_player_scripts(&mut d).unwrap();
        assert_eq!(added, vec!["PlayerModule", "RbxCharacterSounds"]);
        let root = d.dom.root_ref();
        let sp = d.find_child(root, "StarterPlayer").unwrap();
        let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
        let n = |p: Ref, name: &str| child_named(&d, p, name);
        let class = |r: Ref| d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
        let enum_of = |r: Ref, k: &str| crate::doc::enum_u32(d.prop(r, k));
        // Studio's live tree at Play (0.747): StarterPlayer.PlayerModule, the
        // sounds script alone in StarterPlayerScripts.
        assert!(n(sps, "PlayerModule").is_none() && n(sps, "PlayerScriptsLoader").is_none());
        let sounds = n(sps, "RbxCharacterSounds").unwrap();
        assert_eq!(class(sounds), "LocalScript");
        assert!(n(sounds, "AtomicBinding").is_some());
        let pm = n(sp, "PlayerModule").unwrap();
        assert_eq!(class(pm), "ModuleScript");
        let cam = n(pm, "CameraModule").unwrap();
        assert_eq!(class(cam), "ModuleScript");
        assert!(n(cam, "ZoomController").and_then(|z| n(z, "Popper")).is_some());
        assert!(n(cam, "VRCameraTeleportDetector.spec").is_none());
        assert_eq!(class(n(pm, "CommonUtils").unwrap()), "ModuleScript");
        let loader = n(pm, "PlayerScriptsLoader").unwrap();
        assert_eq!((class(loader).as_str(), enum_of(loader, "RunContext")), ("Script", Some(2)));
        let setup = n(pm, "InputSetup").unwrap();
        assert_eq!((class(setup).as_str(), enum_of(setup, "RunContext")), ("Script", Some(1)));
        let auth = n(n(pm, "ServerAuthority").unwrap(), "ServerAuthorityClient").unwrap();
        assert_eq!(d.prop(auth, "Enabled"), Some(Variant::Bool(false)));
        let ctx = n(n(pm, "InputContexts").unwrap(), "CharacterContext").unwrap();
        assert_eq!(class(ctx), "InputContext");
        let mv = n(ctx, "MoveAction").unwrap();
        assert_eq!(class(mv), "InputAction");
        let kb = n(mv, "KeyboardPrimaryBinding").unwrap();
        assert_eq!(class(kb), "InputBinding");
        let key = |name: &str| crate::doc::enum_item_value("KeyCode", name);
        assert_eq!(enum_of(kb, "Up"), key("W"));
        assert_eq!(enum_of(kb, "Left"), key("A"));
        assert!(len(&d, pm) > 100 && len(&d, cam) > 20_000);
        // A second call keeps what is there.
        assert!(insert_player_scripts(&mut d).unwrap().is_empty());
        let ch = d
            .dom
            .insert(root, InstanceBuilder::new("Model").with_name("Player"));
        assert_eq!(
            insert_character_scripts(&mut d, ch, RigType::R15),
            vec!["Health", "Animate"]
        );
        let anim = child_named(&d, ch, "Animate").unwrap();
        assert_eq!(len(&d, anim), 28802);
        assert!(child_named(&d, anim, "walk").is_some());
    }

    /// AuthorityMode Server: the PlayerModule's ServerAuthority scripts run
    /// (Studio 0.749: both `Enabled` at Play); an
    /// Automatic place keeps them off, as the project file has them.
    #[test]
    fn server_authority_enables_the_player_module_scripts() {
        let Some(_) = studio_dir() else { return }; // no Studio install on this machine
        let enabled = |server: bool| {
            let mut d = place_with_flag(2);
            if server {
                crate::authority::set_server(&mut d);
            }
            insert_player_scripts(&mut d).unwrap();
            let root = d.dom.root_ref();
            let sp = d.find_child(root, "StarterPlayer").unwrap();
            let sa = child_named(&d, child_named(&d, sp, "PlayerModule").unwrap(), "ServerAuthority").unwrap();
            ["ServerAuthorityServer", "ServerAuthorityClient"].map(|n| {
                d.prop(child_named(&d, sa, n).unwrap(), "Enabled") == Some(Variant::Bool(true))
            })
        };
        assert_eq!(enabled(true), [true, true]);
        assert_eq!(enabled(false), [false, false]);
        // Server alone asks for the Input Action System layout.
        let mut d = place_with_flag(1);
        crate::authority::set_server(&mut d);
        let ws = d.workspace().unwrap();
        d.dom.get_by_ref_mut(ws).unwrap().properties.insert(
            rbx_dom_weak::ustr("PlayerScriptsUseInputActionSystem"),
            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
        );
        assert!(input_action_system_on(&d));
    }

    /// AuthorityMode Server (Studio 0.749): the character gets the
    /// server-authority Animate.
    #[test]
    fn server_authority_characters_get_the_server_authority_animate() {
        let Some(_) = studio_dir() else { return };
        let animate = |server: bool| {
            let mut d = Document::new_place();
            if server {
                crate::authority::set_server(&mut d);
            }
            let ws = d.workspace().unwrap();
            let ch = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
            insert_character_scripts(&mut d, ch, RigType::R15);
            (d, ch)
        };
        let (d, ch) = animate(true);
        let a = child_named(&d, ch, "Animate").unwrap();
        assert_eq!(d.class_of(a).unwrap().as_str(), "ModuleScript");
        for (name, ctx) in [("RunAnimate.Server", 1), ("RunAnimate.Client", 2)] {
            let s = child_named(&d, a, name).unwrap();
            assert_eq!(d.class_of(s).unwrap().as_str(), "Script");
            assert_eq!(crate::doc::enum_u32(d.prop(s, "RunContext")), Some(ctx));
        }
        for name in ["idle", "walk", "mood", "PlayEmote", "ScaleDampeningPercent", "MoodsEnabled"] {
            assert!(child_named(&d, a, name).is_some(), "{name}");
        }
        assert!(matches!(d.prop(a, "Source"), Some(Variant::String(s)) if s.contains("BindToAnimation")));
        let (d, ch) = animate(false);
        let a = child_named(&d, ch, "Animate").unwrap();
        assert_eq!(d.class_of(a).unwrap().as_str(), "LocalScript");
    }

    #[test]
    fn server_authority_fallback_installs_without_studio_dir() {
        let mut d = Document::new_place();
        crate::authority::set_server(&mut d);
        let added = insert_server_authority_fallback(&mut d);
        assert_eq!(added, vec!["PlayerModule"]);
        let root = d.dom.root_ref();
        let sp = d.find_child(root, "StarterPlayer").unwrap();
        let pm = child_named(&d, sp, "PlayerModule").unwrap();
        let sa = child_named(&d, pm, "ServerAuthority").unwrap();
        let srv = child_named(&d, sa, "ServerAuthorityServer").unwrap();
        let cli = child_named(&d, sa, "ServerAuthorityClient").unwrap();
        assert_eq!(crate::doc::enum_u32(d.prop(srv, "RunContext")), Some(1));
        assert_eq!(crate::doc::enum_u32(d.prop(cli, "RunContext")), Some(2));
        assert_eq!(d.prop(srv, "Enabled"), Some(Variant::Bool(true)));
        assert_eq!(d.prop(cli, "Enabled"), Some(Variant::Bool(true)));
        let ctx = child_named(&d, child_named(&d, pm, "InputContexts").unwrap(), "CharacterContext").unwrap();
        assert!(child_named(&d, ctx, "MoveAction").is_some());
        assert!(child_named(&d, ctx, "JumpAction").is_some());
        assert!(insert_server_authority_fallback(&mut d).is_empty());

        let mut d2 = Document::new_place();
        let sp2 = d2.find_child(d2.dom.root_ref(), "StarterPlayer").unwrap();
        d2.dom.get_by_ref_mut(sp2).unwrap().properties.insert(
            rbx_dom_weak::ustr("CreateDefaultPlayerModule"),
            Variant::Bool(false),
        );
        assert!(insert_server_authority_fallback(&mut d2).is_empty());
    }

    #[test]
    fn fallback_player_scripts_install_without_studio_dir() {
        let mut d = Document::new_place();
        let added = insert_fallback_player_scripts(&mut d);
        assert_eq!(added, vec!["PlayerModule", "PlayerScriptsLoader"]);
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
        let pm = child_named(&d, sps, "PlayerModule").unwrap();
        let loader = child_named(&d, sps, "PlayerScriptsLoader").unwrap();
        assert_eq!(d.class_of(pm).as_deref(), Some("ModuleScript"));
        assert_eq!(d.class_of(loader).as_deref(), Some("LocalScript"));
        let src = match d.prop(pm, "Source") {
            Some(Variant::String(s)) => s,
            other => panic!("unexpected Source: {other:?}"),
        };
        assert!(src.contains("function PlayerModule:GetControls()"));
        assert!(src.contains("function Controls:Disable()"));
        assert!(src.contains("function Controls:Enable("));
        assert!(src.contains("function PlayerModule:GetCameras()"));
        assert!(src.contains("TouchGui"));
        // Idempotent on second call.
        assert!(insert_fallback_player_scripts(&mut d).is_empty());

        // Custom PlayerModule in StarterPlayerScripts is preserved and gets a loader.
        let mut custom = Document::new_place();
        let sp = custom.find_child(custom.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = custom.find_child(sp, "StarterPlayerScripts").unwrap();
        let own_pm = custom.dom.insert(
            sps,
            script("ModuleScript", "PlayerModule", "return 'custom'".into()),
        );
        assert_eq!(insert_fallback_player_scripts(&mut custom), vec!["PlayerScriptsLoader"]);
        assert_eq!(child_named(&custom, sps, "PlayerModule"), Some(own_pm));

        // Respects CreateDefaultPlayerModule = false.
        let mut disabled = Document::new_place();
        let sp = disabled.find_child(disabled.dom.root_ref(), "StarterPlayer").unwrap();
        disabled.dom.get_by_ref_mut(sp).unwrap().properties.insert(
            rbx_dom_weak::ustr("CreateDefaultPlayerModule"),
            Variant::Bool(false),
        );
        assert!(insert_fallback_player_scripts(&mut disabled).is_empty());
    }
}
