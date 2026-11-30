//! S37: the Requests page counts the rows it shows on every page. In the default newest-first
//! order, paging moves a cursor instead of an offset, and the third page reads "201–300 of 5,000",
//! not "1–100" again.

mod page_js;

/// Runs the page's `reqResults` with 100 rows shown, 5,000 in all, after `setup`; answers the
/// count it prints.
fn count(setup: &str, sort: &str) -> String {
    let script = format!(
        "const n0=v=>typeof v==='number'?v:0,esc=s=>String(s),reqSortText=()=>'time',rangeText=()=>'the last 24 hours';\n\
         {hs}\n{keyset}\n{prev}\n{next}\n\
         {results}\n\
         HS.rows=Array.from({{length:100}},(_,i)=>i);HS.data={{total:5000,next:'c3'}};\n\
         {setup}\n\
         const html=reqResults({{sort:{sort}}});\n\
         console.log(JSON.stringify(html.match(/<span class=\"mono\">([^<]*)<\\/span>/)[1]));\n",
        hs = page_js::line("const HS={"),
        keyset = page_js::line("const reqKeyset="),
        prev = page_js::line("const reqPrevOn="),
        next = page_js::line("const reqNextOn="),
        results = page_js::between("function reqResults(", "function reqPanel("),
        sort = serde_json::to_string(sort).expect("sort"),
    );
    page_js::run(&script)
        .as_str()
        .expect("the count is text")
        .to_owned()
}

#[test]
fn s37_the_third_newest_first_page_counts_from_201() {
    assert_eq!(
        count("HS.stack=[null,'c1'];HS.cursor='c2';", ""),
        "201–300 of 5,000"
    );
}

#[test]
fn s37_the_first_page_counts_from_1() {
    assert_eq!(count("", "-at"), "1–100 of 5,000");
}

#[test]
fn s37_an_offset_page_still_counts_from_its_offset() {
    assert_eq!(count("HS.off=100;", "-tok"), "101–200 of 5,000");
}
