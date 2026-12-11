//! In-game interaction during Play, following the public Roblox docs:
//! ClickDetectors (MouseClick, RightMouseClick, hover, MaxActivationDistance),
//! the player's Mouse, chat (Player.Chatted), Tools and the hotbar,
//! Explosions, Sounds (real audio), Humanoid:MoveTo for NPCs, and a stand-in
//! for the chat system's ChatServiceRunner.

use std::sync::Arc;

use egui::{Color32, Rect};

use super::*;
use rustudio_engine::audio::Audio;
use rustudio_engine::runtime::ext::SoundCmd;
use rustudio_render::scene::vec3_of;

#[path = "game_menu.rs"]
pub mod game_menu;

/// What's under the cursor (refs belong to the DataModel shown when picked).
#[derive(Debug, Clone, Copy)]
pub struct Pointer {
    pub origin: Vec3,
    pub dir: Vec3,
    pub hit: Option<(Ref, Vec3)>,
    /// What a ClickDetector click meets along the same ray: Studio's click
    /// ray passes through parts with Transparency above 0.95 that have no
    /// ClickDetector (Mouse.Target still reports them).
    pub click: Option<(Ref, Vec3)>,
    pub xy: [f32; 2],
    pub view: [f32; 2],
    pub side: Side,
}

/// Input the viewport collected for the next play tick.
#[derive(Default)]
pub struct PlayInput {
    pub pointer: Option<Pointer>,
    /// (part clicked, where the click ray met it, mouse button 1 or 2).
    pub clicks: Vec<(Ref, Vec3, u8)>,
    /// (mouse button, pressed).
    pub buttons: Vec<(u8, bool)>,
    pub chat: Vec<String>,
    /// Hotbar slots toggled (0-based).
    pub slots: Vec<usize>,
    /// Hotbar slot reorder moves `(from, to)` (0-based).
    pub slot_moves: Vec<(usize, usize)>,
    /// Backspace pressed to drop the currently equipped Tool (when `CanBeDropped` is true).
    pub drop_tool: bool,
    /// Clicks whose world hit will be resolved by the gameplay worker.
    pub(crate) ray_clicks: Vec<(Pointer, u8)>,
}

/// Mouse presses accepted by the 3D world. Their matching releases belong
/// to it even if the pointer moves over a GUI or outside the viewport.
#[derive(Default)]
pub(crate) struct WorldMouseButtons {
    held: [bool; 2],
}

impl WorldMouseButtons {
    pub(crate) fn event(&mut self, button: u8, pressed: bool, accepts_press: bool) -> bool {
        let Some(held) = button.checked_sub(1).and_then(|index| self.held.get_mut(usize::from(index))) else {
            return false;
        };
        if pressed {
            if !accepts_press || *held {
                return false;
            }
            *held = true;
            true
        } else {
            std::mem::take(held)
        }
    }

    pub(crate) fn is_held(&self, button: u8) -> bool {
        button.checked_sub(1).and_then(|index| self.held.get(usize::from(index))).copied().unwrap_or(false)
    }
}

struct Equipped {
    tool: Ref,
    /// Each tool part relative to the handle.
    offsets: Vec<(Ref, Xform)>,
    client_told: bool,
}

/// A Tool's handle: its child BasePart named "Handle" (Roblox's RequiresHandle part).
/// (`Document::find_child` matches a class, and there is no class "Handle": every
/// equipped tool had no handle here and was never put in the hand.)
fn tool_handle(d: &Document, tool: Ref) -> Option<Ref> {
    d.dom.get_by_ref(tool)?.children().iter().copied().find(|c| {
        d.dom.get_by_ref(*c).is_some_and(|i| i.name == "Handle" && doc::is_a(&i.class, "BasePart"))
    })
}

/// Roblox `Tool.RequiresHandle` defaults to `true`: if `true`, the Tool must
/// have a direct `BasePart` child named `"Handle"` to equip / activate / touch-pickup.
fn tool_has_required_handle(d: &Document, tool: Ref) -> bool {
    matches!(d.prop(tool, "RequiresHandle"), Some(Variant::Bool(false)))
        || tool_handle(d, tool).is_some()
}

struct Walk {
    target: Vec3,
    since: f64,
    side: Side,
}

struct Track {
    server: Option<Ref>,
    client: Option<Ref>,
    /// Sound id still downloading.
    pending: Option<String>,
    /// The SoundId it last started with.
    id: Option<String>,
    /// SoundService:PlayLocalSound's copy: plays, but the Sound's own state
    /// (Playing, TimePosition, Ended) is not touched.
    detached: bool,
    /// Started via Resume() / Playing = true: start from the current
    /// TimePosition rather than resetting to the explicitly set TimePosition.
    resume: bool,
}

#[derive(Clone)]
pub struct Flash {
    pub pos: Vec3,
    pub radius: f32,
    pub born: f64,
}

#[derive(Default)]
pub struct GameState {
    pub input: PlayInput,
    // Viewport-side capture, retained between frames (not sent to the worker).
    world_mouse: WorldMouseButtons,
    pub(crate) last_pointer: Option<Pointer>,
    hover_detector: Option<(Ref, bool)>,
    /// Whether the cursor is over something clickable (hand cursor).
    pub clickable: bool,
    equipped: Option<Equipped>,
    active_server_tool: Option<Ref>,
    active_client_tool: Option<Ref>,
    /// A Tool only the client has, equipped by a client script (client refs): Studio's
    /// client welds it to its own character's hand and the server never hears of it
    /// (a game's script hands out its tools that way).
    client_tool: Option<Equipped>,
    /// Tools on the hotbar (server refs), in slot order.
    pub slots: Vec<Ref>,
    /// Recently `Backspace`-dropped tools (`tool_ref -> drop_time`) to debounce
    /// immediate touch-pickup re-equip on the next frame.
    dropped_tools: HashMap<Ref, f64>,
    walks: HashMap<Ref, Walk>,
    /// Humanoid:MoveTo target for the player's own character.
    pub move_target: Option<Vec3>,
    pub jump: bool,
    /// Humanoid:ChangeState for the player's own character (state name).
    pub forced_state: Option<String>,
    /// Seat:Sit asked for the player's own character (server seat).
    pub sit_on: Option<Ref>,
    /// States its Humanoid:SetStateEnabled turned off.
    pub states_off: HashSet<String>,
    audio: Option<Audio>,
    tracks: HashMap<u64, Track>,
    last_listener: Option<(Vec3, f64)>,
    occlusion_ema: HashMap<u64, f32>,
    removed_sounds: Vec<rustudio_engine::audio_scene::RemovedSound>,
    /// SoundService:PlayLocalSound calls so far (keys their copies).
    local_plays: u64,
    pub flashes: Vec<Flash>,
    /// Scheduled `Explosion.Parent = nil` cleanups (`(side, ref, remove_at_time)`).
    pub explosion_cleanups: Vec<(Side, Ref, f64)>,
    pub chat_open: bool,
    /// True once Roblox's real CoreScripts started in this Play session
    /// (suppresses rustudio's native fallback HUD / Escape menu / hotbar).
    pub core_scripts_active: bool,
    /// Frames the playtest view had chat available but closed: where the
    /// old "Press / to chat" hint was drawn (the self-test checks none is).
    pub chat_ready_frames: u64,
    pub chat_text: String,
    /// (line, time) shown over the viewport.
    pub chat_log: Vec<(String, f64)>,
    /// Player:Kick's message: the player was disconnected (Studio's
    /// "Disconnected" dialog shows over the game).
    pub kicked: Option<String>,
    /// Play time of the player's last input, and of the last Player.Idled.
    pub last_activity: f64,
    idled_at: f64,
    warned: HashSet<String>,
    /// Audio::play starts per sound key (RUSTUDIO_AUDIO_LOG measurement).
    pub audio_starts: HashMap<u64, u32>,
    /// The same per SoundId, and how often each id was fetched (self-test).
    pub audio_starts_by_id: HashMap<String, u32>,
    pub sound_fetches: HashMap<String, u32>,
    /// Sound ids that came back unavailable: not fetched again this session.
    sound_unavailable: HashSet<String>,
    /// GUI events from the viewport, fired on the client next tick.
    pub gui_events: Vec<rustudio_engine::gui::GuiEvent>,
    /// Where the client's GUI objects were drawn (AbsolutePosition / AbsoluteSize).
    pub gui_layout: HashMap<Ref, rustudio_engine::gui::GuiBox>,
    pub(crate) gui_layout_changed: bool,
    pub(crate) input_active: bool,
    /// Mouse buttons for UserInputService: (button, down, gameProcessedEvent).
    pub uis_mouse: Vec<(u8, bool, bool)>,
    /// Mouse-as-touch events (Device Simulator) and their gameProcessedEvent.
    pub touch_input: Vec<(crate::touch::TouchEvent, bool)>,
    /// The in-game menu (Esc) is open: the game gets no keys.
    pub menu_open: bool,
    /// Menu opened (true) / closed (false) since the last client tick
    /// (GuiService.MenuOpened / MenuClosed).
    pub menu_events: Vec<bool>,
    /// The menu's pages, tween and settings (game_menu.rs).
    pub menu: game_menu::MenuState,
    /// The menu's Reset Character / Leave were chosen.
    pub reset_request: bool,
    pub leave_request: bool,
    /// Keys pressed since the last tick (a same-frame tap included), and
    /// whether a focused TextBox had the keys then (gameProcessedEvent).
    pub key_taps: Vec<(egui::Key, bool)>,
    /// The same presses for the viewport's hotbar and chat keys: app.rs
    /// strips unmodified key events from egui's input while playing, so
    /// `key_pressed` never sees them there (only presses no TextBox took).
    pub hotbar_taps: Vec<egui::Key>,
}

impl GameState {
    /// Sounds playing now (the profiler's audio voices counter).
    pub(crate) fn audio_voices(&self) -> usize {
        self.audio.as_ref().map_or(0, |a| a.playing_count())
    }

    /// View > Mute: silences the sounds playing now (later ones read the flag).
    pub fn set_muted(&mut self, on: bool) {
        if let Some(a) = self.audio.as_mut() {
            a.set_muted(on);
        }
    }

    #[cfg(test)]
    pub(crate) fn init_silent_audio(&mut self) {
        self.audio = Some(Audio::silent());
    }

    #[cfg(test)]
    pub(crate) fn is_audio_local_muted(&self) -> Option<bool> {
        self.audio.as_ref().map(|a| a.is_local_muted())
    }

    #[cfg(test)]
    pub(crate) fn active_track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Whether a Sound with this SoundId is still being played (self-test).
    pub fn is_sound_live(&self, id: &str) -> bool {
        self.tracks.iter().any(|(k, t)| {
            t.id.as_deref() == Some(id) && self.audio.as_ref().is_some_and(|a| a.is_playing(*k))
        })
    }
}

/// An InputObject for a mouse button (1, 2; 0 = movement) at a GUI position.
pub fn mouse_input_object(
    lua: &mlua::Lua,
    button: u8,
    began: bool,
    at: Option<(f32, f32)>,
) -> mlua::Result<Value> {
    mouse_input_object_for_event(lua, None, button, began, at)
}

fn mouse_input_object_for_event(
    lua: &mlua::Lua,
    event_name: Option<&str>,
    button: u8,
    began: bool,
    at: Option<(f32, f32)>,
) -> mlua::Result<Value> {
    let kind = match button {
        1 => "MouseButton1",
        2 => "MouseButton2",
        // The wheel, forward / backward (Position.Z +1 / -1).
        3 | 4 => "MouseWheel",
        _ => "MouseMovement",
    };
    let state = match event_name {
        Some("InputBegan") => "Begin",
        Some("InputEnded") => "End",
        Some("InputChanged") => "Change",
        _ if matches!(button, 0 | 3 | 4) => "Change",
        _ if began => "Begin",
        _ => "End",
    };
    let (x, y) = at.unwrap_or((0.0, 0.0));
    let z = match button {
        3 => 1.0,
        4 => -1.0,
        _ => 0.0,
    };
    // Share the same InputObject instance as UserInputService (__rs_input_event)
    // so scripts deduplicating GuiObject.InputBegan + UserInputService.InputBegan
    // by InputObject identity (like Eclipse Animator) see one input, not two.
    if let Ok(f) = lua.globals().get::<mlua::Function>("__rs_input_object") {
        return f.call((state, kind, "Unknown", x, y, z));
    }
    let t = lua.create_table()?;
    for (prop, en, item) in [
        ("UserInputType", "UserInputType", kind),
        ("UserInputState", "UserInputState", state),
        ("KeyCode", "KeyCode", "Unknown"),
    ] {
        if let Some(k) = LEnumItem::from_name(en, item) {
            t.set(prop, rustudio_engine::ltypes::enum_value(lua, k)?)?;
        }
    }
    t.set(
        "Position",
        rustudio_engine::ltypes::LVector3(Vec3::new(x, y, z)).into_value(),
    )?;
    t.set(
        "Delta",
        rustudio_engine::ltypes::LVector3(Vec3::ZERO).into_value(),
    )?;
    // As a real InputObject (a userdata), like UserInputService's.
    match lua.globals().get::<mlua::Function>("__rs_new_input_object") {
        Ok(f) => f.call(t),
        Err(_) => Ok(Value::Table(t)),
    }
}

/// Fires the viewport's GUI events on the client: clicks, hover, text,
/// selection and scrolling.
pub fn fire_gui_events(rt: &Runtime, events: Vec<rustudio_engine::gui::GuiEvent>, gui_service: Option<Ref>) {
    use rustudio_engine::gui::{GuiArg, GuiEvent};
    let lua = &rt.lua;
    let debug = std::env::var_os("RUSTUDIO_GUI_DEBUG").is_some();
    rustudio_engine::runtime::domains::gui_input::focus_now(lua);
    let is_visible_now = |r: Ref, require_core: bool| -> bool {
        rt.world_mut().is_some_and(|w| {
            rustudio_engine::runtime::domains::gui_input::gui_is_effectively_visible(
                w.d(),
                r,
                require_core,
            )
        })
    };
    for ev in events {
        if debug
            && !matches!(
                &ev,
                GuiEvent::Fire(_, "MouseMoved" | "MouseEnter" | "MouseLeave", _)
            )
        {
            if let Some(mut w) = rt.world_mut() {
                let line = match &ev {
                    GuiEvent::Fire(r, name, _) => format!("[gui] {name} on {}", w.full_name(*r)),
                    other => format!("[gui] {other:?}"),
                };
                w.output.push((Level::Info, line));
            }
        }
        match ev {
            GuiEvent::Fire(r, name, args) => {
                // Threaded Play hit-tests against the previous snapshot: drop
                // stale hover / press / click events if the GuiObject (or any
                // ancestor) is already hidden or removed on the worker, so a
                // just-closed menu (e.g. SettingsHub) cannot re-select itself
                // via MouseEnter after clearing GuiService.SelectedCoreObject.
                if matches!(
                    name,
                    "MouseEnter"
                        | "MouseMoved"
                        | "InputBegan"
                        | "InputChanged"
                        | "MouseButton1Down"
                        | "MouseButton1Click"
                        | "MouseButton2Down"
                        | "MouseButton2Click"
                        | "Activated"
                        | "TouchTap"
                ) && !is_visible_now(r, false)
                {
                    continue;
                }
                let vals: Vec<Value> = args
                    .iter()
                    .filter_map(|a| match a {
                        GuiArg::Bool(b) => Some(Value::Boolean(*b)),
                        GuiArg::Num(n) => Some(Value::Number(*n)),
                        GuiArg::Input {
                            button,
                            began,
                            x,
                            y,
                        } => mouse_input_object_for_event(lua, Some(name), *button, *began, Some((*x, *y))).ok(),
                        // (the finger's own InputObject, shared with UserInputService's Touch events)
                        GuiArg::Touch { id, state, x, y } => {
                            let st = ["Begin", "Change", "End"][(*state as usize).min(2)];
                            lua.globals()
                                .get::<mlua::Function>("__rs_touch_object")
                                .and_then(|f| f.call::<Value>((*id, st, *x, *y)))
                                .ok()
                        }
                        GuiArg::TouchPositions(pts) => lua.create_table().ok().map(|tbl| {
                            for (i, &[x, y]) in pts.iter().enumerate() {
                                if let Ok(v) = lua.create_userdata(rustudio_engine::ltypes::LVector2(glam::Vec2::new(x, y))) {
                                    let _ = tbl.set(i + 1, v);
                                }
                            }
                            Value::Table(tbl)
                        }),
                    })
                    .collect();
                // A finger landing on a GuiObject: the input action system's
                // TouchPosition bindings with that UIModifier take it.
                if name == "InputBegan" && args.iter().any(|a| matches!(a, GuiArg::Touch { .. })) {
                    if let (Some(io), Ok(f)) = (vals.first().cloned(), lua.globals().get::<mlua::Function>("__rs_touch_ui")) {
                        let _ = f.call::<()>((rt.inst(r), io));
                    }
                }
                rt.fire(r, name, vals);
                if matches!(name, "MouseButton1Down" | "MouseButton1Up") {
                    rustudio_engine::runtime::domains::gui_input::ui_button(lua, rt.inst(r), name == "MouseButton1Down");
                }
                // UserInputService.TextBoxFocused / TextBoxFocusReleased(textBox)
                // go with a TextBox's Focused / FocusLost.
                let uis_ev = match name {
                    "Focused" => Some("TextBoxFocused"),
                    "FocusLost" => Some("TextBoxFocusReleased"),
                    _ => None,
                };
                if let Some(ev) = uis_ev {
                    let uis = rt.world_mut().and_then(|w| {
                        let d = w.d();
                        d.find_child(d.dom.root_ref(), "UserInputService")
                    });
                    if let Some(u) = uis {
                        rt.fire(u, ev, vec![rt.inst(r)]);
                    }
                }
            }
            GuiEvent::SetText(r, text) => {
                if let Ok(s) = lua.create_string(&text) {
                    rt.set(r, "Text", Value::String(s));
                }
            }
            GuiEvent::TextBoxUpdate {
                r,
                text,
                cursor,
                selection,
            } => {
                rustudio_engine::runtime::domains::gui_input::apply_textbox_edit(
                    lua, r, text, cursor, selection,
                );
            }
            GuiEvent::Select(sel) => {
                if let Some(s) = sel {
                    if !is_visible_now(s, false) {
                        continue;
                    }
                }
                if let Some(gs) = gui_service {
                    rt.set(
                        gs,
                        "SelectedObject",
                        sel.map(|s| rt.inst(s)).unwrap_or(Value::Nil),
                    );
                }
            }
            GuiEvent::SelectCore(sel) => {
                if let Some(s) = sel {
                    if !is_visible_now(s, true) {
                        continue;
                    }
                }
                if let Some(gs) = gui_service {
                    let _ = rustudio_engine::runtime::security::with_main_identity(
                        lua,
                        rustudio_engine::runtime::security::CORE,
                        || {
                            rt.set(
                                gs,
                                "SelectedCoreObject",
                                sel.map(|s| rt.inst(s)).unwrap_or(Value::Nil),
                            );
                            Ok::<(), mlua::Error>(())
                        },
                    );
                }
            }
            GuiEvent::GuiStateChanged(r) => {
                rustudio_engine::runtime::domains::gui_input::check_gui_state(lua, r);
            }
            GuiEvent::Scroll(r, d) => scroll_by(rt, r, d),
            GuiEvent::TouchScroll(r, d) => scroll_direct(rt, r, d),
        }
    }
    rt.dispatch();
}

/// A ScrollingFrame on its way to where the wheel sent it (Studio eases
/// each notch in over a few frames: captures/studio-widgets.txt in
/// checks/plugins/widgets, two notches 0 → 8, 24, 42 … 92, 103, 120 … 200).
struct SmoothScroll {
    pos: glam::Vec2,
    vel: glam::Vec2,
    target: glam::Vec2,
    /// The CanvasPosition last written: anything else there means a script
    /// moved the canvas, which ends the glide.
    written: glam::Vec2,
    acc: f32,
}

/// The glides of one VM (the game's, or the plugins' edit VM), kept in that
/// Lua state's app data: they go when the VM goes, and a new VM (a reload,
/// a new Play session) starts with none.
#[derive(Default)]
struct SmoothScrolls(HashMap<Ref, SmoothScroll>);

fn scrolls_mut(lua: &mlua::Lua) -> mlua::AppDataRefMut<'_, SmoothScrolls> {
    if lua.app_data_ref::<SmoothScrolls>().is_none() {
        lua.set_app_data(SmoothScrolls::default());
    }
    lua.app_data_mut::<SmoothScrolls>().expect("smooth scroll state")
}

/// A ScrollingFrame's CanvasPosition and how far it can scroll now (canvas
/// less the frame), from its last layout and its CanvasSize as it is now
/// (so a canvas a script resized is seen before the next layout). None
/// when the frame is gone.
fn scroll_range(rt: &rustudio_engine::runtime::Runtime, r: Ref) -> Option<(glam::Vec2, glam::Vec2)> {
    let w = rt.world_mut()?;
    let doc = w.d();
    if !doc.exists(r) {
        return None;
    }
    let cp = match doc.prop(r, "CanvasPosition") {
        Some(Variant::Vector2(v)) => glam::Vec2::new(v.x, v.y),
        _ => glam::Vec2::ZERO,
    };
    let laid = w.input.gui_layout.get(&r);
    let size = laid.map(|b| b.size).unwrap_or([0.0, 0.0]);
    let win = laid.and_then(|b| b.window).unwrap_or(size);
    let cs_prop = match doc.prop(r, "CanvasSize") {
        Some(Variant::UDim2(u)) => Some([u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32]),
        _ => None,
    };
    let sd = rustudio_render::scene::enum_u32(doc.prop(r, "ScrollingDirection")).unwrap_or(4);
    // The drawn canvas (AutomaticCanvasSize included), redone with the
    // current CanvasSize when the layout recorded how.
    let cs = match (laid.and_then(|b| cs_prop.and_then(|c| b.canvas_for(c))), laid.and_then(|b| b.canvas), cs_prop) {
        (Some(c), _, _) => c,
        (None, Some(c), _) => c,
        (None, None, Some(u)) => [u[0] * size[0] + u[1], u[2] * size[1] + u[3]],
        _ => size,
    };
    let max_x = if sd == 2 { 0.0 } else { (cs[0] - win[0]).max(0.0) };
    let max_y = if sd == 1 { 0.0 } else { (cs[1] - win[1]).max(0.0) };
    Some((cp, glam::Vec2::new(max_x, max_y)))
}

/// The wheel over a ScrollingFrame: its target moves by the notches
/// (ScrollWheelDeltaAmount pixels each), within the canvas; the canvas
/// glides there in `step_smooth_scrolls`. Another notch during a glide
/// adds to its target (Studio's two-notch capture); after a script wrote
/// CanvasPosition the next notch starts from the script's value.
fn scroll_by(rt: &rustudio_engine::runtime::Runtime, r: Ref, d: [f32; 2]) {
    let Some((cur, max)) = scroll_range(rt, r) else {
        return;
    };
    let delta = glam::Vec2::new(d[0], d[1]) * mech::GUI_SCROLL_PX_PER_POINT;
    let clamped = cur.clamp(glam::Vec2::ZERO, max);
    let mut m = scrolls_mut(&rt.lua);
    let fresh = SmoothScroll { pos: clamped, vel: glam::Vec2::ZERO, target: clamped, written: cur, acc: 0.0 };
    let s = m.0.entry(r).or_insert(fresh);
    if (s.written - cur).abs().max_element() > 1e-3 {
        *s = SmoothScroll { pos: clamped, vel: glam::Vec2::ZERO, target: clamped, written: cur, acc: 0.0 };
    }
    s.target = (s.target + delta).clamp(glam::Vec2::ZERO, max);
}

fn scroll_direct(rt: &rustudio_engine::runtime::Runtime, r: Ref, d: [f32; 2]) {
    let Some((cur, max)) = scroll_range(rt, r) else {
        return;
    };
    let next = (cur + glam::Vec2::new(d[0], d[1]) * mech::GUI_SCROLL_PX_PER_POINT)
        .clamp(glam::Vec2::ZERO, max);
    scrolls_mut(&rt.lua).0.remove(&r);
    if (next - cur).length_squared() > 1e-4 {
        if let Ok(u) = rt.lua.create_userdata(rustudio_engine::ltypes::LVector2(next)) {
            rt.set(r, "CanvasPosition", Value::UserData(u));
        }
    }
}

/// One frame of the gliding ScrollingFrames (`scroll_by`), in steps of
/// Studio's 60 Hz frame (assumed: the capture has no timestamps): the speed
/// eases toward a share of the distance left (mech GUI_SCROLL_EASE_*),
/// CanvasPosition takes whole pixels as Studio reports them, and lands
/// exactly on the target. The scroll range is read again each frame: a
/// canvas that shrank mid-glide pulls the target in, and the canvas never
/// goes past either end (rustudio's rule; no Studio capture of a resize
/// mid-glide).
pub fn step_smooth_scrolls(rt: &rustudio_engine::runtime::Runtime, dt: f32) {
    let lua = &rt.lua;
    let todo: Vec<Ref> = match lua.app_data_ref::<SmoothScrolls>() {
        Some(m) if !m.0.is_empty() => m.0.keys().copied().collect(),
        _ => return,
    };
    for r in todo {
        let range = scroll_range(rt, r);
        let next = {
            let mut m = scrolls_mut(lua);
            let Some(s) = m.0.get_mut(&r) else { continue };
            let Some((_, max)) = range.filter(|(now, _)| (*now - s.written).abs().max_element() <= 1e-3) else {
                // Gone, or a script moved the canvas.
                m.0.remove(&r);
                continue;
            };
            s.target = s.target.clamp(glam::Vec2::ZERO, max);
            s.acc += dt.max(0.0);
            let frame = 1.0 / 60.0;
            let mut stepped = false;
            while s.acc >= frame * 0.999 {
                s.acc -= frame;
                stepped = true;
                let want = (s.target - s.pos) * mech::GUI_SCROLL_EASE_PULL;
                s.vel += (want - s.vel) * mech::GUI_SCROLL_EASE_BLEND;
                s.pos += s.vel;
                // Past an end (the canvas shrank): stop there on that axis.
                let held = s.pos.clamp(glam::Vec2::ZERO, max);
                s.vel = glam::Vec2::select(held.cmpne(s.pos), glam::Vec2::ZERO, s.vel);
                s.pos = held;
            }
            let done = (s.target - s.pos).abs().max_element() < 0.5 && s.vel.abs().max_element() < 0.5;
            if !stepped && !done {
                // At >60 Hz, don't round and write an unstepped fractional pos (e.g. max=348.5 -> 349.0),
                // which would clamp back to max and make the next frame think a script cancelled the scroll.
                None
            } else {
                let out = if done {
                    s.target.clamp(glam::Vec2::ZERO, max)
                } else {
                    s.pos.round().clamp(glam::Vec2::ZERO, max)
                };
                let changed = (out - s.written).abs().max_element() > 1e-4;
                s.written = out;
                if done {
                    m.0.remove(&r);
                }
                changed.then_some(out)
            }
        };
        if let Some(v) = next {
            if let Ok(u) = lua.create_userdata(rustudio_engine::ltypes::LVector2(v)) {
                rt.set(r, "CanvasPosition", Value::UserData(u));
            }
            // Keep `s.written` synced with the clamped DOM CanvasPosition so a subtle
            // range clamp never falsely cancels the active glide on the next frame.
            if let Some((actual, _)) = scroll_range(rt, r) {
                if let Some(s) = scrolls_mut(lua).0.get_mut(&r) {
                    s.written = actual;
                }
            }
        }
    }
    rt.dispatch();
}

fn sound_key(r: Ref) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    r.hash(&mut h);
    h.finish()
}

fn f32_prop(d: &Document, r: Ref, name: &str, default: f32) -> f32 {
    f32_of(d.prop(r, name)).unwrap_or(default)
}

/// Source of the stand-in ChatService module (rustudio's own code).
const CHAT_SERVICE_STUB: &str = r#"-- rustudio stand-in for the chat system's ChatService module.
-- The calls exist so scripts that wait for it keep running; messages go to Output.
local Players = game:GetService("Players")
local ChatService = {}
local speakers, channels = {}, {}
local added, removed = Instance.new("BindableEvent"), Instance.new("BindableEvent")
ChatService.SpeakerAdded = added.Event
ChatService.SpeakerRemoved = removed.Event
local function channel(name)
    local c = channels[name]
    if c then return c end
    c = { Name = name }
    function c:SendSystemMessage(msg) print("[" .. name .. "] " .. tostring(msg)) end
    function c:KickSpeaker() end
    function c:MuteSpeaker() end
    function c:RegisterProcessCommandsFunction() end
    function c:RegisterFilterMessageFunction() end
    channels[name] = c
    return c
