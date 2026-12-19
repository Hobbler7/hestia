//! Offline diagnostics on the Windows controller reader, as the Linux
//! tester does on evdev. Only controllers the reader already has reach
//! this module; the tester never opens devices or owns stream slots.
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hestia_core::settings::ControllerDeadzones;
use hestia_core::stream::input::{GamepadState, buttons};

use super::Pad;
use crate::platform::controller_diagnostics::{ControllerPreview, MAX_DEVICES, MAX_HISTORY, Window, button_names};

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
// Keep the input thread off the diagnostic mutex outside the tester.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// A trigger counts as pressed past this (XInput's own threshold).
const TRIGGER_PRESS: u8 = 30;

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

fn session() -> std::sync::MutexGuard<'static, Option<Session>> {
    SESSION.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn controller_tester_active(active: bool) {
    let mut guard = session();
    let active = active && !crate::platform::streaming();
    *guard = active.then(Session::default);
    ENABLED.store(active, Ordering::Release);
}

pub fn controller_tester_preview() -> ControllerPreview {
    session().as_ref().map(Session::preview).unwrap_or_default()
}

pub fn controller_tester_report() -> String {
    // Take the stream lock before the tester lock, as at stream startup.
    let zones = crate::platform::controller_deadzones();
    session().as_ref().map(|s| s.report(zones)).unwrap_or_default()
}

/// Already connected, idle controllers need a snapshot too.
pub(super) fn inventory(pads: &[Pad], scan: &str) {
    if ENABLED.load(Ordering::Acquire)
        && let Some(s) = session().as_mut()
    {
        if s.scan != scan {
            scan.clone_into(&mut s.scan);
        }
        for pad in pads {
            s.attach(pad);
        }
    }
}

pub(super) enum Event {
    Report,
    Disconnected,
}

pub(super) fn record(pad: &Pad, event: Event) {
    if ENABLED.load(Ordering::Acquire)
        && let Some(s) = session().as_mut()
    {
        s.record(pad, event);
    }
}

#[derive(Default)]
struct Session {
    scan: String,
    active: Option<i32>,
    devices: BTreeMap<i32, Device>,
    keys: VecDeque<String>,
}

struct Device {
    connected: bool,
    name: String,
    playstation: bool,
    dualshock4: bool,
    details: String,
    raw_names: [&'static str; 6],
    state: GamepadState,
    last_key: String,
    axes: [Axis; 6],
    reports: u64,
    last_report: Option<Instant>,
    intervals: Window,
}

#[derive(Clone, Copy)]
struct Axis {
    value: i32,
    min: i32,
    max: i32,
}

impl Axis {
    fn new(value: i32) -> Self {
        Self {
            value,
            min: value,
            max: value,
        }
    }

    fn set(&mut self, value: i32) {
        self.value = value;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
    }
}

fn mapped(pad: &Pad) -> GamepadState {
    let (buttons, left_stick, right_stick, (left_trigger, right_trigger)) = pad.state;
    GamepadState {
        buttons,
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        ..Default::default()
    }
}

/// What a button is called in GameStream terms.
fn target_name(bit: u32) -> String {
    if bit == buttons::TOUCHPAD {
        "Touchpad".into()
    } else {
        button_names(bit)
    }
}

impl Device {
    fn new(pad: &Pad) -> Self {
        Self {
            connected: true,
            name: pad.name.clone(),
            playstation: pad.playstation(),
            dualshock4: pad.dualshock4(),
            details: pad.details(),
            raw_names: pad.raw_names(),
            state: mapped(pad),
            last_key: String::new(),
            axes: pad.raw.map(Axis::new),
            reports: 0,
            last_report: None,
            intervals: Window::default(),
        }
    }

