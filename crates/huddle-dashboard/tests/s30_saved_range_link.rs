//! S30: a list page opened from a link whose `from`/`to` huddle cannot show (a start older than the
//! kept history, or a start not before the end) keeps the current range and drops the bad pair from
//! the link, instead of throwing inside render while the range panel is closed.

mod page_js;

use serde_json::{Value, json};

const DAY: u64 = 86_400_000;

/// Runs the page's `lstart` with a hash that carries `from` and `to`, the range panel closed (no
/// `#rerr`) and 15 min picked. Answers whether it threw, the range it left, the ranges it applied
/// and the list states it wrote back to the hash.
fn open_link(from: u64, to: u64) -> Value {
    open_link_on("{range:'15m',from:0,to:0,keep:90,picking:false}", from, to)
}

/// `open_link` with the page already showing the custom range `shown_from` to `shown_to`.
fn open_link_on_custom(shown_from: u64, shown_to: u64, from: u64, to: u64) -> Value {
    let hist = format!("{{range:'custom',from:{shown_from},to:{shown_to},keep:90,picking:false}}");
    open_link_on(&hist, from, to)
}

/// `open_link` with the page's `HIST` set to the object literal `hist`.
fn open_link_on(hist: &str, from: u64, to: u64) -> Value {
    let script = format!(
        "const RANGES=[['15m'],['1h'],['24h'],['7d'],['30d'],['90d']];\n\
         const HIST={hist};\n\
         const DT={{from:0,to:0}};\n\
         const applied=[],written=[];\n\
         const $=()=>null;\n\
         const setHtml=(el,h)=>{{el.innerHTML=h}};\n\
         const esc=s=>String(s);\n\
         const rememberRange=()=>{{}};\n\
         const applyRange=()=>applied.push({{range:HIST.range,from:HIST.from,to:HIST.to}});\n\
         const LV={{}},MENUS={{}};let LSO=null;const page='requests';\n\
         const lwire=()=>{{}},ldraw=()=>{{}},lfacetOpts=()=>[],lopenVals=()=>{{}};\n\
         const lq=()=>'';\n\
         const lparse=()=>({{f:{{}},r:{{}},q:'',sort:'',range:'',from:{from},to:{to},cols:[],view:''}});\n\
         const lwrite=e=>written.push({{range:e.st.range,from:e.st.from,to:e.st.to}});\n\
         {earliest}\n\
         {core}\n\
         {lstart}\n\
         let threw=null;\n\
         try{{lstart('requests',{{}},()=>{{}})}}catch(e){{threw=String(e)}}\n\
         console.log(JSON.stringify({{threw,range:HIST.range,applied,written}}));\n",
        earliest = page_js::line("const earliest="),
        core = page_js::between("function setRange(", "/* rp:end */"),
        lstart = page_js::between("function lstart(", "/* applyRange keeps"),
    );
    page_js::run(&script)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[test]
fn s30_a_start_older_than_the_kept_history_keeps_the_range() {
    let now = now_ms();
    let ran = open_link(now - 120 * DAY, now - 119 * DAY);
    assert_eq!(ran["threw"], Value::Null, "{ran}");
    assert_eq!(ran["range"], "15m", "{ran}");
    assert_eq!(ran["applied"], json!([]), "{ran}");
    assert_eq!(
        ran["written"],
        json!([{"range": "15m", "from": 0, "to": 0}]),
        "the bad pair leaves the link, so the next render does not read it again: {ran}"
    );
}

#[test]
fn s30_a_start_not_before_the_end_keeps_the_range() {
    let now = now_ms();
    let ran = open_link(now - DAY, now - 2 * DAY);
    assert_eq!(ran["threw"], Value::Null, "{ran}");
    assert_eq!(ran["range"], "15m", "{ran}");
    assert_eq!(ran["applied"], json!([]), "{ran}");
    assert_eq!(
        ran["written"],
        json!([{"range": "15m", "from": 0, "to": 0}]),
        "{ran}"
    );
}

#[test]
fn s30_a_good_saved_range_still_applies() {
    let now = now_ms();
    let (from, to) = (now - 2 * DAY, now - DAY);
    let ran = open_link(from, to);
    assert_eq!(ran["threw"], Value::Null, "{ran}");
    assert_eq!(ran["range"], "custom", "{ran}");
    assert_eq!(
        ran["applied"],
        json!([{"range": "custom", "from": from, "to": to}]),
        "{ran}"
    );
}

#[test]
fn c01_a_bad_custom_link_keeps_its_from_and_to() {
    let now = now_ms();
    let (shown_from, shown_to) = (now - 3 * DAY, now - 2 * DAY);
    let ran = open_link_on_custom(shown_from, shown_to, now - 120 * DAY, now - 119 * DAY);
    assert_eq!(ran["threw"], Value::Null, "{ran}");
    assert_eq!(ran["range"], "custom", "{ran}");
    assert_eq!(ran["applied"], json!([]), "{ran}");
    assert_eq!(
        ran["written"],
        json!([{"range": "", "from": shown_from, "to": shown_to}]),
        "the link keeps the custom range the page shows: {ran}"
    );
}
