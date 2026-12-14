// Copyright 2022 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

/// The allow list of VA structures and enum values.
const ALLOW_LIST_TYPE: &str =
    ".*ExternalBuffers.*|.*PRIME.*|.*MPEG2.*|.*VP8.*|.*VP9.*|.*H264.*|.*HEVC.*|\
    .*JPEG.*|VACodedBufferSegment|.*AV1.*|VAEncMisc.*|VASurfaceDecodeMBErrors|\
    VADecodeErrorType|.*VAProc.*|VAEncPacked.*|\
    VACenc.*|VA_TEE_.*|VAEncryption.*|VA_PROTECTED_.*";

// The common bindgen builder for VA-API.
pub fn vaapi_gen_builder(builder: bindgen::Builder) -> bindgen::Builder {
    builder
        .derive_default(true)
        .derive_eq(true)
        .layout_tests(false)
        .constified_enum_module("VA.*")
        .allowlist_var("VA.*")
        // Resolve just the entry points we use. A newer build host can
        // have headers for functions missing from older libva.so.2.
        .dynamic_library_name("VaApi")
        .dynamic_link_require_all(true)
        .allowlist_function("vaBeginPicture")
        .allowlist_function("vaCreateBuffer")
        .allowlist_function("vaCreateConfig")
        .allowlist_function("vaCreateContext")
        .allowlist_function("vaCreateImage")
        .allowlist_function("vaCreateSurfaces")
        .allowlist_function("vaDeriveImage")
        .allowlist_function("vaDestroyBuffer")
        .allowlist_function("vaDestroyConfig")
        .allowlist_function("vaDestroyContext")
        .allowlist_function("vaDestroyImage")
        .allowlist_function("vaDestroySurfaces")
        .allowlist_function("vaEndPicture")
        .allowlist_function("vaErrorStr")
        .allowlist_function("vaExportSurfaceHandle")
        .allowlist_function("vaGetConfigAttributes")
        .allowlist_function("vaGetDisplayDRM")
        .allowlist_function("vaGetImage")
        .allowlist_function("vaInitialize")
        .allowlist_function("vaMapBuffer")
        .allowlist_function("vaMaxNumEntrypoints")
        .allowlist_function("vaMaxNumImageFormats")
        .allowlist_function("vaMaxNumProfiles")
        .allowlist_function("vaPutImage")
        .allowlist_function("vaQueryConfigEntrypoints")
        .allowlist_function("vaQueryConfigProfiles")
        .allowlist_function("vaQueryImageFormats")
        .allowlist_function("vaQuerySurfaceAttributes")
        .allowlist_function("vaQuerySurfaceError")
        .allowlist_function("vaQuerySurfaceStatus")
        .allowlist_function("vaQueryVendorString")
        .allowlist_function("vaRenderPicture")
        .allowlist_function("vaSyncSurface")
        .allowlist_function("vaTerminate")
        .allowlist_function("vaUnmapBuffer")
        .allowlist_type(ALLOW_LIST_TYPE)
}
