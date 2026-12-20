use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hestia_crypto::ClientIdentity;
use hestia_webtransport::native::{CONTROL_PATH, Listener, paired_client};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use url::Url;
use web_transport::quinn::{ClientError, ConnectError, http::StatusCode};
use webtransport_control_spike::probe;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Default)]
struct FixturePairing {
    paired: AtomicBool,
    allow_route: AtomicBool,
}

async fn evaluate(ip: IpAddr, host: &ClientIdentity, player: &ClientIdentity, unknown: &ClientIdentity) -> Result<()> {
    let local = SocketAddr::new(ip, 0);
    let registry = Arc::new(FixturePairing::default());
    let lookup = registry.clone();
    let paired_cert = player.cert_der().to_vec();
    let listener = Listener::bind(
        local,
        vec![CertificateDer::from(host.cert_der().to_vec())],
        PrivatePkcs8KeyDer::from(host.key_der().to_vec()).into(),
        move |certificate, peer| {
            certificate == paired_cert
                && lookup.paired.load(Ordering::Acquire)
                && peer.is_none_or(|address| address.ip().is_loopback() && lookup.allow_route.load(Ordering::Acquire))
        },
    )?;
    let mut url = Url::parse(&format!("https://{}{CONTROL_PATH}", listener.local_addr()?))?;
    let (shutdown, stopping) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(listener.run(async {
        let _ = stopping.await;
    }));

    let client = paired_client(local, player, host.cert_der())?;
    assert!(
        client.connect(url.clone()).await.is_err(),
        "the fixture starts unpaired"
    );
    registry.paired.store(true, Ordering::Release);
    let wrong_pin = paired_client(local, player, unknown.cert_der())?;
    assert!(wrong_pin.connect(url.clone()).await.is_err());
    let unpaired = paired_client(local, unknown, host.cert_der())?;
    assert!(unpaired.connect(url.clone()).await.is_err());

    assert!(matches!(
        client.connect(url.clone()).await,
        Err(web_transport::Error::Client(ClientError::HttpError(ConnectError::ErrorStatus(response))))
            if response.status == StatusCode::FORBIDDEN
    ));
    registry.allow_route.store(true, Ordering::Release);
    url.set_path("/unused");
    assert!(matches!(
        client.connect(url.clone()).await,
        Err(web_transport::Error::Client(ClientError::HttpError(ConnectError::ErrorStatus(response))))
            if response.status == StatusCode::NOT_FOUND
    ));
    url.set_path(CONTROL_PATH);
    let session = client.connect(url.clone()).await?;
    assert!(probe(&session).await?);

    registry.allow_route.store(false, Ordering::Release);
    assert!(!probe(&session).await?);
    registry.allow_route.store(true, Ordering::Release);
    assert!(probe(&session).await?);
    registry.paired.store(false, Ordering::Release);
    assert!(!probe(&session).await?);
    assert!(
        client.connect(url).await.is_err(),
        "new connections see the same revocation"
    );
    session.close(0, "test complete");
    shutdown.send(()).map_err(|_| "listener stopped before shutdown")?;
    task.await?;
    println!(
        "IPv{}: live pairing, origin checks, authenticated status, and revocation passed",
        if ip.is_ipv6() { 6 } else { 4 },
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let host = ClientIdentity::generate()?;
    let player = ClientIdentity::generate()?;
    let unknown = ClientIdentity::generate()?;
    for ip in [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()] {
        tokio::time::timeout(Duration::from_secs(20), evaluate(ip, &host, &player, &unknown)).await??;
    }
    Ok(())
}
