//! WebSocket limits, the wait for a message, and transport errors shared by the speech providers.

use std::time::Duration;

use bloop_core::error::ProviderError;
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::{Bytes, Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::http;

/// The largest provider frame and message that the adapter accepts. It bounds the receive buffer.
pub(crate) const MAX_MESSAGE_SIZE: usize = 1 << 20;

/// The largest number of provider messages that one `send_audio` reads before it sends the audio.
/// Thus a flood of provider events cannot keep the send synchronous and block its time limit.
pub(crate) const DRAIN_LIMIT: usize = 64;

/// The silence after which [`receive`] sends a Ping.
const SILENCE: Duration = Duration::from_secs(5);

/// The time limit of the answer to that Ping. Any message counts as the answer.
const PING_LIMIT: Duration = Duration::from_secs(10);

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Waits for the next message of the provider.
///
/// A network that drops without a reset looks like a slow provider: the sends still succeed, and no message arrives.
/// A slow provider answers a Ping, as the WebSocket protocol requires, and keeps the time limit of the caller.
///
/// # Errors
///
/// `Network` when the provider does not answer a Ping: the connection is lost.
pub(crate) async fn receive<S>(
    ws: &mut WebSocketStream<S>,
) -> Result<Option<Result<Message, WsError>>, ProviderError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Ok(item) = timeout(SILENCE, ws.next()).await {
        return Ok(item);
    }
    let answer = async {
        ws.send(Message::Ping(Bytes::new()))
            .await
            .map_err(transport_error)?;
        Ok(ws.next().await)
    };
    timeout(PING_LIMIT, answer).await.unwrap_or_else(|_| {
        tracing::warn!("the provider does not answer a ping, the connection is lost");
        Err(ProviderError::Network)
    })
}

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

#[cfg(test)]
mod tests {
    use bloop_core::error::ProviderError;
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio::io::{DuplexStream, duplex};
    use tokio::time::{Duration, Instant, timeout};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::Role;

    use super::{PING_LIMIT, SILENCE, receive};

    /// Returns the client side and the provider side of a connection in memory.
    async fn connect() -> (WebSocketStream<DuplexStream>, WebSocketStream<DuplexStream>) {
        let (client, provider) = duplex(1024);
        (
            WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            WebSocketStream::from_raw_socket(provider, Role::Server, None).await,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn a_provider_that_does_not_answer_a_ping_is_a_lost_connection() {
        let (mut client, _provider) = connect().await;
        let started = Instant::now();

        let item = receive(&mut client).await;

        assert_eq!(item.err(), Some(ProviderError::Network));
        assert_eq!(started.elapsed(), SILENCE + PING_LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_provider_that_answers_pings_can_send_its_text_later() {
        let (mut client, mut provider) = connect().await;
        let slow = async {
            // The provider answers each Ping that it reads.
            let pings = async { while provider.next().await.is_some() {} };
            assert!(timeout(Duration::from_secs(50), pings).await.is_err());
            provider.send(Message::text("text")).await.unwrap();
        };
        let wait = async {
            loop {
                let message = receive(&mut client).await.unwrap().unwrap().unwrap();
                if !message.is_pong() {
                    return message;
                }
            }
        };

        let (message, ()) = tokio::join!(wait, slow);

        assert_eq!(message, Message::text("text"));
    }
}
