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
    ctx.set("value", lua.create_function(private_user)?)?;
    let f: mlua::Function = lua
        .load(SERVICE)
        .set_name("=rustudio.web_social.user")
        .call(ctx)?;
    lua.globals()
        .get::<Table>("__rs_lua_methods")?
        .set("GetUserFromGlobalUserIdAsync", f)
}

/// The User for a private user id: the account layer's decimal string of
/// any u64, kept bit for bit in the int64 Id (as before #147).
#[cfg(not(target_arch = "wasm32"))]
fn private_user(lua: &Lua, (id, domain): (String, u64)) -> mlua::Result<mlua::AnyUserData> {
    let id = id
        .parse::<u64>()
        .map_err(|_| rt_err("UserService: User not found"))?;
    lua.create_userdata(DomainUser {
        id: id as i64,
        kind: EXPERIENCE,
        domain: domain as i64,
        user_id: if id <= LAST_USER_ID as u64 { id as i64 } else { 0 },
    })
}

#[cfg(not(target_arch = "wasm32"))]
const SERVICE: &str = r#"
local ctx=...;local cache={};local window=0;local count=0
local function server()return ctx.server and ctx.server()or(not ctx.server and game:GetService('RunService'):IsServer())end
return function(s,id)
    if id==nil then error('Argument 1 missing or nil',0)end
    id=tonumber(id);if not id then error('Unable to cast value to int64',0)end
    id=id<0 and math.ceil(id)or math.floor(id)
    if not server()then error('UserService: GetUserFromGlobalUserIdAsync can only be called from the server',0)end
    if not(id>0 and id<2^63)then error('UserService: Invalid userId',0)end
    if cache[id]then return cache[id]end
    local universe=ctx.universe and ctx.universe()or game.GameId
    if universe<=0 then error('UserService: GetUserFromGlobalUserIdAsync requires a valid universeId',0)end
    local now=ctx.now and ctx.now()or os.clock()
    if now-window>60 then window=now;count=0 end
    count+=1
    if count>100 then error('UserService: GetUserFromGlobalUserIdAsync is throttled. Limit: 100 requests per minute',0)end
    local private
    if ctx.request then private=ctx.request(id,universe)else
        local token=ctx.begin(id,universe)
        while true do
            local done,body,err=ctx.poll(token)
            if done then if err then error(err,0)end;private=game:GetService('HttpService'):JSONDecode(body).privateUserId;break end
            task.wait()
        end
    end
    local user=ctx.value(private,universe);cache[id]=user;return user
end
"#;

