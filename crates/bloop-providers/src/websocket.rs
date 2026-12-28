//! WebSocket limits and transport errors shared by the speech providers.

use bloop_core::error::ProviderError;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::http;

/// The largest provider frame and message that the adapter accepts. It bounds the receive buffer.
pub(crate) const MAX_MESSAGE_SIZE: usize = 1 << 20;

/// The largest number of provider messages that one `send_audio` reads before it sends the audio.
/// Thus a flood of provider events cannot keep the send synchronous and block its time limit.
pub(crate) const DRAIN_LIMIT: usize = 64;

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Maps a WebSocket error without a log of its content: an HTTP refusal contains the response headers and body.
pub(crate) fn transport_error(error: WsError) -> ProviderError {
    match error {
        WsError::Http(response) => {
            let status = response.status().as_u16();
            tracing::warn!(status, "the provider refused the connection");
            http::status_error(status)
        }
        WsError::Io(_)
        | WsError::Tls(_)
        | WsError::ConnectionClosed
        | WsError::AlreadyClosed
        | WsError::WriteBufferFull(_)
        | WsError::Url(_)
        | WsError::Protocol(
            ProtocolError::HandshakeIncomplete | ProtocolError::ResetWithoutClosingHandshake,
        ) => {
            tracing::warn!("the provider connection failed");
            ProviderError::Network
        }
        WsError::Protocol(_)
        | WsError::Capacity(_)
        | WsError::Utf8(_)
        | WsError::AttackAttempt
        | WsError::HttpFormat(_) => {
            tracing::warn!("the provider broke the WebSocket protocol");
            ProviderError::InvalidResponse
        }
    }
}
