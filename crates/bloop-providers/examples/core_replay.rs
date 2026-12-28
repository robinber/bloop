//! Streams a short synthetic PCM16LE clip through Bloop's Core adapter.
//! This diagnostic never opens Bloop, the microphone, Keychain, or the clipboard.

#![forbid(unsafe_code)]

use std::io::{self, Read as _};
use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use bloop_core::domain::AudioChunk;
use bloop_core::error::ProviderError;
use bloop_core::ports::ai::TranscriptionOptions;
use bloop_providers::build_core_transcriber;
use tokio::time::{Instant, sleep_until, timeout};

const LIMIT: u64 = 30 * 32_000;

fn main() -> io::Result<()> {
    let port = std::env::var("BLOOP_CORE_PORT")
        .map_err(io::Error::other)?
        .parse::<NonZeroU16>()
        .map_err(io::Error::other)?;
    let mut pcm = Vec::new();
    let size = io::stdin().lock().take(LIMIT + 1).read_to_end(&mut pcm)?;
    if size == 0 || !size.is_multiple_of(2) || size as u64 > LIMIT {
        return Err(io::Error::other(
            "Expected 1 sample to 30 s of 16 kHz PCM16LE",
        ));
    }
    let samples: Vec<_> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes(*pair)) / f32::from(i16::MAX))
        .collect();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(60), replay(port, &samples))
                .await?
                .map_err(|error| io::Error::other(format!("Core failure: {error:?}")))
        })
}

async fn replay(port: NonZeroU16, samples: &[f32]) -> Result<(), ProviderError> {
    let vocabulary = ["Tokio", "Tokyo", "Tailscale", "/doc"].map(String::from);
    let sample_rate = NonZeroU32::new(16_000).ok_or(ProviderError::InvalidResponse)?;
    let options = TranscriptionOptions {
        language: "fr",
        vocabulary: &vocabulary,
        replacements: &[],
        sample_rate,
    };
    let provider = if std::env::var("BLOOP_CORE_CORRECTION").as_deref() == Ok("1") {
        bloop_providers::build_correcting_core_transcriber(port)
    } else {
        build_core_transcriber(port)
    };
    let mut session = provider.start(options).await?;
    let mut deadline = Instant::now();
    for chunk in AudioChunk::split(samples, sample_rate) {
        deadline += Duration::from_micros(chunk.as_bytes().len() as u64 * 1_000_000 / 32_000);
        sleep_until(deadline).await;
        session.send_audio(&chunk).await?;
    }
    let finish = Instant::now();
    let transcript = session.finish().await?;
    let text = transcript.as_str();
    println!(
        "samples={} chars={} finish_ms={} tailscale={} tokio={} tokyo={} slash_doc={}",
        samples.len(),
        text.chars().count(),
        finish.elapsed().as_millis(),
        text.contains("Tailscale"),
        text.contains("Tokio"),
        text.contains("Tokyo"),
        text.contains("/doc")
    );
    Ok(())
}
