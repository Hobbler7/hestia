//! Connect only to the UDP address authorized by a paired HTTPS response.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use hestia_core::nvhttp::NvHttpClient;
use hestia_webtransport::native::{CONTROL_PATH, paired_client};
use web_transport::Session;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub async fn connect(client: &NvHttpClient, endpoint: SocketAddr) -> Result<Session> {
    let pin = client.server_cert().ok_or("host has no paired certificate")?;
    if let SocketAddr::V6(address) = endpoint
        && address.scope_id() != 0
    {
        return Err("the URL library does not support scoped IPv6 addresses".into());
    }
    let local = match endpoint {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    };
    let transport = paired_client(local, client.identity(), pin)?;
    let url = format!("https://{endpoint}{CONTROL_PATH}").parse()?;
    Ok(transport.connect(url).await?)
}
