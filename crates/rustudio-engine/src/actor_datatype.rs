//! Conversion of Roblox userdata inside a side, not network serialization.
//! Plain Rust userdata can be cloned as values. VM-backed fields must instead
//! be packed recursively or re-bound to the receiving VM's engine objects.
use super::actor_value::Payload;
use super::*;
use domains::anim::anim_types::{LRotationCurveKey, LValueCurveKey};
use domains::geometry::nav::LPathWaypoint;
use domains::gui_input::path2d::LPath2DControlPoint;
use domains::services::reflect::LCaps;
use domains::web_social::studio::AdReward;
#[cfg(not(target_arch = "wasm32"))]
use domains::web_social::user::DomainUser;
use editable::LContent;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct Datatype(Arc<dyn Fn(&Lua) -> mlua::Result<Value> + Send + Sync>);

/// An RBXScriptConnection in a VM other than its owner's: Connected reads
/// the owner's flag (actor_vm::Exported), Disconnect asks the owner to drop
/// it at its next resumption point.
#[derive(Clone)]
pub(super) struct ForeignConn {
    owner: Option<Ref>,
    key: (Ref, rbx_dom_weak::Ustr),
    id: u64,
    live: Arc<AtomicBool>,
}

impl UserData for ForeignConn {
    fn add_fields<F: mlua::UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "RBXScriptConnection");
        f.add_field_method_get("Connected", |_, this| Ok(this.live.load(Ordering::Acquire)));
    }
    fn add_methods<M: mlua::UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(mlua::MetaMethod::ToString, |_, _, ()| Ok("Connection"));
        for name in ["Disconnect", "disconnect"] {
            m.add_method(name, |lua, this, ()| {
                if this.live.swap(false, Ordering::AcqRel) {
                    world(lua)?.actor_disconnects.push((this.owner, this.key, this.id));
                }
                Ok(())
            });
        }
    }
}

/// The Actor whose VM `lua` is (None: the side's own).
fn owner_of(lua: &Lua) -> Option<Ref> {
    lua.try_app_data_ref::<actor_vm::Local>().ok().flatten().map(|a| a.actor)
}

/// A signal's event name (the text of a script-named slot).
fn signal_name(lua: &Lua, name: rbx_dom_weak::Ustr) -> String {
    lua.try_app_data_ref::<World>()
        .ok()
        .flatten()
        .map_or_else(|| name.to_string(), |w| w.dyn_sigs.text(&name).to_owned())
}

/// A connection made in VM `owner`, rebuilt in another VM.
fn connection(owner: Option<Ref>, key: (Ref, rbx_dom_weak::Ustr), id: u64, live: Arc<AtomicBool>) -> Datatype {
    Datatype(Arc::new(move |lua| {
        let ud = if owner_of(lua) == owner {
            lua.create_userdata(LConn { key, id })?
        } else {
            lua.create_userdata(ForeignConn { owner, key, id, live: live.clone() })?
        };
        Ok(Value::UserData(ud))
    }))
}

impl Datatype {
    pub fn unpack(&self, lua: &Lua) -> mlua::Result<Value> {
        (self.0)(lua)
    }