end
function ChatService:GetChannel(name) return channel(name) end
function ChatService:AddChannel(name) return channel(name) end
function ChatService:RemoveChannel(name) channels[name] = nil end
function ChatService:GetSpeaker(name) return speakers[name] end
function ChatService:AddSpeaker(name)
    local s = { Name = name }
    function s:SayMessage(msg) print("[Chat] " .. name .. ": " .. tostring(msg)) end
    function s:JoinChannel(c) return channel(c) end
    function s:LeaveChannel() end
    function s:SetExtraData() end
    function s:GetExtraData() return nil end
    function s:SendSystemMessage(msg) print("[System] " .. tostring(msg)) end
    function s:GetPlayer() return Players:FindFirstChild(name) end
    speakers[name] = s
    added:Fire(name)
    return s
end
function ChatService:RemoveSpeaker(name) speakers[name] = nil; removed:Fire(name) end
function ChatService:GetSpeakerList()
    local t = {}
    for n in pairs(speakers) do table.insert(t, n) end
    return t
end
function ChatService:RegisterProcessCommandsFunction() end
function ChatService:UnregisterProcessCommandsFunction() end
function ChatService:RegisterFilterMessageFunction() end
function ChatService:UnregisterFilterMessageFunction() end
function ChatService:InternalApplyRobloxFilter(_, msg) return msg end
return ChatService
"#;

impl Game {
    /// Adds ServerScriptService.ChatServiceRunner (with a ChatService module)
    /// and Chat.ChatModules when the place has none, so WaitForChild calls on
    /// legacy Chat children return instead of infinitely yielding.
    pub(super) fn add_chat_stub(&mut self) {
        let root = self.doc.dom.root_ref();
        if let Some(chat) = self.doc.find_child(root, "Chat") {
            let load_default = !matches!(self.doc.prop(chat, "LoadDefaultChat"), Some(Variant::Bool(false)));
            if load_default && self.doc.find_named(chat, "ChatModules").is_none() {
                let m = self
                    .doc
                    .dom
                    .insert(chat, InstanceBuilder::new("Folder").with_name("ChatModules"));
                self.doc.mark_tree(m);
            }
        }
        let Some(sss) = self.doc.find_child(root, "ServerScriptService") else {
            return;
        };
        if self.doc.find_child(sss, "ChatServiceRunner").is_some()
            || self.doc.find_named(sss, "ChatServiceRunner").is_some()
        {
            return;
        }
        let runner = InstanceBuilder::new("Script")
            .with_name("ChatServiceRunner")
            .with_property("Disabled", true)
            .with_property("Enabled", false)
            .with_child(
                InstanceBuilder::new("ModuleScript")
                    .with_name("ChatService")
                    .with_property("Source", CHAT_SERVICE_STUB.to_string()),
            );
        let r = self.doc.dom.insert(sss, runner);
        self.doc.mark_tree(r);
    }

    /// TextChannel:SendAsync messages: from the client runtime to the
    /// server's (Chatted, ShouldDeliverCallback) and back to the client
    /// (MessageReceived, the window and the bubble). Player:Kick too.
    fn pump_text_chat(&mut self) {
        use rustudio_engine::runtime::domains::players_chat as pc;
        let Some(player) = self.play.as_ref().map(|p| p.player) else {
            return;
        };
        let out = self
            .with_side(Side::Client, |rt, _, _| pc::take_outgoing(&rt.lua))
            .unwrap_or_default();
        let uid = match self.doc.prop(player, "UserId") {
            Some(Variant::Int64(u)) => u,
            _ => 0,
        };
        for m in out {
            let server_ch = match m.channel {
                Some(c) => match self.server_of(c) {
                    Some(sc) => Some(sc),
                    None => continue,
                },
                None => None,
            };
            let to = self
                .with_side(Side::Server, |rt, _, _| {
                    let ids = pc::server_receive(&rt.lua, player, server_ch, &m);
                    rt.dispatch();
                    ids
                })
                .unwrap_or_default();
            if to.contains(&uid) {
                let client_ch = server_ch.and_then(|sc| self.client_of(sc));
                if m.kind == "legacy" || client_ch.is_some() {
                    self.with_side(Side::Client, |rt, _, _| {
                        pc::client_receive(&rt.lua, client_ch, uid, &m);
                        rt.dispatch();
                    });
                }
            }
        }
        let kick = self
            .with_side(Side::Server, |rt, _, _| pc::take_kick(&rt.lua))
            .flatten()
            .or_else(|| self.with_side(Side::Client, |rt, _, _| pc::take_kick(&rt.lua)).flatten())
            .or_else(|| {
                let s = self.play.as_mut()?;
                for slot in &mut s.client_slots {
                    let Some(st) = slot.as_mut() else { continue };
                    let Some(w) = st.side.as_mut().and_then(|side| side.world.as_mut()) else {
                        continue;
                    };
                    if !w.kicks.is_empty() {
                        return Some(w.kicks.remove(0));
                    }
                }
                None
            })
            // While the session closes the players have already left (Studio's
            // client closed first): a kick then (e.g. a save library ending the
            // session in PlayerRemoving) has nobody to disconnect.
            .filter(|_| self.play.as_ref().is_some_and(|s| s.closing.is_none()));
        if let Some((kicked_ref, msg)) = kick {
            // Match the kicked player's slot (supporting both server and client Refs).
            let target_slot: Option<usize> = self.play.as_ref().and_then(|s| {
                let kr = kicked_ref?;
                if s.player == kr || s.map.c2s.get(&kr).copied() == Some(s.player) {
                    return Some(s.active_client);
                }
                for (idx, slot) in s.client_slots.iter().enumerate() {
                    if let Some(st) = slot.as_ref() {
                        if st.player == kr || st.map.c2s.get(&kr).copied() == Some(st.player) {
                            return Some(idx);
                        }
                    }
                }
                None
            });
            let prev_slot = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
            if let Some(slot_idx) = target_slot {
                self.swap_client(slot_idx);
            }
            let already_kicked = self.play.as_ref().is_some_and(|s| s.game.kicked.is_some());
            if !already_kicked {
                self.release_server_tool();
                self.release_client_tool();
                self.end_client_tool_mouse();
                if let Some(s) = self.play.as_mut() {
                    s.game.kicked = Some(msg.clone());
                    s.game.world_mouse = Default::default();
                    let active = s.active_client;
                    if let Some(win) = s.client_windows.get_mut(active) {
                        win.kicked = Some(msg.clone());
                        win.mouse_behavior = 0;
                        win.game_grab = None;
                    }
                }
                self.game_grab = None;
                let kicked_player = self.play.as_ref().map(|s| s.player).unwrap_or(player);
                self.error(format!("Server Kick Message: {msg}; Metadata:"));
                // Update client GuiService error state and fire ErrorMessageChanged.
                let msg_for_lua = msg.clone();
                self.with_side(Side::Client, |rt, _, _| {
                    if let Ok(f) = rt.lua.globals().get::<mlua::Function>("__rs_set_gui_error") {
                        let code = rt
                            .lua
                            .load("return Enum.ConnectionError.DisconnectLuaKick")
                            .eval::<Value>()
                            .unwrap_or(Value::Nil);
                        let _ = f.call::<()>((code, msg_for_lua));
                        rt.dispatch();
                    }
                });
                let model = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model);
                if let Some(m) = model {
                    self.fire_character_removing(m);
                }
                let players = self.doc.find_child(self.doc.dom.root_ref(), "Players");
                if let Some(ps) = players {
                    self.with_side(Side::Server, |rt, _, _| {
                        let reason = rt
                            .lua
                            .load("return Enum.PlayerExitReason.CreatorKick")
                            .eval::<Value>()
                            .unwrap_or(Value::Nil);
                        rt.fire(ps, "PlayerRemoving", vec![rt.inst(kicked_player), reason]);
                        rt.dispatch();
                    });
                    let client_pair = self.play.as_ref().and_then(|s| {
                        Some((s.map.s2c.get(&ps).copied()?, s.map.s2c.get(&kicked_player).copied()?))
                    });
                    if let Some((cps, cp)) = client_pair {
                        self.with_side(Side::Client, |rt, _, _| {
                            let reason = rt
                                .lua
                                .load("return Enum.PlayerExitReason.CreatorKick")
                                .eval::<Value>()
                                .unwrap_or(Value::Nil);
                            rt.fire(cps, "PlayerRemoving", vec![rt.inst(cp), reason]);
                            rt.dispatch();
                        });
                    }
                }
            }
            if target_slot.is_some() {
                self.swap_client(prev_slot);
            }
        }
    }

    /// Player.Idled(seconds idle): two minutes after the player's last
    /// input, then every 30 seconds while still idle (both sides).
    fn fire_idled(&mut self, now: f64) {
        let Some((player, last, at)) = self.play.as_ref().map(|s| (s.player, s.game.last_activity, s.game.idled_at)) else {
            return;
        };
        let idle = now - last;
        let due = if at <= last { idle >= 120.0 } else { now - at >= 30.0 };
        if !due {
            return;
        }
        if let Some(s) = self.play.as_mut() {
            s.game.idled_at = now;
        }
        self.with_side(Side::Server, |rt, _, _| rt.fire(player, "Idled", vec![Value::Number(idle)]));
        if let Some(cp) = self.client_of(player) {
            self.with_side(Side::Client, |rt, _, _| rt.fire(cp, "Idled", vec![Value::Number(idle)]));
        }
    }

    fn client_of(&self, server: Ref) -> Option<Ref> {
        self.play.as_ref()?.map.s2c.get(&server).copied()
    }

    fn server_of(&self, client: Ref) -> Option<Ref> {
        self.play.as_ref()?.map.c2s.get(&client).copied()
    }

    fn to_server(&self, side: Side, r: Ref) -> Option<Ref> {
        match side {
            Side::Server => Some(r),
            Side::Client => self.server_of(r),
        }
    }

    /// Fires `event(player)` on the server instance and its client copy.
    fn fire_with_player(&mut self, server_target: Ref, event: &str) {
        let Some(player) = self.play.as_ref().map(|p| p.player) else {
            return;
        };
        let ev = event.to_string();
        self.with_side(Side::Server, |rt, _, _| {
            rt.fire(server_target, &ev, vec![rt.inst(player)])
        });
        if let (Some(c), Some(cp)) = (self.client_of(server_target), self.client_of(player)) {
            self.with_side(Side::Client, |rt, _, _| rt.fire(c, &ev, vec![rt.inst(cp)]));
        }
    }

    /// Fires `event()` on the server instance and its client copy.
    fn fire_both(&mut self, server_target: Ref, event: &str) {
        let ev = event.to_string();
        self.with_side(Side::Server, |rt, _, _| rt.fire(server_target, &ev, vec![]));
        if let Some(c) = self.client_of(server_target) {
            self.with_side(Side::Client, |rt, _, _| rt.fire(c, &ev, vec![]));
        }
    }

    /// The ClickDetector a click on `part` reaches: one in the part or in a
    /// Model / folder above it (below Workspace).
    fn click_detector_for(&self, part: Ref) -> Option<Ref> {
        click_detector_in(&self.doc, part)
    }

    /// A ClickDetector on a part only the client has (a client-cloned
    /// island): the click and hover fire on the client alone, as in Roblox.
    fn client_click_detector_for(&self, part: Ref, at: Vec3) -> Option<Ref> {
        let s = self.play.as_ref()?;
        let cd = s.other_doc.as_ref()?;
        let det = click_detector_in(cd, part)?;
        reach_in(cd, det, at, self.character_pos()).then_some(det)
    }

    /// The ClickDetector in reach that the mouse on `part` (a `side` ref, met
    /// at `at`) reaches, with whether it lives on the client alone.
    fn detector_under(&self, side: Side, part: Ref, at: Vec3) -> Option<(Ref, bool)> {
        // The client's DataModel decides what a click on the client's view
        // reaches, as in Roblox: a ClickDetector a LocalScript put on a
        // replicated part (a game's lobby tab, its egg targets) exists only
        // there. A replicated detector fires on both sides.
        if side == Side::Client {
            if let Some(cd) = self.play.as_ref().and_then(|s| s.other_doc.as_ref()) {
                let det = click_detector_in(cd, part)?;
                if !reach_in(cd, det, at, self.character_pos()) {
                    return None;
                }
                return Some(match self.server_of(det) {
                    Some(sdet) if self.doc.exists(sdet) => (sdet, false),
                    _ => (det, true),
                });
            }
        }
        match self.to_server(side, part) {
            Some(sp) => self.click_detector_for(sp).filter(|d| self.in_reach(*d, at)).map(|d| (d, false)),
            None if side == Side::Client => self.client_click_detector_for(part, at).map(|d| (d, true)),
            None => None,
        }
    }

    fn fire_client_with_player(&mut self, det: Ref, event: &str) {
        let Some(cp) = self.play.as_ref().and_then(|p| self.client_of(p.player)) else { return };
        let ev = event.to_string();
        self.with_side(Side::Client, |rt, _, _| rt.fire(det, &ev, vec![rt.inst(cp)]));
    }
}

/// Whether the character's root at `root` is within `detector`'s
/// MaxActivationDistance of `hit`, where the click ray met the part (no
/// character: always). Studio measures from the HumanoidRootPart to the
/// mouse's hit point: neither the camera nor the part's centre counts (a
/// 40-stud part clicked at its near end is in reach of a max of 12).
fn reach_in(d: &Document, detector: Ref, hit: Vec3, root: Option<Vec3>) -> bool {
    let max = f32_prop(d, detector, "MaxActivationDistance", mech::CLICK_DISTANCE);
    root.is_none_or(|root| (hit - root).length() <= max)
}

/// Whether a ClickDetector click passes through `part`: Transparency above
/// 0.95 and no ClickDetector of its own (in it or a Model above it).
fn click_see_through(d: &Document, part: Ref) -> bool {
    f32_prop(d, part, "Transparency", 0.0) > mech::CLICK_SEE_THROUGH && click_detector_in(d, part).is_none()
}

fn click_detector_in(d: &Document, part: Ref) -> Option<Ref> {
    {
        let ws = d.workspace()?;
        let mut cur = part;
        while cur.is_some() && cur != ws {
            let inst = d.dom.get_by_ref(cur)?;
            if let Some(c) = inst
                .children()
                .iter()
                .copied()
                .find(|c| d.class_of(*c).is_some_and(|k| k == "ClickDetector"))
            {
                return Some(c);
            }
            cur = inst.parent();
        }
        None
    }
}

impl Game {
    /// The live character's HumanoidRootPart (server DataModel), else its body.
    fn character_pos(&self) -> Option<Vec3> {
        let c = self.play.as_ref()?.character.as_ref().filter(|c| !c.dead)?;
        let root = self
            .doc
            .find_named(c.model, "HumanoidRootPart")
            .and_then(|r| rustudio_render::scene::xform_of(&self.doc, r));
        Some(root.map_or(c.body.pos, |xf| xf.pos))
    }

    fn in_reach(&self, detector: Ref, hit: Vec3) -> bool {
        reach_in(&self.doc, detector, hit, self.character_pos())
    }

    /// The input the viewport queued, before the server's scripts run.
    pub(super) fn game_inputs(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let input = std::mem::take(&mut s.game.input);
        if input.pointer.is_some() {
            s.game.last_pointer = input.pointer;
        }
        let player = s.player;
        let now = s.time;
        let me = self.player_name();
        // Sync current frame's pointer hit/ray into the client Mouse BEFORE
        // Tool.Activated and Mouse.Button1Down fire so click handlers read
        // this frame's Mouse.Target / Mouse.Hit instead of the previous frame's.
        self.sync_client_pointer();

        for msg in input.chat {
            // TextChatService chat: the line goes out through the target
            // channel's SendAsync (players_chat.luau), which fires Chatted.
            let tcs = self
                .with_side(Side::Client, |rt, _, _| rustudio_engine::runtime::domains::players_chat::chat_input(&rt.lua, &msg))
                .unwrap_or(false);
            if tcs {
                continue;
            }
            let line = format!("{me}: {msg}");
            self.info(format!("[Chat] {line}"));
            if let Some(s) = self.play.as_mut() {
                s.game.chat_log.push((line, now));
            }
            let m = msg.clone();
            self.with_side(Side::Server, |rt, _, _| {
                if let Ok(text) = rt.lua.create_string(&m) {
                    rt.fire(player, "Chatted", vec![Value::String(text), Value::Nil]);
                }
            });
            if let Some(cp) = self.client_of(player) {
                self.with_side(Side::Client, |rt, _, _| {
                    if let Ok(text) = rt.lua.create_string(&msg) {
                        rt.fire(cp, "Chatted", vec![Value::String(text), Value::Nil]);
                    }
                });
            }
        }

        self.pump_text_chat();
        self.fire_idled(now);

        // Hovering a ClickDetector.
        let pointer = self.play.as_ref().and_then(|s| s.game.last_pointer);
        let hovered = pointer.and_then(|p| p.click.and_then(|(r, at)| self.detector_under(p.side, r, at)));
        let before = self.play.as_ref().and_then(|s| s.game.hover_detector);
        if hovered != before {
            match before {
                Some((old, false)) if self.doc.exists(old) => self.fire_with_player(old, "MouseHoverLeave"),
                Some((old, true)) => self.fire_client_with_player(old, "MouseHoverLeave"),
                _ => {}
            }
            match hovered {
                Some((new, false)) => self.fire_with_player(new, "MouseHoverEnter"),
                Some((new, true)) => self.fire_client_with_player(new, "MouseHoverEnter"),
                None => {}
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.game.hover_detector = hovered;
            s.game.clickable = hovered.is_some();
        }

        // Clicks on ClickDetectors (fired on both sides with the player).
        let side = pointer.map(|p| p.side).unwrap_or(Side::Server);
        for (r, at, button) in input.clicks {
            let ev = if button == 1 { "MouseClick" } else { "RightMouseClick" };
            match self.detector_under(side, r, at) {
                Some((det, false)) => self.fire_with_player(det, ev),
                Some((det, true)) => self.fire_client_with_player(det, ev),
                None => {}
            }
        }

        // DragDetector drags (play_drag.rs).
        self.drag_detectors(&input.buttons);

        for (from, to) in input.slot_moves {
            if let Some(s) = self.play.as_mut() {
                if from < s.game.slots.len() && to < s.game.slots.len() && from != to {
                    let moved = s.game.slots.remove(from);
                    s.game.slots.insert(to, moved);
                }
            }
        }

        for slot in input.slots {
            let tool = self
                .play
                .as_ref()
                .and_then(|s| s.game.slots.get(slot).copied());
            let equipped = self
                .play
                .as_ref()
                .and_then(|s| s.game.equipped.as_ref().map(|e| e.tool));
            match tool {
                Some(t) if Some(t) == equipped => self.unequip_tool(),
                Some(t) => self.equip_tool(t),
                None => {}
            }
        }
        if input.drop_tool {
            self.drop_held_tool();
        }

        // Mouse buttons: the equipped tool activates; both PlayerMouse and the
        // equipped Tool's scoped mouse fire.
        let (mouse, tool_mouse) = self
            .play
            .as_ref()
            .and_then(|s| s.client.as_ref())
            .and_then(|c| c.world.as_ref())
            .map(|w| (w.input.mouse, w.input.tool_mouse))
            .unwrap_or((None, None));
        for (button, down) in input.buttons {
            if button == 1 {
                if down {
                    self.activate_pointer_tools();
                } else {
                    self.release_server_tool();
                    self.release_client_tool();
                }
            }
            let ev = format!("Button{button}{}", if down { "Down" } else { "Up" });
            if let Some(m) = mouse {
                self.with_side(Side::Client, |rt, _, _| rt.fire(m, &ev, vec![]));
            }
            if let Some(tm) = tool_mouse.filter(|tm| Some(*tm) != mouse) {
                self.with_side(Side::Client, |rt, _, _| rt.fire(tm, &ev, vec![]));
            }
        }
    }

    fn pointer_tool_allowed(d: &Document, tool: Ref, model: Ref) -> bool {
        d.dom.get_by_ref(tool).is_some_and(|i| i.parent() == model)
            && !matches!(d.prop(tool, "Enabled"), Some(Variant::Bool(false)))
            && !matches!(d.prop(tool, "ManualActivationOnly"), Some(Variant::Bool(true)))
            && tool_has_required_handle(d, tool)
    }

    fn activate_pointer_tools(&mut self) {
        // Resolve on each edge: callbacks and slot changes can alter the equipment.
        let Some(model) = self.character_model() else { return };
        let Some(s) = self.play.as_ref() else { return };
        let server = s.game.equipped.as_ref().map(|e| e.tool)
            .filter(|t| s.game.active_server_tool.is_none() && Self::pointer_tool_allowed(&self.doc, *t, model));
        let client = s.game.client_tool.as_ref().map(|e| e.tool)
            .filter(|t| s.game.active_client_tool.is_none() &&
                s.other_doc.as_ref().zip(s.map.s2c.get(&model).copied())
                    .is_some_and(|(d, m)| Self::pointer_tool_allowed(d, *t, m)));
        if let Some(s) = self.play.as_mut() {
            if server.is_some() { s.game.active_server_tool = server; }
            if client.is_some() { s.game.active_client_tool = client; }
        }
        if let Some(t) = server { self.fire_both(t, "Activated"); }
        if let Some(t) = client {
            self.with_side(Side::Client, |rt, _, _| rt.fire(t, "Activated", vec![]));
        }
    }

    // Clear ownership before invoking callbacks. Do not release the unrelated side
    // when a client-only or a server-backed tool is independently unequipped.
    fn release_server_tool(&mut self) {
        let tool = self.play.as_mut().and_then(|s| s.game.active_server_tool.take());
        if let Some(t) = tool.filter(|t| self.doc.exists(*t)) {
            self.fire_both(t, "Deactivated");
        }
    }

    fn release_client_tool(&mut self) {
        let tool = self.play.as_mut().and_then(|s| s.game.active_client_tool.take());
        if let Some(t) = tool.filter(|t| self.play.as_ref().and_then(|s| s.other_doc.as_ref()).is_some_and(|d| d.exists(*t))) {
            self.with_side(Side::Client, |rt, _, _| rt.fire(t, "Deactivated", vec![]));
        }
    }

    /// Mouse state for client scripts, before they run.
    /// The client's Camera.ViewportSize: the 3D view's size, known before the
    /// mouse ever moves over it.
    pub(super) fn sync_view_size(&mut self) {
        let r = self.viewport_rect;
        let view = self.script_view_size();
        let device = self.device_input();
        if let Some(w) = self
            .play
            .as_mut()
            .and_then(|s| s.client.as_mut())
            .and_then(|c| c.world.as_mut())
        {
            if r.is_positive() {
                w.input.view_size = view;
            }
            w.input.device = device;
        }
    }

    pub(super) fn game_client_inputs(&mut self) {
        self.sync_view_size();
        self.tell_client_equipped();
        self.sync_client_pointer();
    }

    fn sync_client_pointer(&mut self) {
        let Some(p) = self.play.as_ref().and_then(|s| s.game.last_pointer) else {
            return;
        };
        let hit = p.hit.and_then(|(r, pos)| {
            let client = match p.side {
                Side::Client => Some(r),
                Side::Server => self.client_of(r),
            };
            Some((client?, pos))
        });
        let Some(s) = self.play.as_mut() else { return };
        let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) else {
            return;
        };
        w.input.mouse_ray = (p.origin, p.dir);
        w.input.mouse_xy = p.xy;
        w.input.mouse_target = hit.map(|h| h.0);
        w.input.mouse_hit = Some(Xform {
            pos: hit.map(|h| h.1).unwrap_or(p.origin + p.dir * 1000.0),
            rot: rustudio_engine::ltypes::look_at(p.origin, p.origin + p.dir, Vec3::Y).rot,
        });
    }

    /// Tells the client tool it was equipped once it has replicated: with
    /// or without a mouse over the view (a hotbar key with the pointer
    /// elsewhere, or a LockCenter grab not yet begun, still equips).
    pub(super) fn tell_client_equipped(&mut self) {
        let pending = self.play.as_ref().and_then(|s| {
            s.game
                .equipped
                .as_ref()
                .filter(|e| !e.client_told)
                .map(|e| e.tool)
        });
        let Some(ct) = pending.and_then(|t| self.client_of(t)) else {
            return;
        };
        let Some(s) = self.play.as_mut() else { return };
        if let Some(e) = s.game.equipped.as_mut() {
            e.client_told = true;
        }
        self.with_side(Side::Client, |rt, _, _| {
            let m = rt.begin_tool_mouse();
            rt.fire(ct, "Equipped", vec![m]);
            rt.dispatch();
        });
    }

    fn end_client_tool_mouse(&mut self) {
        self.with_side(Side::Client, |rt, _, _| rt.end_tool_mouse());
    }

