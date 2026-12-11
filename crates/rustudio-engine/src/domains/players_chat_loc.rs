//! LocalizationTable / Translator / LocalizationService: real lookups over
//! the tables' `Contents` (the JSON Studio saves: `[{key, context,
//! examples, source, values{locale: text}}]`), parameter templates, locale
//! number/date formatting, and Studio 0.747 validation rules
//! (credit: roblox-engine-emulator for Studio 0.747 format/entry specs).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{Datelike, TimeZone, Timelike};
use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};

use crate::runtime::*;

static CONTENTS_GEN: AtomicU64 = AtomicU64::new(1);

/// Called whenever a LocalizationTable's `Contents` property is written.
pub fn bump_contents_gen() {
    CONTENTS_GEN.fetch_add(1, Ordering::Relaxed);
}

type Bytes = Vec<u8>;

/// A locale id as Roblox keeps it: ASCII letters lower-cased and `_` made `-`.
pub fn normalize_locale(text: &[u8]) -> Bytes {
    text.iter()
        .map(|&b| if b == b'_' { b'-' } else { b.to_ascii_lowercase() })
        .collect()
}

fn lossy(text: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(text)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub key: Bytes,
    pub source: Bytes,
    pub context: Bytes,
    pub example: Bytes,
    /// Sorted by normalized locale id.
    pub values: Vec<(Bytes, Bytes)>,
}

impl Entry {
    fn new(key: &[u8], source: &[u8], context: &[u8]) -> Self {
        Self {
            key: key.to_vec(),
            source: source.to_vec(),
            context: context.to_vec(),
            ..Self::default()
        }
    }

    pub fn value(&self, locale: &[u8]) -> Option<&[u8]> {
        self.values
            .binary_search_by(|(held, _)| held.as_slice().cmp(locale))
            .ok()
            .map(|at| self.values[at].1.as_slice())
    }

    fn set_value(&mut self, locale: Bytes, text: Bytes) {
        match self.values.binary_search_by(|(held, _)| held.as_slice().cmp(&locale)) {
            Ok(at) => self.values[at].1 = text,
            Err(at) => self.values.insert(at, (locale, text)),
        }
    }

    fn remove_value(&mut self, locale: &[u8]) {
        if let Ok(at) = self.values.binary_search_by(|(held, _)| held.as_slice().cmp(locale)) {
            self.values.remove(at);
        }
    }

    fn order(&self) -> (&[u8], &[u8]) {
        (&self.context, &self.key)
    }
}

#[derive(Clone, Debug)]
struct Group {
    source: Bytes,
    entries: Vec<Entry>,
}

/// Entries in GetEntries' order: groups of one Source each, in the order the
/// groups were made (a group stays when its last entry goes), each group's
/// entries sorted by Context, then Key.
#[derive(Clone, Debug, Default)]
pub struct Entries {
    groups: Vec<Group>,
}

type At = (usize, usize);

impl Entries {
    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.groups.iter().flat_map(|g| g.entries.iter())
    }

    fn len(&self) -> usize {
        self.groups.iter().map(|g| g.entries.len()).sum()
    }

    fn at(&self, (g, p): At) -> &Entry {
        &self.groups[g].entries[p]
    }

    fn at_mut(&mut self, (g, p): At) -> &mut Entry {
        &mut self.groups[g].entries[p]
    }

    fn find_key(&self, key: &[u8]) -> Option<At> {
        for (g, group) in self.groups.iter().enumerate() {
            if let Some(p) = group.entries.iter().position(|e| e.key == key) {
                return Some((g, p));
            }
        }
        None
    }

    fn find(&self, key: &[u8], source: &[u8], context: &[u8]) -> Option<At> {
        if !key.is_empty() {
            return self.find_key(key);
        }
        let g = self.groups.iter().position(|group| group.source == source)?;
        let p = self.groups[g]
            .entries
            .iter()
            .position(|e| e.key.is_empty() && e.context == context)?;
        Some((g, p))
    }

    fn insert(&mut self, entry: Entry) -> At {
        let g = match self.groups.iter().position(|group| group.source == entry.source) {
            Some(g) => g,
            None => {
                self.groups.push(Group {
                    source: entry.source.clone(),
                    entries: Vec::new(),
                });
                self.groups.len() - 1
            }
        };
        let list = &mut self.groups[g].entries;
        let p = list.partition_point(|held| held.order() < entry.order());
        list.insert(p, entry);
        (g, p)
    }

    fn remove(&mut self, (g, p): At) -> Entry {
        self.groups[g].entries.remove(p)
    }

    fn refile(&mut self, at: At, edit: impl FnOnce(&mut Entry)) -> Result<(), ()> {
        let mut entry = self.remove(at);
        edit(&mut entry);
        if entry.key.is_empty() && entry.source.is_empty() {
            return Err(());
        }
        let (group, _) = at;
        if self.groups[group].entries.is_empty()
            && self.groups[group].source != entry.source
            && !self.groups.iter().any(|held| held.source == entry.source)
        {
            self.groups[group].source = entry.source.clone();
        }
        self.insert(entry);
        Ok(())
    }
}

#[derive(Default)]
struct Builder {
    groups: Vec<Group>,
    by_source: HashMap<Bytes, usize>,
    keys: HashSet<Bytes>,
    free: HashSet<(Bytes, Bytes)>,
}

impl Builder {
    fn add(&mut self, entry: Entry, index: usize) -> Result<(), String> {
        if entry.key.is_empty() {
            if !self.free.insert((entry.source.clone(), entry.context.clone())) {
                return Ok(());
            }
        } else if !self.keys.insert(entry.key.clone()) {
            return Err(format!(
                "Entry at index {index} has the same (key) or (key,source,context) tuple as another entry. key: \"{}\", source: \"{}\", context: \"{}\"",
                lossy(&entry.key),
                lossy(&entry.source),
                lossy(&entry.context)
            ));
        }
        let group = *self.by_source.entry(entry.source.clone()).or_insert_with(|| {
            self.groups.push(Group {
                source: entry.source.clone(),
                entries: Vec::new(),
            });
            self.groups.len() - 1
        });
        self.groups[group].entries.push(entry);
        Ok(())
    }

    fn done(mut self) -> Entries {
        for group in &mut self.groups {
            group.entries.sort_by(|a, b| a.order().cmp(&b.order()));
        }
        Entries { groups: self.groups }
    }
}

/// What a Translator translates with: one table (LocalizationTable:
/// GetTranslator) or every table under LocalizationService.
#[derive(Clone, Debug)]
pub struct Translator {
    pub table: Option<Ref>,
    pub locale: String,
}

#[derive(Clone, Debug)]
struct CachedTable {
    gen: u64,
    raw: String,
    entries: Entries,
    by_key: HashMap<Bytes, At>,
    by_source: HashMap<Bytes, usize>,
}

impl CachedTable {
    fn from_entries(gen: u64, raw: String, entries: Entries) -> Self {
        let mut by_key = HashMap::new();
        let mut by_source = HashMap::new();
        for (g, group) in entries.groups.iter().enumerate() {
            by_source.entry(group.source.clone()).or_insert(g);
            for (p, e) in group.entries.iter().enumerate() {
                if !e.key.is_empty() {
                    by_key.entry(e.key.clone()).or_insert((g, p));
                }
            }
        }
        Self {
            gen,
            raw,
            entries,
            by_key,
            by_source,
        }
    }
}

#[derive(Default)]
pub struct LocState {
    pub translators: HashMap<Ref, Translator>,
    cache: HashMap<Ref, CachedTable>,
}

