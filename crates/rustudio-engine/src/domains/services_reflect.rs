//! ReflectionService, from Studio's API dump (app/api-dump.json), in the
//! shapes Studio 0.744 returns (measured in an offline Studio):
//! - classes: {Name, Superclass, Subclasses (direct, when any), Serialized,
//!   Display = {Category = "General"}, Permits = {New | GetService = caps}}
//! - properties: {Name, Owner, Type, Display = {Category, DeprecationMessage?},
//!   Serialized, Permits = {Read?, Write?}} (non-scriptable: Permits = {})
//! - methods: {Name, Owner, ReturnType, Parameters = {{Name, Type, DefaultValue?}},
//!   Display = {}, Permits = {Call, CallParallel?}}
//! - events: {Name, Owner, Parameters, Display = {}, Permits = {Listen}}
//! Members are listed class by class from the class itself up to Object,
//! each class's in byte order of name. Types: {EngineType, ScriptType?,
//! EnumType? | InstanceType?}.
//! Known differences: Studio's own reflection database has members the
//! dump leaves out (Part.shap, formFactorRaw…) and lists 656 classes where
//! the dump has 944; class capabilities (New = Basic…) aren't in the dump,
//! so classes report empty ones.

use std::sync::OnceLock;

use mlua::{Lua, MetaMethod, Table, UserData, UserDataFields, UserDataMethods, Value};
use serde_json::Value as J;

/// SecurityCapabilities: the set of capabilities a member needs.
#[derive(Clone, Debug, PartialEq)]
pub struct LCaps(pub Vec<String>);

impl LCaps {
    /// Builds a `SecurityCapabilities` value from Studio wire capability bits.
    pub fn from_bits(bits: u64) -> Self {
        let mut out = Vec::new();
        for &(bit, name) in &crate::ltypes::SECURITY_CAPABILITY_BITS {
            if bits & (1u64 << bit) != 0 {
                out.push(name.to_string());
            }
        }
        Self(out)
    }

    /// Encodes this `SecurityCapabilities` value as Studio wire capability bits.
    pub fn to_bits(&self) -> u64 {
        let mut bits = 0u64;
        for name in &self.0 {
            bits |= crate::runtime::security::cap_name_to_bit(name);
        }
        bits
    }
}

fn cap_name(v: &Value) -> mlua::Result<String> {
    match v {
        Value::UserData(u) => {
            if let Ok(e) = u.borrow::<crate::ltypes::LEnumItem>() {
                if e.enum_type == "SecurityCapability" {
                    return Ok(e.name.clone());
                }
            }
            Err(mlua::Error::runtime("Expected Enum.SecurityCapability"))
        }
        Value::String(s) => Ok(s.to_string_lossy()),
        _ => Err(mlua::Error::runtime("Expected Enum.SecurityCapability")),
    }
}

const ALL_SECURITY_CAPABILITIES: &[&str] = &[
    "RunClientScript", "RunServerScript", "AccessOutsideWrite", "AssetRequire", "LoadString",
    "ScriptGlobals", "CreateInstances", "Basic", "Audio", "DataStore", "Network", "Physics",
    "UI", "CSG", "Chat", "Animation", "Avatar", "Input", "Environment", "RemoteEvent",
    "LegacySound", "Players", "CapabilityControl", "Plugin", "LocalUser", "WritePlayer",
    "RobloxScript", "RobloxEngine", "Unassigned", "InternalTest", "PluginOrOpenCloud",
    "Assistant", "RemoteCommand", "AssetRead", "AssetManagement", "DynamicGeneration",
    "PlatformAvatarEditing", "AssetCreateUpdate", "Capture", "SensitiveInput", "Monetization",
    "LoadOwnedAsset", "Social", "ServerCommunication", "Logging", "PromptExternalPurchase",
    "Groups", "Teleport", "Consequences", "Material", "AvatarBehavior", "AvatarAppearance",
    "LoadUnownedAsset",
];