    /// Acts on what scripts on one side asked for this frame.
    pub(super) fn game_requests(&mut self, side: Side) {
        let reqs = {
            let Some(s) = self.play.as_mut() else { return };
            let w = match side {
                Side::Server => s.server.as_mut().and_then(|server| server.world.as_mut()),
                Side::Client => s.client.as_mut().and_then(|c| c.world.as_mut()),
            };
            match w {
                Some(w) => std::mem::take(&mut w.requests),
                None => return,
            }
        };
        let prev_active = self.play.as_ref().map_or(0, |s| s.active_client);
        let target_client_for = |h: Ref, ed: &Game| -> Option<usize> {
            let s = ed.play.as_ref()?;
            match side {
                Side::Server => s.client_of_humanoid(h),
                Side::Client => {
                    let mine = s.character.as_ref().map(|c| c.humanoid)?;
                    (ed.client_of(mine) == Some(h)).then_some(s.active_client)
                }
            }
        };
        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        for (r, cmd) in reqs.sounds {
            if cmd == SoundCmd::PlayLocal {
                // The client's own instance only (its copy of a server Sound
                // plays the same asset there).
                self.sound_command(None, Some(r), cmd);
                continue;
            }
            if side == Side::Server && client_count > 1 {
                for idx in 0..client_count {
                    self.swap_client(idx);
                    let client = self.client_of(r);
                    self.sound_command_inner(Some(r), client, cmd, idx == 0);
                }
                self.swap_client(prev_active);
            } else {
                let (server, client) = match side {
                    Side::Server => (Some(r), self.client_of(r)),
                    Side::Client => (self.server_of(r), Some(r)),
                };
                self.sound_command_inner(server, client, cmd, side == Side::Server || client_count <= 1);
            }
        }
        if !reqs.removed_sounds.is_empty() {
            if side == Side::Server && client_count > 1 {
                for idx in 0..client_count {
                    self.swap_client(idx);
                    if let Some(s) = self.play.as_mut() {
                        s.game.removed_sounds.extend(reqs.removed_sounds.iter().cloned());
                    }
                }
                self.swap_client(prev_active);
            } else if let Some(s) = self.play.as_mut() {
                s.game.removed_sounds.extend(reqs.removed_sounds);
            }
        }
        for (r, t) in reqs.sound_seeks {
            if side == Side::Server && client_count > 1 {
                for idx in 0..client_count {
                    self.swap_client(idx);
                    let client = self.client_of(r);
                    self.seek_sound(if idx == 0 { Some(r) } else { None }, client, t);
                }
                self.swap_client(prev_active);
            } else {
                let (server, client) = match side {
                    Side::Server => (Some(r), self.client_of(r)),
                    Side::Client => (self.server_of(r), Some(r)),
                };
                self.seek_sound(server, client, t);
            }
        }
        let server_authority = self.server_authority();
        for (h, target) in reqs.move_to {
            if let Some(idx) = target_client_for(h, self) {
                if side == Side::Client && server_authority {
                    continue;
                }
                self.swap_client(idx);
                if let Some(s) = self.play.as_mut() {
                    s.game.move_target = Some(target);
                }
            } else {
                let now = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);
                if let Some(s) = self.play.as_mut() {
                    s.game.walks.insert(h, Walk { target, since: now, side });
                }
            }
        }
        // (Server Authority: the client's Humanoid.Jump moves nothing; the
        // server's Jump comes from the player's ControlState.)
        // ChangeState(Jumping) on a Humanoid no player owns (an NPC) jumps it
        // as Humanoid.Jump does (Studio 0.750: a grounded server NPC rises
        // and goes to Freefall); a player's goes to its controller with the
        // other ChangeState requests below.
        let npc_jumps: Vec<Ref> = reqs
            .change_state
            .iter()
            .filter(|(h, state)| state == "Jumping" && target_client_for(*h, self).is_none())
            .map(|(h, _)| *h)
            .collect();
        for h in reqs.jumps.into_iter().chain(npc_jumps) {
            if let Some(idx) = target_client_for(h, self) {
                if side == Side::Client && server_authority {
                    continue;
                }
                self.swap_client(idx);
                if let Some(s) = self.play.as_mut() {
                    s.game.jump = true;
                }
            } else if side == Side::Server && self.play.as_ref().is_some_and(|s| s.npcs.has_humanoid(h)) {
                // A Humanoid the controller drives (play_npc.rs) jumps by its
                // state machine.
                if let Some(s) = self.play.as_mut() {
                    s.npcs.jump(h);
                }
            } else if side == Side::Server {
                if let Some(root) = self.npc_root(h) {
                    let power = f32_prop(&self.doc, h, "JumpPower", mech::JUMP_POWER);
                    if let Some(s) = self.play.as_mut() {
                        let v = s
                            .physics
                            .velocities()
                            .get(&root)
                            .copied()
                            .unwrap_or(Vec3::ZERO);
                        s.physics.set_velocity(root, Vec3::new(v.x, power, v.z));
                    }
                }
            }
        }
        for (h, tool) in reqs.equip {
            let Some(idx) = target_client_for(h, self) else {
                continue;
            };
            self.swap_client(idx);
            if side == Side::Client {
                match tool {
                    Some(t) if self.server_of(t).is_none() => {
                        self.equip_client_tool(t);
                        continue;
                    }
                    None => self.unequip_client_tool(true),
                    _ => self.unequip_client_tool(true),
                }
            }
            let tool = match (side, tool) {
                (Side::Client, Some(t)) => {
                    let st = self.server_of(t);
                    // Client may only replicate equipping tools from its own Backpack or Workspace directly.
                    let allowed = st.is_some_and(|st| {
                        let p = self.doc.dom.get_by_ref(st).map(|i| i.parent());
                        p == self.backpack() || p == self.doc.workspace()
                    });
                    if allowed { st } else { continue }
                }
                (_, t) => t,
            };
            match tool {
                Some(t) => {
                    self.equip_tool(t);
                    // A client script's EquipTool: its tool hears Equipped
                    // now (Studio fires it right after the call) with the
                    // client's PlayerMouse.
                    if side == Side::Client {
                        self.tell_client_equipped();
                    }
                }
                None => self.unequip_tool(),
            }
        }
        for e in reqs.explosions {
            if side == Side::Server {
                self.explode(Side::Server, e);
            } else if self.server_of(e).is_none() {
                self.explode(Side::Client, e);
            }
        }
        for (h, state) in reqs.change_state {
            if let Some(idx) = target_client_for(h, self) {
                if !(side == Side::Client && server_authority) {
                    self.swap_client(idx);
                    if let Some(s) = self.play.as_mut() {
                        s.game.forced_state = Some(state);
                    }
                }
            } else if side == Side::Server {
                if let Some(s) = self.play.as_mut() {
                    s.npcs.forced.insert(h, state);
                }
            }
        }
        for (seat, h) in reqs.sits {
            if let Some(idx) = target_client_for(h, self) {
                if !(side == Side::Client && server_authority) {
                    self.swap_client(idx);
                    let seat = match side {
                        Side::Client => self.server_of(seat),
                        Side::Server => Some(seat),
                    };
                    if let Some(s) = self.play.as_mut() {
                        s.game.sit_on = seat;
                    }
                }
            }
        }
        for (h, state, on) in reqs.state_enabled {
            if let Some(idx) = target_client_for(h, self) {
                if !(side == Side::Client && server_authority) {
                    self.swap_client(idx);
                    if let Some(s) = self.play.as_mut() {
                        if on {
                            s.game.states_off.remove(&state);
                        } else {
                            s.game.states_off.insert(state);
                        }
                    }
                }
            } else if side == Side::Server {
                if let Some(s) = self.play.as_mut() {
                    let entry = s.npcs.states_off.entry(h).or_default();
                    if on {
                        entry.remove(&state);
                    } else {
                        entry.insert(state);
                    }
                }
            }
        }
        self.swap_client(prev_active);
    }

    /// The part an NPC Humanoid moves with.
    fn npc_root(&self, humanoid: Ref) -> Option<Ref> {
        let d = &self.doc;
        let model = d.dom.get_by_ref(humanoid)?.parent();
        if let Some(Variant::Ref(r)) = d
            .prop(humanoid, "RootPart")
            .or_else(|| d.prop(model, "PrimaryPart"))
        {
            if r.is_some() && d.exists(r) {
                return Some(r);
            }
        }
        d.find_named(model, "HumanoidRootPart")
            .or_else(|| d.find_named(model, "Torso"))
    }

    // ------------------------------------------------------------- tools

    fn backpack(&self) -> Option<Ref> {
        let p = self.play.as_ref()?.player;
        self.doc.find_child(p, "Backpack")
    }

    fn character_model(&self) -> Option<Ref> {
        self.play
            .as_ref()?
            .character
            .as_ref()
            .filter(|c| !c.dead)
            .map(|c| c.model)
    }

    fn equip_tool(&mut self, tool: Ref) {
        let Some(model) = self.character_model() else {
            return;
        };
        if !self
            .doc
            .class_of(tool)
            .is_some_and(|c| doc::is_a(&c, "BackpackItem"))
        {
            return;
        }
        if !tool_has_required_handle(&self.doc, tool) {
            return;
        }
        if self
            .play
            .as_ref()
            .and_then(|s| s.game.equipped.as_ref())
            .is_some_and(|e| e.tool == tool)
            && self.doc.dom.get_by_ref(tool).map(|i| i.parent()) == Some(model)
        {
            return;
        }
        self.unequip_tool();
        self.with_side(Side::Server, |rt, _, _| rt.apply_parent(tool, model));
        let in_ws = self.doc.workspace().is_some_and(|ws| self.doc.is_ancestor(ws, model));
        if !in_ws {
            return;
        }
        let handle = tool_handle(&self.doc, tool);
        let parts: Vec<Ref> = self
            .doc
            .dom
            .descendants_of(tool)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        let base = handle.and_then(|h| rustudio_render::scene::xform_of(&self.doc, h));
        let offsets: Vec<(Ref, Xform)> = match base {
            Some(b) => parts
                .iter()
                .filter_map(|p| {
                    rustudio_render::scene::xform_of(&self.doc, *p)
                        .map(|x| (*p, rustudio_engine::ltypes::cf_mul(&rustudio_engine::ltypes::cf_inv(&b), &x)))
                })
                .collect(),
            None => Vec::new(),
        };
        if let Some(s) = self.play.as_mut() {
            s.physics.skip.extend(parts.iter().copied());
            s.physics.refresh(parts);
            s.game.equipped = Some(Equipped {
                tool,
                offsets,
                client_told: false,
            });
        }
        self.with_side(Side::Server, |rt, _, _| {
            let m = rt.begin_tool_mouse();
            rt.fire(tool, "Equipped", vec![m]);
        });
    }

    /// Equips a Tool only the client has (client ref): into the client's character, its
    /// parts out of the client's world while they follow the hand (`client_tool_pose`).
    fn equip_client_tool(&mut self, tool: Ref) {
        let Some(model) = self.character_model().and_then(|m| self.client_of(m)) else { return };
        let valid = self.play.as_ref().and_then(|s| s.other_doc.as_ref()).is_some_and(|cd| {
            cd.class_of(tool).is_some_and(|c| doc::is_a(&c, "BackpackItem"))
                && tool_has_required_handle(cd, tool)
        });
        if !valid {
            return;
        }
        self.unequip_tool();
        self.unequip_client_tool(true);
        let Some(s) = self.play.as_mut() else { return };
        let Some(cd) = s.other_doc.as_ref() else { return };
        let parts: Vec<Ref> = cd.dom.descendants_of(tool).filter(|i| doc::is_a(&i.class, "BasePart")).map(|i| i.referent()).collect();
        let handle = tool_handle(cd, tool);
        let base = handle.and_then(|h| rustudio_render::scene::xform_of(cd, h));
        let offsets: Vec<(Ref, Xform)> = match base {
            Some(b) => parts
                .iter()
                .filter_map(|p| rustudio_render::scene::xform_of(cd, *p).map(|x| (*p, rustudio_engine::ltypes::cf_mul(&rustudio_engine::ltypes::cf_inv(&b), &x))))
                .collect(),
            None => Vec::new(),
        };
        let in_hand = cd.dom.get_by_ref(tool).map(|i| i.parent()) == Some(model);
        s.client_sim.hold(&parts, true);
        s.game.client_tool = Some(Equipped { tool, offsets, client_told: true });
        // In the hand before Equipped fires: Roblox has the grip made by then, so a script
        // that reads Handle.CFrame there (a hanging lantern's, building on it) gets the hand.
        self.place_client_tool_now();
        self.with_side(Side::Client, |rt, _, _| {
            if !in_hand {
                rt.apply_parent(tool, model);
            }
            let m = rt.begin_tool_mouse();
            rt.fire(tool, "Equipped", vec![m]);
        });
    }

    /// Lets go of the client-only Tool: back into the client's Backpack (`to_backpack`,
    /// an UnequipTools) or left where a script put it.
    fn unequip_client_tool(&mut self, to_backpack: bool) {
        self.release_client_tool();
        let Some(s) = self.play.as_mut() else { return };
        let Some(e) = s.game.client_tool.take() else { return };
        let parts: Vec<Ref> = e.offsets.iter().map(|(r, _)| *r).collect();
        s.client_sim.hold(&parts, false);
        s.client_sim.set_keep_awake(Vec::new());
        let player = s.player;
        let bp = self.client_of(player).and_then(|cp| self.play.as_ref()?.other_doc.as_ref()?.find_child(cp, "Backpack"));
        let tool = e.tool;
        self.with_side(Side::Client, |rt, _, _| {
            if let (true, Some(bp)) = (to_backpack, bp) {
                rt.apply_parent(tool, bp);
            }
            rt.fire(tool, "Unequipped", vec![]);
            rt.end_tool_mouse();
        });
    }

    /// Writes the client-only Tool's parts at the hand now (from the server's pose of
    /// the hand), between frames' body poses.
    fn place_client_tool_now(&mut self) {
        let Some(ch) = self.play.as_ref().and_then(|s| s.character.as_ref()) else { return };
        let model = ch.model;
        let d = &self.doc;
        let Some(hand) = d.find_named(model, "RightHand").or_else(|| d.find_named(model, "Right Arm")) else { return };
        let Some(hx) = rustudio_render::scene::xform_of(d, hand) else { return };
        let posed = self.client_tool_pose(&[(hand, hx)]);
        if let Some(cd) = self.play.as_mut().and_then(|s| s.other_doc.as_mut()) {
            rustudio_engine::rig::write_pose(cd, &posed, None);
        }
    }

    /// Parts welded to the held client-only Tool's handle since it was equipped follow
    /// the hand with it (one assembly with the character in Roblox): a hanging
    /// lantern welds its Top to the Handle on Equipped and hangs the rest from Top on
    /// ropes. Parts no longer in the tool are let go.
    fn follow_client_tool_welds(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let (Some(e), Some(cd)) = (s.game.client_tool.as_mut(), s.other_doc.as_ref()) else { return };
        let Some(handle) = tool_handle(cd, e.tool) else { return };
        let Some(hx) = rustudio_render::scene::xform_of(cd, handle) else { return };
        let mut edges: Vec<(Ref, Ref)> = Vec::new();
        let mut in_tool: HashSet<Ref> = HashSet::new();
        for i in cd.dom.descendants_of(e.tool) {
            let r = i.referent();
            if doc::is_a(&i.class, "BasePart") {
                in_tool.insert(r);
            } else if rustudio_core::body::is_rigid_joint(&i.class) && rustudio_core::body::joint_enabled(cd, r) {
                if let Some(ends) = rustudio_core::body::joint_parts(cd, r) {
                    edges.push(ends);
                }
            }
        }
        let mut reach: HashSet<Ref> = [handle].into_iter().collect();
        let mut grew = true;
        while grew {
            grew = false;
            for (a, b) in &edges {
                for (from, to) in [(a, b), (b, a)] {
                    if reach.contains(from) && in_tool.contains(to) && reach.insert(*to) {
                        grew = true;
                    }
                }
            }
        }
        let known: HashSet<Ref> = e.offsets.iter().map(|(r, _)| *r).collect();
        let inv = rustudio_engine::ltypes::cf_inv(&hx);
        let mut added = Vec::new();
        for r in reach.iter().filter(|r| !known.contains(r)) {
            if let Some(x) = rustudio_render::scene::xform_of(cd, *r) {
                e.offsets.push((*r, rustudio_engine::ltypes::cf_mul(&inv, &x)));
                added.push(*r);
            }
        }
        let gone: Vec<Ref> = e.offsets.iter().map(|(r, _)| *r).filter(|r| !in_tool.contains(r)).collect();
        e.offsets.retain(|(r, _)| in_tool.contains(r));
        let loose: Vec<Ref> = in_tool.iter().copied().filter(|r| !reach.contains(r)).collect();
        s.client_sim.set_keep_awake(loose);
        if !added.is_empty() {
            s.client_sim.hold(&added, true);
        }
        if !gone.is_empty() {
            s.client_sim.hold(&gone, false);
        }
    }

    /// The character died or respawned: the client-only Tool it held is let go of.
    pub(super) fn unequip_client_tool_dropped(&mut self) {
        self.unequip_client_tool(false);
    }

    /// Once a frame: a client-only Tool a script moved out of the character (or
    /// destroyed) isn't held any more.
    pub(super) fn check_client_tool(&mut self) {
        let Some(s) = self.play.as_ref() else { return };
        let Some(e) = s.game.client_tool.as_ref() else { return };
        let model = s.character.as_ref().filter(|c| !c.dead).and_then(|c| s.map.s2c.get(&c.model).copied());
        let held = s.other_doc.as_ref().is_some_and(|cd| model.is_some_and(|m| cd.dom.get_by_ref(e.tool).map(|i| i.parent()) == Some(m)));
        if !held {
            self.unequip_client_tool(false);
        } else {
            self.follow_client_tool_welds();
        }
    }

    /// Once a frame (server side): if a server script moved the currently
    /// equipped tool out of the character (e.g. to Workspace or nil) or
    /// destroyed it, clear equipment state and fire `Unequipped` without
    /// pulling it back into Backpack.
    pub(super) fn check_server_tool(&mut self) {
        let Some(s) = self.play.as_ref() else { return };
        let Some(e) = s.game.equipped.as_ref() else { return };
        let model = s.character.as_ref().filter(|c| !c.dead).map(|c| c.model);
        let held_server = model.is_some_and(|m| {
            self.doc.dom.get_by_ref(e.tool).map(|i| i.parent()) == Some(m)
        });
        // Also detect client-side unequip of a server-backed tool so its scoped
        // PlayerMouse disconnects immediately instead of firing while unequipped.
        let held_client = s
            .other_doc
            .as_ref()
            .zip(model.and_then(|m| s.map.s2c.get(&m).copied()))
            .zip(s.map.s2c.get(&e.tool).copied())
            .is_none_or(|((cd, cm), ct)| cd.dom.get_by_ref(ct).map(|i| i.parent()) == Some(cm));
        if held_server && held_client {
            return;
        }
        if held_server && !held_client {
            let dropped_to_ws = s
                .other_doc
                .as_ref()
                .and_then(|cd| {
                    let ct = s.map.s2c.get(&e.tool).copied()?;
                    let cws = cd.workspace()?;
                    Some(cd.dom.get_by_ref(ct)?.parent() == cws)
                })
                .unwrap_or(false)
                && !matches!(self.doc.prop(e.tool, "CanBeDropped"), Some(Variant::Bool(false)));
            if dropped_to_ws {
                self.drop_held_tool();
                return;
            }
            self.release_server_tool();
            self.end_client_tool_mouse();
            return;
        }
        let Some(e) = self.play.as_mut().and_then(|s| s.game.equipped.take()) else {
            return;
        };
        let parts: Vec<Ref> = e.offsets.iter().map(|(r, _)| *r).collect();
        if let Some(s) = self.play.as_mut() {
            s.physics.skip.retain(|r| !parts.contains(r));
            s.physics.refresh(parts);
        }
        if self.doc.exists(e.tool) {
            self.fire_both(e.tool, "Unequipped");
        }
        self.end_client_tool_mouse();
    }

    /// Whether `r` is a loose Workspace Tool's Handle (direct child `BasePart`
    /// named `"Handle"` of a `Tool` under `Workspace` not currently held by any
    /// character `Model` containing a `Humanoid`).
    fn workspace_tool_from_handle(&self, part: Ref) -> Option<Ref> {
        let ws = self.doc.workspace()?;
        let p_inst = self.doc.dom.get_by_ref(part)?;
        if p_inst.name != "Handle" || !doc::is_a(&p_inst.class, "BasePart") {
            return None;
        }
        let tool = p_inst.parent();
        let t_inst = self.doc.dom.get_by_ref(tool)?;
        if !doc::is_a(&t_inst.class, "Tool") || !self.doc.is_ancestor(ws, tool) {
            return None;
        }
        if matches!(self.doc.prop(tool, "Enabled"), Some(Variant::Bool(false))) {
            return None;
        }
        if !tool_has_required_handle(&self.doc, tool) {
            return None;
        }
        let tool_parent = t_inst.parent();
        let held_by_humanoid = self
            .doc
            .dom
            .get_by_ref(tool_parent)
            .filter(|m| doc::is_a(&m.class, "Model"))
            .is_some_and(|m| {
                m.children().iter().any(|c| {
                    self.doc
                        .class_of(*c)
                        .is_some_and(|k| doc::is_a(&k, "Humanoid"))
                })
            });
        if held_by_humanoid {
            return None;
        }
        Some(tool)
    }

    /// Find the live client slot index owning `char_part` (character not dead and
    /// `Humanoid.Health > 0`).
    fn live_client_for_part(&self, part: Ref) -> Option<usize> {
        let s = self.play.as_ref()?;
        let model = s
            .physics
            .hums
            .of_part
            .get(&part)
            .copied()
            .or_else(|| {
                let p = self.doc.dom.get_by_ref(part)?.parent();
                self.doc
                    .class_of(p)
                    .is_some_and(|k| doc::is_a(&k, "Model"))
                    .then_some(p)
            })?;
        let is_live = |c: &crate::play::Character| -> bool {
            if c.model != model || c.dead {
                return false;
            }
            let health = match self.doc.prop(c.humanoid, "Health") {
                Some(Variant::Float32(v)) => v,
                Some(Variant::Float64(v)) => v as f32,
                Some(Variant::Int32(v)) => v as f32,
                None => 100.0,
                _ => 100.0,
            };
            health > 0.0
        };
        if s.character.as_ref().is_some_and(is_live) {
            return Some(s.active_client);
        }
        for (i, slot) in s.client_slots.iter().enumerate() {
            if i != s.active_client && slot.as_ref().and_then(|sl| sl.character.as_ref()).is_some_and(is_live) {
                return Some(i);
            }
        }
        None
    }

    /// Auto-equip loose Workspace Tools touched by a live character this frame.
    pub(super) fn process_workspace_tool_pickups(&mut self, touches: &[(Ref, Ref, bool)]) {
        if touches.is_empty() {
            return;
        }
        let now = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);
        if let Some(s) = self.play.as_mut() {
            s.game.dropped_tools.retain(|_, &mut t| now - t < 0.5);
        }
        let prev = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
        for &(a, b, began) in touches {
            if !began {
                continue;
            }
            let candidate = self
                .live_client_for_part(a)
                .and_then(|idx| self.workspace_tool_from_handle(b).map(|tool| (idx, tool)))
                .or_else(|| {
                    self.live_client_for_part(b)
                        .and_then(|idx| self.workspace_tool_from_handle(a).map(|tool| (idx, tool)))
                });
            let Some((idx, tool)) = candidate else {
                continue;
            };
            self.swap_client(idx);
            let recently_dropped = self
                .play
                .as_ref()
                .and_then(|s| s.game.dropped_tools.get(&tool).copied())
                .is_some_and(|t| now - t < 0.5);
            if recently_dropped {
                continue;
            }
            let already_held = self
                .play
                .as_ref()
                .and_then(|s| s.game.equipped.as_ref())
                .is_some_and(|e| e.tool == tool);
            if already_held {
                continue;
            }
            self.equip_tool(tool);
        }
        self.swap_client(prev);
    }

    /// Updates a player's Team / TeamColor when a live character touches an
    /// enabled non-neutral `SpawnLocation` with `AllowTeamChangeOnTouch = true`
    /// (Classic Obby checkpoints, team pads).
    pub(super) fn process_spawn_location_touches(&mut self, touches: &[(Ref, Ref, bool)]) {
        if touches.is_empty() {
            return;
        }
        let spawn_team_color = |d: &Document, r: Ref| -> Option<rbx_dom_weak::types::BrickColor> {
            let inst = d.dom.get_by_ref(r)?;
            if inst.class != "SpawnLocation" {
                return None;
            }
            if matches!(d.prop(r, "Enabled"), Some(Variant::Bool(false))) {
                return None;
            }
            if !matches!(d.prop(r, "AllowTeamChangeOnTouch"), Some(Variant::Bool(true))) {
                return None;
            }
            if !matches!(d.prop(r, "Neutral"), Some(Variant::Bool(false))) {
                return None;
            }
            match d.prop(r, "TeamColor") {
                Some(Variant::BrickColor(bc)) => Some(bc),
                _ => None,
            }
        };
        let prev = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
        for &(a, b, began) in touches {
            if !began {
                continue;
            }
            let candidate = self
                .live_client_for_part(a)
                .and_then(|idx| spawn_team_color(&self.doc, b).map(|bc| (idx, bc)))
                .or_else(|| {
                    self.live_client_for_part(b)
                        .and_then(|idx| spawn_team_color(&self.doc, a).map(|bc| (idx, bc)))
                });
            let Some((idx, bc)) = candidate else {
                continue;
            };
            self.swap_client(idx);
            let Some(player) = self.play.as_ref().map(|s| s.player).filter(|p| p.is_some()) else {
                continue;
            };
            let already_same = !matches!(self.doc.prop(player, "Neutral"), Some(Variant::Bool(true)))
                && self.doc.prop(player, "TeamColor") == Some(Variant::BrickColor(bc));
            if already_same {
                continue;
            }
            let root = self.doc.dom.root_ref();
            let matching_team = self.doc.find_child(root, "Teams").and_then(|teams| {
                self.doc
                    .dom
                    .get_by_ref(teams)?
                    .children()
                    .iter()
                    .copied()
                    .find(|&c| {
                        self.doc.class_of(c).as_deref() == Some("Team")
                            && self.doc.prop(c, "TeamColor") == Some(Variant::BrickColor(bc))
                    })
            });
            self.with_side(Side::Server, |rt, _, _| {
                rt.apply_prop(player, "Neutral", Variant::Bool(false));
                rt.apply_prop(player, "TeamColor", Variant::BrickColor(bc));
                rt.apply_prop(
                    player,
                    "Team",
                    Variant::Ref(matching_team.unwrap_or(Ref::none())),
                );
            });
        }
        self.swap_client(prev);
    }

    /// The client-only Tool's parts (client refs) for this frame's body pose.
    pub(super) fn client_tool_pose(&self, pose: &[(Ref, Xform)]) -> Vec<(Ref, Xform)> {
        let Some(s) = self.play.as_ref() else { return Vec::new() };
        let (Some(e), Some(cd)) = (s.game.client_tool.as_ref(), s.other_doc.as_ref()) else { return Vec::new() };
        let rg = rustudio_engine::tool_grip::right_grip_of(cd, e.tool);
        let grip = rg
            .and_then(|w| match cd.prop(w, "C1") {
                Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                _ => None,
            })
            .or_else(|| match cd.prop(e.tool, "Grip") {
                Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                _ => None,
            })
            .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
        let Some(hand) = self.grip_frame(pose) else { return Vec::new() };
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        let handle_xf = cf_mul(&hand, &cf_inv(&grip));
        e.offsets.iter().map(|(r, off)| (*r, cf_mul(&handle_xf, off))).collect()
    }

    /// The right hand's grip frame this frame (hand · RightGripAttachment, turned to point
    /// forward when it is the identity), from the body pose.
    fn grip_frame(&self, pose: &[(Ref, Xform)]) -> Option<Xform> {
        let s = self.play.as_ref()?;
        let ch = s.character.as_ref()?;
        let d = &self.doc;
        let hand = d.find_named(ch.model, "RightHand").or_else(|| d.find_named(ch.model, "Right Arm"))?;
        let hand_xf = pose.iter().find(|(r, _)| *r == hand).map(|(_, x)| *x)?;
        let att = d.find_named(hand, "RightGripAttachment").and_then(|a| match d.prop(a, "CFrame") {
            Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
            _ => None,
        });
        let mut c0 = att.unwrap_or(Xform { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY });
        if c0.rot.abs_diff_eq(Mat3::IDENTITY, 1e-4) {
            c0.rot = Mat3::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        }
        Some(rustudio_engine::ltypes::cf_mul(&hand_xf, &c0))
    }

    /// Forgets the equipped tool without putting it back in the Backpack
    /// (its character is going, and the tool with it).
    pub(super) fn drop_equipped(&mut self) {
        self.release_server_tool();
        let Some(e) = self.play.as_mut().and_then(|s| s.game.equipped.take()) else {
            return;
        };
        let parts: Vec<Ref> = e.offsets.iter().map(|(r, _)| *r).collect();
        if let Some(s) = self.play.as_mut() {
            s.physics.skip.retain(|r| !parts.contains(r));
        }
        self.end_client_tool_mouse();
    }

    fn unequip_tool(&mut self) {
        self.release_server_tool();
        let Some(e) = self.play.as_mut().and_then(|s| s.game.equipped.take()) else {
            return;
        };
        let parts: Vec<Ref> = e.offsets.iter().map(|(r, _)| *r).collect();
        if let Some(s) = self.play.as_mut() {
            s.physics.skip.retain(|r| !parts.contains(r));
            s.physics.refresh(parts);
        }
        if let Some(bp) = self.backpack() {
            if self.doc.exists(e.tool)
                && self.doc.dom.get_by_ref(e.tool).is_some_and(|i| i.parent().is_some())
            {
                self.with_side(Side::Server, |rt, _, _| rt.apply_parent(e.tool, bp));
            }
        }
        self.fire_both(e.tool, "Unequipped");
        self.end_client_tool_mouse();
    }

    /// Drops the currently equipped Tool into Workspace (Roblox `Backspace` key)
    /// when `Tool.CanBeDropped` is true (default `true`). Destroys `RightGrip`
    /// via `apply_parent`, places the tool cleanly in front of the character,
    /// restores `Handle.CanCollide = true` so it rests on the floor, and fires
    /// `Unequipped` on both sides.
    fn drop_held_tool(&mut self) {
        let Some(ws) = self.doc.workspace() else { return };
        let server_tool = self
            .play
            .as_ref()
            .and_then(|s| s.game.equipped.as_ref().map(|e| e.tool));
        if let Some(tool) = server_tool {
            if matches!(self.doc.prop(tool, "CanBeDropped"), Some(Variant::Bool(false))) {
                return;
            }
            self.release_server_tool();
            let Some(e) = self.play.as_mut().and_then(|s| s.game.equipped.take()) else {
                return;
            };
            let now = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);
            let parts: Vec<Ref> = e.offsets.iter().map(|(r, _)| *r).collect();
            let drop_handle_xf = self.drop_transform_for_tool(e.tool);
            let handle = tool_handle(&self.doc, e.tool);
            self.with_side(Side::Server, |rt, _, _| {
                if let Some(h_xf) = drop_handle_xf {
                    if !e.offsets.is_empty() {
                        for &(part, off) in &e.offsets {
                            let xf = rustudio_engine::ltypes::cf_mul(&h_xf, &off);
                            rt.apply_prop(part, "CFrame", Variant::CFrame(xf.to_cframe()));
                        }
                    } else if let Some(h) = handle {
                        rt.apply_prop(h, "CFrame", Variant::CFrame(h_xf.to_cframe()));
                    }
                }
                if let Some(h) = handle {
                    rt.apply_prop(h, "CanCollide", Variant::Bool(true));
                }
                rt.apply_parent(e.tool, ws);
            });
            if let Some(s) = self.play.as_mut() {
                s.physics.skip.retain(|r| !parts.contains(r));
                s.physics.refresh(parts);
                s.game.dropped_tools.insert(e.tool, now);
            }
            self.fire_both(e.tool, "Unequipped");
            self.end_client_tool_mouse();
            return;
        }
        let client_drop = self.play.as_ref().and_then(|s| {
            let e = s.game.client_tool.as_ref()?;
            let cd = s.other_doc.as_ref()?;
            if matches!(cd.prop(e.tool, "CanBeDropped"), Some(Variant::Bool(false))) {
                return None;
            }
            let cws = cd.workspace()?;
            Some((e.tool, cws, tool_handle(cd, e.tool)))
        });
        if let Some((ctool, cws, chandle)) = client_drop {
            let drop_handle_xf = self.drop_transform_for_tool(ctool);
            let offsets = self
                .play
                .as_ref()
                .and_then(|s| s.game.client_tool.as_ref().map(|e| e.offsets.clone()))
                .unwrap_or_default();
            self.unequip_client_tool(false);
            self.with_side(Side::Client, |rt, _, _| {
                if let Some(h_xf) = drop_handle_xf {
                    for &(part, off) in &offsets {
                        let xf = rustudio_engine::ltypes::cf_mul(&h_xf, &off);
                        rt.apply_prop(part, "CFrame", Variant::CFrame(xf.to_cframe()));
                    }
                }
                if let Some(h) = chandle {
                    rt.apply_prop(h, "CanCollide", Variant::Bool(true));
                }
                rt.apply_parent(ctool, cws);
            });
        }
    }

    /// World transform in front of the active character where a dropped tool's
    /// Handle should be placed (4.5 studs ahead so it clears the character hull).
    fn drop_transform_for_tool(&self, tool: Ref) -> Option<Xform> {
        let model = self.character_model()?;
        let root = self
            .doc
            .find_named(model, "HumanoidRootPart")
            .or_else(|| self.doc.find_named(model, "Torso"))
            .or_else(|| self.doc.find_named(model, "UpperTorso"));
        if let Some(r) = root.and_then(|p| rustudio_render::scene::xform_of(&self.doc, p)) {
            let look = (-r.rot.z_axis).normalize_or_zero();
            let pos = r.pos + look * 4.5 + Vec3::Y * 0.5;
            return Some(Xform { pos, rot: r.rot });
        }
        tool_handle(&self.doc, tool).and_then(|h| rustudio_render::scene::xform_of(&self.doc, h))
    }

    /// Where the equipped tool's parts go, given this frame's body pose.
    pub(super) fn tool_pose(&self, pose: &[(Ref, Xform)]) -> Vec<(Ref, Xform)> {
        let Some(s) = self.play.as_ref() else {
            return Vec::new();
        };
        let (Some(e), Some(ch)) = (s.game.equipped.as_ref(), s.character.as_ref()) else {
            return Vec::new();
        };
        let d = &self.doc;
        let hand = d
            .find_named(ch.model, "RightHand")
            .or_else(|| d.find_named(ch.model, "Right Arm"));
        let Some(hand) = hand else { return Vec::new() };
        let Some(hand_xf) = pose.iter().find(|(r, _)| *r == hand).map(|(_, x)| *x) else {
            return Vec::new();
        };
        // RightGrip: hand * C0 * C1⁻¹. Prefer the live RightGrip Weld's C0/C1
        // when present (kept in sync with Tool.Grip writes and direct Weld edits).
        let rg = rustudio_engine::tool_grip::right_grip_of(d, e.tool);
        let c0 = rg
            .and_then(|w| match d.prop(w, "C0") {
                Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                _ => None,
            })
            .unwrap_or_else(|| {
                let att = d.find_named(hand, "RightGripAttachment").and_then(|a| match d.prop(a, "CFrame") {
                    Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                    _ => None,
                });
                let mut c0 = att.unwrap_or(Xform {
                    pos: Vec3::new(0.0, -1.0, 0.0),
                    rot: Mat3::IDENTITY,
                });
                if c0.rot.abs_diff_eq(Mat3::IDENTITY, 1e-4) {
                    c0.rot = Mat3::from_rotation_x(-std::f32::consts::FRAC_PI_2);
                }
                c0
            });
        // Prefer client-side RightGrip.C1 / Tool.Grip mutations when a LocalScript
        // animates tool grips (e.g. classic Pizza eating animation) without replicating.
        let client_grip = s
            .other_doc
            .as_ref()
            .zip(s.map.s2c.get(&e.tool).copied())
            .and_then(|(cd, ct)| {
                let crg = rustudio_engine::tool_grip::right_grip_of(cd, ct);
                crg.and_then(|w| match cd.prop(w, "C1") {
                    Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                    _ => None,
                })
                .or_else(|| match cd.prop(ct, "Grip") {
                    Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                    _ => None,
                })
            });
        let server_grip = rg
            .and_then(|w| match d.prop(w, "C1") {
                Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                _ => None,
            })
            .or_else(|| match d.prop(e.tool, "Grip") {
                Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                _ => None,
            });
        let grip = match (client_grip, server_grip) {
            (Some(cg), Some(sg)) if !cg.pos.abs_diff_eq(sg.pos, 1e-4) || !cg.rot.abs_diff_eq(sg.rot, 1e-4) => cg,
            (_, Some(sg)) => sg,
            (Some(cg), None) => cg,
            (None, None) => Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            },
        };
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        let handle_xf = cf_mul(&cf_mul(&hand_xf, &c0), &cf_inv(&grip));
        e.offsets
            .iter()
            .map(|(r, off)| (*r, cf_mul(&handle_xf, off)))
            .collect()
    }

    /// Keeps the hotbar list in step with the Backpack and the equipped tool.
    fn update_slots(&mut self) {
        let mut present: Vec<Ref> = Vec::new();
        if let Some(bp) = self.backpack() {
            if let Some(i) = self.doc.dom.get_by_ref(bp) {
                present.extend(i.children().iter().copied().filter(|c| {
                    self.doc
                        .class_of(*c)
                        .is_some_and(|k| doc::is_a(&k, "BackpackItem"))
                }));
            }
        }
        if let Some(e) = self.play.as_ref().and_then(|s| s.game.equipped.as_ref()) {
            if self.doc.exists(e.tool) {
                present.push(e.tool);
            }
        }
        let Some(s) = self.play.as_mut() else { return };
        s.game.slots.retain(|t| present.contains(t));
        for t in present {
            if !s.game.slots.contains(&t) {
                s.game.slots.push(t);
            }
        }
    }

    // --------------------------------------------------------- explosions

    /// Detonates `e` with Studio's Explosion query, Hit, BreakJoints, ForceField,
    /// impulse, terrain crater, and auto-cleanup rules.
    fn explode(&mut self, side: Side, e: Ref) {
        /// Bounding sphere radius with per-axis minimum size `0.05`.
        fn part_prim_radius(d: &Document, r: Ref, size: Vec3) -> f32 {
            let s = size.max(Vec3::splat(0.05));
            let is_ball = d.class_of(r).as_deref() == Some("Part")
                && matches!(d.prop(r, "Shape"), Some(Variant::Enum(v)) if v.to_u32() == 0);
            if is_ball {
                s.min_element() * 0.5
            } else {
                s.length() * 0.5
            }
        }

        /// Sphere-vs-OBB overlap test.
        fn sphere_intersects_obb(center: Vec3, radius: f32, xf: &rustudio_core::math::Xform, size: Vec3) -> bool {
            let half = size.max(Vec3::splat(0.05)) * 0.5;
            let local = xf.rot.transpose() * (center - xf.pos);
            let closest = local.clamp(-half, half);
            (local - closest).length_squared() <= radius * radius
        }

        /// Walks `r` and its ancestors up to (stopping before) `ws`; returns
        /// `true` if any node in that chain has a direct `ForceField` child.
        fn has_forcefield(d: &Document, mut cur: Ref, ws: Ref) -> bool {
            while !cur.is_none() && cur != ws {
                if let Some(inst) = d.dom.get_by_ref(cur) {
                    if inst.children().iter().any(|c| d.class_of(*c).as_deref() == Some("ForceField")) {
                        return true;
                    }
                    cur = inst.parent();
                } else {
                    break;
                }
            }
            false
        }

        let groups = self.play.as_ref().and_then(|s| match side {
            Side::Server => s.server.as_ref().and_then(|sv| sv.world.as_ref()).map(|w| w.groups.clone()),
            Side::Client => s.client.as_ref().and_then(|cl| cl.world.as_ref()).map(|w| w.groups.clone()),
        });

        let query_doc = |d: &Document| {
            let ws = d.workspace()?;
            if d.dom.get_by_ref(e).is_none() || !d.is_ancestor(ws, e) {
                return None;
            }
            let pos = vec3_of(d.prop(e, "Position")).unwrap_or(Vec3::ZERO);
            let radius = f32_prop(d, e, "BlastRadius", 4.0).clamp(0.0, mech::EXPLOSION_BLAST_RADIUS_MAX);
            let pressure = f32_prop(d, e, "BlastPressure", 500_000.0);
            let joint_pct = f32_prop(d, e, "DestroyJointRadiusPercent", 1.0).clamp(0.0, 1.0);
            let explosion_type = match d.prop(e, "ExplosionType") {
                Some(Variant::Enum(v)) => v.to_u32(),
                _ => 1, // Enum.ExplosionType.Craters
            };
            let time_scale = f32_prop(d, e, "TimeScale", 1.0);

            let mut hits: Vec<(Ref, f32, rustudio_core::math::Xform, Vec3, f32)> = Vec::new();
            if radius > 0.0 {
                let max_prim_r = mech::EXPLOSION_MAX_PART_RADIUS_RATIO * radius;
                let cg_guard = groups.as_ref().and_then(|g| g.lock().ok());
                for i in d.dom.descendants_of(ws) {
                    if i.class == "Terrain" || !doc::is_a(&i.class, "BasePart") {
                        continue;
                    }
                    let r = i.referent();
                    // Skip parts with both CanCollide == false and CanQuery == false.
                    let can_collide = !matches!(d.prop(r, "CanCollide"), Some(Variant::Bool(false)));
                    let can_query = !matches!(d.prop(r, "CanQuery"), Some(Variant::Bool(false)));
                    if !can_collide && !can_query {
                        continue;
                    }
                    // Must collide with Default collision group.
                    if let Some(ref cg) = cg_guard {
                        let cg_prop = d.prop(r, "CollisionGroup");
                        let part_group = match cg_prop.as_ref() {
                            Some(Variant::String(s)) => s.as_str(),
                            _ => rustudio_core::collision_groups::DEFAULT,
                        };
                        if !cg.collidable(rustudio_core::collision_groups::DEFAULT, part_group) {
                            continue;
                        }
                    }
                    let Some(xf) = rustudio_render::scene::xform_of(d, r) else {
                        continue;
                    };
                    let size = vec3_of(d.prop(r, "Size")).unwrap_or(Vec3::ONE);
                    let prim_r = part_prim_radius(d, r, size);
                    // Ignore parts with primRadius >= 2 * BlastRadius.
                    if prim_r >= max_prim_r {
                        continue;
                    }
                    if sphere_intersects_obb(pos, radius, &xf, size) {
                        let center_dist = (xf.pos - pos).length();
                        hits.push((r, center_dist, xf, size, prim_r));
                    }
                }
            }
            Some((ws, pos, radius, pressure, joint_pct, explosion_type, time_scale, hits))
        };

        let Some((ws, pos, radius, pressure, joint_pct, explosion_type, time_scale, hits)) = (match side {
            Side::Server => query_doc(&self.doc),
            Side::Client => self.play.as_ref().and_then(|s| s.other_doc.as_ref()).and_then(query_doc),
        }) else {
            return;
        };

        // 1. Fire Explosion.Hit(part, centerDistance) for every qualifying hit part
        //    (fires even when BlastPressure <= 0).
        for &(r, center_dist, _, _, _) in &hits {
            self.with_side(side, |rt, _, _| {
                rt.fire(e, "Hit", vec![rt.inst(r), Value::Number(center_dist as f64)])
            });
        }

        // 2. Blast effects (skipped if BlastPressure <= 0 or BlastRadius <= 0).
        if pressure > 0.0 && radius > 0.0 {
            // 2a. BreakJoints within DestroyJointRadiusPercent * BlastRadius
            //     (skipping parts protected by a ForceField on the part or any ancestor).
            if joint_pct > 0.0 {
                let joint_radius = joint_pct * radius;
                let collect_breaks = |d: &Document| {
                    let mut break_parts: HashSet<Ref> = HashSet::new();
                    let mut humanoids: HashSet<Ref> = HashSet::new();
                    for &(r, _, ref xf, size, _) in &hits {
                        let in_joint_sphere = if joint_pct >= 1.0 {
                            true
                        } else {
                            sphere_intersects_obb(pos, joint_radius, xf, size)
                        };
                        if !in_joint_sphere || has_forcefield(d, r, ws) {
                            continue;
                        }
                        break_parts.insert(r);
                        if let Some(m) = d.dom.get_by_ref(r).map(|i| i.parent()) {
                            if let Some(h) = d.find_child(m, "Humanoid") {
                                // Breaking joints on a character's core rig parts (Head / Torso /
                                // UpperTorso / HumanoidRootPart) severs Neck/RootJoint and kills it.
                                let name = d.dom.get_by_ref(r).map(|i| i.name.as_str()).unwrap_or("");
                                if matches!(name, "Head" | "Torso" | "UpperTorso" | "LowerTorso" | "HumanoidRootPart") {
                                    humanoids.insert(h);
                                }
                            }
                        }
                    }
                    let joints: Vec<Ref> = if break_parts.is_empty() {
                        Vec::new()
                    } else {
                        d.dom
                            .descendants_of(ws)
                            .filter(|i| {
                                matches!(
                                    i.class.as_str(),
                                    "Weld" | "ManualWeld" | "Snap" | "Glue" | "WeldConstraint" | "Motor6D" | "Motor"
                                )
                            })
                            .filter(|i| {
                                ["Part0", "Part1"].iter().any(|p| {
                                    matches!(i.properties.get(&ustr(p)), Some(Variant::Ref(x)) if break_parts.contains(x))
                                })
                            })
                            .map(|i| i.referent())
                            .collect()
                    };
                    (joints, humanoids)
                };
                let (joints, humanoids) = match side {
                    Side::Server => collect_breaks(&self.doc),
                    Side::Client => self
                        .play
                        .as_ref()
                        .and_then(|s| s.other_doc.as_ref())
                        .map(collect_breaks)
                        .unwrap_or_default(),
                };
                let mine = if side == Side::Server {
                    self.play.as_ref().and_then(|s| s.character.as_ref().map(|c| c.humanoid))
                } else {
                    None
                };
                self.with_side(side, |rt, _, _| {
                    for j in &joints {
                        rt.apply_parent(*j, Ref::none());
                    }
                    for h in &humanoids {
                        rt.set(*h, "Health", Value::Number(0.0));
                    }
                });
                if mine.is_some_and(|m| humanoids.contains(&m)) {
                    self.kill_character();
                }
            }

            // 2b. Blast linear & angular impulses:
            //     J = dir * primRadius² * BlastPressure * (1 / 4560), applied at part.Position,
            //     plus T = J * 0.5 * primRadius direct angular impulse.
            //     Queued on Physics so it applies right after sync/apply_joints split broken joints.
            if side == Side::Server {
                let mut impulses: Vec<(Ref, Vec3, Vec3, Vec3)> = Vec::new();
                for &(r, _, ref xf, _, prim_r) in &hits {
                    if matches!(self.doc.prop(r, "Anchored"), Some(Variant::Bool(true))) {
                        continue;
                    }
                    let delta = xf.pos - pos;
                    let dir = if delta.length_squared() > 1e-12 {
                        delta.normalize()
                    } else {
                        Vec3::Y
                    };
                    let j_mag = prim_r * prim_r * pressure * mech::EXPLOSION_IMPULSE_SCALE;
                    let lin_imp = dir * j_mag;
                    let ang_imp = lin_imp * (mech::EXPLOSION_ANGULAR_IMPULSE_FACTOR * prim_r);
                    impulses.push((r, lin_imp, xf.pos, ang_imp));
                }
                if let Some(s) = self.play.as_mut() {
                    for (r, lin_imp, at, ang_imp) in impulses {
                        s.physics.queue_explosion_impulse(r, lin_imp, at, ang_imp);
                    }
                }
            }

            // 2c. Terrain crater carve:
            //     ExplosionType != NoCraters (0), within [-128000, +128004], skips Water.
            if explosion_type != 0 {
                let in_bounds = pos.x - radius < mech::EXPLOSION_CRATER_BOUND_MAX
                    && pos.y - radius < mech::EXPLOSION_CRATER_BOUND_MAX
                    && pos.z - radius < mech::EXPLOSION_CRATER_BOUND_MAX
                    && pos.x + radius > mech::EXPLOSION_CRATER_BOUND_MIN
                    && pos.y + radius > mech::EXPLOSION_CRATER_BOUND_MIN
                    && pos.z + radius > mech::EXPLOSION_CRATER_BOUND_MIN;
                if in_bounds {
                    let carve_on = |d: &mut Document| -> Option<Ref> {
                        let terrain_ref = d.find_child(ws, "Terrain")?;
                        let mut voxels = match rustudio_core::terrain::Voxels::from_dom(&d.dom) {
                            Some(Ok(v)) => v,
                            _ => return None,
                        };
                        if !voxels.carve_ball_preserve_water(pos.to_array(), radius) {
                            return None;
                        }
                        let blob = voxels.encode();
                        if let Some(inst) = d.dom.get_by_ref_mut(terrain_ref) {
                            inst.properties
                                .insert(ustr("SmoothGrid"), Variant::BinaryString(blob.into()));
                        }
                        d.mark_prop(terrain_ref, ustr("SmoothGrid"));
                        Some(terrain_ref)
                    };
                    match side {
                        Side::Server => {
                            if let Some(terrain_ref) = carve_on(&mut self.doc) {
                                self.record(RepOp::Prop(terrain_ref, "SmoothGrid".into()));
                            }
                        }
                        Side::Client => {
                            if let Some(cd) = self.play.as_mut().and_then(|s| s.other_doc.as_mut()) {
                                carve_on(cd);
                            }
                        }
                    }
                }
            }
        }

        // 3. Schedule auto-cleanup: sets Explosion.Parent = nil after
        //    `(r >= 1 ? 3 - 1/r : 3) / max(TimeScale, 0.01)` s.
        let duration = if radius >= 1.0 {
            mech::EXPLOSION_LIFETIME_BASE_S - 1.0 / radius
        } else {
            mech::EXPLOSION_LIFETIME_BASE_S
        };
        let delay_s = (duration / time_scale.max(mech::EXPLOSION_MIN_TIMESCALE)) as f64;
        if let Some(s) = self.play.as_mut() {
            let remove_at = s.time + delay_s;
            s.game.explosion_cleanups.push((side, e, remove_at));
        }
    }

    // ------------------------------------------------------------- sounds

    fn sound_bytes(&mut self, id: &str) -> rustudio_core::assets::Fetch {
        use rustudio_core::assets::Fetch;
        if !rustudio_core::assets::place_content_ok(id) {
            return Fetch::Unavailable(format!("{id}: local files aren't place content while scripts run"));
        }
        let dir = self
            .doc
            .path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        if let Some(b) = rustudio_core::studio_vfs::read_uri(id) {
            return Fetch::Ready(b);
        }
        if let Some(a) = rustudio_core::assets::asset_ref(id) {
            return self.assets.fetch(a);
        }
        #[cfg(target_arch = "wasm32")]
        if id.starts_with("rbxasset://") || id.starts_with("rbxlocaltheme://") {
            if rustudio_core::studio_vfs::is_bg_loading() || !rustudio_core::studio_vfs::is_loaded() {
                return Fetch::Pending;
            }
            if id.starts_with("rbxasset://sounds/") && rustudio_core::studio_vfs::ensure_sounds_loading() {
                return Fetch::Pending;
            }
            return Fetch::Unavailable(format!("{id}: not in loaded web Studio bundle"));
        }
        if let Some(path) = rustudio_core::assets::resolve(id, dir.as_deref()) {
            return match std::fs::read(&path) {
                Ok(b) => Fetch::Ready(Arc::new(b)),
                Err(e) => Fetch::Unavailable(format!("{}: {e}", path.display())),
            };
        }
        Fetch::Unavailable("no SoundId".into())
    }

    /// The DataModel that has `r` (server in front during play_tick).
    fn sound_doc(&self, server: Option<Ref>, client: Option<Ref>) -> Option<(&Document, Ref)> {
        if let (Some(c), Some(cd)) = (
            client,
            self.play.as_ref().and_then(|s| s.other_doc.as_ref()),
        ) {
            if cd.exists(c) {
                return Some((cd, c));
            }
        }
        server
            .filter(|r| self.doc.exists(*r))
            .map(|r| (&self.doc, r))
    }

    /// Whether the currently active client slot should output audible audio.
    /// In single-client Play Solo / Run mode this is always true; in multi-client
    /// only the currently focused/viewed client is audible so N clients never
    /// layer N copies of the game's audio simultaneously.
    pub(super) fn active_client_audible(&self) -> bool {
        let Some(s) = self.play.as_ref() else { return true };
        if s.client_count <= 1 {
            true
        } else if s.multi_window {
            s.focused_client == Some(s.active_client)
        } else {
            s.showing == Side::Client && s.active_client == s.viewed_client
        }
    }

    /// Updates per-client local mute across all client slots so only the focused
    /// / viewed client outputs audio (and Server view in multi-client is silent).
    pub(crate) fn sync_audio_mutes(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let multi = s.multi_client || s.client_count > 1;
        let multi_window = s.multi_window;
        let focused = s.focused_client;
        let showing_client = s.showing == Side::Client;
        let active_idx = s.active_client;
        let viewed_idx = s.viewed_client;
        let is_audible = |idx: usize| -> bool {
            if !multi {
                true
            } else if multi_window {
                focused == Some(idx)
            } else {
                showing_client && idx == viewed_idx
            }
        };
        if let Some(a) = s.game.audio.as_mut() {
            a.set_local_muted(!is_audible(active_idx));
        }
        for (idx, slot) in s.client_slots.iter_mut().enumerate() {
            if let Some(slot) = slot.as_mut() {
                if let Some(a) = slot.game.audio.as_mut() {
                    a.set_local_muted(!is_audible(idx));
                }
            }
        }
    }

    /// Camera position and right axis for 3D audio attenuation/panning of the
    /// active client (uses that client's own `Workspace.CurrentCamera` so parked
    /// clients attenuate against their own camera, not the viewed client's).
    fn active_client_cam_pos_right(&self) -> (Vec3, Vec3) {
        if let Some(s) = self.play.as_ref().filter(|s| s.client_count > 1) {
            if let Some(cd) = s.other_doc.as_ref() {
                if let Some(ws) = cd.workspace() {
                    let cam = match cd.prop(ws, "CurrentCamera") {
                        Some(Variant::Ref(r)) if cd.exists(r) => Some(r),
                        _ => cd.find_child(ws, "Camera"),
                    };
                    if let Some(xf) = cam.and_then(|c| rustudio_render::scene::xform_of(cd, c)) {
                        return (xf.pos, xf.rot.x_axis);
                    }
                }
            }
        }
        (self.cam.pos, self.cam.right())
    }

    fn sound_command(&mut self, server: Option<Ref>, client: Option<Ref>, cmd: SoundCmd) {
        self.sound_command_inner(server, client, cmd, true);
    }

    fn sound_command_inner(
        &mut self,
        server: Option<Ref>,
        client: Option<Ref>,
        cmd: SoundCmd,
        update_server: bool,
    ) {
        // Keyed by the server Sound when there is one: a Sound made and
        // played on the server in one frame has no client copy yet, and a
        // later Stop (after replication) must reach the same track.
        let Some(key_ref) = server.or(client) else {
            return;
        };
        let mut key = sound_key(key_ref);
        if cmd == SoundCmd::PlayLocal {
            // Each PlayLocalSound is its own detached copy.
            let Some(s) = self.play.as_mut() else { return };
            s.game.local_plays += 1;
            key ^= s.game.local_plays.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            s.game.tracks.insert(
                key,
                Track { server, client, pending: None, id: None, detached: true, resume: false },
            );
            self.start_sound(key);
            return;
        }
        let starting = matches!(cmd, SoundCmd::Play | SoundCmd::Resume);
        if starting {
            if let Some(s) = self.play.as_mut() {
                let t = s.game.tracks.entry(key).or_insert(Track {
                    server,
                    client,
                    pending: None,
                    id: None,
                    detached: false,
                    resume: cmd == SoundCmd::Resume,
                });
                t.server = t.server.or(server);
                t.client = t.client.or(client);
                t.resume = cmd == SoundCmd::Resume;
            }
        }
        // Snapshot the live playback clock before Pause releases the channel
        // and disconnects per-frame updates while preserving TimePosition.
        let paused_pos = if cmd == SoundCmd::Pause {
            self.play
                .as_ref()
                .and_then(|s| s.game.audio.as_ref())
                .filter(|a| a.is_playing(key))
                .map(|a| a.position(key))
        } else {
            None
        };
        // The other side's view of the same Sound (the side that asked has
        // set its own in the runtime).
        let stopped = cmd == SoundCmd::Stop;
        let info_server = server.filter(|_| update_server);
        self.set_sound_info(info_server, client, |inp, r| match cmd {
            SoundCmd::Play | SoundCmd::Resume => {
                inp.sound_playing.insert(r);
                inp.sound_paused.remove(&r);
            }
            _ => {
                inp.sound_playing.remove(&r);
                if stopped {
                    inp.sound_paused.remove(&r);
                    inp.sound_pos.remove(&r);
                } else {
                    inp.sound_paused.insert(r);
                    if let Some(pos) = paused_pos {
                        inp.sound_pos.insert(r, pos);
                    }
                }
            }
        });
        match cmd {
            SoundCmd::PlayLocal => {}
            // Both Play() and Resume()/Playing=true create an audio channel
            // when not playing; Play starts from the explicitly set
            // TimePosition (else 0), Resume starts from the current TimePosition.
            SoundCmd::Play | SoundCmd::Resume => self.start_sound(key),
            SoundCmd::Stop | SoundCmd::Pause => {
                if let Some(s) = self.play.as_mut() {
                    if let Some(a) = s.game.audio.as_mut() {
                        a.stop(key);
                    }
                    s.game.tracks.remove(&key);
                }
            }
        }
    }

    fn current_sound_pos(&self, server: Option<Ref>, client: Option<Ref>) -> Option<f64> {
        let s = self.play.as_ref()?;
        if let (Some(r), Some(w)) = (client, s.client.as_ref().and_then(|c| c.world.as_ref())) {
            if let Some(&pos) = w.input.sound_pos.get(&r) {
                return Some(pos.max(0.0));
            }
        }
        if let (Some(r), Some(w)) = (server, s.server.as_ref().and_then(|srv| srv.world.as_ref())) {
            if let Some(&pos) = w.input.sound_pos.get(&r) {
                return Some(pos.max(0.0));
            }
        }
        None
    }

    fn audio_listener(&self) -> Option<(u32, Option<rustudio_core::math::Xform>, Option<Ref>)> {
        let s = self.play.as_ref()?;
        s.client
            .as_ref()
            .and_then(|c| c.world.as_ref())
            .or(s.server.as_ref().and_then(|server| server.world.as_ref()))
            .and_then(|w| w.input.sound_listener)
    }
    fn start_sound(&mut self, key: u64) {
        let Some((server, client, resume)) = self
            .play
            .as_ref()
            .and_then(|s| s.game.tracks.get(&key))
            .map(|t| (t.server, t.client, t.resume))
        else {
            return;
        };
        let Some((id, volume, speed, looped, start, region)) =
            self.sound_doc(server, client).map(|(d, r)| {
                let range = |k: &str| match d.prop(r, k) {
                    Some(Variant::NumberRange(n)) => Some((n.min as f64, n.max as f64)),
                    _ => None,
                };
                // Sound.PlaybackRegionsEnabled: play PlaybackRegion, loop LoopRegion.
                let region = if matches!(
                    d.prop(r, "PlaybackRegionsEnabled"),
                    Some(Variant::Bool(true))
                ) {
                    rustudio_engine::audio::Region {
                        play: range("PlaybackRegion"),
                        looped: range("LoopRegion"),
                    }
                } else {
                    rustudio_engine::audio::Region::default()
                };
                let id = match d.prop(r, "SoundId") {
                    Some(Variant::ContentId(c)) => c.as_str().to_string(),
                    Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
                    Some(Variant::String(s)) => s,
                    _ => String::new(),
                };
                (
                    id,
                    f32_prop(d, r, "Volume", 0.5),
                    f32_prop(d, r, "PlaybackSpeed", 1.0),
                    matches!(d.prop(r, "Looped"), Some(Variant::Bool(true))),
                    0.0f64,
                    region,
                )
            })
        else {
            if let Some(s) = self.play.as_mut() {
                s.game.tracks.remove(&key);
            }
            return;
        };
        let doc_time = |d: &Document, r: Option<Ref>| {
            r.filter(|r| d.exists(*r))
                .map_or(0.0, |r| (f32_prop(d, r, "TimePosition", 0.0) as f64).max(0.0))
        };
        let stored_time = start
            .max(doc_time(&self.doc, server))
            .max(
                self.play
                    .as_ref()
                    .and_then(|s| s.other_doc.as_ref())
                    .map_or(0.0, |d| doc_time(d, client)),
            );
        // Play() starts at the explicitly set TimePosition (else 0); Resume()
        // and Playing = true start at the current playback TimePosition.
        let start = if resume {
            self.current_sound_pos(server, client).unwrap_or(stored_time)
        } else {
            stored_time
        };
        if id.trim().is_empty() {
            if let Some(s) = self.play.as_mut() {
                s.game.tracks.remove(&key);
            }
            return;
        }
        if self
            .play
            .as_ref()
            .is_some_and(|s| s.game.sound_unavailable.contains(&id))
        {
            if let Some(s) = self.play.as_mut() {
                s.game.tracks.remove(&key);
            }
            return;
        }
        if let Some(s) = self.play.as_mut() {
            *s.game.sound_fetches.entry(id.clone()).or_insert(0) += 1;
        }
        match self.sound_bytes(&id) {
            rustudio_core::assets::Fetch::Ready(bytes) => {
                let (cam_pos, cam_right) = self.active_client_cam_pos_right();
                let graph = self.sound_doc(server, client).map(|(d, r)| {
                    rustudio_engine::audio_scene::settings(
                        d,
                        r,
                        cam_pos,
                        cam_right,
                        self.audio_listener(),
                    )
                });
                let audible = self.active_client_audible();
                let Some(s) = self.play.as_mut() else { return };
                let audio = s.game.audio.get_or_insert_with(Audio::new);
                audio.set_local_muted(!audible);
                let len = audio.length_cached(&bytes);
                if let Some((groups, settings)) = graph {
                    audio.configure(key, groups, settings);
                }
                if let Err(e) = audio.play(key, bytes, volume, speed, looped, start, region) {
                    s.game.tracks.remove(&key);
                    if s.game.warned.insert(id.clone()) {
                        // Studio's wording for a sound that fails to load.
                        self.warn(format!("Failed to load sound {id}: {e}"));
                    }
                    return;
                }
                let detached = match self.play.as_mut().and_then(|s| s.game.tracks.get_mut(&key)) {
                    Some(t) => {
                        t.pending = None;
                        t.id = Some(id.clone());
                        t.detached
                    }
                    None => false,
                };
                self.log_audio_start(key, &id);
                if let Some(len) = len {
                    self.set_sound_info(server, client, |inp, r| {
                        inp.sound_len.insert(r, len);
                    });
                }
                if !detached {
                    // The TimePosition a script set is used up: the next
                    // Play() starts at 0 unless one is set again (Studio).
                    self.set_sound_info(server, client, |inp, r| {
                        inp.sound_pos.insert(r, start);
                    });
                    self.reset_sound_doc_time(server, client);
                }
            }
            rustudio_core::assets::Fetch::Pending => {
                if let Some(t) = self.play.as_mut().and_then(|s| s.game.tracks.get_mut(&key)) {
                    t.pending = Some(id);
                }
            }
            rustudio_core::assets::Fetch::Unavailable(why) => {
                // Given up on: no per-frame retry, one warning, the game goes on.
                if let Some(s) = self.play.as_mut() {
                    s.game.tracks.remove(&key);
                    s.game.sound_unavailable.insert(id.clone());
                }
                let first = self
                    .play
                    .as_mut()
                    .is_some_and(|s| s.game.warned.insert(id.clone()));
                if first {
                    self.warn(format!("Sound {id} isn't available: {why}"));
                }
            }
        }
    }

    fn play_removed_sounds(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let removed = std::mem::take(&mut s.game.removed_sounds);
        for sound in removed {
            use rustudio_core::assets::Fetch;
            match self.sound_bytes(&sound.id) {
                Fetch::Ready(bytes) => {
                    let audible = self.active_client_audible();
                    let Some(s) = self.play.as_mut() else { return };
                    s.game.local_plays += 1;
                    let key = sound_key(sound.source)
                        ^ (s.game.local_plays.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
                    let audio = s.game.audio.get_or_insert_with(Audio::new);
                    audio.set_local_muted(!audible);
                    audio.configure(key, sound.groups, sound.settings);
                    if audio.play(key, bytes, sound.volume, sound.speed, false, sound.position, sound.region).is_ok() {
                        s.game.tracks.insert(key, Track {
                            server: None, client: None, pending: None, id: None, detached: true, resume: false,
                        });
                        self.log_audio_start(key, &sound.id);
                    } else {
                        audio.stop(key);
                    }
                }
                Fetch::Pending => {
                    if let Some(s) = self.play.as_mut() {
                        s.game.removed_sounds.push(sound);
                    }
                }
                Fetch::Unavailable(_) => {}
            }
        }
    }

    /// RUSTUDIO_AUDIO_LOG=FILE: one line per Audio::play start (key, sound id,
    /// frame, how many times this key has started), to tell a caller that
    /// re-triggers from a mixer that repeats.
    fn log_audio_start(&mut self, key: u64, id: &str) {
        let frame = self.frame_no;
        let Some(s) = self.play.as_mut() else { return };
        *s.game.audio_starts_by_id.entry(id.to_string()).or_insert(0) += 1;
        let n = s.game.audio_starts.entry(key).or_insert(0);
        *n += 1;
        let n = *n;
        let live = s.game.audio.as_ref().map_or(0, |a| a.playing_count());
        if let Some(path) = std::env::var_os("RUSTUDIO_AUDIO_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "start key={key:016x} id={id} frame={frame} t={:.3} count={n} live={live}", s.time);
            }
        }
    }

    /// Updates the scripts' view of a sound on both sides.
    fn set_sound_info(
        &mut self,
        server: Option<Ref>,
        client: Option<Ref>,
        f: impl Fn(&mut rustudio_engine::runtime::ext::Inputs, Ref),
    ) {
        let Some(s) = self.play.as_mut() else { return };
        if let (Some(r), Some(w)) = (server, s.server.as_mut().and_then(|server| server.world.as_mut())) {
            f(&mut w.input, r);
        }
        if let (Some(r), Some(w)) = (client, s.client.as_mut().and_then(|c| c.world.as_mut())) {
            f(&mut w.input, r);
        }
    }

    /// Changes a Sound's instance on both sides (no Changed signal).
    fn set_sound_doc(
        &mut self,
        server: Option<Ref>,
        client: Option<Ref>,
        f: impl Fn(&mut rbx_dom_weak::Instance),
    ) {
        if let Some(i) = server.and_then(|r| self.doc.dom.get_by_ref_mut(r)) {
            f(i);
        }
        if let (Some(c), Some(d)) = (client, self.play.as_mut().and_then(|s| s.other_doc.as_mut())) {
            if let Some(i) = d.dom.get_by_ref_mut(c) {
                f(i);
            }
        }
    }

    /// The stored TimePosition (where the next Play() starts) back to 0.
    fn reset_sound_doc_time(&mut self, server: Option<Ref>, client: Option<Ref>) {
        self.set_sound_doc(server, client, |i| {
            i.properties.insert(ustr("TimePosition"), Variant::Float64(0.0));
        });
    }

    /// A script set TimePosition while its Sound plays (or is paused): the
    /// audio goes on from there.
    fn seek_sound(&mut self, server: Option<Ref>, client: Option<Ref>, t: f64) {
        let Some(key_ref) = server.or(client) else { return };
        let key = sound_key(key_ref);
        let sought = self
            .play
            .as_mut()
            .and_then(|s| s.game.audio.as_mut())
            .is_some_and(|a| a.seek(key, t));
        self.set_sound_info(server, client, |inp, r| {
            inp.sound_pos.insert(r, t);
        });
        // (still downloading: the stored TimePosition is where it starts)
        if sought {
            self.reset_sound_doc_time(server, client);
        }
    }

    fn fire_sound_event(
        &mut self,
        server: Option<Ref>,
        client: Option<Ref>,
        event: &str,
        id: &str,
        count: Option<u64>,
    ) {
        for (side, sound) in [(Side::Server, server), (Side::Client, client)] {
            if let Some(sound) = sound {
                self.with_side(side, |rt, _, _| {
                    if rt.world_mut().is_some_and(|w| w.d().exists(sound)) {
                        if let Ok(id) = rt.lua.create_string(id) {
                            let mut args = vec![Value::String(id)];
                            if let Some(count) = count {
                                args.push(Value::Number(count as f64));
                            }
                            rt.fire(sound, event, args);
                        }
                    }
                });
            }
        }
    }

    /// Per frame: NPC walking, sounds (positions, 3D volume, Ended), the hotbar.
    pub(super) fn game_tick_end(&mut self) {
        let now = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);

        // NPC Humanoid:MoveTo.
        let walks: Vec<(Ref, Vec3, f64, Side)> = self
            .play
            .as_ref()
            .map(|s| {
                s.game
                    .walks
                    .iter()
                    .map(|(h, w)| (*h, w.target, w.since, w.side))
                    .collect()
            })
            .unwrap_or_default();
        let mut finished: Vec<(Ref, bool, Side)> = Vec::new();
        for (h, target, since, side) in walks {
            let (root_opt, pos_opt, live_target, speed) = if side == Side::Client {
                self.with_side(Side::Client, |rt, _, _| {
                    let Ok(w) = rustudio_engine::runtime::world(&rt.lua) else {
                        return (None, None, None, mech::WALK_SPEED);
                    };
                    let doc = w.d();
                    let parent = doc.dom.get_by_ref(h).map(|i| i.parent()).unwrap_or_else(Ref::none);
                    let root = doc.dom.get_by_ref(parent).and_then(|p| {
                        p.children().iter().copied().find(|c| {
                            doc.dom.get_by_ref(*c).is_some_and(|i| {
                                (i.name == "HumanoidRootPart" || i.name == "Torso" || i.name == "UpperTorso")
                                    && rustudio_core::doc::is_a(&i.class, "BasePart")
                            })
                        })
                    });
                    let pos = root.and_then(|r| rustudio_render::scene::xform_of(doc, r).map(|x| x.pos));
                    let spd = f32_prop(doc, h, "WalkSpeed", mech::WALK_SPEED);
                    let wp = match doc.prop(h, "WalkToPart") {
                        Some(Variant::Ref(pr)) if !pr.is_none() => Some(pr),
                        _ => None,
                    };
                    let lt = match wp {
                        Some(pr) => {
                            let in_ws = doc.workspace().is_some_and(|ws| {
                                let mut c = pr;
                                while let Some(i) = doc.dom.get_by_ref(c) {
                                    if c == ws { return true; }
                                    c = i.parent();
                                }
                                false
                            });
                            if !doc.exists(pr) || !in_ws {
                                None
                            } else if let Some(xf) = rustudio_render::scene::xform_of(doc, pr) {
                                let lp = rustudio_render::scene::vec3_of(doc.prop(h, "WalkToPoint")).unwrap_or(Vec3::ZERO);
                                Some(xf.pos + xf.rot * lp)
                            } else {
                                Some(target)
                            }
                        }
                        None => Some(target),
                    };
                    (root, pos, lt, spd)
                })
                .unwrap_or((None, None, None, mech::WALK_SPEED))
            } else {
                let root = self.npc_root(h);
                let pos = root.and_then(|r| rustudio_render::scene::xform_of(&self.doc, r).map(|x| x.pos));
                let spd = f32_prop(&self.doc, h, "WalkSpeed", mech::WALK_SPEED);
                let wp = match self.doc.prop(h, "WalkToPart") {
                    Some(Variant::Ref(pr)) if !pr.is_none() => Some(pr),
                    _ => None,
                };
                let lt = match wp {
                    Some(pr) => {
                        let in_ws = self.doc.workspace().is_some_and(|ws| {
                            let mut c = pr;
                            while let Some(i) = self.doc.dom.get_by_ref(c) {
                                if c == ws { return true; }
                                c = i.parent();
                            }
                            false
                        });
                        if !self.doc.exists(pr) || !in_ws {
                            None
                        } else if let Some(xf) = rustudio_render::scene::xform_of(&self.doc, pr) {
                            let lp = rustudio_render::scene::vec3_of(self.doc.prop(h, "WalkToPoint")).unwrap_or(Vec3::ZERO);
                            Some(xf.pos + xf.rot * lp)
                        } else {
                            Some(target)
                        }
                    }
                    None => Some(target),
                };
                (root, pos, lt, spd)
            };
            let Some(root) = root_opt else {
                finished.push((h, true, side));
                continue;
            };
            let Some(live_target) = live_target else {
                finished.push((h, true, side));
                continue;
            };
            let Some(pos) = pos_opt else {
                continue;
            };
            let mut to = live_target - pos;
            to.y = 0.0;
            let reached = to.length() < 1.0;
            let timed_out = now - since > mech::MOVE_TO_TIMEOUT_S as f64;
            if side == Side::Client {
                if reached || timed_out {
                    finished.push((h, reached, side));
                }
                continue;
            }
            let Some(s) = self.play.as_mut() else { break };
            // A Humanoid the controller drives walks there itself
            // (play_npc.rs reads the target); only the end is told here.
            if s.npcs.has_humanoid(h) {
                if reached || timed_out {
                    finished.push((h, reached, side));
                }
                continue;
            }
            let v = s
                .physics
                .velocities()
                .get(&root)
                .copied()
                .unwrap_or(Vec3::ZERO);
            if reached || timed_out {
                s.physics.set_velocity(root, Vec3::new(0.0, v.y, 0.0));
                finished.push((h, reached, side));
            } else {
                let dir = to.normalize();
                s.physics
                    .set_velocity(root, Vec3::new(dir.x * speed, v.y, dir.z * speed));
            }
        }
        for (h, reached, side) in finished {
            if let Some(s) = self.play.as_mut() {
                s.game.walks.remove(&h);
            }
            self.with_side(side, |rt, _, _| {
                rt.fire(h, "MoveToFinished", vec![Value::Boolean(reached)])
            });
        }

        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        let viewed_client = self.play.as_ref().map_or(0, |s| s.viewed_client);
        if client_count <= 1 {
            self.game_tick_end_client(now, true);
        } else {
            for idx in 0..client_count {
                self.swap_client(idx);
                self.game_tick_end_client(now, idx == 0);
            }
            self.swap_client(viewed_client);
        }
    }

    fn game_tick_end_client(&mut self, now: f64, update_server: bool) {
        let audible = self.active_client_audible();
        if let Some(a) = self.play.as_mut().and_then(|s| s.game.audio.as_mut()) {
            a.set_local_muted(!audible);
        }

        if self
            .play
            .as_ref()
            .is_some_and(|s| !s.game.removed_sounds.is_empty())
        {
            self.play_removed_sounds();
        }

        if self.play.as_ref().is_some_and(|s| !s.game.tracks.is_empty()) {
            // A Sound taken out of the game (Destroy, Debris, Parent = nil)
            // stops, as in Roblox: Place A removes each SoundBank clip with Debris.
            let mut gone = Vec::new();
            if let Some(s) = self.play.as_ref() {
                let alive = |d: Option<&Document>, r: Option<Ref>| {
                    d.zip(r)
                        .is_some_and(|(d, r)| d.exists(r) && d.is_ancestor(d.dom.root_ref(), r))
                };
                for (k, t) in &s.game.tracks {
                    if (t.server.is_some() || t.client.is_some())
                        && !alive(Some(&self.doc), t.server)
                        && !alive(s.other_doc.as_ref(), t.client)
                    {
                        gone.push(*k);
                    }
                }
            }
            if !gone.is_empty() {
                if let Some(s) = self.play.as_mut() {
                    for k in gone {
                        s.game.tracks.remove(&k);
                        if let Some(a) = s.game.audio.as_mut() {
                            a.stop(k);
                        }
                    }
                }
            }

            // Sounds still downloading.
            let mut pending = Vec::new();
            if let Some(s) = self.play.as_ref() {
                for (k, t) in &s.game.tracks {
                    if t.pending.is_some() {
                        pending.push(*k);
                    }
                }
            }
            for k in pending {
                self.start_sound(k);
            }

            // Ended / DidLoop, playback position and 3D volume.
            let (cam, cam_right) = self.active_client_cam_pos_right();
            let (looped, done) = match self.play.as_mut().and_then(|s| s.game.audio.as_mut()) {
                Some(a) => (a.looped_since_poll(), a.poll_finished()),
                None => (Vec::new(), Vec::new()),
            };
            for (k, count) in looped {
                let Some((server, client, id)) = self
                    .play
                    .as_ref()
                    .and_then(|s| s.game.tracks.get(&k))
                    .filter(|t| !t.detached)
                    .map(|t| (t.server, t.client, t.id.clone().unwrap_or_default()))
                else {
                    continue;
                };
                self.fire_sound_event(server.filter(|_| update_server), client, "DidLoop", &id, Some(count));
            }
            for k in done {
                let Some((server, client, detached, id)) = self
                    .play
                    .as_mut()
                    .and_then(|s| s.game.tracks.remove(&k))
                    .map(|t| (t.server, t.client, t.detached, t.id.unwrap_or_default()))
                else {
                    continue;
                };
                if detached {
                    continue;
                }
                let srv = server.filter(|_| update_server);
                // Studio, at the end of a sound that isn't looped: Playing and
                // IsPlaying false, IsPaused true, TimePosition 0, all already so
                // when Ended runs (once, on each side); no Changed signal.
                self.set_sound_info(srv, client, |inp, r| {
                    inp.sound_playing.remove(&r);
                    inp.sound_paused.remove(&r);
                    inp.sound_pos.remove(&r);
                });
                self.set_sound_doc(srv, client, |i| {
                    i.properties.insert(ustr("Playing"), Variant::Bool(false));
                    i.properties.insert(ustr("TimePosition"), Variant::Float64(0.0));
                });
                self.fire_sound_event(srv, client, "Ended", &id, None);
            }
            let tracks: Vec<(u64, Option<Ref>, Option<Ref>, bool)> = self
                .play
                .as_ref()
                .map(|s| {
                    s.game
                        .tracks
                        .iter()
                        .filter(|(_, t)| t.pending.is_none())
                        .map(|(k, t)| (*k, t.server, t.client, t.detached))
                        .collect()
                })
                .unwrap_or_default();
            let listener_vel = if let Some(s) = self.play.as_mut() {
                let prev = s.game.last_listener.replace((cam, now));
                match prev {
                    Some((p0, t0)) if now > t0 + 1e-4 && now - t0 < 0.25 => {
                        ((cam - p0) / (now - t0) as f32).clamp_length_max(500.0)
                    }
                    _ => Vec3::ZERO,
                }
            } else {
                Vec3::ZERO
            };
            for (k, server, client, detached) in tracks {
                let playing = self
                    .play
                    .as_ref()
                    .and_then(|s| s.game.audio.as_ref())
                    .is_some_and(|a| a.is_playing(k));
                if !playing {
                    continue;
                }
                if !detached {
                    let pos = self
                        .play
                        .as_ref()
                        .and_then(|s| s.game.audio.as_ref())
                        .map(|a| a.position(k))
                        .unwrap_or(0.0);
                    self.set_sound_info(server.filter(|_| update_server), client, |inp, r| {
                        inp.sound_pos.insert(r, pos);
                    });
                }
                let settings = self.sound_doc(server, client).map(|(d, r)| {
                    let base_speed = f32_prop(d, r, "PlaybackSpeed", 1.);
                    let doppler = rustudio_engine::audio_scene::doppler_factor(d, r, cam, listener_vel);
                    let (groups, s_cfg) =
                        rustudio_engine::audio_scene::settings(d, r, cam, cam_right, self.audio_listener());
                    let occ_raw = if let Some((emit_pos, emit_part)) =
                        rustudio_engine::audio_scene::emitter_pos_and_part(d, r)
                    {
                        self.play
                            .as_ref()
                            .map(|ps| ps.physics.acoustic_occlusion(d, cam, emit_pos, emit_part))
                            .unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    (
                        f32_prop(d, r, "Volume", 0.5).clamp(0., 10.),
                        base_speed * doppler,
                        matches!(d.prop(r, "Looped"), Some(Variant::Bool(true))),
                        occ_raw,
                        groups,
                        s_cfg,
                    )
                });
                if let (Some((vol, speed, looped, occ_raw, groups, mut settings)), Some(ps)) = (
                    settings,
                    self.play.as_mut(),
                ) {
                    let smoothed = ps
                        .game
                        .occlusion_ema
                        .entry(k)
                        .and_modify(|e| *e += (occ_raw - *e) * 0.25)
                        .or_insert(occ_raw);
                    rustudio_engine::audio_scene::apply_occlusion(&mut settings, *smoothed);
                    if let Some(a) = ps.game.audio.as_mut() {
                        a.configure(k, groups, settings);
                        a.set_volume(k, vol);
                        a.set_speed(k, speed);
                        a.set_looped(k, looped);
                    }
                }
            }
        }

        let due_explosions: Vec<(Side, Ref)> = if let Some(s) = self.play.as_mut() {
            s.game
                .flashes
                .retain(|f| now - f.born < mech::EXPLOSION_FLASH_S as f64);
            s.game
                .chat_log
                .retain(|(_, t)| now - t < mech::CHAT_SHOW_S as f64);
            let mut due = Vec::new();
            s.game.explosion_cleanups.retain(|&(side, e, at)| {
                if now >= at {
                    due.push((side, e));
                    false
                } else {
                    true
                }
            });
            due
        } else {
            Vec::new()
        };
        for (side, e) in due_explosions {
            let exists = match side {
                Side::Server => self.doc.dom.get_by_ref(e).is_some(),
                Side::Client => self
                    .play
                    .as_ref()
                    .and_then(|s| s.other_doc.as_ref())
                    .is_some_and(|d| d.dom.get_by_ref(e).is_some()),
            };
            if exists {
                self.with_side(side, |rt, _, _| rt.apply_parent(e, Ref::none()));
            }
        }
        self.update_slots();
    }

    /// Sounds saved with Playing = true start when the game does. Not the ones
    /// a script already started during its first run (their Play() sets
    /// Playing = true too and is queued): that started every such sound twice.
    pub(super) fn start_autoplay_sounds(&mut self) {
        // Play leaves the client's DataModel in front (play.rs start_play
        // switches to it before this call), but this scan and the
        // server→client mapping are the server's. Without the swap the refs
        // found are client refs, client_of() misses them, and neither side's
        // IsPlaying is set (a Sound saved with Playing = true never starts).
        self.server_front();
        self.start_autoplay_sounds_inner();
        self.shown_front();
    }

    fn start_autoplay_sounds_inner(&mut self) {
        let queued: HashSet<Ref> = self
            .play
            .as_ref()
            .map(|s| {
                let server = s.server.as_ref().and_then(|server| server.world.as_ref()).map(|w| &w.requests.sounds);
                let client = s
                    .client
                    .as_ref()
                    .and_then(|c| c.world.as_ref())
                    .map(|w| &w.requests.sounds);
                server
                    .into_iter()
                    .chain(client)
                    .flatten()
                    .map(|(r, _)| *r)
                    .collect()
            })
            .unwrap_or_default();
        let sounds: Vec<Ref> = self
            .doc
            .dom
            .descendants()
            .filter(|i| {
                i.class == "Sound"
                    && matches!(
                        i.properties.get(&ustr("Playing")),
                        Some(Variant::Bool(true))
                    )
            })
            .map(|i| i.referent())
            .filter(|r| !queued.contains(r))
            .collect();
        let client_count = self.play.as_ref().map_or(0, |s| s.client_count);
        // Any Explosion saved inside Workspace detonates on Play start.
        // Skip Explosions already queued by a Script's initial run so they don't detonate twice.
        let queued_explosions: HashSet<Ref> = self
            .play
            .as_ref()
            .and_then(|s| s.server.as_ref())
            .and_then(|sv| sv.world.as_ref())
            .map(|w| w.requests.explosions.iter().copied().collect())
            .unwrap_or_default();
        let pre_explosions: Vec<Ref> = self
            .doc
            .workspace()
            .map(|ws| {
                self.doc
                    .dom
                    .descendants_of(ws)
                    .filter(|i| i.class == "Explosion")
                    .map(|i| i.referent())
                    .filter(|r| !queued_explosions.contains(r))
                    .collect()
            })
            .unwrap_or_default();
        for e in pre_explosions {
            self.explode(Side::Server, e);
        }
        let prev_active = self.play.as_ref().map_or(0, |s| s.active_client);
        for r in sounds {
            if self
                .doc
                .workspace()
                .is_some_and(|ws| self.doc.is_ancestor(ws, r))
                || self
                    .doc
                    .find_child(self.doc.dom.root_ref(), "SoundService")
                    .is_some_and(|s| self.doc.is_ancestor(s, r))
            {
                if client_count <= 1 {
                    let client = self.client_of(r);
                    self.sound_command(Some(r), client, SoundCmd::Play);
                    self.set_sound_info(Some(r), client, |inp, x| {
                        inp.sound_playing.insert(x);
                    });
                } else {
                    for idx in 0..client_count {
                        self.swap_client(idx);
                        let client = self.client_of(r);
                        let srv = (idx == 0).then_some(r);
                        self.sound_command_inner(Some(r), client, SoundCmd::Play, idx == 0);
                        self.set_sound_info(srv, client, |inp, x| {
                            inp.sound_playing.insert(x);
                        });
                    }
                    self.swap_client(prev_active);
                }
            }
        }
    }

    pub(super) fn stop_all_sounds(&mut self) {
        if let Some(s) = self.play.as_mut() {
            if let Some(a) = s.game.audio.as_mut() {
                a.stop_all();
            }
            for slot in s.client_slots.iter_mut().flatten() {
                if let Some(a) = slot.game.audio.as_mut() {
                    a.stop_all();
                }
            }
        }
    }

    pub(super) fn stop_active_client_sounds(&mut self) {
        if let Some(a) = self.play.as_mut().and_then(|s| s.game.audio.as_mut()) {
            a.stop_all();
        }
    }

    // ------------------------------------------------------- viewport side

    /// During Play with a character: collects mouse / key input for the game
    /// and draws the hotbar, chat and explosion flashes. Returns true when
    /// clicks belong to the game (no selecting).
    pub fn game_viewport(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        resp: &egui::Response,
        gui_took: bool,
    ) -> bool {
        // Only Client view owns the viewport as a live game; Server view
        // behaves like Run/Edit so users can select, drag, and transform parts.
        let Some(side) = self
            .play
            .as_ref()
            .filter(|p| {
                p.mode == RunMode::Play
                    && p.showing == Side::Client
                    && !rustudio_core::profiler::pixel_inspect::armed()
            })
            .map(|p| p.showing)
        else {
            if let Some(s) = self.play.as_mut() {
                for b in [1, 2] {
                    if s.game.world_mouse.event(b, false, false) {
                        s.game.input.buttons.push((b, false));
                        s.game.uis_mouse.push((b, false, true));
                    }
                }
            }
            return false;
        };
        let ctx = ui.ctx().clone();
        // (LockCenter: the game's mouse is the middle of the view, wherever
        // the held system cursor is.)
        let threaded = self.play_thread.is_some();
        let pointer = rustudio_engine::mouse_lock::game_pointer(self.lock_center_held(), rect, resp.hover_pos()).map(|p| {
            let ray = self.cam.ray(rect, p);
            Pointer {
                origin: ray.origin,
                dir: ray.dir,
                hit: None,
                click: None,
                xy: self.view_xy(p),
                view: self.script_view_size(),
                side,
            }
        });
        let core_menu = rustudio_engine::gui::share().core_menu_open;
        let menu = self.show_core_gui && self.play.as_ref().is_some_and(|s| s.game.menu_open);
        let over_gui = gui_took || self.gui.pointer_over_sink() || core_menu || menu;
        let mut pointer = if threaded {
            pointer
        } else {
            pointer.map(|p| if over_gui { p } else { self.resolve_play_pointer(p) })
        };
        let mut touch_pointer_override = false;
        let mut clicks = Vec::new();
        let mut ray_clicks = Vec::new();
        let touch_mode = self.touch_mode();
        let vm_active = rustudio_engine::mouse_lock::virtual_mouse_active();
        let allow_mouse = !touch_mode || vm_active;
        let native_touch = touch_mode
            && (self.multi_touch_active_frame || (self.native_touch_mode() && !vm_active));
        let mut clicked_btns = [false; 3];
        if !native_touch {
            if let Some(p) = pointer.filter(|_| !over_gui) {
                for (btn, id) in [(egui::PointerButton::Primary, 1u8), (egui::PointerButton::Secondary, 2u8)] {
                    if resp.clicked_by(btn) {
                        clicked_btns[id as usize] = true;
                        if threaded {
                            ray_clicks.push((p, id));
                        } else if let Some((r, at)) = p.click {
                            clicks.push((r, at, id));
                        }
                    }
                }
            }
        }
        // Any key, click or mouse move is activity (Player.Idled).
        if ctx.input(|i| !i.events.is_empty() || i.pointer.delta() != egui::Vec2::ZERO) {
            if let Some(s) = self.play.as_mut() {
                s.game.last_activity = s.time;
                s.game.input_active = true;
            }
        }
        let mut buttons = Vec::new();
        let mut uis = Vec::new();
        let lock_center = self.lock_center_held();
        let grabbed_here = self.game_grab.is_some();
        if !native_touch {
            if let Some(capture) = self.play.as_mut().map(|s| &mut s.game.world_mouse) {
                let mut lock_clicks = [false; 3];
                ctx.input(|i| {
                    for e in &i.events {
                        if let egui::Event::PointerButton { pos, button, pressed, .. } = e {
                            let b = match button {
                                egui::PointerButton::Primary => 1,
                                egui::PointerButton::Secondary => 2,
                                _ => continue,
                            };
                            let was_held = capture.is_held(b);
                            let in_view = grabbed_here || (rect.contains(*pos) && resp.hovered());
                            if resp.hovered() || grabbed_here || (!*pressed && was_held) {
                                // A release closing a world press is delivered to UIS as well.
                                uis.push((b, *pressed, over_gui || !in_view));
                            }
                            if capture.event(b, *pressed, in_view && !over_gui && i.focused && (allow_mouse || b == 1)) {
                                buttons.push((b, *pressed));
                                if !*pressed && lock_center && !resp.hovered() && !over_gui && !clicked_btns[b as usize] {
                                    lock_clicks[b as usize] = true;
                                }
                            }
                        }
                    }
                    // A window/browser can lose focus without delivering PointerButton Up.
                    // Reconcile against egui's physical state, without inventing a new press.
                    for (button, b) in [(egui::PointerButton::Primary, 1), (egui::PointerButton::Secondary, 2)] {
                        if (!i.focused || !i.pointer.button_down(button) || (!allow_mouse && b == 2))
                            && capture.event(b, false, false)
                        {
                            buttons.push((b, false));
                            uis.push((b, false, true));
                        }
                    }
                });
                if let Some(p) = pointer.filter(|_| !over_gui) {
                    for id in [1u8, 2u8] {
                        if lock_clicks[id as usize] {
                            if threaded {
                                ray_clicks.push((p, id));
                            } else if let Some((r, at)) = p.click {
                                clicks.push((r, at, id));
                            }
                        }
                    }
                }
            }
        } else if vm_active {
            // Simultaneous direct touch (e.g. thumbstick) + unified virtual mouse:
            // route only genuine virtual-mouse button transitions so the finger's
            // synthetic pointer events never double-fire.
            let vm_buttons = rustudio_engine::mouse_lock::virtual_mouse_frame_buttons();
            let focused = ctx.input(|i| i.focused);
            let mut vm_ray_click_reqs: Vec<(egui::Pos2, u8)> = Vec::new();
            if let Some(capture) = self.play.as_mut().map(|s| &mut s.game.world_mouse) {
                for &(pos, b, pressed) in &vm_buttons {
                    if b != 1 && b != 2 {
                        continue;
                    }
                    let was_held = capture.is_held(b);
                    let in_view = grabbed_here || rect.contains(pos);
                    let vm_over_gui = core_menu || menu || self.gui.sinks_pointer_at(pos);
                    if in_view || (!pressed && was_held) {
                        uis.push((b, pressed, vm_over_gui || !in_view));
                    }
                    if capture.event(b, pressed, in_view && !vm_over_gui && focused) {
                        buttons.push((b, pressed));
                        if !pressed && in_view && !vm_over_gui {
                            vm_ray_click_reqs.push((pos, b));
                        }
                    }
                }
                if !focused {
                    for b in [1, 2] {
                        if capture.event(b, false, false) {
                            buttons.push((b, false));
                            uis.push((b, false, true));
                        }
                    }
                }
            }
            for (pos, b) in vm_ray_click_reqs {
                let ray_pos = if lock_center { rect.center() } else { pos };
                let ray = self.cam.ray(rect, ray_pos);
                let mut vm_ptr = Pointer {
                    origin: ray.origin,
                    dir: ray.dir,
                    hit: None,
                    click: None,
                    xy: self.view_xy(ray_pos),
                    view: self.script_view_size(),
                    side,
                };
                if !threaded {
                    vm_ptr = self.resolve_play_pointer(vm_ptr);
                }
                pointer = Some(vm_ptr);
                touch_pointer_override = true;
                if threaded {
                    ray_clicks.push((vm_ptr, b));
                } else if let Some((r, at)) = vm_ptr.click {
                    clicks.push((r, at, b));
                }
            }
        }
        let core_scripts = self.play.as_ref().is_some_and(|s| s.game.core_scripts_active);
        // Number keys pick hotbar slots (only when CoreScripts aren't running
        // Roblox's own Backpack script, to avoid double-toggling tools); "."
        // toggles the emote wheel.
        // (Chat focus hotkey is handled natively on the CoreGui TextBox path
        // by players_chat_ui.luau via UserInputService + KeyboardKeyCode.)
        let mut slots = Vec::new();
        let mut drop_tool = false;
        let taps = self
            .play
            .as_mut()
            .map(|s| std::mem::take(&mut s.game.hotbar_taps))
            .unwrap_or_default();
        if !ctx.egui_wants_keyboard_input() && self.gui.focus.is_none() {
            use egui::Key::*;
            if !core_scripts {
                for (n, k) in [Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9]
                    .iter()
                    .enumerate()
                {
                    if taps.contains(k) {
                        slots.push(n);
                    }
                }
                if taps.contains(&Backspace) {
                    drop_tool = true;
                }
            }
            // "." opens the emote wheel (Roblox's Emotes menu key).
            if self.show_core_gui && taps.contains(&Period) {
                crate::emote_wheel::toggle();
            }
        }
        // StarterGui:SetCoreGuiEnabled(Chat, false) hides Roblox's chat.
        let core_gui_on = |name: &str| self.play.as_ref()
            .and_then(|s| s.client.as_ref())
            .and_then(|c| c.world.as_ref())
            .is_none_or(|w| !w.core_gui_off.contains(name));
        let presentation = self.play.as_ref().and_then(|s| s.presentation.as_ref());
        let chat_on = presentation.map_or_else(|| core_gui_on("Chat"), |view| view.chat_on);
        let backpack_on = presentation.map_or_else(|| core_gui_on("Backpack"), |view| view.backpack_on);
        if !backpack_on {
            slots.clear();
            drop_tool = false;
        }
        // The open menu has the mouse and keys: none of it reaches the game
        // (SettingsHub's Modal shield and RbxSettingsHubStopCharacter).
        if self.show_core_gui && core_menu {
            slots.clear();
            drop_tool = false;
        }
        if menu || core_menu {
            for b in [1, 2] {
                if let Some(s) = self.play.as_mut() {
                    if s.game.world_mouse.event(b, false, false) {
                        buttons.push((b, false));
                        uis.push((b, false, true));
                    }
                }
            }
        }
        if menu {
            clicks.clear();
            ray_clicks.clear();
            buttons.retain(|(_, down)| !*down);
            slots.clear();
            drop_tool = false;
            // Preserve physical releases for GUI-origin presses as well as
            // releases synthesized for captured world presses.
            uis.retain(|(_, down, _)| !*down);
            for (_, _, processed) in &mut uis { *processed = true; }
            ctx.input(|i| {
                for event in &i.events {
                    let egui::Event::PointerButton { button, pressed: false, .. } = event else { continue };
                    let b = match button {
                        egui::PointerButton::Primary => 1,
                        egui::PointerButton::Secondary => 2,
                        _ => continue,
                    };
                    if !uis.iter().any(|(id, down, _)| *id == b && !*down) {
                        uis.push((b, false, true));
                    }
                }
            });
        }
        let painter = ui.painter_at(rect);
        let _now = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);

        // Hotbar (native fallback only when CoreScripts aren't running).
        let touch_hotbar_slots = std::mem::take(&mut self.pending_hotbar_touch_slots);
        let mut slot_moves = std::mem::take(&mut self.pending_hotbar_slot_moves);
        let native_touch_hotbar =
            self.multi_touch_active_frame || (self.native_touch_mode() && !vm_active);
        let info = self.play_hotbar();
        if !core_scripts && self.show_core_gui && backpack_on && !menu && !core_menu && !info.is_empty() {
            slots.extend(touch_hotbar_slots.into_iter().filter(|&n| n < info.len()));
            slot_moves.retain(|&(from, to)| from < info.len() && to < info.len() && from != to);
            let doc_dir = self.doc.path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
            let hotbar_rect = if self.device.is_none() { self.native_safe_rect(rect) } else { rect };
            let rects = self.gui.draw_hotbar(&ctx, &painter, &mut self.assets, doc_dir.as_deref(), hotbar_rect, &info);
            let drag_preview: Option<(usize, egui::Pos2)> = self
                .hotbar_touch_slot
                .values()
                .next()
                .copied()
                .or_else(|| {
                    self.hotbar_mouse_drag.and_then(|from| {
                        ctx.input(|i| i.pointer.interact_pos()).map(|pos| (from, pos))
                    })
                });
            if let Some((from, cur_pos)) = drag_preview {
                if let Some(&src_r) = rects.get(from) {
                    painter.rect_stroke(
                        src_r,
                        2.0,
                        egui::Stroke::new(2.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                        egui::StrokeKind::Inside,
                    );
                }
                if let Some(target) = rects.iter().position(|r| r.contains(cur_pos)) {
                    if target != from {
                        painter.rect_stroke(
                            rects[target],
                            2.0,
                            egui::Stroke::new(2.5, egui::Color32::from_rgb(90, 180, 255)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
            for (n, &r) in rects.iter().enumerate() {
                let interact = ui.interact(r, ui.id().with(("slot", n)), egui::Sense::click_and_drag());
                if !native_touch_hotbar {
                    if interact.drag_started() {
                        self.hotbar_mouse_drag = Some(n);
                    }
                    if interact.clicked() && self.hotbar_mouse_drag.is_none() {
                        slots.push(n);
                    }
                }
            }
            if !native_touch_hotbar {
                if let Some(from) = self.hotbar_mouse_drag {
                    let released = ctx.input(|i| !i.pointer.primary_down());
                    if released {
                        self.hotbar_mouse_drag = None;
                        if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                            if let Some(to) = rects.iter().position(|r| r.contains(pos)) {
                                if to != from {
                                    slot_moves.push((from, to));
                                }
                            }
                        }
                    }
                }
            }
        } else {
            slot_moves.clear();
            self.hotbar_mouse_drag = None;
        }

        // Chat UI (ExperienceChat, ChannelTabs, BubbleChat, TopBar toggle, and
        // LegacyChat) is drawn on the engine GUI path via CoreGui (either real
        // Roblox CoreScripts or the native players_chat_ui.luau fallback).
        if let Some(s) = self.play.as_ref().and_then(|s| s.game.kicked.clone()) {
            if draw_kicked_interactive(ui, &painter, rect, &s) {
                if let Some(st) = self.play.as_mut() {
                    st.game.leave_request = true;
                }
            }
        }
        // Handle fallback TopBar Pause Menu / Emotes requests from players_chat_ui.luau
        let (want_pause_menu, want_emotes) = {
            let mut sh = rustudio_engine::gui::share();
            (
                std::mem::take(&mut sh.toggle_pause_menu_req),
                std::mem::take(&mut sh.toggle_emotes_req),
            )
        };
        if want_pause_menu {
            if self.gui.focus.is_some() {
                self.gui.focus = None;
                let mut sh = rustudio_engine::gui::share();
                sh.focus = None;
            }
            if let Some(s) = self.play.as_mut() {
                s.game.chat_open = false;
            }
            self.android_back();
        }
        if want_emotes && self.show_core_gui {
            crate::emote_wheel::toggle();
        }
        if !core_scripts && self.show_core_gui {
            self.game_menu(ui, rect);
            if !menu {
                self.emote_wheel(ui, rect, &mut slots);
            }
        } else if self.show_core_gui && rustudio_engine::gui::share().inspect.is_some() {
            self.inspect_menu(ui, rect);
        }
        // Touch input: on real touchscreens (mobile web / Android), real
        // multi-touch `egui::Event::Touch` events were already processed in
        // `draw_view_gui` with per-finger GUI hit-testing. Otherwise fall back
        // to `TouchEmu` mouse-as-touch for desktop Device Simulator.
        let mut touch_events = Vec::new();
        if self.touch_mode() {
            if self.multi_touch_active_frame || (self.native_touch_mode() && !vm_active) {
                // Flush any desktop TouchEmu fingers cleanly if switching from
                // emulated mouse-touch to real multi-touch so no ghost finger
                // ever remains stuck inside CameraInput.touches.
                if !self.touch.fingers().is_empty() {
                    let t = ctx.input(|i| i.time);
                    if let Some((centre, screen)) = self.touch_frame() {
                        let flush = self.touch.step(crate::touch::PointerSample {
                            t,
                            pos: None,
                            down: false,
                            alt: false,
                            shift: false,
                            centre,
                            screen,
                        });
                        for e in flush {
                            let gpe = match &e {
                                crate::touch::TouchEvent::Ended { id, .. } => {
                                    self.touch_gpe.remove(id).unwrap_or(false)
                                }
                                _ => false,
                            };
                            touch_events.push((e, gpe));
                        }
                    }
                    self.touch = Default::default();
                }
                touch_events.extend(std::mem::take(&mut self.multi_touch_frame_events));
                // On real touchscreens (mobile web / Android), replace browser/egui
                // mouse-compatibility button events with per-finger TouchEvent::Tap so
                // equipped Tools (Tool.Activated / Mouse.Button1Down) and ClickDetectors
                // fire reliably on world taps—even while another finger holds the
                // thumbstick—without triggering on GUI taps or camera drags.
                // When the unified virtual mouse is active, `buttons`/`clicks` above
                // already come solely from genuine virtual-mouse transitions, so keep them.
                if !vm_active {
                    buttons.retain(|(_, down)| !*down);
                    clicks.clear();
                    ray_clicks.clear();
                    // A switch from mouse to native touch must not strand a held world press.
                    if let Some(s) = self.play.as_mut() {
                        for b in [1, 2] {
                            if s.game.world_mouse.event(b, false, false) {
                                buttons.push((b, false));
                            }
                        }
                    }
                }
                let vm_holding_lmb =
                    self.play.as_ref().is_some_and(|s| s.game.world_mouse.is_held(1));
                if !menu {
                    let tool_latched = self.play.as_ref().is_some_and(|s| {
                        s.game.active_server_tool.is_some() || s.game.active_client_tool.is_some()
                    });
                    let mut make_touch_ptr = |gpos: egui::Pos2, click: bool| -> Pointer {
                        let win_pos = self.gui_pos_to_window(gpos);
                        let ray = self.cam.ray(rect, win_pos);
                        let mut tap_ptr = Pointer {
                            origin: ray.origin,
                            dir: ray.dir,
                            hit: None,
                            click: None,
                            xy: self.view_xy(win_pos),
                            view: self.script_view_size(),
                            side,
                        };
                        if !threaded {
                            tap_ptr = self.resolve_play_pointer(tap_ptr);
                        }
                        if click {
                            if threaded {
                                ray_clicks.push((tap_ptr, 1));
                            } else if let Some((r, at)) = tap_ptr.click {
                                clicks.push((r, at, 1));
                            }
                        }
                        tap_ptr
                    };
                    for (ev, gpe) in &touch_events {
                        if *gpe {
                            // Even if an End arrives over GUI, release a latched touch tool hold
                            // (without injecting spurious Button1Up on ordinary GUI/hotbar taps).
                            if (tool_latched || buttons.iter().any(|(b, down)| *b == 1 && *down))
                                && !vm_holding_lmb
                                && matches!(
                                    ev,
                                    crate::touch::TouchEvent::LongPress { state: crate::touch::GestureState::End, .. }
                                        | crate::touch::TouchEvent::Ended { .. }
                                )
                            {
                                buttons.push((1, false));
                            }
                            continue;
                        }
                        match ev {
                            crate::touch::TouchEvent::Tap { positions } => {
                                if let Some(&gpos) = positions.first() {
                                    pointer = Some(make_touch_ptr(gpos, true));
                                    touch_pointer_override = true;
                                }
                                buttons.push((1, true));
                                buttons.push((1, false));
                            }
                            crate::touch::TouchEvent::LongPress { positions, state } => match state {
                                crate::touch::GestureState::Begin => {
                                    if let Some(&gpos) = positions.first() {
                                        pointer = Some(make_touch_ptr(gpos, false));
                                        touch_pointer_override = true;
                                    }
                                    buttons.push((1, true));
                                }
                                crate::touch::GestureState::End => {
                                    buttons.push((1, false));
                                }
                                crate::touch::GestureState::Change => {}
                            },
                            _ => {}
                        }
                    }
                }
                // Safety valve: if no fingers are active (or menu opened), release any latched
                // tool activation so a dropped touchcancel never locks swords/tools after 1 click.
                if (menu || (!self.multi_touch.has_active() && !vm_holding_lmb))
                    && self.play.as_ref().is_some_and(|s| {
                        s.game.active_server_tool.is_some() || s.game.active_client_tool.is_some()
                    })
                    && !buttons.iter().any(|(b, down)| *b == 1 && !*down)
                {
                    buttons.push((1, false));
                }
            } else if vm_active {
                // Virtual mouse is active on a touch/simulated-touch device with no
                // active direct screen touches: flush any simulated TouchEmu fingers
                // and let virtual mouse events pass through natively.
                if !self.touch.fingers().is_empty() {
                    let t = ctx.input(|i| i.time);
                    if let Some((centre, screen)) = self.touch_frame() {
                        let flush = self.touch.step(crate::touch::PointerSample {
                            t,
                            pos: None,
                            down: false,
                            alt: false,
                            shift: false,
                            centre,
                            screen,
                        });
                        for e in flush {
                            let gpe = match &e {
                                crate::touch::TouchEvent::Ended { id, .. } => {
                                    self.touch_gpe.remove(id).unwrap_or(false)
                                }
                                _ => false,
                            };
                            touch_events.push((e, gpe));
                        }
                    }
                    self.touch = Default::default();
                }
            } else if let Some((centre, screen)) = self.touch_frame() {
                let (alt, shift, down, t) = ctx.input(|i| (i.modifiers.alt, i.modifiers.shift, i.pointer.primary_down(), i.time));
                let pos = ctx
                    .input(|i| i.pointer.latest_pos())
                    .filter(|p| rect.contains(*p) || !self.touch.fingers().is_empty())
                    .map(|p| {
                        let xy = self.view_xy(p);
                        egui::pos2(xy[0], xy[1] - mech::GUI_TOP_INSET)
                    });
                // (a press and release in one frame is still a tap)
                let (pressed, released) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_released()));
                let mut samples = Vec::new();
                if pressed && released && !down && !menu {
                    samples.push(crate::touch::PointerSample { t, pos, down: true, alt, shift, centre, screen });
                }
                samples.push(crate::touch::PointerSample { t, pos, down: down && !menu, alt, shift, centre, screen });
                let pointer_id = self.touch.pointer_id(alt);
                let stepped: Vec<_> = samples.into_iter().flat_map(|s| self.touch.step(s)).collect();
                for e in stepped {
                    use crate::touch::TouchEvent as T;
                    let gpe = match &e {
                        T::Began { id, .. } => {
                            *self.touch_gpe.entry(*id).or_default() = over_gui;
                            self.input_flip = crate::game::InputFlip::None;
                            over_gui
                        }
                        T::Moved { id, .. } => self.touch_gpe.get(id).copied().unwrap_or(false),
                        T::Ended { id, .. } => self.touch_gpe.remove(id).unwrap_or(false),
                        _ => self.touch_gpe.get(&pointer_id).copied().unwrap_or(over_gui),
                    };
                    touch_events.push((e, gpe));
                }
            }
            if !vm_active {
                uis.clear();
                buttons.retain(|(b, down)| *b == 1 || !*down);
            }
        } else if !self.touch.fingers().is_empty() || self.multi_touch.has_active() {
            self.touch = Default::default();
            self.multi_touch.clear();
            self.touch_gpe.clear();
        }
        // A click on a console gives it a keyboard and mouse (measured; a
        // key on a phone: game_keys).
        if let Some(f) = self.device.as_ref().map(|v| v.device.flags()) {
            if !f.mouse && !f.touch && self.input_flip == crate::game::InputFlip::None && resp.hovered() && ctx.input(|i| i.pointer.any_pressed()) {
                self.input_flip = crate::game::InputFlip::Mouse;
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.game.touch_input.extend(touch_events);
            let unfocused = self.gui.focus.is_none();
            s.game.chat_open = !unfocused;
            if chat_on && unfocused {
                s.game.chat_ready_frames += 1;
            }
            if !menu {
                s.game.input.pointer = if over_gui && !touch_pointer_override {
                    pointer.map(|mut p| {
                        p.click = None;
                        p
                    })
                } else {
                    pointer
                };
            }
            s.game.input.clicks.extend(clicks);
            s.game.input.ray_clicks.extend(ray_clicks);
            s.game.input.buttons.extend(buttons);
            s.game.uis_mouse.extend(uis);
            s.game.input.slots.extend(slots);
            s.game.input.slot_moves.extend(slot_moves);
            s.game.input.drop_tool |= drop_tool;
            if s.game.clickable && !menu && !over_gui {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
        true
    }

    /// Screen-space slot rects of rustudio's native fallback hotbar when visible
    /// in the viewport `rect`, or empty if CoreScripts / menu / Backpack-off hides it.
    pub(crate) fn native_hotbar_rects(&self, rect: egui::Rect) -> Vec<egui::Rect> {
        let Some(s) = self.play.as_ref() else {
            return Vec::new();
        };
        if !self.show_core_gui || s.showing != Side::Client {
            return Vec::new();
        }
        let presentation = s.presentation.as_ref();
        if s.game.core_scripts_active {
            return Vec::new();
        }
        let menu = s.game.menu_open;
        let core_menu = rustudio_engine::gui::share().core_menu_open;
        if menu || core_menu {
            return Vec::new();
        }
        let backpack_on = presentation.map_or_else(
            || {
                s.client
                    .as_ref()
                    .and_then(|c| c.world.as_ref())
                    .is_none_or(|w| !w.core_gui_off.contains("Backpack"))
            },
            |v| v.backpack_on,
        );
        if !backpack_on {
            return Vec::new();
        }
        let count = self.play_hotbar().len();
        if count == 0 {
            return Vec::new();
        }
        let hotbar_rect = if self.device.is_none() {
            self.native_safe_rect(rect)
        } else {
            rect
        };
        rustudio_engine::gui::Gui::hotbar_rects(hotbar_rect, count)
    }

    pub(crate) fn play_hotbar(&self) -> Vec<(String, String, bool)> {
        let Some(s) = self.play.as_ref() else { return Vec::new() };
        if let Some(view) = s.presentation.as_ref() {
            return view.hotbar.clone();
        }
        let equipped = s.game.equipped.as_ref().map(|e| e.tool);
        s.game.slots.iter().map(|&tool| {
            // Slots hold server refs even when the client is shown.
            let d = if self.doc.exists(tool) { Some(&self.doc) } else { self.play_other_doc() };
            let name = d.and_then(|d| d.dom.get_by_ref(tool)).map(|i| i.name.clone()).unwrap_or_default();
            let texture = rustudio_render::scene::content_string(d.and_then(|d| d.prop(tool, "TextureId")))
                .unwrap_or_default();
            (name, texture, Some(tool) == equipped)
        }).collect()
    }

    pub(crate) fn gui_pos_to_window(&self, gpos: egui::Pos2) -> egui::Pos2 {
        let vx = gpos.x;
        let vy = gpos.y + mech::GUI_TOP_INSET;
        match &self.device {
            Some(v) => v.to_window(egui::pos2(vx + v.safe.left, vy + v.safe.top)),
            None => {
                let [l, t, _, _] = self.active_native_safe_insets(self.viewport_rect);
                egui::pos2(self.viewport_rect.min.x + l + vx, self.viewport_rect.min.y + t + vy)
            }
        }
    }

    pub(crate) fn resolve_play_pointer(&mut self, mut pointer: Pointer) -> Pointer {
        let ray = rustudio_core::math::Ray { origin: pointer.origin, dir: pointer.dir };
        pointer.hit = self.mouse_pick(pointer.side, &ray).map(|(r, t)| (r, ray.at(t)));
        let terrain = self.with_play_side(pointer.side, |rt, _, _| {
            rustudio_engine::runtime::ext::mouse_terrain_hit(
                &rt.lua, ray.origin, ray.dir, rustudio_core::mech::MOUSE_RAY_LENGTH,
            )
        }).flatten();
        let near = |hit: Option<(Ref, Vec3)>| match terrain {
            Some((r, t)) if hit.is_none_or(|(_, at)| (at - ray.origin).length() > t) => Some((r, ray.at(t))),
            _ => hit,
        };
        pointer.click = near(self.click_pick(pointer.side, &ray, pointer.hit));
        pointer.hit = near(pointer.hit);
        pointer
    }

    /// The part a ClickDetector click meets: the mouse's hit, past parts with
    /// Transparency above 0.95 and no ClickDetector (Studio: a 0.95 part in
    /// front blocks the click, a 0.96 one doesn't; a Transparency 1 part
    /// with its own ClickDetector is still clicked).
    fn click_pick(&mut self, side: Side, ray: &rustudio_core::math::Ray, first: Option<(Ref, Vec3)>) -> Option<(Ref, Vec3)> {
        let mut hit = first;
        let mut skip = self.own_parts();
        for _ in 0..32 {
            let (r, _) = hit?;
            if !self.click_passes(side, r) {
                return hit;
            }
            skip.insert(r);
            let (o, d) = (ray.origin, ray.dir);
            self.server_front();
            let next = self.with_side(side, |rt, _, _| {
                rustudio_engine::runtime::ext::mouse_part_hit(&rt.lua, o, d, rustudio_core::mech::MOUSE_RAY_LENGTH, skip.clone())
            });
            self.shown_front();
            hit = next.flatten().map(|(r, t)| (r, ray.at(t)));
        }
        hit
    }

    /// Whether the click ray goes through `part` (a `side` ref).
    fn click_passes(&self, side: Side, part: Ref) -> bool {
        // (the shown side's DataModel is in front here)
        let shown = self.play.as_ref().map(|s| s.showing);
        let d = match (shown, self.play.as_ref().and_then(|s| s.other_doc.as_ref())) {
            (Some(sh), Some(other)) if sh != side => other,
            _ => &self.doc,
        };
        click_see_through(d, part)
    }

    /// The part under the game's mouse: the shown side's world query, as
    /// workspace:Raycast meets it; the drawn boxes only when that side has no
    /// runtime.
    fn mouse_pick(&mut self, side: Side, ray: &rustudio_core::math::Ray) -> Option<(Ref, f32)> {
        let skip = self.own_parts();
        let (o, d) = (ray.origin, ray.dir);
        // (with_side wants the server in front; the viewport has the shown side there)
        self.server_front();
        let hit = self.with_side(side, |rt, _, _| {
            rustudio_engine::runtime::ext::mouse_part_hit(&rt.lua, o, d, rustudio_core::mech::MOUSE_RAY_LENGTH, skip)
        });
        self.shown_front();
        match hit {
            Some(hit) => hit,
            None => self.pick_any(ray),
        }
    }

    /// The player's own character and tool on the shown side (they don't
    /// block the mouse). (Fx-hashed and copied whole on the server side:
    /// the set holds every simulated character part, and rebuilding it as a
    /// SipHash set twice per frame was ~2% of the gameplay worker.)
    fn own_parts(&self) -> rustc_hash::FxHashSet<Ref> {
        self
            .play
            .as_ref()
            .map(|s| match s.showing {
                Side::Server => s.physics_skip().clone(),
                Side::Client => {
                    // (Mapped again only when the set or the map changed:
                    // ~1,600 SipHash map lookups a frame on a test place.)
                    use std::hash::{BuildHasher, Hash, Hasher};
                    let skip = s.physics_skip();
                    let build = rustc_hash::FxBuildHasher;
                    let print = skip.iter().fold(0u64, |acc, r| {
                        let mut h = build.build_hasher();
                        r.hash(&mut h);
                        acc.wrapping_add(h.finish())
                    });
                    let key = (print, skip.len(), s.map.revision());
                    let mut cache = s.own_client.borrow_mut();
                    match cache.as_ref() {
                        Some((k, set)) if *k == key => set.clone(),
                        _ => {
                            let set: rustc_hash::FxHashSet<Ref> = skip.iter().filter_map(|r| s.map.s2c.get(r).copied()).collect();
                            *cache = Some((key, set.clone()));
                            set
                        }
                    }
                }
            })
            .unwrap_or_default()
    }

    /// The nearest drawn part box along a ray (any part, locked or not).
    fn pick_any(&self, ray: &rustudio_core::math::Ray) -> Option<(Ref, f32)> {
        let own = self.own_parts();
        let mut best: Option<(f32, Ref)> = None;
        for (sp, b) in self.scene.parts.iter().zip(&self.scene.bounds) {
            let oc = b.truncate() - ray.origin;
            let along = oc.dot(ray.dir);
            if oc.length_squared() - along * along > b.w * b.w || along < -b.w {
                continue;
            }
            if own.contains(&sp.r) {
                continue;
            }
            if let Some(t) = ray.hit_obb(&sp.xf, sp.size) {
                if t > 0.0 && best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, sp.r));
                }
            }
        }
        best.map(|(t, r)| (r, t))
    }
}

/// Studio's "Disconnected" dialog after Player:Kick (paint-only fallback).
pub(crate) fn draw_kicked(painter: &egui::Painter, rect: Rect, msg: &str) {
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(110));
    let body = if msg.is_empty() {
        "You have been kicked by this experience or its moderators.".to_string()
    } else {
        format!("You have been kicked by this experience or its moderators. Moderation message:\n\n{msg}")
    };
    let g = painter.layout(body, egui::FontId::proportional(15.0), Color32::from_gray(220), 310.0);
    let size = egui::vec2(350.0, g.size().y + 100.0);
    let r = Rect::from_center_size(rect.center(), size);
    painter.rect_filled(r, 8.0, Color32::from_rgb(35, 37, 39));
    painter.text(r.min + egui::vec2(20.0, 18.0), egui::Align2::LEFT_TOP, "Disconnected", egui::FontId::proportional(18.0), Color32::WHITE);
    painter.galley(r.min + egui::vec2(20.0, 50.0), g, Color32::WHITE);
}

/// Interactive "Disconnected" dialog after Player:Kick; returns true when the
/// user clicks Leave to exit Play cleanly.
pub(crate) fn draw_kicked_interactive(ui: &mut egui::Ui, painter: &egui::Painter, rect: Rect, msg: &str) -> bool {
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(130));
    let body = if msg.is_empty() {
        "You have been kicked by this experience or its moderators.".to_string()
    } else {
        format!("You have been kicked by this experience or its moderators. Moderation message:\n\n{msg}")
    };
    let g = painter.layout(body, egui::FontId::proportional(15.0), Color32::from_gray(220), 310.0);
    let size = egui::vec2(350.0, g.size().y + 124.0);
    let r = Rect::from_center_size(rect.center(), size);
    painter.rect_filled(r, 8.0, Color32::from_rgb(35, 37, 39));
    painter.text(r.min + egui::vec2(20.0, 18.0), egui::Align2::LEFT_TOP, "Disconnected", egui::FontId::proportional(18.0), Color32::WHITE);
    painter.galley(r.min + egui::vec2(20.0, 50.0), g, Color32::WHITE);
    let btn = Rect::from_min_size(
        egui::pos2(r.center().x - 64.0, r.max.y - 46.0),
        egui::vec2(128.0, 32.0),
    );
    let resp = ui.interact(btn, ui.id().with("kicked_leave_btn"), egui::Sense::click());
    let bg = if resp.hovered() {
        Color32::from_rgb(80, 84, 90)
    } else {
        Color32::from_rgb(57, 59, 61)
    };
    painter.rect_filled(btn, 6.0, bg);
    painter.text(btn.center(), egui::Align2::CENTER_CENTER, "Leave", egui::FontId::proportional(15.0), Color32::WHITE);
    resp.clicked()
}

