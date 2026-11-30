//! Whether `config.toml` and `providers.toml` parse: the one check every reader of each file
//! agrees on. `config.toml` is decoded into one typed shape that knows every section and key, so
//! an unknown key, a wrong type or a value out of range is a fault like a syntax error. A fault
//! names the file, the line and column and, when it is a plain word, the key; never a value: the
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
    /// What is wrong at that position.
    pub problem: Problem,
}

/// What is wrong in a file. A key or section is named only when it is a plain word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Not TOML, or the file cannot be read.
    Syntax,
    /// A section the file does not have.
    UnknownSection { section: Option<String> },
    /// A key its section does not have.
    UnknownKey(Place),
    /// A value of the wrong type.
    WrongType(Place),
    /// A value of the right type that the setting does not accept.
    OutOfRange(Place),
}

/// Where a key sits: its name and its section's, each only when it is a plain word.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    pub key: Option<String>,
    pub section: Option<String>,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = self.file;
        let (what, place) = match &self.problem {
            Problem::Syntax => {
                return match self.position {
                    Some(Position { line, column }) => {
                        write!(f, "{file} does not parse (line {line}, column {column})")
                    }
                    None => write!(f, "{file} does not parse"),
                };
            }
            Problem::UnknownSection { section } => {
                let name = section
                    .as_deref()
                    .map(|s| format!(" [{s}]"))
                    .unwrap_or_default();
                write!(f, "{file}: unknown section{name}")?;
                return self.write_where(f, section.is_some());
            }
            Problem::UnknownKey(place) => ("unknown key", place),
            Problem::WrongType(place) => ("wrong type", place),
            Problem::OutOfRange(place) => ("value out of range", place),
        };
        let joiner = if matches!(self.problem, Problem::UnknownKey(_)) {
            " "
        } else {
            " for "
        };
        write!(f, "{file}: {what}")?;
        if let Some(key) = &place.key {
            write!(f, "{joiner}\"{key}\"")?;
        }
        if let Some(section) = &place.section {
            write!(f, " in [{section}]")?;
        }
        self.write_where(f, place.key.is_some())
    }
}

impl Fault {
    /// ` (line L)` when the key names the spot, ` (line L, column C)` when the position must.
    fn write_where(&self, f: &mut fmt::Formatter<'_>, named: bool) -> fmt::Result {
        match self.position {
            Some(Position { line, .. }) if named => write!(f, " (line {line})"),
            Some(Position { line, column }) => write!(f, " (line {line}, column {column})"),
            None => Ok(()),
        }
    }
}

