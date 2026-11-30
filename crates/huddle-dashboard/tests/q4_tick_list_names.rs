//! Q4: the drawer's tick list shows each model's name and a "new" tag, never its id or a price;
//! the id goes back only in the POST body.

const PROVIDERS_JS: &str = include_str!("../src/dashboard/pages/providers.js");

/// The tick list's code: between the page's models markers.
fn models_block() -> &'static str {
    let start = PROVIDERS_JS
        .find("/* models:start */")
        .expect("start marker");
    let end = PROVIDERS_JS.find("/* models:end */").expect("end marker");
    &PROVIDERS_JS[start..end]
}

#[test]
fn q4_the_tick_list_shows_the_name_and_a_new_tag_and_no_id_or_price() {
    let block = models_block();
    assert!(block.contains("${esc(x.name)}"), "{block}");
    assert!(
        block.contains(r#"x.state==='new'?'<span class="tag acc">new</span>'"#),
        "{block}"
    );
    assert!(!block.contains("esc(x.id)"), "no visible id: {block}");
    assert!(!block.contains("x.label"), "{block}");
    assert!(!block.contains("noPrice"), "{block}");
    assert!(!block.contains("price"), "{block}");
    assert!(
        block.contains("ids:ms.filter(x=>x.picked).map(x=>x.id)"),
        "{block}"
    );
    assert!(block.contains("d.more_new"), "{block}");
}
