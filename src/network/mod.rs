//! ACP v1 harness hosting over stdio, WebSocket and Streamable HTTP, plus optional A2A peers.

mod a2a;
mod client;
mod commands;
mod config;
mod context;
mod http;
mod http_client;
mod json;
mod opencode;
mod router;
mod rpc;
mod server;

pub use client::{NetworkClient, bridge_backend, bridge_stdio};
pub use config::{Endpoint, WorkspaceAlias};
pub use opencode::bridge as bridge_opencode;
pub use server::{serve, stdio};

pub(crate) type Result<T> = std::result::Result<T, NetworkError>;

#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    #[error("{0}")]
    Configuration(&'static str),
    #[error("ACP network handshake failed")]
    Handshake,
    #[error("ACP network connection closed")]
    Closed,
    #[error("ACP HTTPS event stream ended")]
    EventStreamEnded,
    #[error("ACP network connection closed with an unanswered request; its outcome may be unknown")]
    Interrupted,
    #[error("ACP network operation exceeded its deadline")]
    Timeout,
    #[error("ACP network message was invalid")]
    Protocol,
    #[error("ACP network IO failed")]
    Io(#[from] std::io::Error),
    #[error("ACP child did not stop cleanly")]
    ChildCleanup,
}

use self::json::Value;
use futures::SinkExt;
use std::{io, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};

const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

fn socket_limits() -> WebSocketConfig {
    let mut config = WebSocketConfig::default();
    config.read_buffer_size = 16 * 1024;
    config.write_buffer_size = 16 * 1024;
    config.max_write_buffer_size = crate::wire::MAX_FRAME + 32 * 1024;
    config.max_message_size = Some(crate::wire::MAX_FRAME - 1);
    config.max_frame_size = config.max_message_size;
    config
}

async fn socket_write(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    value: &Value,
) -> Result<()> {
    send(socket, Message::Text(value.to_string().into())).await
}

async fn send(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    message: Message,
) -> Result<()> {
    if message.len() >= crate::wire::MAX_FRAME {
        return Err(NetworkError::Protocol);
    }
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| NetworkError::Timeout)?
        .map_err(|_| NetworkError::Closed)
}

async fn flush(socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>) -> Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, socket.flush())
        .await
        .map_err(|_| NetworkError::Timeout)?
        .map_err(|_| NetworkError::Closed)
}

async fn transport_write(output: &mut (impl AsyncWrite + Unpin), value: &Value) -> Result<()> {
    tokio::time::timeout(
        WRITE_TIMEOUT,
        crate::wire::write(output, &value.to_string()),
    )
    .await
    .map_err(|_| NetworkError::Timeout)?
    .map_err(Into::into)
}

fn transport_io_error(error: NetworkError) -> io::Error {
    io::Error::other(error)
}
