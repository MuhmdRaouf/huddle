//! Whether `config.toml` and `providers.toml` parse: the one check every reader of each file in
//! the router agrees on. A fault names the file and the parser's line and column, never a byte of the file: the
//! parser's own error text can quote the offending line, so it is never kept.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

use crate::capture::CaptureSettings;
pub use crate::providers_file::PROVIDERS_FILE;
use crate::providers_file::providers_path;

/// The name a fault gives for `config.toml`.
pub const CONFIG_FILE: &str = "config.toml";

/// Where the parser stopped, both counted from 1; the column counts characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

/// A settings file that does not parse, or cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub file: &'static str,
    /// `None` when the parser gives no position, or the file cannot be read.
    pub position: Option<Position>,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.position {
            Some(Position { line, column }) => write!(
                f,
                "{} does not parse (line {line}, column {column})",
                self.file
            ),
            None => write!(f, "{} does not parse", self.file),
        }
    }
}

/// Every table of `config.toml` that a typed reader decodes. A file that fails this shape is one
/// the hosts or the capture reader would refuse, so the check and the readers never disagree.
#[derive(Deserialize)]
struct Shape {
    #[serde(default)]
    dashboard: DashboardShape,
    #[serde(default)]
    capture: CaptureSettings,
}

#[derive(Deserialize, Default)]
struct DashboardShape {
    #[serde(default)]
    hosts: Vec<String>,
}

/// One read of a `config.toml` that parses: the whole table, and the two typed tables the router
/// follows while it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigFile {
    pub table: toml::Table,
    /// `[dashboard] hosts` as written; each still has to be a bare host name.
    pub hosts: Vec<String>,
    pub capture: CaptureSettings,
}

/// How a router runs while a file is broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultMode {
    /// The file was broken when the router started: Claude models only, no provider lane, and
    /// for config.toml no capture and no dashboard host.
    Reduced,
    /// The file broke while the router ran: it keeps the settings of its last good read.
    LastGood,
}

impl FaultMode {
    /// The name the dashboard and health answers carry.
    pub fn name(self) -> &'static str {
        match self {
            FaultMode::Reduced => "reduced",
            FaultMode::LastGood => "last_good",
        }
    }

    /// The mode a name stands for; `None` for any other name.
    pub fn from_name(name: &str) -> Option<FaultMode> {
        match name {
            "reduced" => Some(FaultMode::Reduced),
            "last_good" => Some(FaultMode::LastGood),
            _ => None,
        }
    }
}

/// When a caller tells of a broken file: how the running router took it, what the next start
/// does because no router runs, or neither, when a running router has not named it yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    Running(FaultMode),
    NextStart,
    Unknown,
}

impl Fault {
    /// The one sentence every surface shows for this fault: the file, where the parser stopped
    /// and what to do, then what huddle does meanwhile. `mode` is `None` when the caller cannot
    /// tell how a running router took the break. Never a byte of the file.
    pub fn sentence(&self, mode: Option<FaultMode>) -> String {
        let config = self.file == CONFIG_FILE;
        let meanwhile = match (mode, config) {
            (Some(FaultMode::Reduced), true) => {
                "huddle serves Claude models only, captures nothing and deletes nothing"
            }
            (Some(FaultMode::Reduced), false) => "huddle serves Claude models only",
            (Some(FaultMode::LastGood), true) => {
                "the running router keeps its last good settings and deletes nothing"
            }
            (Some(FaultMode::LastGood), false) => {
                "the running router keeps its last good provider lanes"
            }
            (None, true) => "huddle keeps the settings it has and deletes nothing",
            (None, false) => "huddle keeps the provider lanes it has",
        };
        format!("{self}: fix it. Until then {meanwhile}.")
    }

    /// The sentence for a router that is not running: what its next start does.
    pub fn next_start_sentence(&self) -> String {
        let meanwhile = if self.file == CONFIG_FILE {
            "huddle serves Claude models only, captures nothing and deletes nothing"
        } else {
            "huddle serves Claude models only"
        };
        format!("{self}: fix it. At its next start {meanwhile}.")
    }

    /// The sentence at `moment`.
    pub fn sentence_at(&self, moment: Moment) -> String {
        match moment {
            Moment::Running(mode) => self.sentence(Some(mode)),
            Moment::NextStart => self.next_start_sentence(),
            Moment::Unknown => self.sentence(None),
        }
    }
}

