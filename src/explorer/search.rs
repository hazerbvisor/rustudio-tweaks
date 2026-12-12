//! Desktop Explorer search. Dimensions sampled from Studio's SearchBox.
//! ExplorerPlugin 1c723b482cbb4ba4 SearchBar stores ten Enter-confirmed
//! searches per place, newest first, removing exact duplicates.
use super::*;
use egui::{vec2, Align2, FontId, Id, Key, Ui};
use rustudio_core::{doc::db, rustudio_settings as settings};
use rustudio_engine::ti;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Menu {
    History,
    Settings,
    Syntax,
    Suggestions,
}

#[derive(Default)]
pub(super) struct SearchState {
    menu: Option<Menu>,
    items: Vec<String>,
    index: Option<usize>,
    prefix: String,
}

#[cfg(target_arch = "wasm32")]
fn history_path(_place: u64) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn history_path(place: u64) -> Option<std::path::PathBuf> {
    Some(
        dirs::config_dir()?
            .join("rustudio/explorer-history")
            .join(format!("{place}.json")),
    )
}

fn history(place: u64) -> Vec<String> {
    history_path(place)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn remember(items: &mut Vec<String>, query: &str) {
    let query = query.trim();
    if query.is_empty() {
        return;
    }
    let text = query[..query.floor_char_boundary(32767)].to_owned();
    items.retain(|s| s != &text);
    items.insert(0, text);
    items.truncate(10);
}

fn save(place: u64, query: &str) -> std::io::Result<()> {
    let Some(path) = history_path(place) else {
        return Ok(());
    };
    let mut items = history(place);
    remember(&mut items, query);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, serde_json::to_vec(&items)?)
}

const FILTERS: &[&str] = &[
    "anchored=",
    "locked=",
    "transparency=",
    "material=",
    "meshId=",
    "textureId=",
    "tag:",
    "is:",
];

impl SearchState {
    fn open(&mut self, menu: Option<Menu>, items: Vec<String>) {
        self.menu = menu;
        self.index = None;
        self.items = items;
        self.prefix.clear();
    }

    fn suggest(&mut self, text: &str, doc: &Document) {
        if text.is_empty() {
            self.open(
                Some(Menu::Syntax),
                FILTERS.iter().map(|s| s.to_string()).collect(),
            );
            return;
        }
        let start = text.rfind([' ', '(', ',']).map_or(0, |i| i + 1);
        let term = text[start..].to_ascii_lowercase();
        let mut items = Vec::new();
        let mut offset = start;
        if let Some(split) = term.find([':', '=']) {
            let key = &term[..split];
            offset += split + 1;
            let value = &term[split + 1..];
            let mut exact = false;
            let mut add = |s: &str| {
                let lower = s.to_ascii_lowercase();
                if lower == value {
                    exact = true;
                } else if lower.starts_with(value) {
                    items.push(if s.contains(' ') {
                        format!("\"{s}\"")
                    } else {
                        s.to_owned()
                    });
                }
            };
            match key {
                "is" | "classname" => db().classes.keys().for_each(|s| add(s)),
                "material" => {
                    if let Some(m) = db().enums.get("Material") {
                        m.items.keys().for_each(|s| add(s))
                    }
                }
                "anchored" | "locked" | "cancollide" | "canquery" | "cantouch" | "enabled" => {
                    add("true");
                    add("false");
                }
                "tag" => {
                    for inst in doc.dom.descendants() {
                        if let Some(rbx_dom_weak::types::Variant::Tags(tags)) =
                            inst.properties.get(&rbx_dom_weak::ustr("Tags"))
                        {
                            for tag in tags.iter() {
                                add(tag);
                            }
                        }
                    }
                }
                _ => {}
            }
            if exact {
                items.clear();
            }
            items.sort_unstable();
            items.dedup();
        } else if !term.is_empty() {
            items.extend(
                FILTERS
                    .iter()
                    .filter(|s| s.to_ascii_lowercase().starts_with(&term))
                    .map(|s| s.to_string()),
            );
        }
        self.open((!items.is_empty()).then_some(Menu::Suggestions), items);
        self.prefix.push_str(&text[..offset]);
    }
}

