// X119: the Router page's four tables fold into cards on phones.
// `stack:1` on a `table` call gives it the `fold` class; the phone CSS turns each
// row into a card and prints every column's label above its cell.

const ROUTER_JS: &str = include_str!("../src/dashboard/pages/router.js");

/// The text of one `table('<id>'` call: from its start to the next `table('` call.
fn call_window(id: &str) -> String {
    let head = format!("table('{id}'");
    let start = ROUTER_JS
        .find(&head)
        .unwrap_or_else(|| panic!("the router page draws the {id} table"));
    let rest = &ROUTER_JS[start + head.len()..];
    let len = rest.find("table('").unwrap_or(rest.len());
    ROUTER_JS[start..start + head.len() + len].to_string()
}

#[test]
fn x119_every_router_table_stacks() {
    for id in ["events", "checks", "hosts", "files"] {
        let call = call_window(id);
        assert!(
            call.contains("stack:1"),
            "the router page's {id} table folds into cards on phones: {call}"
        );
    }
}
