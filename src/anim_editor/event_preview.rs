//! Optional editor-only marker bindings. The animation itself keeps ordinary
//! Roblox marker names and parameters, independent of the preview targets.
use super::model::{Events, Tick};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Binding {
    pub target: Ref,
    pub count: u32, // zero denotes a sound
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub muted: bool,
    pub scrub: bool,
    pub bindings: BTreeMap<String, Vec<Binding>>,
    pub scripts: BTreeMap<String, Fragment>,
}

/// Only source is persisted. Approval belongs to this editing session.
#[derive(Debug, Clone, Default)]
pub struct Fragment {
    pub source: String,
    pub enabled: bool,
    error: Option<String>,
}
impl Fragment {
    pub fn loaded(source: String) -> Self {
        let mut f = Self {
            source,
            ..Default::default()
        };
        f.validate();
        f
    }
    fn validate(&mut self) {
        self.error = mlua::chunk::Compiler::new()
            .compile(&self.source)
            .err()
            .map(|e| e.to_string());
        if self.error.is_some() || self.source.trim().is_empty() {
            self.enabled = false;
        }
    }
}

#[derive(Debug, Clone)]
pub struct Invocation {
    pub module: Option<Ref>,
    pub rig: Ref,
    pub source: String,
    pub name: String,
    pub parameter: String,
    pub tick: Tick,
    pub fps: u32,
    pub reverse: bool,
    pub scrub: bool,
    pub testing: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Preview {
    pub(crate) link: crate::bee_animate::live::Link,
    pub settings: Settings,
    pub draft: Option<Settings>,
    pub test: Vec<Binding>,
    pub spans: Vec<Span>,
    pub test_script: Option<Invocation>,
    targets: std::collections::HashMap<Ref, String>,
    started: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Span {
    pub from: Tick,
    pub to: Tick,
    pub end: Tick,
    pub wraps: u32,
    pub reverse: bool,
    pub include_start: bool,
    pub scrub: bool,
}

impl Preview {
    pub fn prepare(&mut self, doc: &Document, editing: bool) {
        if !editing {
            self.targets.clear();
            self.draft = None;
        } else if let Some(draft) = &self.draft {
            for binding in draft.bindings.values().flatten() {
                self.targets.entry(binding.target).or_insert_with(|| {
                    let mut names = vec![];
                    let mut r = binding.target;
                    while r != doc.dom.root_ref() {
                        let Some(i) = doc.dom.get_by_ref(r) else {
                            return "Missing target".into();
                        };
                        names.push(i.name.as_str());
                        r = i.parent();
                    }
                    names.reverse();
                    names.join(".")
                });
            }
        }
    }

    pub fn row(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        parameter: &str,
        tick: Tick,
        fps: u32,
        rig: Option<Ref>,
    ) {
        let Some(draft) = &mut self.draft else { return };
        ui.push_id(("marker-preview", name), |ui| {
            use super::surfaces as form;
            use egui::{Color32, RichText};
            let t = super::theme::AceTheme::from_egui(ui.visuals());
            ui.separator();
            let fragment = draft.scripts.entry(name.to_owned()).or_default();
            let mut test = false;
            ui.horizontal(|ui| {
                form::icon(ui, "code", 17., t.accent);
                ui.label(RichText::new("Luau fragment").strong().size(13.))
                    .on_hover_text("Shared by markers with this name on this rig");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    test = ui
                        .add_enabled(
                            !fragment.source.trim().is_empty()
                                && fragment.error.is_none()
                                && rig.is_some() && !self.link.conflict,
                            egui::Button::new("Test"),
                        )
                        .on_hover_text("Run this code once in Edit mode")
                        .clicked();
                    if fragment.source.is_empty() && ui.button("Example").clicked() {
                        fragment.source = "print(rig.Name, name, parameter, frame)".into();
                        fragment.validate();
                    }
                });
            });
            let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                let mut job = crate::script_editor::highlight(
                    text.as_str(),
                    None,
                    egui::FontId::monospace(13.),
                );
                job.wrap.max_width = wrap;
                ui.fonts_mut(|f| f.layout_job(job))
            };
            egui::ScrollArea::vertical()
                .id_salt("fragment_source")
                .max_height(165.)
                .show(ui, |ui| {
                    let edit = ui.add(
                        egui::TextEdit::multiline(&mut fragment.source)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(3)
                            .margin(8)
                            .hint_text("-- Runs when this marker is reached")
                            .layouter(&mut layouter),
                    );
                    if edit.changed() {
                        fragment.validate();
                    }
                });
            if let Some(err) = &fragment.error {
                ui.colored_label(t.dialog_error_text, err);
            }
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(
                    !fragment.source.trim().is_empty() && fragment.error.is_none(),
                    |ui| {
                        form::toggle(ui, &mut fragment.enabled, "Run on marker");
                    },
                );
                ui.menu_button("Variables", |ui| {
                    for (key, help) in [
                        ("rig", "Rig model"),
                        ("name", "Marker name"),
                        ("parameter", "Marker value (string)"),
                        ("frame", "Frame number"),
                        ("seconds", "Clip time in seconds"),
                        ("reverse", "Moving backward"),
                        ("scrub", "Scrubbing the timeline"),
                        ("testing", "Running from Test"),
                    ] {
                        ui.horizontal(|ui| {
                            ui.monospace(key);
                            ui.weak(help);
                        });
                    }
                });
            });
            ui.label(
                RichText::new(
                    "Test and playback run the whole module in Edit mode. Only run trusted code.",
                )
                .weak()
                .size(11.5),
            );
            if let Some(rig) = rig.filter(|_| test && fragment.error.is_none()) {
                self.test_script = Some(Invocation {
                    rig,
                    module: None,
                    source: fragment.source.clone(),
                    name: name.into(),
                    parameter: parameter.into(),
                    tick,
                    fps,
                    reverse: false,
                    scrub: false,
                    testing: true,
                });
            }
            // Older projects retain their original targets until the user removes them.
            let Some(list) = draft.bindings.get_mut(name).filter(|l| !l.is_empty()) else {
                return;
            };
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Existing effects").strong());
                if ui.button("Test effects").clicked() {
                    self.test.extend_from_slice(list);
                }
            });
            list.retain_mut(|b| {
                ui.horizontal(|ui| {
                    let particles = b.count > 0;
                    let (icon, tint) = match (particles, t.is_dark) {
                        (true, true) => ("sparkles", Color32::from_rgb(190, 156, 255)),
                        (false, true) => ("volume", Color32::from_rgb(88, 211, 187)),
                        (true, false) => ("sparkles", Color32::from_rgb(110, 65, 195)),
                        (false, false) => ("volume", Color32::from_rgb(10, 123, 100)),
                    };
                    form::badge(ui, icon, tint, 32.);
                    let path = self
                        .targets
                        .get(&b.target)
                        .map_or("Missing target", String::as_str);
                    let (parent, leaf) = path.rsplit_once('.').unwrap_or(("", path));
                    let w = (ui.available_width() - 153.).max(55.);
                    ui.allocate_ui_with_layout(
                        egui::vec2(w, 33.),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(w);
                            ui.spacing_mut().item_spacing.y = 1.;
                            ui.add(
                                egui::Label::new(RichText::new(leaf).strong().size(13.)).truncate(),
                            )
                            .on_hover_text(path);
                            ui.add(
                                egui::Label::new(RichText::new(parent).weak().size(11.5))
                                    .truncate(),
                            )
                            .on_hover_text(path);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let keep = !form::icon_button(ui, "x", "Remove preview effect").clicked();
                        if particles {
                            ui.label(RichText::new("particles").weak().size(12.));
                            ui.add(egui::DragValue::new(&mut b.count).range(1..=1000));
                        } else {
                            ui.label(RichText::new("Play once").weak().size(12.));
                        }
                        keep
                    })
                    .inner
                })
                .inner
            });
        });
    }

    pub fn rename(&mut self, old: &str, new: &str, all: bool) {
        if let Some(s) = &mut self.draft {
            if let Some(fragment) = s.scripts.get(old).cloned() {
                s.scripts.entry(new.to_owned()).or_insert(fragment);
                if all {
                    s.scripts.remove(old);
                }
            }
            if let Some(list) = s.bindings.get(old).cloned() {
                s.bindings.entry(new.to_owned()).or_insert(list);
                if all {
                    s.bindings.remove(old);
                }
            }
        }
    }

    pub fn commit(&mut self, events: &Events) {
        if let Some(mut settings) = self.draft.take() {
            let names = events.all_event_names();
            settings
                .bindings
                .retain(|name, list| !list.is_empty() && names.contains(name));
            settings
                .scripts
                .retain(|name, f| names.contains(name) && !f.source.trim().is_empty());
            self.link.edits = self.settings.scripts.keys().chain(settings.scripts.keys())
                .filter(|name| {
                    let before = self.settings.scripts.get(*name).map_or("", |f| f.source.as_str());
                    let after = settings.scripts.get(*name).map_or("", |f| f.source.as_str());
                    before != after
                }).cloned().collect();
            self.link.committed = true;
            self.settings = settings;
        }
    }

    pub fn advance(&mut self, from: Tick, to: Tick, end: Tick, reverse: bool, wraps: u32) {
        let include_start = !self.started && from == if reverse { end } else { 0 };
        self.started = true;
        self.spans.push(Span {
            from,
            to,
            end,
            reverse,
            wraps,
            include_start,
            scrub: false,
        });
    }
    pub fn pause(&mut self) {
        self.started = false;
    }
    pub fn scrub(&mut self, from: Tick, to: Tick) {
        if from != to {
            self.spans.push(Span {
                from,
                to,
                end: from.max(to),
                reverse: to < from,
                wraps: 0,
                include_start: false,
                scrub: true,
            });
        }
    }
}

