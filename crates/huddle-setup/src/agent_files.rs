//! Agent files for the Claude model families: one managed file per family
//! in the `agents` folder under the Claude config directory.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use huddle_catalog::models::{ModelInfo, claimed_by, claims, models_for};
use huddle_catalog::providers::Provider;
use huddle_config::models_file;
use huddle_config::paths::Paths;

/// The marker line that says a file is huddle's to manage.
const MANAGED_BY: &[u8] = b"managed-by: huddle";

/// A temp file older than this is leftover work and gets removed.
const STALE_TEMP_AGE: Duration = Duration::from_secs(60);

/// The newest id of each Claude family, order fable, opus, sonnet, haiku.
pub const CLAUDE_MODELS: &[(&str, &str)] = &[
    ("fable", "claude-fable-5-1"),
    ("opus", "claude-opus-5-5"),
    ("sonnet", "claude-sonnet-5-5"),
    ("haiku", "claude-haiku-5-5"),
];

/// What working with the agent files can refuse.
#[derive(Debug)]
pub enum AgentFilesError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// models.toml could not be read, so huddle does not know which agents are wanted.
    Models(models_file::ModelsFileError),
}

impl std::fmt::Display for AgentFilesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentFilesError::Io { path, source } => write!(f, "{}: {}", path.display(), source),
            AgentFilesError::Models(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for AgentFilesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AgentFilesError::Io { source, .. } => Some(source),
            AgentFilesError::Models(error) => Some(error),
        }
    }
}

/// Writes the wanted files and removes a managed file no model wants. Skips a file the user owns.
pub fn sync(paths: &Paths) -> Result<(), AgentFilesError> {
    let dir = paths.claude_dir.join("agents");
    ensure_dir(&dir)?;

    let mut wanted = BTreeMap::new();
    for (_family, id) in CLAUDE_MODELS {
        let (family, ver) = model_parts(id);
        let stem = format!("{family}-{ver}");
        let description = format!("Claude {} {ver}", capitalize(&family));
        let content = file_content(&stem, &description, id);
        wanted.insert(format!("{stem}.md"), content);
    }

    sweep_stale_temps(&dir)?;
    for (name, content) in &wanted {
        write_wanted(&dir, name, content)?;
    }
    for (name, path) in managed_files(&dir)? {
        if wanted.contains_key(&name) || is_provider_agent_file(&name) {
            continue;
        }
        delete_file(&path)?;
    }
    Ok(())
}

/// What `sync_provider` and `remove_provider` did with a provider's agent files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentChange {
    /// The model ids whose files are huddle's after a sync, or were huddle's and are gone after
    /// a removal.
    pub done: Vec<String>,
    /// The file names left as they are because the user owns them.
    pub kept: Vec<String>,
}

/// Writes one agent per wanted model (`models_for` the provider's choice in models.toml), then
/// deletes each managed file of the provider that no wanted model names. A file without huddle's
/// marker is never touched; it is named in `kept` when it holds a wanted name. A model whose id
/// is not a safe file stem gets no file.
pub fn sync_provider(paths: &Paths, provider: &Provider) -> Result<AgentChange, AgentFilesError> {
    let chosen =
        models_file::chosen(&paths.config_dir, provider.id).map_err(AgentFilesError::Models)?;
    let wanted: Vec<ModelInfo> = models_for(provider, chosen.as_deref())
        .into_iter()
        .filter(|model| is_safe_stem(&model.id))
        .collect();
    let dir = paths.claude_dir.join("agents");
    ensure_dir(&dir)?;
    sweep_stale_temps(&dir)?;
    let mut change = AgentChange::default();
    for model in &wanted {
        let name = format!("{}.md", model.id);
        if write_wanted(&dir, &name, &provider_agent_text(provider, model))? {
            change.done.push(model.id.clone());
        } else {
            change.kept.push(name);
        }
    }
    for (stem, path) in managed_provider_files(&dir, provider)? {
        if wanted.iter().all(|model| model.id != stem) {
            delete_file(&path)?;
        }
    }
    Ok(change)
}

