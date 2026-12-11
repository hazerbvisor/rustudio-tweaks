//! Lightweight WASM shims for native-only `rustudio-player` subsystems
//! (Roblox account OAuth, edit audio preview, play worker thread, CLI harness)
//! plus the browser Gamepad API (`navigator.getGamepads()`) implementation of
//! `gamepad`. Real Luau 745 Play Mode (`play.rs`, `play_game.rs`) runs directly
//! on the main thread on `wasm32`.

use crate::game::Game;

pub mod asset_report {}

/// Browser Gamepad API (`navigator.getGamepads()`) backend for Play mode on `wasm32`.
/// Matches native `gamepad.rs` (`Input`, `Frame`, `Gamepads`, 8 slots, `reserve`,
/// Roblox `Enum.KeyCode` button names, +Y up sticks, and disconnect / `!active` cleanup).
pub mod gamepad {
    use glam::{Vec2, Vec3};

    /// Radial deadzone applied to browser stick axes to eliminate resting drift.
    pub const STICK_DEADZONE: f32 = 0.12;
    /// Deadzone applied to analog triggers (`ButtonL2` / `ButtonR2`).
    pub const TRIGGER_DEADZONE: f32 = 0.05;
    /// Minimum analog value treated as pressed for digital buttons when `pressed == false`.
    const DIGITAL_BUTTON_THRESHOLD: f32 = 0.5;
    const STICK_EPSILON: f32 = 0.002;
    const TRIGGER_EPSILON: f32 = 0.002;

    /// W3C Standard Gamepad digital button index -> Roblox `Enum.KeyCode` name.
    /// Indices 6 and 7 (`ButtonL2`, `ButtonR2`) are handled in `TRIGGERS` for analog Z;
    /// index 16 (Home/Guide) is ignored to match native `gamepad.rs`.
    const DIGITAL_BUTTONS: [(usize, &str); 14] = [
        (0, "ButtonA"),
        (1, "ButtonB"),
        (2, "ButtonX"),
        (3, "ButtonY"),
        (4, "ButtonL1"),
        (5, "ButtonR1"),
        (8, "ButtonSelect"),
        (9, "ButtonStart"),
        (10, "ButtonL3"),
        (11, "ButtonR3"),
        (12, "DPadUp"),
        (13, "DPadDown"),
        (14, "DPadLeft"),
        (15, "DPadRight"),
    ];

    /// W3C Standard Gamepad analog trigger indices -> Roblox `Enum.KeyCode` names.
    const TRIGGERS: [(usize, &str); 2] = [(6, "ButtonL2"), (7, "ButtonR2")];

    /// W3C Standard Gamepad stick axes: `(KeyCode, x_axis_index, y_axis_index)`.
    /// W3C Y axes are -1 up / +1 down; inverted to Roblox's +1 up / -1 down.
    const STICKS: [(&str, usize, usize); 2] = [
        ("Thumbstick1", 0, 1),
        ("Thumbstick2", 2, 3),
    ];