impl GameState {
    /// Where Humanoid:MoveTo is walking this (server) Humanoid, if it is
    /// (play_npc.rs walks it there).
    pub(crate) fn walk_target(&self, humanoid: Ref) -> Option<Vec3> {
        self.walks.get(&humanoid).map(|w| w.target)
    }
}

#[cfg(test)]
mod tool_tests {
    use super::*;

    #[test]
    fn tool_handle_accepts_named_base_part_children() {
        for class in ["Part", "MeshPart", "UnionOperation"] {
            let mut d = doc::Document::new_place();
            let tool = d.dom.insert(d.dom.root_ref(), InstanceBuilder::new("Tool"));
            let handle = d.dom.insert(tool, InstanceBuilder::new(class).with_name("Handle"));
            assert_eq!(tool_handle(&d, tool), Some(handle), "{class}");
        }
    }

    #[test]
    fn tool_handle_ignores_wrong_names_classes_and_nested_parts() {
        let mut d = doc::Document::new_place();
        let tool = d.dom.insert(d.dom.root_ref(), InstanceBuilder::new("Tool"));
        d.dom.insert(tool, InstanceBuilder::new("Part").with_name("handle"));
        let folder = d.dom.insert(tool, InstanceBuilder::new("Folder").with_name("Handle"));
        d.dom.insert(folder, InstanceBuilder::new("Part").with_name("Handle"));
        assert_eq!(tool_handle(&d, tool), None);

        let handle = d.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        assert_eq!(tool_handle(&d, tool), Some(handle));
        assert_eq!(tool_handle(&d, Ref::new()), None);
    }