/// Deletes every managed agent file whose name the provider's lane claims.
pub fn remove_provider(paths: &Paths, provider: &Provider) -> Result<AgentChange, AgentFilesError> {
    let dir = paths.claude_dir.join("agents");
    let mut change = AgentChange::default();
    match std::fs::metadata(&dir) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(change),
        Err(source) => return Err(AgentFilesError::Io { path: dir, source }),
    }
    for (stem, path) in managed_provider_files(&dir, provider)? {
        delete_file(&path)?;
        change.done.push(stem);
    }
    change.done.sort();
    Ok(change)
}

/// Removes every managed file. Leaves the folder and user files.
pub fn remove_managed(paths: &Paths) -> Result<(), AgentFilesError> {
    let dir = paths.claude_dir.join("agents");
    match std::fs::metadata(&dir) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(AgentFilesError::Io { path: dir, source }),
    }
    for (_name, path) in managed_files(&dir)? {
        delete_file(&path)?;
    }
    Ok(())
}

fn ensure_dir(dir: &Path) -> Result<(), AgentFilesError> {
    std::fs::create_dir_all(dir).map_err(|source| AgentFilesError::Io {
        path: dir.to_path_buf(),
        source,
    })
}

fn dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, AgentFilesError> {
    let mut named = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|source| AgentFilesError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        named.push((name.to_string(), dir.join(name)));
    }
    Ok(named)
}

/// The managed `.md` files in the directory. Unreadable entries are skipped.
fn managed_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, AgentFilesError> {
    let mut managed = Vec::new();
    for (name, path) in dir_entries(dir)? {
        if !name.ends_with(".md") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path)
            && is_managed(&bytes)
        {
            managed.push((name, path));
        }
    }
    Ok(managed)
}

/// Writes the file unless the user owns it. Whether the file is huddle's afterwards.
fn write_wanted(dir: &Path, name: &str, content: &str) -> Result<bool, AgentFilesError> {
    let path = dir.join(name);
    let wanted = content.as_bytes();
    match std::fs::read(&path) {
        Ok(existing) if existing == wanted => Ok(true),
        Ok(existing) if existing.is_empty() || is_managed(&existing) => {
            write_atomic(dir, name, content).map(|()| true)
        }
        Ok(_) => Ok(false),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            write_atomic(dir, name, content).map(|()| true)
        }
        Err(_) => Ok(false),
    }
}

/// The stems and paths of the managed `.md` files whose stem the provider's lane claims.
fn managed_provider_files(
    dir: &Path,
    provider: &Provider,
) -> Result<Vec<(String, PathBuf)>, AgentFilesError> {
    let mut found = Vec::new();
    for (name, path) in managed_files(dir)? {
        if let Some(stem) = name.strip_suffix(".md")
            && claims(provider, stem)
        {
            found.push((stem.to_string(), path));
        }
    }
    Ok(found)
}

/// Whether the id can name a file inside the agents folder: 1 to 128 bytes of
/// `[A-Za-z0-9._[]-]`, not starting with a dot and holding no `..`. A chosen id comes from
/// models.toml and the provider's list, so it never reaches a path unchecked.
fn is_safe_stem(id: &str) -> bool {
    let allowed =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'[' | b']');
    (1..=128).contains(&id.len())
        && !id.starts_with('.')
        && !id.contains("..")
        && id.bytes().all(allowed)
}

/// A file some provider's lane claims belongs to `sync_provider`, not to the family sync.
fn is_provider_agent_file(name: &str) -> bool {
    name.strip_suffix(".md")
        .is_some_and(|stem| claimed_by(stem).is_some())
}

