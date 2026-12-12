//! The place owns the source. Inline editing only patches the selected function
//! bodies. Never regenerate a user's helpers or runtime on a timeline edit.
use super::ops::luau_string;
use crate::anim_editor::{
    constants::TICK_FREQUENCY,
    event_preview::{Fragment, Preview},
    model::{AnimationData, Events},
    state::EditorState,
};
use rbx_dom_weak::{
    types::{Ref, Variant},
    ustr, InstanceBuilder,
};
use rustudio_core::doc::Document;
use std::ops::Range;

use crate::anim_editor::serialization::{clip_attributes, linked_clip_id};

// Old modules keep their original boundaries so edits never rewrite user code.
const BRAND: &str = "Clip Editor Plus";
const LEGACY: &str = "BeeAnimate";
const END_TIMING: &str = "-- End timing";

fn brand(source: &str) -> &'static str {
    if source.lines().any(|line| line == "-- BeeAnimate runtime") {
        LEGACY
    } else {
        BRAND
    }
}

fn runtime(source: &str) -> String {
    format!("-- {} runtime", brand(source))
}

fn end_marker(source: &str, name: &str) -> String {
    format!("\nend -- {} fragment {}", brand(source), luau_string(name))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Link {
    guid: String,
    pub handle: Option<Ref>,
    pub source: String,
    timeline: Option<(Events, u32)>,
    pub committed: bool,
    pub edits: std::collections::BTreeSet<String>,
    pub open: bool,
    pub conflict: bool,
}

fn timing(clip: &AnimationData) -> String {
    let mut text = format!(
        "Clip.FrameRate = {}\nClip.Markers = {{\n",
        clip.metadata.frame_rate.max(1)
    );
    for name in clip.events.all_event_names() {
        text.push_str(&format!("    [{}] = {{\n", luau_string(&name)));
        for (&tick, row) in &clip.events.data {
            if let Some(value) = row.get(&name) {
                text.push_str(&format!(
                    "        {{ seconds = {}, parameter = {} }},\n",
                    tick as f64 / TICK_FREQUENCY as f64,
                    luau_string(value)
                ));
            }
        }
        text.push_str("    },\n");
    }
    text.push_str("}\n");
    text
}

fn section(source: &str, start: &str, end: &str) -> Option<Range<usize>> {
    let (before, rest) = source.split_once(start)?;
    if rest.contains(start) {
        return None;
    }
    let offset = before.len() + start.len();
    Some(offset..offset + rest.find(end)?)
}

fn header(name: &str) -> String {
    format!("Clip.Fragments[{}] = function(", luau_string(name))
}

fn body(source: &str, name: &str) -> Option<Range<usize>> {
    let mut range = section(source, &header(name), &end_marker(source, name))?;
    if source[range.clone()].contains(&format!("\nend -- {} fragment ", brand(source))) {
        return None;
    }
    range.start += source[range.clone()].find('\n')? + 1;
    Some(range)
}

fn patch(text: &mut String, name: &str, code: &str) -> Result<(), String> {
    if let Some(range) = body(text, name) {
        if text[range.clone()] != *code {
            text.replace_range(range, code);
        }
    } else {
        let at = text
            .find(&runtime(text))
            .ok_or("Missing Clip Editor Plus runtime comment")?;
        if text.contains(&format!("Clip.Fragments[{}]", luau_string(name))) {
            return Err(format!(
                "Check the fragment delimiters for {name} in Script Editor"
            ));
        }
        let end = end_marker(text, name);
        text.insert_str(at, &format!("{}rig, name, parameter, frame, seconds, reverse, scrub, testing, track, ...)\n{code}{end}\n\n", header(name)));
    }
    if body(text, name).is_none_or(|r| &text[r] != code) {
        return Err(format!("Reserved Clip Editor+ delimiter in {name}"));
    }
    Ok(())
}

fn new_source(clip: &AnimationData, p: &Preview) -> Result<String, String> {
    let mut text = format!("-- Clip Editor+ • {}\nlocal Clip = {{ Fragments = {{}} }}\n\n-- Shared helpers and state go here. Keep the fragment end comments for inline editing.\n\n-- {BRAND} runtime\n-- {BRAND} timing\n{}{END_TIMING}\n\n{}", luau_string(&clip.metadata.name), timing(clip), include_str!("clip_runtime.luau"));
    for name in clip.events.all_event_names() {
        let code = p
            .settings
            .scripts
            .get(&name)
            .map_or("", |f| f.source.as_str());
        patch(&mut text, &name, code)?;
    }
    Ok(text)
}

fn find(doc: &Document, parent: Ref, guid: &str) -> Option<Ref> {
    doc.dom
        .get_by_ref(parent)?
        .children()
        .iter()
        .copied()
        .find(|&r| {
            let Some(i) = doc.dom.get_by_ref(r) else {
                return false;
            };
            i.class.as_str() == "ModuleScript"
                && matches!(i.properties.get(&ustr("Attributes")),
            Some(Variant::Attributes(attrs)) if linked_clip_id(attrs) == Some(guid))
        })
}

fn create(doc: &mut Document, parent: Ref, clip: &AnimationData, source: &str) -> Ref {
    let clean: String = clip
        .metadata
        .name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    let base = format!("{}_Anim", if clean.is_empty() { "BeeClip" } else { &clean });
    let mut name = base.clone();
    let mut index = 2;
    while doc
        .dom
        .get_by_ref(parent)
        .unwrap()
        .children()
        .iter()
        .any(|&r| doc.dom.get_by_ref(r).is_some_and(|i| i.name == name))
    {
        name = format!("{base}_{index}");
        index += 1;
    }
    doc.insert(
        parent,
        InstanceBuilder::new("ModuleScript")
            .with_name(name)
            .with_property("Attributes", clip_attributes(None, &clip.metadata.guid))
            .with_property("Source", source.to_owned()),
    )
}

pub(crate) fn sync(
    doc: &mut Document,
    state: &mut EditorState,
    open: bool,
) -> Result<Option<Ref>, String> {
    let Some(clip) = &state.animation_data else {
        return Ok(None);
    };
    let p = state.event_preview.get_or_insert_with(Default::default);
    if !p.link.guid.is_empty() && p.link.guid != clip.metadata.guid {
        p.link = Link::default();
        p.settings.scripts.clear();
    }
    let open = std::mem::take(&mut p.link.open) || open;
    let saved = std::mem::take(&mut p.link.committed);
    let edits = std::mem::take(&mut p.link.edits);
    let initial = p.link.guid.is_empty();
    if initial && clip.events.data.is_empty() && !open && p.link.source.is_empty() {
        return Ok(None);
    }
    let parent = doc
        .find_child(doc.dom.root_ref(), "ReplicatedStorage")
        .ok_or("Missing ReplicatedStorage")?;
    let mut created = false;
    let r = match p
        .link
        .handle
        .filter(|&r| doc.exists(r))
        .or_else(|| find(doc, parent, &clip.metadata.guid))
    {
        Some(r) => r,
        None => {
            p.link.handle = None;
            // Respect deletion and Studio undo. Only recreate on explicit user action.
            if !initial && !saved && !open {
                p.settings
                    .scripts
                    .values_mut()
                    .for_each(|f| f.enabled = false);
                return Ok(None);
            }
            if p.link.source.is_empty() {
                p.link.source = new_source(clip, p)?;
            }
            if let Some(r) = state.active_clip_ref.filter(|&r| doc.exists(r)) {
                let attrs = clip_attributes(doc.prop(r, "Attributes"), &clip.metadata.guid);
                if doc.prop(r, "Attributes").as_ref() != Some(&attrs) {
                    doc.set_prop_live(r, ustr("Attributes"), attrs);
                }
            }
            created = true;
            create(doc, parent, clip, &p.link.source)
        }
    };
    let Some(Variant::String(source)) = doc
        .dom
        .get_by_ref(r)
        .and_then(|i| i.properties.get(&ustr("Source")))
    else {
        return Err("Missing module source".into());
    };
    let changed = source != &p.link.source;
    let timeline = p
        .link
        .timeline
        .as_ref()
        .is_none_or(|(e, f)| e != &clip.events || *f != clip.metadata.frame_rate);
    if !changed && !timeline && !saved && !initial && p.link.handle == Some(r) {
        return Ok(open.then_some(r));
    }
    p.link.guid.clone_from(&clip.metadata.guid);
    p.link.handle = Some(r);
    if changed && p.draft.is_some() {
        p.link.conflict = true;
    }
    // A Script Editor change invalidates preview approval, including shared helpers.
    if changed || (initial && !created) {
        p.settings.scripts.clear();
        p.link.source.clone_from(source);
    }
    let mut text = source.clone();
    let names = clip.events.all_event_names();
    if timeline || saved {
        p.link.timeline = Some((clip.events.clone(), clip.metadata.frame_rate));
        if let Some(range) = section(&text, &format!("-- {} timing\n", brand(&text)), END_TIMING)
            .filter(|_| timeline)
        {
            // Only the timing section is machine-owned.
            text.replace_range(range, &timing(clip));
        }
        for name in &names {
            if saved && !changed && edits.contains(name) {
                patch(
                    &mut text,
                    name,
                    p.settings
                        .scripts
                        .get(name)
                        .map_or("", |f| f.source.as_str()),
                )?;
            } else if body(&text, name).is_none()
                && text.contains(&runtime(&text))
                && !text.contains(&format!("Clip.Fragments[{}]", luau_string(name)))
            {
                patch(&mut text, name, "")?;
            }
        }
    }
    if text != *source {
        doc.set_props(
            "Update animation events",
            vec![(r, ustr("Source"), Variant::String(text.clone()))],
            None,
        );
    }
    p.link.source = text;
    p.settings.scripts.retain(|n, _| names.contains(n));
    for name in names {
        if let Some(range) = body(&p.link.source, &name) {
            let code = &p.link.source[range];
            if p.settings
                .scripts
                .get(&name)
                .is_none_or(|f| f.source != code)
            {
                p.settings
                    .scripts
                    .insert(name, Fragment::loaded(code.to_owned()));
            }
        }
    }
    Ok(open.then_some(r))
}

impl Link {
    pub(crate) fn preview(&self, name: &str, draft: Option<&str>) -> Option<(Ref, String)> {
        let r = self.handle?;
        let mut text = self.source.clone();
        if let Some(code) = draft {
            patch(&mut text, name, code).ok()?;
        }
        Some((r, text))
    }
}

#[test]
fn module_boundaries_survive_the_display_name_change() {
    let mut clip = AnimationData::new_rig_animation("Walk");
    clip.add_event(0, "Step", "Left");
    let source = new_source(&clip, &Preview::default()).unwrap();
    assert!(source.starts_with("-- Clip Editor+ •"));
    for label in [BRAND, LEGACY] {
        let mut text = source.replace(BRAND, label);
        patch(&mut text, "Step", "print(parameter)").unwrap();
        patch(&mut text, "Land", "print(name)").unwrap();
        assert_eq!(&text[body(&text, "Step").unwrap()], "print(parameter)");
        assert_eq!(&text[body(&text, "Land").unwrap()], "print(name)");
        assert!(text.contains(&format!("end -- {label} fragment \"Land\"")));
        mlua::chunk::Compiler::new().compile(&text).unwrap();
    }
}
