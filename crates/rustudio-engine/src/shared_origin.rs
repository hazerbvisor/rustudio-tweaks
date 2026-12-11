//! Preserve the assigning VM's userdata/buffer identity. Only a token and
//! an owned snapshot are in the shared arena; Lua handles stay in app data.
use super::*;
use crate::runtime::actor_value::Payload;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

#[derive(Clone)]
pub(super) struct Origin {
    token: Arc<()>,
    snapshot: Result<Payload, String>,
}

#[derive(Default)]
struct Originals(HashMap<usize, (Weak<()>, Value)>);

pub(super) fn install(lua: &Lua) { lua.set_app_data(Originals::default()); }

pub(crate) fn prune(lua: &Lua) {
    if let Some(mut values) = lua.app_data_mut::<Originals>() {
        values.0.retain(|_, (weak, _)| weak.strong_count() != 0);
    }
}

impl Origin {
    pub fn store(lua: &Lua, v: Value) -> Self {
        let token = Arc::new(());
        let snapshot = Payload::pack(&v).map_err(|e| e.to_string());
        let result = Self { token, snapshot };
        result.remember(lua, v);
        result
    }
    fn remember(&self, lua: &Lua, v: Value) {
        let mut values = lua.app_data_mut::<Originals>().expect("originals installed");
        if values.0.len() == values.0.capacity() {
            values.0.retain(|_, (weak, _)| weak.strong_count() != 0);
        }
        values.0.insert(Arc::as_ptr(&self.token) as usize, (Arc::downgrade(&self.token), v));
    }
    pub fn load(&self, lua: &Lua) -> mlua::Result<Value> {
        if let Some(value) = lua.app_data_ref::<Originals>().and_then(|v|
            v.0.get(&(Arc::as_ptr(&self.token) as usize)).map(|(_, value)| value.clone())) {
            return Ok(value);
        }
        let value = self.snapshot.as_ref().map_err(|s| mlua::Error::runtime(s.clone()))?.unpack(lua)?;
        self.remember(lua, value.clone());
        Ok(value)
    }
}