impl UserData for LCaps {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "SecurityCapabilities");
        for &cap in ALL_SECURITY_CAPABILITIES {
            f.add_field_method_get(cap, move |_, this| Ok(this.0.iter().any(|c| c == cap)));
            f.add_field_method_set(cap, move |_, this, val: bool| {
                if val {
                    if !this.0.iter().any(|c| c == cap) {
                        this.0.push(cap.to_string());
                    }
                } else {
                    this.0.retain(|c| c != cap);
                }
                Ok(())
            });
        }
    }
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // Studio formats capabilities in canonical SecurityCapability enum order.
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let mut ordered: Vec<&str> = Vec::with_capacity(this.0.len());
            for &cap in ALL_SECURITY_CAPABILITIES {
                if this.0.iter().any(|c| c == cap) {
                    ordered.push(cap);
                }
            }
            for c in &this.0 {
                if !ALL_SECURITY_CAPABILITIES.contains(&c.as_str()) {
                    ordered.push(c.as_str());
                }
            }
            Ok(ordered.join(" | "))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, other: mlua::AnyUserData| {
            Ok(other.borrow::<LCaps>().map(|o| {
                o.0.len() == this.0.len() && o.0.iter().all(|c| this.0.contains(c))
            }).unwrap_or(false))
        });
        m.add_method("Contains", |_, this, args: mlua::MultiValue| {
            for v in args {
                if let Value::UserData(u) = &v {
                    if let Ok(o) = u.borrow::<LCaps>() {
                        if !o.0.iter().all(|c| this.0.contains(c)) {
                            return Ok(false);
                        }
                        continue;
                    }
                }
                let name = cap_name(&v)?;
                if !this.0.contains(&name) {
                    return Ok(false);
                }
            }
            Ok(true)
        });
        m.add_method_mut("Add", |_, this, args: mlua::MultiValue| {
            for v in args {
                let name = cap_name(&v)?;
                if !this.0.contains(&name) {
                    this.0.push(name);
                }
            }
            Ok(())
        });
        m.add_method_mut("Remove", |_, this, args: mlua::MultiValue| {
            for v in args {
                let name = cap_name(&v)?;
                this.0.retain(|c| c != &name);
            }
            Ok(())
        });
    }
}

struct Dump {
    classes: Vec<J>,
}

fn dump() -> Option<&'static Dump> {
    static D: OnceLock<Option<Dump>> = OnceLock::new();
    D.get_or_init(|| {
        let v: J = serde_json::from_str(&rustudio_core::api::dump_text()?).ok()?;
        let mut classes = v.get("Classes")?.as_array()?.clone();
        classes.sort_by(|a, b| a["Name"].as_str().cmp(&b["Name"].as_str()));
        Some(Dump { classes })
    })
    .as_ref()
}

fn class<'a>(d: &'a Dump, name: &str) -> Option<&'a J> {
    d.classes
        .binary_search_by(|c| c["Name"].as_str().unwrap_or("").cmp(name))
        .ok()
        .map(|i| &d.classes[i])
}

