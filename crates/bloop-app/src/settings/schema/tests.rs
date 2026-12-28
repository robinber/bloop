use std::time::Duration;

use bloop_providers::{ChatConfig, LexisConfig, TranscriberConfig};

use super::{Settings, parse};
use crate::settings::Invalid;

/// The correction state of a valid file.
fn correction(text: &str) -> Result<bool, Invalid> {
    parse(text).map(|settings| settings.refine.enabled)
}

/// The line of the error, for a file that must be invalid.
fn error_line(text: &str) -> Option<usize> {
    match parse(text) {
        Err(Invalid::Parse { line }) => line,
        other => panic!("{text:?} gives {other:?}"),
    }
}

#[test]
fn an_empty_file_turns_the_correction_off() {
    assert_eq!(correction(""), Ok(false));
}

#[test]
fn the_refine_table_gives_the_correction_state() {
    assert_eq!(correction("[refine]\nenabled = true\n"), Ok(true));
    assert_eq!(correction("[refine]\nenabled = false\n"), Ok(false));
    assert_eq!(correction("[refine]\n"), Ok(false));
}

#[test]
fn schema_1_is_valid() {
    assert_eq!(correction("schema = 1\n"), Ok(false));
    assert_eq!(
        correction("schema = 1\n\n[refine]\nenabled = true\n"),
        Ok(true)
    );
}

#[test]
fn another_schema_is_an_error_with_its_line() {
    assert_eq!(
        parse("# Bloop\nschema = 2\n"),
        Err(Invalid::Schema { line: Some(2) })
    );
    assert_eq!(
        parse("schema = 0\n"),
        Err(Invalid::Schema { line: Some(1) })
    );
}

#[test]
fn an_unknown_key_is_an_error_without_the_file_content() {
    let error = parse("schema = 1\nsecret = \"dictée\"\n").unwrap_err();

    assert_eq!(error, Invalid::Parse { line: Some(2) });
    assert_eq!(format!("{error:?}"), "Parse { line: Some(2) }");
}

#[test]
fn an_unknown_refine_key_is_an_error() {
    assert_eq!(
        parse("[refine]\nenabled = true\nstyle = \"natural-light\"\n"),
        Err(Invalid::Parse { line: Some(3) })
    );
}

#[test]
fn a_value_of_another_type_is_an_error() {
    assert_eq!(
        parse("schema = 1\n\n[refine]\nenabled = \"yes\"\n"),
        Err(Invalid::Parse { line: Some(4) })
    );
    assert_eq!(
        parse("schema = \"1\"\n"),
        Err(Invalid::Parse { line: Some(1) })
    );
}

#[test]
fn an_empty_file_gives_the_default_settings() {
    let settings = parse("").unwrap();

    assert_eq!(settings, Settings::default());
    assert_eq!(
        settings.dictation.hold_ms.duration(),
        Duration::from_millis(220)
    );
    assert_eq!(settings.dictation.language.as_str(), "fr");
    assert_eq!(settings.transcriber, TranscriberConfig::default());
    assert!(!settings.lexis.enabled);
    assert_eq!(settings.lexis.port.get(), 8765);
    assert!(!settings.lexis.proofread);
    assert_eq!(settings.chat, ChatConfig::default());
    assert!(!settings.refine.enabled);
    assert_eq!(settings.refine.prompt.as_str(), "natural-light");
}

#[test]
fn a_present_table_without_keys_gives_the_default_values() {
    let tables = [
        "[dictation]\n",
        "[transcriber]\nprovider = \"mistral\"\n",
        "[lexis]\n",
        "[chat]\nprovider = \"mistral\"\n",
        "[refine]\n",
    ];
    for text in tables {
        assert_eq!(parse(text), Ok(Settings::default()), "{text}");
    }
}

