//! Desktop input below Slint, from winit: keys by their position on the
//! keyboard, every finger of a touch screen, and relative mouse motion with
//! a locked pointer for mouse capture. Slint's key events only carry the
//! text a key types (none for dead keys, the US layout's keys for others),
//! it forwards only the first finger of a touch, and it has no relative
//! motion; the controller's intents take what it can't carry.
//!
//! Slint's winit backend runs [`Handler`] before it handles each event, so
//! keys the stream takes never reach the UI, and touches still do (the UI
//! decides what they hit, see `hestia_frontend::input`).

use std::sync::{Arc, OnceLock};

use hestia_frontend::Controller;
use hestia_frontend::input::{PointerPhase, RawPointer};
use log::warn;
use slint::winit_030::winit::event::{DeviceEvent, DeviceId, ElementState, TouchPhase, WindowEvent};
use slint::winit_030::winit::event_loop::ActiveEventLoop;
use slint::winit_030::winit::platform::scancode::PhysicalKeyExtScancode;
use slint::winit_030::winit::window::{CursorGrabMode, Window, WindowId};
use slint::winit_030::{CustomApplicationHandler, EventResult, WinitWindowAccessor};

/// The controller the handler feeds; the window (and so the event loop)
/// exists before it does.
static CONTROLLER: OnceLock<Arc<Controller>> = OnceLock::new();

/// Selects Slint's winit backend with [`Handler`]. Call before the first
/// window is created; without it (another backend) keys go by the text
/// they type and the mouse can't be captured.
pub(crate) fn install() {
    if let Err(e) = slint::BackendSelector::new()
        .with_winit_custom_application_handler(Handler)
        .select()
    {
        warn!("winit input handler unavailable ({e}): keys go by character, no mouse capture");
    }
}

/// Starts feeding `controller`.
pub(crate) fn connect(controller: &Arc<Controller>) {
    let _ = CONTROLLER.set(controller.clone());
}

#[cfg(target_os = "linux")]
pub(crate) fn start_gamepads(ui: &crate::AppWindow) {
    use hestia_frontend::desktop_pads::Navigation;
    use slint::ComponentHandle;
    let weak = ui.as_weak();
    hestia_frontend::desktop_pads::start_with_navigation(move |action| {
        let queued = std::time::Instant::now();
        // evdev is global. Check focus on the UI thread just before dispatch.
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let focused = ui.window().with_winit_window(Window::has_focus).unwrap_or(false);
            match action {
                Navigation::ExitTester if focused && ui.get_controller_tester() => {
                    ui.invoke_go_back();
                }
                Navigation::Press(button) => navigate(&ui, focused, button),
                Navigation::Repeat(button) if queued.elapsed() < std::time::Duration::from_millis(100) => {
                    navigate(&ui, focused, button);
                }
                _ => {}
            }
        });
    });
}

#[cfg(target_os = "linux")]
fn navigate(ui: &crate::AppWindow, focused: bool, pressed: u32) {
    use hestia_core::stream::input::buttons;
    use hestia_frontend::ui::Screen;
    use slint::ComponentHandle;
    use slint::platform::{Key, WindowEvent};

    if !focused
        || ui.get_starting()
        || (ui.get_controller_tester() && (!ui.get_tuning_controller() || pressed == buttons::B))
        || ui.get_gamepad_recording() >= 0
        || matches!(Screen::from_index(ui.get_screen()), Screen::Stream | Screen::Launching)
    {
        return;
    }
    // Use the same focus traversal and activation as a keyboard or TV remote.
    let key = match pressed {
        buttons::UP => Key::UpArrow,
        buttons::DOWN => Key::DownArrow,
        buttons::LEFT => Key::LeftArrow,
        buttons::RIGHT => Key::RightArrow,
        buttons::A => Key::Return,
        buttons::B => Key::Escape,
        buttons::X => Key::Menu,
        buttons::LB => Key::PageUp,
        buttons::RB => Key::PageDown,
        _ => return,
    };
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

/// Locks the pointer where it is (Wayland pointer constraints; confines it
/// to the window where locking isn't supported) or frees it. The stream
/// view hides the cursor itself.
pub(crate) fn set_pointer_capture(window: &slint::Window, on: bool) -> bool {
    window
        .with_winit_window(|w: &Window| {
            let result = if on {
                w.set_cursor_grab(CursorGrabMode::Locked)
                    .or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined))
            } else {
                w.set_cursor_grab(CursorGrabMode::None)
            };
            if let Err(e) = result {
                warn!("pointer capture {}: {e}", if on { "on" } else { "off" });
                return false;
            }
            true
        })
        .unwrap_or(false)
}

