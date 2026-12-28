# Architecture

Bloop is a personal macOS dictation app. It uses Rust, native AppKit, and a direct connection to Mistral by default. The settings can select a Lexis speech server instead.
The interface is a menu bar item and a small indicator, the orb. There is no window, no web view, and no application server.

This document describes the crates, the runtime, the invariants, and the limits of the current implementation.
For each invariant, it names the component that enforces it and the tests that check it. Exact types and signatures are in the source.

## Terms

| Term | Meaning |
| --- | --- |
| Dictation key | Right Command, held during speech input |
| Hold threshold | The minimum hold time before the orb opens and the capture starts: `hold_ms`, 220 ms by default |
| Capture | The microphone recording, from the hold threshold to key release, cancellation, or failure |
| Job | The work after the capture: transcription completion, correction, and paste |
| Generation | The number that identifies one dictation; the core ignores events of an unknown or cancelled generation |
| Settings snapshot | The settings, and the objects built from them, that one generation uses |
| Transcript | The complete text that the speech provider returns after the audio ends |
| Final text | The text that Bloop pastes: the corrected text or the raw transcript |
| Target check | The checks before the paste: same frontmost process, no new input, no secure input |
| Landed | The result when the target reads the clipboard item after the paste command |
| Fallback card | The orb view that shows the final text when a paste is not possible |
| Core | The pure state machine in `bloop-core` that receives events and returns commands |
| Driver | The `bloop-app` component that gives events to the core and executes its commands |
| Hub | The `bloop-app` component that owns the settings files and the snapshots |
| Port | A trait in `bloop-core` that an adapter implements |
| Adapter | The implementation of a port for a provider or a system API |

## Crates

```text
                    bloop-app
                  /     |     \
        bloop-macos bloop-audio bloop-providers
                  \     |     /
                    bloop-core
```

- `bloop-core` has no I/O, no async runtime, and no platform API. Its only external dependency is `secrecy`.
- `bloop-macos`, `bloop-audio`, and `bloop-providers` do not depend on each other.
- `bloop-app` builds the adapters from the settings and connects them to the driver.
- HTTP, WebSocket, and vendor-specific code stay in `bloop-providers`.
- Only `bloop-macos` contains `unsafe` code. Its approved surfaces are in [AGENTS.md](../AGENTS.md). The other crates have `#![forbid(unsafe_code)]`.
- The AI ports return `BoxFuture`, so that the settings select the adapter at run time through trait objects.

### Source map

| Crate | Modules |
| --- | --- |
| `bloop-core` | `domain`: audio and text types; `session`: events, commands, and job order; `ports/ai` and `ports/platform`: the traits; `error`: typed failures; `pipeline`: ordered text steps; `steps/`: `LlmRefine`, `Typography`, `Trim`; `dictionary`: entries, written forms, and replacements |
| `bloop-audio` | `capture`: the microphone stream; `device`: the input device choice; `buffer`: the bounded sample queue; `convert`: the conversion to 16 kHz |
| `bloop-providers` | `lib`: provider settings and constructors; `http`: the shared HTTP client; `mistral/`: settings, `transcribe` over WebSocket, and `chat` over HTTP. `core` handles the WebSocket dictation with a Lexis server. `websocket` holds the shared limits, the wait for a message with its Ping, and the error mapping. |
| `bloop-macos` | `app`: the AppKit run loop; `events` and `scheduler`: the main queue; `keys`: the event tap; `sleep`: the sleep observer; `paste` and `paste/clipboard`: the target check and the clipboard transaction; `orb/`: the indicator and the card; `menu`: the AppKit menu renderer; `keychain`: the API keys; `permissions`: checks and System Settings links; `workspace`: file and folder opening, the frontmost and the open applications, the application names, and the application panel |
| `bloop-app` | `main`: construction; `driver`: command execution and generation resources; `worker`: the streaming task and the text pipeline; `settings/`: schema, template, and edits; `files`: bounded reads, atomic writes, and the process lock; `hub`: refresh, snapshots, and adapter reuse; `menu`: the menu model and actions; `prompts`: built-in and user prompts, and the application lists; `dictionary`: file parsing; `logging`: the log file |

## Dictation flow

```text
Right Command down -> frontmost application -> settings snapshot -> hold timer
Hold threshold     -> microphone -> bounded queue -> converter -> provider stream
Right Command up   -> target snapshot -> stop microphone -> drain and finish stream
Complete transcript -> optional correction -> ordered insertion -> clipboard restore or fallback card
```

The capture starts after the hold threshold, so the user waits for the orb before speaking. Right Command combinations stay available to the applications, except with Escape: the event tap blocks Escape from the dictation key press to the end of the capture.
Escape or other input during the capture cancels it. System sleep cancels the capture and all jobs. Recording has no maximum duration.

## Threads and ownership

| Context | Work |
| --- | --- |
| Main thread | AppKit, the event tap, the core, the driver, the hub, the menu, the orb, and the clipboard |
| Audio callback | Mono mixing, sample queue writes, and atomic level and counter updates |
| Tokio worker | Incremental conversion, network I/O, and correction |

