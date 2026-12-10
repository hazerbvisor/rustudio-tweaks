//! Domain-scoped User values (credit: roblox-engine-emulator for x86 int64
//! cast, base64 decoder edge cases, and Player.User semantics).
use super::*;

/// Highest id a `User.fromId` is taken for as a Roblox user id.
const LAST_USER_ID: i64 = 556_755_813_887;
const EXPERIENCE: u8 = 1;
const OAUTH: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct DomainUser {
    pub id: i64,
    pub kind: u8,
    pub domain: i64,
    pub user_id: i64,
}

impl PartialEq for DomainUser {
    fn eq(&self, other: &Self) -> bool {
        (self.kind, self.domain, self.id) == (other.kind, other.domain, other.id)
    }
}
impl Eq for DomainUser {}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_digit(byte: u8) -> Option<u8> {
    Some(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    })
}

/// C's x86-64 double-to-int64 cast: toward zero, `i64::MIN` on NaN or out of range.
#[inline]
fn whole_i64(number: f64) -> i64 {
    if number >= i64::MIN as f64 && number < -(i64::MIN as f64) {
        number as i64
    } else {
        i64::MIN
    }
}

impl DomainUser {
    pub fn encode(self) -> String {
        let mut bytes = [0u8; 17];
        bytes[0] = self.kind;
        bytes[1..9].copy_from_slice(&self.domain.to_be_bytes());
        bytes[9..17].copy_from_slice(&self.id.to_be_bytes());
        let mut out = String::from("U1.");
        for chunk in bytes.chunks(3) {
            let n = (chunk[0] as u32) << 16
                | (chunk.get(1).copied().unwrap_or(0) as u32) << 8
                | chunk.get(2).copied().unwrap_or(0) as u32;
            out.push(BASE64[((n >> 18) & 63) as usize] as char);
            out.push(BASE64[((n >> 12) & 63) as usize] as char);
            if chunk.len() > 1 {
                out.push(BASE64[((n >> 6) & 63) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(BASE64[(n & 63) as usize] as char);
            }
        }
        out
    }

    pub fn decode_bytes(raw: &[u8]) -> mlua::Result<Self> {
        let text = raw.split(|&b| b == 0).next().unwrap_or_default();
        let Some(payload) = text.strip_prefix(b"U1.").filter(|p| !p.is_empty()) else {
            return Err(rt_err("User string is missing required prefix"));
        };
        let end = payload.iter().position(|&b| b == b'=');
        let digits = &payload[..end.unwrap_or(payload.len())];
        let mut bytes = [0u8; 17];
        let mut count = 0usize;
        for d in digits.iter().filter_map(|&b| b64_digit(b)) {
            let bit = count * 6;
            let spread = ((u16::from(d) << 10) >> (bit % 8)).to_be_bytes();
            for (byte, bits) in bytes.iter_mut().skip(bit / 8).zip(spread) {
                *byte |= bits;
            }
            count += 1;
        }
        if count != 23 || (end.is_none() && digits.len() % 4 == 0) {
            return Err(rt_err("User string has invalid payload length"));
        }
        if !matches!(bytes[0], EXPERIENCE | OAUTH) {
            return Err(rt_err("User string has invalid domain type"));
        }
        Ok(Self {
            kind: bytes[0],
            domain: i64::from_be_bytes(bytes[1..9].try_into().unwrap()),
            id: i64::from_be_bytes(bytes[9..17].try_into().unwrap()),
            user_id: 0,
        })
    }
}

pub fn player_user(lua: &Lua, game_id: i64, user_id: i64, is_server: bool) -> mlua::Result<Value> {
    let known = game_id != 0 || is_server;
    Ok(Value::UserData(lua.create_userdata(DomainUser {
        id: 0,
        kind: EXPERIENCE,
        domain: game_id,
        user_id: if known { user_id } else { 0 },
    })?))
}

pub fn is_user(u: &mlua::AnyUserData) -> bool {
    u.is::<DomainUser>()
}

/// Parses a Roblox `User` method argument (User userdata, int64/bool/whole-decimal string).
pub fn parse_user_arg(v: &Value, index: usize) -> mlua::Result<i64> {
    if let Some(u) = opt_ud::<DomainUser>(v) {
        return Ok(u.user_id);
    }
    let number = match v {
        Value::Nil => return Err(rt_err(format!("Argument {index} missing or nil"))),
        Value::Boolean(b) => return Ok(if *b { 1 } else { 0 }),
        Value::Integer(n) => return Ok(*n as i64),
        Value::Number(n) => *n,
        Value::String(s) => {
            let bytes = s.as_bytes();
            let space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r');
            let start = bytes.iter().position(|b| !space(b)).unwrap_or(bytes.len());
            let end = bytes.iter().rposition(|b| !space(b)).map_or(start, |l| l + 1);
            let trimmed = &bytes[start..end];
            let digits = trimmed.strip_prefix(b"-").unwrap_or(trimmed);
            let whole = !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
            return std::str::from_utf8(trimmed)
                .ok()
                .filter(|_| whole)
                .and_then(|t| t.parse::<i64>().ok())
                .ok_or_else(|| rt_err("Unable to cast string to User"));
        }
        Value::Table(t) => {
            let kind = if t.raw_len() > 0 || t.is_empty() { "Array" } else { "Dictionary" };
            return Err(rt_err(format!("Unable to cast {kind} to User")));
        }
        Value::Function(_) => return Err(rt_err("Unable to cast Function to User")),
        Value::UserData(u) if u.is::<LEnumItem>() => {
            let en = u.borrow::<LEnumItem>()?.enum_type.clone();
            return Err(rt_err(format!("Unable to cast {en} to User")));
        }
        Value::UserData(u) if crate::ltypes::cframe_of(u).is_some() => {
            return Err(rt_err("Unable to cast CoordinateFrame to User"));
        }
        Value::Thread(_) => return Err(rt_err("Unable to cast null to User")),
        other => {
            let raw = crate::cmeta::type_name(other);
            let ty = match raw.as_str() {
                "userdata" | "Enum" | "Enums" => "null",
                "Rect" => "Rect2D",
                "RBXScriptSignal" => "EventInstance",
                "InstanceHandle" => "InstanceRef",
                t => t,
            };
            return Err(rt_err(format!("Unable to cast {ty} to User")));
        }
    };
    if !number.is_finite() {
        return Ok(0);
    }
    let rounded = number.round();
    let least = i64::MIN as f64;
    Ok(if (least..-least).contains(&rounded) { rounded as i64 } else { i64::MIN })
}
pub fn copy_user(lua: &Lua, u: &mlua::AnyUserData) -> mlua::Result<Value> {
    let val = *u.borrow::<DomainUser>()?;
    Ok(Value::UserData(lua.create_userdata(val)?))
}

impl mlua::UserData for DomainUser {
    fn add_fields<F: mlua::UserDataFields<Self>>(fields: &mut F) {
        fields.add_meta_field("__type", "User");
        fields.add_field_method_get("Id", |_, value| Ok(value.id as f64));
        fields.add_field_method_get("DomainId", |_, value| Ok(value.domain as f64));
        fields.add_field_method_get("DomainType", |lua, value| {
            crate::ltypes::enum_value(
                lua,
                LEnumItem::from_name(
                    "DomainType",
                    if value.kind == EXPERIENCE {
                        "EXPERIENCE"
                    } else {
                        "OAUTH"
                    },
                )
                .ok_or_else(|| rt_err("Invalid value for enum 'DomainType'"))?,
            )
        });
    }

    fn add_methods<M: mlua::UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(
            mlua::MetaMethod::ToString,
            |_, value, ()| Ok(value.encode()),
        );
        methods.add_method("ToString", |_, value, ()| Ok(value.encode()));
        methods.add_meta_method(mlua::MetaMethod::Eq, |_, value, other: Value| {
            Ok(opt_ud::<DomainUser>(&other).is_some_and(|x| x == *value))
        });
    }
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let table = lua.create_table()?;
    let from_id = lua.create_function(|lua, args: MultiValue| {
        if !matches!(args.len(), 1 | 3) {
            return Err(rt_err(
                "Invalid number of arguments. Expected either (domainUserId) or (domainUserId, domainType, domainId).",
            ));
        }
        let a0 = arg(&args, 0);
        let id = whole_i64(lua.coerce_number(a0.clone())?.ok_or_else(|| {
            crate::cmeta::located(format!(
                "invalid argument #1 to 'fromId' (number expected, got {})",
                crate::cmeta::type_name(&a0)
            ))
        })?);
        let (kind, domain) = if args.len() == 3 {
            let a1 = arg(&args, 1);
            let item = match opt_ud::<LEnumItem>(&a1) {
                Some(x) if x.enum_type == "DomainType" => x,
                Some(x) => {
                    return Err(rt_err(format!(
                        "Invalid type '{}' for enum 'DomainType'",
                        x.enum_type
                    )));
                }
                None => return Err(rt_err("Invalid value for enum 'DomainType'")),
            };
            let a2 = arg(&args, 2);
            let domain = whole_i64(lua.coerce_number(a2.clone())?.ok_or_else(|| {
                crate::cmeta::located(format!(
                    "invalid argument #3 to 'fromId' (number expected, got {})",
                    crate::cmeta::type_name(&a2)
                ))
            })?);
            let k = match item.value {
                1 => EXPERIENCE,
                3 => OAUTH,
                _ => return Err(rt_err("Invalid value for enum 'DomainType'")),
            };
            (k, domain)
        } else {
            let domain = world(lua)
                .ok()
                .and_then(|w| {
                    w.d()
                        .dom
                        .get_by_ref(w.d().dom.root_ref())
                        .and_then(|i| i.properties.get(&"GameId".into()))
                        .and_then(|v| match v {
                            Variant::Int64(v) => Some(*v),
                            Variant::Int32(v) => Some(*v as i64),
                            _ => None,
                        })
                })
                .unwrap_or(0);
            if domain == 0 {
                return Err(rt_err("User: universe ID is not set"));
            }
            (EXPERIENCE, domain)
        };
        let user_id = if id <= LAST_USER_ID { id } else { 0 };
        lua.create_userdata(DomainUser {
            id,
            kind,
            domain,
            user_id,
        })
    })?;
    let from_string = lua.create_function(|lua, args: MultiValue| {
        let v = arg(&args, 0);
        if args.is_empty() || v.is_nil() {
            return Err(rt_err("User string is missing required prefix"));
        }
        let bytes = match &v {
            Value::String(s) => s.as_bytes().to_vec(),
            Value::Number(n) => n.to_string().into_bytes(),
            Value::Integer(n) => n.to_string().into_bytes(),
            _ => {
                return Err(crate::cmeta::located(format!(
                    "invalid argument #1 to 'fromString' (string expected, got {})",
                    crate::cmeta::type_name(&v)
                )));
            }
        };
        lua.create_userdata(DomainUser::decode_bytes(&bytes)?)
    })?;
    let sample = lua.create_userdata(DomainUser {
        id: 0,
        kind: EXPERIENCE,
        domain: 0,
        user_id: 0,
    })?;
    crate::dtmeta::install(lua, &sample)?;
    table.set("fromId", from_id)?;
    table.set("fromString", from_string)?;
    lua.globals().set("User", table)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn install_service(lua: &Lua) -> mlua::Result<()> {
    let ctx = lua.create_table()?;
    ctx.set(
        "begin",
        lua.create_function(|lua, (global, universe): (u64, u64)| {
            http::background(lua, move |session, _| {
                rustudio_account::web_social::resolve_private_user(&session, global, universe)
                    .map_err(|e| e.to_string())
            })
        })?,
    )?;
    ctx.set("poll", lua.globals().get::<mlua::Function>("__ws_poll")?)?;
    ctx.set(
        "value",
        lua.create_function(|lua, (id, domain): (String, u64)| {
            let id = id
                .parse::<i64>()
                .map_err(|_| rt_err("UserService: User not found"))?;
            lua.create_userdata(DomainUser {
                id,
                kind: EXPERIENCE,
                domain: domain as i64,
                user_id: if id <= LAST_USER_ID { id } else { 0 },
            })
        })?,
    )?;
    let f: mlua::Function = lua
        .load(SERVICE)
        .set_name("=rustudio.web_social.user")
        .call(ctx)?;
    lua.globals()
        .get::<Table>("__rs_lua_methods")?
        .set("GetUserFromGlobalUserIdAsync", f)
}

#[cfg(not(target_arch = "wasm32"))]
const SERVICE: &str = r#"
local ctx=...;local cache={};local window=0;local count=0
local function resolve(self,global,universe)
    global=tonumber(global);if not global then error('Unable to cast value to int64',0)end
    universe=tonumber(universe);if not universe then error('Unable to cast value to int64',0)end
    local key=tostring(global)..':'..tostring(universe)
    local now=os.clock()
    if cache[key] and cache[key].exp>now then return cache[key].val end
    if now-window>60 then window=now;count=0 end
    if count>=60 then error('UserService: Too many requests',0)end
    count=count+1
    local h=ctx.begin(global,universe)
    while true do
        local st,res=ctx.poll(h)
        if st=='ok' then
            local u=ctx.value(res,universe)
            cache[key]={val=u,exp=os.clock()+300}
            return u
        elseif st=='err' then
            error('UserService: '..tostring(res),0)
        end
        task.wait()
    end
end
return resolve
"#;
