//! Native Rust `Instance:QueryDescendants(selector)` implementation.
//!
//! Preserves Roblox's exact query selector grammar, combinator rules, and error
//! messages while avoiding Luau `GetDescendants()` table allocations and
//! per-instance `HasTag()` bridge calls:
//! - Direct-child queries (`> ...`) scan only `this`'s direct children.
//! - Tag-anchored queries inside the DataModel query `TagCache` in O(tagged)
//!   instead of scanning hundreds of thousands of descendants.
//! - General queries walk `WeakDom` `Ref`s directly in Rust with zero Lua
//!   allocations for non-matching nodes and zero per-node `RefCell` borrows on
//!   pure-DOM selectors.

use glam::Vec3;
use mlua::{Lua, MultiValue, ObjectLike, Table, Value};
use rbx_dom_weak::types::{Ref, Tags, Variant};
use rbx_dom_weak::Ustr;
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::doc::{self, Document};

use crate::runtime::*;

const QUERY_DEPTH_LIMIT: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Comb {
    Child,      // >
    Descendant, // >>
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CmpOp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

enum Filter {
    Class(String),
    ClassExact(String),
    Tag(String),
    Name(String),
    HasAttr(String),
    Attr { key: String, op: CmpOp, val: String },
    Prop { key: String, op: CmpOp, val: String },
    Not(Vec<Complex>),
    Has(Vec<Complex>),
    Radius { r: f64, inner: Vec<Complex>, id: usize },
}

struct Step {
    comb: Comb,
    filters: Vec<Filter>,
}

type Complex = Vec<Step>;

struct Parser<'a> {
    src: &'a [u8],
    i: usize,
    next_radius_id: usize,
}

impl<'a> Parser<'a> {
    fn new(raw: &'a [u8]) -> Self {
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        Self { src: &raw[..end], i: 0, next_radius_id: 0 }
    }

    #[inline]
    fn at_end(&self) -> bool {
        self.i >= self.src.len()
    }

    #[inline]
    fn peek(&self, off: usize) -> Option<u8> {
        self.src.get(self.i + off).copied()
    }

