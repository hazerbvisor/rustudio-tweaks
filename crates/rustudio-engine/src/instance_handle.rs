//! Roblox `InstanceHandle` datatype (adapted from roblox-engine-emulator):
//! a reference to an Instance (or none) with frozen global `InstanceHandle.new`,
//! single method `:Get()`, locked metatable, value equality, and `tostring`
//! showing the instance's current Name (or `"nil"` for none).

use mlua::{AnyUserData, Lua, MetaMethod, MultiValue, Table, UserData, UserDataFields, UserDataMethods, Value};
use rbx_dom_weak::types::Ref;

use crate::cmeta;
use crate::runtime::{inst_value, opt_inst, world};

#[derive(Clone, Copy, Debug)]
pub struct LInstanceHandle(pub Option<Ref>);

const HANDLE_NEW_EXPECTS: &str = "InstanceHandle.new expects an Instance argument";

/// Creates a new `InstanceHandle` userdata holding `target` (or none).
/// Stores the target instance userdata as user value so it stays alive while
/// the handle is reachable.
pub fn make_handle(lua: &Lua, target: Option<Ref>) -> mlua::Result<Value> {
    let alive = target.filter(|r| world(lua).ok().is_some_and(|w| w.d().dom.get_by_ref(*r).is_some()));
    let ud = lua.create_userdata(LInstanceHandle(alive))?;
    if let Some(r) = alive {
        ud.set_user_value(inst_value(lua, r)?)?;
    }
    Ok(Value::UserData(ud))
}

/// Copies an existing `InstanceHandle` into a fresh handle userdata (same target).
pub fn copy_handle(lua: &Lua, ud: &AnyUserData) -> mlua::Result<Value> {
    let target = ud.borrow::<LInstanceHandle>()?.0;
    let copy = lua.create_userdata(LInstanceHandle(target))?;
    if target.is_some() {
        let uv: Value = ud.user_value()?;
        copy.set_user_value(uv)?;
    }
    Ok(Value::UserData(copy))
}

/// Extracts `Some(Option<Ref>)` if `v` is an `InstanceHandle`, else `None`.
pub fn handle_of(v: &Value) -> Option<Option<Ref>> {
    match v {
        Value::UserData(ud) => ud.borrow::<LInstanceHandle>().ok().map(|h| h.0),
        _ => None,
    }
}

impl UserData for LInstanceHandle {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "InstanceHandle");
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_function("Get", |lua, args: MultiValue| {
            let Some(first) = args.front() else {
                return Err(cmeta::located("missing argument #1 to 'Get' (InstanceHandle expected)"));
            };
            let Some(target) = handle_of(first) else {
                return Err(cmeta::located(format!(
                    "invalid argument #1 to 'Get' (InstanceHandle expected, got {})",
                    cmeta::type_name(first)
                )));
            };
            match target {
                Some(r) if world(lua).ok().is_some_and(|w| w.d().dom.get_by_ref(r).is_some()) => {
                    inst_value(lua, r)
                }
                _ => Ok(Value::Nil),
            }
        });
        m.add_meta_method(MetaMethod::ToString, |lua, this, ()| {
            let name = this
                .0
                .and_then(|r| {
                    world(lua)
                        .ok()
                        .and_then(|w| w.d().dom.get_by_ref(r).map(|i| i.name.clone()))
                })
                .unwrap_or_else(|| "nil".into());
            Ok(name)
        });
        m.add_meta_function(MetaMethod::Eq, |_, (a, b): (Value, Value)| {
            Ok(matches!((handle_of(&a), handle_of(&b)), (Some(x), Some(y)) if x == y))
        });
    }
}

/// Installs the frozen `InstanceHandle` global table (`InstanceHandle.new`).
pub fn install(lua: &Lua, g: &Table) -> mlua::Result<()> {
    let lib = lua.create_table()?;
    let ctor = lua.create_function(|lua, args: MultiValue| {
        let target = match args.front() {
            None | Some(Value::Nil) => None,
            Some(v) => match opt_inst(v) {
                Some(r) => Some(r),
                None => return Err(mlua::Error::runtime(HANDLE_NEW_EXPECTS)),
            },
        };
        make_handle(lua, target)
    })?;
    lib.set("new", ctor)?;
    g.set("InstanceHandle", lib)?;
    // Touch metatable once so dtmeta::install_all wraps and locks it.
    let _ = lua.create_userdata(LInstanceHandle(None))?;
    Ok(())
}
