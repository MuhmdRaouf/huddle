//! S32: a history bucket whose requests have no first-token time reads unknown (`null`), never
//! 0 ms. The bucket's p50 is weighted over the models that have one, and a provider's bucket reads
//! unknown when none of its models has one.

mod page_js;

use serde_json::{Value, json};

/// Runs the page's `histSeries` on a 10-min answer drawn as three 5-min buckets: the first holds
/// only zai requests without a first-token time, the second 2 kimi requests at 200 ms and 3 zai
/// requests without one, the third none.
fn series() -> Value {
    let script = format!(
        "{num}\n{arr}\n{n0}\n{empty}\n{hist}\n\
         const s=histSeries({{width_ms:3e5,from_ms:0,to_ms:6e5,buckets:[\n\
          {{start_ms:0,model:'glm-5.3',n:5,err:5,ttft_p50:null}},\n\
          {{start_ms:3e5,model:'kimi-k3',n:2,err:0,ttft_p50:200}},\n\
          {{start_ms:3e5,model:'glm-5.3',n:3,err:3,ttft_p50:null}}]}});\n\
         const ser=()=>s,provOf=m=>m.startsWith('glm')?'zai':'kimi';\n\
         {prov}\n\
         console.log(JSON.stringify({{p50:s.b.map(k=>k.p50),zai:s.b.map(k=>k.byM['glm-5.3']?k.byM['glm-5.3'].p50:'none'),\n\
          zaiBucket:s.b.map(k=>provBucket(k,'zai').p50),kimiBucket:s.b.map(k=>provBucket(k,'kimi').p50)}}));\n",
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
    page_js::run(&script)
}

#[test]
fn s32_a_bucket_without_a_first_token_time_is_unknown() {
    let s = series();
    assert_eq!(
        s["p50"][0],
        Value::Null,
        "a bucket of only unknown times is a gap: {s}"
    );
    assert_eq!(
        s["zai"],
        json!([null, null, "none"]),
        "a model without a time is unknown: {s}"
    );
}

#[test]
fn s32_the_bucket_p50_weighs_only_known_times() {
    let s = series();
    assert_eq!(
        s["p50"][1], 200,
        "3 unknown requests do not pull 2 requests at 200 ms down to 80: {s}"
    );
    assert_eq!(s["kimiBucket"], json!([null, 200, null]), "{s}");
    assert_eq!(
        s["zaiBucket"],
        json!([null, null, null]),
        "a provider whose requests have no time reads unknown, not 0 ms: {s}"
    );
}
