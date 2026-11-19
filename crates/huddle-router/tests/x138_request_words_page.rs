//! X138: the request drawer says each stored fact in plain words.
//! One sentence per connection state, `not recorded` where the history answer holds no fact,
//! and a live row shows only the connection and router facts `/state` sends.

use huddle_router::dashboard::PAGE;

/// The text of the page between two markers.
fn between(from: &str, to: &str) -> &'static str {
    let start = PAGE.find(from).unwrap_or_else(|| panic!("{from} missing"));
    let after = &PAGE[start..];
    let len = after
        .find(to)
        .unwrap_or_else(|| panic!("{to} missing after {from}"));
    &after[..len]
}

fn line_containing(needle: &str) -> &'static str {
    PAGE.lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle} missing"))
}

#[test]
fn x138_the_drawer_has_a_sentence_for_each_connection_state() {
    let drawer = between(" request(id){", "\n provider(id){");
    assert_eq!(
        PAGE.matches("const connWords=").count(),
        1,
        "the helper is defined once"
    );
    for words in [
        "New connection, dialled in ",
        "New connection",
        "Reused connection",
        "Connection not recorded",
    ] {
        assert!(drawer.contains(words), "the drawer says {words}");
    }
    let conn = line_containing("const connWords=");
    assert!(
        conn.contains("msf(r.dl)"),
        "the dial time reads through msf: {conn}"
    );
    assert!(
        conn.contains("'&lt;1 ms'"),
        "a dial under 1 ms says so: {conn}"
    );
    assert!(
        conn.contains("r.cn==='reused'"),
        "the branches key on the normalised word: {conn}"
    );
    assert!(
        !PAGE.contains("r.cn===1"),
        "the history integer never reaches the page"
    );
    assert!(
        drawer.contains("Tokens not recorded: "),
        "the tokens note reads as a sentence"
    );
    assert!(
        drawer.contains("${esc(r.tn.text)}"),
        "the note text is escaped"
    );
}

#[test]
fn x138_the_live_mapper_reads_conn_and_dial_ms() {
    let live = line_containing("REQS=arr(SNAP.recent).map(");
    assert!(
        live.contains("x.conn"),
        "the live mapper reads conn: {live}"
    );
    assert!(
        live.contains("x.dial_ms"),
        "the live mapper reads dial_ms: {live}"
    );
    assert!(
        !live.contains("x.conn===0"),
        "the live encoding is already words: {live}"
    );
    let hrow = between("const hrow=", "\n/* ---------- Requests:");
    assert!(
        hrow.contains("cn:x.conn===0?'fresh':x.conn===1?'reused':null"),
        "hrow maps 0 and 1 to the same words: {hrow}"
    );
}

#[test]
fn x138_an_unknown_fact_never_prints_zero_or_nan() {
    let drawer = between(" request(id){", "\n provider(id){");
    for bad in [
        "n0(r.cn)", "n0(r.dl)", "n0(r.qb)", "n0(r.ab)", "n0(r.at)", "${r.dl}",
    ] {
        assert!(!drawer.contains(bad), "the drawer must not hold {bad}");
    }
    for safe in [
        "st==null?'not recorded'",
        "at==null?'not recorded'",
        "qb==null?'not recorded'",
        "ab==null?'not recorded'",
        "connWords(r)",
    ] {
        assert!(
            drawer.contains(safe),
            "an unknown fact reads not recorded: {safe}"
        );
    }
    let handling = between("<h4>Handling</h4>", "</dl>");
    assert!(
        handling.contains("${r.h?"),
        "history rows list every stored fact and live rows only the /state facts: {handling}"
    );
    assert!(
        handling.contains(">Connection</dt>") && handling.contains(">Router time</dt>"),
        "every row shows the connection line and the router time"
    );
}