    #[test]
    fn pointer_tool_guard_checks_parent_enabled_and_manual_only() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let other = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let tool = d.dom.insert(model, InstanceBuilder::new("Tool")
            .with_property("Enabled", true)
            .with_property("ManualActivationOnly", false));
        // RequiresHandle defaults to true: missing Handle blocks activation.
        assert!(!Game::pointer_tool_allowed(&d, tool, model));
        // RequiresHandle = false permits handleless tools.
        d.dom.get_by_ref_mut(tool).unwrap().properties
            .insert(rbx_dom_weak::ustr("RequiresHandle"), Variant::Bool(false));
        assert!(Game::pointer_tool_allowed(&d, tool, model));
        // Restoring RequiresHandle = true with a Handle BasePart permits activation.
        d.dom.get_by_ref_mut(tool).unwrap().properties
            .insert(rbx_dom_weak::ustr("RequiresHandle"), Variant::Bool(true));
        d.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        assert!(Game::pointer_tool_allowed(&d, tool, model));
        assert!(!Game::pointer_tool_allowed(&d, tool, other));
        assert!(!Game::pointer_tool_allowed(&d, Ref::new(), model));
        let props = &mut d.dom.get_by_ref_mut(tool).unwrap().properties;
        props.insert(rbx_dom_weak::ustr("Enabled"), Variant::Bool(false));
        assert!(!Game::pointer_tool_allowed(&d, tool, model));
        let props = &mut d.dom.get_by_ref_mut(tool).unwrap().properties;
        props.insert(rbx_dom_weak::ustr("Enabled"), Variant::Bool(true));
        props.insert(rbx_dom_weak::ustr("ManualActivationOnly"), Variant::Bool(true));
        assert!(!Game::pointer_tool_allowed(&d, tool, model));
    }

    #[test]
    fn pointer_tool_switch_closes_original_press() {
        let mut game = Game::new(None);
        game.play_shows_client = false;
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();
        for name in ["First", "Second"] {
            let tool = game.doc.dom.insert(pack, InstanceBuilder::new("Tool").with_name(name));
            game.doc.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        }
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 120);
        let bp = game.backpack().unwrap();
        let first = game.doc.find_named(bp, "First").unwrap();
        let second = game.doc.find_named(bp, "Second").unwrap();
        assert_eq!(game.run_luau(Side::Server, r#"
            local bp = game:GetService("Players"):GetPlayers()[1].Backpack
            _G.pointerToolEvents = {}
            for _, name in {"First", "Second"} do
                local tool = bp:FindFirstChild(name)
                tool.Activated:Connect(function()
                    table.insert(_G.pointerToolEvents, name .. ":down")
                end)
                tool.Deactivated:Connect(function()
                    table.insert(_G.pointerToolEvents, name .. ":up")
                end)
            end
        "#), None);
        game.equip_tool(first);
        game.activate_pointer_tools();
        assert_eq!(game.play.as_ref().unwrap().game.active_server_tool, Some(first));
        game.equip_tool(second);
        assert_eq!(game.play.as_ref().unwrap().game.active_server_tool, None);
        game.release_server_tool();
        assert_eq!(game.play.as_ref().unwrap().game.active_server_tool, None);
        game.activate_pointer_tools();
        assert_eq!(game.play.as_ref().unwrap().game.active_server_tool, Some(second));
        game.release_server_tool();
        assert_eq!(game.play.as_ref().unwrap().game.active_server_tool, None);
        tick(&mut game, 3);
        assert_eq!(game.run_luau(Side::Server, r#"
            local seen = table.concat(_G.pointerToolEvents, ",")
            assert(seen == "First:down,First:up,Second:down,Second:up", seen)
        "#), None);
    }

    /// Roblox's Backpack CoreScript (what RUSTUDIO_CORE_SCRIPTS=1 runs)
    /// equips a hotbar slot with `tool.Parent = Character` from the client.
    /// In local Play that is the character's equip: Equipped fires on both
    /// sides and the server's tool is in the character. (The tool only moved
    /// on the client, and its Equipped / Activated never fired.)
    #[test]
    fn a_client_moving_a_tool_into_its_character_equips_it() {
        use crate::game::Game;
        use rustudio_engine::runtime::{RunMode, Side};
        let mut game = Game::new(None);
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();
        let tool = game.doc.dom.insert(pack, InstanceBuilder::new("Tool").with_name("Gear"));
        game.doc.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        game.start_play_joined();
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr.Character, "no character")
                local t = plr.Backpack:FindFirstChild("Gear")
                assert(t, "no Gear in the server's Backpack")
                t.Equipped:Connect(function() _G.equipped = true end)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local plr = game:GetService("Players").LocalPlayer
                local t = plr.Backpack:FindFirstChild("Gear")
                assert(t, "no Gear in the client's Backpack")
                t.Equipped:Connect(function() _G.equipped = true end)
                t.Parent = plr.Character
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(game.run_luau(Side::Client, "assert(_G.equipped, 'no Equipped on the client')"), None);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(_G.equipped, "no Equipped on the server")
                assert(plr.Character:FindFirstChild("Gear"), "the server's tool isn't in the character")
            "#),
            None
        );
    }
}

