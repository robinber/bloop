use bloop_core::error::ProviderError;

use super::super::fakes::{Fake, Hints, LONG, RATE, Reply, Script};
use super::job;

#[tokio::test(start_paused = true)]
async fn the_language_and_the_dictionary_reach_the_first_session_and_the_replay() {
    let fake = Fake::default();
    let failing = Script {
        finish: Reply::Fail(ProviderError::Network),
        ..Script::default()
    };
    let mut speech = fake.sessions(&[failing], Script::default(), LONG);
    speech.language = "en".to_owned();
    speech.vocabulary = vec!["objc2".to_owned(), "Tokio".to_owned()];

    job(&fake, speech).await;

    let hints = || Hints {
        language: "en".to_owned(),
        vocabulary: vec!["objc2".to_owned(), "Tokio".to_owned()],
    };
    assert_eq!(fake.hints.take(), [hints(), hints()]);
    assert_eq!(fake.rates.take(), [RATE, RATE]);
}