    #[inline]
    fn ws(&mut self) {
        while let Some(b) = self.peek(0) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    fn is_ident_byte(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    }

    #[inline]
    fn is_token_byte(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'
    }

    fn ident(&mut self, what: &str) -> Result<String, String> {
        let start = self.i;
        while let Some(b) = self.peek(0) {
            if Self::is_ident_byte(b) {
                self.i += 1;
            } else {
                break;
            }
        }
        if self.i == start {
            return Err(format!("Expected identifier for {what}"));
        }
        Ok(String::from_utf8_lossy(&self.src[start..self.i]).into_owned())
    }

    fn token(&mut self, what: &str) -> Result<String, String> {
        let start = self.i;
        while let Some(b) = self.peek(0) {
            if Self::is_token_byte(b) {
                self.i += 1;
            } else {
                break;
            }
        }
        if self.i == start {
            return Err(format!("Expected {what}"));
        }
        Ok(String::from_utf8_lossy(&self.src[start..self.i]).into_owned())
    }

    fn string_lit(&mut self) -> Result<String, String> {
        let start = self.i;
        while let Some(b) = self.peek(0) {
            if b < 32 || b > 127 || b == b'"' || b == b'\\' {
                break;
            }
            self.i += 1;
        }
        let val = String::from_utf8_lossy(&self.src[start..self.i]).into_owned();
        if self.at_end() {
            return Err("Expected '\"' to complete a string literal".to_string());
        }
        let b = self.src[self.i];
        if b != b'"' {
            let ch = char::from(b);
            return Err(format!("String literal encountered an unsupported character: '{ch}'"));
        }
        self.i += 1;
        Ok(val)
    }

    fn compound(&mut self) -> Result<Vec<Filter>, String> {
        let mut filters = Vec::new();
        while !self.at_end() {
            let ch = self.src[self.i];
            match ch {
                b'.' => {
                    self.i += 1;
                    filters.push(Filter::Tag(self.ident("a tag name")?));
                }
                b'#' => {
                    self.i += 1;
                    filters.push(Filter::Name(self.ident("a name")?));
                }
                b'@' => {
                    self.i += 1;
                    return Err("StyleQuery filters are not allowed".to_string());
                }
                b'[' => {
                    self.i += 1;
                    self.ws();
                    let attr = self.peek(0) == Some(b'$');
                    if attr {
                        self.i += 1;
                    }
                    let key = self.ident(if attr { "an attribute name" } else { "a property name" })?;
                    self.ws();
                    let op = match self.peek(0) {
                        Some(b'<') => {
                            if self.peek(1) == Some(b'=') {
                                self.i += 2;
                                Some(CmpOp::Le)
                            } else {
                                self.i += 1;
                                Some(CmpOp::Lt)
                            }
                        }
                        Some(b'>') => {
                            if self.peek(1) == Some(b'=') {
                                self.i += 2;
                                Some(CmpOp::Ge)
                            } else {
                                self.i += 1;
                                Some(CmpOp::Gt)
                            }
                        }
                        Some(b'=') => {
                            self.i += 1;
                            Some(CmpOp::Eq)
                        }
                        _ if !attr => {
                            return Err("comparison operator expected after property name".to_string());
                        }
                        _ => None,
                    };
                    let val = if op.is_some() {
                        self.ws();
                        if self.peek(0) == Some(b'"') {
                            self.i += 1;
                            Some(self.string_lit()?)
                        } else {
                            Some(self.token(if attr { "an attribute value" } else { "a property value" })?)
                        }
                    } else {
                        None
                    };
                    self.ws();
                    if self.peek(0) != Some(b']') {
                        return Err("Expected ']' to complete a property filter".to_string());
                    }
                    self.i += 1;
                    if attr {
                        match (op, val) {
                            (Some(op), Some(val)) => filters.push(Filter::Attr { key, op, val }),
                            _ => filters.push(Filter::HasAttr(key)),
                        }
                    } else if key == "ClassName" && op == Some(CmpOp::Eq) {
                        filters.push(Filter::ClassExact(val.unwrap_or_default()));
                    } else {
                        filters.push(Filter::Prop {
                            key,
                            op: op.unwrap(),
                            val: val.unwrap_or_default(),
                        });
                    }
                }
                b':' if self.peek(1) != Some(b':') => {
                    self.i += 1;
                    let name = self.ident("a pseudo-class name")?;
                    if name == "not" || name == "has" {
                        self.ws();
                        if self.peek(0) != Some(b'(') {
                            return Err(format!("'(' expected after '{name}'"));
                        }
                        self.i += 1;
                        let inner = self.list(name == "has")?;
                        self.ws();
                        if self.peek(0) != Some(b')') {
                            return Err(format!("Expected ')' to complete a '{name}' filter"));
                        }
                        self.i += 1;
                        if name == "not" {
                            filters.push(Filter::Not(inner));
                        } else {
                            filters.push(Filter::Has(inner));
                        }
                    } else if name == "in-radius" {
                        self.ws();
                        if self.peek(0) != Some(b'(') {
                            return Err("'(' expected after 'in-radius'".to_string());
                        }
                        self.i += 1;
                        self.ws();
                        let rtext = self.token("a radius")?;
                        self.ws();
                        if self.peek(0) != Some(b',') {
                            return Err(
                                "':in-radius' requires a comma after the radius, e.g. :in-radius(20, .SafeZone)"
                                    .to_string(),
                            );
                        }
                        self.i += 1;
                        let inner = self.list(true)?;
                        let r: f64 = rtext
                            .parse()
                            .map_err(|_| format!("Invalid number '{rtext}'"))?;
                        if r < 0.0 {
                            return Err(format!("':in-radius' radius must be non-negative, got '{rtext}'"));
                        }
                        self.ws();
                        if self.peek(0) != Some(b')') {
                            return Err("Expected ')' to complete an 'in-radius' filter".to_string());
                        }
                        self.i += 1;
                        let id = self.next_radius_id;
                        self.next_radius_id += 1;
                        filters.push(Filter::Radius { r, inner, id });
                    } else {
                        return Err(format!("Pseudo-class '{name}' filter is not supported"));
                    }
                }
                b if Self::is_ident_byte(b) => {
                    filters.push(Filter::Class(self.ident("a class name")?));
                }
                _ => break,
            }
            self.ws();
        }
        if filters.is_empty() {
            return Err("Expected at least one filter".to_string());
        }
        Ok(filters)
    }

    fn complex(&mut self, lead: bool) -> Result<Complex, String> {
        self.ws();
        if !lead && !self.at_end() && self.peek(0) == Some(b'>') {
            return Err("Selector cannot start with a combinator here".to_string());
        }
        let mut steps = Vec::new();
        while !self.at_end() {
            let comb = if self.peek(0) == Some(b'>') {
                if self.peek(1) == Some(b'>') {
                    self.i += 2;
                    self.ws();
                    Comb::Descendant
                } else {
                    self.i += 1;
                    self.ws();
                    Comb::Child
                }
            } else if self.peek(0) == Some(b':') && self.peek(1) == Some(b':') {
                return Err("Pseudo-instance selectors are not allowed".to_string());
            } else if !steps.is_empty() {
                break;
            } else {
                Comb::Descendant
            };
            let filters = self.compound()?;
            steps.push(Step { comb, filters });
            self.ws();
        }
        if steps.len() > QUERY_DEPTH_LIMIT {
            return Err(format!("Selector depth limit of {QUERY_DEPTH_LIMIT} reached"));
        }
        if steps.is_empty() {
            return Err("Expected at least one combinator or a filter".to_string());
        }
        Ok(steps)
    }

    fn list(&mut self, lead: bool) -> Result<Vec<Complex>, String> {
        let mut out = vec![self.complex(lead)?];
        self.ws();
        while !self.at_end() && self.peek(0) == Some(b',') {
            self.i += 1;
            out.push(self.complex(lead)?);
            self.ws();
        }
        Ok(out)
    }

    fn parse(mut self) -> Result<Vec<Complex>, String> {
        let top = self.list(true)?;
        if !self.at_end() {
            let ch = char::from(self.src[self.i]);
            return Err(format!("Unexpected trailing character: '{ch}'"));
        }
        Ok(top)
    }
}

fn is_property_member(class: Ustr, key: Ustr) -> bool {
    thread_local! {
        static CACHE: std::cell::RefCell<FxHashMap<(Ustr, Ustr), bool>> = Default::default();
    }
    CACHE.with(|c| {
        let mut m = c.borrow_mut();
        if let Some(&hit) = m.get(&(class, key)) {
            return hit;
        }
        let ok = if crate::runtime::security::rule(class.as_str(), key.as_str())
            .is_some_and(|r| r.not_scriptable)
        {
            false
        } else if let Some(api) = rustudio_core::api::get() {
            api.lookup(class.as_str(), key.as_str())
                .is_some_and(|(_, mem)| mem.kind == rustudio_core::api::Kind::Property)
        } else {
            false
        };
        m.insert((class, key), ok);
        ok
    })
}

fn prop_enum_type(class: Ustr, key: Ustr) -> Option<&'static str> {
    thread_local! {
        static CACHE: std::cell::RefCell<FxHashMap<(Ustr, Ustr), Option<&'static str>>> = Default::default();
    }
    CACHE.with(|c| {
        let mut m = c.borrow_mut();
        if let Some(&hit) = m.get(&(class, key)) {
            return hit;
        }
        let db = doc::db();
        let en = db
            .classes
            .get(class.as_str())
            .and_then(|cls| {
                db.superclasses_iter(cls).find_map(|sup| {
                    match &sup.properties.get(key.as_str())?.data_type {
                        rbx_reflection::DataType::Enum(e) => Some(e.as_ref()),
                        _ => None,
                    }
                })
            })
            .or_else(|| {
                let api = rustudio_core::api::get()?;
                let (_, mem) = api.lookup(class.as_str(), key.as_str())?;
                mem.value_type.as_ref().and_then(|(cat, name)| (cat == "Enum").then_some(name.as_str()))
            });
        m.insert((class, key), en);
        en
    })
}

