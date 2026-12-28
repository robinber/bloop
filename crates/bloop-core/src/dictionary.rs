//! The dictionary of the user: the written forms of names and terms, and the forms heard instead.

use std::collections::HashSet;
use std::fmt;

/// One entry of the dictionary.
///
/// `Debug` shows only the number of heard forms, never a text.
pub struct DictionaryEntry {
    /// The forms that the speech model writes instead, when the user knows them.
    pub heard: Vec<String>,
    /// The form that the text must contain.
    pub written: String,
}

impl fmt::Debug for DictionaryEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DictionaryEntry")
            .field("heard", &self.heard.len())
            .finish_non_exhaustive()
    }
}

/// A heard form and the written form that replaces it.
///
/// `Debug` shows no text.
#[derive(Clone, PartialEq, Eq)]
pub struct Replacement {
    /// The form that the speech model writes.
    pub heard: String,
    /// The form that the text must contain in its place.
    pub written: String,
}

impl fmt::Debug for Replacement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Replacement").finish_non_exhaustive()
    }
}

/// Returns the form that identifies `heard`: lowercase, with each run of whitespace as one space.
/// Two heard forms with the same key are the same form for a replacement.
#[must_use]
pub fn heard_key(heard: &str) -> String {
    heard
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The entries of the dictionary, in file order.
///
/// `Debug` shows only the number of entries, never their text.
pub struct Dictionary {
    entries: Vec<DictionaryEntry>,
}

impl Dictionary {
    /// Keeps the entries in the given order.
    #[must_use]
    pub fn new(entries: Vec<DictionaryEntry>) -> Self {
        Self { entries }
    }

    /// Returns the written forms for `TranscriptionOptions::vocabulary`, in entry order.
    /// A written form that occurs again is not repeated.
    #[must_use]
    pub fn written_forms(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.entries
            .iter()
            .map(|entry| entry.written.as_str())
            .filter(|written| seen.insert(*written))
            .map(str::to_owned)
            .collect()
    }

    /// Returns one pair for each heard form, for `TranscriptionOptions::replacements`, in entry order.
    /// A heard form whose [`heard_key`] occurs again keeps its first written form.
    #[must_use]
    pub fn replacements(&self) -> Vec<Replacement> {
        let mut seen = HashSet::new();
        self.entries
            .iter()
            .flat_map(|entry| entry.heard.iter().map(move |heard| (heard, entry)))
            .filter(|(heard, _)| seen.insert(heard_key(heard)))
            .map(|(heard, entry)| Replacement {
                heard: heard.clone(),
                written: entry.written.clone(),
            })
            .collect()
    }
}

impl fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dictionary")
            .field("entries", &self.entries.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{Dictionary, DictionaryEntry, Replacement, heard_key};

    fn entry(heard: &[&str], written: &str) -> DictionaryEntry {
        DictionaryEntry {
            heard: heard.iter().map(|form| (*form).to_owned()).collect(),
            written: written.to_owned(),
        }
    }

    #[test]
    fn written_forms_keep_the_entry_order_without_repeats() {
        let dictionary = Dictionary::new(vec![
            entry(&[], "objc2"),
            entry(&["rust fmt"], "rustfmt"),
            entry(&["obj c 2"], "objc2"),
            entry(&[], "Voxtral"),
            entry(&["rust format"], "rustfmt"),
        ]);

        assert_eq!(dictionary.written_forms(), ["objc2", "rustfmt", "Voxtral"]);
    }

    #[test]
    fn replacements_give_one_pair_for_each_heard_form_in_entry_order() {
        let dictionary = Dictionary::new(vec![
            entry(&[], "Voxtral"),
            entry(&["rust fmt", "rust format"], "rustfmt"),
            entry(&["obj c 2"], "objc2"),
        ]);

        let pairs: Vec<(String, String)> = dictionary
            .replacements()
            .into_iter()
            .map(|pair| (pair.heard, pair.written))
            .collect();

        assert_eq!(
            pairs,
            [
                ("rust fmt".to_owned(), "rustfmt".to_owned()),
                ("rust format".to_owned(), "rustfmt".to_owned()),
                ("obj c 2".to_owned(), "objc2".to_owned()),
            ]
        );
    }

    #[test]
    fn a_heard_form_that_occurs_again_keeps_its_first_written_form() {
        let dictionary = Dictionary::new(vec![
            entry(&["Rust  FMT"], "rustfmt"),
            entry(&["rust fmt", "obj c 2"], "objc2"),
        ]);

        let written: Vec<String> = dictionary
            .replacements()
            .into_iter()
            .map(|pair| pair.written)
            .collect();

        assert_eq!(written, ["rustfmt", "objc2"]);
        assert_eq!(heard_key(" Rust\t FMT "), "rust fmt");
    }

    #[test]
    fn an_empty_dictionary_has_no_written_forms_and_no_replacements() {
        let dictionary = Dictionary::new(Vec::new());

        assert_eq!(dictionary.written_forms(), [] as [String; 0]);
        assert_eq!(dictionary.replacements(), [] as [Replacement; 0]);
    }

    #[test]
    fn debug_shows_the_number_of_entries_but_not_their_text() {
        let dictionary =
            Dictionary::new(vec![entry(&[], "objc2"), entry(&["rust fmt"], "rustfmt")]);

        let debug = format!("{dictionary:?}");

        assert_eq!(debug, "Dictionary { entries: 2 }");
    }

    #[test]
    fn the_debug_of_an_entry_and_of_a_replacement_shows_no_text() {
        let with_heard = entry(&["private heard"], "private written");
        let without_heard = entry(&[], "private written");
        let pair = Replacement {
            heard: "private heard".to_owned(),
            written: "private written".to_owned(),
        };

        assert_eq!(
            format!("{with_heard:?}"),
            "DictionaryEntry { heard: 1, .. }"
        );
        assert_eq!(
            format!("{without_heard:?}"),
            "DictionaryEntry { heard: 0, .. }"
        );
        assert_eq!(format!("{pair:?}"), "Replacement { .. }");
    }
}
