//! `huddle provider <p> models [add|remove|set <model>...]`: lists the provider's models
//! (`shown_list`: the known ones, then new ones the provider lists and huddle does not know yet,
//! then picked or written ones the list lacks) by name, with the picked ones marked, a new one
//! marked `new` and a picked one `/model` does not hold yet marked as such, and changes the pick
//! in models.toml, then makes `/model` and the agent files follow it at once. A model is named by
//! its id or its neat name. The list is asked here, in the CLI process, never through the router.
//! On a terminal the bare word is a checkbox list whose enter applies exactly like `set`; off a
//! terminal (how `/huddle:<p>:models` runs it in Claude Code) it prints the list and the link to
//! the dashboard's tick list for the provider, and opens nothing. `--open` opens that tick list in
//! the browser; `--json` prints the shown rows for Claude's dialog.
//! What was typed is never echoed: it may be a pasted key.

use std::io::Write;
use std::sync::Arc;

use huddle_catalog::models::{base_id, info_of, models_for};
use huddle_catalog::providers::Provider;
use huddle_catalog::shown::{RowKind, ShownList, ShownRow, Unresolved, resolve, shown_list};
use huddle_config::env::Env;
use huddle_config::models_file;
use huddle_config::paths::{Paths, router_port};
use huddle_dashboard::model_list::{KeysFor, ListSource, ModelLists, Trigger, catalog_list_urls};
use huddle_router::dispatch::os_roots;
use huddle_router::keycache::sources_for;
use huddle_router::upstream::{IDLE_TIMEOUT, UpstreamClient, UpstreamConfig};
use huddle_setup::model_pick::{CheckedIds, PickState, apply_pick, checked_ids};
use huddle_setup::settings::{load_doc, settings_path};
use serde::Serialize;
use serde_json::{Map, Value};

use super::browser::{Browser, SystemBrowser};
use super::checklist::{self, Picked, Row};

/// Which ends of the word are a terminal, read once by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terminal {
    pub stdin: bool,
    pub stdout: bool,
}

impl Terminal {
    /// Stdin and stdout of this process.
    pub fn now() -> Terminal {
        // SAFETY: isatty only reads the state of the given descriptor.
        unsafe {
            Terminal {
                stdin: libc::isatty(0) == 1,
                stdout: libc::isatty(1) == 1,
            }
        }
    }
}

/// How the bare word shows the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    /// Both ends a terminal: the checkbox list.
    Checkboxes,
    /// The printed list, then the link to the dashboard's tick list.
    PrintWithLink,
    /// The printed list, then the dashboard's tick list in the browser.
    PrintAndOpen,
    /// The shown rows as one JSON array.
    Json,
}

/// The flag of the bare word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListMode {
    /// No flag.
    Plain,
    /// `--open`.
    Open,
    /// `--json`.
    Json,
}

/// `--open` and `--json` show the same way anywhere. With no flag a terminal on both ends gets
/// the checkbox list, and anything else the printed list with the tick list's link.
fn show(terminal: Terminal, mode: ListMode) -> Show {
    match mode {
        ListMode::Open => Show::PrintAndOpen,
        ListMode::Json => Show::Json,
        ListMode::Plain if terminal.stdin && terminal.stdout => Show::Checkboxes,
        ListMode::Plain => Show::PrintWithLink,
    }
}

/// The dashboard's Providers page with `provider`'s drawer open, on the router's port.
fn tick_list_url(port: u16, provider: &str) -> String {
    format!("http://127.0.0.1:{port}/#providers?provider={provider}")
}

/// Opens the tick list and says so; a browser that does not start leaves the link to open.
fn open_line(browser: &dyn Browser, url: &str) -> String {
    if browser.open(url) {
        format!("opened in your browser: {url}")
    } else {
        link_line(url)
    }
}

/// The tick list's link, for the user to open.
fn link_line(url: &str) -> String {
    format!("open in your browser: {url}")
}

/// One shown model for Claude's dialog: `id` is what `set` takes, `name` is what a person reads,
/// `state` is `known`, `new` or `kept`, `written` is whether `/model` holds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct JsonRow {
    id: String,
    name: String,
    state: &'static str,
    picked: bool,
    written: bool,
}

/// The shown rows as `--json` prints them. `written` is the model ids in `/model`, or `None`
/// when the provider is not set up.
fn json_rows(rows: &[ListRow], written: Option<&[String]>) -> Vec<JsonRow> {
    rows.iter()
        .map(|row| JsonRow {
            id: row.id.clone(),
            name: row.name.clone(),
            state: row.kind.word(),
            picked: row.state != RowState::Unpicked,
            written: written.unwrap_or_default().contains(&row.claude_id),
        })
        .collect()
}

