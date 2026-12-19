//! A stream-local mouse driven by one controller. Pads only report changes,
//! so integrate the current stick velocities until they return to rest.
use std::time::{Duration, Instant};

use hestia_core::stream::InputEvent;
use hestia_core::stream::input::{GamepadState, MouseButton, buttons};

pub(crate) const INTERVAL: Duration = Duration::from_millis(12);

#[derive(Default)]
pub(crate) struct ControllerMouse {
    owner: Option<u8>,
    buttons: u32,
    velocity: [f32; 4],
    remainder: [f32; 4],
    last: Option<Instant>,
    pending: bool,
}

// A small radial dead zone also protects pads with no calibrated dead zone.
// Quadratic response gives fine control near the centre and caps diagonals.
fn velocity((x, y): (i16, i16), speed: f32) -> (f32, f32) {
    let (x, y) = (f32::from(x), f32::from(y));
    let radius = x.hypot(y);
    let full = f32::from(i16::MAX);
    let edge = full * 0.12;
    if radius <= edge {
        return (0.0, 0.0);
    }
    let amount = ((radius - edge) / (full - edge)).min(1.0);
    let scale = speed * amount * amount / radius;
    (x * scale, y * scale)
}

impl ControllerMouse {
    fn buttons(&mut self, down: u32, mut send: impl FnMut(InputEvent)) {
        for (bit, button) in [(buttons::A, MouseButton::Left), (buttons::B, MouseButton::Right)] {
            if (self.buttons ^ down) & bit != 0 {
                send(InputEvent::MouseButton {
                    button,
                    pressed: down & bit != 0,
                });
            }
        }
        self.buttons = down;
    }

    pub fn pause(&mut self, send: impl FnMut(InputEvent)) {
        self.buttons(0, send);
        self.last = None;
        self.remainder = [0.0; 4];
    }

    pub fn toggle(&mut self, state: GamepadState, mut send: impl FnMut(InputEvent)) -> bool {
        self.pause(&mut send);
        self.owner = (self.owner != Some(state.index)).then_some(state.index);
        if self.owner.is_some() {
            // Release gameplay inputs once, then keep gamepad packets out
            // of the mouse path until this pad disconnects or toggles back.
            send(InputEvent::Gamepad(GamepadState {
                index: state.index,
                active_mask: state.active_mask,
                ..Default::default()
            }));
        }
        self.owner.is_some()
    }

    /// Return true when the caller needs to schedule a motion tick.
    pub fn route(
        &mut self,
        state: GamepadState,
        focused: bool,
        now: Instant,
        mut send: impl FnMut(InputEvent),
    ) -> bool {
        if self.owner != Some(state.index) {
            send(InputEvent::Gamepad(state));
            return false;
        }
        if state.active_mask & (1 << state.index) == 0 {
            self.pause(&mut send);
            self.owner = None;
            send(InputEvent::Gamepad(state));
            return false;
        }
        if focused {
            self.buttons(state.buttons, &mut send);
            let (x, y) = velocity(state.left_stick, 1400.0);
            let (h, v) = velocity(state.right_stick, 1200.0);
            self.velocity = [x, -y, h, v];
            if self.velocity == [0.0; 4] {
                self.last = None;
            } else {
                self.last.get_or_insert(now);
            }
        }
        self.schedule()
    }

    fn schedule(&mut self) -> bool {
        if self.last.is_none() || self.pending {
            return false;
        }
        self.pending = true;
        true
    }