/// Every settings file that does not parse now, config.toml first: a parse check only, with no
/// router call.
pub fn check_all(config_path: &Path, config_dir: &Path) -> Vec<Fault> {
    [
        check_config(config_path).err(),
        check_providers(config_dir).err(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The shape `providers_file` decodes; the field is decoded only to be checked.
#[derive(Deserialize)]
#[allow(dead_code)]
struct ProvidersShape {
    #[serde(default)]
    providers: Vec<String>,
}

/// The parsed `config.toml` at `path`, from one read of the file: `None` when it is missing
/// (every setting at its default), a fault when it cannot be read, is not TOML, or holds a value
/// of the wrong type in `[dashboard]` or `[capture]`.
pub fn read_config(path: &Path) -> Result<Option<ConfigFile>, Fault> {
    let Some(text) = read_text(CONFIG_FILE, path)? else {
        return Ok(None);
    };
    let fault = |span: Option<std::ops::Range<usize>>| fault_at(CONFIG_FILE, &text, span);
    let shape = toml::from_str::<Shape>(&text).map_err(|error| fault(error.span()))?;
    let table = text
        .parse::<toml::Table>()
        .map_err(|error| fault(error.span()))?;
    Ok(Some(ConfigFile {
        table,
        hosts: shape.dashboard.hosts,
        capture: shape.capture,
    }))
}

/// Whether `config.toml` at `path` parses; a missing file does.
pub fn check_config(path: &Path) -> Result<(), Fault> {
    read_config(path).map(drop)
}

/// Whether `providers.toml` in `config_dir` parses as the providers list. A missing or empty
/// file does: it enables no provider.
pub fn check_providers(config_dir: &Path) -> Result<(), Fault> {
    let Some(text) = read_text(PROVIDERS_FILE, &providers_path(config_dir))? else {
        return Ok(());
    };
    toml::from_str::<ProvidersShape>(&text)
        .map(drop)
        .map_err(|error| fault_at(PROVIDERS_FILE, &text, error.span()))
}

/// The file's text, `None` when it is missing; a file that cannot be read is a fault with no
/// position. Bytes that are not UTF-8 read as replacement characters, as the readers do.
fn read_text(file: &'static str, path: &Path) -> Result<Option<String>, Fault> {
    match fs::read(path) {
        Ok(raw) => Ok(Some(String::from_utf8_lossy(&raw).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Fault {
            file,
            position: None,
        }),
    }
}

/// The fault for `file` at the parser's `span` in `text`: its line and column, never the text.
pub(crate) fn fault_at(
    file: &'static str,
    text: &str,
    span: Option<std::ops::Range<usize>>,
) -> Fault {
    Fault {
        file,
        position: span.map(|span| position_of(text, span.start)),
    }
}

/// The line and column of byte `offset` in `text`, both from 1.
fn position_of(text: &str, offset: usize) -> Position {
    let before = text.get(..offset.min(text.len())).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let column = before[line_start..].chars().count() + 1;
    Position { line, column }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_testkit::temp_home::TempHome;

    fn fault_of(text: &str) -> Result<(), Fault> {
        let home = TempHome::new();
        let path = home.root().join("config.toml");
        fs::write(&path, text).expect("write");
        check_config(&path)
    }

    #[test]
    fn s89_a_missing_file_and_a_good_file_parse() {
        let home = TempHome::new();
        assert_eq!(check_config(&home.root().join("config.toml")), Ok(()));
        assert_eq!(fault_of(crate::dashboard_hosts::DEFAULT_CONFIG), Ok(()));
        assert_eq!(
            fault_of("[history]\nkeep_days = 7\n[other]\nx = 1\n"),
            Ok(())
        );
    }

    #[test]
    fn s89_a_broken_file_is_a_fault_with_its_position_and_no_content() {
        let fault =
            fault_of("[capture]\nenabled = true\nFAKE-TOKEN-0000 = = 1\n").expect_err("a fault");
        assert_eq!(fault.file, "config.toml");
        let position = fault.position.expect("a position");
        assert_eq!(position.line, 3, "{fault}");
        assert!(!fault.to_string().contains("FAKE-TOKEN-0000"), "{fault}");
        assert!(
            fault
                .to_string()
                .starts_with("config.toml does not parse (line 3, column "),
            "{fault}"
        );
    }

    #[test]
    fn s89_a_value_a_reader_refuses_is_a_fault() {
        let fault = fault_of("[capture]\nenabled = \"FAKE-TOKEN-0000\"\n").expect_err("a fault");
        assert_eq!(fault.position.map(|p| p.line), Some(2), "{fault}");
        assert!(!fault.to_string().contains("FAKE-TOKEN-0000"), "{fault}");
        assert!(fault_of("dashboard = 5\n").is_err());
        assert!(fault_of("[dashboard]\nhosts = \"one\"\n").is_err());
    }

    #[test]
    fn s90_a_providers_file_that_does_not_parse_is_a_fault_and_empty_or_missing_is_none() {
        let home = TempHome::new();
        let dir = home.root();
        assert_eq!(check_providers(dir), Ok(()), "a missing file");
        fs::write(dir.join("providers.toml"), "").expect("write");
        assert_eq!(check_providers(dir), Ok(()), "an empty file");
        fs::write(dir.join("providers.toml"), "providers = []\n").expect("write");
        assert_eq!(check_providers(dir), Ok(()));
        fs::write(
            dir.join("providers.toml"),
            "providers = [\"kimi\"\nFAKE-TOKEN-0000 = = 1\n",
        )
        .expect("write");
        let fault = check_providers(dir).expect_err("a fault");
        assert_eq!(fault.file, "providers.toml");
        assert_eq!(fault.position.map(|p| p.line), Some(2), "{fault}");
        assert!(!fault.to_string().contains("FAKE-TOKEN-0000"), "{fault}");
        fs::write(dir.join("providers.toml"), "providers = \"kimi\"\n").expect("write");
        assert!(check_providers(dir).is_err(), "a value of the wrong type");
    }

    #[test]
    fn s90_one_read_gives_every_reader_its_settings() {
        let home = TempHome::new();
        let path = home.root().join("config.toml");
        fs::write(
            &path,
            "[dashboard]\nhosts = [\"hub.example\"]\n[capture]\nenabled = true\n[history]\nkeep_days = 7\n",
        )
        .expect("write");
        let read = read_config(&path).expect("parses").expect("present");
        assert_eq!(read.hosts, vec!["hub.example".to_string()]);
        assert!(read.capture.enabled);
        assert_eq!(read.capture.keep_days, 7, "the capture default");
        assert_eq!(read.table["history"]["keep_days"].as_integer(), Some(7));
    }

    #[test]
    fn s91_the_fault_sentence_never_holds_file_content() {
        let home = TempHome::new();
        let dir = home.root();
        fs::write(
            dir.join("config.toml"),
            "[capture]\nenabled = true\nFAKE-TOKEN-0000 = = 1\n",
        )
        .expect("write");
        fs::write(
            dir.join("providers.toml"),
            "providers = [\"kimi\"\nFAKE-TOKEN-0000 = = 1\n",
        )
        .expect("write");
        let faults = check_all(&dir.join("config.toml"), dir);
        assert_eq!(faults.len(), 2);
        let config = &faults[0];
        let column = config.position.map(|p| p.column).expect("a column");
        assert_eq!(
            config.sentence(Some(FaultMode::Reduced)),
            format!(
                "config.toml does not parse (line 3, column {column}): fix it. Until then huddle serves Claude models only, captures nothing and deletes nothing."
            )
        );
        for fault in &faults {
            for mode in [Some(FaultMode::Reduced), Some(FaultMode::LastGood), None] {
                let sentence = fault.sentence(mode);
                assert!(!sentence.contains("FAKE-TOKEN-0000"), "{sentence}");
                assert!(sentence.contains(fault.file), "{sentence}");
                assert!(sentence.contains(": fix it."), "{sentence}");
            }
        }
        assert!(
            faults[1]
                .sentence(Some(FaultMode::LastGood))
                .ends_with("Until then the running router keeps its last good provider lanes.")
        );
        let no_position = Fault {
            file: CONFIG_FILE,
            position: None,
        };
        assert_eq!(
            no_position.sentence(Some(FaultMode::LastGood)),
            "config.toml does not parse: fix it. Until then the running router keeps its last good settings and deletes nothing."
        );
        assert!(check_all(&dir.join("missing.toml"), &dir.join("nowhere")).is_empty());
    }

    #[test]
    fn s89_the_column_counts_characters() {
        assert_eq!(
            position_of("a = 1\né = = 2\n", "a = 1\né = ".len()),
            Position { line: 2, column: 5 }
        );
    }
}