/// What the user asked the word to do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    List,
    Add(Vec<String>),
    Remove(Vec<String>),
    Set(Vec<String>),
}

/// Where one model of the list stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowState {
    /// Not picked: `[ ]`.
    Unpicked,
    /// Picked, and `/model` holds it (or the provider is not set up, so `/model` holds none of
    /// its models and setup writes the pick): `[x]`.
    Picked,
    /// Picked, but `/model` does not hold it yet: an upgrade chose it and no apply has run.
    NotWritten,
}

/// The state of the model whose `/model` id is `claude_id`. `written` is the model ids in
/// `/model`, or `None` when the provider is not set up.
fn row_state(claude_id: &str, picked: bool, written: Option<&[String]>) -> RowState {
    match (picked, written) {
        (false, _) => RowState::Unpicked,
        (true, Some(written)) if written.iter().all(|id| id != claude_id) => RowState::NotWritten,
        (true, _) => RowState::Picked,
    }
}

/// The provider's list as the provider answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    ids: Vec<String>,
    live: bool,
}

/// One model of the list: the id `set` takes, its `/model` id, the name a person reads, its
/// neat name, the word that names it in a hint (the name, quoted, or the id when two rows share the name),
/// where it comes from, the text after the box, and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListRow {
    id: String,
    claude_id: String,
    name: String,
    neat: String,
    hint: String,
    kind: RowKind,
    text: String,
    state: RowState,
}

/// The rows of the list and how many new models it leaves out.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rows {
    rows: Vec<ListRow>,
    more_new: usize,
}

/// `terminal` is decided by the caller.
pub fn run(provider: &'static Provider, args: &[String], env: &Env, terminal: Terminal) -> i32 {
    let Some((action, mode)) = parse(args) else {
        return usage(provider.id);
    };
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => return fail(&error.to_string()),
    };
    let current = match models_file::chosen(&paths.config_dir, provider.id) {
        Ok(current) => current,
        Err(error) => return fail(&format!("could not read the chosen models: {error}")),
    };
    if action == Action::List {
        let (listed, written, rows) = the_list(provider, env, &paths, current.as_deref());
        let show = show(terminal, mode);
        if show == Show::Json {
            return print_json(&json_rows(&rows.rows, written.as_deref()));
        }
        let lines = render(provider, &listed, &rows);
        if show == Show::Checkboxes {
            print_lines(&lines[..1]);
            return match checklist::run(rows.rows.iter().map(checkbox).collect()) {
                Picked::Save(ids) => apply(provider, &paths, current.as_deref(), &Action::Set(ids)),
                Picked::Leave => {
                    print_lines(&["no change".to_owned()]);
                    0
                }
                Picked::NoTerminal => {
                    print_lines(&lines[1..]);
                    0
                }
            };
        }
        print_lines(&lines);
        match router_port(env) {
            Ok(port) => {
                let url = tick_list_url(port, provider.id);
                let line = if show == Show::PrintAndOpen {
                    open_line(&SystemBrowser { env }, &url)
                } else {
                    link_line(&url)
                };
                print_lines(&[line]);
            }
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "{error}");
            }
        }
        return 0;
    }
    let action = match by_id(provider, env, &paths, current.as_deref(), action) {
        Ok(action) => action,
        Err(line) => return fail(&line),
    };
    apply(provider, &paths, current.as_deref(), &action)
}

/// The provider's list, the ids `/model` holds (`None` when the provider is not set up) and the
/// rows the word shows.
fn the_list(
    provider: &'static Provider,
    env: &Env,
    paths: &Paths,
    current: Option<&[String]>,
) -> (Listed, Option<Vec<String>>, Rows) {
    let listed = ask_list(provider, env, paths);
    let picked: Vec<String> = models_for(provider, current)
        .into_iter()
        .map(|model| model.id)
        .collect();
    let written = written_ids(provider, paths);
    let rows = list_rows(provider, &listed, &picked, written.as_deref());
    (listed, written, rows)
}

/// The action with every typed model as its id. A typed id the lane claims is taken as it is;
/// only when some typed text is not one is the list asked, and the text read as a shown name.
fn by_id(
    provider: &'static Provider,
    env: &Env,
    paths: &Paths,
    current: Option<&[String]>,
    action: Action,
) -> Result<Action, String> {
    let typed = match &action {
        Action::List => return Ok(action),
        Action::Add(typed) | Action::Remove(typed) | Action::Set(typed) => typed,
    };
    if typed.iter().all(|t| resolve(provider, &[], t).is_ok()) {
        return Ok(action);
    }
    let (_, _, rows) = the_list(provider, env, paths, current);
    let ids = resolve_all(provider, &rows, typed)?;
    Ok(match action {
        Action::List => Action::List,
        Action::Add(_) => Action::Add(ids),
        Action::Remove(_) => Action::Remove(ids),
        Action::Set(_) => Action::Set(ids),
    })
}

