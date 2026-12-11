//! Roblox StyleRule selector parser, nested-rule composer, `SelectorError`
//! diagnostics, and `GetStyled(prop, selector)` pseudo-instance target parser.
//!
//! Adapted from `roblox-engine-emulator` (`src/styles/selector.rs` &
//! `src/styles/pseudo.rs`).

use std::borrow::Cow;

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, Ustr};
use rustudio_core::doc::{self, Document};

pub(crate) const INVALID: &str = "Selector was invalid, but no error message was generated.";
const EXPECTED_PART: &str = "Expected a selector part, but found nothing.";
const GROUPS_START: &str = "Selector groups must start with a selector and be separated by ','";
const EMPTY_GROUP: &str = "Selector groups cannot include empty selectors";
const TWO_CLASSES: &str = "Matching more than one class on the same element is impossible";
const TWO_NAMES: &str = "Matching more than one name on the same element is impossible";
const COMPARATOR: &str = "Unrecognized property comparator";
const MERGE_CLASSES: &str = "Merging two incompatible class filters";
const MERGE_NAMES: &str = "Merging two incompatible name filters";
pub(crate) const ANCESTOR_INVALID: &str = "Ancestor StyleRule has invalid selector.";
const PSEUDO_PART: &str = "Expected class to follow `::`";

pub(crate) const PSEUDO_CLASSES: [&str; 14] = [
    "UICorner",
    "UIStroke",
    "UIPadding",
    "UIGradient",
    "UIAspectRatioConstraint",
    "UISizeConstraint",
    "UITextSizeConstraint",
    "UIListLayout",
    "UIGridLayout",
    "UIScale",
    "UIFlexItem",
    "UIPageLayout",
    "UITableLayout",
    "UIShadow",
];

pub(crate) const PSEUDO_NAMED: [&str; 2] = ["UIStroke", "UIShadow"];

/// GuiState bit indices matching `STATES`: Idle=0, Hover=1, Press=2, NonInteractable=3.
pub(crate) const STATES: [&str; 4] = ["idle", "hover", "press", "noninteractable"];

