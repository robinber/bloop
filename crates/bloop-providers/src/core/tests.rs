use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use bloop_core::dictionary::Replacement;
use bloop_core::domain::AudioChunk;
use bloop_core::error::ProviderError;
use bloop_core::ports::ai::{Transcriber, TranscriptionOptions};
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, accept_async};
use tracing::instrument::WithSubscriber as _;

use super::decode;
use crate::build_core_transcriber;
use crate::test_log::{Log, install_fallback};

const RATE: NonZeroU32 = NonZeroU32::new(16_000).unwrap();
const PRIVATE: &str = "private-core-sentinel";
const LIMIT: Duration = Duration::from_secs(3);

type Peer = WebSocketStream<TcpStream>;

fn options(vocabulary: &[String]) -> TranscriptionOptions<'_> {
    TranscriptionOptions {
        language: "fr",
        vocabulary,
        replacements: &[],
        sample_rate: RATE,
    }
}

async fn listen() -> (Box<dyn Transcriber>, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
    (build_core_transcriber(port), listener)
}

async fn message(peer: &mut Peer) -> Value {
    let msg = peer.next().await.unwrap().unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}

async fn emit(peer: &mut Peer, id: &Value, mut event: Value) {
    event["id"] = id.clone();
    peer.send(Message::text(event.to_string())).await.unwrap();
}

