//! Whether `config.toml` parses: the one check every reader of the file in the router agrees on.
//! A fault names the file and the parser's line and column, never a byte of the file: the
//! parser's own error text can quote the offending line, so it is never kept.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

use crate::capture::CaptureSettings;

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
/// The fields are decoded only to be checked, never read.
#[derive(Deserialize)]
#[allow(dead_code)]
struct Shape {
    #[serde(default)]
    dashboard: DashboardShape,
    #[serde(default)]
    capture: CaptureSettings,
}

#[derive(Deserialize, Default)]
#[allow(dead_code)]
struct DashboardShape {
    #[serde(default)]
    hosts: Vec<String>,
}

/// The parsed `config.toml` at `path`: `None` when the file is missing (every setting at its
/// default), a fault when it cannot be read, is not TOML, or holds a value of the wrong type in
/// `[dashboard]` or `[capture]`.
pub fn read_config(path: &Path) -> Result<Option<toml::Table>, Fault> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(Fault {
                file: CONFIG_FILE,
                position: None,
            });
        }
    };
    let fault = |span: Option<std::ops::Range<usize>>| Fault {
        file: CONFIG_FILE,
        position: span.map(|span| position_of(&text, span.start)),
    };
    toml::from_str::<Shape>(&text).map_err(|error| fault(error.span()))?;
    let table = text
        .parse::<toml::Table>()
        .map_err(|error| fault(error.span()))?;
    Ok(Some(table))
}

/// Whether `config.toml` at `path` parses; a missing file does.
pub fn check_config(path: &Path) -> Result<(), Fault> {
    read_config(path).map(drop)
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
    fn s89_the_column_counts_characters() {
        assert_eq!(
            position_of("a = 1\né = = 2\n", "a = 1\né = ".len()),
            Position { line: 2, column: 5 }
        );
    }
}