/// Each typed model as its id, or the line that refuses the first one that names no shown model
/// or more than one. The line names the place, never the typed text.
fn resolve_all(provider: &Provider, rows: &Rows, typed: &[String]) -> Result<Vec<String>, String> {
    let shown: Vec<_> = rows.rows.iter().map(|row| row.shown_row()).collect();
    let mut ids = Vec::new();
    for (place, text) in typed.iter().enumerate() {
        let place = place + 1;
        match resolve(provider, &shown, text) {
            Ok(id) => ids.push(id),
            Err(Unresolved::NoMatch) => {
                let names: Vec<&str> = rows.rows.iter().map(|row| row.name.as_str()).collect();
                return Err(format!(
                    "model {place} is not a {} model huddle lists; the names are: {}",
                    provider.display,
                    names.join(", ")
                ));
            }
            Err(Unresolved::Ambiguous(same)) => {
                return Err(format!(
                    "model {place} names more than one {} model; give one of these ids: {}",
                    provider.display,
                    same.join(", ")
                ));
            }
        }
    }
    Ok(ids)
}

/// `add`, `remove` and `set`, and the checkbox list's enter: the pick after `action`, checked,
/// saved and applied.
fn apply(
    provider: &'static Provider,
    paths: &Paths,
    current: Option<&[String]>,
    action: &Action,
) -> i32 {
    let next = match next_choice(provider, action, current)
        .and_then(|next| checked_ids(provider, &next).map_err(|refused| refused.line(provider)))
    {
        Ok(next) => next,
        Err(line) => return fail(&line),
    };
    pick(provider, paths, current, &next)
}

/// A row of the checkbox list: ticked when picked, the same text as the printed line.
fn checkbox(row: &ListRow) -> Row {
    Row {
        id: row.id.clone(),
        text: row.text.clone(),
        ticked: row.state != RowState::Unpicked,
    }
}

/// `[]`, `[--open]` and `[--json]` list (the second value says how);
/// `add`/`remove` take one model or more; `set` takes any number, none included.
fn parse(args: &[String]) -> Option<(Action, ListMode)> {
    let Some((word, ids)) = args.split_first() else {
        return Some((Action::List, ListMode::Plain));
    };
    let ids = ids.to_vec();
    match word.as_str() {
        "--open" if ids.is_empty() => Some((Action::List, ListMode::Open)),
        "--json" if ids.is_empty() => Some((Action::List, ListMode::Json)),
        "add" if !ids.is_empty() => Some((Action::Add(ids), ListMode::Plain)),
        "remove" if !ids.is_empty() => Some((Action::Remove(ids), ListMode::Plain)),
        "set" => Some((Action::Set(ids), ListMode::Plain)),
        _ => None,
    }
}

/// The pick after the action. `add` and `remove` start from what `/model` shows now: the
/// newest built-in model when nothing is chosen yet.
fn next_choice(
    provider: &Provider,
    action: &Action,
    current: Option<&[String]>,
) -> Result<Vec<String>, String> {
    let now: Vec<String> = models_for(provider, current)
        .into_iter()
        .map(|model| model.id)
        .collect();
    let same = |a: &str, b: &str| base_id(a) == base_id(b);
    match action {
        Action::List => Ok(now),
        Action::Add(ids) => {
            let mut next = now;
            for id in checked_ids(provider, ids)
                .map_err(|refused| refused.line(provider))?
                .into_vec()
            {
                if next.iter().all(|kept| !same(kept, &id)) {
                    next.push(id);
                }
            }
            Ok(next)
        }
        Action::Remove(ids) => {
            let gone = checked_ids(provider, ids)
                .map_err(|refused| refused.line(provider))?
                .into_vec();
            Ok(now
                .into_iter()
                .filter(|kept| gone.iter().all(|id| !same(kept, id)))
                .collect())
        }
        Action::Set(ids) => {
            let mut next: Vec<String> = Vec::new();
            for id in checked_ids(provider, ids)
                .map_err(|refused| refused.line(provider))?
                .into_vec()
            {
                if next.iter().all(|kept| !same(kept, &id)) {
                    next.push(id);
                }
            }
            Ok(next)
        }
    }
}

/// The printed list: where it came from, one line per row, then how to pick.
fn render(provider: &Provider, listed: &Listed, rows: &Rows) -> Vec<String> {
    let mut lines = vec![header(provider, listed)];
    for row in &rows.rows {
        let mark = if row.state == RowState::Unpicked {
            "[ ]"
        } else {
            "[x]"
        };
        lines.push(format!("{mark} {}", row.text));
    }
    if rows.more_new > 0 {
        let s = if rows.more_new == 1 { "" } else { "s" };
        lines.push(format!("and {} more new model{s} not shown", rows.more_new));
    }
    lines.extend(footer(provider, &rows.rows));
    lines
}