impl Span {
    // Half-open intervals prevent a marker at the previous playhead from
    // firing twice. On a wrap, both ends of the timeline are distinct keys.
    pub fn collect(&self, events: &Events, settings: &Settings, out: &mut Vec<Binding>) {
        if settings.bindings.is_empty() {
            return;
        }
        self.visit(events, settings, |name, _, _| {
            if let Some(list) = settings.bindings.get(name) {
                out.extend(list.iter().take(64usize.saturating_sub(out.len())).copied());
            }
            out.len() < 64
        });
    }

    pub fn visit(
        &self,
        events: &Events,
        settings: &Settings,
        mut visit: impl FnMut(&str, &str, Tick) -> bool,
    ) {
        if settings.muted || (self.scrub && !settings.scrub) {
            return;
        }
        for pass in 0..=self.wraps.min(64) {
            let start = if pass == 0 {
                self.from
            } else if self.reverse {
                self.end
            } else {
                0
            };
            let stop = if pass == self.wraps {
                self.to
            } else if self.reverse {
                0
            } else {
                self.end
            };
            let include = pass > 0 || self.include_start;
            let (lo, hi) = if self.reverse {
                (stop, start - i32::from(!include))
            } else {
                (start + i32::from(!include), stop)
            };
            if lo > hi {
                continue;
            }
            let mut entries = events.data.range(lo..=hi);
            loop {
                let Some((&tick, names)) = (if self.reverse {
                    entries.next_back()
                } else {
                    entries.next()
                }) else {
                    break;
                };
                for (name, parameter) in names {
                    if !visit(name, parameter, tick) {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hits(span: Span, muted: bool, scrub: bool) -> Vec<u32> {
        let mut events = Events::default();
        let mut settings = Settings {
            muted,
            scrub,
            ..Default::default()
        };
        for tick in [0, 10, 20, 30] {
            events.add_event(tick, tick.to_string(), "parameter");
            settings.bindings.insert(
                tick.to_string(),
                vec![Binding {
                    target: Ref::new(),
                    count: tick as u32,
                }],
            );
        }
        let mut out = vec![];
        span.collect(&events, &settings, &mut out);
        out.iter().map(|b| b.count).collect()
    }
    #[test]
    fn playback_crossings_and_loops() {
        let mut p = Preview::default();
        p.advance(0, 10, 30, false, 0);
        p.advance(10, 20, 30, false, 0);
        p.advance(20, 10, 30, false, 1);
        p.advance(10, 20, 30, true, 1);
        p.advance(20, 20, 30, false, 2);
        p.advance(20, 20, 30, false, 0);
        let actual: Vec<_> = p.spans.into_iter().map(|s| hits(s, false, false)).collect();
        assert_eq!(
            actual,
            vec![
                vec![0, 10],
                vec![20],
                vec![30, 0, 10],
                vec![0, 30, 20],
                vec![30, 0, 10, 20, 30, 0, 10, 20],
                vec![]
            ]
        );
    }
    #[test]
    fn scrubbing_is_opt_in_and_directional() {
        let mut p = Preview::default();
        p.scrub(30, 0);
        p.scrub(0, 0);
        assert_eq!(p.spans.len(), 1);
        assert_eq!(hits(p.spans[0], false, true), vec![20, 10, 0]);
        assert!(hits(p.spans[0], false, false).is_empty());
        assert!(hits(p.spans[0], true, true).is_empty());
    }
}
