//! Thread identity and capabilities, as measured in Studio (Studio probes,
//! 2026-11-08).
//!
//! Every Luau thread carries an identity in its thread data
//! (`lua_setthreaddata`): 2 for game scripts (server Script, client
//! LocalScript, the modules they require, everything they spawn) and 1 for
//! the command bar (rustudio's `=harness`). A new thread copies its
//! parent's (Luau's `userthread` callback runs inside `lua_newthread`, so
//! coroutine.create/wrap, task.spawn/defer/delay and spawn/delay all
//! inherit); a script's first thread is set to 2 when it starts, and a
//! signal handler runs at the identity of the thread that connected it.
//! Unset (the main thread outside the harness) reads as 2.
//!
//! Checks follow the API dump: a member's Security (read / write / call /
//! connect / wait) names one legacy capability, its Capabilities list the
//! sandbox ones. Measured order: sandbox capabilities first, and a write
//! checks the read requirements before the write ones (Instance.UniqueId
//! write reports RobloxScript, its read tag; RunService.RunState write
//! reports PluginOrOpenCloud). NotScriptable members stay "not a valid
//! member". The message is Studio's format string:
//! `The current thread cannot {verb} '{name}' (lacking capability {cap})`.
//!
//! rustudio's own Lua (chunks named `rustudio.*` and a few other engine
//! chunks) acts on behalf of scripts: when the nearest Lua frame belongs to
//! it, the check passes. The prelude is transparent (its Signal:Connect /
//! Wait are the script's own call), C frames are skipped, and a thread with
//! no Lua frame at all is Rust driving the engine only on the main thread.

use super::*;
use mlua::ffi;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::OnceLock;

/// Game scripts (Script, LocalScript, their modules and threads).
pub const GAME: u8 = 2;
/// The command bar (rustudio's harness).
pub const COMMAND: u8 = 1;
/// Roblox's own CoreScripts (the in-game menu's Settings writing
/// UserGameSettings: MasterVolume and friends are RobloxScript members).
pub const CORE: u8 = 4;
/// Studio plugins (printidentity prints 5 in a local plugin's Script, its
/// ModuleScripts and spawned threads: measured in Studio 0.747, 2026-11-14).
pub const PLUGIN_IDENT: u8 = 5;
/// Studio's built-in plugins (`BuiltInPlugins/Optimized_Embedded_Signature/*.rbxm`):
/// identity 6, holding RobloxScript + LocalUser + WritePlayer + Plugin
/// capabilities (can call DefineFastFlag, access RobloxPluginGuiService,
/// Plugin.HostDataModelType, Plugin:GetPluginComponent, DraggerService,
/// PluginGui.InputBegan, etc.).
pub const BUILTIN_PLUGIN: u8 = 6;

// Legacy capability bits.
const PLUGIN: u8 = 0x1;
const LOCAL_USER: u8 = 0x2;
const WRITE_PLAYER: u8 = 0x4;
const ROBLOX_SCRIPT: u8 = 0x8;
const ROBLOX_ENGINE: u8 = 0x10;
const NOT_ACCESSIBLE: u8 = 0x20;

// Sandbox capabilities some identity lacks (every other one in the dump,
// Basic, UI, Physics…, is granted to game scripts).
const SB_INTERNAL_TEST: u8 = 0x1;
const SB_PLUGIN_OR_OPEN_CLOUD: u8 = 0x2;
const SB_REMOTE_COMMAND: u8 = 0x4;
const SB_ASSISTANT: u8 = 0x8;
const SANDBOX: [(u8, &str); 4] = [
    (SB_INTERNAL_TEST, "InternalTest"),
    (SB_PLUGIN_OR_OPEN_CLOUD, "PluginOrOpenCloud"),
    (SB_REMOTE_COMMAND, "RemoteCommand"),
    (SB_ASSISTANT, "Assistant"),
];

/// Legacy capabilities an identity holds. Measured: identity 2 lacks
/// Plugin, LocalUser, RobloxScript, RobloxEngine, NotAccessible and
/// WritePlayer; identity 1 can call settings/PluginManager and read
/// DataCost but not SourceAssetId (RobloxScript) or Player.InputLatency
/// (RobloxEngine).
fn legacy_granted(id: u8) -> u8 {
    match id {
        // WritePlayer for the command bar is unmeasured (harness tests make
        // Players); game scripts measured without it.
        COMMAND => PLUGIN | LOCAL_USER | WRITE_PLAYER,
        CORE | BUILTIN_PLUGIN => PLUGIN | LOCAL_USER | WRITE_PLAYER | ROBLOX_SCRIPT,
        // Measured for a plugin: settings(), PluginManager, CoreGui,
        // StudioService, RobloxLocked, GetDebugId (Plugin) are granted;
        // UsesAssetInsertionDrag / SourceAssetId (RobloxScript) and
        // ScriptContext.ScriptsDisabled (LocalUser) are refused
        //. WritePlayer: unmeasured, left out.
        PLUGIN_IDENT => PLUGIN,
        _ => 0,
    }
}

/// Sandbox capabilities enforced from the dump: only what was measured.
/// RunService.RunState / Misprediction (PluginOrOpenCloud) are refused to
/// game scripts. InternalTest is not refused uniformly in Studio
/// (GeometryService:CreateBasicMeshPart answers "This API is not yet
/// released!"), so InternalTest / RemoteCommand members keep their
/// per-member, measured gates in the domains.
fn sandbox_denied(id: u8) -> u8 {
    let _ = SB_ASSISTANT;
    match id {
        // (A plugin reads RunService.RunState: measured; CoreScripts call RunService:IsEdit().)
        // InternalTest and RemoteCommand remain denied even to identity 1/4/5/6 (Studio 0.747).
        COMMAND | CORE | PLUGIN_IDENT | BUILTIN_PLUGIN => SB_INTERNAL_TEST | SB_REMOTE_COMMAND,
        _ => SB_PLUGIN_OR_OPEN_CLOUD | SB_INTERNAL_TEST | SB_REMOTE_COMMAND,
    }
}

fn legacy_name(bit: u8) -> &'static str {
    match bit {
        PLUGIN => "Plugin",
        LOCAL_USER => "LocalUser",
        WRITE_PLAYER => "WritePlayer",
        ROBLOX_SCRIPT => "RobloxScript",
        ROBLOX_ENGINE => "RobloxEngine",
        _ => "NotAccessible",
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Req {
    legacy: u8,
    sandbox: u8,
}

impl Req {
    fn is_free(self) -> bool {
        self.legacy == 0 && self.sandbox == 0
    }
    /// The capability `id` lacks for this, if any (sandbox first).
    fn missing(self, id: u8) -> Option<&'static str> {
        let denied = self.sandbox & sandbox_denied(id);
        if denied != 0 {
            return SANDBOX.iter().find(|(b, _)| denied & b != 0).map(|(_, n)| *n);
        }
        if self.legacy != 0 && legacy_granted(id) & self.legacy == 0 {
            return Some(legacy_name(self.legacy));
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MKind {
    Property,
    Function,
    Event,
    Callback,
}

#[derive(Debug)]
pub struct Rule {
    pub class: &'static str,
    pub kind: MKind,
    pub read: Req,
    pub write: Req,
    /// Tagged NotScriptable: scripts get "not a valid member" (measured on
    /// the Workspace *Alias properties) before any capability diagnostic.
    pub not_scriptable: bool,
}

struct Rules {
    by_name: FxHashMap<&'static str, Vec<Rule>>,
    supers: FxHashMap<&'static str, &'static str>,
}

fn legacy_of(tag: &str) -> u8 {
    match tag {
        "PluginSecurity" => PLUGIN,
        "LocalUserSecurity" => LOCAL_USER,
        "RobloxScriptSecurity" => ROBLOX_SCRIPT,
        "RobloxSecurity" => ROBLOX_ENGINE,
        "NotAccessibleSecurity" => NOT_ACCESSIBLE,
        _ => 0,
    }
}

fn sandbox_of(list: Option<&serde_json::Value>) -> u8 {
    let mut out = 0;
    for c in list.and_then(|l| l.as_array()).into_iter().flatten() {
        if let Some((b, _)) = SANDBOX.iter().find(|(_, n)| Some(*n) == c.as_str()) {
            out |= b;
        }
    }
    out
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

fn parse(text: &str) -> Option<Rules> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut rules = Rules { by_name: FxHashMap::default(), supers: FxHashMap::default() };
    let mut names: FxHashMap<String, &'static str> = FxHashMap::default();
    let mut intern = |s: &str| *names.entry(s.to_string()).or_insert_with(|| leak(s));
    for c in v.get("Classes")?.as_array()? {
        let class = intern(c.get("Name")?.as_str()?);
        if let Some(sup) = c.get("Superclass").and_then(|s| s.as_str()).filter(|s| *s != "<<<ROOT>>>") {
            let sup = intern(sup);
            rules.supers.insert(class, sup);
        }
        for m in c.get("Members").and_then(|m| m.as_array()).into_iter().flatten() {
            let Some(name) = m.get("Name").and_then(|n| n.as_str()) else { continue };
            let kind = match m.get("MemberType").and_then(|t| t.as_str()) {
                Some("Property") => MKind::Property,
                Some("Function") => MKind::Function,
                Some("Event") => MKind::Event,
                Some("Callback") => MKind::Callback,
                _ => continue,
            };
            let not_scriptable = m
                .get("Tags")
                .and_then(|t| t.as_array())
                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("NotScriptable")));
            let (rs, ws) = match m.get("Security") {
                Some(serde_json::Value::String(s)) => (legacy_of(s), legacy_of(s)),
                Some(o) => (
                    legacy_of(o.get("Read").and_then(|r| r.as_str()).unwrap_or("None")),
                    legacy_of(o.get("Write").and_then(|r| r.as_str()).unwrap_or("None")),
                ),
                None => (0, 0),
            };
            let (rc, wc) = match m.get("Capabilities") {
                Some(serde_json::Value::Object(o)) => (sandbox_of(o.get("Read")), sandbox_of(o.get("Write"))),
                Some(l) => {
                    let c = sandbox_of(Some(l));
                    (c, c)
                }
                None => (0, 0),
            };
            // Studio 0.747 capability overrides for properties & methods that drifted from older API dumps.
            let (mut rc, mut wc) = if class == "GeometryService" && name == "CreateBasicMeshPart" {
                (rc & !SB_INTERNAL_TEST, wc & !SB_INTERNAL_TEST)
            } else {
                (rc, wc)
            };
            let (mut rs, mut ws) = (rs, ws);
            let mut not_scriptable = not_scriptable;
            match (class, name) {
                ("Instance", "AttributesSerialize" | "DefinesCapabilities") => {
                    not_scriptable = true;
                }
                ("AvatarCollisionRules", "HitAndTouchDetectionMode") => {
                    rs = ROBLOX_SCRIPT;
                    ws = ROBLOX_SCRIPT;
                }
                ("Chat", "LoadDefaultChat") => {
                    ws = 0;
                    wc |= SB_PLUGIN_OR_OPEN_CLOUD;
                }
                ("Decal", "MetalnessMap" | "NormalMap" | "RoughnessMap")
                | ("SoundService", "DefaultListenerLocation")
                | ("StarterPlayer", "CreateDefaultPlayerModule")
                | ("TextDocument", "TextContent")
                | ("VoiceChatService", "DefaultDistanceAttenuation" | "EnableDefaultVoice" | "UseAudioApi") => {
                    rs = 0;
                    ws = 0;
                    rc |= SB_PLUGIN_OR_OPEN_CLOUD;
                    wc |= SB_PLUGIN_OR_OPEN_CLOUD;
                }
                ("Decal", "EmissiveMaskContent" | "MetalnessMapContent" | "NormalMapContent" | "RoughnessMapContent")
                | ("TextChatService", "ChatTranslationEnabled" | "CreateDefaultCommands" | "CreateDefaultTextChannels")
                | ("Workspace", "AuthorityMode")
                | ("BaseWrap", "CageMeshContent" | "CageMeshId" | "CageOrigin" | "ImportOrigin")
                | ("WrapLayer", "BindOffset" | "ReferenceMeshContent" | "ReferenceMeshId" | "ReferenceOrigin")
                | ("WrapTarget", "Stiffness") => {
                    rs = 0;
                    ws = 0;
                    rc = 0;
                    wc |= SB_PLUGIN_OR_OPEN_CLOUD;
                }
                _ => {}
            }
            let rule = Rule {
                class,
                kind,
                read: Req { legacy: rs, sandbox: rc },
                write: Req { legacy: ws, sandbox: wc },
                not_scriptable,
            };
            if rule.read.is_free() && rule.write.is_free() && !not_scriptable {
                continue;
            }
            let name = intern(name);
            rules.by_name.entry(name).or_default().push(rule);
        }
    }
    // Studio 0.747 capability updates relative to the 0.744 API dump.
    let free = Req { legacy: 0, sandbox: 0 };
    let poco = Req { legacy: 0, sandbox: SB_PLUGIN_OR_OPEN_CLOUD };
    let rscript = Req { legacy: ROBLOX_SCRIPT, sandbox: 0 };
    let itest = Req { legacy: 0, sandbox: SB_INTERNAL_TEST };
    let rengine = Req { legacy: ROBLOX_ENGINE, sandbox: 0 };
    let overrides: &[(&str, &str, MKind, Req, Req, bool)] = &[
        ("Instance", "AttributesSerialize", MKind::Property, free, free, true),
        ("Instance", "DefinesCapabilities", MKind::Property, free, free, true),
        ("LayerCollector", "InputSinkEnabled", MKind::Property, poco, poco, false),
        ("AudioDeviceInput", "Streaming", MKind::Property, rscript, rscript, false),
        ("AudioSpeechToText", "Streaming", MKind::Property, rscript, rscript, false),
        ("AvatarCollisionRules", "HitAndTouchDetectionMode", MKind::Property, rscript, rscript, false),
        ("Chat", "LoadDefaultChat", MKind::Property, free, poco, false),
        ("Decal", "MetalnessMap", MKind::Property, poco, poco, false),
        ("Decal", "NormalMap", MKind::Property, poco, poco, false),
        ("Decal", "RoughnessMap", MKind::Property, poco, poco, false),
        ("Decal", "EmissiveMaskContent", MKind::Property, free, poco, false),
        ("Decal", "MetalnessMapContent", MKind::Property, free, poco, false),
        ("Decal", "NormalMapContent", MKind::Property, free, poco, false),
        ("Decal", "RoughnessMapContent", MKind::Property, free, poco, false),
        ("Players", "BanningEnabled", MKind::Property, poco, poco, false),
        ("Players", "UseStrafingAnimations", MKind::Property, poco, poco, false),
        ("Player", "AgeChecked", MKind::Property, free, rengine, false),
        ("Player", "HasRobloxSubscription", MKind::Property, free, rengine, false),
        ("Player", "User", MKind::Property, free, rengine, false),
        ("SoundService", "DefaultListenerLocation", MKind::Property, poco, poco, false),
        ("StarterPlayer", "CreateDefaultPlayerModule", MKind::Property, poco, poco, false),
        ("Terrain", "Decoration", MKind::Property, free, poco, false),
        ("Terrain", "GrassLength", MKind::Property, free, poco, false),
        ("TextChatService", "CreateDefaultCommands", MKind::Property, free, poco, false),
        ("TextChatService", "CreateDefaultTextChannels", MKind::Property, free, poco, false),
        ("PhysicsActivitySensor", "Active", MKind::Property, free, free, false),
        ("TextDocument", "TextContent", MKind::Property, poco, poco, false),
        ("VoiceChatService", "DefaultDistanceAttenuation", MKind::Property, poco, poco, false),
        ("VoiceChatService", "EnableDefaultVoice", MKind::Property, poco, poco, false),
        ("VoiceChatService", "UseAudioApi", MKind::Property, poco, poco, false),
        ("Workspace", "InputSinkEnabled", MKind::Property, rscript, rscript, false),
        ("Workspace", "NextGenerationPhysicsSolver", MKind::Property, poco, poco, false),
        ("Workspace", "PredictiveStreamingMode", MKind::Property, poco, poco, false),
        ("Workspace", "StreamOutBehavior", MKind::Property, poco, poco, false),
        ("Workspace", "StreamingIntegrityMode", MKind::Property, poco, poco, false),
        ("Workspace", "StreamingMinRadius", MKind::Property, poco, poco, false),
        ("Workspace", "StreamingTargetRadius", MKind::Property, poco, poco, false),
        ("Workspace", "AuthorityMode", MKind::Property, free, poco, false),
        ("BaseWrap", "CageMeshContent", MKind::Property, free, poco, false),
        ("BaseWrap", "CageMeshId", MKind::Property, free, poco, false),
        ("BaseWrap", "CageOrigin", MKind::Property, free, poco, false),
        ("BaseWrap", "ImportOrigin", MKind::Property, free, poco, false),
        ("WrapLayer", "BindOffset", MKind::Property, free, poco, false),
        ("WrapLayer", "ReferenceMeshContent", MKind::Property, free, poco, false),
        ("WrapLayer", "ReferenceMeshId", MKind::Property, free, poco, false),
        ("WrapLayer", "ReferenceOrigin", MKind::Property, free, poco, false),
        ("WrapTarget", "Stiffness", MKind::Property, free, poco, false),
        // Studio 0.747 method capability rules
        ("CollectionService", "GetAllCollections", MKind::Function, rscript, rscript, false),
        ("FeatureMatchingService", "CreateSearchParams", MKind::Function, itest, itest, false),
        ("FeatureMatchingService", "Load", MKind::Function, itest, itest, false),
        ("FeatureMatchingService", "LoadAsync", MKind::Function, itest, itest, false),
        ("GeometryService", "NegateAsync", MKind::Function, poco, poco, false),
        ("GeometryService", "SeparateAsync", MKind::Function, poco, poco, false),
        ("GuiService", "GetUIScaleOptions", MKind::Function, rscript, rscript, false),
        ("MarketplaceService", "PromptNativePurchaseWithContext", MKind::Function, rscript, rscript, false),
        ("SocialService", "RateExperiencePromptCompleted", MKind::Function, rscript, rscript, false),
        ("SoundService", "GetInputDevice", MKind::Function, itest, itest, false),
        ("TextDocument", "ReadAsync", MKind::Function, poco, poco, false),
        ("UserInputService", "CreateVirtualInputForPluginGuiId", MKind::Function, rscript, rscript, false),
        ("VoiceChatService", "lastVoiceChatRemoteOperations", MKind::Function, rscript, rscript, false),
    ];
    for &(cls, mname, kind, read, write, not_scriptable) in overrides {
        let cls = intern(cls);
        let mname = intern(mname);
        let list = rules.by_name.entry(mname).or_default();
        if let Some(existing) = list.iter_mut().find(|r| r.class == cls && r.kind == kind) {
            existing.read = read;
            existing.write = write;
            existing.not_scriptable = not_scriptable;
        } else {
            list.push(Rule { class: cls, kind, read, write, not_scriptable });
        }
    }
    Some(rules)
}

fn rules() -> Option<&'static Rules> {
    static RULES: OnceLock<Option<Rules>> = OnceLock::new();
    RULES
        .get_or_init(|| parse(&rustudio_core::api::dump_text()?))
        .as_ref()
}

