use super::{start_job, text};
use crate::session::{Command, Core, Event, FallbackReason, InsertOutcome, OrbView};

#[test]
fn insert_done_of_the_first_job_during_its_processing_is_ignored() {
    let mut core = Core::new();
    let first = start_job(&mut core);
    let second = start_job(&mut core);
    assert_eq!(core.handle(Event::TextReady(second, text("deux"))), vec![]);

    for outcome in [
        InsertOutcome::Landed,
        InsertOutcome::Fallback(FallbackReason::NotRead),
    ] {
        assert_eq!(core.handle(Event::InsertDone(first, outcome)), vec![]);
    }

    assert_eq!(
        core.handle(Event::TextReady(first, text("un"))),
        vec![Command::Insert(first, text("un"))]
    );
}

#[test]
fn a_second_text_of_a_generation_is_ignored() {
    let mut core = Core::new();
    let first = start_job(&mut core);
    let second = start_job(&mut core);
    assert_eq!(core.handle(Event::TextReady(second, text("deux"))), vec![]);
    assert_eq!(
        core.handle(Event::TextReady(first, text("un"))),
        vec![Command::Insert(first, text("un"))]
    );

    for generation in [first, second] {
        assert_eq!(
            core.handle(Event::TextReady(generation, text("autre"))),
            vec![]
        );
    }

    assert_eq!(
        core.handle(Event::InsertDone(
            first,
            InsertOutcome::Fallback(FallbackReason::NotRead)
        )),
        vec![
            Command::ShowOrb(OrbView::Card(text("un"))),
            Command::Insert(second, text("deux"))
        ]
    );
}