fn tags(v: &J) -> Vec<&str> {
    v.get("Tags").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

fn caps(lua: &Lua, list: Option<&J>) -> mlua::Result<Value> {
    let mut v: Vec<String> = list
        .and_then(|l| l.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    v.sort_by_key(|c| ALL_SECURITY_CAPABILITIES.iter().position(|x| *x == c.as_str()).unwrap_or(usize::MAX));
    Ok(Value::UserData(lua.create_userdata(LCaps(v))?))
}

fn default_game_caps() -> Vec<String> {
    const RESTRICTED: &[&str] = &[
        "Plugin", "LocalUser", "WritePlayer", "RobloxScript",
        "RobloxEngine", "Unassigned", "InternalTest", "PluginOrOpenCloud",
        "Assistant", "RemoteCommand",
    ];
    ALL_SECURITY_CAPABILITIES
        .iter()
        .copied()
        .filter(|c| !RESTRICTED.contains(c))
        .map(str::to_string)
        .collect()
}

fn caps_has(caps: &[String], req: &str) -> bool {
    caps.iter().any(|c| c == req)
}

fn legacy_sec_ok(sec_str: &str, allowed: &[String]) -> bool {
    match sec_str {
        "None" | "" => true,
        "PluginSecurity" => caps_has(allowed, "Plugin"),
        "LocalUserSecurity" => caps_has(allowed, "LocalUser"),
        "RobloxScriptSecurity" => caps_has(allowed, "RobloxScript"),
        "RobloxSecurity" => caps_has(allowed, "RobloxEngine"),
        "NotAccessibleSecurity" => false,
        _ => true,
    }
}

fn cap_list_ok(list: Option<&J>, allowed: &[String]) -> bool {
    match list.and_then(|l| l.as_array()) {
        None => true,
        Some(arr) => arr.iter().all(|x| x.as_str().is_none_or(|c| caps_has(allowed, c))),
    }
}

fn member_visible(m: &J, allowed: &[String]) -> bool {
    let tg = tags(m);
    let all_engine = caps_has(allowed, "RobloxEngine");
    let mname = m["Name"].as_str().unwrap_or("");
    if tg.contains(&"NotScriptable") && !all_engine {
        if matches!(mname, "Attributes" | "AttributesSerialize" | "Tags" | "HistoryId") {
            return false;
        }
    }
    let kind = m["MemberType"].as_str().unwrap_or("");
    let cap = m.get("Capabilities");
    match kind {
        "Property" => {
            let (rs, ws) = match &m["Security"] {
                J::String(s) => (s.as_str(), s.as_str()),
                J::Object(o) => (
                    o.get("Read").and_then(|v| v.as_str()).unwrap_or("None"),
                    o.get("Write").and_then(|v| v.as_str()).unwrap_or("None"),
                ),
                _ => ("None", "None"),
            };
            let read_ok = legacy_sec_ok(rs, allowed)
                && cap_list_ok(cap.and_then(|c| c.get("Read")), allowed);
            let write_ok = !tg.contains(&"ReadOnly")
                && legacy_sec_ok(ws, allowed)
                && cap_list_ok(cap.and_then(|c| c.get("Write")), allowed);
            read_ok || write_ok || all_engine
        }
        _ => true,
    }
}
/// A dump type ({Category, Name}) as Studio's {EngineType, ScriptType…}.
/// `prop`: a property's object type is a RefType, a parameter's an Instance.
fn type_table(lua: &Lua, t: &J, prop: bool) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    let cat = t["Category"].as_str().unwrap_or("");
    let name = t["Name"].as_str().unwrap_or("");
    let script = |e: &str| -> Option<&'static str> {
        Some(match e {
            "bool" => "boolean",
            "float" | "double" | "int" | "int64" => "number",
            "string" => "string",
            "ContentId" => "string",
            "Buffer" => "buffer",
            "ValueTable" | "ValueArray" | "Dictionary" | "Array" | "Map" => "table",
            "Function" | "WeakFunctionRef" => "Function",
            "Void" | "Variant" | "Tuple" | "Color3uint8" => return None,
            _ => return Some(""),
        })
    };
    match cat {
        "Enum" => {
            out.set("EngineType", "Enum")?;
            out.set("EnumType", name)?;
            out.set("ScriptType", "EnumItem")?;
        }
        "Class" => {
            out.set("EngineType", if prop { "RefType" } else { "Instance" })?;
            out.set("InstanceType", name)?;
            out.set("ScriptType", "Instance")?;
        }
        "Group" if name == "Objects" => {
            out.set("EngineType", "Instances")?;
            out.set("InstanceType", "Instance")?;
            out.set("ScriptType", "Instances")?;
        }
        "Group" if name == "Instances" => {
            out.set("EngineType", "Instances")?;
            out.set("InstanceType", "Instance")?;
            out.set("ScriptType", "Instances")?;
        }
        _ => {
            let engine = match name {
                "CFrame" => "CoordinateFrame",
                "null" => "Void",
                "buffer" => "Buffer",
                "Dictionary" => "ValueTable",
                "Array" => "ValueArray",
                "Function" => "WeakFunctionRef",
                "Content" if cat == "DataType" => "Content",
                other => other,
            };
            out.set("EngineType", engine)?;
            match script(engine) {
                Some("") => out.set("ScriptType", name)?,
                Some(s) => out.set("ScriptType", s)?,
                None => {}
            }
        }
    }
    out.set_readonly(true);
    Ok(out)
}