/// Every restricted member name (any class): the hot path's one lookup.
pub fn restricted_names() -> Option<&'static FxHashSet<&'static str>> {
    static NAMES: OnceLock<FxHashSet<&'static str>> = OnceLock::new();
    let r = rules()?;
    Some(NAMES.get_or_init(|| {
        let mut set: FxHashSet<&'static str> = r.by_name.keys().copied().collect();
        for extra in [
            "ReloadAnimationClipAsync",
            "InputPinData",
            "GetValue",
            "GetValueString",
            "DisplayName",
            "InputSinkEnabled",
            "Streaming",
            "BanningEnabled",
            "UseStrafingAnimations",
            "Decoration",
            "GrassLength",
            "NextGenerationPhysicsSolver",
            "PredictiveStreamingMode",
            "StreamOutBehavior",
            "StreamingIntegrityMode",
            "StreamingMinRadius",
            "StreamingTargetRadius",
        ] {
            set.insert(extra);
        }
        set
    }))
}

/// The restricted rule for `class.name` (the most derived declaration).
pub fn rule(class: &str, name: &str) -> Option<&'static Rule> {
    static RELOAD_CLIP_RULE: Rule = Rule {
        class: "AnimationClipProvider",
        kind: MKind::Function,
        read: Req { legacy: ROBLOX_SCRIPT, sandbox: 0 },
        write: Req { legacy: ROBLOX_SCRIPT, sandbox: 0 },
        not_scriptable: false,
    };
    static INPUT_PIN_DATA_RULE: Rule = Rule {
        class: "AnimationNodeDefinition",
        kind: MKind::Property,
        read: Req { legacy: 0, sandbox: 0 },
        write: Req { legacy: 0, sandbox: 0 },
        not_scriptable: true,
    };
    static STATS_ITEM_FN_RULE: Rule = Rule {
        class: "StatsItem",
        kind: MKind::Function,
        read: Req { legacy: PLUGIN, sandbox: 0 },
        write: Req { legacy: PLUGIN, sandbox: 0 },
        not_scriptable: false,
    };
    static STATS_ITEM_PROP_RULE: Rule = Rule {
        class: "StatsItem",
        kind: MKind::Property,
        read: Req { legacy: PLUGIN, sandbox: 0 },
        write: Req { legacy: PLUGIN, sandbox: 0 },
        not_scriptable: false,
    };
    static PLUGIN_OR_OC_RW: Rule = Rule {
        class: "",
        kind: MKind::Property,
        read: Req { legacy: 0, sandbox: SB_PLUGIN_OR_OPEN_CLOUD },
        write: Req { legacy: 0, sandbox: SB_PLUGIN_OR_OPEN_CLOUD },
        not_scriptable: false,
    };
    static PLUGIN_OR_OC_W: Rule = Rule {
        class: "",
        kind: MKind::Property,
        read: Req { legacy: 0, sandbox: 0 },
        write: Req { legacy: 0, sandbox: SB_PLUGIN_OR_OPEN_CLOUD },
        not_scriptable: false,
    };
    static ROBLOX_SCRIPT_RW: Rule = Rule {
        class: "",
        kind: MKind::Property,
        read: Req { legacy: ROBLOX_SCRIPT, sandbox: 0 },
        write: Req { legacy: ROBLOX_SCRIPT, sandbox: 0 },
        not_scriptable: false,
    };
    if class == "AnimationNodeDefinition" && matches!(name, "NodeId" | "NodeType") {
        return None;
    }
    if class == "AnimationNodeDefinition" && name == "InputPinData" {
        return Some(&INPUT_PIN_DATA_RULE);
    }
    if class == "AnimationClipProvider" && name == "ReloadAnimationClipAsync" {
        return Some(&RELOAD_CLIP_RULE);
    }
    if rustudio_core::doc::is_a(class, "StatsItem") {
        if matches!(name, "GetValue" | "GetValueString") {
            return Some(&STATS_ITEM_FN_RULE);
        }
        if name == "DisplayName" {
            return Some(&STATS_ITEM_PROP_RULE);
        }
    }
    if (rustudio_core::doc::is_a(class, "LayerCollector") && name == "InputSinkEnabled")
        || (class == "Players" && matches!(name, "BanningEnabled" | "UseStrafingAnimations"))
        || (class == "Workspace"
            && matches!(
                name,
                "NextGenerationPhysicsSolver"
                    | "PredictiveStreamingMode"
                    | "StreamOutBehavior"
                    | "StreamingIntegrityMode"
                    | "StreamingMinRadius"
                    | "StreamingTargetRadius"
            ))
    {
        return Some(&PLUGIN_OR_OC_RW);
    }
    if class == "Terrain" && matches!(name, "Decoration" | "GrassLength") {
        return Some(&PLUGIN_OR_OC_W);
    }
    if (matches!(class, "AudioDeviceInput" | "AudioSpeechToText") && name == "Streaming")
        || (class == "Workspace" && name == "InputSinkEnabled")
    {
        return Some(&ROBLOX_SCRIPT_RW);
    }
    let r = rules()?;
    let list = r.by_name.get(name)?;
    let mut cur: &str = class;
    for _ in 0..64 {
        if let Some(x) = list.iter().find(|x| x.class == cur) {
            return Some(x);
        }
        cur = r.supers.get(cur)?;
    }
    None
}

/// Whether writing `class.name` needs a legacy capability (RobloxScript
/// and the like): the identity check guards those writes.
pub fn member_write_secured(class: &str, name: &str) -> bool {
    rule(class, name).is_some_and(|r| r.write.legacy != 0)
}

// ------------------------------------------------------- thread identity

/// Per-VM table mapping owning script `Ref`s to compact 1-based slots packed
/// into the upper bits of Luau's per-thread `threaddata` alongside identity.
/// This keeps `userthread` allocation-free and portable across 32-bit wasm32
/// (22-bit slot space = 4M scripts per VM; bit 30 = sandboxed; bit 31 = exposed).
#[derive(Default)]
struct ScriptOwners {
    by_ref: FxHashMap<Ref, u32>,
    by_slot: Vec<Ref>,
    /// Effective `SecurityCapabilities` bitmask for sandboxed scripts (`None` = unsandboxed).
    sandbox_caps: Vec<Option<u64>>,
}

const SCRIPT_SLOT_MAX: u32 = 0x003F_FFFF;

fn state_of(th: &Thread) -> *mut ffi::lua_State {
    th.to_pointer() as *mut ffi::lua_State
}

/// Thread data bit: the thread was handed to a script (`coroutine.running`),
/// so a reference to it may be kept; packed in bit 31 beside the sandboxed flag
/// (bit 30), owning-script slot (bits 8..30), and identity (bits 0..8, `id + 1`)
/// so all four fit in 32-bit `usize` (wasm32) without overlapping.
/// A spare handler thread is reused only without `EXPOSED` (scene::recycle).
const EXPOSED: usize = 1 << 31;
/// Thread data bit: the owning script runs inside an `Instance.Sandboxed = true`
/// container and must pass runtime `SecurityCapabilities` & sandbox-boundary checks.
const SANDBOXED_BIT: usize = 1 << 30;
const SLOT_SHIFT: usize = 8;
const SLOT_MASK: usize = (SCRIPT_SLOT_MAX as usize) << SLOT_SHIFT;

// Studio wire SecurityCapability bit positions (matching ltypes::SECURITY_CAPABILITY_BITS).
pub const CAP_RUN_CLIENT_SCRIPT: u64 = 1 << 8;
pub const CAP_RUN_SERVER_SCRIPT: u64 = 1 << 9;
pub const CAP_ACCESS_OUTSIDE_WRITE: u64 = 1 << 11;
pub const CAP_LOAD_STRING: u64 = 1 << 17;
pub const CAP_CREATE_INSTANCES: u64 = 1 << 19;
pub const CAP_BASIC: u64 = 1 << 20;
pub const CAP_CAPABILITY_CONTROL: u64 = 1 << 35;

/// Bitmask of all non-internal capabilities granted to an unsandboxed game script.
pub const ALL_GAME_SANDBOX_CAPS: u64 = {
    let mut m = 0u64;
    let mut i = 0;
    while i < crate::ltypes::SECURITY_CAPABILITY_BITS.len() {
        m |= 1u64 << crate::ltypes::SECURITY_CAPABILITY_BITS[i].0;
        i += 1;
    }
    m
};

/// Maps an API-dump `SecurityCapability` name to its Studio wire bit (`0` if restricted/unknown).
pub fn cap_name_to_bit(name: &str) -> u64 {
    let canon = match name {
        "Avatar" => "AvatarAppearance",
        "AssetRequire" => "LoadUnownedAsset",
        other => other,
    };
    for &(bit, n) in &crate::ltypes::SECURITY_CAPABILITY_BITS {
        if n == canon {
            return 1u64 << bit;
        }
    }
    0
}

/// First set capability bit name in canonical Studio order.
fn first_cap_name(bits: u64) -> &'static str {
    for &(bit, name) in &crate::ltypes::SECURITY_CAPABILITY_BITS {
        if bits & (1u64 << bit) != 0 {
            return name;
        }
    }
    "Basic"
}

unsafe fn ident_of(l: *mut ffi::lua_State) -> u8 {
    match (unsafe { ffi::lua_getthreaddata(l) } as usize) & 0xFF {
        0 => GAME,
        n => (n - 1) as u8,
    }
}