#[test]
fn the_tables_give_their_values() {
    let text = "[dictation]\nhold_ms = 300\nlanguage = \"en\"\n\n\
                [transcriber]\nprovider = \"mistral\"\nmodel = \"voxtral-test\"\ntarget_streaming_delay_ms = 240\n\n\
                [chat]\nprovider = \"mistral\"\nmodel = \"mistral-small-latest\"\n\n\
                [refine]\nenabled = true\nprompt = \"dev\"\n";

    let settings = parse(text).unwrap();

    assert_eq!(
        settings.dictation.hold_ms.duration(),
        Duration::from_millis(300)
    );
    assert_eq!(settings.dictation.language.as_str(), "en");
    assert_ne!(settings.transcriber, TranscriberConfig::default());
    assert_eq!(settings.chat.model(), "mistral-small-latest");
    assert!(settings.refine.enabled);
    assert_eq!(settings.refine.prompt.as_str(), "dev");
}

#[test]
fn the_hold_time_accepts_100_to_1000_ms() {
    for value in [100, 1000] {
        let settings = parse(&format!("[dictation]\nhold_ms = {value}\n")).unwrap();

        assert_eq!(settings.dictation.hold_ms.get(), value);
    }
}

#[test]
fn a_hold_time_outside_its_limits_is_an_error_with_the_line_of_the_value() {
    for value in ["99", "1001", "0", "-1", "65636"] {
        let text = format!("schema = 1\n[dictation]\nhold_ms = {value}\n");

        assert_eq!(error_line(&text), Some(3), "{value}");
    }
}

#[test]
fn the_language_is_two_lowercase_ascii_letters() {
    for value in ["en", "de"] {
        let settings = parse(&format!("[dictation]\nlanguage = \"{value}\"\n")).unwrap();

        assert_eq!(settings.dictation.language.as_str(), value);
    }
    for value in ["", "f", "fra", "FR", "Fr", "é", "f1"] {
        let text = format!("[dictation]\nhold_ms = 220\nlanguage = \"{value}\"\n");

        assert_eq!(error_line(&text), Some(3), "{value}");
    }
}

#[test]
fn the_prompt_name_accepts_1_to_64_letters_digits_underscores_and_hyphens() {
    let longest = "a".repeat(64);
    for value in ["a", "Dev_2-b", longest.as_str()] {
        let settings = parse(&format!("[refine]\nprompt = \"{value}\"\n")).unwrap();

        assert_eq!(settings.refine.prompt.as_str(), value);
    }
}

#[test]
fn an_invalid_prompt_name_is_an_error_with_its_line() {
    let too_long = "a".repeat(65);
    for value in ["../x", "", too_long.as_str(), "a b", "dev.md", "/dev", "é"] {
        let text = format!("[refine]\nenabled = true\nprompt = \"{value}\"\n");

        assert_eq!(error_line(&text), Some(3), "{value}");
    }
}

#[test]
fn an_unknown_key_in_each_table_is_an_error_with_its_line() {
    let cases = [
        ("schema = 1\nvoice = 1\n", 2),
        ("[dictation]\nhold_ms = 220\nhold = 220\n", 3),
        ("[lexis]\nenabled = true\nhost = \"x\"\n", 3),
        ("[refine]\nenabled = true\nmodel = \"x\"\n", 3),
        ("[voice]\nenabled = true\n", 1),
    ];
    for (text, line) in cases {
        assert_eq!(error_line(text), Some(line), "{text}");
    }
}

#[test]
fn the_lexis_table_gives_its_values_and_keeps_the_transcriber() {
    let settings = parse(
        "[transcriber]\nprovider = \"mistral\"\n\n[lexis]\nenabled = true\nport = 9000\nproofread = true\n",
    )
    .unwrap();

    assert_eq!(
        settings.lexis,
        LexisConfig {
            enabled: true,
            port: 9000.try_into().unwrap(),
            proofread: true,
        }
    );
    assert_eq!(settings.transcriber, TranscriberConfig::default());
}