pub(crate) fn class_exists(name: &str) -> bool {
    doc::db().classes.contains_key(name)
        || rustudio_core::api::get().is_some_and(|a| a.classes.contains_key(name))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Combinator {
    Descendant,
    Child,
    Pseudo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Segment {
    pub combinator: Combinator,
    pub explicit: bool,
    pub class: Option<Ustr>,
    pub name: Option<Ustr>,
    pub tags: Vec<Ustr>,
    pub states: u8,
    pub queries: Vec<Ustr>,
}

impl Segment {
    fn new(combinator: Combinator, explicit: bool) -> Self {
        Self {
            combinator,
            explicit,
            class: None,
            name: None,
            tags: Vec::new(),
            states: 0,
            queries: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.class.is_none()
            && self.name.is_none()
            && self.tags.is_empty()
            && self.states == 0
            && self.queries.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub segments: Vec<Segment>,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedSelector {
    pub groups: Vec<Group>,
    pub error: Option<Cow<'static, str>>,
    pub valid: bool,
    pub nested_only: bool,
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    error: Option<Cow<'static, str>>,
    bare: bool,
}

fn ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.text.get(self.at + offset).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(space) {
            self.at += 1;
        }
    }

    fn ident(&mut self) -> Option<&'a str> {
        let start = self.at;
        while self.peek().is_some_and(ident_byte) {
            self.at += 1;
        }
        (self.at > start).then(|| std::str::from_utf8(&self.text[start..self.at]).unwrap_or(""))
    }

    fn note(&mut self, msg: Cow<'static, str>) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    fn combinator(&mut self) -> Option<Combinator> {
        match (self.peek(), self.peek_at(1)) {
            (Some(b'>'), Some(b'>')) => {
                self.at += 2;
                Some(Combinator::Descendant)
            }
            (Some(b'>'), _) => {
                self.at += 1;
                Some(Combinator::Child)
            }
            (Some(b':'), Some(b':')) => {
                self.at += 2;
                Some(Combinator::Pseudo)
            }
            _ => None,
        }
    }

    fn selector(&mut self) -> Result<Vec<Group>, Cow<'static, str>> {
        self.skip_space();
        match self.peek() {
            None => return Err(Cow::Borrowed(INVALID)),
            Some(b',') => return Err(Cow::Borrowed(GROUPS_START)),
            _ => {}
        }
        let mut groups = Vec::new();
        loop {
            if let Some(group) = self.group()? {
                groups.push(group);
            }
            self.skip_space();
            match self.peek() {
                None => break,
                Some(b',') => {
                    self.at += 1;
                    self.skip_space();
                    if matches!(self.peek(), None | Some(b',')) {
                        return Err(Cow::Borrowed(EMPTY_GROUP));
                    }
                }
                Some(_) => return Err(Cow::Borrowed(EXPECTED_PART)),
            }
        }
        Ok(groups)
    }

    fn group(&mut self) -> Result<Option<Group>, Cow<'static, str>> {
        self.skip_space();
        let (mut combinator, mut explicit) = match self.combinator() {
            Some(c) => (c, true),
            None => (Combinator::Descendant, false),
        };
        let mut segments = Vec::new();
        let mut emptied = false;
        loop {
            self.skip_space();
            let (segment, dropped, bare) = self.segment(combinator, explicit)?;
            if !dropped {
                emptied |= segment.is_empty() && !bare;
                segments.push(segment);
            }
            self.skip_space();
            match self.combinator() {
                Some(next) => {
                    combinator = next;
                    explicit = true;
                }
                None => break,
            }
        }
        Ok((!emptied && !segments.is_empty()).then_some(Group { segments }))
    }

    fn segment(&mut self, combinator: Combinator, explicit: bool) -> Result<(Segment, bool, bool), Cow<'static, str>> {
        if combinator == Combinator::Pseudo {
            return self.pseudo_segment(explicit);
        }
        let mut segment = Segment::new(combinator, explicit);
        let (mut parts, mut comparators) = (0usize, 0usize);
        loop {
            let before = self.at;
            self.skip_space();
            match self.peek() {
                Some(byte) if ident_byte(byte) => {
                    let text = self.ident().unwrap_or("");
                    if !class_exists(text) {
                        self.note(Cow::Owned(format!("No class named `{text}` exists")));
                    } else if segment.class.is_some() {
                        self.note(Cow::Borrowed(TWO_CLASSES));
                    } else {
                        segment.class = Some(ustr(text));
                    }
                    parts += 1;
                }
                Some(b'.') => {
                    self.at += 1;
                    let Some(tag) = self.ident() else {
                        return Err(Cow::Borrowed("Expected ident to follow `.`"));
                    };
                    let tag = ustr(tag);
                    if !segment.tags.contains(&tag) {
                        segment.tags.push(tag);
                    }
                    parts += 1;
                }
                Some(b'#') => {
                    self.at += 1;
                    let Some(name) = self.ident() else {
                        return Err(Cow::Borrowed("Expected ident to follow `#`"));
                    };
                    let name = ustr(name);
                    if segment.name.is_some() {
                        self.note(Cow::Borrowed(TWO_NAMES));
                    } else {
                        segment.name = Some(name);
                    }
                    parts += 1;
                }
                Some(b':') if self.peek_at(1) != Some(b':') => {
                    self.at += 1;
                    let Some(state) = self.ident() else {
                        return Err(Cow::Borrowed("Expected ident to follow `:`"));
                    };
                    match STATES.iter().position(|k| k.eq_ignore_ascii_case(state)) {
                        Some(index) => segment.states |= 1 << index,
                        None => self.note(Cow::Owned(format!("Unknown state `{state}`"))),
                    }
                    parts += 1;
                }
                Some(b'@') => {
                    self.at += 1;
                    let Some(query) = self.ident() else {
                        return Err(Cow::Borrowed("Expected ident to follow `@`"));
                    };
                    let query = ustr(query);
                    if !segment.queries.contains(&query) {
                        segment.queries.push(query);
                    }
                    parts += 1;
                }
                Some(b'[') => {
                    self.at += 1;
                    self.comparator()?;
                    comparators += 1;
                }
                _ => {
                    self.at = before;
                    break;
                }
            }
        }
        if parts == 0 {
            if comparators > 0 && !explicit {
                self.bare = true;
                return Ok((segment, false, true));
            }
            return Err(Cow::Borrowed(if comparators == 0 { EXPECTED_PART } else { INVALID }));
        }
        Ok((segment, false, false))
    }

    fn pseudo_segment(&mut self, explicit: bool) -> Result<(Segment, bool, bool), Cow<'static, str>> {
        let mut segment = Segment::new(Combinator::Pseudo, explicit);
        let Some(text) = self.ident() else {
            return Err(Cow::Borrowed(EXPECTED_PART));
        };
        let (class, problem) = if !class_exists(text) {
            (None, Some(Cow::Owned(format!("No class named `{text}` exists"))))
        } else if !PSEUDO_CLASSES.contains(&text) {
            (None, Some(Cow::Owned(format!("Class {text} is not allowed as a pseudo-selector"))))
        } else {
            (Some(ustr(text)), None)
        };
        let named_ok = class.is_some() && PSEUDO_NAMED.contains(&text);
        loop {
            let before = self.at;
            self.skip_space();
            match self.peek() {
                Some(b'#') if named_ok => {
                    self.at += 1;
                    let Some(name) = self.ident() else {
                        return Err(Cow::Borrowed("Expected ident to follow `#`"));
                    };
                    if segment.name.is_some() {
                        self.note(Cow::Borrowed(TWO_NAMES));
                    } else {
                        segment.name = Some(ustr(name));
                    }
                }
                Some(b'#') => {
                    return Err(Cow::Owned(format!(
                        "Class `{text}` does not support named pseudo-elements"
                    )));
                }
                Some(b'.' | b'@' | b'[') => return Err(Cow::Borrowed(PSEUDO_PART)),
                Some(b':') if self.peek_at(1) != Some(b':') => return Err(Cow::Borrowed(PSEUDO_PART)),
                _ => {
                    self.at = before;
                    break;
                }
            }
        }
        if let Some(problem) = problem {
            self.note(problem);
        }
        segment.class = class;
        Ok((segment, class.is_none(), false))
    }

    fn comparator(&mut self) -> Result<(), Cow<'static, str>> {
        self.skip_space();
        if self.peek() == Some(b'$') {
            self.at += 1;
        }
        if self.ident().is_none() {
            return Err(Cow::Borrowed("Expected ident to follow '['"));
        }
        self.skip_space();
        if self.peek() != Some(b'=') {
            return Err(Cow::Borrowed(COMPARATOR));
        }
        self.at += 1;
        while let Some(byte) = self.peek() {
            self.at += 1;
            if byte == b']' {
                return Ok(());
            }
        }
        Err(Cow::Borrowed(COMPARATOR))
    }
}

