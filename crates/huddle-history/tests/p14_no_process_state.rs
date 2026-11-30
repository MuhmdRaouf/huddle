//! P14: the history crate holds no process-wide mutable state. A `static` of a lock, a condvar,
//! an atomic, a cell, a once-set value, or a struct holding one would be shared by every handle
//! in the process; the scan budget is a value its caller builds instead. Every such type is a
//! named type, so a `static` may only have a type built from primitives, `str`, references and
//! arrays: a type that names no capitalised type.

use std::path::Path;

/// The type of each `static` item in `text`, with its line number.
fn static_types(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let code = line.trim_start();
        let rest = [
            "static ",
            "pub static ",
            "pub(crate) static ",
            "pub(super) static ",
        ]
        .iter()
        .find_map(|start| code.strip_prefix(start));
        let Some(rest) = rest else { continue };
        let ty = rest
            .split_once(':')
            .map(|(_, ty)| ty.split('=').next().unwrap_or(ty).trim().to_string())
            .unwrap_or_else(|| rest.to_string());
        found.push((n + 1, ty));
    }
    found
}

/// Whether `ty` names a capitalised type, such as `Mutex<usize>` or `ThreadBudget`.
fn names_a_type(ty: &str) -> bool {
    ty.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| word.starts_with(|c: char| c.is_ascii_uppercase()))
}

#[test]
fn p14_the_guard_sees_the_static_it_forbids() {
    let budget = "static BUDGET: ThreadBudget = ThreadBudget {";
    assert!(static_types(budget).iter().any(|(_, ty)| names_a_type(ty)));
    let locked = "pub(crate) static FREE: Mutex<usize> = Mutex::new(4);";
    assert!(static_types(locked).iter().any(|(_, ty)| names_a_type(ty)));
    let text = "static NAMES: [&str; 2] = [\"a\", \"b\"];";
    assert!(!static_types(text).iter().any(|(_, ty)| names_a_type(ty)));
}

#[test]
fn p14_no_static_with_interior_mutability_in_the_history_crate() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&src).expect("src") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("source");
        for (line, ty) in static_types(&text) {
            if names_a_type(&ty) {
                found.push(format!("{}:{line}: static of {ty}", path.display()));
            }
        }
    }
    assert!(found.is_empty(), "process-wide mutable state: {found:#?}");
}
