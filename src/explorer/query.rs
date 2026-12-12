//! Explorer search grammar (Creator Hub, Studio > Explorer > Search methods).
//! Compile once per tree rebuild. Whitespace is AND except around operators.
use std::{collections::HashMap, sync::LazyLock};

use rbx_dom_weak::{types::Variant, Instance};
use rustudio_core::{
    doc::{db, is_a, Document},
    math::Xform,
    project_values,
};

pub(super) struct Query(Expr);

enum Expr {
    Any(Vec<Expr>),
    All(Vec<Expr>),
    Name(String),
    Path(Vec<String>),
    Is(&'static str),
    Tag(String),
    Property(Test),
}

struct Test {
    name: &'static str,
    field: String,
    op: &'static str,
    text: String,
    numbers: Vec<f64>,
}

impl Query {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let input = text.trim().to_lowercase();
        let mut parser = Parser(&input);
        let expr = parser.expression(0)?;
        parser.0.is_empty().then_some(Self(expr))
    }

    pub(super) fn matches(&self, doc: &Document, inst: &Instance) -> bool {
        self.0.matches(doc, inst)
    }
}

struct Parser<'a>(&'a str);

impl<'a> Parser<'a> {
    fn take(&mut self, prefix: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(prefix) {
            self.0 = rest.trim_start();
            true
        } else {
            false
        }
    }

    fn keyword(&self, word: &str) -> bool {
        self.0.strip_prefix(word).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(['(', ')']) || rest.starts_with(char::is_whitespace)
        })
    }

    fn expression(&mut self, depth: usize) -> Option<Expr> {
        if depth > 32 {
            return None;
        }
        let mut alternatives = vec![];
        loop {
            let mut terms = vec![];
            loop {
                let term = if self.take("(") {
                    let inner = self.expression(depth + 1)?;
                    if !self.take(")") {
                        return None;
                    }
                    inner
                } else {
                    self.term()?
                };
                terms.push(term);
                if self.0.is_empty() || self.0.starts_with(')') || self.keyword("or") {
                    break;
                }
                if self.keyword("and") {
                    self.take("and");
                }
            }
            alternatives.push(if terms.len() == 1 {
                terms.pop()?
            } else {
                Expr::All(terms)
            });
            if !self.take("or") {
                break;
            }
        }
        if alternatives.len() == 1 {
            alternatives.pop()
        } else {
            Some(Expr::Any(alternatives))
        }
    }

    fn word(&mut self, allow_dot: bool) -> Option<&'a str> {
        if let Some(start) = self.0.strip_prefix('"') {
            let (value, rest) = start.split_once('"')?;
            self.0 = rest.trim_start();
            return Some(value);
        }
        let end = self
            .0
            .find(|c: char| {
                c.is_whitespace() || "()=~<>:\"".contains(c) || (!allow_dot && c == '.')
            })
            .unwrap_or(self.0.len());
        let (value, rest) = self.0.split_at(end);
        self.0 = rest.trim_start();
        (!value.is_empty()).then_some(value)
    }

    fn term(&mut self) -> Option<Expr> {
        let first = self.word(false)?;
        if self.take(":") {
            let arg = self.word(true)?;
            return match first {
                "is" => db()
                    .classes
                    .keys()
                    .find(|name| name.eq_ignore_ascii_case(arg))
                    .copied()
                    .map(Expr::Is),
                "tag" => Some(Expr::Tag(arg.into())),
                _ => None,
            };
        }
        let mut parts = vec![first.to_owned()];
        while self.take(".") {
            parts.push(self.word(false)?.into());
        }
        if let Some(op) = ["==", "~=", ">=", "<=", "=", ">", "<"]
            .into_iter()
            .find(|op| self.take(op))
        {
            let text = self.word(true)?;
            let numbers = text
                .split(',')
                .map(|s| s.trim().parse())
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_default();
            let name = *PROPERTY_NAMES.get(first)?;
            return Some(Expr::Property(Test {
                name,
                field: parts[1..].join("."),
                op,
                text: text.into(),
                numbers,
            }));
        }
        if parts.len() == 1 && first != "*" && first != "**" {
            Some(Expr::Name(parts.pop()?))
        } else {
            Some(Expr::Path(parts))
        }
    }
}

// Resolve property spelling before scanning, preferring current names over old
// lowercase aliases. Never intern arbitrary user input in Document::prop.
static PROPERTY_NAMES: LazyLock<HashMap<String, &'static str>> = LazyLock::new(|| {
    let mut names = HashMap::new();
    for name in db()
        .classes
        .values()
        .flat_map(|c| c.properties.keys().copied())
        .chain(["Name", "ClassName", "Parent", "Position", "Orientation"])
    {
        let entry = names.entry(name.to_ascii_lowercase()).or_insert(name);
        if name < *entry {
            *entry = name;
        }
    }
    names
});

