//! Controller slots, gamepad dispatch and platform rumble.

use hestia_core::stream::input::{GamepadInfo, GamepadState};

#[cfg(target_os = "android")]
use super::android::with_helper;
use hestia_core::settings::ControllerDeadzones;

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod controllers {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, RwLock};

    use super::{GamepadInfo, GamepadState};

    use crate::gamepad::{Controllers, Recording};

    // Settings has its own slots so a recording never joins the next stream.
    pub(super) struct Recorder {
        pub pads: Controllers,
        pub recording: Recording,
        pub done: Option<Box<dyn FnOnce(u32) + Send>>,
    }
    pub(super) static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

    pub(super) static ACTIVE: AtomicBool = AtomicBool::new(false);
    pub(super) static STATE: Mutex<Controllers> = Mutex::new(Controllers::new());
    type GamepadSink = Box<dyn Fn(GamepadState, Option<GamepadInfo>) + Send + Sync>;
    pub(super) static SINK: RwLock<Option<GamepadSink>> = RwLock::new(None);

    pub(super) fn state() -> std::sync::MutexGuard<'static, Controllers> {
        STATE.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn send(update: Option<GamepadState>, arrival: Option<GamepadInfo>) {
        if let (Some(state), Some(sink)) = (update, SINK.read().unwrap().as_ref()) {
            sink(state, arrival);
        }
    }

    pub(super) fn dispatch(info: GamepadInfo, change: impl FnOnce(&mut Controllers) -> Option<GamepadState>) {
        let mut controllers = state();
        if active() {
            // Queue this update before another device can reuse the slot.
            let before = controllers.mask();
            if let Some(update) = change(&mut controllers) {
                let joined = update.active_mask & !before != 0;
                send(Some(update), joined.then_some(info));
            }
            return;
        }
        drop(controllers);
        let mut slot = RECORDER.lock().unwrap();
        let Some(recorder) = slot.as_mut() else { return };
        if let Some(state) = change(&mut recorder.pads)
            && let Some(mask) = recorder.recording.update(state)
            && let Some(done) = recorder.done.take()
        {
            drop(slot);
            done(mask);
        }
    }

    pub(super) fn active() -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }
}

pub fn controller_deadzones() -> ControllerDeadzones {
    controllers::state().deadzones
}

pub(crate) fn set_controller_deadzones(zones: ControllerDeadzones) {
    controllers::state().deadzones = zones.bounded();
}

/// Intercept gamepad input outside a stream only while the dialog is open.
pub(crate) fn record_gamepad(done: Option<Box<dyn FnOnce(u32) + Send>>) {
    let mut pads = crate::gamepad::Controllers::new();
    pads.deadzones = controller_deadzones();
    *controllers::RECORDER.lock().unwrap() = done.map(|done| controllers::Recorder {
        pads,
        recording: Default::default(),
        done: Some(done),
    });
}

/// Where controller state goes (the controller sends it to the stream).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn set_gamepad_sink(sink: impl Fn(GamepadState, Option<GamepadInfo>) + Send + Sync + 'static) {
    *controllers::SINK.write().unwrap() = Some(Box::new(sink));
}

/// Releases controller buttons and frees their slots when Android enters PiP.
#[cfg(target_os = "android")]
pub(crate) fn release_android_gamepads() {
    let mut controllers = controllers::state();
    let devices: Vec<_> = (0..crate::gamepad::MAX_CONTROLLERS as u8)
        .filter_map(|index| controllers.device_of(index))
        .collect();
    for &device in &devices {
        controllers::send(controllers.remove(device), None);
    }
    drop(controllers);
    for device in devices {
        rumble_device(device, 0, 0);
    }
}

/// Controllers drive the host only while streaming; otherwise their d-pad
/// and B button navigate the app as usual. Ending clears them and stops
/// any rumble.
pub fn set_gamepads_streaming(on: bool) {
    let mut controllers = controllers::state();
    controllers::ACTIVE.store(on, std::sync::atomic::Ordering::Relaxed);
    if !on {
        let devices: Vec<i32> = (0..crate::gamepad::MAX_CONTROLLERS as u8)
            .filter_map(|i| controllers.device_of(i))
            .collect();
        controllers.reset();
        drop(controllers);
        for device in devices {
            rumble_device(device, 0, 0);
        }
        #[cfg(target_os = "linux")]
        rumble_device(-1, 0, 0);
    } else {
        drop(controllers);
    }
    #[cfg(target_os = "android")]
    android_devices::watch(on);
    #[cfg(target_os = "linux")]
    if on {
        crate::desktop_pads::stream_started();
    }
}

