#![cfg(debug_assertions)]

use std::time::Duration;

use hestia_app::{AppCard, AppWindow};
use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, LogicalSize, ModelRc, VecModel};

fn advance(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
    slint::platform::update_timers_and_animations();
}

fn press(ui: &AppWindow, key: Key, ms: u64) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    advance(16);
    advance(ms - 16);
}

fn apps_window() -> AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_starting(false);
    ui.set_host_name("Living room".into());
    ui.set_host_detail("LAN".into());
    ui.set_host_chips(ModelRc::new(VecModel::from(vec!["Ready".into()])));
    ui.set_apps_profile_options(ModelRc::new(VecModel::from(vec!["Host defaults".into(), "TV".into()])));
    ui.set_apps(ModelRc::new(VecModel::from(
        (1..=60)
            .map(|id| AppCard {
                id,
                title: format!("App {id}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.show().unwrap();
    ui.window().set_size(LogicalSize::new(1180.0, 760.0));
    ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.set_screen(1);
    advance(32);
    advance(500);
    press(&ui, Key::DownArrow, 500);
    ui
}

fn header_bottom(ui: &AppWindow) -> f32 {
    let bar = ElementHandle::find_by_element_id(ui, "TopBar::bar").next().unwrap();
    bar.absolute_position().y + bar.size().height
}

fn assert_card_visible(ui: &AppWindow, id: i32) {
    let app = ElementHandle::find_by_accessible_label(ui, &format!("App {id}"))
        .next()
        .unwrap_or_else(|| panic!("App {id} is outside the visible grid"));
    let top = app.absolute_position().y;
    let bottom = top + app.size().height;
    let header = header_bottom(ui);
    let height = ui.window().size().height as f32 / ui.window().scale_factor();
    // Allow for the 6% scale-up of the focused poster.
    let extra = app.size().height * 0.03;
    assert!(
        top >= header + extra && bottom <= height - extra,
        "App {id} at {top}..{bottom} needs {extra}px around it in {header}..{height}"
    );
}

#[test]
fn profile_title_and_rows_follow_focus_back_up_from_the_grid() {
    let ui = apps_window();
    let profiles = ElementHandle::find_by_element_type_name(&ui, "Group").next().unwrap();
    let initial = profiles.absolute_position().y;
    let header = header_bottom(&ui);
    for _ in 0..4 {
        press(&ui, Key::DownArrow, 100);
    }
    assert_card_visible(&ui, 25);
    for _ in 0..4 {
        press(&ui, Key::UpArrow, 100);
    }
    assert_card_visible(&ui, 1);
    for stop in ["Manage profiles", "Active profile", "Back"] {
        press(&ui, Key::UpArrow, 100);
        let top = profiles.absolute_position().y;
        assert!(top >= header, "{stop} hides the profile heading at {top}");
    }
    advance(500);
    assert!(
        (profiles.absolute_position().y - initial).abs() <= 1.0,
        "Back left the page partly scrolled"
    );
}

#[test]
fn repeated_directions_and_page_jumps_keep_the_entire_focused_card_in_view() {
    let ui = apps_window();
    // Six columns and three rows per page at this size. Linux sends
    // directions every 100 ms when holding the stick or D-pad.
    for row in 1..=7 {
        press(&ui, Key::DownArrow, 100);
        assert_card_visible(&ui, row * 6 + 1);
    }
    for (key, id) in [(Key::UpArrow, 37), (Key::PageDown, 55), (Key::PageUp, 37)] {
        press(&ui, key, 100);
        assert_card_visible(&ui, id);
    }
    advance(500);
    assert_card_visible(&ui, 37);
}

#[test]
fn focused_app_stays_visible_when_the_grid_reflows() {
    let ui = apps_window();
    for _ in 0..4 {
        press(&ui, Key::DownArrow, 500);
    }
    assert_card_visible(&ui, 25);
    for (width, height) in [(720.0, 500.0), (1180.0, 760.0), (1180.0, 440.0)] {
        ui.window().set_size(LogicalSize::new(width, height));
        advance(16);
        advance(500);
        assert_card_visible(&ui, 25);
    }
}

#[test]
fn jumping_back_to_a_settings_section_includes_its_heading() {
    let ui = apps_window();
    ui.window().set_size(LogicalSize::new(960.0, 540.0));
    ui.set_screen(3);
    advance(40);
    advance(500);
    for _ in 0..3 {
        press(&ui, Key::PageDown, 100);
    }
    press(&ui, Key::PageUp, 100);
    let group = ElementHandle::find_by_element_type_name(&ui, "Group")
        .find(|g| {
            !g.query_descendants()
                .match_accessible_label("Preset")
                .find_all()
                .is_empty()
        })
        .expect("Stream quality group");
    let heading = group.absolute_position().y;
    let header = header_bottom(&ui);
    assert!(
        heading >= header,
        "Stream quality heading starts at {heading}, header ends at {header}"
    );
}

#[test]
fn compact_host_grid_keeps_focus_clear_of_the_floating_add_button() {
    use hestia_app::HostCard;
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.set_starting(false);
    ui.set_hosts(ModelRc::new(VecModel::from(
        (1..=8)
            .map(|id| HostCard {
                id: id.to_string().into(),
                name: format!("Host {id}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.show().unwrap();
    ui.window().set_size(LogicalSize::new(480.0, 520.0));
    ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    advance(32);
    advance(500);
    let add = ElementHandle::find_by_accessible_label(&ui, "Add host").next().unwrap();
    for id in 1..=8 {
        press(&ui, Key::DownArrow, 100);
        let host = ElementHandle::find_by_accessible_label(&ui, &format!("Host {id}"))
            .next()
            .unwrap();
        let bottom = host.absolute_position().y + host.size().height;
        assert!(
            bottom + 4.0 <= add.absolute_position().y,
            "Host {id} ends at {bottom}, Add starts at {}",
            add.absolute_position().y
        );
    }
}