impl Expr {
    fn matches(&self, doc: &Document, inst: &Instance) -> bool {
        match self {
            Self::Any(items) => items.iter().any(|q| q.matches(doc, inst)),
            Self::All(items) => items.iter().all(|q| q.matches(doc, inst)),
            Self::Name(name) => inst.name.to_lowercase().contains(name),
            Self::Is(class) => is_a(&inst.class, class),
            Self::Tag(tag) => {
                matches!(inst.properties.get(&rbx_dom_weak::ustr("Tags")), Some(Variant::Tags(tags)) if tags.iter().any(|t| t.to_lowercase() == *tag))
            }
            Self::Property(test) => test.matches(doc, inst),
            Self::Path(parts) => match_path(doc, inst, parts),
        }
    }
}

// Check each fixed-length run of names from the leaf up. A ** consumes at
// least one level, then allows the entire preceding run to match further up
// (e.g. Cart.Barrier.** still works inside a nested folder named Barrier).
fn match_path(doc: &Document, inst: &Instance, parts: &[String]) -> bool {
    let mut node = Some(inst);
    for (index, run) in parts.rsplit(|part| part == "**").enumerate() {
        if index > 0 {
            let Some(child) = node else {
                return false;
            };
            node = doc.dom.get_by_ref(child.parent());
        }
        loop {
            let mut current = node;
            let matched = run.iter().rev().all(|name| {
                let Some(i) = current else {
                    return false;
                };
                current = doc.dom.get_by_ref(i.parent());
                name == "*" || i.name.to_lowercase() == *name
            });
            if matched {
                node = current;
                break;
            }
            if index == 0 {
                return false;
            }
            let Some(child) = node else {
                return false;
            };
            node = doc.dom.get_by_ref(child.parent());
        }
    }
    true
}

impl Test {
    fn string(&self, value: &str) -> bool {
        if !self.field.is_empty() {
            return false;
        }
        let hit = value.to_lowercase().contains(&self.text);
        match self.op {
            "==" | "=" => hit,
            "~=" => !hit,
            _ => false,
        }
    }

    fn components(&self, keys: &[&str], values: &[f64], single_precision: bool) -> bool {
        let values = if self.field.is_empty() {
            values
        } else if let Some(index) = keys.iter().position(|&key| key == self.field) {
            &values[index..=index]
        } else {
            return false;
        };
        values.len() == self.numbers.len()
            && values.iter().zip(&self.numbers).all(|(&actual, &target)| {
                let target = if single_precision {
                    target as f32 as f64
                } else {
                    target
                };
                match self.op {
                    "=" | "==" => actual == target,
                    "~=" => actual != target,
                    ">" => actual > target,
                    ">=" => actual >= target,
                    "<" => actual < target,
                    "<=" => actual <= target,
                    _ => false,
                }
            })
    }