/// Every section and key `config.toml` has, as `DEFAULT_CONFIG` lists them. Every key is
/// optional; anything else is a fault.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Shape {
    #[serde(default)]
    dashboard: DashboardShape,
    #[serde(default)]
    history: HistoryShape,
    #[serde(default)]
    router: RouterShape,
    #[serde(default)]
    capture: CaptureShape,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DashboardShape {
    #[serde(default)]
    hosts: Vec<toml::Spanned<String>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct HistoryShape {
    keep_days: Option<toml::Spanned<u64>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RouterShape {
    http2: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CaptureShape {
    enabled: Option<bool>,
    keep_days: Option<u64>,
    max_mb: Option<u64>,
}

/// One read of a `config.toml` that parses, every setting decoded; a missing key is `None` or
/// its default.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigFile {
    /// `[dashboard] hosts`, each a bare host name, sorted and deduplicated.
    pub hosts: Vec<String>,
    /// `[history] keep_days`, a positive whole number when present.
    pub keep_days: Option<u64>,
    /// `[router] http2`.
    pub http2: Option<bool>,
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
/// (every setting at its default), a fault when it cannot be read, is not TOML, or holds an
/// unknown section or key, a value of the wrong type, or a value its setting refuses.
pub fn read_config(path: &Path) -> Result<Option<ConfigFile>, Fault> {
    let Some(text) = read_text(CONFIG_FILE, path)? else {
        return Ok(None);
    };
    parse_config(&text).map(Some)
}

/// `config.toml`'s text decoded, or its first fault.
pub fn parse_config(text: &str) -> Result<ConfigFile, Fault> {
    let shape = toml::from_str::<Shape>(text).map_err(|error| decode_fault(text, &error))?;
    let out_of_range = |span: std::ops::Range<usize>| {
        let position = position_of(text, span.start);
        Fault {
            file: CONFIG_FILE,
            position: Some(position),
            problem: Problem::OutOfRange(place_at(text, position.line)),
        }
    };
    let mut hosts = Vec::new();
    for raw in &shape.dashboard.hosts {
        let host = crate::dashboard_hosts::normalize(raw.get_ref())
            .map_err(|_| out_of_range(raw.span()))?;
        hosts.push(host);
    }
    hosts.sort();
    hosts.dedup();
    let keep_days = match shape.history.keep_days {
        Some(days) if *days.get_ref() == 0 => return Err(out_of_range(days.span())),
        days => days.map(toml::Spanned::into_inner),
    };
    let defaults = CaptureSettings::default();
    let capture = CaptureSettings {
        enabled: shape.capture.enabled.unwrap_or(defaults.enabled),
        keep_days: shape.capture.keep_days.unwrap_or(defaults.keep_days),
        max_mb: shape.capture.max_mb.unwrap_or(defaults.max_mb),
    };
    Ok(ConfigFile {
        hosts,
        keep_days,
        http2: shape.router.http2,
        capture,
    })
}

/// The fault a decode error names: its kind from the decoder's own words, which are read and
/// dropped, and its key and section from the file's structure at that line.
fn decode_fault(text: &str, error: &toml::de::Error) -> Fault {
    let Some(span) = error.span() else {
        return Fault {
            file: CONFIG_FILE,
            position: None,
            problem: Problem::Syntax,
        };
    };
    let position = position_of(text, span.start);
    let message = error.message();
    let place = place_at(text, position.line);
    let header = header_name(text, position.line);
    let problem = if message.starts_with("unknown field") {
        match header {
            // The bad name is the header itself: a section the file does not have.
            Some(section) if place.key.is_none() => Problem::UnknownSection {
                section: plain(&section),
            },
            _ => Problem::UnknownKey(place),
        }
    } else if message.starts_with("invalid type") || message.starts_with("invalid value") {
        Problem::WrongType(place)
    } else {
        Problem::Syntax
    };
    Fault {
        file: CONFIG_FILE,
        position: Some(position),
        problem,
    }
}

/// The key on line `line` (the text before its `=`) and the section above it, each kept only
/// when it is a plain word.
fn place_at(text: &str, line: usize) -> Place {
    let row = text.lines().nth(line.saturating_sub(1)).unwrap_or("");
    let key = row.split_once('=').and_then(|(key, _)| plain(key.trim()));
    let section = text
        .lines()
        .take(line.saturating_sub(1))
        .filter_map(section_of)
        .last()
        .and_then(|name| plain(&name));
    Place { key, section }
}

/// The section a header line on `line` names, when that line is a header.
fn header_name(text: &str, line: usize) -> Option<String> {
    section_of(text.lines().nth(line.saturating_sub(1))?)
}

/// The name of a `[section]` or `[[section]]` header line.
fn section_of(row: &str) -> Option<String> {
    let row = row.trim();
    let inner = row.strip_prefix('[')?;
    let end = inner.find(']')?;
    Some(inner[..end].trim_matches(['[', ' ']).to_string())
}

/// `word` when it is a plain word: lowercase letters, digits, `_` and `-`, 1 to 32 bytes.
fn plain(word: &str) -> Option<String> {
    let ok = !word.is_empty()
        && word.len() <= 32
        && word
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    ok.then(|| word.to_string())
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
            problem: Problem::Syntax,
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
        problem: Problem::Syntax,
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
        assert_eq!(fault_of("[history]\nkeep_days = 7\n"), Ok(()));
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
        assert_eq!(read.keep_days, Some(7));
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
            problem: Problem::Syntax,
        };
        assert_eq!(
            no_position.sentence(Some(FaultMode::LastGood)),
            "config.toml does not parse: fix it. Until then the running router keeps its last good settings and deletes nothing."
        );
        assert!(check_all(&dir.join("missing.toml"), &dir.join("nowhere")).is_empty());
    }

    /// Every config.toml an older huddle wrote, word for word: `DEFAULT_CONFIG` of each release
    /// and what `capture on` and the host words wrote into it.
    const OLDER_CONFIGS: [&str; 7] = [
        // v0.0.3 and v0.0.4: add-dashboard-host and remove-dashboard-host rewrote the whole file.
        "# Managed by huddle: huddle add-dashboard-host / remove-dashboard-host rewrite this file.\n[dashboard]\nhosts = []\n",
        // The same, with a host listed.
        "# Managed by huddle: huddle add-dashboard-host / remove-dashboard-host rewrite this file.\n[dashboard]\nhosts = [\"huddle.example\"]\n",
        // v0.0.5 to v0.0.9: DEFAULT_CONFIG.
        "# huddle settings. A missing line means its default.\n\n[dashboard]\n# Names besides the loopback that may reach the dashboard's read-only paths,\n# such as \"huddle.example\". huddle add-dashboard-host and remove-dashboard-host edit this list.\nhosts = []\n\n[history]\n# Days of request history to keep.\nkeep_days = 90\n",
        // v0.0.5 to v0.0.11: the host words edit `hosts` in place.
        "# huddle settings. A missing line means its default.\n\n[dashboard]\n# Names besides the loopback that may reach the dashboard's read-only paths,\n# such as \"huddle.example\". huddle add-dashboard-host and remove-dashboard-host edit this list.\nhosts = [\"huddle.example\"]\n\n[history]\n# Days of request history to keep.\nkeep_days = 90\n",
        // v0.0.10 and v0.0.11: DEFAULT_CONFIG.
        "# huddle settings. A missing line means its default.\n\n[dashboard]\n# Names besides the loopback that may reach the dashboard's read-only paths,\n# such as \"huddle.example\". huddle add-dashboard-host and remove-dashboard-host edit this list.\nhosts = []\n\n[history]\n# Days of request history to keep.\nkeep_days = 90\n\n[router]\n# Speak HTTP/2 to the Anthropic API when it offers it; false keeps HTTP/1.1.\n# Read when the router starts.\nhttp2 = true\n\n[capture]\n# Store each request's text for the dashboard. huddle capture on and off edit this line.\nenabled = false\n# Days to keep stored text.\nkeep_days = 7\n# Megabytes of stored text to keep.\nmax_mb = 2048\n",
        // v0.0.10 and v0.0.11: capture on edits `enabled` in place.
        "# huddle settings. A missing line means its default.\n\n[dashboard]\n# Names besides the loopback that may reach the dashboard's read-only paths,\n# such as \"huddle.example\". huddle add-dashboard-host and remove-dashboard-host edit this list.\nhosts = []\n\n[history]\n# Days of request history to keep.\nkeep_days = 90\n\n[router]\n# Speak HTTP/2 to the Anthropic API when it offers it; false keeps HTTP/1.1.\n# Read when the router starts.\nhttp2 = true\n\n[capture]\n# Store each request's text for the dashboard. huddle capture on and off edit this line.\nenabled = true\n# Days to keep stored text.\nkeep_days = 7\n# Megabytes of stored text to keep.\nmax_mb = 2048\n",
        // v0.0.10 and v0.0.11: capture on over a v0.0.5 to v0.0.9 file appends the table.
        "# huddle settings. A missing line means its default.\n\n[dashboard]\n# Names besides the loopback that may reach the dashboard's read-only paths,\n# such as \"huddle.example\". huddle add-dashboard-host and remove-dashboard-host edit this list.\nhosts = []\n\n[history]\n# Days of request history to keep.\nkeep_days = 90\n[capture]\nenabled = true\n",
    ];

    #[test]
    fn s92_every_default_config_is_no_fault() {
        let home = TempHome::new();
        assert_eq!(
            check_config(&home.root().join("config.toml")),
            Ok(()),
            "missing"
        );
        for text in [
            crate::dashboard_hosts::DEFAULT_CONFIG,
            "",
            "# only a comment\n\n# and another\n",
            "[dashboard]\n[history]\n[router]\n[capture]\n",
        ] {
            assert_eq!(fault_of(text), Ok(()), "{text}");
        }
        for text in OLDER_CONFIGS {
            assert_eq!(fault_of(text), Ok(()), "{text}");
        }
    }

    #[test]
    fn s92_a_fault_names_a_plain_key_and_never_a_value() {
        let named = |text: &str| fault_of(text).expect_err("a fault").to_string();
        assert_eq!(
            named("[capture]\nkeepdays = 30\n"),
            "config.toml: unknown key \"keepdays\" in [capture] (line 2)"
        );
        assert_eq!(
            named("# x\n[router]\nhttp2 = \"FAKE-TOKEN-0000\"\n"),
            "config.toml: wrong type for \"http2\" in [router] (line 3)"
        );
        assert_eq!(
            named("[captur]\n"),
            "config.toml: unknown section [captur] (line 1)"
        );
        assert_eq!(
            named("[history]\nkeep_days = 0\n"),
            "config.toml: value out of range for \"keep_days\" in [history] (line 2)"
        );
        assert_eq!(
            named("[dashboard]\nhosts = [\"FAKE-TOKEN-0000 x\"]\n"),
            "config.toml: value out of range for \"hosts\" in [dashboard] (line 2)"
        );
        let odd = named("[capture]\n\"FAKE-TOKEN-0000.x\" = 1\n");
        assert!(
            odd.starts_with("config.toml: unknown key in [capture] (line 2, column "),
            "{odd}"
        );
        assert!(!odd.contains("FAKE-TOKEN-0000"), "{odd}");
        assert!(named("top = 1\n").starts_with("config.toml: unknown key \"top\" (line 1)"));
    }

    #[test]
    fn s89_the_column_counts_characters() {
        assert_eq!(
            position_of("a = 1\né = = 2\n", "a = 1\né = ".len()),
            Position { line: 2, column: 5 }
        );
    }
}
