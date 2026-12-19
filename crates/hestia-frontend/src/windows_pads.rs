//! Game controllers on Windows: Xbox pads (and whatever else speaks XInput,
//! Steam Input's virtual pads included) through XInput, and Sony's
//! DualShock 4 and DualSense, which XInput doesn't see, straight from their
//! HID reports. No SDL or DirectInput. This module is `desktop_pads` on
//! Windows and has the API of Linux's evdev reader: each controller takes a
//! slot like on Android and reaches the host only while streaming, the
//! menus can be driven from it, hot plugging is picked up every couple of
//! seconds, and rumble goes to the motors (XInputSetState, Sony output
//! reports). Windows has no exclusive access to take, so the sources differ
//! from Linux only in what counts as Steam Input: its virtual XInput pad.

#[path = "desktop_pads/navigation.rs"]
mod navigation;
pub use navigation::Navigation;
#[path = "windows_pads/hid.rs"]
mod hid;
#[path = "windows_pads/sony.rs"]
mod sony;
#[path = "windows_pads/tester.rs"]
pub(crate) mod tester;
#[path = "windows_pads/xinput.rs"]
mod xinput;

use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use hestia_core::settings::GamepadSource as Source;
use log::{debug, info};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::WaitForMultipleObjects;

use crate::platform;

const RESCAN: Duration = Duration::from_secs(2);
/// Wait for HID reports at most this long (menu repeats, rescans).
const POLL_MS: u32 = 50;
/// XInput has no events: poll its pads this often (250 Hz).
const XINPUT_POLL_MS: u32 = 4;
/// Reports handled per device per wake-up, so one can't starve the rest.
const MAX_BATCH: usize = 64;

/// Buttons, left stick, right stick, triggers: what a slot gets.
type Snapshot = (u32, (i16, i16), (i16, i16), (u8, u8));

/// Rumble requests from the stream, applied by the controller thread.
static RUMBLE: Mutex<Vec<(i32, u16, u16)>> = Mutex::new(Vec::new());
static STREAM_SERIAL: AtomicUsize = AtomicUsize::new(0);
static WINDOW_FOCUSED: AtomicBool = AtomicBool::new(false);

/// Menu navigation follows the controllers only while this window is in
/// front (the reader sees them whichever window is).
pub fn set_window_focused(focused: bool) {
    WINDOW_FOCUSED.store(focused, Ordering::Release);
}

pub fn stream_started() {
    tester::controller_tester_active(false);
    STREAM_SERIAL.fetch_add(1, Ordering::Release);
}

/// The host asked controller `device` to rumble (-1: every controller).
pub fn rumble(device: i32, low: u16, high: u16) {
    RUMBLE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push((device, low, high));
}

static SAVED_SOURCE: Mutex<Source> = Mutex::new(Source::Direct);

/// Applied by the reader thread at its next poll, after a successful save.
pub(crate) fn set_source(source: Source) {
    *SAVED_SOURCE.lock().unwrap_or_else(|p| p.into_inner()) = source;
}

/// An explicit process override never changes the saved preference.
pub fn source_override() -> Option<Source> {
    static OVERRIDE: OnceLock<Option<Source>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| match std::env::var("HESTIA_GAMEPAD_SOURCE").as_deref() {
        Ok("direct") => Some(Source::Direct),
        Ok("steam") => Some(Source::Steam),
        Ok("all") => Some(Source::All),
        Ok("auto") => Some(Source::Auto),
        Err(_) => None,
        Ok(other) => {
            log::warn!("unknown HESTIA_GAMEPAD_SOURCE={other:?}, using device settings");
            None
        }
    })
}

/// How the reader reaches a controller.
enum Io {
    XInput {
        slot: u32,
        /// XInput's packet number of the last state read.
        packet: Option<u32>,
    },
    Sony {
        device: hid::Device,
        path: String,
        model: sony::Model,
        bluetooth: bool,
        product_string: String,
        output_len: usize,
        /// DualSense Bluetooth output reports' sequence number.
        seq: u8,
    },
    /// A controller without a device, for tests.
    #[cfg(test)]
    Detached { model: Option<sony::Model> },
}