async fn open(listener: TcpListener, vocabulary: &[&str]) -> (Peer, Value) {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut peer = accept_async(tcp).await.unwrap();
    let request = message(&mut peer).await;
    let id = request["id"].clone();
    assert!(id.as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(
        request,
        json!({
            "op":"open","id":id,"mode":"clean","profile":"codex","correction":false,
            "dictionary":vocabulary, "first_preview_ms":240,"preview_ms":480,
        })
    );
    emit(
        &mut peer,
        &id,
        json!({
            "kind":"opened","mode":"clean","correction":false,"dictionary_size":vocabulary.len()
        }),
    )
    .await;
    (peer, id)
}

#[tokio::test]
async fn ordered_pcm_and_dictionary_reach_core_and_only_complete_text_returns() {
    install_fallback();
    let log = Log::default();
    let (transcriber, listener) = listen().await;
    let server = async {
        let (mut peer, id) = open(listener, &[PRIVATE, "Tokio"]).await;
        for (index, chunk) in AudioChunk::split(&[0.5; 1700], RATE).enumerate() {
            let frame = peer.next().await.unwrap().unwrap();
            assert!(frame.is_binary());
            assert_eq!(frame.into_data().as_ref(), chunk.as_bytes());
            let kind = if index == 0 { "preview" } else { "commit" };
            emit(&mut peer, &id, json!({"kind":kind,"text":"partial"})).await;
        }
        assert_eq!(message(&mut peer).await, json!({"op":"finish"}));
        emit(
            &mut peer,
            &id,
            json!({"kind":"raw","needs_review":false,"text":PRIVATE}),
        )
        .await;
        emit(&mut peer, &id, json!({"kind":"final","text":PRIVATE})).await;
        emit(&mut peer, &id, json!({"kind":"end","end":1700})).await;
    };
    let client = async {
        let mut session = transcriber
            .start(options(&[PRIVATE.to_owned(), "Tokio".to_owned()]))
            .await
            .unwrap();
        for chunk in AudioChunk::split(&[0.5; 1700], RATE) {
            session.send_audio(&chunk).await.unwrap();
        }
        assert_eq!(session.finish().await.unwrap().as_str(), PRIVATE);
    };
    timeout(LIMIT, async {
        tokio::join!(client.with_subscriber(log.clone()), server)
    })
    .await
    .unwrap();
    assert!(log.text().contains("Core completed"));
    assert!(!log.text().contains(PRIVATE));
}

#[tokio::test]
async fn review_missing_end_or_mismatched_sample_count_never_produces_a_transcript() {
    for (review, end) in [(true, Some(0)), (false, Some(1)), (false, None)] {
        let (transcriber, listener) = listen().await;
        let server = async {
            let (mut peer, id) = open(listener, &[]).await;
            assert_eq!(message(&mut peer).await, json!({"op":"finish"}));
            emit(
                &mut peer,
                &id,
                json!({"kind":"raw","text":"incomplete","needs_review":review}),
            )
            .await;
            if !review {
                emit(&mut peer, &id, json!({"kind":"final","text":"incomplete"})).await;
                if let Some(end) = end {
                    emit(&mut peer, &id, json!({"kind":"end","end":end})).await;
                }
            }
        };
        let client = async {
            let session = transcriber.start(options(&[])).await.unwrap();
            let error = session.finish().await.unwrap_err();
            assert_eq!(
                error,
                if end.is_some() {
                    ProviderError::InvalidResponse
                } else {
                    ProviderError::Network
                }
            );
        };
        timeout(LIMIT, async { tokio::join!(client, server) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn only_requested_successful_proofreading_can_change_the_text() {
    for (enabled, status, text, accept) in [
        (true, "ok", "Edited", true),
        (false, "ok", "Edited", false),
        (true, "unavailable", PRIVATE, true),
        (true, "unavailable", "Edited", false),
        (true, "ok", "", false),
        (true, "needs_review", PRIVATE, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
        let provider = if enabled {
            crate::build_correcting_core_transcriber(port)
        } else {
            build_core_transcriber(port)
        };
        let server = async {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(tcp).await.unwrap();
            let open = message(&mut peer).await;
            assert_eq!(open["correction"], enabled);
            let id = &open["id"];
            emit(
                &mut peer,
                id,
                json!({"kind":"opened","mode":"clean","correction":enabled,"dictionary_size":0}),
            )
            .await;
            assert_eq!(message(&mut peer).await, json!({"op":"finish"}));
            emit(
                &mut peer,
                id,
                json!({"kind":"raw","needs_review":false,"text":PRIVATE}),
            )
            .await;
            emit(
                &mut peer,
                id,
                json!({"kind":"final","status":status,"text":text}),
            )
            .await;
            emit(&mut peer, id, json!({"kind":"end","end":0})).await;
        };
        let client = async {
            let session = provider.start(options(&[])).await.unwrap();
            let result = session.finish().await;
            if accept {
                assert_eq!(result.unwrap().as_str(), text);
            } else {
                assert_eq!(result.unwrap_err(), ProviderError::InvalidResponse);
            }
        };
        timeout(LIMIT, async { tokio::join!(client, server) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_closed_port_or_a_connection_that_ends_before_the_handshake_is_a_network_failure() {
    let (transcriber, listener) = listen().await;
    // An SSH tunnel accepts the connection, then closes it when the server does not run.
    let server = async { drop(listener.accept().await.unwrap()) };
    let client = async { transcriber.start(options(&[])).await.err() };
    let (error, ()) = timeout(LIMIT, async { tokio::join!(client, server) })
        .await
        .unwrap();
    assert_eq!(error, Some(ProviderError::Network));

    drop(listener);
    let error = timeout(LIMIT, transcriber.start(options(&[])))
        .await
        .unwrap()
        .err();
    assert_eq!(error, Some(ProviderError::Network));
}

#[tokio::test]
async fn dropping_a_session_cancels_the_connection() {
    let (transcriber, listener) = listen().await;
    let server = async {
        let (mut peer, _) = open(listener, &[]).await;
        assert!(matches!(
            peer.next().await,
            None | Some(Err(_) | Ok(Message::Close(_)))
        ));
    };
    let client = async {
        drop(transcriber.start(options(&[])).await.unwrap());
    };
    timeout(LIMIT, async { tokio::join!(client, server) })
        .await
        .unwrap();
}

#[test]
fn rejects_stale_review_and_error_events_without_logging_provider_text() {
    install_fallback();
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    for event in [
        json!({"kind":"preview","id":"other","text":PRIVATE}),
        json!({"kind":"review","id":"this","text":PRIVATE}),
        json!({"kind":"error","id":null,"message":PRIVATE}),
        json!({"kind":PRIVATE,"id":"this"}),
    ] {
        let message = Message::text(event.to_string());
        assert!(matches!(
            decode(Some(Ok(message)), "this"),
            Err(ProviderError::InvalidResponse)
        ));
    }
    assert!(!log.text().contains(PRIVATE));
}

#[tokio::test]
async fn replacements_reach_core_and_their_count_must_come_back() {
    install_fallback();
    let pairs = [Replacement {
        heard: PRIVATE.to_owned(),
        written: "Tokio".to_owned(),
    }];
    for (count, accepted) in [(json!(1), true), (json!(0), false), (Value::Null, false)] {
        let (transcriber, listener) = listen().await;
        let server = async {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(tcp).await.unwrap();
            let request = message(&mut peer).await;
            assert_eq!(
                request["replacements"],
                json!([{"heard": PRIVATE, "written": "Tokio"}])
            );
            let mut opened = json!({
                "kind":"opened","mode":"clean","correction":false,"dictionary_size":0
            });
            if !count.is_null() {
                opened["replacement_count"] = count.clone();
            }
            emit(&mut peer, &request["id"], opened).await;
            peer
        };
        let client = async {
            let options = TranscriptionOptions {
                replacements: &pairs,
                ..options(&[])
            };
            transcriber.start(options).await.map(|_| ())
        };
        let (result, _peer) = timeout(LIMIT, async { tokio::join!(client, server) })
            .await
            .unwrap();
        if accepted {
            assert_eq!(result, Ok(()), "{count}");
        } else {
            assert_eq!(result, Err(ProviderError::InvalidResponse), "{count}");
        }
    }
}

#[tokio::test]
async fn a_session_without_replacements_sends_no_replacement_field() {
    install_fallback();
    let (transcriber, listener) = listen().await;
    let client = async { transcriber.start(options(&[])).await.map(|_| ()) };
    // `open` compares the whole request, which has no `replacements` key.
    let (result, _peer) = timeout(LIMIT, async { tokio::join!(client, open(listener, &[])) })
        .await
        .unwrap();
    assert_eq!(result, Ok(()));
}
