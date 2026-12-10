//! Native Rust StyleSheet selector parser and matcher for `gui_input.rs`.
//!
//! Uses `gui_style_selector.rs` (adapted from `roblox-engine-emulator`) for
//! exact Roblox selector grammar, nested-rule composition, `SelectorError`
//! diagnostics, `@Query` filters, and named pseudo-instances (`::UIStroke#Name`).

#[path = "gui_style_selector.rs"]
pub(crate) mod selector;

use std::cell::RefCell;
use std::rc::Rc;

use mlua::{Lua, Table, Value};
use rbx_dom_weak::types::{Ref, Tags, Variant};
use rbx_dom_weak::{ustr, Ustr};
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::doc::{self, Document};

use crate::runtime::*;
use selector::{Combinator, ParsedSelector, Segment};

thread_local! {
    static SELECTOR_CACHE: RefCell<FxHashMap<String, Rc<ParsedSelector>>> = RefCell::new(FxHashMap::default());
}

fn cached_parse(s: &str) -> Rc<ParsedSelector> {
    SELECTOR_CACHE.with(|c| {
        if let Some(parsed) = c.borrow().get(s) {
            return parsed.clone();
        }
        let parsed = Rc::new(selector::parse(s));
        c.borrow_mut().insert(s.to_string(), parsed.clone());
        parsed
    })
}

pub(crate) fn skip_non_ui_class(cls: &str) -> bool {
    matches!(
        cls,
        "CorePackages" | "ModuleScript" | "LocalScript" | "Script" | "LocalizationTable"
    )
}

struct StyleNode {
    r: Ref,
    class: Ustr,
    name: Ustr,
    parent: Ref,
    tags: Vec<Ustr>,
}

struct RootIndex<'a> {
    d: &'a Document,
    root: Ref,
    nodes: Vec<StyleNode>,
    ref_to_idx: FxHashMap<Ref, usize>,
    by_name: FxHashMap<Ustr, Vec<usize>>,
    by_tag: FxHashMap<Ustr, Vec<usize>>,
    by_class: FxHashMap<Ustr, Vec<usize>>,
    class_cands: FxHashMap<Ustr, Vec<usize>>,
    isa_cache: FxHashMap<(Ustr, Ustr), bool>,
    hovered: FxHashSet<Ref>,
    pressed: Option<Ref>,
    active_queries: FxHashMap<Ref, Vec<Ustr>>,
}

