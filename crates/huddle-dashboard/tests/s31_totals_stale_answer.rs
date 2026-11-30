//! S31: the Sessions and Projects totals keep only the answer for the range picked now: a slow
//! answer for a range the user left never overwrites the answer for the current one. A range or
//! time-zone change also makes the Overview's "today" cost load again.

mod page_js;

use serde_json::json;

/// Runs the page's `loadTotals` twice, first for 90 days and then for 15 min, and lands the
/// 15-min answers before the 90-day ones. Answers the requests count the Sessions table then reads.
#[test]
fn s31_a_late_answer_for_the_old_range_is_dropped() {
    let script = format!(
        "let page='sessions',DR=null;const SESS=[{{id:'s1'}}];\n\
         const arr=v=>Array.isArray(v)?v:[];const n0=v=>typeof v==='number'?v:0;\n\
         let RQ='range=90d';const rangeQuery=()=>RQ;\n\
         const waits=[];const hget=u=>new Promise((ok,bad)=>waits.push({{u,ok,bad}}));\n\
         let painted=0;const paint=()=>{{painted++}};\n\
         {block}\n\
         (async()=>{{\n\
          loadTotals();const old=waits.splice(0);\n\
          RQ='range=15m';HT.ses=HT.prj=HT.meta=null;loadTotals();const now=waits.splice(0);\n\
          const answer=n=>({{totals:[{{key:'s1',n}}]}});\n\
          now.forEach(w=>w.ok(answer(15)));await new Promise(r=>setTimeout(r,5));\n\
          old.forEach(w=>w.ok(answer(90)));await new Promise(r=>setTimeout(r,5));\n\
          console.log(JSON.stringify({{ses:HT.ses.s1.n,prj:HT.prj.s1.n,meta:HT.meta.totals[0].n,err:HT.err}}));\n\
         }})();\n",
        block = page_js::between("const HT={", "const costCell="),
    );
    let ran = page_js::run(&script);
    assert_eq!(
        ran,
        json!({"ses": 15, "prj": 15, "meta": 15, "err": false}),
        "the 15-min answer stays after the 90-day one lands"
    );
}

/// A late failure for the old range does not mark the current range's totals as failed.
#[test]
fn s31_a_late_failure_for_the_old_range_is_dropped() {
    let script = format!(
        "let page='sessions',DR=null;const SESS=[{{id:'s1'}}];\n\
         const arr=v=>Array.isArray(v)?v:[];const n0=v=>typeof v==='number'?v:0;\n\
         let RQ='range=90d';const rangeQuery=()=>RQ;\n\
         const waits=[];const hget=u=>new Promise((ok,bad)=>waits.push({{u,ok,bad}}));\n\
         const paint=()=>{{}};\n\
         {block}\n\
         (async()=>{{\n\
          loadTotals();const old=waits.splice(0);\n\
          RQ='range=15m';loadTotals();const now=waits.splice(0);\n\
          now.forEach(w=>w.ok({{totals:[{{key:'s1',n:15}}]}}));await new Promise(r=>setTimeout(r,5));\n\
          old.forEach(w=>w.bad(new Error('slow')));await new Promise(r=>setTimeout(r,5));\n\
          console.log(JSON.stringify({{ses:HT.ses.s1.n,err:HT.err}}));\n\
         }})();\n",
        block = page_js::between("const HT={", "const costCell="),
    );
    assert_eq!(page_js::run(&script), json!({"ses": 15, "err": false}));
}

/// `applyRange` (a range or time-zone change) makes the Overview's cost load again.
#[test]
fn s31_a_range_change_reloads_the_overview_cost() {
    let script = format!(
        "const HIST={{range:'15m'}},CH={{}},HT={{}},OV={{at:123}};\n\
         const liveRange=()=>true;const localStorage={{setItem(){{}}}};\n\
         const lsyncRange=()=>{{}},renderRangeBar=()=>{{}},render=()=>{{}},loadHistory=()=>{{}};\n\
         {apply}\n\
         applyRange();\n\
         console.log(JSON.stringify({{at:OV.at}}));\n",
        apply = page_js::between("function applyRange(", "function setRange("),
    );
    assert_eq!(page_js::run(&script), json!({"at": 0}));
}