fn state(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, LocState>> {
    if lua.app_data_ref::<LocState>().is_none() {
        lua.set_app_data(LocState::default());
    }
    lua.app_data_mut::<LocState>().ok_or_else(|| rt_err("localization state"))
}

// --------------------------------------------------------- JSON contents

fn source_text(text: &[u8]) -> &[u8] {
    if text == b"{}" { b"" } else { text }
}

fn shown(text: &[u8]) -> &[u8] {
    if text == b"{}" { b"" } else { text }
}

fn json_string(out: &mut Bytes, text: &[u8]) {
    out.push(b'"');
    for &byte in text {
        match byte {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            0..0x20 => out.extend_from_slice(format!("\\u{byte:04X}").as_bytes()),
            _ => out.push(byte),
        }
    }
    out.push(b'"');
}

pub fn serialize(entries: &Entries) -> String {
    let mut out = b"[".to_vec();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        out.push(b'{');
        for (name, text) in [
            (&b"key"[..], &entry.key),
            (b"context", &entry.context),
            (b"examples", &entry.example),
            (b"source", &entry.source),
        ] {
            if !text.is_empty() {
                json_string(&mut out, name);
                out.push(b':');
                json_string(&mut out, text);
                out.push(b',');
            }
        }
        out.extend_from_slice(b"\"values\":{");
        for (place, (locale, text)) in entry.values.iter().enumerate() {
            if place > 0 {
                out.push(b',');
            }
            json_string(&mut out, locale);
            out.push(b':');
            json_string(&mut out, shown(text));
        }
        out.extend_from_slice(b"}}");
    }
    out.push(b']');
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_json(text: &[u8]) -> Result<serde_json::Value, &'static str> {
    if text.iter().all(u8::is_ascii_whitespace) {
        return Err("The document is empty.");
    }
    let mut stream = serde_json::Deserializer::from_slice(text).into_iter::<serde_json::Value>();
    match stream.next() {
        Some(Ok(value)) if text[stream.byte_offset()..].iter().all(u8::is_ascii_whitespace) => Ok(value),
        Some(Ok(_)) => Err("The document root must not be followed by other values."),
        _ => Err("Unspecific syntax error."),
    }
}

pub fn parse(contents: &str) -> Result<Entries, String> {
    parse_bytes(contents.as_bytes())
}

fn parse_bytes(text: &[u8]) -> Result<Entries, String> {
    let json = parse_json(text).map_err(|p| format!("JSON parse error: {p}"))?;
    let serde_json::Value::Array(items) = json else {
        return Err("Root is not an array".into());
    };
    let mut entries = Builder::default();
    for (index, item) in items.into_iter().enumerate() {
        let serde_json::Value::Object(fields) = item else {
            return Err("Entry is not an object".into());
        };
        let get_str = |name: &str| match fields.get(name) {
            Some(serde_json::Value::String(s)) => s.as_bytes().to_vec(),
            _ => Vec::new(),
        };
        let values = match fields.get("values") {
            None => return Err("Entry does not have \"values\"".into()),
            Some(serde_json::Value::Object(values)) => values,
            Some(_) => return Err("Entry \"values\" is not an object".into()),
        };
        let mut entry = Entry::new(&get_str("key"), &get_str("source"), &get_str("context"));
        entry.example = get_str("example");
        if entry.key.is_empty() && entry.source.is_empty() {
            return Err("Cannot create entry with empty source text and no key.".into());
        }
        if let Err(problem) = parse_template(&entry.source) {
            return Err(format!(
                "Entry had invalid source \"{}\": {}",
                lossy(&entry.source),
                problem.text(&entry.source)
            ));
        }
        for (name, value) in values {
            let serde_json::Value::String(value) = value else {
                return Err("Entry values value is not a string".into());
            };
            let id = normalize_locale(name.as_bytes());
            if entry.value(&id).is_none() {
                entry.set_value(id, value.as_bytes().to_vec());
            }
        }
        entries.add(entry, index + 1)?;
    }
    Ok(entries.done())
}

// ------------------------------------------------------ templates & format

#[derive(Clone, Debug, PartialEq)]
enum Param {
    Index(usize),
    Name(Bytes),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Format {
    Default,
    Int,
    Fixed,
    Num,
    Hex,
    HexUpper,
    DateTime,
    ShortDateTime,
    ShortDate,
    ShortTime,
    Iso8601,
    Translate,
}

impl Format {
    fn named(name: &[u8]) -> Option<Format> {
        Some(match name {
            b"int" => Format::Int,
            b"fixed" => Format::Fixed,
            b"num" => Format::Num,
            b"hex" => Format::Hex,
            b"HEX" => Format::HexUpper,
            b"datetime" => Format::DateTime,
            b"shortdatetime" => Format::ShortDateTime,
            b"shortdate" => Format::ShortDate,
            b"shorttime" => Format::ShortTime,
            b"iso8601" => Format::Iso8601,
            b"translate" => Format::Translate,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Piece {
    Text(Bytes),
    Param(Param, Format),
}

#[derive(Debug, PartialEq)]
enum TemplateError {
    Plain(&'static str),
    Quoted(String),
}

impl TemplateError {
    fn text(&self, template: &[u8]) -> String {
        match self {
            TemplateError::Plain(m) => (*m).to_string(),
            TemplateError::Quoted(m) => format!("\"{}\". {m}", lossy(template)),
        }
    }

    fn message(&self) -> String {
        match self {
            TemplateError::Plain(m) => (*m).to_string(),
            TemplateError::Quoted(m) => m.clone(),
        }
    }
}

fn parse_template(text: &[u8]) -> Result<Vec<Piece>, TemplateError> {
    use TemplateError::{Plain, Quoted};
    if text == b"{}" {
        return Ok(Vec::new());
    }
    let mut pieces = Vec::new();
    let mut literal = Vec::new();
    let mut numbered: Option<bool> = None;
    let mut at = 0;
    while at < text.len() {
        match text[at] {
            b'{' if text.get(at + 1) == Some(&b'{') => {
                literal.push(b'{');
                at += 2;
            }
            b'{' => {
                if at + 1 == text.len() {
                    return Err(Plain("Incomplete parameter or unescaped '{' at end of string."));
                }
                let Some(length) = text[at + 1..].iter().position(|&b| b == b'}') else {
                    return Err(Quoted("Incomplete parameter token at end of string.".into()));
                };
                let close = at + 1 + length;
                let token = &text[at + 1..close];
                if token.is_empty() {
                    return Err(Quoted(format!("Empty parameter token at [{close}]")));
                }
                let (name, format) = match token.iter().position(|&b| b == b':') {
                    Some(colon) => {
                        let (name, format) = (&token[..colon], &token[colon + 1..]);
                        if name.is_empty() {
                            return Err(Quoted(format!("Empty parameter name at [{}]", at + 1 + colon)));
                        }
                        if format.is_empty() {
                            return Err(Quoted(format!("Empty parameter format specifier at [{close}]")));
                        }
                        (name, Some(format))
                    }
                    None => (token, None),
                };
                let shown_name = || lossy(name).into_owned();
                let param = if name[0].is_ascii_digit() {
                    if !name.iter().all(u8::is_ascii_digit) {
                        return Err(Quoted(format!("Invalid parameter index \"{}\".", shown_name())));
                    }
                    let index = name
                        .iter()
                        .fold(0usize, |sum, &d| sum.saturating_mul(10).saturating_add((d - b'0') as usize));
                    if index == 0 {
                        return Err(Quoted(format!(
                            "Parameter index \"{}\" out of range. Parameter indexes must be > 0.",
                            shown_name()
                        )));
                    }
                    Param::Index(index)
                } else {
                    if !name.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_') {
                        return Err(Quoted(format!(
                            "Invalid parameter name \"{}\". Parameter names can only contain letters (A-Z, a-z), digits (0-9), and underscores (_).",
                            shown_name()
                        )));
                    }
                    Param::Name(name.to_vec())
                };
                let format = match format {
                    Some(fmt) => Format::named(fmt)
                        .ok_or_else(|| Quoted(format!("Unknown format specifier \"{}\"", lossy(fmt))))?,
                    None => Format::Default,
                };
                let is_numbered = matches!(param, Param::Index(_));
                match numbered {
                    Some(true) if !is_numbered => {
                        return Err(Quoted(format!(
                            "Inconsistent parameter types. Found named parameter \"{}\" after numeric parameter.",
                            shown_name()
                        )));
                    }
                    Some(false) if is_numbered => {
                        return Err(Quoted(format!(
                            "Inconsistent parameter types. Found numeric parameter \"{}\" after named parameter.",
                            shown_name()
                        )));
                    }
                    _ => numbered = Some(is_numbered),
                }
                if !literal.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut literal)));
                }
                pieces.push(Piece::Param(param, format));
                at = close + 1;
            }
            b'}' if text.get(at + 1) == Some(&b'}') => {
                literal.push(b'}');
                at += 2;
            }
            b'}' => return Err(Plain("Unescaped '}' at end of string, not part of a parameter token.")),
            byte => {
                literal.push(byte);
                at += 1;
            }
        }
    }
    if !literal.is_empty() {
        pieces.push(Piece::Text(literal));
    }
    Ok(pieces)
}

fn fixed(number: f64, precision: usize) -> String {
    if number.is_nan() {
        let bits = number.to_bits();
        let negative = bits >> 63 == 1;
        let quiet = bits & (1 << 51) != 0;
        let payload = bits & ((1 << 51) - 1);
        return match (negative, quiet, payload == 0) {
            (true, true, true) => "-nan(ind)",
            (false, true, _) => "nan",
            (true, true, false) => "-nan",
            (true, false, _) => "-nan(snan)",
            (false, false, _) => "nan(snan)",
        }
        .into();
    }
    if number.is_infinite() {
        return if number > 0.0 { "inf" } else { "-inf" }.into();
    }
    format!("{number:.precision$}")
}

fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(*n),
        Value::Integer(n) => Some(*n as f64),
        Value::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn language(locale: &[u8]) -> &[u8] {
    locale.split(|&b| b == b'-').next().unwrap_or_default()
}

mod formats {
    use super::*;