fn default_value(lua: &Lua, s: &str, ty: &J) -> mlua::Result<Value> {
    let cat = ty["Category"].as_str().unwrap_or("");
    let tname = ty["Name"].as_str().unwrap_or("");
    if tname == "RaycastParams" {
        let v: Value = lua.load("return RaycastParams.new()").eval()?;
        return Ok(v);
    }
    if tname == "OverlapParams" {
        let v: Value = lua.load("return OverlapParams.new()").eval()?;
        return Ok(v);
    }
    if matches!(tname, "Dictionary" | "Array" | "Map" | "ValueTable" | "ValueArray") {
        let t = lua.create_table()?;
        t.set_readonly(true);
        return Ok(Value::Table(t));
    }
    if tname == "Vector3" {
        let nums: Vec<f32> = s.split(',').filter_map(|p| p.trim().parse::<f32>().ok()).collect();
        let v = if nums.len() == 3 {
            glam::Vec3::new(nums[0], nums[1], nums[2])
        } else {
            glam::Vec3::ZERO
        };
        return crate::runtime::domains::world::util::vec3(lua, v);
    }
    if tname == "Vector2" {
        let nums: Vec<f32> = s.split(',').filter_map(|p| p.trim().parse::<f32>().ok()).collect();
        let v = if nums.len() == 2 {
            glam::Vec2::new(nums[0], nums[1])
        } else {
            glam::Vec2::ZERO
        };
        return Ok(Value::UserData(lua.create_userdata(crate::ltypes::LVector2(v))?));
    }
    if tname == "CFrame" {
        return crate::runtime::domains::world::util::cframe(lua, rustudio_core::math::Xform { pos: glam::Vec3::ZERO, rot: glam::Mat3::IDENTITY });
    }
    if cat == "Enum" {
        if let Ok(en) = lua.globals().get::<Table>("Enum") {
            if let Ok(et) = en.get::<Table>(tname) {
                if let Ok(item) = et.get::<Value>(s) {
                    if !matches!(item, Value::Nil) {
                        return Ok(item);
                    }
                }
            }
        }
    }
    Ok(match s {
        "true" => Value::Boolean(true),
        "false" => Value::Boolean(false),
        "nil" => Value::Nil,
        _ => match s.parse::<f64>() {
            Ok(n) => Value::Number(n),
            Err(_) => Value::String(lua.create_string(s)?),
        },
    })
}

fn display(lua: &Lua, m: &J, with_category: bool) -> mlua::Result<Table> {
    let d = lua.create_table()?;
    if with_category {
        if let Some(c) = m["Category"].as_str() {
            d.set("Category", c)?;
        }
    }
    if tags(m).contains(&"Deprecated") {
        if let Some(p) = m.get("PreferredDescriptor").and_then(|p| p["Name"].as_str()) {
            d.set("DeprecationMessage", format!("Use `{p}` instead."))?;
        } else if let Some(mname) = m["Name"].as_str() {
            let mut chars = mname.chars();
            if let Some(first) = chars.next() {
                let pref: String = first.to_uppercase().chain(chars).collect();
                d.set("DeprecationMessage", format!("Use `{pref}` instead."))?;
            }
        }
    }
    d.set_readonly(true);
    Ok(d)
}

fn params(lua: &Lua, m: &J) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let mname = m["Name"].as_str().unwrap_or("");
    for (i, p) in m["Parameters"].as_array().into_iter().flatten().enumerate() {
        let e = lua.create_table()?;
        let pname = p["Name"].as_str().unwrap_or("");
        e.set("Name", pname)?;
        if mname == "Changed" && pname == "property" {
            let pt = lua.create_table()?;
            pt.set("EngineType", "Property")?;
            pt.set("ScriptType", "Property")?;
            pt.set_readonly(true);
            e.set("Type", pt)?;
        } else {
            e.set("Type", type_table(lua, &p["Type"], false)?)?;
        }
        if let Some(d) = p.get("Default").and_then(|d| d.as_str()) {
            e.set("DefaultValue", default_value(lua, d, &p["Type"])?)?;
        }
        e.set_readonly(true);
        t.set(i + 1, e)?;
    }
    t.set_readonly(true);
    Ok(t)
}

struct FilterOpts {
    exclude_inherited: bool,
    exclude_display: bool,
    is_a: Option<String>,
    security: Option<Vec<String>>,
}

