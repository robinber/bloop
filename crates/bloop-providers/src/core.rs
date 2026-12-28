//! Core streaming dictation over a local connection or an SSH tunnel.

use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU64, Ordering};

use bloop_core::dictionary::Replacement;
use bloop_core::domain::{AudioChunk, Transcript};
use bloop_core::error::ProviderError;
use bloop_core::ports::ai::{BoxFuture, Transcriber, TranscriptionOptions, TranscriptionSession};
use futures_util::{FutureExt as _, SinkExt as _, StreamExt as _};
use serde::Deserialize;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::websocket::{DRAIN_LIMIT, MAX_MESSAGE_SIZE, Socket, receive, transport_error};

/// The default local port of the server, or of the SSH tunnel to it.
const PORT: NonZeroU16 = match NonZeroU16::new(8765) {
    Some(port) => port,
    None => NonZeroU16::MIN,
};

/// The `[lexis]` table of the settings file: the transcription by a Lexis server.
/// A missing key has its default value.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LexisConfig {
    /// `true` when the Lexis server transcribes instead of the provider of `[transcriber]`.
    pub enabled: bool,
    /// The local port of the server, or of the SSH tunnel to it.
    pub port: NonZeroU16,
    /// `true` to ask the server to correct the transcript.
    pub proofread: bool,
}

impl LexisConfig {
    /// The commented `[lexis]` table with its default values, for the settings template.
    #[must_use]
    pub fn template() -> &'static str {
        TEMPLATE
    }
}

impl Default for LexisConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: PORT,
            proofread: false,
        }
    }
}

/// The commented `[lexis]` table of the settings template. It gives the default values.
const TEMPLATE: &str = r#"[lexis]
enabled = false               # Lexis transcribes instead of [transcriber]: "Transcription" in the menu.
port = 8765                   # The local port of the Lexis server, or of the SSH tunnel to it.
proofread = false             # The correction by the Lexis server. The server needs a correction model.
"#;

pub(crate) struct Core {
    pub(crate) port: NonZeroU16,
    pub(crate) correction: bool,
}

impl Transcriber for Core {
    fn start<'a>(
        &'a self,
        options: TranscriptionOptions<'a>,
    ) -> BoxFuture<'a, Result<Box<dyn TranscriptionSession>, ProviderError>> {
        Box::pin(async move {
            if options.language != "fr" || options.sample_rate.get() != 16_000 {
                return Err(ProviderError::InvalidResponse);
            }
            let session = Session::open(
                self.port,
                options.vocabulary,
                options.replacements,
                self.correction,
            )
            .await?;
            Ok(Box::new(session) as Box<dyn TranscriptionSession>)
        })
    }
}

/// One socket owns one dictation. Dropping it cancels any unfinished request.
struct Session {
    ws: Socket,
    id: String,
    samples: u64,
    correction: bool,
}

impl Session {
    async fn open(
        port: NonZeroU16,
        vocabulary: &[String],
        replacements: &[Replacement],
        correction: bool,
    ) -> Result<Self, ProviderError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = format!("bloop-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let url = format!("ws://127.0.0.1:{port}/v1/dictation");
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_MESSAGE_SIZE));
        let mut request = serde_json::json!({
            "op": "open", "id": id, "mode": "clean", "profile": "codex",
            "correction": correction, "dictionary": vocabulary,
            "first_preview_ms": 240, "preview_ms": 480,
        });
        // A server without replacements rejects the field, so it goes only with pairs.
        if !replacements.is_empty() {
            request["replacements"] = replacements
                .iter()
                .map(|pair| serde_json::json!({"heard": pair.heard, "written": pair.written}))
                .collect();
        }
        let request = request.to_string();
        if request.len() > 65_536 {
            return Err(ProviderError::InvalidResponse);
        }
        let (mut ws, _) = connect_async_with_config(url, Some(config), true)
            .await
            .map_err(transport_error)?;
        ws.send(Message::text(request))
            .await
            .map_err(transport_error)?;
        let mut session = Self {
            ws,
            id,
            samples: 0,
            correction,
        };
        match session.read().await? {
            Event::Opened {
                mode,
                correction: enabled,
                dictionary_size,
                replacement_count,
            } if mode == "clean"
                && enabled == correction
                && dictionary_size == vocabulary.len()
                && replacement_count == replacements.len() =>
            {
                Ok(session)
            }
            _ => Err(ProviderError::InvalidResponse),
        }
    }

    async fn read(&mut self) -> Result<Event, ProviderError> {
        loop {
            if let Some(event) = decode(receive(&mut self.ws).await?, &self.id)? {
                return Ok(event);
            }
        }
    }

    /// Keep up with partials and detect a failed connection during recording.
    fn drain(&mut self) -> Result<(), ProviderError> {
        for _ in 0..DRAIN_LIMIT {
            let Some(item) = self.ws.next().now_or_never() else {
                break;
            };
            match decode(item, &self.id)? {
                None | Some(Event::Preview | Event::Commit) => {}
                _ => return Err(ProviderError::InvalidResponse),
            }
        }
        Ok(())
    }
}

