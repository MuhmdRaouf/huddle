//! N01: a session whose turn ended waits for the next message and nothing else: it is not a
//! Needs you item, and Needs you has no group for it.

mod page_js;

use serde_json::{Value, json};

const NEEDS_JS: &str = include_str!("../src/dashboard/pages/needs-you.js");

/// Runs the page's own `attnItems` over `sessions`, with nothing else that needs attention, and
/// answers the count and the group of each item.
fn items_for(sessions: Value) -> Value {
    let script = format!(
        "const RT={{path:{{state:'ok'}}}},WIRE={{state:'ok'}},SNAP={{providers:{{}}}},JOBS=[],PL={{checks:[]}};\n\
         const SESS={sessions};\n\
         const num=v=>typeof v==='number'&&isFinite(v)?v:null;const arr=v=>Array.isArray(v)?v:[];\n\
         const esc=s=>String(s);const when=t=>String(t);const cmd=c=>c;const provName=id=>id;\n\
         const provRows=()=>[];const quotaOf=()=>null;const openBtn=s=>s.id;const provLink='';\n\
         {block}\n\
         const it=attnItems();\n\
         console.log(JSON.stringify({{count:it.length,groups:it.map(a=>a.g)}}));\n",
        block = page_js::between("function attnItems(){", "const unsetProviders"),
    );
    page_js::run(&script)
}

#[test]
fn n01_a_your_turn_session_adds_no_needs_you_item() {
    let ran = items_for(json!([
        {"id": "s1", "name": "one", "state": "your_turn", "waitingSince": 1}
    ]));
    assert_eq!(ran, json!({"count": 0, "groups": []}));
}

#[test]
fn n01_a_question_still_counts() {
    let ran = items_for(json!([
        {"id": "s1", "name": "one", "state": "needs_you", "waitingSince": 1},
        {"id": "s2", "name": "two", "state": "your_turn", "waitingSince": 2}
    ]));
    assert_eq!(ran, json!({"count": 1, "groups": ["questions"]}));
}

#[test]
fn n01_there_is_no_your_turn_group() {
    let groups = NEEDS_JS
        .lines()
        .find(|l| l.starts_with("const NEED_GROUPS="))
        .expect("the page holds NEED_GROUPS");
    assert!(!groups.contains("yourturn"), "no Your turn group: {groups}");
}

#[test]
fn n01_rows_without_a_time_sort_last() {
    assert!(
        NEEDS_JS.contains("(a.since==null)-(b.since==null)"),
        "rows with no time sort after rows with one, inside one severity"
    );
}