fn parse_filter(v: &Value, what: &str, is_class_filter: bool) -> mlua::Result<FilterOpts> {
    let t = match v {
        Value::Nil => {
            return Ok(FilterOpts {
                exclude_inherited: false,
                exclude_display: false,
                is_a: None,
                security: None,
            });
        }
        Value::Table(t) => t,
        Value::Number(_) | Value::Integer(_) => {
            return Err(mlua::Error::RuntimeError("Unable to cast double to Dictionary".into()));
        }
        Value::String(_) => {
            return Err(mlua::Error::RuntimeError("Unable to cast string to Dictionary".into()));
        }
        Value::Boolean(_) => {
            return Err(mlua::Error::RuntimeError("Unable to cast bool to Dictionary".into()));
        }
        _ => {
            return Err(mlua::Error::RuntimeError("Unable to cast value to Dictionary".into()));
        }
    };
    if !matches!(t.raw_get::<Value>(1)?, Value::Nil) {
        return Err(mlua::Error::RuntimeError("Unable to cast Array to Dictionary".into()));
    }
    let security = match t.raw_get::<Value>("Security")? {
        Value::Nil => None,
        Value::UserData(u) if u.is::<LCaps>() => Some(u.borrow::<LCaps>()?.0.clone()),
        _ => {
            return Err(mlua::Error::RuntimeError(format!(
                "{what}'s Security field is expected to be type SecurityCapabilities"
            )));
        }
    };
    let is_a = if is_class_filter {
        match t.raw_get::<Value>("IsA")? {
            Value::Nil => None,
            Value::String(s) => Some(s.to_string_lossy()),
            _ => {
                return Err(mlua::Error::RuntimeError(format!(
                    "{what}'s IsA field is expected to be type string"
                )));
            }
        }
    } else {
        None
    };
    let exclude_inherited = if !is_class_filter {
        match t.raw_get::<Value>("ExcludeInherited")? {
            Value::Nil => false,
            Value::Boolean(b) => b,
            _ => {
                return Err(mlua::Error::RuntimeError(format!(
                    "{what}'s ExcludeInherited field is expected to be type bool"
                )));
            }
        }
    } else {
        false
    };
    let exclude_display = match t.raw_get::<Value>("ExcludeDisplay")? {
        Value::Nil => false,
        Value::Boolean(b) => b,
        _ => {
            return Err(mlua::Error::RuntimeError(format!(
                "{what}'s ExcludeDisplay field is expected to be type bool"
            )));
        }
    };
    Ok(FilterOpts {
        exclude_inherited,
        exclude_display,
        is_a,
        security,
    })
}