- `main` gets `MainThreadMarker` one time and passes it to the modules that need it.
- The audio callback uses preallocated storage. It does not allocate, lock, log, or wait for network I/O (`bloop-audio/src/capture.rs`, `rtrb` queue in `buffer.rs`).
- One Tokio worker thread, named `bloop-worker`, runs the asynchronous tasks. The worker waits 20 ms between queue drains, and checks the queue failure at the same interval while a provider operation runs.
- The driver owns one transcription task for each generation. A dropped task aborts its work and releases its queue, its connection, and its kept audio (`Task::drop`; `worker/tests.rs`: `dropping_the_task_releases_the_session_during_send_and_finish`, `dropping_the_task_during_the_replay_releases_its_session`).
- A report task converts a panic of the work task into `CaptureFailed` with `AppError::Internal` (`worker/tests.rs`: `a_panic_in_the_provider_fails_the_capture`).
- Events return to the main thread through `MainSink`, a block on the main dispatch queue. If the handler is running, the event goes to the end of the queue, so the handler never runs inside itself (`bloop-macos/src/events.rs` tests: `deliver_runs_the_handler`, `a_deliver_inside_the_handler_does_not_run_the_handler_inside_itself`). The tests never drain the main queue, so none checks the delivery of a re-queued event.
- The hub and the menu source run on the main thread only. A hub borrow contains file I/O, parsing, and object construction, and never an AppKit call. A failed borrow is logged, never a panic (`hub/tests.rs`: `the_driver_gets_the_last_snapshot_when_the_hub_is_in_use`, `the_view_of_a_hub_in_use_is_none`).

## Core state machine and job order

The core has one capture state, `Idle`, `Pending`, or `Listening`, and a queue of at most three jobs. A job moves through `Processing`, `Ready`, and `Inserting`.
The core enforces the table below, and `bloop-core/src/session/tests.rs` checks each row.

| Event or condition | Behavior |
| --- | --- |
| Dictation key down while idle | Create one generation and start the hold timer. The driver takes the settings snapshot at `StartHoldTimer`. |
| Short press or other input during the hold | Return to idle. Ignore the stale timer. Show the deferred card when one exists, else emit no command (`deferred_card_shows_after_a_short_press`). |
| Hold threshold with three jobs | Do not start the capture. Show the error orb. |
| Hold threshold otherwise | Start the capture and show the listening orb. |
| Key release while listening | Record the target, stop the capture, create one processing job, and close the orb. |
| Escape or other input while listening | Cancel the capture and close the orb. Create no job. Escape does not cancel the jobs. |
| Complete transcript | Make the matching job ready. Insert only the first job of the queue. |
| Empty transcript | Remove the job (`CancelWork`). Paste nothing. |
| Jobs that complete in reverse order | Paste in capture order (`jobs_paste_in_session_order`; `driver/tests.rs`: `corrections_that_end_in_reverse_order_paste_once_each_in_session_order`). |
| Capture failure after release | Fail the matching processing job. |
| Job failure | Remove the job and unblock the next one. Show the error orb only when no capture is active (`work_failure_during_the_hold_shows_no_error_view`). The error view replaces a visible card (orb `State::show`). The text of the card stays in the clipboard and in **Copy last result**. |
| `InsertDone` | End the first job only when it is inserting. A fallback shows the card, or defers it during a capture. |
| Deferred card | A newer card replaces it. A capture failure or system sleep drops it. |
| System sleep | Cancel the capture and all jobs. Their later results have no effect. |
| Unknown or stale generation | Ignore the event. |
| Copy last result | Copy the text of the latest insertion attempt, when one exists. |

The driver gives each generation its own settings snapshot at the key press. A settings change applies to later generations only (`driver/tests.rs`: `a_settings_change_after_the_key_press_applies_only_to_later_generations`).
A cancelled job gives no late text and no paste (`driver/tests.rs`: `a_cancelled_job_during_its_correction_gives_no_late_text_and_no_paste`).

## Audio and streaming

The microphone adapter uses the default input device. When the default input is a Bluetooth device, it uses the built-in microphone when one exists (`bloop-audio/src/device.rs`, tests in the module).
The device runs at its native rate. The callback mixes the channels to mono and pushes the samples to the bounded queue of the capture.

- Each generation owns one bounded queue and one transcription task (`driver.rs`).
- The queue holds 960,000 samples: 20 s at 48 kHz. Its capacity does not grow with the recording, because the worker drains it every 20 ms. A push that does not fit marks the queue as full and fails the dictation. Bloop never drops samples silently (`buffer.rs` tests: `a_push_that_does_not_fit_fails_the_queue_for_good`; `worker/tests.rs`: `a_full_queue_fails_the_capture_without_finishing`).
- System audio overruns are counted and logged at capture end. They do not stop the capture (`capture.rs`).
- The driver sets the end mark before it stops the microphone (`driver/tests/end_mark.rs`: `the_end_mark_is_set_before_the_microphone_stops`). A writer that disappears without the end mark is a `Closed` failure (`buffer.rs` tests: `the_queue_closes_when_the_writer_goes_without_the_end_mark`; `worker/tests.rs`: `a_lost_microphone_fails_the_capture_without_finishing`).
- The capture starts without waiting for the provider connection. The samples wait in the queue (`worker/tests.rs`: `a_slow_connection_keeps_the_audio_of_the_capture`).
- The worker converts the native rate to 16 kHz with an FFT resampler on 20 ms blocks. It removes the resampler delay, and the output does not depend on how the pushes divide the input (`convert.rs` tests).
- The worker encodes the samples as signed 16-bit little-endian PCM and sends complete chunks of 100 ms in capture order. At release, it flushes the converter and sends the remaining samples without waiting for a full chunk (`worker/tests.rs`: `the_capture_audio_goes_in_chunks_of_100_ms_and_the_end_sends_the_rest`, `a_48_khz_capture_reaches_the_session_at_16_khz_in_chunks_of_100_ms`).
- The worker keeps each sent chunk in memory, in send order, for the replay. The kept audio grows by 32,000 bytes for each second of capture and has no limit, because the capture has no maximum duration. It drops when the transcription ends, before the text steps, or when the task drops (`complete` in `worker.rs`). No test checks this drop. Bloop writes it to no file.
- Normal completion drains the accepted samples, flushes the conversion, and calls `finish` one time. `finish` consumes the session and returns one complete transcript (`worker/tests.rs`: `a_capture_without_samples_finishes_once`).
- A provider failure during the capture fails the capture, and so does a send failure while the backlog drains after the release. Neither opens a second session (`worker/tests.rs`: `a_provider_failure_while_streaming_fails_the_capture`, `a_provider_failure_after_the_key_release_fails_the_capture`).
- When `finish` fails, after all the audio is sent, the worker drops the first session, opens a new session, sends the kept chunks again in the same order without pacing, and finishes that session. Every `finish` error starts this replay, and there is one replay only (`worker/tests.rs`: `a_failed_finish_replays_the_capture_audio_on_a_new_session_and_gives_the_text`, `a_failed_finish_fails_the_job`).
- A failure of the replay at its start, a send, or its finish fails the job with the error of the replay (`worker/tests.rs`: `a_failed_replay_fails_the_job_with_the_error_of_the_replay`, `a_failed_finish_fails_the_job`).
- The connection, each send, and the finish have separate time limits, and the replay session applies them again. No limit applies to the recording duration (`worker/tests.rs`: `a_start_that_never_answers_fails_the_capture_after_the_connection_limit`, `the_inactivity_limit_applies_to_each_send_and_not_to_the_capture`, `a_finish_that_never_answers_fails_the_job_after_the_completion_limit`, `a_failed_replay_fails_the_job_with_the_error_of_the_replay`).
- A network that drops without a reset looks like a slow provider: the sends still succeed, and no message arrives. After 5 s of silence during `finish`, the adapter sends a WebSocket Ping. Without any message in the next 10 s, `finish` fails with `Network` and the replay starts. A slow provider that answers the Pings keeps the 60 s (`websocket.rs` tests: `a_provider_that_does_not_answer_a_ping_is_a_lost_connection`, `a_slow_provider_that_answers_pings_can_send_its_text_later`).
- An expired operation is dropped, which releases what it holds. A cancelled send discards the session. A send failure never sends a chunk again: only a failed `finish` starts the replay.