/// Changes `l`'s identity, keeping its exposed/sandboxed bits and owning-script slot.
unsafe fn set_ident(l: *mut ffi::lua_State, id: u8) {
    let cur = unsafe { ffi::lua_getthreaddata(l) } as usize;
    let next = (cur & !0xFF) | ((id as usize) + 1);
    unsafe { ffi::lua_setthreaddata(l, next as *mut std::ffi::c_void) }
}

unsafe fn script_slot_of(l: *mut ffi::lua_State) -> u32 {
    (((unsafe { ffi::lua_getthreaddata(l) } as usize) & SLOT_MASK) >> SLOT_SHIFT) as u32
}

unsafe fn set_script_slot(l: *mut ffi::lua_State, slot: u32) {
    let cur = unsafe { ffi::lua_getthreaddata(l) } as usize;
    let next = (cur & !SLOT_MASK) | (((slot & SCRIPT_SLOT_MAX) as usize) << SLOT_SHIFT);
    unsafe { ffi::lua_setthreaddata(l, next as *mut std::ffi::c_void) }
}

#[inline(always)]
pub(crate) unsafe fn is_sandboxed_state(l: *mut ffi::lua_State) -> bool {
    (unsafe { ffi::lua_getthreaddata(l) } as usize & SANDBOXED_BIT) != 0
}

#[inline(always)]
pub fn is_sandboxed(lua: &Lua) -> bool {
    unsafe { is_sandboxed_state(lua.exec_raw_lua(|raw| raw.state())) }
}

unsafe fn set_sandboxed_bit(l: *mut ffi::lua_State, on: bool) {
    let cur = unsafe { ffi::lua_getthreaddata(l) } as usize;
    let next = if on { cur | SANDBOXED_BIT } else { cur & !SANDBOXED_BIT };
    unsafe { ffi::lua_setthreaddata(l, next as *mut std::ffi::c_void) }
}

/// Whether `r` is currently parented under the DataModel root (or is the root itself).
fn is_in_datamodel(d: &rustudio_core::doc::Document, r: Ref) -> bool {
    let root = d.dom.root_ref();
    let mut cur = r;
    for _ in 0..256 {
        if cur == root {
            return true;
        }
        let Some(inst) = d.dom.get_by_ref(cur) else {
            return false;
        };
        let p = inst.parent();
        if p.is_none() || p == cur {
            return false;
        }
        cur = p;
    }
    false
}

/// Walks `r` and its ancestors up to the DataModel root to determine whether
/// `r` is inside an `Instance.Sandboxed = true` container, returning
/// `(is_sandboxed, effective_caps)` where `effective_caps` is the intersection
/// of `Capabilities` across every sandboxed ancestor (and `r` itself).
pub fn instance_sandbox(d: &rustudio_core::doc::Document, r: Ref) -> (bool, u64) {
    let mut cur = r;
    let mut sandboxed = false;
    let mut caps = ALL_GAME_SANDBOX_CAPS;
    for _ in 0..256 {
        let Some(inst) = d.dom.get_by_ref(cur) else {
            break;
        };
        if matches!(inst.properties.get(&rbx_dom_weak::ustr("Sandboxed")), Some(Variant::Bool(true))) {
            sandboxed = true;
            let node_caps = match inst.properties.get(&rbx_dom_weak::ustr("Capabilities")) {
                Some(Variant::SecurityCapabilities(sc)) => sc.bits(),
                _ => 0,
            };
            caps &= node_caps;
        }
        let p = inst.parent();
        if p.is_none() || p == cur {
            break;
        }
        cur = p;
    }
    (sandboxed, caps)
}

fn intern_script(lua: &Lua, script: Option<Ref>) -> (u32, bool) {
    let Some(r) = script else {
        return (0, false);
    };
    let sb = lua
        .app_data_ref::<World>()
        .and_then(|w| w.doc.as_ref().map(|d| instance_sandbox(d, r)))
        .and_then(|(is_sb, caps)| is_sb.then_some(caps));
    if lua.app_data_ref::<ScriptOwners>().is_none() {
        lua.set_app_data(ScriptOwners::default());
    }
    let Some(mut owners) = lua.app_data_mut::<ScriptOwners>() else {
        return (0, false);
    };
    if let Some(&slot) = owners.by_ref.get(&r) {
        if let Some(entry) = owners.sandbox_caps.get_mut((slot - 1) as usize) {
            *entry = sb;
        }
        return (slot, sb.is_some());
    }
    if owners.by_slot.len() >= SCRIPT_SLOT_MAX as usize {
        return (0, false);
    }
    owners.by_slot.push(r);
    owners.sandbox_caps.push(sb);
    let slot = owners.by_slot.len() as u32;
    owners.by_ref.insert(r, slot);
    (slot, sb.is_some())
}

fn resolve_script(lua: &Lua, slot: u32) -> Option<Ref> {
    if slot == 0 {
        return None;
    }
    let owners = lua.app_data_ref::<ScriptOwners>()?;
    owners.by_slot.get((slot - 1) as usize).copied()
}

fn resolve_sandbox_caps(lua: &Lua, slot: u32) -> Option<u64> {
    if slot == 0 {
        return None;
    }
    let owners = lua.app_data_ref::<ScriptOwners>()?;
    owners.sandbox_caps.get((slot - 1) as usize).copied().flatten()
}

/// `coroutine.running`, as Luau's (`corunning`: the thread, nil on the main
/// thread), marking the thread exposed first.
unsafe extern "C-unwind" fn running(l: *mut ffi::lua_State) -> std::ffi::c_int {
    unsafe {
        if ffi::lua_pushthread(l) != 0 {
            ffi::lua_pushnil(l);
        } else {
            let data = ffi::lua_getthreaddata(l) as usize;
            ffi::lua_setthreaddata(l, (data | EXPOSED) as *mut std::ffi::c_void);
        }
        1
    }
}

/// Whether a script may hold `th` (it called `coroutine.running` on it).
pub fn exposed(th: &Thread) -> bool {
    unsafe { ffi::lua_getthreaddata(state_of(th)) as usize & EXPOSED != 0 }
}

/// Whether a script may hold the raw thread state `state` (`coroutine.running` was called on it).
#[inline]
pub unsafe fn exposed_state(state: *mut ffi::lua_State) -> bool {
    unsafe { ffi::lua_getthreaddata(state) as usize & EXPOSED != 0 }
}

/// Identity of a raw Luau thread state.
#[inline]
pub unsafe fn ident_of_state(state: *mut ffi::lua_State) -> u8 {
    unsafe { ident_of(state) }
}

/// Owning script slot of a raw Luau thread state (`0` = no script).
#[inline]
pub(crate) unsafe fn script_slot_of_state(state: *mut ffi::lua_State) -> u32 {
    unsafe { script_slot_of(state) }
}

/// Owning script of a raw Luau thread state, if any.
#[inline]
pub unsafe fn script_of_state(lua: &Lua, state: *mut ffi::lua_State) -> Option<Ref> {
    let slot = unsafe { script_slot_of(state) };
    if slot == 0 {
        return None;
    }
    resolve_script(lua, slot)
}

/// Whether `name` is an event name that has a security capability rule.
#[inline]
pub fn is_restricted_event(name: &str) -> bool {
    static SET: std::sync::LazyLock<rustc_hash::FxHashSet<&'static str>> = std::sync::LazyLock::new(|| {
        let mut s = rustc_hash::FxHashSet::default();
        if let Some(r) = rules() {
            for (name, list) in &r.by_name {
                if list.iter().any(|x| x.kind == MKind::Event) {
                    s.insert(*name);
                }
            }
        }
        s
    });
    SET.contains(name)
}

/// Luau's thread-creation callback: a new thread takes its parent's identity
/// and owning script (not its exposed bit: nothing has handed the new thread out yet).
unsafe extern "C-unwind" fn userthread(parent: *mut ffi::lua_State, child: *mut ffi::lua_State) {
    if !parent.is_null() {
        let data = unsafe { ffi::lua_getthreaddata(parent) } as usize & !EXPOSED;
        unsafe { ffi::lua_setthreaddata(child, data as *mut std::ffi::c_void) }
        crate::globals_parity::inherit_memory_category(parent as usize, child as usize);
    } else {
        // Destroyed: drop it from the per-script thread map and memory-category table.
        crate::runtime::domains::assets_cloud::scene::thread_died(unsafe { ffi::lua_callbacks(child) } as usize, child as usize);
        crate::globals_parity::forget_memory_category(child as usize);
    }
}

/// Installs the inheritance callback and the exposure-marking
/// `coroutine.running` (once per VM, before any script or prelude runs:
/// `coroutine.running` is the only way Luau hands out the running thread).
pub fn install_thread_hook(lua: &Lua) -> mlua::Result<()> {
    unsafe {
        lua.exec_raw::<()>((), |state| {
            (*ffi::lua_callbacks(state)).userthread = Some(userthread);
        })?;
    }
    let f = unsafe { lua.exec_raw::<mlua::Function>((), |l| ffi::lua_pushcclosurek(l, running, c"running".as_ptr(), 0, None))? };
    lua.globals().get::<mlua::Table>("coroutine")?.raw_set("running", f)
}

/// The running thread's identity.
pub fn current(lua: &Lua) -> u8 {
    unsafe { ident_of(lua.exec_raw_lua(|raw| raw.state())) }
}

pub fn set_current(lua: &Lua, id: u8) {
    unsafe { set_ident(state_of(&lua.current_thread()), id) }
}

pub fn set_thread(th: &Thread, id: u8) {
    unsafe { set_ident(state_of(th), id) }
}

pub fn set(th: &Thread, id: u8) {
    unsafe { set_ident(state_of(th), id) }
}

/// A reused spare thread's identity, with no exposed bit (scene::recycle).
pub(crate) fn set_fresh(th: &Thread, id: u8) {
    unsafe { ffi::lua_setthreaddata(state_of(th), (id as usize + 1) as *mut std::ffi::c_void) }
}

pub fn of(th: &Thread) -> u8 {
    unsafe { ident_of(state_of(th)) }
}

/// Sets the owning script of `th` (`None` clears it so callbacks from
/// scriptless callers do not inherit the firing thread's owner).
pub fn set_script(lua: &Lua, th: &Thread, script: Option<Ref>) {
    let (slot, is_sb) = intern_script(lua, script);
    let l = state_of(th);
    unsafe {
        set_script_slot(l, slot);
        set_sandboxed_bit(l, is_sb);
    }
}

/// Sets the owning script of a `ModuleScript` thread `th` being `require()`d.
/// Preserves the caller's sandbox if the caller is sandboxed (intersecting with
/// the module's own sandbox capabilities if the module is also sandboxed), so a
/// sandboxed script can never escalate privileges by requiring an unsandboxed module.
pub fn set_module_script(lua: &Lua, th: &Thread, module: Ref) {
    let caller_caps = thread_sandbox_caps(lua);
    let (slot, mod_is_sb) = intern_script(lua, Some(module));
    let l = state_of(th);
    if let Some(c_caps) = caller_caps {
        let effective = if mod_is_sb {
            let m_caps = resolve_sandbox_caps(lua, slot).unwrap_or(0);
            c_caps & m_caps
        } else {
            c_caps
        };
        if let Some(mut owners) = lua.app_data_mut::<ScriptOwners>() {
            if let Some(entry) = owners.sandbox_caps.get_mut((slot - 1) as usize) {
                *entry = Some(effective);
            }
        }
        unsafe {
            set_script_slot(l, slot);
            set_sandboxed_bit(l, true);
        }
    } else {
        unsafe {
            set_script_slot(l, slot);
            set_sandboxed_bit(l, mod_is_sb);
        }
    }
}

/// The owning script of `th`, if any.
pub fn thread_script(lua: &Lua, th: &Thread) -> Option<Ref> {
    let slot = unsafe { script_slot_of(state_of(th)) };
    resolve_script(lua, slot)
}

/// The owning script of the currently running thread, if any.
pub fn current_script(lua: &Lua) -> Option<Ref> {
    unsafe { script_of_state(lua, lua.exec_raw_lua(|raw| raw.state())) }
}

/// Raw owning-script slot of the currently running thread (`0` = none).
pub fn current_script_slot(lua: &Lua) -> u32 {
    unsafe { script_slot_of(state_of(&lua.current_thread())) }
}

/// Sets a thread's raw owning-script slot directly (propagated from a binder).
pub fn set_thread_script_slot(lua: &Lua, th: &Thread, slot: u32) {
    let is_sb = resolve_sandbox_caps(lua, slot).is_some();
    let l = state_of(th);
    unsafe {
        set_script_slot(l, slot);
        set_sandboxed_bit(l, is_sb);
    }
}

/// Interns `script` into a compact slot (`0` for `None`).
pub fn script_slot(lua: &Lua, script: Option<Ref>) -> u32 {
    intern_script(lua, script).0
}

/// Looks up `script`'s existing slot without allocating one.
pub fn script_slot_existing(lua: &Lua, script: Ref) -> Option<u32> {
    lua.app_data_ref::<ScriptOwners>()?.by_ref.get(&script).copied()
}

/// Refreshes cached sandbox capability masks for all interned scripts after
/// an `Instance.Sandboxed` or `Instance.Capabilities` property changes.
pub fn refresh_sandbox_caps(lua: &Lua) {
    let snapshots: Vec<(usize, Ref)> = {
        let Some(owners) = lua.app_data_ref::<ScriptOwners>() else {
            return;
        };
        if owners.by_slot.is_empty() {
            return;
        }
        owners.by_slot.iter().copied().enumerate().collect()
    };
    let updated: Vec<Option<u64>> = {
        let Ok(w) = world(lua) else { return };
        let d = w.d();
        snapshots
            .iter()
            .map(|&(_, r)| {
                let (sb, caps) = instance_sandbox(d, r);
                sb.then_some(caps)
            })
            .collect()
    };
    if let Some(mut owners) = lua.app_data_mut::<ScriptOwners>() {
        for ((idx, _), val) in snapshots.into_iter().zip(updated.into_iter()) {
            if let Some(entry) = owners.sandbox_caps.get_mut(idx) {
                *entry = val;
            }
        }
    }
}

