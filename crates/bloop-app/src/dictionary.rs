//! The dictionary file `~/Library/Application Support/Bloop/dictionary.toml`.
//!
//! The settings hub reads the file at each dictation key press and each time the status menu opens.
//! A missing file gives an empty dictionary.
//! When the file does not exist at start, Bloop writes a commented empty dictionary.
//! The errors and the log never contain the file content, because a parser message can quote an entry.

use std::collections::HashSet;
use std::io;

use bloop_core::dictionary::{Dictionary, DictionaryEntry};
use serde::Deserialize;
use toml::Spanned;

use crate::files::{FileError, line};

/// The size limit of `dictionary.toml`, in bytes.
pub(crate) const LIMIT: u64 = 256 * 1024;

/// The commented empty dictionary that Bloop writes when `dictionary.toml` does not exist.
pub(crate) const TEMPLATE: &str = r##"# Bloop dictionary: the names and terms that the dictation must spell correctly.
# Each entry gives one written form. Bloop gives the written forms to the speech provider.
# A change applies from the next dictation. To use an example, remove the "#" at the start of its lines.

# [[entry]]
# written = "Tokio"

# [[entry]]
# heard = "obj c 2"           # Optional: what the speech model writes instead. One form, or a list: ["obj c 2", "object c 2"].
# written = "objc2"           # A Lexis server writes this form in place of each heard form.
"##;

/// Why the dictionary file is invalid. It contains no file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Invalid {
    /// The file is larger than [`LIMIT`].
    TooLarge,
    /// The file exists, but Bloop cannot read it as UTF-8 text.
    Unreadable(io::ErrorKind),
    /// The parser rejected the file: syntax, value type, missing key, or unknown key.
    /// `line` starts at 1. It is `None` when the parser gives no position.
    Parse { line: Option<usize> },
    /// The `written` value of an entry is empty or contains only whitespace.
    EmptyWritten { line: Option<usize> },
    /// A `heard` form of an entry contains no letter and no digit.
    EmptyHeard { line: Option<usize> },
    /// A `heard` form of an entry occurs before in the file, ignoring case and spacing.
    RepeatedHeard { line: Option<usize> },
}