    fn owned<T: UserData + Clone + Send + Sync + 'static>(x: T) -> Self {
        Self(Arc::new(move |lua| lua.create_userdata(x.clone()).map(Value::UserData)))
    }

    pub(super) fn pack(u: &AnyUserData, mut pack: impl FnMut(&Value) -> mlua::Result<Payload>) -> mlua::Result<Option<Self>> {
        macro_rules! owned {
            ($($ty:ty),+) => { $(if let Ok(x) = u.borrow::<$ty>() {
                return Ok(Some(Self::owned((*x).clone())));
            })+ };
        }
        owned!(LVector2int16, LVector3int16, LRect, LRay, LRegion3, LRegion3int16,
            LNumberRange, LNumberSequenceKeypoint, LNumberSequence, LColorSequenceKeypoint,
            LColorSequence, LTweenInfo, LPhysicalProperties, LFaces, LAxes, LFont, LDateTime,
            LRandom, LFloatCurveKey, LRotationCurveKey, LPath2DControlPoint, LPathWaypoint,
            LDockWidgetPluginGuiInfo, LContent, LCaps, AdReward, ForeignConn,
            domains::web_social::purchase::HandlerConnection);
        #[cfg(not(target_arch = "wasm32"))]
        owned!(DomainUser);
        let lua = u.weak_lua().upgrade();
        if let Ok(c) = u.borrow::<LConn>() {
            let LConn { key, id } = *c;
            let live = actor_vm::export_connection(&lua, key, id);
            return Ok(Some(connection(owner_of(&lua), key, id, live)));
        }
        let f: Arc<dyn Fn(&Lua) -> mlua::Result<Value> + Send + Sync> = if let Ok(e) = u.borrow::<LEnum>() {
            let name = e.0.clone();
            Arc::new(move |lua| enum_type_value(lua, &name))
        } else if u.is::<LEnums>() {
            Arc::new(|lua| lua.named_registry_value("rs_actor_enums"))
        } else if let Ok(q) = u.borrow::<LRaycastParams>() {
            let q = q.0.map_filter(&mut pack)?;
            Arc::new(move |lua| Ok(Value::UserData(lua.create_userdata(LRaycastParams(q.map_filter(|x| x.unpack(lua))?))?)))
        } else if let Ok(q) = u.borrow::<LOverlapParams>() {
            let q = q.0.map_filter(&mut pack)?;
            Arc::new(move |lua| Ok(Value::UserData(lua.create_userdata(LOverlapParams(q.map_filter(|x| x.unpack(lua))?))?)))
        } else if let Ok(hit) = u.borrow::<LRaycastResult>() {
            let LRaycastResult { instance, name, position, normal, distance, material } = hit.clone();
            let instance = pack(&instance)?;
            Arc::new(move |lua| Ok(Value::UserData(lua.create_userdata(LRaycastResult {
                instance: instance.unpack(lua)?, name: name.clone(), position, normal, distance, material: material.clone(),
            })?)))
        } else if let Ok(q) = u.borrow::<LCatalogSearchParams>() {
            let props = q.props.iter().map(|(k, v)| Ok((*k, pack(v)?))).collect::<mlua::Result<Vec<_>>>()?;
            Arc::new(move |lua| {
                let props = props.iter().map(|(k, v)| Ok((*k, v.unpack(lua)?))).collect::<mlua::Result<_>>()?;
                Ok(Value::UserData(lua.create_userdata(LCatalogSearchParams { props })?))
            })
        } else if let Ok(k) = u.borrow::<LValueCurveKey>() {
            let (time, interp, value) = (k.time, k.interp.clone(), pack(&k.value)?);
            Arc::new(move |lua| Ok(Value::UserData(lua.create_userdata(LValueCurveKey { time, interp: interp.clone(), value: value.unpack(lua)? })?)))
        } else if let Some((r, name)) = u
            .borrow::<LInstSignal>()
            .ok()
            .map(|s| (s.inst, s.name))
            .or_else(|| u.borrow::<LSignal>().ok().and_then(|s| s.instance_signal()))
        {
            let name = signal_name(&lua, name);
            Arc::new(move |lua| {
                inst_value(lua, r)?;
                signal(lua, r, &name)
            })
        } else if u.is::<domains::gui_input::LObject>() {
            Arc::new(domains::gui_input::LObject::import)
        } else if let Some((class, fields)) = library_params(&lua, u)? {
            // RaycastParams / OverlapParams / CatalogSearchParams of
            // library.luau: made anew in the receiving VM, field by field.
            let fields = pack(&Value::Table(fields))?;
            Arc::new(move |lua| {
                let made: Value = lua.globals().get::<Table>(class)?.get::<mlua::Function>("new")?.call(())?;
                // (The fields were checked when assigned: copied as they are.)
                let data: Option<Table> = lua
                    .named_registry_value::<Table>("rs_params_data")?
                    .raw_get::<Table>(class)?
                    .raw_get(made.clone())?;
                if let (Some(data), Value::Table(fields)) = (data, fields.unpack(lua)?) {
                    for pair in fields.pairs::<Value, Value>() {
                        let (k, v) = pair?;
                        data.raw_set(k, v)?;
                    }
                }
                Ok(made)
            })
        } else {
            return Ok(None);
        };
        Ok(Some(Self(f)))
    }
}

/// A library.luau params object's class and field table (`rs_params_data`).
fn library_params(lua: &Lua, u: &AnyUserData) -> mlua::Result<Option<(&'static str, Table)>> {
    let Ok(all) = lua.named_registry_value::<Table>("rs_params_data") else { return Ok(None) };
    for class in ["RaycastParams", "OverlapParams", "CatalogSearchParams"] {
        let Ok(by_object) = all.raw_get::<Table>(class) else { continue };
        if let Some(fields) = by_object.raw_get::<Option<Table>>(u.clone())? {
            return Ok(Some((class, fields)));
        }
    }
    Ok(None)
}