#[inline]
fn has_tag_native(inst: &rbx_dom_weak::Instance, tag: &str, k_tags: Ustr) -> bool {
    match inst.properties.get(&k_tags) {
        Some(Variant::Tags(t)) => t.iter().any(|x| x == tag),
        Some(Variant::BinaryString(b)) => Tags::decode(b.as_ref()).is_ok_and(|t| t.iter().any(|x| x == tag)),
        _ => false,
    }
}

fn cmp_num(what: &str, key: &str, v: f64, op: CmpOp, text: &str) -> mlua::Result<bool> {
    let x: f64 = text
        .parse()
        .map_err(|_| rt_err(format!("Cannot compare numerical {what} {key} to a value '{text}'")))?;
    Ok(match op {
        CmpOp::Eq => v == x,
        CmpOp::Lt => v < x,
        CmpOp::Le => v <= x,
        CmpOp::Gt => v > x,
        CmpOp::Ge => v >= x,
    })
}

fn variant_type_label(v: &Variant) -> &'static str {
    match v {
        Variant::Bool(_) => "bool",
        Variant::String(_) | Variant::ContentId(_) => "string",
        Variant::Content(_) => "Content",
        Variant::Enum(_) => "enum",
        Variant::Vector2(_) => "Vector2",
        Variant::Vector3(_) => "Vector3",
        Variant::CFrame(_) => "CFrame",
        Variant::Color3(_) | Variant::Color3uint8(_) => "Color3",
        Variant::BrickColor(_) => "BrickColor",
        Variant::UDim(_) => "UDim",
        Variant::UDim2(_) => "UDim2",
        Variant::Rect(_) => "Rect",
        Variant::NumberRange(_) => "NumberRange",
        Variant::NumberSequence(_) => "NumberSequence",
        Variant::ColorSequence(_) => "ColorSequence",
        Variant::Font(_) => "Font",
        Variant::Ref(_) => "Instance",
        _ => "userdata",
    }
}

