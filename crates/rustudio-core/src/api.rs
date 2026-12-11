//! Studio's own API dump (app/api-dump.json, written by Studio
//! 0.744.0.7441077's `-API`: 942 classes, 3796 properties, 3374 functions,
//! 849 events, 652 enums), indexed for the gap telemetry and the
//! coverage table: which members exist, where they are declared, and what a
//! game script may touch (Security None).

use std::collections::HashMap;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Property,
    Function,
    Event,
    Callback,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Property => "property",
            Kind::Function => "function",
            Kind::Event => "event",
            Kind::Callback => "callback",
        }
    }
}

/// A member's api-dump `ThreadSafety` (missing: Unsafe).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThreadSafety {
    #[default]
    Unsafe,
    ReadSafe,
    Safe,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub category: String,
    pub type_name: String,
    pub optional: bool,
}

#[derive(Clone, Debug)]
pub struct Member {
    pub kind: Kind,
    pub security: String,
    /// Saved in place files (Serialization.CanLoad): the value a script reads
    /// is the stored one. Not saved = the engine works it out at run time.
    pub can_load: bool,
    pub can_save: bool,
    pub read_only: bool,
    pub not_replicated: bool,
    pub deprecated: bool,
    /// The Properties panel's category ("Appearance", "Data"...).
    pub category: String,
    /// Tagged Hidden or NotBrowsable: never listed in Properties.
    pub hidden: bool,
    /// For Class-typed (`Variant::Ref`) properties, the expected Roblox class
    /// (e.g. "Attachment", "BasePart", "Instance").
    pub value_class: Option<String>,
    /// Raw `(Category, Name)` from `ValueType` in the API dump
    /// (e.g. `("DataType", "Color3")`, `("Primitive", "bool")`, `("Enum", "Material")`).
    pub value_type: Option<(String, String)>,
    /// For Function / Event / Callback members: `(param_name, type_name)` from `Parameters`.
    pub parameters: Vec<(String, String)>,
    /// For Function / Callback members: `(Category, Name)` from `ReturnType`.
    pub return_type: Option<(String, String)>,
    /// `"SimulationAccess": true`: usable inside BindToSimulation /
    /// BindToAnimation callbacks under Server Authority.
    pub simulation_access: bool,
    pub thread_safety: ThreadSafety,
    pub params: Vec<Param>,
}

#[derive(Debug, Default)]
pub struct Class {
    pub superclass: Option<String>,
    pub members: HashMap<String, Member>,
    /// Declaration order, for stable listings.
    pub order: Vec<String>,
    pub creatable: bool,
    pub service: bool,
}

#[derive(Debug, Default)]
pub struct Api {
    pub classes: HashMap<String, Class>,
    pub class_order: Vec<String>,
    /// (enum, legacy item name) → the item's name now: the dump's
    /// LegacyNames (Enum.ContextActionPriority.Default is Medium).
    pub legacy_enum_items: HashMap<(String, String), String>,
    /// Every enum of the dump: name → (item, value). Enums Studio has that
    /// the reflection database lacks (ProjectionType, OrthographicMode…)
    /// come from here (ltypes::LEnumItem).
    pub enums: HashMap<String, Vec<(String, u32)>>,
}

impl Api {
    /// Expected class for a Class-typed (`Variant::Ref`) property on `class`
    /// (walking its superclass chain).
    pub fn prop_value_class(&self, class: &str, prop: &str) -> Option<&str> {
        let mut cur = Some(class);
        while let Some(name) = cur {
            let c = self.classes.get(name)?;
            if let Some(m) = c.members.get(prop) {
                if m.kind == Kind::Property {
                    return m.value_class.as_deref();
                }
            }
            cur = c.superclass.as_deref();
        }
        None
    }
}

fn dump_path() -> std::path::PathBuf {
    std::env::var_os("RUSTUDIO_API_DUMP")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::paths::resource("api-dump.json"))
}

/// The workspace's api-dump.json as it was at build time (build.rs).
const BUILT_IN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/api-dump.json.gz"));

fn built_in() -> Option<String> {
    use std::io::Read as _;
    let mut out = String::new();
    flate2::read::GzDecoder::new(BUILT_IN).read_to_string(&mut out).ok()?;
    Some(out)
}

/// The dump at `path`, else the built-in copy. A binary whose source tree
/// is not on the machine it runs on (built on a build host or from a git
/// dependency, as rustudio-client is) had no dump before the built-in copy:
/// scripts then lost the dump's LegacyNames (`Enum.Font.GothamSemibold` is
/// GothamMedium) and the member check that makes `module.source` a child
/// named "source" rather than the Source property.
fn read_dump(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path).ok().or_else(built_in)
}