#[cfg(test)]
mod secondary_activated_tests {
    use super::*;
    use rbx_dom_weak::types::{UDim, UDim2};
    use rustudio_engine::gui::{DrawIn, Gui, Roots};

    /// GuiButton.SecondaryActivated through the real input path: egui
    /// pointer events -> `Gui::input` -> `fire_gui_events` -> a LocalScript.
    /// A right-click press and release fires it once with an InputObject
    /// (MouseButton2, End); a left click fires Activated and not it; a right
    /// press released off the button fires nothing.
    #[test]
    fn right_click_fires_secondary_activated_once_and_left_click_does_not() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let players = d.find_child(root, "Players").unwrap();
        let player = d.dom.insert(players, InstanceBuilder::new("Player").with_name("P1"));
        let pg = d.dom.insert(player, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let screen = d.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("S"));
        let at = |x: i32, y: i32| UDim2::new(UDim::new(0.0, x), UDim::new(0.0, y));
        let button = d.dom.insert(
            screen,
            InstanceBuilder::new("TextButton")
                .with_name("B")
                .with_property("Position", at(100, 100))
                .with_property("Size", at(200, 100)),
        );
        let script = d.dom.insert(
            button,
            InstanceBuilder::new("LocalScript").with_property(
                "Source",
                r#"
script.Parent.SecondaryActivated:Connect(function(input, extra)
    print("gui secondary " .. typeof(input) .. " " .. input.ClassName .. " " .. input.UserInputType.Name .. " " .. input.UserInputState.Name .. " " .. tostring(extra))
end)
script.Parent.Activated:Connect(function() print("gui activated") end)
"#
                .to_string(),
            ),
        );
        d.dom
            .get_by_ref_mut(players)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("LocalPlayer"), Variant::Ref(player));
        let rt = Runtime::new().unwrap();
        let mut world = World::new(d, RunMode::Play);
        world.side = Side::Client;
        rt.enter(world);
        rt.bind_globals().unwrap();
        rt.run_script(script);
        rt.step(1.0 / 60.0);

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = rustudio_render::camera::Camera::default();
        let mut store = rustudio_core::assets::AssetStore::default();
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let mut t = 0.0;
        let mut frame = |gui: &mut Gui, events: Vec<egui::Event>| {
            t += 1.0 / 60.0;
            let raw = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                let painter = ui.painter().clone();
                let w = rt.world_mut().unwrap();
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc: w.d(),
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
                drop(w);
                gui.input(ui.ctx(), &resp, rect);
            });
            out.textures_delta.clear();
            fire_gui_events(&rt, std::mem::take(&mut gui.events), None);
            rt.step(1.0 / 60.0);
        };
        let on = egui::pos2(200.0, 150.0 + mech::GUI_TOP_INSET);
        let off = egui::pos2(600.0, 500.0);
        let press = |p: egui::Pos2, button, pressed| egui::Event::PointerButton {
            pos: p,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut gui, vec![egui::Event::PointerMoved(on)]);
        frame(&mut gui, vec![egui::Event::PointerMoved(on)]);
        // A left click.
        frame(&mut gui, vec![press(on, egui::PointerButton::Primary, true)]);
        frame(&mut gui, vec![press(on, egui::PointerButton::Primary, false)]);
        // A right click.
        frame(&mut gui, vec![press(on, egui::PointerButton::Secondary, true)]);
        frame(&mut gui, vec![press(on, egui::PointerButton::Secondary, false)]);
        // A right press dragged off the button and released there.
        frame(&mut gui, vec![press(on, egui::PointerButton::Secondary, true)]);
        frame(
            &mut gui,
            vec![
                egui::Event::PointerMoved(off),
                press(off, egui::PointerButton::Secondary, false),
            ],
        );
        frame(&mut gui, vec![]);
        let log: Vec<String> = rt
            .leave()
            .output
            .into_iter()
            .map(|(_, t)| t.split("  —  ").next().unwrap_or_default().to_string())
            .filter(|t| t.starts_with("gui "))
            .collect();
        assert_eq!(log, ["gui activated", "gui secondary Instance InputObject MouseButton2 End nil"]);
    }
}