    fn report(&self, out: &mut String, zones: ControllerDeadzones) {
        let state = crate::gamepad::apply_deadzones(self.state, zones);
        let _ = writeln!(
            out,
            "  Gamepad buttons {} (0x{:08x})",
            button_names(state.buttons),
            state.buttons
        );
        let _ = writeln!(
            out,
            "  LS {:?}  RS {:?}  LT {}  RT {}",
            state.left_stick, state.right_stick, state.left_trigger, state.right_trigger
        );
        let _ = writeln!(out, "  Reports: {}", self.reports);
        if let Some(rate) = self.intervals.rate() {
            let _ = writeln!(out, "  Observed delivery: {rate:.1} Hz | {}", self.intervals.summary());
        }
        out.push_str("  Raw axes: current [observed min, max]\n");
        for (name, axis) in self.raw_names.iter().zip(&self.axes) {
            let _ = writeln!(out, "  {name} {} [{}, {}]", axis.value, axis.min, axis.max);
        }
        out.push_str(&self.details);
    }
}

impl Session {
    fn attach(&mut self, pad: &Pad) {
        if self.devices.contains_key(&pad.id) {
            return;
        }
        if self.devices.len() >= MAX_DEVICES {
            let Some((&old, _)) = self.devices.iter().find(|(_, d)| !d.connected) else {
                return;
            };
            self.devices.remove(&old);
        }
        self.devices.insert(pad.id, Device::new(pad));
    }

    fn key(&mut self, id: i32, event: String) {
        if self.keys.len() == MAX_HISTORY {
            self.keys.pop_front();
        }
        self.keys.push_back(format!("id {id} {event}"));
        self.active = Some(id);
    }

    fn record(&mut self, pad: &Pad, event: Event) {
        // Opening the tester can race a report.
        self.attach(pad);
        let Some(d) = self.devices.get_mut(&pad.id) else { return };
        match event {
            Event::Report => {
                let now = Instant::now();
                if let Some(last) = d.last_report.replace(now) {
                    let delta = now.duration_since(last);
                    if delta <= Duration::from_millis(250) {
                        d.intervals.push(delta.as_nanos() as u64);
                    }
                }
                d.reports += 1;
                for (axis, &value) in d.axes.iter_mut().zip(&pad.raw) {
                    axis.set(value);
                }
                let state = mapped(pad);
                let mut events = Vec::new();
                let changed = state.buttons ^ d.state.buttons;
                for bit in (0..32).map(|i| 1u32 << i).filter(|bit| changed & bit != 0) {
                    let action = if state.buttons & bit != 0 { "DOWN" } else { "UP" };
                    events.push(format!(
                        "{action}  ·  {}  →  {}",
                        pad.button_name(bit),
                        target_name(bit)
                    ));
                }
                let pulled = |v: u8| v > TRIGGER_PRESS;
                for (before, after, raw, target) in [
                    (d.state.left_trigger, state.left_trigger, pad.raw_names()[4], "LT"),
                    (d.state.right_trigger, state.right_trigger, pad.raw_names()[5], "RT"),
                ] {
                    if pulled(before) != pulled(after) {
                        let action = if pulled(after) { "DOWN" } else { "UP" };
                        events.push(format!("{action}  ·  {raw}  →  {target}"));
                    }
                }
                // Suppress idle stick jitter only for device selection. Always
                // display the exact values returned by the stream mapper.
                let moved = |now: i16, last: i16| {
                    // Require a crossing of 15% travel or a change above
                    // normal jitter on a stick that was already off centre.
                    const THRESHOLD: u16 = (i16::MAX as u32 * 15 / 100) as u16;
                    now.unsigned_abs() > THRESHOLD && (last.unsigned_abs() <= THRESHOLD || now.abs_diff(last) > 512)
                };
                let stick_moved = |now: (i16, i16), last: (i16, i16)| moved(now.0, last.0) || moved(now.1, last.1);
                let activity = stick_moved(state.left_stick, d.state.left_stick)
                    || stick_moved(state.right_stick, d.state.right_stick)
                    || (state.left_trigger > 8 && state.left_trigger != d.state.left_trigger)
                    || (state.right_trigger > 8 && state.right_trigger != d.state.right_trigger);
                d.state = state;
                if let Some(last) = events.last() {
                    d.last_key.clone_from(last);
                }
                if activity {
                    self.active = Some(pad.id);
                }
                for event in events {
                    self.key(pad.id, event);
                }
            }
            Event::Disconnected => {
                d.connected = false;
                if self.active == Some(pad.id) {
                    self.active = None;
                }
            }
        }
    }

