//! Blocking C ABI for owning a native WebTransport listener from Hermes.

use std::ffi::{CStr, c_char};
use std::net::{IpAddr, SocketAddr};
use std::slice;
use std::sync::mpsc::sync_channel;
use std::thread::{self, JoinHandle};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::sync::oneshot;

use crate::native::Listener;

const OK: u32 = 0;
const INVALID_ARGUMENT: u32 = 1;
const INVALID_IDENTITY: u32 = 2;
const BIND_FAILED: u32 = 3;
const THREAD_FAILED: u32 = 4;
const MAX_PEM: usize = 1024 * 1024;

pub type Authorize = extern "C" fn(*const u8, usize, *const c_char, usize) -> u8;

#[repr(C)]
pub struct Options {
    pub bind_ip: *const c_char,
    pub port: u16,
    pub certificate_pem: *const u8,
    pub certificate_len: usize,
    pub private_key_pem: *const u8,
    pub private_key_len: usize,
    pub authorize: Option<Authorize>,
}

pub struct Handle {
    shutdown: oneshot::Sender<()>,
    worker: JoinHandle<()>,
}

fn start_worker(
    local: SocketAddr,
    certificate: Vec<CertificateDer<'static>>,
    private_key: PrivateKeyDer<'static>,
    authorize: Authorize,
) -> Result<(Handle, u16), u32> {
    let (ready, started) = sync_channel(1);
    let (shutdown, stopped) = oneshot::channel();
    let worker = thread::Builder::new()
        .name("hermes-webtransport".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                let _ = ready.send(Err(THREAD_FAILED));
                return;
            };
            runtime.block_on(async move {
                let listener = Listener::bind(local, certificate, private_key, move |certificate, endpoint| {
                    let peer = endpoint.map(|address| address.to_string());
                    let (peer, peer_len) = peer
                        .as_deref()
                        .map_or((std::ptr::null(), 0), |peer| (peer.as_ptr().cast(), peer.len()));
                    authorize(certificate.as_ptr(), certificate.len(), peer, peer_len) == 1
                });
                let Ok(listener) = listener else {
                    let _ = ready.send(Err(BIND_FAILED));
                    return;
                };
                let Ok(address) = listener.local_addr() else {
                    let _ = ready.send(Err(BIND_FAILED));
                    return;
                };
                if ready.send(Ok(address.port())).is_ok() {
                    listener
                        .run(async {
                            let _ = stopped.await;
                        })
                        .await;
                }
            });
        })
        .map_err(|_| THREAD_FAILED)?;
    match started.recv() {
        Ok(Ok(port)) => Ok((Handle { shutdown, worker }, port)),
        error => {
            let _ = worker.join();
            Err(error.ok().and_then(Result::err).unwrap_or(THREAD_FAILED))
        }
    }
}

/// Create the native listener and report the port actually bound.
///
/// # Safety
///
/// Options and the certificate, key and NUL-terminated IP string it references
/// must be live through the call. The output pointers must be valid, writable,
/// and disjoint. The callback must remain callable until stop returns, never
/// unwind or call start/stop, and borrow rather than retain the supplied buffers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hestia_webtransport_start(
    options: *const Options,
    handle: *mut *mut Handle,
    bound_port: *mut u16,
) -> u32 {
    if options.is_null()
        || !options.is_aligned()
        || handle.is_null()
        || !handle.is_aligned()
        || bound_port.is_null()
        || !bound_port.is_aligned()
    {
        return INVALID_ARGUMENT;
    }
    // SAFETY: The caller provides a live, aligned Options through return.
    let options = unsafe { &*options };
    let Some(authorize) = options.authorize else {
        return INVALID_ARGUMENT;
    };
    if options.bind_ip.is_null()
        || options.certificate_pem.is_null()
        || options.private_key_pem.is_null()
        || !(1..=MAX_PEM).contains(&options.certificate_len)
        || !(1..=MAX_PEM).contains(&options.private_key_len)
    {
        return INVALID_ARGUMENT;
    }
    // SAFETY: These bounded, nonnull buffers and the NUL-terminated string are
    // caller-owned for the duration of this call.
    let (bind, cert, key) = unsafe {
        (
            CStr::from_ptr(options.bind_ip),
            slice::from_raw_parts(options.certificate_pem, options.certificate_len),
            slice::from_raw_parts(options.private_key_pem, options.private_key_len),
        )
    };
    let Some(ip) = bind.to_str().ok().and_then(|ip| ip.parse::<IpAddr>().ok()) else {
        return INVALID_ARGUMENT;
    };
    let Ok(certificate) = CertificateDer::pem_slice_iter(cert).collect::<Result<Vec<_>, _>>() else {
        return INVALID_IDENTITY;
    };
    let Ok(private_key) = PrivateKeyDer::from_pem_slice(key) else {
        return INVALID_IDENTITY;
    };
    if certificate.is_empty() {
        return INVALID_IDENTITY;
    }
    match start_worker(SocketAddr::new(ip, options.port), certificate, private_key, authorize) {
        Ok((listener, port)) => {
            // SAFETY: Both output locations are valid and disjoint by contract.
            unsafe {
                handle.write(Box::into_raw(Box::new(listener)));
                bound_port.write(port);
            }
            OK
        }
        Err(status) => status,
    }
}

/// Shut down the listener and wait for its callback thread to exit.
///
/// # Safety
///
/// A non-null handle must have come from a successful start and be consumed
/// exactly once. This function must be called from outside the callback thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hestia_webtransport_stop(handle: *mut Handle) {
    if handle.is_null() {
        return;
    }
    // SAFETY: The caller transfers ownership of the original allocation once.
    let Handle { shutdown, worker } = *unsafe { Box::from_raw(handle) };
    let _ = shutdown.send(());
    let _ = worker.join();
}