fn pseudo_error(group: &Group) -> Option<Cow<'static, str>> {
    for (index, segment) in group.segments.iter().enumerate() {
        if segment.combinator != Combinator::Pseudo {
            continue;
        }
        let name = segment.class.map_or("", |c| c.as_str());
        if let Some(tag) = segment.tags.first() {
            return Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain tags (.{tag}).")));
        }
        if segment.states != 0 {
            return Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain states (:).")));
        }
        if let Some(query) = segment.queries.first() {
            return Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain queries (@{query}).")));
        }
        if let Some(next) = group.segments.get(index + 1) {
            return Some(Cow::Owned(match next.combinator {
                Combinator::Child => format!("Pseudo-element `::{name}` cannot contain children (>)."),
                Combinator::Descendant => format!("Pseudo-element `::{name}` cannot contain descendants (>>)."),
                Combinator::Pseudo => {
                    let child = next.class.map_or("", |c| c.as_str());
                    format!("Pseudo-element `::{child}` is not a valid child of `::{name}`.")
                }
            }));
        }
    }
    None
}

fn check_pseudo(groups: &[Group]) -> Option<Cow<'static, str>> {
    groups.iter().find_map(pseudo_error)
}

pub(crate) fn parse(text: &str) -> ParsedSelector {
    let mut parser = Parser {
        text: text.as_bytes(),
        at: 0,
        error: None,
        bare: false,
    };
    match parser.selector() {
        Ok(groups) => match check_pseudo(&groups) {
            Some(msg) => ParsedSelector {
                groups: Vec::new(),
                error: Some(parser.error.unwrap_or(msg)),
                valid: false,
                nested_only: false,
            },
            None if parser.bare => ParsedSelector {
                groups,
                error: Some(parser.error.unwrap_or(Cow::Borrowed(INVALID))),
                valid: false,
                nested_only: true,
            },
            None => ParsedSelector {
                groups,
                error: parser.error,
                valid: true,
                nested_only: false,
            },
        },
        Err(msg) => ParsedSelector {
            groups: Vec::new(),
            error: Some(parser.error.unwrap_or(msg)),
            valid: false,
            nested_only: false,
        },
    }
}

