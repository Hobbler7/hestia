//! Builds the pinned FFmpeg (`scripts/build-ffmpeg.sh`) and generates the
//! bindings Hestia's Vulkan Video decoder uses. Set `HESTIA_FFMPEG_DIR` to a
//! prefix that script already filled (CI caches one) to skip the build.
//!
//! On Windows, `scripts/build-ffmpeg-windows.sh` builds it with MSVC and
//! D3D11VA, and a small C shim (`shim/hestia-ffmpeg-win.c`) is compiled
//! against its headers instead of generating bindings (no libclang needed).

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let feature = |name: &str| env::var_os(format!("CARGO_FEATURE_{name}")).is_some();
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") if feature("VULKAN") => {}
        Ok("windows") if feature("D3D11VA") => return windows(),
        // A workspace build also selects this crate where it builds nothing.
        _ => return,
    }
    println!("cargo:rerun-if-env-changed=HESTIA_FFMPEG_DIR");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let script = manifest.join("../../scripts/build-ffmpeg.sh");
    println!("cargo:rerun-if-changed={}", script.display());
    let prefix = match env::var_os("HESTIA_FFMPEG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let prefix = out.join("ffmpeg");
            let status = Command::new("bash")
                .arg(&script)
                .arg(&prefix)
                .status()
                .expect("run scripts/build-ffmpeg.sh");
            assert!(status.success(), "scripts/build-ffmpeg.sh failed");
            prefix
        }
    };
    link(&prefix);
    bind(&prefix, &out);
}

fn windows() {
    println!("cargo:rerun-if-env-changed=HESTIA_FFMPEG_DIR");
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let shim = manifest.join("shim/hestia-ffmpeg-win.c");
    println!("cargo:rerun-if-changed={}", shim.display());
    let prefix = match env::var_os("HESTIA_FFMPEG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
            let prefix = out.join("ffmpeg");
            let script = manifest.join("../../scripts/build-ffmpeg-windows.sh");
            println!("cargo:rerun-if-changed={}", script.display());
            let status = Command::new("bash").arg(&script).arg(&prefix).status().expect(
                "run scripts/build-ffmpeg-windows.sh: it needs bash and GNU make on PATH (or set \
                 HESTIA_FFMPEG_DIR to a prefix it built, or build without the d3d11va feature)",
            );
            assert!(status.success(), "scripts/build-ffmpeg-windows.sh failed");
            prefix
        }
    };
    cc::Build::new()
        .file(&shim)
        .include(prefix.join("include"))
        .warnings(true)
        .compile("hestia_ffmpeg_win");
    println!("cargo:rustc-link-search=native={}", prefix.join("lib").display());
    println!("cargo:rustc-link-lib=static=avcodec");
    println!("cargo:rustc-link-lib=static=avutil");
    // What FFmpeg itself needs from the system (its pkg-config files'
    // Libs.private), plus DXGI's interface ids for the shim.
    let private = std::fs::read_to_string(prefix.join("lib/hestia-libs-private.txt")).unwrap_or_default();
    let mut libs = vec!["dxguid".to_owned()];
    for token in private.split_whitespace().skip_while(|t| t.ends_with(':')) {
        let name = token
            .strip_prefix("-l")
            .or_else(|| token.strip_suffix(".lib"))
            .unwrap_or_default();
        if !name.is_empty() && !libs.iter().any(|l| l == name) {
            libs.push(name.to_owned());
        }
    }
    for lib in libs {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
}

fn link(prefix: &Path) {
    println!("cargo:rustc-link-search=native={}", prefix.join("lib").display());
    println!("cargo:rustc-link-lib=static=avcodec");
    println!("cargo:rustc-link-lib=static=avutil");
    println!("cargo:rustc-link-lib=dylib=m");
}

fn bind(prefix: &Path, out: &Path) {
    let include = prefix.join("include");
    let header = out.join("hestia-ffmpeg.h");
    std::fs::write(
        &header,
        "#include <libavcodec/avcodec.h>\n\
         #include <libavutil/hwcontext.h>\n\
         #include <libavutil/hwcontext_vulkan.h>\n\
         #include <libavutil/pixdesc.h>\n",
    )
    .expect("write header");
    bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_arg(format!("-I{}", include.display()))
        .allowlist_function("av_.*|avcodec_.*")
        .allowlist_type("AV.*")
        .allowlist_var("AV_.*|AVERROR_.*|LIBAV.*|FF_.*")
        .default_enum_style(bindgen::EnumVariation::Rust { non_exhaustive: false })
        // Vulkan values come from drivers and FFmpeg as plain integers.
        .constified_enum("Vk.*")
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .generate()
        .expect("generate FFmpeg bindings")
        .write_to_file(out.join("bindings.rs"))
        .expect("write FFmpeg bindings");
}
