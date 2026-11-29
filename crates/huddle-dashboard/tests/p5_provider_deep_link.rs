//! P5: `#providers?provider=<p>`, the link `/huddle:<p>:models` opens, opens that provider's
//! drawer once and drops the query. The page's own `provDeep` runs in bun with stubs.

use std::io::Write;
use std::process::{Command, Stdio};

use huddle_dashboard::PAGE;
use serde_json::{Value, json};

/// The joined page's deep-link block: `PDEEP` and `provDeep`, as served before minifying.
fn prov_deep() -> &'static str {
    let start = PAGE
        .find("let PDEEP=null;")
        .expect("the Providers page holds the asked provider in PDEEP");
    let end = start
        + PAGE[start..]
            .find("\nPAGES.providers=")
            .expect("provDeep sits before the page");
    &PAGE[start..end]
}

/// Runs `provDeep` with `hash` as the location and kimi and zai as the provider rows: first with
/// the provider list still checking when `checking_first`, then with it in. Answers the drawers
/// it opened after each call and the hash it left.
fn run(hash: &str, checking_first: bool) -> Value {
    let script = format!(
        "const location={{hash:{hash}}};\n\
         const opened=[],seen=[];\n\
         const history={{replaceState:(s,t,h)=>{{location.hash=h}}}};\n\
         let PL={{state:{state}}};\n\
         const provRows=()=>[{{id:'kimi'}},{{id:'zai'}}];\n\
         const openDrawer=k=>opened.push(k);\n\
         const tick=()=>new Promise(r=>setTimeout(r,5));\n\
         {body}\n\
         (async()=>{{\n\
          provDeep();await tick();seen.push([...opened]);\n\
          PL={{state:'ready'}};provDeep();await tick();seen.push([...opened]);\n\
          provDeep();await tick();seen.push([...opened]);\n\
          console.log(JSON.stringify({{seen,hash:location.hash}}));\n\
         }})();\n",
        hash = serde_json::to_string(hash).expect("hash"),
        state = if checking_first {
            "'checking'"
        } else {
            "'ready'"
        },
        body = prov_deep(),
    );
    let mut child = Command::new("bun")
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bun is not installed: run `mise run setup`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write the script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

#[test]
fn p5_the_link_opens_that_providers_drawer_once() {
    let ran = run("#providers?provider=zai", false);
    assert_eq!(
        ran["seen"],
        json!([["provider:zai"], ["provider:zai"], ["provider:zai"]])
    );
    assert_eq!(
        ran["hash"], "#providers",
        "the query goes, so a reload opens nothing"
    );
}

#[test]
fn p5_the_drawer_waits_for_the_provider_list() {
    let ran = run("#providers?provider=zai", true);
    assert_eq!(ran["seen"], json!([[], ["provider:zai"], ["provider:zai"]]));
    assert_eq!(ran["hash"], "#providers");
}

#[test]
fn p5_an_unknown_provider_opens_nothing() {
    let ran = run("#providers?provider=nope", true);
    assert_eq!(ran["seen"], json!([[], [], []]));
    assert_eq!(ran["hash"], "#providers");
}

#[test]
fn p5_the_plain_page_is_left_alone() {
    let ran = run("#providers", false);
    assert_eq!(ran["seen"], json!([[], [], []]));
    assert_eq!(ran["hash"], "#providers");
}