The Mistral adapter (`bloop-providers/src/mistral/transcribe.rs`, tests in `transcribe/tests.rs`) opens one WebSocket connection for each session: one for each dictation, and one more for a replay.
It applies the sample rate, the delay setting, the language, and the dictionary as the session settings before the first chunk. Then it sends each chunk as base64 PCM.

- Partial transcripts stay inside the adapter. Only the complete transcript of `transcription.done` reaches the pipeline (`deltas_during_audio_and_before_done_are_ignored`).
- Before each audio send, the adapter reads at most 64 pending provider events, so that a flood of events cannot block the send (`send_audio_reads_at_most_the_drain_limit_and_the_next_call_reads_the_other_events`).
- A complete transcript does not wait for a successful WebSocket close.
- Dropping the session, the pending connection, or the pending finish closes the connection (`dropping_the_session_during_audio_closes_the_connection` and the two other `dropping_*` tests).
- An HTTP refusal of the handshake maps 401 and 403 to `Unauthorized` and the other statuses to `Http(status)`. An `error` event or an unexpected event is `InvalidResponse`. A lost connection is `Network`.
- The adapter never reconnects a session. Only the worker opens a second session, for the replay after a failed `finish`. Bloop has no file upload and stores no audio file.

### Lexis speech server

The adapter is `bloop-providers/src/core.rs`. The code calls this server Core. It is separate from the state machine in `bloop-core`.

`[lexis] enabled` selects the server for each snapshot, as `[lexis] port` and `[lexis] proofread` do (`Backend::server` in `hub.rs`). The table is separate from `[transcriber]`, so a change of provider writes one key and keeps the Mistral settings (`hub/tests.rs`: `a_provider_change_in_the_menu_applies_to_the_next_snapshot_only_and_keeps_the_other_settings`).

- With Lexis, the snapshot uses no API key, no prompt, and no chat model. A refresh turns the cloud correction off in memory and does not change the file (`the_settings_select_lexis_without_a_key_a_prompt_or_a_chat_model`).
- The hub uses the same dictionary and hold delay as with Mistral. Each session receives the written forms and one pair for each heard form, and an adapter without replacements ignores the pairs (`each_provider_receives_the_heard_forms_of_the_dictionary`). A language other than French fails the capture (`lexis_with_another_language_gives_invalid_settings`), and the menu shows it (`hub/tests/failures.rs`: `the_view_reports_a_language_that_lexis_refuses_until_it_changes`).
- The hub reads the API keys at start with both providers, so that a change to Mistral needs no restart.
- There is no automatic change of provider. After a failure without an answer, `Network` or `Timeout`, the hub keeps the state for the menu until the next answer or a provider change in the menu (`a_lexis_failure_without_an_answer_stays_in_the_view_until_the_next_answer`). The events carry no provider: a failure of a dictation that started before a provider change counts for the new provider.
- When `BLOOP_CORE_PORT` is set, `main` validates the port and selects `Hub::start_core` for the whole process. The hub then reads no keys, ignores the `[lexis]` table, and keeps the proofreading choice of `BLOOP_CORE_CORRECTION`. The menu has no **Transcription** submenu.

The adapter opens a fresh WebSocket on IPv4 loopback. It sends a session identifier, the vocabulary, the replacement pairs, and a request for the clean Codex profile. It requests server correction only when the settings or the launch variable ask for it.
Without a pair, the request has no replacement field, because a server without replacements rejects it (`core/tests.rs`: `a_session_without_replacements_sends_no_replacement_field`).
After the server acknowledges the mode, correction state, term count, and pair count, each audio chunk goes in a binary frame (`replacements_reach_core_and_their_count_must_come_back`).
The adapter drains previews and commits without inserting them. It checks each reply identifier.
At completion, it requires a raw result with no review flag and an end event whose sample count matches the audio sent. Only an explicitly requested correction with status `ok` can change the text. A rejected correction can return the unchanged raw text. The adapter logs sample counts and two booleans for successful proofreading and text changes.
A review, a stale reply, or an incomplete stream fails the session. A failed finish uses the same replay rule with Lexis.
A connection that ends before the WebSocket handshake is `Network`: an SSH tunnel accepts the connection, then closes it when the server does not run (`a_closed_port_or_a_connection_that_ends_before_the_handshake_is_a_network_failure`).
Dropping the session closes its socket. The adapter never sends audio to a different provider.
The tests in `bloop-providers/src/core/tests.rs` use a local WebSocket peer.