#[test]
fn a_lexis_port_outside_1_to_65535_is_an_error_with_its_line() {
    for value in ["0", "65536", "-1", "\"8765\""] {
        let text = format!("[lexis]\nport = {value}\n");

        assert_eq!(error_line(&text), Some(2), "{value}");
    }
}

#[test]
fn the_dictation_key_is_not_a_setting() {
    assert_eq!(
        error_line("[dictation]\nkey = \"right_command\"\n"),
        Some(2)
    );
}

#[test]
fn an_unknown_key_in_a_provider_table_gives_the_line_of_the_table() {
    let cases = [
        "schema = 1\n\n[transcriber]\nprovider = \"mistral\"\nlanguage = \"fr\"\n",
        "schema = 1\n\n[chat]\nprovider = \"mistral\"\ntemperature = 0.5\n",
    ];
    for text in cases {
        assert_eq!(error_line(text), Some(3), "{text}");
    }
}

#[test]
fn a_wrong_type_is_an_error_with_its_line() {
    let cases = [
        ("dictation = 1\n", 1),
        ("[dictation]\nhold_ms = \"220\"\n", 2),
        ("[dictation]\nlanguage = 1\n", 2),
        ("[refine]\nprompt = 1\n", 2),
        ("[transcriber]\nprovider = 1\n", 2),
    ];
    for (text, line) in cases {
        assert_eq!(error_line(text), Some(line), "{text}");
    }
}

#[test]
fn a_wrong_type_in_a_provider_table_gives_the_line_of_the_table() {
    let cases = [
        "schema = 1\n\n[transcriber]\nprovider = \"mistral\"\ntarget_streaming_delay_ms = \"480\"\n",
        "schema = 1\n\n[chat]\nprovider = \"mistral\"\nmodels = \"mistral-small-latest\"\n",
    ];
    for text in cases {
        assert_eq!(error_line(text), Some(3), "{text}");
    }
}

#[test]
fn a_transcription_model_with_a_space_is_an_invalid_setting() {
    let text = "schema = 1\n\n[transcriber]\nprovider = \"mistral\"\nmodel = \"voxtral mini\"\n";

    assert_eq!(error_line(text), Some(3));
}

#[test]
fn a_missing_provider_table_gives_the_default_config() {
    let settings = parse("schema = 1\n\n[refine]\nenabled = true\n").unwrap();

    assert_eq!(settings.transcriber, TranscriberConfig::default());
    assert_eq!(settings.chat, ChatConfig::default());
}

#[test]
fn a_present_provider_table_needs_the_provider_key() {
    let cases = [
        "schema = 1\n\n[transcriber]\nmodel = \"voxtral-test\"\n",
        "schema = 1\n\n[chat]\nmodel = \"mistral-small-latest\"\n",
    ];
    for text in cases {
        assert_eq!(error_line(text), Some(3), "{text}");
    }
}

#[test]
fn an_unknown_provider_is_an_error_with_its_own_line() {
    let cases = [
        "[transcriber]\nmodel = \"voxtral-test\"\nprovider = \"other\"\n",
        "[chat]\nmodel = \"mistral-small-latest\"\nprovider = \"Mistral\"\n",
    ];
    for text in cases {
        assert_eq!(error_line(text), Some(3), "{text}");
    }
}

/// The lists of `[refine.apps]` of a valid file, or `None` when the file has no such table.
fn apps(text: &str) -> Option<Vec<(String, Vec<String>)>> {
    let apps = parse(text).unwrap().refine.apps?;
    let lists = apps
        .iter()
        .map(|(prompt, list)| {
            let list = list.iter().map(|app| app.as_str().to_owned()).collect();
            (prompt.as_str().to_owned(), list)
        })
        .collect();
    Some(lists)
}

fn lists(lists: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    lists
        .iter()
        .map(|(prompt, list)| {
            let list = list.iter().map(|&app| app.to_owned()).collect();
            ((*prompt).to_owned(), list)
        })
        .collect()
}