/// Stable small ids for winit's touch ids.
fn finger_id(id: u64) -> i32 {
    (id % i32::MAX as u64) as i32
}

pub(crate) struct Handler;

impl CustomApplicationHandler for Handler {
    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        _winit_window: Option<&Window>,
        _slint_window: Option<&slint::Window>,
        event: &WindowEvent,
    ) -> EventResult {
        let Some(controller) = CONTROLLER.get() else {
            return EventResult::Propagate;
        };
        match event {
            WindowEvent::KeyboardInput {
                event, is_synthetic, ..
            } => {
                if *is_synthetic {
                    // Keys already held when the window gets the focus back
                    // (the Alt of an Alt+Tab): not pressed in the stream.
                    return if controller.stream_has_keyboard() {
                        EventResult::PreventDefault
                    } else {
                        EventResult::Propagate
                    };
                }
                let Some(code) = event.physical_key.to_scancode() else {
                    return EventResult::Propagate;
                };
                let pressed = event.state == ElementState::Pressed;
                if controller.stream_physical_key(code, pressed, event.repeat) {
                    EventResult::PreventDefault
                } else {
                    EventResult::Propagate
                }
            }
            WindowEvent::Touch(touch) => {
                let phase = match touch.phase {
                    TouchPhase::Started => PointerPhase::Down,
                    TouchPhase::Moved => PointerPhase::Move,
                    TouchPhase::Ended => PointerPhase::Up,
                    TouchPhase::Cancelled => PointerPhase::Cancel,
                };
                let mut pointer = RawPointer::finger(
                    finger_id(touch.id),
                    phase,
                    touch.location.x as f32,
                    touch.location.y as f32,
                );
                pointer.pressure = touch.force.map(|f| f.normalized() as f32);
                if controller.stream_raw_pointer(pointer) {
                    EventResult::PreventDefault
                } else {
                    EventResult::Propagate
                }
            }
            _ => EventResult::Propagate,
        }
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _device_id: DeviceId, event: DeviceEvent) -> EventResult {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event
            && let Some(controller) = CONTROLLER.get()
        {
            controller.stream_mouse_motion(dx, dy);
        }
        EventResult::Propagate
    }
}

#[cfg(test)]
mod tests {
    use super::finger_id;

    #[cfg(all(target_os = "linux", debug_assertions))]
    #[test]
    fn gamepad_can_launch_an_app_and_go_back_only_in_focused_menus() {
        use crate::{AppCard, AppWindow};
        use hestia_core::stream::input::buttons;
        use hestia_frontend::ui::Screen;
        use slint::platform::WindowEvent;
        use slint::{ComponentHandle, LogicalSize, ModelRc, VecModel};
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        ui.set_starting(false);
        ui.window().set_size(LogicalSize::new(1280.0, 720.0));
        ui.set_apps(ModelRc::new(VecModel::from(vec![
            AppCard {
                id: 1,
                title: "First".into(),
                ..Default::default()
            },
            AppCard {
                id: 2,
                title: "Second".into(),
                ..Default::default()
            },
        ])));
        ui.show().unwrap();
        ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        ui.set_screen(Screen::Apps.index());
        let launched = Rc::new(Cell::new(0));
        let last = launched.clone();
        ui.on_launch_app(move |id| last.set(id));
        let back = Rc::new(Cell::new(false));
        let called = back.clone();
        ui.on_back_to_hosts(move || called.set(true));
        let settle = || {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(400));
            slint::platform::update_timers_and_animations();
        };
        settle();
        super::navigate(&ui, true, buttons::DOWN);
        settle();
        super::navigate(&ui, true, buttons::RIGHT);
        settle();
        super::navigate(&ui, false, buttons::A);
        ui.set_gamepad_recording(0);
        super::navigate(&ui, true, buttons::A);
        ui.set_gamepad_recording(-1);
        assert_eq!(launched.get(), 0);
        super::navigate(&ui, true, buttons::A);
        assert_eq!(launched.get(), 2);
        super::navigate(&ui, true, buttons::B);
        assert!(back.get());
    }

    #[test]
    fn finger_ids_fit() {
        assert_eq!(finger_id(3), 3);
        assert!(finger_id(u64::MAX) >= 0);
    }
}
