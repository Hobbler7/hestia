//! Shared status exchange over native or browser WebTransport.

use std::io;
use web_transport::{RecvStream, SendStream, Session};
#[cfg(not(target_arch = "wasm32"))]
pub mod native;

#[cfg(all(not(target_arch = "wasm32"), feature = "hermes-abi"))]
pub mod abi;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Transport(#[from] web_transport::Error),
    #[error(transparent)]
    Message(#[from] io::Error),
}

type Result<T> = std::result::Result<T, Error>;

const STATUS: &[u8] = b"HESTIA/2 STATUS";
const READY: &[u8] = b"READY";
const DENIED: &[u8] = b"DENIED";
const UNSUPPORTED: &[u8] = b"UNSUPPORTED";
const MAX_MESSAGE: usize = 64;

async fn send_message(mut stream: SendStream, mut message: &[u8]) -> Result<()> {
    while !message.is_empty() {
        let written = stream.write(message).await?;
        if written == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero).into());
        }
        message = &message[written..];
    }
    stream.finish()?;
    Ok(())
}

async fn read_message(mut stream: RecvStream) -> Result<Vec<u8>> {
    let mut message = Vec::new();
    while let Some(chunk) = stream.read(MAX_MESSAGE - message.len() + 1).await? {
        if chunk.len() > MAX_MESSAGE - message.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "control message too long").into());
        }
        message.extend_from_slice(&chunk);
    }
    Ok(message)
}

pub async fn probe(session: &Session) -> Result<bool> {
    let (send, recv) = session.open_bi().await?;
    send_message(send, STATUS).await?;
    match read_message(recv).await?.as_slice() {
        READY => Ok(true),
        DENIED => Ok(false),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected control response").into()),
    }
}

pub async fn serve_status(session: &Session, is_paired: impl FnOnce() -> bool) -> Result<()> {
    let (send, recv) = session.accept_bi().await?;
    let message = read_message(recv).await?;
    let response = if !is_paired() {
        DENIED
    } else if message == STATUS {
        READY
    } else {
        UNSUPPORTED
    };
    send_message(send, response).await
}