impl TranscriptionSession for Session {
    fn send_audio<'a>(
        &'a mut self,
        chunk: &'a AudioChunk,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            self.drain()?;
            let pcm = chunk.as_bytes();
            if pcm.len() > 32_768 {
                return Err(ProviderError::InvalidResponse);
            }
            self.ws
                .send(Message::binary(pcm.to_vec()))
                .await
                .map_err(transport_error)?;
            self.samples += (pcm.len() / 2) as u64;
            Ok(())
        })
    }

    fn finish(mut self: Box<Self>) -> BoxFuture<'static, Result<Transcript, ProviderError>> {
        Box::pin(async move {
            self.ws
                .send(Message::text(r#"{"op":"finish"}"#))
                .await
                .map_err(transport_error)?;
            // A review event, a missing segment or a partial reply must never reach paste.
            let raw = loop {
                match self.read().await? {
                    Event::Preview | Event::Commit => {}
                    Event::Raw {
                        needs_review: false,
                        text,
                    } => break text,
                    _ => return Err(ProviderError::InvalidResponse),
                }
            };
            let Event::Final { text, status } = self.read().await? else {
                return Err(ProviderError::InvalidResponse);
            };
            let corrected = self.correction && status.as_deref() == Some("ok");
            if status.as_deref() == Some("needs_review")
                || (self.correction && status.is_none())
                || (!corrected && text != raw)
                || (corrected && (text.trim().is_empty() || raw.trim().is_empty()))
                || !matches!(self.read().await?, Event::End { end } if end == self.samples)
            {
                return Err(ProviderError::InvalidResponse);
            }
            tracing::info!(
                samples = self.samples,
                corrected,
                changed = text != raw,
                "Core completed the dictation"
            );
            Ok(Transcript::new(text))
        })
    }
}

#[derive(Deserialize)]
struct Reply {
    id: String,
    #[serde(flatten)]
    event: Event,
}

/// Unsupported events, including error and review, fail the session.
/// Never derive Debug here. The service supplies arbitrary text.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Opened {
        mode: String,
        correction: bool,
        dictionary_size: usize,
        /// The server gives the count only when the request carried pairs.
        #[serde(default)]
        replacement_count: usize,
    },
    Preview,
    Commit,
    Raw {
        needs_review: bool,
        text: String,
    },
    Final {
        text: String,
        status: Option<String>,
    },
    End {
        end: u64,
    },
}

fn decode(
    item: Option<Result<Message, WsError>>,
    id: &str,
) -> Result<Option<Event>, ProviderError> {
    match item {
        Some(Ok(Message::Text(text))) => {
            let reply: Reply =
                serde_json::from_str(&text).map_err(|_| ProviderError::InvalidResponse)?;
            if reply.id != id {
                return Err(ProviderError::InvalidResponse);
            }
            Ok(Some(reply.event))
        }
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(None),
        Some(Ok(Message::Binary(_) | Message::Frame(_))) => Err(ProviderError::InvalidResponse),
        Some(Ok(Message::Close(_))) | None => Err(ProviderError::Network),
        Some(Err(error)) => Err(transport_error(error)),
    }
}

#[cfg(test)]
mod tests;
