#![cfg(debug_assertions)]

use std::{cell::Cell, rc::Rc, time::Duration};

use hestia_app::{AppCard, AppWindow};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, VecModel};

fn settle() {
    for delay in [20, 400] {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(delay));
        slint::platform::update_timers_and_animations();
    }
}

fn press(ui: &AppWindow, key: Key) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    settle();
}

fn tv_window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_is_android(true);
    ui.set_has_touch_input(false);
    ui.set_starting(false);
    ui.window().set_size(LogicalSize::new(3840.0, 2160.0));
    ui.show().unwrap();
    ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui
}

#[test]
fn dpad_can_open_an_app_after_quitting_the_running_app() {
    let ui = tv_window();
    let apps = Rc::new(VecModel::from(vec![
        AppCard {
            id: 1,
            title: "Desktop".into(),
            running: true,
            ..Default::default()
        },
        AppCard {
            id: 2,
            title: "Other app".into(),
            ..Default::default()
        },
    ]));
    ui.set_apps(ModelRc::from(apps.clone()));
    ui.set_app_running(true);
    ui.set_screen(4);
    settle();
    ui.set_screen(1);
    settle();

    let quit = Rc::new(Cell::new(false));
    let quit_called = quit.clone();
    ui.on_quit_app(move || quit_called.set(true));
    let launched = Rc::new(Cell::new(0));
    let last_launched = launched.clone();
    ui.on_launch_app(move |id| last_launched.set(id));

    // Focus Resume, move to Quit, then confirm Quit in the modal.
    for key in [
        Key::DownArrow,
        Key::RightArrow,
        Key::Return,
        Key::RightArrow,
        Key::Return,
    ] {
        press(&ui, key);
    }
    assert!(quit.get(), "fixture should have called Quit");
    assert_eq!(launched.get(), 0, "fixture should not have called Resume");

    // Model the asynchronous host refresh after Quit.
    ui.set_app_running(false);
    let mut desktop = apps.row_data(0).unwrap();
    desktop.running = false;
    apps.set_row_data(0, desktop);
    settle();

    press(&ui, Key::DownArrow);
    press(&ui, Key::Return);
    assert_eq!(launched.get(), 1, "the D-pad should reach the Desktop tile after Quit");
}

#[test]
fn android_controller_tester_is_remote_navigable_and_stops_polling_on_exit() {
    let ui = tv_window();
    ui.window().set_size(LogicalSize::new(960.0, 540.0));
    let active = Rc::new(Cell::new(false));
    let capture = active.clone();
    ui.on_controller_tester_toggle(move |enabled| capture.set(enabled));
    let previews = Rc::new(Cell::new(0));
    let frames = previews.clone();
    ui.on_controller_tester_preview(move || {
        frames.set(frames.get() + 1);
        hestia_app::ControllerPreview {
            device: "Wireless Controller".into(),
            playstation: true,
            a: true,
            buttons: "A".into(),
            ..Default::default()
        }
    });
    let reports = Rc::new(Cell::new(0));
    let reads = reports.clone();
    ui.on_controller_tester_read(move || {
        reads.set(reads.get() + 1);
        "Android report\n".repeat(100).into()
    });
    let exported = Rc::new(Cell::new(false));
    let copy = exported.clone();
    ui.on_controller_tester_copy(move |report| {
        copy.set(report.lines().count() == 100);
        "Copied".into()
    });

    ui.set_debug_options(true);
    ui.set_screen(3);
    settle();
    // The tester is the last Debug row on Android.
    for _ in 0..60 {
        press(&ui, Key::DownArrow);
    }
    press(&ui, Key::Return);
    assert!(active.get());
    assert!(previews.get() > 0);
    assert_eq!(reports.get(), 0);
    press(&ui, Key::RightArrow);
    press(&ui, Key::Return);
    assert!(reports.get() > 0);
    let count = previews.get();
    press(&ui, Key::DownArrow);
    press(&ui, Key::RightArrow);
    press(&ui, Key::Return);
    assert!(exported.get());
    assert_eq!(previews.get(), count);
    press(&ui, Key::LeftArrow);
    press(&ui, Key::Return);
    assert!(previews.get() > count);
    press(&ui, Key::Escape);
    assert!(!active.get());
    assert_eq!(ui.get_screen(), 3);
    let count = previews.get();
    settle();
    assert_eq!(previews.get(), count);
    // Focus returns to the row we opened, with the same scroll position.
    press(&ui, Key::Return);
    assert!(active.get());
    ui.set_screen(0);
    settle();
    assert!(!active.get());
}
