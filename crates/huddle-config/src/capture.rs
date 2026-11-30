//! The `[capture]` table of `config.toml`: whether the router stores request text, and for how
//! long and how much. Capture is off until `huddle capture on` sets it.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;
use toml_edit::{DocumentMut, Item};

use crate::atomic::write_atomic;
use crate::dashboard_hosts::DEFAULT_CONFIG;
use crate::fault::{CONFIG_FILE, Fault, fault_at, parse_config};

/// What `[capture]` holds; a missing file, table or key reads as its default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CaptureSettings {
    pub enabled: bool,
    pub keep_days: u64,
    pub max_mb: u64,
}

impl Default for CaptureSettings {
    fn default() -> CaptureSettings {
        CaptureSettings {
            enabled: false,
            keep_days: 7,
            max_mb: 2048,
        }
    }
}

/// What reading or writing the capture settings can refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// Any read error other than a missing file: `<file>: <message>`.
    Read { file: String, message: String },
    /// A file that does not parse: the fault's sentence, never a byte of the file.
    Invalid { fault: Fault },
    /// Writing the file failed: `<file>: <message>`.
    Write { file: String, message: String },
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Read { file, message } | CaptureError::Write { file, message } => {
                write!(f, "{file}: {message}")
            }
            CaptureError::Invalid { fault } => write!(f, "{}", fault.sentence(None)),
        }
    }
}

impl std::error::Error for CaptureError {}

/// The settings `path` holds. A missing file gives the defaults; a file that does not parse is
/// refused.
pub fn read(path: &Path) -> Result<CaptureSettings, CaptureError> {
    let Some(text) = read_text(path)? else {
        return Ok(CaptureSettings::default());
    };
    parse(&text)
}

/// Sets `capture.enabled`; answers whether the file changed. A value already in place leaves
/// the file as it is, and a file that does not parse is refused and left as it is. Every other
/// key, comment and blank line stays as the user wrote it, the key's own comment too, and a
/// missing file starts from [`DEFAULT_CONFIG`].
pub fn set_enabled(path: &Path, enabled: bool) -> Result<bool, CaptureError> {
    let file = path.display().to_string();
    let text = read_text(path)?.unwrap_or_else(|| DEFAULT_CONFIG.to_string());
    if parse(&text)?.enabled == enabled {
        return Ok(false);
    }
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|err| CaptureError::Invalid {
            fault: fault_at(CONFIG_FILE, &text, err.span()),
        })?;
    // The file parsed into the typed shape, so `capture` is a table when it is there.
    let Some(section) = doc
        .entry("capture")
        .or_insert(toml_edit::table())
        .as_table_like_mut()
    else {
        return Err(CaptureError::Invalid {
            fault: fault_at(CONFIG_FILE, &text, None),
        });
    };
    match section.get_mut("enabled").and_then(Item::as_value_mut) {
        // Replacing the value keeps the key and the comments around it.
        Some(value) => {
            let decor = value.decor().clone();
            *value = enabled.into();
            *value.decor_mut() = decor;
        }
        None => {
            section.insert("enabled", toml_edit::value(enabled));
        }
    }
    write_atomic(path, doc.to_string().as_bytes(), 0o644).map_err(|err| CaptureError::Write {
        file,
        message: err.to_string(),
    })?;
    Ok(true)
}

fn read_text(path: &Path) -> Result<Option<String>, CaptureError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CaptureError::Read {
            file: path.display().to_string(),
            message: err.to_string(),
        }),
    }
}

fn parse(text: &str) -> Result<CaptureSettings, CaptureError> {
    parse_config(text)
        .map(|file| file.capture)
        .map_err(|fault| CaptureError::Invalid { fault })
}