/// Effective `SecurityCapabilities` bitmask for the current thread if it runs
/// inside an `Instance.Sandboxed = true` container (`None` if unsandboxed).
pub fn thread_sandbox_caps(lua: &Lua) -> Option<u64> {
    let l = lua.exec_raw_lua(|raw| raw.state());
    if !unsafe { is_sandboxed_state(l) } {
        return None;
    }
    let slot = unsafe { script_slot_of(l) };
    resolve_sandbox_caps(lua, slot)
}

/// Effective `SecurityCapabilities` bitmask for `SecurityCapabilities.fromCurrent()`.
pub fn current_capabilities_bits(lua: &Lua) -> u64 {
    thread_sandbox_caps(lua).unwrap_or(ALL_GAME_SANDBOX_CAPS)
}

/// Whether `r` (a server or client script) is allowed to execute under its
/// enclosing sandbox container(s). Returns `true` for unsandboxed scripts.
pub fn script_allowed_in_sandbox(lua: &Lua, r: Ref, is_server: bool) -> bool {
    let Ok(w) = world(lua) else { return true };
    let (sb, caps) = instance_sandbox(w.d(), r);
    if !sb {
        return true;
    }
    let need = if is_server { CAP_RUN_SERVER_SCRIPT } else { CAP_RUN_CLIENT_SCRIPT };
    (caps & need) != 0
}

/// Whether the current Lua thread has RobloxScript / CoreScript permission.
pub fn has_roblox_script(lua: &Lua) -> bool {
    (legacy_granted(current(lua)) & ROBLOX_SCRIPT) != 0
}

/// Switches both identity and owning-script slot on the running thread,
/// returning the previous `(ident, slot)` for `restore_current_ctx`.
pub fn set_current_ctx(lua: &Lua, id: u8, slot: u32) -> (u8, u32) {
    let cur = lua.current_thread();
    let l = state_of(&cur);
    let prev_id = unsafe { ident_of(l) };
    let prev_slot = unsafe { script_slot_of(l) };
    let is_sb = resolve_sandbox_caps(lua, slot).is_some();
    unsafe {
        set_ident(l, id);
        set_script_slot(l, slot);
        set_sandboxed_bit(l, is_sb);
    }
    (prev_id, prev_slot)
}

/// Restores `(ident, slot)` previously returned by `set_current_ctx`.
pub fn restore_current_ctx(lua: &Lua, id: u8, slot: u32) {
    let cur = lua.current_thread();
    let l = state_of(&cur);
    let is_sb = resolve_sandbox_caps(lua, slot).is_some();
    unsafe {
        set_ident(l, id);
        set_script_slot(l, slot);
        set_sandboxed_bit(l, is_sb);
    }
}

/// Runs `f` with the main thread at `id` (the harness), restoring it after
/// (also on unwind).
pub fn with_main_identity<R>(lua: &Lua, id: u8, f: impl FnOnce() -> R) -> R {
    struct Restore(*mut ffi::lua_State, *mut std::ffi::c_void);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe { ffi::lua_setthreaddata(self.0, self.1) }
        }
    }
    let mut main: *mut ffi::lua_State = std::ptr::null_mut();
    let _ = unsafe {
        lua.exec_raw::<()>((), |state| {
            main = ffi::lua_mainthread(state);
        })
    };
    if main.is_null() {
        return f();
    }
    let _restore = Restore(main, unsafe { ffi::lua_getthreaddata(main) });
    unsafe { set_ident(main, id) };
    f()
}

// --------------------------------------------------------------- callers

/// rustudio's own chunks (`=rustudio.*` and a few other engine names).
/// Place scripts compile as `@` + their full name (runtime::place_chunk_name)
/// and never match: instance names are place-controlled.
fn internal_chunk(src: &[u8]) -> bool {
    if src.starts_with(b"@") {
        return false;
    }
    let s = src.strip_prefix(b"=").unwrap_or(src);
    s.starts_with(b"rustudio.")
        || s.starts_with(b"gui_input.")
        || s.starts_with(b"CoreGui.RobloxGui.CoreScripts/")
        // The data model patch's entry CoreScript (runtime start_core_script).
        || s == b"StarterScript"
        || s == b"StudioTestService"
        || s == b"geometry_ops"
        || s == b"geometry_nav"
        || s == b"web_social_http"
        || s == b"web_social_web"
        || s == b"stub-default"
}

/// Whether `f` was defined in rustudio's own engine Lua (`=rustudio.*`, etc.),
/// rather than a place script, plugin, or CoreScript. Engine-internal signal
/// listeners (e.g. `BindToRenderStep`'s shared `RenderStepped` hook) must not
/// be owned by whichever game script first triggered their lazy setup.
pub(crate) fn is_engine_function(f: &Function) -> bool {
    let info = f.info();
    let Some(src) = info.source.as_deref() else {
        return false;
    };
    let bytes = src.as_bytes();
    if bytes.starts_with(b"@") {
        return false;
    }
    let s = bytes.strip_prefix(b"=").unwrap_or(bytes);
    s.starts_with(b"rustudio.")
        || s.starts_with(b"gui_input.")
        || s == b"StudioTestService"
        || s == b"geometry_ops"
        || s == b"geometry_nav"
        || s == b"web_social_http"
        || s == b"web_social_web"
        || s == b"stub-default"
}

/// Zero-allocation check whether the Luau function at stack index `idx` on `l`
/// was defined in rustudio's own engine Lua (matches `is_engine_function`).
#[inline]
pub(crate) unsafe fn is_engine_function_at(l: *mut ffi::lua_State, idx: std::ffi::c_int) -> bool {
    unsafe {
        let top = ffi::lua_gettop(l);
        let abs = if idx > 0 { idx } else { top + idx + 1 };
        let level = abs - top - 1;
        if level >= 0 {
            return false;
        }
        let mut ar: ffi::lua_Debug = std::mem::zeroed();
        if ffi::lua_getinfo(l, level, c"s".as_ptr(), &mut ar) == 0 || ar.source.is_null() {
            return false;
        }
        let bytes = std::ffi::CStr::from_ptr(ar.source).to_bytes();
        if bytes.starts_with(b"@") {
            return false;
        }
        let s = bytes.strip_prefix(b"=").unwrap_or(bytes);
        s.starts_with(b"rustudio.")
            || s.starts_with(b"gui_input.")
            || s == b"StudioTestService"
            || s == b"geometry_ops"
            || s == b"geometry_nav"
            || s == b"web_social_http"
            || s == b"web_social_web"
            || s == b"stub-default"
    }
}

/// Who is asking: Some(true) rustudio's own Lua, Some(false) a script (or
/// the harness), None no Lua frame on this thread.
fn caller_is_internal(l: *mut ffi::lua_State) -> Option<bool> {
    unsafe {
        for level in 0..256 {
            let mut ar: ffi::lua_Debug = std::mem::zeroed();
            if ffi::lua_getinfo(l, level, c"s".as_ptr(), &mut ar) == 0 {
                return None;
            }
            if ar.source.is_null() {
                continue;
            }
            let what = if ar.what.is_null() { &b""[..] } else { std::ffi::CStr::from_ptr(ar.what).to_bytes() };
            if what == b"C" {
                continue;
            }
            let src = std::ffi::CStr::from_ptr(ar.source).to_bytes();
            if src == b"=rustudio.prelude" {
                continue;
            }
            return Some(internal_chunk(src));
        }
    }
    None
}

/// Whether the running code may do something `id` lacks a capability for:
/// rustudio's own Lua, or Rust driving the engine on the main thread.
pub(crate) fn internal(lua: &Lua) -> bool {
    let th = lua.current_thread();
    let l = state_of(&th);
    match caller_is_internal(l) {
        Some(b) => b,
        None => unsafe { ffi::lua_mainthread(l) == l },
    }
}

pub fn denial(verb: &str, name: &str, cap: &str) -> mlua::Error {
    rt_err(format!("The current thread cannot {verb} '{name}' (lacking capability {cap})"))
}

/// Checks `req` (and `first`, a write's read requirements) for the running
/// thread.
fn check(lua: &Lua, verb: &str, name: &str, first: Option<Req>, req: Req) -> mlua::Result<()> {
    let id = current(lua);
    let missing = first.and_then(|f| f.missing(id)).or_else(|| req.missing(id));
    match missing {
        Some(cap) if !internal(lua) => Err(denial(verb, name, cap)),
        _ => Ok(()),
    }
}

/// Checks `req` for the running thread's identity alone, with no bypass for
/// rustudio's Lua: for C functions a script holds (settings, a gated
/// method), which internal code may be handed as a callback (a
/// BindableFunction's OnInvoke…) and must not then lend its trust to.
fn check_identity(lua: &Lua, verb: &str, name: &str, req: Req) -> mlua::Result<()> {
    match req.missing(current(lua)) {
        Some(cap) => Err(denial(verb, name, cap)),
        None => Ok(()),
    }
}

/// Check a method's capability at invocation, even through an internal Lua wrapper.
pub fn check_method_identity(lua: &Lua, class: &str, name: &str) -> mlua::Result<()> {
    if let Some(rule) = rule(class, name) {
        check_identity(lua, "call", name, rule.read)?;
    }
    Ok(())
}

/// Missing capability name if the running thread lacks read (or write) permission on `class.name`.
pub fn missing_prop_cap(lua: &Lua, class: &str, name: &str, write: bool) -> Option<&'static str> {
    let rule = rule(class, name)?;
    if rule.not_scriptable {
        return None;
    }
    let id = current(lua);
    if let Some(cap) = rule.read.missing(id) {
        return Some(cap);
    }
    if write {
        if let Some(cap) = rule.write.missing(id) {
            return Some(cap);
        }
    }
    None
}
/// A global that wants a legacy capability (settings, PluginManager).
/// rustudio's own Lua never calls either.
pub fn check_global(lua: &Lua, name: &str) -> mlua::Result<()> {
    check_identity(lua, "call", name, Req { legacy: PLUGIN, sandbox: 0 })
}

/// UserGameSettings.SavedQualityLevel write check (measured in Studio 0.748:
/// `The current thread cannot set 'render quality level' (lacking capability RobloxScript)`).
pub fn check_set_quality(lua: &Lua) -> mlua::Result<()> {
    check(lua, "set", "render quality level", None, Req { legacy: ROBLOX_SCRIPT, sandbox: 0 })
}

// ------------------------------------------------ Instance.Sandboxed runtime

#[derive(Debug)]
struct SandboxRule {
    class: &'static str,
    kind: MKind,
    read: u64,
    write: u64,
}

struct SandboxRules {
    by_name: FxHashMap<&'static str, Vec<SandboxRule>>,
    supers: FxHashMap<&'static str, &'static str>,
}

fn sandbox_caps_of(list: Option<&serde_json::Value>) -> u64 {
    let mut out = 0u64;
    for c in list.and_then(|l| l.as_array()).into_iter().flatten() {
        if let Some(name) = c.as_str() {
            out |= cap_name_to_bit(name);
        }
    }
    out
}

fn parse_sandbox_rules(text: &str) -> Option<SandboxRules> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut out = SandboxRules { by_name: FxHashMap::default(), supers: FxHashMap::default() };
    let mut names: FxHashMap<String, &'static str> = FxHashMap::default();
    let mut intern = |s: &str| *names.entry(s.to_string()).or_insert_with(|| leak(s));
    for c in v.get("Classes")?.as_array()? {
        let class = intern(c.get("Name")?.as_str()?);
        if let Some(sup) = c.get("Superclass").and_then(|s| s.as_str()).filter(|s| *s != "<<<ROOT>>>") {
            let sup = intern(sup);
            out.supers.insert(class, sup);
        }
        for m in c.get("Members").and_then(|m| m.as_array()).into_iter().flatten() {
            let Some(name) = m.get("Name").and_then(|n| n.as_str()) else { continue };
            let kind = match m.get("MemberType").and_then(|t| t.as_str()) {
                Some("Property") => MKind::Property,
                Some("Function") => MKind::Function,
                Some("Event") => MKind::Event,
                Some("Callback") => MKind::Callback,
                _ => continue,
            };
            let (read, write) = match m.get("Capabilities") {
                Some(serde_json::Value::Object(o)) => (sandbox_caps_of(o.get("Read")), sandbox_caps_of(o.get("Write"))),
                Some(l) => {
                    let bits = sandbox_caps_of(Some(l));
                    (bits, bits)
                }
                None => (0, 0),
            };
            if read == 0 && write == 0 {
                continue;
            }
            let name = intern(name);
            out.by_name.entry(name).or_default().push(SandboxRule { class, kind, read, write });
        }
    }
    Some(out)
}

/// Lazily initialized only on the first sandboxed script check (zero startup
/// or memory cost for unsandboxed sessions).
fn sandbox_rules() -> Option<&'static SandboxRules> {
    static SR: OnceLock<Option<SandboxRules>> = OnceLock::new();
    SR.get_or_init(|| parse_sandbox_rules(&rustudio_core::api::dump_text()?)).as_ref()
}

fn sandbox_rule(class: &str, name: &str) -> Option<&'static SandboxRule> {
    let sr = sandbox_rules()?;
    let list = sr.by_name.get(name)?;
    let mut cur: &str = class;
    for _ in 0..64 {
        if let Some(x) = list.iter().find(|x| x.class == cur) {
            return Some(x);
        }
        cur = sr.supers.get(cur)?;
    }
    None
}

#[inline]
fn sandbox_check_cap(my_caps: u64, req: u64, verb: &str, name: &str) -> mlua::Result<()> {
    let missing = req & !my_caps;
    if missing != 0 {
        return Err(denial(verb, name, first_cap_name(missing)));
    }
    Ok(())
}

fn sandbox_target_write_err(verb: &str, member: &str, target_name: &str, target_sb: bool, extra: u64) -> mlua::Error {
    if !target_sb {
        return rt_err(format!(
            "The current thread cannot {verb} '{member}' since '{target_name}' has the Sandboxed property set to false but the calling thread is sandboxed"
        ));
    }
    let first = first_cap_name(extra);
    let count = extra.count_ones();
    if count == 1 {
        rt_err(format!(
            "The current thread cannot {verb} '{member}' since '{target_name}' has an additional value for the Capabilities property: {first}"
        ))
    } else {
        rt_err(format!(
            "The current thread cannot {verb} '{member}' since '{target_name}' has additional values for the Capabilities property: {first} (and {} more)",
            count - 1
        ))
    }
}

