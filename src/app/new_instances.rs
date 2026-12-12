//! Explorer's naming preference applies to user insertions only. Project sync,
//! scripts, and loading files must preserve the names supplied by their source.
use super::{Document, Editor, Ref};
use rustc_hash::{FxHashMap, FxHashSet};

impl Editor {
    /// Finish the create action before exposing the new selection. The original
    /// Create history entry retains the instance, including its adjusted name.
    pub(crate) fn select_created(&mut self, roots: Vec<Ref>) {
        if rustudio_core::rustudio_settings::explorer_increment_names() {
            increment_names(&mut self.game.doc, &roots);
        }
        self.select(roots);
    }
}

#[derive(Default)]
struct SiblingNames {
    taken: FxHashSet<String>,
    next: FxHashMap<String, u64>,
}

impl SiblingNames {
    fn reserve(&mut self, name: &str) -> Option<String> {
        if self.taken.insert(name.to_owned()) {
            return None;
        }
        let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
        let (stem, start) = match name[stem.len()..].parse::<u64>() {
            Ok(n) if n < u64::MAX => (stem, n + 1),
            _ => (name, 1),
        };
        // Reuse the cursor when pasting many identically named roots.
        let next = self.next.entry(name.to_owned()).or_insert(start);
        loop {
            let candidate = format!("{stem}{next}");
            *next = next.wrapping_add(1);
            if self.taken.insert(candidate.clone()) {
                return Some(candidate);
            }
        }
    }
}

fn increment_names(doc: &mut Document, roots: &[Ref]) {
    let incoming: FxHashSet<_> = roots.iter().copied().collect();
    let mut siblings = FxHashMap::default();
    for &r in roots {
        let Some(instance) = doc.dom.get_by_ref(r) else {
            continue;
        };
        let parent = instance.parent();
        let Some(container) = doc.dom.get_by_ref(parent) else {
            continue;
        };
        let names = siblings.entry(parent).or_insert_with(|| SiblingNames {
            taken: container
                .children()
                .iter()
                .filter(|s| !incoming.contains(*s))
                .filter_map(|&s| doc.dom.get_by_ref(s).map(|i| i.name.clone()))
                .collect(),
            ..Default::default()
        });
        if let Some(name) = names.reserve(&instance.name) {
            doc.dom.get_by_ref_mut(r).unwrap().name = name;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    #[test]
    fn increment_names_uses_destination_siblings_and_survives_undo() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let folder = doc.insert(ws, InstanceBuilder::new("Folder"));
        let part = || InstanceBuilder::new("Part");
        doc.insert(ws, part());
        doc.insert(ws, part().with_name("Part2"));
        let a = doc.insert(ws, part());
        let b = doc.insert(folder, part());
        let c = doc.insert(ws, part());
        increment_names(&mut doc, &[a, b, c]);
        assert_eq!(doc.dom.get_by_ref(a).unwrap().name, "Part1");
        assert_eq!(doc.dom.get_by_ref(b).unwrap().name, "Part");
        assert_eq!(doc.dom.get_by_ref(c).unwrap().name, "Part3");
        let copies = doc.duplicate(&[c]);
        increment_names(&mut doc, &copies);
        doc.undo();
        assert!(!doc.exists(copies[0]));
        doc.redo();
        assert_eq!(doc.dom.get_by_ref(copies[0]).unwrap().name, "Part4");
    }
}
