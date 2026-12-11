//! SharedTables are handles within a side. Ordinary tables/buffers are
//! copied across Actor messages, not the network remote wire format.
use super::*;

#[derive(Clone)]
pub(crate) enum Payload {
    Plain(Xfer),
    Shared(std::sync::Arc<crate::sharedtable::Shared>),
    Datatype(actor_datatype::Datatype),
    Table(std::sync::Arc<TableGraph>),
}

pub(crate) struct TableGraph(Vec<Vec<(Edge, Edge)>>);
enum Edge { Table(usize), Value(Payload) }

impl TableGraph {
    fn pack(root: &Table, seen: &mut HashSet<usize>) -> mlua::Result<Self> {
        let mut pending = vec![root.clone()];
        let mut indices = HashMap::from([(root.to_pointer() as usize, 0)]);
        let mut nodes = Vec::new();
        while let Some(t) = pending.get(nodes.len()).cloned() {
            let mut edge = |v: &Value| -> mlua::Result<Edge> {
                if let Value::Table(child) = v {
                    let index = indices.entry(child.to_pointer() as usize).or_insert_with(|| {
                        let i = pending.len();
                        pending.push(child.clone());
                        i
                    });
                    Ok(Edge::Table(*index))
                } else {
                    Payload::visit(v, seen).map(Edge::Value)
                }
            };
            let mut entries = Vec::new();
            for pair in t.pairs::<Value, Value>() {
                let (k, v) = pair?;
                entries.push((edge(&k)?, edge(&v)?));
            }
            nodes.push(entries);
        }
        Ok(Self(nodes))
    }
    fn unpack(&self, lua: &Lua) -> mlua::Result<Value> {
        let tables = self.0.iter().map(|_| lua.create_table()).collect::<mlua::Result<Vec<_>>>()?;
        let edge = |e: &Edge| match e {
            Edge::Table(i) => Ok(Value::Table(tables[*i].clone())),
            Edge::Value(v) => v.unpack(lua),
        };
        for (t, items) in tables.iter().zip(&self.0) {
            for (k, v) in items { t.raw_set(edge(k)?, edge(v)?)?; }
        }
        Ok(Value::Table(tables[0].clone()))
    }
}

impl Payload {
    pub fn pack(value: &Value) -> mlua::Result<Self> {
        Self::visit(value, &mut HashSet::new())
    }
    fn visit(value: &Value, seen: &mut HashSet<usize>) -> mlua::Result<Self> {
        if let Value::Table(t) = value {
            return Ok(Self::Table(std::sync::Arc::new(TableGraph::pack(t, seen)?)));
        }
        if let Some(h) = crate::sharedtable::handle(value) { return Ok(Self::Shared(h)); }
        let plain = export(value)?;
        if !matches!(plain, Xfer::Nil) || value.is_nil() { return Ok(Self::Plain(plain)); }
        if let Value::UserData(u) = value {
            let id = u.to_pointer() as usize;
            if seen.len() == 32 || !seen.insert(id) {
                return Err(rt_err("rustudio: cyclic or excessively deep Actor userdata"));
            }
            let datatype = actor_datatype::Datatype::pack(u, |v| Self::visit(v, seen))?;
            seen.remove(&id);
            if let Some(x) = datatype { return Ok(Self::Datatype(x)); }
        }
        Err(rt_err(format!("rustudio: cannot transfer {} between Actor VMs", value.type_name())))
    }
    pub fn unpack(&self, lua: &Lua) -> mlua::Result<Value> {
        match self {
            Self::Plain(Xfer::EnumItem(e)) => enum_value(lua, (**e).clone()),
            Self::Plain(x) => import(lua, x, &Some),
            Self::Shared(h) => Ok(Value::UserData(crate::sharedtable::wrap(lua, h.clone())?)),
            Self::Datatype(x) => x.unpack(lua),
            Self::Table(g) => g.unpack(lua),
        }
    }
}