fn sandbox_check_target_write(lua: &Lua, my_caps: u64, r: Ref, verb: &str, member: &str) -> mlua::Result<()> {
    if (my_caps & CAP_ACCESS_OUTSIDE_WRITE) != 0 {
        return Ok(());
    }
    let w = world(lua)?;
    let d = w.d();
    let in_dm = is_in_datamodel(d, r);
    let (target_sb, target_caps) = instance_sandbox(d, r);
    // Detached instances (Parent == nil, e.g. freshly created via Instance.new)
    // are writable by the sandboxed script until parented, unless explicitly sandboxed.
    if !in_dm && !target_sb {
        return Ok(());
    }
    let extra = if target_sb { target_caps & !my_caps } else { 0 };
    if !target_sb || extra != 0 {
        let target_name = d.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
        return Err(sandbox_target_write_err(verb, member, &target_name, target_sb, extra));
    }
    Ok(())
}

/// Checks `Instance.new` / `Instance.fromExisting` `CreateInstances` capability
/// for sandboxed threads.
#[inline]
pub fn sandbox_check_create(lua: &Lua, class: &str) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) {
        return Ok(());
    }
    sandbox_check_cap(my_caps, CAP_CREATE_INSTANCES, "create", class)
}

/// Checks `loadstring()` `LoadString` capability for a raw Luau thread state `l`.
#[inline]
pub unsafe fn sandbox_check_loadstring_state(lua: &Lua, l: *mut ffi::lua_State) -> mlua::Result<()> {
    if !unsafe { is_sandboxed_state(l) } {
        return Ok(());
    }
    let slot = unsafe { script_slot_of(l) };
    let Some(my_caps) = resolve_sandbox_caps(lua, slot) else {
        return Ok(());
    };
    if caller_is_internal(l) == Some(true) {
        return Ok(());
    }
    sandbox_check_cap(my_caps, CAP_LOAD_STRING, "call", "loadstring")
}

/// Checks reading a property `class.key` from a sandboxed thread.
#[inline]
pub fn sandbox_check_read(lua: &Lua, class: &str, key: &str) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) {
        return Ok(());
    }
    if let Some(sr) = sandbox_rule(class, key) {
        if sr.kind == MKind::Property {
            sandbox_check_cap(my_caps, sr.read, "read", key)?;
        }
    }
    Ok(())
}

/// Checks calling a method `r:name(...)` from a sandboxed thread.
#[inline]
pub fn sandbox_check_call(lua: &Lua, r: Ref, class: &str, name: &str) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) {
        return Ok(());
    }
    if let Some(sr) = sandbox_rule(class, name) {
        if sr.kind == MKind::Function {
            sandbox_check_cap(my_caps, sr.read, "call", name)?;
        }
    }
    if matches!(name, "SetAttribute" | "AddTag" | "RemoveTag" | "PivotTo") {
        sandbox_check_target_write(lua, my_caps, r, "call", name)?;
    }
    Ok(())
}

/// Checks connecting/waiting on an event `r.name` from a sandboxed thread.
#[inline]
pub fn sandbox_check_event(lua: &Lua, r: Ref, name: &str, verb: &str) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) {
        return Ok(());
    }
    let (class, _) = inst_class(lua, r)?;
    if let Some(sr) = sandbox_rule(class.as_str(), name) {
        if sr.kind == MKind::Event {
            sandbox_check_cap(my_caps, sr.read, verb, name)?;
        }
    }
    Ok(())
}

/// Checks reparenting `r` to `dest` (`Some(dest)` or `None` for `nil`) from a
/// sandboxed thread, matching Studio's exact sandbox reparent diagnostics.
pub fn sandbox_check_reparent(lua: &Lua, r: Ref, dest: Option<Ref>) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) || (my_caps & CAP_ACCESS_OUTSIDE_WRITE) != 0 {
        return Ok(());
    }
    let w = world(lua)?;
    let d = w.d();
    let src_name = d.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
    let dest_name = dest
        .and_then(|dr| d.dom.get_by_ref(dr).map(|i| i.name.clone()))
        .unwrap_or_else(|| "nil".to_string());
    // Check source instance if it is attached to DataModel (or explicitly sandboxed).
    let src_in_dm = is_in_datamodel(d, r);
    let (src_sb, src_caps) = instance_sandbox(d, r);
    if src_in_dm || src_sb {
        if !src_sb {
            return Err(rt_err(format!(
                "The current thread cannot reparent '{src_name}' to '{dest_name}' since '{src_name}' has the Sandboxed property set to false but the calling thread is sandboxed"
            )));
        }
        let extra = src_caps & !my_caps;
        if extra != 0 {
            let first = first_cap_name(extra);
            let count = extra.count_ones();
            return Err(if count == 1 {
                rt_err(format!(
                    "The current thread cannot reparent '{src_name}' to '{dest_name}' since '{src_name}' has an additional value for the Capabilities property: {first}"
                ))
            } else {
                rt_err(format!(
                    "The current thread cannot reparent '{src_name}' to '{dest_name}' since '{src_name}' has additional values for the Capabilities property: {first} (and {} more)",
                    count - 1
                ))
            });
        }
    }
    // Check destination location if non-nil and attached to DataModel (or sandboxed).
    if let Some(dr) = dest {
        let dest_in_dm = is_in_datamodel(d, dr);
        let (dest_sb, dest_caps) = instance_sandbox(d, dr);
        if dest_in_dm || dest_sb {
            if !dest_sb {
                return Err(rt_err(format!(
                    "The current thread cannot reparent '{src_name}' to '{dest_name}' - target location is not Sandboxed"
                )));
            }
            let extra = dest_caps & !my_caps;
            if extra != 0 {
                let first = first_cap_name(extra);
                let count = extra.count_ones();
                return Err(if count == 1 {
                    rt_err(format!(
                        "The current thread cannot reparent '{src_name}' to '{dest_name}' - target location has access to additional capability: {first}"
                    ))
                } else {
                    rt_err(format!(
                        "The current thread cannot reparent '{src_name}' to '{dest_name}' - target location has access to additional capabilities: {first} (and {} more)",
                        count - 1
                    ))
                });
            }
        }
    }
    Ok(())
}

/// Checks writing a property or callback `r.key = value` from a sandboxed thread.
pub fn sandbox_check_write(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) {
        return Ok(());
    }
    if let Some(sr) = sandbox_rule(class, key) {
        match sr.kind {
            MKind::Property => {
                sandbox_check_cap(my_caps, sr.read, "write", key)?;
                sandbox_check_cap(my_caps, sr.write, "write", key)?;
            }
            MKind::Callback => {
                sandbox_check_cap(my_caps, sr.read, "assign", key)?;
            }
            _ => {}
        }
    }
    // Prevent sandboxed scripts from escalating Capabilities beyond their own
    // or disabling Sandboxed without AccessOutsideWrite.
    if key == "Capabilities" {
        if let Value::UserData(u) = value {
            if let Ok(caps) = u.borrow::<crate::runtime::domains::services::reflect::LCaps>() {
                let extra = caps.to_bits() & !my_caps;
                if extra != 0 {
                    return Err(denial("write", "Capabilities", first_cap_name(extra)));
                }
            }
        }
    } else if key == "Sandboxed" {
        if matches!(value, Value::Boolean(false) | Value::Nil) && (my_caps & CAP_ACCESS_OUTSIDE_WRITE) == 0 {
            return Err(denial("write", "Sandboxed", "AccessOutsideWrite"));
        }
    }
    if key == "Parent" {
        sandbox_check_reparent(lua, r, opt_inst(value))
    } else {
        sandbox_check_target_write(lua, my_caps, r, "write", key)
    }
}

/// Checks `Destroy()` on `r` from a sandboxed thread.
pub fn sandbox_check_destroy(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let Some(my_caps) = thread_sandbox_caps(lua) else {
        return Ok(());
    };
    if internal(lua) || (my_caps & CAP_ACCESS_OUTSIDE_WRITE) != 0 {
        return Ok(());
    }
    let name = world(lua)?.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
    sandbox_check_target_write(lua, my_caps, r, "destroy", &name)
}

// ------------------------------------------------------------------ hooks

/// Whether `class` has a creation capability gate or special refusal.
#[inline]
pub fn has_create_restriction(class: &str) -> bool {
    matches!(
        class,
        "Player"
            | "AnimationPlayer"
            | "AuroraScript"
            | "AvatarAbilityRules"
            | "Breakpoint"
            | "CSGDictionaryService"
            | "CustomLog"
            | "DebuggerWatch"
            | "ExplorerFilter"
            | "FlyweightService"
            | "FollowRotationBoneBehavior"
            | "FollowTwistBoneBehavior"
            | "InternalSyncItem"
            | "NetworkClient"
            | "Noise"
            | "NonReplicatedCSGDictionaryService"
            | "ParabolaAdornment"
            | "PluginAction"
            | "PluginCapabilities"
            | "RTAnimationTracker"
            | "RealtimeMedia"
            | "RelativeGui"
            | "StandalonePluginScripts"
            | "StateMachineDefinition"
            | "StudioAttachment"
            | "StudioCallout"
            | "TrackerStreamAnimation"
            | "VideoDeviceInput"
    )
}

/// Instance.new capability and special instantiation checks (Studio 0.747).
pub fn check_create(lua: &Lua, class: &str) -> mlua::Result<()> {
    if !has_create_restriction(class) {
        return Ok(());
    }
    let th = lua.current_thread();
    let l = state_of(&th);
    let rust = caller_is_internal(l).is_none() && unsafe { ffi::lua_mainthread(l) == l };
    if rust {
        return Ok(());
    }
    match class {
        "AuroraScript" => return Err(rt_err("This type can not be instantiated")),
        "InternalSyncItem" => return Err(rt_err("Internal Permission is required for this feature.")),
        "ParabolaAdornment" => {
            if current(lua) < CORE {
                return Err(rt_err("ParabolaAdornment may only be instantiated by CoreScripts at this time"));
            }
            return Ok(());
        }
        _ => {}
    }
    let req = match class {
        "Player" => Some(Req { legacy: WRITE_PLAYER, sandbox: 0 }),
        "DebuggerWatch" => Some(Req { legacy: LOCAL_USER, sandbox: 0 }),
        "NetworkClient" | "PluginAction" | "PluginCapabilities" | "StandalonePluginScripts" => {
            Some(Req { legacy: PLUGIN, sandbox: 0 })
        }
        "CSGDictionaryService" | "FlyweightService" | "NonReplicatedCSGDictionaryService" => {
            Some(Req { legacy: ROBLOX_ENGINE, sandbox: 0 })
        }
        "CustomLog" | "FollowRotationBoneBehavior" | "FollowTwistBoneBehavior" | "RealtimeMedia" => {
            Some(Req { legacy: 0, sandbox: SB_INTERNAL_TEST })
        }
        "AnimationPlayer"
        | "AvatarAbilityRules"
        | "Breakpoint"
        | "ExplorerFilter"
        | "Noise"
        | "RTAnimationTracker"
        | "RelativeGui"
        | "StateMachineDefinition"
        | "StudioAttachment"
        | "StudioCallout"
        | "TrackerStreamAnimation"
        | "VideoDeviceInput" => Some(Req { legacy: ROBLOX_SCRIPT, sandbox: 0 }),
        _ => None,
    };
    if let Some(req) = req {
        if let Some(cap) = req.missing(current(lua)) {
            return Err(denial("create", class, cap));
        }
    }
    Ok(())
}

/// Services invisible to identity-2 game scripts even when present in DataModel
/// (CoreGui, CorePackages when CoreScripts are loaded).
#[inline]
pub fn is_hidden_service_class(name: &str) -> bool {
    matches!(name, "CoreGui" | "CorePackages")
}

/// Whether the current thread cannot see hidden core services (`CoreGui`, `CorePackages`).
#[inline]
pub fn hides_core_services(lua: &Lua) -> bool {
    current(lua) == GAME && !internal(lua)
}

/// GetService / FindService("CoreGui" | "CorePackages") answer nil to game
/// scripts (measured in both Play contexts).
pub fn service_hidden(lua: &Lua, name: &str) -> bool {
    is_hidden_service_class(name) && hides_core_services(lua)
}

#[inline]
fn maybe_restricted(key: &str) -> bool {
    restricted_names().is_some_and(|n| n.contains(key))
}

/// `inst.key` (before the member is looked up): a property read is
/// checked here; a restricted method comes back gated (checked again at
/// the call, by whoever calls it); a restricted event's Connect / Wait are
/// checked by the prelude's Signal.
pub fn index_hook(lua: &Lua, r: Ref, key: &str) -> mlua::Result<Option<Value>> {
    if !maybe_restricted(key) {
        return Ok(None);
    }
    let (class, _) = inst_class(lua, r)?;
    let Some(rule) = rule(class.as_str(), key) else { return Ok(None) };
    if rule.not_scriptable {
        if internal(lua) {
            return Ok(None);
        }
        // Not a member for scripts: a child of that name answers, as in
        // Studio (Moon Animator's `model.Origin`, PVInstance.Origin being
        // NotScriptable).
        let child = {
            let w = world(lua)?;
            let d = w.d();
            d.dom.get_by_ref(r).and_then(|i| {
                i.children().iter().copied().find(|c| d.dom.get_by_ref(*c).is_some_and(|ci| ci.name == key))
            })
        };
        return match child {
            Some(c) => Ok(Some(inst_value(lua, c)?)),
            None => Err(not_member(lua, r, class.as_str(), key)),
        };
    }
    match rule.kind {
        MKind::Property => {
            check(lua, "read", key, None, rule.read)?;
            Ok(None)
        }
        MKind::Function => {
            if check(lua, "call", key, None, rule.read).is_ok() {
                return Ok(None);
            }
            gate(lua, rule, key).map(|f| Some(Value::Function(f)))
        }
        MKind::Event => {
            if check(lua, "connect", key, None, rule.read).is_ok() {
                return Ok(None);
            }
            // Studio's event exists even where rustudio has no behaviour:
            // a signal whose Connect / Wait refuse.
            match index(lua, r, key) {
                Ok(v) => Ok(Some(v)),
                Err(_) => signal(lua, r, key).map(Some),
            }
        }
        MKind::Callback => Ok(None),
    }
}