/// The dump's JSON text: `RUSTUDIO_API_DUMP`, else api-dump.json beside the
/// executable or in the source tree, else the copy built in.
pub fn dump_text() -> Option<String> {
    read_dump(&dump_path())
}

/// The dump, parsed once.
pub fn get() -> Option<&'static Api> {
    static API: LazyLock<Option<Api>> = LazyLock::new(|| parse(&dump_text()?));
    API.as_ref()
}

pub fn parse(text: &str) -> Option<Api> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut api = Api::default();
    for c in v.get("Classes")?.as_array()? {
        let name = c.get("Name")?.as_str()?.to_string();
        let tags: Vec<&str> = c
            .get("Tags")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let mut class = Class {
            superclass: c
                .get("Superclass")
                .and_then(|s| s.as_str())
                .filter(|s| *s != "<<<ROOT>>>")
                .map(str::to_string),
            creatable: !tags.contains(&"NotCreatable") && !tags.contains(&"Service"),
            service: tags.contains(&"Service"),
            ..Default::default()
        };
        for m in c.get("Members").and_then(|m| m.as_array()).into_iter().flatten() {
            let Some(mname) = m.get("Name").and_then(|n| n.as_str()) else {
                continue;
            };
            let kind = match m.get("MemberType").and_then(|t| t.as_str()) {
                Some("Property") => Kind::Property,
                Some("Function") => Kind::Function,
                Some("Event") => Kind::Event,
                Some("Callback") => Kind::Callback,
                _ => continue,
            };
            let security = match m.get("Security") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(o) => o
                    .get("Read")
                    .and_then(|r| r.as_str())
                    .unwrap_or("None")
                    .to_string(),
                None => "None".into(),
            };
            let mtags: Vec<&str> = m
                .get("Tags")
                .and_then(|t| t.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let can_load = m
                .get("Serialization")
                .and_then(|s| s.get("CanLoad"))
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            let can_save = m
                .get("Serialization")
                .and_then(|s| s.get("CanSave"))
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            class.order.push(mname.to_string());
            class.members.insert(
                mname.to_string(),
                Member {
                    kind,
                    security,
                    can_load,
                    can_save,
                    read_only: mtags.contains(&"ReadOnly"),
                    not_replicated: mtags.contains(&"NotReplicated"),
                    deprecated: mtags.contains(&"Deprecated"),
                    category: m
                        .get("Category")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string(),
                    hidden: mtags.contains(&"Hidden") || mtags.contains(&"NotBrowsable"),
                    value_class: m
                        .get("ValueType")
                        .filter(|vt| vt.get("Category").and_then(|c| c.as_str()) == Some("Class"))
                        .and_then(|vt| vt.get("Name"))
                        .and_then(|n| n.as_str())
                        .map(str::to_string),
                    value_type: m.get("ValueType").and_then(|vt| {
                        let cat = vt.get("Category").and_then(|c| c.as_str())?;
                        let name = vt.get("Name").and_then(|n| n.as_str())?;
                        Some((cat.to_string(), name.to_string()))
                    }),
                    parameters: m
                        .get("Parameters")
                        .and_then(|p| p.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|param| {
                                    let pname = param.get("Name")?.as_str()?.to_string();
                                    let ptype = param
                                        .get("Type")
                                        .and_then(|t| t.get("Name"))
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("any")
                                        .to_string();
                                    Some((pname, ptype))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    return_type: m.get("ReturnType").and_then(|rt| {
                        let obj = if rt.is_array() { rt.as_array()?.first()? } else { rt };
                        let cat = obj.get("Category").and_then(|c| c.as_str())?;
                        let name = obj.get("Name").and_then(|n| n.as_str())?;
                        Some((cat.to_string(), name.to_string()))
                    }),
                    simulation_access: m.get("SimulationAccess").and_then(|b| b.as_bool()).unwrap_or(false),
                    thread_safety: match m.get("ThreadSafety").and_then(|t| t.as_str()) {
                        Some("Safe") => ThreadSafety::Safe,
                        Some("ReadSafe") => ThreadSafety::ReadSafe,
                        _ => ThreadSafety::Unsafe,
                    },
                    params: m
                        .get("Parameters")
                        .and_then(|p| p.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|p| {
                                    let name = p.get("Name")?.as_str()?.to_string();
                                    let vt = p.get("Type")?;
                                    let category = vt.get("Category")?.as_str()?.to_string();
                                    let type_name = vt.get("Name")?.as_str()?.to_string();
                                    let optional = p.get("Default").is_some();
                                    Some(Param { name, category, type_name, optional })
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                },
            );
        }
        api.class_order.push(name.clone());
        api.classes.insert(name, class);
    }
    for e in v.get("Enums").and_then(|e| e.as_array()).into_iter().flatten() {
        let Some(en) = e.get("Name").and_then(|n| n.as_str()) else {
            continue;
        };
        // An enum with no items still exists (AudioCaptureMode in 0.744).
        api.enums.entry(en.to_string()).or_default();
        for it in e.get("Items").and_then(|i| i.as_array()).into_iter().flatten() {
            let Some(name) = it.get("Name").and_then(|n| n.as_str()) else {
                continue;
            };
            if let Some(v) = it.get("Value").and_then(|v| v.as_u64()) {
                api.enums.entry(en.to_string()).or_default().push((name.to_string(), v as u32));
            }
            for old in it.get("LegacyNames").and_then(|l| l.as_array()).into_iter().flatten() {
                if let Some(old) = old.as_str() {
                    api.legacy_enum_items
                        .insert((en.to_string(), old.to_string()), name.to_string());
                }
            }
        }
    }
    // Studio 0.747 enum additions absent from older bundled dumps.
    api.enums.entry("PlayerDeviceTrustLevel".to_string()).or_insert_with(|| {
        vec![
            ("Pending".to_string(), 0),
            ("Low".to_string(), 1),
            ("Medium".to_string(), 2),
            ("High".to_string(), 3),
            ("Full".to_string(), 4),
        ]
    });
    if let Some(player) = api.classes.get_mut("Player") {
        let add_prop = |members: &mut HashMap<String, Member>, name: &str, vcat: &str, vname: &str, ro: bool| {
            members.entry(name.to_string()).or_insert_with(|| Member {
                kind: Kind::Property,
                security: "None".to_string(),
                can_load: true,
                can_save: true,
                read_only: ro,
                not_replicated: false,
                deprecated: false,
                category: String::new(),
                hidden: false,
                value_class: None,
                value_type: Some((vcat.to_string(), vname.to_string())),
                parameters: Vec::new(),
                return_type: None,
                simulation_access: false,
                thread_safety: ThreadSafety::Unsafe,
                params: Vec::new(),
            });
        };
        add_prop(&mut player.members, "AgeChecked", "Enum", "AgeCheckStatus", false);
        add_prop(&mut player.members, "DeviceTrustLevel", "Enum", "PlayerDeviceTrustLevel", true);
        add_prop(&mut player.members, "FrustumStreaming", "Enum", "FrustumStreamingMode", false);
        add_prop(&mut player.members, "HasRobloxSubscription", "Primitive", "bool", false);
        add_prop(&mut player.members, "User", "DataType", "User", false);
    }
    Some(api)
}

impl Api {
    /// The member `name` of `class` or a superclass: (declaring class, member).
    pub fn lookup<'a>(&'a self, class: &str, name: &str) -> Option<(&'a str, &'a Member)> {
        let mut cur = Some(class);
        let mut guard = 0;
        while let Some(c) = cur {
            let (k, info) = self.classes.get_key_value(c)?;
            if let Some(m) = info.members.get(name) {
                return Some((k.as_str(), m));
            }
            cur = info.superclass.as_deref();
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        None
    }

    /// `lookup` with the member's name as the dump spells it: (declaring
    /// class, member name, member), all borrowed from the parsed dump.
    pub fn lookup_entry<'a>(&'a self, class: &str, name: &str) -> Option<(&'a str, &'a str, &'a Member)> {
        let mut cur = Some(class);
        let mut guard = 0;
        while let Some(c) = cur {
            let (k, info) = self.classes.get_key_value(c)?;
            if let Some((n, m)) = info.members.get_key_value(name) {
                return Some((k.as_str(), n.as_str(), m));
            }
            cur = info.superclass.as_deref();
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        None
    }

    /// Like `lookup`, with the dump's own strings: (declaring class, member
    /// name), borrowed from the parsed dump (no allocation on hot paths).
    pub fn lookup_names<'a>(&'a self, class: &str, name: &str) -> Option<(&'a str, &'a str)> {
        let mut cur = Some(class);
        let mut guard = 0;
        while let Some(c) = cur {
            let (k, info) = self.classes.get_key_value(c)?;
            if let Some((m, _)) = info.members.get_key_value(name) {
                return Some((k.as_str(), m.as_str()));
            }
            cur = info.superclass.as_deref();
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        None
    }

    /// Whether `class` is `base` or derives from it.
    pub fn is_a(&self, class: &str, base: &str) -> bool {
        let mut cur = Some(class);
        let mut guard = 0;
        while let Some(c) = cur {
            if c == base {
                return true;
            }
            cur = self.classes.get(c).and_then(|i| i.superclass.as_deref());
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        false
    }

    pub fn count(&self, kind: Kind, game_only: bool) -> usize {
        self.classes
            .values()
            .flat_map(|c| c.members.values())
            .filter(|m| m.kind == kind && (!game_only || m.security == "None"))
            .count()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dump_counts_match_studio() {
        let Some(api) = super::get() else { return };
        use super::Kind::*;
        // Studio 0.744.0.7441077's own `-API` dump, plus Studio 0.750.0.7502041
        // spawn effects (+1 class AvatarEffectDescription, +3 properties, +2 functions,
        // +1 enum AvatarEffectType, +SpawnEffect on AssetType/AvatarAssetType),
        // plus Studio 0.748+ AudioStreamReader/AudioStreamWriter (+2 classes,
        // +8 properties, +10 functions, +2 events).
        assert_eq!(api.classes.len(), 945);
        // (+1: DataModel.ServerRegion; +3: AvatarEffectDescription.{AssetId,EffectType}, AvatarAccessoryRules.EnableSpawnEffects; +1: Player.User; +8: AudioStreamReader/Writer.)
        assert_eq!(api.count(Property, false), 3809);
        // (+2: Humanoid.PlayAvatarEffectAsync, Player.HasSpawnEffectPlayed; +10: AudioStreamReader/Writer.)
        assert_eq!(api.count(Function, false), 3386);
        assert_eq!(api.count(Event, false), 851);
        let (decl, m) = api.lookup("Part", "Anchored").unwrap();
        assert_eq!(decl, "BasePart");
        assert_eq!(m.kind, Property);
        assert!(api.lookup("Part", "Destroy").is_some());
        assert_eq!(api.enums.len(), 654);
        assert!(api.lookup("UserInputService", "IsWindowFocused").is_none());
    }

    /// The flags the simulation-access rule reads (sim_access.rs in the
    /// engine), against this repo's dump.
    #[test]
    fn simulation_access_and_thread_safety() {
        let Some(api) = super::get() else { return };
        use super::ThreadSafety::*;
        let sa = |c: &str, m: &str| api.lookup(c, m).unwrap_or_else(|| panic!("{c}.{m}")).1.simulation_access;
        let ts = |c: &str, m: &str| api.lookup(c, m).unwrap_or_else(|| panic!("{c}.{m}")).1.thread_safety;
        for (c, m) in [
            ("Part", "CFrame"),
            ("Part", "FindFirstChild"),
            ("HingeConstraint", "AngularVelocity"),
            ("VehicleSeat", "ThrottleFloat"),
            ("PrismaticConstraint", "Velocity"),
            ("Player", "GetCameraState"),
        ] {
            assert!(sa(c, m), "{c}.{m}");
        }
        for (c, m) in [("Part", "Color"), ("Part", "Destroy"), ("Player", "Character"), ("Part", "FindFirstChildOfClass")] {
            assert!(!sa(c, m), "{c}.{m}");
        }
        for (c, m) in [
            ("Players", "GetPlayers"),
            ("Part", "IsA"),
            ("Part", "FindFirstChildOfClass"),
            ("CollectionService", "GetTagged"),
            ("RunService", "IsServer"),
        ] {
            assert_eq!(ts(c, m), Safe, "{c}.{m}");
        }
        for (c, m) in [
            ("DataModel", "GetService"),
            ("Part", "WaitForChild"),
            ("Part", "AddTag"),
            ("RunService", "SetPredictionMode"),
            ("Part", "Destroy"),
            ("Part", "ClearAllChildren"),
        ] {
            assert_eq!(ts(c, m), Unsafe, "{c}.{m}");
        }
        assert_eq!(api.lookup("Part", "Color").unwrap().0, "BasePart");
        assert_eq!(api.lookup("Part", "Name").unwrap().0, "Instance");
        assert_eq!(api.lookup("PrismaticConstraint", "Velocity").unwrap().0, "SlidingBallConstraint");
        assert_eq!(api.lookup("Part", "IsA").unwrap().0, "Object");
        // 442 members of the API dump carry SimulationAccess.
        let n: usize = api.classes.values().flat_map(|c| c.members.values()).filter(|m| m.simulation_access).count();
        assert_eq!(n, 442);
    }

    #[test]
    fn missing_dump_file_reads_the_built_in_copy() {
        let text = super::read_dump(std::path::Path::new("/nonexistent/api-dump.json")).unwrap();
        let api = super::parse(&text).unwrap();
        // [verified: version-7f4fdf0456f844a4-API-Dump.json and Studio
        // 0.744's: Font.GothamMedium = 18, LegacyNames GothamSemibold,
        // MontserratMedium]
        let key = ("Font".to_string(), "GothamSemibold".to_string());
        assert_eq!(api.legacy_enum_items.get(&key).map(String::as_str), Some("GothamMedium"));
        assert!(api.lookup("ModuleScript", "Source").is_some());
        assert!(api.lookup("ModuleScript", "source").is_none());
    }
}