## Correction pipeline

The pipeline (`bloop-core/src/pipeline.rs`) applies the text steps of a generation in order. Each step returns its text or a typed error.
A failed step preserves its input for the next step. An empty transcript runs no step and gives `NothingHeard` (`pipeline.rs` tests).

With the correction off, the step list is empty and the raw transcript is the final text. With the correction on, `steps::correction` gives:

1. `LlmRefine` sends the prompt as the system message and the transcript between a `<transcript>` line and a `</transcript>` line as the user message. It rejects a reply that is not `Complete`, for example a reply that stops at the token limit (`Truncated`), and a reply that contains only whitespace. The reply limit is `ceil(chars × 16 / 25) + 32` tokens, clamped to 64 to 2,048 (`steps/refine.rs` tests).
2. `Typography` replaces a no-break space (U+00A0) or a narrow no-break space (U+202F) before `?`, `!`, `:`, `;`, or `»`, or after `«`, with a normal space, and replaces `’` with `'` (`steps/typography.rs` tests).
3. `Trim` removes `\n` and `\r` at the start and the end. It keeps the spaces (`steps/trim.rs` tests).

- A failed correction therefore keeps the transcript, and typography and trim still apply. A rejected reply and a request over the 8 s limit both paste the raw transcript after these two steps (`pipeline.rs` tests: `a_failed_correction_keeps_the_raw_transcript_and_the_next_steps_run`; `worker/tests.rs`: `a_failed_correction_keeps_the_raw_transcript`).
- Each correction request has a limit of 8 s, including its response body (`CORRECTION_LIMIT` in `main.rs`, applied by the HTTP client; `mistral/chat.rs` tests: `a_provider_slower_than_the_limit_gives_timeout`, `a_body_that_stalls_after_the_headers_gives_timeout`).
- The requests share the pooled connections of one HTTP client. After a sleep or a network change, a pooled HTTP/2 connection can be dead without a close. When a request waits on a connection that received nothing for 2 s, the client sends a PING. Without an answer within 3 s, it closes the connection and the request fails with `Network`, so the next request gets a new connection. No test covers the PING, because the test servers use HTTP/1.1.
- The chat adapter sends `model`, the two messages, `max_tokens`, `temperature` 0, `reasoning_effort`, and `stream: false`. It maps `stop` to `Complete`, `length` and `model_length` to `Truncated`, and other reasons to `Other`.
- Without a chat model, for example without an API key, a job with the correction on keeps the raw transcript (`worker/tests.rs`: `without_a_chat_model_a_job_with_the_correction_on_keeps_the_raw_transcript`).
- A missing or invalid prompt with the correction on fails each capture that uses it with `InvalidSettings`: the microphone starts, then the capture fails before its transcription task starts (`Driver::start_capture`, `Spawner::spawn`; `worker/tests.rs`: `with_an_invalid_prompt_and_the_correction_on_the_capture_fails_before_its_task`). With the correction off, the hub does not read a prompt (`hub/tests.rs`: `with_the_correction_off_the_prompt_is_not_read`; `hub/tests/routing.rs`: `with_the_correction_off_a_routed_app_reads_no_prompt_and_the_view_shows_no_error`).

The built-in prompts are `natural-light` and `code`, included from `prompts/`. A file of the user prompts folder with the same name replaces a built-in prompt (`prompts.rs` tests).

## Insertion and the clipboard transaction

At key release, the paste adapter (`bloop-macos/src/paste.rs`) records the frontmost process and the counters of key down, left, right, and other mouse down events. The counters count hardware events only, so the paste commands of Bloop do not change them.
Each generation keeps its target until its job ends (`paste/tests.rs`: `take_returns_the_target_of_the_generation`, `repeated_jobs_without_a_paste_keep_no_target`).

A paste runs one transaction with the phases `Reading`, `Restoring`, and `Done`:

1. End the previous transaction and restore its saved clipboard, so that the new save takes the content of the user, not the item of Bloop (`a_new_paste_after_a_cancelled_read_restores_the_original_clipboard`).
2. Run the target check: no secure input, the same frontmost process, and unchanged input counters. A failed check copies the text as a normal clipboard item and reports `Fallback(TargetChanged)` or `Fallback(SecureInput)`. Bloop then writes no item and posts no paste command.
3. Save all clipboard items with the data of all their types, then run the target check again. Promised clipboard data can wait for another application, which blocks the main thread and the event tap. Thus Bloop saves only after a successful check, and the target can change during the save.
4. Clear the clipboard with the current host option, so that macOS does not send the text to the other devices of the user. Write one pasteboard item whose string is supplied on demand by a data provider, with the `org.nspasteboard.TransientType` and `org.nspasteboard.ConcealedType` markers. Then post one Command-V key down and key up pair, key code 9, with the Command flag only. The events carry a marker, and the event tap ignores them (`only_marked_events_are_posted_by_bloop`).
5. When the target reads the item, the provider supplies the text and starts the restore delay. 300 ms later, if the clipboard change count is still the one that Bloop wrote, Bloop restores the saved items with the transient marker and reports `Landed` (`a_read_reports_landed_only_after_the_restore`, `restore_writes_the_saved_items_back_with_the_transient_marker`).
6. Without a read within 1 s, Bloop replaces its item with a normal text item, if it still owns the clipboard, and reports `Fallback(NotRead)` (`without_a_read_bloop_gives_up_once_and_restores_nothing`).

