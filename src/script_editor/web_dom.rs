//! Real DOM Luau Script Editor overlay bridge for `wasm32`.
//!
//! On Web (`wasm32`), mounts a genuine browser `<textarea>` + syntax-highlighted
//! `<pre>` backdrop (`web/script-editor.js`) over the Script Editor's `code_rect`,
//! giving native Safari/Chrome/iOS/Android copy/paste/selection handles, loupe,
//! 3-finger gestures, and smooth touch scrolling while staying bidirectionally
//! synchronized with Rustudio's Luau analyzer, autocomplete, Undo/Redo, Team
//! Create, and mobile toolbar.

use egui::{Color32, Rect};
use rbx_dom_weak::types::Ref;

use super::ResolvedScriptTheme;

#[derive(Debug, Clone)]
pub enum DomEvent {
    Edit {
        script_id: String,
        text: String,
        sel_start: usize,
        sel_end: usize,
    },
    Cursor {
        script_id: String,
        sel_start: usize,
        sel_end: usize,
    },
    Scroll {
        script_id: String,
        top_line: f32,
    },
    AcceptAutocomplete {
        script_id: String,
        index: usize,
    },
    SelectAutocomplete {
        script_id: String,
        index: usize,
    },
    TriggerAutocomplete {
        script_id: String,
        cursor_char: usize,
    },
    DismissAutocomplete {
        script_id: String,
    },
    ZoomDelta {
        delta: f64,
    },
    ZoomReset,
    Shortcut {
        action: String,
    },
    Focus {
        focused: bool,
    },
}

#[derive(Debug, Clone)]
pub struct DomDiag {
    pub line: usize,
    pub severity: &'static str,
}

#[derive(Debug, Clone)]
pub struct DomAutocompleteItem {
    pub label: String,
    pub detail: String,
    pub kind: &'static str,
}

#[derive(Debug, Clone)]
pub struct WebDomFrame {
    pub script_ref: Ref,
    pub script_id: String,
    pub host_layer_id: egui::LayerId,
    pub code_rect: Rect,
    pub text: String,
    pub text_version: u64,
    pub font_pt: f32,
    pub tab_size: usize,
    pub read_only: bool,
    pub theme: ResolvedScriptTheme,
    pub diags: Vec<DomDiag>,
    pub ac_open: bool,
    pub ac_selected: usize,
    pub ac_items: Vec<DomAutocompleteItem>,
    pub goto_line: Option<usize>,
    pub scroll_top_line: Option<f32>,
    pub set_cursor: Option<(usize, usize)>,
    pub open_find: bool,
    pub request_focus: bool,
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen::JsCast;

