//! A desktop layout may turn a controller press into a keyboard event
//! alongside evdev. Match only corresponding menu actions across sources.
//! Both callbacks run on the UI thread, and either one can arrive first.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use hestia_core::stream::input::buttons;
use slint::winit_030::winit::keyboard::{Key, NamedKey};

// The controller can open a page before winit delivers the desktop
// layout's Space/Enter, or vice versa. Start the grace period at the
// end of the input batch, after the potentially expensive first frame.
const CONFIRM_PAIR: Duration = Duration::from_millis(160);
const MENU_PAIR: Duration = Duration::from_millis(80);

thread_local! {
    static MENU: RefCell<MenuKeys> = RefCell::default();
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Pad,
    Keyboard,
}

#[derive(Default)]
struct MenuKeys {
    last: Option<(Source, u32, Instant)>,
    confirm_in_batch: bool,
    // The pad supplies the repeat cadence once the two paths match.
    mirrored: u32,
    blocked: u32,
}

impl MenuKeys {
    fn finish_batch(&mut self, now: Instant) {
        // Only arm once. Subsequent redraws must not keep the pair alive.
        if std::mem::take(&mut self.confirm_in_batch)
            && let Some((_, _, at)) = &mut self.last
        {
            *at = now;
        }
    }

    fn duplicate(&mut self, source: Source, button: u32, now: Instant) -> bool {
        let window = if button == buttons::A { CONFIRM_PAIR } else { MENU_PAIR };
        if let Some((previous, action, at)) = self.last
            && previous != source
            && action == button
            && (self.confirm_in_batch || now.saturating_duration_since(at) <= window)
        {
            if button == buttons::A {
                log::debug!("filtered mirrored menu confirm from {source:?}");
            }
            self.confirm_in_batch = false;
            self.last = None;
            self.mirrored |= button;
            return true;
        }
        self.confirm_in_batch = button == buttons::A;
        self.last = Some((source, button, now));
        false
    }

    fn key(&mut self, button: u32, pressed: bool, repeat: bool, now: Instant) -> bool {
        if !pressed {
            self.mirrored &= !button;
            let blocked = self.blocked & button != 0;
            self.blocked &= !button;
            return blocked;
        }
        if repeat {
            return self.mirrored & button != 0;
        }
        self.mirrored &= !button;
        self.blocked &= !button;
        if self.duplicate(Source::Keyboard, button, now) {
            self.blocked |= button;
            return true;
        }
        false
    }
}

pub(super) fn finish_batch() {
    MENU.with_borrow_mut(|menu| menu.finish_batch(Instant::now()));
}

pub(super) fn reset() {
    MENU.with_borrow_mut(|menu| *menu = MenuKeys::default());
}

pub(super) fn duplicate_pad(button: u32) -> bool {
    let duplicate = MENU.with_borrow_mut(|menu| menu.duplicate(Source::Pad, button, Instant::now()));
    if duplicate {
        log_match();
    }
    duplicate
}

pub(super) fn duplicate_key(key: &Key, pressed: bool, repeat: bool) -> bool {
    duplicate_key_at(key, pressed, repeat, Instant::now())
}

fn duplicate_key_at(key: &Key, pressed: bool, repeat: bool, now: Instant) -> bool {
    let button = match key {
        Key::Named(NamedKey::ArrowUp) => buttons::UP,
        Key::Named(NamedKey::ArrowDown) => buttons::DOWN,
        Key::Named(NamedKey::ArrowLeft) => buttons::LEFT,
        Key::Named(NamedKey::ArrowRight) => buttons::RIGHT,
        Key::Named(NamedKey::Enter | NamedKey::Space) => buttons::A,
        Key::Character(text) if text == " " => buttons::A,
        Key::Named(NamedKey::Escape) => buttons::B,
        Key::Named(NamedKey::ContextMenu) => buttons::X,
        Key::Named(NamedKey::PageUp) => buttons::LB,
        Key::Named(NamedKey::PageDown) => buttons::RB,
        _ => return false,
    };
    let duplicate = MENU.with_borrow_mut(|menu| menu.key(button, pressed, repeat, now));
    if duplicate && pressed && !repeat {
        log_match();
    }
    duplicate
}