#[test]
fn without_the_apps_table_the_file_has_no_lists() {
    assert_eq!(apps(""), None);
    assert_eq!(apps("[refine]\nenabled = true\n"), None);
}

#[test]
fn an_empty_apps_table_is_present_without_a_list() {
    for text in ["[refine.apps]\n", "[refine]\napps = {}\n"] {
        assert_eq!(apps(text), Some(lists(&[])), "{text}");
    }
}

#[test]
fn the_apps_table_gives_the_list_of_each_prompt_in_each_form() {
    let expected = Some(lists(&[
        ("code", &["com.apple.Terminal"]),
        (
            "natural-light",
            &["net.whatsapp.WhatsApp", "com.apple.MobileSMS"],
        ),
    ]));
    for text in [
        "[refine.apps]\ncode = [\"com.apple.Terminal\"]\nnatural-light = [\"net.whatsapp.WhatsApp\", \"com.apple.MobileSMS\"]\n",
        "[refine]\napps = { code = [\"com.apple.Terminal\"], natural-light = [\"net.whatsapp.WhatsApp\", \"com.apple.MobileSMS\"] }\n",
        "[refine]\nenabled = true\napps.code = [\"com.apple.Terminal\"]\napps.natural-light = [\"net.whatsapp.WhatsApp\", \"com.apple.MobileSMS\"]\n",
    ] {
        assert_eq!(apps(text), expected, "{text}");
    }
}

#[test]
fn an_empty_list_and_a_key_for_an_unknown_prompt_are_valid() {
    assert_eq!(
        apps("[refine.apps]\ncode = []\nmail = [\"com.apple.mail\"]\n"),
        Some(lists(&[("code", &[]), ("mail", &["com.apple.mail"])]))
    );
}

#[test]
fn the_bundle_identifier_accepts_1_to_255_letters_digits_dots_hyphens_and_underscores() {
    let longest = "a".repeat(255);
    for value in [
        "a",
        "com.todesktop.230313mzl4w4u92",
        "dev.warp.Warp-Stable",
        "org.my_app",
        longest.as_str(),
    ] {
        assert_eq!(
            apps(&format!("[refine.apps]\ncode = [\"{value}\"]\n")),
            Some(lists(&[("code", &[value])]))
        );
    }
}

#[test]
fn an_invalid_bundle_identifier_is_an_error_with_its_line() {
    let too_long = "a".repeat(256);
    for value in [
        "",
        "com apple",
        "com/apple",
        "é",
        too_long.as_str(),
        "com.*",
    ] {
        let text = format!("[refine.apps]\ncode = [\"{value}\"]\n");

        assert_eq!(error_line(&text), Some(2), "{value}");
    }
}

#[test]
fn a_wrong_type_or_an_invalid_prompt_name_in_the_apps_table_is_an_error_with_its_line() {
    let cases = [
        "[refine.apps]\ncode = \"com.apple.Terminal\"\n",
        "[refine.apps]\ncode = [1]\n",
        "[refine.apps]\n\"bad name\" = []\n",
        "[refine]\napps = [\"com.apple.Terminal\"]\n",
    ];
    for text in cases {
        assert_eq!(error_line(text), Some(2), "{text}");
    }
}

#[test]
fn an_application_repeated_in_one_list_is_kept_once() {
    assert_eq!(
        apps(
            "[refine.apps]\ncode = [\"com.apple.Terminal\", \"dev.zed.Zed\", \"com.apple.Terminal\"]\n"
        ),
        Some(lists(&[("code", &["com.apple.Terminal", "dev.zed.Zed"])]))
    );
}

#[test]
fn an_application_in_two_lists_gives_the_line_of_the_table_header() {
    let text = "schema = 1\n\n[refine]\nenabled = true\n\n[refine.apps]\ncode = [\"com.apple.Terminal\"]\nmail = [\"dev.zed.Zed\", \"com.apple.Terminal\"]\n";

    assert_eq!(error_line(text), Some(6));
}