    struct Pattern {
        group: &'static str,
        decimal: &'static str,
        date: &'static str,
        time: &'static str,
    }

    const NBSP: &str = "\u{a0}";
    const DEFAULT: Pattern = Pattern {
        group: ",",
        decimal: ".",
        date: "yyyy-MM-dd",
        time: "HH:mm",
    };

    const LOCALES: &[(&str, Pattern)] = &[
        ("en-us", Pattern { group: ",", decimal: ".", date: "M/d/yyyy", time: "h:mm tt" }),
        ("en-gb", Pattern { group: ",", decimal: ".", date: "dd/MM/yyyy", time: "HH:mm" }),
        ("en-au", Pattern { group: ",", decimal: ".", date: "dd/MM/yyyy", time: "h:mm tt" }),
        ("en-ca", Pattern { group: ",", decimal: ".", date: "yyyy-MM-dd", time: "h:mm tt" }),
        ("es-es", Pattern { group: ".", decimal: ",", date: "dd/MM/yyyy", time: "HH:mm" }),
        ("es-mx", Pattern { group: ",", decimal: ".", date: "dd/MM/yyyy", time: "h:mm tt" }),
        ("pt-br", Pattern { group: ".", decimal: ",", date: "dd/MM/yyyy", time: "HH:mm" }),
        ("pt-pt", Pattern { group: NBSP, decimal: ",", date: "dd/MM/yyyy", time: "HH:mm" }),
        ("it-it", Pattern { group: ".", decimal: ",", date: "dd/MM/yyyy", time: "HH:mm" }),
        ("fr-fr", Pattern { group: NBSP, decimal: ",", date: "dd/MM/yyyy", time: "HH:mm" }),
        ("fr-ca", Pattern { group: NBSP, decimal: ",", date: "yyyy-MM-dd", time: "HH:mm" }),
        ("de-de", Pattern { group: ".", decimal: ",", date: "dd.MM.yyyy", time: "HH:mm" }),
        ("ru-ru", Pattern { group: NBSP, decimal: ",", date: "dd.MM.yyyy", time: "HH:mm" }),
        ("ja-jp", Pattern { group: ",", decimal: ".", date: "yyyy/MM/dd", time: "HH:mm" }),
        ("zh-cn", Pattern { group: ",", decimal: ".", date: "yyyy/M/d", time: "HH:mm" }),
        ("zh-tw", Pattern { group: ",", decimal: ".", date: "yyyy/M/d", time: "HH:mm" }),
        ("zh-hk", Pattern { group: ",", decimal: ".", date: "d/M/yyyy", time: "HH:mm" }),
        ("zh-sg", Pattern { group: ",", decimal: ".", date: "d/M/yyyy", time: "HH:mm" }),
        ("zh-cjv", DEFAULT),
        ("ar-001", Pattern { group: ",", decimal: ".", date: "d/M/yyyy", time: "HH:mm tt" }),
    ];

    const LANGUAGES: &[(&str, &str)] = &[
        ("en", "en-us"),
        ("es", "es-es"),
        ("fr", "fr-fr"),
        ("de", "de-de"),
        ("ar", "ar-001"),
        ("pt", "pt-br"),
        ("it", "it-it"),
        ("ja", "ja-jp"),
        ("ru", "ru-ru"),
        ("zh", "zh-cn"),
    ];

    fn pattern(locale: &[u8]) -> &'static Pattern {
        let exact = |id: &[u8]| LOCALES.iter().find(|(n, _)| n.as_bytes() == id).map(|(_, p)| p);
        if let Some(p) = exact(locale) {
            return p;
        }
        let lang = super::language(locale);
        LANGUAGES
            .iter()
            .find(|(n, _)| n.as_bytes() == lang)
            .and_then(|(_, id)| exact(id.as_bytes()))
            .unwrap_or(&DEFAULT)
    }

    pub fn number(locale: &[u8], number: f64) -> String {
        let f = super::fixed(number, 2);
        if !number.is_finite() {
            return f;
        }
        let pat = pattern(locale);
        let (sign, digits) = match f.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", f.as_str()),
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let mut out = String::from(sign);
        for (index, digit) in whole.chars().enumerate() {
            if index > 0 && (whole.len() - index) % 3 == 0 {
                out.push_str(pat.group);
            }
            out.push(digit);
        }
        out.push_str(pat.decimal);
        out.push_str(fraction);
        out
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Moment {
        year: i64,
        month: i64,
        day: i64,
        hour: i64,
        minute: i64,
        second: i64,
    }

    const LATEST: i64 = 2_147_483_646;

    pub fn epoch_seconds(number: f64) -> Result<Moment, String> {
        let rounded = number.round();
        let seconds = if rounded.is_finite()
            && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&rounded)
        {
            rounded as i64
        } else {
            0
        };
        if !(0..=LATEST).contains(&seconds) {
            return Err(format!(
                "Error interpreting number as a date/time ({}) out of range.\n",
                seconds as i32
            ));
        }
        Ok(utc(seconds))
    }

    fn utc(seconds: i64) -> Moment {
        let days = seconds.div_euclid(86_400);
        let time = seconds.rem_euclid(86_400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
        Moment {
            year,
            month,
            day,
            hour: time / 3600,
            minute: time / 60 % 60,
            second: time % 60,
        }
    }

    fn epoch(m: &Moment) -> i64 {
        let (year, month) = if m.month <= 2 {
            (m.year - 1, m.month + 9)
        } else {
            (m.year, m.month - 3)
        };
        let era = year.div_euclid(400);
        let yoe = year - era * 400;
        let doy = (153 * month + 2) / 5;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468 + m.day - 1;
        days * 86_400 + m.hour * 3600 + m.minute * 60 + m.second
    }

    pub fn iso_seconds(text: &[u8]) -> Result<Moment, String> {
        let shown = lossy(text);
        let form = || {
            format!("Error interpreting string as a date/time. ({shown})  Must be of the form YYYY-mm-ddTHH:MM:SSZ\n")
        };
        let shape = b"dddd-dd-ddTdd:dd:ddZ";
        if text.len() != shape.len()
            || !text
                .iter()
                .zip(shape)
                .all(|(&b, &w)| if w == b'd' { b.is_ascii_digit() } else { b == w })
        {
            return Err(form());
        }
        let field = |a: usize, b: usize| text[a..b].iter().fold(0i64, |s, &d| s * 10 + (d - b'0') as i64);
        let m = Moment {
            year: field(0, 4),
            month: field(5, 7),
            day: field(8, 10),
            hour: field(11, 13),
            minute: field(14, 16),
            second: field(17, 19),
        };
        let bounded = (1970..=2037).contains(&m.year)
            && (1..=12).contains(&m.month)
            && (1..=31).contains(&m.day)
            && m.hour < 24
            && m.minute < 60
            && m.second < 60;
        if !bounded {
            return Err(format!(
                "Error interpreting string as a date/time. ({shown})  Date/time fields failed bound check\n"
            ));
        }
        Ok(m)
    }

    struct Local {
        year: i64,
        month: i64,
        day: i64,
        hour: i64,
        minute: i64,
    }

    fn written(pat: &str, at: &Local) -> String {
        let mut out = String::new();
        let bytes = pat.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let letter = bytes[i];
            let run = bytes[i..].iter().take_while(|&&b| b == letter).count();
            let twelve = if at.hour % 12 == 0 { 12 } else { at.hour % 12 };
            let text = match (letter, run) {
                (b'y', _) => format!("{:04}", at.year),
                (b'M', 1) => at.month.to_string(),
                (b'M', _) => format!("{:02}", at.month),
                (b'd', 1) => at.day.to_string(),
                (b'd', _) => format!("{:02}", at.day),
                (b'h', 1) => twelve.to_string(),
                (b'h', _) => format!("{twelve:02}"),
                (b'H', 1) => at.hour.to_string(),
                (b'H', _) => format!("{:02}", at.hour),
                (b'm', _) => format!("{:02}", at.minute),
                (b't', _) => if at.hour < 12 { "AM" } else { "PM" }.to_string(),
                _ => String::from_utf8_lossy(&bytes[i..i + run]).into_owned(),
            };
            out.push_str(&text);
            i += run;
        }
        out
    }