fn log_match() {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| log::info!("filtered matching controller and keyboard menu events"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use buttons::{A, B, RIGHT};

    #[test]
    fn pad_first_swallows_the_keyboard_press_repeat_and_release_only() {
        let mut keys = MenuKeys::default();
        let now = Instant::now();
        assert!(!keys.duplicate(Source::Pad, RIGHT, now));
        assert!(keys.key(RIGHT, true, false, now + Duration::from_millis(20)));
        assert!(keys.key(RIGHT, true, true, now + Duration::from_millis(450)));
        assert!(keys.key(RIGHT, false, false, now + Duration::from_millis(500)));
        assert!(!keys.key(RIGHT, true, false, now + Duration::from_millis(520)));
    }

    #[test]
    fn keyboard_first_keeps_the_key_release_and_one_repeat_source() {
        let mut keys = MenuKeys::default();
        let now = Instant::now();
        assert!(!keys.key(RIGHT, true, false, now));
        assert!(keys.duplicate(Source::Pad, RIGHT, now));
        assert!(keys.key(RIGHT, true, true, now + Duration::from_millis(400)));
        assert!(!keys.key(RIGHT, false, false, now + Duration::from_millis(450)));
    }

    #[test]
    fn fast_distinct_presses_and_later_keyboard_input_survive() {
        let mut keys = MenuKeys::default();
        let now = Instant::now();
        assert!(!keys.duplicate(Source::Pad, A, now));
        assert!(!keys.duplicate(Source::Pad, A, now));
        assert!(!keys.key(B, true, false, now));
        assert!(!keys.key(B, false, false, now));
        assert!(!keys.duplicate(Source::Pad, B, now + Duration::from_millis(120)));
        assert!(!keys.key(A, true, false, now + Duration::from_millis(140)));
    }

    #[test]
    fn confirm_pairs_across_a_slow_transition_in_either_order_but_not_forever() {
        let mut keys = MenuKeys::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(2);
        assert!(!keys.key(A, true, false, now));
        assert!(keys.duplicate(Source::Pad, A, later));
        assert!(!keys.key(A, false, false, later));
        assert!(!keys.duplicate(Source::Pad, A, later));
        keys.finish_batch(later);
        keys.finish_batch(later + CONFIRM_PAIR);
        assert!(!keys.key(A, true, false, later + CONFIRM_PAIR + Duration::from_millis(1)));
        assert!(!keys.key(A, false, false, later + Duration::from_secs(1)));
    }

    #[test]
    fn character_space_also_matches_the_controller_confirm() {
        let key = Key::Character(" ".into());
        assert!(!duplicate_pad(A));
        assert!(duplicate_key(&key, true, false));
        assert!(duplicate_key(&key, true, true));
        assert!(duplicate_key(&key, false, false));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn opening_settings_does_not_also_activate_theme() {
        use super::super::navigate;
        use crate::{AppWindow, MenuSound, Nav};
        use hestia_core::stream::input::buttons;
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        use slint::platform::{Key, WindowEvent};
        use slint::winit_030::winit::keyboard::{Key as WinitKey, NamedKey};
        use std::{cell::RefCell, rc::Rc, time::Duration};

        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.set_starting(false);
        ui.show().unwrap();
        ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        let settle = || {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(150));
            slint::platform::update_timers_and_animations();
        };
        settle();
        for button in [buttons::DOWN, buttons::UP, buttons::RIGHT] {
            navigate(&ui, true, button, false);
            settle();
        }
        let sounds = Rc::new(RefCell::new(Vec::new()));
        let recorded = sounds.clone();
        ui.global::<Nav>()
            .on_play_sound(move |sound| recorded.borrow_mut().push(sound));
        navigate(&ui, true, buttons::A, false);
        settle();
        settle();
        assert_eq!(ui.get_screen(), 3);
        let picker = || {
            ElementHandle::find_by_accessible_label(&ui, "Daylight (light)")
                .next()
                .is_some()
        };
        assert!(!picker(), "one raw press opened the picker");
        // A desktop layout can deliver Space after the new page took focus.
        let ready = Instant::now() + Duration::from_secs(2);
        MENU.with_borrow_mut(|menu| menu.finish_batch(ready));
        let delayed = ready + Duration::from_millis(120);
        let space = WinitKey::Named(NamedKey::Space);
        if !duplicate_key_at(&space, true, false, delayed) {
            ui.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Space.into(),
            });
        }
        if !duplicate_key_at(&space, false, false, delayed) {
            ui.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::Space.into(),
            });
        }
        settle();
        assert!(!picker(), "the delayed keyboard copy opened the theme picker");
        assert_eq!(sounds.take(), [MenuSound::Confirm]);
        navigate(&ui, true, buttons::A, false);
        settle();
        assert!(picker(), "a second deliberate press should work immediately");
    }
}
