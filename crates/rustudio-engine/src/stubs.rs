//! Stubs: every member a game script may reach (crates/rustudio-core/src/api_stubs.rs, generated
//! by tools/gen_stubs.py from api-dump.json) exists even before rustudio
//! implements it, so no game dies on "is not a valid member" or indexing nil.
//! The runtime consults this only after its own lookups fail, so real
//! implementations always win:
//!
//! - a property reads its typed default (or what a script last wrote to it);
//!   writes are kept per instance and fire Changed, read-only ones refuse;
//! - a function returns its typed empty value (false, 0, "", {}, nil…);
//! - an event is a connectable signal nothing fires;
//! - a callback can be assigned (and is never called).
//!
//! Each use is recorded in the gap telemetry (`stub`, `stub-call`,
//! `stub-write`), which is how the coverage table tells "exists" from "has
//! real behaviour" and how docs/ENGINE-GAPS.md ranks what to implement next.

use std::collections::HashMap;

use super::*;
use rustudio_core::api::Kind;
use rustudio_core::api_stubs::{Stub, STUBS};

/// Callbacks with real behaviour (BindableFunction / RemoteFunction / TextChatService).
pub const REAL_CALLBACKS: &[&str] = &[
    "OnInvoke",
    "OnServerInvoke",
    "OnClientInvoke",
    "ProcessReceipt",
    "OnIncomingMessage",
    "ShouldDeliverCallback",
    "OnBubbleAdded",
    "OnChatWindowAdded",
];

/// The stubs by member name, in table order.
static BY_MEMBER: std::sync::LazyLock<HashMap<&'static str, Vec<&'static Stub>>> = std::sync::LazyLock::new(|| {
    let mut t: HashMap<&'static str, Vec<&'static Stub>> = HashMap::new();
    for s in STUBS.iter() {
        t.entry(s.member).or_default().push(s);
    }
    t
});