    pub fn date(fmt: Format, locale: &[u8], m: Moment) -> String {
        let Moment {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } = m;
        match fmt {
            Format::DateTime => return format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"),
            Format::Iso8601 => return format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"),
            _ => {}
        }
        let local = match chrono::Local.timestamp_opt(epoch(&m), 0) {
            chrono::LocalResult::Single(l) | chrono::LocalResult::Ambiguous(l, _) => l,
            chrono::LocalResult::None => return String::new(),
        };
        let fields = Local {
            year: local.year() as i64,
            month: local.month() as i64,
            day: local.day() as i64,
            hour: local.hour() as i64,
            minute: local.minute() as i64,
        };
        let pat = pattern(locale);
        match fmt {
            Format::ShortDate => written(pat.date, &fields),
            Format::ShortTime => written(pat.time, &fields),
            _ => format!("{} {}", written(pat.date, &fields), written(pat.time, &fields)),
        }
    }
}

enum Arguments {
    None,
    NotTable,
    Array(Vec<Value>),
    Named(HashMap<Bytes, Value>),
}

fn lua_key_bytes(lua: &Lua, v: &Value) -> mlua::Result<Bytes> {
    match v {
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        Value::Integer(n) => Ok(n.to_string().into_bytes()),
        Value::Number(n) => Ok(n.to_string().into_bytes()),
        Value::Boolean(b) => Ok(if *b { b"true".to_vec() } else { b"false".to_vec() }),
        other => Ok(lua
            .coerce_string(other.clone())?
            .map(|s| s.as_bytes().to_vec())
            .unwrap_or_else(|| other.type_name().as_bytes().to_vec())),
    }
}

fn read_arguments(lua: &Lua, value: &Value) -> mlua::Result<Arguments> {
    let table = match value {
        Value::Nil => return Ok(Arguments::None),
        Value::Table(t) => t,
        _ => return Ok(Arguments::NotTable),
    };
    let border = table.raw_len();
    if border > 0 {
        let mut items = Vec::with_capacity(border.min(1 << 16));
        for i in 1..=border {
            items.push(table.raw_get::<Value>(i)?);
        }
        return Ok(Arguments::Array(items));
    }
    let mut named = HashMap::new();
    for pair in table.clone().pairs::<Value, Value>() {
        let (k, item) = pair?;
        named.insert(lua_key_bytes(lua, &k)?, item);
    }
    if named.is_empty() {
        return Ok(Arguments::Array(Vec::new()));
    }
    Ok(Arguments::Named(named))
}

impl Arguments {
    fn get(&self, param: &Param) -> Result<&Value, String> {
        let range = |index: usize, items: &[Value]| {
            if items.is_empty() {
                format!("Parameter index \"{index}\" was out of range of empty array")
            } else {
                format!("Parameter index \"{index}\" was out of range [1-{}]", items.len())
            }
        };
        match (self, param) {
            (Arguments::None, _) => Err("Found parameter token, but had no parameters".into()),
            (Arguments::NotTable, _) => Err("Found parameter token but parameters was not a table".into()),
            (Arguments::Array(items), Param::Index(idx)) => items.get(idx - 1).ok_or_else(|| range(*idx, items)),
            (Arguments::Array(items), Param::Name(_)) => Err(range(0, items)),
            (Arguments::Named(_), Param::Index(_)) => {
                Err("Expected array table, but table contained named arguments.".into())
            }
            (Arguments::Named(named), Param::Name(name)) => named
                .get(name)
                .ok_or_else(|| format!("Parameter name \"{}\" not found in table", lossy(name))),
        }
    }
}

fn cast_param_text(lua: &Lua, v: &Value) -> Result<Bytes, String> {
    match v {
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        Value::Integer(n) => Ok(n.to_string().into_bytes()),
        Value::Number(n) => Ok(crate::ltypes::fmt_g(*n, 14).into_bytes()),
        Value::Boolean(b) => Ok(if *b { b"true".to_vec() } else { b"false".to_vec() }),
        Value::Nil => Ok(b"nil".to_vec()),
        other => match lua.coerce_string(other.clone()) {
            Ok(Some(s)) => Ok(s.as_bytes().to_vec()),
            _ => Ok(crate::cmeta::lua_typeof(lua, other).into_bytes()),
        },
    }
}

fn format_value(
    lua: &Lua,
    value: &Value,
    fmt: Format,
    locale: &[u8],
    translate: &dyn Fn(&[u8]) -> Bytes,
) -> Result<Bytes, String> {
    let needs_num = |n: &str| format!("Format type {n} requires numerical parameter.\n");
    Ok(match fmt {
        Format::Default => match value {
            Value::String(s) => s.as_bytes().to_vec(),
            Value::Number(_) | Value::Integer(_) => fixed(numeric(value).unwrap_or(0.0), 2).into_bytes(),
            Value::Boolean(b) => if *b { b"1".to_vec() } else { b"0".to_vec() },
            Value::Nil => b"nil".to_vec(),
            other => cast_param_text(lua, other)?,
        },
        Format::Int => fixed(numeric(value).ok_or_else(|| needs_num("int"))?, 0).into_bytes(),
        Format::Fixed => fixed(numeric(value).ok_or_else(|| needs_num("fixed"))?, 2).into_bytes(),
        Format::Num => formats::number(locale, numeric(value).ok_or_else(|| needs_num("num"))?).into_bytes(),
        Format::Hex | Format::HexUpper => {
            let number = numeric(value).ok_or_else(|| needs_num("hex/HEX"))?;
            if number.is_nan() {
                return Err("Format type hex/HEX received nan parameter\n".into());
            }
            if !(-9_223_372_036_854_775_808.0..=18_446_744_073_709_551_616.0).contains(&number) {
                return Err(format!(
                    "Number out of range for hex/HEX format ({})\n",
                    fixed(number, 6)
                ));
            }
            let bits = if number < 0.0 {
                number as i64 as u64
            } else if number < 18_446_744_073_709_551_616.0 {
                number as u64
            } else {
                1 << 63
            };
            if fmt == Format::Hex {
                format!("{bits:x}")
            } else {
                format!("{bits:X}")
            }
            .into_bytes()
        }
        Format::DateTime
        | Format::ShortDateTime
        | Format::ShortDate
        | Format::ShortTime
        | Format::Iso8601 => {
            let moment = match value {
                Value::String(s) => formats::iso_seconds(&s.as_bytes())?,
                other => match numeric(other) {
                    Some(n) => formats::epoch_seconds(n)?,
                    None => {
                        return Err(
                            "Format string date/time parameters are encoded as numbers (seconds since Epoch) or iso8601 strings.\n"
                                .into(),
                        );
                    }
                },
            };
            formats::date(fmt, locale, moment).into_bytes()
        }
        Format::Translate => translate(&cast_param_text(lua, value)?),
    })
}

