//! S33: a state or history request that never gets an answer gives up after a time limit (10 s for
//! the state, 30 s for history): the state poll marks the page lost, and a history URL can be
//! asked again. The page's own `getState` and `hget` run in bun on a fake clock.

mod page_js;

use serde_json::json;

/// The page's fetch helpers and `getState`, with a fetch that answers only by failing when its
/// signal aborts, and a clock whose timers the script fires by hand.
fn script(body: &str) -> String {
    format!(
        "const timers=[];\n\
         const setTimeout=(f,ms)=>{{timers.push({{f,ms}});return timers.length}};\n\
         const clearTimeout=id=>{{if(timers[id-1])timers[id-1].f=null}};\n\
         const fire=()=>timers.splice(0).forEach(t=>t.f&&t.f());\n\
         const settle=()=>new Promise(r=>globalThis.setTimeout(r,5));\n\
         let fetched=0;\n\
         const fetch=(u,o)=>{{fetched++;return new Promise((ok,bad)=>{{if(o&&o.signal)o.signal.addEventListener('abort',()=>bad(new Error('aborted')))}})}};\n\
         const document={{visibilityState:'visible'}};\n\
         let LOST=false;const SNAP={{}};const update=()=>{{}};\n\
         const stateUrl=()=>'/huddle-router/admin/state',ringIn=s=>s,onSnapshot=()=>{{LOST=false}};\n\
         {helpers}\n\
         {get_state}\n\
         (async()=>{{{body}}})();\n",
        helpers = page_js::between("const HFLY=", "function loadHistory("),
        get_state = page_js::between("function getState(", "\n/* ---------- refresh"),
    )
}

#[test]
fn s33_a_hung_state_request_marks_the_page_lost() {
    let ran = page_js::run(&script(
        "const p=getState();const waits=timers.map(t=>t.ms);fire();\n\
         let settled=false;p.then(()=>{settled=true});await settle();\n\
         console.log(JSON.stringify({waits,lost:LOST,settled}));",
    ));
    assert_eq!(
        ran,
        json!({"waits": [10000], "lost": true, "settled": true}),
        "the state request gives up after 10 s, so the poll latch clears and the header says lost"
    );
}

#[test]
fn s33_a_hung_history_request_can_be_asked_again() {
    let ran = page_js::run(&script(
        "const u='/huddle-router/history?view=meta';\n\
         let failed=false;hget(u).catch(()=>{failed=true});const waits=timers.map(t=>t.ms);fire();await settle();\n\
         hget(u).catch(()=>{});\n\
         console.log(JSON.stringify({waits,failed,fetched}));",
    ));
    assert_eq!(
        ran,
        json!({"waits": [30000], "failed": true, "fetched": 2}),
        "the history request gives up after 30 s and the same URL is fetched again"
    );
}
