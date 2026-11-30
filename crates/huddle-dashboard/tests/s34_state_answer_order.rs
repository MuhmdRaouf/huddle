//! S34: two state requests can be in flight at once (the poll and the one `needRecent` or the
//! Harnesses page asks for). An answer older than the one the page already shows is dropped, so
//! the newest snapshot stays on screen.

mod page_js;

use serde_json::json;

/// Runs the page's `getState` twice with answers the script lands by hand, newest first.
fn run(land_old: &str) -> serde_json::Value {
    let script = format!(
        "const setTimeout=()=>0,clearTimeout=()=>{{}};\n\
         const waits=[];\n\
         const fetch=()=>new Promise((ok,bad)=>waits.push({{ok,bad}}));\n\
         const document={{visibilityState:'visible'}};\n\
         let LOST=false;const SNAP={{}};const shown=[];const update=()=>{{}};\n\
         const stateUrl=()=>'/huddle-router/state',ringIn=s=>s,onSnapshot=s=>{{shown.push(s.now_ms);LOST=false}};\n\
         {helpers}\n\
         {get_state}\n\
         (async()=>{{\n\
          getState();getState();const [old,fresh]=waits;\n\
          fresh.ok({{json:()=>Promise.resolve({{now_ms:2}})}});await new Promise(r=>globalThis.setTimeout(r,5));\n\
          {land_old};await new Promise(r=>globalThis.setTimeout(r,5));\n\
          console.log(JSON.stringify({{shown,lost:LOST}}));\n\
         }})();\n",
        helpers = page_js::between("const HFLY=", "function loadHistory("),
        get_state = page_js::between("function getState(", "\n/* ---------- refresh"),
    );
    page_js::run(&script)
}

#[test]
fn s34_an_older_state_answer_is_dropped() {
    let ran = run("old.ok({json:()=>Promise.resolve({now_ms:1})})");
    assert_eq!(
        ran,
        json!({"shown": [2], "lost": false}),
        "the older snapshot never replaces the newer one"
    );
}

#[test]
fn s34_an_older_state_failure_does_not_mark_the_page_lost() {
    let ran = run("old.bad(new Error('gone'))");
    assert_eq!(ran, json!({"shown": [2], "lost": false}));
}
