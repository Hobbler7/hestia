#![cfg(not(target_arch = "wasm32"))]

use std::ffi::c_char;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::ptr::{null, null_mut};
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hestia_crypto::ClientIdentity;
use hestia_webtransport::abi::{Handle, Options, hestia_webtransport_start, hestia_webtransport_stop};
use hestia_webtransport::native::{CONTROL_PATH, paired_client};
use hestia_webtransport::probe;

static CERTIFICATE: OnceLock<Vec<u8>> = OnceLock::new();
static ALLOW_PEER: AtomicBool = AtomicBool::new(true);

extern "C" fn authorize(certificate: *const u8, certificate_len: usize, peer: *const c_char, peer_len: usize) -> u8 {
    // SAFETY: The ABI passes a nonempty DER buffer for this callback only.
    let certificate = unsafe { slice::from_raw_parts(certificate, certificate_len) };
    if CERTIFICATE
        .get()
        .is_none_or(|expected| expected.as_slice() != certificate)
    {
        return 0;
    }
    if peer.is_null() {
        return u8::from(peer_len == 0);
    }
    // SAFETY: The ABI passes the peer bytes for the duration of this callback.
    let peer = unsafe { slice::from_raw_parts(peer.cast::<u8>(), peer_len) };
    let address = std::str::from_utf8(peer)
        .ok()
        .and_then(|peer| peer.parse::<SocketAddr>().ok());
    u8::from(
        address.is_some_and(|address| address.ip().to_canonical().is_loopback()) && ALLOW_PEER.load(Ordering::Acquire),
    )
}

struct RunningListener(*mut Handle);

impl Drop for RunningListener {
    fn drop(&mut self) {
        // SAFETY: This guard owns the unique listener handle.
        unsafe { hestia_webtransport_stop(self.0) };
    }
}

#[tokio::test(flavor = "current_thread")]
async fn abi_reports_bind_failures_and_runs_until_stopped() {
    let host = ClientIdentity::generate().unwrap();
    let player = ClientIdentity::generate().unwrap();
    CERTIFICATE.set(player.cert_der().to_vec()).unwrap();
    let certificate = host.cert_pem();
    let key = host.key_pem();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut options = Options {
        bind_ip: c"::".as_ptr(),
        port: socket.local_addr().unwrap().port(),
        certificate_pem: certificate.as_ptr(),
        certificate_len: certificate.len(),
        private_key_pem: key.as_ptr(),
        private_key_len: key.len(),
        authorize: Some(authorize),
    };
    let mut handle = null_mut();
    let mut port = 999;
    // SAFETY: Options and both disjoint outputs remain live. Null is rejected.
    assert_eq!(unsafe { hestia_webtransport_start(null(), &mut handle, &mut port) }, 1);
    // SAFETY: Options and all referenced buffers remain valid through the call.
    assert_eq!(
        unsafe { hestia_webtransport_start(&options, &mut handle, &mut port) },
        3
    );
    assert!(handle.is_null());
    assert_eq!(port, 999);
    drop(socket);

    options.port = 0;
    // SAFETY: Options and all referenced buffers remain valid through the call.
    assert_eq!(
        unsafe { hestia_webtransport_start(&options, &mut handle, &mut port) },
        0
    );
    assert!(!handle.is_null());
    let listener = RunningListener(handle);
    drop(certificate);
    drop(key);

    tokio::time::timeout(Duration::from_secs(10), async {
        let local = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0);
        let client = paired_client(local, &player, host.cert_der()).unwrap();
        let url = format!("https://127.0.0.1:{port}{CONTROL_PATH}").parse().unwrap();
        let session = client.connect(url).await.unwrap();
        assert!(probe(&session).await.unwrap());
        ALLOW_PEER.store(false, Ordering::Release);
        assert!(!probe(&session).await.unwrap());
        session.close(0, "ABI test complete");
    })
    .await
    .unwrap();

    let started = Instant::now();
    drop(listener);
    assert!(started.elapsed() < Duration::from_secs(3));
    let _rebound = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
}
