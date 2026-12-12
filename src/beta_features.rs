//! File → Beta Features. Studio's BetaFeaturesDialog is a compact, non-dockable
//! table (STUDIO-PANELS.md). The column headers stay visible when scrolling.
use egui::{
    pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder,
    WidgetInfo, WidgetType,
};
use rustudio_core::beta::{self, BetaFeatures, Feature, REGISTRY};
use rustudio_engine::theme;
use std::collections::HashSet;

#[derive(Default)]
pub struct Dialog {
    draft: BetaFeatures,
    query: String,
    collapsed: HashSet<&'static str>,
    error: Option<String>,
}

fn text_color() -> Color32 {
    if theme::text() == theme::defaults::TEXT {
        Color32::from_rgb(188, 190, 200)
    } else {
        theme::text()
    }
}

fn label(ui: &Ui, rect: Rect, text: &str) {
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(13.),
        text_color(),
    );
}

fn hit(ui: &Ui, rect: Rect, key: &str) -> egui::Response {
    ui.interact(rect, ui.id().with(key), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn checkbox(ui: &Ui, rect: Rect, title: &str, checked: bool, mixed: bool) -> bool {
    let response = hit(ui, rect, "check");
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, checked, title));
    let p = ui.painter();
    let c = rect.left_center() + vec2(17., 0.);
    let square = Rect::from_center_size(c, vec2(14., 14.));
    let ink = if theme::is_dark() {
        Color32::WHITE
    } else {
        theme::accent()
    };
    let border = if response.hovered() || response.has_focus() || mixed {
        ink
    } else {
        theme::divider()
    };
    p.rect(
        square,
        3.,
        if checked { ink } else { theme::menu_bar() },
        Stroke::new(1., if checked { ink } else { border }),
        StrokeKind::Inside,
    );
    if mixed {
        p.line_segment([c - vec2(3., 0.), c + vec2(3., 0.)], (1.5, ink));
    } else if checked {
        let mark = if theme::is_dark() {
            theme::panel()
        } else {
            Color32::WHITE
        };
        p.add(egui::Shape::line(
            vec![c + vec2(-3.5, 0.), c + vec2(-1., 2.5), c + vec2(3.5, -2.5)],
            (1.5, mark),
        ));
    }
    response.clicked()
}

fn close_button(ui: &Ui, rect: Rect, key: &str) -> bool {
    let response = hit(ui, rect, key);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, key));
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 3., theme::hover_bg());
    }
    for y in [-4.5, 4.5] {
        let d = vec2(4.5, y);
        ui.painter()
            .line_segment([rect.center() - d, rect.center() + d], (1.3, theme::text()));
    }
    response.on_hover_text(key).clicked()
}

impl Dialog {
    pub fn open() -> Self {
        Self {
            draft: BetaFeatures::saved(),
            ..Default::default()
        }
    }

    fn search(&mut self, ui: &mut Ui, rect: Rect) {
        let id = ui.id().with("search");
        let focused = ui.memory(|m| m.has_focus(id));
        let p = ui.painter();
        p.rect(
            rect,
            4.,
            theme::panel_dark(),
            Stroke::new(
                1.,
                if focused {
                    theme::accent()
                } else {
                    theme::divider()
                },
            ),
            StrokeKind::Inside,
        );
        let c = rect.left_center() + vec2(14., -1.);
        p.circle_stroke(c, 4.8, (1.4, text_color()));
        p.line_segment([c + vec2(3.4, 3.4), c + vec2(7., 7.)], (1.4, text_color()));
        if !self.query.is_empty()
            && close_button(
                ui,
                Rect::from_center_size(rect.right_center() - vec2(14., 0.), vec2(24., 24.)),
                "Clear search",
            )
        {
            self.query.clear();
            ui.memory_mut(|m| m.request_focus(id));
        }
        ui.place(
            rect.shrink2(vec2(27., 1.)),
            egui::TextEdit::singleline(&mut self.query)
                .id(id)
                .font(FontId::proportional(13.))
                .vertical_align(egui::Align::Center)
                .hint_text("Search beta features")
                .frame(egui::Frame::NONE)
                .desired_width(f32::INFINITY),
        );
    }

