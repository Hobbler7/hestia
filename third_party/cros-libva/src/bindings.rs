// Copyright 2022 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! This module implements the bindgen C FFI bindings for use within this crate

#![allow(missing_docs)]
#![allow(clippy::useless_transmute)]
#![allow(clippy::too_many_arguments)]
#![allow(non_upper_case_globals)]
#![allow(non_snake_case)]
#![allow(non_camel_case_types)]
#![allow(dead_code)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

// libva-drm depends on libva. dlsym on its handle searches both libraries.
// Keep the library alive for every display and every derived VA object.
pub(crate) fn load() -> Result<&'static VaApi, &'static str> {
    static API: std::sync::OnceLock<Result<VaApi, String>> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: the libva 2 ABI matches the generated declarations.
        unsafe { VaApi::new("libva-drm.so.2") }.map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(String::as_str)
}

pub(crate) fn api() -> &'static VaApi {
    load().expect("a VA display was already opened")
}