fn icon(ui: &mut Ui, rect: Rect, name: &'static str, tip: &'static str) -> bool {
    let response = ui
        .interact(
            rect,
            ui.id().with(("explorer_search", name)),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip);
    if response.hovered() {
        ui.painter().rect_filled(rect, 5, theme::active_tab());
    }
    ti::paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(16.)),
        name,
        theme::text(),
    );
    response.clicked()
}

impl Editor {
    pub(super) fn explorer_search(&mut self, ui: &mut Ui) {
        let place = self.game.doc.cloud.as_ref().map_or(0, |c| c.place_id);
        let id = Id::new("explorer_filter");
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.), Sense::hover());
        let mut field = row;
        field.max.x -= 24.;
        let button = |x| Rect::from_min_size(egui::pos2(x, row.top()), Vec2::splat(20.));
        let more = button(row.right() - 20.);
        let hist = button(field.right() - 23.);
        let clear = button(hist.left() - 1. - 20.);
        let st = &mut self.explorer.search;
        let text = &mut self.explorer.filter;
        let was_focused = ui.memory(|m| m.has_focus(id));
        let mut chosen = None;
        if st.menu.is_some() {
            ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
                    st.menu = None;
                }
                let n = st.items.len();
                if n > 0 {
                    if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                        st.index = Some(st.index.map_or(0, |k| (k + 1) % n));
                    }
                    if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                        st.index = Some(st.index.map_or(n - 1, |k| (k + n - 1) % n));
                    }
                    if st.index.is_some() && i.consume_key(egui::Modifiers::NONE, Key::Enter) {
                        chosen = st.index;
                    }
                }
            });
        }
        let enter = was_focused && ui.input(|i| i.key_pressed(Key::Enter));
        let painter = ui.painter();
        painter.rect_filled(field, 6, theme::panel_alt());
        painter.rect_filled(more, 6, theme::panel_alt());
        let mut input = field;
        input.min.x += 5.;
        input.max.x = if text.is_empty() {
            hist.left()
        } else {
            clear.left()
        };
        input.max.x = input.max.x.max(input.min.x + 1.);
        let edit = ui.put(
            input,
            egui::TextEdit::singleline(text)
                .id(id)
                .frame(egui::Frame::NONE)
                .desired_width(input.width())
                .min_size(input.size())
                .vertical_align(egui::Align::Center)
                .hint_text(
                    RichText::new("Search")
                        .color(theme::text_dim().lerp_to_gamma(theme::text(), 0.23)),
                ),
        );
        self.ui_rects.insert("explorer.search", field);
        if edit.gained_focus() || edit.changed() || edit.clicked() {
            st.suggest(text, &self.game.doc);
        }
        if enter {
            if !text.trim().is_empty() {
                if let Err(e) = save(place, text) {
                    eprintln!("Explorer history: {e}");
                }
            }
            st.menu = None;
        }
        if !text.is_empty() {
            self.ui_rects.insert("explorer.search_clear", clear);
            if icon(ui, clear, "x", "Clear search") {
                text.clear();
                st.menu = None;
                edit.surrender_focus();
            }
        }
        self.ui_rects.insert("explorer.history", hist);
        self.ui_rects.insert("explorer.options", more);
        if icon(ui, hist, "history", "Search history") {
            if st.menu == Some(Menu::History) {
                st.menu = None;
            } else {
                st.open(Some(Menu::History), history(place));
            }
        }
        if icon(ui, more, "dots", "Explorer settings") {
            if st.menu == Some(Menu::Settings) {
                st.menu = None;
            } else {
                st.open(Some(Menu::Settings), Vec::new());
            }
        }
        if edit.has_focus()
            || matches!(
                st.menu,
                Some(Menu::History | Menu::Syntax | Menu::Suggestions)
            )
        {
            ui.painter().rect_stroke(
                field,
                6,
                Stroke::new(1.5, theme::accent()),
                egui::StrokeKind::Outside,
            );
        }
        if let Some(menu) = st.menu {
            let mut open = true;
            egui::Popup::new(id.with("dropdown"), ui.ctx().clone(), row, ui.layer_id())
                .open_bool(&mut open)
                .gap(4.)
                .width(row.width())
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel())
                        .stroke(Stroke::new(1.5, theme::panel_alt()))
                        .corner_radius(7)
                        .inner_margin(7),
                )
                .show(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.;
                    ui.set_width((row.width() - 17.).max(1.));
                    if menu == Menu::Settings {
                        for (label, value, set) in [
                            (
                                "Increment names for new instances",
                                settings::explorer_increment_names(),
                                settings::set_explorer_increment_names as fn(bool),
                            ),
                            (
                                "Expand hierarchy when selecting",
                                settings::explorer_expand_selection(),
                                settings::set_explorer_expand_selection as fn(bool),
                            ),
                        ] {
                            let galley = ui.painter().layout(
                                label.to_owned(),
                                FontId::proportional(14.),
                                theme::text(),
                                (ui.available_width() - 40.).max(1.),
                            );
                            let (r, response) = ui.allocate_exact_size(
                                vec2(ui.available_width(), (galley.size().y + 5.).max(28.)),
                                Sense::click(),
                            );
                            if response.hovered() {
                                ui.painter().rect_filled(r, 5, theme::panel_alt());
                            }
                            let check = Rect::from_center_size(
                                r.left_center() + vec2(20., 0.),
                                Vec2::splat(14.),
                            );
                            if value {
                                ui.painter().rect_filled(check, 4, theme::accent());
                                ti::paint(ui.painter(), check, "check", Color32::WHITE);
                            } else {
                                ui.painter().rect_stroke(
                                    check,
                                    4,
                                    Stroke::new(1., theme::text_dim()),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            ui.painter().galley(
                                r.left_center() + vec2(33., -galley.size().y / 2.),
                                galley,
                                theme::text(),
                            );
                            response.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::Checkbox,
                                    true,
                                    value,
                                    label,
                                )
                            });
                            if response.clicked() {
                                set(!value);
                            }
                        }
                        return;
                    }
                    if menu != Menu::Suggestions {
                        let (r, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::hover());
                        let title = if menu == Menu::History {
                            "History"
                        } else {
                            "Suggested filters"
                        };
                        ui.painter().text(
                            r.left_center() + vec2(3., 0.),
                            Align2::LEFT_CENTER,
                            title,
                            FontId::proportional(14.),
                            theme::text_dim(),
                        );
                        if menu == Menu::Syntax
                            && icon(
                                ui,
                                Rect::from_center_size(
                                    r.right_center() - vec2(12., 0.),
                                    Vec2::splat(20.),
                                ),
                                "help",
                                "Search syntax guide",
                            )
                        {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(
                                "https://create.roblox.com/docs/studio/explorer#search-methods",
                            ));
                        }
                    }
                    if st.items.is_empty() {
                        ui.weak("No search history");
                    }
                    egui::ScrollArea::vertical()
                        .max_height(280.)
                        .show(ui, |ui| {
                            for (k, item) in st.items.iter().enumerate() {
                                let (r, response) = ui.allocate_exact_size(
                                    vec2(ui.available_width(), 28.),
                                    Sense::click(),
                                );
                                if response.hovered() || st.index == Some(k) {
                                    ui.painter().rect_filled(r, 5, theme::panel_alt());
                                }
                                if st.index == Some(k) {
                                    response.scroll_to_me(None);
                                }
                                ui.painter()
                                    .with_clip_rect(ui.clip_rect().intersect(r))
                                    .text(
                                        r.left_center() + vec2(12., 0.),
                                        Align2::LEFT_CENTER,
                                        item,
                                        FontId::proportional(14.),
                                        theme::text(),
                                    );
                                if response.clicked() {
                                    chosen = Some(k);
                                }
                            }
                        });
                });
            if !open
                && !edit.clicked()
                && !row.contains(ui.input(|i| i.pointer.interact_pos().unwrap_or_default()))
            {
                st.menu = None;
            }
            if let Some(item) = chosen.and_then(|k| st.items.get(k)) {
                *text = format!("{}{item}", st.prefix);
                st.menu = None;
                edit.request_focus();
                let mut state =
                    egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::one(
                        egui::text::CCursor::new(text.chars().count()),
                    )));
                state.store(ui.ctx(), id);
                if menu != Menu::History {
                    st.suggest(text, &self.game.doc);
                }
            }
        }
    }
}

