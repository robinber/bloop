use std::rc::Rc;

use tokio::runtime::Builder;

use super::{deliver, driver, release, transcript};
use crate::worker::fakes::settle;

/// The worker runs on another thread, so it can read the queue at any moment of the key release.
/// Here it runs inside `stop`, when the writer of the queue is already gone.
#[test]
fn the_end_mark_is_set_before_the_microphone_stops() {
    let runtime = Rc::new(
        Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap(),
    );
    let (mut driver, fake) = {
        let _guard = runtime.enter();
        driver()
    };
    let worker = Rc::clone(&runtime);
    driver.input.after_stop = Some(Box::new(move || worker.block_on(settle())));

    let generation = release(&mut driver);
    runtime.block_on(deliver(&mut driver, &fake));

    assert_eq!(driver.output.inserted, [(generation, transcript())]);
}
