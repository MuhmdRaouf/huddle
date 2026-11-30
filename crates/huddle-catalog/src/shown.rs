//! A provider's model list as a person reads it: which rows show, in what order, under what
//! name, and which model a typed name means. Every list (the `models` command's print, its
//! checkbox list, its `--json` rows and the dashboard's tick list) is built here.

use crate::models::{base_id, claims, info_of, is_known, plain_id};
use crate::providers::Provider;

/// The most new models one list shows; picked or written ones always show and count too.
pub const MAX_NEW_SHOWN: usize = 20;

/// Where a shown model comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// In the list, and huddle names it.
    Known,
    /// In the provider's live list, and huddle has never heard of it.
    New,
    /// Picked or in `/model`, but not in the list.
    Kept,
}

impl RowKind {
    /// The word a `--json` row and the dashboard carry.
    pub fn word(self) -> &'static str {
        match self {
            RowKind::Known => "known",
            RowKind::New => "new",
            RowKind::Kept => "kept",
        }
    }
}

/// One shown model. `id` is for the machine; `name` is its neat name; `shown` is the name a
/// person reads: the neat name, or `Name (id)` when another shown row has the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownRow {
    pub id: String,
    pub kind: RowKind,
    pub name: String,
    pub shown: String,
}

/// The shown rows and how many new models the cap left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownList {
    pub rows: Vec<ShownRow>,
    pub more_new: usize,
}

/// The rows a model list shows, each id once, without `[1m]`, plain ids only:
/// 1. the known ids of the list, in list order (`live` is `None` when the listing failed: then
///    the list is the built-in one);
/// 2. the live ids huddle does not know, sorted by id: every picked or written one, and the
///    others until `MAX_NEW_SHOWN` new rows show;
/// 3. each picked, then each written id the lane claims that the list lacks.
pub fn shown_list(
    provider: &Provider,
    live: Option<&[String]>,
    picked: &[String],
    written: &[String],
) -> ShownList {
    let listed: Vec<&str> = match live {
        Some(ids) => ids
            .iter()
            .filter(|id| plain_id(id) && claims(provider, id))
            .map(|id| base_id(id))
            .collect(),
        None => provider.builtin.iter().map(|m| m.id).collect(),
    };
    let held: Vec<&str> = picked
        .iter()
        .chain(written)
        .filter(|id| plain_id(id) && claims(provider, id))
        .map(|id| base_id(id))
        .collect();

    let mut ids: Vec<(&str, RowKind)> = Vec::new();
    for id in listed.iter().filter(|id| is_known(provider, id)) {
        add_once(&mut ids, id, RowKind::Known);
    }
    let mut new: Vec<&str> = listed
        .iter()
        .copied()
        .filter(|id| !is_known(provider, id))
        .collect();
    new.sort_unstable();
    new.dedup();
    let held_new = new.iter().filter(|id| held.contains(id)).count();
    let mut room = MAX_NEW_SHOWN.saturating_sub(held_new);
    let mut more_new = 0;
    for id in new {
        if held.contains(&id) {
            add_once(&mut ids, id, RowKind::New);
        } else if room > 0 {
            room -= 1;
            add_once(&mut ids, id, RowKind::New);
        } else {
            more_new += 1;
        }
    }
    for id in held.iter().filter(|id| !listed.contains(id)) {
        add_once(&mut ids, id, RowKind::Kept);
    }

    let named: Vec<(String, RowKind, String)> = ids
        .into_iter()
        .map(|(id, kind)| (id.to_owned(), kind, info_of(provider, id).label))
        .collect();
    let rows = named
        .iter()
        .map(|(id, kind, name)| {
            let clash = named
                .iter()
                .filter(|(_, _, other)| other.eq_ignore_ascii_case(name))
                .count()
                > 1;
            ShownRow {
                id: id.clone(),
                kind: *kind,
                name: name.clone(),
                shown: if clash {
                    format!("{name} ({id})")
                } else {
                    name.clone()
                },
            }
        })
        .collect();
    ShownList { rows, more_new }
}

fn add_once<'a>(ids: &mut Vec<(&'a str, RowKind)>, id: &'a str, kind: RowKind) {
    if ids.iter().all(|(kept, _)| *kept != id) {
        ids.push((id, kind));
    }
}

/// Why a typed model did not resolve. Neither holds what was typed: it may be a pasted key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// Neither an id the lane claims nor the name of a shown row.
    NoMatch,
    /// The name of more than one shown row; their ids, in list order.
    Ambiguous(Vec<String>),
}

/// The id a typed model means: the typed text itself when it is a plain id the lane claims (any
/// id, shown or not), else the id of the one shown row whose neat name equals it ignoring case,
/// or whose shown name (`Name (id)` on a clash) equals it exactly; surrounding spaces are ignored.
pub fn resolve(provider: &Provider, rows: &[ShownRow], typed: &str) -> Result<String, Unresolved> {
    if plain_id(typed) && claims(provider, typed) {
        return Ok(typed.to_owned());
    }
    let typed = typed.trim();
    let mut ids: Vec<String> = Vec::new();
    for row in rows {
        let named = row.name.eq_ignore_ascii_case(typed) || row.shown == typed;
        if named && ids.iter().all(|id| *id != row.id) {
            ids.push(row.id.clone());
        }
    }
    match ids.len() {
        0 => Err(Unresolved::NoMatch),
        1 => Ok(ids.remove(0)),
        _ => Err(Unresolved::Ambiguous(ids)),
    }
}