#[cfg(test)]
mod tests {
    use super::*;
    /// Roblox's GetUserFromGlobalUserIdAsync(userId: int64) (API dump) is
    /// server-only, rejects a userId outside 1..2^63 and an unpublished place
    /// before any request, caches per id and throttles at 100 a minute
    /// (error texts as before #147).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn private_user_guards_cache_and_window_match_native() -> mlua::Result<()> {
        let lua = Lua::new();
        install(&lua)?;
        let ctx = lua.create_table()?;
        lua.globals().set("ctx", ctx.clone())?;
        ctx.set("value", lua.create_function(private_user)?)?;
        lua.load(r#"local n=0;ctx.server=function()return true end;ctx.universe=function()return 0 end;ctx.now=function()return 0 end;ctx.request=function(id,universe)assert(universe==7);n+=1;return tostring(id+100)end;ctx.calls=function()return n end"#).exec()?;
        let f: mlua::Function = lua.load(SERVICE).call(ctx)?;
        lua.globals().set("resolve", f)?;
        lua.load(r#"
local function fails(id,text)local ok,e=pcall(resolve,{},id);assert(not ok and tostring(e):find(text,1,true),tostring(e))end
fails(0,'UserService: Invalid userId');fails(1,'requires a valid universeId')
ctx.server=function()return false end;fails(1,'can only be called from the server');ctx.server=function()return true end
ctx.universe=function()return 7 end
for _,id in {2^63,2^64,math.huge,0/0}do fails(id,'UserService: Invalid userId')end;assert(ctx.calls()==0)
local u=resolve({},1);assert(u.Id==101 and u.DomainId==7);assert(resolve({},1)==u and ctx.calls()==1)
for i=2,100 do resolve({},i)end
fails(101,'is throttled. Limit: 100 requests per minute');assert(resolve({},1)==u and ctx.calls()==100)
ctx.now=function()return 60.001 end;assert(resolve({},101).Id==201 and ctx.calls()==101)
"#).exec()
    }
    /// The request is a web job: `__ws_poll` gives false while it runs, then
    /// (true, body, nil) or (true, nil, err) once and forgets the job. The
    /// call waits for it with the place's universe, ignores extra arguments,
    /// and decodes `privateUserId` (all 64 bits, as the account layer sends
    /// it) from the body or raises the job's error.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn private_user_request_waits_for_the_web_job() -> mlua::Result<()> {
        let lua = Lua::new();
        install(&lua)?;
        let ctx = lua.create_table()?;
        lua.globals().set("ctx", ctx.clone())?;
        ctx.set("value", lua.create_function(private_user)?)?;
        lua.load(r#"
waits=0;jobs={};began=nil
task={wait=function()waits+=1 end}
game={GetService=function(_,name)assert(name=='HttpService');return{JSONDecode=function(_,body)return{privateUserId=body:match('"privateUserId":"(%d+)"')}end}end}
ctx.server=function()return true end;ctx.universe=function()return 7 end
ctx.begin=function(id,universe)began={id,universe};table.insert(jobs,{id=id,polls=0});return #jobs end
ctx.poll=function(h)local job=jobs[h];if not job then error('Unknown web request',0)end;job.polls+=1;if job.polls<3 then return false end;jobs[h]=nil
 if job.id==2 then return true,nil,'HTTP 500' end;return true,'{"privateUserId":"18446744073709551615"}',nil end
"#).exec()?;
        let f: mlua::Function = lua.load(SERVICE).call(ctx)?;
        lua.globals().set("resolve", f)?;
        lua.load(r#"
u=resolve({},1,'x');assert(began[1]==1 and began[2]==7 and waits==2 and next(jobs)==nil);assert(u.Id==-1 and u.DomainId==7)
waits=0;local ok,e=pcall(resolve,{},2);assert(not ok and e=='HTTP 500' and waits==2 and next(jobs)==nil,tostring(e))
resolve({},2^63-1024);assert(began[1]==2^63-1024)
ctx.server=function()return false end;began=nil
local ok,e=pcall(resolve,{},3);assert(not ok and e:find('can only be called from the server',1,true) and began==nil,tostring(e))
"#).exec()?;
        let u = lua.globals().get::<mlua::AnyUserData>("u")?;
        let u = *u.borrow::<DomainUser>()?;
        assert_eq!((u.id, u.domain, u.user_id), (-1, 7, 0));
        Ok(())
    }
    /// User values print and parse as Roblox's `U1.` base64 strings and are
    /// read-only (measured with User.fromId/fromString in Studio).
    #[test]
    fn native_user_values_serialize_compare_and_reject_writes() -> mlua::Result<()> {
        let lua = Lua::new();
        install(&lua)?;
        lua.load(r#"
assert(tostring(User.fromString('U1.AQAAAAAAAAAAAAAAAAAAAHs='))=='U1.AQAAAAAAAAAAAAAAAAAAAHs')
assert(User.fromString('U1.AQAAAAAAAAAAAAAAAAAAAHs')==User.fromString('U1.AQAAAAAAAAAAAAAAAAAAAHs='))
local u=User.fromString('U1.AQAAAAAAAAAAAAAAAAAAAHs');assert(u.Id==123 and u.DomainId==0 and tostring(u.DomainType)=='Enum.DomainType.EXPERIENCE'and u:ToString()==tostring(u))
for _,field in {'Id','DomainId','DomainType'}do local ok,e=pcall(function()u[field]=1 end);assert(not ok and tostring(e):find(field..' member of User is read-only and cannot be assigned to',1,true))end
local ok,e=pcall(function()return u.Unknown end);assert(not ok and tostring(e):find('Unknown is not a valid member of User',1,true))
for _,entry in {{'bad','User string is missing required prefix'},{'U2.AQAAAAAAAAAAAAAAAAAAAHs','User string is missing required prefix'},{'U1.AQ','User string has invalid payload length'},{'U1.!!!!','User string has invalid payload length'},{'U1.AgAAAAAAAAAAAAAAAAAAAHs','User string has invalid domain type'}}do
 local ok,e=pcall(User.fromString,entry[1]);assert(not ok and tostring(e):find(entry[2],1,true))
end
"#).exec()?;
        for (id, text) in [
            (0, "U1.AQAAAAAAAAAAAAAAAAAAAAA"),
            (1, "U1.AQAAAAAAAAAAAAAAAAAAAAE"),
            (-1, "U1.AQAAAAAAAAAA__________8"),
        ] {
            let u = DomainUser {
                id,
                kind: EXPERIENCE,
                domain: 0,
                user_id: 0,
            };
            assert_eq!(u.encode(), text);
        }
        let u = DomainUser {
            id: 123,
            kind: EXPERIENCE,
            domain: 7,
            user_id: 0,
        };
        assert_eq!(u.encode(), "U1.AQAAAAAAAAAHAAAAAAAAAHs");
        assert_eq!(DomainUser::decode_bytes(u.encode().as_bytes())?, u);
        let u = DomainUser {
            id: 123,
            kind: OAUTH,
            domain: 8,
            user_id: 0,
        };
        assert_eq!(u.encode(), "U1.AwAAAAAAAAAIAAAAAAAAAHs");
        assert_eq!(DomainUser::decode_bytes(u.encode().as_bytes())?, u);
        Ok(())
    }
}