    struct State {
        wakeup_registered: bool,
        _wakeup_closure: Option<Closure<dyn FnMut()>>,
        pending_frame: Option<WebDomFrame>,
        last_occluded: bool,
        last_visible: bool,
        focused: bool,
        active_script: Option<Ref>,
        external_version: u64,
        last_dom_text: String,
        last_dom_script: String,
        pending_cursor: Option<(usize, usize)>,
        pending_open_find: bool,
        pending_focus: bool,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                wakeup_registered: false,
                _wakeup_closure: None,
                pending_frame: None,
                last_occluded: false,
                last_visible: false,
                focused: false,
                active_script: None,
                external_version: 1,
                last_dom_text: String::new(),
                last_dom_script: String::new(),
                pending_cursor: None,
                pending_open_find: false,
                pending_focus: false,
            }
        }
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    fn js_obj() -> Option<js_sys::Object> {
        let win = web_sys::window()?;
        if js_sys::Reflect::get(&win, &"__rswScriptDomDisabled".into())
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return None;
        }
        let val = js_sys::Reflect::get(&win, &"__rswScriptDom".into()).ok()?;
        val.dyn_into::<js_sys::Object>().ok()
    }

    pub fn is_enabled() -> bool {
        js_obj().is_some()
    }

    pub fn is_occluded() -> bool {
        STATE.with(|s| s.borrow().last_occluded)
    }

    pub fn is_focused() -> bool {
        if let Some(obj) = js_obj() {
            if let Ok(f) = js_sys::Reflect::get(&obj, &"isFocused".into()) {
                if let Some(func) = f.dyn_ref::<js_sys::Function>() {
                    if func.call0(&obj).ok().and_then(|v| v.as_bool()).unwrap_or(false) {
                        return true;
                    }
                }
            }
        }
        STATE.with(|s| s.borrow().focused)
    }

    pub fn active_script() -> Option<Ref> {
        STATE.with(|s| s.borrow().active_script)
    }

    pub fn mark_external_edit(script_id: &str, cursor: Option<(usize, usize)>, focus: bool) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.external_version = st.external_version.wrapping_add(1);
            if st.last_dom_script == script_id {
                st.last_dom_text.clear();
            }
            if let Some(c) = cursor {
                st.pending_cursor = Some(c);
            }
            if focus {
                st.pending_focus = true;
            }
        });
    }

    pub fn request_open_find() {
        STATE.with(|s| {
            s.borrow_mut().pending_open_find = true;
        });
    }

    pub fn current_version_for(script_id: &str, text: &str) -> u64 {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.last_dom_script != script_id {
                st.last_dom_script = script_id.to_string();
                st.last_dom_text = text.to_string();
                st.external_version = st.external_version.wrapping_add(1);
            } else if st.last_dom_text != text {
                st.last_dom_text = text.to_string();
                st.external_version = st.external_version.wrapping_add(1);
            }
            st.external_version
        })
    }

    pub fn ensure_wakeup(ctx: &egui::Context) {
        let Some(obj) = js_obj() else { return };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.wakeup_registered {
                return;
            }
            let ctx_clone = ctx.clone();
            let cb = Closure::<dyn FnMut()>::new(move || {
                ctx_clone.request_repaint();
            });
            if let Ok(f) = js_sys::Reflect::get(&obj, &"setWakeup".into()) {
                if let Some(func) = f.dyn_ref::<js_sys::Function>() {
                    let _ = func.call1(&obj, cb.as_ref());
                    st.wakeup_registered = true;
                    st._wakeup_closure = Some(cb);
                }
            }
        });
    }

    pub fn take_events() -> Vec<DomEvent> {
        let Some(obj) = js_obj() else {
            return Vec::new();
        };
        let Ok(f) = js_sys::Reflect::get(&obj, &"takeEvents".into()) else {
            return Vec::new();
        };
        let Some(func) = f.dyn_ref::<js_sys::Function>() else {
            return Vec::new();
        };
        let Ok(arr_val) = func.call0(&obj) else {
            return Vec::new();
        };
        let Ok(arr) = arr_val.dyn_into::<js_sys::Array>() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(arr.length() as usize);
        for i in 0..arr.length() {
            let item = arr.get(i);
            let kind = js_sys::Reflect::get(&item, &"kind".into())
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let sid = js_sys::Reflect::get(&item, &"scriptId".into())
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            match kind.as_str() {
                "edit" => {
                    let text = js_sys::Reflect::get(&item, &"text".into())
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    let sel_start = js_sys::Reflect::get(&item, &"selStart".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize;
                    let sel_end = js_sys::Reflect::get(&item, &"selEnd".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(sel_start as f64) as usize;
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.last_dom_script = sid.clone();
                        st.last_dom_text = text.clone();
                    });
                    out.push(DomEvent::Edit {
                        script_id: sid,
                        text,
                        sel_start,
                        sel_end,
                    });
                }
                "cursor" => {
                    let sel_start = js_sys::Reflect::get(&item, &"selStart".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize;
                    let sel_end = js_sys::Reflect::get(&item, &"selEnd".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(sel_start as f64) as usize;
                    out.push(DomEvent::Cursor {
                        script_id: sid,
                        sel_start,
                        sel_end,
                    });
                }
                "scroll" => {
                    let top_line = js_sys::Reflect::get(&item, &"topLine".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as f32;
                    out.push(DomEvent::Scroll {
                        script_id: sid,
                        top_line: top_line.max(0.0),
                    });
                }
                "accept_ac" => {
                    let index = js_sys::Reflect::get(&item, &"index".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize;
                    out.push(DomEvent::AcceptAutocomplete {
                        script_id: sid,
                        index,
                    });
                }
                "select_ac" => {
                    let index = js_sys::Reflect::get(&item, &"index".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize;
                    out.push(DomEvent::SelectAutocomplete {
                        script_id: sid,
                        index,
                    });
                }
                "trigger_ac" => {
                    let cursor_char = js_sys::Reflect::get(&item, &"cursorChar".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize;
                    out.push(DomEvent::TriggerAutocomplete {
                        script_id: sid,
                        cursor_char,
                    });
                }
                "dismiss_ac" => {
                    out.push(DomEvent::DismissAutocomplete { script_id: sid });
                }
                "zoom" => {
                    let delta = js_sys::Reflect::get(&item, &"delta".into())
                        .ok()
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0);
                    out.push(DomEvent::ZoomDelta { delta });
                }
                "zoom_reset" => {
                    out.push(DomEvent::ZoomReset);
                }
                "shortcut" => {
                    let action = js_sys::Reflect::get(&item, &"action".into())
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    out.push(DomEvent::Shortcut { action });
                }
                "focus" => {
                    let focused = js_sys::Reflect::get(&item, &"focused".into())
                        .ok()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    STATE.with(|s| {
                        s.borrow_mut().focused = focused;
                    });
                    out.push(DomEvent::Focus { focused });
                }
                _ => {}
            }
        }
        out
    }

    pub fn exec_command(cmd: &str, arg: Option<&str>) {
        let Some(obj) = js_obj() else { return };
        if let Ok(f) = js_sys::Reflect::get(&obj, &"execCommand".into()) {
            if let Some(func) = f.dyn_ref::<js_sys::Function>() {
                let a = match arg {
                    Some(s) => JsValue::from_str(s),
                    None => JsValue::UNDEFINED,
                };
                let _ = func.call2(&obj, &JsValue::from_str(cmd), &a);
            }
        }
    }

    pub fn queue_frame(mut frame: WebDomFrame) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if frame.set_cursor.is_none() {
                frame.set_cursor = st.pending_cursor.take();
            } else {
                st.pending_cursor = None;
            }
            if st.pending_open_find {
                frame.open_find = true;
                st.pending_open_find = false;
            }
            if st.pending_focus {
                frame.request_focus = true;
                st.pending_focus = false;
            }
            st.active_script = Some(frame.script_ref);
            st.pending_frame = Some(frame);
        });
    }

    fn css_rgba(c: Color32) -> String {
        if c.a() == 255 {
            format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
        } else {
            format!("rgba({},{},{},{:.3})", c.r(), c.g(), c.b(), c.a() as f32 / 255.0)
        }
    }

    enum Overlay {
        Clear,
        Hidden,
        ColorDialog { bounds: Rect, modern: bool },
    }

    fn editor_overlay(
        ctx: &egui::Context,
        rect: Rect,
        host_layer_id: egui::LayerId,
    ) -> Overlay {
        if egui::Popup::is_any_open(ctx) {
            return Overlay::Hidden;
        }
        if let Some(modal) = ctx.memory(|m| m.top_modal_layer()) {
            if modal != host_layer_id {
                return Overlay::Hidden;
            }
        }
        let ignore_ids = [
            egui::Id::new("rustudio_virtual_cursor"),
            egui::Id::new("mobile_hud_eye_toggle"),
            egui::Id::new("publish_toast"),
            egui::Id::new("update_toast"),
        ];
        let in_mobile_drawer = host_layer_id.id == egui::Id::new("mobile_drawer_sheet");
        let mobile_top_overlays = [
            egui::Id::new("mobile_menu_sheet"),
            egui::Id::new("color_dialog"),
            egui::Id::new("color_dialog_modern"),
            egui::Id::new("brickcolor_popup"),
        ];
        let overlays = ctx.memory(|m| {
            let vis = m.areas().visible_layer_ids();
            let mut seen_host = false;
            m.layer_ids()
                .filter(|l| {
                    if *l == host_layer_id {
                        seen_host = true;
                        return false;
                    }
                    // Only layers strictly above `host_layer_id` in egui's
                    // back-to-front paint order can occlude the script editor.
                    // In Mobile UI, `mobile_drawer_sheet` is already the top
                    // Foreground sheet — ignore previous-frame mobile HUD /
                    // drawer-dock layers that briefly linger in `visible_layer_ids`
                    // on the exact frame the drawer expands to fullscreen.
                    let strictly_above = if in_mobile_drawer {
                        l.order > host_layer_id.order
                            || (seen_host
                                && l.order == host_layer_id.order
                                && mobile_top_overlays.contains(&l.id))
                    } else {
                        l.order > host_layer_id.order
                            || (seen_host && l.order == host_layer_id.order)
                    };
                    strictly_above
                        && vis.contains(l)
                        && !ignore_ids.contains(&l.id)
                        && matches!(
                            l.order,
                            egui::Order::Middle | egui::Order::Foreground | egui::Order::Tooltip
                        )
                        && m.areas().is_interactable(*l)
                })
                .filter_map(|l| m.area_rect(l.id).map(|r| (l, r)))
                .collect::<Vec<_>>()
        });
        // The full-screen color picker backdrop only intercepts input. Keep the
        // DOM editor's typography and scroll offsets around the actual dialog.
        let mut result = Overlay::Clear;
        for (layer, bounds) in overlays {
            let bounds = ctx.layer_transform_to_global(layer)
                .map_or(bounds, |t| t.mul_rect(bounds));
            if !bounds.is_positive() || layer.id == egui::Id::new("color_dialog_block") {
                continue;
            }
            let modern = layer.id == egui::Id::new("color_dialog_modern");
            if modern || layer.id == egui::Id::new("color_dialog") {
                // egui keeps closed areas visible for one extra pass. Only
                // cut out a dialog when the canvas actually paints its layer.
                if ctx.graphics(|g| g.get(layer).is_some_and(|list| !list.is_empty())) {
                    result = Overlay::ColorDialog { bounds, modern };
                }
            } else if bounds.intersects(rect) {
                return Overlay::Hidden;
            }
        }
        result
    }

    pub fn end_frame(ctx: &egui::Context, force_hide: bool) {
        let Some(obj) = js_obj() else { return };
        let frame_opt = STATE.with(|s| s.borrow_mut().pending_frame.take());

        let Some(frame) = frame_opt else {
            let was_vis = STATE.with(|s| {
                let mut st = s.borrow_mut();
                let prev = st.last_visible;
                st.last_visible = false;
                st.last_occluded = false;
                st.focused = false;
                st.active_script = None;
                prev
            });
            if was_vis {
                if let Ok(f) = js_sys::Reflect::get(&obj, &"hide".into()) {
                    if let Some(func) = f.dyn_ref::<js_sys::Function>() {
                        let _ = func.call0(&obj);
                    }
                }
            }
            return;
        };

        let overlay = if force_hide
            || !frame.code_rect.is_positive()
            || frame.code_rect.width() < 24.0
            || frame.code_rect.height() < 24.0
        {
            Overlay::Hidden
        } else {
            editor_overlay(ctx, frame.code_rect, frame.host_layer_id)
        };
        let occluded = matches!(overlay, Overlay::Hidden);

        let flipped_occlusion = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let changed = st.last_occluded != occluded;
            st.last_occluded = occluded;
            st.last_visible = true;
            changed
        });
        if flipped_occlusion {
            ctx.request_repaint();
        }

        let zoom = ctx.zoom_factor().max(0.1);
        let cfg = js_sys::Object::new();
        let set = |target: &js_sys::Object, k: &str, v: JsValue| {
            let _ = js_sys::Reflect::set(target, &JsValue::from_str(k), &v);
        };

        set(&cfg, "visible", JsValue::TRUE);
        set(&cfg, "occluded", JsValue::from_bool(occluded));
        if let Overlay::ColorDialog { bounds, modern } = overlay {
            let dialog = js_sys::Object::new();
            let bounds = bounds.translate(-frame.code_rect.min.to_vec2());
            for (key, value) in [
                ("left", bounds.left()), ("top", bounds.top()),
                ("right", bounds.right()), ("bottom", bounds.bottom()),
                ("radius", if modern { 10.0 } else { 0.0 }),
            ] {
                set(&dialog, key, JsValue::from_f64((value * zoom) as f64));
            }
            if modern {
                let scrim = if rustudio_engine::theme::is_dark() {
                    "rgba(0,0,0,0.412)"
                } else {
                    "rgba(15,20,32,0.235)"
                };
                set(&dialog, "scrim", JsValue::from_str(scrim));
            }
            set(&cfg, "colorDialog", dialog.into());
        }
        set(&cfg, "scriptId", JsValue::from_str(&frame.script_id));
        set(&cfg, "x", JsValue::from_f64((frame.code_rect.min.x * zoom) as f64));
        set(&cfg, "y", JsValue::from_f64((frame.code_rect.min.y * zoom) as f64));
        set(&cfg, "w", JsValue::from_f64((frame.code_rect.width() * zoom) as f64));
        set(&cfg, "h", JsValue::from_f64((frame.code_rect.height() * zoom) as f64));
        set(&cfg, "fontPx", JsValue::from_f64((frame.font_pt * zoom) as f64));
        set(&cfg, "tabSize", JsValue::from_f64(frame.tab_size as f64));
        set(&cfg, "readOnly", JsValue::from_bool(frame.read_only));
        set(&cfg, "text", JsValue::from_str(&frame.text));
        set(&cfg, "textVersion", JsValue::from_f64(frame.text_version as f64));

        // Theme colors
        let t = &frame.theme;
        let colors = js_sys::Object::new();
        let bg = css_rgba(t.background);
        let gutter_bg = css_rgba(t.gutter_bg);
        let gutter_fg = css_rgba(t.gutter_fg);
        let text_col = css_rgba(t.plain.color);
        let kw = css_rgba(t.keyword.color);
        let bi = css_rgba(t.global.color);
        let ty = css_rgba(t.type_annotation.color);
        let st_col = css_rgba(t.string.color);
        let num = css_rgba(t.number.color);
        let com = css_rgba(t.comment.color);
        let fn_col = css_rgba(t.function_call.color);
        let prop_col = css_rgba(t.property.color);
        let op_col = css_rgba(t.operator.color);
        let active_line = css_rgba(t.decor.active_line_bg);
        let err_col = css_rgba(Color32::from_rgb(248, 81, 73));
        let warn_col = css_rgba(Color32::from_rgb(210, 153, 34));
        set(&colors, "bg", JsValue::from_str(&bg));
        set(&colors, "gutter-bg", JsValue::from_str(&gutter_bg));
        set(&colors, "gutter-fg", JsValue::from_str(&gutter_fg));
        set(&colors, "text", JsValue::from_str(&text_col));
        set(&colors, "caret", JsValue::from_str(&text_col));
        set(&colors, "kw", JsValue::from_str(&kw));
        set(&colors, "bi", JsValue::from_str(&bi));
        set(&colors, "ty", JsValue::from_str(&ty));
        set(&colors, "str", JsValue::from_str(&st_col));
        set(&colors, "num", JsValue::from_str(&num));
        set(&colors, "com", JsValue::from_str(&com));
        set(&colors, "fn", JsValue::from_str(&fn_col));
        set(&colors, "prop", JsValue::from_str(&prop_col));
        set(&colors, "op", JsValue::from_str(&op_col));
        set(&colors, "active-line", JsValue::from_str(&active_line));
        set(&colors, "err", JsValue::from_str(&err_col));
        set(&colors, "warn", JsValue::from_str(&warn_col));
        let theme_sig = format!("{bg}|{gutter_bg}|{text_col}|{kw}|{st_col}|{com}");
        set(&cfg, "themeSig", JsValue::from_str(&theme_sig));
        set(&cfg, "colors", colors.into());

        // Diagnostics
        let mut diag_sig = String::new();
        let diags_arr = js_sys::Array::new_with_length(frame.diags.len() as u32);
        for (i, d) in frame.diags.iter().enumerate() {
            let dobj = js_sys::Object::new();
            set(&dobj, "line", JsValue::from_f64(d.line as f64));
            set(&dobj, "severity", JsValue::from_str(d.severity));
            diags_arr.set(i as u32, dobj.into());
            diag_sig.push_str(&format!("{}:{},", d.line, d.severity));
        }
        set(&cfg, "diagSig", JsValue::from_str(&diag_sig));
        set(&cfg, "diags", diags_arr.into());

        // Autocomplete
        let mut ac_sig = format!("{}|{}|", frame.ac_open as u8, frame.ac_selected);
        let ac_arr = js_sys::Array::new();
        if frame.ac_open {
            for item in frame.ac_items.iter().take(24) {
                let aobj = js_sys::Object::new();
                set(&aobj, "label", JsValue::from_str(&item.label));
                set(&aobj, "detail", JsValue::from_str(&item.detail));
                set(&aobj, "kind", JsValue::from_str(item.kind));
                ac_arr.push(&aobj);
                ac_sig.push_str(&item.label);
                ac_sig.push(';');
            }
        }
        set(&cfg, "acOpen", JsValue::from_bool(frame.ac_open));
        set(&cfg, "acSelected", JsValue::from_f64(frame.ac_selected as f64));
        set(&cfg, "acSig", JsValue::from_str(&ac_sig));
        set(&cfg, "acItems", ac_arr.into());

        if let Some(ln) = frame.goto_line {
            set(&cfg, "gotoLine", JsValue::from_f64(ln as f64));
        }
        if let Some(top_ln) = frame.scroll_top_line {
            set(&cfg, "scrollTopLine", JsValue::from_f64(top_ln as f64));
        }
        if let Some((s, e)) = frame.set_cursor {
            let carr = js_sys::Array::new_with_length(2);
            carr.set(0, JsValue::from_f64(s as f64));
            carr.set(1, JsValue::from_f64(e as f64));
            set(&cfg, "setCursor", carr.into());
        }
        if frame.open_find {
            set(&cfg, "openFind", JsValue::TRUE);
        }
        if frame.request_focus {
            set(&cfg, "requestFocus", JsValue::TRUE);
        }

        if let Ok(f) = js_sys::Reflect::get(&obj, &"sync".into()) {
            if let Some(func) = f.dyn_ref::<js_sys::Function>() {
                let _ = func.call1(&obj, &cfg);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::*;

    pub fn is_enabled() -> bool {
        false
    }
    pub fn is_occluded() -> bool {
        false
    }
    pub fn is_focused() -> bool {
        false
    }
    pub fn active_script() -> Option<Ref> {
        None
    }
    pub fn mark_external_edit(_script_id: &str, _cursor: Option<(usize, usize)>, _focus: bool) {}
    pub fn request_open_find() {}
    pub fn current_version_for(_script_id: &str, _text: &str) -> u64 {
        0
    }
    pub fn ensure_wakeup(_ctx: &egui::Context) {}
    pub fn take_events() -> Vec<DomEvent> {
        Vec::new()
    }
    pub fn exec_command(_cmd: &str, _arg: Option<&str>) {}
    pub fn queue_frame(_frame: WebDomFrame) {}
    pub fn end_frame(_ctx: &egui::Context, _force_hide: bool) {}
}

pub use imp::*;