#[cfg(test)]
mod click_tests {
    use super::*;

    fn part(d: &mut Document, parent: Ref, transparency: f32) -> Ref {
        d.dom.insert(parent, InstanceBuilder::new("Part").with_property("Transparency", transparency))
    }

    fn detector(d: &mut Document, parent: Ref, max: f32) -> Ref {
        d.dom.insert(parent, InstanceBuilder::new("ClickDetector").with_property("MaxActivationDistance", max))
    }

    #[test]
    fn reach_is_root_to_hit_point() {
        // Studio: a hit 10.105 from the HumanoidRootPart clicks with a max of
        // 10.15, not 10; the part's centre and the camera don't count.
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let p = part(&mut d, ws, 0.0);
        let near = detector(&mut d, p, 10.15);
        let root = Some(Vec3::new(0.0, 2.97, 0.0));
        let hit = Vec3::new(0.0, 2.97 + 1.45, -10.0);
        assert!(reach_in(&d, near, hit, root));
        let mut d2 = Document::new_place();
        let ws2 = d2.workspace().unwrap();
        let p2 = part(&mut d2, ws2, 0.0);
        let short = detector(&mut d2, p2, 10.0);
        assert!(!reach_in(&d2, short, hit, root));
        // No character: always in reach.
        assert!(reach_in(&d2, short, Vec3::splat(1000.0), None));
    }

    #[test]
    fn see_through_needs_transparency_above_0_95_and_no_detector() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let solid = part(&mut d, ws, 0.95);
        let clear = part(&mut d, ws, 0.96);
        let invisible = part(&mut d, ws, 1.0);
        let clickable = part(&mut d, ws, 1.0);
        detector(&mut d, clickable, 32.0);
        assert!(!click_see_through(&d, solid));
        assert!(click_see_through(&d, clear));
        assert!(click_see_through(&d, invisible));
        assert!(!click_see_through(&d, clickable), "a Transparency 1 part with a ClickDetector is clicked");
    }

    #[test]
    fn detector_in_a_model_above_the_part() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let p = part(&mut d, model, 0.0);
        let det = detector(&mut d, model, 32.0);
        assert_eq!(click_detector_in(&d, p), Some(det));
        let loose = part(&mut d, ws, 0.0);
        assert_eq!(click_detector_in(&d, loose), None);
    }
}

#[cfg(test)]
mod world_mouse_tests {
    use super::*;