    fn matches(&self, doc: &Document, inst: &Instance) -> bool {
        let r = inst.referent();
        let xyz = |x: f32, y: f32, z: f32| {
            self.components(&["x", "y", "z"], &[x.into(), y.into(), z.into()], true)
        };
        let rgb = |r: u8, g: u8, b: u8| {
            self.components(&["r", "g", "b"], &[r.into(), g.into(), b.into()], false)
        };
        let reference = |id| self.string(doc.dom.get_by_ref(id).map_or("nil", |i| &i.name));
        match self.name {
            "Name" => return self.string(&inst.name),
            "ClassName" => return self.string(&inst.class),
            "Parent" => return reference(inst.parent()),
            "Position" | "Orientation"
                if is_a(&inst.class, "BasePart") || is_a(&inst.class, "Attachment") =>
            {
                if let Some(Variant::CFrame(cf)) = doc.prop(r, "CFrame") {
                    if self.name == "Position" {
                        return xyz(cf.position.x, cf.position.y, cf.position.z);
                    }
                    let v = Xform::from_cframe(&cf).orientation_deg();
                    return xyz(v.x, v.y, v.z);
                }
            }
            _ => {}
        }
        let Some(value) = doc.prop(r, self.name) else {
            return false;
        };
        match value {
            Variant::String(s) => self.string(&s),
            Variant::Bool(b) => self.string(if b { "true" } else { "false" }),
            Variant::Ref(id) => reference(id),
            Variant::Float32(n) => self.components(&[], &[n.into()], true),
            Variant::Float64(n) => self.components(&[], &[n], false),
            Variant::Int32(n) => self.components(&[], &[n.into()], false),
            Variant::Int64(n) => self.components(&[], &[n as f64], false),
            Variant::Vector3(v) => xyz(v.x, v.y, v.z),
            Variant::Vector2(v) => self.components(&["x", "y"], &[v.x.into(), v.y.into()], true),
            Variant::Color3uint8(c) => rgb(c.r, c.g, c.b),
            Variant::Color3(c) => {
                let c = rbx_dom_weak::types::Color3uint8::from(c);
                rgb(c.r, c.g, c.b)
            }
            Variant::UDim(u) => self.components(
                &["scale", "offset"],
                &[u.scale.into(), u.offset.into()],
                true,
            ),
            Variant::UDim2(u) => self.components(
                &["x.scale", "x.offset", "y.scale", "y.offset"],
                &[
                    u.x.scale.into(),
                    u.x.offset.into(),
                    u.y.scale.into(),
                    u.y.offset.into(),
                ],
                true,
            ),
            Variant::NumberRange(n) => {
                self.components(&["min", "max"], &[n.min.into(), n.max.into()], true)
            }
            Variant::BrickColor(c) => self.string(&c.to_string()),
            Variant::Enum(_) | Variant::Content(_) | Variant::ContentId(_) => {
                project_values::to_json(&inst.class, self.name, &value)
                    .is_some_and(|v| v.as_str().is_some_and(|s| self.string(s)))
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{
        types::{CFrame, Color3uint8, Enum, Matrix3, Tags, Vector3},
        InstanceBuilder,
    };

    #[test]
    fn explorer_examples() {
        let mut doc = Document::new_place();
        let cart = doc.insert(
            doc.default_parent(),
            InstanceBuilder::new("Model").with_name("Cart"),
        );
        let barrier = doc.insert(cart, InstanceBuilder::new("Folder").with_name("Barrier"));
        let trim = doc.insert(
            barrier,
            InstanceBuilder::new("Part")
                .with_name("Front Trim")
                .with_property("Tags", Tags::from(vec!["Light Source".to_owned()]))
                .with_property("Anchored", true)
                .with_property("Material", Enum::from_u32(272))
                .with_property("Transparency", 0.1_f32)
                .with_property("Color", Color3uint8::new(255, 0, 0))
                .with_property("Size", Vector3::new(21., 6., 25.))
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(1., 0., -5.), Matrix3::identity()),
                ),
        );
        let nested = doc.insert(barrier, InstanceBuilder::new("Folder").with_name("Barrier"));
        let leaf = doc.insert(nested, InstanceBuilder::new("Part"));
        let matches = |q: &str, id| {
            Query::parse(q)
                .expect(q)
                .matches(&doc, doc.dom.get_by_ref(id).unwrap())
        };
        for q in [
            "trIM",
            "\"Front Trim\"",
            "is:BasePart",
            "is:part",
            "tag:\"Light Source\"",
            "Cart.Barrier.*",
            "Cart.*.*",
            "Cart.*.\"Front Trim\"",
            "Cart.**",
            "workspace.**",
            "Anchored=true CanCollide=true",
            "locked=False and anchored=true",
            "classname = Part",
            "Material == plas",
            "Transparency ~= 0.5",
            "Transparency = 0.1",
            "Cart.*.* Transparency < 1",
            "Position.X = 1",
            "Position.Z <= -5",
            "Color.R > 120",
            "Size > \"20, 5, 20\"",
            "Color = \"255, 0, 0\"",
            "(trim or dog) and size.Z >= 25",
            "(Anchored=true CanCollide=true) or (Anchored=false CanCollide=false)",
        ] {
            assert!(matches(q, trim), "{q}");
        }
        for q in [
            "Part",
            "is:MeshPart",
            "Cart.*",
            "tag:Light",
            "Color.B > 120",
            "size > \"20,6,20\"",
            "Size.Z = 6",
            "Size.A = 6",
            "Color ~= \"255, 0, 0\"",
            "(trim or dog) and is:folder",
        ] {
            assert!(!matches(q, trim), "{q}");
        }
        assert!(!matches("Cart.**", cart));
        assert!(matches("Cart.*", barrier));
        assert!(matches("Cart.Barrier.**", leaf));
        assert!(!matches("Transparency ~= 0.5", barrier));
    }

    #[test]
    fn unfinished_queries_are_safe_to_type() {
        for q in [
            "(",
            "tag:",
            "Cart.",
            "Size >",
            "a or",
            "a and",
            "a )",
            "is:Unknown",
            "tag:\"open",
            "x === y",
        ] {
            assert!(Query::parse(q).is_none(), "{q}");
        }
        assert!(Query::parse(&"(".repeat(2048)).is_none());
    }
}