    fn enrollment(&mut self, ui: &Ui, rect: Rect) {
        let name = "Auto-Enable Upcoming Features";
        let switch = Rect::from_center_size(rect.right_center() - vec2(17., 0.), vec2(34., 20.));
        let response = hit(ui, rect.with_min_x(rect.right() - 216.), "enroll");
        if response.clicked() {
            self.draft.auto_enroll ^= true;
        }
        let enabled = self.draft.auto_enroll;
        response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, enabled, name));
        let p = ui.painter();
        if rect.width() >= 390. {
            p.text(
                rect.left_center(),
                Align2::LEFT_CENTER,
                "Select beta features to activate",
                FontId::proportional(12.),
                text_color(),
            );
        }
        p.text(
            switch.left_center() - vec2(7., 0.),
            Align2::RIGHT_CENTER,
            name,
            FontId::proportional(12.),
            text_color(),
        );
        let t = ui.ctx().animate_bool(response.id, enabled);
        let off = theme::text_dim().lerp_to_gamma(theme::panel(), 0.4);
        p.rect_filled(switch, 10., off.lerp_to_gamma(theme::success(), t));
        p.circle_filled(
            switch.left_center() + vec2(10. + 14. * t, 0.),
            8.,
            theme::panel().lerp_to_gamma(Color32::WHITE, t),
        );
        if response.has_focus() || response.hovered() {
            p.rect_stroke(switch, 10., (1., text_color()), StrokeKind::Inside);
        }
        response.on_hover_text("Auto-enroll in Beta Features unless you have set a preference.");
    }

    fn row(&mut self, ui: &mut Ui, f: &Feature, index: usize, name_width: f32) {
        let expanded = !self.collapsed.contains(f.id);
        let summary = f
            .description
            .split_once(". ")
            .map_or(f.description, |(first, _)| &f.description[..=first.len()]);
        let copy = if expanded { f.description } else { summary };
        let width = ui.available_width();
        let details = ui.painter().layout(
            copy.into(),
            FontId::proportional(13.),
            text_color(),
            (width - name_width - 35.).max(40.),
        );
        let title = ui.painter().layout(
            f.title.into(),
            FontId::proportional(13.),
            text_color(),
            name_width - 42.,
        );
        let height = (details.size().y.max(title.size().y) + 24.).max(60.);
        let (row, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let name = row.with_max_x(row.left() + name_width);
        let info = row.with_min_x(row.right() - 32.);
        let body = row.with_min_x(name.right()).with_max_x(info.left());
        let toggle = hit(ui, body, "details");
        if toggle.clicked() && !self.collapsed.remove(f.id) {
            self.collapsed.insert(f.id);
        }
        let p = ui.painter();
        let fill = if ui.rect_contains_pointer(row) || toggle.has_focus() {
            theme::hover_bg()
        } else if index % 2 == 1 {
            theme::divider()
        } else {
            theme::panel()
        };
        p.rect_filled(row, 0., fill);
        let checked = self.draft.enabled(f);
        if checkbox(ui, name, f.title, checked, false) {
            self.draft.features.insert(f.id.into(), !checked);
        }
        p.galley(
            name.left_center() + vec2(35., -title.size().y / 2.),
            title,
            text_color(),
        );
        p.galley(
            body.left_center() - vec2(0., details.size().y / 2.),
            details,
            text_color(),
        );
        toggle.on_hover_text(if expanded {
            "Hide details"
        } else {
            "Show details"
        });
        let more = hit(ui, info, "learn_more");
        let color = if more.hovered() || more.has_focus() {
            theme::info()
        } else {
            text_color()
        };
        let c = info.center();
        p.circle_stroke(c, 7., (1.4, color));
        p.circle_filled(c - vec2(0., 3.), 1., color);
        p.line_segment([c - vec2(0., 0.5), c + vec2(0., 4.)], (1.6, color));
        more.widget_info(|| WidgetInfo::labeled(WidgetType::Link, true, "Learn More"));
        if more.on_hover_text("Learn More").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(f.docs_url));
        }
    }

    fn table(&mut self, ui: &mut Ui, rect: Rect) {
        let query = self.query.trim().to_lowercase();
        let matches: Vec<_> = REGISTRY
            .iter()
            .filter(|f| {
                [f.id, f.title, f.description]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            })
            .collect();
        let count = matches.iter().filter(|f| self.draft.enabled(f)).count();
        let all = count > 0 && count == matches.len();
        let header = rect.with_max_y(rect.top() + 36.);
        let name_width = (rect.width() * 0.31).clamp(90., 132.);
        ui.painter()
            .rect_stroke(rect, 2., (1., theme::menu_bar()), StrokeKind::Inside);
        ui.painter().rect_filled(header, 2., theme::panel_dark());
        if checkbox(
            ui,
            header.with_max_x(header.left() + 34.),
            "Select all matching features",
            all,
            count > 0 && !all,
        ) {
            for f in &matches {
                self.draft.features.insert(f.id.into(), !all);
            }
        }
        label(ui, header.with_min_x(header.left() + 35.), "Name");
        label(ui, header.with_min_x(header.left() + name_width), "Details");
        let bounds = rect.with_min_y(header.bottom()).shrink(1.);
        let mut list = ui.new_child(UiBuilder::new().max_rect(bounds));
        list.spacing_mut().item_spacing.y = 0.;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut list, |ui| {
                if matches.is_empty() {
                    ui.painter().text(
                        bounds.center(),
                        Align2::CENTER_CENTER,
                        "No matching features",
                        FontId::proportional(13.),
                        text_color(),
                    );
                }
                for (i, f) in matches.into_iter().enumerate() {
                    ui.push_id(f.id, |ui| self.row(ui, f, i, name_width));
                }
            });
    }

    fn contents(&mut self, ui: &mut Ui, size: egui::Vec2) -> (bool, bool) {
        ui.set_min_size(size);
        let window = Rect::from_min_size(ui.min_rect().min, size);
        let title = window.with_max_y(window.top() + 34.);
        ui.painter().rect_filled(title, 3., theme::panel_dark());
        crate::icons::paint_logo(
            ui.painter(),
            Rect::from_center_size(title.left_center() + vec2(18., 0.), vec2(16., 16.)),
        );
        ui.painter().text(
            title.left_center() + vec2(33., 0.),
            Align2::LEFT_CENTER,
            "Beta Features",
            FontId::proportional(14.),
            theme::text(),
        );
        let close = close_button(ui, title.with_min_x(title.right() - 36.), "Close");
        let inner = window.shrink2(vec2(20., 0.));
        let message = concat!(
            "Try out cool new features before they are released to everyone! ",
            "Please be aware that Beta features could be unstable. ",
            "Share your feedback to help us improve them."
        );
        let warning = ui.painter().layout(
            message.into(),
            FontId::proportional(13.),
            text_color().lerp_to_gamma(theme::panel(), 0.22),
            inner.width(),
        );
        let top = title.bottom() + 16.;
        let search_y = top + warning.size().y + 15.;
        ui.painter()
            .galley(pos2(inner.left(), top), warning, text_color());
        let band = |y, h| Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), h));
        self.search(ui, band(search_y, 30.));
        self.enrollment(ui, band(search_y + 40., 26.));
        let bottom = window.bottom() - 50.;
        self.table(
            ui,
            inner.with_min_y(search_y + 76.).with_max_y(bottom - 38.),
        );
        let restart = REGISTRY
            .iter()
            .any(|f| f.requires_restart && self.draft.enabled(f) != beta::enabled(f));
        let notice = band(bottom - 36., 32.);
        if let Some(message) = &self.error {
            ui.place(
                notice,
                egui::Label::new(RichText::new(message).color(theme::error())).truncate(),
            )
            .on_hover_text(message);
        } else if restart {
            label(ui, notice, "Restart Rustudio to apply these changes.");
        }
        let mut button = |x, title, fill, color| {
            let rect = Rect::from_min_size(pos2(x, bottom), vec2(98., 30.));
            let fill = if ui.rect_contains_pointer(rect) {
                theme::hover_bg().lerp_to_gamma(fill, 0.65)
            } else {
                fill
            };
            ui.place(
                rect,
                egui::Button::new(RichText::new(title).size(14.).color(color))
                    .min_size(rect.size())
                    .corner_radius(2.)
                    .fill(fill)
                    .stroke(Stroke::NONE),
            )
            .clicked()
        };
        let save = button(
            inner.right() - 202.,
            "Save",
            theme::accent(),
            theme::on_accent(),
        );
        let cancel = button(
            inner.right() - 98.,
            "Cancel",
            theme::divider(),
            theme::text(),
        );
        (save, close || cancel)
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let size = vec2(434., 511.).min(ctx.content_rect().size());
        let frame = egui::Frame::new()
            .fill(theme::panel())
            .inner_margin(0)
            .corner_radius(4);
        let response = egui::Modal::new("beta_features".into())
            .frame(frame)
            .show(ctx, |ui| {
                if size.y < 425. || size.x < 320. {
                    egui::ScrollArea::both()
                        .max_width(size.x)
                        .max_height(size.y)
                        .show(ui, |ui| self.contents(ui, size.max(vec2(320., 425.))))
                        .inner
                } else {
                    self.contents(ui, size)
                }
            });
        let (save, cancel) = response.inner;
        if save {
            match self.draft.save() {
                Ok(()) => return true,
                Err(e) => self.error = Some(format!("Could not save settings ({e})")),
            }
        }
        cancel || response.should_close()
    }
}
