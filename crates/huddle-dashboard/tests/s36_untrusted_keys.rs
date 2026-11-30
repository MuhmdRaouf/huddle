//! S36: names that come from outside the page (a project folder, a job's repository, the hash)
//! are looked up only among the page's own keys. A project called `constructor` is listed like
//! any other, and `#__proto__` opens the Overview instead of throwing inside render.

mod page_js;

use serde_json::json;

#[test]
fn s36_a_project_named_like_an_object_method_is_listed() {
    let script = format!(
        "const sum=a=>a.reduce((x,y)=>x+y,0);const ACTIVE_STATES=['working'];\n\
         const sCount=()=>({{n:1,tin:0,tout:0}}),lastT=()=>1;\n\
         const SESS=[{{project:'constructor',state:'idle',agents:[]}},{{project:'__proto__',state:'idle',agents:[]}},{{project:'huddle',state:'idle',agents:[]}}];\n\
         const WT=[{{project:'valueOf',path:'/w/valueOf',kind:'checkout'}}];\n\
         const jobsInRange=()=>[{{repo:'toString'}},{{repo:'hasOwnProperty'}},{{repo:'huddle'}}];\n\
         {projects}\n\
         let out;try{{out=projects().map(p=>[p.name,p.sessions.length,p.wts.length,p.jobs.length]).sort()}}catch(e){{out=String(e)}}\n\
         console.log(JSON.stringify(out));\n",
        projects = page_js::between("function projects(){", "\nconst FAIL_RATE"),
    );
    assert_eq!(
        page_js::run(&script),
        json!([
            ["__proto__", 1, 0, 0],
            ["constructor", 1, 0, 0],
            ["hasOwnProperty", 0, 0, 1],
            ["huddle", 1, 0, 1],
            ["toString", 0, 0, 1],
            ["valueOf", 0, 1, 0]
        ])
    );
}

/// Runs the page's `render` with the hash naming `hash`; answers the page it opened, or the error.
fn route(hash: &str) -> serde_json::Value {
    let script = format!(
        "const menuDrop=()=>{{}},patch=()=>{{}},setHtml=()=>{{}},$=()=>({{}}),ic=()=>'',readsMemory=()=>false,dot=()=>'';\n\
         const shell=()=>{{}},renderRangeBar=()=>{{}},closeSidebar=()=>{{}},loadTotals=()=>{{}},needRecent=()=>{{}};\n\
         const window={{scrollTo(){{}},addEventListener(){{}}}};\n\
         let REG={{}},page='';const routeHash=()=>{hash};\n\
         const PAGES={{overview:{{title:'Overview',body:()=>''}},requests:{{title:'Requests',body:()=>''}}}};\n\
         const NAV=[['Live',[['overview'],['requests']]]];\n\
         {render}\n\
         let out;try{{render();out=page}}catch(e){{out=String(e)}}\n\
         console.log(JSON.stringify(out));\n",
        hash = serde_json::to_string(hash).expect("hash"),
        render = page_js::between(
            "function render(){",
            "\nwindow.addEventListener('hashchange'"
        ),
    );
    page_js::run(&script)
}

#[test]
fn s36_a_hash_naming_an_object_method_opens_the_overview() {
    for hash in ["__proto__", "constructor", "toString", "hasOwnProperty"] {
        assert_eq!(route(hash), json!("overview"), "#{hash}");
    }
    assert_eq!(
        route("requests"),
        json!("requests"),
        "a real page still opens"
    );
}

/// Runs the page's `lparse` on `query` for a list with one facet (`status`) and one range (`dur`).
fn parse(query: &str) -> serde_json::Value {
    let script = format!(
        "{parse}\n\
         let out;try{{const st=lparse({query},{{facets:[['status','Status']],ranges:[['dur','Duration']]}});\n\
          out={{f:Object.assign({{}},st.f),r:Object.assign({{}},st.r),fkeys:Object.keys(st.f),rkeys:Object.keys(st.r)}}}}\n\
         catch(e){{out=String(e)}}\n\
         console.log(JSON.stringify(out));\n",
        parse = page_js::between("const ldec=", "function lformat("),
        query = serde_json::to_string(query).expect("query"),
    );
    page_js::run(&script)
}

#[test]
fn s36_a_list_link_naming_an_object_method_is_ignored() {
    for query in [
        "-constructor=x",
        "-__proto__=x",
        "constructor=x",
        "toString=1..2",
    ] {
        assert_eq!(
            parse(query),
            json!({"f": {}, "r": {}, "fkeys": [], "rkeys": []}),
            "#requests?{query}"
        );
    }
    assert_eq!(
        parse("status=200"),
        json!({"f": {"status": {"in": ["200"], "out": []}}, "r": {}, "fkeys": ["status"], "rkeys": []}),
        "a real facet is still read"
    );
}

#[test]
fn s36_a_session_header_named_like_an_object_method_is_counted() {
    let script = format!(
        "const num=v=>typeof v==='number'&&isFinite(v)?v:null,arr=v=>Array.isArray(v)?v:[],n0=v=>num(v)||0;\n\
         {tok_split}\n\
         const MIN=6e4,NOW=1e9;let ST=null,REQS=[];const SESS=[];\n\
         const SNAP={{recent:[\n\
          {{id:1,at_ms:NOW-1000,status:200,session:'constructor',agent:'constructor:a1',model:'m',lane:'zai'}},\n\
          {{id:2,at_ms:NOW-900,status:200,session:'__proto__',agent:'__proto__:a1',model:'m',lane:'zai'}},\n\
          {{id:3,at_ms:NOW-800,status:200,session:'s1',model:'m',lane:'constructor'}}],in_flight:[]}};\n\
         {build}\n\
         let out;try{{buildRequests();const s=stats();\n\
          out={{sess:Object.keys(s.bySess).sort().map(k=>[k,s.bySess[k].length]),lanes:Object.keys(s.byLane).sort().map(k=>[k,s.byLane[k].length])}}}}\n\
         catch(e){{out=String(e)}}\n\
         console.log(JSON.stringify(out));\n",
        tok_split = page_js::line("const tokSplit="),
        build = page_js::between("function buildRequests(){", "function buildModels("),
    );
    assert_eq!(
        page_js::run(&script),
        json!({
            "sess": [["__proto__", 1], ["constructor", 1], ["s1", 1]],
            "lanes": [["constructor", 1], ["zai", 2]]
        })
    );
}
