//! Bloop executable: reads the settings, builds the components, and starts the run loop.

#![forbid(unsafe_code)]

mod dictionary;
mod driver;
mod files;
mod hub;
mod logging;
mod menu;
mod prompts;
mod settings;
mod worker;

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::num::NonZeroU16;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bloop_audio::capture::Microphone;
use bloop_core::domain::LevelMeter;
use bloop_core::ports::platform::EventSink;
use bloop_macos::MainThreadMarker;
use bloop_macos::app::App;
use bloop_macos::events::{self, MainSink};
use bloop_macos::keychain::Keychain;
use bloop_macos::keys::KeyTap;
use bloop_macos::menu::StatusMenu;
use bloop_macos::orb::OrbPanel;
use bloop_macos::paste::Paster;
use bloop_macos::permissions;
use bloop_macos::scheduler::MainScheduler;
use bloop_macos::sleep::SleepObserver;
use bloop_macos::workspace;
use tokio::runtime::Builder;

use crate::driver::Driver;
use crate::hub::{Hub, HubSnapshots};
use crate::menu::{AppMenu, Facts, Lookups};
use crate::settings::Paths;
use crate::worker::Spawner;

/// The time limit of each correction request, including its response body.
const CORRECTION_LIMIT: Duration = Duration::from_secs(8);

/// Invalid overrides fail at startup. They must never select the cloud provider.
fn core_port(value: Option<&OsStr>) -> Result<Option<NonZeroU16>, &'static str> {
    value
        .map(|port| {
            port.to_str()
                .and_then(|value| value.parse().ok())
                .ok_or("BLOOP_CORE_PORT must be a port number from 1 to 65535")
        })
        .transpose()
}

fn core_proofreading(
    port: Option<NonZeroU16>,
    value: Option<&OsStr>,
) -> Result<bool, &'static str> {
    match (port, value) {
        (_, None) => Ok(false),
        (Some(_), Some(v)) if v == "0" => Ok(false),
        (Some(_), Some(v)) if v == "1" => Ok(true),
        _ => Err("BLOOP_CORE_CORRECTION requires BLOOP_CORE_PORT and a value of 0 or 1"),
    }
}

/// Locks the file at `path`, because two Bloop processes would both record and paste.
/// Fails when another process holds the lock. Returns `None` when the file is not available.
fn lock_process(path: &Path) -> io::Result<Option<File>> {
    match files::lock(path) {
        Ok(lock) => Ok(Some(lock)),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            tracing::error!("another Bloop process runs, this process stops");
            eprintln!("bloop: another Bloop process runs, quit it first");
            Err(error)
        }
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "the lock file is not available, Bloop runs without it");
            Ok(None)
        }
    }
}

fn main() -> ExitCode {
    let port = match core_port(std::env::var_os("BLOOP_CORE_PORT").as_deref()) {
        Ok(port) => port,
        Err(message) => {
            eprintln!("bloop: {message}");
            return ExitCode::FAILURE;
        }
    };
    let proofreading =
        match core_proofreading(port, std::env::var_os("BLOOP_CORE_CORRECTION").as_deref()) {
            Ok(enabled) => enabled,
            Err(message) => {
                eprintln!("bloop: {message}");
                return ExitCode::FAILURE;
            }
        };
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("bloop: main does not run on the main thread");
        return ExitCode::FAILURE;
    };
    if let Err(error) = logging::init() {
        eprintln!("bloop: {error:#}");
        return ExitCode::FAILURE;
    }
    tracing::info!("Bloop starts");
    let Some(paths) = Paths::in_home() else {
        tracing::error!("the home folder is unknown");
        return ExitCode::FAILURE;
    };
    // `_lock` keeps the lock until `main` returns.
    let Ok(_lock) = lock_process(&paths.lock) else {
        return ExitCode::FAILURE;
    };
    let runtime = match Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("bloop-worker")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "the worker runtime did not start");
            return ExitCode::FAILURE;
        }
    };

    let app = App::new(mtm);

    let missing = permissions::request_missing();
    if !missing.is_empty() {
        tracing::warn!(?missing, "permissions are missing");
    }
    let hub = Rc::new(if let Some(port) = port {
        Hub::start_core(paths, port, proofreading)
    } else {
        let defaults = prompts::default_lists(|id| workspace::app_name(id).is_some());
        Hub::start(paths, &Keychain, CORRECTION_LIMIT, defaults)
    });
    let _sleep = SleepObserver::new(mtm);

    let sink: Arc<dyn EventSink> = Arc::new(MainSink);
    let spawner = Spawner {
        runtime: runtime.handle().clone(),
        events: Arc::clone(&sink),
    };
    let level = LevelMeter::default();
    let orb = OrbPanel::new(mtm, level.clone());
    let microphone = Microphone::new(level, sink, permissions::microphone_allowed);
    let mut driver = Driver::new(
        MainScheduler,
        orb,
        Paster::new(mtm),
        microphone,
        spawner,
        HubSnapshots::new(Rc::clone(&hub), workspace::frontmost_app),
    );
    // Install the tap late: macOS disables a tap that gets events before the run loop runs.
    // The status menu builds its first model after the tap, because the menu shows whether the tap operates.
    let tap = KeyTap::install(mtm);
    if tap.is_none() {
        tracing::error!(
            "macOS refused the event tap, enable Input Monitoring and Accessibility, then open Bloop again"
        );
    }
    let facts = Facts {
        missing,
        microphone: permissions::microphone_allowed,
        tap: tap.is_some(),
        key: hub.key_error(),
    };
    let lookups = Lookups {
        name: workspace::app_name,
        running: workspace::running_apps,
        choose: Box::new(move || workspace::choose_app(mtm)),
    };
    let _menu = StatusMenu::new(mtm, Box::new(AppMenu::new(Rc::clone(&hub), facts, lookups)));
    events::set_handler(mtm, move |event| {
        hub.note(&event);
        driver.handle(event);
        if let Some(tap) = &tap {
            tap.set_capture_active(driver.capture_active());
        }
    });

    app.run();
    events::clear_handler(mtm);
    // A name lookup in the blocking pool cannot stop. The drop of the runtime would wait for it.
    runtime.shutdown_background();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::{OsStr, core_port, core_proofreading};

    #[test]
    fn proofreading_requires_an_explicit_local_port_and_opt_in() {
        let port = core_port(Some(OsStr::new("8765"))).unwrap();
        assert_eq!(core_proofreading(None, None), Ok(false));
        assert_eq!(core_proofreading(port, None), Ok(false));
        assert_eq!(core_proofreading(port, Some(OsStr::new("0"))), Ok(false));
        assert_eq!(core_proofreading(port, Some(OsStr::new("1"))), Ok(true));
        assert!(core_proofreading(None, Some(OsStr::new("1"))).is_err());
        assert!(core_proofreading(port, Some(OsStr::new("yes"))).is_err());
    }

    #[test]
    fn only_a_missing_core_port_selects_the_default_provider() {
        assert_eq!(core_port(None), Ok(None));
        assert_eq!(
            core_port(Some(OsStr::new("8765"))).unwrap().unwrap().get(),
            8765
        );
        for value in ["", "none", "0", "65536", "127.0.0.1:8765"] {
            assert!(core_port(Some(OsStr::new(value))).is_err());
        }
    }
}