    fn preview(&self) -> ControllerPreview {
        let Some((&id, d)) = self
            .devices
            .iter()
            .filter(|(_, d)| d.connected)
            .min_by_key(|&(&id, _)| self.active != Some(id))
        else {
            return ControllerPreview::default();
        };
        ControllerPreview {
            device: format!("{}  ·  ID {id}", d.name),
            playstation: d.playstation,
            dualshock4: d.dualshock4,
            state: d.state,
            buttons: button_names(d.state.buttons),
            last_key: d.last_key.clone(),
            touch_click: d.state.buttons & buttons::TOUCHPAD != 0,
        }
    }

    fn report(&self, zones: ControllerDeadzones) -> String {
        let mut out = String::from("Hestia controller tester — Windows (XInput, Sony HID)\n");
        out.push_str(&crate::platform::controller_diagnostics::describe_deadzones(zones));
        if !self.scan.is_empty() {
            let _ = writeln!(out, "{}", self.scan);
        }
        if !self.devices.values().any(|d| d.connected) {
            out.push_str(
                "No gamepads detected. Xbox-compatible controllers are read through XInput, DualShock 4 and \
                 DualSense as HID devices; tools that hide them (DS4Windows' exclusive mode) keep them from Hestia.\n",
            );
        }
        if let Some(last) = self.keys.back() {
            let _ = writeln!(out, "Last key: {last}");
        }
        for (id, d) in &self.devices {
            let status = if d.connected { "" } else { " (disconnected)" };
            let _ = writeln!(out, "\nDevice {id}{status}: {}", d.name);
            d.report(&mut out, zones);
        }
        out.push_str("\nDelivery intervals exclude idle gaps over 250 ms and measure reader activity, not HID polling rate.\n\nRecent key events (newest first)\n");
        for event in self.keys.iter().rev() {
            let _ = writeln!(out, "{event}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{sony_pad, xinput_pad};
    use super::*;

    #[test]
    fn records_presses_by_raw_name_and_follows_the_active_pad() {
        let mut s = Session::default();
        let mut ds4 = sony_pad(1);
        let mut xbox = xinput_pad(2);
        s.attach(&ds4);
        s.attach(&xbox);
        let preview = s.preview();
        assert!(preview.device.starts_with("DualShock 4"));
        assert!(preview.playstation && preview.dualshock4);

        xbox.state.0 = buttons::A;
        s.record(&xbox, Event::Report);
        let preview = s.preview();
        assert!(preview.device.starts_with("Xbox"), "{}", preview.device);
        assert_eq!(preview.last_key, "DOWN  ·  A  →  A");

        ds4.state.0 = buttons::A | buttons::TOUCHPAD;
        ds4.state.3 = (0, 200);
        ds4.raw[5] = 200;
        s.record(&ds4, Event::Report);
        let preview = s.preview();
        assert!(preview.device.starts_with("DualShock 4"));
        assert!(preview.touch_click);
        assert_eq!(preview.last_key, "DOWN  ·  R2  →  RT");
        let report = s.report(ControllerDeadzones::OFF);
        assert!(report.contains("DOWN  ·  Cross  →  A"), "{report}");
        assert!(report.contains("DOWN  ·  Touchpad click  →  Touchpad"));
        assert!(report.contains("R2 200 [0, 200]"));

        s.record(&ds4, Event::Disconnected);
        assert!(s.preview().device.starts_with("Xbox"));
        assert!(
            s.report(ControllerDeadzones::OFF)
                .contains("Device 1 (disconnected): DualShock 4")
        );
    }

    #[test]
    fn history_is_bounded() {
        let mut s = Session::default();
        let mut pad = xinput_pad(3);
        for i in 0..=MAX_HISTORY {
            pad.state.0 = if i % 2 == 0 { buttons::B } else { 0 };
            s.record(&pad, Event::Report);
        }
        assert_eq!(s.keys.len(), MAX_HISTORY);
    }
}
