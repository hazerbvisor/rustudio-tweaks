//! Integrated controls for the main desktop window only. Floating panels keep
//! their native frames, as do player-only windows and the mobile layout.
use egui::{pos2, vec2, Color32, Context, Rect, Sense, Stroke, Ui, ViewportCommand};
use rustudio_engine::theme;

pub fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        cfg!(any(windows, target_os = "linux"))
            && std::env::var_os("RUSTUDIO_NATIVE_TITLEBAR").is_none()
    })
}

/// The setup and compact Start screens have no desktop header.
pub fn sync(ctx: &Context, desktop_header: bool) {
    if !enabled() {
        return;
    }
    let old = ctx.data_mut(|d| {
        let id = egui::Id::new("desktop-header");
        let old = d.get_temp::<bool>(id).unwrap_or(true);
        d.insert_temp(id, desktop_header);
        old
    });
    if old != desktop_header {
        ctx.send_viewport_cmd(ViewportCommand::Decorations(!desktop_header));
        #[cfg(windows)]
        windows::set_button(Rect::NOTHING, 1.0);
    }
}

/// Reserve the desktop buttons and leave the whole blank area draggable.
pub fn caption_rect(ui: &Ui) -> (Rect, bool) {
    let mut rect = ui.available_rect_before_wrap();
    if !enabled() {
        return (rect, false);
    }
    rect.max.x = ui.ctx().content_rect().right() - WIDTH;
    let close = buttons(ui, 32.0);
    drag(ui, rect);
    let mirrored_right = 2.0 * ui.max_rect().center().x - rect.left();
    if mirrored_right - rect.left() >= 160.0 {
        rect.max.x = rect.right().min(mirrored_right);
    }
    (rect, close)
}

pub fn caption(ui: &mut Ui, rect: Rect, text: impl Into<String>) -> egui::Response {
    let label = egui::Label::new(egui::RichText::new(text.into()).color(theme::text()))
        .selectable(!enabled())
        .truncate();
    if enabled() {
        ui.place(rect, label)
    } else {
        ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        )
        .add(label)
    }
}