Invariants, enforced by `Paster`, `TextProvider`, and `paste/clipboard.rs`:

- Each generation posts at most one Command-V pair. A posted paste command cannot be withdrawn.
- `Landed` confirms a read of the clipboard item. It does not prove an insertion into the intended field. Any application that reads the item counts as the read.
- Bloop restores or rewrites the clipboard only while its change count still owns it (`restore_keeps_a_clipboard_that_changed_after_the_paste`). A deferred fallback never overwrites a newer clipboard value.
- Without a clipboard snapshot, Bloop leaves the text as a normal clipboard item (`finalize_without_a_saved_clipboard_leaves_the_text_as_a_normal_item`).
- Cancellation suppresses the result event. The read and the restore still follow their steps (`a_cancel_keeps_the_restore_and_drops_the_result`).
- Abandoning a transaction restores one time and stops its timers (`abandoning_a_transaction_restores_once_and_stops_its_timers`).
- The snapshot is limited to 64 items and 64 MiB (`MAX_SAVED_ITEMS`, `MAX_SAVED_BYTES`). Above a limit, no snapshot exists and automatic restoration is unavailable (`save_within_*` tests). The same applies when macOS cannot list the items. A type that cannot be read is left out, and the other types are restored. No test covers these two cases.
- The latest result stays in memory for **Copy last result** until a newer result replaces it or the process exits (core `last_result`; `session/tests.rs`: `copy_last_result_copies_the_last_inserted_text`).

The target check does not inspect the focused field. The paste uses key code 9, the V key on the QWERTY and AZERTY layouts.
Forced termination or a crash cannot guarantee the restoration.

## Orb

The orb (`bloop-macos/src/orb/`) is a borderless, nonactivating `NSPanel` at the bottom center of the visible frame of the screen that contains the mouse pointer, 16 points above the bottom edge of that frame (`BOTTOM_MARGIN` in `orb/panel.rs`). It never takes the focus.
The listening view shows the icon of the frontmost application and seven bars that follow the level meter every 16 ms, without a Core Animation animation between two frames. The bar heights show the level in decibels below a ceiling that follows the voice: the ceiling rises slowly, so a short peak does not lower the bars. The center bar shows the newest level, and each bar farther from the center shows an older level (`BarHeights` in `orb/layers.rs` and its tests). The error view shows red bars for 1 s. The card shows the first 240 characters of the final text, with `…` when the text is longer, for 8 s.
Each view change starts a new timer epoch, so the timers of a previous view have no effect (`orb/mod.rs` tests).

## Settings hub and menu

The hub (`bloop-app/src/hub.rs`) owns the parsed settings, the file texts, the current snapshot, and the chat model. It runs on the main thread.

- At each dictation key press and each menu open, the hub reads `config.toml` and `dictionary.toml` with bounded reads, and one prompt when the correction is on. Unchanged texts and an unchanged prompt reuse the current snapshot (`hub/tests.rs`: `an_unchanged_text_builds_no_new_snapshot`, `a_changed_config_builds_a_new_snapshot`).
- A menu open also lists the prompts folder (`the_view_gives_the_values_of_the_lists_and_the_prompt_names`). With the correction on, it reads each other prompt that has a non-empty list, to report its error (`hub/tests/routing.rs`: `the_view_names_each_routed_prompt_error_once_and_never_the_selected_prompt`).
- A prompt change reuses the chat model. A change of the `[chat]` table rebuilds it (`hub/tests.rs`: `a_changed_prompt_file_builds_a_new_snapshot_with_the_same_chat_model`, `a_changed_chat_table_builds_a_new_chat_model`; `hub/tests/routing.rs`: `alternating_apps_reuse_the_chat_model`).
- At a key press, `HubSnapshots` reads the bundle identifier of the frontmost application through `NSWorkspace` before the hub borrow. Bloop itself counts as no application (`workspace.rs` tests: `only_the_process_identifier_of_bloop_is_its_own`). The prompt is the prompt whose list contains the application, else `[refine] prompt`. A menu open and a menu change read `[refine] prompt` (`hub/tests/routing.rs`: `a_routed_app_uses_the_prompt_of_its_list`, `an_unknown_app_and_no_app_use_the_selected_prompt`, `the_driver_snapshot_uses_the_frontmost_app_and_a_view_does_not_change_it`). The log gives the prompt name, `route = "app"` or `route = "default"`, and the bundle identifier.
- The lists are the `[refine.apps]` table when the file has it, else the default lists (`prompts.rs`: `app_lists`). The table is the whole truth: a prompt without a key has no application, and the default lists no longer apply. The same application in two keys makes the file invalid, and no built-in list shares an application, so no application is in two lists (`prompts.rs` tests: `with_the_apps_table_the_lists_are_exactly_the_table`, `each_built_in_application_is_a_valid_bundle_identifier_in_one_list`; `hub/tests/routing.rs`: `without_a_table_the_default_lists_route_and_an_application_outside_them_does_not`, `a_table_is_the_whole_truth_and_the_default_lists_no_longer_apply`, `the_same_app_in_two_keys_gives_invalid_settings`).
- `main` computes the default lists one time at start, before the hub exists: the built-in lists of `code` and `natural-light`, with only the applications that `NSWorkspace` finds (`prompts::default_lists`, `workspace::app_name`; `prompts.rs` tests: `the_default_lists_keep_only_the_installed_applications_and_each_built_in_prompt`). An application installed after the start joins them at the next start. This matters only while the file has no table.
- A missing or invalid prompt of a list fails the dictations in its applications only. With the correction on, the view reports it with its own name (`hub/tests/routing.rs`: `a_routed_missing_prompt_fails_its_app_only_and_the_view_names_it`, `the_view_names_each_routed_prompt_error_once_and_never_the_selected_prompt`).
- An invalid or unreadable settings or dictionary file gives a snapshot that fails each capture with `InvalidSettings` (`hub/tests.rs`: `an_invalid_config_gives_invalid_settings_and_the_default_hold`, `an_invalid_dictionary_gives_invalid_settings_with_the_hold_of_the_file`).
- After the process read a `config.toml` with content, a missing file, or a file that is empty or only whitespace, is an error (`Inner::configured` in `hub.rs`). The default settings select Mistral, so they must not replace lost settings. The error stays until the content is back (`hub/tests/failures.rs`: `a_config_that_disappears_or_becomes_empty_never_selects_mistral`). A file that has no content at start gives the default settings (`a_config_without_content_at_start_gives_the_default_settings`).
- Without `BLOOP_CORE_PORT`, the API keys are read one time at start, outside the event tap, because a Keychain read can wait for a dialog. A changed key needs a restart (`the_keys_are_read_one_time_at_start`). Without a key, each dictation fails with `Unauthorized`. A refused key stays marked until the next start (`a_refused_key_stays_until_the_next_start`).
- Startup writes the settings template, the empty dictionary, and the prompts folder when they are missing. It never changes an existing file (`settings/mod.rs` tests: `a_later_start_keeps_the_existing_files_byte_for_byte`).