pub(crate) fn compose(parent: &ParsedSelector, child: &ParsedSelector) -> ParsedSelector {
    if !parent.valid {
        return ParsedSelector {
            groups: Vec::new(),
            error: Some(Cow::Borrowed(ANCESTOR_INVALID)),
            valid: false,
            nested_only: false,
        };
    }
    if !child.valid && !child.nested_only {
        return child.clone();
    }
    let own_error = if child.nested_only && child.error.as_deref() == Some(INVALID) {
        None
    } else {
        child.error.clone()
    };
    let mut error: Option<Cow<'static, str>> = None;
    let mut note = |msg: Cow<'static, str>| {
        if error.is_none() {
            error = Some(msg);
        }
    };
    let mut groups = Vec::with_capacity(parent.groups.len() * child.groups.len());
    let mut syntax: Option<Cow<'static, str>> = None;
    for own in &child.groups {
        for base in &parent.groups {
            let first = &own.segments[0];
            if first.explicit {
                let mut segments = base.segments.clone();
                segments.extend(own.segments.iter().cloned());
                groups.push(Group { segments });
                continue;
            }
            let mut segments = base.segments.clone();
            let Some(last) = segments.last_mut() else { continue };
            if last.combinator == Combinator::Pseudo && syntax.is_none() {
                let name = last.class.map_or("", |c| c.as_str());
                if let Some(tag) = first.tags.first() {
                    syntax = Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain tags (.{tag}).")));
                } else if first.states != 0 {
                    syntax = Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain states (:).")));
                } else if let Some(query) = first.queries.first() {
                    syntax = Some(Cow::Owned(format!("Pseudo-element `::{name}` cannot contain queries (@{query}).")));
                }
                if let Some(msg) = &syntax {
                    note(msg.clone());
                }
            }
            match (last.class, first.class) {
                (Some(had), Some(cls)) if had != cls => {
                    note(Cow::Borrowed(MERGE_CLASSES));
                    last.class = Some(cls);
                }
                (_, Some(cls)) => last.class = Some(cls),
                _ => {}
            }
            match (last.name, first.name) {
                (Some(had), Some(nm)) if had != nm => {
                    note(Cow::Borrowed(MERGE_NAMES));
                    last.name = Some(nm);
                }
                (_, Some(nm)) => last.name = Some(nm),
                _ => {}
            }
            for &tag in &first.tags {
                if !last.tags.contains(&tag) {
                    last.tags.push(tag);
                }
            }
            last.states |= first.states;
            for &query in &first.queries {
                if !last.queries.contains(&query) {
                    last.queries.push(query);
                }
            }
            segments.extend(own.segments[1..].iter().cloned());
            groups.push(Group { segments });
        }
    }
    let error = error.or(own_error);
    if syntax.is_some() {
        return ParsedSelector {
            groups: Vec::new(),
            error,
            valid: false,
            nested_only: false,
        };
    }
    if let Some(msg) = check_pseudo(&groups) {
        return ParsedSelector {
            groups: Vec::new(),
            error: Some(error.unwrap_or(msg)),
            valid: false,
            nested_only: false,
        };
    }
    ParsedSelector {
        groups,
        error,
        valid: true,
        nested_only: false,
    }
}