/// A controller's whole state, by its own `device` key: the on-screen
/// one, or a desktop controller. It takes a slot like a physical one;
/// nothing is sent unless a stream runs.
pub fn gamepad_state(device: i32, buttons: u32, left_stick: (i16, i16), right_stick: (i16, i16), triggers: (u8, u8)) {
    gamepad_state_with_info(
        device,
        GamepadInfo::default(),
        buttons,
        left_stick,
        right_stick,
        triggers,
    );
}

pub(crate) fn gamepad_state_with_info(
    device: i32,
    info: GamepadInfo,
    buttons: u32,
    left_stick: (i16, i16),
    right_stick: (i16, i16),
    triggers: (u8, u8),
) {
    controllers::dispatch(info, |controllers| {
        controllers.set(device, buttons, left_stick, right_stick, triggers)
    });
}

/// Controller `device` went away: release everything, free its slot.
pub fn gamepad_gone(device: i32) {
    controllers::dispatch(GamepadInfo::default(), |controllers| controllers.remove(device));
}

/// The on-screen controller's state.
pub fn onscreen_gamepad(buttons: u32, left_stick: (i16, i16), right_stick: (i16, i16), triggers: (u8, u8)) {
    gamepad_state(crate::gamepad::ON_SCREEN, buttons, left_stick, right_stick, triggers);
}

/// The on-screen controller went away.
pub fn onscreen_gamepad_off() {
    gamepad_gone(crate::gamepad::ON_SCREEN);
}

/// Rumble for controller `index` from the host.
pub fn rumble(index: u8, low: u16, high: u16) {
    let device = controllers::state().device_of(index).unwrap_or(-1);
    rumble_device(device, low, high);
}

fn rumble_device(device: i32, low: u16, high: u16) {
    #[cfg(target_os = "android")]
    {
        if device < 0 {
            return;
        }
        let result = with_helper(|env, _, helper| {
            use jni::objects::JValue;
            env.call_static_method(
                helper,
                "rumble",
                "(III)V",
                &[
                    JValue::Int(device),
                    JValue::Int(i32::from(low)),
                    JValue::Int(i32::from(high)),
                ],
            )?;
            Ok(())
        });
        if let Err(e) = result {
            log::debug!("rumble failed: {e}");
        }
    }
    #[cfg(target_os = "linux")]
    crate::desktop_pads::rumble(device, low, high);
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    let _ = (device, low, high);
}

/// Whether a stream is running (controllers then drive the host).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn streaming() -> bool {
    controllers::active()
}

/// Controller input while streaming or recording a shortcut. True when taken.
/// Part of [`super::android_input_hook`].
#[cfg(target_os = "android")]
pub(super) fn android_gamepad_event(event: &android_activity::input::InputEvent<'_>) -> bool {
    use android_activity::input::{InputEvent, KeyAction, MotionAction};

    use crate::gamepad;

    if !controllers::active() && controllers::RECORDER.lock().unwrap().is_none() {
        return false;
    }
    match event {
        InputEvent::KeyEvent(key) => {
            if !gamepad::is_controller_source(u32::from(key.source())) {
                return false;
            }
            let code = u32::from(key.key_code());
            if gamepad::control_for_keycode(code).is_none() {
                return false; // e.g. BACK, which opens the stream menu
            }
            let pressed = match key.action() {
                KeyAction::Down => true,
                KeyAction::Up => false,
                _ => return true,
            };
            if pressed && key.repeat_count() > 0 {
                return true;
            }
            android_devices::event(key.device_id(), |pads| pads.key(key.device_id(), code, pressed))
        }
        InputEvent::MotionEvent(motion) => {
            let source = u32::from(motion.source());
            if source & gamepad::SOURCE_JOYSTICK != gamepad::SOURCE_JOYSTICK || motion.action() != MotionAction::Move {
                return false;
            }
            let axes = android_axes(&motion);
            android_devices::event(motion.device_id(), |pads| pads.motion(motion.device_id(), axes))
        }
        _ => false,
    }
}