impl From<FileError> for Invalid {
    fn from(error: FileError) -> Self {
        match error {
            FileError::TooLarge => Self::TooLarge,
            FileError::Unreadable(kind) => Self::Unreadable(kind),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    entry: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    heard: Option<Spanned<Heard>>,
    written: Spanned<String>,
}

/// A `heard` value: one form, or a list of forms.
#[derive(Deserialize)]
#[serde(untagged)]
enum Heard {
    One(String),
    List(Vec<String>),
}

impl From<Heard> for Vec<String> {
    fn from(heard: Heard) -> Self {
        match heard {
            Heard::One(form) => vec![form],
            Heard::List(forms) => forms,
        }
    }
}

/// Returns the form that identifies `heard`: lowercase, with each run of whitespace as one space.
/// Two heard forms with the same key are the same form for a replacement.
fn heard_key(heard: &str) -> String {
    heard
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns the dictionary of a valid file. The error gives the line, never the entry or the parser message.
pub(crate) fn parse(text: &str) -> Result<Dictionary, Invalid> {
    let file: File = toml::from_str(text).map_err(|error| Invalid::Parse {
        line: error.span().and_then(|span| line(text, span.start)),
    })?;
    let mut seen = HashSet::new();
    file.entry
        .into_iter()
        .map(|entry| {
            let start = entry.written.span().start;
            let written = entry.written.into_inner();
            if written.trim().is_empty() {
                return Err(Invalid::EmptyWritten {
                    line: line(text, start),
                });
            }
            let mut heard = Vec::new();
            if let Some(value) = entry.heard {
                let line = line(text, value.span().start);
                heard = value.into_inner().into();
                for form in &heard {
                    if !form.chars().any(char::is_alphanumeric) {
                        return Err(Invalid::EmptyHeard { line });
                    }
                    if !seen.insert(heard_key(form)) {
                        return Err(Invalid::RepeatedHeard { line });
                    }
                }
            }
            Ok(DictionaryEntry { heard, written })
        })
        .collect::<Result<_, _>>()
        .map(Dictionary::new)
}

#[cfg(test)]
mod tests {
    use super::{Invalid, TEMPLATE, parse};

    const VALID: &str = r#"
[[entry]]
written = "objc2"

[[entry]]
heard = "rust fmt"
written = "rustfmt"
"#;

    fn parse_error(text: &str) -> Invalid {
        parse(text).map(|_| ()).unwrap_err()
    }

    #[test]
    fn a_valid_file_gives_its_written_forms_in_order() {
        let dictionary = parse(VALID).unwrap();

        assert_eq!(dictionary.terms().vocabulary, ["objc2", "rustfmt"]);
        assert_eq!(format!("{dictionary:?}"), "Dictionary { entries: 2 }");
    }

    #[test]
    fn an_entry_without_a_heard_form_is_valid() {
        let dictionary = parse("[[entry]]\nwritten = \"Voxtral\"\n").unwrap();

        assert_eq!(dictionary.terms().vocabulary, ["Voxtral"]);
    }

    #[test]
    fn the_template_is_an_empty_dictionary() {
        assert_eq!(
            parse(TEMPLATE).unwrap().terms().vocabulary,
            [] as [String; 0]
        );
    }

    #[test]
    fn the_template_examples_are_valid_entries_without_the_comment_marks() {
        let examples: Vec<&str> = TEMPLATE
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter(|line| line.starts_with('[') || line.contains(" = "))
            .collect();

        assert_eq!(
            parse(&examples.join("\n")).unwrap().terms().vocabulary,
            ["Tokio", "objc2"]
        );
    }

    #[test]
    fn a_file_without_entries_gives_an_empty_dictionary() {
        assert_eq!(parse("").unwrap().terms().vocabulary, [] as [String; 0]);
    }

    #[test]
    fn a_syntax_error_gives_its_line() {
        let text = "[[entry]]\nwritten = \"objc2\"\n\n[[entry]]\nwritten = \"rustfmt\n";

        assert_eq!(parse_error(text), Invalid::Parse { line: Some(5) });
    }

    #[test]
    fn an_unknown_key_is_an_error_without_the_file_content() {
        let text = "[[entry]]\nwritten = \"objc2\"\nspoken = \"secret\"\n";

        let error = parse_error(text);

        assert_eq!(error, Invalid::Parse { line: Some(3) });
        assert_eq!(format!("{error:?}"), "Parse { line: Some(3) }");
    }

    #[test]
    fn an_unknown_table_is_an_error() {
        let text = "[[entry]]\nwritten = \"objc2\"\n\n[[entries]]\nwritten = \"Voxtral\"\n";

        assert_eq!(parse_error(text), Invalid::Parse { line: Some(4) });
    }

    #[test]
    fn a_written_form_of_another_type_is_an_error() {
        let text = "[[entry]]\nwritten = 2\n";

        assert_eq!(parse_error(text), Invalid::Parse { line: Some(2) });
    }

    #[test]
    fn an_entry_without_a_written_form_is_an_error() {
        let text = "[[entry]]\nwritten = \"objc2\"\n\n[[entry]]\nheard = \"rust fmt\"\n";

        assert_eq!(parse_error(text), Invalid::Parse { line: Some(4) });
    }

    #[test]
    fn an_empty_written_form_is_an_error_with_its_line() {
        for written in ["\"\"", "\" \t \""] {
            let text =
                format!("[[entry]]\nwritten = \"objc2\"\n\n[[entry]]\nwritten = {written}\n");

            assert_eq!(
                parse_error(&text),
                Invalid::EmptyWritten { line: Some(5) },
                "{written}"
            );
        }
    }

    #[test]
    fn a_heard_value_is_one_form_or_a_list_of_forms() {
        let text = "[[entry]]\nheard = \"rust fmt\"\nwritten = \"rustfmt\"\n\n[[entry]]\nheard = [\"obj c 2\", \"object c 2\"]\nwritten = \"objc2\"\n\n[[entry]]\nheard = []\nwritten = \"Voxtral\"\n";

        let pairs: Vec<(String, String)> = parse(text)
            .unwrap()
            .terms()
            .replacements
            .into_iter()
            .map(|pair| (pair.heard, pair.written))
            .collect();

        assert_eq!(
            pairs,
            [
                ("rust fmt".to_owned(), "rustfmt".to_owned()),
                ("obj c 2".to_owned(), "objc2".to_owned()),
                ("object c 2".to_owned(), "objc2".to_owned()),
            ]
        );
    }

    #[test]
    fn a_heard_value_of_another_type_is_an_error_with_its_line() {
        for heard in ["2", "[\"obj c 2\", 2]", "{ form = \"obj c 2\" }"] {
            let text = format!("[[entry]]\nwritten = \"objc2\"\nheard = {heard}\n");

            assert_eq!(
                parse_error(&text),
                Invalid::Parse { line: Some(3) },
                "{heard}"
            );
        }
    }

    #[test]
    fn a_heard_form_without_a_letter_or_a_digit_is_an_error_with_its_line() {
        for heard in ["\"\"", "\" \"", "\"...\"", "[\"obj c 2\", \"-\"]"] {
            let text = format!("[[entry]]\nheard = {heard}\nwritten = \"objc2\"\n");

            assert_eq!(
                parse_error(&text),
                Invalid::EmptyHeard { line: Some(2) },
                "{heard}"
            );
        }
    }

    #[test]
    fn a_heard_form_that_occurs_before_is_an_error_with_its_line() {
        let across = "[[entry]]\nheard = \"rust fmt\"\nwritten = \"rustfmt\"\n\n[[entry]]\nheard = \"Rust  FMT\"\nwritten = \"objc2\"\n";
        let within = "[[entry]]\nheard = [\"rust fmt\", \"rust fmt\"]\nwritten = \"rustfmt\"\n";

        assert_eq!(
            parse_error(across),
            Invalid::RepeatedHeard { line: Some(6) }
        );
        assert_eq!(
            parse_error(within),
            Invalid::RepeatedHeard { line: Some(2) }
        );
        assert_eq!(
            format!("{:?}", parse_error(across)),
            "RepeatedHeard { line: Some(6) }"
        );
    }
}
