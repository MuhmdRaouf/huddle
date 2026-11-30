//! S38: the page sends the zone offsets in force across the range it asks for, so the server keys
//! each day with the offset of that day. A range with one offset keeps sending `tz_offset_min`; a
//! range that crosses a clock change sends `tz=<from_ms>:<offset_min>,...`, one entry per offset,
//! each from the instant it starts. The page's own `rangeQuery` runs in bun in Europe/Berlin, on
//! 2026-11-30 12:00 UTC.

mod page_js;

use serde_json::json;

/// 2026-11-30 12:00 UTC, the clock of every case.
const NOW: u64 = 1_796_040_000_000;
/// 2026-10-25 01:00 UTC: Berlin goes from +120 (CEST) to +60 (CET).
const AUTUMN: u64 = 1_792_890_000_000;
/// 2026-03-29 01:00 UTC: Berlin goes from +60 to +120.
const SPRING: u64 = 1_774_746_000_000;
const MIN: u64 = 60_000;

/// Answers the query `rangeQuery` builds after `setup`, in Berlin.
fn query(setup: &str) -> serde_json::Value {
    let script = format!(
        "Date.now=()=>{NOW};const localStorage={{getItem:()=>null,setItem(){{}}}};\n\
         {units}\n{ranges}\n{hist}\n{zone}\n{range_query}\n\
         {setup}\n\
         console.log(JSON.stringify(rangeQuery()));\n",
        units = page_js::line("const SEC=1e3,MIN="),
        ranges = page_js::line("const RANGES="),
        hist = page_js::line("const HIST={"),
        zone = page_js::between(
            "const TZ={utc:false};",
            "/* a Date moved by the zone's offset"
        ),
        range_query = page_js::between("function rangeQuery(){", "\n/* rs:end */"),
    );
    page_js::run_in_zone(&script, "Europe/Berlin")
}

#[test]
fn s38_a_range_across_a_clock_change_sends_each_offset_from_when_it_starts() {
    let from = NOW - 129_600 * MIN;
    assert_eq!(
        query("HIST.range='90d';"),
        json!(format!("range=90d&tz={from}:120,{AUTUMN}:60")),
        "the 90 days before 2026-11-30 start in summer time and change on 2026-10-25"
    );
}

#[test]
fn s38_a_custom_range_across_the_spring_change_sends_both_offsets() {
    let (from, to) = (1_773_964_800_000u64, 1_775_347_200_000u64);
    assert_eq!(
        query(&format!(
            "HIST.range='custom';HIST.from={from};HIST.to={to};"
        )),
        json!(format!("from={from}&to={to}&tz={from}:60,{SPRING}:120")),
        "2026-03-20 to 2026-04-05 holds the change to summer time"
    );
}

#[test]
fn s38_a_range_with_one_offset_keeps_the_single_offset_key() {
    assert_eq!(
        query("HIST.range='7d';"),
        json!("range=7d&tz_offset_min=60")
    );
}

#[test]
fn s38_utc_sends_one_offset_across_a_clock_change() {
    assert_eq!(
        query("HIST.range='90d';TZ.utc=true;"),
        json!("range=90d&tz_offset_min=0")
    );
}

/// First step of this ticket (the S36 second review): a bucket's per-model map has no inherited
/// keys, so a model called `constructor` adds up like any other on the Overview.
#[test]
fn s38_a_model_named_like_an_object_method_is_counted() {
    let script = format!(
        "{num}\n{arr}\n{n0}\n{empty}\n{hist}\n\
         const s=histSeries({{width_ms:3e5,from_ms:0,to_ms:3e5,buckets:[\n\
          {{start_ms:0,model:'glm-5.3',n:5,err:1,ttft_p50:100}},\n\
          {{start_ms:3e5,model:'constructor',n:2,err:0,ttft_p50:200}},\n\
          {{start_ms:3e5,model:'toString',n:3,err:0,ttft_p50:null}}]}});\n\
         const ser=()=>s,provOf=()=>'zai';\n\
         {prov}\n\
         console.log(JSON.stringify(s.b.map(k=>{{const p=provBucket(k,'zai');return [p.n,p.err,p.p50]}})));\n",
        num = page_js::line("const num="),
        arr = page_js::line("const arr="),
        n0 = page_js::line("const n0="),
        empty = page_js::line("const EMPTY="),
        hist = page_js::between(
            "function histSeries(",
            "/* per-model rows for a history range"
        ),
        prov = page_js::line("function provBucket("),
    );
    assert_eq!(
        page_js::run(&script),
        json!([[5, 1, 100], [5, 0, 200]]),
        "a bucket without the model reads its other models, not NaN"
    );
}
