//! Steam's game mode runs programs in gamescope, which shows one window at a
//! time and stretches smaller ones to the screen. The desktop-sized window
//! got black borders there, and controls too small for a finger on a
//! handheld. So the window fills the screen, and the scale follows its size
//! to give the short landscape layout of phones and TVs at any resolution.

use std::sync::OnceLock;

use log::info;
use slint::platform::WindowEvent;
use slint::winit_030::winit::dpi::PhysicalSize;

/// Logical height of the layout, as on Android TV (960 × 540 dp).
const LAYOUT_HEIGHT: f32 = 540.0;

/// Whether gamescope runs this process: it names its own display to the
/// programs it starts.
pub(crate) fn active() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()))
}

/// Whether the window's size decides its scale. Slint's own override wins.
pub(super) fn scales() -> bool {
    active() && std::env::var_os("SLINT_SCALE_FACTOR").is_none()
}

fn scale_for(size: PhysicalSize<u32>) -> f32 {
    (size.width.min(size.height) as f32 / LAYOUT_HEIGHT).max(1.0)
}

/// Call before Slint handles the window's new `size`: it converts the size
/// to logical pixels with the scale set here.
pub(super) fn fit(window: &slint::Window, size: PhysicalSize<u32>) {
    let scale_factor = scale_for(size);
    if size.width == 0 || size.height == 0 || window.scale_factor() == scale_factor {
        return;
    }
    info!(
        "game mode: {}x{} window at scale {scale_factor:.2}",
        size.width, size.height
    );
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handhelds_and_tvs_get_the_same_layout_height() {
        for (width, height, scale) in [
            (1920, 1080, 2.0),
            (1080, 1920, 2.0),
            (3840, 2160, 4.0),
            (1280, 800, 800.0 / 540.0),
            (640, 480, 1.0),
        ] {
            assert_eq!(scale_for(PhysicalSize::new(width, height)), scale, "{width}x{height}");
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_scale_follows_the_window_and_ignores_empty_sizes() {
        use slint::ComponentHandle;
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        for (width, height, scale) in [(1920, 1080, 2.0), (0, 0, 2.0), (3840, 2160, 4.0), (1920, 1080, 2.0)] {
            fit(ui.window(), PhysicalSize::new(width, height));
            assert_eq!(ui.window().scale_factor(), scale);
        }
    }
}