fn render(
    lua: &Lua,
    pieces: &[Piece],
    arguments: &Arguments,
    locale: &[u8],
    translate: &dyn Fn(&[u8]) -> Bytes,
) -> Result<Bytes, String> {
    let mut out = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Text(t) => out.extend_from_slice(t),
            Piece::Param(param, fmt) => {
                let value = arguments.get(param)?;
                let written = format_value(lua, value, *fmt, locale, translate)?;
                out.extend(written);
            }
        }
    }
    Ok(out)
}

/// Public helper for formatting a pattern with `args` under `"en-us"`.
pub fn format(lua: &Lua, pattern: &str, args: &Value) -> Result<String, String> {
    let pieces = parse_template(pattern.as_bytes()).map_err(|e| e.message())?;
    let arguments = read_arguments(lua, args).map_err(|e| e.to_string())?;
    let out = render(lua, &pieces, &arguments, b"en-us", &|t| t.to_vec())?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

// ------------------------------------------------------------ cache & IO

fn ensure_cached(lua: &Lua, r: Ref) -> mlua::Result<()> {
    let cur_gen = CONTENTS_GEN.load(Ordering::Relaxed);
    {
        let st = state(lua)?;
        if let Some(c) = st.cache.get(&r) {
            if c.gen == cur_gen {
                return Ok(());
            }
        }
    }
    let text_opt: Option<String> = {
        let w = world(lua)?;
        let d = w.d();
        let raw_ref = d
            .dom
            .get_by_ref(r)
            .and_then(|i| i.properties.get(&rbx_dom_weak::ustr("Contents")))
            .and_then(|v| match v {
                Variant::String(s) => Some(s.as_str()),
                _ => None,
            })
            .unwrap_or("");
        let mut st = state(lua)?;
        if let Some(c) = st.cache.get_mut(&r) {
            if c.raw == raw_ref {
                c.gen = cur_gen;
                return Ok(());
            }
        }
        Some(raw_ref.to_string())
    };
    let text = text_opt.unwrap_or_default();
    let entries = if text.trim().is_empty() {
        Entries::default()
    } else {
        parse(&text).unwrap_or_default()
    };
    state(lua)?
        .cache
        .insert(r, CachedTable::from_entries(cur_gen, text, entries));
    Ok(())
}

pub fn entries_of(lua: &Lua, r: Ref) -> mlua::Result<Entries> {
    ensure_cached(lua, r)?;
    Ok(state(lua)?
        .cache
        .get(&r)
        .map(|c| c.entries.clone())
        .unwrap_or_default())
}

fn save(lua: &Lua, r: Ref, entries: Entries) -> mlua::Result<()> {
    let raw = serialize(&entries);
    // Studio's LocalizationTable writes Contents silently (no Changed event).
    {
        let mut w = world(lua)?;
        if let Some(inst) = w.dm().dom.get_by_ref_mut(r) {
            inst.properties
                .insert(rbx_dom_weak::ustr("Contents"), Variant::String(raw.clone()));
        }
    }
    let cur_gen = CONTENTS_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    state(lua)?
        .cache
        .insert(r, CachedTable::from_entries(cur_gen, raw, entries));
    Ok(())
}

fn s_arg(args: &MultiValue, i: usize) -> mlua::Result<Bytes> {
    match arg(args, i) {
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        Value::Number(n) => Ok(crate::ltypes::fmt_g(n, 14).into_bytes()),
        Value::Integer(n) => Ok(n.to_string().into_bytes()),
        Value::Nil => Err(rt_err(format!("Argument {i} missing or nil"))),
        _ => Err(rt_err("Unable to cast value to std::string")),
    }
}

fn is_table_empty(t: &Table) -> bool {
    t.clone().pairs::<Value, Value>().next().is_none()
}

fn entries_to_lua(lua: &Lua, entries: &Entries) -> mlua::Result<Table> {
    let list = lua.create_table_with_capacity(entries.len(), 0)?;
    for e in entries.iter() {
        let item = lua.create_table_with_capacity(0, 5)?;
        item.raw_set("Key", lua.create_string(&e.key)?)?;
        item.raw_set("Source", lua.create_string(&e.source)?)?;
        item.raw_set("Context", lua.create_string(&e.context)?)?;
        item.raw_set("Example", lua.create_string(&e.example)?)?;
        let vals = lua.create_table_with_capacity(0, e.values.len())?;
        for (k, v) in &e.values {
            vals.raw_set(lua.create_string(k)?, lua.create_string(shown(v))?)?;
        }
        item.raw_set("Values", vals)?;
        list.raw_push(item)?;
    }
    Ok(list)
}

fn entries_from_lua(lua: &Lua, v: &Value) -> mlua::Result<Entries> {
    let Value::Table(list) = v else {
        return Err(rt_err("entries was not an array."));
    };
    let border = list.raw_len();
    if border == 0 && !is_table_empty(list) {
        return Err(rt_err("entries was not an array."));
    }
    let mut builder = Builder::default();
    for index in 1..=border {
        let item: Value = list.raw_get(index)?;
        let fields = match item {
            Value::Table(f) if f.raw_len() == 0 && !is_table_empty(&f) => f,
            _ => return Err(rt_err(format!("Entry at index {index} was not a table."))),
        };
        let invalid = |msg: String| format!("Entry at index {index} had invalid Key/Source/Context: {msg}");
        let field = |name: &str| -> mlua::Result<Option<Bytes>> {
            match fields.raw_get::<Value>(name)? {
                Value::Nil => Ok(Some(Vec::new())),
                Value::String(s) => Ok(Some(s.as_bytes().to_vec())),
                _ => Ok(None),
            }
        };
        let mut texts = Vec::with_capacity(3);
        for name in ["Key", "Source", "Context"] {
            match field(name)? {
                Some(t) => texts.push(t),
                None => {
                    return Err(rt_err(invalid(format!(
                        "Entry at index {index} \"{name}\" was not a string."
                    ))));
                }
            }
        }
        let (key, source, context) = (&texts[0], source_text(&texts[1]), &texts[2]);
        if key.is_empty() && source.is_empty() {
            return Err(rt_err(invalid(
                "Cannot create entry with empty source text and no key.".into(),
            )));
        }
        if let Err(problem) = parse_template(source) {
            return Err(rt_err(invalid(problem.text(source))));
        }
        let mut entry = Entry::new(key, source, context);
        entry.example = field("Example")?
            .ok_or_else(|| rt_err(format!("Entry at index {index} \"Example\" was not a string.")))?;
        let values = match fields.raw_get::<Value>("Values")? {
            Value::Nil => return Err(rt_err(format!("Entry at index {index} had was missing \"Values\"."))),
            Value::Table(vals) if vals.raw_len() == 0 => vals,
            _ => return Err(rt_err(format!("Entry at index {index} [\"Values\"] was not a table."))),
        };
        let mut pairs = Vec::new();
        for pair in values.pairs::<Value, Value>() {
            let (k, val) = pair?;
            pairs.push((lua_key_bytes(lua, &k)?, val));
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, val) in pairs {
            let Value::String(s) = val else {
                return Err(rt_err(format!(
                    "Entry at index {index} \"{}\" was not a string.",
                    lossy(&name)
                )));
            };
            let id = normalize_locale(&name);
            if !id.is_empty() && entry.value(&id).is_none() {
                entry.set_value(id, s.as_bytes().to_vec());
            }
        }
        builder.add(entry, index).map_err(rt_err)?;
    }
    Ok(builder.done())
}

// --------------------------------------------------------------- lookups

fn tables_for(lua: &Lua, t: &Translator) -> mlua::Result<Vec<Ref>> {
    let w = world(lua)?;
    let d = w.d();
    let is_table = |r: Ref| d.dom.get_by_ref(r).is_some_and(|i| i.class == "LocalizationTable");
    if let Some(table) = t.table {
        let mut chain = Vec::new();
        let mut cur = is_table(table).then_some(table);
        while let Some(r) = cur {
            chain.push(r);
            let p = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or(Ref::none());
            cur = (p.is_some() && is_table(p)).then_some(p);
        }
        return Ok(chain);
    }
    let Some(svc) = d.find_child(d.dom.root_ref(), "LocalizationService") else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    let mut stack: Vec<(Ref, bool)> = d
        .dom
        .get_by_ref(svc)
        .map(|i| {
            i.children()
                .iter()
                .rev()
                .copied()
                .filter(|&c| is_table(c))
                .map(|c| (c, false))
                .collect()
        })
        .unwrap_or_default();
    while let Some((r, expanded)) = stack.pop() {
        if expanded {
            found.push(r);
            continue;
        }
        stack.push((r, true));
        if let Some(i) = d.dom.get_by_ref(r) {
            stack.extend(
                i.children()
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&c| is_table(c))
                    .map(|c| (c, false)),
            );
        }
    }
    Ok(found)
}

