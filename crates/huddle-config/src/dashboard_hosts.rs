//! The dashboard hosts in `config.toml`: the names besides the loopback that may reach the
//! dashboard's read-only paths. The commands rewrite the whole file, sorted and deduplicated.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use toml_edit::{Array, DocumentMut, Item};

use crate::atomic::write_atomic;
use crate::paths::Paths;

/// The file `setup --install` creates when `config.toml` is missing: every setting at its default.
pub const DEFAULT_CONFIG: &str = "\
# huddle settings. A missing line means its default.

[dashboard]
# Names besides the loopback that may reach the dashboard's read-only paths,
# such as \"huddle.example\". huddle add-dashboard-host and remove-dashboard-host edit this list.
hosts = []

[history]
# Days of request history to keep.
keep_days = 90

[router]
# Speak HTTP/2 to the Anthropic API when it offers it; false keeps HTTP/1.1.
# Read when the router starts.
http2 = true

[capture]
# Store each request's text for the dashboard. huddle capture on and off edit this line.
enabled = false
# Days to keep stored text.
keep_days = 7
# Megabytes of stored text to keep.
max_mb = 2048
";

/// What an add or a remove did, with the normalized host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(String),
    Removed(String),
    Unchanged(String),
}

/// What reading or writing the hosts can refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashboardHostsError {
    /// The value is not a bare host name.
    BadHost { host: String },
    /// Any read error other than a missing file: `<file>: <message>`.
    Read { file: String, message: String },
    /// Malformed file, or a host in it that is not a bare name: `<file>: <detail>`.
    Invalid { file: String, detail: String },
    /// Writing the file failed: `<file>: <message>`.
    Write { file: String, message: String },
}

impl fmt::Display for DashboardHostsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DashboardHostsError::BadHost { host } => write!(
                f,
                "huddle: {host:?} is not a bare host name (letters, digits, dots and hyphens only)"
            ),
            DashboardHostsError::Read { file, message }
            | DashboardHostsError::Write { file, message } => write!(f, "{file}: {message}"),
            DashboardHostsError::Invalid { file, detail } => {
                write!(f, "{file}: not valid config ({detail})")
            }
        }
    }
}

impl std::error::Error for DashboardHostsError {}

#[derive(Deserialize, Default)]
struct ConfigFile {
    #[serde(default)]
    dashboard: DashboardSection,
}

#[derive(Deserialize, Default)]
struct DashboardSection {
    #[serde(default)]
    hosts: Vec<String>,
}

/// `<config_dir>/config.toml`.
pub fn config_path(paths: &Paths) -> PathBuf {
    paths.config_dir.join("config.toml")
}

/// Creates `path` with [`DEFAULT_CONFIG`] when it does not exist; an existing file is never
/// touched. Answers whether the file was written.
pub fn write_default_if_missing(path: &Path) -> Result<bool, DashboardHostsError> {
    crate::files::write_if_missing(path, DEFAULT_CONFIG).map_err(|err| DashboardHostsError::Write {
        file: path.display().to_string(),
        message: err.to_string(),
    })
}

/// The lowercase form of a bare host name: letters, digits, dots and hyphens, no empty label.
/// A scheme, path, port, wildcard, space or empty value is refused.
pub fn normalize(raw: &str) -> Result<String, DashboardHostsError> {
    let host = raw.to_ascii_lowercase();
    let chars_ok = host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    let edges_ok = !host.starts_with(['.', '-']) && !host.ends_with(['.', '-']);
    if host.is_empty() || !chars_ok || !edges_ok || host.contains("..") {
        return Err(DashboardHostsError::BadHost {
            host: raw.to_string(),
        });
    }
    Ok(host)
}

