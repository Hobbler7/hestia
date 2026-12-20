//! The press animation shrinks buttons and cards; what they react to must
//! not shrink with them.
#![cfg(debug_assertions)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use hestia_app::{AppCard, AppWindow, HostCard};
use i_slint_backend_testing::ElementHandle;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, ModelRc, VecModel};

fn advance(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
    slint::platform::update_timers_and_animations();
}

#[test]
fn a_press_near_the_edge_clicks_after_the_control_shrinks() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_starting(false);
    ui.set_hosts(ModelRc::new(VecModel::from(vec![HostCard {
        id: "host".into(),
        name: "Living room".into(),
        online: true,
        paired: true,
        ..Default::default()
    }])));
    ui.set_apps(ModelRc::new(VecModel::from(
        (1..=24)
            .map(|id| AppCard {
                id,
                title: format!("App {id}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.show().unwrap();
    ui.window().set_size(LogicalSize::new(960.0, 540.0));
    ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let clicks = Rc::new(Cell::new(0));
    let count = || {
        let clicks = clicks.clone();
        move || clicks.set(clicks.get() + 1)
    };
    let (settings, host, app) = (count(), count(), count());
    ui.on_open_settings(settings);
    ui.on_open_host(move |_| host());
    ui.on_launch_app(move |_| app());

    for (screen, label) in [(0, "Settings"), (0, "Add host"), (0, "Living room"), (1, "App 2")] {
        // Presses `inside` px from the bottom edge, holds past the press
        // animation and releases at the same place or `outside` px below it.
        // With `hover`, a mouse rests on the control first, which can grow it.
        let tap = |inside: f32, outside: Option<f32>, hover: bool| {
            ui.set_add_visible(false);
            ui.set_screen(screen);
            advance(20);
            advance(600);
            let control = ElementHandle::find_by_accessible_label(&ui, label).next().expect(label);
            let (origin, size) = (control.absolute_position(), control.size());
            let at = |y: f32| LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height + y);
            let button = PointerEventButton::Left;
            let (press, release) = (at(-inside), at(outside.unwrap_or(-inside)));
            clicks.set(0);
            if hover {
                let position = at(-size.height / 2.0);
                ui.window().dispatch_event(WindowEvent::PointerMoved { position });
                advance(16);
                advance(400);
            }
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position: press });
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position: press,
                button,
            });
            // Frame by frame: a scrolling list holds the press back at first.
            for _ in 0..26 {
                advance(16);
            }
            ui.window()
                .dispatch_event(WindowEvent::PointerMoved { position: release });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position: release,
                button,
            });
            ui.window().dispatch_event(WindowEvent::PointerExited);
            advance(600);
            // "Add host" opens its dialog without a callback.
            clicks.get() + i32::from(ui.get_add_visible())
        };
        assert_eq!(tap(0.5, None, false), 1, "{label}: at its edge");
        assert_eq!(tap(20.0, None, false), 1, "{label}: well inside");
        assert_eq!(tap(4.0, Some(5.0), false), 0, "{label}: released outside");
        if label == "App 2" {
            assert_eq!(tap(-2.0, None, true), 1, "{label}: at the edge it grew to");
        }
    }
}