fn compare_variant(
    what: &str,
    key: &str,
    v: &Variant,
    enum_name: Option<&str>,
    op: CmpOp,
    text: &str,
) -> mlua::Result<bool> {
    match v {
        Variant::Float32(n) => cmp_num(what, key, *n as f64, op, text),
        Variant::Float64(n) => cmp_num(what, key, *n, op, text),
        Variant::Int32(n) => cmp_num(what, key, *n as f64, op, text),
        Variant::Int64(n) => cmp_num(what, key, *n as f64, op, text),
        Variant::Bool(b) => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            if op != CmpOp::Eq {
                return Err(rt_err(format!("{kind} {key} of type bool does not support ordered comparison")));
            }
            Ok(text == if *b { "true" } else { "false" })
        }
        Variant::String(s) => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            if op != CmpOp::Eq {
                return Err(rt_err(format!("{kind} {key} of type string does not support ordered comparison")));
            }
            Ok(s.as_str() == text)
        }
        Variant::ContentId(c) => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            if op != CmpOp::Eq {
                return Err(rt_err(format!("{kind} {key} of type string does not support ordered comparison")));
            }
            Ok(c.as_str() == text)
        }
        Variant::Enum(e) if what == "property" => {
            if op != CmpOp::Eq {
                return Err(rt_err(format!("Property {key} of type enum does not support ordered comparison")));
            }
            let item_name = enum_name.and_then(|en| {
                doc::db()
                    .enums
                    .get(en)?
                    .items
                    .iter()
                    .find(|(_, val)| **val == e.to_u32())
                    .map(|(n, _)| n.as_ref())
            });
            Ok(item_name == Some(text))
        }
        other => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            let t = variant_type_label(other);
            Err(rt_err(format!("{kind} {key} of type {t} is not supported for comparison")))
        }
    }
}

fn compare_lua_val(what: &str, key: &str, v: &Value, op: CmpOp, text: &str) -> mlua::Result<bool> {
    match v {
        Value::Number(n) => cmp_num(what, key, *n, op, text),
        Value::Integer(n) => cmp_num(what, key, *n as f64, op, text),
        Value::Boolean(b) => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            if op != CmpOp::Eq {
                return Err(rt_err(format!("{kind} {key} of type bool does not support ordered comparison")));
            }
            Ok(text == if *b { "true" } else { "false" })
        }
        Value::String(s) => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            if op != CmpOp::Eq {
                return Err(rt_err(format!("{kind} {key} of type string does not support ordered comparison")));
            }
            Ok(s.to_str()? == text)
        }
        Value::UserData(u) if what == "property" => {
            if let Ok(e) = u.borrow::<crate::ltypes::LEnumItem>() {
                if op != CmpOp::Eq {
                    return Err(rt_err(format!("Property {key} of type enum does not support ordered comparison")));
                }
                return Ok(e.name == text);
            }
            let kind = if what == "property" { "Property" } else { "Attribute" };
            let t = crate::runtime::ext::cast_type_name(v);
            Err(rt_err(format!("{kind} {key} of type {t} is not supported for comparison")))
        }
        other => {
            let kind = if what == "property" { "Property" } else { "Attribute" };
            let t = crate::runtime::ext::cast_type_name(other);
            Err(rt_err(format!("{kind} {key} of type {t} is not supported for comparison")))
        }
    }
}