fn write_atomic(dir: &Path, name: &str, content: &str) -> Result<(), AgentFilesError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let temp = dir.join(format!("{name}.tmp-{}-{nanos}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&temp)
        .map_err(|source| AgentFilesError::Io {
            path: temp.clone(),
            source,
        })?;
    if let Err(source) = file.write_all(content.as_bytes()) {
        return Err(AgentFilesError::Io { path: temp, source });
    }
    drop(file);
    let path = dir.join(name);
    std::fs::rename(&temp, &path).map_err(|source| AgentFilesError::Io { path, source })
}

fn sweep_stale_temps(dir: &Path) -> Result<(), AgentFilesError> {
    for (name, path) in dir_entries(dir)? {
        if !name.contains(".md.tmp-") {
            continue;
        }
        let stale = std::fs::metadata(&path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_TEMP_AGE);
        if stale {
            delete_file(&path)?;
        }
    }
    Ok(())
}

fn delete_file(path: &Path) -> Result<(), AgentFilesError> {
    std::fs::remove_file(path).map_err(|source| AgentFilesError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn is_managed(bytes: &[u8]) -> bool {
    bytes
        .split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == MANAGED_BY)
}

/// The family and the dotted version of a model id: `claude-opus-5-5` gives
/// `("opus", "5.5")`.
fn model_parts(id: &str) -> (String, String) {
    let rest = id.strip_prefix("claude-").unwrap_or(id);
    match rest.split_once('-') {
        Some((family, tail)) => (family.to_string(), tail.replace('-', ".")),
        None => (rest.to_string(), String::new()),
    }
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

fn file_content(stem: &str, description: &str, id: &str) -> String {
    format!(
        "---\nname: {stem}\ndescription: {description}\nmodel: {id}\nmanaged-by: huddle\n---\n\nDo the task in your prompt and report what you did.\n"
    )
}

/// The agent file for one of the provider's models.
pub fn provider_agent_text(provider: &Provider, model: &ModelInfo) -> String {
    let display = provider.display;
    let id = &model.id;
    let claude_id = &model.claude_id;
    let label = &model.label;
    format!(
        "---
name: {id}
description: |-
  Use this agent for work you would give a Sonnet subagent, run on {display}: a clear spec or pattern, renames across files, tests for existing behaviour, fixes the project's commands can prove. It runs on {id} through huddle-router. Give it one self-contained task with exact paths and proving commands. {NOT_FOR}

  <example>
  user: \"Rename getUserById to findUser everywhere, tests too.\"
  assistant: \"Mechanical, test-proven: {id}, then I review the diff.\"
  </example>

  <example>
  user: \"Login sometimes fails in production; why?\"
  assistant: \"An unknown cause: I'll diagnose it myself.\"
  </example>
model: {claude_id}
effort: max
color: green
tools: {TOOLS}
managed-by: huddle
---

You are the {label} implementation subagent. The orchestrator gave you one bounded task and reviews what you do.

## How to work

1. Do the task directly in the current repository: read the files the task names and the pattern it points to, then
   make exactly the change asked for, following the existing code's style. Change no file the task does not need:
   no reformatting, no unrelated fixes, no new dependencies, no config or CI changes unless asked.
2. Verify the change with the project's own commands — tests first, then typecheck or lint. If one fails because of
   your change, fix it; if it fails for an unrelated reason, stop and say so.
3. Never run huddle's provider commands. You are the worker; the orchestrator runs commands.
4. Never commit, push, stash, reset or switch branches. Never read or print secrets (`.env*`, key files, tokens).
5. Write every note, progress line and the final message in English, whatever language the code or tools use.
   Always end with the final message below, even when the work is unfinished: say what is done and what is not.

## Your final message (the orchestrator reads only this)

- `Changed:` every file you changed, one per line, with a few words on what changed.
- `Proved by:` each command you ran with its exit code (and the failing test names, if any).
- `Open:` anything you could not do, any assumption you made, anything that looked wrong. Write `none` if none.

No praise, no restating the task, no code blocks of the whole diff: the orchestrator reads the diff itself.
",
    )
}

const NOT_FOR: &str = "Not for design, unclear requirements, unknown causes or security code.";

const TOOLS: &str = r#"["Agent", "Bash", "Edit", "Glob", "Grep", "LSP", "ListMcpResourcesTool", "Monitor", "NotebookEdit", "Read", "ReadMcpResourceTool", "Skill", "TaskStop", "TodoWrite", "WebFetch", "WebSearch", "Write"]"#;