/// `inst.key = v`: the read requirements, then the write ones.
pub fn newindex_hook(lua: &Lua, r: Ref, key: &str) -> mlua::Result<()> {
    if !maybe_restricted(key) {
        return Ok(());
    }
    let (class, _) = inst_class(lua, r)?;
    match rule(class.as_str(), key) {
        Some(rule) if rule.not_scriptable && !internal(lua) => Err(not_member(lua, r, class.as_str(), key)),
        Some(rule) if rule.not_scriptable => Ok(()),
        Some(rule) if rule.kind == MKind::Property => check(lua, "write", key, Some(rule.read), rule.write),
        // A secured callback (Plugin.ProcessAssetInsertionDrag): "cannot
        // assign" as Studio (api-walk callback-set).
        Some(rule) if rule.kind == MKind::Callback => check(lua, "assign", key, None, rule.read),
        _ => Ok(()),
    }
}

fn not_member(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Error {
    let full = world(lua).map(|w| w.full_name(r)).unwrap_or_default();
    rt_err(format!("{key} is not a valid member of {class} \"{full}\""))
}

/// Connect / Wait on a restricted event (prelude Signal): (true) or
/// (false, message).
fn event_check(lua: &Lua, (inst, name, verb): (LInst, String, String)) -> mlua::Result<MultiValue> {
    let (class, _) = inst_class(lua, inst.0)?;
    let r = match rule(class.as_str(), &name) {
        Some(rule) if rule.kind == MKind::Event && !rule.not_scriptable => check(lua, &verb, &name, None, rule.read),
        _ => Ok(()),
    };
    checked(lua, r.map(|_| MultiValue::new()))
}

/// A restricted method as a script sees it: an unnamed C function that
/// checks whoever calls it, then calls the real member.
fn gate(lua: &Lua, rule: &'static Rule, key: &str) -> mlua::Result<Function> {
    let cache_key = format!("{}.{}", rule.class, key);
    let cache: Table = match lua.named_registry_value::<Table>("rs_sec_gates") {
        Ok(t) => t,
        Err(_) => {
            let t = lua.create_table()?;
            lua.set_named_registry_value("rs_sec_gates", t.clone())?;
            t
        }
    };
    if let Ok(Value::Function(f)) = cache.raw_get::<Value>(cache_key.as_str()) {
        return Ok(f);
    }
    let name = key.to_string();
    let inner = lua.create_function(move |lua, args: MultiValue| {
        let r = (|| {
            // Internal code indexing the member gets the real function, so
            // only the identity counts here.
            check_identity(lua, "call", &name, rule.read)?;
            let this = args.front().and_then(opt_inst).ok_or_else(|| {
                rt_err(format!("Expected ':' not '.' calling member function {name}"))
            })?;
            match index(lua, this, &name)? {
                Value::Function(f) => f.call::<MultiValue>(args),
                _ => Err(rt_err(format!("attempt to call a {} value", "non-function"))),
            }
        })();
        checked(lua, r)
    })?;
    let f = crate::cmeta::wrap(lua, inner, true)?;
    cache.raw_set(cache_key, f.clone())?;
    Ok(f)
}

/// Globals for the prelude and library (captured into locals there, then
/// removed by `seal`): the running identity, the event check, and the set
/// of restricted event names.
pub fn install_globals(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    g.set("__rs_identity", lua.create_function(|lua, ()| Ok(current(lua)))?)?;
    g.set("__rs_sec_event", lua.create_function(event_check)?)?;
    let names = lua.create_table()?;
    if let Some(r) = rules() {
        for (name, list) in &r.by_name {
            if list.iter().any(|x| x.kind == MKind::Event) {
                names.raw_set(*name, true)?;
            }
        }
    }
    g.set("__rs_sec_event_names", names)?;
    // printidentity's second line in a plugin thread (src/plugin_host).
    g.set(
        "__rs_plugin_asset",
        lua.create_function(|lua, ()| Ok(super::domains::running_asset_id(lua)))?,
    )?;
    Ok(())
}

/// After the library: settings / PluginManager as C functions that check
/// the caller (Studio's results carry no source position), and the
/// install-time globals gone.
pub fn seal(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    // library.luau's settings() makes GlobalSettings on first use (the
    // runtime has no document yet while this runs).
    let make_settings: Option<Function> = g.get::<Option<Function>>("settings")?;
    let settings = lua.create_function(move |lua, ()| {
        let r = check_global(lua, "settings").and_then(|_| match &make_settings {
            Some(f) => f.call::<Value>(()).map(|v| MultiValue::from_iter([v])),
            None => Ok(MultiValue::new()),
        });
        checked(lua, r)
    })?;
    g.set("settings", crate::cmeta::wrap(lua, settings, true)?)?;
    // PluginManager(): Studio's PluginManagerInterface instance (one per
    // DataModel; src/plugin_host/api_studio_service.rs).
    let plugin_manager = lua.create_function(move |lua, ()| {
        let r = check_global(lua, "PluginManager").and_then(|_| {
            super::domains::plugin_manager(lua).map(|v| MultiValue::from_iter([v]))
        });
        checked(lua, r)
    })?;
    g.set("PluginManager", crate::cmeta::wrap(lua, plugin_manager, true)?)?;
    // DebuggerManager(): Plugin, as settings.
    let debugger_manager = lua.create_function(|lua, ()| {
        let r = check_global(lua, "DebuggerManager").and_then(|_| {
            // (GetService hides it from game scripts; domains/testing_debug.)
            let found = {
                let w = world(lua)?;
                let d = w.d();
                d.find_child(d.dom.root_ref(), "DebuggerManager")
            };
            let dm = match found {
                Some(r) => inst_value(lua, r)?,
                None => Value::Nil,
            };
            Ok(MultiValue::from_iter([dm]))
        });
        checked(lua, r)
    })?;
    g.set("DebuggerManager", crate::cmeta::wrap(lua, debugger_manager, true)?)?;
    for k in ["__rs_identity", "__rs_sec_event", "__rs_sec_event_names", "__rs_plugin_asset"] {
        g.raw_set(k, Value::Nil)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client runtime with a LocalScript `src` in StarterPlayerScripts
    /// (not started); returns (runtime, script).
    fn client(src: &str) -> (Runtime, Ref) {
        let mut d = Document::new_place();
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        let sps = d.find_child(sp, "StarterPlayerScripts").unwrap();
        let s = d.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript").with_name("T").with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        (rt, s)
    }

    fn harness(rt: &Runtime, code: &str) {
        let r = with_main_identity(&rt.lua, COMMAND, || rt.lua.load(code).set_name("=harness").exec());
        r.unwrap();
    }

    fn lines(rt: Runtime) -> Vec<String> {
        rt.leave()
            .output
            .iter()
            .map(|(_, t)| t.split("  —").next().unwrap_or("").to_string())
            .collect()
    }

    fn has(out: &[String], want: &str) -> bool {
        out.iter().any(|t| t == want)
    }

    const DENY_SETTINGS: &str = "The current thread cannot call 'settings' (lacking capability Plugin)";

    /// Game script identity 2, Studio's exact messages (no source prefix),
    /// inherited by every thread the script makes.
    #[test]
    fn game_script_identity_and_inheritance() {
        let (rt, s) = client(
            r#"
            printidentity() printidentity("pre")
            print("settings", pcall(settings))
            print("pm", pcall(PluginManager))
            local function ident(n) print(n, select(2, pcall(settings))) end
            task.spawn(ident, "spawn") task.defer(ident, "defer") task.delay(0, ident, "delay")
            coroutine.resume(coroutine.create(function() ident("create") end))
            coroutine.wrap(function() ident("wrap") end)()
            xpcall(function() error("x") end, function() ident("xpcall") end)
            local z = setmetatable({}, {__index = function() ident("meta") end}); local _ = z.x
            local b = Instance.new("BindableEvent"); b.Event:Connect(function() ident("bindable") end); b:Fire()
            print("spawnc", pcall(function() return coroutine.wrap(settings)() end))
            local f = Instance.new("Folder")
            print("read", pcall(function() return f.DataCost end))
            print("write", pcall(function() f.RobloxLocked = nil end))
            print("uid", pcall(function() f.UniqueId = nil end))
            print("call", pcall(function() return f:GetDebugId() end))
            print("dot", pcall(function() return f.GetDebugId(f) end))
            print("state", pcall(function() return game:GetService("RunService").RunState end))
            print("http", pcall(function() return game:GetService("HttpService").HttpEnabled end))
            print("hw", pcall(function() game:GetService("HttpService").HttpEnabled = true end))
            print("ev", pcall(function() return game:GetService("StarterGui").CoreGuiChangedSignal:Connect(print) end))
            print("wait", pcall(function() return game:GetService("StarterGui").CoreGuiChangedSignal:Wait() end))
            print("mis", pcall(function() return game:GetService("RunService").Misprediction:Connect(print) end))
            print("player", pcall(Instance.new, "Player"))
            print("coregui", game:GetService("CoreGui"))
            print("alias", pcall(function() return workspace.SignalBehaviorAlias end))
            print("stats", tostring(stats()), tostring(UserSettings()))
        "#,
        );
        rt.run_script(s);
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        let out = lines(rt);
        for want in [
            "Current identity is 2".to_string(),
            "pre 2".to_string(),
            format!("settings false {DENY_SETTINGS}"),
            "pm false The current thread cannot call 'PluginManager' (lacking capability Plugin)".to_string(),
            format!("spawn {DENY_SETTINGS}"),
            format!("defer {DENY_SETTINGS}"),
            format!("delay {DENY_SETTINGS}"),
            format!("create {DENY_SETTINGS}"),
            format!("wrap {DENY_SETTINGS}"),
            format!("xpcall {DENY_SETTINGS}"),
            format!("meta {DENY_SETTINGS}"),
            format!("bindable {DENY_SETTINGS}"),
            "read false The current thread cannot read 'DataCost' (lacking capability LocalUser)".to_string(),
            "write false The current thread cannot write 'RobloxLocked' (lacking capability Plugin)".to_string(),
            "uid false The current thread cannot write 'UniqueId' (lacking capability RobloxScript)".to_string(),
            "call false The current thread cannot call 'GetDebugId' (lacking capability Plugin)".to_string(),
            "dot false The current thread cannot call 'GetDebugId' (lacking capability Plugin)".to_string(),
            "state false The current thread cannot read 'RunState' (lacking capability PluginOrOpenCloud)".to_string(),
            "http true false".to_string(),
            "hw false The current thread cannot write 'HttpEnabled' (lacking capability LocalUser)".to_string(),
            "ev false The current thread cannot connect 'CoreGuiChangedSignal' (lacking capability RobloxScript)".to_string(),
            "wait false The current thread cannot wait 'CoreGuiChangedSignal' (lacking capability RobloxScript)".to_string(),
            "mis false The current thread cannot connect 'Misprediction' (lacking capability PluginOrOpenCloud)".to_string(),
            "player false The current thread cannot create 'Player' (lacking capability WritePlayer)".to_string(),
            "coregui nil".to_string(),
            "alias false SignalBehaviorAlias is not a valid member of Workspace \"Workspace\"".to_string(),
            "stats Stats GlobalBasicSettings".to_string(),
        ] {
            assert!(has(&out, &want), "missing {want:?} in {out:#?}");
        }
        // coroutine.wrap adds the caller's position to a string error.
        assert!(out.iter().any(|t| t.starts_with("spawnc false ") && t.ends_with(DENY_SETTINGS)), "{out:#?}");
    }

    /// The command bar (harness) is identity 1: settings and Plugin /
    /// LocalUser members work, RobloxScript / RobloxEngine ones don't, and
    /// what it spawns keeps 1.
    #[test]
    fn harness_is_command_identity() {
        let (rt, _) = client("");
        harness(
            &rt,
            r#"
            printidentity()
            print("settings", (pcall(settings)))
            print("pm", tostring(PluginManager()))
            local f = Instance.new("Folder")
            print("datacost", (pcall(function() return f.DataCost end)))
            print("debugid", (pcall(function() return f:GetDebugId() end)))
            print("src", pcall(function() return f.SourceAssetId end))
            task.spawn(function() printidentity("spawned") end)
            coroutine.wrap(function() printidentity("wrapped") end)()
            print("coregui", game:GetService("CoreGui") ~= nil)
        "#,
        );
        harness(&rt, "printidentity('again')");
        let out = lines(rt);
        for want in [
            "Current identity is 1",
            "settings true",
            // Engine-only tests run without studio's plugin domain registered,
            // so the hook's default answers: PluginManager() is nil. With
            // studio (which registers src/plugin_host/api.rs at start-up) it is
            // a PluginManagerInterface (Studio 0.747, load-run1.txt); the
            // plugin checks cover that side.
            "pm nil",
            "datacost true",
            "src false The current thread cannot read 'SourceAssetId' (lacking capability RobloxScript)",
            "spawned 1",
            "wrapped 1",
            "again 1",
            "coregui true",
        ] {
            assert!(has(&out, want), "missing {want:?} in {out:#?}");
        }
        // GetDebugId exists in Studio; rustudio may not implement it, but
        // the capability itself must not be what fails.
        assert!(!out.iter().any(|t| t.contains("cannot call 'GetDebugId'")), "{out:#?}");
    }

    /// A handler runs at its connector's identity, whoever fires (measured
    /// both ways with a BindableEvent).
    #[test]
    fn handlers_run_at_connector_identity() {
        let (rt, s) = client(
            r#"
            local b = Instance.new("BindableEvent"); b.Name = "B1"; b.Parent = workspace
            b.Event:Connect(function() printidentity("script-connected") end)
            task.wait()
            workspace:WaitForChild("B2"):Fire()
        "#,
        );
        harness(
            &rt,
            r#"local b = Instance.new("BindableEvent"); b.Name = "B2"
               b.Event:Connect(function() printidentity("cmd-connected") end); b.Parent = workspace"#,
        );
        rt.run_script(s);
        harness(&rt, "workspace.B1:Fire()");
        for _ in 0..4 {
            rt.step(1.0 / 60.0);
        }
        let out = lines(rt);
        assert!(has(&out, "script-connected 2"), "{out:#?}");
        assert!(has(&out, "cmd-connected 1"), "{out:#?}");
    }

    /// The in-game menu's Settings write UserGameSettings as a CoreScript:
    /// MasterVolume is a RobloxScript member the command bar can't set.
    #[test]
    fn menu_settings_write_master_volume_as_core() {
        let (rt, _) = client("");
        let code = r#"UserSettings():GetService("UserGameSettings").MasterVolume = 0.3
            return UserSettings():GetService("UserGameSettings").MasterVolume"#;
        let ms: f64 = with_main_identity(&rt.lua, COMMAND, || rt.lua.load(r#"local g=UserSettings():GetService("UserGameSettings") g.MouseSensitivity=0.7 return g.MouseSensitivity"#).eval()).unwrap();
        assert!((ms - 0.7).abs() < 1e-6, "{ms}");
        let as_cmd = with_main_identity(&rt.lua, COMMAND, || rt.lua.load(code).eval::<f64>());
        assert!(as_cmd.is_err());
        let as_core: f64 = with_main_identity(&rt.lua, CORE, || rt.lua.load(code).eval()).unwrap();
        assert!((as_core - 0.3).abs() < 1e-6, "{as_core}");
    }

    /// A module's name can't impersonate an engine chunk (#16): game
    /// scripts' chunk names come from instance names, so a ModuleScript
    /// parented to nil and named `rustudio.x` (or another engine chunk name)
    /// must still run as the game script it is. Script-facing names stay
    /// Studio's: debug.info "s" and error positions show the bare name.
    #[test]
    fn detached_module_names_do_not_grant_engine_trust() {
        const NAMES: [&str; 9] = [
            "rustudio.audit", "rustudio.prelude", "gui_input.audit",
            "CoreGui.RobloxGui.CoreScripts/audit", "StudioTestService",
            "geometry_ops", "geometry_nav", "web_social_http", "stub-default",
        ];
        let (rt, s) = client(&format!(
            r#"
            for i, name in {{ {} }} do
                local m = workspace["Module" .. i]
                m.Parent = nil
                m.Name = name
                local r = require(m)
                print("spoof", name, r.read, r.write, r.src, r.err)
            end
        "#,
            NAMES.map(|n| format!("{n:?}")).join(", ")
        ));
        harness(
            &rt,
            r#"
            for i = 1, 9 do
                local m = Instance.new("ModuleScript")
                m.Name = "Module" .. i
                m.Source = [[
                    local f = Instance.new("Folder")
                    return {
                        read = pcall(function() return f.DataCost end),
                        write = pcall(function() f.RobloxLocked = true end),
                        src = debug.info(1, "s"),
                        err = select(2, pcall(function() error("boom") end)),
                    }
                ]] .. " -- " .. i
                m.Parent = workspace
            end
        "#,
        );
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = lines(rt);
        for name in NAMES {
            let want = format!("spoof {name} false false {name} {name}:6: boom");
            assert!(has(&out, &want), "missing {want:?} in {out:#?}");
        }
    }

    /// Long full names show as Studio's `=` chunk names do: the first 255
    /// bytes, not `@`'s "..." + tail.
    #[test]
    fn place_chunk_names_show_like_engine_names() {
        let lua = Lua::new();
        let long = "Workspace.".to_string() + &"x".repeat(400);
        for name in ["Workspace.Script", long.as_str()] {
            let place: String = lua
                .load(r#"return debug.info(1, "s")"#)
                .set_name(crate::runtime::place_chunk_name(name))
                .eval()
                .unwrap();
            let engine: String = lua
                .load(r#"return debug.info(1, "s")"#)
                .set_name(format!("={name}"))
                .eval()
                .unwrap();
            assert_eq!(place, engine);
        }
        assert!(!internal_chunk(crate::runtime::place_chunk_name("rustudio.x").as_bytes()));
        assert!(internal_chunk(b"=rustudio.x"));
    }

    /// A content id gives a game script Roblox content, not the person's
    /// files: `file://` and plain paths don't load, and nothing of the image
    /// reaches the script.
    #[test]
    fn content_ids_do_not_read_local_files() {
        let dir = std::env::temp_dir().join(format!("rustudio-content-ids-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("private.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([12, 34, 56, 255]))
            .save(&png)
            .unwrap();
        let path = png.display().to_string();
        let (rt, s) = client(&format!(
            r#"
            local assets = game:GetService("AssetService")
            for _, id in {{ {file:?}, {path:?} }} do
                local ok, image = pcall(function() return assets:CreateEditableImageAsync(Content.fromUri(id)) end)
                print("loaded", ok, if ok then buffer.readu8(image:ReadPixelsBuffer(Vector2.zero, Vector2.one), 0) else nil)
            end
        "#,
            file = format!("file://{path}"),
        ));
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = lines(rt);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            out.iter().filter(|t| *t == "loaded false nil").count(),
            2,
            "{out:#?}"
        );
    }

    /// A module runs at its requirer's identity, once per identity: a
    /// command-bar require doesn't hand game scripts its result.
    #[test]
    fn module_cache_per_identity() {
        let (rt, s) = client(r#"print("game got", require(workspace:WaitForChild("M")).id)"#);
        harness(
            &rt,
            r#"local m = Instance.new("ModuleScript"); m.Name = "M"
               m.Source = "printidentity('module') return { id = pcall(settings) and 'cmd' or 'game' }"
               m.Parent = workspace
               print("cmd got", require(m).id)"#,
        );
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = lines(rt);
        assert!(has(&out, "module 1") && has(&out, "module 2"), "{out:#?}");
        assert!(has(&out, "cmd got cmd"), "{out:#?}");
        assert!(has(&out, "game got game"), "{out:#?}");
    }

    /// rustudio's own Lua reaches restricted members on a script's behalf;
    /// the same access from the script, or through a restricted C function
    /// it hands internal code to call, is refused.
    #[test]
    fn internal_code_is_not_blocked() {
        let (rt, s) = client(
            r#"
            local f = Instance.new("Folder")
            print("via library", secTestPeek(f))
            print("direct", (pcall(function() return f.DataCost end)))
            print("call through", (pcall(secTestCall, settings)))
            print("gate through", (pcall(secTestCall, f.GetDebugId, f)))
        "#,
        );
        rt.lua
            .load(
                r#"function secTestPeek(f) return (pcall(function() return f.DataCost end)) end
                   function secTestCall(fn, ...) return fn(...) end"#,
            )
            .set_name("=rustudio.test")
            .exec()
            .unwrap();
        rt.run_script(s);
        rt.step(1.0 / 60.0);
        let out = lines(rt);
        assert!(has(&out, "via library true"), "{out:#?}");
        assert!(has(&out, "direct false"), "{out:#?}");
        // A script's restricted function stays refused when internal Lua
        // is the one calling it (no observable bypass).
        assert!(has(&out, "call through false"), "{out:#?}");
        assert!(has(&out, "gate through false"), "{out:#?}");
    }

    #[test]
    fn dump_rules_match_measured_tags() {
        if rules().is_none() {
            return;
        }
        let r = rule("Folder", "DataCost").unwrap();
        assert_eq!(r.read.missing(GAME), Some("LocalUser"));
        assert_eq!(r.read.missing(COMMAND), None);
        let u = rule("Folder", "UniqueId").unwrap();
        assert_eq!(u.read.missing(GAME), Some("RobloxScript"));
        assert_eq!(u.write.missing(GAME), Some("RobloxEngine"));
        let rs = rule("RunService", "RunState").unwrap();
        assert_eq!(rs.read.missing(GAME), Some("PluginOrOpenCloud"));
        assert_eq!(rs.read.missing(COMMAND), None);
        assert!(rule("Workspace", "SignalBehaviorAlias").unwrap().not_scriptable);
        assert!(rule("Part", "Anchored").is_none());
        assert_eq!(rule("Player", "InputLatency").unwrap().read.missing(COMMAND), Some("RobloxEngine"));
        assert_eq!(rule("Instance", "SourceAssetId").unwrap().read.missing(COMMAND), Some("RobloxScript"));
    }

    #[test]
    fn context_actions_keep_registries_and_binder_identity_across_input_and_yield() {
        let (rt, _) = client("");
        with_main_identity(&rt.lua, GAME, || rt.lua.load(r#"
            local cas = game:GetService("ContextActionService")
            cas:BindAction("same", function()
                printidentity("game action")
                assert(not pcall(function() return game:GetService("GuiService").SelectedCoreObject end))
                return Enum.ContextActionResult.Pass
            end, false, Enum.KeyCode.B)
        "#).exec()).unwrap();
        with_main_identity(&rt.lua, CORE, || rt.lua.load(r#"
            local cas = game:GetService("ContextActionService")
            cas:BindCoreAction("same", function()
                printidentity("core action")
                assert(pcall(function() return game:GetService("GuiService").SelectedCoreObject end))
                __rs_input_event("Begin", "Keyboard", "B", 0, 0, 0, 0, 0, false)
                task.wait()
                printidentity("core resumed")
            end, false, Enum.KeyCode.A)
            assert(next(cas:GetBoundActionInfo("same")))
            assert(next(cas:GetBoundCoreActionInfo("same")))
        "#).exec()).unwrap();
        with_main_identity(&rt.lua, GAME, || rt.lua.load(r#"
            assert(__rs_call_action == nil)
            __rs_input_event("Begin", "Keyboard", "A", 0, 0, 0, 0, 0, false)
            game:GetService("ContextActionService"):UnbindAllActions()
        "#).exec()).unwrap();
        with_main_identity(&rt.lua, CORE, || rt.lua.load(r#"
            local cas = game:GetService("ContextActionService")
            assert(next(cas:GetBoundActionInfo("same")) == nil)
            assert(next(cas:GetBoundCoreActionInfo("same")))
        "#).exec()).unwrap();
        rt.step(1.0 / 60.0);
        let out = lines(rt);
        assert!(has(&out, &format!("core action {CORE}")), "{out:?}");
        assert!(has(&out, &format!("game action {GAME}")), "{out:?}");
        assert!(has(&out, &format!("core resumed {CORE}")), "{out:?}");
    }

    #[test]
    fn shutdown_uses_local_user_security() {
        let (rt, _) = client("");
        assert!(with_main_identity(&rt.lua, GAME, || rt.lua.load("game:Shutdown()").exec()).is_err());
        assert!(!rt.world_mut().unwrap().shutdown_requested);
        with_main_identity(&rt.lua, CORE, || rt.lua.load("game:Shutdown()").exec()).unwrap();
        assert!(rt.world_mut().unwrap().shutdown_requested);
    }

    #[test]
    fn core_gui_and_locked_instances_refused_through_object_value() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let ws = doc.workspace().unwrap();
        let core_gui = doc.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"));
        let core_child = doc.dom.insert(core_gui, InstanceBuilder::new("ScreenGui").with_name("RobloxGui"));
        let core_packages = doc.dom.insert(root, InstanceBuilder::new("CorePackages").with_name("CorePackages"));
        let locked = doc.dom.insert(
            ws,
            InstanceBuilder::new("Folder")
                .with_name("LockedFolder")
                .with_property("RobloxLocked", Variant::Bool(true)),
        );
        doc.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue")
                .with_name("RefCoreGui")
                .with_property("Value", Variant::Ref(core_gui)),
        );
        doc.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue")
                .with_name("RefCoreChild")
                .with_property("Value", Variant::Ref(core_child)),
        );
        doc.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue")
                .with_name("RefCorePackages")
                .with_property("Value", Variant::Ref(core_packages)),
        );
        doc.dom.insert(
            ws,
            InstanceBuilder::new("ObjectValue")
                .with_name("RefLocked")
                .with_property("Value", Variant::Ref(locked)),
        );

        let rt = Runtime::new().unwrap();
        let mut w = World::new(doc, RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();

        // Game scripts (identity 2) receive the userdata from ObjectValue.Value
        // (matching Studio), but every access raises lacking capability Plugin.
        with_main_identity(&rt.lua, GAME, || {
            rt.lua
                .load(
                    r#"
                    local function expect_denied(target, fn)
                        local ok, err = pcall(fn)
                        assert(not ok, "expected denial for " .. target)
                        local want = "The current thread cannot access '" .. target .. "' (lacking capability Plugin)"
                        assert(
                            tostring(err):find(want, 1, true),
                            "expected '" .. want .. "', got: " .. tostring(err)
                        )
                    end

                    local cg = workspace.RefCoreGui.Value
                    assert(typeof(cg) == "Instance")
                    assert(cg == workspace.RefCoreGui.Value)
                    expect_denied("CoreGui", function() return tostring(cg) end)
                    expect_denied("CoreGui", function() return cg.Name end)
                    expect_denied("CoreGui", function() return cg.ClassName end)
                    expect_denied("CoreGui", function() return cg.Parent end)
                    expect_denied("CoreGui", function() return cg.RobloxGui end)
                    expect_denied("CoreGui", function() cg.Name = "X" end)
                    expect_denied("CoreGui", function() return cg:GetChildren() end)
                    expect_denied("CoreGui", function() return cg:GetDescendants() end)
                    expect_denied("CoreGui", function() return cg:FindFirstChild("RobloxGui") end)
                    expect_denied("CoreGui", function() return cg:IsA("CoreGui") end)
                    expect_denied("CoreGui", function()
                        local p = Instance.new("Folder")
                        p.Parent = cg
                    end)

                    local cc = workspace.RefCoreChild.Value
                    expect_denied("Instance", function() return tostring(cc) end)
                    expect_denied("Instance", function() return cc.Name end)
                    expect_denied("Instance", function() return cc.ClassName end)
                    expect_denied("Instance", function() return cc:GetChildren() end)
                    expect_denied("Instance", function() return cc:IsA("ScreenGui") end)
                    expect_denied("Instance", function() cc.Name = "Y" end)

                    local cp = workspace.RefCorePackages.Value
                    expect_denied("CorePackages", function() return tostring(cp) end)
                    expect_denied("CorePackages", function() return cp.Name end)
                    expect_denied("CorePackages", function() return cp:IsA("CorePackages") end)

                    local lf = workspace.RefLocked.Value
                    expect_denied("Instance", function() return tostring(lf) end)
                    expect_denied("Instance", function() return lf.Name end)
                    expect_denied("Instance", function() return lf.ClassName end)
                    expect_denied("Instance", function() return lf:GetChildren() end)
                    expect_denied("Instance", function() lf.Name = "Z" end)
                    "#,
                )
                .exec()
        })
        .unwrap();

        // Plugins and CoreScripts retain Plugin capability and can access all of them,
        // including newly reparented / newly RobloxLocked instances.
        with_main_identity(&rt.lua, PLUGIN_IDENT, || {
            rt.lua
                .load(
                    r#"
                    local cg = workspace.RefCoreGui.Value
                    assert(tostring(cg) == "CoreGui")
                    assert(cg.ClassName == "CoreGui")
                    assert(cg:IsA("CoreGui"))
                    assert(#cg:GetChildren() == 1)

                    -- Normal instance becomes protected when reparented into CoreGui or locked.
                    local moved = Instance.new("Folder")
                    moved.Name = "MovedLater"
                    local _ = moved.ClassName
                    moved.Parent = cg
                    local ov1 = Instance.new("ObjectValue")
                    ov1.Name = "RefMoved"
                    ov1.Value = moved
                    ov1.Parent = workspace

                    local lockedLater = Instance.new("Folder")
                    lockedLater.Name = "LockedLater"
                    local _ = lockedLater.ClassName
                    lockedLater.Parent = workspace
                    lockedLater.RobloxLocked = true
                    local ov2 = Instance.new("ObjectValue")
                    ov2.Name = "RefLockedLater"
                    ov2.Value = lockedLater
                    ov2.Parent = workspace
                    "#,
                )
                .exec()
        })
        .unwrap();

        // Game scripts cannot access instances that became protected after their userdata was cached.
        with_main_identity(&rt.lua, GAME, || {
            rt.lua
                .load(
                    r#"
                    for _, ovName in { "RefMoved", "RefLockedLater" } do
                        local inst = workspace[ovName].Value
                        local ok1, err1 = pcall(function() return inst.ClassName end)
                        assert(not ok1 and tostring(err1):find("lacking capability Plugin", 1, true), tostring(err1))
                        local ok2, err2 = pcall(function() return inst:IsA("Folder") end)
                        assert(not ok2 and tostring(err2):find("lacking capability Plugin", 1, true), tostring(err2))
                        local ok3, err3 = pcall(function() return tostring(inst) end)
                        assert(not ok3 and tostring(err3):find("lacking capability Plugin", 1, true), tostring(err3))
                    end
                    "#,
                )
                .exec()
        })
        .unwrap();
    }

    /// SetCore hands its handler a copy of the value, as Bindable arguments
    /// cross: no metatables, no functions, so a game script's code never
    /// runs inside the CoreScript's handler at its identity.
    #[test]
    fn set_core_copies_values_and_runs_at_registrant_identity() {
        let (rt, _) = client("");
        with_main_identity(&rt.lua, CORE, || {
            rt.lua
                .load(
                    r#"game:GetService("StarterGui"):RegisterSetCore("ProbeCore", function(v)
                        _G.probe = {
                            privileged = pcall(settings),
                            mt = getmetatable(v),
                            fn = v.f,
                            x = v.x,
                            nested = v.t and getmetatable(v.t),
                        }
                    end)"#,
                )
                .exec()
        })
        .unwrap();
        let out: String = with_main_identity(&rt.lua, GAME, || {
            rt.lua
                .load(
                    r#"local hits = 0
                    local evil = setmetatable({}, {__index = function() hits += 1 end})
                    local v = setmetatable({x = 1, f = print, t = evil}, {__index = function() hits += 1 end})
                    game:GetService("StarterGui"):SetCore("ProbeCore", v)
                    local p = _G.probe
                    return string.format("%s %s %s %s %s %d", tostring(p.privileged), tostring(p.mt), tostring(p.fn), tostring(p.x), tostring(p.nested), hits)"#,
                )
                .eval()
        })
        .unwrap();
        assert_eq!(out, "true nil nil 1 nil 0");
    }
    #[test]
    fn sandboxed_containers_enforce_capabilities_and_write_boundaries() {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        // Enable LoadStringEnabled so we can test both server loadstring() and sandbox LoadString gating.
        d.dom.get_by_ref_mut(sss).unwrap().properties.insert("LoadStringEnabled".into(), Variant::Bool(true));

        let outside = d.dom.insert(ws, InstanceBuilder::new("Part").with_name("OutsidePart"));
        let remote = d.dom.insert(ws, InstanceBuilder::new("RemoteEvent").with_name("TestRemote"));
        let gui = d.dom.insert(ws, InstanceBuilder::new("Frame").with_name("TestFrame"));

        // Unsandboxed helper module outside the sandbox (to verify require() never escapes sandbox).
        let _helper = d.dom.insert(
            ws,
            InstanceBuilder::new("ModuleScript")
                .with_name("OutsideHelper")
                .with_property("Source", "return function(p) p.Name = 'Escaped' end".to_string()),
        );

        // Outer sandbox grants RunServerScript | CreateInstances | Basic | DataStore.
        let outer_caps = CAP_RUN_SERVER_SCRIPT | CAP_CREATE_INSTANCES | CAP_BASIC | cap_name_to_bit("DataStore");
        let outer = d.dom.insert(
            ws,
            InstanceBuilder::new("Folder")
                .with_name("OuterBox")
                .with_property("Sandboxed", Variant::Bool(true))
                .with_property(
                    "Capabilities",
                    Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(outer_caps)),
                ),
        );
        let _outer_part = d.dom.insert(outer, InstanceBuilder::new("Part").with_name("OuterPart"));

        // Inner sandbox intersects capabilities down to RunServerScript | CreateInstances | Basic (drops DataStore).
        let inner_caps = CAP_RUN_SERVER_SCRIPT | CAP_CREATE_INSTANCES | CAP_BASIC;
        let inner = d.dom.insert(
            outer,
            InstanceBuilder::new("Folder")
                .with_name("InnerBox")
                .with_property("Sandboxed", Variant::Bool(true))
                .with_property(
                    "Capabilities",
                    Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(inner_caps)),
                ),
        );
        let _inner_part = d.dom.insert(inner, InstanceBuilder::new("Part").with_name("InnerPart"));

        // Blocked script: container lacks RunServerScript, so it must never execute.
        let blocked_box = d.dom.insert(
            ws,
            InstanceBuilder::new("Folder")
                .with_name("NoRunBox")
                .with_property("Sandboxed", Variant::Bool(true))
                .with_property(
                    "Capabilities",
                    Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(CAP_BASIC)),
                ),
        );
        let blocked_script = d.dom.insert(
            blocked_box,
            InstanceBuilder::new("Script")
                .with_name("Blocked")
                .with_property("Source", "shared.blocked_ran = true".to_string()),
        );

        let sb_script = d.dom.insert(
            inner,
            InstanceBuilder::new("Script")
                .with_name("SandboxedScript")
                .with_property(
                    "Source",
                    r#"
                    -- SecurityCapabilities.fromCurrent() reflects intersected sandbox caps.
                    local cur = SecurityCapabilities.fromCurrent()
                    assert(cur.RunServerScript == true and cur.CreateInstances == true and cur.Basic == true)
                    assert(cur.DataStore == false and cur.RemoteEvent == false and cur.AccessOutsideWrite == false)

                    -- Can write inside own sandbox.
                    local innerPart = script.Parent.InnerPart
                    innerPart.Name = "RenamedInner"
                    assert(innerPart.Name == "RenamedInner")

                    -- Can create new detached instances (has CreateInstances) and parent into own sandbox.
                    local created = Instance.new("Part")
                    created.Name = "CreatedInside"
                    created.Parent = script.Parent
                    assert(created.Parent == script.Parent)

                    -- Cannot write to unsandboxed outside instance.
                    local ok1, err1 = pcall(function() workspace.OutsidePart.Name = "Hacked" end)
                    assert(not ok1 and tostring(err1):find("has the Sandboxed property set to false but the calling thread is sandboxed", 1, true), tostring(err1))

                    -- Cannot write to outer sandbox that has additional capability (DataStore).
                    local ok2, err2 = pcall(function() workspace.OuterBox.OuterPart.Name = "Hacked" end)
                    assert(not ok2 and tostring(err2):find("has an additional value for the Capabilities property: DataStore", 1, true), tostring(err2))

                    -- Cannot reparent into unsandboxed target.
                    local ok3, err3 = pcall(function() created.Parent = workspace end)
                    assert(not ok3 and tostring(err3):find("target location is not Sandboxed", 1, true), tostring(err3))

                    -- Cannot reparent into outer sandbox with additional capability.
                    local ok4, err4 = pcall(function() created.Parent = workspace.OuterBox end)
                    assert(not ok4 and tostring(err4):find("target location has access to additional capability: DataStore", 1, true), tostring(err4))

                    -- Cannot destroy outside instance.
                    local ok5, err5 = pcall(function() workspace.OutsidePart:Destroy() end)
                    assert(not ok5 and tostring(err5):find("Sandboxed property set to false", 1, true), tostring(err5))

                    -- API capability gates: DataStore, RemoteEvent, UI, CapabilityControl, LoadString.
                    local ok_ds, err_ds = pcall(function() game:GetService("DataStoreService"):GetDataStore("X") end)
                    assert(not ok_ds and tostring(err_ds):find("lacking capability DataStore", 1, true), tostring(err_ds))

                    local ok_re, err_re = pcall(function() workspace.TestRemote:FireAllClients() end)
                    assert(not ok_re and tostring(err_re):find("lacking capability RemoteEvent", 1, true), tostring(err_re))

                    local ok_ev, err_ev = pcall(function() workspace.TestRemote.OnServerEvent:Connect(function() end) end)
                    assert(not ok_ev and tostring(err_ev):find("lacking capability RemoteEvent", 1, true), tostring(err_ev))

                    local ok_ui, err_ui = pcall(function() return workspace.TestFrame.Visible end)
                    assert(not ok_ui and tostring(err_ui):find("lacking capability UI", 1, true), tostring(err_ui))

                    local ok_cc, err_cc = pcall(function() return script.Parent.Sandboxed end)
                    assert(not ok_cc and tostring(err_cc):find("lacking capability CapabilityControl", 1, true), tostring(err_cc))

                    local ok_ls, err_ls = pcall(function() return loadstring("return 1 + 2") end)
                    assert(not ok_ls and tostring(err_ls):find("lacking capability LoadString", 1, true), tostring(err_ls))

                    -- Requiring an unsandboxed ModuleScript cannot escape the sandbox.
                    local helper = require(workspace.OutsideHelper)
                    local ok_esc, err_esc = pcall(function() helper(workspace.OutsidePart) end)
                    assert(not ok_esc and tostring(err_esc):find("Sandboxed property set to false", 1, true), tostring(err_esc))

                    shared.sandbox_ok = true
                    "#
                    .to_string(),
                ),
        );

        // Unsandboxed server script: full access, loadstring works when LoadStringEnabled = true,
        // and Instance.Capabilities / Instance.Sandboxed round-trip cleanly.
        let free_script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("FreeScript")
                .with_property(
                    "Source",
                    r#"
                    local fn, err = loadstring("return 40 + 2")
                    assert(type(fn) == "function" and err == nil and fn() == 42, tostring(err))
                    local bad, serr = loadstring("return (")
                    assert(bad == nil and type(serr) == "string")

                    local box = workspace.OuterBox
                    assert(box.Sandboxed == true)
                    assert(box.Capabilities.DataStore == true and box.Capabilities.RunServerScript == true)
                    assert(SecurityCapabilities.fromCurrent().DataStore == true)
                    shared.free_ok = true
                    "#
                    .to_string(),
                ),
        );

        let _ = (outside, remote, gui);
        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.side = Side::Server;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(blocked_script);
        rt.run_script(sb_script);
        rt.run_script(free_script);
        rt.step(0.05);

        let g = rt.lua.globals();
        let out = rt.world_mut().unwrap().output.clone();
        let gt: Table = g.get("shared").unwrap();
        assert_eq!(gt.get::<Option<bool>>("blocked_ran").unwrap(), None, "script without RunServerScript ran: {out:?}");
        assert_eq!(gt.get::<Option<bool>>("sandbox_ok").unwrap(), Some(true), "sandbox test failed: {out:?}");
        assert_eq!(gt.get::<Option<bool>>("free_ok").unwrap(), Some(true), "free/loadstring test failed: {out:?}");
    }

    #[test]
    fn sandbox_access_outside_write_and_client_loadstring() {
        let mut d = Document::new_place();
        let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        d.dom.get_by_ref_mut(sss).unwrap().properties.insert("LoadStringEnabled".into(), Variant::Bool(true));
        let _outside = d.dom.insert(ws, InstanceBuilder::new("Part").with_name("OutPart"));

        let caps = CAP_RUN_SERVER_SCRIPT | CAP_ACCESS_OUTSIDE_WRITE | CAP_LOAD_STRING;
        let box_ref = d.dom.insert(
            ws,
            InstanceBuilder::new("Folder")
                .with_name("WriteBox")
                .with_property("Sandboxed", Variant::Bool(true))
                .with_property(
                    "Capabilities",
                    Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(caps)),
                ),
        );
        let s = d.dom.insert(
            box_ref,
            InstanceBuilder::new("Script")
                .with_name("Writer")
                .with_property(
                    "Source",
                    r#"
                    local p = workspace.OutPart
                    p.Name = "AllowedOutside"
                    assert(p.Name == "AllowedOutside")
                    local ok_new, err_new = pcall(function() return Instance.new("Part") end)
                    assert(not ok_new and tostring(err_new):find("lacking capability CreateInstances", 1, true), tostring(err_new))
                    local fn = assert(loadstring("return 7 * 6"))
                    assert(fn() == 42)
                    shared.ok = true
                    "#
                    .to_string(),
                ),
        );

        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Run);
        w.side = Side::Server;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script(s);
        rt.step(0.05);
        let out = rt.world_mut().unwrap().output.clone();
        let gt: Table = rt.lua.globals().get("shared").unwrap();
        assert_eq!(gt.get::<Option<bool>>("ok").unwrap(), Some(true), "{out:?}");

        // Client always refuses loadstring() even when LoadStringEnabled = true.
        let (crt, cs) = client(r#"
            local ok, err = pcall(function() return loadstring("return 1") end)
            assert(not ok and tostring(err):find("loadstring() is not available", 1, true), tostring(err))
            shared.client_ok = true
        "#);
        crt.run_script(cs);
        crt.step(0.05);
        let cout = crt.world_mut().unwrap().output.clone();
        let cgt: Table = crt.lua.globals().get("shared").unwrap();
        assert_eq!(cgt.get::<Option<bool>>("client_ok").unwrap(), Some(true), "{cout:?}");
    }

}