fn header(provider: &Provider, listed: &Listed) -> String {
    if listed.live {
        format!("list: live from {}", provider.display)
    } else {
        "list: built-in (the live list is unknown)".to_owned()
    }
}

/// How to pick, shown with the first model not picked (else the first), and the `add` that
/// writes each picked model `/model` does not hold yet.
fn footer(provider: &Provider, rows: &[ListRow]) -> Vec<String> {
    let example = rows
        .iter()
        .find(|row| row.state == RowState::Unpicked)
        .or(rows.first())
        .map_or("<name>", |row| row.hint.as_str());
    let mut lines = vec![format!(
        "pick: huddle provider {} models add {example}",
        provider.id
    )];
    let unwritten: Vec<&str> = rows
        .iter()
        .filter(|row| row.state == RowState::NotWritten)
        .map(|row| row.hint.as_str())
        .collect();
    if !unwritten.is_empty() {
        let them = if unwritten.len() == 1 { "it" } else { "them" };
        lines.push(format!(
            "not in /model yet; write {them}: huddle provider {} models add {}",
            provider.id,
            unwritten.join(" ")
        ));
    }
    lines
}

/// One row per model `shown_list` keeps: the known ids of the list, then the new ones, then each
/// picked or written id the list lacks. A row's text is the name a person reads, then "new" for a
/// model huddle does not know yet, then "not in /model yet". No id and no price.
fn list_rows(
    provider: &Provider,
    listed: &Listed,
    picked: &[String],
    written: Option<&[String]>,
) -> Rows {
    let live = listed.live.then_some(listed.ids.as_slice());
    let ShownList { rows, more_new } =
        shown_list(provider, live, picked, written.unwrap_or_default());
    let rows = rows
        .into_iter()
        .map(|row| {
            let info = info_of(provider, &row.id);
            let is_picked = picked.iter().any(|p| base_id(p) == row.id);
            let state = row_state(&info.claude_id, is_picked, written);
            let mut text = row.shown.clone();
            if row.kind == RowKind::New {
                text.push_str("  new");
            }
            if state == RowState::NotWritten {
                text.push_str("  not in /model yet");
            }
            let hint = if row.shown == row.name {
                format!("\"{}\"", row.name)
            } else {
                row.id.clone()
            };
            ListRow {
                id: row.id,
                claude_id: info.claude_id,
                name: row.shown,
                neat: row.name,
                hint,
                kind: row.kind,
                text,
                state,
            }
        })
        .collect();
    Rows { rows, more_new }
}

impl ListRow {
    /// The row as the resolver reads it.
    fn shown_row(&self) -> ShownRow {
        ShownRow {
            id: self.id.clone(),
            kind: self.kind,
            name: self.neat.clone(),
            shown: self.name.clone(),
        }
    }
}

/// The model ids `/model` holds now (`modelPicker.options` in Claude Code's settings), or
/// `None` when the provider is not set up or the settings cannot be read: then no row is
/// marked as not written.
fn written_ids(provider: &Provider, paths: &Paths) -> Option<Vec<String>> {
    let enabled =
        huddle_config::providers_file::read_enabled(&paths.config_dir, &[provider.id]).ok()?;
    if enabled.iter().all(|id| id != provider.id) {
        return None;
    }
    let (_, doc) = load_doc(&settings_path(paths)).ok()?;
    Some(picker_ids(&doc))
}

/// The `model` of each row in `modelPicker.options`.
fn picker_ids(doc: &Map<String, Value>) -> Vec<String> {
    doc.get("modelPicker")
        .and_then(|picker| picker.get("options"))
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("model")?.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// One ask of the provider's list with the user's key, at most 10 s. Any failure is the
/// built-in list.
fn ask_list(provider: &'static Provider, env: &Env, paths: &Paths) -> Listed {
    let built_in = Listed {
        ids: provider.builtin.iter().map(|m| m.id.to_owned()).collect(),
        live: false,
    };
    let client = Arc::new(UpstreamClient::new(UpstreamConfig {
        env: env.clone(),
        roots: os_roots(&|_| {}),
        idle: IDLE_TIMEOUT,
    }));
    let key_env = env.clone();
    let key_paths = paths.clone();
    let keys_for: KeysFor = Arc::new(move |p| sources_for(p, &key_env, &key_paths));
    let lists = ModelLists::new(client, keys_for, catalog_list_urls(env));
    let enabled = [provider.id.to_owned()];
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return built_in;
    };
    runtime.block_on(lists.refresh(huddle_config::clock::now_ms(), &enabled, Trigger::Picker));
    match lists.view().remove(provider.id) {
        Some(view) if view.source == ListSource::Live => Listed {
            ids: view.ids,
            live: true,
        },
        _ => built_in,
    }
}

