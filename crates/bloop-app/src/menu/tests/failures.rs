//! The status lines of the failures that the hub detects.

use bloop_core::error::Permission;

use super::{RESTART, facts, lexis, opens, status, text, view};
use crate::hub::View;
use crate::menu::{Action, Facts};
use crate::settings;

#[test]
fn a_config_that_lost_its_content_asks_to_restore_it() {
    let view = View {
        settings: Err(settings::Invalid::Lost),
        ..view()
    };

    assert_eq!(
        status(&facts(), &view),
        [opens(
            "config.toml: missing or empty, restore its content",
            Action::OpenConfig
        )]
    );
}

#[test]
fn a_language_that_lexis_refuses_opens_the_config() {
    let view = View {
        lexis: Some(lexis()),
        language_refused: true,
        ..view()
    };

    assert_eq!(
        status(&facts(), &view),
        [
            opens(
                "config.toml: Lexis needs language = \"fr\"",
                Action::OpenConfig
            ),
            text("Lexis · French · No chat"),
        ]
    );
}

#[test]
fn a_refused_microphone_has_one_line_at_start_and_after_it() {
    for missing in [Vec::new(), vec![Permission::Microphone]] {
        let facts = Facts {
            missing,
            microphone: || false,
            ..facts()
        };

        assert_eq!(
            status(&facts, &view()),
            [
                opens(
                    "Allow Microphone access…",
                    Action::OpenPermission(Permission::Microphone)
                ),
                text(RESTART),
            ]
        );
    }
}