fn translation<'a>(entry: &'a Entry, locale: &[u8]) -> Option<&'a [u8]> {
    let found = |loc: &[u8]| entry.value(loc).filter(|t| !t.is_empty());
    if let Some(t) = found(locale) {
        return Some(t);
    }
    let lang = language(locale);
    if lang.is_empty() || (lang == b"zh" && !matches!(locale, b"zh-cn" | b"zh-tw" | b"zh-hk" | b"zh-sg")) {
        return None;
    }
    if let Some(t) = found(lang) {
        return Some(t);
    }
    let paired: &[u8] = match locale {
        b"es-es" => b"es-mx",
        b"fr-fr" => b"fr-ca",
        b"zh-hk" => b"zh-tw",
        _ => b"",
    };
    if !paired.is_empty() {
        if let Some(t) = found(paired) {
            return Some(t);
        }
    }
    entry
        .values
        .iter()
        .find(|(held, text)| {
            !text.is_empty() && held.len() > lang.len() && held.starts_with(lang) && held[lang.len()] == b'-'
        })
        .map(|(_, text)| text.as_slice())
}

fn reads_source(locale: &[u8], source_loc: &[u8]) -> bool {
    language(locale) == language(source_loc)
}

fn source_locale_of(lua: &Lua, r: Ref) -> Bytes {
    match world(lua).ok().and_then(|w| w.d().prop(r, "SourceLocaleId")) {
        Some(Variant::String(s)) => normalize_locale(s.as_bytes()),
        _ => b"en-us".to_vec(),
    }
}

fn context_score(context: &[u8], path: &[u8]) -> (usize, usize) {
    if context.is_empty() {
        return (0, 0);
    }
    context
        .rsplit(|&b| b == b'.')
        .zip(path.rsplit(|&b| b == b'.'))
        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
        .fold((0, 0), |(names, exact), (a, b)| (names + 1, exact + usize::from(a == b)))
}

fn translate_text(lua: &Lua, tables: &[Ref], text: &[u8], path: &[u8], locale: &[u8]) -> mlua::Result<Bytes> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    for &r in tables {
        ensure_cached(lua, r)?;
        let found: Option<Bytes> = {
            let st = state(lua)?;
            if let Some(c) = st.cache.get(&r) {
                if let Some(&g) = c.by_source.get(text) {
                    let mut best: Option<((usize, usize), &[u8])> = None;
                    for entry in &c.entries.groups[g].entries {
                        if let Some(v) = translation(entry, locale).filter(|v| parse_template(v).is_ok()) {
                            let score = context_score(&entry.context, path);
                            if best.is_none_or(|(held, _)| score >= held) {
                                best = Some((score, v));
                            }
                        }
                    }
                    best.map(|(_, v)| v.to_vec())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(v) = found {
            return Ok(v);
        }
        let has_group = state(lua)?
            .cache
            .get(&r)
            .is_some_and(|c| c.by_source.contains_key(text));
        if has_group && reads_source(locale, &source_locale_of(lua, r)) {
            return Ok(text.to_vec());
        }
    }
    Ok(text.to_vec())
}

pub fn new_translator(lua: &Lua, table: Option<Ref>, locale: &str) -> mlua::Result<Value> {
    let r = crate::runtime::ext::create_any(lua, "Translator")?;
    if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
        i.name = "Instance".into();
    }
    let norm = String::from_utf8_lossy(&normalize_locale(locale.as_bytes())).into_owned();
    state(lua)?.translators.insert(
        r,
        Translator {
            table,
            locale: norm,
        },
    );
    inst_value(lua, r)
}

fn find_or_make(entries: &mut Entries, key: &[u8], source: &[u8], context: &[u8]) -> Result<At, (String, bool)> {
    if let Some(at) = entries.find(key, source, context) {
        return Ok(at);
    }
    let source = source_text(source);
    if key.is_empty() && source.is_empty() {
        return Err(("Cannot create entry with empty source text and no key.".into(), false));
    }
    parse_template(source).map_err(|p| (p.text(source), false))?;
    Ok(entries.insert(Entry::new(key, source, context)))
}

fn modify(
    entries: &mut Entries,
    key: &[u8],
    source: &[u8],
    context: &[u8],
    edit: impl Fn(&mut Entry),
) -> Result<(), (String, bool)> {
    let at = find_or_make(entries, key, source, context)?;
    let mut changed = entries.at(at).clone();
    edit(&mut changed);
    if entries
        .find(&changed.key, &changed.source, &changed.context)
        .is_some_and(|other| other != at)
    {
        return Err(("The modified entry would conflict with an existing entry.".into(), true));
    }
    if entries.refile(at, edit).is_err() {
        return Err(("Failed to add entry to index after modifying.".into(), true));
    }
    Ok(())
}

/// Zero-Lua-overhead `AutoLocalize` lookup for GUI text rendering (`TextLabel` /
/// `TextButton` / `TextBox` placeholder). Fast-returns `None` when `AutoLocalize`
/// is disabled on `r` (or any ancestor) or when no `LocalizationTable` is present.
pub fn auto_localize(d: &Document, r: Ref, source: &str) -> Option<String> {
    if source.is_empty() {
        return None;
    }
    let svc = d.find_child(d.dom.root_ref(), "LocalizationService")?;
    let is_table = |x: Ref| d.dom.get_by_ref(x).is_some_and(|i| i.class == "LocalizationTable");
    // Walk ancestors for `AutoLocalize == false` and optional `RootLocalizationTable`.
    let mut root_table: Option<Ref> = None;
    let mut cur = r;
    for _ in 0..64 {
        if cur.is_none() {
            break;
        }
        if matches!(d.prop(cur, "AutoLocalize"), Some(Variant::Bool(false))) {
            return None;
        }
        if root_table.is_none() {
            if let Some(Variant::Ref(t)) = d.prop(cur, "RootLocalizationTable") {
                if t.is_some() && is_table(t) {
                    root_table = Some(t);
                }
            }
        }
        let Some(p) = d.dom.get_by_ref(cur).map(|i| i.parent()) else { break };
        cur = p;
    }
    // Collect candidate tables (RootLocalizationTable chain or LocalizationService children).
    let mut tables: Vec<Ref> = Vec::new();
    if let Some(t) = root_table {
        let mut c = Some(t);
        while let Some(x) = c {
            tables.push(x);
            let p = d.dom.get_by_ref(x).map(|i| i.parent()).unwrap_or(Ref::none());
            c = (p.is_some() && is_table(p)).then_some(p);
        }
    } else if let Some(si) = d.dom.get_by_ref(svc) {
        let mut stack: Vec<Ref> = si.children().iter().rev().copied().filter(|&c| is_table(c)).collect();
        while let Some(t) = stack.pop() {
            tables.push(t);
            if let Some(ti) = d.dom.get_by_ref(t) {
                stack.extend(ti.children().iter().rev().copied().filter(|&c| is_table(c)));
            }
        }
    }
    if tables.is_empty() {
        return None;
    }
    let locale_str = match d.prop(svc, "RobloxLocaleId") {
        Some(Variant::String(s)) if !s.is_empty() => s,
        _ => "en-us".to_string(),
    };
    let locale = locale_str.as_bytes();
    let src_bytes = source.as_bytes();

    static GUI_LOC_CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<(u64, Ref), (u64, CachedTable)>>> =
        std::sync::OnceLock::new();
    let mut cache = GUI_LOC_CACHE
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache.len() > 256 {
        cache.retain(|(id, _), _| *id == d.id);
    }

    for &tref in &tables {
        let raw = match d.prop(tref, "Contents") {
            Some(Variant::String(s)) if !s.is_empty() => s,
            _ => continue,
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&raw, &mut h);
        let sig = std::hash::Hasher::finish(&h);
        let entry = cache.entry((d.id, tref));
        let cached = match entry {
            std::collections::hash_map::Entry::Occupied(o) if o.get().0 == sig => &o.into_mut().1,
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let entries = parse_bytes(raw.as_bytes()).unwrap_or_default();
                *o.get_mut() = (sig, CachedTable::from_entries(0, String::new(), entries));
                &o.into_mut().1
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                let entries = parse_bytes(raw.as_bytes()).unwrap_or_default();
                &v.insert((sig, CachedTable::from_entries(0, String::new(), entries))).1
            }
        };
        if let Some(&g) = cached.by_source.get(src_bytes) {
            for e in &cached.entries.groups[g].entries {
                if let Some(val) = translation(e, locale) {
                    if let Ok(s) = std::str::from_utf8(val) {
                        if s != source {
                            return Some(s.to_owned());
                        }
                        return None;
                    }
                }
            }
        }
    }
    None
}