/// Applies the pick through the shared path and prints what it did. A choice that could not
/// be saved goes to stderr.
fn pick(
    provider: &'static Provider,
    paths: &Paths,
    current: Option<&[String]>,
    next: &CheckedIds,
) -> i32 {
    let outcome = apply_pick(paths, provider, current, next);
    if outcome.state == PickState::SaveFailed {
        return fail(&outcome.lines.join("\n"));
    }
    print_lines(&outcome.lines);
    if outcome.state.failed() { 1 } else { 0 }
}

/// The rows as one line of JSON.
fn print_json(rows: &[JsonRow]) -> i32 {
    match serde_json::to_string(rows) {
        Ok(json) => {
            print_lines(&[json]);
            0
        }
        Err(error) => fail(&format!("could not write the list as JSON: {error}")),
    }
}

fn print_lines(lines: &[String]) {
    let mut out = std::io::stdout();
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
}

fn fail(line: &str) -> i32 {
    let _ = writeln!(std::io::stderr(), "{line}");
    1
}

/// A word `models` does not know. The words after `models` are never printed.
fn usage(provider: &str) -> i32 {
    let _ = write!(
        std::io::stderr(),
        "huddle provider {provider} models: unknown action (not shown, in case it is a key).

  huddle provider {provider} models                    list the models; [x] is in /model unless marked
  huddle provider {provider} models --open             list them and open the dashboard's tick list
  huddle provider {provider} models --json             list them as JSON
  huddle provider {provider} models add <model>...     show these too
  huddle provider {provider} models remove <model>...  stop showing these
  huddle provider {provider} models set <model>...     show exactly these
  a model is its name (quoted when it has spaces) or its id
"
    );
    2
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_catalog::providers::provider_by_id;

    fn kimi() -> &'static Provider {
        provider_by_id("kimi").expect("kimi")
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    /// The printed list for these picks.
    fn printed(
        provider: &Provider,
        listed: &Listed,
        picked: &[String],
        written: Option<&[String]>,
    ) -> Vec<String> {
        render(
            provider,
            listed,
            &list_rows(provider, listed, picked, written),
        )
    }

    #[test]
    fn p4_the_checkbox_rows_are_the_printed_rows() {
        let listed = Listed {
            ids: strings(&["kimi-k9", "kimi-k3", "kimi-k2.6"]),
            live: true,
        };
        let picked = strings(&["kimi-k9", "kimi-k3"]);
        let rows = list_rows(kimi(), &listed, &picked, Some(&strings(&["kimi-k3"])));
        let boxes: Vec<Row> = rows.rows.iter().map(checkbox).collect();
        assert_eq!(
            boxes,
            vec![
                Row {
                    id: "kimi-k3".to_owned(),
                    text: "Kimi K3".to_owned(),
                    ticked: true,
                },
                Row {
                    id: "kimi-k2.6".to_owned(),
                    text: "Kimi K2.6".to_owned(),
                    ticked: false,
                },
                Row {
                    id: "kimi-k9".to_owned(),
                    text: "Kimi K9  new  not in /model yet".to_owned(),
                    ticked: true,
                },
            ]
        );
        let zai = provider_by_id("zai").expect("zai");
        let listed = Listed {
            ids: strings(&["glm-5.4[1m]"]),
            live: true,
        };
        let rows = list_rows(zai, &listed, &strings(&["glm-5.4"]), None);
        assert_eq!(
            rows.rows[0].id, "glm-5.4",
            "the id set takes, without the window"
        );
    }

    #[test]
    fn q4_the_list_shows_known_then_new_then_kept_by_name() {
        let listed = Listed {
            ids: strings(&["kimi-k9", "kimi-k3", "kimi-k8", "kimi-k2.6", "kimi-k7"]),
            live: true,
        };
        let written = strings(&["kimi-k3", "kimi-k7"]);
        let lines = printed(kimi(), &listed, &strings(&["kimi-k8"]), Some(&written));
        assert_eq!(
            lines,
            strings(&[
                "list: live from Moonshot Kimi",
                "[ ] Kimi K3",
                "[ ] Kimi K2.6",
                "[ ] Kimi K7  new",
                "[x] Kimi K8  new  not in /model yet",
                "[ ] Kimi K9  new",
                "pick: huddle provider kimi models add \"Kimi K3\"",
                "not in /model yet; write it: huddle provider kimi models add \"Kimi K8\"",
            ])
        );
    }

    #[test]
    fn x238_the_listing_marks_picked_and_new() {
        let listed = Listed {
            ids: strings(&["kimi-k9", "kimi-k3", "kimi-k2.6"]),
            live: true,
        };
        let lines = printed(kimi(), &listed, &strings(&["kimi-k9", "kimi-k3"]), None);
        assert_eq!(
            lines,
            strings(&[
                "list: live from Moonshot Kimi",
                "[x] Kimi K3",
                "[ ] Kimi K2.6",
                "[x] Kimi K9  new",
                "pick: huddle provider kimi models add \"Kimi K2.6\"",
            ])
        );
        let zai = provider_by_id("zai").expect("zai");
        let built_in = Listed {
            ids: strings(&["glm-5.4"]),
            live: false,
        };
        let lines = printed(zai, &built_in, &strings(&["glm-5.4"]), None);
        assert_eq!(lines[0], "list: built-in (the live list is unknown)");
        assert!(lines.iter().any(|l| l == "[x] GLM 5.4"), "{lines:?}");
    }

    #[test]
    fn p3_row_state_tells_picked_from_written() {
        let written = strings(&["kimi-k3"]);
        assert_eq!(row_state("kimi-k3", true, Some(&written)), RowState::Picked);
        assert_eq!(
            row_state("kimi-k9", true, Some(&written)),
            RowState::NotWritten
        );
        assert_eq!(
            row_state("kimi-k9", false, Some(&written)),
            RowState::Unpicked
        );
        assert_eq!(
            row_state("kimi-k3", false, Some(&written)),
            RowState::Unpicked
        );
        assert_eq!(row_state("kimi-k9", true, None), RowState::Picked);
        assert_eq!(row_state("kimi-k9", true, Some(&[])), RowState::NotWritten);
    }

    #[test]
    fn p3_the_listing_marks_a_pick_not_in_model_yet() {
        let listed = Listed {
            ids: strings(&["kimi-k9", "kimi-k3", "kimi-k2.6"]),
            live: true,
        };
        let picked = strings(&["kimi-k9", "kimi-k3"]);
        let lines = printed(kimi(), &listed, &picked, Some(&strings(&["kimi-k3"])));
        assert_eq!(
            lines,
            strings(&[
                "list: live from Moonshot Kimi",
                "[x] Kimi K3",
                "[ ] Kimi K2.6",
                "[x] Kimi K9  new  not in /model yet",
                "pick: huddle provider kimi models add \"Kimi K2.6\"",
                "not in /model yet; write it: huddle provider kimi models add \"Kimi K9\"",
            ])
        );
        let both = printed(kimi(), &listed, &picked, Some(&[]));
        assert_eq!(
            both.last().map(String::as_str),
            Some(
                "not in /model yet; write them: huddle provider kimi models add \"Kimi K3\" \"Kimi K9\""
            )
        );
        let agree = printed(kimi(), &listed, &picked, Some(&picked));
        assert_eq!(agree, printed(kimi(), &listed, &picked, None));
        assert!(agree.iter().all(|line| !line.contains("not in /model")));
    }

    #[test]
    fn p3_picker_ids_reads_the_model_rows() {
        let doc: Map<String, Value> = serde_json::from_str(
            r#"{"modelPicker":{"options":[{"model":"glm-5.3","label":"GLM 5.3"},{"label":"x"}]}}"#,
        )
        .expect("json");
        assert_eq!(picker_ids(&doc), strings(&["glm-5.3"]));
        assert!(picker_ids(&Map::new()).is_empty());
    }

    #[test]
    fn x238_a_picked_id_the_list_lacks_is_shown() {
        let listed = Listed {
            ids: strings(&["kimi-k3"]),
            live: true,
        };
        let lines = printed(kimi(), &listed, &strings(&["kimi-k8", "kimi-k3"]), None);
        assert_eq!(lines[1], "[x] Kimi K3");
        assert_eq!(lines[2], "[x] Kimi K8");
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn x238_an_unclaimed_id_is_refused_without_echo() {
        let pasted = "sk-paste-of-a-secret-key-1234";
        for ids in [
            strings(&["kimi-k3", pasted]),
            strings(&["kimi-k3", "kimi- spaced"]),
            strings(&["kimi-k3", &format!("kimi-{}", "x".repeat(130))]),
            strings(&["kimi-k3", "kimi-a/../b"]),
            strings(&["kimi-k3", "kimi-.."]),
            strings(&["kimi-k3", "kimi-\"x"]),
            strings(&["kimi-k3", "kimi-a\\b"]),
            strings(&["kimi-k3", "kimi-a$b"]),
            strings(&["kimi-k3", "kimi-k9[1m][1m]"]),
            strings(&["kimi-k3", "kimi-k9[2m]"]),
        ] {
            let refused =
                next_choice(kimi(), &Action::Add(ids.clone()), None).expect_err("refused");
            assert_eq!(
                refused,
                "id 2 is not a Moonshot Kimi model id (ids start with kimi-)"
            );
            assert!(!refused.contains(&ids[1]));
        }
        assert_eq!(parse(&strings(&["bogus", pasted])), None);
        let qwen = provider_by_id("qwen").expect("qwen");
        let dotted = Action::Add(strings(&[".qwen"]));
        assert!(next_choice(qwen, &dotted, None).is_err());
        let fine = Action::Add(strings(&["kimi-k9[1m]", "kimi-K_9.1"]));
        assert!(next_choice(kimi(), &fine, None).is_ok());
    }

    #[test]
    fn x238_add_remove_set_from_no_choice() {
        let add = Action::Add(strings(&["kimi-k9", "kimi-k3.1-pro"]));
        assert_eq!(
            next_choice(kimi(), &add, None),
            Ok(strings(&["kimi-k3.1-pro", "kimi-k9"]))
        );
        let remove = Action::Remove(strings(&["kimi-k3.1-pro"]));
        assert_eq!(next_choice(kimi(), &remove, None), Ok(Vec::new()));
        let set = Action::Set(strings(&["kimi-k2.6", "kimi-k9", "kimi-k2.6"]));
        assert_eq!(
            next_choice(kimi(), &set, Some(&strings(&["kimi-k3"]))),
            Ok(strings(&["kimi-k2.6", "kimi-k9"]))
        );
        assert_eq!(
            parse(&strings(&["set"])),
            Some((Action::Set(Vec::new()), ListMode::Plain))
        );
        assert_eq!(parse(&strings(&["add"])), None);
        let zai = provider_by_id("zai").expect("zai");
        let add = Action::Add(strings(&["glm-5.4[1m]"]));
        assert_eq!(next_choice(zai, &add, None), Ok(strings(&["glm-5.4"])));
    }

    #[test]
    fn q2_open_and_json_list_and_take_no_other_word() {
        assert_eq!(parse(&[]), Some((Action::List, ListMode::Plain)));
        assert_eq!(
            parse(&strings(&["--open"])),
            Some((Action::List, ListMode::Open))
        );
        assert_eq!(
            parse(&strings(&["--json"])),
            Some((Action::List, ListMode::Json))
        );
        assert_eq!(parse(&strings(&["--no-open"])), None);
        assert_eq!(parse(&strings(&["--open", "kimi-k3"])), None);
        assert_eq!(parse(&strings(&["--json", "kimi-k3"])), None);
        assert_eq!(
            parse(&strings(&["add", "--open"])).map(|p| p.1),
            Some(ListMode::Plain)
        );
    }

    #[test]
    fn q2_only_open_opens_the_tick_list() {
        let at = |stdin, stdout| Terminal { stdin, stdout };
        assert_eq!(show(at(true, true), ListMode::Plain), Show::Checkboxes);
        for (stdin, stdout) in [(false, false), (true, false), (false, true)] {
            assert_eq!(
                show(at(stdin, stdout), ListMode::Plain),
                Show::PrintWithLink
            );
        }
        for (stdin, stdout) in [(true, true), (false, false), (true, false), (false, true)] {
            assert_eq!(show(at(stdin, stdout), ListMode::Open), Show::PrintAndOpen);
            assert_eq!(show(at(stdin, stdout), ListMode::Json), Show::Json);
        }
    }

    #[test]
    fn q2_the_json_rows_are_the_shown_rows() {
        let listed = Listed {
            ids: strings(&["kimi-k9", "kimi-k3", "kimi-k2.6"]),
            live: true,
        };
        let picked = strings(&["kimi-k9", "kimi-k3"]);
        let written = strings(&["kimi-k3"]);
        let rows = list_rows(kimi(), &listed, &picked, Some(&written));
        let json = serde_json::to_value(json_rows(&rows.rows, Some(&written))).expect("json");
        assert_eq!(
            json,
            serde_json::json!([
                {"id": "kimi-k3", "name": "Kimi K3", "state": "known", "picked": true,
                 "written": true},
                {"id": "kimi-k2.6", "name": "Kimi K2.6", "state": "known", "picked": false,
                 "written": false},
                {"id": "kimi-k9", "name": "Kimi K9", "state": "new", "picked": true,
                 "written": false},
            ])
        );
        let unset = serde_json::to_value(json_rows(&rows.rows, None)).expect("json");
        assert!(
            unset
                .as_array()
                .expect("rows")
                .iter()
                .all(|row| row["written"] == false),
            "a provider not set up has nothing in /model"
        );
    }

    #[test]
    fn q4_a_print_holds_names_and_no_id_or_price_and_the_json_every_id() {
        for p in ["zai", "kimi", "deepseek", "minimax", "qwen"] {
            let provider = provider_by_id(p).expect("provider");
            let built: Vec<String> = provider.builtin.iter().map(|m| m.id.to_owned()).collect();
            let new = format!("{}zz-9", provider.model_prefixes[0]);
            let mut ids = built.clone();
            ids.push(new.clone());
            let listed = Listed { ids, live: true };
            let rows = list_rows(provider, &listed, &built[..1], None);
            let lines = render(provider, &listed, &rows);
            let text = lines.join("\n");
            for id in built.iter().chain([&new]) {
                assert!(
                    lines.iter().all(|l| !l.split_whitespace().any(|w| w == id)),
                    "{p}: {id} printed in {text}"
                );
            }
            assert!(!text.contains("price"), "{text}");
            assert!(text.contains("  new"), "{text}");
            let json = serde_json::to_string(&json_rows(&rows.rows, None)).expect("json");
            assert!(!json.contains("price"), "{json}");
            for id in built.iter().chain([&new]) {
                assert!(json.contains(&format!("\"id\":\"{id}\"")), "{p}: {id}");
            }
        }
    }

    #[test]
    fn q4_equal_names_print_their_ids_and_the_hint_takes_the_id() {
        let listed = Listed {
            ids: strings(&["kimi-k3", "kimi-K3"]),
            live: true,
        };
        let lines = printed(kimi(), &listed, &[], None);
        assert_eq!(
            lines,
            strings(&[
                "list: live from Moonshot Kimi",
                "[ ] Kimi K3 (kimi-k3)",
                "[ ] Kimi K3 (kimi-K3)  new",
                "pick: huddle provider kimi models add kimi-k3",
            ])
        );
    }

    #[test]
    fn q4_more_new_models_than_shown_end_with_a_count() {
        let ids: Vec<String> = (10..33).map(|n| format!("kimi-n{n}")).collect();
        let listed = Listed { ids, live: true };
        let lines = printed(kimi(), &listed, &[], None);
        assert_eq!(lines.len(), 1 + 20 + 1 + 1);
        assert_eq!(lines[21], "and 3 more new models not shown");
    }

    #[test]
    fn q4_a_typed_name_becomes_its_id_and_a_bad_one_is_refused_without_echo() {
        let listed = Listed {
            ids: strings(&["kimi-k3", "kimi-K3", "kimi-k9", "kimi-k2.6"]),
            live: true,
        };
        let rows = list_rows(kimi(), &listed, &[], None);
        assert_eq!(
            resolve_all(
                kimi(),
                &rows,
                &strings(&["kimi k9", "KIMI K2.6", "kimi-k7"])
            ),
            Ok(strings(&["kimi-k9", "kimi-k2.6", "kimi-k7"]))
        );
        let pasted = "sk-paste-of-a-secret-key-1234";
        for bad in [pasted, "kimi-../x", "Kimi K4", "glm-5.4"] {
            let line = resolve_all(kimi(), &rows, &strings(&["kimi k9", bad])).expect_err(bad);
            assert_eq!(
                line,
                "model 2 is not a Moonshot Kimi model huddle lists; the names are: \
                 Kimi K3 (kimi-k3), Kimi K2.6, Kimi K3 (kimi-K3), Kimi K9"
            );
            assert!(!line.contains(bad));
        }
        assert_eq!(
            resolve_all(kimi(), &rows, &strings(&["kimi k3"])),
            Err(
                "model 1 names more than one Moonshot Kimi model; give one of these ids: \
                 kimi-k3, kimi-K3"
                    .to_owned()
            )
        );
    }

    /// A browser that records the links it is handed and answers `starts`.
    struct FakeBrowser {
        starts: bool,
        handed: std::cell::RefCell<Vec<String>>,
    }

    impl Browser for FakeBrowser {
        fn open(&self, url: &str) -> bool {
            self.handed.borrow_mut().push(url.to_owned());
            self.starts
        }
    }

    #[test]
    fn p5_the_tick_list_link_names_the_port_and_provider() {
        let url = tick_list_url(48123, "zai");
        assert_eq!(url, "http://127.0.0.1:48123/#providers?provider=zai");
        let started = FakeBrowser {
            starts: true,
            handed: Default::default(),
        };
        assert_eq!(
            open_line(&started, &url),
            "opened in your browser: http://127.0.0.1:48123/#providers?provider=zai"
        );
        assert_eq!(*started.handed.borrow(), vec![url.clone()]);
        let missing = FakeBrowser {
            starts: false,
            handed: Default::default(),
        };
        assert_eq!(
            open_line(&missing, &url),
            "open in your browser: http://127.0.0.1:48123/#providers?provider=zai"
        );
    }
}