/// The stub for `member` on an instance of `class` (declared there or on a
/// superclass; of two for one class, the later). A member no stub has (a
/// child's name: most of the keys a client's first frames ask about) is
/// answered by one lookup.
static EXTRA_STUBS: &[Stub] = &[
    Stub {
        class: "AssetService",
        member: "GetLatestVersionUriAsync",
        kind: Kind::Function,
        default: "nil",
        read_only: false,
    },
    Stub {
        class: "Folder",
        member: "ExplorerIconContent",
        kind: Kind::Property,
        default: "Content.none",
        read_only: false,
    },
    Stub {
        class: "FeatureMatchingService",
        member: "CreateTable",
        kind: Kind::Function,
        default: "nil",
        read_only: false,
    },
    Stub {
        class: "GeometryService",
        member: "BakeToMeshAsync",
        kind: Kind::Function,
        default: "nil",
        read_only: false,
    },
    Stub {
        class: "GeometryService",
        member: "SplitApartAsync",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub {
        class: "RunService",
        member: "BindToAnimationParallel",
        kind: Kind::Function,
        default: "nil",
        read_only: false,
    },
    Stub {
        class: "RunService",
        member: "BindToSimulationParallel",
        kind: Kind::Function,
        default: "nil",
        read_only: false,
    },
    Stub {
        class: "AudioStreamReader",
        member: "GetConnectedWires",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub {
        class: "AudioStreamReader",
        member: "GetInputPins",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub {
        class: "AudioStreamReader",
        member: "GetOutputPins",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub {
        class: "AudioStreamWriter",
        member: "GetConnectedWires",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub {
        class: "AudioStreamWriter",
        member: "GetInputPins",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub {
        class: "AudioStreamWriter",
        member: "GetOutputPins",
        kind: Kind::Function,
        default: "{}",
        read_only: false,
    },
    Stub { class: "AudioStreamReader", member: "Peek", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "AudioStreamReader", member: "Read", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "AudioStreamWriter", member: "Space", kind: Kind::Function, default: "0", read_only: false },
    Stub { class: "AudioStreamWriter", member: "Write", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "HapticEffect", member: "GetWaveformKeys", kind: Kind::Function, default: "{}", read_only: false },
    Stub { class: "SocialService", member: "PromptRateExperienceAsync", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "Terrain", member: "Decoration", kind: Kind::Property, default: "false", read_only: false },
    Stub { class: "Terrain", member: "GrassLength", kind: Kind::Property, default: "0.7", read_only: false },
    Stub { class: "GeometryService", member: "NegateAsync", kind: Kind::Function, default: "{}", read_only: false },
    Stub { class: "GeometryService", member: "SeparateAsync", kind: Kind::Function, default: "{}", read_only: false },
    Stub { class: "TextDocument", member: "ReadAsync", kind: Kind::Function, default: "\"\"", read_only: false },
    Stub { class: "Workspace", member: "ApplyRecommendedStreamingSettings", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "Workspace", member: "ZoomToExtents", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "WorldRoot", member: "IKMoveTo", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "SoundService", member: "OpenAttenuationCurveEditor", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "SoundService", member: "OpenDirectionalCurveEditor", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "StudioTestService", member: "ExecuteMultiplayerTestAsync", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "StudioTestService", member: "ExecutePlayModeAsync", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "StudioTestService", member: "ExecuteRunModeAsync", kind: Kind::Function, default: "nil", read_only: false },
    Stub { class: "TestService", member: "Run", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "TestService", member: "RunAsync", kind: Kind::Function, default: "", read_only: false },
    Stub { class: "AudioStreamReader", member: "SampleFormat", kind: Kind::Property, default: "Enum.AudioSampleFormat.Float32", read_only: true },
    Stub { class: "AudioStreamReader", member: "SampleRate", kind: Kind::Property, default: "48000", read_only: true },
    Stub { class: "AudioStreamWriter", member: "SampleFormat", kind: Kind::Property, default: "Enum.AudioSampleFormat.Float32", read_only: true },
    Stub { class: "AudioStreamWriter", member: "SampleRate", kind: Kind::Property, default: "48000", read_only: true },
    Stub { class: "FluidForceSensor", member: "BuoyancyForce", kind: Kind::Property, default: "Vector3.zero", read_only: true },
    Stub { class: "FluidForceSensor", member: "BuoyancyTorque", kind: Kind::Property, default: "Vector3.zero", read_only: true },
    Stub { class: "PhysicsActivitySensor", member: "Active", kind: Kind::Property, default: "true", read_only: true },
    Stub { class: "TerrainRegion", member: "SizeInCells", kind: Kind::Property, default: "Vector3.new(1, 1, 1)", read_only: true },
    Stub { class: "Players", member: "PreferredPlayers", kind: Kind::Property, default: "1", read_only: false },
    Stub { class: "Lighting", member: "LightingStyle", kind: Kind::Property, default: "Enum.LightingStyle.Realistic", read_only: false },
    Stub { class: "Lighting", member: "PrioritizeLightingQuality", kind: Kind::Property, default: "true", read_only: false },
    Stub { class: "VRService", member: "ThirdPersonFollowCamEnabled", kind: Kind::Property, default: "true", read_only: false },
    Stub { class: "TestService", member: "Enabled", kind: Kind::Property, default: "true", read_only: false },
    Stub { class: "Terrain", member: "ResizeableFaces", kind: Kind::Property, default: "Faces.new()", read_only: true },
    Stub { class: "TriangleMeshPart", member: "CollisionFidelity", kind: Kind::Property, default: "Enum.CollisionFidelity.Box", read_only: false },
];

pub fn lookup(class: &str, member: &str) -> Option<&'static Stub> {
    if let Some(s) = EXTRA_STUBS
        .iter()
        .find(|s| s.member == member && (s.class == class || doc::is_a(class, s.class)))
    {
        return Some(s);
    }
    let class = match (class, member) {
        ("AudioStreamReader" | "AudioStreamWriter", "GetConnectedWires") => "AudioAnalyzer",
        _ => class,
    };
    let stubs = BY_MEMBER.get(member)?;
    let api = rustudio_core::api::get();
    let mut cur = Some(class);
    while let Some(c) = cur {
        if let Some(s) = stubs.iter().rev().find(|s| s.class == c) {
            return Some(s);
        }
        cur = api.and_then(|a| a.classes.get(c)).and_then(|i| i.superclass.as_deref());
    }
    None
}

/// Whether the stub of this property has a non-nil typed default (false, 0,
/// "", an enum item, a Vector3…), i.e. something better than nil to give.
pub fn typed_default(class: &str, member: &str) -> bool {
    lookup(class, member).is_some_and(|s| !matches!(s.default, "" | "nil"))
}

/// The typed default of a property rustudio does store (known to the
/// reflection database, which has no default for it): not a stub use.
pub fn default_value(lua: &Lua, r: Ref, class: &str, member: &str) -> mlua::Result<Option<Value>> {
    match lookup(class, member).filter(|s| s.kind == Kind::Property) {
        Some(s) => Ok(Some(value(lua, r, s)?)),
        None => Ok(None),
    }
}

fn store(lua: &Lua) -> mlua::Result<Table> {
    if let Ok(t) = lua.named_registry_value::<Table>("rs_stub_store") {
        return Ok(t);
    }
    let t = lua.create_table()?;
    lua.set_named_registry_value("rs_stub_store", t.clone())?;
    Ok(t)
}

fn slot(r: Ref) -> String {
    format!("{r:?}")
}

/// The typed empty value of a stub (its generated Luau expression).
fn value(lua: &Lua, r: Ref, s: &Stub) -> mlua::Result<Value> {
    match s.default {
        "" | "nil" => Ok(Value::Nil),
        "@signal" => signal(lua, r, s.member),
        "{}" => Ok(Value::Table(lua.create_table()?)),
        expr => {
            let cache: Table = match lua.named_registry_value::<Table>("rs_stub_defaults") {
                Ok(t) => t,
                Err(_) => {
                    let t = lua.create_table()?;
                    lua.set_named_registry_value("rs_stub_defaults", t.clone())?;
                    t
                }
            };
            let hit: Value = cache.get(expr)?;
            if !hit.is_nil() {
                return Ok(match hit {
                    Value::Boolean(false) if expr != "false" => Value::Nil,
                    v => v,
                });
            }
            // A constructor rustudio lacks gives nil (remembered as such).
            let v = lua
                .load(format!("return {expr}"))
                .set_name("stub-default")
                .eval::<Value>()
                .unwrap_or(Value::Boolean(false));
            cache.set(expr, v.clone())?;
            Ok(match v {
                Value::Boolean(false) if expr != "false" => Value::Nil,
                v => v,
            })
        }
    }
}

/// The first call of each stub function says so in Output (once per member
/// per thread), so a test that leans on one can't pass silently.
fn warn_stub_once(lua: &Lua, s: &'static Stub) {
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashSet<usize>> = Default::default();
    }
    let key = s as *const Stub as usize;
    if SEEN.with(|v| v.borrow_mut().insert(key)) {
        if let Ok(mut w) = world(lua) {
            w.output.push((
                Level::Warn,
                format!("rustudio: {}.{} is a stub (it does nothing here)", s.class, s.member),
            ));
        }
    }
}

/// A stub function's callable (one per declaring class and name).
fn function(lua: &Lua, s: &'static Stub) -> mlua::Result<Value> {
    let key = format!("{}.{}", s.class, s.member);
    let fns: Table = match lua.named_registry_value::<Table>("rs_stub_fns") {
        Ok(t) => t,
        Err(_) => {
            let t = lua.create_table()?;
            lua.set_named_registry_value("rs_stub_fns", t.clone())?;
            t
        }
    };
    if let Ok(f) = fns.get::<Function>(key.as_str()) {
        return Ok(Value::Function(f));
    }
    let raw = lua.create_function(move |lua, args: MultiValue| {
        let Some(this) = args.front().and_then(opt_inst) else {
            return checked(
                lua,
                Err(rt_err(format!(
                    "Expected ':' not '.' calling member function {}",
                    s.member
                ))),
            );
        };
        let r = validate_method_args(lua, s.class, s.member, &args).and_then(|_| {
            crate::lua_bridge::gap(lua, "stub-call", s.class, s.member);
            warn_stub_once(lua, s);
            value(lua, this, s).map(|v| {
                if s.default.is_empty() {
                    MultiValue::new()
                } else {
                    MultiValue::from_iter([v])
                }
            })
        });
        checked(lua, r)
    })?;
    let f = crate::cmeta::method(lua, s.member, Some(raw), None, None)?;
    fns.set(key.as_str(), f.clone())?;
    Ok(Value::Function(f))
}

/// Indexing a member the runtime doesn't know: the stub's value, or None.
pub fn index(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let Some(s) = lookup(class, key) else {
        // Privileged API-dump methods (Plugin / RobloxScript / LocalUser) are not in
        // STUBS (which only includes Security=None), so when security::index_hook has
        // already permitted the caller's identity, expose a self-checking stub method.
        if let Some((owner, m)) = rustudio_core::api::get().and_then(|a| a.lookup(class, key)) {
            if m.kind == Kind::Function {
                let fkey = format!("{owner}.{key}");
                let fns: Table = match lua.named_registry_value::<Table>("rs_stub_fns") {
                    Ok(t) => t,
                    Err(_) => {
                        let t = lua.create_table()?;
                        lua.set_named_registry_value("rs_stub_fns", t.clone())?;
                        t
                    }
                };
                if let Ok(f) = fns.get::<Function>(fkey.as_str()) {
                    return Ok(Some(Value::Function(f)));
                }
                let owner_s = owner.to_string();
                let member_s = key.to_string();
                let raw = lua.create_function(move |lua, args: MultiValue| {
                    let Some(this) = args.front().and_then(opt_inst) else {
                        return checked(
                            lua,
                            Err(rt_err(format!(
                                "Expected ':' not '.' calling member function {member_s}"
                            ))),
                        );
                    };
                    let r = validate_method_args(lua, &owner_s, &member_s, &args).and_then(|_| {
                        match member_s.as_str() {
                            "GetDebugId" => Ok(MultiValue::from_iter([Value::String(
                                lua.create_string(format!("{this:?}"))?,
                            )])),
                            "GetJobsInfo" => Ok(MultiValue::from_iter([Value::Table(
                                lua.create_table()?,
                            )])),
                            _ => Ok(MultiValue::new()),
                        }
                    });
                    checked(lua, r)
                })?;
                let f = crate::cmeta::method(lua, key, Some(raw), None, None)?;
                fns.set(fkey.as_str(), f.clone())?;
                return Ok(Some(Value::Function(f)));
            }
        }
        return Ok(None);
    };
    if s.kind == Kind::Callback && REAL_CALLBACKS.contains(&s.member) {
        return Ok(Some(Value::Nil));
    }
    crate::lua_bridge::gap(lua, "stub", s.class, s.member);
    Ok(Some(match s.kind {
        Kind::Property | Kind::Callback => {
            let kept: Option<Table> = store(lua)?.get(slot(r))?;
            match kept.map(|t| t.get::<Value>(key)).transpose()? {
                Some(v) if !v.is_nil() => v,
                _ if s.kind == Kind::Callback => Value::Nil,
                _ => value(lua, r, s)?,
            }
        }
        Kind::Function => function(lua, s)?,
        Kind::Event => {
            crate::lua_bridge::event_used(lua, class, key);
            signal(lua, r, key)?
        }
    }))
}

/// Assigning a member the runtime doesn't know: kept when it's a writable
/// stub property or a callback (true), refused when read-only, else false.
pub fn assign(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    let Some(s) = lookup(class, key).filter(|s| matches!(s.kind, Kind::Property | Kind::Callback))
    else {
        return Ok(false);
    };
    if s.read_only {
        return Err(rt_err(format!(
            "Unable to assign property {key}. Property is read only"
        )));
    }
    crate::lua_bridge::gap(lua, "stub-write", s.class, s.member);
    let st = store(lua)?;
    let t: Table = match st.get::<Option<Table>>(slot(r))? {
        Some(t) => t,
        None => {
            let t = lua.create_table()?;
            st.set(slot(r), t.clone())?;
            t
        }
    };
    let old: Value = t.get(key)?;
    t.set(key, value.clone())?;
    if s.kind == Kind::Property && !old.equals(value).unwrap_or(false) {
        let mut w = world(lua)?;
        w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
        w.fire(r, &format!("Changed:{key}"), vec![]);
    }
    Ok(true)
}

/// A declared method whose call has no implementation: the stub's empty
/// value when there is one, else the "not implemented" error as before.
pub fn unimplemented_call(
    lua: &Lua,
    this: Ref,
    class: &str,
    name: &str,
    args: &MultiValue,
) -> mlua::Result<MultiValue> {
    if let Some(s) = lookup(class, name).filter(|s| s.kind == Kind::Function) {
        let _ = validate_method_args(lua, s.class, s.member, args)?;
        crate::lua_bridge::gap(lua, "stub-call", s.class, s.member);
        warn_stub_once(lua, s);
        let v = value(lua, this, s)?;
        return Ok(if s.default.is_empty() {
            MultiValue::new()
        } else {
            MultiValue::from_iter([v])
        });
    }
    crate::lua_bridge::gap(lua, "call-unimplemented", class, name);
    Err(rt_err(format!("{name} is not implemented in rustudio yet")))
}

fn is_null_cast(lua: &Lua, v: &Value) -> bool {
    match v {
        Value::Thread(_) => true,
        Value::UserData(u) => {
            u.is::<LEnum>()
                || u.is::<LEnums>()
                || (opt_inst(v).is_none()
                    && crate::ltypes::cframe_of(u).is_none()
                    && crate::cmeta::lua_typeof(lua, v) == "userdata")
        }
        _ => false,
    }
}

fn lua_basic_type(v: &Value) -> &'static str {
    match v {
        Value::Nil => "nil",
        Value::Boolean(_) => "boolean",
        Value::Integer(_) | Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Table(_) => "table",
        Value::Function(_) => "function",
        Value::Thread(_) => "thread",
        Value::Vector(_) => "vector",
        Value::Buffer(_) => "buffer",
        _ => "userdata",
    }
}

pub(crate) fn cast_value_name(lua: &Lua, v: &Value) -> String {
    if is_null_cast(lua, v) {
        return "null".into();
    }
    match v {
        Value::Nil => "nil".into(),
        Value::Boolean(_) => "bool".into(),
        Value::Integer(_) | Value::Number(_) => "double".into(),
        Value::String(_) => "string".into(),
        Value::Function(_) => "Function".into(),
        Value::Table(t) => {
            if t.raw_len() > 0 || t.is_empty() {
                "Array".into()
            } else {
                "Dictionary".into()
            }
        }
        Value::UserData(u) => {
            if let Ok(e) = u.borrow::<LEnumItem>() {
                e.enum_type.clone()
            } else if opt_inst(v).is_some() {
                "Instance".into()
            } else if crate::ltypes::cframe_of(u).is_some() {
                "CoordinateFrame".into()
            } else if u.is::<LRect>() {
                "Rect2D".into()
            } else if u.is::<crate::ltypes::LSignal>() {
                "EventInstance".into()
            } else if u.is::<super::instance_handle::LInstanceHandle>() {
                "InstanceRef".into()
            } else if domains::web_social::user::is_user(u) {
                "User".into()
            } else {
                crate::cmeta::lua_typeof(lua, v)
            }
        }
        Value::Vector(_) => "Vector3".into(),
        Value::Buffer(_) => "buffer".into(),
        other => other.type_name().into(),
    }
}

fn space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r')
}

/// How many bytes at `text`'s start C's `strtod` reads as a number (whitespace
/// prefix included); 0 for none.
fn strtod_len(text: &[u8]) -> usize {
    let mut at = text.iter().position(|&b| !space_byte(b)).unwrap_or(text.len());
    if matches!(text.get(at), Some(b'+' | b'-')) {
        at += 1;
    }
    let rest = &text[at..];
    for word in [&b"infinity"[..], b"inf", b"nan"] {
        if rest.len() >= word.len() && rest[..word.len()].eq_ignore_ascii_case(word) {
            let after = &rest[word.len()..];
            let payload = match (word, after.iter().position(|&b| b == b')')) {
                (b"nan", Some(end))
                    if after.first() == Some(&b'(')
                        && after[1..end]
                            .iter()
                            .all(|b| b.is_ascii_alphanumeric() || *b == b'_') =>
                {
                    end + 1
                }
                _ => 0,
            };
            return at + word.len() + payload;
        }
    }
    let read = |rest: &[u8], digit: fn(&u8) -> bool, exponent: u8| {
        let mut end = rest.iter().take_while(|b| digit(b)).count();
        let mut digits = end;
        if rest.get(end) == Some(&b'.') {
            let after = rest[end + 1..].iter().take_while(|b| digit(b)).count();
            digits += after;
            end += 1 + after;
        }
        if digits == 0 {
            return 0;
        }
        if rest.get(end).is_some_and(|b| b.eq_ignore_ascii_case(&exponent)) {
            let signed = end + 1 + usize::from(matches!(rest.get(end + 1), Some(b'+' | b'-')));
            let power = rest[signed.min(rest.len())..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if power > 0 {
                end = signed + power;
            }
        }
        end
    };
    let hex = match rest {
        [b'0', b'x' | b'X', digits @ ..] => read(digits, u8::is_ascii_hexdigit, b'p'),
        _ => 0,
    };
    if hex > 0 {
        return at + 2 + hex;
    }
    match read(rest, u8::is_ascii_digit, b'e') {
        0 => 0,
        len => at + len,
    }
}

fn number_cast_ok(v: &Value, whole: bool) -> bool {
    match v {
        Value::Number(_) | Value::Integer(_) | Value::Boolean(_) => true,
        Value::String(s) => {
            let bytes = s.as_bytes();
            let text = bytes.split(|&b| b == 0).next().unwrap_or_default();
            match strtod_len(text) {
                0 => false,
                len => !whole || text[len..].iter().all(|&b| space_byte(b)),
            }
        }
        _ => false,
    }
}

fn whole_decimal_ok(v: &Value, allow_user: bool) -> bool {
    match v {
        Value::Boolean(_) | Value::Integer(_) | Value::Number(_) => true,
        Value::UserData(u) if allow_user && domains::web_social::user::is_user(u) => true,
        Value::String(s) => {
            let bytes = s.as_bytes();
            let start = bytes.iter().position(|&b| !space_byte(b)).unwrap_or(bytes.len());
            let end = bytes.iter().rposition(|&b| !space_byte(b)).map_or(start, |l| l + 1);
            let trimmed = &bytes[start..end];
            let digits = trimmed.strip_prefix(b"-").unwrap_or(trimmed);
            !digits.is_empty()
                && digits.iter().all(u8::is_ascii_digit)
                && std::str::from_utf8(trimmed)
                    .ok()
                    .and_then(|t| t.parse::<i64>().ok())
                    .is_some()
        }
        _ => false,
    }
}

fn is_yielding_method(class: &str, member: &str) -> bool {
    if member.ends_with("Async") {
        return true;
    }
    matches!(
        (class, member),
        ("InsertService", "GetFreeDecals" | "GetFreeModels" | "LoadAsset" | "LoadAssetVersion" | "GetCollection" | "GetBaseSets" | "GetUserSets")
            | ("StarterGui", "GetCore")
            | ("MarketplaceService", "GetProductInfo" | "PlayerOwnsAsset" | "PlayerOwnsBundle")
            | ("AssetService", "GetAssetIdsForPackage" | "GetCreatorAssetID" | "SearchAudio")
            | ("AnimationClipProvider", "GetAnimations")
            | ("Humanoid", "ApplyDescription" | "ApplyDescriptionReset")
            | ("Players", "CreateHumanoidModelFromDescription" | "CreateHumanoidModelFromUserId" | "GetHumanoidDescriptionFromOutfitId" | "GetHumanoidDescriptionFromUserId")
            | ("Instance", "WaitForChild")
    )
}

/// Methods implemented in `domains/*` or `runtime_ext.rs` whose argument
/// validation is delegated to Roblox's reflection bridge before running.
fn should_full_prevalidate(class: &str, member: &str) -> bool {
    matches!(
        (class, member),
        ("AdGui", "GetGuiObjectsAtPosition")
            | ("Actor", "BindToMessage" | "BindToMessageParallel" | "SendMessage")
            | ("AdService", "CreateAdRewardFromDevProductId" | "GetAdAvailabilityNowAsync" | "GetCampaignEligibilityAsync" | "RegisterAdOpportunityAsync" | "RegisterDisclosureButton" | "RegisterImpressionSource" | "ShowRewardedVideoAdAsync" | "UnregisterAdOpportunity")
            | ("AlignOrientation", "GetDebugAppliedForce" | "GetDebugAppliedTorque")
            | ("AnalyticsService", "FireCustomEvent" | "FireEvent" | "FireInGameEconomyEvent" | "FireLogEvent" | "FirePlayerProgressionEvent" | "GetPlayerSegmentsAsync")
            | ("AnimationController", "LoadAnimation")
            | ("AnimationTrack", "AdjustSpeed" | "AdjustWeight" | "GetTargetInstance" | "Play" | "SetTargetInstance" | "Stop")
            | ("Animator", "LoadAnimation")
            | ("AssetService", "ComposeDecalAsync" | "CreateAssetAsync" | "CreateAssetVersionAsync" | "CreateDataModelContentAsync" | "CreateDecalAsync" | "CreateEditableImage" | "CreateEditableImageAsync" | "CreateEditableMesh" | "CreateMeshPartAsync" | "CreatePlaceAsync" | "CreatePlaceInPlayerInventoryAsync" | "CreateSurfaceAppearanceAsync" | "CreateTextureAsync" | "GetAssetIdsForPackage" | "GetAssetIdsForPackageAsync" | "GetAudioMetadataAsync" | "GetBundleDetailsAsync" | "GetCreatorAssetID" | "GetLatestVersionUriAsync" | "LoadAssetAsync" | "PromptCreatePlatformContentAsync" | "PromptImportAnimationClipFromVideoAsync" | "SearchAudio" | "SearchAudioAsync")
            | ("AudioDeviceInput", "SetUserIdAccessList")
            | ("AudioEmitter", "GetAudibilityFor")
            | ("AudioFilter", "GetGainAt")
            | ("AudioListener", "GetAudibilityFor")
            | ("AudioPlayer", "Cancel" | "GetWaveformAsync" | "Play" | "Stop")
            | ("AudioTextToSpeech", "GetWaveformAsync")
            | ("AvatarCreationService", "AutoSetupAvatarAsync" | "GenerateAvatar2DPreviewAsync" | "GenerateAvatarAsync" | "GetBatchTokenDetailsAsync" | "LoadAvatar2DPreviewAsync" | "LoadGeneratedAvatarAsync" | "PrepareAvatarForPreviewAsync" | "PromptCreateAvatarAssetAsync" | "PromptCreateAvatarAsync" | "PromptCreateMakeupAsync" | "RequestAvatarGenerationSessionAsync" | "ValidateUGCAccessoryAsync" | "ValidateUGCBodyPartAsync" | "ValidateUGCFullBodyAsync")
            | ("AvatarEditorService", "CheckApplyDefaultClothing" | "CheckApplyDefaultClothingAsync" | "ConformToAvatarRules" | "ConformToAvatarRulesAsync" | "GetAccessoryType" | "GetBatchItemDetails" | "GetBatchItemDetailsAsync" | "GetBundlesByAssetIdAsync" | "GetFavorite" | "GetFavoriteAsync" | "GetItemDetails" | "GetItemDetailsAsync" | "GetOutfitDetails" | "GetOutfitDetailsAsync" | "GetRecommendedAssets" | "GetRecommendedAssetsAsync" | "GetRecommendedBundles" | "GetRecommendedBundlesAsync" | "PromptCreateOutfit" | "PromptDeleteOutfit" | "PromptRenameOutfit" | "PromptSaveAvatar" | "PromptSetFavorite" | "PromptUpdateOutfit" | "SearchCatalog" | "SearchCatalogAsync")
            | ("BadgeService", "AwardBadge" | "AwardBadgeAsync" | "CheckUserBadgesAsync" | "GetBadgeInfoAsync" | "GetUserBadgesAsync" | "IsDisabled" | "IsLegal" | "UserHasBadge" | "UserHasBadgeAsync")
            | ("BasePart", "ApplyAngularImpulse" | "ApplyImpulse" | "ApplyImpulseAtPosition" | "BindToCollisionSummaries" | "CanCollideWith" | "IntersectAsync" | "Resize" | "SubtractAsync" | "UnionAsync")
            | ("CaptureService", "CaptureScreenshot" | "PromptSaveCapturesToGallery" | "PromptShareCapture" | "StartVideoCaptureAsync" | "TakeScreenshotCaptureAsync")
            | ("ChangeHistoryService", "FinishRecording")
            | ("Chat", "CanUserChatAsync" | "CanUsersChatAsync" | "FilterStringAsync" | "FilterStringForBroadcast" | "FilterStringForPlayerAsync" | "InvokeChatCallback" | "RegisterChatCallback" | "SetBubbleChatSettings")
            | ("CollectionService", "GetCollections")
            | ("ConfigService", "GetConfigForPlayerAsync" | "SetTestingValue")
            | ("ContentProvider", "PreloadAsync")
            | ("ContextActionService", "SetPosition")
            | ("ControlState", "AddBoolField" | "AddCFrameField" | "AddIntField" | "AddNumberField" | "AddUnitVector3Field" | "AddVector2Field" | "AddVector3Field" | "SetField" | "UpdateFields")
            | ("CornerWedgePart", "BindToCollisionSummaries" | "IntersectAsync" | "SubtractAsync")
            | ("DataModel", "BindToClose")
            | ("Debris", "AddItem")
            | ("DragDetector", "AddConstraintFunction" | "SetDragStyleFunction" | "SetPermissionPolicyFunction")
            | ("Dragger", "MouseDown" | "MouseMove")
            | ("EditableImage", "DrawCircle" | "DrawImage" | "DrawImageProjected" | "DrawImageTransformed" | "DrawLine" | "DrawRectangle" | "SampleImageProjected")
            | ("EditableMesh", "AddColor" | "AddNormal" | "AddTriangle" | "AddUV" | "AddVertex" | "GetAdjacentFaces" | "GetAdjacentVertices" | "GetBoneCFrame" | "GetBoneIsVirtual" | "GetBoneName" | "GetBoneParent" | "GetColor" | "GetColorAlpha" | "GetNormal" | "GetPosition" | "GetUV" | "GetVertexBoneWeights" | "GetVertexBones" | "GetVertexFaceColor" | "GetVertexFaceNormal" | "GetVertexFaceUV" | "RemoveBone" | "RemoveFace" | "ResetNormal" | "SetBoneCFrame" | "SetBoneIsVirtual" | "SetBoneName" | "SetBoneParent" | "SetColor" | "SetColorAlpha" | "SetFacsBonePose" | "SetNormal" | "SetPosition" | "SetUV" | "SetVertexBoneWeights" | "SetVertexBones" | "SetVertexFaceColor" | "SetVertexFaceNormal" | "SetVertexFaceUV")
            | ("EncodingService", "CompressBuffer" | "DecompressBuffer" | "GetDecompressedBufferSize")
            | ("FluidForceSensor", "EvaluateAsync")
            | ("GamePassService", "PlayerHasPass")
            | ("GenerationService", "SegmentMeshAsync")
            | ("GeometryService", "BakeToMeshAsync" | "CalculateConstraintsToPreserve" | "FragmentAsync" | "GenerateFragmentSites" | "IntersectAsync" | "SplitApartAsync" | "SubtractAsync" | "SweepPartAsync" | "UnionAsync")
            | ("GroupService", "GetAlliesAsync" | "GetEnemiesAsync" | "GetGroupInfoAsync" | "GetGroupsAsync" | "GetRolesInGroupAsync" | "PromptJoinAsync")
            | ("GuiService", "AddSelectionParent" | "InspectPlayerFromUserId" | "Select" | "SendNotification" | "SetEmotesMenuOpen" | "SetGameplayPausedNotificationEnabled" | "SetInspectMenuEnabled")
            | ("HapticEffect", "SetWaveformKeys")
            | ("HapticService", "GetMotor" | "IsMotorSupported" | "IsVibrationSupported" | "SetMotor")
            | ("HttpRbxApiService", "RequestLimitedAsync")
            | ("HttpService", "GenerateGUID")
            | ("Humanoid", "AddAccessory" | "AddCustomStatus" | "ApplyDescription" | "ApplyDescriptionAsync" | "ApplyDescriptionReset" | "ApplyDescriptionResetAsync" | "EquipTool" | "GetBodyPartR15" | "GetLimb" | "HasStatus" | "LoadAnimation" | "Move" | "ReplaceBodyPartR15")
            | ("InsertService", "CreateMeshPartAsync" | "GetCollection" | "GetFreeDecals" | "GetFreeDecalsAsync" | "GetFreeModels" | "GetFreeModelsAsync" | "GetLatestAssetVersionAsync" | "GetUserCategories" | "GetUserSets" | "LoadAsset" | "LoadAssetVersion")
            | ("JointsService", "SetJoinAfterMoveInstance" | "SetJoinAfterMoveTarget")
            | ("Lighting", "SetMinutesAfterMidnight")
            | ("MarketplaceService", "BindReceiptHandler" | "CanUsersTransferRobuxAsync" | "GetPassOwnershipAsync" | "GetProductInfo" | "GetProductInfoAsync" | "GetRobloxSubscriptionDetailsAsync" | "GetUsersPriceLevelsAsync" | "OpenShop" | "PlayerOwnsAsset" | "PlayerOwnsAssetAsync" | "PlayerOwnsBundle" | "PlayerOwnsBundleAsync" | "PromptBundlePurchase" | "PromptGamePassPurchase" | "PromptPremiumPurchase" | "PromptProductPurchase" | "PromptPurchase" | "PromptRobloxSubscriptionPurchase" | "PromptVIPServerPurchase" | "RankProductsAsync" | "RecommendTopProductsAsync" | "UserOwnsGamePassAsync")
            | ("MatchmakingService", "InitializeServerAttributesForStudio" | "SetServerAttribute")
            | ("MicroProfilerService", "GetDataSize")
            | ("ModerationService", "BindReviewableContentEventProcessor" | "BindViolationProcessor" | "CreateReviewableContentKey" | "MockViolationCallbackAsync")
            | ("Model", "MoveTo" | "ScaleTo" | "TranslateBy")
            | ("OpenCloudService", "InvokeAsync")
            | ("PartOperation", "SubstituteGeometry")
            | ("ParticleEmitter", "Emit")
            | ("Path2D", "GetControlPoint" | "GetPositionOnCurve" | "GetPositionOnCurveArcLength" | "GetTangentOnCurve" | "GetTangentOnCurveArcLength" | "InsertControlPoint" | "RemoveControlPoint" | "UpdateControlPoint")
            | ("PhysicsService", "CollisionGroupContainsPart")
            | ("Players", "BanAsync" | "CreateHumanoidModelFromDescription" | "CreateHumanoidModelFromDescriptionAsync" | "CreateHumanoidModelFromUserId" | "CreateHumanoidModelFromUserIdAsync" | "GetBanHistoryAsync" | "GetCharacterAppearanceAsync" | "GetCharacterAppearanceInfoAsync" | "GetFriendsAsync" | "GetHumanoidDescriptionFromOutfitId" | "GetHumanoidDescriptionFromOutfitIdAsync" | "GetHumanoidDescriptionFromUserId" | "GetHumanoidDescriptionFromUserIdAsync" | "GetNameFromUserIdAsync" | "GetProfileConfigurationFromUserIdAsync" | "GetUserThumbnailAsync" | "UnbanAsync")
            | ("PointsService", "AwardPoints" | "GetGamePointBalance" | "GetPointBalance")
            | ("PolicyService", "GetPolicyInfoForPlayerAsync")
            | ("RecommendationService", "GenerateItemListAsync" | "LogActionEvent" | "LogImpressionEvent" | "RegisterItemAsync" | "UpdateItemAsync")
            | ("RunService", "BindToAnimation" | "BindToAnimationParallel" | "BindToRenderStep" | "BindToSimulation" | "BindToSimulationParallel" | "GetPredictionStatus" | "SetPredictionMode")
            | ("Seat", "Sit")
            | ("SkateboardPlatform", "ApplySpecificImpulse")
            | ("SocialService", "CanSendCallInviteAsync" | "CanSendGameInviteAsync" | "PromptGameInvite" | "PromptLinkSharing" | "PromptLinkSharingAsync")
            | ("SoundService", "PlayLocalSound")
            | ("StudioTestService", "AddPlayers")
            | ("StyleQuery", "SetConditions")
            | ("StyleRule", "InsertStyleRule" | "SetProperties" | "SetPropertyTransitions" | "SetStyleRules")
            | ("StyleSheet", "SetDerives")
            | ("TeleportService", "GetPlayerPlaceInstanceAsync" | "PromptExperienceDetailsAsync" | "ReserveServer" | "ReserveServerAsync" | "SetTeleportGui" | "Teleport" | "TeleportAsync" | "TeleportPartyAsync" | "TeleportToPlaceInstance" | "TeleportToPrivateServer" | "TeleportToSpawnByName")
            | ("Terrain", "AutowedgeCell" | "AutowedgeCells" | "CellCenterToWorld" | "CellCornerToWorld" | "CopyRegion" | "FillBall" | "FillBlock" | "FillCylinder" | "FillRegion" | "FillWedge" | "GetCell" | "GetMaterialColor" | "GetMaterialSlot" | "GetWaterCell" | "PasteRegion" | "ReplaceMaterial" | "ResetMaterialSlot" | "SetCell" | "SetCells" | "SetMaterialColor" | "SetMaterialSlot" | "SetWaterCell" | "WorldToCell" | "WorldToCellPreferEmpty" | "WorldToCellPreferSolid")
            | ("TestService", "Check" | "Checkpoint" | "Error" | "Fail" | "Message" | "RegisterSuite" | "RegisterTest" | "Require" | "Warn")
            | ("TextChannel", "AddUserAsync" | "SetDirectChatRequester")
            | ("TextChatService", "CanUserChatAsync" | "CanUsersChatAsync" | "CanUsersDirectChatAsync" | "GetChatGroupsAsync")
            | ("TextGenerator", "GenerateTextAsync")
            | ("TextService", "FilterAndTranslateStringAsync" | "FilterStringAsync" | "GetTextSize" | "GetTextSizeOffsetAsync")
            | ("TweenService", "GetValue" | "SmoothDamp")
            | ("UIDragDetector", "AddConstraintFunction" | "SetDragStyleFunction")
            | ("UIPageLayout", "JumpTo" | "JumpToIndex")
            | ("UserInputService", "GamepadSupports" | "GetGamepadConnected" | "GetGamepadState" | "GetImageForKeyCode" | "GetStringForKeyCode" | "GetSupportedGamepadKeyCodes" | "GetUserCFrame" | "IsGamepadButtonDown" | "IsKeyDown" | "IsMouseButtonPressed" | "IsNavigationGamepad" | "SetNavigationGamepad")
            | ("UserService", "GetUserFromGlobalUserIdAsync" | "GetUserInfosByUserIdsAsync")
            | ("VRService", "GetTouchpadMode" | "GetUserCFrame" | "GetUserCFrameEnabled" | "RequestNavigation" | "SetTouchpadMode")
            | ("VehicleSeat", "Sit")
            | ("VideoService", "CreateVideoSamplerAsync")
            | ("VoiceChatService", "GetChatGroupsAsync" | "IsVoiceEnabledForUserIdAsync")
            | ("WireframeHandleAdornment", "AddText")
            | ("WrapDeformer", "GetDeformedCFrameAsync" | "SetCageMeshContent")
            | ("WrapTarget", "CreateTextureInCageSpaceAsync" | "CreateTextureInTargetSpaceAsync")
    )
}

const LOOSE_ENUMS: &[&str] = &["Button", "HumanoidStateType", "Status"];

fn check_objects_list(lua: &Lua, list: &Table, height: usize) -> mlua::Result<()> {
    for idx in 1..=list.raw_len() {
        let elem: Value = list.raw_get(idx)?;
        super::table_copy::validate_table(lua, &elem, height)?;
        if !elem.is_nil() && opt_inst(&elem).is_none() && !is_null_cast(lua, &elem) {
            return Err(rt_err("Unable to cast value to Object"));
        }
    }
    Ok(())
}

fn datatype_error_name(ty: &str) -> &str {
    match ty {
        "CFrame" | "CoordinateFrame" => "CoordinateFrame",
        "Rect" | "Rect2D" => "Rect2D",
        "Region3Int16" | "Region3int16" => "Region3int16",
        "Vector3Int16" | "Vector3int16" => "Vector3int16",
        other => other,
    }
}

fn datatype_matches(lua: &Lua, v: &Value, ty: &str) -> bool {
    match (v, ty) {
        (Value::Vector(_), "Vector3") => true,
        (Value::String(s), "Vector2") => s.as_bytes().split(|&b| matches!(b, b',' | b';')).count() >= 2,
        (Value::String(s), "Vector3" | "Vector3int16" | "Vector3Int16") => {
            s.as_bytes().split(|&b| matches!(b, b',' | b';')).count() >= 3
        }
        (Value::String(s), "UDim2") => super::parse_udim2_text(&s.as_bytes()).is_some(),
        (Value::String(s), "Color3") => {
            let b = s.as_bytes();
            b.split(|&c| matches!(c, b',' | b';')).count() >= 3
                || (b.len() == 7 && b[0] == b'#')
                || (b.len() == 8 && b.starts_with(b"0x"))
        }
        (Value::String(s), "NumberRange" | "TweenInfo") => !s.as_bytes().is_empty(),
        (Value::UserData(u), _) => match ty {
            "CFrame" | "CoordinateFrame" => crate::ltypes::cframe_of(u).is_some(),
            "Vector3" => u.is::<LVector3>(),
            "Vector2" => u.is::<LVector2>(),
            "Vector3int16" | "Vector3Int16" => u.is::<LVector3int16>(),
            "Color3" => u.is::<LColor3>(),
            "UDim2" => u.is::<LUDim2>(),
            "UDim" => u.is::<LUDim>(),
            "Rect" | "Rect2D" => u.is::<LRect>(),
            "Ray" => u.is::<LRay>(),
            "Region3" => u.is::<LRegion3>(),
            "Region3int16" | "Region3Int16" => u.is::<LRegion3int16>(),
            "NumberRange" => u.is::<LNumberRange>(),
            "NumberSequence" => u.is::<LNumberSequence>(),
            "ColorSequence" => u.is::<LColorSequence>(),
            "TweenInfo" => u.is::<LTweenInfo>(),
            "Font" => u.is::<LFont>(),
            "RaycastParams" => u.is::<LRaycastParams>() || crate::cmeta::lua_typeof(lua, v) == "RaycastParams",
            "OverlapParams" => u.is::<LOverlapParams>() || crate::cmeta::lua_typeof(lua, v) == "OverlapParams",
            "CatalogSearchParams" => crate::cmeta::lua_typeof(lua, v) == "CatalogSearchParams",
            "SharedTable" => u.is::<crate::sharedtable::LSharedTable>(),
            "Content" => u.is::<editable::LContent>(),
            _ => crate::cmeta::lua_typeof(lua, v) == ty,
        },
        _ => false,
    }
}

/// Pre-validates and/or coerces string parameters for implemented methods before
/// dispatch to `domains/*` or `runtime_ext.rs`.
pub fn prevalidate_method_args(
    lua: &Lua,
    class: &str,
    member: &str,
    args: &MultiValue,
) -> mlua::Result<Option<MultiValue>> {
    let Some(api) = rustudio_core::api::get() else {
        return Ok(None);
    };
    let Some((owner_class, m)) = api.lookup(class, member) else {
        return Ok(None);
    };
    if m.params.is_empty() {
        return Ok(None);
    }
    if should_full_prevalidate(owner_class, member) || should_full_prevalidate(class, member) {
        return validate_method_args(lua, owner_class, member, args);
    }
    // ContextActionService and CollectionService perform their own exact
    // Roblox argument validation and warnings in their domain handlers.
    if matches!(owner_class, "ContextActionService" | "CollectionService" | "PhysicsService")
        || matches!(class, "ContextActionService" | "CollectionService" | "PhysicsService")
        || (matches!(owner_class, "WorldRoot" | "Workspace" | "WorldModel")
            && matches!(
                member,
                "CollisionGroupSetCollidable"
                    | "RegisterCollisionGroup"
                    | "UnregisterCollisionGroup"
                    | "RenameCollisionGroup"
                    | "CollisionGroupsAreCollidable"
                    | "IsCollisionGroupRegistered"
            ))
    {
        return Ok(None);
    }
    // Lightweight string-parameter coercion for any other reflected method when
    // a non-string value is passed to a `string` parameter (zero cost on normal calls).
    let needs_str = m.params.iter().enumerate().any(|(i, p)| {
        let (ty, opt_suffix) = match p.type_name.strip_suffix('?') {
            Some(t) => (t, true),
            None => (p.type_name.as_str(), false),
        };
        let optional = p.optional || opt_suffix;
        p.category == "Primitive"
            && ty == "string"
            && match args.get(i + 1) {
                None => !optional,
                Some(Value::String(_)) => false,
                Some(Value::Nil) => !optional,
                Some(_) => true,
            }
    });
    if !needs_str {
        return Ok(None);
    }
    let yields = is_yielding_method(owner_class, member) || is_yielding_method(class, member);
    let mut coerced: Option<Vec<Value>> = None;
    for (i, param) in m.params.iter().enumerate().rev() {
        let (ty, opt_suffix) = match param.type_name.strip_suffix('?') {
            Some(t) => (t, true),
            None => (param.type_name.as_str(), false),
        };
        let optional = param.optional || opt_suffix;
        if param.category != "Primitive" || ty != "string" {
            continue;
        }
        let pos = i + 1;
        let v = args.get(pos);
        let is_nil = v.is_none() || v.is_some_and(Value::is_nil);
        if is_nil {
            if optional {
                continue;
            }
            return Err(rt_err(format!("Argument {pos} missing or nil")));
        }
        let v = v.unwrap();
        if !matches!(v, Value::String(_)) {
            let text = super::string_param(lua, v, pos, !yields, args.len())?;
            let s = Value::String(lua.create_string(&text)?);
            let vec = coerced.get_or_insert_with(|| args.iter().cloned().collect());
            if pos < vec.len() {
                vec[pos] = s;
            }
        }
    }
    Ok(coerced.map(MultiValue::from_vec))
}

/// Validates method arguments against Roblox's API dump signature (right-to-left,
/// matching Roblox's reflection bridge). Returns `Ok(Some(coerced))` when any
/// string parameter was cast from a non-string value.
pub fn validate_method_args(
    lua: &Lua,
    class: &str,
    member: &str,
    args: &MultiValue,
) -> mlua::Result<Option<MultiValue>> {
    if class == "FeatureMatchingService" && member == "CreateTable" {
        let v5 = args.get(5);
        if let Some(v) = v5.filter(|v| !v.is_nil()) {
            if !matches!(v, Value::Table(t) if t.raw_len() == 0) {
                return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_value_name(lua, v))));
            }
        }
        if args.get(2).is_none_or(Value::is_nil) {
            return Err(rt_err("Argument 2 missing or nil"));
        }
        match args.get(1) {
            None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
            Some(Value::Table(t)) if t.raw_len() == 0 => return Ok(None),
            Some(other) => {
                return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_value_name(lua, other))));
            }
        }
    }
    if class == "AssetService" && member == "GetLatestVersionUriAsync" {
        match args.get(1) {
            None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
            Some(Value::String(_)) => return Ok(None),
            Some(v) if opt_ud::<editable::LContent>(v).is_some() => return Ok(None),
            Some(other) => {
                return Err(rt_err(format!("Unable to cast {} to Content", cast_value_name(lua, other))));
            }
        }
    }
    if class == "GeometryService" && member == "BakeToMeshAsync" {
        if let Some(v2) = args.get(2).filter(|v| !v.is_nil()) {
            if !matches!(v2, Value::Table(t) if t.raw_len() == 0) {
                return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_value_name(lua, v2))));
            }
        }
        match args.get(1) {
            None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
            Some(v) if opt_inst(v).is_some() => return Ok(None),
            Some(v) if is_null_cast(lua, v) => {
                return Err(rt_err("Argument 1 is invalid: expected 'Instance' instance type"));
            }
            Some(_) => return Err(rt_err("Unable to cast value to Object")),
        }
    }
    if class == "GeometryService" && member == "SplitApartAsync" {
        if let Some(v2) = args.get(2).filter(|v| !v.is_nil()) {
            if !matches!(v2, Value::Table(t) if t.raw_len() == 0) {
                return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_value_name(lua, v2))));
            }
        }
        match args.get(1) {
            None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
            Some(Value::Table(t)) if t.raw_len() > 0 || t.is_empty() => return Ok(None),
            Some(other) => {
                return Err(rt_err(format!("Unable to cast {} to Array", cast_value_name(lua, other))));
            }
        }
    }
    if class == "RunService" && matches!(member, "BindToAnimationParallel" | "BindToSimulationParallel") {
        if let Some(v3) = args.get(3).filter(|v| !v.is_nil()) {
            if !number_cast_ok(v3, true) {
                return Err(rt_err(format!("Unable to cast {} to int", cast_value_name(lua, v3))));
            }
        }
        if let Some(v2) = args.get(2).filter(|v| !v.is_nil()) {
            let ok = match v2 {
                Value::UserData(u) => u.borrow::<LEnumItem>().is_ok_and(|e| e.enum_type == "StepFrequency"),
                Value::String(s) => LEnumItem::from_name("StepFrequency", &s.to_string_lossy()).is_some(),
                Value::Integer(n) => *n >= 0 && *n <= u32::MAX as i64 && LEnumItem::from_value("StepFrequency", *n as u32).is_some(),
                Value::Number(n) => n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64 && LEnumItem::from_value("StepFrequency", n.trunc() as u32).is_some(),
                _ => false,
            };
            if !ok {
                return Err(rt_err(format!("Unable to cast {} to StepFrequency", cast_value_name(lua, v2))));
            }
        }
        match args.get(1) {
            None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
            Some(Value::Function(_)) => return Ok(None),
            Some(other) if is_null_cast(lua, other) => return Ok(None),
            Some(other) => {
                return Err(rt_err(format!("Unable to cast {} to Function", cast_value_name(lua, other))));
            }
        }
    }
    let Some(api) = rustudio_core::api::get() else {
        return Ok(None);
    };
    let lookup_class = match (class, member) {
        ("AudioStreamReader" | "AudioStreamWriter", "GetConnectedWires" | "GetInputPins" | "GetOutputPins") => "AudioAnalyzer",
        _ => class,
    };
    let Some((owner_class, m)) = api.lookup(lookup_class, member) else {
        return Ok(None);
    };
    if m.params.is_empty() {
        return Ok(None);
    }
    let yields = is_yielding_method(owner_class, member) || is_yielding_method(class, member);
    let height = args.len();
    let has_tuple = m.params.last().is_some_and(|p| p.type_name == "Tuple");
    let mut coerced: Option<Vec<Value>> = None;
    if has_tuple {
        let start = m.params.len();
        for idx in start..args.len() {
            if let Some(v) = args.get(idx) {
                super::table_copy::validate_table(lua, v, height)?;
            }
        }
    }
    let check_len = if has_tuple { m.params.len() - 1 } else { m.params.len() };
    for (i, param) in m.params[..check_len].iter().enumerate().rev() {
        let pos = i + 1;
        let v = args.get(pos);
        let is_nil = v.is_none() || v.is_some_and(Value::is_nil);
        let cat = param.category.as_str();
        let (ty, opt_suffix) = match param.type_name.strip_suffix('?') {
            Some(t) => (t, true),
            None => (param.type_name.as_str(), false),
        };
        let optional = param.optional || opt_suffix;
        if ty == "Variant" {
            if let Some(v) = v {
                super::table_copy::validate_table(lua, v, height)?;
            }
            continue;
        }
        if is_nil {
            let taken = match (cat, ty) {
                ("Class", _) => !yields && pos < args.len(),
                ("DataType" | "Group", "Objects" | "Instances") if !yields && pos < args.len() => {
                    return Err(rt_err("Expected table argument, got nil"));
                }
                _ => false,
            };
            if optional || taken {
                continue;
            }
            return Err(rt_err(format!("Argument {pos} missing or nil")));
        }
        let v = v.unwrap();
        if cat == "Primitive" && ty == "string" {
            if !matches!(v, Value::String(_)) {
                let text = super::string_param(lua, v, pos, !yields, height)?;
                let s = Value::String(lua.create_string(&text)?);
                let vec = coerced.get_or_insert_with(|| args.iter().cloned().collect());
                if pos < vec.len() {
                    vec[pos] = s;
                }
            }
            continue;
        }
        if matches!(cat, "DataType" | "Group") && matches!(ty, "Objects" | "Instances") && !yields {
            let Value::Table(list) = v else {
                return Err(rt_err(format!("Expected table argument, got {}", lua_basic_type(v))));
            };
            check_objects_list(lua, list, height + 1)?;
            continue;
        }
        super::table_copy::validate_table(lua, v, height)?;
        match (cat, ty) {
            ("Primitive", "int64") => {
                if !whole_decimal_ok(v, false) {
                    return Err(rt_err(format!("Unable to cast {} to int64", cast_value_name(lua, v))));
                }
            }
            ("DataType", "User") => {
                if !whole_decimal_ok(v, true) {
                    return Err(rt_err(format!("Unable to cast {} to User", cast_value_name(lua, v))));
                }
            }
            ("Primitive", "int" | "int32" | "uint") => {
                let ok = if yields {
                    whole_decimal_ok(v, false)
                } else {
                    number_cast_ok(v, true)
                };
                if !ok {
                    return Err(rt_err(format!("Unable to cast {} to {ty}", cast_value_name(lua, v))));
                }
            }
            ("Primitive", "float" | "double") => {
                if !number_cast_ok(v, false) {
                    return Err(rt_err(format!("Unable to cast {} to {ty}", cast_value_name(lua, v))));
                }
                let coerced_num = match v {
                    Value::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
                    Value::String(s) => super::leading_number(&s.as_bytes()),
                    _ => None,
                };
                if let Some(n) = coerced_num {
                    let vec = coerced.get_or_insert_with(|| args.iter().cloned().collect());
                    if pos < vec.len() {
                        vec[pos] = Value::Number(n);
                    }
                }
            }
            ("Primitive", "bool") => {
                let ok = match v {
                    Value::Boolean(_) | Value::Integer(_) | Value::Number(_) => true,
                    Value::String(s) => {
                        s.as_bytes().eq_ignore_ascii_case(b"true")
                            || s.as_bytes().eq_ignore_ascii_case(b"false")
                    }
                    _ => false,
                };
                if !ok {
                    return Err(rt_err(format!("Unable to cast {} to bool", cast_value_name(lua, v))));
                }
            }
            ("DataType", "ContentId" | "BinaryString" | "ProtectedString") => {
                if !matches!(v, Value::String(_)) {
                    return Err(rt_err(format!("Unable to cast {} to {ty}", cast_value_name(lua, v))));
                }
            }
            ("DataType", "Content") => {
                let ok = match v {
                    Value::String(_) => true,
                    Value::Integer(_) | Value::Number(_) => !yields,
                    _ => opt_ud::<editable::LContent>(v).is_some(),
                };
                if !ok {
                    return Err(rt_err(format!("Unable to cast {} to Content", cast_value_name(lua, v))));
                }
            }
            ("DataType" | "Primitive", "Buffer" | "buffer") => {
                if !matches!(v, Value::Buffer(_)) {
                    return Err(rt_err(format!("Argument {pos} missing or nil")));
                }
            }
            ("Class", want_class) => {
                let inst_ref = opt_inst(v);
                if inst_ref.is_none() && !is_null_cast(lua, v) {
                    return Err(rt_err("Unable to cast value to Object"));
                }
                if yields {
                    let right = inst_ref.is_some_and(|r| {
                        world(lua).ok().is_some_and(|w| {
                            w.d().class_of(r)
                                .is_some_and(|c| doc::is_a(&c, want_class))
                        })
                    });
                    if !right {
                        let kind = if want_class == "Object" { "object" } else { "instance" };
                        return Err(rt_err(format!(
                            "Argument {pos} is invalid: expected '{want_class}' {kind} type"
                        )));
                    }
                }
            }
            ("Enum", en) => {
                let loose = LOOSE_ENUMS.contains(&en);
                let ok = match v {
                    Value::UserData(u) => u.borrow::<LEnumItem>().is_ok_and(|e| e.enum_type == en),
                    Value::String(s) => {
                        loose || LEnumItem::from_name(en, &s.to_string_lossy()).is_some()
                    }
                    Value::Integer(n) => {
                        *n >= 0 && *n <= u32::MAX as i64 && LEnumItem::from_value(en, *n as u32).is_some()
                    }
                    Value::Number(n) => {
                        n.is_finite()
                            && *n >= 0.0
                            && *n <= u32::MAX as f64
                            && LEnumItem::from_value(en, n.trunc() as u32).is_some()
                    }
                    _ => false,
                };
                if !ok {
                    return Err(rt_err(format!("Unable to cast {} to {en}", cast_value_name(lua, v))));
                }
            }
            ("DataType", "Function") => {
                if !matches!(v, Value::Function(_)) && !is_null_cast(lua, v) {
                    return Err(rt_err(format!("Unable to cast {} to Function", cast_value_name(lua, v))));
                }
            }
            ("DataType" | "Group", "Array" | "ValueArray") => {
                let ok = matches!(v, Value::Table(t) if t.raw_len() > 0 || t.is_empty());
                if !ok {
                    return Err(rt_err(format!("Unable to cast {} to Array", cast_value_name(lua, v))));
                }
            }
            ("DataType" | "Group", "Objects" | "Instances") => match v {
                Value::Table(t) if t.raw_len() > 0 || t.is_empty() => {
                    check_objects_list(lua, t, height)?;
                }
                _ => return Err(rt_err("Unable to cast value to Objects")),
            },
            ("DataType" | "Group", "Dictionary" | "ValueTable") => {
                let ok = matches!(v, Value::Table(t) if t.raw_len() == 0);
                if !ok {
                    return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_value_name(lua, v))));
                }
            }
            ("DataType", dt) => {
                if !datatype_matches(lua, v, dt) {
                    return Err(rt_err(format!(
                        "Unable to cast {} to {}",
                        cast_value_name(lua, v),
                        datatype_error_name(dt)
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(coerced.map(MultiValue::from_vec))
}