pub fn drag(ui: &Ui, rect: Rect) {
    if !enabled() || !rect.is_positive() {
        return;
    }
    let r = ui.interact(rect, ui.id().with("window-drag"), Sense::click_and_drag());
    if r.double_clicked() {
        toggle_maximize(ui.ctx());
    } else if r.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

fn toggle_maximize(ctx: &Context) {
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
}

// Match the 32-point Studio menu row and standard desktop caption button widths.
const BUTTON_WIDTH: f32 = 46.0;
pub const WIDTH: f32 = BUTTON_WIDTH * 3.0;

/// Returns true on close so the caller can use the regular unsaved-work checks.
pub fn buttons(ui: &Ui, height: f32) -> bool {
    let ctx = ui.ctx();
    let screen = ctx.content_rect();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    let mut close = false;
    for (index, label) in [
        "Minimize",
        if maximized { "Restore" } else { "Maximize" },
        "Close",
    ]
    .into_iter()
    .enumerate()
    {
        let rect = Rect::from_min_size(
            pos2(
                screen.right() - WIDTH + index as f32 * BUTTON_WIDTH,
                screen.top(),
            ),
            vec2(BUTTON_WIDTH, height),
        );
        #[cfg(windows)]
        if index == 1 {
            windows::set_button(rect, ctx.pixels_per_point());
        }
        let response = ui.interact(rect, ui.id().with(("caption", index)), Sense::click());
        let hot = response.hovered() || response.is_pointer_button_down_on();
        let painter = ui.painter();
        if hot {
            let fill = if index == 2 {
                Color32::from_rgb(196, 43, 28)
            } else {
                theme::hover_bg()
            };
            painter.rect_filled(rect, 0.0, fill);
        }
        let color = if hot && index == 2 {
            Color32::WHITE
        } else {
            theme::text()
        };
        let stroke = Stroke::new(1.0, color);
        let icon = Rect::from_center_size(rect.center(), vec2(10.0, 10.0));
        match index {
            0 => {
                painter.hline(icon.x_range(), icon.center().y, stroke);
            }
            1 => {
                let mut front = icon;
                if maximized {
                    front.min.y += 2.0;
                    front.max.x -= 2.0;
                    let back = front.translate(vec2(2.0, -2.0));
                    painter.line(
                        vec![
                            pos2(back.left(), front.top()),
                            back.left_top(),
                            back.right_top(),
                            back.right_bottom(),
                            pos2(front.right(), back.bottom()),
                        ],
                        stroke,
                    );
                }
                painter.rect_stroke(front, 0.0, stroke, egui::StrokeKind::Inside);
            }
            _ => {
                painter.line_segment([icon.left_top(), icon.right_bottom()], stroke);
                painter.line_segment([icon.left_bottom(), icon.right_top()], stroke);
            }
        }
        if response.on_hover_text(label).clicked() {
            match index {
                0 => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                1 => toggle_maximize(ctx),
                _ => close = true,
            }
        }
    }
    close
}

/// Delegate interactive edge and corner resizing to winit/the compositor.
pub fn resize(ui: &mut Ui) {
    let ctx = ui.ctx();
    use egui::{viewport::ResizeDirection as D, CursorIcon as C};
    if ctx.viewport_id() != egui::ViewportId::ROOT
        || !ctx.data(|d| {
            d.get_temp::<bool>(egui::Id::new("desktop-header"))
                .unwrap_or(false)
        })
    {
        return;
    }
    let Some((pos, pressed)) = ctx.input(|i| {
        if i.viewport().maximized == Some(true)
            || i.viewport().fullscreen == Some(true)
            || (i.pointer.any_down() && !i.pointer.primary_pressed())
        {
            return None;
        }
        Some((i.pointer.hover_pos()?, i.pointer.primary_pressed()))
    }) else {
        return;
    };
    let r = ctx.content_rect().shrink(4.0);
    let (direction, cursor) = match (
        pos.x < r.left(),
        pos.x > r.right(),
        pos.y < r.top(),
        pos.y > r.bottom(),
    ) {
        (true, _, true, _) => (D::NorthWest, C::ResizeNorthWest),
        (_, true, true, _) => (D::NorthEast, C::ResizeNorthEast),
        (true, _, _, true) => (D::SouthWest, C::ResizeSouthWest),
        (_, true, _, true) => (D::SouthEast, C::ResizeSouthEast),
        (true, _, _, _) => (D::West, C::ResizeWest),
        (_, true, _, _) => (D::East, C::ResizeEast),
        (_, _, true, _) => (D::North, C::ResizeNorth),
        (_, _, _, true) => (D::South, C::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if pressed {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
    }
}

// Windows 11 needs an actual non-client maximize hit for its Snap Layouts flyout.
// Keep all other hits, including Close, on the usual winit/egui path.
#[cfg(windows)]
pub mod windows {
    use std::cell::Cell;
    use windows_sys::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::ScreenToClient,
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{HTMAXBUTTON, WM_NCHITTEST},
        },
    };

    thread_local! {
        static MAXIMIZE: Cell<egui::Rect> = const { Cell::new(egui::Rect::NOTHING) };
    }

    pub fn set_button(rect: egui::Rect, scale: f32) {
        MAXIMIZE.set(egui::Rect::from_min_max(rect.min * scale, rect.max * scale));
    }

    pub fn install(hwnd: std::num::NonZeroIsize) {
        // SAFETY: installed on the root HWND's owning thread at creation. No
        // borrowed data is stored and the subclass lives only as long as HWND.
        unsafe {
            SetWindowSubclass(hwnd.get() as HWND, Some(hit_test), 1, 0);
        }
    }

    unsafe extern "system" fn hit_test(
        hwnd: HWND,
        msg: u32,
        w: usize,
        l: isize,
        _: usize,
        _: usize,
    ) -> isize {
        if msg == WM_NCHITTEST {
            let mut p = POINT {
                x: l as i16 as i32,
                y: (l >> 16) as i16 as i32,
            };
            if unsafe { ScreenToClient(hwnd, &mut p) } != 0
                && MAXIMIZE.get().contains(egui::pos2(p.x as f32, p.y as f32))
            {
                return HTMAXBUTTON as isize;
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, w, l) }
    }
}