/// The listed hosts, sorted and deduplicated. A missing file lists none.
pub fn read(path: &Path) -> Result<Vec<String>, DashboardHostsError> {
    let file = path.display().to_string();
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(DashboardHostsError::Read {
                file,
                message: err.to_string(),
            });
        }
    };
    let parsed: ConfigFile = toml::from_str(&text).map_err(|err| DashboardHostsError::Invalid {
        file: file.clone(),
        detail: err.message().to_string(),
    })?;
    let mut hosts = Vec::new();
    for raw in &parsed.dashboard.hosts {
        let host = normalize(raw).map_err(|_| DashboardHostsError::Invalid {
            file: file.clone(),
            detail: format!("{raw:?} is not a bare host name"),
        })?;
        hosts.push(host);
    }
    hosts.sort();
    hosts.dedup();
    Ok(hosts)
}

/// Why the hosts the router would trust cannot be listed. Neither carries text of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostsProblem {
    /// The file does not parse; the fault names where.
    DoesNotParse(crate::fault::Fault),
    /// A listed host is not a bare host name.
    BadHost,
}

impl fmt::Display for HostsProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostsProblem::DoesNotParse(fault) => write!(f, "{fault}"),
            HostsProblem::BadHost => {
                write!(
                    f,
                    "a [dashboard] host in config.toml is not a bare host name"
                )
            }
        }
    }
}

/// The hosts the router would trust from the file at `path`, from the same one read the router
/// makes: sorted and deduplicated, none for a missing file. Every problem is named without a
/// byte of the file, so a status line or the dashboard can show it.
pub fn trusted_hosts(path: &Path) -> Result<Vec<String>, HostsProblem> {
    let raw = match crate::fault::read_config(path) {
        Ok(None) => return Ok(Vec::new()),
        Ok(Some(file)) => file.hosts,
        Err(fault) => return Err(HostsProblem::DoesNotParse(fault)),
    };
    let mut hosts = raw
        .iter()
        .map(|host| normalize(host).map_err(|_| HostsProblem::BadHost))
        .collect::<Result<Vec<_>, _>>()?;
    hosts.sort();
    hosts.dedup();
    Ok(hosts)
}

/// Lists `raw`; a host already listed leaves the file as it is.
pub fn add(path: &Path, raw: &str) -> Result<Change, DashboardHostsError> {
    let host = normalize(raw)?;
    let mut hosts = read(path)?;
    if hosts.contains(&host) {
        return Ok(Change::Unchanged(host));
    }
    hosts.push(host.clone());
    hosts.sort();
    write(path, &hosts)?;
    Ok(Change::Added(host))
}

/// Unlists `raw`; a host that is not listed leaves the file as it is.
pub fn remove(path: &Path, raw: &str) -> Result<Change, DashboardHostsError> {
    let host = normalize(raw)?;
    let mut hosts = read(path)?;
    if !hosts.contains(&host) {
        return Ok(Change::Unchanged(host));
    }
    hosts.retain(|listed| *listed != host);
    write(path, &hosts)?;
    Ok(Change::Removed(host))
}

/// Sets `dashboard.hosts` in place: every other key, comment and blank line of the file stays as
/// the user wrote it. A missing file starts from [`DEFAULT_CONFIG`].
fn write(path: &Path, hosts: &[String]) -> Result<(), DashboardHostsError> {
    let file = path.display().to_string();
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => DEFAULT_CONFIG.to_string(),
        Err(err) => {
            return Err(DashboardHostsError::Read {
                file,
                message: err.to_string(),
            });
        }
    };
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|err| DashboardHostsError::Invalid {
            file: file.clone(),
            detail: err.message().to_string(),
        })?;
    let Some(section) = doc
        .entry("dashboard")
        .or_insert(toml_edit::table())
        .as_table_like_mut()
    else {
        return Err(DashboardHostsError::Invalid {
            file,
            detail: "dashboard is not a table".to_string(),
        });
    };
    match section.get_mut("hosts").and_then(Item::as_array_mut) {
        Some(array) => {
            array.clear();
            array.extend(hosts.iter().map(String::as_str));
            array.fmt();
        }
        None => {
            let array: Array = hosts.iter().map(String::as_str).collect();
            section.insert("hosts", toml_edit::value(array));
        }
    }
    write_atomic(path, doc.to_string().as_bytes(), 0o644).map_err(|err| {
        DashboardHostsError::Write {
            file,
            message: err.to_string(),
        }
    })
}
