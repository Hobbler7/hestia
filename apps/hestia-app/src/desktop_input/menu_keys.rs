//! A desktop layout may turn a controller press into a keyboard event
//! alongside evdev. Match only corresponding menu actions across sources.
//! Both callbacks run on the UI thread, and either one can arrive first.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use hestia_core::stream::input::buttons;
use slint::winit_030::winit::keyboard::{Key, NamedKey};

thread_local! {
    static MENU: RefCell<MenuKeys> = RefCell::default();
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Pad,
    Keyboard,
}

#[derive(Default)]
struct MenuKeys {
    last: Option<(Source, u32, Instant)>,
    // The pad supplies the repeat cadence once the two paths match.
    mirrored: u32,
    blocked: u32,
}

impl MenuKeys {
    fn duplicate(&mut self, source: Source, button: u32, now: Instant) -> bool {
        if let Some((previous, action, at)) = self.last
            && previous != source
            && action == button
            && now.saturating_duration_since(at) <= Duration::from_millis(80)
        {
            self.last = None;
            self.mirrored |= button;
            return true;
        }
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
    let button = match key {
        Key::Named(NamedKey::ArrowUp) => buttons::UP,
        Key::Named(NamedKey::ArrowDown) => buttons::DOWN,
        Key::Named(NamedKey::ArrowLeft) => buttons::LEFT,
        Key::Named(NamedKey::ArrowRight) => buttons::RIGHT,
        Key::Named(NamedKey::Enter | NamedKey::Space) => buttons::A,
        Key::Named(NamedKey::Escape) => buttons::B,
        Key::Named(NamedKey::ContextMenu) => buttons::X,
        Key::Named(NamedKey::PageUp) => buttons::LB,
        Key::Named(NamedKey::PageDown) => buttons::RB,
        _ => return false,
    };
    let duplicate = MENU.with_borrow_mut(|menu| menu.key(button, pressed, repeat, Instant::now()));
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
}
