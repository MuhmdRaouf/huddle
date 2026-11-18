//! The `[capture]` table of `config.toml`: whether the router stores request text, and for how
//! long and how much. Capture is off until `huddle capture on` sets it.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;
use toml_edit::DocumentMut;

use crate::atomic::write_atomic;
use crate::dashboard_hosts::DEFAULT_CONFIG;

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
    /// Malformed file or a bad `[capture]` value: `<file>: <detail>`.
    Invalid { file: String, detail: String },
    /// Writing the file failed: `<file>: <message>`.
    Write { file: String, message: String },
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Read { file, message } | CaptureError::Write { file, message } => {
                write!(f, "{file}: {message}")
            }
            CaptureError::Invalid { file, detail } => {
                write!(f, "{file}: not valid config ({detail})")
            }
        }
    }
}

impl std::error::Error for CaptureError {}

#[derive(Deserialize, Default)]
struct ConfigFile {
    #[serde(default)]
    capture: CaptureSettings,
}

/// The settings `path` holds. A missing file gives the defaults.
pub fn read(path: &Path) -> Result<CaptureSettings, CaptureError> {
    let Some(text) = read_text(path)? else {
        return Ok(CaptureSettings::default());
    };
    parse(path, &text)
}

/// Sets `capture.enabled`; answers whether the file changed. A value already in place leaves
/// the file as it is. Every other key, comment and blank line stays as the user wrote it, and a
/// missing file starts from [`DEFAULT_CONFIG`].
pub fn set_enabled(path: &Path, enabled: bool) -> Result<bool, CaptureError> {
    let file = path.display().to_string();
    let text = read_text(path)?.unwrap_or_else(|| DEFAULT_CONFIG.to_string());
    if parse(path, &text)?.enabled == enabled {
        return Ok(false);
    }
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|err| CaptureError::Invalid {
            file: file.clone(),
            detail: err.message().to_string(),
        })?;
    let Some(section) = doc
        .entry("capture")
        .or_insert(toml_edit::table())
        .as_table_like_mut()
    else {
        return Err(CaptureError::Invalid {
            file,
            detail: "capture is not a table".to_string(),
        });
    };
    section.insert("enabled", toml_edit::value(enabled));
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

fn parse(path: &Path, text: &str) -> Result<CaptureSettings, CaptureError> {
    toml::from_str::<ConfigFile>(text)
        .map(|parsed| parsed.capture)
        .map_err(|err| CaptureError::Invalid {
            file: path.display().to_string(),
            detail: err.message().to_string(),
        })
}