The event tap sees keys, modifier changes, and mouse down events only. A trackpad swipe between Spaces, or an application that activates itself during a capture, changes the frontmost application without cancelling the capture.
The prompt then comes from the application at the key press, and the paste target from the application at the key release. A browser uses the default prompt: the lists hold applications, not websites.

A menu change writes one key of `config.toml`, or the lists of `[refine.apps]` that an application change affects, in one replacement (`settings/edit.rs`, `files.rs`):

- The write parses the current file first and refuses an invalid file or a result larger than 64 KiB (`settings/mod.rs` tests: `the_write_does_not_change_an_invalid_file`, `a_change_that_makes_the_file_larger_than_the_limit_is_not_saved`).
- The hub reads the file again before the write, and refuses the change when the file lost its content while the menu was open. Else the write would start from the template (`hub/tests/failures.rs`: `a_menu_choice_never_replaces_a_config_that_lost_its_content`).
- When the file exists and the change keeps its text, Bloop writes nothing, and the file keeps its inode (`settings/mod.rs` tests: `a_change_to_the_current_value_keeps_the_file`).
- The change keeps the comments, the spacing, and the other keys. A missing table goes at the end. A comment after the last table moves below a table that the change adds (`settings/edit/tests.rs`).
- A new `[refine.apps]` table goes directly after `[refine]`. Without `[refine]`, its parent table is implicit, so the file gets no empty `[refine]` header (`a_new_apps_table_goes_directly_after_the_refine_table`, `a_new_apps_table_without_the_refine_table_has_no_empty_refine_header`).
- An application change computes the new lists from the current file and the default lists, never from the lists of an older menu. Without a `[refine.apps]` table, it writes the whole table: one key for each default list, even an empty one, and the key of its prompt. With the table, an addition writes the list of its prompt and each list that loses the application, and a removal writes the rest of the list. A change that changes no list keeps the text (`the_first_add_without_a_table_writes_every_default_list_and_the_target`, `the_first_remove_without_a_table_writes_every_default_list`, `add_moves_the_app_from_its_list_and_writes_both_keys`, `add_to_a_prompt_without_a_key_writes_its_key_and_the_list_that_loses_the_app`, `remove_from_a_key_leaves_the_app_in_no_list`, `a_change_that_changes_no_list_keeps_the_text_byte_for_byte`).
- A replaced list keeps the comment above its key. The comments inside a list on several lines are lost (`remove_writes_the_rest_of_the_list_and_keeps_the_comment_above_the_key`, `the_comments_inside_a_multi_line_list_are_lost`).
- The write creates a temporary file in the destination folder, exclusively and with mode 0600, synchronizes and closes it, then renames it over the file. A failure removes the temporary file (`files.rs` tests: `overlapping_writers_cannot_change_a_file_that_another_writer_published`, `a_failed_rename_removes_its_temporary_file`).
- The replacement does not merge simultaneous edits. The last successful replacement wins.

The application builds the `MenuModel` (`bloop-app/src/menu.rs`), and `bloop-macos/src/menu.rs` renders it in AppKit:

