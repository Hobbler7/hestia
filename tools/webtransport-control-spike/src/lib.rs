//! The shared status client can also be built against the browser backend.

pub use hestia_webtransport::probe;

#[cfg(not(target_arch = "wasm32"))]
pub mod paired_endpoint;
