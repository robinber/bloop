//! The settings file `~/Library/Application Support/Bloop/config.toml`, and the prompts folder next to it.
//!
//! The settings hub reads the file at each dictation key press and each time the status menu opens.
//! A missing key has its default value.
//! When the file does not exist at start, Bloop writes the commented template. It never changes an existing file at start.
//! It also writes a commented empty `dictionary.toml` when that file does not exist.
//! Each menu choice writes one key, or lists of `[refine.apps]`: a `Change`.
//! A change that keeps the text of the file writes nothing.
//! The first application change writes the whole `[refine.apps]` table, then a change writes the lists that change.
//! The comments and the other keys stay.
//! The errors and the log never contain the file content, because a parser message can quote a value.

mod edit;
mod schema;
mod template;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::dictionary;
use crate::files::{self, FileError};
use crate::prompts::AppLists;
pub(crate) use schema::{AppId, HoldMs, PromptName, Settings, parse};

/// The settings folder in the home folder.
const FOLDER: &str = "Library/Application Support/Bloop";

/// The size limit of `config.toml`, in bytes.
pub(crate) const LIMIT: u64 = 64 * 1024;

/// The paths of the settings folder.
pub(crate) struct Paths {
    pub(crate) config: PathBuf,
    /// The folder of the prompt files of the user.
    pub(crate) prompts: PathBuf,
    pub(crate) dictionary: PathBuf,
    /// The empty file that the Bloop process locks, so that a second process does not run.
    pub(crate) lock: PathBuf,
}

impl Paths {
    /// Returns the paths in the home folder, or `None` when the home folder is unknown.
    pub(crate) fn in_home() -> Option<Self> {
        std::env::home_dir().map(|home| Self::new(&home.join(FOLDER)))
    }

    /// Returns the paths in the settings folder `folder`.
    pub(crate) fn new(folder: &Path) -> Self {
        Self {
            config: folder.join("config.toml"),
            prompts: folder.join("prompts"),
            dictionary: folder.join("dictionary.toml"),
            lock: folder.join("bloop.lock"),
        }
    }
}

/// Why the settings file is invalid. It contains no file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Invalid {
    /// The file is larger than [`LIMIT`].
    TooLarge,
    /// The file exists, but Bloop cannot read it as UTF-8 text.
    Unreadable(io::ErrorKind),
    /// The parser rejected the file: syntax, value type, value out of its limits, or unknown key.
    /// `line` starts at 1. It is `None` when the parser gives no position.
    Parse { line: Option<usize> },
    /// The `schema` value is not 1.
    Schema { line: Option<usize> },
    /// The file is missing or empty, although this process read its content before.
    Lost,
}

impl From<FileError> for Invalid {
    fn from(error: FileError) -> Self {
        match error {
            FileError::TooLarge => Self::TooLarge,
            FileError::Unreadable(kind) => Self::Unreadable(kind),
        }
    }
}

/// A change of one setting from the status menu: one key of `config.toml`, or the lists of `[refine.apps]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// `[refine] enabled`: the state of "Correct text".
    Correction(bool),
    /// `[refine] prompt`.
    Prompt(PromptName),
    /// `[chat] model`.
    Model(String),
    /// `[dictation] hold_ms`.
    Hold(HoldMs),
    /// `[lexis] enabled`: `true` when the Lexis server transcribes.
    Lexis(bool),
    /// `[refine.apps]`: adds `app` to the list of `prompt`, and removes it from every other list.
    AddApp { prompt: PromptName, app: AppId },
    /// `[refine.apps]`: removes `app` from the list of `prompt`.
    RemoveApp { prompt: PromptName, app: AppId },
}

/// Why Bloop did not save a change. It contains no file content.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotSaved {
    /// The current file is invalid, or the new file is larger than [`LIMIT`]. Bloop does not change the file.
    Invalid(Invalid),
    /// The write of the new file failed.
    Write(io::ErrorKind),
}