impl<'a> RootIndex<'a> {
    fn build(
        d: &'a Document,
        root: Ref,
        tops: &[Ref],
        hovered: FxHashSet<Ref>,
        pressed: Option<Ref>,
        active_queries: FxHashMap<Ref, Vec<Ustr>>,
    ) -> Self {
        let mut nodes = Vec::new();
        let mut ref_to_idx = FxHashMap::default();
        let mut by_name: FxHashMap<Ustr, Vec<usize>> = FxHashMap::default();
        let mut by_tag: FxHashMap<Ustr, Vec<usize>> = FxHashMap::default();
        let mut by_class: FxHashMap<Ustr, Vec<usize>> = FxHashMap::default();
        let mut isa_cache: FxHashMap<(Ustr, Ustr), bool> = FxHashMap::default();
        let k_tags = ustr("Tags");
        let k_gui = ustr("GuiBase2d");
        let k_ui = ustr("UIBase");

        let mut stack: Vec<Ref> = tops.iter().rev().copied().collect();
        while let Some(r) = stack.pop() {
            let Some(inst) = d.dom.get_by_ref(r) else { continue };
            let cls = inst.class;
            if skip_non_ui_class(cls.as_str()) {
                continue;
            }
            let is_styleable = *isa_cache
                .entry((cls, k_gui))
                .or_insert_with(|| doc::is_a(cls.as_str(), "GuiBase2d"))
                || *isa_cache
                    .entry((cls, k_ui))
                    .or_insert_with(|| doc::is_a(cls.as_str(), "UIBase"));
            if is_styleable {
                let idx = nodes.len();
                let name = ustr(&inst.name);
                let tags: Vec<Ustr> = match inst.properties.get(&k_tags) {
                    Some(Variant::Tags(t)) => t.iter().map(ustr).collect(),
                    Some(Variant::BinaryString(b)) => Tags::decode(b.as_ref())
                        .map(|t| t.iter().map(ustr).collect())
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                by_name.entry(name).or_default().push(idx);
                by_class.entry(cls).or_default().push(idx);
                for &t in &tags {
                    by_tag.entry(t).or_default().push(idx);
                }
                ref_to_idx.insert(r, idx);
                nodes.push(StyleNode { r, class: cls, name, parent: inst.parent(), tags });
            }
            for &child in inst.children().iter().rev() {
                stack.push(child);
            }
        }
        Self {
            d,
            root,
            nodes,
            ref_to_idx,
            by_name,
            by_tag,
            by_class,
            class_cands: FxHashMap::default(),
            isa_cache,
            hovered,
            pressed,
            active_queries,
        }
    }

    fn is_a(&mut self, cls: Ustr, target: Ustr) -> bool {
        if cls == target {
            return true;
        }
        *self
            .isa_cache
            .entry((cls, target))
            .or_insert_with(|| doc::is_a(cls.as_str(), target.as_str()))
    }

    fn parent_of(&self, r: Ref) -> Ref {
        if let Some(&idx) = self.ref_to_idx.get(&r) {
            self.nodes[idx].parent
        } else {
            self.d.dom.get_by_ref(r).map_or(Ref::none(), |i| i.parent())
        }
    }

    fn within(&self, r: Ref) -> bool {
        if r == self.root || self.ref_to_idx.contains_key(&r) {
            return true;
        }
        r.is_some() && self.d.is_ancestor(self.root, r)
    }

    fn gui_state_bit(&self, r: Ref) -> u8 {
        // Idle=0, Hover=1, Press=2, NonInteractable=3
        if matches!(self.d.prop(r, "Interactable"), Some(Variant::Bool(false))) {
            return 1 << 3;
        }
        if self.pressed == Some(r) {
            return 1 << 2;
        }
        if self.hovered.contains(&r) {
            return 1 << 1;
        }
        1 << 0
    }

    fn segment_matches(&mut self, seg: &Segment, r: Ref) -> bool {
        let idx = self.ref_to_idx.get(&r).copied();
        let (cls, name) = match idx {
            Some(i) => (self.nodes[i].class, self.nodes[i].name),
            None => {
                let Some(inst) = self.d.dom.get_by_ref(r) else { return false };
                (inst.class, ustr(&inst.name))
            }
        };
        if let Some(target_cls) = seg.class {
            if !self.is_a(cls, target_cls) {
                return false;
            }
        }
        if let Some(target_name) = seg.name {
            if name != target_name {
                return false;
            }
        }
        if !seg.tags.is_empty() {
            match idx {
                Some(i) => {
                    let ntags = &self.nodes[i].tags;
                    if ntags.is_empty() {
                        return false;
                    }
                    for t in &seg.tags {
                        if !ntags.contains(t) {
                            return false;
                        }
                    }
                }
                None => {
                    let Some(inst) = self.d.dom.get_by_ref(r) else { return false };
                    let k_tags = ustr("Tags");
                    let has = |t: Ustr| match inst.properties.get(&k_tags) {
                        Some(Variant::Tags(ts)) => ts.iter().any(|x| x == t.as_str()),
                        Some(Variant::BinaryString(b)) => {
                            Tags::decode(b.as_ref()).is_ok_and(|ts| ts.iter().any(|x| x == t.as_str()))
                        }
                        _ => false,
                    };
                    for &t in &seg.tags {
                        if !has(t) {
                            return false;
                        }
                    }
                }
            }
        }
        if seg.states != 0 {
            let k_gui_obj = ustr("GuiObject");
            if !self.is_a(cls, k_gui_obj) {
                return false;
            }
            if seg.states != self.gui_state_bit(r) {
                return false;
            }
        }
        if !seg.queries.is_empty() {
            let Some(active) = self.active_queries.get(&r) else {
                return false;
            };
            for q in &seg.queries {
                if !active.contains(q) {
                    return false;
                }
            }
        }
        true
    }

    fn segments_match(&mut self, segs: &[Segment], r: Ref) -> bool {
        fn from(this: &mut RootIndex<'_>, segs: &[Segment], i: usize, node: Ref) -> bool {
            let c = &segs[i];
            if !this.segment_matches(c, node) {
                return false;
            }
            if i == 0 {
                return match c.combinator {
                    Combinator::Child => node == this.root || this.parent_of(node) == this.root,
                    Combinator::Descendant | Combinator::Pseudo => this.within(node),
                };
            }
            if node == this.root {
                return false;
            }
            let mut p = this.parent_of(node);
            if c.combinator == Combinator::Child {
                return p.is_some() && this.within(p) && from(this, segs, i - 1, p);
            }
            while p.is_some() && this.within(p) {
                if from(this, segs, i - 1, p) {
                    return true;
                }
                if p == this.root {
                    break;
                }
                p = this.parent_of(p);
            }
            false
        }
        !segs.is_empty() && from(self, segs, segs.len() - 1, r)
    }

    fn candidates_for(&mut self, seg: &Segment) -> Option<Result<Vec<usize>, ()>> {
        if let Some(name) = seg.name {
            return self.by_name.get(&name).map(|v| Ok(v.clone()));
        }
        if !seg.tags.is_empty() {
            let mut best: Option<&Vec<usize>> = None;
            for t in &seg.tags {
                let list = self.by_tag.get(t)?;
                if best.is_none_or(|b| list.len() < b.len()) {
                    best = Some(list);
                }
            }
            return best.map(|v| Ok(v.clone()));
        }
        if let Some(cls) = seg.class {
            if let Some(cached) = self.class_cands.get(&cls) {
                return if cached.is_empty() { None } else { Some(Ok(cached.clone())) };
            }
            let classes: Vec<Ustr> = self.by_class.keys().copied().collect();
            let mut out = Vec::new();
            for c in classes {
                if self.is_a(c, cls) {
                    if let Some(list) = self.by_class.get(&c) {
                        out.extend_from_slice(list);
                    }
                }
            }
            let empty = out.is_empty();
            self.class_cands.insert(cls, out.clone());
            return if empty { None } else { Some(Ok(out)) };
        }
        if self.nodes.is_empty() {
            None
        } else {
            Some(Err(()))
        }
    }
}

struct RuleSpec {
    composed: ParsedSelector,
    active: bool,
    emit: bool,
}

fn read_specs(rules_tbl: &Table) -> mlua::Result<Vec<RuleSpec>> {
    let rule_count = rules_tbl.raw_len();
    let mut specs: Vec<RuleSpec> = Vec::with_capacity(rule_count);
    for i in 1..=rule_count {
        let rt: Table = rules_tbl.raw_get(i)?;
        let sel: Option<mlua::LuaString> = rt.raw_get("sel").unwrap_or(None);
        let own = match &sel {
            Some(s) => cached_parse(&s.to_str()?),
            None => cached_parse(""),
        };
        let parent_1: Option<usize> = rt.raw_get("parent").ok();
        let composed = match parent_1.and_then(|p| p.checked_sub(1)).and_then(|pi| specs.get(pi)) {
            Some(parent_spec) => selector::compose(&parent_spec.composed, &own),
            None => (*own).clone(),
        };
        specs.push(RuleSpec {
            composed,
            active: rt.raw_get("active").unwrap_or(true),
            emit: rt.raw_get("emit").unwrap_or(false),
        });
    }
    Ok(specs)
}

/// Pseudo-element key: `"UICorner"` (unnamed) or `"UIStroke#B"` (named).
fn pseudo_key(cls: Ustr, name: Option<Ustr>) -> Ustr {
    match name {
        Some(n) => ustr(&format!("{cls}#{n}")),
        None => cls,
    }
}

/// Pseudo-element hosts: host → `(pseudo_key, rules, ascending)`.
type Pseudos = FxHashMap<Ref, Vec<(Ustr, Vec<u32>)>>;

fn match_into(
    idx: &mut RootIndex<'_>,
    specs: &[RuleSpec],
    nodes: &mut FxHashMap<Ref, Vec<u32>>,
    pseudo: &mut Pseudos,
) {
    let k_gui_base = ustr("GuiBase2d");
    let mut hits: Vec<Ref> = Vec::new();
    let mut phits: Vec<(Ref, Ustr)> = Vec::new();
    for (ri, spec) in specs.iter().enumerate() {
        if !spec.active || !spec.composed.valid {
            continue;
        }
        hits.clear();
        phits.clear();
        let mut hit_set: FxHashSet<Ref> = FxHashSet::default();
        for group in &spec.composed.groups {
            let Some(last) = group.segments.last() else { continue };
            if last.combinator == Combinator::Pseudo {
                let Some(pcls) = last.class else { continue };
                let pkey = pseudo_key(pcls, last.name);
                if group.segments.len() == 1 {
                    // Lone `::Class` (or `> ::Class` / `>> ::Class`) applies to every
                    // GuiBase2d in scope that accepts `pcls`.
                    for ni in 0..idx.nodes.len() {
                        let (r, cls) = (idx.nodes[ni].r, idx.nodes[ni].class);
                        if idx.is_a(cls, k_gui_base) && selector::pseudo_takes(cls.as_str(), pcls.as_str()) {
                            phits.push((r, pkey));
                        }
                    }
                } else {
                    let prefix = &group.segments[..group.segments.len() - 1];
                    let list = match idx.candidates_for(prefix.last().unwrap()) {
                        None => continue,
                        Some(Ok(list)) => list,
                        Some(Err(())) => (0..idx.nodes.len()).collect(),
                    };
                    for ni in list {
                        let (r, cls) = (idx.nodes[ni].r, idx.nodes[ni].class);
                        if idx.is_a(cls, k_gui_base)
                            && selector::pseudo_takes(cls.as_str(), pcls.as_str())
                            && idx.segments_match(prefix, r)
                        {
                            phits.push((r, pkey));
                        }
                    }
                }
            } else {
                let list = match idx.candidates_for(last) {
                    None => continue,
                    Some(Ok(list)) => list,
                    Some(Err(())) => (0..idx.nodes.len()).collect(),
                };
                for ni in list {
                    let r = idx.nodes[ni].r;
                    if !hit_set.contains(&r) && idx.segments_match(&group.segments, r) {
                        hit_set.insert(r);
                        hits.push(r);
                    }
                }
            }
        }
        let ri = ri as u32;
        for &r in &hits {
            nodes.entry(r).or_default().push(ri);
        }
        for &(host, key) in &phits {
            let list = pseudo.entry(host).or_default();
            match list.iter_mut().find(|e| e.0 == key) {
                Some(e) if e.1.last() == Some(&ri) => {}
                Some(e) => e.1.push(ri),
                None => list.push((key, vec![ri])),
            }
        }
    }
}

fn within_root(d: &Document, root: Ref, r: Ref, memo: &mut FxHashMap<Ref, bool>) -> bool {
    let mut path = Vec::new();
    let mut cur = r;
    let found = loop {
        if cur == root {
            break true;
        }
        if let Some(&v) = memo.get(&cur) {
            break v;
        }
        let Some(inst) = d.dom.get_by_ref(cur) else { break false };
        path.push(cur);
        cur = inst.parent();
        if cur.is_none() {
            break false;
        }
    };
    for p in path {
        memo.insert(p, found);
    }
    found
}

#[derive(Default)]
pub(crate) struct LinkMatch {
    root: Option<Ref>,
    specs: Vec<RuleSpec>,
    need_hover: bool,
    need_queries: bool,
    nodes: FxHashMap<Ref, Vec<u32>>,
    pseudo: Pseudos,
    hovered: FxHashSet<Ref>,
    pressed: Option<Ref>,
    active_queries: FxHashMap<Ref, Vec<Ustr>>,
}

impl mlua::UserData for LinkMatch {}

pub(crate) fn new_link_match(lua: &Lua) -> mlua::Result<mlua::AnyUserData> {
    lua.create_userdata(LinkMatch::default())
}

fn read_active_queries(val: &Value) -> FxHashMap<Ref, Vec<Ustr>> {
    let mut map: FxHashMap<Ref, Vec<Ustr>> = FxHashMap::default();
    let Value::Table(tbl) = val else { return map };
    for pair in tbl.pairs::<Value, Value>().flatten() {
        let (k, v) = pair;
        let Some(host) = opt_inst(&k) else { continue };
        if let Value::Table(names) = v {
            let mut list = Vec::new();
            for np in names.pairs::<Value, Value>().flatten() {
                if let (Value::String(s), Value::Boolean(true)) = np {
                    if let Ok(text) = s.to_str() {
                        list.push(ustr(&text));
                    }
                }
            }
            if !list.is_empty() {
                list.sort();
                map.insert(host, list);
            }
        }
    }
    map
}

pub(crate) fn match_update(
    lua: &Lua,
    state: mlua::AnyUserData,
    root_val: Value,
    rules_tbl: Table,
    _focused_list: Vec<Value>,
    tops: Value,
    active_queries_val: Value,
) -> mlua::Result<(Table, Table, Table, Table, Table, bool)> {
    let out = || lua.create_table();
    let (ch_inst, ch_rules, ph_host, ph_cls, ph_rules) = (out()?, out()?, out()?, out()?, out()?);
    let Some(root) = opt_inst(&root_val) else {
        return Ok((ch_inst, ch_rules, ph_host, ph_cls, ph_rules, false));
    };
    let mut st = state.borrow_mut::<LinkMatch>()?;
    let st = &mut *st;
    let active_queries = read_active_queries(&active_queries_val);
    let queries_changed = st.need_queries && st.active_queries != active_queries;
    let full = st.root != Some(root) || queries_changed;
    let (hovered, pressed) = {
        let sh = crate::gui::share();
        (sh.hovered.iter().copied().collect::<FxHashSet<_>>(), sh.pressed)
    };
    let mut tops: Vec<Ref> = match &tops {
        Value::Table(t) => t
            .sequence_values::<Value>()
            .filter_map(|v| v.ok().as_ref().and_then(opt_inst))
            .collect(),
        _ => Vec::new(),
    };
    if !full && st.need_hover {
        tops.extend(st.hovered.symmetric_difference(&hovered).copied());
        if st.pressed != pressed {
            tops.extend(st.pressed.into_iter().chain(pressed));
        }
    }
    if !full && tops.is_empty() {
        st.hovered = hovered;
        st.pressed = pressed;
        st.active_queries = active_queries;
        return Ok((ch_inst, ch_rules, ph_host, ph_cls, ph_rules, st.need_hover));
    }
    let _scope = rustudio_core::bench::scope("input_style_match_native");
    if st.root != Some(root) {
        st.specs = read_specs(&rules_tbl)?;
        st.need_hover = st.specs.iter().any(|s| {
            s.active
                && s.composed.valid
                && s.composed.groups.iter().any(|g| g.segments.iter().any(|seg| seg.states != 0))
        });
        st.need_queries = st.specs.iter().any(|s| {
            s.active
                && s.composed.valid
                && s.composed.groups.iter().any(|g| g.segments.iter().any(|seg| !seg.queries.is_empty()))
        });
    }
    let mut old_nodes: FxHashMap<Ref, Vec<u32>> = FxHashMap::default();
    let mut old_pseudo: Pseudos = FxHashMap::default();
    {
        let w = world(lua)?;
        let d = w.d();
        if full {
            old_nodes = std::mem::take(&mut st.nodes);
            old_pseudo = std::mem::take(&mut st.pseudo);
            let mut idx = RootIndex::build(d, root, &[root], hovered.clone(), pressed, active_queries.clone());
            match_into(&mut idx, &st.specs, &mut st.nodes, &mut st.pseudo);
        } else {
            let LinkMatch { nodes, pseudo, specs, .. } = &mut *st;
            let mut memo: FxHashMap<Ref, bool> = FxHashMap::default();
            let gone: Vec<Ref> = nodes
                .keys()
                .chain(pseudo.keys())
                .copied()
                .filter(|&r| !within_root(d, root, r, &mut memo))
                .collect();
            let mut drop_node = |r: Ref, old_nodes: &mut FxHashMap<Ref, Vec<u32>>, old_pseudo: &mut Pseudos| {
                let rules = nodes.remove(&r).unwrap_or_default();
                old_nodes.entry(r).or_insert(rules);
                let was = pseudo.remove(&r).unwrap_or_default();
                old_pseudo.entry(r).or_insert(was);
            };
            for r in gone {
                drop_node(r, &mut old_nodes, &mut old_pseudo);
            }
            tops.retain(|&t| within_root(d, root, t, &mut memo));
            let mut set: FxHashSet<Ref> = FxHashSet::default();
            tops.retain(|&t| set.insert(t));
            tops.retain(|&t| {
                let mut p = t;
                while p != root {
                    p = d.dom.get_by_ref(p).map_or(Ref::none(), |i| i.parent());
                    if p.is_none() {
                        break;
                    }
                    if set.contains(&p) {
                        return false;
                    }
                }
                true
            });
            if !tops.is_empty() {
                let mut idx = RootIndex::build(d, root, &tops, hovered.clone(), pressed, active_queries.clone());
                for n in &idx.nodes {
                    drop_node(n.r, &mut old_nodes, &mut old_pseudo);
                }
                drop(drop_node);
                match_into(&mut idx, specs, nodes, pseudo);
            }
        }
    }
    st.root = Some(root);
    st.hovered = hovered;
    st.pressed = pressed;
    st.active_queries = active_queries;
    let specs = &st.specs;
    let emitted = |rules: Option<&Vec<u32>>| -> Vec<u32> {
        rules.map_or_else(Vec::new, |r| {
            r.iter().filter(|&&ri| specs[ri as usize].emit).map(|ri| ri + 1).collect()
        })
    };
    let mut node_keys: Vec<Ref> = old_nodes.keys().copied().collect();
    if full {
        node_keys.extend(st.nodes.keys().filter(|r| !old_nodes.contains_key(r)));
    }
    let mut n = 0;
    for r in node_keys {
        let (was, now) = (emitted(old_nodes.get(&r)), emitted(st.nodes.get(&r)));
        if was == now {
            continue;
        }
        n += 1;
        ch_inst.raw_set(n, inst_value(lua, r)?)?;
        if now.is_empty() {
            ch_rules.raw_set(n, false)?;
        } else {
            ch_rules.raw_set(n, lua.create_sequence_from(now)?)?;
        }
    }
    let mut host_keys: Vec<Ref> = old_pseudo.keys().copied().collect();
    if full {
        host_keys.extend(st.pseudo.keys().filter(|r| !old_pseudo.contains_key(r)));
    }
    let none: Vec<(Ustr, Vec<u32>)> = Vec::new();
    let mut n = 0;
    for host in host_keys {
        let was = old_pseudo.get(&host).unwrap_or(&none);
        let now = st.pseudo.get(&host).unwrap_or(&none);
        let mut keys: Vec<Ustr> = was.iter().map(|e| e.0).collect();
        keys.extend(now.iter().map(|e| e.0).filter(|c| !was.iter().any(|e| e.0 == *c)));
        for key in keys {
            let a = was.iter().find(|e| e.0 == key).map(|e| &e.1);
            let b = now.iter().find(|e| e.0 == key).map(|e| &e.1);
            if a == b {
                continue;
            }
            n += 1;
            ph_host.raw_set(n, inst_value(lua, host)?)?;
            ph_cls.raw_set(n, key.as_str())?;
            match b {
                Some(list) => ph_rules.raw_set(n, lua.create_sequence_from(list.iter().map(|ri| ri + 1))?)?,
                None => ph_rules.raw_set(n, false)?,
            }
        }
    }
    Ok((ch_inst, ch_rules, ph_host, ph_cls, ph_rules, st.need_hover))
}

/// Checks if a parsed selector has any root-anchored first segment (`>`).
pub(crate) fn is_anchored(s: &str) -> bool {
    let parsed = cached_parse(s);
    parsed.valid
        && parsed
            .groups
            .iter()
            .any(|g| g.segments.first().is_some_and(|seg| seg.combinator == Combinator::Child))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compound_child_pseudo_and_state_selectors() {
        let p = selector::parse("Frame.card#Main > TextLabel:hover, Frame.active::UIStroke#Outline");
        assert!(p.valid);
        assert_eq!(p.error, None);
        assert_eq!(p.groups.len(), 2);
        assert_eq!(p.groups[0].segments.len(), 2);
        assert_eq!(p.groups[0].segments[0].combinator, Combinator::Descendant);
        assert_eq!(p.groups[0].segments[0].class, Some(ustr("Frame")));
        assert_eq!(p.groups[0].segments[0].tags, vec![ustr("card")]);
        assert_eq!(p.groups[0].segments[0].name, Some(ustr("Main")));
        assert_eq!(p.groups[0].segments[1].combinator, Combinator::Child);
        assert_eq!(p.groups[0].segments[1].class, Some(ustr("TextLabel")));
        assert_eq!(p.groups[0].segments[1].states, 1 << 1);
        assert_eq!(p.groups[1].segments.len(), 2);
        assert_eq!(p.groups[1].segments[1].combinator, Combinator::Pseudo);
        assert_eq!(p.groups[1].segments[1].class, Some(ustr("UIStroke")));
        assert_eq!(p.groups[1].segments[1].name, Some(ustr("Outline")));
    }
}
