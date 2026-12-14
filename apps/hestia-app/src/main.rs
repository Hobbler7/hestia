#[cfg(not(target_os = "android"))]
fn main() -> Result<(), slint::PlatformError> {
    // Console logging as before; the capture keeps lines for stream reports.
    let console = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).build();
    let level = console.filter();
    let _ = hestia_core::logcapture::install(Box::new(console), level);
    let data_dir = std::env::var_os("HESTIA_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            directories::ProjectDirs::from("io.github", "MrOz59", "hestia-rs").map(|d| d.data_dir().to_path_buf())
        })
        .unwrap_or_else(|| std::path::PathBuf::from(".hestia-rs"));
    let result = hestia_app::run(data_dir);
    #[cfg(target_os = "linux")]
    if let Err(error) = &result
        && retry_software(&error.to_string(), std::env::var_os("SLINT_BACKEND").is_some())
    {
        // Slint's backend and the winit event loop can only be installed once.
        // exec preserves AppImage mounts and gives the retry a fresh event loop.
        use std::os::unix::process::CommandExt;
        log::warn!("{error}. Retrying with the software renderer.");
        let err = std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .args(std::env::args_os().skip(1))
            .env("SLINT_BACKEND", "winit-software")
            .exec();
        return Err(format!("Could not restart with the software renderer: {err}").into());
    }
    result
}

// On Android the entry point is `android_main` in the library.
#[cfg(target_os = "android")]
fn main() {}

#[cfg(target_os = "linux")]
fn retry_software(error: &str, backend_selected: bool) -> bool {
    !backend_selected && (error.contains("OpenGL") || error.contains("EGL") || error.contains("FemtoVG"))
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn renderer_retry_is_once_and_only_for_graphics_errors() {
    assert!(retry_software("Error creating OpenGL display", false));
    assert!(!retry_software("Cannot create OpenGL context", true));
    assert!(!retry_software("no Wayland display", false));
}