pub const METHODS: &[(&str, &str)] = &[
    ("GetContents", "LocalizationTable"),
    ("SetContents", "LocalizationTable"),
    ("GetEntries", "LocalizationTable"),
    ("SetEntries", "LocalizationTable"),
    ("GetString", "LocalizationTable"),
    ("GetTranslator", "LocalizationTable"),
    ("SetEntry", "LocalizationTable"),
    ("SetEntryValue", "LocalizationTable"),
    ("SetEntryKey", "LocalizationTable"),
    ("SetEntrySource", "LocalizationTable"),
    ("SetEntryContext", "LocalizationTable"),
    ("SetEntryExample", "LocalizationTable"),
    ("RemoveEntry", "LocalizationTable"),
    ("RemoveEntryValue", "LocalizationTable"),
    ("RemoveKey", "LocalizationTable"),
    ("RemoveTargetLocale", "LocalizationTable"),
    ("FormatByKey", "Translator"),
    ("Translate", "Translator"),
    ("RobloxOnlyTranslate", "Translator"),
    ("Clone", "Translator"),
    ("GetTableEntries", "LocalizationService"),
    ("GetCorescriptLocalizations", "LocalizationService"),
];

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if !METHODS.iter().any(|(m, _)| *m == name) {
        return None;
    }
    if name == "Clone" {
        let is_translator = world(lua)
            .ok()
            .and_then(|w| w.d().class_of(this))
            .is_some_and(|c| c == "Translator");
        if !is_translator {
            return None;
        }
    }
    Some(call_inner(lua, name, this, args))
}

fn one(v: Value) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![v]))
}