    pub fn tick(&mut self, now: Instant, mut send: impl FnMut(InputEvent)) -> bool {
        self.pending = false;
        let Some(last) = self.last else { return false };
        self.last = Some(now);
        // Avoid jumps after a stalled event loop.
        let dt = now.saturating_duration_since(last).as_secs_f32().min(0.05);
        let [dx, dy, horizontal, vertical] = std::array::from_fn(|i| {
            let distance = self.remainder[i] + self.velocity[i] * dt;
            self.remainder[i] = distance.fract();
            distance as i16
        });
        if dx != 0 || dy != 0 {
            send(InputEvent::MouseMove { dx, dy });
        }
        if horizontal != 0 || vertical != 0 {
            send(InputEvent::Scroll { vertical, horizontal });
        }
        self.schedule()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad() -> GamepadState {
        GamepadState {
            active_mask: 3,
            ..Default::default()
        }
    }

    #[test]
    fn stick_motion_repeats_without_new_samples_and_stops_at_rest() {
        let mut mouse = ControllerMouse::default();
        let now = Instant::now();
        let mut state = pad();
        mouse.toggle(state, |_| {});
        state.left_stick = (0, i16::MAX);
        state.right_stick = (i16::MAX, 0);
        assert!(mouse.route(state, true, now, |_| panic!()));
        assert!(!mouse.route(state, true, now, |_| panic!()), "one timer at a time");
        let mut events = Vec::new();
        for step in 1..=2 {
            assert!(mouse.tick(now + INTERVAL * step, |e| events.push(e)));
        }
        assert_eq!(
            events,
            [
                InputEvent::MouseMove { dx: 0, dy: -16 },
                InputEvent::Scroll {
                    horizontal: 14,
                    vertical: 0
                },
                InputEvent::MouseMove { dx: 0, dy: -17 },
                InputEvent::Scroll {
                    horizontal: 14,
                    vertical: 0
                },
            ]
        );
        state.left_stick = (2000, -1000);
        state.right_stick = (0, 500);
        assert!(!mouse.route(state, true, now + INTERVAL * 2, |_| panic!()));
        assert!(!mouse.tick(now + INTERVAL * 3, |_| panic!()));
    }

    #[test]
    fn only_the_selected_pad_switches_and_buttons_release_on_pause_and_disconnect() {
        let mut mouse = ControllerMouse::default();
        let now = Instant::now();
        let state = GamepadState {
            buttons: buttons::A,
            left_stick: (i16::MAX, 0),
            ..pad()
        };
        let other = GamepadState { index: 1, ..state };
        let mut events = Vec::new();
        let mut send = |e| events.push(e);
        mouse.route(state, true, now, &mut send);
        assert!(mouse.toggle(state, &mut send));
        mouse.route(other, true, now, &mut send);
        assert!(mouse.route(state, true, now, &mut send));
        mouse.route(state, true, now, &mut send);
        mouse.pause(&mut send);
        mouse.route(state, false, now, &mut send);
        assert!(!mouse.tick(now + INTERVAL, &mut send));
        mouse.route(
            GamepadState {
                buttons: buttons::B,
                ..pad()
            },
            true,
            now,
            &mut send,
        );
        let unplugged = GamepadState {
            active_mask: 2,
            ..pad()
        };
        mouse.route(unplugged, true, now, &mut send);
        mouse.route(state, true, now, &mut send);
        assert_eq!(
            events,
            [
                InputEvent::Gamepad(state),
                InputEvent::Gamepad(pad()),
                InputEvent::Gamepad(other),
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: true
                },
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: false
                },
                InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed: true
                },
                InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed: false
                },
                InputEvent::Gamepad(unplugged),
                InputEvent::Gamepad(state),
            ]
        );
    }

    #[test]
    fn shortcut_switches_back_without_leaking_the_chord_or_a_drag() {
        use crate::gamepad::ShortcutState;
        use hestia_core::shortcuts::{GamepadAction, GamepadShortcuts};
        let mut shortcuts = GamepadShortcuts::default();
        let combo = buttons::BACK | buttons::RS_CLICK;
        shortcuts.assign(GamepadAction::ControllerMouse, combo).unwrap();
        let mut pad_shortcuts = ShortcutState::default();
        let mut mouse = ControllerMouse::default();
        let mut events = Vec::new();
        for buttons in [combo, combo, 0, buttons::A, combo, buttons::BACK, 0, buttons::A] {
            let mut state = GamepadState { buttons, ..pad() };
            let action = pad_shortcuts.route(&mut state, shortcuts, true);
            if action == Some(GamepadAction::ControllerMouse) {
                mouse.toggle(state, |e| events.push(e));
            }
            mouse.route(state, true, Instant::now(), |e| events.push(e));
        }
        assert_eq!(
            events,
            [
                InputEvent::Gamepad(pad()),
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: true
                },
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: false
                },
                InputEvent::Gamepad(pad()),
                InputEvent::Gamepad(pad()),
                InputEvent::Gamepad(pad()),
                InputEvent::Gamepad(GamepadState {
                    buttons: buttons::A,
                    ..pad()
                }),
            ]
        );
    }
}