fn position_of(w: &World, r: Ref) -> Option<Vec3> {
    let d = w.d();
    let inst = d.dom.get_by_ref(r)?;
    let cls = inst.class.as_str();
    if doc::is_a(cls, "BasePart") {
        return rustudio_render::scene::xform_of(d, r).map(|x| x.pos);
    }
    if doc::is_a(cls, "Model") {
        return Some(crate::runtime::model_pivot(w, r).pos);
    }
    if doc::is_a(cls, "Attachment") {
        let local = match d.prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Vec3::new(cf.position.x, cf.position.y, cf.position.z),
            _ => Vec3::ZERO,
        };
        let parent = inst.parent();
        if let Some(pxf) = rustudio_render::scene::xform_of(d, parent) {
            return Some(pxf.pos + pxf.rot * local);
        }
        return Some(local);
    }
    None
}

struct EvalCtx<'a> {
    lua: &'a Lua,
    root: Ref,
    k_tags: Ustr,
    k_attrs: Ustr,
    radius_cache: FxHashMap<usize, Vec<Vec3>>,
}

/// Returns the required tag name(s) on the rightmost step of a complex selector.
fn trailing_tags(steps: &[Step]) -> Vec<&str> {
    let Some(last) = steps.last() else { return Vec::new() };
    last.filters
        .iter()
        .filter_map(|f| match f {
            Filter::Tag(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

fn collect_candidates(lua: &Lua, root: Ref, sels: &[Complex]) -> mlua::Result<Vec<Ref>> {
    // 1. Direct-child-only fast path: every selector is a single `>` step.
    let all_direct_child = !sels.is_empty()
        && sels
            .iter()
            .all(|steps| steps.len() == 1 && steps[0].comb == Comb::Child);
    if all_direct_child {
        let w = world(lua)?;
        let d = w.d();
        let skip_hidden = root == d.dom.root_ref() && crate::runtime::security::hides_core_services(lua);
        let mut out = Vec::new();
        if let Some(i) = d.dom.get_by_ref(root) {
            for &c in i.children() {
                if skip_hidden
                    && d.dom
                        .get_by_ref(c)
                        .is_some_and(|ci| crate::runtime::security::is_hidden_service_class(&ci.class))
                {
                    continue;
                }
                out.push(c);
            }
        }
        return Ok(out);
    }

    // 2. TagCache fast path: every complex selector has a `.Tag` on its final step
    //    AND `root` is inside the DataModel (which TagCache tracks incrementally).
    let in_dm = {
        let w = world(lua)?;
        let d = w.d();
        let dm = d.dom.root_ref();
        root == dm || d.is_ancestor(dm, root)
    };
    let all_tagged = in_dm && !sels.is_empty() && sels.iter().all(|s| !trailing_tags(s).is_empty());
    if all_tagged {
        let mut out = Vec::new();
        let mut seen: Option<FxHashSet<Ref>> = (sels.len() > 1).then(FxHashSet::default);
        let skip_hidden = {
            let w = world(lua)?;
            root == w.d().dom.root_ref() && crate::runtime::security::hides_core_services(lua)
        };
        for steps in sels {
            let tags = trailing_tags(steps);
            let mut best: Option<Vec<Ref>> = None;
            for t in tags {
                let refs = crate::runtime::ext::tagged(lua, t)?;
                if best.as_ref().is_none_or(|b| refs.len() < b.len()) {
                    best = Some(refs);
                    if best.as_ref().is_some_and(Vec::is_empty) {
                        break;
                    }
                }
            }
            let Some(refs) = best else { continue };
            let w = world(lua)?;
            let d = w.d();
            let dm = d.dom.root_ref();
            for r in refs {
                if r == root || !d.is_ancestor(root, r) {
                    continue;
                }
                if skip_hidden {
                    let mut cur = r;
                    let mut hidden = false;
                    while let Some(ci) = d.dom.get_by_ref(cur) {
                        if ci.parent() == dm {
                            hidden = crate::runtime::security::is_hidden_service_class(&ci.class);
                            break;
                        }
                        if ci.parent().is_none() {
                            break;
                        }
                        cur = ci.parent();
                    }
                    if hidden {
                        continue;
                    }
                }
                if let Some(s) = seen.as_mut() {
                    if !s.insert(r) {
                        continue;
                    }
                }
                out.push(r);
            }
        }
        return Ok(out);
    }

    // 3. General fast path: native pre-order DFS over WeakDom Refs (zero Lua allocations).
    let w = world(lua)?;
    let d = w.d();
    let skip_hidden = root == d.dom.root_ref() && crate::runtime::security::hides_core_services(lua);
    let mut stack = Vec::with_capacity(64);
    let mut out = Vec::new();
    if let Some(i) = d.dom.get_by_ref(root) {
        for &c in i.children().iter().rev() {
            if skip_hidden
                && d.dom
                    .get_by_ref(c)
                    .is_some_and(|ci| crate::runtime::security::is_hidden_service_class(&ci.class))
            {
                continue;
            }
            stack.push(c);
        }
    }
    while let Some(r) = stack.pop() {
        out.push(r);
        if let Some(i) = d.dom.get_by_ref(r) {
            for &c in i.children().iter().rev() {
                stack.push(c);
            }
        }
    }
    Ok(out)
}

fn needs_lua_eval(sels: &[Complex]) -> bool {
    fn filter_needs(f: &Filter) -> bool {
        match f {
            Filter::Prop { .. } | Filter::Radius { .. } => true,
            Filter::Not(inner) | Filter::Has(inner) => needs_lua_eval(inner),
            _ => false,
        }
    }
    sels.iter()
        .any(|steps| steps.iter().any(|s| s.filters.iter().any(filter_needs)))
}

fn match_filter_doc(
    d: &Document,
    r: Ref,
    f: &Filter,
    scope_root: Ref,
    k_tags: Ustr,
    k_attrs: Ustr,
) -> mlua::Result<bool> {
    let Some(inst) = d.dom.get_by_ref(r) else { return Ok(false) };
    match f {
        Filter::Class(cls) => Ok(doc::is_a(inst.class.as_str(), cls)),
        Filter::ClassExact(cls) => Ok(inst.class.as_str() == cls),
        Filter::Tag(tag) => Ok(has_tag_native(inst, tag, k_tags)),
        Filter::Name(name) => Ok(inst.name == *name),
        Filter::HasAttr(key) => Ok(match inst.properties.get(&k_attrs) {
            Some(Variant::Attributes(a)) => a.get(key.as_str()).is_some(),
            _ => false,
        }),
        Filter::Attr { key, op, val } => {
            let Some(Variant::Attributes(a)) = inst.properties.get(&k_attrs) else {
                return Ok(false);
            };
            let Some(v) = a.get(key.as_str()) else { return Ok(false) };
            compare_variant("attribute", key, v, None, *op, val)
        }
        Filter::Not(inner) => Ok(!match_any_doc(d, r, inner, scope_root, k_tags, k_attrs)?),
        Filter::Has(inner) => {
            let mut stack = Vec::new();
            for &c in inst.children().iter().rev() {
                stack.push(c);
            }
            while let Some(dr) = stack.pop() {
                if match_any_doc(d, dr, inner, r, k_tags, k_attrs)? {
                    return Ok(true);
                }
                if let Some(di) = d.dom.get_by_ref(dr) {
                    for &c in di.children().iter().rev() {
                        stack.push(c);
                    }
                }
            }
            Ok(false)
        }
        Filter::Prop { .. } | Filter::Radius { .. } => unreachable!(),
    }
}

fn match_steps_doc(
    d: &Document,
    r: Ref,
    steps: &[Step],
    k: usize,
    scope_root: Ref,
    k_tags: Ustr,
    k_attrs: Ustr,
) -> mlua::Result<bool> {
    let step = &steps[k];
    for f in &step.filters {
        if !match_filter_doc(d, r, f, scope_root, k_tags, k_attrs)? {
            return Ok(false);
        }
    }
    let parent = d.dom.get_by_ref(r).map_or(Ref::none(), |i| i.parent());
    if k == 0 {
        return Ok(step.comb == Comb::Descendant || parent == scope_root);
    }
    if step.comb == Comb::Child {
        return Ok(parent.is_some()
            && parent != scope_root
            && match_steps_doc(d, parent, steps, k - 1, scope_root, k_tags, k_attrs)?);
    }
    let mut p = parent;
    while p.is_some() && p != scope_root {
        if match_steps_doc(d, p, steps, k - 1, scope_root, k_tags, k_attrs)? {
            return Ok(true);
        }
        p = d.dom.get_by_ref(p).map_or(Ref::none(), |i| i.parent());
    }
    Ok(false)
}

fn match_any_doc(
    d: &Document,
    r: Ref,
    sels: &[Complex],
    scope_root: Ref,
    k_tags: Ustr,
    k_attrs: Ustr,
) -> mlua::Result<bool> {
    for steps in sels {
        if match_steps_doc(d, r, steps, steps.len() - 1, scope_root, k_tags, k_attrs)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn match_filter(ctx: &mut EvalCtx<'_>, r: Ref, f: &Filter, scope_root: Ref) -> mlua::Result<bool> {
    match f {
        Filter::Class(cls) => {
            let w = world(ctx.lua)?;
            Ok(w.d().class_of(r).is_some_and(|c| doc::is_a(c.as_str(), cls)))
        }
        Filter::ClassExact(cls) => {
            let w = world(ctx.lua)?;
            Ok(w.d().class_of(r).is_some_and(|c| c.as_str() == cls))
        }
        Filter::Tag(tag) => {
            let w = world(ctx.lua)?;
            Ok(w.d()
                .dom
                .get_by_ref(r)
                .is_some_and(|i| has_tag_native(i, tag, ctx.k_tags)))
        }
        Filter::Name(name) => {
            let w = world(ctx.lua)?;
            Ok(w.d().dom.get_by_ref(r).is_some_and(|i| i.name == *name))
        }
        Filter::HasAttr(key) => {
            let w = world(ctx.lua)?;
            Ok(w.d()
                .dom
                .get_by_ref(r)
                .and_then(|i| match i.properties.get(&ctx.k_attrs) {
                    Some(Variant::Attributes(a)) => a.get(key.as_str()),
                    _ => None,
                })
                .is_some())
        }
        Filter::Attr { key, op, val } => {
            let attr_v = {
                let w = world(ctx.lua)?;
                w.d()
                    .dom
                    .get_by_ref(r)
                    .and_then(|i| match i.properties.get(&ctx.k_attrs) {
                        Some(Variant::Attributes(a)) => a.get(key.as_str()).cloned(),
                        _ => None,
                    })
            };
            let Some(v) = attr_v else { return Ok(false) };
            compare_variant("attribute", key, &v, None, *op, val)
        }
        Filter::Prop { key, op, val } => {
            let (native_val, enum_ty) = {
                let w = world(ctx.lua)?;
                let d = w.d();
                let Some(inst) = d.dom.get_by_ref(r) else { return Ok(false) };
                let cls = inst.class;
                let k_u = rbx_dom_weak::ustr(key);
                if !is_property_member(cls, k_u) {
                    return Ok(false);
                }
                if key == "Name" {
                    (Some(Variant::String(inst.name.clone())), None)
                } else if key == "ClassName" {
                    (Some(Variant::String(cls.to_string())), None)
                } else {
                    let en = prop_enum_type(cls, k_u);
                    (d.prop_key(r, k_u), en)
                }
            };
            if let Some(v) = native_val {
                return compare_variant("property", key, &v, enum_ty, *op, val);
            }
            let iv = inst_value(ctx.lua, r)?;
            let Value::UserData(ud) = iv else { return Ok(false) };
            let Ok(v) = ud.get::<Value>(key.as_str()) else { return Ok(false) };
            compare_lua_val("property", key, &v, *op, val)
        }
        Filter::Not(inner) => Ok(!match_any(ctx, r, inner, scope_root)?),
        Filter::Has(inner) => {
            let mut stack = Vec::new();
            {
                let w = world(ctx.lua)?;
                if let Some(i) = w.d().dom.get_by_ref(r) {
                    for &c in i.children().iter().rev() {
                        stack.push(c);
                    }
                }
            }
            while let Some(dr) = stack.pop() {
                if match_any(ctx, dr, inner, r)? {
                    return Ok(true);
                }
                let w = world(ctx.lua)?;
                if let Some(i) = w.d().dom.get_by_ref(dr) {
                    for &c in i.children().iter().rev() {
                        stack.push(c);
                    }
                }
            }
            Ok(false)
        }
        Filter::Radius { r: radius, inner, id } => {
            let p = {
                let w = world(ctx.lua)?;
                position_of(&w, r)
            };
            let Some(p) = p else { return Ok(false) };
            if !ctx.radius_cache.contains_key(id) {
                let cands = collect_candidates(ctx.lua, ctx.root, inner)?;
                let mut near = Vec::new();
                for cand in cands {
                    if match_any(ctx, cand, inner, ctx.root)? {
                        let w = world(ctx.lua)?;
                        if let Some(dp) = position_of(&w, cand) {
                            near.push(dp);
                        }
                    }
                }
                ctx.radius_cache.insert(*id, near);
            }
            let r2 = (*radius as f32) * (*radius as f32);
            let near = &ctx.radius_cache[id];
            Ok(near
                .iter()
                .any(|&q| (q - p).length_squared() <= r2 + 1e-6 && (q - p).length() as f64 <= *radius))
        }
    }
}

fn match_steps(ctx: &mut EvalCtx<'_>, r: Ref, steps: &[Step], k: usize, scope_root: Ref) -> mlua::Result<bool> {
    let step = &steps[k];
    for f in &step.filters {
        if !match_filter(ctx, r, f, scope_root)? {
            return Ok(false);
        }
    }
    let parent = {
        let w = world(ctx.lua)?;
        w.d().dom.get_by_ref(r).map_or(Ref::none(), |i| i.parent())
    };
    if k == 0 {
        return Ok(step.comb == Comb::Descendant || parent == scope_root);
    }
    if step.comb == Comb::Child {
        return Ok(parent.is_some() && parent != scope_root && match_steps(ctx, parent, steps, k - 1, scope_root)?);
    }
    let mut p = parent;
    while p.is_some() && p != scope_root {
        if match_steps(ctx, p, steps, k - 1, scope_root)? {
            return Ok(true);
        }
        let w = world(ctx.lua)?;
        p = w.d().dom.get_by_ref(p).map_or(Ref::none(), |i| i.parent());
    }
    Ok(false)
}

fn match_any(ctx: &mut EvalCtx<'_>, r: Ref, sels: &[Complex], scope_root: Ref) -> mlua::Result<bool> {
    for steps in sels {
        if match_steps(ctx, r, steps, steps.len() - 1, scope_root)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn query_descendants(lua: &Lua, this: Ref, args: &MultiValue) -> mlua::Result<Table> {
    let mut it = args.iter();
    let _self = it.next();
    let Some(sel_val) = it.next() else {
        return Err(rt_err("missing argument #2 (string expected)"));
    };
    let sel_bytes: Vec<u8> = match sel_val {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Number(n) => n.to_string().into_bytes(),
        Value::Integer(n) => n.to_string().into_bytes(),
        other => {
            let ty = crate::runtime::ext::cast_type_name(other);
            return Err(rt_err(format!("invalid argument #2 (string expected, got {ty})")));
        }
    };
    let sels = match Parser::new(&sel_bytes).parse() {
        Ok(s) => s,
        Err(msg) => {
            let shown = String::from_utf8_lossy(&sel_bytes);
            eprintln!("rustudio: QueryDescendants({shown:?}): {msg}");
            return Err(rt_err(msg));
        }
    };
    let cands = collect_candidates(lua, this, &sels)?;
    let k_tags = rbx_dom_weak::ustr("Tags");
    let k_attrs = rbx_dom_weak::ustr("Attributes");
    let mut matched = Vec::new();
    if !needs_lua_eval(&sels) {
        let w = world(lua)?;
        let d = w.d();
        for r in cands {
            if match_any_doc(d, r, &sels, this, k_tags, k_attrs)? {
                matched.push(r);
            }
        }
    } else {
        let mut ctx = EvalCtx {
            lua,
            root: this,
            k_tags,
            k_attrs,
            radius_cache: FxHashMap::default(),
        };
        for r in cands {
            if match_any(&mut ctx, r, &sels, this)? {
                matched.push(r);
            }
        }
    }
    list(lua, matched)
}