pub(crate) struct Pad {
    io: Io,
    name: String,
    /// USB vendor and product ids, where known.
    ids: Option<(u16, u16)>,
    /// Slot key in the shared controller table.
    id: i32,
    state: Snapshot,
    /// The raw axes the tester shows (see `raw_names`).
    raw: [i32; 6],
    sent: Option<Snapshot>,
    rumble: (u16, u16),
    can_rumble: bool,
    menu: navigation::MenuInput,
}

enum Poll {
    Input(Snapshot, [i32; 6]),
    Idle,
    Gone,
}

impl Pad {
    fn new(io: Io, name: String, ids: Option<(u16, u16)>, can_rumble: bool) -> Self {
        Self {
            io,
            name,
            ids,
            id: 0, // Assigned after source selection.
            state: (0, (0, 0), (0, 0), (0, 0)),
            raw: [0; 6],
            sent: None,
            rumble: (0, 0),
            can_rumble,
            menu: Default::default(),
        }
    }

    fn xinput(api: &xinput::Api, slot: u32) -> Self {
        let ids = api.ids(slot);
        let name = match ids {
            Some(ids) if ids == xinput::STEAM_VIRTUAL => "Steam Virtual Gamepad",
            Some((0x045e, _)) => "Xbox Controller",
            _ => "XInput Controller",
        };
        Self::new(Io::XInput { slot, packet: None }, name.into(), ids, true)
    }

    fn sony(device: hid::Device, info: hid::Info, path: String) -> Self {
        let bluetooth = info.bluetooth();
        let name = format!(
            "{} ({})",
            info.model.name(),
            if bluetooth { "Bluetooth" } else { "USB" }
        );
        let can_rumble = device.writable && info.output_len > 0;
        let io = Io::Sony {
            device,
            path,
            model: info.model,
            bluetooth,
            product_string: info.product_string,
            output_len: info.output_len,
            seq: 0,
        };
        Self::new(io, name, Some((info.vendor, info.product)), can_rumble)
    }

    fn model(&self) -> Option<sony::Model> {
        match &self.io {
            Io::Sony { model, .. } => Some(*model),
            Io::XInput { .. } => None,
            #[cfg(test)]
            Io::Detached { model } => *model,
        }
    }

    fn xinput_slot(&self) -> Option<u32> {
        match self.io {
            Io::XInput { slot, .. } => Some(slot),
            _ => None,
        }
    }

    fn hid_path(&self) -> Option<&str> {
        match &self.io {
            Io::Sony { path, .. } => Some(path),
            _ => None,
        }
    }

    fn read_event(&self) -> Option<HANDLE> {
        match &self.io {
            Io::Sony { device, .. } => Some(device.event()),
            _ => None,
        }
    }

    fn is_steam(&self) -> bool {
        self.ids == Some(xinput::STEAM_VIRTUAL) || self.name.to_ascii_lowercase().starts_with("steam virtual gamepad")
    }

    fn playstation(&self) -> bool {
        self.model().is_some()
    }

    fn dualshock4(&self) -> bool {
        self.model() == Some(sony::Model::DualShock4)
    }

    fn raw_names(&self) -> [&'static str; 6] {
        if self.playstation() {
            ["LX", "LY", "RX", "RY", "L2", "R2"]
        } else {
            [
                "sThumbLX",
                "sThumbLY",
                "sThumbRX",
                "sThumbRY",
                "bLeftTrigger",
                "bRightTrigger",
            ]
        }
    }