- The menu refreshes at each open. The status lines come first: the missing permissions, the API key line, and the refused key line. The microphone permission is read at each open, because the user can refuse it after the start (`menu/tests/failures.rs`: `a_refused_microphone_has_one_line_at_start_and_after_it`). **Then open Bloop again** follows them when one of them exists. Without them, a refused event tap gives **Open Bloop again to use the dictation key**. Then come **Lexis did not answer the last dictation**, the `config.toml` error with its line, the language that Lexis does not transcribe, the selected prompt error, the error of each other prompt of a list, and the `dictionary.toml` error with its line. Without any of these lines, the menu shows **Ready: hold Right Command to dictate**. With Lexis, the mode line comes last, for example **Lexis · French · No chat** (`menu/tests.rs`: `the_restart_lines_come_before_the_file_errors`, `a_refused_tap_without_missing_permissions_asks_for_a_restart`, `each_routed_prompt_error_follows_the_selected_prompt_error`, `the_config_error_comes_before_the_dictionary_error`).
- An action identifier is the index of the action in the last model. The renderer encodes it as the item tag, index plus one. Tag 0 is never an action. Unknown identifiers and invalid tags are logged and ignored (`bloop-macos/src/menu.rs` tests: `the_tag_is_the_action_plus_one_and_gives_the_action_back`, `the_tag_0_and_negative_tags_give_no_action`; `menu/tests/app_menu.rs`: `an_unknown_action_has_no_effect`).
- The model is a tree: a submenu holds items, and a list of choices is a submenu of checked items. A submenu item can show a checkmark. The renderer builds each submenu with the same tags and the same `menuAction:` selector. AppKit sends no action for an item with a submenu. The delegate is on the top menu only.
- **Prompt** has one submenu for each prompt name: the names of `prompts::names`, then `[refine] prompt` when it is not among them, then each `[refine.apps]` key of another name with applications. Only the submenu of the default prompt has a checkmark. A prompt submenu starts with **Default prompt**, which selects the prompt and has a checkmark only in the submenu of the default prompt. Then it lists the applications of the prompt with a checkmark, and a click removes one. An empty list shows `No application`. **Add application** comes last. The submenu of a key of another name lists its applications only (`menu/tests.rs`: `the_prompt_submenu_has_a_submenu_for_each_prompt_and_a_checkmark_on_the_default_only`, `a_prompt_submenu_has_default_prompt_then_its_apps_then_add_application`, `a_key_of_another_prompt_name_has_its_apps_without_default_prompt_or_add_application`; `menu/tests/app_menu.rs`: `a_click_on_a_listed_app_removes_it_and_the_first_change_writes_every_default_list`).
- **Add application** lists the open applications that the list does not contain, then **Choose…**. A click adds the application to the list and removes it from every other list (`menu/tests.rs`: `add_application_lists_the_open_apps_that_the_list_lacks_then_choose`, `without_an_open_app_to_add_add_application_has_only_choose`; `menu/tests/app_menu.rs`: `a_click_on_an_open_app_moves_it_and_the_first_change_writes_every_default_list`).
- `AppMenu::model` reads the application names and the open applications through `NSWorkspace` after the hub borrow. An open application has the regular activation policy and a bundle identifier, and is not Bloop (`workspace::running_apps`). Each entry has a bundle identifier and a name (`workspace.rs` tests: `each_open_application_has_a_bundle_identifier_and_a_name`), and the Bloop process check has its own test (`only_the_process_identifier_of_bloop_is_its_own`). The policy filter and the exclusion of Bloop are manual checks. The menu leaves out an invalid or repeated bundle identifier and sorts the open applications by name (`menu/tests/app_menu.rs`: `the_open_apps_are_sorted_by_name_without_duplicates_or_invalid_identifiers`). The name of a listed application is the file name of the installed application without `.app`, else the bundle identifier (`menu/tests.rs`: `an_app_name_is_the_name_of_macos_else_the_bundle_identifier`; `workspace.rs` tests: `the_name_of_an_installed_application_is_its_file_name_without_app`). Two installed applications with the same file name show the same name. The name of an open application is its localized name.
- **Choose…** runs `workspace::choose_app`. Bloop makes itself active, with `NSApplication::activate` from macOS 14 and `activateIgnoringOtherApps:` before. Then it runs a modal `NSOpenPanel` on `/Applications` for one file, and activates again the application that was in front before. The chosen file must be an `.app` bundle with a valid bundle identifier. Else the log gives a category, and nothing changes. The modal loop runs the main queue and the event tap, so `AppMenu` holds no borrow of its last model or of the hub during the panel, and a dictation key press during the panel refreshes the hub (`menu/tests/app_menu.rs`: `choose_adds_the_chosen_app_and_the_hub_is_free_while_the_panel_runs`, `a_cancelled_or_invalid_choice_changes_nothing`). A "Choose…" click while the panel runs has no effect (`a_choose_click_while_the_panel_runs_has_no_effect`). **Quit Bloop** while the panel runs closes the panel only, because `stop:` ends the modal loop first. A dictation that starts while the panel is open targets the panel: Bloop is in front, so the dictation uses the default prompt and posts the paste command to the panel.
- The renderer adds a separator and **Quit Bloop** with ⌘Q after the items. The menu source and the Objective-C callbacks never panic.

## Event tap

The event tap (`bloop-macos/src/keys.rs`) is an active session tap on key down, key up, flags changed, and mouse down events.

- Right Command alone, key code `0x36`, is the dictation key. Right Command pressed with Shift, Control, Option, or Left Command is not (`right_command_after_another_modifier_is_not_the_dictation_key`).
- Another key except Escape, a modifier, or a click during the hold is `OtherInputDuringHold`. The tap passes it to the applications.
- From the dictation key press to the end of the capture, Escape is blocked completely: the key down, the repeats, and the key up. The tap sends `Escape`, which ends the hold or cancels the capture. At other times, Escape passes (`escape_is_blocked_only_during_a_capture`, `a_blocked_escape_press_stays_blocked_after_the_capture`). After each event, the handler in `main` gives the tap `Core::capture_active`, true while the capture is `Pending` or `Listening`.
- The tap ignores the paste commands that Bloop posts.
- The tap can miss the release of the key, for example when the screen locks. During a hold, a timer reads the physical key every 250 ms and sends the release when the key is up. The state machine ignores this event after a normal release. An "up" counts only after a "down" during the same hold, because a keyboard remapper can make a held key read "up". The next press starts a new hold (`the_press_after_a_missed_release_is_a_new_press`). No test covers the timer.
- When macOS disables the tap, the tap enables itself again, ends a hold as a combination, and resets its key state (`an_interruption_during_the_hold_ends_it_and_ignores_the_missed_release`).
- The callback catches a panic of the handler and passes the event.

## Privacy rules