#[cfg(target_os = "android")]
pub(super) mod android_devices {
    use super::super::controller_device::{Device, profiles};
    use super::*;
    use crate::gamepad::Controllers;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    // Includes rejected OEM devices. Never make a JNI call per motion sample.
    static DEVICES: Mutex<BTreeMap<i32, Option<GamepadInfo>>> = Mutex::new(BTreeMap::new());

    fn lookup(id: i32) -> Result<Option<GamepadInfo>, String> {
        Ok(profiles::<Option<Device>>(Some(id))?.and_then(|device| device.gamepad_info()))
    }

    pub(super) fn event(id: i32, change: impl FnOnce(&mut Controllers) -> Option<GamepadState>) -> bool {
        let mut devices = DEVICES.lock().unwrap_or_else(|p| p.into_inner());
        let info = match devices.entry(id) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let Ok(info) = lookup(id) else { return false };
                *entry.insert(info)
            }
        };
        let Some(info) = info else { return false };
        controllers::dispatch(info, change);
        true
    }

    pub(in crate::platform) fn changed(id: i32, removed: bool) {
        let mut devices = DEVICES.lock().unwrap_or_else(|p| p.into_inner());
        if !controllers::active() {
            return;
        }
        if removed {
            devices.remove(&id);
            gamepad_gone(id);
            return;
        }
        let Ok(info) = lookup(id) else { return };
        if devices.insert(id, info).is_some_and(|old| old != info) {
            gamepad_gone(id);
        }
        if let Some(info) = info {
            controllers::dispatch(info, |pads| pads.connect(id));
        }
    }

    pub(super) fn watch(on: bool) {
        DEVICES.lock().unwrap_or_else(|p| p.into_inner()).clear();
        if let Err(error) = with_helper(|env, activity, helper| {
            use jni::objects::JValue;
            env.call_static_method(
                helper,
                "watchControllers",
                "(Landroid/app/Activity;Z)V",
                &[JValue::Object(activity), JValue::Bool(on.into())],
            )?;
            Ok(())
        }) {
            log::warn!("Controller hotplug unavailable: {error}");
        }
    }
}

/// Shared sampling: the controller tester must inspect exactly the same axes as streaming.
#[cfg(target_os = "android")]
pub(super) fn android_axes(motion: &android_activity::input::MotionEvent<'_>) -> crate::gamepad::Axes {
    use crate::gamepad::Axes;
    use android_activity::input::Axis;
    let p = motion.pointer_at_index(0);
    Axes {
        x: p.axis_value(Axis::X),
        y: p.axis_value(Axis::Y),
        z: p.axis_value(Axis::Z),
        rz: p.axis_value(Axis::Rz),
        rx: p.axis_value(Axis::Rx),
        ry: p.axis_value(Axis::Ry),
        ltrigger: p.axis_value(Axis::Ltrigger),
        rtrigger: p.axis_value(Axis::Rtrigger),
        brake: p.axis_value(Axis::Brake),
        gas: p.axis_value(Axis::Gas),
        hat_x: p.axis_value(Axis::HatX),
        hat_y: p.axis_value(Axis::HatY),
    }
}

#[test]
fn recording_is_one_shot_and_keeps_the_stream_slots_free() {
    use hestia_core::stream::input::buttons;

    let (tx, rx) = std::sync::mpsc::channel();
    record_gamepad(Some(Box::new(move |mask| tx.send(mask).unwrap())));
    let update = |buttons| gamepad_state(12, buttons, (0, 0), (0, 0), (0, 0));
    let combo = buttons::LB | buttons::RB;
    update(buttons::LB);
    update(combo);
    update(buttons::RB);
    assert!(rx.try_recv().is_err());
    update(0);
    update(combo);
    update(0);
    record_gamepad(None);
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), [combo]);
    assert_eq!(controllers::state().device_of(0), None);
}