    fn button_name(&self, bit: u32) -> &'static str {
        match self.model() {
            Some(model) => sony::button_name(model, bit),
            None => xinput::button_name(bit),
        }
    }

    /// The tester's per-device lines.
    fn details(&self) -> String {
        let mut out = match &self.io {
            Io::XInput { slot, .. } => format!("  XInput user {} | rumble: {}\n", slot + 1, self.can_rumble),
            Io::Sony {
                path,
                product_string,
                bluetooth,
                ..
            } => format!(
                "  HID {path}\n  \"{product_string}\" over {} | rumble: {}\n",
                if *bluetooth { "Bluetooth" } else { "USB" },
                self.can_rumble
            ),
            #[cfg(test)]
            Io::Detached { .. } => String::new(),
        };
        if let Some((vendor, product)) = self.ids {
            out.push_str(&format!("  VID:PID {vendor:04x}:{product:04x}\n"));
        }
        out
    }

    /// The next new state from the device, if any.
    fn poll(&mut self, api: &xinput::Api) -> Poll {
        match &mut self.io {
            Io::XInput { slot, packet } => match api.state(*slot) {
                None => Poll::Gone,
                Some(state) if *packet == Some(state.dwPacketNumber) => Poll::Idle,
                Some(state) => {
                    *packet = Some(state.dwPacketNumber);
                    let (snapshot, raw) = xinput::input(&state.Gamepad);
                    Poll::Input(snapshot, raw)
                }
            },
            Io::Sony {
                device,
                model,
                bluetooth,
                ..
            } => {
                // Skip reports that carry no controller state (other ids).
                for _ in 0..MAX_BATCH {
                    match device.read() {
                        hid::Read::Report(report) => {
                            if let Some(input) = sony::parse(*model, *bluetooth, report) {
                                let snapshot = (input.buttons, input.left, input.right, input.triggers);
                                return Poll::Input(snapshot, input.raw.map(i32::from));
                            }
                        }
                        hid::Read::Pending => return Poll::Idle,
                        hid::Read::Gone(error) => {
                            debug!(
                                "{} read failed: {}",
                                self.name,
                                io::Error::from_raw_os_error(error as i32)
                            );
                            return Poll::Gone;
                        }
                    }
                }
                Poll::Idle
            }
            #[cfg(test)]
            Io::Detached { .. } => Poll::Idle,
        }
    }

    /// Handles what the device has queued; false once it is gone.
    fn service(&mut self, api: &xinput::Api, navigate: &impl Fn(Navigation)) -> bool {
        for _ in 0..MAX_BATCH {
            match self.poll(api) {
                Poll::Input(state, raw) => {
                    self.state = state;
                    self.raw = raw;
                    self.on_report(navigate);
                }
                Poll::Idle => return true,
                Poll::Gone => return false,
            }
        }
        true
    }

    fn on_report(&mut self, navigate: &impl Fn(Navigation)) {
        tester::record(self, tester::Event::Report);
        let pressed = self.report();
        if !platform::streaming()
            && WINDOW_FOCUSED.load(Ordering::Acquire)
            && let Some((buttons, stick, ..)) = self.sent
            && let Some(action) = self
                .menu
                .update(buttons, pressed, stick, tester::enabled(), Instant::now())
        {
            debug!("controller {} menu {action:?}", self.id);
            navigate(action);
        }
    }

    /// Sends a changed state to the slot; returns the newly pressed buttons.
    /// Only live reports drive navigation, not the first one.
    fn report(&mut self) -> u32 {
        let now = self.state;
        if self.sent == Some(now) {
            return 0;
        }
        let previous = self.sent.replace(now);
        let (buttons, left, right, triggers) = now;
        platform::gamepad_state(self.id, buttons, left, right, triggers);
        previous.map_or(0, |(held, ..)| buttons & !held)
    }

    /// Starts, changes or stops the rumble (low: the strong, low frequency
    /// motor).
    fn set_rumble(&mut self, api: &xinput::Api, low: u16, high: u16) {
        if !self.can_rumble || self.rumble == (low, high) {
            return;
        }
        self.rumble = (low, high);
        match &mut self.io {
            Io::XInput { slot, .. } => api.rumble(*slot, low, high),
            Io::Sony {
                device,
                model,
                bluetooth,
                output_len,
                seq,
                ..
            } => {
                let report = sony::rumble_report(*model, *bluetooth, *output_len, *seq, low, high);
                *seq = (*seq + 1) & 0x0f;
                if !device.write(&report) {
                    // Don't stall the reader on every request of a pad that
                    // won't take them.
                    debug!("rumble write failed on {}", self.name);
                    self.can_rumble = false;
                }
            }
            #[cfg(test)]
            Io::Detached { .. } => {}
        }
    }

    fn disconnect(&mut self, api: &xinput::Api) {
        self.set_rumble(api, 0, 0);
        tester::record(self, tester::Event::Disconnected);
        platform::gamepad_gone(self.id);
    }
}