/// Writes the template when `config.toml` does not exist, the empty dictionary when `dictionary.toml` does not exist,
/// and creates the prompts folder. A failure logs a warning with the error kind. Then Bloop continues.
pub(crate) fn prepare(paths: &Paths) {
    match files::write_if_missing(&paths.config, &template::template()) {
        Ok(true) => tracing::info!("the settings file did not exist, Bloop wrote the template"),
        Ok(false) => {}
        Err(error) => tracing::warn!(kind = ?error.kind(), "the settings template is not written"),
    }
    match files::write_if_missing(&paths.dictionary, dictionary::TEMPLATE) {
        Ok(true) => tracing::info!("the dictionary file did not exist, Bloop wrote it"),
        Ok(false) => {}
        Err(error) => tracing::warn!(kind = ?error.kind(), "the empty dictionary is not written"),
    }
    if let Err(error) = fs::create_dir_all(&paths.prompts) {
        tracing::warn!(kind = ?error.kind(), "the prompts folder is not created");
    }
}

/// Writes `change` to the file at `path`, after it checks the current file.
/// When the file does not exist, it starts from the template, and it creates the folder.
/// When the file exists and the change keeps its text, it writes nothing, so that an editor of the file sees no change.
/// `defaults` are the application lists that apply while the file has no `[refine.apps]` table.
pub(crate) fn write(path: &Path, change: &Change, defaults: &AppLists) -> Result<(), NotSaved> {
    let current =
        files::read_bounded(path, LIMIT).map_err(|error| NotSaved::Invalid(error.into()))?;
    let exists = current.is_some();
    let text = current.unwrap_or_else(template::template);
    let settings = parse(&text).map_err(NotSaved::Invalid)?;
    let new = edit::with_change(&text, change, &settings, defaults).map_err(NotSaved::Invalid)?;
    if exists && new == text {
        return Ok(());
    }
    if u64::try_from(new.len()).map_or(true, |len| len > LIMIT) {
        return Err(NotSaved::Invalid(Invalid::TooLarge));
    }
    files::replace(path, &new).map_err(|error| NotSaved::Write(error.kind()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;

    use super::{
        AppId, Change, HoldMs, Invalid, LIMIT, NotSaved, Paths, PromptName, Settings, parse,
        prepare, write,
    };
    use crate::dictionary;
    use crate::files::read_bounded;
    use crate::files::tests::scratch_dir;
    use crate::prompts::{self, AppLists};
    use crate::settings::template::template;

    /// Reads and parses the file at `path`, as the settings hub does. Returns `None` when the file does not exist.
    fn read(path: &Path) -> Result<Option<Settings>, Invalid> {
        read_bounded(path, LIMIT)?
            .map(|text| parse(&text))
            .transpose()
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let dir = scratch_dir("settings-missing");

        assert_eq!(read(&dir.join("config.toml")), Ok(None));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_first_start_writes_the_templates_and_creates_the_prompts_folder() {
        let dir = scratch_dir("settings-first");
        let paths = Paths::new(&dir.join("Bloop"));

        prepare(&paths);

        assert_eq!(fs::read_to_string(&paths.config).unwrap(), template());
        assert!(paths.prompts.is_dir());
        assert_eq!(read(&paths.config), Ok(Some(Settings::default())));
        let text = fs::read_to_string(&paths.dictionary).unwrap();
        assert_eq!(text, dictionary::TEMPLATE);
        assert_eq!(
            dictionary::parse(&text).unwrap().terms().vocabulary,
            [] as [String; 0]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_later_start_keeps_the_existing_files_byte_for_byte() {
        let dir = scratch_dir("settings-later");
        let paths = Paths::new(&dir);
        let text = b"# mine\r\n[refine]\r\nenabled = true\r\n";
        let words = b"[[entry]]\r\nwritten = \"objc2\"\r\n";
        fs::write(&paths.config, text).unwrap();
        fs::write(&paths.dictionary, words).unwrap();

        prepare(&paths);

        assert_eq!(fs::read(&paths.config).unwrap(), text);
        assert_eq!(fs::read(&paths.dictionary).unwrap(), words);
        let settings = read(&paths.config).unwrap().unwrap();
        assert!(settings.refine.enabled);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_over_the_limit_is_invalid_and_the_write_does_not_change_it() {
        let dir = scratch_dir("settings-large");
        let path = dir.join("config.toml");
        let text = format!(
            "schema = 1\n{}",
            "#".repeat(usize::try_from(LIMIT).unwrap())
        );
        fs::write(&path, &text).unwrap();

        assert_eq!(read(&path), Err(Invalid::TooLarge));
        assert_eq!(
            write(&path, &Change::Correction(true), &AppLists::new()),
            Err(NotSaved::Invalid(Invalid::TooLarge))
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_that_makes_the_file_larger_than_the_limit_is_not_saved() {
        let dir = scratch_dir("settings-grows");
        let path = dir.join("config.toml");
        let head = "schema = 1\n";
        let text = format!(
            "{head}{}\n",
            "#".repeat(usize::try_from(LIMIT).unwrap() - head.len() - 8)
        );
        fs::write(&path, &text).unwrap();

        assert_eq!(read(&path), Ok(Some(Settings::default())));
        assert_eq!(
            write(&path, &Change::Correction(true), &AppLists::new()),
            Err(NotSaved::Invalid(Invalid::TooLarge))
        );
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_application_change_that_makes_the_file_larger_than_the_limit_is_not_saved() {
        let dir = scratch_dir("settings-grows-apps");
        let path = dir.join("config.toml");
        let head = "schema = 1\n";
        let text = format!(
            "{head}{}\n",
            "#".repeat(usize::try_from(LIMIT).unwrap() - head.len() - 64)
        );
        fs::write(&path, &text).unwrap();
        let change = Change::AddApp {
            prompt: PromptName::try_from("mail".to_owned()).unwrap(),
            app: AppId::try_from("com.apple.Terminal".to_owned()).unwrap(),
        };

        assert_eq!(
            write(&path, &change, &prompts::default_lists(|_| true)),
            Err(NotSaved::Invalid(Invalid::TooLarge))
        );
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_write_creates_the_folder_and_the_file() {
        let dir = scratch_dir("settings-new");
        let path = dir.join("Bloop").join("config.toml");

        write(&path, &Change::Correction(true), &AppLists::new()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            template().replace("[refine]\nenabled = false ", "[refine]\nenabled = true  ")
        );
        assert!(read(&path).unwrap().unwrap().refine.enabled);

        write(&path, &Change::Correction(false), &AppLists::new()).unwrap();
        assert!(!read(&path).unwrap().unwrap().refine.enabled);
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["config.toml"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_to_the_current_value_keeps_the_file() {
        let dir = scratch_dir("settings-unchanged");
        let path = dir.join("config.toml");
        let text = "schema = 1\n\n[dictation]\nhold_ms = 300\n\n[chat]\nprovider = \"mistral\"\nmodel = \"mistral-small-latest\"\n\n[refine]\nenabled = true\nprompt = \"code\"\n\n[refine.apps]\ncode = [\"com.apple.Terminal\"]\n";
        fs::write(&path, text).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        let code = PromptName::try_from("code".to_owned()).unwrap();
        let changes = [
            Change::Correction(true),
            Change::Prompt(code.clone()),
            Change::Model("mistral-small-latest".to_owned()),
            Change::Hold(HoldMs::try_from(300).unwrap()),
            Change::AddApp {
                prompt: code,
                app: AppId::try_from("com.apple.Terminal".to_owned()).unwrap(),
            },
        ];

        for change in &changes {
            assert_eq!(write(&path, change, &AppLists::new()), Ok(()), "{change:?}");
            assert_eq!(fs::metadata(&path).unwrap().ino(), inode, "{change:?}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_write_does_not_change_an_invalid_file() {
        let dir = scratch_dir("settings-invalid");
        let path = dir.join("config.toml");
        let text = b"# Bloop\n[refine]\nenabled = \"yes\"\n";
        fs::write(&path, text).unwrap();

        assert_eq!(
            write(&path, &Change::Correction(true), &AppLists::new()),
            Err(NotSaved::Invalid(Invalid::Parse { line: Some(3) }))
        );
        assert_eq!(fs::read(&path).unwrap(), text);
        fs::remove_dir_all(&dir).unwrap();
    }
}