    /// Pure platform-independent snapshot of one browser `GamepadButton`.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct ButtonSnapshot {
        pub pressed: bool,
        pub value: f32,
    }

    /// Pure platform-independent snapshot of one browser `Gamepad`.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct GamepadSnapshot {
        pub index: u32,
        pub connected: bool,
        pub standard_mapping: bool,
        pub buttons: Vec<ButtonSnapshot>,
        pub axes: Vec<f32>,
    }

    #[cfg(target_arch = "wasm32")]
    impl GamepadSnapshot {
        fn from_engine(raw: rustudio_engine::audio::wasm_gamepad::GamepadSnapshot) -> Self {
            Self {
                index: raw.index,
                connected: raw.connected,
                standard_mapping: raw.standard_mapping,
                buttons: raw
                    .buttons
                    .into_iter()
                    .map(|b| ButtonSnapshot { pressed: b.pressed, value: b.value })
                    .collect(),
                axes: raw.axes,
            }
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct Input {
        pub slot: usize,
        pub key: &'static str,
        pub state: &'static str,
        /// InputObject.Position: a stick's (x, y, 0); an analog trigger's (0, 0, z);
        /// 0 for digital host buttons.
        pub position: Vec3,
        pub delta: Vec2,
    }

    #[derive(Default)]
    pub struct Frame {
        pub connected: u8,
        pub devices: [Option<rustudio_engine::runtime::ext::GamepadDevice>; 8],
        pub added: u8,
        pub removed: u8,
        /// A host pad left this slot for the simulated pad: its
        /// GamepadDisconnected comes before the simulated pad's GamepadConnected.
        pub vacated: u8,
        pub inputs: Vec<Input>,
    }

    #[derive(Clone, Copy, Default)]
    struct State {
        buttons: u32,
        trigger_down: [bool; 2],
        triggers: [f32; 2],
        sticks: [Vec2; 2],
    }

    #[derive(Default)]
    pub struct Gamepads {
        slots: [Option<(u32, State)>; 8],
        /// The slot a simulated device's own pad holds (Device Simulator):
        /// never handed to a host pad.
        reserved: Option<usize>,
        /// A host pad moved out of Gamepad1 for the simulated pad: (from, to),
        /// reported by the next poll as a disconnect and a connect.
        moved: Option<(usize, usize)>,
    }

    /// Converts raw W3C stick axes `(x, raw_y)` into Roblox stick coordinates
    /// (`+X` right, `+Y` up) with a rescaled radial deadzone.
    pub fn apply_stick_deadzone(raw_x: f32, raw_y: f32) -> Vec2 {
        let x = if raw_x.is_finite() { raw_x.clamp(-1.0, 1.0) } else { 0.0 };
        // W3C Gamepad API uses -1.0 up / +1.0 down; Roblox uses +1.0 up / -1.0 down.
        let y = if raw_y.is_finite() { (-raw_y).clamp(-1.0, 1.0) } else { 0.0 };
        let v = Vec2::new(x, y);
        let len = v.length();
        if len <= STICK_DEADZONE {
            return Vec2::ZERO;
        }
        let scaled = ((len - STICK_DEADZONE) / (1.0 - STICK_DEADZONE)).clamp(0.0, 1.0);
        let out = (v / len) * scaled;
        Vec2::new(
            if out.x == 0.0 { 0.0 } else { out.x },
            if out.y == 0.0 { 0.0 } else { out.y },
        )
    }

    /// Converts a raw W3C analog trigger button into `(down, z)` in `0.0..=1.0`.
    pub fn apply_trigger_deadzone(pressed: bool, raw_value: f32) -> (bool, f32) {
        let val = if raw_value.is_finite() { raw_value.clamp(0.0, 1.0) } else { 0.0 };
        if val > TRIGGER_DEADZONE {
            let scaled = ((val - TRIGGER_DEADZONE) / (1.0 - TRIGGER_DEADZONE)).clamp(0.0, 1.0);
            (true, scaled)
        } else if pressed {
            (true, 1.0)
        } else {
            (false, 0.0)
        }
    }

    impl Gamepads {
        pub fn new() -> Self {
            Self::default()
        }

        /// Holds (or frees) Gamepad1 for a simulated pad (Device Simulator or
        /// virtual controller), vacating any host pad in Gamepad1 to the first
        /// free slot, matching native `gamepad.rs`.
        pub fn reserve(&mut self, on: bool) -> Option<usize> {
            if !on {
                self.reserved = None;
            } else if self.reserved.is_none() {
                if let Some(to) = vacate_first(&mut self.slots) {
                    self.moved = Some((0, to));
                }
                self.reserved = self.slots[0].is_none().then_some(0);
            }
            self.reserved
        }

        pub fn poll(&mut self, active: bool) -> Frame {
            #[cfg(target_arch = "wasm32")]
            let snapshots: Vec<GamepadSnapshot> =
                rustudio_engine::audio::wasm_gamepad::poll_gamepads()
                    .into_iter()
                    .map(GamepadSnapshot::from_engine)
                    .collect();
            #[cfg(not(target_arch = "wasm32"))]
            let snapshots: Vec<GamepadSnapshot> = Vec::new();
            self.poll_snapshots(&snapshots, active)
        }

        /// Pure snapshot-to-`Frame` step: maps browser gamepad snapshots into
        /// stable Roblox slots (`Gamepad1..Gamepad8`), button edges, analog
        /// triggers, deadzoned sticks, and disconnect / `!active` cleanup.
        pub fn poll_snapshots(&mut self, snapshots: &[GamepadSnapshot], active: bool) -> Frame {
            let mut frame = Frame::default();
            if let Some((from, to)) = self.moved.take() {
                frame.vacated |= 1 << from;
                frame.added |= 1 << to;
            }

            for (slot, entry) in self.slots.iter_mut().enumerate() {
                if let Some((id, state)) = entry {
                    let found = snapshots.iter().find(|s| s.connected && s.index == *id);
                    let next = match found {
                        Some(snap) if active => State::from_snapshot(snap),
                        _ => State::default(),
                    };
                    state.update(next, slot, &mut frame.inputs);
                    if found.is_none() {
                        *entry = None;
                        frame.removed |= 1 << slot;
                    }
                }
            }

            for snap in snapshots {
                if !snap.connected {
                    continue;
                }
                if self.slots.iter().flatten().any(|(existing, _)| *existing == snap.index) {
                    continue;
                }
                let Some(slot) = free_slot(&self.slots, self.reserved) else {
                    break;
                };
                let mut state = State::default();
                if active {
                    state.update(State::from_snapshot(snap), slot, &mut frame.inputs);
                }
                self.slots[slot] = Some((snap.index, state));
                frame.added |= 1 << slot;
            }

            frame.connected = self.connected();
            for slot in 0..8 {
                if self.slots[slot].is_some() || self.reserved == Some(slot) {
                    frame.devices[slot] = Some(rustudio_engine::runtime::ext::GamepadDevice::standard());
                }
            }
            frame
        }

        fn connected(&self) -> u8 {
            self.slots.iter().enumerate().fold(0, |mask, (slot, entry)| {
                mask | (u8::from(entry.is_some() || self.reserved == Some(slot)) << slot)
            })
        }
    }

    /// Moves whatever holds Gamepad1 to the first free slot; returns where it
    /// went (`None`: Gamepad1 was free, or all eight slots are full).
    fn vacate_first<T>(slots: &mut [Option<T>; 8]) -> Option<usize> {
        slots[0].as_ref()?;
        let to = slots.iter().skip(1).position(Option::is_none)? + 1;
        slots[to] = slots[0].take();
        Some(to)
    }

    /// The first slot a newly plugged-in host pad takes: never the simulated pad's.
    fn free_slot<T>(slots: &[Option<T>; 8], reserved: Option<usize>) -> Option<usize> {
        slots.iter().enumerate().position(|(i, s)| s.is_none() && reserved != Some(i))
    }

    impl State {
        fn from_snapshot(snap: &GamepadSnapshot) -> Self {
            let mut result = Self::default();
            for (bit_idx, (btn_idx, _)) in DIGITAL_BUTTONS.into_iter().enumerate() {
                let down = snap
                    .buttons
                    .get(btn_idx)
                    .is_some_and(|b| b.pressed || b.value >= DIGITAL_BUTTON_THRESHOLD);
                result.buttons |= u32::from(down) << bit_idx;
            }
            for (i, (btn_idx, _)) in TRIGGERS.into_iter().enumerate() {
                let (down, z) = snap
                    .buttons
                    .get(btn_idx)
                    .map(|b| apply_trigger_deadzone(b.pressed, b.value))
                    .unwrap_or((false, 0.0));
                result.trigger_down[i] = down;
                result.triggers[i] = z;
            }
            result.sticks = STICKS.map(|(_, xi, yi)| {
                let x = snap.axes.get(xi).copied().unwrap_or(0.0);
                let y = snap.axes.get(yi).copied().unwrap_or(0.0);
                apply_stick_deadzone(x, y)
            });
            result
        }

        fn update(&mut self, next: Self, slot: usize, inputs: &mut Vec<Input>) {
            for (bit_idx, (_, key)) in DIGITAL_BUTTONS.into_iter().enumerate() {
                let bit = 1u32 << bit_idx;
                if (self.buttons ^ next.buttons) & bit != 0 {
                    let pressed = next.buttons & bit != 0;
                    inputs.push(Input {
                        slot,
                        key,
                        state: if pressed { "Begin" } else { "End" },
                        position: Vec3::ZERO,
                        delta: Vec2::ZERO,
                    });
                }
            }
            self.buttons = next.buttons;

            for (index, (_, key)) in TRIGGERS.into_iter().enumerate() {
                let prev_down = self.trigger_down[index];
                let next_down = next.trigger_down[index];
                let prev_z = self.triggers[index];
                let next_z = next.triggers[index];
                let z_changed = (next_z - prev_z).abs() > TRIGGER_EPSILON
                    || (next_z == 0.0 && prev_z != 0.0)
                    || (next_z == 1.0 && prev_z != 1.0)
                    || prev_down != next_down;
                if z_changed {
                    inputs.push(Input {
                        slot,
                        key,
                        state: "Change",
                        position: Vec3::new(0.0, 0.0, next_z),
                        delta: Vec2::ZERO,
                    });
                    self.triggers[index] = next_z;
                }
                if next_down != prev_down {
                    inputs.push(Input {
                        slot,
                        key,
                        state: if next_down { "Begin" } else { "End" },
                        position: Vec3::new(0.0, 0.0, next_z),
                        delta: Vec2::ZERO,
                    });
                    self.trigger_down[index] = next_down;
                }
            }

            for (index, (key, _, _)) in STICKS.into_iter().enumerate() {
                let prev = self.sticks[index];
                let position = next.sticks[index];
                let delta = position - prev;
                let moved = delta.length() > STICK_EPSILON
                    || (position == Vec2::ZERO && prev != Vec2::ZERO);
                if moved {
                    inputs.push(Input {
                        slot,
                        key,
                        state: "Change",
                        position: position.extend(0.0),
                        delta,
                    });
                    self.sticks[index] = position;
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn standard_pad(index: u32) -> GamepadSnapshot {
            GamepadSnapshot {
                index,
                connected: true,
                standard_mapping: true,
                buttons: vec![ButtonSnapshot::default(); 17],
                axes: vec![0.0; 4],
            }
        }

        #[test]
        fn all_standard_digital_buttons_map_edges_and_ignore_guide() {
            let mut pads = Gamepads::new();
            let mut snap = standard_pad(0);
            // Initial connect with nothing pressed.
            let f0 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!((f0.connected, f0.added, f0.removed), (0b1, 0b1, 0));
            assert!(f0.inputs.is_empty());

            // Press every digital button + button 16 (Guide).
            let expected = [
                (0, "ButtonA"),
                (1, "ButtonB"),
                (2, "ButtonX"),
                (3, "ButtonY"),
                (4, "ButtonL1"),
                (5, "ButtonR1"),
                (8, "ButtonSelect"),
                (9, "ButtonStart"),
                (10, "ButtonL3"),
                (11, "ButtonR3"),
                (12, "DPadUp"),
                (13, "DPadDown"),
                (14, "DPadLeft"),
                (15, "DPadRight"),
            ];
            for &(idx, _) in &expected {
                snap.buttons[idx] = ButtonSnapshot { pressed: true, value: 1.0 };
            }
            snap.buttons[16] = ButtonSnapshot { pressed: true, value: 1.0 };

            let f1 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!(f1.inputs.len(), expected.len());
            for (ev, &(_, key)) in f1.inputs.iter().zip(&expected) {
                assert_eq!((ev.slot, ev.key, ev.state, ev.position), (0, key, "Begin", Vec3::ZERO));
            }

            // Holding produces no duplicate Begin events.
            let f2 = pads.poll_snapshots(&[snap.clone()], true);
            assert!(f2.inputs.is_empty());

            // Release all produces End events.
            let released = standard_pad(0);
            let f3 = pads.poll_snapshots(&[released], true);
            assert_eq!(f3.inputs.len(), expected.len());
            for (ev, &(_, key)) in f3.inputs.iter().zip(&expected) {
                assert_eq!((ev.slot, ev.key, ev.state, ev.position), (0, key, "End", Vec3::ZERO));
            }
        }

        #[test]
        fn analog_triggers_emit_z_change_begin_and_end_with_deadzone() {
            let mut pads = Gamepads::new();
            let mut snap = standard_pad(0);
            let _ = pads.poll_snapshots(&[snap.clone()], true);

            // Below deadzone: ignored.
            snap.buttons[6] = ButtonSnapshot { pressed: false, value: 0.03 };
            assert!(pads.poll_snapshots(&[snap.clone()], true).inputs.is_empty());

            // Half pull on L2 -> Change + Begin with Z > 0.
            snap.buttons[6] = ButtonSnapshot { pressed: true, value: 0.525 };
            let f1 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!(f1.inputs.len(), 2);
            assert_eq!((f1.inputs[0].key, f1.inputs[0].state), ("ButtonL2", "Change"));
            assert_eq!((f1.inputs[1].key, f1.inputs[1].state), ("ButtonL2", "Begin"));
            assert!((f1.inputs[0].position.z - 0.5).abs() < 1e-4);
            assert!((f1.inputs[1].position.z - 0.5).abs() < 1e-4);

            // Deeper pull -> Change only, no duplicate Begin.
            snap.buttons[6] = ButtonSnapshot { pressed: true, value: 1.0 };
            let f2 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!(f2.inputs.len(), 1);
            assert_eq!((f2.inputs[0].key, f2.inputs[0].state), ("ButtonL2", "Change"));
            assert!((f2.inputs[0].position.z - 1.0).abs() < 1e-4);

            // Digital-only R2 (`pressed = true, value = 0.0`) -> Z = 1.0.
            snap.buttons[7] = ButtonSnapshot { pressed: true, value: 0.0 };
            let f3 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!(f3.inputs.len(), 2);
            assert_eq!((f3.inputs[0].key, f3.inputs[0].state, f3.inputs[0].position), ("ButtonR2", "Change", Vec3::Z));
            assert_eq!((f3.inputs[1].key, f3.inputs[1].state, f3.inputs[1].position), ("ButtonR2", "Begin", Vec3::Z));

            // Release both -> Change(0) + End(0) each.
            let f4 = pads.poll_snapshots(&[standard_pad(0)], true);
            assert_eq!(f4.inputs.len(), 4);
            assert_eq!((f4.inputs[0].key, f4.inputs[0].state, f4.inputs[0].position), ("ButtonL2", "Change", Vec3::ZERO));
            assert_eq!((f4.inputs[1].key, f4.inputs[1].state, f4.inputs[1].position), ("ButtonL2", "End", Vec3::ZERO));
            assert_eq!((f4.inputs[2].key, f4.inputs[2].state, f4.inputs[2].position), ("ButtonR2", "Change", Vec3::ZERO));
            assert_eq!((f4.inputs[3].key, f4.inputs[3].state, f4.inputs[3].position), ("ButtonR2", "End", Vec3::ZERO));
        }

        #[test]
        fn sticks_apply_deadzone_and_invert_w3c_y_to_roblox_plus_y_up() {
            let mut pads = Gamepads::new();
            let mut snap = standard_pad(0);
            let _ = pads.poll_snapshots(&[snap.clone()], true);

            // Within radial deadzone -> ignored.
            snap.axes = vec![0.07, -0.07, -0.05, 0.08];
            assert!(pads.poll_snapshots(&[snap.clone()], true).inputs.is_empty());

            // W3C left stick UP is axes[1] = -1.0 -> Roblox Thumbstick1 (0, +1, 0).
            // W3C right stick DOWN-RIGHT is axes[2] = 1.0, axes[3] = 0.0 -> (1, 0, 0).
            snap.axes = vec![0.0, -1.0, 1.0, 0.0];
            let f1 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!(f1.inputs.len(), 2);
            assert_eq!(f1.inputs[0].key, "Thumbstick1");
            assert_eq!(f1.inputs[0].state, "Change");
            assert!((f1.inputs[0].position - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-5);
            assert!((f1.inputs[0].delta - Vec2::new(0.0, 1.0)).length() < 1e-5);
            assert_eq!(f1.inputs[1].key, "Thumbstick2");
            assert!((f1.inputs[1].position - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-5);

            // W3C left stick DOWN is axes[1] = +1.0 -> Roblox (0, -1, 0), delta = (0, -2).
            snap.axes = vec![0.0, 1.0, 1.0, 0.0];
            let f2 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!(f2.inputs.len(), 1);
            assert_eq!(f2.inputs[0].key, "Thumbstick1");
            assert!((f2.inputs[0].position - Vec3::new(0.0, -1.0, 0.0)).length() < 1e-5);
            assert!((f2.inputs[0].delta - Vec2::new(0.0, -2.0)).length() < 1e-5);

            // Return to center (inside deadzone) -> emits centering Change to ZERO.
            snap.axes = vec![0.02, -0.01, 0.0, 0.0];
            let f3 = pads.poll_snapshots(&[snap], true);
            assert_eq!(f3.inputs.len(), 2);
            assert_eq!(f3.inputs[0].position, Vec3::ZERO);
            assert_eq!(f3.inputs[1].position, Vec3::ZERO);

            // NaN/infinite axes safely clamp to ZERO.
            assert_eq!(apply_stick_deadzone(f32::NAN, f32::INFINITY), Vec2::ZERO);
        }

        #[test]
        fn disconnect_and_inactive_release_held_inputs_cleanly() {
            let mut pads = Gamepads::new();
            let mut snap = standard_pad(0);
            snap.buttons[0] = ButtonSnapshot { pressed: true, value: 1.0 }; // ButtonA
            snap.buttons[7] = ButtonSnapshot { pressed: true, value: 1.0 }; // ButtonR2
            snap.axes = vec![0.0, -1.0, 0.0, 0.0]; // Thumbstick1 up

            let f0 = pads.poll_snapshots(&[snap.clone()], true);
            assert_eq!((f0.connected, f0.added, f0.removed), (0b1, 0b1, 0));
            assert_eq!(f0.inputs.len(), 4); // A Begin, R2 Change+Begin, Thumbstick1 Change

            // Window unfocused (`active = false`): stays connected, releases all inputs.
            let f1 = pads.poll_snapshots(&[snap.clone()], false);
            assert_eq!((f1.connected, f1.added, f1.removed), (0b1, 0, 0));
            assert!(f1.inputs.iter().any(|i| i.key == "ButtonA" && i.state == "End"));
            assert!(f1.inputs.iter().any(|i| i.key == "ButtonR2" && i.state == "End" && i.position == Vec3::ZERO));
            assert!(f1.inputs.iter().any(|i| i.key == "Thumbstick1" && i.state == "Change" && i.position == Vec3::ZERO));

            // Focus regained while still held -> re-engages.
            let f2 = pads.poll_snapshots(&[snap], true);
            assert_eq!(f2.inputs.len(), 4);

            // Controller disconnects -> releases all held inputs AND removes slot.
            let f3 = pads.poll_snapshots(&[], true);
            assert_eq!((f3.connected, f3.added, f3.removed), (0, 0, 0b1));
            assert!(f3.inputs.iter().any(|i| i.key == "ButtonA" && i.state == "End"));
            assert!(f3.inputs.iter().any(|i| i.key == "ButtonR2" && i.state == "End" && i.position == Vec3::ZERO));
            assert!(f3.inputs.iter().any(|i| i.key == "Thumbstick1" && i.state == "Change" && i.position == Vec3::ZERO));
        }

        #[test]
        fn reserve_vacates_gamepad1_and_caps_at_eight_slots() {
            let mut pads = Gamepads::new();
            let p0 = standard_pad(0);
            let f0 = pads.poll_snapshots(&[p0.clone()], true);
            assert_eq!((f0.connected, f0.added), (0b1, 0b1));

            // Reserving Gamepad1 vacates host pad from slot 0 to slot 1.
            assert_eq!(pads.reserve(true), Some(0));
            let f1 = pads.poll_snapshots(&[p0.clone()], true);
            assert_eq!((f1.connected, f1.vacated, f1.added, f1.removed), (0b11, 0b1, 0b10, 0));

            // Releasing reserve leaves only the host pad at slot 1.
            assert_eq!(pads.reserve(false), None);
            let f2 = pads.poll_snapshots(&[p0], true);
            assert_eq!(f2.connected, 0b10);

            // Plugging in 9 controllers fills at most 8 slots.
            let many: Vec<GamepadSnapshot> = (0..9).map(standard_pad).collect();
            let f3 = pads.poll_snapshots(&many, true);
            assert_eq!(f3.connected, 0xFF);
        }
    }
}

pub mod offscreen {}

pub mod play_teleport {
    pub struct TeleportJob;
    pub struct Teleport {
        pub doc: rustudio_core::doc::Document,
        pub place_id: u64,
        pub universe_id: u64,
        pub arrival: rustudio_engine::play_teleport::Arrival,
    }
}

pub mod play_worker {
    use rbx_dom_weak::types::Ref;
    use crate::game::Game;

    pub struct ThreadedPlay;
    pub struct PendingPlayStart;

    #[derive(Default)]
    pub(crate) struct PlayView {
        pub(crate) has_character: bool,
        pub(crate) skip: rustc_hash::FxHashSet<Ref>,
        pub(crate) chat_on: bool,
        pub(crate) topbar_inset: Option<rustudio_engine::ltypes::LRect>,
        pub(crate) backpack_on: bool,
        pub(crate) emotes_on: bool,
        pub(crate) hotbar: Vec<(String, String, bool)>,
        pub(crate) status: String,
        pub(crate) settings: Option<crate::play::game::game_menu::MenuSettings>,
    }

    impl Game {
        pub fn use_gameplay_worker(&self) -> bool {
            false
        }
        pub fn has_play_worker(&self) -> bool {
            false
        }
        pub fn is_play_starting(&self) -> bool {
            false
        }
        pub fn cancel_play_start(&mut self) {}
        pub fn poll_play_start(&mut self, _host: &mut dyn crate::game::GameHost) -> bool {
            false
        }
        pub fn start_play_threaded_async(
            &mut self,
            mode: rustudio_engine::runtime::RunMode,
            host: &mut dyn crate::game::GameHost,
            clear: bool,
            live_ids: Option<(u64, u64)>,
        ) {
            self.start_play(mode, host, clear, live_ids);
        }
        pub fn start_play_multi_threaded_async(
            &mut self,
            client_count: usize,
            host: &mut dyn crate::game::GameHost,
            clear: bool,
            live_ids: Option<(u64, u64)>,
        ) {
            self.start_play_multi(client_count, host, clear, live_ids);
        }
        pub(crate) fn on_play_worker<R: Send + 'static>(
            &mut self,
            _f: impl FnOnce(&mut Game) -> R + Send + 'static,
        ) -> Option<R> {
            None
        }
        pub(crate) fn begin_close_worker(&mut self) {}
        pub(crate) fn stop_play_worker(&mut self) {}
        pub(crate) fn show_worker_target(
            &mut self,
            _side: rustudio_engine::runtime::Side,
            _client_idx: usize,
            _host: &mut dyn crate::game::GameHost,
        ) {
        }
        pub(crate) fn add_worker_client(&mut self, _host: &mut dyn crate::game::GameHost) -> Option<usize> {
            None
        }
        pub(crate) fn remove_worker_client(&mut self, _idx: usize, _host: &mut dyn crate::game::GameHost) -> bool {
            false
        }
        pub(crate) fn threaded_step(
            &mut self,
            _keyboard: crate::play::PlayKeyboard,
            _dt: f32,
            _host: &mut dyn crate::game::GameHost,
        ) {
        }
        pub(crate) fn threaded_luau(
            &mut self,
            _side: rustudio_engine::runtime::Side,
            _code: &str,
            _identity: u8,
        ) -> Option<String> {
            None
        }
        pub(crate) fn threaded_luau_client(
            &mut self,
            _client_idx: usize,
            _code: &str,
            _identity: u8,
        ) -> Option<String> {
            None
        }
        pub(crate) fn threaded_status(&self) -> Option<String> {
            self.play.as_ref()?.presentation.as_ref().map(|view| view.status.clone())
        }
        pub(crate) fn play_worker_step(
            &mut self,
            _ctx: &egui::Context,
            _dt: f32,
            _host: &mut dyn crate::game::GameHost,
            _no_ui: bool,
            _shift: bool,
        ) {
        }
        pub(crate) fn play_worker_step_hidden(
            &mut self,
            _dt: f32,
            _host: &mut dyn crate::game::GameHost,
            _no_ui: bool,
        ) {
        }
        pub(crate) fn play_worker_sync_ui(&mut self) {}
        pub(crate) fn play_worker_toggle_pause(&mut self) {}
        pub(crate) fn play_worker_show_side(
            &mut self,
            _side: rustudio_engine::runtime::Side,
            _host: &mut dyn crate::game::GameHost,
        ) {
        }
    }
}

pub mod player_app {}

pub mod run_harness {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicI32;

    pub static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

    pub fn frame_grid(dt: f32) -> f32 {
        dt
    }

    pub fn save_png(_image: &egui::ColorImage, _path: &std::path::Path) -> Result<(), String> {
        Err("save_png is not supported on wasm32".into())
    }

    #[derive(Debug, Clone)]
    pub enum HarnessAction {
        UiAction(String),
        PointerAt(f32, f32),
        Shift(bool),
    }

    #[derive(Default)]
    pub struct HarnessInput {
        pub actions: Vec<(f32, HarnessAction)>,
        pub pointer: Option<(f32, f32)>,
        pub shift: bool,
    }

    pub struct BenchCfg {
        pub play: bool,
    }

    pub struct RunHarness {
        pub shot_after: Option<f32>,
        pub log_out: Option<PathBuf>,
        pub input: HarnessInput,
        pub started: rustudio_core::time::Instant,
        pub held: f32,
        pub screenshot: Option<PathBuf>,
        pub screenshot_requested: bool,
        pub start_play: bool,
        pub camera: Option<[f32; 5]>,
        pub shots: Vec<f32>,
        pub shot_next: usize,
        pub shot_lines: Vec<String>,
        pub from_play: bool,
        pub play_started: Option<rustudio_core::time::Instant>,
        pub play_game_time: Option<f32>,
        pub frame_ms: Vec<f32>,
        pub last_frame: Option<rustudio_core::time::Instant>,
        pub no_ui: bool,
        pub no_render: bool,
        pub show_core_gui: bool,
        pub show_core_gui_explicit: bool,
        pub end_after: Option<f32>,
        pub fail_on_error: bool,
        pub result: Option<PathBuf>,
        pub end_value: Option<String>,
        pub run_frames: Vec<f32>,
        pub run_last: Option<rustudio_core::time::Instant>,
        pub run_playing: bool,
        pub finished: bool,
        pub bench: Option<BenchCfg>,
        pub profile: Option<PathBuf>,
    }

    impl RunHarness {
        pub fn unheld_now(&self) -> f32 {
            rustudio_core::sim_clock::since(self.started).as_secs_f32()
        }

        pub fn bench_frame(&mut self, _game: &mut crate::game::Game, _ctx: &egui::Context, _work_ms: f32, _dt: f32) -> bool {
            false
        }
    }

    impl Default for RunHarness {
        fn default() -> Self {
            Self {
                shot_after: None,
                log_out: None,
                input: HarnessInput::default(),
                started: rustudio_core::sim_clock::now(),
                held: 0.0,
                screenshot: None,
                screenshot_requested: false,
                start_play: false,
                camera: None,
                shots: Vec::new(),
                shot_next: 0,
                shot_lines: Vec::new(),
                from_play: false,
                play_started: None,
                play_game_time: None,
                frame_ms: Vec::new(),
                last_frame: None,
                no_ui: false,
                no_render: false,
                show_core_gui: true,
                show_core_gui_explicit: false,
                end_after: None,
                fail_on_error: false,
                result: None,
                end_value: None,
                run_frames: Vec::new(),
                run_last: None,
                run_playing: false,
                finished: false,
                bench: None,
                profile: None,
            }
        }
    }
}