impl Editor {
    pub(crate) fn select_explorer_results(&mut self) -> bool {
        if self.explorer.filter.trim().is_empty() {
            return false;
        }
        let Some((_, rows)) = &self.explorer.rows_cache else {
            return false;
        };
        self.game.doc.selection = rows
            .iter()
            .map(|r| r.0)
            .filter(|r| self.explorer.matches.contains(r))
            .collect();
        self.explorer.anchor = self.game.doc.selection.last().copied();
        true
    }

    pub(super) fn explorer_search_results(&mut self, ui: &mut Ui, rows: &[(Ref, usize)]) {
        if !self.explorer.filter.trim().is_empty() {
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.), Sense::hover());
            let n = self.explorer.matches.len();
            let label = format!("{n} {}", if n == 1 { "result" } else { "results" });
            let mut label_rect = row;
            label_rect.max.x -= 96.;
            ui.painter()
                .with_clip_rect(ui.clip_rect().intersect(label_rect))
                .text(
                    row.left_center() + vec2(5., 0.),
                    Align2::LEFT_CENTER,
                    label,
                    FontId::proportional(14.),
                    theme::text_dim(),
                );
            for (k, (name, tip)) in [
                ("chevron-up", "Select previous match"),
                ("chevron-down", "Select next match"),
                ("select-all", "Select all matches"),
                ("refresh", "Refresh results"),
            ]
            .into_iter()
            .enumerate()
            {
                let rect = Rect::from_min_size(
                    row.right_top() - vec2(24. * (4 - k) as f32, 0.),
                    Vec2::splat(24.),
                );
                if !icon(ui, rect, name, tip) {
                    continue;
                }
                match k {
                    2 => {
                        self.select_explorer_results();
                    }
                    3 => {
                        self.explorer.rows_cache = None;
                        ui.ctx().request_repaint();
                    }
                    _ => {
                        let mut matches = rows
                            .iter()
                            .map(|r| r.0)
                            .filter(|r| self.explorer.matches.contains(r))
                            .collect::<Vec<_>>();
                        if k == 0 {
                            matches.reverse();
                        }
                        let i = self
                            .game
                            .doc
                            .selection
                            .last()
                            .and_then(|r| matches.iter().position(|m| m == r))
                            .map_or(0, |i| i + 1);
                        if let Some(&r) = matches.get(i).or(matches.first()) {
                            self.game.doc.selection = vec![r];
                            self.explorer.scroll_to = Some(r);
                            self.explorer.anchor = Some(r);
                        }
                    }
                }
            }
        }
        let y = ui.next_widget_position().y;
        ui.painter().hline(
            ui.max_rect().x_range(),
            y,
            Stroke::new(1., theme::panel_alt()),
        );
        ui.add_space(3.);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn autocomplete_preserves_combined_query_and_quotes_tags() {
        use rbx_dom_weak::{types::Tags, InstanceBuilder};
        let mut doc = Document::new_place();
        doc.insert(
            doc.default_parent(),
            InstanceBuilder::new("Part")
                .with_property("Tags", Tags::from(vec!["Light Source".to_owned()])),
        );
        let mut st = SearchState::default();
        st.suggest("is:BasePart tag:lig", &doc);
        assert_eq!(st.prefix, "is:BasePart tag:");
        assert_eq!(st.items, ["\"Light Source\""]);
        st.suggest("is:Part", &doc);
        assert_eq!(st.menu, None);
        st.suggest("anchored=", &doc);
        assert_eq!(st.items, ["false", "true"]);
    }

    #[test]
    fn history_is_trimmed_unique_and_bounded() {
        let mut items = Vec::new();
        for i in 0..12 {
            remember(&mut items, &i.to_string());
        }
        remember(&mut items, "  4 ");
        remember(&mut items, " ");
        assert_eq!(items, ["4", "11", "10", "9", "8", "7", "6", "5", "3", "2"]);
    }
}