fn class_name_arg(lua: &Lua, v: &Value) -> mlua::Result<Option<String>> {
    match v {
        Value::Nil => Err(mlua::Error::RuntimeError("Argument 2 missing or nil".into())),
        Value::String(s) => Ok(Some(s.to_string_lossy())),
        Value::Number(n) => Ok(Some(format!("{n}"))),
        Value::Integer(n) => Ok(Some(format!("{n}"))),
        Value::UserData(u) => {
            if u.is::<crate::runtime::LInst>() {
                return Ok(Some("Instance".to_string()));
            }
            Ok(None)
        }
        Value::Boolean(_) => {
            if let Ok(mut w) = crate::runtime::world(lua) {
                w.output.push((
                    rustudio_core::log::Level::Warn,
                    "argument #1 expects a string, but boolean was passed".to_string(),
                ));
            }
            Ok(None)
        }
        Value::Table(_) => {
            if let Ok(mut w) = crate::runtime::world(lua) {
                w.output.push((
                    rustudio_core::log::Level::Warn,
                    "argument #1 expects a string, but table was passed".to_string(),
                ));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn member(lua: &Lua, owner: &str, m: &J, exclude_display: bool) -> mlua::Result<Option<Table>> {
    let kind = m["MemberType"].as_str().unwrap_or("");
    let t = lua.create_table()?;
    t.set("Name", m["Name"].as_str().unwrap_or(""))?;
    t.set("Owner", owner)?;
    let permits = lua.create_table()?;
    let cap = m.get("Capabilities");
    let sec_ok = |key: &str| -> bool {
        match &m["Security"] {
            J::String(s) => s == "None",
            J::Object(o) => o.get(key).and_then(|s| s.as_str()) == Some("None"),
            _ => true,
        }
    };
    let safe = matches!(m["ThreadSafety"].as_str(), Some("Safe" | "ReadSafe"));
    match kind {
        "Property" => {
            let tg = tags(m);
            let vt = &m["ValueType"];
            t.set("Type", type_table(lua, vt, true)?)?;
            if !exclude_display {
                t.set("Display", display(lua, m, true)?)?;
            }
            if vt["Name"].as_str() == Some("Content") || vt["Name"].as_str() == Some("ContentId") {
                let pname = m["Name"].as_str().unwrap_or("");
                let asset_kind = if pname.contains("Mesh") || pname.contains("Cage") {
                    Some("Mesh")
                } else if pname.contains("Sound") || pname.contains("Audio") {
                    Some("Audio")
                } else if pname.contains("Animation") {
                    Some("Animation")
                } else if pname.contains("Texture") || pname.contains("Image") || pname.contains("Icon") {
                    Some("Image")
                } else {
                    None
                };
                if let Some(ak) = asset_kind {
                    if let Some(item) = crate::ltypes::LEnumItem::from_name("AssetType", ak) {
                        t.set("ContentType", crate::ltypes::enum_value(lua, item)?)?;
                    }
                }
            }
            let pname = m["Name"].as_str().unwrap_or("");
            let serialized = if vt["Name"].as_str() == Some("ContentId")
                && matches!(pname, "Texture" | "MeshId")
            {
                false
            } else {
                m.get("Serialization").and_then(|s| s["CanSave"].as_bool()).unwrap_or(false)
            };
            t.set("Serialized", serialized)?;
            if !tg.contains(&"NotScriptable") {
                if sec_ok("Read") {
                    permits.set("Read", caps(lua, cap.and_then(|c| c.get("Read")))?)?;
                }
                if sec_ok("Write") && !tg.contains(&"ReadOnly") {
                    permits.set("Write", caps(lua, cap.and_then(|c| c.get("Write")))?)?;
                }
            }
        }
        "Function" => {
            let ret = match &m["ReturnType"] {
                J::Array(a) => a.first().cloned().unwrap_or(J::Null),
                v => v.clone(),
            };
            let rt = type_table(lua, &ret, false)?;
            if matches!(m["Name"].as_str(), Some("GetPartBoundsInBox" | "GetPartBoundsInRadius" | "GetPartsInPart"))
                && rt.get::<Option<String>>("EngineType")?.as_deref() == Some("Instances")
            {
                rt.set_readonly(false);
                rt.set("InstanceType", "BasePart")?;
                rt.set_readonly(true);
            }
            t.set("ReturnType", rt)?;
            t.set("Parameters", params(lua, m)?)?;
            if !exclude_display {
                t.set("Display", display(lua, m, false)?)?;
            }
            if sec_ok("Call") {
                let c = cap.and_then(|c| if c.is_array() { Some(c) } else { c.get("Call") });
                permits.set("Call", caps(lua, c)?)?;
                if safe {
                    permits.set("CallParallel", caps(lua, c)?)?;
                }
            }
        }
        "Event" => {
            t.set("Parameters", params(lua, m)?)?;
            if !exclude_display {
                t.set("Display", display(lua, m, false)?)?;
            }
            if sec_ok("Listen") {
                let c = cap.and_then(|c| if c.is_array() { Some(c) } else { c.get("Listen") });
                permits.set("Listen", caps(lua, c)?)?;
            }
        }
        _ => return Ok(None),
    }
    permits.set_readonly(true);
    t.set("Permits", permits)?;
    t.set_readonly(true);
    Ok(Some(t))
}

fn class_table(lua: &Lua, d: &Dump, c: &J, exclude_display: bool) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let name = c["Name"].as_str().unwrap_or("");
    t.set("Name", name)?;
    if let Some(s) = c["Superclass"].as_str().filter(|s| *s != "<<<ROOT>>>") {
        t.set("Superclass", s)?;
    }
    let subs: Vec<&str> = d
        .classes
        .iter()
        .filter(|x| x["Superclass"].as_str() == Some(name))
        .filter_map(|x| x["Name"].as_str())
        .collect();
    if !subs.is_empty() {
        let st = lua.create_sequence_from(subs)?;
        st.set_readonly(true);
        t.set("Subclasses", st)?;
    }
    t.set("Serialized", true)?;
    if !exclude_display {
        let disp = lua.create_table()?;
        disp.set("Category", "General")?;
        disp.set_readonly(true);
        t.set("Display", disp)?;
    }
    let permits = lua.create_table()?;
    let tg = tags(c);
    if tg.contains(&"Service") {
        permits.set("GetService", caps(lua, None)?)?;
    } else if !tg.contains(&"NotCreatable") {
        permits.set("New", caps(lua, None)?)?;
    }
    permits.set_readonly(true);
    t.set("Permits", permits)?;
    t.set_readonly(true);
    Ok(t)
}

pub fn get_class_val(lua: &Lua, name_val: &Value, f: &Value) -> mlua::Result<Value> {
    let Some(name) = class_name_arg(lua, name_val)? else {
        return Ok(Value::Nil);
    };
    let Some(d) = dump() else { return Ok(Value::Nil) };
    let Some(c) = class(d, &name) else {
        if !matches!(f, Value::Nil | Value::Table(_)) {
            parse_filter(f, "ReflectionClassFilter", true)?;
        }
        return Ok(Value::Nil);
    };
    let opts = parse_filter(f, "ReflectionClassFilter", true)?;
    if let Some(ref base) = opts.is_a {
        if !rustudio_core::doc::is_a(&name, base) {
            return Ok(Value::Nil);
        }
    }
    Ok(Value::Table(class_table(lua, d, c, opts.exclude_display)?))
}

pub fn get_classes(lua: &Lua, f: &Value) -> mlua::Result<Value> {
    let opts = parse_filter(f, "ReflectionClassFilter", true)?;
    let out = lua.create_table()?;
    let mut idx = 0usize;
    if let Some(d) = dump() {
        for c in &d.classes {
            if let Some(ref base) = opts.is_a {
                let cname = c["Name"].as_str().unwrap_or("");
                if !rustudio_core::doc::is_a(cname, base) {
                    continue;
                }
            }
            idx += 1;
            out.set(idx, class_table(lua, d, c, opts.exclude_display)?)?;
        }
    }
    out.set_readonly(true);
    Ok(Value::Table(out))
}

/// GetPropertiesOfClass / GetMethodsOfClass / GetEventsOfClass.
pub fn members_of_val(lua: &Lua, class_val: &Value, kind: &str, f: &Value) -> mlua::Result<Value> {
    let Some(class_name) = class_name_arg(lua, class_val)? else {
        return Ok(Value::Nil);
    };
    let Some(d) = dump() else { return Ok(Value::Nil) };
    let Some(mut c) = class(d, &class_name) else {
        if !matches!(f, Value::Nil | Value::Table(_)) {
            parse_filter(f, "ReflectionMemberFilter", false)?;
        }
        return Ok(Value::Nil);
    };
    let opts = parse_filter(f, "ReflectionMemberFilter", false)?;
    let allowed = opts.security.unwrap_or_else(default_game_caps);
    let out = lua.create_table()?;
    let mut n = 0;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        let owner = c["Name"].as_str().unwrap_or("");
        let mut ms: Vec<&J> = c["Members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["MemberType"].as_str() == Some(kind) && member_visible(m, &allowed))
            .collect();
        ms.sort_by(|a, b| a["Name"].as_str().cmp(&b["Name"].as_str()));
        for m in ms {
            let mname = m["Name"].as_str().unwrap_or("");
            if !seen.insert(mname.to_string()) {
                continue;
            }
            if let Some(t) = member(lua, owner, m, opts.exclude_display)? {
                n += 1;
                out.set(n, t)?;
            }
        }
        if opts.exclude_inherited {
            break;
        }
        match c["Superclass"].as_str().and_then(|s| class(d, s)) {
            Some(s) => c = s,
            None => break,
        }
    }
    out.set_readonly(true);
    Ok(Value::Table(out))
}