/// Choose from the complete set of readable gamepads, before assigning
/// any host slots. Remove old slots first when switching sources.
fn select_source(source: Source, pads: &mut Vec<Pad>, mut release: impl FnMut(&mut Pad)) -> usize {
    let direct = pads.iter().any(|pad| !pad.is_steam());
    let found = pads.len();
    pads.retain_mut(|pad| {
        let keep = match source {
            Source::Auto => !direct || !pad.is_steam(),
            Source::Direct => !pad.is_steam(),
            Source::Steam => pad.is_steam(),
            Source::All => true,
        };
        if !keep && pad.sent.is_some() {
            release(pad);
        }
        keep
    });
    found - pads.len()
}

/// Watches for controllers on a thread of its own.
pub fn start() {
    start_with_navigation(|_| {});
}

/// The UI receives menu actions outside a stream.
pub fn start_with_navigation(navigate: impl Fn(Navigation) + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("hestia-gamepads".into())
        .spawn(move || run(navigate));
    if let Err(e) = spawned {
        log::warn!("controller support unavailable: {e}");
    }
}

/// Paths that aren't controllers, so each rescan doesn't open them again.
#[derive(Default)]
struct Scanner {
    rejected: HashSet<String>,
}

impl Scanner {
    fn scan(&mut self, pads: &mut Vec<Pad>, next_id: &mut i32, source: Source, api: &xinput::Api) -> String {
        for slot in 0..xinput::SLOTS {
            if !pads.iter().any(|p| p.xinput_slot() == Some(slot)) && api.state(slot).is_some() {
                pads.push(Pad::xinput(api, slot));
            }
        }
        let paths = hid::interfaces();
        self.rejected.retain(|path| paths.contains(path));
        let mut denied = 0;
        let mut failed = 0;
        for path in paths {
            if self.rejected.contains(&path) || pads.iter().any(|p| p.hid_path() == Some(&path)) {
                continue;
            }
            match hid::Device::open(&path) {
                Ok(Some((device, info))) => pads.push(Pad::sony(device, info, path)),
                Ok(None) => {
                    self.rejected.insert(path);
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied += 1,
                Err(e) => {
                    debug!("cannot open {path}: {e}");
                    failed += 1;
                }
            }
        }
        let ignored = select_source(source, pads, |pad| pad.disconnect(api));
        let steam = pads.iter().filter(|p| p.is_steam()).count();
        let sony = pads.iter().filter(|p| p.playstation()).count();
        let skipped = if source == Source::Steam {
            "direct"
        } else {
            "Steam Input"
        };
        for pad in pads.iter_mut().filter(|p| p.sent.is_none() && p.id == 0) {
            pad.id = *next_id;
            *next_id += 1;
            info!(
                "controller connected: {}{}{}",
                pad.name,
                pad.xinput_slot()
                    .map(|slot| format!(" (XInput user {})", slot + 1))
                    .unwrap_or_default(),
                if pad.can_rumble { ", rumble" } else { "" },
            );
        }
        format!(
            "Windows scan found {} gamepads ({} XInput, {sony} Sony HID, {steam} Steam Input), source {source:?}, \
             {ignored} {skipped} ignored, {denied} Sony pads held by another program, {failed} I/O errors",
            pads.len(),
            pads.len() - sony,
        )
    }
}

fn run(navigate: impl Fn(Navigation)) {
    hestia_core::stream::thread_priority::raise_current(
        "hestia-gamepads",
        hestia_core::stream::thread_priority::Role::Interactive,
    );
    let api = xinput::Api::load();
    let mut scanner = Scanner::default();
    let mut source = Source::default();
    let mut pads: Vec<Pad> = Vec::new();
    let mut next_id = 1;
    let mut scanned: Option<Instant> = None;
    let mut summary = String::new();
    let mut stream_serial = STREAM_SERIAL.load(Ordering::Acquire);
    let mut focused = false;
    loop {
        let current_serial = STREAM_SERIAL.load(Ordering::Acquire);
        let started = current_serial != stream_serial;
        stream_serial = current_serial;
        let requested = source_override().unwrap_or_else(|| *SAVED_SOURCE.lock().unwrap_or_else(|p| p.into_inner()));
        let changed = requested != source;
        source = requested;
        if changed || started || scanned.is_none_or(|at| at.elapsed() >= RESCAN) {
            let latest = scanner.scan(&mut pads, &mut next_id, source, &api);
            for pad in &mut pads {
                if started || changed {
                    pad.menu = Default::default();
                }
                if started {
                    pad.sent = None;
                }
                if pad.sent.is_none() {
                    pad.report();
                }
            }
            if latest != summary || started {
                info!("controller detection: {latest}");
                summary = latest;
            }
            scanned = Some(Instant::now());
        }
        let has_focus = WINDOW_FOCUSED.load(Ordering::Acquire);
        if has_focus != focused {
            // A held menu direction must not repeat across a window switch.
            for pad in &mut pads {
                pad.menu = Default::default();
            }
        }
        focused = has_focus;
        tester::inventory(&pads, &summary);
        let requests = std::mem::take(&mut *RUMBLE.lock().unwrap_or_else(|p| p.into_inner()));
        for (device, low, high) in requests {
            for pad in pads.iter_mut().filter(|p| device < 0 || p.id == device) {
                pad.set_rumble(&api, low, high);
            }
        }
        if pads.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        let events: Vec<HANDLE> = pads.iter().filter_map(Pad::read_event).collect();
        let timeout = if pads.iter().any(|p| p.xinput_slot().is_some()) {
            XINPUT_POLL_MS
        } else {
            POLL_MS
        };
        if events.is_empty() {
            std::thread::sleep(Duration::from_millis(timeout.into()));
        } else {
            // SAFETY: the events belong to the pads, which outlive the wait.
            unsafe { WaitForMultipleObjects(events.len() as u32, events.as_ptr(), 0, timeout) };
        }
        let mut gone = Vec::new();
        for (i, pad) in pads.iter_mut().enumerate() {
            if !pad.service(&api, &navigate) {
                gone.push(i);
            }
        }
        for i in gone.into_iter().rev() {
            let mut pad = pads.remove(i);
            info!("controller disconnected: {}", pad.name);
            pad.disconnect(&api);
            // Reconsider a Steam-only fallback as soon as the last direct
            // pad goes away, without waiting for the periodic scan.
            scanned = None;
        }
        if focused && !platform::streaming() {
            let now = Instant::now();
            for pad in &mut pads {
                if let Some(action) = pad.menu.tick(now) {
                    debug!("controller {} menu {action:?}", pad.id);
                    navigate(action);
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn sony_pad(id: i32) -> Pad {
        let mut pad = Pad::new(
            Io::Detached {
                model: Some(sony::Model::DualShock4),
            },
            "DualShock 4 (USB)".into(),
            Some((0x054c, 0x09cc)),
            false,
        );
        pad.id = id;
        pad
    }

    pub(crate) fn xinput_pad(id: i32) -> Pad {
        let mut pad = Pad::new(
            Io::Detached { model: None },
            "Xbox Controller".into(),
            Some((0x045e, 0x0b12)),
            false,
        );
        pad.id = id;
        pad
    }

    fn steam(id: i32) -> Pad {
        let mut pad = xinput_pad(id);
        pad.name = "Steam Virtual Gamepad".into();
        pad.ids = Some(xinput::STEAM_VIRTUAL);
        pad
    }

    #[test]
    fn auto_prefers_direct_pads_and_steam_selects_only_virtual_ones() {
        let mut pads = vec![steam(1), sony_pad(2), xinput_pad(3)];
        assert_eq!(select_source(Source::Auto, &mut pads, |_| panic!("no slot yet")), 1);
        assert!(pads.iter().all(|p| !p.is_steam()));
        let mut only_virtual = vec![steam(1)];
        assert_eq!(select_source(Source::Auto, &mut only_virtual, |_| panic!()), 0);
        let mut mixed = vec![sony_pad(1), steam(2)];
        assert_eq!(select_source(Source::Steam, &mut mixed, |_| panic!()), 1);
        assert_eq!(mixed[0].id, 2);
        let mut all = vec![sony_pad(1), steam(2)];
        assert_eq!(select_source(Source::All, &mut all, |_| panic!()), 0);
    }

    /// A DualShock 4's USB report, as read on Windows (idle).
    const DS4_IDLE: [u8; 10] = [0x01, 0x80, 0x80, 0x80, 0x80, 0x08, 0x00, 0x00, 0x00, 0x00];

    /// Feeds raw HID reports through the reader's own path (parse, state,
    /// slot report, tester, menu actions), as the device thread does.
    fn feed(pad: &mut Pad, report: &[u8], navigate: &impl Fn(Navigation)) {
        let input = sony::parse(sony::Model::DualShock4, false, report).expect("a DS4 report");
        pad.state = (input.buttons, input.left, input.right, input.triggers);
        pad.raw = input.raw.map(i32::from);
        pad.on_report(navigate);
    }

    fn with(edit: impl FnOnce(&mut [u8; 10])) -> [u8; 10] {
        let mut report = DS4_IDLE;
        edit(&mut report);
        report
    }

    /// Synthetic DualShock 4 reports drive the menus and the tester as the
    /// physical pad would: the d-pad moves, Cross confirms, Circle goes back,
    /// nothing reaches the menus without the window's focus, and the tester
    /// shows the raw key with its mapping.
    #[test]
    fn synthetic_ds4_reports_drive_the_menus_and_the_tester() {
        use std::sync::Mutex;

        use hestia_core::stream::input::buttons;

        let actions = Mutex::new(Vec::new());
        let navigate = |action| actions.lock().unwrap().push(action);
        let mut pad = sony_pad(41);
        set_window_focused(true);
        // The first report only takes the slot's baseline.
        feed(&mut pad, &DS4_IDLE, &navigate);
        feed(&mut pad, &with(|r| r[5] = 0x02), &navigate); // hat east
        feed(&mut pad, &DS4_IDLE, &navigate);
        feed(&mut pad, &with(|r| r[5] = 0x08 | 0x20), &navigate); // Cross
        feed(&mut pad, &DS4_IDLE, &navigate);
        feed(&mut pad, &with(|r| r[5] = 0x08 | 0x40), &navigate); // Circle
        feed(&mut pad, &DS4_IDLE, &navigate);
        // The left stick past the threshold moves too.
        feed(&mut pad, &with(|r| r[2] = 0x00), &navigate); // stick up
        feed(&mut pad, &DS4_IDLE, &navigate);
        assert_eq!(
            *actions.lock().unwrap(),
            [
                Navigation::Press(buttons::RIGHT),
                Navigation::Press(buttons::A),
                Navigation::Press(buttons::B),
                Navigation::Press(buttons::UP),
            ]
        );
        assert_eq!(pad.sent, Some(pad.state), "every change went to the slot");

        // Another window in front: the pad still reports, the menus ignore it.
        set_window_focused(false);
        feed(&mut pad, &with(|r| r[5] = 0x08 | 0x20), &navigate);
        feed(&mut pad, &DS4_IDLE, &navigate);
        assert_eq!(actions.lock().unwrap().len(), 4);

        // The tester sees the presses by their PlayStation names.
        tester::controller_tester_active(true);
        tester::inventory(std::slice::from_ref(&pad), "1 gamepad");
        feed(&mut pad, &with(|r| r[5] = 0x08 | 0x10), &navigate); // Square
        let preview = tester::controller_tester_preview();
        assert!(preview.device.starts_with("DualShock 4"), "{}", preview.device);
        assert!(preview.dualshock4);
        assert_eq!(preview.buttons, "X");
        assert_eq!(preview.last_key, "DOWN  ·  Square  →  X");
        feed(&mut pad, &with(|r| r[7] = 0x02), &navigate); // touchpad click
        assert!(tester::controller_tester_preview().touch_click);
        tester::record(&pad, tester::Event::Disconnected);
        assert!(tester::controller_tester_preview().device.is_empty());
        tester::controller_tester_active(false);
    }

    #[test]
    fn names_and_capabilities_follow_the_backend() {
        let ds4 = sony_pad(1);
        assert!(ds4.playstation() && ds4.dualshock4() && !ds4.is_steam());
        assert_eq!(ds4.raw_names()[4], "L2");
        assert_eq!(ds4.button_name(hestia_core::stream::input::buttons::A), "Cross");
        let xbox = xinput_pad(2);
        assert!(!xbox.playstation());
        assert_eq!(xbox.button_name(hestia_core::stream::input::buttons::PLAY), "START");
        assert!(xbox.details().contains("VID:PID 045e:0b12"));
    }
}