fn call_inner(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let edit_entries = |f: &mut dyn FnMut(&mut Entries) -> Result<(), (String, bool)>| -> mlua::Result<MultiValue> {
        let mut e = entries_of(lua, this)?;
        let outcome = f(&mut e);
        if !matches!(outcome, Err((_, false))) {
            save(lua, this, e)?;
        }
        match outcome {
            Ok(()) => Ok(MultiValue::new()),
            Err((msg, _)) => Err(rt_err(msg)),
        }
    };
    match name {
        "Clone" => one(Value::Nil),
        "GetContents" => {
            let e = entries_of(lua, this)?;
            one(Value::String(lua.create_string(serialize(&e))?))
        }
        "SetContents" => {
            let text = s_arg(args, 1)?;
            let e = parse_bytes(&text).map_err(rt_err)?;
            save(lua, this, e)?;
            Ok(MultiValue::new())
        }
        "GetEntries" => {
            let e = entries_of(lua, this)?;
            one(Value::Table(entries_to_lua(lua, &e)?))
        }
        "SetEntries" => {
            let a1 = arg(args, 1);
            if a1.is_nil() {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let e = entries_from_lua(lua, &a1)?;
            save(lua, this, e)?;
            Ok(MultiValue::new())
        }
        "GetString" => {
            let wanted = normalize_locale(&s_arg(args, 1)?);
            let key = s_arg(args, 2)?;
            ensure_cached(lua, this)?;
            let val: Option<Result<Bytes, String>> = {
                let st = state(lua)?;
                st.cache.get(&this).map(|c| {
                    let Some(&at) = c.by_key.get(&key) else {
                        return Err(format!(
                            "LocalizationTable does not contain key \"{}\"",
                            lossy(&key)
                        ));
                    };
                    let e = c.entries.at(at);
                    match e.value(&wanted) {
                        Some(v) => Ok(shown(v).to_vec()),
                        None => Err(format!(
                            "LocalizationTable entry with key \"{}\" does not contain locale \"{}\"",
                            lossy(&key),
                            lossy(&wanted)
                        )),
                    }
                })
            };
            match val {
                Some(Ok(v)) => one(Value::String(lua.create_string(v)?)),
                Some(Err(msg)) => Err(rt_err(msg)),
                None => Err(rt_err(format!(
                    "LocalizationTable does not contain key \"{}\"",
                    lossy(&key)
                ))),
            }
        }
        "GetTranslator" => {
            let loc = s_arg(args, 1)?;
            one(new_translator(lua, Some(this), &lossy(&loc))?)
        }
        "SetEntry" => {
            let key = s_arg(args, 1)?;
            let id = normalize_locale(&s_arg(args, 2)?);
            let text = s_arg(args, 3)?;
            if let Err(problem) = parse_template(&text) {
                return Err(rt_err(problem.message()));
            }
            edit_entries(&mut |e| {
                let at = find_or_make(e, &key, b"", b"")?;
                if !id.is_empty() {
                    e.at_mut(at).set_value(id.clone(), text.clone());
                }
                Ok(())
            })
        }
        "SetEntryValue" => {
            let key = s_arg(args, 1)?;
            let source = s_arg(args, 2)?;
            let context = s_arg(args, 3)?;
            let id = normalize_locale(&s_arg(args, 4)?);
            let text = s_arg(args, 5)?;
            if let Err(problem) = parse_template(&text) {
                return Err(rt_err(problem.message()));
            }
            edit_entries(&mut |e| {
                let at = find_or_make(e, &key, &source, &context)?;
                if !id.is_empty() {
                    e.at_mut(at).set_value(id.clone(), text.clone());
                }
                Ok(())
            })
        }
        "SetEntryKey" | "SetEntrySource" | "SetEntryContext" => {
            let key = s_arg(args, 1)?;
            let source = s_arg(args, 2)?;
            let context = s_arg(args, 3)?;
            let new_val = s_arg(args, 4)?;
            if name == "SetEntrySource" {
                if let Err(problem) = parse_template(&new_val) {
                    return Err(rt_err(problem.text(&new_val)));
                }
            }
            edit_entries(&mut |e| {
                if name == "SetEntrySource" && e.find(&key, &source, &context).is_none() {
                    find_or_make(e, &key, &new_val, &context)?;
                    return Ok(());
                }
                modify(e, &key, &source, &context, |entry| match name {
                    "SetEntryContext" => entry.context = new_val.clone(),
                    "SetEntryKey" => entry.key = new_val.clone(),
                    _ => entry.source = new_val.clone(),
                })
            })
        }
        "SetEntryExample" => {
            let key = s_arg(args, 1)?;
            let source = s_arg(args, 2)?;
            let context = s_arg(args, 3)?;
            let example = s_arg(args, 4)?;
            edit_entries(&mut |e| {
                if let Some(at) = e.find(&key, &source, &context) {
                    e.at_mut(at).example = example.clone();
                }
                Ok(())
            })
        }
        "RemoveEntry" => {
            let key = s_arg(args, 1)?;
            let source = s_arg(args, 2)?;
            let context = s_arg(args, 3)?;
            edit_entries(&mut |e| {
                if let Some(at) = e.find(&key, &source, &context) {
                    e.remove(at);
                }
                Ok(())
            })
        }
        "RemoveEntryValue" => {
            let key = s_arg(args, 1)?;
            let source = s_arg(args, 2)?;
            let context = s_arg(args, 3)?;
            let id = normalize_locale(&s_arg(args, 4)?);
            edit_entries(&mut |e| {
                if let Some(at) = e.find(&key, &source, &context) {
                    e.at_mut(at).remove_value(&id);
                }
                Ok(())
            })
        }
        "RemoveKey" => {
            let key = s_arg(args, 1)?;
            edit_entries(&mut |e| {
                if !key.is_empty() {
                    if let Some(at) = e.find_key(&key) {
                        e.remove(at);
                    }
                }
                Ok(())
            })
        }
        "RemoveTargetLocale" => {
            // Studio does not lowercase RemoveTargetLocale's argument.
            let id = s_arg(args, 1)?;
            edit_entries(&mut |e| {
                for group in &mut e.groups {
                    for entry in &mut group.entries {
                        entry.remove_value(&id);
                    }
                }
                Ok(())
            })
        }
        "FormatByKey" => {
            let key = s_arg(args, 1)?;
            let given = read_arguments(lua, &arg(args, 2))?;
            let t = state(lua)?
                .translators
                .get(&this)
                .cloned()
                .unwrap_or(Translator {
                    table: None,
                    locale: "en-us".into(),
                });
            if world(lua)?.destroyed.contains(&this) {
                return Err(rt_err(format!("Key {} not found for locale {}", lossy(&key), t.locale)));
            }
            let wanted = normalize_locale(t.locale.as_bytes());
            let tables = tables_for(lua, &t)?;
            let mut matched: Option<Bytes> = None;
            for &r in &tables {
                ensure_cached(lua, r)?;
                let found = {
                    let st = state(lua)?;
                    st.cache.get(&r).and_then(|c| {
                        let &at = c.by_key.get(&key)?;
                        let e = c.entries.at(at);
                        if let Some(v) = translation(e, &wanted) {
                            return Some((Some(v.to_vec()), None));
                        }
                        if !e.source.is_empty() {
                            return Some((None, Some(e.source.clone())));
                        }
                        None
                    })
                };
                if let Some((direct, src_fallback)) = found {
                    if let Some(v) = direct {
                        matched = Some(v);
                        break;
                    }
                    if let Some(src) = src_fallback {
                        if reads_source(&wanted, &source_locale_of(lua, r)) {
                            matched = Some(src);
                            break;
                        }
                    }
                }
            }
            let Some(text) = matched else {
                return Err(rt_err(format!("Key {} not found for locale {}", lossy(&key), t.locale)));
            };
            let pieces = parse_template(&text).map_err(|p| rt_err(p.message()))?;
            let translate = |input: &[u8]| translate_text(lua, &tables, input, b"", &wanted).unwrap_or_else(|_| input.to_vec());
            let written = render(lua, &pieces, &given, &wanted, &translate).map_err(rt_err)?;
            one(Value::String(lua.create_string(written)?))
        }
        "Translate" | "RobloxOnlyTranslate" => {
            let a1 = arg(args, 1);
            let ctx = match opt_inst(&a1) {
                Some(r) => r,
                None => {
                    return Err(rt_err(match &a1 {
                        Value::Nil | Value::Thread(_) => "Context must be an Instance.",
                        other => match crate::cmeta::lua_typeof(lua, other).as_str() {
                            "Enum" | "Enums" | "userdata" => "Context must be an Instance.",
                            _ => "Unable to cast value to Object",
                        },
                    }));
                }
            };
            let text = s_arg(args, 2)?;
            let t = state(lua)?
                .translators
                .get(&this)
                .cloned()
                .unwrap_or(Translator {
                    table: None,
                    locale: "en-us".into(),
                });
            let wanted = normalize_locale(t.locale.as_bytes());
            let tables = tables_for(lua, &t)?;
            let path = world(lua)?.full_name(ctx);
            let out = translate_text(lua, &tables, &text, path.as_bytes(), &wanted)?;
            one(Value::String(lua.create_string(out)?))
        }
        "GetTableEntries" => {
            let a1 = arg(args, 1);
            if !a1.is_nil() && opt_inst(&a1).is_none() {
                return Err(rt_err("Unable to cast value to Object"));
            }
            let t = Translator {
                table: None,
                locale: String::new(),
            };
            let out = lua.create_table()?;
            for r in tables_for(lua, &t)? {
                let e = entries_of(lua, r)?;
                out.raw_push(entries_to_lua(lua, &e)?)?;
            }
            // Experience's own cloud table (empty offline).
            out.raw_push(lua.create_table()?)?;
            one(Value::Table(out))
        }
        "GetCorescriptLocalizations" => {
            let refs: Vec<Ref> = {
                let w = world(lua)?;
                let d = w.d();
                let root = d.dom.root_ref();
                d.find_child(root, "CoreGui")
                    .and_then(|cg| d.dom.get_by_ref(cg))
                    .map(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .filter(|c| d.class_of(*c).is_some_and(|k| k == "LocalizationTable"))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let out = lua.create_table()?;
            for r in refs {
                out.raw_push(inst_value(lua, r)?)?;
            }
            one(Value::Table(out))
        }
        _ => Ok(MultiValue::new()),
    }
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    match (class, key) {
        ("Translator", "LocaleId") => {
            let l = state(lua)?
                .translators
                .get(&r)
                .map(|t| t.locale.clone())
                .unwrap_or_else(|| "en-us".into());
            Ok(Some(Value::String(lua.create_string(l)?)))
        }
        ("LocalizationService", "RobloxLocaleId" | "SystemLocaleId") => {
            Ok(Some(Value::String(lua.create_string("en-us")?)))
        }
        ("LocalizationTable", "DevelopmentLanguage") => {
            let s = source_locale_of(lua, r);
            Ok(Some(Value::String(lua.create_string(s)?)))
        }
        ("LocalizationTable", "Root") => {
            let v = match world(lua)?.d().prop(r, "Root") {
                Some(Variant::Ref(x)) if !x.is_none() => Some(x),
                _ => None,
            };
            Ok(Some(opt_ref_value(lua, v)?))
        }
        _ => Ok(None),
    }
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    if class == "LocalizationTable" && key == "Root" {
        let v = match value {
            Value::Nil => Ref::none(),
            v => opt_inst(v).ok_or_else(|| rt_err("Unable to assign property Root. Object expected"))?,
        };
        store_prop(lua, r, "Root", Variant::Ref(v))?;
        return Ok(true);
    }
    if class == "LocalizationTable" && matches!(key, "SourceLocaleId" | "DevelopmentLanguage") {
        let raw = match value {
            Value::String(s) => s.as_bytes().to_vec(),
            Value::Integer(n) => n.to_string().into_bytes(),
            Value::Number(n) => crate::ltypes::fmt_g(*n, 14).into_bytes(),
            other => {
                return Err(rt_err(format!(
                    "Unable to assign property {key}. string expected, got {}",
                    crate::cmeta::lua_typeof(lua, other)
                )));
            }
        };
        let norm = String::from_utf8_lossy(&normalize_locale(&raw)).into_owned();
        store_prop(lua, r, "SourceLocaleId", Variant::String(norm))?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contents_round_trip_in_studio_order() {
        let e = parse(r#"[{"source":"Play","values":{"es":"Juega"}},{"key":"g","context":"c","source":"Hi","values":{"es":"Hola"}}]"#).unwrap();
        assert_eq!(
            serialize(&e),
            r#"[{"source":"Play","values":{"es":"Juega"}},{"key":"g","context":"c","source":"Hi","values":{"es":"Hola"}}]"#
        );
        assert_eq!(parse("xx").unwrap_err(), "JSON parse error: Unspecific syntax error.");
    }

    #[test]
    fn format_matches_studio() {
        let lua = Lua::new();
        let named = lua.create_table().unwrap();
        named.set("name", "Bob").unwrap();
        assert_eq!(format(&lua, "Hola {name}", &Value::Table(named.clone())).unwrap(), "Hola Bob");
        let pos = lua.create_table().unwrap();
        pos.raw_push("Al").unwrap();
        assert_eq!(format(&lua, "Salut {1}", &Value::Table(pos)).unwrap(), "Salut Al");
        assert_eq!(
            format(&lua, "Salut {1}", &Value::Table(named)).unwrap_err(),
            "Expected array table, but table contained named arguments."
        );
        assert_eq!(
            format(&lua, "Hola {name}", &Value::Nil).unwrap_err(),
            "Found parameter token, but had no parameters"
        );
        let empty = lua.create_table().unwrap();
        assert_eq!(
            format(&lua, "Hola {name}", &Value::Table(empty)).unwrap_err(),
            "Parameter index \"0\" was out of range of empty array"
        );
    }
}
