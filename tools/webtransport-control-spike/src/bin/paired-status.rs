//! Explicit host-facing probe for the experimental status transport.

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use hestia_core::HestiaClient;
use hestia_core::api::HestiaApi;
use hestia_core::nvhttp::NvHttpClient;
use webtransport_control_spike::paired_endpoint::{Result, connect};

const WEBTRANSPORT_BUDGET: Duration = Duration::from_millis(750);
const GAMESTREAM_DELAY: Duration = Duration::from_millis(50);

#[derive(Debug, PartialEq, Eq)]
enum StatusTransport {
    WebTransport,
    GameStream,
}

async fn webtransport_status(client: &NvHttpClient, endpoint: SocketAddr) -> Result<()> {
    let session = connect(client, endpoint).await?;
    let result = hestia_webtransport::probe(&session).await;
    session.close(0, "status probe complete");
    if !result? {
        return Err("status denied by Hermes".into());
    }
    Ok(())
}

fn gamestream_status(mut client: NvHttpClient) -> Result<()> {
    if !client.server_info()?.paired {
        return Err("GameStream status reports this client is not paired".into());
    }
    Ok(())
}

async fn race_status(
    webtransport: impl Future<Output = Result<()>>,
    gamestream: impl Future<Output = Result<()>>,
) -> Result<StatusTransport> {
    let mut webtransport = std::pin::pin!(webtransport);
    let mut gamestream = std::pin::pin!(gamestream);

    // A quick QUIC response avoids the extra HTTPS request. A quick error skips
    // the delay. A silent UDP path can hold up HTTPS only for this head start.
    match tokio::time::timeout(GAMESTREAM_DELAY, &mut webtransport).await {
        Ok(Ok(())) => return Ok(StatusTransport::WebTransport),
        Ok(Err(error)) => return finish_gamestream(gamestream.await, error),
        Err(_) => {}
    }

    tokio::select! {
        biased;
        status = &mut webtransport => match status {
            Ok(()) => Ok(StatusTransport::WebTransport),
            Err(error) => finish_gamestream(gamestream.await, error),
        },
        status = &mut gamestream => match status {
            Ok(()) => Ok(StatusTransport::GameStream),
            Err(https_error) => match webtransport.await {
                Ok(()) => Ok(StatusTransport::WebTransport),
                Err(udp_error) => finish_gamestream(Err(https_error), udp_error),
            },
        },
    }
}

fn finish_gamestream(
    status: Result<()>,
    udp_error: Box<dyn std::error::Error + Send + Sync>,
) -> Result<StatusTransport> {
    status.map(|()| StatusTransport::GameStream).map_err(|https_error| {
        format!("WebTransport status failed: {udp_error}; GameStream status failed: {https_error}").into()
    })
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (Some(data_dir), Some(host), None) = (args.next(), args.next(), args.next()) else {
        return Err("usage: paired-status HESTIA_DATA_DIR HOST_ID (from hestia list)".into());
    };
    let data_dir = PathBuf::from(data_dir);
    if !data_dir.join("identity.json").is_file() {
        return Err("Hestia data directory has no existing paired-client identity".into());
    }
    let hestia = HestiaClient::open(data_dir)?;
    let host = hestia.host(host.to_str().ok_or("host ID must be UTF-8")?)?;
    let client = hestia.nvhttp(&host);
    if !client.is_pinned() {
        return Err("pair this host with Hestia before running the probe".into());
    }

    let discovery_started = Instant::now();
    let endpoint = HestiaApi::new(&client).webtransport_control_endpoint();
    println!("Capability discovery: {:.1} ms", elapsed_ms(discovery_started));
    match endpoint {
        Ok(Some(endpoint)) => {
            let started = Instant::now();
            let fallback_client = hestia.nvhttp(&host);
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let status = runtime.block_on(async {
                race_status(
                    async {
                        tokio::time::timeout(WEBTRANSPORT_BUDGET, webtransport_status(&client, endpoint))
                            .await
                            .map_err(|_| format!("exceeded {} ms", WEBTRANSPORT_BUDGET.as_millis()))?
                    },
                    async { tokio::task::spawn_blocking(move || gamestream_status(fallback_client)).await? },
                )
                .await
            });
            // A losing HTTPS call may already be running on a blocking thread.
            // This CLI can report the result and exit without waiting for it.
            runtime.shutdown_background();
            let selected = match status? {
                StatusTransport::WebTransport => "WebTransport",
                StatusTransport::GameStream => "GameStream",
            };
            println!("Paired {selected} status ready in {:.1} ms", elapsed_ms(started));
            return Ok(());
        }
        Ok(None) => println!("Hermes did not advertise a supported WebTransport endpoint"),
        Err(error) => println!("Capability discovery failed: {error}"),
    }

    let fallback_started = Instant::now();
    gamestream_status(client)?;
    println!(
        "Paired GameStream status ready in {:.1} ms",
        elapsed_ms(fallback_started)
    );
    Ok(())
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    #[tokio::test]
    async fn ready_webtransport_avoids_the_fallback_call() {
        let result = race_status(ready(Ok(())), async { panic!("unexpected HTTPS call") }).await;
        assert_eq!(result.unwrap(), StatusTransport::WebTransport);
    }

    #[tokio::test]
    async fn fast_webtransport_error_can_use_game_stream() {
        let result = race_status(ready(Err("denied".into())), ready(Ok(()))).await;
        assert_eq!(result.unwrap(), StatusTransport::GameStream);
    }

    #[tokio::test]
    async fn silent_udp_does_not_block_a_successful_https_response() {
        let result = tokio::time::timeout(Duration::from_secs(2), race_status(pending(), ready(Ok(()))))
            .await
            .unwrap();
        assert_eq!(result.unwrap(), StatusTransport::GameStream);
    }

    #[tokio::test]
    async fn https_failure_does_not_end_an_in_flight_webtransport_request() {
        let (finished, wait) = tokio::sync::oneshot::channel();
        let result = race_status(async { Ok(wait.await?) }, async {
            finished.send(()).unwrap();
            Err("HTTPS failed".into())
        })
        .await;
        assert_eq!(result.unwrap(), StatusTransport::WebTransport);
    }

    #[tokio::test]
    async fn reports_both_failures_when_neither_transport_is_ready() {
        let result = race_status(ready(Err("denied".into())), ready(Err("unpaired".into()))).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains("WebTransport status failed: denied"));
        assert!(message.contains("GameStream status failed: unpaired"));
    }
}
