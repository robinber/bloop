//! The status lines of the failures that the hub detects.

use super::{facts, opens, status, view};
use crate::hub::View;
use crate::menu::Action;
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