    #[test]
    fn viewport_releases_world_click_over_gui_and_on_focus_loss() {
        let mut game = Game::new(None);
        game.show_core_gui = false;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0));
        let rect = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(640.0, 480.0));
        game.viewport_rect = rect;
        game.start_play_joined();
        let ctx = egui::Context::default();
        let frame = |game: &mut Game, events, gui_took, focused| {
            let raw = egui::RawInput { focused, screen_rect: Some(screen), events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                game.game_viewport(ui, rect, &resp, gui_took);
            }).textures_delta.clear();
            std::mem::take(&mut game.play.as_mut().unwrap().game.input.buttons)
        };
        let inside = rect.center();
        let outside = egui::pos2(800.0, 600.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::default(),
        };
        for _ in 0..3 {
            frame(&mut game, vec![egui::Event::PointerMoved(inside)], false, true);
        }
        for _ in 0..20 {
            frame(&mut game, vec![egui::Event::PointerMoved(inside)], false, true);
            assert_eq!(frame(&mut game, vec![button(inside, true)], false, true), vec![(1, true)]);
            assert_eq!(frame(&mut game, vec![egui::Event::PointerMoved(outside), button(outside, false)], true, true), vec![(1, false)]);
        }
        frame(&mut game, vec![egui::Event::PointerMoved(inside)], false, true);
        assert_eq!(frame(&mut game, vec![button(inside, true)], false, true), vec![(1, true)]);
        assert_eq!(frame(&mut game, vec![], false, false), vec![(1, false)]);
        assert!(frame(&mut game, vec![], false, false).is_empty());
    }

    #[test]
    fn repeated_world_clicks_release_even_over_gui_or_outside_viewport() {
        let mut capture = WorldMouseButtons::default();
        for _ in 0..20 {
            assert!(capture.event(1, true, true));
            assert!(capture.is_held(1));
            assert!(!capture.event(1, true, true));
            assert!(capture.event(1, false, false));
            assert!(!capture.is_held(1));
            assert!(!capture.event(1, false, false));
        }
    }

    #[test]
    fn gui_press_does_not_produce_world_release_and_buttons_are_independent() {
        let mut capture = WorldMouseButtons::default();
        assert!(!capture.event(0, true, true));
        assert!(!capture.event(3, true, true));
        assert!(!capture.is_held(0));
        assert!(!capture.is_held(255));
        assert!(!capture.event(1, true, false));
        assert!(!capture.event(1, false, true));
        assert!(capture.event(1, true, true));
        assert!(capture.event(2, true, true));
        assert!(capture.event(2, false, false));
        assert!(capture.is_held(1));
        assert!(capture.event(1, false, false));
    }

    #[test]
    fn studio_explosion_defaults_clamps_hit_joints_forcefield_impulse_crater_and_cleanup() {
        use rbx_dom_weak::InstanceBuilder;
        let mut game = Game::new(None);
        game.show_core_gui = false;
        let ws = game.doc.workspace().unwrap();
        let sss = game.doc.find_child(game.doc.dom.root_ref(), "ServerScriptService").unwrap();

        // Populate Terrain with a Rock block (around y=0..8) and a Water block adjacent,
        // so we can verify ExplosionType.Craters carves Rock while preserving Water.
        let terrain_ref = game.doc.find_child(ws, "Terrain").unwrap_or_else(|| {
            game.doc.dom.insert(ws, InstanceBuilder::new("Terrain"))
        });
        let mut vox = rustudio_core::terrain::Voxels::empty();
        const ROCK: u8 = 8; // MATERIALS[8] == "Rock"
        vox.fill([-12.0, -4.0, -12.0], [12.0, 8.0, 12.0], ROCK, |p| {
            (p[0].abs() - 12.0).max(p[1] - 8.0).max(-4.0 - p[1]).max(p[2].abs() - 12.0)
        });
        vox.fill([4.0, -4.0, -12.0], [12.0, 8.0, 12.0], rustudio_core::terrain::WATER, |p| {
            (4.0 - p[0]).max(p[0] - 12.0).max(p[1] - 8.0).max(-4.0 - p[1]).max(p[2].abs() - 12.0)
        });
        let blob = vox.encode();
        if let Some(t) = game.doc.dom.get_by_ref_mut(terrain_ref) {
            t.properties.insert(ustr("SmoothGrid"), Variant::BinaryString(blob.into()));
        }

        let script = r#"
            local e0 = Instance.new("Explosion")
            assert(e0.BlastPressure == 500000, "default BlastPressure")
            assert(e0.BlastRadius == 4, "default BlastRadius")
            assert(e0.DestroyJointRadiusPercent == 1, "default DestroyJointRadiusPercent")
            assert(e0.ExplosionType == Enum.ExplosionType.Craters, "default ExplosionType")
            assert(e0.TimeScale == 1, "default TimeScale")
            assert(e0.Visible == true, "default Visible")
            assert(e0.LocalTransparencyModifier == 0, "default LTM")
            e0.BlastRadius = 250
            assert(e0.BlastRadius == 100, "BlastRadius clamp max 100")
            e0.BlastRadius = -5
            assert(e0.BlastRadius == 0, "BlastRadius clamp min 0")
            e0.DestroyJointRadiusPercent = 2.5
            assert(e0.DestroyJointRadiusPercent == 1, "DestroyJointRadiusPercent clamp max 1")
            e0.DestroyJointRadiusPercent = -1
            assert(e0.DestroyJointRadiusPercent == 0, "DestroyJointRadiusPercent clamp min 0")
            e0.LocalTransparencyModifier = 3
            assert(e0.LocalTransparencyModifier == 1, "LTM clamp max 1")

            -- Parts around explosion center (0, 20, 0) with BlastRadius = 10:
            -- 1. Giant baseplate (primRadius > 20) intersecting sphere -> MUST be ignored.
            local giant = Instance.new("Part")
            giant.Name = "Giant"
            giant.Anchored = true
            giant.Size = Vector3.new(100, 4, 100)
            giant.Position = Vector3.new(0, 15, 0)
            giant.Parent = workspace

            -- 2. Inner part at distance 3 (inside DestroyJointRadiusPercent=0.5 -> 5 studs), welded to anchor.
            local anchor = Instance.new("Part")
            anchor.Name = "Anchor"
            anchor.Anchored = true
            anchor.Size = Vector3.new(2, 2, 2)
            anchor.Position = Vector3.new(0, 40, 0)
            anchor.Parent = workspace

            local inner = Instance.new("Part")
            inner.Name = "Inner"
            inner.Size = Vector3.new(2, 2, 2)
            inner.Position = Vector3.new(3, 20, 0)
            inner.Parent = workspace
            local wInner = Instance.new("WeldConstraint")
            wInner.Name = "InnerWeld"
            wInner.Part0 = anchor
            wInner.Part1 = inner
            wInner.Parent = inner

            -- 3. Outer part at distance 7 along +Z (between 5 and 10) -> Hit + impulse, weld stays intact.
            local outer = Instance.new("Part")
            outer.Name = "Outer"
            outer.Size = Vector3.new(2, 2, 2)
            outer.Position = Vector3.new(0, 20, 7)
            outer.Parent = workspace
            local wOuter = Instance.new("WeldConstraint")
            wOuter.Name = "OuterWeld"
            wOuter.Part0 = anchor
            wOuter.Part1 = outer
            wOuter.Parent = outer

            -- 4. ForceField-protected part at distance 2 -> Hit fires, weld stays intact!
            local shieldedModel = Instance.new("Model")
            shieldedModel.Name = "ShieldedModel"
            shieldedModel.Parent = workspace
            local ff = Instance.new("ForceField")
            ff.Parent = shieldedModel
            local shielded = Instance.new("Part")
            shielded.Name = "Shielded"
            shielded.Size = Vector3.new(2, 2, 2)
            shielded.Position = Vector3.new(-2, 20, 0)
            shielded.Parent = shieldedModel
            local wShielded = Instance.new("WeldConstraint")
            wShielded.Name = "ShieldedWeld"
            wShielded.Part0 = anchor
            wShielded.Part1 = shielded
            wShielded.Parent = shielded

            -- 5. Unqueryable part (CanCollide=false, CanQuery=false) -> ignored.
            local ghost = Instance.new("Part")
            ghost.Name = "Ghost"
            ghost.CanCollide = false
            ghost.CanQuery = false
            ghost.Anchored = true
            ghost.Size = Vector3.new(2, 2, 2)
            ghost.Position = Vector3.new(0, 22, 0)
            ghost.Parent = workspace

            local hits = {}
            local hitCounts = {}
            local exp = Instance.new("Explosion")
            exp.Name = "TestExp"
            exp.Position = Vector3.new(0, 20, 0)
            exp.BlastRadius = 10
            exp.BlastPressure = 500000
            exp.DestroyJointRadiusPercent = 0.5
            exp.ExplosionType = Enum.ExplosionType.NoCraters
            exp.TimeScale = 10 -- cleanup delay = (3 - 0.1) / 10 = 0.29s
            exp.Hit:Connect(function(part, dist)
                hits[part.Name] = dist
                hitCounts[part.Name] = (hitCounts[part.Name] or 0) + 1
            end)
            exp.Parent = workspace

            -- Second explosion on Terrain at (2, 2, 0), radius 8, Craters enabled:
            -- carves Rock at (-2, 2, 0) while preserving Water at (6, 2, 0).
            local craterExp = Instance.new("Explosion")
            craterExp.Name = "CraterExp"
            craterExp.Position = Vector3.new(2, 2, 0)
            craterExp.BlastRadius = 8
            craterExp.ExplosionType = Enum.ExplosionType.Craters
            craterExp.Parent = workspace

            -- Record results on a BoolValue after a short delay so Play ticks physics + cleanup.
            local res = Instance.new("StringValue")
            res.Name = "ExpResult"
            res.Parent = workspace
            task.delay(0.1, function()
                local ok = (hits["Giant"] == nil)
                    and (hits["Ghost"] == nil)
                    and (hits["Inner"] ~= nil and math.abs(hits["Inner"] - 3.0) < 0.05 and hitCounts["Inner"] == 1)
                    and (hits["Outer"] ~= nil and math.abs(hits["Outer"] - 7.0) < 0.05 and hitCounts["Outer"] == 1)
                    and (hits["Shielded"] ~= nil and math.abs(hits["Shielded"] - 2.0) < 0.05 and hitCounts["Shielded"] == 1)
                    and (wInner.Parent == nil)
                    and (wOuter.Parent ~= nil)
                    and (wShielded.Parent ~= nil)
                    -- Studio linear impulse: primRadius^2 * BlastPressure / 4560 = 3 * 500000 / 4560 = 328.95;
                    -- mass = 8 * 0.7 = 5.6 -> vx ≈ 58.74 studs/s (plus nonzero angular impulse T = J * 0.5 * primRadius).
                    and (math.abs(inner.AssemblyLinearVelocity.X - 58.74) < 3.0)
                    and (inner.AssemblyAngularVelocity.Magnitude > 5.0)
                    and (exp.Parent ~= nil)
                res.Value = ok and "phase1_ok" or ("phase1_fail:inner=" .. tostring(hits["Inner"]) .. ",outer=" .. tostring(hits["Outer"]) .. ",shield=" .. tostring(hits["Shielded"]) .. ",giant=" .. tostring(hits["Giant"]) .. ",ghost=" .. tostring(hits["Ghost"]) .. ",wI=" .. tostring(wInner.Parent) .. ",wO=" .. tostring(wOuter.Parent) .. ",wS=" .. tostring(wShielded.Parent) .. ",vx=" .. tostring(inner.AssemblyLinearVelocity.X) .. ",ang=" .. tostring(inner.AssemblyAngularVelocity.Magnitude) .. ",expP=" .. tostring(exp.Parent))
            end)
            task.delay(0.45, function()
                if res.Value == "phase1_ok" and exp.Parent == nil then
                    res.Value = "all_ok"
                end
            end)
        "#;
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("ExplosionParityTest")
                .with_property("Source", Variant::String(script.into())),
        );
        game.start_play_joined();
        game.fixed_dt = Some(1.0 / 60.0);
        let ctx = egui::Context::default();
        for _ in 0..40 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        game.server_front();
        let srv_ws = game.doc.workspace().unwrap();
        let res_val = game
            .doc
            .find_named(srv_ws, "ExpResult")
            .and_then(|r| match game.doc.prop(r, "Value") {
                Some(Variant::String(s)) => Some(s),
                _ => None,
            })
            .unwrap_or_default();
        assert_eq!(
            res_val, "all_ok",
            "Explosion mechanics failed: {res_val}; output: {:?}",
            game.log.iter().map(|l| &l.text).collect::<Vec<_>>()
        );

        // Verify terrain crater carved Rock at (-2, 2, 0) while preserving Water at (6, 2, 0).
        let after = rustudio_core::terrain::Voxels::from_dom(&game.doc.dom)
            .expect("terrain SmoothGrid")
            .expect("decode SmoothGrid");
        let rock_cell = rustudio_core::terrain::Voxels::world_to_cell([-2.0, 2.0, 0.0]);
        let water_cell = rustudio_core::terrain::Voxels::world_to_cell([6.0, 2.0, 0.0]);
        assert_eq!(after.get_raw(rock_cell).0, 0, "Rock voxel inside crater should be carved to Air");
        assert_eq!(
            after.get_raw(water_cell).0,
            rustudio_core::terrain::WATER,
            "Water voxel inside crater must be preserved"
        );
        game.stop_play(&mut ());
    }

    #[test]
    fn workspace_tool_pickup_on_touch_equips_and_honors_enabled_and_health() {
        let mut game = Game::new(None);
        game.play_shows_client = false;
        let ws = game.doc.workspace().unwrap();
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();

        let held = game.doc.dom.insert(pack, InstanceBuilder::new("Tool").with_name("OldTool"));
        game.doc.dom.insert(held, InstanceBuilder::new("Part").with_name("Handle"));

        let far = |x: f32| {
            rbx_dom_weak::types::CFrame::new(
                rbx_dom_weak::types::Vector3::new(x, 5.0, 50.0),
                rbx_dom_weak::types::Matrix3::identity(),
            )
        };
        let loose = game.doc.dom.insert(ws, InstanceBuilder::new("Tool").with_name("FloorSword"));
        game.doc.dom.insert(
            loose,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("Anchored", true)
                .with_property("CFrame", far(50.0)),
        );

        let disabled = game.doc.dom.insert(
            ws,
            InstanceBuilder::new("Tool")
                .with_name("DisabledSword")
                .with_property("Enabled", false),
        );
        game.doc.dom.insert(
            disabled,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("Anchored", true)
                .with_property("CFrame", far(60.0)),
        );

        let sss = game.doc.find_child(game.doc.dom.root_ref(), "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_property(
                "Source",
                r#"
                workspace.FloorSword.Equipped:Connect(function() print("LOOSE_EQ") end)
                workspace.DisabledSword.Equipped:Connect(function() print("DIS_EQ") end)
                "#,
            ),
        );

        game.start_play_joined();
        let ctx = egui::Context::default();
        for _ in 0..15 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }

        game.play.as_mut().unwrap().game.input.slots.push(0);
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        let ws = game.doc.workspace().unwrap();
        let loose = game.doc.find_named(ws, "FloorSword").unwrap();
        let loose_handle = game.doc.find_named(loose, "Handle").unwrap();
        let disabled = game.doc.find_named(ws, "DisabledSword").unwrap();
        let disabled_handle = game.doc.find_named(disabled, "Handle").unwrap();
        let model = game.character_model().unwrap();
        let hrp = game.doc.find_named(model, "HumanoidRootPart").unwrap();
        let bp = game.backpack().unwrap();
        let held_server = game.play.as_ref().unwrap().game.equipped.as_ref().unwrap().tool;

        game.process_workspace_tool_pickups(&[(hrp, disabled_handle, true)]);
        assert_eq!(game.doc.dom.get_by_ref(disabled).unwrap().parent(), ws);
        assert_eq!(game.play.as_ref().unwrap().game.equipped.as_ref().unwrap().tool, held_server);

        game.process_workspace_tool_pickups(&[(hrp, loose_handle, true)]);
        assert_eq!(game.doc.dom.get_by_ref(loose).unwrap().parent(), model);
        assert_eq!(game.doc.dom.get_by_ref(held_server).unwrap().parent(), bp);
        assert_eq!(game.play.as_ref().unwrap().game.equipped.as_ref().unwrap().tool, loose);
        let hand = game
            .doc
            .find_named(model, "RightHand")
            .or_else(|| game.doc.find_named(model, "Right Arm"))
            .unwrap();
        assert!(game.doc.find_named(hand, "RightGrip").is_some(), "RightGrip weld missing after pickup");
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        let logs: Vec<&str> = game.log.iter().map(|l| l.text.as_str()).collect();
        assert!(logs.iter().any(|l| l.contains("LOOSE_EQ")), "Equipped did not fire: {logs:?}");
        assert!(!logs.iter().any(|l| l.contains("DIS_EQ")));

        let loose2 = game.doc.dom.insert(ws, InstanceBuilder::new("Tool").with_name("FloorSword2"));
        let loose2_handle = game.doc.dom.insert(loose2, InstanceBuilder::new("Part").with_name("Handle"));
        let hum = game.play.as_ref().unwrap().character.as_ref().unwrap().humanoid;
        game.doc.dom.get_by_ref_mut(hum).unwrap().properties
            .insert(rbx_dom_weak::ustr("Health"), Variant::Float32(0.0));
        game.process_workspace_tool_pickups(&[(hrp, loose2_handle, true)]);
        assert_eq!(game.doc.dom.get_by_ref(loose2).unwrap().parent(), ws);
    }

    #[test]
    fn server_script_tool_parent_and_unequip_fires_events_and_welds_grip() {
        let mut game = Game::new(None);
        game.play_shows_client = false;
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();
        let tool = game.doc.dom.insert(pack, InstanceBuilder::new("Tool").with_name("ServerSword"));
        game.doc.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        let sss = game.doc.find_child(game.doc.dom.root_ref(), "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_property(
                "Source",
                r#"
                local Players = game:GetService("Players")
                Players.PlayerAdded:Connect(function(p)
                    local ch = p.Character or p.CharacterAdded:Wait()
                    local bp = p:WaitForChild("Backpack")
                    local t = bp:WaitForChild("ServerSword")
                    t.Equipped:Connect(function() print("SRV_EQ") end)
                    t.Unequipped:Connect(function() print("SRV_UNEQ") end)
                    t.Parent = ch
                end)
                "#,
            ),
        );

        game.start_play_joined();
        let ctx = egui::Context::default();
        for _ in 0..15 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let model = game.character_model().unwrap();
        let equipped = game.play.as_ref().unwrap().game.equipped.as_ref().map(|e| e.tool);
        assert!(equipped.is_some(), "server script tool.Parent = character should equip tool");
        let hand = game
            .doc
            .find_named(model, "RightHand")
            .or_else(|| game.doc.find_named(model, "Right Arm"))
            .unwrap();
        assert!(game.doc.find_named(hand, "RightGrip").is_some(), "RightGrip missing");
        let logs: Vec<&str> = game.log.iter().map(|l| l.text.as_str()).collect();
        assert!(logs.iter().any(|l| l.contains("SRV_EQ")), "Equipped did not fire: {logs:?}");
    }

    #[test]
    fn backspace_drop_respects_can_be_dropped_and_restores_collision() {
        let mut game = Game::new(None);
        game.play_shows_client = false;
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();
        let droppable = game.doc.dom.insert(
            pack,
            InstanceBuilder::new("Tool")
                .with_name("DropMe")
                .with_property("CanBeDropped", true),
        );
        game.doc.dom.insert(droppable, InstanceBuilder::new("Part").with_name("Handle"));
        let locked = game.doc.dom.insert(
            pack,
            InstanceBuilder::new("Tool")
                .with_name("KeepMe")
                .with_property("CanBeDropped", false),
        );
        game.doc.dom.insert(locked, InstanceBuilder::new("Part").with_name("Handle"));

        game.start_play_joined();
        let ctx = egui::Context::default();
        for _ in 0..15 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }

        game.play.as_mut().unwrap().game.input.slots.push(0);
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        let dropped_ref = game.play.as_ref().unwrap().game.equipped.as_ref().unwrap().tool;
        let ws = game.doc.workspace().unwrap();
        let model = game.character_model().unwrap();

        game.play.as_mut().unwrap().game.input.drop_tool = true;
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        assert!(game.play.as_ref().unwrap().game.equipped.is_none());
        assert_eq!(game.doc.dom.get_by_ref(dropped_ref).unwrap().parent(), ws);
        let handle = tool_handle(&game.doc, dropped_ref).unwrap();
        assert_eq!(game.doc.prop(handle, "CanCollide"), Some(Variant::Bool(true)));
        let hand = game
            .doc
            .find_named(model, "RightHand")
            .or_else(|| game.doc.find_named(model, "Right Arm"))
            .unwrap();
        assert!(game.doc.find_named(hand, "RightGrip").is_none(), "RightGrip should be destroyed on drop");

        game.play.as_mut().unwrap().game.input.slots.push(0);
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        let locked_ref = game.play.as_ref().unwrap().game.equipped.as_ref().unwrap().tool;
        game.play.as_mut().unwrap().game.input.drop_tool = true;
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        assert_eq!(
            game.play.as_ref().unwrap().game.equipped.as_ref().map(|e| e.tool),
            Some(locked_ref),
            "CanBeDropped = false tool must stay equipped"
        );
        assert_eq!(game.doc.dom.get_by_ref(locked_ref).unwrap().parent(), model);
    }

    #[test]
    fn mobile_hotbar_touch_claims_gpe_and_does_not_activate_world_tap() {
        let _touch_guard = crate::game::TOUCH_VM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut game = Game::new(None);
        game.force_native_touch = true;
        game.show_core_gui = true;
        game.play_shows_client = true;
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();
        let tool = game.doc.dom.insert(pack, InstanceBuilder::new("Tool").with_name("TapTool"));
        game.doc.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        game.start_play_joined();

        let ctx = egui::Context::default();
        for _ in 0..15 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        // Test the native fallback hotbar path (mobile / environments without Roblox CoreScripts).
        game.play.as_mut().unwrap().game.core_scripts_active = false;

        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        game.viewport_rect = rect;
        let slot_rects = game.native_hotbar_rects(rect);
        assert_eq!(slot_rects.len(), 1);
        let tap_pos = slot_rects[0].center();

        for phase in [egui::TouchPhase::Start, egui::TouchPhase::End] {
            let mut raw = egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            };
            raw.events.push(egui::Event::Touch {
                device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(42),
                phase,
                pos: tap_pos,
                force: None,
            });
            let mut out = ctx.run_ui(raw, |ui| {
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                let painter = ui.painter_at(rect);
                let gui_took = game.draw_view_gui(ui.ctx(), &painter, rect, &resp, true);
                assert!(gui_took, "hotbar touch phase {phase:?} must be claimed as GUI");
                assert!(
                    game.multi_touch_frame_events.iter().all(|(_, gpe)| *gpe),
                    "hotbar touch must mark all multi_touch_frame_events with gpe=true: {:?}",
                    game.multi_touch_frame_events
                );
                game.game_viewport(ui, rect, &resp, gui_took);
            });
            out.textures_delta.clear();
        }

        let s = game.play.as_ref().unwrap();
        assert_eq!(s.game.input.slots, vec![0], "tapping slot 0 must queue hotbar slot 0");
        assert!(
            s.game.input.buttons.is_empty(),
            "tapping hotbar slot must NOT inject world mouse/Tool.Activated button press: {:?}",
            s.game.input.buttons
        );
    }

    #[test]
    fn tool_equipped_mouse_disconnects_on_unequip() {
        let mut game = Game::new(None);
        let pack = game.doc.find_child(game.doc.dom.root_ref(), "StarterPack").unwrap();
        let tool = game.doc.dom.insert(pack, InstanceBuilder::new("Tool").with_name("Laser"));
        game.doc.dom.insert(tool, InstanceBuilder::new("Part").with_name("Handle"));
        game.doc.dom.insert(
            tool,
            InstanceBuilder::new("LocalScript")
                .with_name("GearClient")
                .with_property(
                    "Source",
                    Variant::String(
                        "game:GetService('Players').LocalPlayer:GetMouse().Button1Down:Connect(function()\n\
                             print('PLAYER_M1')\n\
                         end)\n\
                         script.Parent.Equipped:Connect(function(mouse)\n\
                             mouse.Button1Down:Connect(function()\n\
                                 print('TOOL_M1')\n\
                             end)\n\
                         end)"
                            .into(),
                    ),
                ),
        );

        game.start_play_joined();
        let ctx = egui::Context::default();
        for _ in 0..10 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }

        // Equip slot 0 and click once -> both tool mouse and player mouse fire.
        if let Some(s) = game.play.as_mut() {
            s.game.input.slots.push(0);
        }
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        if let Some(s) = game.play.as_mut() {
            s.game.input.buttons.push((1, true));
        }
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);

        // Unequip slot 0 and click again -> tool mouse must NOT fire; PlayerMouse still fires.
        if let Some(s) = game.play.as_mut() {
            s.game.input.slots.push(0);
        }
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        if let Some(s) = game.play.as_mut() {
            s.game.input.buttons.push((1, true));
        }
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);

        let texts: Vec<&str> = game.log.iter().map(|l| l.text.as_str()).collect();
        let tool_clicks = texts.iter().filter(|&&t| t.contains("TOOL_M1")).count();
        let player_clicks = texts.iter().filter(|&&t| t.contains("PLAYER_M1")).count();
        assert_eq!(tool_clicks, 1, "unequipped tool mouse must stop firing Button1Down (log={texts:?})");
        assert_eq!(player_clicks, 2, "Player:GetMouse() must keep firing after unequip (log={texts:?})");
        game.stop_play(&mut ());
    }

    #[test]
    fn spawn_location_allow_team_change_on_touch_updates_player_team() {
        use rbx_dom_weak::types::BrickColor;

        let mut game = Game::new(None);
        game.play_shows_client = false;
        let root = game.doc.dom.root_ref();
        let ws = game.doc.workspace().unwrap();
        let teams = game
            .doc
            .find_child(root, "Teams")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("Teams").with_name("Teams")));
        game.doc.dom.insert(
            teams,
            InstanceBuilder::new("Team")
                .with_name("Stage 2")
                .with_property("AutoAssignable", Variant::Bool(false))
                .with_property("TeamColor", Variant::BrickColor(BrickColor::BrightRed)),
        );
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("SpawnLocation")
                .with_name("Stage2Spawn")
                .with_property("Neutral", Variant::Bool(false))
                .with_property("AllowTeamChangeOnTouch", Variant::Bool(true))
                .with_property("TeamColor", Variant::BrickColor(BrickColor::BrightRed)),
        );

        game.start_play_joined();
        let ctx = egui::Context::default();
        for _ in 0..15 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let ws = game.doc.workspace().unwrap();
        let spawn = game.doc.find_named(ws, "Stage2Spawn").unwrap();
        let teams = game.doc.find_child(game.doc.dom.root_ref(), "Teams").unwrap();
        let stage2_team = game.doc.find_named(teams, "Stage 2").unwrap();
        let model = game.character_model().unwrap();
        let hrp = game.doc.find_named(model, "HumanoidRootPart").unwrap();
        game.process_spawn_location_touches(&[(hrp, spawn, true)]);

        let player = game.play.as_ref().unwrap().player;
        assert_eq!(game.doc.prop(player, "Neutral"), Some(Variant::Bool(false)));
        assert_eq!(
            game.doc.prop(player, "TeamColor"),
            Some(Variant::BrickColor(BrickColor::BrightRed))
        );
        assert_eq!(game.doc.prop(player, "Team"), Some(Variant::Ref(stage2_team)));
        game.stop_play(&mut ());
    }

    #[test]
    fn smooth_scroll_up_from_fractional_bottom_at_high_hz() {
        use rbx_dom_weak::types::{UDim, UDim2, Vector2};

        let mut game = Game::new(None);
        game.start_play_joined();
        let cp = game.with_side(rustudio_engine::runtime::Side::Client, |client_rt, _, _| {
            let sf_ref = {
                let mut w = rustudio_engine::runtime::world(&client_rt.lua).unwrap();
                let root = w.d().dom.root_ref();
                let sg = w.d().find_child(root, "StarterGui").unwrap();
                let screen = w.doc.as_mut().unwrap().dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("ScrollTest"));
                let r = w.doc.as_mut().unwrap().dom.insert(
                    screen,
                    InstanceBuilder::new("ScrollingFrame")
                        .with_name("SF")
                        .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 409), UDim::new(0.0, 258))))
                        .with_property("CanvasSize", Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 607))))
                        .with_property("CanvasPosition", Variant::Vector2(Vector2::new(0.0, 348.5))),
                );
                w.input.gui_layout.insert(
                    r,
                    rustudio_engine::gui::GuiBox {
                        size: [409.0, 258.3],
                        canvas: Some([409.0, 606.8]),
                        window: Some([409.0, 258.3]),
                        ..Default::default()
                    },
                );
                r
            };
            // Scroll up 200 px from fractional bottom (348.5) at 144 Hz (dt < 1/60): must NOT get stuck!
            scroll_by(client_rt, sf_ref, [0.0, -200.0]);
            for _ in 0..180 {
                step_smooth_scrolls(client_rt, 1.0 / 144.0);
            }
            let w = rustudio_engine::runtime::world(&client_rt.lua).unwrap();
            match w.d().prop(sf_ref, "CanvasPosition") {
                Some(Variant::Vector2(v)) => v.y,
                other => panic!("unexpected CanvasPosition: {other:?}"),
            }
        }).unwrap();
        assert!((cp - 148.5).abs() < 0.5, "ScrollingFrame did not reach target 148.5 from 348.5 (got cp.y={cp})");
        game.stop_play(&mut ());
    }

    #[test]
    fn virtual_mouse_interacts_with_client_gui_and_world_in_touch_mode() {
        use rbx_dom_weak::types::{UDim, UDim2};
        let _touch_guard = crate::game::TOUCH_VM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct VmResetGuard;
        impl Drop for VmResetGuard {
            fn drop(&mut self) {
                rustudio_engine::mouse_lock::set_virtual_mouse_active(false);
                rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
            }
        }
        let _vm_guard = VmResetGuard;
        rustudio_engine::mouse_lock::set_virtual_mouse_active(true);
        rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();

        let mut game = Game::new(None);
        game.force_native_touch = true;
        game.show_core_gui = false;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 500.0));
        game.viewport_rect = rect;

        let root = game.doc.dom.root_ref();
        let sg = game.doc.find_child(root, "StarterGui").unwrap();
        let screen = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("ScreenGui")
                .with_name("VmTestGui")
                .with_property("IgnoreGuiInset", Variant::Bool(true)),
        );
        game.doc.dom.insert(
            screen,
            InstanceBuilder::new("TextButton")
                .with_name("ActionBtn")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 140), UDim::new(0.0, 60))))
                .with_property("Text", Variant::String("Click Me".into())),
        );

        game.start_play_joined();
        let ctx = egui::Context::default();
        let run_frame = |game: &mut Game, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                focused: true,
                screen_rect: Some(rect),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                let painter = ui.painter_at(rect);
                let gui_took = game.draw_view_gui(ui.ctx(), &painter, rect, &resp, true);
                game.finish_view_gui(ui.ctx(), rect, 1.0 / 60.0);
                game.game_viewport(ui, rect, &resp, gui_took);
            })
            .textures_delta
            .clear();
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        };

        for _ in 0..10 {
            run_frame(&mut game, vec![]);
        }
        assert_eq!(
            game.run_luau(
                rustudio_engine::runtime::Side::Client,
                r#"
local Players = game:GetService("Players")
local UIS = game:GetService("UserInputService")
_G.vm_log = {}
UIS.InputBegan:Connect(function(input, gpe)
    if input.UserInputType == Enum.UserInputType.MouseButton1
        or input.UserInputType == Enum.UserInputType.MouseButton2
    then
        table.insert(_G.vm_log, input.UserInputType.Name .. ":begin:" .. tostring(gpe))
    end
end)
UIS.InputEnded:Connect(function(input, gpe)
    if input.UserInputType == Enum.UserInputType.MouseButton1
        or input.UserInputType == Enum.UserInputType.MouseButton2
    then
        table.insert(_G.vm_log, input.UserInputType.Name .. ":end:" .. tostring(gpe))
    end
end)
local pg = Players.LocalPlayer:FindFirstChild("PlayerGui")
assert(pg, "missing PlayerGui")
local gui = pg:FindFirstChild("VmTestGui")
assert(gui, "missing VmTestGui")
local btn = gui:FindFirstChild("ActionBtn")
assert(btn, "missing ActionBtn")
btn.MouseButton1Click:Connect(function()
    table.insert(_G.vm_log, "btn_click")
end)
"#,
            ),
            None
        );
        run_frame(&mut game, vec![]);

        // Virtual mouse enables UserInputService.MouseEnabled while keeping TouchEnabled.
        let flags = game.device_input().flags;
        assert!(flags.touch, "touch must remain enabled on mobile alongside virtual mouse");
        assert!(flags.mouse, "virtual mouse must report MouseEnabled = true");

        // 1) Click the client TextButton with the virtual mouse in native touch mode.
        let btn_pos = egui::pos2(80.0, 50.0);
        run_frame(
            &mut game,
            vec![
                egui::Event::PointerMoved(btn_pos),
                egui::Event::PointerButton {
                    pos: btn_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
        );
        run_frame(
            &mut game,
            vec![
                egui::Event::PointerMoved(btn_pos),
                egui::Event::PointerButton {
                    pos: btn_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );

        // 2) LMB & RMB over the 3D client world reach UserInputService in native touch mode.
        let world_pos = egui::pos2(500.0, 300.0);
        run_frame(
            &mut game,
            vec![
                egui::Event::PointerMoved(world_pos),
                egui::Event::PointerButton {
                    pos: world_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
        );
        run_frame(
            &mut game,
            vec![
                egui::Event::PointerMoved(world_pos),
                egui::Event::PointerButton {
                    pos: world_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        run_frame(
            &mut game,
            vec![
                egui::Event::PointerMoved(world_pos),
                egui::Event::PointerButton {
                    pos: world_pos,
                    button: egui::PointerButton::Secondary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
        );
        run_frame(
            &mut game,
            vec![
                egui::Event::PointerMoved(world_pos),
                egui::Event::PointerButton {
                    pos: world_pos,
                    button: egui::PointerButton::Secondary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );

        // 3) Simultaneous direct screen touch + genuine virtual mouse click over world.
        let touch_pos = egui::pos2(100.0, 400.0);
        let mk_touch = |phase: egui::TouchPhase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(99),
            phase,
            pos: touch_pos,
            force: Some(1.0),
        };
        run_frame(&mut game, vec![mk_touch(egui::TouchPhase::Start)]);
        rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
        rustudio_engine::mouse_lock::push_virtual_mouse_frame_button(world_pos, 1, true);
        run_frame(
            &mut game,
            vec![
                mk_touch(egui::TouchPhase::Move),
                egui::Event::PointerMoved(world_pos),
                egui::Event::PointerButton {
                    pos: world_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
        );
        rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
        rustudio_engine::mouse_lock::push_virtual_mouse_frame_button(world_pos, 1, false);
        run_frame(
            &mut game,
            vec![
                mk_touch(egui::TouchPhase::Move),
                egui::Event::PointerMoved(world_pos),
                egui::Event::PointerButton {
                    pos: world_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
        run_frame(&mut game, vec![mk_touch(egui::TouchPhase::End)]);
        run_frame(&mut game, vec![]);

        let err = game
            .run_luau(
                rustudio_engine::runtime::Side::Client,
                r#"error("OUT[" .. table.concat(_G.vm_log or {}, "|") .. "]", 0)"#,
            )
            .unwrap_or_default();
        let at = err.find("OUT[").unwrap_or_else(|| panic!("unexpected eval: {err}"));
        let rest = &err[at + 4..];
        let log = &rest[..rest.rfind(']').unwrap()];
        let entries: Vec<&str> = log.split('|').filter(|s| !s.is_empty()).collect();
        assert!(
            entries.contains(&"btn_click"),
            "virtual mouse must click client TextButton in touch mode; got {entries:?}"
        );
        assert!(
            entries.contains(&"MouseButton1:begin:false") && entries.contains(&"MouseButton1:end:false"),
            "virtual mouse LMB must reach client UIS; got {entries:?}"
        );
        assert!(
            entries.contains(&"MouseButton2:begin:false") && entries.contains(&"MouseButton2:end:false"),
            "virtual mouse RMB must reach client UIS; got {entries:?}"
        );
        let lmb_begins = entries.iter().filter(|&&e| e == "MouseButton1:begin:false").count();
        assert_eq!(
            lmb_begins, 2,
            "expected both solo virtual-mouse LMB and simultaneous-touch virtual-mouse LMB (got {entries:?})"
        );

        game.stop_play(&mut ());
    }

    #[test]
    fn fire_gui_events_skips_stale_mouse_enter_on_hidden_ancestor() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;
        use rustudio_core::log::Level;
        use rustudio_engine::gui::{GuiArg, GuiEvent};
        use rustudio_engine::runtime::{RunMode, Runtime, Side, World, security};

        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let cg = d.find_child(root, "CoreGui").unwrap_or_else(|| {
            d.dom.insert(root, InstanceBuilder::new("CoreGui").with_name("CoreGui"))
        });
        let sg = d.dom.insert(cg, InstanceBuilder::new("ScreenGui").with_name("RobloxGui"));
        let shield = d.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("SettingsShield")
                .with_property("Visible", false),
        );
        let row = d.dom.insert(shield, InstanceBuilder::new("ImageButton").with_name("PerfRow"));
        let gs = d.find_child(root, "GuiService").unwrap_or_else(|| {
            d.dom.insert(root, InstanceBuilder::new("GuiService").with_name("GuiService"))
        });
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let script = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("Test").with_property(
                "Source",
                r#"
                local row = game:GetService("CoreGui").RobloxGui.SettingsShield.PerfRow
                row:SetAttribute("Enters", 0)
                row:SetAttribute("Leaves", 0)
                row.MouseEnter:Connect(function()
                    row:SetAttribute("Enters", (row:GetAttribute("Enters") or 0) + 1)
                end)
                row.MouseLeave:Connect(function()
                    row:SetAttribute("Leaves", (row:GetAttribute("Leaves") or 0) + 1)
                end)
                "#
                .to_string(),
            ),
        );

        let rt = Runtime::new().unwrap();
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.run_script_as(script, security::CORE);
        rt.dispatch();

        fire_gui_events(
            &rt,
            vec![
                GuiEvent::Fire(row, "MouseEnter", vec![GuiArg::Num(10.0), GuiArg::Num(10.0)]),
                GuiEvent::Fire(row, "MouseLeave", vec![GuiArg::Num(10.0), GuiArg::Num(10.0)]),
                GuiEvent::SelectCore(Some(row)),
            ],
            Some(gs),
        );

        let (enters, leaves, sel_nil): (i64, i64, bool) = security::with_main_identity(
            &rt.lua,
            security::CORE,
            || {
                rt.lua
                    .load(
                        r#"
                        local row = game:GetService("CoreGui").RobloxGui.SettingsShield.PerfRow
                        return row:GetAttribute("Enters") or 0,
                               row:GetAttribute("Leaves") or 0,
                               game:GetService("GuiService").SelectedCoreObject == nil
                        "#,
                    )
                    .eval()
            },
        )
        .unwrap();
        let w = rt.leave();
        assert!(w.output.iter().all(|(l, _)| *l != Level::Error), "{:?}", w.output);
        assert_eq!(enters, 0, "stale MouseEnter must not fire on hidden ancestor");
        assert_eq!(leaves, 1, "MouseLeave must still fire for cleanup");
        assert!(sel_nil, "stale SelectCore must not select hidden CoreGui object");
    }
}
