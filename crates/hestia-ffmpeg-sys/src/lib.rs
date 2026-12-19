//! Raw bindings to the static FFmpeg Hestia builds.
//!
//! Linux (`scripts/build-ffmpeg.sh`): libavcodec's H.264, HEVC and AV1
//! decoders with their Vulkan hwaccels, and libavutil's Vulkan hardware
//! context, through generated bindings.
//!
//! Windows (`scripts/build-ffmpeg-windows.sh`): the same decoders with their
//! D3D11VA hwaccels, behind the small C interface of
//! `shim/hestia-ffmpeg-win.c` ([`win`]).
//!
//! Only `hestia-media` uses these.
#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code, clippy::all)]

#[cfg(all(target_os = "linux", feature = "vulkan"))]
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

/// `AVERROR(EAGAIN)`: the decoder wants more input, or has no picture yet.
#[cfg(all(target_os = "linux", feature = "vulkan"))]
pub const AVERROR_EAGAIN: i32 = -11;
/// `AVERROR_EOF`.
#[cfg(all(target_os = "linux", feature = "vulkan"))]
pub const AVERROR_EOF_: i32 = -0x2046_4f45;

/// `shim/hestia-ffmpeg-win.c`, at [`win::ABI`].
#[cfg(all(windows, feature = "d3d11va"))]
pub mod win {
    use std::ffi::{c_char, c_int};

    /// `HESTIA_FF_ABI` in the shim.
    pub const ABI: u32 = 1;

    pub const H264: u32 = 0;
    pub const HEVC: u32 = 1;
    pub const AV1: u32 = 2;

    pub const NV12: u32 = 0;
    pub const P010: u32 = 1;

    /// `AVCOL_RANGE_JPEG`: full-range samples.
    pub const RANGE_FULL: u32 = 2;

    /// `HestiaFfPicture`: one decoded picture, valid until the next call on
    /// its decoder.
    #[repr(C)]
    #[derive(Debug)]
    pub struct Picture {
        pub data: [*const u8; 2],
        pub stride: [i32; 2],
        pub width: u32,
        pub height: u32,
        pub format: u32,
        pub range: u32,
        pub primaries: u32,
        pub transfer: u32,
        pub matrix: u32,
    }

    impl Default for Picture {
        fn default() -> Self {
            Self {
                data: [std::ptr::null(); 2],
                stride: [0; 2],
                width: 0,
                height: 0,
                format: 0,
                range: 0,
                primaries: 0,
                transfer: 0,
                matrix: 0,
            }
        }
    }

    /// `HestiaFf`, opaque.
    #[repr(C)]
    pub struct Decoder {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        pub fn hestia_ff_abi() -> u32;
        pub fn hestia_ff_open(codec: u32, adapter: i32, error: *mut c_char, error_len: usize) -> *mut Decoder;
        pub fn hestia_ff_decode(decoder: *mut Decoder, data: *const u8, len: usize, out: *mut Picture) -> c_int;
        pub fn hestia_ff_flush(decoder: *mut Decoder);
        pub fn hestia_ff_error(decoder: *const Decoder) -> *const c_char;
        pub fn hestia_ff_adapter(decoder: *const Decoder) -> *const c_char;
        pub fn hestia_ff_close(decoder: *mut Decoder);
    }
}