/// Computes `StyleRule.SelectorError` for `rule` in `doc`.
/// Outside the DataModel or without an ancestor `StyleSheet`, Roblox leaves
/// `SelectorError` empty (`""`).
pub(crate) fn rule_selector_error(d: &Document, rule: Ref) -> String {
    let dm = d.dom.root_ref();
    if !d.is_ancestor(dm, rule) {
        return String::new();
    }
    let mut chain = Vec::new();
    let mut cur = rule;
    let mut under_sheet = false;
    while let Some(inst) = d.dom.get_by_ref(cur) {
        if inst.class.as_str() == "StyleRule" {
            chain.push(cur);
        } else if inst.class.as_str() == "StyleSheet" {
            under_sheet = true;
            break;
        }
        cur = inst.parent();
        if cur.is_none() {
            break;
        }
    }
    if !under_sheet || chain.is_empty() {
        return String::new();
    }
    chain.reverse();
    let sel_text = |r: Ref| -> String {
        match d.prop(r, "Selector") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        }
    };
    let mut composed = parse(&sel_text(chain[0]));
    for &child in &chain[1..] {
        let own = parse(&sel_text(child));
        composed = compose(&composed, &own);
    }
    composed.error.map(|e| e.into_owned()).unwrap_or_default()
}

/// Whether a host instance of `host_class` accepts pseudo-instances of `pseudo_class`.
pub(crate) fn pseudo_takes(host_class: &str, pseudo_class: &str) -> bool {
    if !PSEUDO_CLASSES.contains(&pseudo_class) || pseudo_class == "UITableLayout" {
        return false;
    }
    if doc::is_a(host_class, "GuiObject") {
        let is_text = doc::is_a(host_class, "TextLabel")
            || doc::is_a(host_class, "TextButton")
            || doc::is_a(host_class, "TextBox");
        if is_text {
            pseudo_class != "UIShadow"
        } else {
            pseudo_class != "UITextSizeConstraint"
        }
    } else if doc::is_a(host_class, "GuiBase2d") {
        matches!(
            pseudo_class,
            "UIPadding"
                | "UIAspectRatioConstraint"
                | "UISizeConstraint"
                | "UIListLayout"
                | "UIGridLayout"
                | "UIScale"
                | "UIPageLayout"
        )
    } else {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PseudoTarget {
    Own,
    Pseudo(Ustr, Option<Ustr>),
}

/// Resolves `Instance:GetStyled(prop, selector)`'s selector argument.
pub(crate) fn pseudo_target(
    class: &str,
    pseudo_capable: bool,
    active: bool,
    text: &str,
) -> Result<PseudoTarget, String> {
    if text.is_empty() || !pseudo_capable {
        return Err(format!("GetStyled(): Selectors are not supported on class {class}"));
    }
    if !active {
        return Err(format!(
            "GetStyled: Instance has no active styles, cannot resolve selector '{text}'"
        ));
    }
    let bytes = text.as_bytes();
    let Some(start) = bytes.iter().position(|b| !space(*b)) else {
        return Ok(PseudoTarget::Own);
    };
    let parsed = parse(text);
    if !parsed.valid {
        return Err(format!(
            "GetStyled: Invalid selector: {}",
            parsed.error.as_deref().unwrap_or(INVALID)
        ));
    }
    if parsed.groups.len() > 1 {
        return Err("GetStyled: Invalid selector: Trailing characters after parsed selector".into());
    }
    const ONLY: &str = "GetStyled: Selector must only contain pseudo-instances (e.g. '::UIStroke')";
    match parsed.groups.first() {
        Some(group) => match group.segments.as_slice() {
            [seg] if seg.combinator == Combinator::Pseudo => seg
                .class
                .map(|c| PseudoTarget::Pseudo(c, seg.name))
                .ok_or_else(|| ONLY.to_string()),
            _ => Err(ONLY.into()),
        },
        None => {
            let rest = &text[start..];
            let Some(after) = rest.strip_prefix("::") else {
                return Err(ONLY.into());
            };
            let end = after
                .bytes()
                .position(|b| !ident_byte(b))
                .unwrap_or(after.len());
            let name = &after[..end];
            Err(if class_exists(name) {
                format!("GetStyled: Unsupported pseudo-instance class '{name}'")
            } else {
                format!("GetStyled: Unknown pseudo-instance class '{name}'")
            })
        }
    }
}
