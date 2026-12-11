//! Studio's viewport menu. Commands share the ribbon's availability and dispatch.
use crate::app::Editor;
use egui::{Key, Layout, PointerButton, Popup, PopupAnchor, PopupCloseBehavior, PopupKind, Response, Ui};

impl Editor {
    pub(crate) fn viewport_context_menu(&mut self, ui: &mut Ui, response: &Response) {
        if self.game.is_playing() {
            self.ui.viewport_menu_pos = None;
            self.ui.viewport_menu_rect = None;
            return;
        }

        let ctx = ui.ctx().clone();
        let (
            esc_pressed,
            focused,
            primary_pressed,
            middle_pressed,
            secondary_pressed,
            press_pos,
        ) = ctx.input(|i| {
            (
                i.key_pressed(Key::Escape),
                i.focused,
                i.pointer.primary_pressed(),
                i.pointer.button_pressed(PointerButton::Middle),
                i.pointer.secondary_pressed(),
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
            )
        });

        let prev_rect = self.ui.viewport_menu_rect;
        let was_open = self.ui.viewport_menu_pos.is_some();

        // Dismiss immediately on Escape, focus loss, any secondary press (so rapid
        // right-click spamming or right-drag camera look never leaves the menu stuck),
        // or a primary/middle press outside the open menu rect.
        if was_open {
            let press_inside_menu = press_pos
                .zip(prev_rect)
                .is_some_and(|(p, r)| r.contains(p));
            if esc_pressed
                || !focused
                || secondary_pressed
                || ((primary_pressed || middle_pressed) && !press_inside_menu)
            {
                self.ui.viewport_menu_pos = None;
                self.ui.viewport_menu_rect = None;
            }
        }

        // Open (or cleanly reposition) on a non-drag secondary click release on the viewport.
        if response.clicked_by(PointerButton::Secondary)
            && self.game.look_grab.is_none()
            && !self.game.look_grab_ended
            && self.drag.is_none()
            && self.part_drag.is_none()
        {
            if let Some(p) = response.interact_pointer_pos().or_else(|| response.hover_pos()) {
                let clicked_old_menu = was_open && prev_rect.is_some_and(|r| r.contains(p));
                if !clicked_old_menu {
                    let hit = self
                        .screen_gui_at(p)
                        .or_else(|| self.pick(response.rect, p, ctx.input(|i| i.modifiers.alt)));
                    match hit {
                        Some(r) if !self.game.doc.selection.contains(&r) => self.select(vec![r]),
                        None => self.select(Vec::new()),
                        _ => {}
                    }
                    self.ui.viewport_menu_pos = Some(p);
                    self.ui.viewport_menu_rect = None;
                }
            }
        }

        let Some(anchor_pos) = self.ui.viewport_menu_pos else {
            return;
        };

        let group_label = if self.game.doc.should_group_as_frame(&self.game.doc.selection) {
            "Group as Frame"
        } else {
            "Group as Model"
        };
        let mut action = None;
        let popup_id = response.id.with("viewport_context_menu");
        let popup_resp = Popup::new(
            popup_id,
            ctx.clone(),
            PopupAnchor::Position(anchor_pos),
            response.layer_id,
        )
        .kind(PopupKind::Menu)
        .layout(Layout::top_down_justified(egui::Align::Min))
        .style(egui::containers::menu::menu_style)
        .gap(0.0)
        .open(true)
        .close_behavior(PopupCloseBehavior::IgnoreClicks)
        .show(|ui| {
            ui.set_min_width(254.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut item = |ui: &mut Ui, label: &str, shortcut: &str, command: &'static str| {
                let enabled = match command {
                    "parents" => self.game.doc.selection.iter().any(|r| self.game.doc.dom.get_by_ref(*r).is_some_and(|i| i.parent().is_some())),
                    "children" => self.game.doc.selection.iter().any(|r| self.game.doc.dom.get_by_ref(*r).is_some_and(|i| !i.children().is_empty())),
                    "focus" => self.selection_bounds().is_some(),
                    "comment" => !self.game.doc.selection.is_empty(),
                    _ => self.action_state(command).0,
                };
                // Checkable items (Align Dragged Objects) show their tick.
                let checked = if command == "align_dragged" { self.action_state(command).1 } else { None };
                let eff_sc = self.ui.shortcuts.menu_display_shortcut(command, shortcut);
                if crate::studio_actions::menu_item_at(ui, label, &eff_sc, enabled, checked, 182.0, 254.0).clicked() {
                    action = Some(command);
                }
            };
            item(ui,"Cut","Ctrl+X","cut");
            item(ui,"Copy","Ctrl+C","copy");
            ui.add_enabled_ui(false, |ui| { ui.menu_button(crate::studio_actions::sub_label("Copy As"), |_| {}); });
            item(ui,"Paste","Ctrl+V","paste");
            item(ui,"Paste Into","Ctrl+Shift+V","paste_into");
            item(ui,"Paste at Original Location","","paste_original");
            item(ui,"Paste into at Original Location","","paste_into_original");
            item(ui,"Duplicate","Ctrl+D","duplicate");
            item(ui,"Delete","Del","delete");
            ui.separator();
            item(ui,group_label,"Ctrl+G","group");
            item(ui,"Group as Folder","Ctrl+Alt+G","group_folder");
            item(ui,"Ungroup","Ctrl+U","ungroup");
            item(ui,"Union","Ctrl+Shift+G","union");
            item(ui,"Intersect","Ctrl+Shift+I","intersect");
            item(ui,"Negate","Ctrl+Shift+N","negate");
            item(ui,"Separate","Ctrl+Shift+U","separate");
            ui.add_enabled_ui(false, |ui| { ui.menu_button(crate::studio_actions::sub_label("Generate"), |_| {}); });
            item(ui,"Select Parent(s)","","parents");
            item(ui,"Select Children","","children");
            item(ui,"Zoom to","F","focus");
            item(ui,"Add Comment…","","comment");
            item(ui,"Show Orientation Indicator","","orientation_indicator");
            item(ui,"Align Dragged Objects","","align_dragged");
            ui.separator();
            item(ui,"Select Connections","Alt+C","connections");
            item(ui,"Select Connection 0","Alt+1","connection_0");
            item(ui,"Select Connection 1","Alt+2","connection_1");
            item(ui,"Swap Attachments","","swap_attachments");
            ui.separator();
            item(ui,"Insert Part","","part");
            item(ui,"Insert Object…","Ctrl+I","insert_object");
            ui.separator();
            for label in ["Convert to Package", "Publish to Package", "Undo Changes to Package", "Get Latest Package", "View Script Changes…", "Package Details", "Update All", "Compare Package Versions"] {
                item(ui,label,"","unsupported_package");
            }
            ui.separator();
            item(ui,"Help","","documentation");
        });
        if let Some(ir) = popup_resp {
            self.ui.viewport_menu_rect = Some(ir.response.rect);
        }
        if let Some(action) = action {
            self.ui.viewport_menu_pos = None;
            self.ui.viewport_menu_rect = None;
            match action {
                "parents" | "children" => {
                    let mut refs = Vec::new();
                    for r in &self.game.doc.selection {
                        if let Some(i) = self.game.doc.dom.get_by_ref(*r) {
                            if action == "parents" {
                                if i.parent().is_some() && !refs.contains(&i.parent()) { refs.push(i.parent()); }
                            } else {
                                for r in i.children() { if !refs.contains(r) { refs.push(*r); } }
                            }
                        }
                    }
                    self.select(refs);
                }
                "focus" => self.focus_selection(),
                "comment" => {
                    if let Some(&r) = self.game.doc.selection.first() {
                        self.part_comments.open_composer(r);
                    }
                }
                _ => self.ui_action(&ctx, action),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, Pos2, RawInput, Rect, Sense, pos2, vec2};

    fn run_frame(ctx: &egui::Context, ed: &mut Editor, events: Vec<Event>, time: f64) {
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            time: Some(time),
            focused: true,
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(std::mem::take(&mut raw), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let rect = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
                let vp_layer = ui.layer_id();
                let over_ui = ctx
                    .input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()))
                    .is_some_and(|p| {
                        ctx.layer_id_at(p)
                            .is_some_and(|l| l != vp_layer && l.order != egui::Order::Background)
                    });
                let resp = ui.allocate_rect(
                    rect,
                    if over_ui { Sense::hover() } else { Sense::click_and_drag() },
                );
                ed.viewport_context_menu(ui, &resp);
            });
        });
        out.textures_delta.clear();
    }

    fn right_click(ctx: &egui::Context, ed: &mut Editor, pos: Pos2, t: &mut f64) {
        *t += 0.05;
        run_frame(
            ctx,
            ed,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Secondary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            *t,
        );
        *t += 0.05;
        run_frame(
            ctx,
            ed,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Secondary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            *t,
        );
    }

    #[test]
    fn right_click_reopens_cleanly_on_spam_and_closes_on_drag_or_outside_click() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        let mut t = 1.0;

        // Warm-up frame so viewport area exists.
        run_frame(&ctx, ed, vec![], t);
        assert!(ed.ui.viewport_menu_pos.is_none());

        // 1. Right-click at P1 opens menu at P1.
        let p1 = pos2(200.0, 200.0);
        right_click(&ctx, ed, p1, &mut t);
        assert_eq!(ed.ui.viewport_menu_pos, Some(p1));

        // 2. Spam right-click rapidly at 6 different spots outside the menu:
        //    every click must cleanly reposition to the new spot (never close or stick).
        for i in 0..6 {
            let p = pos2(800.0 - (i as f32) * 90.0, 120.0 + (i as f32) * 40.0);
            right_click(&ctx, ed, p, &mut t);
            assert_eq!(
                ed.ui.viewport_menu_pos,
                Some(p),
                "right-click #{i} at {p:?} should reopen menu at {p:?}"
            );
        }

        // 3. Right-click-drag outside the menu dismisses it immediately and keeps it closed.
        t += 0.05;
        let d_start = pos2(900.0, 300.0);
        let d_end = pos2(980.0, 340.0);
        run_frame(
            &ctx,
            ed,
            vec![
                Event::PointerMoved(d_start),
                Event::PointerButton {
                    pos: d_start,
                    button: PointerButton::Secondary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            t,
        );
        assert!(ed.ui.viewport_menu_pos.is_none(), "secondary press must close old menu");
        t += 0.05;
        run_frame(
            &ctx,
            ed,
            vec![
                Event::PointerMoved(d_end),
                Event::PointerButton {
                    pos: d_end,
                    button: PointerButton::Secondary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            t,
        );
        assert!(ed.ui.viewport_menu_pos.is_none(), "drag release must not reopen menu");

        // 4. Open again, then left-click outside dismisses immediately.
        right_click(&ctx, ed, pos2(150.0, 150.0), &mut t);
        assert_eq!(ed.ui.viewport_menu_pos, Some(pos2(150.0, 150.0)));
        t += 0.05;
        let outside = pos2(900.0, 600.0);
        run_frame(
            &ctx,
            ed,
            vec![
                Event::PointerMoved(outside),
                Event::PointerButton {
                    pos: outside,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            t,
        );
        assert!(ed.ui.viewport_menu_pos.is_none(), "primary press outside must dismiss menu");
    }
}
