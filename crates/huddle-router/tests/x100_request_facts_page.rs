//! X100: the Requests list and drawer show every token count and the new facts.
//! The list carries In, Cache read, Cache write and Out through one helper that says why a
//! count is missing; the drawer adds a Handling block whose facts read in plain words, and the
//! kept history row maps every new endpoint field.

use huddle_router::dashboard::PAGE;

/// The text of the page between two markers.
fn between(from: &str, to: &str) -> &'static str {
    let start = PAGE.find(from).unwrap_or_else(|| panic!("{from} missing"));
    let after = &PAGE[start..];
    let len = after
        .find(to)
        .unwrap_or_else(|| panic!("{to} missing after {from}"));
    &after[..len]
}

fn line_containing(needle: &str) -> &'static str {
    PAGE.lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle} missing"))
}

#[test]
fn x100_the_list_has_four_token_columns() {
    let cols = between("const REQ_COLS=[", "\n];");
    let tokens = [
        "{k:'in',label:'In',num:1,v:r=>n0(r.in),h:r=>reqTok(r.in,r)}",
        "{k:'cr',label:'Cache read',num:1,sm:1,v:r=>n0(r.cr),h:r=>reqTok(r.cr,r)}",
        "{k:'cw',label:'Cache write',num:1,sm:1,v:r=>n0(r.cw),h:r=>reqTok(r.cw,r)}",
        "{k:'out',label:'Out',num:1,v:r=>n0(r.out),h:r=>reqTok(r.out,r)}",
    ];
    let mut at = 0;
    for t in tokens {
        let i = cols
            .find(t)
            .unwrap_or_else(|| panic!("the list lacks the column {t}"));
        assert!(i >= at, "the column {t} is out of order");
        at = i;
    }
    assert_eq!(
        PAGE.matches("const reqTok=").count(),
        1,
        "the helper is defined once"
    );
}

#[test]
fn x100_a_null_count_reads_not_recorded_with_its_reason() {
    let cell = line_containing("const reqTok=");
    assert!(
        cell.contains("v!=null?fmt(v)"),
        "a known count reads fmt: {cell}"
    );
    assert!(
        cell.contains("r.tn"),
        "the note branch reads the row's note: {cell}"
    );
    assert!(cell.contains(">not recorded</span>"), "{cell}");
    assert!(
        cell.contains("title="),
        "the reason sits in a title: {cell}"
    );
    assert!(
        cell.contains("esc(r.tn.text)"),
        "the title is escaped: {cell}"
    );
    assert!(
        cell.contains("waiting for the session log"),
        "a live 200 with no counts says what it waits for: {cell}"
    );
    assert!(
        cell.ends_with(":unk('the router kept no count');"),
        "anything else reads a dash that names why: {cell}"
    );
    let hrow = between("const hrow=", "\n/* ---------- Requests:");
    assert!(
        hrow.contains("cr=num(x.cache_read)") && hrow.contains("cw=num(x.cache_write)"),
        "an unknown cache count stays null, never zero: {hrow}"
    );
    assert!(
        !hrow.contains("n0(x.cache"),
        "the cache counts never pass through n0: {hrow}"
    );
    assert!(
        hrow.contains("ti==null||cr==null||cw==null?null:Math.max(0,ti-cr-cw)"),
        "fresh input is derived only when all three counts are known: {hrow}"
    );
    let drawer = between(" request(id){", "\n provider(id){");
    assert!(
        drawer.contains("Tokens not recorded: "),
        "the drawer spells the reason out under the grid: {drawer}"
    );
    assert!(
        drawer.contains("${esc(r.tn.text)}"),
        "the drawer's reason line is escaped: {drawer}"
    );
}

#[test]
fn x100_the_drawer_has_a_handling_block_with_seven_facts() {
    let drawer = between(" request(id){", "\n provider(id){");
    let tokens = drawer
        .find("<h4>Tokens</h4>")
        .unwrap_or_else(|| panic!("the drawer has a Tokens block"));
    let handling = drawer
        .find("<h4>Handling</h4>")
        .unwrap_or_else(|| panic!("the drawer has a Handling block"));
    assert!(tokens < handling, "Handling sits after Tokens");
    for fact in [
        ">Streamed</dt>",
        ">Router time</dt>",
        ">Connection</dt>",
        ">Request size</dt>",
        ">Answer size</dt>",
        ">Attempts</dt>",
    ] {
        assert!(drawer.contains(fact), "the Handling block lists {fact}");
    }
    assert!(
        drawer.contains("r.st==null?'not recorded':r.st?'yes':'no'"),
        "streamed reads yes, no or not recorded"
    );
    assert!(
        drawer.contains("connWords(r)"),
        "the connection kind reads as a sentence"
    );
    assert!(drawer.contains("msf(r.dl)"), "dial time reads through msf");
    for size in [
        "qb==null?'not recorded':r.qb>=1e6?mb(r.qb)",
        "ab==null?'not recorded':r.ab>=1e6?mb(r.ab)",
    ] {
        assert!(
            drawer.contains(size),
            "sizes read mb for a megabyte or more: {size}"
        );
    }
    assert!(drawer.contains("+' kB'"), "kilobytes read as N kB");
    assert!(drawer.contains("+' B'"), "bytes read as N B");
    assert!(
        drawer.contains("r.at==null?'not recorded':r.at"),
        "attempts read a number or not recorded"
    );
    for fact in [
        "reqTok(r.in,r)",
        "reqTok(r.cw,r)",
        "reqTok(r.cr,r)",
        "reqTok(r.out,r)",
    ] {
        let at = drawer
            .find(fact)
            .unwrap_or_else(|| panic!("the Tokens facts read through the helper: {fact}"));
        assert!(at < handling, "{fact} sits in the Tokens block");
    }
}

#[test]
fn x100_hrow_keeps_every_field_it_had_and_adds_the_new_ones() {
    let hrow = between("const hrow=", "\n/* ---------- Requests:");
    for kept in [
        "id:'h'+(x.upstream_id||x.at_ms+'-'+i)",
        "t:num(x.at_ms)",
        "status:num(x.status)",
        "reason:x.reason||null",
        "m:x.model||''",
        "lane:x.lane||''",
        "ttft:num(x.ttft_ms)",
        "dur:num(x.dur_ms)",
        "out:num(x.tokens_out)",
        "stop:x.stop||null",
        "up:x.upstream_id||null",
        "agentId:x.agent||null",
        "cost:num(x.cost_usd)",
        "s:x.session?{id:x.session,sid:x.session,name:x.session,project:x.project||''}:null",
        "a:x.agent?{type:x.agent,desc:''}:null",
    ] {
        assert!(hrow.contains(kept), "hrow keeps {kept}");
    }
    for new in [
        "rt:x.router_us==null?null:x.router_us/1000",
        "st:x.stream",
        "cn:x.conn",
        "dl:x.dial_ms",
        "qb:x.req_bytes",
        "ab:x.resp_bytes",
        "at:x.attempts",
        "tn:x.tokens_note||null",
    ] {
        assert!(hrow.contains(new), "hrow maps {new}");
    }
}
