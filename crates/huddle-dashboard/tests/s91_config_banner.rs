//! S91: a settings file that does not parse shows one banner at the top of every page, with the
//! router's own sentence written as text, never as markup; no fault, no banner.

mod page_js;

use huddle_dashboard::PAGE;
use serde_json::json;

/// Runs the page's `cfgBanner` over `faults`; answers the banner's text and whether it is hidden.
fn banner(faults: serde_json::Value) -> serde_json::Value {
    let script = format!(
        "const arr=a=>Array.isArray(a)?a:[];\n\
         const b={{textContent:'',hidden:true,innerHTML:'untouched'}};const $=()=>b;\n\
         const SNAP={{config_faults:{faults}}};\n\
         {banner}\n\
         cfgBanner();\n\
         console.log(JSON.stringify([b.textContent,b.hidden,b.innerHTML]));\n",
        faults = faults,
        banner = page_js::between("function cfgBanner(){", "\nfunction shell(){"),
    );
    page_js::run(&script)
}

#[test]
fn s91_the_banner_shows_each_sentence_as_text() {
    let sentence = "config.toml does not parse (line 3, column 1): fix it. Until then huddle serves Claude models only, captures nothing and deletes nothing.";
    let markup = "providers.toml does not parse: fix it. <b>x</b>";
    assert_eq!(
        banner(json!([
            {"file": "config.toml", "line": 3, "column": 1, "mode": "reduced", "sentence": sentence},
            {"file": "providers.toml", "line": null, "column": null, "mode": "last_good", "sentence": markup}
        ])),
        json!([format!("{sentence}\n{markup}"), false, "untouched"])
    );
    assert_eq!(banner(json!([])), json!(["", true, "untouched"]));
    assert_eq!(banner(json!(null)), json!(["", true, "untouched"]));
}

#[test]
fn s91_every_page_has_the_banner_and_the_history_note_skips_a_config_fault() {
    assert!(PAGE.contains(r#"<div class="cfgban" id="cfgban" role="alert" hidden></div>"#));
    assert!(PAGE.contains("SNAP.config_faults"));
    assert!(PAGE.contains("else if(d.config_fault){HIST.skip='';HIST.keep=Infinity}"));
}