- `Transcript`, `FinalText`, `AudioChunk`, `ChatRequest`, `ChatReply`, `Prompt`, `Dictionary`, `DictionaryEntry`, `Replacement`, `Terms`, and the provider `Text` type redact their content in `Debug`. `Pipeline` shows the names of its steps, not the prompt (`pipeline.rs` tests). `TranscriptionOptions` shows the vocabulary and replacement counts, not the entries (tests in `domain.rs`, `ports/ai.rs`, `prompts.rs`, `dictionary.rs`, and `transcribe/tests.rs`).
- The state of the paste provider, `ProviderIvars`, shows neither the text nor the saved clipboard in `Debug` (`paste/tests.rs`: `the_debug_output_of_the_provider_shows_no_text_and_no_saved_item`). The orb `Layers` show no layer, because a text layer can show the card text (`orb/layers.rs`: `the_debug_output_of_the_layers_shows_no_card_text`).
- API keys are `SecretString`. The `Authorization` header is marked sensitive, and the `Debug` of both adapters shows `REDACTED` (`chat.rs` tests: `the_debug_of_the_adapter_shows_no_key`, `the_authorization_header_carries_the_key`; `transcribe/tests.rs`: `the_debug_of_the_adapter_shows_no_key_and_the_authorization_header_is_sensitive`). The key never enters settings, command arguments, logs, or error messages.
- Provider errors use local categories and HTTP status codes. The HTTP adapter does not read error bodies, and logs no finish strings. The WebSocket adapter logs no error details, unknown event types, close reasons, or the headers and body of a refused handshake. A response that does not decode logs only the serde category, because the serde message can quote a provider value (`chat.rs` tests: `an_http_error_body_never_enters_logs`, `an_unknown_finish_reason_is_logged_only_as_a_local_category`, `a_body_that_does_not_decode_logs_only_the_category`; `transcribe/tests.rs`: `provider_errors_and_unknown_event_types_never_enter_logs`, `a_refused_handshake_logs_only_its_status`, `a_close_reason_never_enters_logs`, `a_known_event_that_does_not_decode_logs_only_the_category`).
- Logs record durations, counts, controlled error categories, the bundle identifier of the frontmost application at key press with the correction on, the bundle identifier of an application that a menu change adds or removes, the frontmost application at key release, and nonsecret settings such as the model identifiers. They never contain audio, text, prompt text, dictionary entries, or file content. Settings errors give a line, never the parser message.
- The panic hook logs a literal panic message. A formatted message, which can quote dictated text, gives only its length (`logging.rs` tests).
- `scripts/bundle.sh` signs the bundle with the hardened runtime, so that macOS refuses the code that another process tries to load into Bloop. Such code would have the microphone, the keyboard events, and the API key of Bloop. The only entitlement is `com.apple.security.device.audio-input`. The event tap, the posted events, the login keychain, the file panel, and the network connections need no entitlement.
- The application installs no bridge from the `log` crate. WebSocket handshake traces can contain authorization headers.

## Time and size limits

These are implementation limits, not latency guarantees.

| Operation | Limit | Where |
| --- | --- | --- |
| Hold threshold | `hold_ms`, 100 to 1000 ms, 220 ms by default | `settings/schema.rs` |
| Concurrent jobs | 3 | `session.rs` |
| Sample queue | 960,000 samples | `driver.rs` |
| Worker poll interval | 20 ms | `worker.rs` |
| Audio chunk | 100 ms | `domain.rs` |
| Transcription connection | 5 s | `worker.rs` |
| Each audio send | 5 s | `worker.rs` |
| Transcription finish, after the queue drains | 60 s | `worker.rs` |
| Silence of the provider before a Ping, and the answer to the Ping | 5 s, then 10 s | `websocket.rs` |
| Replays after a failed finish | 1 | `worker.rs` |
| Provider events read before a send | 64 | `websocket.rs` |
| WebSocket frame and message received | 1 MiB | `websocket.rs` |
| Lexis opening request and audio frame | 64 KiB and 32 KiB | `core.rs` |
| Correction request, including the body | 8 s | `main.rs` |
| HTTP/2 PING during a request | After 2 s of silence, with 3 s for the answer | `http.rs` |
| HTTP TCP connection | 5 s | `http.rs` |
| HTTP response body | 1 MiB | `http.rs` |
| Correction reply | 64 to 2,048 tokens | `steps/refine.rs` |
| Clipboard read | 1 s | `paste.rs` |
| Clipboard restore delay | 300 ms | `paste.rs` |
| Clipboard snapshot | 64 items and 64 MiB | `paste/clipboard.rs` |
| Error orb, card | 1 s, 8 s | `orb/mod.rs` |
| Card excerpt | 240 characters | `orb/layers.rs` |
| `config.toml`, `dictionary.toml`, prompt file | 64 KiB, 256 KiB, 32 KiB | `settings/mod.rs`, `dictionary.rs`, `prompts.rs` |
| Log rotation | 5 MiB at start | `logging.rs` |

The connection, send, and finish limits apply to each session. There is no total deadline for the audio backlog after the release, or for the replay: each send has its own deadline. A slow connection or a replay can therefore delay the completion and the later insertions.

## Process lock

Two Bloop processes would both record and paste. `main` locks `bloop.lock` in the settings folder before the permission requests, the Keychain read, and the event tap, and keeps the lock until it returns. The system also ends the lock with the process, for example after a crash.
When another process holds the lock, the new process logs an error, writes it to stderr, and exits (`files.rs` tests: `a_lock_has_one_holder_until_its_file_closes`). When the lock file is not available for another reason, Bloop logs a warning and runs without the lock.

## Quit path

**Quit Bloop** sends `stop:` to `NSApplication`, and `App::run` returns. Then `main`:

1. Removes the event handler, which drops the driver and the components it owns. The drop of `Paster` abandons a pending clipboard transaction: it restores the saved clipboard, or leaves the text as a normal item without a snapshot, and stops its timers.
2. Shuts the Tokio runtime down in the background, so that a blocked name lookup does not delay the exit.

A quit before the target reads the paste item restores the saved clipboard. A paste command still pending in the target then pastes that content.
The sleep observer and the event tap are removed when their values drop.
