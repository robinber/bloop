//! The failures that the hub detects for the status menu.

use std::fs;

use bloop_core::error::AppError;

use super::{LEXIS, current, error, folder, start, view};
use crate::settings::{Change, HoldMs, Invalid};

#[test]
fn a_config_that_disappears_or_becomes_empty_never_selects_mistral() {
    let dir = folder("hub-lost", LEXIS);
    let config = dir.join("config.toml");
    let hub = start(&dir);
    assert_eq!(error(&current(&hub)), None);
    assert!(view(&hub).lexis.is_some());

    fs::remove_file(&config).unwrap();
    assert_eq!(error(&current(&hub)), Some(AppError::InvalidSettings));
    assert_eq!(view(&hub).settings.err(), Some(Invalid::Lost));
    for text in ["", " \n\t\r\n"] {
        fs::write(&config, text).unwrap();
        assert_eq!(view(&hub).settings.err(), Some(Invalid::Lost), "{text:?}");
    }

    fs::write(&config, LEXIS).unwrap();
    assert_eq!(error(&current(&hub)), None);
    assert!(view(&hub).lexis.is_some());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_config_without_content_at_start_gives_the_default_settings() {
    let dir = folder("hub-empty-start", "");
    let config = dir.join("config.toml");
    let hub = start(&dir);
    assert_eq!(error(&current(&hub)), None);
    fs::write(&config, "\n").unwrap();
    assert_eq!(error(&current(&hub)), None);

    fs::write(&config, LEXIS).unwrap();
    assert!(view(&hub).lexis.is_some());
    fs::write(&config, "").unwrap();

    assert_eq!(error(&current(&hub)), Some(AppError::InvalidSettings));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_menu_choice_never_replaces_a_config_that_lost_its_content() {
    let dir = folder("hub-lost-set", LEXIS);
    let config = dir.join("config.toml");
    let hub = start(&dir);
    assert!(view(&hub).lexis.is_some());
    let choice = Change::Hold(HoldMs::try_from(400).unwrap());

    fs::remove_file(&config).unwrap();
    hub.set(&choice);
    assert!(!config.exists());

    fs::write(&config, LEXIS).unwrap();
    assert!(view(&hub).lexis.is_some());
    fs::write(&config, "").unwrap();
    hub.set(&choice);
    assert_eq!(fs::read_to_string(&config).unwrap(), "");
    assert_eq!(error(&current(&hub)), Some(AppError::InvalidSettings));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_view_reports_a_language_that_lexis_refuses_until_it_changes() {
    let english = format!("[dictation]\nlanguage = \"en\"\n\n{LEXIS}").replace("schema = 1\n", "");
    let dir = folder("hub-language", &english);
    let hub = start(&dir);

    assert_eq!(error(&current(&hub)), Some(AppError::InvalidSettings));
    assert!(view(&hub).language_refused);

    fs::write(dir.join("config.toml"), LEXIS).unwrap();
    assert!(!view(&hub).language_refused);
    fs::remove_dir_all(&dir).unwrap();
}
