//! The dashboard page is one self-contained page, joined from the files in `src/dashboard/`: no framework, no build step, nothing loaded
//! from outside the router, and no snapshot data ever parsed as markup outside one helper.

use serde_json::Value;

use flate2::read::GzDecoder;
use huddle_dashboard::PAGE;
use huddle_testkit::temp_home::TempHome;
use std::io::Read;
const FIXTURE: &str = include_str!("fixtures/state-v2.json");

const PAGE_IDS: [&str; 12] = [
    "overview",
    "needs-you",
    "sessions",
    "agents",
    "requests",
    "providers",
    "usage",
    "projects",
    "worktrees",
    "jobs",
    "harnesses",
    "router",
];

/// Every object key in the value, except the model names that key `buckets.models` and the
/// provider ids that key `providers`.
fn contract_keys(value: &Value, under_models: bool, keys: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if !under_models {
                    keys.push(key.clone());
                }
                contract_keys(
                    child,
                    !under_models
                        && ((key == "models" && is_bucket_map(child)) || key == "providers"),
                    keys,
                );
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|item| contract_keys(item, false, keys)),
        _ => {}
    }
}

/// `buckets.models` maps a model name to an array; `models` and `rows` elsewhere are arrays.
fn is_bucket_map(value: &Value) -> bool {
    value.is_object()
}

#[test]
fn loads_nothing_from_outside_the_router() {
    assert!(!PAGE.contains("http://"), "http:// in the page");
    assert!(!PAGE.contains("https://"), "https:// in the page");
    assert!(!PAGE.contains("<script src"));
    assert!(!PAGE.contains("<link"));
    assert!(!PAGE.contains("@import"));
    assert!(!PAGE.contains("Geist"));
    assert!(
        PAGE.contains("-apple-system, BlinkMacSystemFont")
            || PAGE.contains("-apple-system,BlinkMacSystemFont")
    );
}

#[test]
fn writes_markup_in_one_helper_that_the_data_cannot_reach_unescaped() {
    assert_eq!(
        PAGE.matches("innerHTML").count(),
        1,
        "innerHTML outside setHtml"
    );
    assert!(PAGE.contains("function setHtml(el,html){el.innerHTML=html;"));
    for word in ["outerHTML", "insertAdjacentHTML", "document.write"] {
        assert!(!PAGE.contains(word), "{word}");
    }
    for entity in ["&amp;", "&lt;", "&gt;", "&quot;", "&#39;"] {
        assert!(PAGE.contains(entity), "esc misses {entity}");
    }
}

#[test]
fn carries_all_twelve_pages() {
    for id in PAGE_IDS {
        assert!(PAGE.contains(&format!("['{id}','")), "nav entry {id}");
        let dotted = format!("PAGES.{id}={{");
        let bracketed = format!("PAGES['{id}']={{");
        assert!(
            PAGE.contains(&dotted) || PAGE.contains(&bracketed),
            "page {id}"
        );
    }
    for group in ["Now", "Traffic", "Spend", "Workspace", "System"] {
        assert!(PAGE.contains(&format!("['{group}',[")), "group {group}");
    }
    assert!(
        !PAGE.contains("['errors','Errors']"),
        "Errors is a view of Requests, not a nav item"
    );
    assert!(
        !PAGE.contains("['models','Models']"),
        "Models is a view of Usage, not a nav item"
    );
}

#[test]
fn reads_every_key_of_the_state_contract() {
    let state: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    let mut keys = Vec::new();
    contract_keys(&state, false, &mut keys);
    keys.sort();
    keys.dedup();
    // Plugin rows carry `set_up` for the CLI; the page derives a provider's status from live facts.
    let unread = ["set_up"];
    for key in keys.iter().filter(|key| !unread.contains(&key.as_str())) {
        let read = PAGE.contains(&format!(".{key}")) || PAGE.contains(&format!("'{key}'"));
        assert!(read, "the page never reads {key}");
    }
}

#[test]
fn polls_the_state_at_the_chosen_interval() {
    assert!(PAGE.contains("timedJson(stateUrl(),STATE_WAIT"));
    assert!(PAGE.contains("'/huddle-router/state'"));
    assert!(PAGE.contains("state:getState"));
}

#[test]
fn shows_the_unknown_states_and_never_invents_data() {
    for text in [
        "Checking…",
        "Reconnecting",
        "Memory only. Restarting the router clears this page.",
    ] {
        assert!(PAGE.contains(text), "missing {text}");
    }
    for word in ["Math.random", "seed", "sample"] {
        assert!(!PAGE.contains(word), "leftover {word}");
    }
}

#[test]
fn hides_the_plan_tiles_without_plan_data() {
    assert!(PAGE.contains("if(PLAN){"));
}

#[test]
fn carries_the_logo_with_three_orbit_dots() {
    for cx in ["cx=\"15.29\"", "cx=\"56.43\"", "cx=\"23.11\""] {
        assert!(PAGE.contains(cx), "missing {cx}");
    }
}

#[test]
fn keeps_the_admin_shell() {
    for id in [
        "id=\"drawer\"",
        "id=\"pal\"",
        "id=\"scrim\"",
        "id=\"rcard\"",
        "data-theme-set=\"dark\"",
        "name=\"viewport\"",
    ] {
        assert!(PAGE.contains(id), "missing {id}");
    }
    assert!(PAGE.contains("localStorage.setItem('huddle-admin-theme',t)"));
    assert!(PAGE.contains("@media (max-width:600px)"));
}

/// The served size is the guard (`x55_the_served_page_stays_under_72_kib`); this is a backstop on the source.
#[test]
fn stays_under_the_size_limit() {
    assert!(PAGE.len() < 256 * 1024, "{} bytes", PAGE.len());
}

/// The gzipped bytes the binary embeds and the router serves.
const SERVED_GZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html.gz"));

#[test]
fn x55_the_served_page_stays_under_72_kib() {
    assert!(
        SERVED_GZIP.len() <= 72 * 1024,
        "the served page is {} bytes gzipped, over the 72 KiB cap",
        SERVED_GZIP.len()
    );
}

/// Every text that names the served-page cap says 72 KiB. The old cap text is assembled
/// in pieces so this file stays out of the cap-text grep guard itself.
#[test]
fn x141_the_cap_text_names_72_kib() {
    let agents = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../AGENTS.md"))
        .expect("AGENTS.md sits at the repo root");
    assert!(
        agents.contains("caps at 72 KiB"),
        "AGENTS.md does not say the page is capped at 72 KiB"
    );
    let old_cap = concat!("62", " KiB");
    assert!(
        !agents.contains(old_cap),
        "AGENTS.md still names the old cap"
    );
}

/// Rules no page file or test uses stay out of the served css.
#[test]
fn x140_the_page_carries_no_unused_css_rule() {
    for rule in [".sharebar", ".g2{", ".g2,", ".pill.na", ".tsp{"] {
        assert!(!PAGE.contains(rule), "unused css rule {rule}");
    }
}

/// The served page is utf-8: the characters themselves ride in the bytes, not `\u` escapes.
#[test]
fn x140_the_served_page_keeps_utf8_text_unescaped() {
    let mut served = String::new();
    GzDecoder::new(SERVED_GZIP)
        .read_to_string(&mut served)
        .expect("the served bytes are gzip");
    assert!(served.contains("⌘K"), "the command hint reads ⌘K");
    assert!(
        !served.contains("\\u2318"),
        "⌘ is escaped in the served page"
    );
    assert!(
        !served.contains("\\u2026"),
        "… is escaped in the served page"
    );
}

#[test]
fn q4_a_sub_millisecond_router_hop_reads_under_one_ms() {
    assert!(PAGE.contains("r.rt==null?'—':r.rt<1?'&lt;1 ms':r.rt+' ms'"));
}

#[test]
fn t8_fetches_history_only_for_a_range_longer_than_the_live_one() {
    assert!(PAGE.contains("/huddle-router/history?view=buckets&'+rangeQuery()"));
    assert!(PAGE.contains("/huddle-router/history?view=totals&by=model&'+rangeQuery()"));
    assert!(PAGE.contains("function loadHistory(){if(liveRange())return"));
    assert!(PAGE.contains("function refreshHistory(manual){"));
    let timer = PAGE
        .split("function refreshHistory(manual){")
        .nth(1)
        .expect("refreshHistory");
    assert!(timer[..300].contains("loadHistory()"));
}

#[test]
fn t8_labels_claude_cost_as_api_equivalent_and_dates_the_prices() {
    assert!(PAGE.contains("API price"));
    assert!(
        PAGE.contains(
            "Claude plan usage is flat-rate; this is what the same tokens cost on the API"
        )
    );
    assert!(PAGE.contains("prices_retrieved"));
    assert!(PAGE.contains("claude_prices_retrieved"));
}

#[test]
fn t8_names_the_real_file_layout_and_no_agents_folder() {
    assert!(!PAGE.contains("~/.agents"), "~/.agents in the page");
    assert!(!PAGE.contains("events/"), "events/ in the page");
    for path in [
        "~/.config/huddle/providers.toml",
        "~/.config/huddle/harnesses.toml",
        "~/.config/huddle/config.toml",
        "~/.local/share/huddle/bin/",
        "~/.local/share/huddle/ca/huddle-ca.pem",
        "~/.local/state/huddle/huddle.db",
        "~/.local/state/huddle/router.log",
        "~/.local/state/huddle/run/",
        "$XDG_RUNTIME_DIR/huddle/",
        "~/.cache/huddle/",
        "~/.local/state/huddle/settings-ledger.toml",
        "~/.local/state/huddle/jobs/",
    ] {
        assert!(PAGE.contains(path), "missing {path}");
    }
}

#[test]
fn t8_remembers_the_range_and_shows_a_failed_fetch_without_dropping_data() {
    assert!(PAGE.contains("localStorage.setItem('huddle-range'"));
    assert!(PAGE.contains("localStorage.getItem('huddle-range')"));
    assert!(PAGE.contains("Could not load history. Showing the last data."));
}

#[test]
fn t9_fetches_30_day_totals_by_session_and_project_and_a_trend_per_sheet() {
    assert!(PAGE.contains("/huddle-router/history?view="));
    assert!(PAGE.contains("totals&by=session&models=0&'+sessionIds()+rangeQuery()"));
    assert!(PAGE.contains("totals&by=project&'+rangeQuery()"));
    assert!(PAGE.contains("buckets&'+rangeQuery()+'&'+q.k+'='+encodeURIComponent(q.id)"));
    assert!(PAGE.contains("function loadTotals(){if(!wantTotals())return"));
    let timer = PAGE
        .split("function refreshHistory(manual){")
        .nth(1)
        .expect("refreshHistory");
    assert!(timer[..300].contains("loadTotals()"));
    assert_eq!(
        PAGE.matches("fetch(u,{cache:'no-store',signal:c.signal})")
            .count(),
        1,
        "one shared fetch helper"
    );
}

#[test]
fn t9_tables_carry_the_three_30_day_columns() {
    for label in [
        "Requests (${rangeShort()})",
        "Tokens (${rangeShort()})",
        "API price (${rangeShort()})",
    ] {
        assert_eq!(PAGE.matches(label).count(), 1, "{label} defined once");
    }
    assert!(
        PAGE.contains("const SESS_COLS=[") && PAGE.contains("...histCols(s=>hOf(HT.ses,s.id))")
    );
    assert!(PAGE.contains("...histCols(p=>hOfProject(HT.prj,p))"));
}

#[test]
fn t9_session_and_project_sheets_carry_a_history_block() {
    for sheet in [" session(id){", " project(name){"] {
        let start = PAGE.find(sheet).expect("sheet");
        let end =
            (start + PAGE[start..].find("\n request(").unwrap_or(9000).min(9000)).min(PAGE.len());
        assert!(PAGE[start..end].contains("histBlock("), "{sheet}");
    }
    assert!(PAGE.contains("function histBlock("));
    for part in [
        "Models used",
        "Cache hit rate",
        "First seen",
        "Last seen",
        "${rangeText()}",
        "No requests in ${rangeText()}",
    ] {
        assert!(PAGE.contains(part), "history block lacks {part}");
    }
    assert!(PAGE.contains("spark(histSeries("));
}

#[test]
fn t9_shows_loading_and_failed_states_and_reuses_the_cost_label() {
    assert!(PAGE.contains("HT.err"));
    assert!(
        PAGE.matches("Could not load history. Showing the last data.")
            .count()
            >= 1
    );
    assert!(PAGE.contains("const costCell=t=>t.priced!==false?costText(t.cost_usd,true):"));
    assert_eq!(PAGE.matches("const FLAT=").count(), 1);
}

#[test]
fn k11_sidebar_badges_read_as_ratios_with_the_good_part_green() {
    let providers = PAGE
        .lines()
        .find(|l| l.contains("case 'providers':"))
        .expect("providers badge");
    assert!(providers.contains("/${"), "{providers}");
    assert!(providers.contains("class=\"good\""), "{providers}");
    assert!(!providers.contains("badge warn"), "{providers}");
    let harnesses = PAGE
        .lines()
        .find(|l| l.contains("case 'harnesses':"))
        .expect("harnesses badge");
    assert!(harnesses.contains("INST.length"), "{harnesses}");
    assert!(harnesses.contains("class=\"good\""), "{harnesses}");
    assert!(PAGE.contains(".badge .good{color:var(--ok)}"));
    assert!(harnesses.contains("/${INST.length}"), "{harnesses}");
}

#[test]
fn k11_the_providers_table_has_no_installed_column() {
    assert!(!PAGE.contains("label:'Installed'"));
    assert!(!PAGE.contains("<b>Installed</b>"));
    assert!(PAGE.contains("label:'Provider'"));
    assert!(PAGE.contains("label:'Status'"));
}

fn providers_page() -> &'static str {
    let start = PAGE.find("PAGES.providers={").expect("providers page");
    let end = PAGE.find("PAGES.usage={").expect("usage page");
    &PAGE[start..end]
}

#[test]
fn k13_one_providers_page_and_no_plugins_page() {
    assert!(!PAGE.contains("['plugins','"), "nav entry");
    assert!(!PAGE.contains("PAGES.plugins"), "page");
    assert!(PAGE.contains("['providers','Providers']"));
    assert!(
        PAGE.contains("if(h==='plugins')h='providers'"),
        "old links open Providers"
    );
    assert_eq!(PAGE_IDS.len(), 12);
}

#[test]
fn k13_not_set_up_is_neutral_never_red() {
    assert!(PAGE.contains("function provStatus("));
    let start = PAGE.find("function provStatus(").expect("status");
    let body = &PAGE[start..start + 700];
    assert!(body.contains("['off','Not set up']"), "{body}");
    assert!(body.contains("['bad','Needs a fix']"), "{body}");
    assert!(body.contains("['ok','Working']"), "{body}");
    assert!(!PAGE.contains("['bad','Missing']"), "no red Missing pill");
}

#[test]
fn k13_the_next_step_is_the_huddle_setup_command() {
    let page = providers_page();
    assert!(page.contains("label:'Status and next step'"), "column");
    assert!(page.contains("cmd(x.next)"), "command chip");
    assert!(FIXTURE.contains("/huddle:kimi:setup"));
    assert!(page.contains("label:'Time to first token'"));
    assert!(page.contains("label:'Requests'"));
    assert!(page.contains("label:'Errors'"));
    assert!(
        page.contains("row:x=>'provider:'+x.id"),
        "row opens the drawer"
    );
    assert!(PAGE.contains("provider(id){"), "provider drawer");
}

#[test]
fn k13_no_plugin_cc_text_and_no_marketplace_chip() {
    assert!(!PAGE.contains("-plugin-cc"));
    assert!(!PAGE.contains("/plugin marketplace update"));
    assert!(PAGE.contains("Where your model requests go, and what each provider still needs."));
    assert!(
        PAGE.contains("kpis k3"),
        "three tiles fit a three-column grid"
    );
}

#[test]
fn k13_the_providers_badge_reads_set_up_of_five() {
    let line = PAGE
        .lines()
        .find(|l| l.contains("case 'providers':"))
        .expect("providers badge");
    assert!(line.contains("provSetUp()"), "{line}");
    assert!(line.contains("class=\"good\""), "{line}");
    assert!(line.contains("/${"), "{line}");
}

/// The text of the page between two markers.
fn page_between(from: &str, to: &str) -> &'static str {
    let start = PAGE.find(from).unwrap_or_else(|| panic!("{from}"));
    let end = start + PAGE[start..].find(to).unwrap_or_else(|| panic!("{to}"));
    &PAGE[start..end]
}

#[test]
fn k14_filter_counts_redraw_with_each_snapshot() {
    for (page, next, region) in [
        ("PAGES.sessions={", "const AG_COLS", "reg('sess'"),
        ("PAGES.agents={", "PAGES.requests={", "reg('agents'"),
        ("PAGES.worktrees={", "PAGES.jobs={", "reg('wt-f'"),
        ("PAGES.harnesses={", "PAGES.router={", "reg('harn-f'"),
    ] {
        let body = page_between(page, next);
        assert!(body.contains(region), "{page} counts sit in {region}");
    }
}

#[test]
fn k14_memory_footer_only_on_live_pages() {
    assert!(PAGE.contains("const readsMemory=()=>"));
    assert!(PAGE.contains("(readsMemory()?`<div class=\"foot\">"));
    let rule = page_between("const readsMemory=()=>", ";\n");
    for live in ["overview:liveRange()", "sessions:true", "agents:true"] {
        assert!(rule.contains(live), "{live}");
    }
    for disk in [
        "providers",
        "harnesses",
        "router",
        "jobs",
        "projects",
        "worktrees",
        "requests",
    ] {
        assert!(!rule.contains(disk), "{disk} reads disk or settings");
    }
}

#[test]
fn k14_optional_providers_fold_into_one_quiet_row() {
    let items = page_between("function attnItems()", "const unsetProviders");
    assert!(items.contains("x.status[1]==='Needs a fix'"));
    assert!(
        !items.contains("is not set up"),
        "an unset provider is no item"
    );
    let list = page_between("function attnList()", "const provOf=");
    assert!(list.contains("not set up (optional)"));
    assert!(list.contains("href=\"#providers\""));
    assert!(list.contains("Nothing needs you."));
    let quiet = list.find("const quiet=").expect("quiet row");
    let rows = list.find("const rows=").expect("real rows");
    assert!(rows < quiet && list.rfind("+quiet").is_some_and(|i| i > quiet));
}

/// Relative luminance of `#rrggbb` per WCAG 2.
fn luminance(hex: &str) -> f64 {
    let channel = |i: usize| {
        let c = f64::from(u8::from_str_radix(&hex[1 + 2 * i..3 + 2 * i], 16).expect("hex")) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(0) + 0.7152 * channel(1) + 0.0722 * channel(2)
}

fn contrast(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The value of a custom property in the light `:root` block.
fn light_token(name: &str) -> &'static str {
    let root = page_between(":root{", "}");
    let at = root
        .find(&format!("{name}:"))
        .unwrap_or_else(|| panic!("{name}"))
        + name.len()
        + 1;
    &root[at..at + 7]
}

#[test]
fn k14_light_theme_faint_and_accent_meet_4_5_to_1() {
    let (page, card) = (light_token("--page"), light_token("--surface"));
    let faint = light_token("--faint");
    assert!(contrast(faint, page) >= 4.5, "faint on the page");
    assert!(contrast(faint, card) >= 4.5, "faint on a card");
    let accent = light_token("--accent");
    assert!(
        contrast(accent, light_token("--accent-bg")) >= 4.5,
        "accent on its tint"
    );
    assert!(contrast(accent, card) >= 4.5, "accent on a card");
}

#[test]
fn k15_sortable_headers_are_buttons_with_aria_sort() {
    assert!(PAGE.contains("<button type=\"button\" class=\"sortbtn\" data-sort="));
    assert!(PAGE.contains("aria-sort=\"${on?(st.d>0?'ascending':'descending'):'none'}\""));
    assert!(!PAGE.contains("<th class=\"${c.num?'num ':''}${c.c?'c ':''}${c.sm?'hide-sm ':''}${c.v?'sortable':''}\"${c.v?` data-sort"));
}

#[test]
fn k15_rows_open_with_enter_and_the_drawer_traps_and_returns_focus() {
    assert!(PAGE.contains("` tabindex=\"0\" data-open=\"${esc(o)}\"`"));
    assert!(PAGE.contains("e.target.matches('tr[data-open]')"));
    assert!(PAGE.contains("e.key==='Enter'||e.key===' '"));
    assert!(PAGE.contains("role=\"dialog\" aria-modal=\"true\""));
    assert!(
        PAGE.contains("$('#drawer').focus("),
        "focus moves into the drawer"
    );
    assert!(
        PAGE.contains("function trapTab("),
        "Tab stays in the drawer"
    );
    assert!(
        PAGE.contains("if(back)back.focus("),
        "focus returns to the row"
    );
    assert!(PAGE.contains("if(e.key==='Escape'){if(DR)closeDrawer()"));
}

#[test]
fn k15_redraw_skips_unchanged_regions() {
    let refresh = page_between("function refresh(){", "\nconst head=");
    assert!(refresh.contains("patch(el,fn())"), "{refresh}");
    assert!(!refresh.contains("setHtml(el,fn())"), "{refresh}");
    assert!(PAGE.contains("if(LASTHTML.get(el)===html)return false;"));
    assert!(
        PAGE.contains("n.focus({preventScroll:true})"),
        "focus comes back"
    );
    assert!(PAGE.contains("setSelectionRange("), "selection comes back");
}

#[test]
fn k15_one_name_for_time_to_first_token() {
    assert!(!PAGE.contains("TTFT"), "no TTFT in the page");
    assert!(!PAGE.contains(">First token"), "one name for one idea");
    assert!(
        PAGE.contains("label:'1st token',t:'Time to first token'"),
        "the header carries the tooltip and the phone stack a plain name"
    );
    let harnesses = page_between("PAGES.harnesses=", "const wirePill");
    for word in ["Access</b>", "Report</b>"] {
        assert!(harnesses.contains(word), "legend for {word}");
    }
    assert!(!PAGE.contains("decrypts"), "plain words on the Router page");
    assert!(PAGE.contains("checks the traffic to Anthropic"));
}

#[test]
fn k15_no_inline_styles_left() {
    assert_eq!(PAGE.matches("style=\"").count(), 0);
    assert!(PAGE.contains("n.style.cssText=n.dataset.css"));
}

#[test]
fn k15_phone_command_chips_wrap() {
    let phone = page_between(
        "@media (max-width:600px){",
        "@media (prefers-reduced-motion",
    );
    assert!(phone.contains(".cmd{white-space:normal"), "{phone}");
}

#[test]
fn k18_a_failing_path_is_the_first_needs_you_item() {
    let state: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    assert_eq!(state["router"]["path"]["state"], "failing");
    let items = page_between("function attnItems(){", "const unsetProviders");
    let anthropic = items.find("Anthropic is not answering").expect("the item");
    let first_other = items.find("SESS.filter").expect("session items");
    assert!(anthropic < first_other, "the failing path leads the list");
    assert!(items.contains("requests failed)"));
    assert!(items.contains("cmd('huddle router log')"));
    assert!(PAGE.contains("Anthropic recovered at "));
    assert!(
        PAGE.contains("30*MIN"),
        "the recovery line lasts 30 minutes"
    );
}

#[test]
fn k18_the_router_page_lists_recent_events() {
    let state: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    assert!(
        state["router"]["events"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    );
    let router = page_between("PAGES.router={", "/* ---------- drawers");
    assert!(router.contains("secH('Recent events'"));
    assert!(router.contains("No events since the router started."));
    assert!(router.contains("RT.events"));
}

#[test]
fn k18_command_chips_break_only_after_a_colon() {
    let cmd = page_between("const cmd=c=>", "\n");
    assert!(cmd.contains("<wbr>"), "{cmd}");
    let phone = page_between(
        "@media (max-width:600px){",
        "@media (prefers-reduced-motion",
    );
    let chip = phone
        .lines()
        .find(|l| l.contains(".cmd{"))
        .expect("phone chip rule");
    assert!(!chip.contains("anywhere"), "{chip}");
    assert!(chip.contains("overflow-wrap:normal"), "{chip}");
    assert!(
        phone.contains(".stword{"),
        "the Status cell has a short phone form"
    );
}

#[test]
fn b4_phone_tables_stack_their_cells() {
    let phone = page_between(
        "@media (max-width:600px){",
        "@media (prefers-reduced-motion",
    );
    for rule in [
        "table.fold,table.fold tbody,table.fold tr,table.fold td{display:block",
        "table.fold thead{display:none}",
        "table.fold td[data-label]::before{content:attr(data-label)",
        "table.fold tr td.hide-sm{display:none}",
    ] {
        assert!(phone.contains(rule), "missing phone rule {rule}\n{phone}");
    }
    let table = page_between("function table(", "\n\n");
    assert!(
        table.contains("data-label=\"${esc(c.lab||c.label)}\""),
        "{table}"
    );
    assert!(
        table.contains("opt.stack&&!pri?' class=\"fold\"':''"),
        "{table}"
    );
    let harn = page_between("PAGES.harnesses=", "const wirePill");
    assert!(harn.contains("stack:1"), "the Harnesses table stacks");
    let overview = page_between("PAGES.overview=", "PAGES.requests");
    assert!(overview.contains("stack:1"), "the Overview table stacks");
}

const PARTS: [&str; 18] = [
    include_str!("../src/dashboard/style.css"),
    include_str!("../src/dashboard/index.html"),
    include_str!("../src/dashboard/core.js"),
    include_str!("../src/dashboard/pages/needs-you.js"),
    include_str!("../src/dashboard/pages/overview.js"),
    include_str!("../src/dashboard/pages/sessions.js"),
    include_str!("../src/dashboard/pages/agents.js"),
    include_str!("../src/dashboard/pages/requests.js"),
    include_str!("../src/dashboard/pages/errors.js"),
    include_str!("../src/dashboard/pages/providers.js"),
    include_str!("../src/dashboard/pages/usage.js"),
    include_str!("../src/dashboard/pages/projects.js"),
    include_str!("../src/dashboard/pages/worktrees.js"),
    include_str!("../src/dashboard/pages/jobs.js"),
    include_str!("../src/dashboard/pages/harnesses.js"),
    include_str!("../src/dashboard/pages/router.js"),
    include_str!("../src/dashboard/drawers.js"),
    include_str!("../src/dashboard/boot.js"),
];

#[test]
fn d0_the_served_page_is_the_joined_parts() {
    let mut at = 0;
    for (i, part) in PARTS.iter().enumerate() {
        assert_eq!(PAGE.matches(part).count(), 1, "part {i} appears once");
        let found = PAGE[at..].find(part);
        assert!(found.is_some(), "part {i} comes after the one before it");
        at += found.unwrap_or(0) + part.len();
    }
    let old = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/dashboard.html");
    assert!(!old.exists(), "no leftover dashboard.html");
}

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("fixture parses")
}

fn badge_line(page: &str) -> &'static str {
    PAGE.lines()
        .find(|l| l.contains(&format!("case '{page}':")))
        .unwrap_or_else(|| panic!("{page} badge"))
}

#[test]
fn d6_live_and_history_split_tokens_the_same() {
    assert!(PAGE.contains("const tokSplit="), "one token helper");
    for site in [
        "function buildRequests",
        "function buildModels",
        "function histRows",
    ] {
        let start = PAGE.find(site).unwrap_or_else(|| panic!("{site}"));
        let body = &PAGE[start..PAGE.len().min(start + 2500)];
        assert!(
            body.contains("tokSplit("),
            "{site} must split tokens with tokSplit"
        );
    }
    assert!(
        !PAGE.contains("tin:n0(x.tokens_in)+n0(x.cache_read)+n0(x.cache_write)"),
        "tokens_in already holds the cache tokens"
    );
    assert!(!PAGE.contains("fresh:n0(x.tokens_in)"));
    let state = fixture();
    let rows = state["recent"]
        .as_array()
        .expect("recent")
        .iter()
        .chain(state["models"].as_array().expect("models"));
    for row in rows {
        let total = row["tokens_in"].as_u64().unwrap_or(0);
        let cached =
            row["cache_read"].as_u64().unwrap_or(0) + row["cache_write"].as_u64().unwrap_or(0);
        assert!(
            total >= cached,
            "tokens_in holds the cache tokens in the router's real shape: {row}"
        );
    }
}

#[test]
fn d6_rates_are_per_second() {
    assert!(PAGE.contains("const rate="), "one rate formatter");
    assert!(
        PAGE.contains("SNAP.per_second"),
        "the page reads the router's per_second"
    );
    let requests = badge_line("requests");
    assert!(requests.contains("rateNow()"), "{requests}");
    assert!(requests.contains("/s"), "{requests}");
    assert!(!requests.contains("/m<"), "{requests}");
    assert!(!PAGE.contains("small:'/min'"));
    assert!(!PAGE.contains("per minute"));
    let state = fixture();
    assert_eq!(
        state["per_second"].as_array().expect("per_second").len(),
        60
    );
}

#[test]
fn d6_agent_rows_count_their_requests() {
    assert!(
        PAGE.contains("r.s.id+':'+a.id===r.agentId"),
        "match the router's <session>:<agent> id"
    );
    let state = fixture();
    let sessions = state["sessions"].as_array().expect("sessions");
    for row in state["recent"].as_array().expect("recent") {
        let Some(agent) = row["agent"].as_str() else {
            continue;
        };
        let matched = sessions.iter().any(|s| {
            s["agents"].as_array().is_some_and(|agents| {
                agents.iter().any(|a| {
                    format!(
                        "{}:{}",
                        s["id"].as_str().unwrap_or(""),
                        a["id"].as_str().unwrap_or("")
                    ) == agent
                })
            })
        });
        assert!(matched, "recent agent {agent} is <session>:<agent id>");
    }
}

#[test]
fn d6_each_badge_counts_its_page() {
    for page in [
        "sessions",
        "agents",
        "requests",
        "providers",
        "projects",
        "worktrees",
        "jobs",
        "harnesses",
    ] {
        assert!(
            badge_line(page).contains("bdg("),
            "{page} badge goes through the titled helper"
        );
    }
    assert!(
        PAGE.contains("title=\"${title}\""),
        "the helper writes the title"
    );
    assert!(badge_line("sessions").contains("openSessions().length"));
    assert!(badge_line("agents").contains("AGENTS.length"));
    assert!(!badge_line("agents").contains("type!=='main'"));
    assert!(badge_line("jobs").contains("JOBS.length"));
    assert!(
        badge_line("requests").contains("failed_15m"),
        "the failure count sits on Requests"
    );
    assert!(
        !PAGE.contains("case 'errors':") && !PAGE.contains("case 'models':"),
        "the Errors and Models badge cases are gone"
    );
}

#[test]
fn d2_one_range_control_in_the_top_bar() {
    let start = PAGE.find("<header class=\"topbar\">").expect("top bar");
    let bar = &PAGE[start..start + PAGE[start..].find("</header>").expect("end")];
    assert!(
        bar.contains("id=\"rangebar\""),
        "the range control sits in the top bar"
    );
    assert_eq!(PAGE.matches("id=\"rangebar\"").count(), 1);
    assert!(
        !PAGE.contains("rangeSeg("),
        "no page carries its own range switch"
    );
    assert!(
        !PAGE.contains("data-hf=\"range\""),
        "the request search has none either"
    );
    assert!(!PAGE.contains("HS.range"));
    for label in [
        "15 min", "1 hour", "24 hours", "7 days", "30 days", "90 days",
    ] {
        assert!(PAGE.contains(label), "preset {label}");
    }
    assert!(
        PAGE.contains("Absolute time range"),
        "the panel holds From and To"
    );
    for subtitle in ["'last 7 days'", "' to '"] {
        assert!(PAGE.contains(subtitle), "the subtitle reads {subtitle}");
    }
    assert!(PAGE.contains("localStorage.setItem('huddle-range-custom'"));
    assert!(PAGE.contains("function rangeQuery(){"));
    for page in ["overview", "usage"] {
        let at = PAGE.find(&format!("PAGES.{page}={{")).expect("page");
        assert!(
            PAGE[at..at + 700].contains("rangeText()"),
            "{page} names the range"
        );
    }
}

#[test]
fn d2_custom_picker_stops_at_kept_history() {
    assert!(PAGE.contains("/huddle-router/history?view=meta"));
    assert!(PAGE.contains("HIST.keep"));
    assert!(
        PAGE.contains("dtField('from'") && PAGE.contains("dtField('to'"),
        "from and to"
    );
    assert!(
        PAGE.contains("lo=startOfDay(earliest())"),
        "days before the kept history are off"
    );
    assert!(PAGE.contains("hi=Date.now()"), "days after now are off");
    assert!(PAGE.contains("clamped_from_ms"));
    assert!(
        PAGE.contains("RANGE_MIN[k]/1440>HIST.keep?' disabled'"),
        "presets past the kept history are off"
    );
}

const PROVIDERS_JS: &str = include_str!("../src/dashboard/pages/providers.js");

#[test]
fn d8_status_follows_live_traffic() {
    let core = include_str!("../src/dashboard/core.js");
    let start = core.find("function provStatus(").expect("status");
    let body = &core[start..start + 1100];
    for word in [
        "['bad','Out of quota']",
        "['bad','Failing']",
        "['bad','Needs a fix']",
        "['ok','Working']",
        "['off','Not set up']",
    ] {
        assert!(body.contains(word), "{word}: {body}");
    }
    assert!(core.contains("const FAIL_RATE=0.2"), "20 % threshold");
    assert!(body.contains("x.err/x.n>FAIL_RATE"), "{body}");
    assert!(
        !PROVIDERS_JS.contains("'Built in'"),
        "Anthropic gets a live status"
    );
    assert!(
        body.contains("x.n||x.laneOn") || body.contains("x.laneOn||x.n"),
        "traffic or an enabled lane without a key needs a fix: {body}"
    );
    let order = PROVIDERS_JS.find("const ordered=").expect("order");
    assert!(
        PROVIDERS_JS[order..].contains("x.id==='anthropic'"),
        "Anthropic first"
    );
}

#[test]
fn d8_quota_and_reset_show_per_provider() {
    for read in [
        "SNAP.providers",
        ".quota",
        ".windows",
        ".used_pct",
        ".resets_ms",
        ".balance",
        ".amount",
        ".currency",
        ".unverified",
        "quota unknown",
        "resets ",
        "kind==='none'",
        "label:'Plan or balance'",
    ] {
        let page_and_shared = format!("{PROVIDERS_JS}{}", include_str!("../src/dashboard/core.js"));
        assert!(page_and_shared.contains(read), "{read}");
    }
    assert!(
        PROVIDERS_JS.contains("quota used up, resets"),
        "429 quota reads as a reset"
    );
    for column in [
        "label:'Provider'",
        "label:'Requests'",
        "label:'Errors'",
        "label:'Time to first token'",
        "label:'Tokens'",
        "label:'API price'",
        "label:'Status and next step'",
        "servedCell(x)",
    ] {
        assert!(PROVIDERS_JS.contains(column), "{column}");
    }
    for kpi in ["k:'Set up'", "k:'Requests'", "k:'Errors'"] {
        assert!(PROVIDERS_JS.contains(kpi), "{kpi}");
    }
    assert!(
        PROVIDERS_JS.contains("by=lane"),
        "history totals by provider"
    );
    let state = fixture();
    let quota = &state["providers"]["zai"]["quota"];
    assert!(quota["windows"][0]["resets_ms"].is_number());
}

#[test]
fn d8_a_failing_provider_is_never_greyed() {
    assert!(
        PROVIDERS_JS.contains("x.status[0]==='off'&&!x.n"),
        "only a quiet, unset provider folds into the grey rest"
    );
    assert!(
        !PROVIDERS_JS.contains("live.filter(x=>x.status[0]!=='off')"),
        "status alone no longer decides greying"
    );
    assert!(
        PROVIDERS_JS.contains("quota used up"),
        "429 quota is a cause, not a rate limit"
    );
    assert!(PROVIDERS_JS.contains("causes("), "errors group by cause");
}

const SESSIONS_JS: &str = include_str!("../src/dashboard/pages/sessions.js");
const AGENTS_JS: &str = include_str!("../src/dashboard/pages/agents.js");
const DRAWERS_JS: &str = include_str!("../src/dashboard/drawers.js");
const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const PROJECTS_JS: &str = include_str!("../src/dashboard/pages/projects.js");
const WORKTREES_JS: &str = include_str!("../src/dashboard/pages/worktrees.js");
const JOBS_JS: &str = include_str!("../src/dashboard/pages/jobs.js");

#[test]
fn d9_sessions_use_the_new_states() {
    for label in [
        "Needs you",
        "Working",
        "Background",
        "Your turn",
        "Done",
        "Idle",
    ] {
        assert!(SESSIONS_JS.contains(label), "Sessions names {label}");
    }
    for key in [
        "needs_you",
        "working",
        "background",
        "your_turn",
        "done",
        "idle",
    ] {
        assert!(
            SESSIONS_JS.contains(&format!("['{key}',")),
            "a filter chip for {key}"
        );
    }
    assert!(!SESSIONS_JS.contains("'Waiting'"), "no Waiting chip");
    assert!(
        SESSIONS_JS.contains("re-reads"),
        "a cold cache says what the next message re-reads"
    );
    let state = fixture();
    let states: Vec<&str> = state["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .filter_map(|s| s["state"].as_str())
        .collect();
    for want in [
        "needs_you",
        "working",
        "background",
        "your_turn",
        "done",
        "idle",
    ] {
        assert!(states.contains(&want), "the fixture has a {want} session");
    }
}

#[test]
fn t2_sessions_list_follows_the_range() {
    assert!(
        SESSIONS_JS.contains("const sessShown="),
        "one helper decides which sessions the range lists"
    );
    assert!(
        SESSIONS_JS.contains("ACTIVE_STATES.includes(skey(s))"),
        "a live session (needs you, working, background) stays listed"
    );
    assert!(
        SESSIONS_JS.contains("hOf(HT.ses,s.id).n>0"),
        "a session with a request inside the range stays listed"
    );
    assert!(
        SESSIONS_JS.contains("!HT.ses||HT.err?SESS:"),
        "before the totals load, or when they fail, every session is listed"
    );
    assert!(
        SESSIONS_JS.contains("lapply(st,sessShown(),SGET)"),
        "the table lists the shown sessions, the chips applied"
    );
    assert!(
        !SESSIONS_JS.contains("const rows=SESS.filter"),
        "the table does not list every session"
    );
    let badge = badge_line("sessions");
    assert!(
        badge.contains("openSessions().length"),
        "the sidebar badge counts open sessions, on every page"
    );
    assert!(
        !badge.contains("rangeText()"),
        "the badge says what is open now; the page's own title names the range"
    );
    assert!(
        !badge.contains("last 24 hours"),
        "the badge does not hard-code 24 hours"
    );
    assert!(
        SESSIONS_JS.contains("why:`No sessions in ${rangeText()}.`"),
        "an empty range shows the page's own reason"
    );
}

#[test]
fn d9_no_column_clips_at_1440() {
    let at = SESSIONS_JS.find("const SESS_TBL_COLS=[").expect("columns");
    let cols = &SESSIONS_JS[at..at + SESSIONS_JS[at..].find("];").expect("end")];
    let keys: Vec<&str> = cols
        .split("{k:'")
        .skip(1)
        .filter_map(|c| c.split('\'').next())
        .collect();
    assert!(keys.len() + 2 <= 9, "at most nine columns: {keys:?}");
    for (k, p) in [("state", "p:1"), ("title", "p:2"), ("last", "p:3")] {
        let line = cols
            .lines()
            .find(|l| l.contains(&format!("{{k:'{k}'")))
            .expect(k);
        assert!(line.contains(p), "{k} is a phone priority column");
        assert!(!line.contains(",sm:1"), "{k} needs no hide-sm mark");
    }
    for k in ["model", "ctx", "cache", "errors"] {
        let line = cols
            .lines()
            .find(|l| l.contains(&format!("{{k:'{k}'")))
            .expect(k);
        assert!(!line.contains(",sm:1"), "{k} hides by the priority rule");
    }
    for c in ["HC[0]", "Object.create(HC[2]"] {
        assert!(cols.contains(c), "{c}: requests and tokens drop on a phone");
    }
    assert!(!cols.contains("Subagents"), "no wide subagent column");
}

#[test]
fn d9_agents_list_subagents_and_background() {
    for label in [
        "Main",
        "Subagent",
        "Background",
        "Ran for",
        "Requests",
        "Tokens",
    ] {
        assert!(AGENTS_JS.contains(label), "Agents names {label}");
    }
    assert!(
        AGENTS_JS.contains("30*MIN"),
        "a row quiet for 30 minutes reads Idle"
    );
    assert!(CORE_JS.contains("o.bg="), "background tasks become rows");
    assert!(
        CORE_JS.contains("s.agents.concat(s.bg)"),
        "the page lists them"
    );
    let background = fixture()["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .any(|s| s["open_tasks"].as_u64().unwrap_or(0) > 0);
    assert!(background, "the fixture has a session with open tasks");
}

#[test]
fn d9_session_drawer_retries_history_and_shows_reasons() {
    assert!(
        CORE_JS.contains("data-retry"),
        "a failed history load can retry"
    );
    assert!(CORE_JS.contains("[data-retry]"));
    assert!(
        DRAWERS_JS.contains("histBlock('session:'"),
        "history in the global range"
    );
    assert!(
        DRAWERS_JS.contains("'reason'"),
        "recent requests carry the reason"
    );
    assert!(
        DRAWERS_JS.contains("s.agents.concat(s.bg)"),
        "agents and background tasks with counts"
    );
}

const USAGE_JS: &str = include_str!("../src/dashboard/pages/usage.js");

#[test]
fn d11_models_show_api_price_and_unpriced() {
    for column in [
        "label:'Provider'",
        "label:'Error rate'",
        "label:'Time to first token'",
        "label:'Speed'",
        "label:'Tokens'",
        "label:'Cache hit'",
        "label:'API price'",
        "label:'Cost per 1M total tokens'",
        "label:'Sessions'",
        "label:'Last used'",
    ] {
        assert!(USAGE_JS.contains(column), "{column}");
    }
    assert!(
        USAGE_JS.contains("noPrice") && CORE_JS.contains(">no price<"),
        "an unpriced model says so"
    );
    assert!(
        USAGE_JS.contains("priced"),
        "reads the router's priced flag"
    );
    assert!(
        USAGE_JS.contains("by=model"),
        "cost comes from history totals"
    );
    assert!(
        !USAGE_JS.contains("Est. cost") && !USAGE_JS.contains("rangeCols("),
        "no estimated-cost column left over"
    );
    assert!(
        USAGE_JS.contains("tokSplit") || USAGE_JS.contains("x.fresh"),
        "token split"
    );
}

#[test]
fn d11_usage_shows_every_providers_plan() {
    let page = USAGE_JS;
    assert!(page.contains("Plans and quota"), "section title");
    assert!(page.contains("provQuota("), "reads providers[id].quota");
    assert!(
        page.contains("quotaBody("),
        "same plan and balance text as Providers"
    );
    assert!(page.contains("PL.rows"), "every provider the plugin lists");
    assert!(page.contains("'anthropic'"), "Claude is a row too");
    assert!(page.contains("Not set up"), "an unset provider says so");
    assert!(!page.contains("PLAN.h5"), "the Claude-only box is gone");
    for helper in [
        "function quotaBody(",
        "function provQuota",
        "const provQuota",
    ] {
        assert!(
            !PROVIDERS_JS.contains(helper),
            "{helper} lives in core.js, shared with Usage"
        );
    }
    let core = include_str!("../src/dashboard/core.js");
    assert!(core.contains("function quotaBody(") && core.contains("const provQuota="));
}

#[test]
fn d11_cost_per_day_by_provider() {
    assert!(USAGE_JS.contains("by=day"), "history totals by day");
    assert!(USAGE_JS.contains("Cost per day"), "section title");
    assert!(
        USAGE_JS.contains("laneOfModel("),
        "each model's cost goes to its provider"
    );
    assert!(
        USAGE_JS.contains("class=\"daycol"),
        "one stacked column per day"
    );
    assert!(USAGE_JS.contains("API price"), "labelled as the API price");
    assert!(
        USAGE_JS.contains("cache_saved_usd"),
        "cache savings in dollars"
    );
    assert!(
        USAGE_JS.contains("Saved by the cache"),
        "cache savings card"
    );
}

#[test]
fn d11_matrix_follows_the_range() {
    assert!(USAGE_JS.contains("by=project"), "history totals by repo");
    assert!(
        USAGE_JS.contains("rangeQuery()"),
        "the global range drives it"
    );
    assert!(
        !USAGE_JS.contains("last 15 min, total tokens"),
        "the subtitle names the picked range"
    );
    assert!(
        !include_str!("../src/dashboard/pages/projects.js").contains("function matrix("),
        "the matrix lives on Usage"
    );
    assert!(
        USAGE_JS.contains("function matrix("),
        "Usage owns the matrix"
    );
}

const REQUESTS_JS: &str = include_str!("../src/dashboard/pages/requests.js");
const ERRORS_JS: &str = include_str!("../src/dashboard/pages/errors.js");

#[test]
fn d10_failures_show_their_reason() {
    for word in [
        "function reasonChip(",
        "quota used up",
        "overloaded",
        "429",
        "529",
        "label:'Provider'",
        "label:'Router'",
        "r.up",
        "r.agentId",
        "label:'API price'",
    ] {
        assert!(REQUESTS_JS.contains(word), "{word}");
    }
    assert!(
        REQUESTS_JS.contains("loadReqCost("),
        "live rows take their price from the 15 minute history"
    );
    assert!(
        REQUESTS_JS.contains("rangeQuery()"),
        "history follows the global range"
    );
}

#[test]
fn d10_errors_group_by_provider_and_reason() {
    for word in [
        "function errGroups(",
        "r.lane+'|'+",
        "label:'Provider'",
        "label:'Count'",
        "label:'First seen'",
        "label:'Last seen'",
        "label:'Sessions hit (newest 500)'",
        "label:'Fix'",
        "quota used up, resets",
        "resetAt(",
        "quotaState(",
        "Error rate per provider",
        "<details",
        "What each cause means",
        "status=error",
        "function errSeries(",
        "loadErrors",
    ] {
        assert!(ERRORS_JS.contains(word), "{word}");
    }
    assert!(
        !ERRORS_JS.contains("g.def[3]"),
        "no per-status table with a counts-as-error column"
    );
}

#[test]
fn x9_error_rows_leave_out_cancelled() {
    assert!(
        ERRORS_JS.contains("status=error"),
        "the errors page takes its rows from the server's error rule"
    );
    assert!(
        !ERRORS_JS.contains("r.status!==200"),
        "the page never recounts a cancelled request as an error"
    );
    assert!(
        !PAGE.contains("failed and cancelled requests"),
        "the badge does not word cancelled as failed"
    );
}

#[test]
fn d7_the_overview_opens_with_the_four_rows() {
    let overview = page_between("PAGES.overview={", "after:()=>{bindChart()");
    let header = overview.find("head('Overview'").expect("header");
    let rows = overview.find("reg('qrows'").expect("four rows");
    let needs = overview.find("secH('Needs you'").expect("needs you");
    let chart = overview.find("secH('Traffic'").expect("traffic");
    let provs = overview.find("secH('Providers'").expect("providers");
    let sess = overview.find("secH('Top sessions'").expect("top sessions");
    assert!(header < rows && rows < needs && needs < chart && chart < provs);
    assert!(chart < sess, "the working sessions close the page");
    let css = include_str!("../src/dashboard/style.css");
    assert!(
        css.contains("a.attn-row{"),
        "the rows reuse the attn-row layout"
    );
}

#[test]
fn d7_needs_you_shows_five_then_show_all() {
    let list = page_between("function attnList()", "const provOf=");
    assert!(list.contains(".slice(0,5)"), "at most five items");
    assert!(list.contains("Show all"), "a Show all link");
    assert!(list.contains("#needs-you"), "it opens the Needs you page");
    let overview = page_between("PAGES.overview={", "after:()=>{bindChart()");
    assert!(
        overview.contains("['needs-you','Show all']"),
        "the header link too"
    );
}

#[test]
fn d7_needs_you_page_groups_items() {
    assert!(PAGE.contains("PAGES['needs-you']={"), "the page");
    assert!(PAGE.contains("['needs-you','Needs you']"), "the nav entry");
    let nav = page_between("const NAV=[", "const bdg=");
    let now = nav.find("'Now'").expect("now");
    let traffic = nav.find("'Traffic'").expect("traffic");
    assert!(
        nav.find("['needs-you','Needs you']")
            .is_some_and(|i| i > now && i < traffic)
    );
    assert!(PAGE.contains("case 'needs-you':"), "the badge");
    let page = page_between("PAGES['needs-you']={", "\n\n");
    for group in [
        "Questions",
        "Providers",
        "Router",
        "Jobs to review",
        "Setup checks",
        "Context",
    ] {
        assert!(PAGE.contains(&format!("'{group}'")), "group {group}");
    }
    assert!(page.contains("NEED_GROUPS"), "items group by kind");
    let items = page_between("function attnItems(){", "const unsetProviders");
    for part in ["since:", "why:", "act:"] {
        assert!(items.contains(part), "each item carries {part}");
    }
}

#[test]
fn d7_turn_ended_sessions_are_not_needs_you() {
    let state = fixture();
    let states: Vec<&str> = state["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .filter_map(|s| s["state"].as_str())
        .collect();
    assert!(states.contains(&"your_turn") && states.contains(&"needs_you"));
    let items = page_between("function attnItems(){", "const unsetProviders");
    assert!(items.contains("s.state==='needs_you'"));
    assert!(
        items.contains("g:'yourturn'"),
        "a turn that ended is its own Your turn item, not a question"
    );
    assert!(!items.contains("sstate("), "the folded state is not used");
    assert!(!items.contains("429"), "rate limits are not asks");
    assert!(!items.contains("stale"), "stale worktrees are not asks");
    assert!(items.contains("ctx>=90"), "context over 90 percent");
    assert!(items.contains("'working'") && items.contains("'background'"));
}

#[test]
fn d7_overview_providers_use_the_providers_page_status() {
    let core = include_str!("../src/dashboard/core.js");
    assert!(
        core.contains("function provStatus("),
        "one shared helper in core.js"
    );
    let providers = include_str!("../src/dashboard/pages/providers.js");
    assert!(
        !providers.contains("function provStatus("),
        "the Providers page uses it"
    );
    let overview = include_str!("../src/dashboard/pages/overview.js");
    assert!(
        overview.contains("provStatus("),
        "the mini panel calls the helper"
    );
    assert!(!PAGE.contains("Built in"), "Anthropic gets a live status");
    assert!(
        core.contains("RT.path.state==='failing'"),
        "a failing Anthropic path reads Failing"
    );
}

/// Runs the Overview's four-question block (`const OV=` up to `const CH=`) in bun, with the page
/// globals the block reads passed in. `make(s)` returns `{rows, OV, load, s}`; `s.fetched` records
/// every URL `loadOvCost` asks for, and `s.responses` maps a URL to its stub answer.
fn run_ov_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let block = serde_json::to_string(&page_between("const OV=", "const CH=")).expect("block");
    let rate = CORE_JS
        .lines()
        .find(|l| l.contains("const rate="))
        .expect("rate helper");
    let rate_now = CORE_JS
        .lines()
        .find(|l| l.contains("const rateNow="))
        .expect("rateNow helper");
    let script = format!(
        "const BLOCK={block};\n\
         const num=v=>typeof v==='number'&&isFinite(v)?v:null;\n\
         const arr=v=>Array.isArray(v)?v:[];\n\
         const n0=v=>num(v)||0;\n\
         const sum=a=>a.reduce((x,y)=>x+y,0);\n\
         const fmt=n=>num(n)==null?'—':n>=1e6?(n/1e6).toFixed(n>=1e7?0:1)+'M':n>=1e3?(n/1e3).toFixed(n>=1e4?0:1)+'k':String(Math.round(n));\n\
         const usd=v=>num(v)==null?'—':'$'+(v>0&&v<0.01?v.toFixed(4):v.toFixed(2));\n\
         const esc=s=>String(s==null?'':s).replace(/[&<>\"']/g,c=>({{'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}}[c]));\n\
         const errT=t=>{{if(!t.n)return '0.0%';const p=t.err/t.n*100;return (p>0&&p<0.1?p.toFixed(2):p.toFixed(1))+'%'}};\n\
         const skey=s=>['needs_you','working','background','your_turn','done','idle'].includes(s.state)?s.state:'idle';\n\
         const ic=n=>`<svg class=\"i i-${{n}}\"></svg>`;\n\
         let PS=[];\n\
         {rate}\n\
         {rate_now}\n\
         function make(s){{\n\
          PS=s.PS||[];\n\
          s.fetched=[];\n\
          const made=new Function('needsCount','attnItems','provRows','planCards','errPctText','skey','openSessions',\n\
           'LOST','SESS','AGENTS','REQS','HIST','liveRange','rangeText','NOW','page',\n\
           'sum','n0','arr','fmt','usd','esc','ic','HQ','hget','refresh','rfFresh','startOfDay','tzQuery','rateNow','rate','PS',\n\
           BLOCK+';return {{rows:ovRows,OV:OV,load:loadOvCost}}')(\n\
            s.needsCount||(()=>(s.attnItems?s.attnItems().length:0)),s.attnItems||(()=>[]),\n\
            s.provRows||(()=>[]),s.planCards||(()=>[]),errT,skey,\n\
            s.openSessions||(()=>(s.SESS||[]).filter(x=>['needs_you','working','background','your_turn'].includes(x.state))),\n\
            !!s.LOST,s.SESS||[],s.AGENTS||[],s.REQS||[],s.HIST||{{}},()=>!!s.live,\n\
            ()=>s.range||'the last 7 days',s.NOW||1794614400000,s.page||'overview',\n\
            sum,n0,arr,fmt,usd,esc,ic,\n\
            '/huddle-router/history?view=',\n\
            u=>{{s.fetched.push(u);const r=s.responses&&s.responses[u];return r!=null?Promise.resolve(r):Promise.reject(new Error('no stub for '+u))}},\n\
            ()=>{{}},()=>false,t=>s.NOW||1794614400000,()=>'tz_offset_min=120',rateNow,rate,s.PS||[]);\n\
          return {{rows:made.rows,OV:made.OV,load:made.load,s:s}};\n\
         }}\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn x71_the_four_rows_answer_in_order() {
    let block = page_between("const OV=", "const CH=");
    assert!(
        block.contains("function ovRows("),
        "one renderer for the rows"
    );
    let v = run_ov_script(
        "const m=make({attnItems:()=>[\n\
          {tag:'Anthropic',t:'Anthropic is not answering',k:'bad'},\n\
          {tag:'Jobs',t:'1 job waits for review',k:'warn'}],\n\
         provRows:()=>[{status:['ok','Working']},{status:['bad','Failing']}],\n\
         planCards:()=>[{k:'Claude plan',p:23,r:'in 3 h'}],\n\
         SESS:[{state:'working'},{state:'background'},{state:'your_turn'},{state:'idle'}],\n\
         AGENTS:[{type:'main',state:'running'},{type:'sub',state:'running'},{type:'sub',state:'running'},{type:'sub',state:'done'}],\n\
         REQS:[{status:200},{status:null},{status:null}],live:true});\n\
         m.OV.lane={totals:[{key:'zai',n:120,err:3},{key:'anthropic',n:0,err:0}]};\n\
         m.OV.cost={totals:[{key:'a',n:10,cost_usd:1.5,priced:true},{key:'b',n:4,cost_usd:0,priced:false}]};\n\
         const html=m.rows();\n\
         const at=q=>html.indexOf('<span class=\"tag off\">'+q+'</span>');\n\
         const hrefs=[...html.matchAll(/href=\"#([a-z-]+)\"/g)].map(x=>x[1]);\n\
         console.log(JSON.stringify({html,needs:at('Needs you'),health:at('Healthy'),run:at('Running'),cost:at('Cost'),hrefs}));",
    );
    let html = v["html"].as_str().expect("html");
    for name in ["needs", "health", "run", "cost"] {
        assert!(v[name].as_i64().unwrap() >= 0, "the {name} row renders");
    }
    let (needs, health, run, cost) = (
        v["needs"].as_i64().unwrap(),
        v["health"].as_i64().unwrap(),
        v["run"].as_i64().unwrap(),
        v["cost"].as_i64().unwrap(),
    );
    assert!(
        needs < health && health < run && run < cost,
        "the four questions answer in order"
    );
    let hrefs: Vec<&str> = v["hrefs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(
        hrefs,
        ["needs-you", "errors", "sessions", "usage"],
        "each row opens its page"
    );
    assert!(
        html.contains("2 items · Anthropic is not answering"),
        "needs you names the count and the top item: {html}"
    );
    assert!(
        html.contains("Router up · 1 provider failing · 3 of 120 · 2.5%"),
        "health reads router, providers and the 15 minute rate: {html}"
    );
    assert!(
        html.contains("2 sessions working of 3 open · 2 subagents running · 2 in flight"),
        "running reads working of the open sessions, subagents and requests in flight: {html}"
    );
    assert!(
        html.contains("$1.50 today · partial: 1 model has no list price"),
        "cost reads today's API price and says partial: {html}"
    );
    assert!(
        html.contains("Claude plan 23% · 5 h, resets in 3 h"),
        "the cost row carries the plan line: {html}"
    );
}

#[test]
fn x71_cost_says_partial_when_a_model_has_no_price() {
    let v = run_ov_script(
        "const m=make({live:false,range:'the last 7 days',HIST:{tot:{totals:[\n\
          {key:'b',n:1,cost_usd:0,priced:false},{key:'d',n:3,cost_usd:3,priced:true}]}}});\n\
         m.OV.cost={totals:[{key:'a',n:5,cost_usd:2,priced:true},{key:'b',n:1,cost_usd:0,priced:false},{key:'c',n:2,cost_usd:0,priced:false}]};\n\
         const html=m.rows();\n\
         const m2=make({live:false,range:'the last 7 days',HIST:{tot:{totals:[{key:'a',n:5,cost_usd:2,priced:true}]}}});\n\
         m2.OV.cost={totals:[{key:'a',n:5,cost_usd:2,priced:true}]};\n\
         const priced=m2.rows();\n\
         console.log(JSON.stringify({html,priced}));",
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        html.contains("$2.00 today · $3.00 in the last 7 days"),
        "today and the range are both priced: {html}"
    );
    assert!(
        html.contains("partial: 2 models have no list price"),
        "the same model counts once across today and range: {html}"
    );
    let priced = v["priced"].as_str().expect("priced");
    assert!(
        !priced.contains("partial"),
        "a fully priced set says nothing about partial: {priced}"
    );
}

#[test]
fn x71_your_turn_is_not_working() {
    let block = page_between("const OV=", "const CH=");
    assert!(
        block.contains("openSessions()")
            && block.contains("s.state==='working'||s.state==='background'"),
        "the running count is working and background of the open sessions"
    );
    assert!(!block.contains("sstate("), "the folded state is not used");
    let v = run_ov_script(
        "const m=make({SESS:[{state:'working'},{state:'your_turn'},{state:'your_turn'},{state:'background'}],live:true});\n\
         const html=m.rows();\n\
         console.log(JSON.stringify({html}));",
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        html.contains("2 sessions"),
        "a session that ended its turn is not working: {html}"
    );
    assert!(!html.contains("4 sessions"), "{html}");
}

#[test]
fn x71_an_unknown_plan_percentage_reads_not_reported_and_draws_no_bar() {
    let block = page_between("const OV=", "const CH=");
    assert!(!block.contains("meter"), "the rows draw no meter bar");
    let card = page_between("function planCard(", "function planCards");
    assert!(
        card.contains("Math.round(p):null"),
        "an unknown percentage stays null"
    );
    assert!(card.contains("not reported"), "the week reads not reported");
    let v = run_ov_script(
        "const m=make({planCards:()=>[{k:'Claude plan',p:null,r:'—'}],live:true});\n\
         const html=m.rows();\n\
         console.log(JSON.stringify({html,bar:html.includes('meter')||html.includes('width:'),zero:html.includes('Claude plan 0%')}));",
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        html.contains("Claude plan not reported · 5 h, resets —"),
        "an unknown percentage reads not reported: {html}"
    );
    assert!(!v["bar"].as_bool().unwrap(), "no bar is drawn: {html}");
    assert!(!v["zero"].as_bool().unwrap(), "never a 0: {html}");
}

#[test]
fn x71_the_error_rate_comes_from_the_history_totals_not_the_ring() {
    let block = page_between("const OV=", "const CH=");
    assert!(
        block.contains("totals&by=lane&range=15m"),
        "loadOvCost asks the lane totals"
    );
    assert!(
        block.contains("totals&by=model&from=") && block.contains("tzQuery(startOfDay(NOW),NOW)"),
        "loadOvCost asks today's totals with the zone offset"
    );
    for ring in ["RCNT", "BK", "recent"] {
        assert!(!block.contains(ring), "{ring} is not the rate's source");
    }
    let v = run_ov_script(
        "const m=make({REQS:[{status:500},{status:200},{status:null}],live:true});\n\
         m.OV.lane={totals:[{key:'zai',n:100,err:2}]};\n\
         m.OV.cost={totals:[{key:'a',n:100,cost_usd:1,priced:true}]};\n\
         const html=m.rows();\n\
         m.load();\n\
         console.log(JSON.stringify({html,fetched:m.s.fetched}));",
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        html.contains("2 of 100 · 2.0%"),
        "the rate sums the lane totals: {html}"
    );
    assert!(!html.contains("500"), "no request row leaks in: {html}");
    let fetched: Vec<&str> = v["fetched"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert!(
        fetched
            .iter()
            .any(|u| u.ends_with("totals&by=lane&range=15m")),
        "{fetched:?}"
    );
    assert!(
        fetched.iter().any(|u| u.contains("totals&by=model&from=")
            && u.contains("to=")
            && u.contains("tz_offset_min=120")),
        "{fetched:?}"
    );
}

#[test]
fn x71_the_kpi_grid_is_gone() {
    let overview = include_str!("../src/dashboard/pages/overview.js");
    assert!(
        !overview.contains("overviewKpis"),
        "the KPI builder is deleted"
    );
    assert!(
        !overview.contains("errorSplit"),
        "its error split is deleted"
    );
    assert!(
        !overview.contains("kpiGrid"),
        "the Overview builds no KPI grid"
    );
    assert!(!overview.contains("reg('kpis'"), "no kpis region");
    let css = include_str!("../src/dashboard/style.css");
    assert!(!css.contains(".kpis.k8"), "the k8 grid style is deleted");
    let body = page_between("PAGES.overview=", "after:()=>{bindChart()");
    assert!(body.contains("reg('qrows'"), "the four rows region stays");
    assert!(
        !body.contains("card kpis"),
        "the page opens with the rows card"
    );
}

/// The page is one script joined from many files: a name defined twice stops the whole page, so
/// every top-level `const`, `let` and `function` name, and every `PAGES.<page>`, appears once.
#[test]
fn the_joined_page_defines_each_name_once() {
    let mut seen = std::collections::HashSet::new();
    for line in PAGE.lines() {
        let Some((kind, rest)) = ["const ", "let ", "function ", "PAGES."]
            .iter()
            .find_map(|kw| {
                line.strip_prefix(kw)
                    .map(|rest| (kw.starts_with('P'), rest))
            })
        else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
            .collect();
        if !name.is_empty() {
            assert!(seen.insert((kind, name.clone())), "{name} is defined twice");
        }
    }
}

#[test]
fn d12_projects_are_repos() {
    assert!(
        CORE_JS.contains("repo:w.repo"),
        "a worktree's repo key is read"
    );
    assert!(
        CORE_JS.contains("s.repo||s.project"),
        "projects group on the repo key"
    );
    for label in [
        "Active sessions",
        "Worktrees",
        "Requests",
        "Tokens",
        "Cost",
        "Top model",
        "Last activity",
    ] {
        let found = PROJECTS_JS.contains(label)
            || PROJECTS_JS.contains("histCols")
            || CORE_JS.contains(label);
        assert!(found, "Projects shows {label}");
    }
    assert!(PROJECTS_JS.contains("Active sessions"));
    assert!(
        PROJECTS_JS.contains("stale"),
        "the worktree cell counts stale ones"
    );
    assert!(
        PROJECTS_JS.contains("histTop"),
        "top model comes from the range totals"
    );
    assert!(
        DRAWERS_JS.contains("Branches"),
        "the project drawer lists branches"
    );
    for w in fixture()["worktrees"].as_array().expect("worktrees") {
        assert!(w["repo"].is_string(), "every fixture worktree has a repo");
    }
}

#[test]
fn d12_worktrees_filter_stale() {
    for chip in ["['stale',", "['dirty',"] {
        assert!(WORKTREES_JS.contains(chip), "a filter chip {chip}");
    }
    assert!(WORKTREES_JS.contains("Unused"));
    assert!(WORKTREES_JS.contains("Uncommitted"));
    assert!(
        WORKTREES_JS.contains("worktree remove"),
        "the command that removes a worktree"
    );
    assert!(WORKTREES_JS.contains("rgrp"), "grouped by repo");
    assert!(WORKTREES_JS.contains("w.repo"), "grouped on the repo key");
    assert!(
        CORE_JS.contains("5*DAY"),
        "unused means no session, no uncommitted changes and five days old"
    );
    let trees = fixture()["worktrees"].clone();
    let unused = trees
        .as_array()
        .expect("worktrees")
        .iter()
        .filter(|w| w["kind"] == "agent" && w["used_by"].is_null())
        .count();
    assert!(unused >= 1, "the fixture has an unused worktree");
}

#[test]
fn d12_finished_jobs_stay_visible() {
    assert!(JOBS_JS.contains("Outcome"), "an outcome column");
    assert!(JOBS_JS.contains("Review"), "a review state column");
    assert!(JOBS_JS.contains("Ran for"), "a duration column");
    assert!(JOBS_JS.contains("Harness"));
    assert!(
        JOBS_JS.contains("jobsInRange"),
        "finished jobs are kept for the global range"
    );
    for state in ["accepted", "cancelled", "completed", "failed"] {
        assert!(JOBS_JS.contains(state), "the page names {state}");
    }
    let states: Vec<String> = fixture()["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .filter_map(|j| j["state"].as_str().map(str::to_string))
        .collect();
    for want in ["accepted", "cancelled"] {
        assert!(
            states.iter().any(|s| s == want),
            "the fixture has a {want} job"
        );
    }
}

#[test]
fn x28_zero_files_is_not_unknown() {
    assert!(
        JOBS_JS.contains("j.files!=null?"),
        "the Changes cell treats 0 files as a count, not as unknown"
    );
    assert!(
        !JOBS_JS.contains("j.files?<span"),
        "a truthiness test on files reads 0 as unknown"
    );
}

#[test]
fn d13_harness_failures_say_why() {
    let state = fixture();
    let rows = state["harnesses"]["rows"].as_array().expect("rows");
    let failing = rows
        .iter()
        .find(|row| row["status"] == "broken")
        .expect("a broken row");
    assert!(
        failing["why"].as_str().is_some_and(|why| !why.is_empty()),
        "a failing harness carries the first line of its error"
    );
    assert!(
        state["harnesses"]["checked_ms"].is_u64(),
        "last checked time"
    );
    let start = PAGE.find("PAGES.harnesses=").expect("harnesses page");
    let body = &PAGE[start..PAGE.len().min(start + 4000)];
    assert!(body.contains("h.why"), "the row shows why it fails");
    assert!(
        body.contains("checked_ms") || body.contains("HARN.checked"),
        "{body}"
    );
    assert!(
        body.contains("Last checked"),
        "the page names the last check time"
    );
    assert!(!body.contains("sm:1"), "no column hides at 1440 px");
}

#[test]
fn d13_router_shows_rate_overhead_and_phases() {
    let state = fixture();
    let phases = &state["router"]["path"]["by_phase"];
    for phase in ["dns", "connect", "tls", "answer"] {
        assert!(phases[phase].is_u64(), "by_phase.{phase}");
    }
    let start = PAGE.find("const PHASES=").expect("router page");
    let body = &PAGE[start..PAGE.len().min(start + 9000)];
    assert!(body.contains("/s"), "requests per second");
    assert!(
        body.contains("rateNow()"),
        "reads the shared per-second helper"
    );
    assert!(body.contains("rt"), "reads router_ms");
    assert!(body.contains("p95"), "overhead p95");
    assert!(
        body.contains("by_phase") || body.contains("RT.phases"),
        "phases"
    );
    for label in ["DNS", "Connect", "TLS", "Answer"] {
        assert!(body.contains(label), "phase label {label}");
    }
    assert!(body.contains("RT.sup"), "supervision shown");
    assert!(
        body.contains("dashboard's own"),
        "note on the dashboard's cost"
    );
    assert!(!body.contains("idle cost near zero"));
}

#[test]
fn d13_polling_pauses_on_a_hidden_tab() {
    let start = PAGE.find("function getState").expect("getState");
    let body = &PAGE[start..PAGE.len().min(start + 400)];
    assert!(
        body.contains("visibilityState"),
        "the poll skips a hidden tab"
    );
    assert!(
        PAGE.contains("addEventListener('visibilitychange'"),
        "a tab that turns visible refreshes at once"
    );
    let tick = PAGE
        .find("setInterval(()=>update(SNAP),2000)")
        .map(|at| &PAGE[at.saturating_sub(60)..at + 60])
        .unwrap_or("");
    assert!(
        tick.contains("visibilityState") || !PAGE.contains("setInterval(()=>update(SNAP),2000)"),
        "the repaint tick pauses on a hidden tab: {tick}"
    );
}

#[test]
fn c1_cost_cells_say_api_price_once_in_the_header_and_never_per_cell() {
    assert!(!PAGE.contains("API-equivalent"), "no per-cell label");
    assert!(!PAGE.contains("apiq("), "no per-cell label helper");
    assert!(
        USAGE_JS.contains("label:'API price'"),
        "the By-model cost column"
    );
    assert!(
        CORE_JS.contains("label(){return `API price ("),
        "the history cost column"
    );
    assert!(!CORE_JS.contains("Est. cost"), "{}", "no estimate wording");
    assert!(CORE_JS.contains("const noPrice="), "one shared 'no price'");
    assert!(
        USAGE_JS.contains("noPrice"),
        "the By-model table reads the shared 'no price'"
    );
    assert!(
        CORE_JS.contains("priced:t.priced!==false"),
        "history rows carry the priced flag"
    );
    assert!(
        USAGE_JS.contains("FLAT"),
        "the table note explains the flat plan once"
    );
}

#[test]
fn c1_page_subtitles_name_the_global_range() {
    for (name, source) in [
        ("sessions", SESSIONS_JS),
        ("projects", PROJECTS_JS),
        ("jobs", JOBS_JS),
    ] {
        let head = source
            .lines()
            .find(|l| l.contains("head('"))
            .unwrap_or_else(|| panic!("{name} head"));
        assert!(head.contains("${rangeText()}"), "{name}: {head}");
        assert!(!head.contains("last 24 hours"), "{name}: {head}");
    }
}

#[test]
fn c1_the_providers_badge_counts_the_status_the_page_shows() {
    let line = PAGE
        .lines()
        .find(|l| l.contains("case 'providers':"))
        .expect("providers badge");
    assert!(line.contains("provSetUp()"), "{line}");
    assert!(!line.contains("set_up===true"), "{line}");
    let at = PROVIDERS_JS.find("const provSetUp=").expect("provSetUp");
    let def = &PROVIDERS_JS[at..PROVIDERS_JS.len().min(at + 300)];
    for status in ["Working", "Out of quota", "Failing"] {
        assert!(def.contains(status), "{status}: {def}");
    }
}

#[test]
fn c1_the_errors_legend_shows_the_range_average() {
    assert!(ERRORS_JS.contains("Range average"), "the legend says so");
    assert!(
        ERRORS_JS.contains("S.tot[l]"),
        "the legend reads the range totals"
    );
    assert!(!ERRORS_JS.contains("latest bucket"));
}

#[test]
fn c1_history_reasons_feed_providers_and_errors_in_longer_ranges() {
    assert!(PROVIDERS_JS.contains("by=reason"), "providers load reasons");
    assert!(ERRORS_JS.contains("by=reason"), "errors load reasons");
    assert!(
        PROVIDERS_JS.contains("HP.reason"),
        "history causes come from the loaded reasons"
    );
}

#[test]
fn e9_dashboard_has_no_native_select() {
    assert!(!PAGE.contains("<select"), "no native select");
    for kind in ["date", "time", "datetime-local"] {
        assert!(
            !PAGE.contains(&format!("type=\"{kind}\"")),
            "no native {kind} input"
        );
    }
}

#[test]
fn e9_range_panel_keeps_its_values() {
    let ranges = PAGE.find("const RANGES=[").expect("ranges");
    let list = &PAGE[ranges..ranges + PAGE[ranges..].find("];").expect("end")];
    let labels: Vec<&str> = [
        "15 min", "1 hour", "24 hours", "7 days", "30 days", "90 days",
    ]
    .into_iter()
    .collect();
    let mut at = 0;
    for label in &labels {
        let found = list[at..].find(label).expect(label);
        at += found + label.len();
    }
    assert!(
        !PAGE.contains("{k:'custom',t:'Custom',sep:1}"),
        "the range has no Custom entry: the panel holds the absolute range"
    );
    assert!(
        !PAGE.contains("MENUS.range="),
        "the range is a panel, not a menu"
    );
    assert!(
        PAGE.contains("setRange(q.dataset.rq)"),
        "a quick range goes through setRange"
    );
    assert!(
        PAGE.contains("RANGE_MIN[k]/1440>HIST.keep"),
        "presets past the kept history stay off"
    );
}

#[test]
fn e9_menu_follows_the_listbox_pattern() {
    for part in [
        "aria-haspopup=\"listbox\"",
        "aria-expanded",
        "role=\"listbox\"",
        "role=\"option\"",
        "aria-selected",
        "aria-activedescendant",
        "'Home'",
        "'End'",
        "'Escape'",
        "'Tab'",
        "prefers-reduced-motion",
    ] {
        assert!(PAGE.contains(part), "{part}");
    }
    assert!(
        PAGE.contains("MENUS.refresh="),
        "the refresh picker is a page menu"
    );
    assert!(
        PAGE.contains("dtField('from','rfrom'") && PAGE.contains("dtField('to','rto'"),
        "own from and to fields"
    );
    assert!(PAGE.contains("data-day="), "own calendar");
}

#[test]
fn j1_usage_by_model_reads_ttft_from_totals() {
    let rows = PAGE
        .split("function histRows(){")
        .nth(1)
        .and_then(|s| s.split("const RM=").next())
        .expect("histRows");
    assert!(rows.contains("t.ttft_p95") && rows.contains("t.ttft_p50"));
    assert!(
        !rows.contains("Math.max(l.p95"),
        "a range p95 is never the max of bucket p95s"
    );
    assert!(
        PAGE.contains("const RM=()=>liveRange()?MODELS:histRows()"),
        "live reads the ring's rows, history the totals rows"
    );
}

#[test]
fn j3_usage_by_model_label_says_total_tokens() {
    assert!(PAGE.contains("label:'Cost per 1M total tokens'"), "column");
    assert!(!PAGE.contains("Price per 1M tokens"), "old label is gone");
    assert!(
        PAGE.contains("title=\"Cache reads and writes included\""),
        "the cost per 1M value explains itself"
    );
    assert!(
        USAGE_JS.contains("x.cost/(x.tin+x.out)*1e6"),
        "the cost arithmetic is untouched"
    );
}

#[test]
fn j3_errors_label_says_newest_500() {
    assert!(PAGE.contains("label:'Sessions hit (newest 500)'"), "column");
    assert!(
        ERRORS_JS.contains("g.sessions==null?NA:g.sessions"),
        "the session arithmetic is untouched"
    );
}

#[test]
fn k3_sessions_page_asks_slim_and_sheet_asks_full() {
    assert!(PAGE.contains("totals&by=session&models=0&'+sessionIds()+rangeQuery()"));
    assert!(PAGE.contains("totals&by=session&session='+encodeURIComponent(q.id)+'&'+rangeQuery()"));
}

/// The page's zone helpers: the script between the `tz:start` and `tz:end` markers.
fn zone_block() -> String {
    PAGE.split("/* tz:start */")
        .nth(1)
        .and_then(|s| s.split("/* tz:end */").next())
        .expect("the zone helpers sit between tz:start and tz:end")
        .to_string()
}

/// What a page test fails with when bun is missing: a page test never passes without running.
const BUN_MISSING: &str = "bun is not installed: run `mise run setup`";

/// `bun` looked up in the `path` directories (the process `PATH` when `None`).
fn bun_command(path: Option<&std::ffi::OsStr>) -> Result<std::process::Command, String> {
    let path = path
        .map(std::ffi::OsStr::to_os_string)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("bun"))
        .find(|candidate| candidate.is_file())
        .map(std::process::Command::new)
        .ok_or_else(|| BUN_MISSING.to_string())
}

fn bun() -> std::process::Command {
    bun_command(None).unwrap_or_else(|message| panic!("{message}"))
}

#[test]
fn n1_page_tests_fail_without_bun() {
    let empty = TempHome::new();
    let message = bun_command(Some(empty.root().as_os_str())).expect_err("no bun in an empty PATH");
    assert!(message.contains("mise run setup"), "{message}");
}

/// Runs the zone helpers in bun, in the machine zone UTC+2 (no daylight saving), with the given
/// storage stubs.
fn run_zone_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let block = serde_json::to_string(&zone_block()).expect("block");
    let script = format!(
        "const BLOCK={block};\n\
         const num=v=>typeof v==='number'&&isFinite(v)?v:null;\n\
         const make=ls=>new Function('localStorage','num',BLOCK+';return {{TZ,tzSet,tzOff,tzLabel,tzQuery,clock,when,dayText,dtText,shortDay,startOfDay,zmake}}')(ls,num);\n\
         const store=v=>({{getItem:()=>v,setItem:(k,x)=>{{store.saved=[k,x]}}}});\n\
         {body}"
    );
    let mut child = bun()
        .args(["run", "-"])
        .env("TZ", "Etc/GMT-2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn k1_page_formats_times_by_the_switch() {
    let v = run_zone_script(
        "const t=Date.UTC(2026,10,14,23,30,15);\n\
         const f=z=>({clock:z.clock(t),when:z.when(t),day:z.dayText(t),dt:z.dtText(t),short:z.shortDay(t),\
           label:z.tzLabel(),query:z.tzQuery(),dayStart:z.startOfDay(t),made:z.zmake(2026,10,15,0,0),dash:z.clock(null)});\n\
         console.log(JSON.stringify({local:f(make(store('local'))),utc:f(make(store('utc')))}));",
    );
    let day14 = 1_794_614_400_000u64; // 2026-11-14T00:00:00Z
    let local = &v["local"];
    assert_eq!(local["clock"], "01:30:15");
    assert_eq!(local["when"], "15 Nov 01:30");
    assert_eq!(local["day"], "15 Nov 2026");
    assert_eq!(local["dt"], "2026-11-15 01:30");
    assert_eq!(local["short"], "Nov 15");
    assert_eq!(local["label"], "Local (UTC+2)");
    assert_eq!(local["query"], "tz_offset_min=120");
    assert_eq!(local["dayStart"], day14 + 86_400_000 - 2 * 3_600_000);
    assert_eq!(local["made"], local["dayStart"]);
    assert_eq!(local["dash"], "—");
    let utc = &v["utc"];
    assert_eq!(utc["clock"], "23:30:15");
    assert_eq!(utc["when"], "14 Nov 23:30");
    assert_eq!(utc["day"], "14 Nov 2026");
    assert_eq!(utc["short"], "Nov 14");
    assert_eq!(utc["label"], "UTC");
    assert_eq!(utc["query"], "tz_offset_min=0");
    assert_eq!(utc["dayStart"], day14);
}

#[test]
fn k1_switch_reaches_every_view_and_refetches() {
    let query = PAGE
        .split("function rangeQuery(){")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect("rangeQuery");
    assert!(
        query.contains("tzQuery(f,t)"),
        "every history fetch carries the offset"
    );
    let set = PAGE
        .split("function setTz(")
        .nth(1)
        .and_then(|s| s.split("\nfunction ").next())
        .expect("setTz");
    assert!(
        set.contains("tzSet(") && set.contains("applyRange()") && set.contains("renderTzBar()"),
        "switching saves, re-renders the open page and re-fetches: {set}"
    );
    assert!(!PAGE.contains("tzbar"), "the control has left the header");
    assert!(
        PAGE.contains("id=\"tzfoot\""),
        "the control sits in the time panel's footer"
    );
    assert!(
        PAGE.contains("data-tz=") && !PAGE.contains("MENUS.tz="),
        "the control is two buttons in the footer"
    );
    for native in [
        "toLocaleDateString",
        "toTimeString",
        "toDateString",
        "getHours(",
        "getDate(",
    ] {
        assert!(
            !PAGE.contains(native),
            "{native} reads the machine zone, not the switch"
        );
    }
}

#[test]
fn k1_switch_is_remembered() {
    let v = run_zone_script(
        "const a=make(store('utc'));\n\
         const b=make(store('local'));\n\
         const c=make(store(null));\n\
         const bad=make({getItem:()=>{throw new Error('blocked')},setItem:()=>{throw new Error('blocked')}});\n\
         bad.tzSet(true);\n\
         const d=make(store('local'));d.tzSet(true);\n\
         console.log(JSON.stringify({stored_utc:a.TZ.utc,stored_local:b.TZ.utc,empty:c.TZ.utc,blocked:bad.TZ.utc,saved:store.saved}));",
    );
    assert_eq!(v["stored_utc"], true);
    assert_eq!(v["stored_local"], false);
    assert_eq!(v["empty"], false);
    assert_eq!(
        v["blocked"], true,
        "the choice holds for this page even when storage throws"
    );
    assert_eq!(v["saved"], serde_json::json!(["huddle-tz", "utc"]));
}

/// The refresh scheduler: the script between the `rf:start` and `rf:end` markers.
fn refresh_block() -> String {
    PAGE.split("/* rf:start */")
        .nth(1)
        .and_then(|s| s.split("/* rf:end */").next())
        .expect("the refresh scheduler sits between rf:start and rf:end")
        .to_string()
}

/// Runs the scheduler in bun on a fake clock. `body` sees `make(storeValue, opts)` which returns
/// `{rf, calls, clock, tab}`; `clock.advance(ms)` runs the timers due.
fn run_refresh_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let block = serde_json::to_string(&refresh_block()).expect("block");
    let script = format!(
        "const BLOCK={block};\n\
         const store=v=>({{getItem:()=>v,setItem:(k,x)=>{{store.saved=[k,x]}}}});\n\
         function make(ls,opts){{opts=opts||{{}};\n\
          const clock={{t:0,timers:[],advance(ms){{const end=this.t+ms;for(;;){{let next=null;for(const x of this.timers)if(x.on&&(next===null||x.at<next.at))next=x;\n\
            if(!next||next.at>end)break;this.t=next.at;next.at+=next.ms;next.fn()}}this.t=end}}}};\n\
          const calls={{state:0,history:0,changed:0}};const tab={{visible:true}};const streams=[];\n\
          const env={{store:ls,floor:opts.floor,visible:()=>tab.visible,every:(fn,ms)=>{{const x={{fn,ms,at:clock.t+ms,on:true}};clock.timers.push(x);return x}},cancel:h=>{{h.on=false}},\n\
           state:()=>{{calls.state++;return opts.state?opts.state():undefined}},history:()=>{{calls.history++}},\n\
           open:cb=>{{const h={{cb,closed:false,close(){{h.closed=true}}}};streams.push(h);return h}},\n\
           later:(fn,ms)=>{{const x={{fn:()=>{{x.on=false;fn()}},ms,at:clock.t+ms,on:true}};clock.timers.push(x);x.ms=1e12;return x}},changed:()=>{{calls.changed++}}}};\n\
          const m=new Function('env',BLOCK+';return rfMake(env)')(env);return {{rf:m,calls,clock,tab,streams}}}}\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn k4_refresh_picker_lists_the_intervals() {
    let v = run_refresh_script(
        "const a=make(store(null));\n\
         console.log(JSON.stringify({keys:a.rf.choices().map(c=>c.k),labels:a.rf.choices().map(c=>c.t),def:a.rf.key()}));",
    );
    assert_eq!(
        v["keys"],
        serde_json::json!([
            "off", "rt", "1s", "5s", "10s", "30s", "1m", "5m", "15m", "30m", "1h"
        ])
    );
    assert_eq!(
        v["labels"],
        serde_json::json!([
            "Off", "Realtime", "1s", "5s", "10s", "30s", "1m", "5m", "15m", "30m", "1h"
        ])
    );
    assert_eq!(v["def"], "1s");
}

#[test]
fn k4_header_holds_the_range_refresh_now_and_refresh_picker_group() {
    let range = PAGE.find("id=\"rangebar\"").expect("range bar");
    let group = PAGE.find("id=\"refbar\"").expect("refresh group");
    assert!(range < group, "the refresh group follows the range picker");
    assert!(
        PAGE.contains("MENUS.refresh="),
        "the picker is the page's own menu"
    );
    assert!(PAGE.contains("id=\"refnow\""), "a refresh-now button");
    assert!(PAGE.contains("aria-label=\"Refresh now\""));
    assert!(!PAGE.contains("<select"), "no native select");
    assert!(!PAGE.contains("type=\"time\"") && !PAGE.contains("datetime-local"));
    assert!(
        !PAGE.contains("setInterval(getState,2000)"),
        "the interval is the picker's"
    );
    for fixed in ["loadHistory()},60000", "loadTotals()},60000"] {
        assert!(
            !PAGE.contains(fixed),
            "{fixed}: one rule replaces the fixed times"
        );
    }
    assert!(!PAGE.contains("<6e4"), "no per-panel cache time is left");
}

#[test]
fn k4_state_follows_the_interval() {
    let v = run_refresh_script(
        "const five=make(store('5s'));five.rf.start();five.clock.advance(20000);\n\
         const off=make(store('off'));off.rf.start();off.clock.advance(600000);\n\
         const def=make(store(null));def.rf.start();def.clock.advance(3000);\n\
         console.log(JSON.stringify({five:five.calls.state,off:off.calls.state,def:def.calls.state}));",
    );
    assert_eq!(v["five"], 4, "5s: a fetch every 5,000 ms");
    assert_eq!(v["off"], 0, "Off: nothing on the timer");
    assert_eq!(v["def"], 3, "1s is the default");
}

#[test]
fn l25_a_long_range_refreshes_every_60_seconds() {
    let v = run_refresh_script(
        "const run=(k,floor,ms)=>{const a=make(store(k),{floor});a.rf.start();a.clock.advance(ms);return a.calls.history};\n\
         console.log(JSON.stringify({\
          short:run('5s',()=>5000,60000),long:run('5s',()=>60000,120000),\
          longRt:run('rt',()=>60000,120000),shortRt:run('rt',()=>5000,60000),\
          longMin:run('1m',()=>60000,180000),\
          histMs:(()=>{const a=make(store('5s'),{floor:()=>60000});return a.rf.histMs()})()}));",
    );
    assert_eq!(v["short"], 12);
    assert_eq!(v["long"], 2);
    assert_eq!(v["longRt"], 2);
    assert_eq!(v["shortRt"], 12);
    assert_eq!(v["longMin"], 3);
    assert_eq!(v["histMs"], 60_000);
}

#[test]
fn k4_history_never_faster_than_five_seconds() {
    let v = run_refresh_script(
        "const run=(k,ms)=>{const a=make(store(k));a.rf.start();a.clock.advance(ms);return [a.calls.state,a.calls.history]};\n\
         console.log(JSON.stringify({s1:run('1s',60000),s5:run('5s',60000),m1:run('1m',180000),off:run('off',60000)}));",
    );
    assert_eq!(
        v["s1"],
        serde_json::json!([60, 12]),
        "1s: state each second, history each 5 s"
    );
    assert_eq!(v["s5"], serde_json::json!([12, 12]));
    assert_eq!(v["m1"], serde_json::json!([3, 3]), "1m: once a minute");
    assert_eq!(v["off"], serde_json::json!([0, 0]));
}

#[test]
fn k4_refresh_now_fetches_everything_once() {
    let v = run_refresh_script(
        "const a=make(store('off'));a.rf.start();a.rf.now();\n\
         const b=make(store('1m'));b.rf.start();b.rf.now();b.rf.now();\n\
         console.log(JSON.stringify({off:[a.calls.state,a.calls.history],twice:[b.calls.state,b.calls.history]}));",
    );
    assert_eq!(
        v["off"],
        serde_json::json!([1, 1]),
        "one click, one fetch per endpoint, also with Off"
    );
    assert_eq!(v["twice"], serde_json::json!([2, 2]));
}

#[test]
fn k4_one_request_per_endpoint_in_flight() {
    let v = run_refresh_script(
        "let release=null;\n\
         const a=make(store('1s'),{state:()=>new Promise(r=>{release=r})});a.rf.start();a.clock.advance(5000);\n\
         const during=a.calls.state;release();await new Promise(r=>setTimeout(r,0));a.clock.advance(1000);\n\
         console.log(JSON.stringify({during,after:a.calls.state}));",
    );
    assert_eq!(v["during"], 1, "no second /state while the first is open");
    assert_eq!(
        v["after"], 2,
        "the next tick fetches again once it answered"
    );
}

#[test]
fn k4_hidden_tab_pauses_and_catches_up() {
    let v = run_refresh_script(
        "const a=make(store('1s'));a.rf.start();a.clock.advance(5000);\n\
         const before=[a.calls.state,a.calls.history];\n\
         a.tab.visible=false;a.rf.visibility(false);a.clock.advance(120000);\n\
         const hidden=[a.calls.state,a.calls.history];\n\
         a.tab.visible=true;a.rf.visibility(true);\n\
         const back=[a.calls.state,a.calls.history];\n\
         a.clock.advance(1000);\n\
         const off=make(store('off'));off.rf.start();off.tab.visible=false;off.rf.visibility(false);off.tab.visible=true;off.rf.visibility(true);\n\
         console.log(JSON.stringify({before,hidden,back,next:a.calls.state,off:[off.calls.state,off.calls.history]}));",
    );
    assert_eq!(v["hidden"], v["before"], "a hidden tab fetches nothing");
    assert_eq!(
        v["back"],
        serde_json::json!([
            v["before"][0].as_i64().unwrap() + 1,
            v["before"][1].as_i64().unwrap() + 1
        ]),
        "one fetch of each when it shows again"
    );
    assert_eq!(
        v["next"],
        v["back"][0].as_i64().unwrap() + 1,
        "the timer runs again"
    );
    assert_eq!(
        v["off"],
        serde_json::json!([0, 0]),
        "Off has nothing to catch up on"
    );
}

#[test]
fn k4_choice_is_remembered() {
    let v = run_refresh_script(
        "const a=make(store('30s'));\n\
         const b=make(store('nonsense'));\n\
         const c=make(store(null));c.rf.set('10s');const saved=store.saved;\n\
         const bad=make({getItem:()=>{throw new Error('blocked')},setItem:()=>{throw new Error('blocked')}});\n\
         const blockedStart=bad.rf.key();bad.rf.set('5m');\n\
         console.log(JSON.stringify({stored:a.rf.key(),junk:b.rf.key(),saved,afterSet:c.rf.key(),blockedStart,blockedSet:bad.rf.key()}));",
    );
    assert_eq!(v["stored"], "30s", "survives a reload");
    assert_eq!(v["junk"], "1s");
    assert_eq!(v["saved"], serde_json::json!(["huddle-refresh", "10s"]));
    assert_eq!(v["afterSet"], "10s");
    assert_eq!(v["blockedStart"], "1s", "a throwing localStorage leaves 1s");
    assert_eq!(v["blockedSet"], "5m", "the choice holds for this page");
}

#[test]
fn k4_changing_the_choice_restarts_the_timers() {
    let v = run_refresh_script(
        "const a=make(store('1s'));a.rf.start();a.clock.advance(3000);a.rf.set('off');a.clock.advance(60000);\n\
         const stopped=a.calls.state;a.rf.set('5s');a.clock.advance(10000);\n\
         console.log(JSON.stringify({stopped,after:a.calls.state}));",
    );
    assert_eq!(v["stopped"], 3);
    assert_eq!(v["after"], 5, "5s adds two fetches in 10 s");
}

#[test]
fn k5_refresh_now_is_disabled_in_realtime() {
    let v = run_refresh_script(
        "const a=make(store('rt'));a.rf.start();\n\
         const on={disabled:a.rf.nowDisabled(),title:a.rf.nowTitle()};\n\
         const before=[a.calls.state,a.calls.history];a.rf.now();const click=[a.calls.state,a.calls.history];\n\
         a.rf.set('5s');\n\
         const off={disabled:a.rf.nowDisabled(),title:a.rf.nowTitle()};a.rf.now();\n\
         console.log(JSON.stringify({on,before,click,off,after:[a.calls.state,a.calls.history]}));",
    );
    assert_eq!(
        v["on"],
        serde_json::json!({"disabled": true, "title": "Realtime is on"})
    );
    assert_eq!(v["click"], v["before"], "a click fetches nothing");
    assert_eq!(
        v["off"],
        serde_json::json!({"disabled": false, "title": "Refresh now"})
    );
    assert_eq!(
        v["after"],
        serde_json::json!([
            v["before"][0].as_i64().unwrap() + 1,
            v["before"][1].as_i64().unwrap() + 1
        ]),
        "refresh-now works again after choosing 5s"
    );
}

#[test]
fn k5_realtime_opens_one_stream_and_leaving_closes_it() {
    let v = run_refresh_script(
        "const a=make(store('rt'));a.rf.start();\n\
         const opened=a.streams.length;a.streams[0].cb.ok();\n\
         a.clock.advance(60000);\n\
         const polled=a.calls.state,hist=a.calls.history;\n\
         a.rf.start();const restarted=[a.streams.length,a.streams[0].closed];\n\
         a.rf.set('off');const left=a.streams[a.streams.length-1].closed;\n\
         const b=make(store('rt'));b.rf.start();b.streams[0].cb.ok();b.tab.visible=false;b.rf.visibility(false);const hid=b.streams[0].closed;\n\
         console.log(JSON.stringify({opened,polled,hist,restarted,left,hid,label:a.rf.label()}));",
    );
    assert_eq!(v["opened"], 1, "one stream per tab");
    assert_eq!(v["polled"], 0, "no /state poll while the stream is live");
    assert_eq!(v["hist"], 12, "history panels follow the 5 s rule");
    assert_eq!(
        v["restarted"],
        serde_json::json!([2, true]),
        "a restart closes the old stream first"
    );
    assert_eq!(v["left"], true, "leaving Realtime closes the stream");
    assert_eq!(v["hid"], true, "a hidden tab closes the stream");
}

#[test]
fn k5_page_falls_back_to_polling_and_returns() {
    let v = run_refresh_script(
        "const a=make(store('rt'));a.rf.start();\n\
         const label0=a.rf.label();\n\
         a.streams[0].cb.fail();const label1=a.rf.label(),polls1=a.calls.state;\n\
         a.clock.advance(1000);a.streams[1].cb.fail();\n\
         a.clock.advance(2000);a.streams[2].cb.fail();\n\
         const polling0=a.calls.state;a.clock.advance(3000);const polling=a.calls.state-polling0;\n\
         const tries=a.streams.length;\n\
         a.clock.advance(4000);a.clock.advance(8000);a.clock.advance(10000);const delays=a.streams.length;\n\
         a.streams[a.streams.length-1].cb.ok();const back=a.rf.label();\n\
         const after0=a.calls.state;a.clock.advance(5000);\n\
         console.log(JSON.stringify({label0,label1,polls1,polling,tries,delays,back,stopped:a.calls.state-after0,changed:a.calls.changed>0}));",
    );
    assert_eq!(v["label0"], "Realtime");
    assert_eq!(v["label1"], "Realtime (reconnecting)");
    assert_eq!(v["polls1"], 0, "one failure does not poll yet");
    assert_eq!(
        v["polling"], 3,
        "after three failed tries the 1 s poll runs"
    );
    assert!(
        v["tries"].as_i64().unwrap() >= 3,
        "each failure schedules another try"
    );
    assert!(
        v["delays"].as_i64().unwrap() > v["tries"].as_i64().unwrap(),
        "tries go on while it is down"
    );
    assert_eq!(
        v["back"], "Realtime",
        "a success drops the reconnecting label"
    );
    assert_eq!(v["stopped"], 0, "a success stops the poll");
    assert_eq!(v["changed"], true, "the picker is told to repaint");
}

#[test]
fn k5_retry_delay_grows_up_to_ten_seconds() {
    let v = run_refresh_script(
        "const a=make(store('rt'));a.rf.start();const seen=[];\n\
         for(let i=0;i<7;i++){const n=a.streams.length;a.streams[n-1].cb.fail();\n\
          let waited=0;while(a.streams.length===n&&waited<20000){a.clock.advance(250);waited+=250}seen.push(waited)}\n\
         console.log(JSON.stringify({seen}));",
    );
    let seen: Vec<i64> = v["seen"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect();
    assert!(
        seen.windows(2).all(|w| w[1] >= w[0]),
        "delays only grow: {seen:?}"
    );
    assert!(
        seen.iter().all(|d| *d <= 10_000),
        "no delay past 10 s: {seen:?}"
    );
    assert_eq!(
        *seen.last().unwrap(),
        10_000,
        "the delay settles at 10 s: {seen:?}"
    );
}

#[test]
fn k5_page_wires_the_stream_to_the_picker() {
    assert!(
        PAGE.contains("EventSource("),
        "the page opens the event stream"
    );
    assert!(PAGE.contains("/huddle-router/live"));
    assert!(PAGE.contains("Realtime is on"));
    assert!(PAGE.contains("aria-disabled"));
}

#[test]
fn l27_the_sessions_page_asks_for_its_listed_ids_only() {
    let core = include_str!("../src/dashboard/core.js");
    assert!(
        core.contains("'totals&by=session&models=0&'+sessionIds()+rangeQuery()"),
        "the session totals call names the listed ids"
    );
    assert!(
        core.contains("'sessions='+ids.map(encodeURIComponent).join(',')"),
        "ids are joined into one sessions list"
    );
}

fn marked_block(start: &str, end: &str) -> String {
    PAGE.split(start)
        .nth(1)
        .and_then(|s| s.split(end).next())
        .unwrap_or_else(|| panic!("the page holds a block between {start} and {end}"))
        .to_string()
}

/// Runs the list codec (the `ls:start`..`ls:end` block of `list.js`) in bun; `body` sees `make()`,
/// which returns the codec's functions.
fn run_ls_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let block =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("block");
    let script = format!(
        "const BLOCK={block};\n\
         const make=()=>new Function(BLOCK+';return {{lparse,lformat,ladd,lremove,lclear,lcount,lserver}}')();\n\
         {body}"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

/// Runs the time-picker code in bun in the machine zone UTC+2, with a stub page around it.
/// `body` sees `make(zone, saved)` where `zone` is `local` or `utc` and `saved` holds the stored
/// `huddle-range` and `huddle-range-custom` values; an optional third `raw` storage replaces the
/// in-memory store, for a store that throws. `make` returns the picker's functions plus
/// `els` (the stub elements by selector), `keys` (the document's keydown handlers), `saved` (what
/// was stored) and `log` (focus and render calls).
fn run_picker_script(body: &str) -> Value {
    run_picker_script_in("Etc/GMT-2", body)
}

/// `run_picker_script` in the machine zone `tz`.
fn run_picker_script_in(tz: &str, body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let code = [
        zone_block(),
        marked_block("/* rs:start */", "/* rs:end */"),
        marked_block("/* rp:start */", "/* rp:end */"),
    ]
    .join("\n");
    let code = serde_json::to_string(&code).expect("block");
    let script = format!(
        "const CODE={code};\n\
         const num=v=>typeof v==='number'&&isFinite(v)?v:null;\n\
         const esc=s=>String(s==null?'':s).replace(/[&<>\"']/g,c=>({{'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}}[c]));\n\
         function make(zone,saved,raw){{\n\
          const mem=Object.assign({{'huddle-tz':zone}},saved||{{}});const savedKeys={{}};\n\
          const localStorage=raw||{{getItem:k=>k in mem?mem[k]:null,setItem:(k,v)=>{{savedKeys[k]=v;mem[k]=v}}}};\n\
          const els={{}},keys=[],log=[];\n\
          const $=s=>els[s]||null,$$=()=>[];\n\
          const document={{addEventListener:(t,f)=>{{if(t==='keydown')keys.push(f)}}}};\n\
          const setHtml=(el,h)=>{{el.html=h}};\n\
          const stubs={{$,$$,document,setHtml,esc,num,localStorage,MENUS:{{}},MENU:null,CHEVRON:'',ic:()=>'',menuHtml:()=>'',menuDrop(){{}},\n\
           render(){{log.push('render')}},loadHistory(){{log.push('history')}},CH:{{focus:null,metric:'req'}},HT:{{}},DR:null,HS:{{mode:'live'}},page:'overview',\n\
           hget:()=>new Promise(()=>{{}})}};\n\
          const names=Object.keys(stubs);\n\
          const api=new Function(...names,CODE+';return {{HIST,RANGES,RANGE_MIN,DT,earliest,rangeButtonText,rangeText,rangeQuery,rangeBar,renderRangeBar,setRange,applyCustom,initPick,rangeClick,recentRanges,renderTzBar,shiftedRange,zoomedRange,parseDT,dtType,dtText,dtErr,dtOk,pickClick,MENUS}}')(...names.map(n=>stubs[n]));\n\
          els['#rangebar']={{html:''}};els['#mb-range']={{focus(){{log.push('focus mb-range')}}}};els['#rfrom']={{focus(){{log.push('focus rfrom')}},setSelectionRange(){{}}}};els['#rto']={{focus(){{log.push('focus rto')}},setSelectionRange(){{}}}};els['#rerr']={{textContent:'',html:''}};\n\
          return Object.assign(api,{{els,keys,log,saved:savedKeys}})}}\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .env("TZ", tz)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn l37_the_top_bar_has_one_time_button_and_no_range_menu() {
    assert_eq!(PAGE.matches("id=\"mb-range\"").count(), 1);
    assert!(PAGE.contains("aria-haspopup=\"dialog\""));
    assert!(PAGE.contains("aria-controls=\"rpanel\""));
    assert!(PAGE.contains("role=\"dialog\" aria-label=\"Time range\""));
    assert!(
        !PAGE.contains("MENUS.range"),
        "the range is no listbox menu"
    );
    assert!(!PAGE.contains("{k:'custom',t:'Custom',sep:1}"));
    assert!(
        !PAGE.contains("rcancel"),
        "Esc and an outside click close it"
    );
    assert!(PAGE.contains("Absolute time range"));
}

#[test]
fn l37_the_button_reads_the_range() {
    let v = run_picker_script(
        "const out={};\n\
         for(const zone of ['local','utc']){const m=make(zone);const labels={};\n\
          for(const [k] of m.RANGES){m.HIST.range=k;labels[k]=m.rangeButtonText()}\n\
          const f=Date.UTC(2026,10,14,10,0),t=Date.UTC(2026,10,14,12,30);m.HIST.range='custom';m.HIST.from=f;m.HIST.to=t;\n\
          out[zone]={labels,custom:m.rangeButtonText(),text:m.rangeText()}}\n\
         console.log(JSON.stringify(out));",
    );
    let labels = serde_json::json!({
        "15m": "Last 15 minutes", "1h": "Last hour", "24h": "Last 24 hours",
        "7d": "Last 7 days", "30d": "Last 30 days", "90d": "Last 90 days"
    });
    assert_eq!(v["local"]["labels"], labels);
    assert_eq!(v["utc"]["labels"], labels);
    assert_eq!(v["local"]["custom"], "14 Nov 12:00 to 14 Nov 14:30");
    assert_eq!(v["utc"]["custom"], "14 Nov 10:00 to 14 Nov 12:30");
    assert_eq!(v["utc"]["text"], v["utc"]["custom"]);
}

#[test]
fn l37_a_quick_range_is_marked_and_applies() {
    let v = run_picker_script(
        "const m=make('utc',{'huddle-range':'7d'});m.HIST.keep=10;\n\
         m.HIST.picking=true;m.renderRangeBar();const html=m.els['#rangebar'].html;\n\
         const rq=[...html.matchAll(/<button[^>]*data-rq=\"([^\"]+)\"[^>]*>/g)].map(x=>({k:x[1],cur:x[0].includes('aria-current=\"true\"'),off:x[0].includes('disabled')}));\n\
         const click=k=>m.rangeClick({target:{closest:s=>s==='[data-rq]'?{dataset:{rq:k},disabled:false}:null}});\n\
         click('24h');\n\
         console.log(JSON.stringify({rq,range:m.HIST.range,stored:m.saved['huddle-range'],query:m.rangeQuery(),picking:m.HIST.picking,custom:m.saved['huddle-range-custom']??null}));",
    );
    let rq = v["rq"].as_array().expect("quick ranges");
    let keys: Vec<&str> = rq.iter().map(|r| r["k"].as_str().expect("key")).collect();
    assert_eq!(keys, ["15m", "1h", "24h", "7d", "30d", "90d"]);
    let current: Vec<&str> = rq
        .iter()
        .filter(|r| r["cur"] == true)
        .map(|r| r["k"].as_str().expect("key"))
        .collect();
    assert_eq!(current, ["7d"], "only the current range is marked");
    let off: Vec<&str> = rq
        .iter()
        .filter(|r| r["off"] == true)
        .map(|r| r["k"].as_str().expect("key"))
        .collect();
    assert_eq!(off, ["30d", "90d"], "ranges past the kept history are off");
    assert_eq!(v["range"], "24h");
    assert_eq!(v["stored"], "24h");
    assert_eq!(v["query"], "range=24h&tz_offset_min=0");
    assert_eq!(v["picking"], false);
    assert!(v["custom"].is_null());
}

#[test]
fn l37_apply_sends_the_same_custom_query() {
    let v = run_picker_script(
        "const m=make('local');const now=Date.now();\n\
         m.initPick();m.DT.from=now-3*3600e3;m.DT.to=now-3600e3;\n\
         const apply=()=>m.rangeClick({target:{closest:s=>s==='#rapply'?{}:null}});\n\
         apply();\n\
         const ok={range:m.HIST.range,stored:m.saved['huddle-range'],custom:JSON.parse(m.saved['huddle-range-custom']),query:m.rangeQuery(),from:m.DT.from,to:m.DT.to};\n\
         const n=make('local');n.HIST.picking=true;n.initPick();\n\
         n.DT.from=now-1000;n.DT.to=now-5000;n.rangeClick({target:{closest:s=>s==='#rapply'?{}:null}});\n\
         const after={html:n.els['#rerr'].html,range:n.HIST.range,stored:n.saved['huddle-range']??null};\n\
         n.DT.from=n.earliest()-864e5;n.DT.to=now;n.rangeClick({target:{closest:s=>s==='#rapply'?{}:null}});\n\
         const early={html:n.els['#rerr'].html,range:n.HIST.range,stored:n.saved['huddle-range']??null,picking:n.HIST.picking};\n\
         console.log(JSON.stringify({ok,after,early}));",
    );
    let ok = &v["ok"];
    assert_eq!(ok["range"], "custom");
    assert_eq!(ok["stored"], "custom");
    assert_eq!(ok["custom"]["from"], ok["from"]);
    assert_eq!(ok["custom"]["to"], ok["to"]);
    let query = format!("from={}&to={}&tz_offset_min=120", ok["from"], ok["to"]);
    assert_eq!(ok["query"], query.as_str());
    assert!(
        v["after"]["html"]
            .as_str()
            .expect("html")
            .contains("start that is before the end")
    );
    assert_eq!(v["after"]["range"], "15m");
    assert!(v["after"]["stored"].is_null());
    assert!(
        v["early"]["html"]
            .as_str()
            .expect("html")
            .contains("keeps 90 days")
    );
    assert_eq!(v["early"]["range"], "15m");
    assert!(v["early"]["stored"].is_null());
    assert_eq!(v["early"]["picking"], true);
}

#[test]
fn l37_a_saved_range_from_the_last_release_still_loads() {
    let v = run_picker_script(
        "const a=make('local',{'huddle-range':'7d'});\n\
         const b=make('local',{'huddle-range':'custom','huddle-range-custom':JSON.stringify({from:1000,to:2000})});\n\
         const c=make('local',{'huddle-range':'custom','huddle-range-custom':JSON.stringify({from:3000,to:2000})});\n\
         const d=make('local',{'huddle-range':'bogus'});\n\
         console.log(JSON.stringify([a,b,c,d].map(x=>({range:x.HIST.range,from:x.HIST.from,to:x.HIST.to,picking:x.HIST.picking}))));",
    );
    assert_eq!(v[0]["range"], "7d");
    assert_eq!(v[1]["range"], "custom");
    assert_eq!(v[1]["from"], 1000);
    assert_eq!(v[1]["to"], 2000);
    assert_eq!(v[2]["range"], "15m", "a reversed saved range is dropped");
    assert_eq!(v[3]["range"], "15m");
    assert_eq!(v[3]["picking"], false);
}

#[test]
fn l37_the_panel_closes_on_escape_and_outside_click_and_returns_focus() {
    let v = run_picker_script(
        "const m=make('utc');\n\
         const toggle=m.rangeClick({target:{closest:s=>s==='[data-rtoggle]'?{}:null}});\n\
         const opened={toggle,picking:m.HIST.picking,focus:m.log.filter(x=>x.startsWith('focus')),dialog:m.els['#rangebar'].html.includes('role=\"dialog\"'),expanded:m.els['#rangebar'].html.includes('aria-expanded=\"true\"')};\n\
         m.log.length=0;\n\
         const esc={key:'Escape',target:{closest:s=>s==='#rpanel'?{}:null},preventDefault(){},stopPropagation(){}};\n\
         m.keys.forEach(f=>f(esc));\n\
         const afterEsc={picking:m.HIST.picking,focus:m.log.filter(x=>x.startsWith('focus'))};\n\
         m.rangeClick({target:{closest:s=>s==='[data-rtoggle]'?{}:null}});m.log.length=0;\n\
         const inside=m.rangeClick({target:{closest:s=>s==='#rpanel'?{}:null}});\n\
         const stillOpen=m.HIST.picking;\n\
         const outside=m.rangeClick({target:{closest:()=>null}});\n\
         const afterOut={inside,stillOpen,outside,picking:m.HIST.picking,focus:m.log.filter(x=>x.startsWith('focus'))};\n\
         const idle=m.rangeClick({target:{closest:()=>null}});\n\
         console.log(JSON.stringify({opened,afterEsc,afterOut,idle}));",
    );
    assert_eq!(v["opened"]["picking"], true);
    assert_eq!(v["opened"]["dialog"], true);
    assert_eq!(v["opened"]["expanded"], true);
    assert_eq!(v["opened"]["focus"], serde_json::json!(["focus rfrom"]));
    assert_eq!(v["afterEsc"]["picking"], false);
    assert_eq!(
        v["afterEsc"]["focus"],
        serde_json::json!(["focus mb-range"])
    );
    assert_eq!(
        v["afterOut"]["stillOpen"], true,
        "a click inside keeps it open"
    );
    assert_eq!(v["afterOut"]["picking"], false);
    assert_eq!(
        v["afterOut"]["focus"],
        serde_json::json!(["focus mb-range"])
    );
    assert_eq!(v["idle"], false, "a click with the panel shut is not ours");
}

#[test]
fn l37_the_panel_stacks_at_phone_width() {
    let css = include_str!("../src/dashboard/style.css");
    let at = css
        .find("@media (max-width:700px){.rangepop")
        .expect("a 700px rule for the panel");
    let rule = &css[at..at + css[at..].find('\n').expect("end")];
    for part in [
        "grid-template-columns:minmax(0,1fr)",
        "left:0",
        "right:0",
        "overflow-y:auto",
    ] {
        assert!(rule.contains(part), "the phone rule holds {part}");
    }
    assert!(css.contains("grid-template-columns:280px 190px"));
}

/// The 2 s clock tick: the script between the `tk:start` and `tk:end` markers.
fn tick_block() -> String {
    PAGE.split("/* tk:start */")
        .nth(1)
        .and_then(|s| s.split("/* tk:end */").next())
        .expect("the tick sits between tk:start and tk:end")
        .to_string()
}

/// Runs the tick in bun on a fake clock. The block receives the formatters, `paint` and the
/// document as arguments, so `build` and the regions are not in its scope at all: a tick that
/// rebuilt a region would throw. `body` sees `make()` returning `{tick, tickArm, setBuilt, els,
/// paints, clock, ago, dur, clockOf}` and a shared fake clock advanced with `clock.advance(ms)`.
fn run_tick_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let block = serde_json::to_string(&tick_block()).expect("block");
    let script = format!(
        "const BLOCK={block};\n\
         const clk={{t:1794614400000,timers:[],advance(ms){{const end=this.t+ms;for(;;){{let next=null;for(const x of this.timers)if(x.on&&(next===null||x.at<next.at))next=x;\n\
          if(!next||next.at>end)break;this.t=next.at;next.at+=next.ms;next.fn()}}this.t=end}}}};\n\
         Date.now=()=>clk.t;\n\
         let arms=0;\n\
         const agoS=t=>{{const d=clk.t-t;if(d<4e3)return 'now';if(d<6e4)return Math.floor(d/1e3)+'s ago';if(d<36e5)return Math.floor(d/6e4)+'m ago';return Math.floor(d/864e5)+'d ago'}};\n\
         const durS=d=>{{d=Math.max(0,d);if(d<6e4)return Math.floor(d/1e3)+'s';if(d<36e5)return Math.floor(d/6e4)+'m '+String(Math.floor(d%6e4/1e3)).padStart(2,'0')+'s';return Math.floor(d/36e5)+'h '+Math.floor(d%36e5/6e4)+'m'}};\n\
         const clockS=t=>{{const d=new Date(t),p=n=>String(n).padStart(2,'0');return p(d.getUTCHours())+':'+p(d.getUTCMinutes())+':'+p(d.getUTCSeconds())}};\n\
         function make(){{\n\
          const els={{clock:{{textContent:''}},marked:[]}};const paints={{n:0}};const listeners={{}};\n\
          const doc={{visibilityState:'visible',getElementById:id=>id==='clock'?els.clock:null,\n\
           querySelectorAll:s=>s==='[data-t]'?els.marked:[],addEventListener:(t,f)=>{{listeners[t]=f}}}};\n\
          const made=new Function('ago','dur','clock','SEC','OFFSET','NOW','BUILT_AT','paint','document','setInterval','clearInterval',\n\
           BLOCK+';return {{tick,tickArm,setBuilt:v=>{{BUILT_AT=v}}}}')(\n\
           agoS,durS,clockS,1000,0,clk.t,0,()=>{{paints.n++}},doc,\n\
           (fn,ms)=>{{arms++;const x={{fn,ms,at:clk.t+ms,on:true}};clk.timers.push(x);return x}},\n\
           h=>{{if(h)h.on=false}});\n\
          return {{tick:made.tick,tickArm:made.tickArm,setBuilt:made.setBuilt,els,paints,doc,listeners,clock:clk,ago:agoS,dur:durS,clockOf:clockS}};\n\
         }}\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn l31_a_tick_does_not_rebuild_regions_with_no_new_data() {
    let block = tick_block();
    for call in ["build(", "update("] {
        assert!(
            !block.contains(call),
            "the tick never calls {call}: the name is not even in its scope"
        );
    }
    let v = run_tick_script(
        "const m=make();\n\
         const t0=m.clock.t;m.setBuilt(t0-60000);\n\
         m.els.clock.textContent='clock-initial';\n\
         m.els.marked=[{dataset:{t:String(t0-30000),f:'a'},textContent:'x'},\n\
          {dataset:{t:String(t0-90000),f:'d'},textContent:'x'},\n\
          {dataset:{t:String(t0+45000),f:'r'},textContent:'x'}];\n\
         const before=m.els.clock.textContent;\n\
         const v0=m.els.marked.map(x=>x.textContent);\n\
         m.clock.advance(2000);\n\
         const v1=m.els.marked.map(x=>x.textContent);\n\
         m.clock.advance(18000);\n\
         const v10=m.els.marked.map(x=>x.textContent);\n\
         console.log(JSON.stringify({before,clock:m.els.clock.textContent,v0,v1,v10,\n\
          expected:[m.ago(t0-30000),m.dur(m.clock.t-(t0-90000)),m.dur((t0+45000)-m.clock.t)],\n\
          paints:m.paints.n,clockExpected:m.clockOf(m.clock.t)}));",
    );
    assert_eq!(v["paints"], 0, "10 ticks repaint no region");
    assert_eq!(v["v0"].as_array().unwrap().len(), 3);
    assert_ne!(v["before"], v["clock"], "the clock text moves");
    assert_eq!(v["clock"], v["clockExpected"]);
    let v0: Vec<&str> = v["v0"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    let v1: Vec<&str> = v["v1"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    let v10: Vec<&str> = v["v10"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    let expected: Vec<&str> = v["expected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    for i in 0..3 {
        assert_eq!(v0[i], "x", "tick {i} never ran on an unmarked span");
        assert_ne!(
            v1[i], v0[i],
            "the first tick moved the text: {}",
            expected[i]
        );
        assert_ne!(v1[i], v10[i], "the time text advanced: {}", expected[i]);
        assert_eq!(v10[i], expected[i], "the tick re-renders the text");
    }
}

#[test]
fn l31_a_snapshot_inside_the_last_2_seconds_skips_the_tick() {
    let v = run_tick_script(
        "const m=make();\n\
         const t0=m.clock.t;\n\
         m.els.clock.textContent='c0';\n\
         m.els.marked=[{dataset:{t:String(t0-30000),f:'a'},textContent:'a0'}];\n\
         m.setBuilt(t0-500);\n\
         m.tick();\n\
         const skipped=[m.els.clock.textContent,m.els.marked[0].textContent,m.paints.n];\n\
         m.setBuilt(t0-2500);\n\
         m.tick();\n\
         const ran=[m.els.clock.textContent,m.els.marked[0].textContent,m.paints.n];\n\
         console.log(JSON.stringify({skipped,ran}));",
    );
    assert_eq!(
        v["skipped"],
        serde_json::json!(["c0", "a0", 0]),
        "a snapshot 0.5 s ago skips the tick"
    );
    assert_eq!(
        v["ran"][0], "00:00:00",
        "outside the window the clock moves"
    );
    assert_eq!(v["ran"][1], "30s ago", "and the time texts move");
    assert_eq!(
        v["ran"][2], v["skipped"][2],
        "a tick that only moves texts never repaints"
    );
}

#[test]
fn l31_a_hidden_tab_runs_no_timer() {
    let v = run_tick_script(
        "const m=make();\n\
         const t0=m.clock.t;m.setBuilt(t0-60000);\n\
         m.clock.advance(2000);\n\
         const armed=m.els.clock.textContent;\n\
         m.doc.visibilityState='hidden';m.listeners.visibilitychange();\n\
         const hiddenAt=m.els.clock.textContent;m.clock.advance(60000);\n\
         const hidden=m.els.clock.textContent;\n\
         m.doc.visibilityState='visible';m.listeners.visibilitychange();\n\
         m.clock.advance(2000);\n\
         const back=m.els.clock.textContent;\n\
         m.doc.visibilityState='hidden';const directAt=m.els.clock.textContent;m.tick();\n\
         const direct=m.els.clock.textContent;\n\
         m.doc.visibilityState='visible';\n\
         const armCalls=arms;m.tickArm(true);m.tickArm(true);\n\
         console.log(JSON.stringify({armed,hiddenAt,hidden,back,directAt,direct,armCalls,armsAfter:arms}));",
    );
    assert_ne!(v["armed"], "", "the interval is armed");
    assert_eq!(v["hidden"], v["hiddenAt"], "a hidden tab holds no ticks");
    assert_ne!(v["back"], v["hidden"], "a tab that shows again ticks");
    assert_eq!(v["direct"], v["directAt"], "the tick skips a hidden tab");
    assert_eq!(
        v["armsAfter"], v["armCalls"],
        "tickArm(true) never arms a second interval"
    );
    assert!(
        PAGE.contains("tickArm(document.visibilityState==='visible')"),
        "the page arms and disarms the tick with the tab's visibility"
    );
    assert!(
        !PAGE.contains("update(SNAP),2000"),
        "the old full repaint interval is gone"
    );
}

#[test]
fn l38_applying_a_custom_range_remembers_it() {
    let v = run_picker_script(
        "const m=make('local');const now=Date.now();const h=3600e3;\n\
         const a={from:now-3*h,to:now-h},b={from:now-5*h,to:now-4*h};\n\
         m.initPick();m.DT.from=a.from;m.DT.to=a.to;m.applyCustom();\n\
         const one=JSON.parse(m.saved['huddle-range-recent']);\n\
         m.initPick();m.DT.from=b.from;m.DT.to=b.to;m.applyCustom();\n\
         const two=JSON.parse(m.saved['huddle-range-recent']);\n\
         m.initPick();m.DT.from=a.from;m.DT.to=a.to;m.applyCustom();\n\
         const three=JSON.parse(m.saved['huddle-range-recent']);\n\
         console.log(JSON.stringify({one,two,three,a,b}));",
    );
    assert_eq!(v["one"], serde_json::json!([v["a"]]));
    assert_eq!(
        v["two"],
        serde_json::json!([v["b"], v["a"]]),
        "the newest range comes first"
    );
    assert_eq!(
        v["three"],
        serde_json::json!([v["a"], v["b"]]),
        "a repeat moves to the front without a duplicate"
    );
}

#[test]
fn l38_only_four_recent_ranges_are_kept() {
    let v = run_picker_script(
        "const m=make('local');const now=Date.now();const h=3600e3;\n\
         const spans=[[2,1],[3,2],[4,3],[5,4],[6,5]].map(([f,t])=>({from:now-f*h,to:now-t*h}));\n\
         spans.forEach(s=>{m.initPick();m.DT.from=s.from;m.DT.to=s.to;m.applyCustom()});\n\
         const kept=JSON.parse(m.saved['huddle-range-recent']);\n\
         console.log(JSON.stringify({kept,expected:[spans[4],spans[3],spans[2],spans[1]]}));",
    );
    assert_eq!(
        v["kept"], v["expected"],
        "five applies leave the four newest, oldest gone"
    );
}

#[test]
fn l38_a_failed_apply_and_a_quick_range_add_nothing() {
    let v = run_picker_script(
        "const m=make('local');const now=Date.now();const h=3600e3;\n\
         m.initPick();m.DT.from=now-3*h;m.DT.to=now-h;m.applyCustom();\n\
         const before=JSON.parse(m.saved['huddle-range-recent']);\n\
         m.initPick();m.DT.from=now-1000;m.DT.to=now-5000;m.applyCustom();\n\
         m.DT.from=m.earliest()-864e5;m.DT.to=now;m.applyCustom();\n\
         m.setRange('24h');\n\
         console.log(JSON.stringify({before,after:JSON.parse(m.saved['huddle-range-recent']),range:m.HIST.range}));",
    );
    assert_eq!(
        v["after"], v["before"],
        "From after To, From before earliest and a quick range add nothing"
    );
    assert_eq!(v["range"], "24h");
}

#[test]
fn l38_a_recent_range_applies_on_click() {
    let v = run_picker_script(
        "const from=Date.UTC(2026,10,14,8,0),to=Date.UTC(2026,10,14,10,0),oldFrom=Date.now()-200*864e5,oldTo=oldFrom+3600e3;\n\
         const m=make('utc',{'huddle-range-recent':JSON.stringify([{from:from,to:to},{from:oldFrom,to:oldTo}])});\n\
         m.HIST.picking=true;m.renderRangeBar();const html=m.els['#rangebar'].html;\n\
         const listed=html.includes('Recently used absolute ranges')&&html.includes('14 Nov 08:00 to 14 Nov 10:00');\n\
         const click=i=>m.rangeClick({target:{closest:s=>s==='[data-rr]'?{dataset:{rr:String(i)}}:null}});\n\
         click(0);\n\
         const applied={range:m.HIST.range,from:m.HIST.from,to:m.HIST.to,query:m.rangeQuery(),stored:JSON.parse(m.saved['huddle-range-recent']),picking:m.HIST.picking};\n\
         m.HIST.picking=true;m.renderRangeBar();m.els['#rerr'].html='';click(1);\n\
         const rejected={err:m.els['#rerr'].html,range:m.HIST.range,from:m.HIST.from,to:m.HIST.to,stored:JSON.parse(m.saved['huddle-range-recent'])};\n\
         console.log(JSON.stringify({listed,applied,rejected,from,to,oldFrom,oldTo}));",
    );
    assert_eq!(v["listed"], true, "the panel lists the stored ranges");
    let applied = &v["applied"];
    assert_eq!(applied["range"], "custom");
    assert_eq!(applied["from"], v["from"]);
    assert_eq!(applied["to"], v["to"]);
    let query = format!("from={}&to={}&tz_offset_min=0", v["from"], v["to"]);
    assert_eq!(
        applied["query"],
        query.as_str(),
        "the same query shape as Apply"
    );
    assert_eq!(
        applied["stored"],
        serde_json::json!([
            {"from": v["from"], "to": v["to"]},
            {"from": v["oldFrom"], "to": v["oldTo"]}
        ])
    );
    let rejected = &v["rejected"];
    assert!(
        rejected["err"]
            .as_str()
            .expect("error line")
            .contains("keeps 90 days"),
        "a row older than the kept history shows the error"
    );
    assert_eq!(rejected["range"], "custom", "the old row applies nothing");
    assert_eq!(rejected["from"], v["from"]);
    assert_eq!(rejected["to"], v["to"]);
    assert_eq!(
        rejected["stored"], applied["stored"],
        "the store is untouched"
    );
}

#[test]
fn l38_a_blocked_or_bad_store_is_an_empty_list() {
    let v = run_picker_script(
        "const blocked=make('local',null,{getItem:()=>{throw new Error('blocked')},setItem:()=>{throw new Error('blocked')}});\n\
         const bad=make('local',{'huddle-range-recent':'not json'});\n\
         const empty=make('local',{'huddle-range-recent':null});\n\
         const clean=m=>{m.HIST.picking=true;m.renderRangeBar();return !m.els['#rangebar'].html.includes('Recently used absolute ranges')};\n\
         const rows={blocked:clean(blocked),bad:clean(bad),empty:clean(empty)};\n\
         blocked.initPick();blocked.DT.from=Date.now()-3600e3;blocked.DT.to=Date.now()-1800e3;\n\
         let threw='no';try{blocked.applyCustom()}catch(e){threw='yes'}\n\
         console.log(JSON.stringify({rows,lists:{blocked:blocked.recentRanges(),bad:bad.recentRanges(),empty:empty.recentRanges()},threw,range:blocked.HIST.range,query:blocked.rangeQuery()}));",
    );
    assert_eq!(
        v["rows"],
        serde_json::json!({"blocked":true,"bad":true,"empty":true}),
        "no rows render from any bad store"
    );
    assert_eq!(v["lists"]["blocked"], serde_json::json!([]));
    assert_eq!(v["lists"]["bad"], serde_json::json!([]));
    assert_eq!(v["lists"]["empty"], serde_json::json!([]));
    assert_eq!(v["threw"], "no", "a throwing store does not stop Apply");
    assert_eq!(v["range"], "custom");
    let query = v["query"].as_str().expect("query");
    assert!(
        query.starts_with("from=")
            && query.contains("&to=")
            && query.ends_with("&tz_offset_min=120"),
        "{query}"
    );
}

#[test]
fn l38_the_zone_lives_in_the_panel_footer() {
    assert!(!PAGE.contains("tzbar"), "the header switch is gone");
    assert!(
        PAGE.contains("id=\"tzfoot\""),
        "the footer lives in the panel"
    );
    let v = run_picker_script(
        "const out={};\n\
         for(const zone of ['local','utc']){const m=make(zone);\n\
          m.HIST.picking=true;m.renderRangeBar();const html=m.els['#rangebar'].html;\n\
          const name=Intl.DateTimeFormat().resolvedOptions().timeZone||'';\n\
          out[zone]={hasLocal:html.includes('Local (UTC+2)'),hasUTC:html.includes('>UTC</button>'),\n\
           localOn:html.includes('data-tz=\"local\" aria-pressed=\"true\"'),utcOn:html.includes('data-tz=\"utc\" aria-pressed=\"true\"'),\n\
           zone:name,zoneShown:name?html.includes(name):null};\n\
          m.rangeClick({target:{closest:s=>s==='[data-tz]'?{dataset:{tz:zone==='local'?'utc':'local'}}:null}});\n\
          out[zone].stored=m.saved['huddle-tz'];out[zone].query=m.rangeQuery();out[zone].picking=m.HIST.picking}\n\
         const shut=make('local');let bootThrew='no';try{shut.renderTzBar()}catch(e){bootThrew='yes'}\n\
         out.boot={bootThrew,html:shut.els['#rangebar'].html};\n\
         console.log(JSON.stringify(out));",
    );
    for zone in ["local", "utc"] {
        let side = &v[zone];
        assert_eq!(
            side["hasLocal"], true,
            "{zone}: the Local button shows the zone and offset"
        );
        assert_eq!(side["hasUTC"], true, "{zone}: the UTC button shows");
        assert_eq!(
            side["localOn"],
            zone == "local",
            "{zone}: the current zone is pressed"
        );
        assert_eq!(
            side["utcOn"],
            zone == "utc",
            "{zone}: the other zone is not pressed"
        );
        if side["zone"].as_str().is_some_and(|z| !z.is_empty()) {
            assert_eq!(
                side["zoneShown"], true,
                "{zone}: the browser zone name shows"
            );
        }
        assert_eq!(
            side["picking"], false,
            "{zone}: choosing re-renders and closes like Apply"
        );
    }
    assert_eq!(v["local"]["stored"], "utc");
    assert_eq!(
        v["local"]["query"], "range=15m&tz_offset_min=0",
        "choosing UTC refetches at offset 0"
    );
    assert_eq!(v["utc"]["stored"], "local");
    assert_eq!(v["utc"]["query"], "range=15m&tz_offset_min=120");
    assert_eq!(
        v["boot"]["bootThrew"], "no",
        "renderTzBar with the panel shut is a no-op"
    );
    assert_eq!(v["boot"]["html"], "");
}

#[test]
fn l38_the_panel_flips_to_the_right_edge_when_it_would_clip() {
    let css = include_str!("../src/dashboard/style.css");
    assert!(
        css.contains(".rangepop.right{left:auto;right:0}"),
        "the panel hangs from the button's right corner"
    );
    assert!(
        css.contains(".rangepop,.rangepop.right{position:fixed"),
        "the phone rule keeps the full-width panel"
    );
    let render = PAGE
        .split("function renderRangeBar(){")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect("renderRangeBar");
    assert!(
        render.contains("getBoundingClientRect().right>innerWidth-8")
            && render.contains("classList.add('right')"),
        "renderRangeBar flips the panel when it would pass the right edge: {render}"
    );
}

/// T: 2026-11-14T12:00:00Z, the fixed `Date.now` the shift tests run at.
const L39_T: i64 = 1_794_657_600_000;
const L39_HOUR: i64 = 3_600_000;
const L39_DAY: i64 = 86_400_000;

#[test]
fn l39_shift_back_moves_a_quick_range_by_its_own_length() {
    let v = run_picker_script(
        "const m=make('local');const T=Date.UTC(2026,10,14,12,0);Date.now=()=>T;\n\
         m.HIST.range='24h';\n\
         const r=m.shiftedRange(-1);\n\
         m.rangeClick({target:{closest:s=>s.includes('#rshl')?{id:'rshl'}:null}});\n\
         console.log(JSON.stringify({r,range:m.HIST.range,from:m.HIST.from,to:m.HIST.to,\n\
          query:m.rangeQuery(),stored:m.saved['huddle-range'],\n\
          custom:JSON.parse(m.saved['huddle-range-custom']??'null'),recent:m.saved['huddle-range-recent']??null,\n\
          bar:m.els['#rangebar'].html.includes('id=\"rshl\"')}));",
    );
    let from = L39_T - 48 * L39_HOUR;
    let to = L39_T - 24 * L39_HOUR;
    assert_eq!(
        v["r"],
        serde_json::json!({"from": from, "to": to}),
        "« moves a 24h range back by its own length"
    );
    assert_eq!(v["range"], "custom", "the shift makes the range custom");
    assert_eq!(v["from"], from);
    assert_eq!(v["to"], to);
    assert_eq!(
        v["query"],
        format!("from={from}&to={to}&tz_offset_min=120"),
        "the shift applies as the same custom query"
    );
    assert_eq!(v["stored"], "custom");
    assert_eq!(v["custom"], serde_json::json!({"from": from, "to": to}));
    assert_eq!(v["bar"], true, "the re-rendered bar holds the buttons");
}

#[test]
fn l39_shift_forward_is_off_when_the_range_ends_at_now() {
    let v = run_picker_script(
        "const m=make('local');const T=Date.UTC(2026,10,14,12,0);Date.now=()=>T;\n\
         const tag=(h,id)=>{const x=h.match(new RegExp('<button[^>]*id=\"'+id+'\"[^>]*>'));return x?x[0]:''};\n\
         const states={};\n\
         for(const [k] of m.RANGES){m.HIST.range=k;m.renderRangeBar();const h=m.els['#rangebar'].html;\n\
          states[k]={shr:tag(h,'rshr').includes('disabled'),shl:tag(h,'rshl').includes('disabled')}}\n\
         m.HIST.range='custom';m.HIST.from=T-4*3600e3;m.HIST.to=T-2*3600e3;m.renderRangeBar();\n\
         const earlierOff=tag(m.els['#rangebar'].html,'rshr').includes('disabled');\n\
         m.els['#rshr']={disabled:true,focus(){m.log.push('focus rshr')}};\n\
         m.rangeClick({target:{closest:s=>s.includes('#rshr')?{id:'rshr'}:null}});\n\
         const stopped={from:m.HIST.from,to:m.HIST.to,focus:m.log[m.log.length-1]};\n\
         m.HIST.from=T-6*3600e3;m.HIST.to=T-4*3600e3;m.els['#rshr'].disabled=false;\n\
         m.rangeClick({target:{closest:s=>s.includes('#rshr')?{id:'rshr'}:null}});\n\
         const kept={from:m.HIST.from,to:m.HIST.to,focus:m.log[m.log.length-1]};\n\
         m.HIST.from=T-2*3600e3;m.HIST.to=T;\n\
         m.rangeClick({target:{closest:s=>s.includes('#rshr')?{id:'rshr'}:null}});\n\
         const refused=m.HIST.from===T-2*3600e3&&m.HIST.to===T;\n\
         console.log(JSON.stringify({states,earlierOff,stopped,kept,refused}));",
    );
    for key in ["15m", "1h", "24h", "7d", "30d", "90d"] {
        assert_eq!(
            v["states"][key]["shr"], true,
            "{key}: » is off while the range ends at now"
        );
        assert_eq!(
            v["states"][key]["shl"],
            key == "90d",
            "{key}: « is on until the range starts at the kept history"
        );
    }
    assert_eq!(
        v["earlierOff"], false,
        "an earlier custom range shifts forward"
    );
    assert_eq!(
        v["stopped"],
        serde_json::json!({"from": L39_T-2*L39_HOUR, "to": L39_T, "focus": "focus mb-range"}),
        "the shift stops at now and focus moves to the time button once » is off"
    );
    assert_eq!(
        v["kept"],
        serde_json::json!({"from": L39_T-4*L39_HOUR, "to": L39_T-2*L39_HOUR, "focus": "focus rshr"}),
        "focus stays on » while it stays usable"
    );
    assert_eq!(
        v["refused"], true,
        "a range already ending at now shifts nowhere"
    );
}

#[test]
fn l39_shift_back_stops_at_the_earliest_kept_history() {
    let v = run_picker_script(
        "const m=make('local');const T=Date.UTC(2026,10,14,12,0);Date.now=()=>T;\n\
         const tag=(h,id)=>{const x=h.match(new RegExp('<button[^>]*id=\"'+id+'\"[^>]*>'));return x?x[0]:''};\n\
         m.HIST.keep=7;m.HIST.range='7d';\n\
         m.renderRangeBar();\n\
         const quickBtn=tag(m.els['#rangebar'].html,'rshl').includes('disabled');\n\
         m.HIST.range='custom';m.HIST.from=T-5*864e5;m.HIST.to=T-864e5;\n\
         const partial=m.shiftedRange(-1);\n\
         console.log(JSON.stringify({quickBtn,partial}));",
    );
    assert_eq!(
        v["quickBtn"], true,
        "a 7d range with 7 kept days renders « disabled"
    );
    assert_eq!(
        v["partial"],
        serde_json::json!({"from": L39_T-7*L39_DAY, "to": L39_T-3*L39_DAY}),
        "the shift stops at earliest() and keeps its length"
    );
}

#[test]
fn l39_zoom_out_doubles_the_range_around_its_centre() {
    let v = run_picker_script(
        "const m=make('local');const T=Date.UTC(2026,10,14,12,0);Date.now=()=>T;\n\
         const tag=(h,id)=>{const x=h.match(new RegExp('<button[^>]*id=\"'+id+'\"[^>]*>'));return x?x[0]:''};\n\
         m.HIST.range='24h';\n\
         const quick=m.zoomedRange();\n\
         m.HIST.range='custom';m.HIST.from=T-3*3600e3;m.HIST.to=T-3600e3;\n\
         const past=m.zoomedRange();\n\
         m.HIST.from=T-1001;m.HIST.to=T;\n\
         const rounded=m.zoomedRange();\n\
         m.HIST.keep=7;m.HIST.from=T-7*864e5;m.HIST.to=T;m.renderRangeBar();\n\
         const allOff=tag(m.els['#rangebar'].html,'rzoom').includes('disabled');\n\
         console.log(JSON.stringify({quick,past,rounded,allOff}));",
    );
    assert_eq!(
        v["quick"],
        serde_json::json!({"from": L39_T-36*L39_HOUR, "to": L39_T}),
        "a range touching now doubles back and stays at now"
    );
    assert_eq!(
        v["past"],
        serde_json::json!({"from": L39_T-4*L39_HOUR, "to": L39_T})
    );
    assert_eq!(
        v["rounded"],
        serde_json::json!({"from": L39_T-1501, "to": L39_T}),
        "a half-millisecond centre rounds to whole milliseconds"
    );
    assert_eq!(
        v["allOff"], true,
        "a range covering all kept history disables zoom out"
    );
}

#[test]
fn l39_a_shifted_range_survives_a_reload() {
    let v = run_picker_script(
        "const m=make('local');const T=Date.UTC(2026,10,14,12,0);Date.now=()=>T;\n\
         m.HIST.range='24h';\n\
         m.rangeClick({target:{closest:s=>s.includes('#rshl')?{id:'rshl'}:null}});\n\
         const savedRange=m.saved['huddle-range'],savedCustom=m.saved['huddle-range-custom'];\n\
         const m2=make('local',{'huddle-range':savedRange,'huddle-range-custom':savedCustom});\n\
         console.log(JSON.stringify({savedRange,range:m2.HIST.range,from:m2.HIST.from,to:m2.HIST.to,\n\
          match:m2.HIST.from===m.HIST.from&&m2.HIST.to===m.HIST.to}));",
    );
    assert_eq!(
        v["savedRange"], "custom",
        "the store holds huddle-range=custom"
    );
    assert_eq!(v["range"], "custom");
    assert_eq!(v["from"], L39_T - 48 * L39_HOUR);
    assert_eq!(v["to"], L39_T - 24 * L39_HOUR);
    assert_eq!(v["match"], true, "loading the store gives the same HIST");
}

#[test]
fn l39_a_shift_adds_nothing_to_recent_ranges() {
    let v = run_picker_script(
        "const m=make('local');const T=Date.UTC(2026,10,14,12,0);Date.now=()=>T;\n\
         m.HIST.range='24h';\n\
         m.rangeClick({target:{closest:s=>s.includes('#rshl')?{id:'rshl'}:null}});\n\
         const afterShift=m.saved['huddle-range-recent']??null;\n\
         m.initPick();m.DT.from=T-3*3600e3;m.DT.to=T-2*3600e3;m.applyCustom();\n\
         const afterApply=JSON.parse(m.saved['huddle-range-recent']??'null');\n\
         console.log(JSON.stringify({afterShift,afterApply}));",
    );
    assert_eq!(
        v["afterShift"],
        serde_json::value::Value::Null,
        "a shift stores no recent range"
    );
    assert_eq!(
        v["afterApply"],
        serde_json::json!([{"from": L39_T-3*L39_HOUR, "to": L39_T-2*L39_HOUR}]),
        "a plain Apply still does"
    );
}

#[test]
fn l39_the_buttons_are_labelled_and_stay_in_the_bar() {
    for label in ["Shift range back", "Shift range forward", "Zoom out"] {
        assert!(PAGE.contains(&format!("'{label}'")), "{label} is labelled");
    }
    assert!(
        PAGE.contains("aria-label=\"${lab}\" title=\"${lab}\""),
        "the buttons carry the label as both aria-label and title"
    );
    let pos = |s: &str| PAGE.find(s).unwrap_or_else(|| panic!("missing {s}"));
    assert!(
        pos("rs('rshl'") < pos("id=\"mb-range\"")
            && pos("id=\"mb-range\"") < pos("rs('rshr'")
            && pos("rs('rshr'") < pos("rs('rzoom'"),
        "the buttons sit around the time button"
    );
    let css = include_str!("../src/dashboard/style.css");
    assert!(
        css.contains("#rshl{border-radius:8px 0 0 8px}"),
        "the first button rounds the group's left edge"
    );
    assert!(
        css.contains(".rfnow.off,.rfnow.off:hover{"),
        "a disabled shift button reads inert like the refresh button"
    );
    assert!(
        css.contains(".refbar,.rfnow,.rangebar,.mchev{flex:none}"),
        "the buttons keep their size on a phone"
    );
    assert!(
        css.contains(".ctlgroup .rangebar .mval{max-width:11ch}"),
        "the time label shrinks first at phone width"
    );
    let v = run_picker_script(
        "const m=make('local');m.HIST.picking=true;m.renderRangeBar();const h=m.els['#rangebar'].html;\n\
         const labels=['Shift range back','Shift range forward','Zoom out'].map(l=>h.includes('aria-label=\"'+l+'\"'));\n\
         const order=['id=\"rshl\"','id=\"mb-range\"','id=\"rshr\"','id=\"rzoom\"'].map(s=>h.indexOf(s));\n\
         console.log(JSON.stringify({labels,order}));",
    );
    assert_eq!(v["labels"], serde_json::json!([true, true, true]));
    let order: Vec<i64> = v["order"]
        .as_array()
        .expect("order")
        .iter()
        .map(|x| x.as_i64().expect("position"))
        .collect();
    assert!(
        order.iter().all(|p| *p >= 0) && order.windows(2).all(|w| w[0] < w[1]),
        "the bar renders «, the time button, » and zoom out in order: {order:?}"
    );
}

/// Runs the page's session mapping and its snapshot entry point in bun. `body` sees
/// `run(snapshot)`, which returns the sessions and worktrees the page ends up with.
fn run_machine_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let build = serde_json::to_string(page_between(
        "function buildSessions(){",
        "function buildRequests(){",
    ))
    .expect("block");
    let entry = serde_json::to_string(page_between("function onSnapshot(s){", "\n")).expect("line");
    let script = format!(
        "const num=v=>typeof v==='number'&&isFinite(v)?v:null,arr=v=>Array.isArray(v)?v:[];\n\
         let SNAP={{}},SESS=[],AGENTS=[],MACH=null,HAVE_RECENT=false,OFFSET=0,LOST=false,seen=null;\n\
         const update=s=>{{SNAP=s;buildSessions();seen={{sessions:SESS.map(s=>[s.id,s.state,s.waitingSince]),worktrees:SNAP.worktrees}}}};\n\
         eval({build}+{entry}+';globalThis.onSnapshot=onSnapshot;globalThis.buildSessions=buildSessions');\n\
         const run=s=>{{onSnapshot(s);return seen}};\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn l30_the_page_renders_the_same_from_machine_and_snapshot_events() {
    let v = run_machine_script(
        "const sessions=[{id:'s1',state:'your_turn',state_since_ms:5},{id:'s2',state:'needs_you',state_since_ms:9}];\n\
         const worktrees=[{path:'/w'}];\n\
         const inFlight=[{id:1,session:'s1'}];\n\
         const full=run({now_ms:1,in_flight:inFlight,sessions,worktrees});\n\
         MACH={sessions,worktrees};\n\
         const stream=run({now_ms:1,in_flight:inFlight});\n\
         const idle=run({now_ms:2,in_flight:[]});\n\
         console.log(JSON.stringify({same:JSON.stringify(full)===JSON.stringify(stream),s1:stream.sessions[0],idle:idle.sessions[0]}));",
    );
    assert_eq!(
        v["same"], true,
        "a stream snapshot and a /state snapshot build the same page"
    );
    assert_eq!(v["s1"], serde_json::json!(["s1", "working", null]));
    assert_eq!(v["idle"], serde_json::json!(["s1", "your_turn", 5]));
}

#[test]
fn l32_an_evicted_page_polls_instead_of_reconnecting() {
    let v = run_refresh_script(
        "const a=make(store('rt'));a.rf.start();a.streams[0].cb.ok();\n\
         const state0=a.calls.state;\n\
         a.streams[0].cb.evicted();\n\
         a.clock.advance(30000);\n\
         console.log(JSON.stringify({opened:a.streams.length,closed:a.streams[0].closed,polls:a.calls.state-state0,label:a.rf.label()}));",
    );
    assert_eq!(v["opened"], 1, "no stream is opened after the eviction");
    assert_eq!(v["closed"], true, "the evicted stream is closed");
    assert_eq!(v["polls"], 6, "a poll runs every 5 s for 30 s");
    assert_eq!(
        v["label"], "Realtime",
        "the page does not claim to reconnect"
    );
}

const FIELD_KEYS: &str = "const key=(m,k,id)=>{let stop=0;const e={key:k,target:{closest:q=>q==='[data-dtf]'?{dataset:{dtf:id}}:q==='#rpanel'?{}:null},preventDefault(){stop=1},stopPropagation(){}};m.keys.forEach(f=>f(e));return stop};\n";

#[test]
fn l79_the_fields_are_text_inputs_with_labels_and_messages() {
    for part in [
        "<label class=\"dtl\" for=\"${id}\">",
        "type=\"text\" inputmode=\"numeric\"",
        "aria-invalid=\"${!!e}\"",
        "aria-describedby=\"${id}e\"",
    ] {
        assert!(PAGE.contains(part), "{part}");
    }
    assert!(
        !PAGE.contains("type=\"date\"") && !PAGE.contains("type=\"datetime-local\""),
        "no native date input"
    );
}

#[test]
fn l79_the_parser_reads_each_form_and_names_each_fault() {
    let v = run_picker_script(
        "const m=make('utc');const t=(s,e)=>{const r=m.parseDT(s,e);return r.t!==undefined?r.t:r.e};\n\
         const ok={full:t('2026-11-14 10:05'),tee:t('2026-11-14T10:05'),from:t('2026-11-14'),to:t('2026-11-14',true),short:t('2026-1-4 7:05'),leap:t('2024-02-29'),dec:t('2026-12-31 23:59')};\n\
         const bad={};for(const s of ['','tomorrow','14/11/2026','2026-11-14 10:5','2026-11-14 10','2026-11-14 10:05:30','26-11-14','2026-11-14 ab:cd'])bad.format=(bad.format||[]).concat(t(s));\n\
         for(const s of ['2026-13-01','2026-00-10','2026-11-00','2026-02-30','2026-04-31','2025-02-29','2100-02-29'])bad.day=(bad.day||[]).concat(t(s));\n\
         for(const s of ['2026-11-14 24:00','2026-11-14 10:60'])bad.time=(bad.time||[]).concat(t(s));\n\
         console.log(JSON.stringify({ok,bad}));",
    );
    let at = |y, mo, d, h, mi| serde_json::json!(chrono_ms(y, mo, d, h, mi));
    assert_eq!(v["ok"]["full"], at(2026, 11, 14, 10, 5));
    assert_eq!(
        v["ok"]["tee"],
        at(2026, 11, 14, 10, 5),
        "a T is read as the space"
    );
    assert_eq!(
        v["ok"]["from"],
        at(2026, 11, 14, 0, 0),
        "a lone day starts at 00:00"
    );
    assert_eq!(
        v["ok"]["to"],
        at(2026, 11, 14, 23, 59),
        "a lone end day ends at 23:59"
    );
    assert_eq!(
        v["ok"]["short"],
        at(2026, 1, 4, 7, 5),
        "single-digit month, day and hour"
    );
    assert_eq!(
        v["ok"]["leap"],
        at(2024, 2, 29, 0, 0),
        "29 February in a leap year"
    );
    assert_eq!(v["ok"]["dec"], at(2026, 12, 31, 23, 59));
    let all = |k: &str, msg: &str, n: usize| {
        let list = v["bad"][k].as_array().expect("list");
        assert_eq!(list.len(), n, "{k}");
        assert!(list.iter().all(|x| x == msg), "{k}: {list:?}");
    };
    all("format", "Use YYYY-MM-DD HH:MM", 8);
    all("day", "That day does not exist", 7);
    all("time", "That time does not exist", 2);
}

/// Milliseconds since the epoch of a UTC wall-clock time (days from civil date).
fn chrono_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> i64 {
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    ((days * 24 + h) * 60 + mi) * 60_000
}

#[test]
fn l79_a_local_time_that_does_not_exist_moves_forward_and_a_repeated_one_takes_the_later() {
    let v = run_picker_script_in(
        "Europe/Berlin",
        "const m=make('local');const t=s=>m.parseDT(s).t;\n\
         console.log(JSON.stringify({gap:t('2026-03-29 02:30'),before:t('2026-03-29 01:59'),after:t('2026-03-29 03:00'),fold:t('2026-10-25 02:30'),foldEarly:t('2026-10-25 01:59'),foldLate:t('2026-10-25 03:00')}));",
    );
    let at = |y, mo, d, h, mi| serde_json::json!(chrono_ms(y, mo, d, h, mi));
    assert_eq!(
        v["gap"],
        at(2026, 3, 29, 1, 30),
        "02:30 does not exist: it reads as 03:30 CEST"
    );
    assert_eq!(v["before"], at(2026, 3, 29, 0, 59));
    assert_eq!(v["after"], at(2026, 3, 29, 1, 0));
    assert_eq!(
        v["fold"],
        at(2026, 10, 25, 1, 30),
        "02:30 happens twice: the later one, CET"
    );
    assert_eq!(v["foldEarly"], at(2026, 10, 24, 23, 59));
    assert_eq!(v["foldLate"], at(2026, 10, 25, 2, 0));
}

#[test]
fn l79_typing_a_valid_time_moves_the_grid_and_a_pick_rewrites_the_field() {
    let v = run_picker_script(
        "const m=make('local');m.HIST.picking=true;m.initPick();\n\
         const now=Date.now(),target=now-10*864e5-5*60e3;\n\
         const text=m.dtText(target).slice(0,15)+'0';\n\
         m.dtType('from',text,text.length);\n\
         const typed={from:m.DT.from,text:m.DT.tx.from,month:[m.DT.y,m.DT.m],err:m.DT.er.from,html:m.els['#rangebar'].html};\n\
         m.MENUS.dth.pick('3');\n\
         const picked={from:m.DT.from,text:m.DT.tx.from,html:m.els['#rangebar'].html};\n\
         const d=new Date(m.DT.from+2*36e5);\n\
         m.pickClick({target:{closest:q=>q==='[data-day]'?{dataset:{day:String(d.getUTCDate())}}:null}});\n\
         const clicked={text:m.DT.tx.from};\n\
         console.log(JSON.stringify({typed,picked,clicked,text,expect:m.parseDT(text).t,hour:m.dtText(m.DT.from)}));",
    );
    assert_eq!(
        v["typed"]["from"], v["expect"],
        "a valid text moves the range"
    );
    assert_eq!(
        v["typed"]["text"], v["text"],
        "the field keeps what was typed"
    );
    assert_eq!(v["typed"]["err"], "");
    let html = v["typed"]["html"].as_str().expect("html");
    assert!(html.contains(&format!("value=\"{}\"", v["text"].as_str().expect("text"))));
    assert!(html.contains("aria-invalid=\"false\""));
    let picked = v["picked"]["text"].as_str().expect("picked");
    assert!(
        picked.contains(" 03:"),
        "the hour menu rewrote the field: {picked}"
    );
    assert!(
        v["picked"]["html"]
            .as_str()
            .expect("html")
            .contains(&format!("value=\"{picked}\""))
    );
    assert_eq!(
        v["clicked"]["text"], v["hour"],
        "a day click rewrites the field from the range"
    );
}

#[test]
fn l79_invalid_text_shows_one_message_disables_apply_and_keeps_the_range() {
    let v = run_picker_script(
        "const m=make('local');m.HIST.picking=true;m.initPick();\n\
         const from0=m.DT.from,to0=m.DT.to,html=()=>m.els['#rangebar'].html;\n\
         m.dtType('from','2026-02-30 10:00',16);\n\
         const day={from:m.DT.from,ok:m.dtOk(),err:m.dtErr('from'),html:html()};\n\
         m.dtType('from','next week',9);\n\
         const fmt={err:m.dtErr('from')};\n\
         m.dtType('from','2001-01-01 00:00',16);\n\
         const old={err:m.dtErr('from'),from:m.DT.from};\n\
         m.dtType('from',m.dtText(to0-3600e3),16);\n\
         m.dtType('to',m.dtText(to0-7200e3),16);\n\
         const after={err:m.dtErr('from'),ok:m.dtOk()};\n\
         m.dtType('to','',0);\n\
         const empty={ok:m.dtOk(),html:html()};\n\
         m.dtType('from','',0);\n\
         console.log(JSON.stringify({from0,to0,day,fmt,old,after,empty,blurred:html()}));",
    );
    assert_eq!(
        v["day"]["from"], v["from0"],
        "the grid keeps its last valid range"
    );
    assert_eq!(v["day"]["ok"], false);
    assert_eq!(v["day"]["err"], "That day does not exist");
    let day = v["day"]["html"].as_str().expect("html");
    assert!(day.contains("aria-invalid=\"true\""));
    assert!(day.contains(">That day does not exist</div>"));
    assert!(day.contains("id=\"rapply\" disabled"), "Apply is disabled");
    assert_eq!(v["fmt"]["err"], "Use YYYY-MM-DD HH:MM");
    assert_eq!(v["old"]["err"], "Older than the kept history");
    assert_eq!(v["old"]["from"], v["from0"]);
    assert_eq!(v["after"]["err"], "Start is after end");
    assert_eq!(v["after"]["ok"], false);
    assert_eq!(v["empty"]["ok"], false, "an empty field is not valid");
    let empty = v["empty"]["html"].as_str().expect("html");
    assert!(
        empty.contains("<div class=\"rerr\" id=\"rtoe\"></div>"),
        "no message while the empty field has the focus"
    );
}

#[test]
fn l79_enter_applies_a_valid_pair_and_escape_restores_the_last_valid_text() {
    let v = run_picker_script(
        &[FIELD_KEYS, "const m=make('local');m.HIST.picking=true;m.initPick();\n\
         const now=Date.now();\n\
         m.dtType('from',m.dtText(now-5*3600e3),16);\n\
         const good=m.DT.tx.from;\n\
         m.dtType('from','nonsense',8);\n\
         const enterBad=key(m,'Enter','from');const stillOpen=m.HIST.picking,rangeBad=m.HIST.range;\n\
         const esc=key(m,'Escape','from');\n\
         const restored={text:m.DT.tx.from,err:m.DT.er.from,open:m.HIST.picking,swallowed:esc};\n\
         const closeEsc=key(m,'Escape','from');const closed=m.HIST.picking;\n\
         m.HIST.picking=true;m.initPick();m.dtType('from',m.dtText(now-5*3600e3),16);\n\
         key(m,'Enter','from');\n\
         console.log(JSON.stringify({good,enterBad,stillOpen,rangeBad,restored,closed,closeEsc,range:m.HIST.range,from:m.HIST.from,expect:m.parseDT(good).t,picking:m.HIST.picking}));"].concat(),
    );
    assert_eq!(v["stillOpen"], true, "Enter on a bad field applies nothing");
    assert_ne!(v["rangeBad"], "custom");
    assert_eq!(
        v["restored"]["text"], v["good"],
        "Escape restores the last valid text"
    );
    assert_eq!(v["restored"]["err"], "");
    assert_eq!(
        v["restored"]["open"], true,
        "Escape on a changed field keeps the panel open"
    );
    assert_eq!(
        v["closed"], false,
        "Escape on an unchanged field closes the panel"
    );
    assert_eq!(v["range"], "custom", "Enter with both fields valid applies");
    assert_eq!(v["from"], v["expect"]);
    assert_eq!(v["picking"], false);
}

fn harnesses_page() -> &'static str {
    page_between("PAGES.harnesses=", "const wirePill")
}

#[test]
fn x2_page_has_two_groups() {
    let page = harnesses_page();
    assert!(page.contains("Installed ("), "{page}");
    assert!(PAGE.contains("Not installed (${NOTI.length})"));
    assert!(
        PAGE.contains("<details class=\"fold nf\" data-keep=\"harn-nf\""),
        "the not installed group folds"
    );
    assert!(page.contains("No harness is installed."));
    assert!(page.contains("flags not yet run"));
}

#[test]
fn x2_page_words_are_plain() {
    // Each phrase is built from parts so this file never holds the old wording itself.
    for words in [
        ["Fails", "to", "start"],
        ["Not", "on", "PATH"],
        ["Unverified", "", ""],
        ["free", "text", ""],
        ["needs", "attention", ""],
        ["Needs", "attention", ""],
    ] {
        let word = words.join(" ");
        let word = word.trim();
        assert!(!PAGE.contains(word), "the page says {word}");
    }
    let page = harnesses_page();
    assert!(page.contains(
        "A harness takes jobs when it is installed. A broken one may fail inside the job."
    ));
    assert!(page.contains("Running jobs"));
    for word in ["structured", "extracted", "plain text"] {
        assert!(page.contains(word), "the Report legend names {word}");
    }
}

#[test]
fn x2_filter_and_badge_count_installed() {
    let page = harnesses_page();
    for key in [
        "['all','All installed'",
        "['ready','Ready'",
        "['broken','Broken'",
    ] {
        assert!(page.contains(key), "filter {key}");
    }
    assert!(page.contains("INST=") || PAGE.contains("INST="));
    assert!(PAGE.contains("HARN.filter(h=>h.st!=='not_installed')"));
    assert!(PAGE.contains("st:h.status||'not_installed'"));
}

#[test]
fn x2_checked_ago_is_shown() {
    let page = harnesses_page();
    assert!(page.contains("Last checked"));
    assert!(page.contains("HARN.checked"));
    assert!(page.contains("ago"), "the age reads as a duration");
}

#[test]
fn x2_harnesses_page_polls_with_the_hint() {
    let url = page_between("function stateUrl()", "\n");
    assert!(url.contains("harnesses=fresh"), "{url}");
    assert!(url.contains("page==='harnesses'"), "{url}");
    assert!(PAGE.contains("recent=0"), "slim polling stays");
}

/// The spec the X61 examples parse against: three facets, one range key, default sort `-at`.
const X61_SPEC: &str = "{facets:[['status','Status'],['model','Model'],['lane','Provider']],ranges:[['dur','Duration']],sort:'-at'}";

#[test]
fn x61_the_url_round_trips() {
    let v = run_ls_script(&format!(
        "const s={X61_SPEC};\n\
         const z=make();\n\
         const url='status=error&model=a,b&-lane=anthropic&dur=30000..&sort=-dur&range=24h&q=glm';\n\
         const st=z.lparse(url,s);\n\
         console.log(JSON.stringify({{out:z.lformat(st,s),modelIn:st.f.model.in,laneOut:st.f.lane.out,\
           dur:st.r.dur,sort:st.sort,q:st.q,range:st.range,\
           comma:z.lformat(z.lparse('model=a%2Cb&junk=1',s),s),commaVal:z.lparse('model=a%2Cb',s).f.model.in}}));"
    ));
    assert_eq!(
        v["out"], "status=error&model=a,b&-lane=anthropic&dur=30000..&sort=-dur&range=24h&q=glm",
        "the example parses and formats back to the same string"
    );
    assert_eq!(
        v["modelIn"],
        serde_json::json!(["a", "b"]),
        "a comma splits an include list"
    );
    assert_eq!(
        v["laneOut"],
        serde_json::json!(["anthropic"]),
        "-lane excludes"
    );
    assert_eq!(
        v["dur"],
        serde_json::json!([30000, null]),
        "the range keeps its open end"
    );
    assert_eq!(v["sort"], "-dur");
    assert_eq!(v["q"], "glm");
    assert_eq!(v["range"], "24h");
    assert_eq!(
        v["comma"], "model=a%2Cb",
        "a comma inside a value survives; the unknown key is dropped"
    );
    assert_eq!(
        v["commaVal"],
        serde_json::json!(["a,b"]),
        "the comma stays inside the one value"
    );
}

#[test]
fn x61_exclude_and_include_swap_sides() {
    let v = run_ls_script(
        "const s={facets:[['model','Model']],ranges:[],sort:'-at'};\n\
         const z=make();\n\
         const st=z.lparse('',s);\n\
         z.ladd(st,'model','a','in');\n\
         const inOne=JSON.stringify(st.f);\n\
         z.ladd(st,'model','a','out');\n\
         const movedOut=JSON.stringify(st.f);\n\
         z.ladd(st,'model','b','out');\n\
         const two=JSON.stringify(st.f),twoCount=z.lcount(st);\n\
         z.lremove(st,'model','b');\n\
         const oneLeft=JSON.stringify(st.f);\n\
         z.lclear(st);\n\
         console.log(JSON.stringify({inOne,movedOut,two,twoCount,oneLeft,cleared:JSON.stringify(st.f),clearedCount:z.lcount(st)}));",
    );
    assert_eq!(v["inOne"], r#"{"model":{"in":["a"],"out":[]}}"#);
    assert_eq!(
        v["movedOut"], r#"{"model":{"in":[],"out":["a"]}}"#,
        "adding to one side removes the value from the other"
    );
    assert_eq!(v["two"], r#"{"model":{"in":[],"out":["a","b"]}}"#);
    assert_eq!(v["twoCount"], 2, "two chips");
    assert_eq!(v["oneLeft"], r#"{"model":{"in":[],"out":["a"]}}"#);
    assert_eq!(v["cleared"], "{}", "clear empties the chips");
    assert_eq!(v["clearedCount"], 0);
}

#[test]
fn x61_unknown_keys_are_dropped() {
    let v = run_ls_script(&format!(
        "const s={X61_SPEC};\n\
         const z=make();\n\
         const st=z.lparse('foo=1&-foo=2&model=a&-dur=3&dur=1..2&sort=-at&q=&cols=',s);\n\
         console.log(JSON.stringify({{facets:Object.keys(st.f),ranges:Object.keys(st.r),fmt:z.lformat(st,s),q:st.q,sort:st.sort,cols:st.cols}}));"
    ));
    assert_eq!(
        v["facets"],
        serde_json::json!(["model"]),
        "an unknown key and its exclude form are dropped"
    );
    assert_eq!(
        v["ranges"],
        serde_json::json!(["dur"]),
        "the range include stays; an exclude on a range key is dropped"
    );
    assert_eq!(
        v["fmt"], "model=a&dur=1..2",
        "defaults are not written back: the sort matches the spec, q and cols are empty"
    );
    assert_eq!(v["q"], "");
    assert_eq!(v["sort"], "-at");
    assert_eq!(v["cols"], serde_json::json!([]));
}

#[test]
fn x61_server_query_repeats_keys_and_never_joins_values() {
    let v = run_ls_script(
        "const s={facets:[['model','Model']],ranges:[['dur','Duration']],sort:'-at'};\n\
         const z=make();\n\
         const st=z.lparse('model=a,b&-model=c&dur=30000..&q=glm&sort=-dur',s);\n\
         const one=z.lparse('model=a%2Cb',s);\n\
         console.log(JSON.stringify({srv:z.lserver(st),one:z.lserver(one),n:z.lcount(st)}));",
    );
    assert_eq!(
        v["srv"], "model=a&model=b&-model=c&dur=30000..&q=glm&sort=-dur",
        "one key=value pair per value, ranges, q and sort as they are"
    );
    assert_eq!(
        v["one"], "model=a%2Cb",
        "a comma inside a value stays one pair the server never splits"
    );
    assert_eq!(v["n"], 4, "three value chips plus the range chip");
}

#[test]
fn x61_a_range_end_is_optional() {
    let v = run_ls_script(
        "const s={facets:[],ranges:[['dur','Duration']],sort:'-at'};\n\
         const z=make();\n\
         const open=z.lparse('dur=30000..',s);\n\
         const upto=z.lparse('dur=..500',s);\n\
         const both=z.lparse('dur=1..9',s);\n\
         const zero=z.lparse('dur=0..',s);\n\
         console.log(JSON.stringify({open:z.lformat(open,s),openR:open.r.dur,\
           upto:z.lformat(upto,s),uptoR:upto.r.dur,both:z.lformat(both,s),zero:z.lformat(zero,s)}));",
    );
    assert_eq!(v["openR"], serde_json::json!([30000, null]));
    assert_eq!(v["open"], "dur=30000..");
    assert_eq!(v["uptoR"], serde_json::json!([null, 500]));
    assert_eq!(v["upto"], "dur=..500");
    assert_eq!(v["both"], "dur=1..9");
    assert_eq!(v["zero"], "dur=0..", "a zero low end is kept");
}

#[test]
fn x61_list_js_is_joined_after_core_js() {
    let ls = PAGE
        .find("/* ls:start */")
        .expect("list.js is joined into the page");
    let core_end = PAGE
        .find("function laneOfModel")
        .expect("core.js content, whose last helper is laneOfModel");
    let pages = PAGE
        .find("/* needs you:")
        .expect("the page files follow list.js");
    assert!(ls > core_end, "list.js joins right after core.js");
    assert!(ls < pages, "list.js joins before the page files");
    assert!(PAGE.contains("function lparse"), "the codec is in the page");
}

/// `table()` from core.js, the component every list on the page is drawn with.
fn table_fn() -> &'static str {
    let start = PAGE.find("function table(").expect("table()");
    let end = PAGE[start..]
        .find("\n\n/* regions")
        .expect("the regions marker follows table()");
    &PAGE[start..start + end]
}

/// The body of core.js's one document-level click handler, between
/// `document.addEventListener('click',e=>{` and its closing `});`.
fn click_handler() -> &'static str {
    PAGE.split("document.addEventListener('click',e=>{")
        .nth(1)
        .and_then(|s| s.split("\n});").next())
        .expect("core.js holds one document-level click handler")
}

/// Runs `table()` in bun with the page's `esc` and stub `SORT` and `DR`; `body` sees `table`.
fn run_table_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let table = serde_json::to_string(&table_fn()).expect("table");
    let script = format!(
        "const TABLE={table};\n\
         const esc=s=>String(s==null?'':s).replace(/[&<>\"']/g,c=>({{'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}}[c]));\n\
         const SORT={{}},DR=null;\n\
         const table=new Function('esc','SORT','DR',TABLE+';return table')(esc,SORT,DR);\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

/// Runs the click handler in bun on fake events. `body` sees `make(env)`, whose `hit(e)` dispatches
/// into the handler and whose `log` records what it did (`open`, `added`, `set`, `copied`,
/// `closed`). A node is `{tag,attrs,parent,closest(sel),classList}`; `row(attrs)` nests a `td`
/// carrying `attrs` in a `tr[data-open="request:r1"]`. `env` holds `LV`, `page`, `width` and `DR`.
fn run_click_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let handler = serde_json::to_string(&click_handler()).expect("handler");
    let script = format!(
        "const H={handler};\n\
         function make(env){{env=env||{{}};\n\
          const log={{open:[],added:[],set:0,copied:[]}};\n\
          const match1=(n,sel)=>{{\n\
           if(sel.charAt(0)==='#')return n.attrs.id===sel.slice(1);\n\
           const m=/^([a-zA-Z][\\w-]*)?(\\[[^\\]]+\\])?$/.exec(sel);if(!m)return false;\n\
           if(m[1]&&n.tag!==m[1])return false;\n\
           if(m[2]){{const a=m[2].slice(1,-1).split('=')[0];return n.attrs[a]!==undefined}}\n\
           return true}};\n\
          const closest=(n,sel)=>{{for(let x=n;x;x=x.parent)if(sel.split(',').some(s=>match1(x,s.trim())))return x;return null}};\n\
          const N=(tag,attrs,parent)=>{{const n={{tag,attrs:attrs||{{}},parent}};\n\
           n.closest=sel=>closest(n,sel);\n\
           n.classList={{contains:c=>String(n.attrs.class||'').split(/\\s+/).includes(c)}};\n\
           n.dataset={{}};for(const k in n.attrs)if(k.indexOf('data-')===0)n.dataset[k.slice(5).replace(/-([a-z])/g,(m,c)=>c.toUpperCase())]=n.attrs[k];\n\
           return n}};\n\
          const row=attrs=>{{const tr=N('tr',{{'data-open':'request:r1'}});const td=N('td',attrs,tr);return td}};\n\
          const LV=env.LV!==undefined?env.LV:{{requests:{{id:'requests',st:{{}}}}}};\n\
          const stubs={{\n\
           MENU:null,closeMenu(){{}},openMenu(){{}},menuPick(){{}},\n\
           RF:{{nowDisabled:()=>false,now(){{}}}},$:()=>null,\n\
           pickClick:()=>false,rangeClick:()=>false,\n\
           copy:t=>log.copied.push(t),closeDrawer:()=>{{log.closed=(log.closed||0)+1}},\n\
           SORT:{{}},refresh(){{}},DR:env.DR||null,renderDrawer(){{}},\n\
           HT:{{}},F:{{}},$$:()=>[],reqPage(){{}},reqReset(){{}},reqLoad(){{}},window:{{scrollY:0,scrollTo(){{}}}},\n\
           CH:{{}},drawChart(){{}},paint(){{}},loadTotals(){{}},\n\
           openDrawer:k=>log.open.push(k),setTheme(){{}},\n\
           LV,page:env.page||'requests',\n\
           ladd:(st,k,v,mode)=>log.added.push([k,v,mode]),\n\
           lset:()=>{{log.set++}},\n\
           innerWidth:env.width||1280}};\n\
          const names=Object.keys(stubs);\n\
          const hit=new Function(...names,'return (e=>{{'+H+'}})')(...names.map(n=>stubs[n]));\n\
          return {{hit,log,N,row}}}}\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

/// X62: a column may carry `fv`; the cell that holds a filter value filters on click and
/// shift-click or alt-click excludes, without opening the row's drawer.
#[test]
fn x62_a_column_with_fv_renders_data_fv() {
    let v = run_table_script(
        "const cols=[{k:'model',label:'Model',v:x=>x.m,h:r=>esc(r.m)}];\n\
         const plain=table('t1',cols,[{m:'glm-5.3'}],{row:r=>'request:r1'});\n\
         const fv=table('t2',cols.concat([{k:'lane',label:'Provider',fv:r=>['lane',r.lane],h:r=>esc(r.lane)}]),[{m:'glm-5.3',lane:'zai'}],{row:r=>'request:r1'});\n\
         const quoted=table('t3',[{k:'model',label:'Model',fv:r=>['model',r.m],h:r=>esc(r.m)}],[{m:'a\"b'}],{});\n\
         console.log(JSON.stringify({plain,fv,quoted}));",
    );
    let plain = v["plain"].as_str().expect("plain html");
    let fv = v["fv"].as_str().expect("fv html");
    let quoted = v["quoted"].as_str().expect("quoted html");
    assert!(
        !plain.contains("data-fv"),
        "a column without fv renders none: {plain}"
    );
    assert!(
        fv.contains("<td class=\"fv\" data-fv=\"lane:zai\" data-label=\"Provider\">"),
        "an fv column marks its td with the class and key:value: {fv}"
    );
    assert!(
        fv.contains("<td class=\"\" data-label=\"Model\">"),
        "the other columns of the row keep their markup: {fv}"
    );
    assert!(
        fv.contains("tabindex=\"0\" data-open=\"request:r1\""),
        "the row still opens its drawer: {fv}"
    );
    assert!(
        quoted.contains("data-fv=\"model:a&quot;b\""),
        "the value is escaped: {quoted}"
    );
}

#[test]
fn x62_click_adds_an_include_chip_and_shift_click_an_exclude_chip() {
    let v = run_click_script(
        "const m=make({});\n\
         m.hit({target:m.row({'data-fv':'model:glm-5.3'}),shiftKey:false,altKey:false,stopPropagation(){}});\n\
         const plain={added:m.log.added.slice(),set:m.log.set,open:m.log.open.slice()};\n\
         m.hit({target:m.row({'data-fv':'lane:zai'}),shiftKey:true,altKey:false,stopPropagation(){}});\n\
         m.hit({target:m.row({'data-fv':'lane:kimi'}),shiftKey:false,altKey:true,stopPropagation(){}});\n\
         const outs=m.log.added.slice(1);\n\
         const td=m.row({'data-fv':'model:x'});const b=m.N('button',{'data-copy':'sid','class':'cid'},td);\n\
         m.hit({target:b,shiftKey:false,altKey:false,stopPropagation(){}});\n\
         const btn={copied:m.log.copied.slice(),adds:m.log.added.length,open:m.log.open.slice()};\n\
         const sm=make({width:600});\n\
         sm.hit({target:sm.row({'data-fv':'model:glm-5.3'}),shiftKey:false,altKey:false,stopPropagation(){}});\n\
         const narrow={adds:sm.log.added.length,open:sm.log.open.slice()};\n\
         console.log(JSON.stringify({plain,outs,btn,narrow}));",
    );
    assert_eq!(
        v["plain"]["added"],
        serde_json::json!([["model", "glm-5.3", "in"]]),
        "a click adds the include chip"
    );
    assert_eq!(v["plain"]["set"], 1, "the view is written");
    assert_eq!(
        v["plain"]["open"],
        serde_json::json!([]),
        "the drawer stays closed"
    );
    assert_eq!(
        v["outs"],
        serde_json::json!([["lane", "zai", "out"], ["lane", "kimi", "out"]]),
        "shift-click and alt-click exclude"
    );
    assert_eq!(
        v["btn"]["copied"],
        serde_json::json!(["sid"]),
        "the copy chip inside the cell keeps its own action"
    );
    assert_eq!(v["btn"]["adds"], 3, "the button adds no chip");
    assert_eq!(v["btn"]["open"], serde_json::json!([]));
    assert_eq!(v["narrow"]["adds"], 0, "under 720 px a tap adds no chip");
    assert_eq!(
        v["narrow"]["open"],
        serde_json::json!(["request:r1"]),
        "under 720 px a tap still opens the drawer"
    );
}

#[test]
fn x62_a_click_on_a_value_does_not_open_the_drawer() {
    let v = run_click_script(
        "const m=make({});\n\
         m.hit({target:m.row({'data-fv':'session:abc-123'}),shiftKey:false,altKey:false,stopPropagation(){}});\n\
         console.log(JSON.stringify({open:m.log.open,added:m.log.added,set:m.log.set}));",
    );
    assert_eq!(
        v["open"],
        serde_json::json!([]),
        "no drawer for a click on the value"
    );
    assert_eq!(
        v["added"],
        serde_json::json!([["session", "abc-123", "in"]]),
        "the chip is added instead"
    );
    assert_eq!(v["set"], 1, "the view is written once");
}

#[test]
fn x62_a_page_without_a_list_still_opens_the_drawer() {
    let handler = click_handler();
    assert!(
        handler.contains("td[data-fv]"),
        "the click handler knows the filter cells"
    );
    assert!(
        handler.contains("LV[page]"),
        "a cell filters only where the page has a list"
    );
    let v = run_click_script(
        "const m=make({LV:{}});\n\
         m.hit({target:m.row({'data-fv':'model:glm-5.3'}),shiftKey:false,altKey:false,stopPropagation(){}});\n\
         console.log(JSON.stringify({open:m.log.open,adds:m.log.added.length,sets:m.log.set}));",
    );
    assert_eq!(
        v["open"],
        serde_json::json!(["request:r1"]),
        "the row opens as before"
    );
    assert_eq!(v["adds"], 0, "no chip is added");
    assert_eq!(v["sets"], 0, "no list is written");
}

#[test]
fn x62_the_drawer_value_has_plus_and_minus_buttons() {
    let drawer = page_between(" request(id){", "\n provider(id){");
    for call in ["fvBtn('model'", "fvBtn('session'", "fvBtn('lane'"] {
        assert!(drawer.contains(call), "the request drawer renders {call}");
    }
    let helper = page_between("const fvBtn=", "\n");
    assert!(
        helper.contains("data-lo=") && helper.contains("data-lx="),
        "the pair reuses X61's pick attributes: {helper}"
    );
    assert!(
        helper.contains("LV[page]?"),
        "the buttons render only where the page has a list: {helper}"
    );
}

/// The requests page stubs: the names `pages/requests.js` and `pages/errors.js` read outside
/// themselves. The real list codec (the `ls:start`..`ls:end` block of list.js) is loaded too, so
/// the queries the tests assert are the ones the joined page builds.
const REQUESTS_STUBS: &str = r#"const num=v=>typeof v==='number'&&isFinite(v)?v:null;
const arr=v=>Array.isArray(v)?v:[];
const n0=v=>num(v)||0;
const fmt=n=>num(n)==null?'—':n>=1e6?(n/1e6).toFixed(n>=1e7?0:1)+'M':n>=1e3?(n/1e3).toFixed(n>=1e4?0:1)+'k':String(Math.round(n));
const esc=s=>String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const NA='<span class="faint">—</span>';
const when=()=>'5 Nov 01:00';
const clock=()=>'01:00:00';
const msf=v=>num(v)==null?'—':Math.round(v)+' ms';
const ic=()=> '';
const seg=(id,opts,cur)=>'<div class="seg">'+opts.map(o=>'<button data-seg="'+id+':'+o[0]+'" aria-pressed="'+(o[0]===cur)+'">'+esc(o[1])+'</button>').join('')+'</div>';
const pill=(k,t)=>'<span class="pill '+k+'">'+esc(t)+'</span>';
const modelTag=m=>m?'<span class="mt">'+esc(m)+'</span>':NA;
const provName=id=>id||'—';
const usd=v=>'$'+(num(v)||0).toFixed(2);
const costText=(c,p)=>'<span class="mono">'+usd(c)+'</span>';
const costCell=t=>costText(t.cost_usd);
const reqStatus=r=>r.status==null?'streaming':String(r.status);
const unk=w=>'<span class="faint" title="'+esc(w)+'">—</span>';
async function make(env){
 const made={reg:{},tables:[]};
 const stubs={
  num,arr,n0,fmt,esc,NA,unk,when,clock,msf,ic,seg,pill,modelTag,provName,usd,costText,costCell,reqStatus,
  rfFresh:()=>true,
  HQ:'/huddle-router/history?view=',
  rangeQuery:()=>env.rangeQuery||'range=24h&tz_offset_min=120',
  tzQuery:()=>'tz_offset_min=120',
  rangeText:()=>'last 24 hours',
  checking:()=>'Checking…',
  clampNote:()=>'',pricesLine:()=>'',
  curRange:()=>({from:0,to:Date.now()+36e5}),
  head:(t,d)=>'<h1>'+esc(t)+'</h1>',
  reg:(name,fn)=>{made.reg[name]=fn;return '<div id="r-'+name+'"></div>'},
  table:(id,cols,rows,opt)=>{made.tables.push({id:id,cols:cols,rows:rows,opt:opt});return '<table></table>'},
  lbar:()=>'',lwrite:()=>{},ldraw:()=>{},lwire:()=>{},
  secH:t=>'<h2>'+esc(t)+'</h2>',
  HP:env.HP||{lane:{}},
  ERRDEF:{429:['Rate limited','rate_limit_error','The provider throttled the request.',true],499:['Cancelled','client closed the stream','You pressed Esc.',false]},
  errDef:(c,r)=>ERRDEF[c]||['Status '+c,r||'','The provider answered with status '+c+'.',true],
  provQuota:()=>null,quotaState:()=>({out:false,reset:null}),resetAt:()=>'5 Nov 01:00',
  loadProviders:()=>{env.providersLoaded=(env.providersLoaded||0)+1},
  LV:{},page:'requests',SORT:{},REQS:env.REQS||[],DR:env.DR||null,
  window:{get scrollY(){return env.scrollY||0},scrollTo:()=>{env.scrolled=(env.scrolled||0)+1}},
  document:{addEventListener:()=>{},getElementById:()=>null},
  location:{hash:env.hash||'#requests'},
  history:{replaceState:()=>{}},
  MENUS:{},PAGES:{},paint:()=>{env.painted=(env.painted||0)+1},
  HT:env.HT||{err:false,at:0},loadTotals:()=>{env.totals=(env.totals||0)+1},
  hget:u=>{(env.fetched=env.fetched||[]).push(u);
   const a=env.answers&&env.answers.length?env.answers.shift():env.main||{rows:[],total:0};
   return Promise.resolve(typeof a==='function'?a(u):a)}};
 const names=Object.keys(stubs);
 const api=new Function(...names,"'use strict';"+CODEC+"\n"+
  "const lstart=(id,spec,onchange)=>{const st=lparse((location.hash||'').split('?')[1]||'',spec);\n"+
  "LV[page]={id:id,spec:spec,st:st,onchange:onchange,fpick:null,counts:null};return st};\n"+
  PAGE_JS+";\n"+ERRORS_JS_SRC+";\n"+RETRY_JS+
  ";return {REQ_COLS,hrow,HS,RSPEC,PAGES,reqStart,reqLoad,reqTick,reqAuto,reqReset,reqPage,reqRows,reqChange,lonsort,retryClick,errCols,errGroupRows,errGroups,errGroupsHist,EG,loadErrors,errNote,errChart,errSeries,causeName,fixText}").
  apply(null,names.map(n=>stubs[n]));
 made.api=api;Object.assign(made,api);
 made.LV=stubs.LV;made.SORT=stubs.SORT;made.env=env;
 return made}
"#;

/// Runs the whole requests page (the real list codec plus `pages/requests.js`,
/// `pages/errors.js` and core's `retryClick`, in the joined order) in bun with a stub DOM;
/// `body` sees `make(env)` and the codec's names. `env` carries `hash`, `scrollY`, `REQS`, `DR`,
/// `answers` (fetch answers popped in order) and `main` (the fallback answer); the fetched URLs
/// land on `env.fetched`.
fn run_requests_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let codec =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("codec");
    let page = serde_json::to_string(REQUESTS_JS).expect("page");
    let errors = serde_json::to_string(ERRORS_JS).expect("errors");
    let retry =
        serde_json::to_string(page_between("function retryClick(){", "\n\n")).expect("retry");
    let script = "const CODEC=".to_string()
        + &codec
        + ";\nconst PAGE_JS="
        + &page
        + ";\nconst ERRORS_JS_SRC="
        + &errors
        + ";\nconst RETRY_JS="
        + &retry
        + ";\n"
        + REQUESTS_STUBS
        + "\n(async()=>{"
        + body
        + "})();";
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

const TICK: &str = "const arr=v=>Array.isArray(v)?v:[],num=v=>typeof v==='number'&&isFinite(v)?v:null,n0=v=>num(v)||0;\n\
         const tick=()=>new Promise(r=>setTimeout(r,0));";

#[test]
fn x63_the_requests_query_carries_the_chips_and_facets() {
    let base = "/huddle-router/history?view=search&range=24h&tz_offset_min=120";
    let facets = "facets=status,model,lane,project,agent,reason";
    let q1 = format!("{base}&model=glm-5.3&-lane=zai&{facets}&limit=100");
    let q2 = format!("{base}&model=glm-5.3&-lane=zai&{facets}&limit=100&before=1760000000000:42");
    let q3 = format!("{base}&model=glm-5.3&-lane=zai&sort=-dur&{facets}&limit=100&offset=2");
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const m=await make({{hash:'#requests?model=glm-5.3&-lane=zai'}});\n\
         m.reqStart();await tick();\n\
         const f=m.env.fetched;\n\
         m.HS.data={{next:'1760000000000:42',rows:[],total:9}};\n\
         m.reqPage('next');await tick();\n\
         m.LV.requests.st.sort='-dur';m.HS.cursor=null;m.HS.stack=[];\n\
         m.HS.data={{rows:[{{at_ms:1}},{{at_ms:2}}],total:5}};m.HS.rows=[{{at_ms:1}},{{at_ms:2}}];\n\
         m.reqPage('next');await tick();\n\
         console.log(JSON.stringify({{q1:f[0],q2:f[1],q3:f[2]}}));"
    ));
    assert_eq!(
        v["q1"], q1,
        "page 1 carries the chips, the facets and the limit"
    );
    assert_eq!(
        v["q2"], q2,
        "Next on the default sort walks the server's cursor"
    );
    assert_eq!(
        v["q3"], q3,
        "a sort the server owns pages by offset instead"
    );
}

#[test]
fn x63_the_old_history_link_opens_with_its_filters() {
    let v = run_requests_script(
        "const arr=v=>Array.isArray(v)?v:[],num=v=>typeof v==='number'&&isFinite(v)?v:null,n0=v=>num(v)||0;\n\
         const tick=()=>new Promise(r=>setTimeout(r,0));\n\
         const m=await make({hash:'#requests?mode=history&status=any&model=x'});\n\
         m.reqStart();await tick();\n\
         const one=JSON.stringify(m.LV.requests.st.f);\n\
         const m2=await make({hash:'#requests?mode=history&status=error&project=p'});\n\
         m2.reqStart();await tick();\n\
         const two=JSON.stringify(m2.LV.requests.st.f);\n\
         console.log(JSON.stringify({one,two}));",
    );
    let one = v["one"].as_str().expect("one");
    assert!(
        one.contains("\"model\":{\"in\":[\"x\"]"),
        "the model filter survives: {one}"
    );
    assert!(
        !one.contains("\"mode\":") && !one.contains("\"status\":"),
        "mode is gone and the no-filter class any lands on no chip: {one}"
    );
    let two = v["two"].as_str().expect("two");
    assert!(
        two.contains("\"status\":{\"in\":[\"error\"]"),
        "the old status class reads as an include chip: {two}"
    );
    assert!(
        two.contains("\"project\":{\"in\":[\"p\"]"),
        "the project filter survives: {two}"
    );
}

#[test]
fn x63_the_new_pill_counts_from_the_server_total() {
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const env={{scrollY:400}};\n\
         env.main={{rows:[{{at_ms:1000,session:'s',model:'m',lane:'l',status:200,ttft_ms:5,dur_ms:10,tokens_in:9,cache_read:0,cache_write:0,tokens_out:1}}],total:1}};\n\
         const m=await make(env);\n\
         m.PAGES.requests.body();await tick();\n\
         env.answers=[{{total:7,rows:[]}}];\n\
         await m.reqTick();await tick();\n\
         const url=env.fetched[1]||'';\n\
         const panel=m.reg.req();\n\
         console.log(JSON.stringify({{url,new:m.HS.new,panel}}));"
    ));
    let url = v["url"].as_str().expect("url");
    assert!(
        url.contains("from=1001&to="),
        "the pill asks since the newest shown row: {url}"
    );
    assert!(
        url.contains("&limit=1"),
        "the pill fetch reads the count only: {url}"
    );
    assert!(
        !url.contains("facets"),
        "the tick pays for the count, not the facets: {url}"
    );
    assert_eq!(
        v["new"], 7,
        "N is the server's total, not the one row it returned"
    );
    let panel = v["panel"].as_str().expect("panel");
    assert!(panel.contains("data-rnew"), "the pill renders: {panel}");
    assert!(panel.contains("7 new"), "the pill names the count: {panel}");
}

/// Boots the whole joined page script in bun over a DOM that swallows every call, then calls
/// each loader that reads the history, on a live, a preset and a custom range. Answers the URLs
/// asked for and the page's clock. No fetch ever answers.
fn run_history_loaders() -> (Vec<String>, u64) {
    let open = PAGE.find("<script>\n").expect("a script tag") + "<script>\n".len();
    let close = PAGE.rfind("</script>").expect("a closing script tag");
    // The driver goes inside the script's own function scope, before the wrapper closes.
    let body = PAGE[open..close]
        .strip_suffix("})();\n")
        .expect("the script is one wrapped function");
    let script = serde_json::to_string(&format!("{body}{HISTORY_DRIVER}}})();")).expect("script");
    let out = run_bun(&format!(
        "const urls=[];\n\
         const stub=()=>new Proxy(()=>{{}},{{apply:()=>stub(),set:()=>true,get:(_,k)=>\n\
          k===Symbol.toPrimitive?()=>'':k===Symbol.iterator?()=>[].values():k==='then'?undefined:k==='length'?0:stub()}});\n\
         const globals={{document:stub(),window:stub(),navigator:stub(),history:stub(),\n\
          location:{{hash:'#overview',host:'127.0.0.1',port:''}},\n\
          localStorage:{{getItem:()=>null,setItem:()=>{{}}}},\n\
          fetch:u=>{{urls.push(String(u));return new Promise(()=>{{}})}},\n\
          EventSource:function(){{return stub()}},matchMedia:()=>stub(),\n\
          setTimeout:()=>0,setInterval:()=>0,clearTimeout:()=>{{}},clearInterval:()=>{{}},\n\
          requestAnimationFrame:()=>0,innerWidth:1280,innerHeight:800,CSS:{{escape:String}}}};\n\
         new Function(...Object.keys(globals),{script})(...Object.values(globals));\n\
         console.log(JSON.stringify({{urls:urls.filter(u=>u.startsWith('/huddle-router/history')),now:Date.now()}}));"
    ));
    let urls = out["urls"]
        .as_array()
        .expect("urls")
        .iter()
        .map(|url| url.as_str().expect("url").to_string())
        .collect();
    (urls, out["now"].as_u64().expect("now"))
}

/// Runs inside the page's own scope, so it sets the page's state and calls its loaders.
const HISTORY_DRIVER: &str = r#"const at=Date.now();
for(const [n,range] of ['15m','24h','custom'].entries()){
 HIST.range=range;HIST.from=at-72e5;HIST.to=at-1000;OV.at=0;RC.at=0;RC.busy=false;
 loadMeta();loadHistory();
 page='overview';loadOvCost();
 loadUsage();loadProviders();
 page='agents';loadAgentTotals();
 SESS=[{id:'s one'},{id:'s2'}];
 for(const p of ['sessions','projects']){page=p;loadTotals()}
 DR={k:'session',id:'s one',key:'session:s one'};loadTotals();
 DR={k:'project',id:'/work/a b',key:'project:/work/a b'};loadTotals();
 DR=null;SESS=[];
 page='requests';
 location.hash='#requests?model=glm-5.3,kimi&-lane=zai&status=error&dur=1..2&q=a%20b';
 loadReqCost();reqStart();
 HS.data={next:'1000:1',rows:[],total:9};reqPage('next');
 HS.newest=at-5000-n;reqTick();
 LV.requests.st.sort='-dur';HS.cursor=null;HS.stack=[];HS.rows=[{},{}];HS.data={rows:[],total:5};reqPage('next');
 loadErrors()}
"#;

#[test]
fn x213_every_url_the_page_sends_to_history_parses() {
    let (urls, now) = run_history_loaders();
    let refused: Vec<String> = urls
        .iter()
        .filter_map(|url| {
            let query = url.split_once('?').expect("a query").1;
            huddle_dashboard::history_view::parse(
                query,
                now,
                huddle_dashboard::history_view::Retention::Days(90),
            )
            .err()
            .map(|refusal| format!("{url}: {refusal:?}"))
        })
        .collect();
    assert!(refused.is_empty(), "the history path refuses: {refused:#?}");
    for asked in [
        "view=meta",
        "view=buckets&range=",
        "view=buckets&from=",
        "view=totals&by=day&",
        "view=totals&by=model&",
        "view=totals&by=project&",
        "view=totals&by=lane&",
        "view=totals&by=reason&",
        "view=totals&by=session&models=0&sessions=",
        "view=totals&by=session&session=",
        "view=totals&by=agent&",
        "&session=s%20one",
        "&project=%2Fwork%2Fa%20b",
        "view=search&range=15m&limit=500",
        "&limit=100&before=",
        "&limit=100&offset=",
        "&limit=500",
    ] {
        assert!(
            urls.iter().any(|url| url.contains(asked)),
            "no loader asked {asked}: {urls:#?}"
        );
    }
    let ticks = urls.iter().filter(|url| url.ends_with("&limit=1")).count();
    assert_eq!(ticks, 3, "one tick on each range: {urls:#?}");
}

#[test]
fn x63_the_table_never_changes_while_scrolled_or_a_drawer_is_open() {
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const env={{scrollY:0}};\n\
         env.main={{rows:[{{at_ms:1000,session:'s',model:'m',lane:'l',status:200,ttft_ms:5,dur_ms:10,tokens_in:9,cache_read:0,cache_write:0,tokens_out:1}}],total:1}};\n\
         const m=await make(env);\n\
         m.reqStart();await tick();\n\
         env.answers=[{{total:3,rows:[]}},{{total:3,rows:[]}},{{total:3,rows:[]}}];\n\
         const atTop=m.reqAuto();\n\
         env.scrollY=400;\n\
         const scrolled=m.reqAuto();\n\
         await m.reqTick();await tick();\n\
         const heldAfterScroll=env.fetched.length;\n\
         env.DR={{k:'request'}};\n\
         await m.reqTick();await tick();\n\
         const heldUnderDrawer=env.fetched.length;\n\
         env.DR=null;env.scrollY=0;\n\
         await m.reqTick();await tick();\n\
         const urls=env.fetched;\n\
         console.log(JSON.stringify({{atTop,scrolled,heldAfterScroll,heldUnderDrawer,n:urls.length,urls}}));"
    ));
    assert_eq!(
        v["atTop"], true,
        "a clean page 1 at the top follows the tick"
    );
    assert_eq!(v["scrolled"], false, "scrolled away, the page holds still");
    assert_eq!(
        v["heldAfterScroll"], 2,
        "scrolled away, only the pill count was fetched"
    );
    assert_eq!(
        v["heldUnderDrawer"], 3,
        "an open drawer holds the table still too"
    );
    let urls: Vec<String> = v["urls"]
        .as_array()
        .expect("urls")
        .iter()
        .map(|u| u.as_str().expect("url").to_string())
        .collect();
    assert_eq!(urls.len(), 5, "back at the top the tick reloads: {urls:?}");
    for url in &urls[1..4] {
        assert!(url.contains("from="), "the held ticks only counted: {url}");
    }
    assert!(
        !urls[4].contains("from="),
        "back at the top the table itself reloads: {}",
        urls[4]
    );
}

#[test]
fn x63_in_flight_rows_show_only_without_chips() {
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const env={{REQS:[\n\
          {{id:'f1',t:900,status:null,reason:null,ttft:null,dur:null,rt:null,m:'glm-5.3',lane:'zai',s:{{id:'sess-1',sid:'sess-1',name:'s',project:'p'}},a:null,in:null,cr:null,cw:null,out:null,stop:null,up:null}},\n\
          {{id:'r9',t:800,status:200,reason:null,ttft:5,dur:10,rt:1,m:'glm-5.3',lane:'zai',s:{{id:'sess-1',sid:'sess-1',name:'s',project:'p'}},a:null,in:9,cr:0,cw:0,out:1,stop:null,up:'u9'}}]}};\n\
         const m=await make(env);\n\
         m.PAGES.requests.body();await tick();\n\
         m.reg.req();\n\
         const st=m.LV.requests.st;\n\
         const clean=m.reqRows(st).map(r=>r.id);\n\
         st.f.model={{in:['m1'],out:[]}};\n\
         const chipped=m.reqRows(st).map(r=>r.id);\n\
         m.reg.req();\n\
         console.log(JSON.stringify({{clean,chipped,tables:m.tables.map(t=>t.rows.map(r=>r.id))}}));"
    ));
    assert_eq!(
        v["clean"],
        serde_json::json!(["f1"]),
        "page 1 leads with the in-flight row; the finished live row waits for history"
    );
    assert_eq!(
        v["chipped"],
        serde_json::json!([]),
        "a chip set, the page shows the server answer only"
    );
    let tables: Vec<Vec<String>> = v["tables"]
        .as_array()
        .expect("tables")
        .iter()
        .map(|t| {
            t.as_array()
                .expect("rows")
                .iter()
                .map(|r| r.as_str().expect("id").to_string())
                .collect()
        })
        .collect();
    assert_eq!(
        tables[0],
        ["f1"],
        "the rendered table carries the streaming row on top"
    );
    assert_eq!(
        tables[1],
        Vec::<String>::new(),
        "the chipped table carries no live row"
    );
}

#[test]
fn x63_unknown_values_show_a_dash_not_zero() {
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const m=await make({{}});\n\
         m.PAGES.requests.body();await tick();\n\
         const r=m.hrow({{at_ms:5,session:'s1',project:'p',agent:'main',model:'m',lane:'zai',status:502,reason:null,ttft_ms:null,dur_ms:null,tokens_in:null,cache_read:null,cache_write:null,tokens_out:null,upstream_id:'u1',cost_usd:null}});\n\
         m.HS.data={{rows:[],total:1}};m.HS.rows=[r];m.HS.err=false;\n\
         const panel=m.reg.req();\n\
         const cells={{}};\n\
         for(const k of ['router','ttft','in','out']){{const col=m.REQ_COLS.find(col=>col.k===k);cells[k]=col.h(r)}}\n\
         console.log(JSON.stringify({{row:{{rt:r.rt,ttft:r.ttft,in:r.in,out:r.out,cost:r.cost}},cells,panel}}));"
    ));
    let row = &v["row"];
    for key in ["rt", "ttft", "in", "out", "cost"] {
        assert!(row[key].is_null(), "{key} stays unknown, never zero");
    }
    let cells = &v["cells"];
    for key in ["router", "ttft", "in", "out"] {
        let cell = cells[key].as_str().expect("cell");
        assert!(cell.contains('—'), "{key} reads a dash: {cell}");
        assert!(!cell.contains('0'), "{key} never reads zero: {cell}");
    }
    let panel = v["panel"].as_str().expect("panel");
    assert!(
        !panel.contains("0 ms"),
        "no zero milliseconds on the page: {panel}"
    );
}

#[test]
fn x63_the_live_history_switch_is_gone() {
    assert!(
        !REQUESTS_JS.contains("hmode") && !PAGE.contains("hmode"),
        "the Live/History switch and its hash mode are gone"
    );
    assert!(
        !REQUESTS_JS.contains("HS.mode"),
        "the page no longer splits live from history by mode"
    );
    assert!(
        !PAGE.contains("mode=history"),
        "no writer of the old mode key"
    );
    assert!(
        !PAGE.contains("MENUS.hstatus"),
        "the old status menu is gone"
    );
    assert!(
        !PAGE.contains("'history','History'"),
        "the old segment options are gone"
    );
    assert!(!PAGE.contains("data-hf"), "no exact-match filter inputs");
    assert!(!PAGE.contains("[data-hp]"), "the old pager keys are gone");
    assert!(
        REQUESTS_JS.contains("lstart('requests'"),
        "the page starts the shared list"
    );
    assert!(
        PAGE.contains("data-rnew") && PAGE.contains("data-rp"),
        "the new pill and pager are wired"
    );
}

/// `routeHash()` from core.js: the hash's page id, with the old `errors` id rewritten to the
/// cause view of Requests and the old `models` id to the By-model view of Usage (the kept
/// query's range moves with it) through `history.replaceState`.
fn route_fn() -> String {
    let start = PAGE.find("function routeHash(").expect("routeHash");
    let end = start
        + PAGE[start..]
            .find("\n}")
            .expect("routeHash closes on its own line")
        + 2;
    PAGE[start..end].to_string()
}

/// Runs `routeHash()` in bun with the real `lpairs` and `ldec`. The answer carries the page id
/// and every url `history.replaceState` got, for five hashes: an old link with a range, a bare
/// one, one with a custom range, a cause-view link and the `plugins` alias.
fn run_route_script() -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let codec =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("codec");
    let route = serde_json::to_string(&route_fn()).expect("routeHash");
    let script = "const CODEC=".to_string()
        + &codec
        + ";\nconst ROUTE="
        + &route
        + ";\nconst codecApi=new Function(CODEC+';return {lpairs,ldec}')();\n"
        + "const make=hash=>{const rewrites=[];\n\
          const f=new Function('location','history','lpairs','ldec',ROUTE+';return routeHash')({hash},{replaceState:(a,b,u)=>rewrites.push(u)},codecApi.lpairs,codecApi.ldec);\n\
          return {page:f(),rewrites}};\n\
         const a=make('#errors?range=7d'),b=make('#errors'),c=make('#errors?from=1&to=2'),d=make('#requests?status=error&view=cause&range=7d'),e=make('#plugins');\n\
         const f=make('#models?range=7d'),g=make('#models'),h=make('#usage?view=model&range=7d');\n\
         console.log(JSON.stringify({a,b,c,d,e,f,g,h}));";
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn x68_the_old_errors_link_opens_requests_in_cause_view() {
    let v = run_route_script();
    let a = &v["a"];
    assert_eq!(a["page"], "requests", "#errors opens Requests");
    assert_eq!(
        a["rewrites"],
        serde_json::json!(["#requests?status=error&view=cause&range=7d"]),
        "the hash is replaced in place, with the old range kept"
    );
    assert_eq!(&v["b"]["rewrites"][0], "#requests?status=error&view=cause");
    assert_eq!(
        &v["c"]["rewrites"][0], "#requests?status=error&view=cause&from=1&to=2",
        "an old custom range moves with the link"
    );
    assert_eq!(v["d"]["page"], "requests");
    assert_eq!(
        v["d"]["rewrites"],
        serde_json::json!([]),
        "a cause-view link is left as it is"
    );
    assert_eq!(v["e"]["page"], "providers", "the plugins alias stays");
    assert_eq!(v["e"]["rewrites"], serde_json::json!([]));
}

#[test]
fn x68_the_cause_view_keeps_the_chart_and_the_cause_list() {
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const env={{hash:'#requests?view=cause&status=error&model=glm-5.3'}};\n\
         env.answers=[\n\
          {{rows:[{{at_ms:1000,session:'s1',project:'p',model:'glm-5.3',lane:'zai',status:429,reason:'rate_limit_error',ttft_ms:5,dur_ms:10,tokens_in:9,cache_read:0,cache_write:0,tokens_out:1,upstream_id:'u1'}}],total:1}},\n\
          {{totals:[{{lane:'zai',status:429,reason:'rate_limit_error',n:3,first_ms:1000,last_ms:2000,models:['glm-5.3']}}]}},\n\
          {{buckets:[{{start_ms:1,model:'glm-5.3',n:10,err:2}},{{start_ms:2000,model:'glm-5.3',n:10,err:1}}]}}];\n\
         env.HP={{lane:{{zai:{{key:'zai',models:[{{model:'glm-5.3'}}]}}}}}};\n\
         const m=await make(env);\n\
         const html=m.PAGES.requests.body();\n\
         m.PAGES.requests.after();await tick();\n\
         const chart=m.reg.errch();m.reg.errg();\n\
         const drawn=m.tables.filter(t=>t.rows.length).map(t=>({{id:t.id,rows:t.rows}}));\n\
         console.log(JSON.stringify({{html,fetched:env.fetched,drawn,chart,\n\
           view:m.LV.requests.st.view,status:m.LV.requests.st.f.status.in,providersLoaded:env.providersLoaded}}));"
    ));
    let html = v["html"].as_str().expect("html");
    for part in [
        "By provider and cause",
        "Error rate per provider",
        "What each cause means",
        "id=\"r-errg\"",
        "id=\"r-errch\"",
        "<details",
    ] {
        assert!(html.contains(part), "the cause view keeps {part}: {html}");
    }
    assert!(
        !html.contains("r-req") && !html.contains("rres"),
        "the list table and its results line stay out of the cause view"
    );
    let drawn: Vec<&serde_json::Map<String, Value>> = v["drawn"]
        .as_array()
        .expect("drawn")
        .iter()
        .map(|t| t.as_object().expect("table"))
        .collect();
    assert_eq!(drawn.len(), 1, "one drawn table: the grouped causes");
    assert_eq!(drawn[0]["id"], "errg");
    let group = &drawn[0]["rows"][0];
    assert_eq!(group["lane"], "zai");
    assert_eq!(group["reason"], "rate_limit_error");
    assert_eq!(
        group["n"], 3,
        "the group count comes from the server totals"
    );
    assert_eq!(
        group["sessions"], 1,
        "sessions hit comes from the newest 500"
    );
    let chart = v["chart"].as_str().expect("chart");
    assert!(chart.contains("<svg"), "the rate chart draws: {chart}");
    assert!(
        chart.contains("errsw"),
        "the range-average legend draws: {chart}"
    );
    let fetched: Vec<String> = v["fetched"]
        .as_array()
        .expect("fetched")
        .iter()
        .map(|u| u.as_str().expect("url").to_string())
        .collect();
    assert_eq!(fetched.len(), 3, "the groups, the chart and the rows load");
    let (rows_url, groups_url, chart_url) = (&fetched[0], &fetched[1], &fetched[2]);
    assert!(
        rows_url.starts_with("/huddle-router/history?view=search&")
            && rows_url.contains("status=error&limit=500"),
        "the rows are the newest 500 errors: {rows_url}"
    );
    assert!(
        groups_url.contains("totals&by=reason&") && !groups_url.contains("status="),
        "the groups read the range only: {groups_url}"
    );
    assert!(
        chart_url.contains("buckets&"),
        "the chart reads the same range's buckets: {chart_url}"
    );
    assert!(
        rows_url.contains("model=glm-5.3"),
        "the model chip narrows the rows: {rows_url}"
    );
    for url in [groups_url, chart_url] {
        assert!(
            !url.contains("model="),
            "the groups and the chart read the range only: {url}"
        );
    }
    assert_eq!(v["view"], "cause", "the view key lands in the list state");
    assert_eq!(
        v["status"],
        serde_json::json!(["error"]),
        "the alias's status chip lands in the list state"
    );
    assert_eq!(
        v["providersLoaded"], 1,
        "the cause view loads the providers the chart's lanes need"
    );
}

#[test]
fn x68_a_group_links_to_requests_filtered_by_lane_and_reason() {
    let v = run_requests_script(
        "const m=await make({});\n\
         const col=m.errCols.find(c=>c.k==='cause');\n\
         const linked=col.h({lane:'zai',code:429,reason:'rate_limit_error',n:1,first:0,last:0,sessions:1,models:['glm-5.3']});\n\
         const spaced=col.h({lane:'zai',code:502,reason:'stale socket',n:1,first:0,last:0,sessions:1,models:['glm-5.3']});\n\
         const bare=col.h({lane:'anthropic',code:502,reason:null,n:1,first:0,last:0,sessions:1,models:['claude-x']});\n\
         console.log(JSON.stringify({linked,spaced,bare}));",
    );
    let linked = v["linked"].as_str().expect("linked");
    assert!(
        linked.contains("href=\"#requests?lane=zai&reason=rate_limit_error&status=error\""),
        "the cause cell links to the filtered list: {linked}"
    );
    let spaced = v["spaced"].as_str().expect("spaced");
    assert!(
        spaced.contains("href=\"#requests?lane=zai&reason=stale%20socket&status=error\""),
        "the reason value is URL-encoded: {spaced}"
    );
    let bare = v["bare"].as_str().expect("bare");
    assert!(
        bare.contains("href=\"#requests?lane=anthropic&status=error\"")
            && !bare.contains("reason="),
        "a group with no reason leaves the reason out: {bare}"
    );
}

#[test]
fn x68_view_is_a_key_of_the_list_codec() {
    let v = run_ls_script(
        "const s={facets:[['status','Status'],['model','Model'],['lane','Provider']],ranges:[],sort:'-at',views:[['','List'],['cause','By cause']]};\n\
         const z=make();\n\
         const st=z.lparse('view=cause&status=error',s);\n\
         const round=z.lformat(st,s);\n\
         const plain=z.lparse('',s);\n\
         console.log(JSON.stringify({view:st.view,status:st.f.status.in,round,plainView:plain.view,plainFmt:z.lformat(plain,s),bare:z.lparse('view=',s).view}));",
    );
    assert_eq!(v["view"], "cause", "the view key parses");
    assert_eq!(
        v["status"],
        serde_json::json!(["error"]),
        "the facets around it still parse"
    );
    assert_eq!(
        v["round"], "status=error&view=cause",
        "the view formats back after the facets"
    );
    assert_eq!(v["plainView"], "", "no view reads as the list");
    assert_eq!(v["plainFmt"], "", "the default view is not written back");
    assert_eq!(v["bare"], "", "an empty view value reads as the list");
}

#[test]
fn x68_there_is_no_errors_page_object() {
    assert!(!PAGE.contains("PAGES.errors"), "the page object is gone");
    assert!(
        !ERRORS_JS.contains("PAGES."),
        "errors.js defines no page and no page key"
    );
    assert!(
        !PAGE.contains("errors:[loadProviders"),
        "the errors page loader entry is gone"
    );
    assert!(
        !PAGE.contains("['errors','Errors']"),
        "the nav item is gone since X70"
    );
    assert!(
        REQUESTS_JS.contains("views:[['','List'],['cause','By cause']]"),
        "the Requests spec carries the view pair"
    );
    assert!(
        ERRORS_JS.contains("function errCauseBody("),
        "the cause sections builder stays in errors.js"
    );
    assert!(
        ERRORS_JS.contains("function loadErrors("),
        "loadErrors stays, called from Requests in the cause view"
    );
    assert!(
        !ERRORS_JS.contains("errRows") && !ERRORS_JS.contains("Recent"),
        "the Recent table and its rows helper are gone"
    );
}

/// The sessions page stubs: the names `pages/sessions.js` reads outside itself. The real list
/// codec (the `ls:start`..`ls:end` block of list.js) is loaded too, so the filtering the tests
/// assert is the one the joined page runs.
const SESSIONS_STUBS: &str = r#"const num=v=>typeof v==='number'&&isFinite(v)?v:null;
const arr=v=>Array.isArray(v)?v:[];
const n0=v=>num(v)||0;
const fmt=n=>num(n)==null?'—':n>=1e3?(n/1e3).toFixed(n>=1e4?0:1)+'k':String(Math.round(n));
const esc=s=>String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const NA='<span class="faint">—</span>';
const ic=()=> '';
const pill=(k,t)=>'<span class="pill '+k+'">'+esc(t)+'</span>';
const modelTag=m=>m?'<span class="mt">'+esc(m)+'</span>':NA;
const tspan=()=>'5m';
const waitWord=()=>'Idle';
const WAIT_WORD={needs_you:'Needs you',working:'Working',background:'Background',your_turn:'Your turn',done:'Done',idle:'Idle'};
const cacheCell=()=>NA;
const ctxCell=s=>'<span class="mono">'+n0(s.ctx)+'%</span>';
const mainA=s=>s.agents[0];
const lastT=s=>Math.max(s.last||0,s.lastReq||0)||null;
const ACTIVE_STATES=['needs_you','working','background'];
const HZERO={n:0,err:0,tok_in:0,cache_read:0,cache_write:0,tok_out:0,cost_usd:0,models:[]};
const hOf=(m,k)=>m?m[k]||HZERO:null;
const histCols=get=>[{k:'hreq',label:'Requests',num:1,v:x=>n0((get(x)||HZERO).n),h:()=>NA},
 {k:'htok',label:'Tokens',num:1,v:()=>0,h:()=>NA},{k:'hcost',label:'API price',num:1,v:()=>0,h:()=>NA}];
const startOfDay=t=>{const d=new Date(t);return new Date(d.getFullYear(),d.getMonth(),d.getDate()).getTime()};
const rangeText=()=>'last 24 hours';
async function make(env){
 const made={reg:{},tables:[]};
 const stubs={
  num,arr,n0,fmt,esc,NA,ic,pill,modelTag,tspan,waitWord,WAIT_WORD,cacheCell,ctxCell,mainA,
  lastT,startOfDay,ACTIVE_STATES,HZERO,hOf,histCols,rangeText,
  F:{sess:'all',sessgrp:'flat',q:{}},
  seg:()=>'',search:()=>'',qmatch:()=>true,
  NOW:env.now||1760000000000,
  HT:env.HT||{ses:null},
  SESS:env.SESS||[],
  lbar:(id,st,counts)=>{env.bar={id:id,st:st,counts:counts};return '<div class="lbar"></div>'},
  ldraw:id=>{(env.drew=env.drew||[]).push(id)},
  lwire:()=>{},
  LV:{},page:'sessions',SORT:{},
  table:(id,cols,rows,opt)=>{made.tables.push({id:id,cols:cols,rows:rows,opt:opt});return '<table></table>'},
  head:(t,d)=>'<h1>'+esc(t)+'</h1>',
  reg:(name,fn)=>{made.reg[name]=fn;return '<div id="r-'+name+'"></div>'},
  patch:()=>false,
  paint:()=>{env.painted=(env.painted||0)+1},
  document:{addEventListener:(t,f)=>{(env.doc=env.doc||{})[t]=(env.doc[t]||[]).concat(f)},getElementById:()=>null},
  location:{hash:env.hash||'#sessions'},
  history:{replaceState:(a,b,h)=>{(env.hashWrites=env.hashWrites||[]).push(h)}},
  MENUS:{},PAGES:{},ENV:env};
 const names=Object.keys(stubs);
 const api=new Function(...names,"'use strict';"+CODEC+"\n"+
  "const lstart=(id,spec,onchange)=>{const st=lparse((location.hash||'').split('?')[1]||'',spec);\n"+
  "LV[page]={id:id,spec:spec,st:st,onchange:onchange,fpick:null,counts:null};return st};\n"+
  "const lwrite=e=>{(ENV.written=ENV.written||[]).push(lformat(e.st,e.spec))};\n"+
  PAGE_JS+
  ";return {PAGES,LV,SORT,ladd,SESS_TBL_COLS,SESS}").
  apply(null,names.map(n=>stubs[n]));
 made.api=api;Object.assign(made,api);
 made.LV=stubs.LV;made.SORT=stubs.SORT;made.env=env;
 return made}
"#;

/// Runs the whole sessions page (the real list codec plus `pages/sessions.js`) in bun with a
/// stub DOM; `body` sees `make(env)` and the codec's names. `env` carries `hash`, `SESS`, `HT`
/// and `now`; the bar, hash writes and redraws land on `env.bar`, `env.written`, `env.drew` and
/// `env.doc`.
fn run_sessions_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let codec =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("codec");
    let page = serde_json::to_string(SESSIONS_JS).expect("page");
    let script = "const CODEC=".to_string()
        + &codec
        + ";\nconst PAGE_JS="
        + &page
        + ";\n"
        + SESSIONS_STUBS
        + "\n(async()=>{"
        + body
        + "})();";
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

const SESS_FIXTURE: &str = "const s=(id,state,project,model)=>({id:id,sid:id,name:'s '+id,project:project,branch:'main',state:state,last:1000,lastReq:1000,agents:[{model:model}]});\n";

#[test]
fn x64_state_chips_filter_the_rows() {
    let v = run_sessions_script(&format!(
        "{SESS_FIXTURE}\
         const env={{SESS:[s('s1','working','huddle','glm-5.3'),s('s2','done','huddle','claude-sonnet-4-5'),s('s3','idle','other','glm-5.3')]}};\n\
         const m=await make(env);\n\
         m.PAGES.sessions.body();\n\
         m.reg.sess();\n\
         const plain=m.tables[0].rows.map(r=>r.id);\n\
         m.ladd(m.LV.sessions.st,'state','working','in');\n\
         m.reg.sess();\n\
         const kept=m.tables[1].rows.map(r=>r.id);\n\
         console.log(JSON.stringify({{plain,kept}}));"
    ));
    assert_eq!(
        v["plain"],
        serde_json::json!(["s1", "s2", "s3"]),
        "no chip, every held session is listed"
    );
    assert_eq!(
        v["kept"],
        serde_json::json!(["s1"]),
        "the working chip keeps the working session only"
    );
}

#[test]
fn x64_an_exclude_chip_drops_matching_rows() {
    let v = run_sessions_script(&format!(
        "{SESS_FIXTURE}\
         const env={{SESS:[s('s1','working','huddle','glm-5.3'),s('s2','done','huddle','claude-sonnet-4-5'),s('s3','idle','other','glm-5.3')]}};\n\
         const m=await make(env);\n\
         m.PAGES.sessions.body();\n\
         const st=m.LV.sessions.st;\n\
         m.ladd(st,'state','working','out');m.reg.sess();\n\
         const noWorking=m.tables[0].rows.map(r=>r.id);\n\
         m.ladd(st,'model','glm-5.3','out');m.reg.sess();\n\
         const noGlm=m.tables[1].rows.map(r=>r.id);\n\
         console.log(JSON.stringify({{noWorking,noGlm}}));"
    ));
    assert_eq!(
        v["noWorking"],
        serde_json::json!(["s2", "s3"]),
        "the state exclude drops the working session"
    );
    assert_eq!(
        v["noGlm"],
        serde_json::json!(["s2"]),
        "a second facet's exclude drops its matches too"
    );
}

#[test]
fn x64_the_facet_counts_ignore_their_own_filter() {
    let v = run_sessions_script(&format!(
        "{SESS_FIXTURE}\
         const env={{SESS:[s('a','working','huddle','m1'),s('b','working','huddle','m1'),s('c','working','other','m2'),s('d','done','huddle','m1'),s('e','idle','other','m1')]}};\n\
         const m=await make(env);\n\
         m.PAGES.sessions.body();\n\
         m.ladd(m.LV.sessions.st,'state','working','in');\n\
         m.reg.sess();\n\
         const counts=m.LV.sessions.counts;\n\
         console.log(JSON.stringify({{state:counts.state,model:counts.model}}));"
    ));
    let state = v["state"]
        .as_array()
        .expect("state counts")
        .iter()
        .map(|x| (x["v"].as_str().expect("v"), x["n"].as_i64().expect("n")))
        .collect::<Vec<(&str, i64)>>();
    assert!(
        state.contains(&("working", 3))
            && state.contains(&("done", 1))
            && state.contains(&("idle", 1)),
        "the state facet counts every state, its own filter ignored: {state:?}"
    );
    assert_eq!(
        v["model"],
        serde_json::json!([{"v":"m1","n":2},{"v":"m2","n":1}]),
        "the model facet counts the rows the other facets keep"
    );
}

#[test]
fn x64_the_url_hash_restores_the_filters() {
    let v = run_sessions_script(&format!(
        "{SESS_FIXTURE}\
         const env={{hash:'#sessions?state=working,needs_you&project=huddle&sort=-last',\
         SESS:[s('s1','working','huddle','glm-5.3'),s('s2','needs_you','huddle','glm-5.3'),s('s3','done','other','m')]}};\n\
         const m=await make(env);\n\
         m.PAGES.sessions.body();\n\
         const st=m.LV.sessions.st;\n\
         const restored={{f:st.f,sort:st.sort,sess:m.SORT.sess}};\n\
         m.SORT.sess={{k:'model',d:-1}};\n\
         m.env.doc.click[0]({{target:{{closest:x=>x==='[data-sort]'?{{dataset:{{sort:'sess:model'}}}}:null}}}});\n\
         m.SORT.sess={{k:'state',d:1}};\n\
         m.env.doc.click[0]({{target:{{closest:x=>x==='[data-sort]'?{{dataset:{{sort:'sess:state'}}}}:null}}}});\n\
         console.log(JSON.stringify({{restored,written:m.env.written}}));"
    ));
    let f = &v["restored"]["f"];
    assert_eq!(
        f["state"]["in"],
        serde_json::json!(["working", "needs_you"]),
        "the state chips come back"
    );
    assert_eq!(
        f["project"]["in"],
        serde_json::json!(["huddle"]),
        "the project chip comes back"
    );
    assert_eq!(v["restored"]["sort"], "-last", "the sort comes back");
    assert_eq!(
        v["restored"]["sess"],
        serde_json::json!({"k": "last", "d": -1}),
        "the table sorts by the hash's sort"
    );
    let written: Vec<String> = v["written"]
        .as_array()
        .expect("written")
        .iter()
        .map(|w| w.as_str().expect("hash").to_string())
        .collect();
    assert_eq!(
        written[0], "state=working,needs_you&project=huddle&sort=-model",
        "a header click writes its sort into the hash: {written:?}"
    );
    assert_eq!(
        written[1], "state=working,needs_you&project=huddle",
        "the default sort writes no sort key: {written:?}"
    );
}

#[test]
fn x64_the_count_line_names_both_numbers() {
    let v = run_sessions_script(&format!(
        "{SESS_FIXTURE}\
         const env={{SESS:[s('s1','working','huddle','glm-5.3'),s('s2','done','huddle','claude-sonnet-4-5'),s('s3','idle','other','glm-5.3')]}};\n\
         const m=await make(env);\n\
         m.PAGES.sessions.body();\n\
         m.ladd(m.LV.sessions.st,'state','working','in');\n\
         const line=m.reg.sess();\n\
         console.log(JSON.stringify({{line:line,bar:m.env.bar}}));"
    ));
    let line = v["line"].as_str().expect("line");
    assert!(
        line.contains("1 of 3 sessions"),
        "the line names shown then held: {line}"
    );
    assert!(
        line.contains("last 24 hours"),
        "the line names the range: {line}"
    );
    let bar = &v["bar"];
    assert_eq!(bar["id"], "sessions", "the bar sits above the table");
}

#[test]
fn x64_group_by_repo_is_gone() {
    assert!(
        !SESSIONS_JS.contains("sessgrp"),
        "the group-by-repo segment is gone"
    );
    assert!(
        !SESSIONS_JS.contains("sessByRepo"),
        "the grouping code is gone"
    );
    assert!(
        !SESSIONS_JS.contains("Group by repo"),
        "no group-by-repo label"
    );
    assert!(
        !SESSIONS_JS.contains("F.sess"),
        "the old page state is gone"
    );
    assert!(
        !SESSIONS_JS.contains("search('sess'"),
        "the sessions text box is gone"
    );
    assert!(
        !SESSIONS_JS.contains("qmatch('sess'"),
        "the sessions text match is gone"
    );
    assert!(
        !PAGE.contains("Group by repo"),
        "no group-by-repo label on the joined page"
    );
    assert!(
        !CORE_JS.contains("sess:'all'"),
        "the F object carries no sessions key"
    );
    assert!(
        SESSIONS_JS.contains("lstart('sessions'"),
        "the page starts the shared list"
    );
    assert!(
        SESSIONS_JS.contains("lbar('sessions'"),
        "the page draws the shared bar"
    );
    assert!(
        marked_block("/* ls:start */", "/* ls:end */").contains("function lapply"),
        "list.js carries the client-side matcher"
    );
}

const AGENTS_STUBS: &str = r#"const num=v=>typeof v==='number'&&isFinite(v)?v:null;
const arr=v=>Array.isArray(v)?v:[];
const n0=v=>num(v)||0;
const fmt=n=>num(n)==null?'—':n>=1e3?(n/1e3).toFixed(n>=1e4?0:1)+'k':String(Math.round(n));
const esc=s=>String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const NA='<span class="faint">—</span>';
const unk=w=>'<span class="faint" title="'+esc(w)+'">—</span>';
const MIN=6e4;
const ic=()=> '';
const pill=(k,t)=>'<span class="pill '+k+'">'+esc(t)+'</span>';
const modelTag=m=>m?'<span class="mt">'+esc(m)+'</span>':NA;
const tspan=()=>'5m';
const dur=()=>'5m';
const waitWord=()=>'Idle';
const WAIT_WORD={needs_you:'Needs you',working:'Working',background:'Background',your_turn:'Your turn',done:'Done',idle:'Idle'};
const lastT=s=>Math.max(s.last||0,s.lastReq||0)||null;
const wtName=p=>p?'<span class="mono">'+esc(p)+'</span>':NA;
const aReq=()=>[];
const tokInOf=()=>0, tokOutOf=()=>0;
const HZERO={n:0,err:0,tok_in:0,cache_read:0,cache_write:0,tok_out:0,cost_usd:0,models:[]};
const hOf=(m,k)=>m?m[k]||HZERO:null;
const hmap=d=>{const m={};arr(d&&d.totals).forEach(t=>{m[t.key]=t});return m};
const HQ='/huddle-router/history?view=';
const rangeQuery=()=>'range=24h&tz_offset_min=0';
const rangeText=()=>'last 24 hours';
const rfFresh=()=>false;
async function make(env){
 const made={reg:{},tables:[]};
 const stubs={
  num,arr,n0,fmt,esc,NA,unk,MIN,ic,pill,modelTag,tspan,dur,waitWord,WAIT_WORD,lastT,wtName,aReq,tokInOf,tokOutOf,
  HZERO,hOf,hmap,HQ,rangeQuery,rangeText,rfFresh,
  hget:u=>{(env.calls=env.calls||[]).push(u);return env.fail?Promise.reject(new Error('500')):Promise.resolve(env.answer)},
  NOW:env.now||1760000000000,
  AGENTS:env.AGENTS||[],
  page:'agents',LV:{},SORT:{},
  lbar:(id,st,counts)=>{env.bar={id:id,st:st,counts:counts};return '<div class="lbar"></div>'},
  ldraw:id=>{(env.drew=env.drew||[]).push(id)},
  lwire:()=>{},
  table:(id,cols,rows,opt)=>{made.tables.push({id:id,cols:cols,rows:rows,opt:opt});return '<table></table>'},
  head:(t,d)=>'<h1>'+esc(t)+'</h1>',
  reg:(name,fn)=>{made.reg[name]=fn;return '<div id="r-'+name+'"></div>'},
  patch:()=>false,
  paint:()=>{env.painted=(env.painted||0)+1},
  document:{addEventListener:(t,f)=>{(env.doc=env.doc||{})[t]=(env.doc[t]||[]).concat(f)},getElementById:()=>null},
  location:{hash:env.hash||'#agents'},
  history:{replaceState:(a,b,h)=>{(env.hashWrites=env.hashWrites||[]).push(h)}},
  MENUS:{},PAGES:{},ENV:env};
 const names=Object.keys(stubs);
 const api=new Function(...names,"'use strict';"+CODEC+"\n"+
  "const lstart=(id,spec,onchange)=>{const st=lparse((location.hash||'').split('?')[1]||'',spec);\n"+
  "LV[page]={id:id,spec:spec,st:st,onchange:onchange,fpick:null,counts:null};return st};\n"+
  "const lwrite=e=>{(ENV.written=ENV.written||[]).push(lformat(e.st,e.spec))};\n"+
  PAGE_JS+
  ";return {PAGES,LV,SORT,ladd,AG_COLS,AG_PAGE_COLS,AGENTS,HA}").
  apply(null,names.map(n=>stubs[n]));
 made.api=api;Object.assign(made,api);
 made.LV=stubs.LV;made.SORT=stubs.SORT;made.env=env;
 return made}
"#;

/// Runs the whole agents page (the real list codec plus `pages/agents.js`) in bun with a stub
/// DOM; `body` sees `make(env)` and the codec's names. `env` carries `hash`, `AGENTS`, `answer`
/// (the totals answer), `fail` and `now`; the fetched urls, the bar, hash writes and redraws land
/// on `env.calls`, `env.bar`, `env.written`, `env.drew` and `env.doc`.
fn run_agents_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let codec =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("codec");
    let page = serde_json::to_string(AGENTS_JS).expect("page");
    let script = "const CODEC=".to_string()
        + &codec
        + ";\nconst PAGE_JS="
        + &page
        + ";\n"
        + AGENTS_STUBS
        + "\n(async()=>{"
        + body
        + "})();";
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

const AGENTS_FIXTURE: &str = "const NOW0=1760000000000;\
 const s=(id,project)=>({id:id,sid:id,name:'s '+id,project:project,branch:'main',state:'working',last:NOW0-60000,lastReq:NOW0-60000,agents:[]});\
 const a=(s,id,type,desc,model,state)=>({id:id,type:type,desc:desc,model:model,state:state,start:type==='sub'&&state==='running'?NOW0-60000:1000,end:null,wt:null,s:s});\n";

#[test]
fn x65_requests_and_tokens_come_from_agent_totals() {
    let v = run_agents_script(
        &(String::from(AGENTS_FIXTURE)
            + r"const s1=s('s1','huddle'),s2=s('s2','other');
         const main1=a(s1,'main','main','','m1','running'),sub1=a(s1,'sub1','sub','Explore','m2','running'),main2=a(s2,'main','main','','m3','waiting');
         const env={AGENTS:[main1,sub1,main2],answer:{totals:[
          {key:'s1:main',n:7,err:0,tok_in:1234,cache_read:0,cache_write:0,tok_out:56,cost_usd:0},
          {key:'s1:sub1',n:2,err:0,tok_in:100,cache_read:0,cache_write:0,tok_out:10,cost_usd:0}]}};
         const m=await make(env);
         m.PAGES.agents.body();
         m.PAGES.agents.after();
         await new Promise(r=>setTimeout(r,0));
         m.reg.agents();
         const req=m.AG_PAGE_COLS.find(c=>c.k==='req'),tok=m.AG_PAGE_COLS.find(c=>c.k==='tok');
         console.log(JSON.stringify({reqMain:req.h(main1),tokMain:tok.h(main1),reqSub:req.h(sub1),
          reqMissed:req.h(main2),reqBg:req.h({id:'tasks',s:s1}),url:(m.env.calls||[])[0]}));"),
    );
    assert_eq!(
        v["reqMain"],
        serde_json::json!("7"),
        "the main agent's Requests cell reads its totals key: {}",
        v["reqMain"]
    );
    let tok = v["tokMain"].as_str().expect("tokMain");
    assert!(
        tok.contains("1.2k") && tok.contains("56"),
        "the Tokens cell reads tokens in and out of the totals row: {tok}"
    );
    assert_eq!(
        v["reqSub"],
        serde_json::json!("2"),
        "a subagent's Requests cell reads its own key: {}",
        v["reqSub"]
    );
    assert_eq!(
        v["reqMissed"],
        serde_json::json!("0"),
        "an agent history has no row for reads 0: {}",
        v["reqMissed"]
    );
    let bg = v["reqBg"].as_str().expect("reqBg");
    assert!(
        bg.contains('—'),
        "a background task has no history key and reads a dash: {bg}"
    );
    let url = v["url"].as_str().expect("url");
    assert!(
        url.contains("view=totals&by=agent&models=0&") && url.contains("range=24h"),
        "the counts come from the agent totals over the picked range: {url}"
    );
}

#[test]
fn x65_the_header_names_the_range() {
    let v = run_agents_script(
        &(String::from(AGENTS_FIXTURE)
            + r"const s1=s('s1','huddle');
         const env={AGENTS:[a(s1,'main','main','','m1','running')]};
         const m=await make(env);
         m.PAGES.agents.body();
         const req=m.AG_PAGE_COLS.find(c=>c.k==='req'),tok=m.AG_PAGE_COLS.find(c=>c.k==='tok');
         console.log(JSON.stringify({req:req.label,tok:tok.label}));"),
    );
    assert_eq!(
        v["req"],
        serde_json::json!("Requests (last 24 hours)"),
        "the Requests header names the range: {}",
        v["req"]
    );
    assert_eq!(
        v["tok"],
        serde_json::json!("Tokens (last 24 hours)"),
        "the Tokens header names the range: {}",
        v["tok"]
    );
}

#[test]
fn x65_an_agent_missing_after_a_good_load_reads_zero_and_before_it_a_dash() {
    let v = run_agents_script(
        &(String::from(AGENTS_FIXTURE)
            + r"const s1=s('s1','huddle');
         const main1=a(s1,'main','main','','m1','running');
         const env={AGENTS:[main1]};
         const m=await make(env);
         m.PAGES.agents.body();
         const req=m.AG_PAGE_COLS.find(c=>c.k==='req');
         const before=req.h(main1);
         env.answer={totals:[]};
         m.PAGES.agents.after();
         await new Promise(r=>setTimeout(r,0));
         m.reg.agents();
         const after=req.h(main1);
         console.log(JSON.stringify({before,after}));"),
    );
    let before = v["before"].as_str().expect("before");
    assert!(
        before.contains('—') && before.contains("Loading"),
        "before the totals load the cell is a dash that says Loading: {before}"
    );
    assert_eq!(
        v["after"],
        serde_json::json!("0"),
        "a good load with no row for the agent reads 0: {}",
        v["after"]
    );
}

#[test]
fn x65_a_failed_load_reads_a_dash_with_a_reason() {
    let v = run_agents_script(
        &(String::from(AGENTS_FIXTURE)
            + r"const s1=s('s1','huddle');
         const main1=a(s1,'main','main','','m1','running');
         const env={AGENTS:[main1],fail:true};
         const m=await make(env);
         m.PAGES.agents.body();
         m.PAGES.agents.after();
         await new Promise(r=>setTimeout(r,0));
         m.reg.agents();
         const req=m.AG_PAGE_COLS.find(c=>c.k==='req'),tok=m.AG_PAGE_COLS.find(c=>c.k==='tok');
         console.log(JSON.stringify({req:req.h(main1),tok:tok.h(main1),err:m.HA.err}));"),
    );
    for (name, cell) in [("req", &v["req"]), ("tok", &v["tok"])] {
        let cell = cell.as_str().unwrap_or_else(|| panic!("{name}"));
        assert!(
            cell.contains('—') && cell.contains("History could not be read"),
            "{name} reads a dash that names the failure: {cell}"
        );
    }
    assert_eq!(v["err"], serde_json::json!(true), "the load failed");
}

#[test]
fn x65_the_agent_cell_links_to_requests_filtered_by_agent() {
    let v = run_agents_script(
        &(String::from(AGENTS_FIXTURE)
            + r"const s1=s('s1','huddle');
         const main1=a(s1,'main','main','','m1','running');
         const env={AGENTS:[main1]};
         const m=await make(env);
         m.PAGES.agents.body();
         m.reg.agents();
         const cell=m.AG_PAGE_COLS.find(c=>c.k==='agent').h(main1);
         let stopped=0;
         const click=sel=>({target:{closest:x=>x===sel?{dataset:{}}:null},stopPropagation:()=>{stopped++}});
         m.env.doc.click.forEach(f=>f(click('a.aglk')));
         const linkStopped=stopped;stopped=0;
         m.env.doc.click.forEach(f=>f(click('[data-sort]')));
         const opt=m.tables[m.tables.length-1].opt;
         console.log(JSON.stringify({cell,linkStopped,rowStopped:stopped,drawer:opt.row(main1)}));"),
    );
    let cell = v["cell"].as_str().expect("cell");
    assert!(
        cell.contains(r##"href="#requests?agent=s1%3Amain""##),
        "the agent cell links to Requests filtered by the agent key: {cell}"
    );
    assert_eq!(
        v["linkStopped"],
        serde_json::json!(1),
        "a click on the link never reaches the row's drawer handler"
    );
    assert_eq!(
        v["rowStopped"],
        serde_json::json!(0),
        "a click elsewhere on the row keeps the row's own handling"
    );
    assert_eq!(
        v["drawer"],
        serde_json::json!("session:s1"),
        "the row opens the session drawer: {}",
        v["drawer"]
    );
}

#[test]
fn x65_kind_and_state_chips_filter_the_rows() {
    let v = run_agents_script(
        &(String::from(AGENTS_FIXTURE)
            + r"const s1=s('s1','huddle');
         const rows=[a(s1,'main','main','','m1','running'),a(s1,'sub1','sub','Explore','m2','running'),
          a(s1,'sub2','sub','Plan','m2','done'),a(s1,'tasks','background','2 background tasks','m1','running')];
         const env={AGENTS:rows};
         const m=await make(env);
         m.PAGES.agents.body();
         m.reg.agents();
         const all=m.tables[0].rows.map(r=>r.desc).sort();
         m.ladd(m.LV.agents.st,'kind','subagent','in');
         m.reg.agents();
         const subs=m.tables[1].rows.map(r=>r.desc).sort();
         m.ladd(m.LV.agents.st,'state','done','in');
         m.reg.agents();
         const done=m.tables[2].rows.map(r=>r.desc).sort();
         console.log(JSON.stringify({all,subs,done}));"),
    );
    let all: Vec<String> = v["all"]
        .as_array()
        .expect("all")
        .iter()
        .map(|x| x.as_str().expect("desc").to_string())
        .collect();
    assert_eq!(all.len(), 4, "no chip, every agent is listed: {all:?}");
    assert_eq!(
        v["subs"],
        serde_json::json!(["Explore", "Plan"]),
        "the kind chip keeps the subagents"
    );
    assert_eq!(
        v["done"],
        serde_json::json!(["Plan"]),
        "the state chip narrows within the kind"
    );
}

/// The usage page stubs: the names `pages/usage.js` reads outside itself. The real list codec
/// (the `ls:start`..`ls:end` block of list.js) is loaded too, so the rows the tests assert are
/// the ones the joined page builds.
const USAGE_STUBS: &str = r#"const num=v=>typeof v==='number'&&isFinite(v)?v:null;
const arr=v=>Array.isArray(v)?v:[];
const n0=v=>num(v)||0;
const sum=a=>a.reduce((x,y)=>x+y,0);
const fmt=n=>num(n)==null?'—':n>=1e6?(n/1e6).toFixed(n>=1e7?0:1)+'M':n>=1e3?(n/1e3).toFixed(n>=1e4?0:1)+'k':String(Math.round(n));
const esc=s=>String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const usd=v=>'$'+(num(v)||0).toFixed(2);
const NA='<span class="faint">—</span>';
const noPrice='<span class="faint">no price</span>';
const costCell=t=>'<span class="mono">'+usd(t.cost_usd)+'</span>';
const modelTag=m=>m?'<span class="mt">'+esc(m)+'</span>':NA;
const checking=()=>'<span class="muted">Checking…</span>';
const meter=p=>'<div class="meter"></div>';
const kpiGrid=items=>items.map(k=>'<div class="kpi">'+k.k+'</div>').join('');
const ic=()=>'';
const MON=['Jan','Feb','Mar','Apr','May','Jun','Jul','Aug','Sep','Oct','Nov','Dec'];
const rate=()=>'0';
const msf=v=>num(v)==null?'—':Math.round(v)+' ms';
const tokCell=(n,k)=>k===false?'<span class="faint">not recorded</span>':fmt(n);
const sw=()=> '';
const hmap=d=>{const m={};arr(d&&d.totals).forEach(t=>{m[t.key]=t});return m};
const laneName=id=>id==='anthropic'?'Claude':(id||'—');
const laneOfModel=id=>String(id).startsWith('claude-')?'anthropic':'other';
const HQ='/huddle-router/history?view=';
const rangeText=()=>'last 7 days';
const rangeMin=()=>10080;
const rangeEmpty=()=>'No requests in last 7 days';
const rangeStatus=()=>'';
const rangeCols=cols=>cols;
const priceNote=()=>'';
const FLAT='flat';
const provQuota=()=>null;
const provConsole=()=>null;
const quotaBody=()=> '';
const quotaAge=()=> '';
const PL={rows:[]};
const secH=(t,x)=>'<h2>'+esc(t)+(x||'')+'</h2>';
const head=(t,d)=>'<h1>'+esc(t)+'</h1>';
const REDUCED=()=>true;
const lbar=()=>'',lwrite=()=>{},ldraw=()=>{},lwire=()=>{};
async function make(env){
 const made={reg:{},tables:[]};
 const stubs={
  num,arr,n0,sum,fmt,esc,usd,NA,noPrice,costCell,modelTag,checking,meter,kpiGrid,ic,MON,rate,msf,tokCell,sw,hmap,
  laneName,laneOfModel,HQ,rangeText,rangeMin,rangeEmpty,rangeStatus,rangeCols,priceNote,FLAT,
  provQuota,provConsole,quotaBody,quotaAge,PL,secH,head,REDUCED,rfFresh:()=>true,lbar,lwrite,ldraw,lwire,
  hget:u=>{(env.fetched=env.fetched||[]).push(u);
   const a=env.answers&&env.answers.length?env.answers.shift():{totals:[]};
   return Promise.resolve(typeof a==='function'?a(u):a)},
  rangeQuery:()=>env.rangeQuery||'range=7d&tz_offset_min=120',
  liveRange:()=>!!env.live,
  RM:()=>env.rm||[],
  rangeRows:()=>env.rows||[],
  reg:(name,fn)=>{made.reg[name]=fn;return '<div id="r-'+name+'"></div>'},
  table:(id,cols,rows,opt)=>{made.tables.push({id:id,cols:cols,rows:rows,opt:opt});return '<table></table>'},
  SORT:{},LV:{},page:'usage',
  document:{addEventListener:()=>{},getElementById:id=>(env.els||{})[id]||null},
  location:{hash:env.hash||'#usage'},
  history:{replaceState:()=>{}},
  PAGES:{},
  paint:()=>{env.painted=(env.painted||0)+1}};
 const names=Object.keys(stubs);
 const api=new Function(...names,"'use strict';"+CODEC+"\n"+
  "const lstart=(id,spec,onchange)=>{const st=lparse((location.hash||'').split('?')[1]||'',spec);\n"+
  "LV[page]={id:id,spec:spec,st:st,onchange:onchange,fpick:null,counts:null};return st};\n"+
  USAGE_JS+
  ";return {PAGES,LV,SORT,modelCols:typeof modelCols==='function'?modelCols:null,modelPriced:typeof modelPriced==='function'?modelPriced:null,USPEC:typeof USPEC==='object'?USPEC:null,UGET:typeof UGET==='object'?UGET:null}").
  apply(null,names.map(n=>stubs[n]));
 made.api=api;Object.assign(made,api);
 made.LV=stubs.LV;made.SORT=stubs.SORT;made.env=env;
 return made}
"#;

/// Runs the whole usage page (the real list codec plus `pages/usage.js`, in the joined order)
/// in bun with a stub DOM; `body` sees `make(env)` and the codec's names. `env` carries `hash`,
/// `rows` (the range's model rows), `answers` (fetch answers popped in order) and `els` (the
/// elements `document.getElementById` finds); the fetched URLs land on `env.fetched`, the
/// section's scroll calls on `env.scrolled`.
fn run_usage_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let codec =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("codec");
    let usage = serde_json::to_string(USAGE_JS).expect("usage");
    let script = "const CODEC=".to_string()
        + &codec
        + ";\nconst USAGE_JS="
        + &usage
        + ";\n"
        + USAGE_STUBS
        + "\n(async()=>{"
        + body
        + "})();";
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

const BUILD_RS: &str = include_str!("../build.rs");

#[test]
fn x69_the_old_models_link_opens_usage_by_model() {
    let v = run_route_script();
    let f = &v["f"];
    assert_eq!(f["page"], "usage", "#models opens Usage");
    assert_eq!(
        f["rewrites"],
        serde_json::json!(["#usage?view=model&range=7d"]),
        "the hash is replaced in place, with the old range kept"
    );
    assert_eq!(&v["g"]["rewrites"][0], "#usage?view=model");
    assert_eq!(v["h"]["page"], "usage");
    assert_eq!(
        v["h"]["rewrites"],
        serde_json::json!([]),
        "a By-model link is left as it is"
    );
    let v = run_usage_script(
        &(String::from(TICK)
            + r#"const scrolled=[];
         const el={scrollIntoView:p=>scrolled.push(p)};
         const m=await make({hash:'#usage?view=model&range=7d',els:{'sec-bymodel':el},answers:[{totals:[]},{totals:[]},{totals:[]}]});
         m.PAGES.usage.body();m.PAGES.usage.after();await tick();await tick();
         const hits=scrolled.slice();
         const plain=[];
         const el2={scrollIntoView:p=>plain.push(p)};
         const m2=await make({els:{'sec-bymodel':el2},answers:[{totals:[]},{totals:[]},{totals:[]}]});
         m2.PAGES.usage.body();m2.PAGES.usage.after();await tick();await tick();
         console.log(JSON.stringify({scrolled:hits,plain:plain.length}));"#),
    );
    assert_eq!(
        v["scrolled"].as_array().map(|a| a.len()),
        Some(1),
        "the By-model section scrolls into view once: {:?}",
        v["scrolled"]
    );
    let call = &v["scrolled"][0];
    assert_eq!(
        call["behavior"], "auto",
        "no animation under reduced motion"
    );
    assert_eq!(call["block"], "start");
    assert_eq!(
        v["plain"], 0,
        "a plain Usage link does not scroll to the section"
    );
}

#[test]
fn x69_usage_has_one_loader_for_the_model_totals() {
    assert_eq!(
        USAGE_JS.matches("totals&by=model").count(),
        1,
        "usage.js fetches the model totals once"
    );
    assert!(
        USAGE_JS.contains("HU.mmap=hmap(m)") && USAGE_JS.contains("HU.model=arr(m.totals)"),
        "the loader carries the totals array and its keyed map"
    );
    assert!(
        !PAGE.contains("function loadModels"),
        "the models loader is gone"
    );
    assert!(
        !PAGE.contains("models:[loadModels]"),
        "no models entry in the page loaders"
    );
    assert!(
        !BUILD_RS.contains("pages/models.js"),
        "build.rs no longer joins the models page"
    );
    let v = run_usage_script(
        &(String::from(TICK)
            + r#"const m=await make({answers:[{totals:[{key:'a',n:2}]},{totals:[{key:'glm-5.3',n:4,cost_usd:0.2,priced:true}]},{totals:[]}]});
         m.PAGES.usage.after();await tick();await tick();
         const first=m.env.fetched.slice();
         m.PAGES.usage.after();await tick();await tick();
         console.log(JSON.stringify({first,second:m.env.fetched.length-first.length}));"#),
    );
    let fetched: Vec<String> = v["first"]
        .as_array()
        .expect("first")
        .iter()
        .map(|u| u.as_str().expect("url").to_string())
        .collect();
    assert_eq!(
        fetched.len(),
        3,
        "one load reads the day, model and project totals: {fetched:?}"
    );
    assert!(
        fetched
            .iter()
            .filter(|u| u.contains("totals&by=model"))
            .count()
            == 1,
        "exactly one model-totals fetch: {fetched:?}"
    );
    assert_eq!(v["second"], 0, "a fresh panel does not fetch again");
}

#[test]
fn x69_the_provider_chip_filters_the_model_rows() {
    let v = run_usage_script(
        &(String::from(TICK)
            + r#"const rows=[{id:'glm-5.3',lane:'zai',n:10,err:1,tin:100,cr:20,cw:10,out:50,fresh:70,toksKnown:true,p50:5,p95:9},
          {id:'claude-sonnet-5-5',n:5,err:0,tin:200,cr:40,cw:20,out:100,fresh:140,toksKnown:true,p50:6,p95:11}];
         const m=await make({hash:'#usage?lane=zai',rows:rows});
         const html=m.PAGES.usage.body();
         m.reg.models();
         const shown=m.tables[m.tables.length-1].rows.map(r=>r.id);
         const lanes=(m.LV.usage.counts.lane||[]).map(x=>x.v+':'+x.n).sort();
         console.log(JSON.stringify({html,shown,lanes}));"#),
    );
    assert_eq!(
        v["shown"],
        serde_json::json!(["glm-5.3"]),
        "the Provider chip keeps only its rows: {:?}",
        v["shown"]
    );
    assert_eq!(
        v["lanes"],
        serde_json::json!(["anthropic:1", "zai:1"]),
        "the facet counts ignore their own chip"
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        html.contains("id=\"r-models\""),
        "the By-model region renders"
    );
}

#[test]
fn x69_a_model_cell_links_to_requests_filtered_by_the_model() {
    let v = run_usage_script(
        r#"const m=await make({});
         const cols=m.modelCols();
         const model=cols.find(c=>c.k==='model');
         const lane=cols.find(c=>c.k==='lane');
         console.log(JSON.stringify({cell:model.h({id:'glm-5.3'}),spaced:model.h({id:'openai/gpt 5'}),
           fv:lane.fv({lane:'zai'}),bare:lane.fv({lane:''})}));"#,
    );
    let cell = v["cell"].as_str().expect("cell");
    assert!(
        cell.contains(r##"href="#requests?model=glm-5.3""##),
        "the model cell links to Requests filtered by the model: {cell}"
    );
    let spaced = v["spaced"].as_str().expect("spaced");
    assert!(
        spaced.contains(r##"href="#requests?model=openai%2Fgpt%205""##),
        "a model id with spaces or a slash is encoded: {spaced}"
    );
    assert_eq!(
        v["fv"],
        serde_json::json!(["lane", "zai"]),
        "the provider cell carries the filter value"
    );
    assert_eq!(v["bare"], serde_json::json!(null), "no lane, no filter");
}

#[test]
fn x69_there_is_no_models_page_object() {
    assert!(
        !PAGE.contains("PAGES.models="),
        "the models page object is gone"
    );
    assert!(
        !PAGE.contains("['models','Models']"),
        "the Models nav item is gone since X70"
    );
    assert!(
        !PAGE.contains("case 'models':"),
        "the Models badge is gone since X70"
    );
}

/// Runs the ring and the keyed row patch (the `rg:start`..`rg:end` block of `core.js`) in bun;
/// `body` sees `RING`, `ringMerge`, `ringList`, `patchRows` and `node(key, html)`, `parent(nodes)`,
/// a tiny stand-in for the DOM: `parent.children` is live, `insertBefore` moves a node and
/// `remove` takes it out of its parent.
/// Runs the page's list states in bun: the real `table()` with its loading, error and empty rows
/// (the `tbl` block of core.js), the keyed-patch helpers (kp block), the row patcher (rg block),
/// the `unk` helper and the real list codec, with a stub DOM. `body` sees `make(page, lv)`,
/// returning `table`, `emptyRow`, `lastChip`, `retryClick`, `skel`, `patchRows`, `unk` and the
/// ring helpers, plus `node`, `parent` and `keys` for fake rows.
fn run_states_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let code = [
        marked_block("/* ls:start */", "/* ls:end */"),
        marked_block("/* kp:start */", "/* kp:end */"),
        marked_block("/* rg:start */", "/* rg:end */"),
        marked_block("/* tbl:start */", "/* tbl:end */"),
    ]
    .join("\n");
    let core = include_str!("../src/dashboard/core.js");
    let unk_at = core.find("const unk=").expect("unk in core.js");
    let unk_end = unk_at + core[unk_at..].find('\n').expect("unk line ends");
    let code = format!("{code}\n{}", &core[unk_at..unk_end]);
    let code = serde_json::to_string(&code).expect("code");
    let script = format!(
        "const CODE={code};\n\
         const num=v=>typeof v==='number'&&isFinite(v)?v:null,arr=v=>Array.isArray(v)?v:[],n0=v=>num(v)||0;\n\
         const esc=s=>String(s==null?'':s).replace(/[&<>\"']/g,c=>({{'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}}[c]));\n\
         const make=(page,lv)=>new Function('num','arr','n0','esc','clock','rangeText','LV','page','DR',CODE+';return {{table,emptyRow,lastChip,retryClick,skel,patchRows,unk,RING,ringMerge,ringList}}')(num,arr,n0,esc,()=>'01:00:00',()=>'last 24 hours',lv||{{}},page,null);\n\
         const {{RING,ringMerge,ringList,patchRows}}=make('overview',{{}});\n\
         const node=(k,html)=>{{const n={{dataset:k==null?{{}}:{{k,v:html}},html,parent:null}};\n\
          n.remove=()=>{{if(n.parent){{n.parent.children.splice(n.parent.children.indexOf(n),1);n.parent=null}}}};return n}};\n\
         const parent=nodes=>{{const p={{children:[]}};\n\
          p.insertBefore=(n,ref)=>{{n.remove();const i=ref?p.children.indexOf(ref):p.children.length;p.children.splice(i,0,n);n.parent=p}};\n\
          p.replaceChildren=(...ns)=>{{p.children.slice().forEach(n=>n.remove());ns.forEach(n=>p.insertBefore(n,null))}};\n\
          nodes.forEach(n=>p.insertBefore(n,null));return p}};\n\
         const keys=p=>p.children.map(n=>n.dataset.k+':'+n.html);\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn x66_the_ring_merges_by_rev_and_resets() {
    let v = run_states_script(
        r"const row=(id,rev,agent)=>({id,rev,agent:agent||null});
         ringMerge({recent:[row(2,2),row(1,1)],recent_rev:2,started_ms:100});
         const first=ringList().map(r=>r.id+':'+r.rev);
         ringMerge({recent:[row(1,3,'a'),row(3,4)],recent_rev:4,started_ms:100});
         const merged=ringList().map(r=>r.id+':'+r.rev+':'+r.agent);
         ringMerge({recent:[row(1,1,'stale')],recent_rev:1,started_ms:100});
         const stale=RING.m.get(1).agent;
         const outOfOrder=ringList().map(r=>r.id)+'|'+RING.rev;
         ringMerge({recent:[row(9,1)],recent_rev:1,recent_reset:true,started_ms:100});
         const reset=ringList().map(r=>r.id);
         const resetRev=RING.rev;
         ringMerge({recent:[row(5,6)],recent_rev:6,started_ms:100});
         ringMerge({started_ms:200});
         const afterBoot=ringList().length+'|'+RING.rev+'|'+RING.boot;
         ringMerge({recent:[row(1,1)],recent_rev:1,started_ms:200});
         const newRouter=ringList().map(r=>r.id)+'|'+RING.rev;
         const rows=[];for(let i=1;i<=250;i++)rows.push(row(i,i));
         ringMerge({recent:rows,recent_rev:250,recent_reset:true,started_ms:200});
         console.log(JSON.stringify({first,merged,stale,outOfOrder,reset,resetRev,afterBoot,newRouter,
          cap:ringList().length,newest:ringList()[0].id,oldest:ringList()[199].id,rev:RING.rev}))",
    );
    assert_eq!(v["first"], serde_json::json!(["2:2", "1:1"]));
    assert_eq!(
        v["merged"],
        serde_json::json!(["3:4:null", "2:2:null", "1:3:a"]),
        "a newer rev replaces its row, a new id joins"
    );
    assert_eq!(v["stale"], "a", "an older rev never replaces a newer row");
    assert_eq!(
        v["outOfOrder"], "3,2,1|4",
        "an out-of-order answer keeps the ring and never lowers the rev"
    );
    assert_eq!(
        v["reset"],
        serde_json::json!([9]),
        "a reset clears the map first"
    );
    assert_eq!(v["resetRev"], 1);
    assert_eq!(
        v["afterBoot"], "0|0|200",
        "a snapshot of another start time starts the map over"
    );
    assert_eq!(v["newRouter"], "1|1");
    assert_eq!(v["cap"], 200);
    assert_eq!(v["newest"], 250);
    assert_eq!(v["oldest"], 51);
    assert_eq!(v["rev"], 250);
}

#[test]
fn x66_an_unchanged_row_keeps_its_node() {
    let v = run_states_script(
        r"const a=node('a','<tr>a</tr>'),b=node('b','<tr>b</tr>');
         const p=parent([a,b]);
         const added=patchRows(p,[node('a','<tr>a</tr>'),node('b','<tr>b</tr>')]);
         console.log(JSON.stringify({sameA:p.children[0]===a,sameB:p.children[1]===b,added:added.length}))",
    );
    assert_eq!(v["sameA"], true);
    assert_eq!(v["sameB"], true);
    assert_eq!(v["added"], 0);
}

#[test]
fn x155_a_repeated_row_key_redraws_every_row() {
    let v = run_states_script(
        r"const p=parent([node('a','<tr>a</tr>')]);
         const f=[node('a','<tr>a</tr>'),node('a','<tr>a</tr>'),node('b','<tr>b</tr>')];
         const added=patchRows(p,f);
         const t=parent([node('a','<tr>a1</tr>'),node('a','<tr>a2</tr>')]);
         const g=[node('a','<tr>a</tr>'),node('b','<tr>b</tr>')];
         patchRows(t,g);
         console.log(JSON.stringify({n:p.children.length,same:f.every((x,i)=>p.children[i]===x),added:added.length,
          tableN:t.children.length,tableSame:g.every((x,i)=>t.children[i]===x)}))",
    );
    assert_eq!(v["n"], 3);
    assert_eq!(v["same"], true);
    assert_eq!(v["added"], 3);
    assert_eq!(v["tableN"], 2);
    assert_eq!(v["tableSame"], true);
}

#[test]
fn x66_a_changed_row_is_replaced_in_place() {
    let v = run_states_script(
        r"const a=node('a','<tr>a</tr>'),b=node('b','<tr>b</tr>'),c=node('c','<tr>c</tr>');
         const p=parent([a,b,c]);
         const b2=node('b','<tr>b changed</tr>');
         const added=patchRows(p,[node('a','<tr>a</tr>'),b2,node('c','<tr>c</tr>')]);
         console.log(JSON.stringify({keys:keys(p),keptA:p.children[0]===a,keptC:p.children[2]===c,
          replaced:p.children[1]===b2,oldGone:b.parent===null,added:added.length}))",
    );
    assert_eq!(
        v["keys"],
        serde_json::json!(["a:<tr>a</tr>", "b:<tr>b changed</tr>", "c:<tr>c</tr>"])
    );
    assert_eq!(v["keptA"], true);
    assert_eq!(v["keptC"], true);
    assert_eq!(v["replaced"], true);
    assert_eq!(v["oldGone"], true);
    assert_eq!(v["added"], 1, "only the changed row is new");
}

#[test]
fn x66_order_follows_the_new_rows() {
    let v = run_states_script(
        r"const a=node('a','<tr>a</tr>'),b=node('b','<tr>b</tr>'),c=node('c','<tr>c</tr>'),e=node(null,'<tr>empty</tr>');
         const p=parent([e,a,b,c]);
         const added=patchRows(p,[node('n','<tr>n</tr>'),node('c','<tr>c</tr>'),node('a','<tr>a</tr>')]);
         console.log(JSON.stringify({keys:keys(p),keptA:p.children[2]===a,keptC:p.children[1]===c,
          bGone:b.parent===null,emptyGone:e.parent===null,added:added.length,len:p.children.length}))",
    );
    assert_eq!(
        v["keys"],
        serde_json::json!(["n:<tr>n</tr>", "c:<tr>c</tr>", "a:<tr>a</tr>"])
    );
    assert_eq!(v["keptA"], true);
    assert_eq!(v["keptC"], true);
    assert_eq!(v["bGone"], true, "a missing row is removed");
    assert_eq!(v["emptyGone"], true, "an unkeyed row is removed");
    assert_eq!(v["added"], 1);
    assert_eq!(v["len"], 3);
}

/// `NAV` from core.js, as runnable script text.
fn nav_src() -> String {
    format!("const NAV=[{}", marked_block("const NAV=[", "const bdg="))
}

/// `bdg` and `badge` from core.js, as runnable script text.
fn badge_src() -> String {
    format!(
        "const bdg={}",
        marked_block("const bdg=", "function navHtml()")
    )
}

/// `palItems` from core.js, as runnable script text.
fn pal_items_src() -> String {
    format!(
        "function palItems({}",
        marked_block("function palItems(", "function palRender()")
    )
}

/// Runs one script in bun and reads its single JSON answer.
fn run_bun(script: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

/// Runs the real `NAV`, `bdg`, `badge` and `palItems` in bun. `RCNT()` answers `FAILED` as
/// `failed_15m` and `rate()` answers `RPS`; the rest of the data the badge and the palette
/// read is empty or inert, so only the case under test can act.
fn run_nav_script(extra: &str, body: &str) -> Value {
    let badge = serde_json::to_string(&badge_src()).expect("badge");
    let pal = serde_json::to_string(&pal_items_src()).expect("palItems");
    let script = format!(
        "const num=v=>{{const n=+v;return Number.isFinite(n)?n:0}};\n\
         const LOC={{hash:''}};\n\
         let FAILED=0,RPS=1.2;\n\
         const {{bdg,badge}}=new Function('n0','RCNT','rate','rateNow',{badge}+';return {{bdg,badge}}')(num,()=>({{failed_15m:FAILED}}),()=>RPS,()=>RPS);\n\
         const palItems=new Function('NAV','SESS','projects','MODELS','location','page','openDrawer','tilde','setTheme','copy','dashHost','dashUrl',{pal}+';return palItems')(NAV,[],()=>[],[],LOC,'overview',()=>{{}},x=>x,()=>{{}},()=>{{}},()=>'router host',()=>'router host');\n\
         {extra}\n\
         {body}"
    );
    run_bun(&format!(
        "const NAV=new Function({}+';return NAV')();\n{}",
        serde_json::to_string(&nav_src()).expect("nav"),
        script
    ))
}

#[test]
fn x70_the_nav_has_five_groups_and_twelve_pages() {
    let v = run_nav_script(
        "",
        "const nav=NAV.map(([g,its])=>[g,its.map(([k])=>k)]);\n\
         console.log(JSON.stringify({nav,n:nav.reduce((a,x)=>a+x[1].length,0)}));",
    );
    let nav: Vec<(String, Vec<String>)> = serde_json::from_value(v["nav"].clone()).expect("nav");
    assert_eq!(
        nav.iter().map(|(g, _)| g.as_str()).collect::<Vec<_>>(),
        ["Now", "Traffic", "Spend", "Workspace", "System"],
        "five groups in this order"
    );
    let pages: Vec<&str> = nav
        .iter()
        .flat_map(|(_, ids)| ids.iter().map(String::as_str))
        .collect();
    assert_eq!(
        pages,
        [
            "overview",
            "needs-you",
            "sessions",
            "agents",
            "requests",
            "providers",
            "usage",
            "projects",
            "worktrees",
            "jobs",
            "harnesses",
            "router"
        ],
        "twelve pages in this order"
    );
    assert_eq!(v["n"].as_u64(), Some(12), "twelve pages");
}

#[test]
fn x70_failed_requests_badge_sits_on_requests_and_cancelled_ones_do_not_count() {
    let line = badge_line("requests");
    assert!(
        line.contains("RCNT().failed_15m"),
        "the requests badge counts RCNT().failed_15m: {line}"
    );
    assert!(
        !line.contains("SNAP.recent") && !line.contains(".status"),
        "no other failure source: X9 leaves cancelled requests out of failed_15m: {line}"
    );
    let run = |failed: i64, rps: &str| {
        run_nav_script(
            &format!("FAILED={failed};RPS={rps};"),
            "console.log(JSON.stringify({r:badge('requests'),e:badge('errors'),m:badge('models')}));",
        )
    };
    let failed = run(3, "1.2");
    let r = failed["r"].as_str().expect("requests badge");
    assert!(
        r.contains("badge bad"),
        "a failure count shows in the bad style: {r}"
    );
    assert!(r.contains(">3</span>"), "the count is the badge text: {r}");
    assert!(
        r.contains("failed requests in the last 15 minutes"),
        "the title names it: {r}"
    );
    let quiet = run(0, "2.5");
    let r = quiet["r"].as_str().expect("requests badge");
    assert!(
        r.contains("/s"),
        "no failures: the per-second badge stays: {r}"
    );
    assert!(
        r.contains(">2.5/s</span>"),
        "the rate is the badge text: {r}"
    );
    assert!(!r.contains("badge bad"), "no failures, no bad badge: {r}");
    assert_eq!(quiet["e"], serde_json::json!(""), "no Errors badge");
    assert_eq!(quiet["m"], serde_json::json!(""), "no Models badge");
}

#[test]
fn x70_the_palette_finds_errors_and_models_by_alias() {
    let v = run_nav_script(
        "",
        "const probe=q=>palItems(q).filter(x=>x.g==='Pages').map(x=>{LOC.hash='';x.go();return {l:x.l,hash:LOC.hash}});\n\
         console.log(JSON.stringify({errors:probe('errors'),models:probe('models'),pages:probe('')}));",
    );
    let one = |key: &str| -> (String, String) {
        let items = v[key].as_array().unwrap_or_else(|| panic!("{key}"));
        assert_eq!(items.len(), 1, "typing {key} finds one page");
        (
            items[0]["l"].as_str().expect("label").to_string(),
            items[0]["hash"].as_str().expect("hash").to_string(),
        )
    };
    assert_eq!(
        one("errors"),
        ("Requests".to_string(), "requests".to_string())
    );
    assert_eq!(one("models"), ("Usage".to_string(), "usage".to_string()));
    let pages: Vec<&str> = v["pages"]
        .as_array()
        .expect("pages")
        .iter()
        .map(|x| x["l"].as_str().expect("label"))
        .collect();
    assert_eq!(pages.len(), 12, "twelve pages in the palette");
    assert!(
        !pages.contains(&"Errors") && !pages.contains(&"Models"),
        "no removed page in the palette: {pages:?}"
    );
}

#[test]
fn x70_a_redirected_old_link_shows_the_new_group_in_the_crumbs() {
    assert!(
        PAGE.contains("const grp=NAV.find(([,its])=>its.some(([k])=>k===page))[0];"),
        "the crumbs read the group of the page id render() resolved"
    );
    let codec =
        serde_json::to_string(&marked_block("/* ls:start */", "/* ls:end */")).expect("codec");
    let route = serde_json::to_string(&route_fn()).expect("routeHash");
    let nav = serde_json::to_string(&nav_src()).expect("nav");
    let script = "const CODEC=".to_string()
        + &codec
        + ";\nconst ROUTE="
        + &route
        + ";\nconst NAVTEXT="
        + &nav
        + ";\nconst codecApi=new Function(CODEC+';return {lpairs,ldec}')();\n"
        + "const NAV=new Function(NAVTEXT+';return NAV')();\n"
        + "const grpOf=p=>NAV.find(([,its])=>its.some(([k])=>k===p))[0];\n"
        + "const make=hash=>{const rewrites=[];\n\
          const f=new Function('location','history','lpairs','ldec',ROUTE+';return routeHash')({hash},{replaceState:(a,b,u)=>rewrites.push(u)},codecApi.lpairs,codecApi.ldec);\n\
          return {page:f(),group:grpOf(f()),rewrites}};\n\
         console.log(JSON.stringify({e:make('#errors?range=7d'),m:make('#models?range=7d')}));";
    let v = run_bun(&script);
    assert_eq!(v["e"]["page"], "requests", "#errors resolves to Requests");
    assert_eq!(
        v["e"]["group"], "Traffic",
        "#errors shows Requests under Traffic"
    );
    assert_eq!(v["m"]["page"], "usage", "#models resolves to Usage");
    assert_eq!(v["m"]["group"], "Spend", "#models shows Usage under Spend");
}

#[test]
fn x67_loading_draws_skeleton_rows_with_the_column_count() {
    let css = include_str!("../src/dashboard/style.css");
    assert!(
        css.contains("tr.skrow td{height:"),
        "skeleton rows hold the final row height"
    );
    assert!(css.contains(".skel{"), "the skeleton bar is styled");
    assert!(
        css.contains("@keyframes skel{"),
        "the skeleton bar shimmers"
    );
    assert!(
        css.contains("@media (prefers-reduced-motion:reduce){*{animation:none!important"),
        "reduced motion stops the shimmer"
    );
    let v = run_states_script(
        r#"const m=make('requests',{});
         const cols=[{k:'a',label:'A',h:r=>r.a},{k:'b',label:'B',num:1,h:r=>r.b},{k:'c',label:'C',sm:1,h:r=>r.c}];
         const h=m.table('t',cols,[],{state:'loading'});
         const body=h.split('<tbody>')[1].split('</tbody>')[0];
         const rows=body.split('<tr class="skrow">').length-1;
         const one=body.split('<tr class="skrow">')[1].split('</tr>')[0];
         const cells=one.split('<td').length-1;
         console.log(JSON.stringify({rows,cells,skel:(body.match(/class="skel"/g)||[]).length,
          noKeys:!h.includes(' data-k="'),noData:!h.includes('Nothing here yet')}));"#,
    );
    assert_eq!(
        v["rows"],
        serde_json::json!(8),
        "loading draws eight skeleton rows"
    );
    assert_eq!(
        v["cells"],
        serde_json::json!(3),
        "each skeleton row carries the table's own column count"
    );
    assert_eq!(
        v["skel"],
        serde_json::json!(24),
        "every skeleton cell holds a shimmer bar"
    );
    assert_eq!(v["noKeys"], true, "skeleton rows carry no row key");
    assert_eq!(v["noData"], true, "loading draws no empty-state text");
}

#[test]
fn x67_error_keeps_the_rows_dims_them_and_offers_retry() {
    let css = include_str!("../src/dashboard/style.css");
    assert!(
        css.contains("table:has(tr.stale) tbody tr:not(.stale) td{opacity:"),
        "the CSS dims the kept rows while the status row is in the table"
    );
    let v = run_states_script(
        r#"const m=make('requests',{});
         const cols=[{k:'a',label:'A',h:r=>r.a},{k:'b',label:'B',num:1,h:r=>r.b}];
         const rows=[{a:'r1',b:1},{a:'r2',b:2}];
         const fresh=m.table('t',cols,rows,{key:r=>r.a});
         const stale=m.table('t',cols,rows,{key:r=>r.a,state:'error',what:'history',at:1760000000000});
         const noGood=m.table('t',cols,[],{key:r=>r.a,state:'error'});
         console.log(JSON.stringify({sameOutside:m.skel(fresh)===m.skel(stale),
          keepsRows:fresh.includes('data-k="r1"')&&stale.includes('data-k="r1"')&&stale.includes('data-k="r2"'),
          statusRow:stale.includes('<tr class="stale">'),
          message:stale.includes('Could not load history. Showing data from 01:00:00.'),
          retry:stale.includes('<button type="button" class="cmd" data-retry>Retry</button>'),
          noDataYet:noGood.includes('Could not load history.')&&!noGood.includes('Showing data from')}));"#,
    );
    assert_eq!(
        v["sameOutside"], true,
        "markup outside tbody is the same between fresh and stale, so the keyed patch applies"
    );
    assert_eq!(
        v["keepsRows"], true,
        "the error state keeps the keyed rows in the table"
    );
    assert_eq!(
        v["statusRow"], true,
        "the error state adds the stale status row"
    );
    assert_eq!(
        v["message"], true,
        "the status line names what failed and the age of the shown data"
    );
    assert_eq!(v["retry"], true, "the status line offers a retry");
    assert_eq!(
        v["noDataYet"], true,
        "with no good load yet the line claims no data age"
    );
}

#[test]
fn x67_empty_with_filters_names_the_count_and_the_range_and_offers_two_actions() {
    let v = run_states_script(
        r#"const cols=[{k:'a',label:'A',h:r=>r.a}];
         const three=make('requests',{requests:{id:'requests',st:{f:{model:{in:['m1'],out:['m2']},lane:{in:['zai'],out:[]}},r:{}}}});
         const h=three.table('t',cols,[],{noun:'requests'});
         const one=make('requests',{requests:{id:'requests',st:{f:{model:{in:['m1'],out:[]}},r:{}}}});
         const h1=one.table('t',cols,[],{noun:'requests'});
         const rng=make('requests',{requests:{id:'requests',st:{f:{},r:{dur:[100,null]}}}});
         const hr=rng.table('t',cols,[],{noun:'requests'});
         console.log(JSON.stringify({text:h.includes('No requests match 3 filters in last 24 hours'),
          lastChip:h.includes('data-lrm="lane:zai"'),clearAll:h.includes('data-lclear'),
          removeLabel:h.includes('Remove last filter'),
          singular:h1.includes('No requests match 1 filter in last 24 hours'),
          rangeLast:hr.includes('data-lrm="dur:100.."')}));"#,
    );
    assert_eq!(
        v["text"], true,
        "the empty row names the noun, the filter count and the range"
    );
    assert_eq!(
        v["lastChip"], true,
        "remove-last carries the last chip in the bar's order"
    );
    assert_eq!(v["clearAll"], true, "the empty row offers clear all");
    assert_eq!(v["removeLabel"], true, "the remove button is labelled");
    assert_eq!(v["singular"], true, "one filter reads singular");
    assert_eq!(
        v["rangeLast"], true,
        "a trailing range chip is the chip remove-last names"
    );
}

#[test]
fn x67_empty_without_filters_gives_the_reason() {
    let v = run_states_script(
        r#"const m=make('requests',{});
         const cols=[{k:'a',label:'A',h:r=>r.a}];
         const why=m.table('t',cols,[],{noun:'requests',why:'No requests in last 24 hours. Start a Claude Code session through the router.'});
         const plain=m.table('t',cols,[],{empty:'No models'});
         const bare=m.table('t',cols,[],{});
         console.log(JSON.stringify({why:why.includes('No requests in last 24 hours. Start a Claude Code session through the router.'),
          plain:plain.includes('No models'),bare:bare.includes('Nothing here yet')}));"#,
    );
    assert_eq!(
        v["why"], true,
        "without filters the empty row gives the page's reason"
    );
    assert_eq!(
        v["plain"], true,
        "a table without a noun keeps its own empty text"
    );
    assert_eq!(v["bare"], true, "no text at all keeps the default");
    assert!(
        REQUESTS_JS.contains(
            "why:`No requests in ${rangeText()}. Start a Claude Code session through the router.`"
        ),
        "Requests passes its reason and next step"
    );
    assert!(
        AGENTS_JS.contains("why:`No agents in ${rangeText()}.`"),
        "Agents passes its reason"
    );
}

#[test]
fn x67_unknown_is_a_dash_with_a_title() {
    let v = run_states_script(
        r#"const m=make('requests',{});
         console.log(JSON.stringify({h:m.unk('no count & <gone>'),dash:m.unk('why').includes('—')}));"#,
    );
    assert_eq!(
        v["h"],
        serde_json::json!("<span class=\"faint\" title=\"no count &amp; &lt;gone&gt;\">—</span>"),
        "unknown reads an em dash with the reason escaped in its title"
    );
    assert_eq!(v["dash"], true);
    assert!(
        REQUESTS_JS.contains("unk('session not in the live list')"),
        "an unknown session cell carries its reason"
    );
    assert!(
        REQUESTS_JS.contains("unk('the router kept no count')"),
        "an unknown token cell carries its reason"
    );
    assert!(
        REQUESTS_JS.contains("unk('not priced')"),
        "an unknown price cell carries its reason"
    );
    assert!(
        AGENTS_JS.contains("unk('a background task keeps no counts')"),
        "a background task's empty counts carry their reason"
    );
    for js in [REQUESTS_JS, AGENTS_JS] {
        assert!(
            !js.contains("return NA") && !js.contains(":NA;") && !js.contains("?NA:"),
            "the page's unknown cells go through unk, not the bare dash"
        );
    }
}

#[test]
fn x67_retry_reruns_the_load() {
    let v = run_requests_script(&format!(
        "{TICK}\n\
         const env={{hash:'#requests',HT:{{err:false,at:0}}}};\n\
         const m=await make(env);\n\
         m.reqStart();await tick();\n\
         const first=env.fetched.length;\n\
         m.HS.err=true;env.HT.err=true;\n\
         m.retryClick();await tick();\n\
         console.log(JSON.stringify({{first,after:env.fetched.length,hsErr:m.HS.err,htErr:env.HT.err,painted:env.painted}}));",
    ));
    assert_eq!(v["first"], serde_json::json!(1), "the page loads once");
    assert_eq!(
        v["after"],
        serde_json::json!(2),
        "a data-retry click runs the page's load function again"
    );
    assert_eq!(
        v["hsErr"],
        serde_json::json!(false),
        "a good answer clears the page's error state"
    );
    assert_eq!(
        v["htErr"],
        serde_json::json!(false),
        "the retry clears the totals error too"
    );
    assert_eq!(
        v["painted"],
        serde_json::json!(3),
        "the retry paints at once and both loads paint on their answers"
    );
    assert!(
        REQUESTS_JS.contains("lstart('requests',RSPEC,reqChange)"),
        "the retry dispatches through the change handler lstart was given"
    );
    assert!(
        PAGE.contains("if(rt){retryClick();return}"),
        "the click handler routes data-retry through retryClick"
    );
}

#[test]
fn x67_a_state_change_keeps_the_row_elements() {
    let v = run_states_script(
        r#"const m=make('requests',{});
         const cols=[{k:'a',label:'A',h:r=>r.a}];
         const data=[{a:'r1'},{a:'r2'}];
         const fresh=m.table('t',cols,data,{key:r=>r.a});
         const stale=m.table('t',cols,data,{key:r=>r.a,state:'error',what:'history',at:1});
         const loading=m.table('t',cols,[],{state:'loading'});
         const empty=m.table('t',cols,[],{noun:'requests',why:'none'});
         const keyRows=h=>[...h.matchAll(/data-k="([^"]*)" data-v="([^"]*)"/g)].map(x=>node(x[1],x[2]));
         const tb=parent(keyRows(fresh));
         const before=[...tb.children];
         m.patchRows(tb,keyRows(stale));
         const dimmed=[...tb.children];
         m.patchRows(tb,keyRows(fresh));
         const back=[...tb.children];
         console.log(JSON.stringify({outside:m.skel(fresh)===m.skel(stale),
          keptStale:before[0]===dimmed[0]&&before[1]===dimmed[1],
          keptBack:before[0]===back[0]&&before[1]===back[1],
          order:dimmed.map(n=>n.dataset.k).join(','),
          loadingNoKeys:!loading.includes(' data-k="'),emptyNoKeys:!empty.includes(' data-k="')}));"#,
    );
    assert_eq!(
        v["outside"], true,
        "fresh and stale share the markup outside tbody, so the keyed patch applies"
    );
    assert_eq!(
        v["keptStale"], true,
        "fresh to stale keeps the same row elements"
    );
    assert_eq!(
        v["keptBack"], true,
        "stale back to fresh keeps the same row elements"
    );
    assert_eq!(
        v["order"],
        serde_json::json!("r1,r2"),
        "the keyed rows stay in order under the status row's siblings"
    );
    assert_eq!(v["loadingNoKeys"], true, "skeleton rows carry no key");
    assert_eq!(v["emptyNoKeys"], true, "empty rows carry no key");
}

/// Runs all of `list.js` in bun against a stub DOM; `body` sees the list API plus `els` (the stub
/// elements by id, created on first access), `log` (focus and range notes) and `keys` (the
/// document's keydown handlers). Stub `querySelector` answers `[data-lsx]` with a `done` element.
fn run_lbar_script(body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let src = serde_json::to_string(include_str!("../src/dashboard/list.js")).expect("src");
    let mut script = String::from("const SRC=");
    script.push_str(&src);
    script.push_str(
        r#";
         const mk=()=>{
          const els={},log=[],keys=[];
          const el=id=>{const e=els[id]||(els[id]={id,html:'',hidden:undefined,attrs:{},children:[],focusLog:[],
           classList:{add(){},remove(){},contains:()=>false,toggle(){}},
           dataset:{},setAttribute(k,v){e.attrs[k]=v},getAttribute(k){return k in e.attrs?e.attrs[k]:null},
           appendChild(c){c.parent=e;e.children.push(c)},remove(){},
           querySelector(s){return s==='[data-lsx]'?el('done'):null},
           querySelectorAll:()=>[],getBoundingClientRect:()=>({bottom:0,right:0}),
           focus(){e.focusLog.push(1);log.push('focus '+e.id)},offsetWidth:0});
           return e};
          const $=s=>{const m=String(s).match(/^#(.+)$/);return m?el(m[1]):null},$$=()=>[];
          const document={addEventListener(t,f){if(t==='keydown')keys.push(f)},
           createElement:()=>el('anon'+log.length+keys.length),getElementById:el,querySelectorAll:()=>[]};
          const stubs={arr:v=>Array.isArray(v)?v:[],num:v=>typeof v==='number'&&isFinite(v)?v:null,
           n0:v=>num(v)||0,fmt:v=>String(v),REDUCED:()=>false,CHEVRON:'',ic:()=>'',
           esc:s=>String(s==null?'':s).replace(/[&<>"]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'})),
           patch:(e,h)=>{e.html=h},setHtml:(e,h)=>{e.html=h},$,$$,document,
           MENUS:{},RANGES:[['15m','15 min','last 15 minutes']],HIST:{range:'15m',from:0,to:0},
           setRange(){log.push('setRange')},DT:{},applyCustom(){log.push('applyCustom')},
           location:{hash:'#requests'},history:{replaceState(){}},page:'requests',
           innerHeight:1000,innerWidth:800};
          const names=Object.keys(stubs);
          const api=new Function(...names,SRC+';return {LV,lbar,lcount,lstart,lset,lsheetOpen,lsheetClose,ldrawSheet}')(...names.map(n=>stubs[n]));
          return Object.assign(api,{els,log,keys})};
         (async()=>{const m=mk();const {LV,lbar,lcount,lstart,lset,lsheetOpen,lsheetClose,ldrawSheet,els,log,keys}=m;BODY})();"#,
    );
    let at = script.find("BODY").expect("body slot");
    script.replace_range(at..at + 4, body);
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

#[test]
fn x72_a_column_with_p_gets_the_priority_class_and_others_get_hide_p() {
    let v = run_states_script(
        r#"const m=make('requests',{});
         const cols=[{k:'a',label:'A',p:1,h:r=>r.a},{k:'b',label:'B',h:r=>r.b},{k:'c',label:'C',p:2,h:r=>r.c},{k:'d',label:'D',num:1,h:r=>r.d}];
         const h=m.table('t',cols,[{a:'1',b:'2',c:'3',d:'4'}],{row:r=>'x:1',stack:1});
         const ths=h.split('<thead>')[1].split('</thead>')[0].split('<th').slice(1).map(s=>s.slice(0,s.indexOf('>')));
         const tds=h.split('<tbody>')[1].split('</tbody>')[0].split('<td').slice(1).map(s=>s.slice(0,s.indexOf('>')));
         const load=m.table('t',cols,[],{state:'loading',row:r=>'x'});
         const ltb=load.split('<tbody>')[1].split('</tbody>')[0];
         console.log(JSON.stringify({thKeep:!ths[0].includes('hide-p')&&!ths[2].includes('hide-p'),
          thHid:ths[1].includes('hide-p ')&&ths[3].includes('hide-p '),
          tdKeep:!tds[0].includes('hide-p')&&!tds[2].includes('hide-p'),
          tdHid:tds[1].includes('hide-p ')&&tds[3].includes('hide-p '),
          noFold:!h.includes('<table class="fold">'),
          loadHide:(ltb.match(/hide-p/g)||[]).length}));"#,
    );
    assert_eq!(
        v["thKeep"], true,
        "headers of p columns carry no hide-p class"
    );
    assert_eq!(
        v["thHid"], true,
        "headers of the other columns carry hide-p"
    );
    assert_eq!(v["tdKeep"], true, "cells of p columns carry no hide-p");
    assert_eq!(v["tdHid"], true, "cells of the other columns carry hide-p");
    assert_eq!(
        v["noFold"], true,
        "a drawer-backed table of four or more columns never folds into cards"
    );
    assert_eq!(
        v["loadHide"],
        serde_json::json!(16),
        "skeleton rows hide the same columns"
    );
}

#[test]
fn x72_a_table_without_p_shows_its_first_three_columns() {
    let v = run_states_script(
        r#"const m=make('requests',{});
         const cols=[1,2,3,4,5].map(i=>({k:'c'+i,label:'C'+i,h:r=>r['c'+i]}));
         const h=m.table('t',cols,[{c1:'1',c2:'2',c3:'3',c4:'4',c5:'5'}],{row:r=>'x:1',stack:1});
         const ths=h.split('<thead>')[1].split('</thead>')[0].split('<th').slice(1).map(s=>s.slice(0,s.indexOf('>')));
         const tds=h.split('<tbody>')[1].split('</tbody>')[0].split('<td').slice(1).map(s=>s.slice(0,s.indexOf('>')));
         console.log(JSON.stringify({keep:ths.slice(0,3).concat(tds.slice(0,3)).every(s=>!s.includes('hide-p')),
          hid:ths.slice(3).concat(tds.slice(3)).every(s=>s.includes('hide-p '))}));"#,
    );
    assert_eq!(
        v["keep"], true,
        "with no p anywhere the first three columns show"
    );
    assert_eq!(v["hid"], true, "the columns after the third carry hide-p");
}

#[test]
fn x72_a_table_with_three_columns_or_no_drawer_keeps_fold() {
    let v = run_states_script(
        r#"const m=make('requests',{});
         const mk=n=>Array.from({length:n},(_,i)=>({k:'c'+(i+1),label:'C'+(i+1),h:r=>r['c'+(i+1)]}));
         const rows4=[{c1:'1',c2:'2',c3:'3',c4:'4'}];
         const h3=m.table('t3',mk(3),[{c1:'1',c2:'2',c3:'3'}],{row:r=>'x',stack:1});
         const h4=m.table('t4',mk(4),rows4,{row:r=>'x',stack:1});
         const h5=m.table('t5',mk(5),[{c1:'1',c2:'2',c3:'3',c4:'4',c5:'5'}],{stack:1});
         console.log(JSON.stringify({fold3:h3.includes('<table class="fold">'),hide3:h3.includes('hide-p'),
          fold4:h4.includes('<table class="fold">'),hide4:h4.split('<td').slice(1).some(s=>s.startsWith(' class="hide-p ')),
          fold5:h5.includes('<table class="fold">'),hide5:h5.includes('hide-p')}));"#,
    );
    assert_eq!(
        v["fold3"], true,
        "a three-column drawer table still folds into cards"
    );
    assert_eq!(v["hide3"], false, "a folding table hides no column");
    assert_eq!(
        v["fold4"], false,
        "a fourth column with a drawer turns the cards into a table with hidden columns"
    );
    assert_eq!(
        v["hide4"], true,
        "the column after the third carries hide-p"
    );
    assert_eq!(
        v["fold5"], true,
        "a table without a row drawer still folds into cards"
    );
    assert_eq!(v["hide5"], false, "a folding table hides no column");
}

#[test]
fn x72_the_phone_bar_is_a_filters_button_with_the_chip_count() {
    let v = run_lbar_script(
        r#"const st={f:{model:{in:['m1'],out:['m2']},lane:{in:[],out:['zai']}},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[],view:''};
         LV.requests={id:'requests',spec:{facets:[['model','Model'],['lane','Provider']],ranges:[],q:1},st,onchange:null,fpick:null,counts:null};
         const html=lbar('requests',st,null);
         const noq=lbar('sessions',{f:{},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[],view:''},null);
         LV.sessions={id:'sessions',spec:{facets:[],ranges:[]},st:{f:{},r:{},q:''},onchange:null,fpick:null,counts:null};
         const html2=lbar('sessions',LV.sessions.st,null);
         lsheetOpen('requests');
         const panel=els['lsheet'].html;
         const empty=lbar('requests',{f:{},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[],view:''},null);
         console.log(JSON.stringify({
          sheetBtn:html.includes('data-lsheet="requests"')&&html.includes('>Filters <span class="n">3</span></button>'),
          search:html.includes('data-lq="requests"'),
          noSearch:!html2.includes('data-lq'),
          sheet:html.includes('id="lsheet"')&&panel.includes('>Done</button>')&&panel.includes('data-lrm="model:m1"')&&panel.includes('data-lclear'),
          facets:panel.includes('data-lfacet="model"')&&panel.includes('data-lfacet="lane"'),
          desktop:html.includes('data-mbtn="requests-add"'),
          shut:html.includes('aria-expanded="false"')&&html.includes('id="lsw" hidden'),
          noCount:!empty.includes('>Filters <span')&&empty.includes('>Filters</button>')}));"#,
    );
    assert_eq!(
        v["sheetBtn"], true,
        "the phone bar draws a Filters button carrying the chip count"
    );
    assert_eq!(v["search"], true, "the phone bar draws the search box");
    assert_eq!(
        v["noSearch"], true,
        "a list whose spec has no q draws no search box"
    );
    assert_eq!(
        v["sheet"], true,
        "the opened sheet carries the Done button and the same data attributes as the bar"
    );
    assert_eq!(v["facets"], true, "the opened sheet lists the facets");
    assert_eq!(
        v["desktop"], true,
        "the desktop + Filter menu stays in the bar"
    );
    assert_eq!(
        v["shut"], true,
        "the sheet ships shut with the button closed"
    );
    assert_eq!(
        v["noCount"], true,
        "with no chips the button reads Filters with no count"
    );
}

#[test]
fn x72_the_sheet_closes_on_escape_and_returns_focus() {
    let v = run_lbar_script(
        r#"lstart('requests',{facets:[['model','Model']],ranges:[]},()=>{});
         lbar('requests',LV.requests.st,null);
         lsheetOpen('requests');
         const w=els['lsw'];
         const opened={w:w.hidden===false,done:els['done']?els['done'].focusLog.length===1:false};
         keys[0]({key:'Escape'});
         console.log(JSON.stringify({opened,
          shut:w.hidden===true,
          back:els['mb-requests-sheet'].focusLog.length===1}));"#,
    );
    assert_eq!(v["opened"]["w"], true, "opening shows the sheet wrap");
    assert_eq!(v["opened"]["done"], true, "opening focuses the Done button");
    assert_eq!(v["shut"], true, "Escape hides the sheet");
    assert_eq!(v["back"], true, "focus returns to the Filters button");
}

#[test]
fn x72_the_media_query_hides_non_priority_cells() {
    let phone = page_between("@media (max-width:720px){", "@media (max-width:600px){");
    for rule in [
        ".hide-p{display:none}",
        "table:not(.fold) th:first-child{position:sticky;left:0}",
        "table:not(.fold) td:first-child{position:sticky;left:0;",
        ".lbar .lfs{display:inline-flex}",
        ".lbar .ladd,.lbar .lchips{display:none}",
        ".lbar .lsq{display:block;flex:1;min-width:0}",
    ] {
        assert!(phone.contains(rule), "missing phone rule {rule}\n{phone}");
    }
    let sheet = page_between("/* the phone filter sheet", "@media (max-width:720px)");
    for rule in [
        ".lswrap{position:fixed",
        ".lsheet{position:absolute;left:0;right:0;bottom:0;max-height:80%",
        ".lshd{display:flex;justify-content:space-between;padding:12px 16px}",
    ] {
        assert!(sheet.contains(rule), "missing sheet rule {rule}\n{sheet}");
    }
}

/// X112: the text section of drawers.js, between its two markers.
fn text_section() -> &'static str {
    let start = PAGE.find("/* text:start */").expect("text:start marker");
    let end = PAGE.find("/* text:end */").expect("text:end marker");
    &PAGE[start..end]
}

/// `hrow` from requests.js: the Requests page's row builder.
fn hrow_source() -> &'static str {
    let start = PAGE.find("const hrow=").expect("hrow");
    let end = PAGE[start..]
        .find("\n/* ---------- Requests")
        .expect("end of hrow");
    &PAGE[start..start + end]
}

/// Runs the text section in bun with the page's `esc`, a stub `fetch` and a drawer that counts its
/// redraws; `body` sees `loadText`, `textBlocks`, `fillTexts`, `TEXTS` and `calls`.
fn run_text_script(fetch_stub: &str, body: &str) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let section = serde_json::to_string(text_section()).expect("section");
    let hrow = serde_json::to_string(hrow_source()).expect("hrow");
    let script = format!(
        "const SECTION={section};const HROW={hrow};\n\
         const esc=s=>String(s==null?'':s).replace(/[&<>\"']/g,c=>({{'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',\"'\":'&#39;'}}[c]));\n\
         const arr=v=>Array.isArray(v)?v:[],num=v=>typeof v==='number'&&isFinite(v)?v:null,n0=v=>num(v)||0;\n\
         const calls={{fetch:[],render:0,copied:[]}};\n\
         globalThis.fetch=(u,o)=>{{calls.fetch.push([u,o]);return ({fetch_stub})(u,o)}};\n\
         const renderDrawer=()=>{{calls.render++}},copy=t=>calls.copied.push(t),ic=()=>'';\n\
         const api=new Function('esc','renderDrawer','copy','ic','arr','num','n0',SECTION+';'+HROW+';return {{loadText,textBlocks,fillTexts,TEXTS,clearTexts,hrow}}')(esc,renderDrawer,copy,ic,arr,num,n0);\n\
         const {{loadText,textBlocks,fillTexts,TEXTS,clearTexts,hrow}}=api;\n\
         const tick=()=>new Promise(r=>setTimeout(r,5));\n\
         const fake=html=>[...html.matchAll(/data-tx=\"([^\"]+)\"/g)].map(m=>({{dataset:{{tx:m[1]}},textContent:''}}));\n\
         const root=nodes=>({{querySelectorAll:()=>nodes}});\n\
         (async()=>{{{body}}})();"
    );
    let mut child = bun()
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start bun");
    child
        .stdin
        .take()
        .expect("bun stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json out")
}

const OK_ANSWER: &str = "async()=>({ok:true,status:200,json:async()=>({at_ms:5,system:['be brief'],tools:['{\"name\":\"Read\"}'],messages:['<img src=x onerror=alert(1)> <a href=\"http://e.test\">x</a>','second'],answer:['done'],cut:false,cuts:[],flags:0})})";

#[test]
fn x112_the_drawer_reads_text_only_on_open() {
    assert_eq!(PAGE.matches("/huddle-router/text").count(), 1);
    assert!(text_section().contains("/huddle-router/text"));
    let load = text_section().find("function loadText(").expect("loadText");
    let url = text_section().find("/huddle-router/text").expect("url");
    assert!(
        url > load.saturating_sub(600),
        "the URL sits beside loadText"
    );
    // The fetch runs from openDrawer for a request, never from a poll or a render.
    let open = PAGE.find("function openDrawer(").expect("openDrawer");
    let open_body = &PAGE[open..open + PAGE[open..].find("\nfunction closeDrawer").expect("end")];
    assert!(open_body.contains("loadText("));
    let render = PAGE.find("function renderDrawer(").expect("renderDrawer");
    let render_body =
        &PAGE[render..render + PAGE[render..].find("\nfunction trapTab").expect("end")];
    assert!(!render_body.contains("loadText("), "a redraw never fetches");
    let v = run_text_script(
        OK_ANSWER,
        "const r={capture:9,t:5};loadText(r);loadText(r);await tick();loadText(r);\n\
         console.log(JSON.stringify({fetches:calls.fetch.length,url:calls.fetch[0][0],opts:calls.fetch[0][1],render:calls.render,state:TEXTS[9].state}))",
    );
    assert_eq!(v["fetches"], 1, "one fetch per request, cached after");
    assert_eq!(v["url"], "/huddle-router/text?capture=9");
    assert_eq!(v["opts"]["cache"], "no-store");
    assert_eq!(v["state"], "ok");
    assert_eq!(v["render"], 1);
}

#[test]
fn x112_text_goes_through_esc() {
    let section = text_section();
    assert!(
        section.contains("esc("),
        "state words and names go through esc"
    );
    assert!(!section.contains("innerHTML"));
    assert!(
        section.contains("textContent"),
        "stored text is set as text"
    );
    let v = run_text_script(
        OK_ANSWER,
        "const r={capture:9,t:5};loadText(r);await tick();const html=textBlocks(r);\n\
         console.log(JSON.stringify({html}))",
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        html.contains("<h4>Input") && html.contains("<h4>Output"),
        "{html}"
    );
    assert!(html.contains("Read"), "tools show their names: {html}");
    assert!(
        !html.contains("be brief") && !html.contains("done") && !html.contains("second"),
        "{html}"
    );
}

#[test]
fn x112_an_html_looking_message_is_shown_as_text() {
    let v = run_text_script(
        OK_ANSWER,
        "const r={capture:9,t:5};loadText(r);await tick();const html=textBlocks(r);\n\
         const nodes=fake(html);fillTexts(root(nodes),r);\n\
         console.log(JSON.stringify({html,nodes}))",
    );
    let html = v["html"].as_str().expect("html");
    assert!(
        !html.contains("<img") && !html.contains("onerror") && !html.contains("<a "),
        "{html}"
    );
    let nodes = v["nodes"].as_array().expect("nodes");
    let shown: Vec<&str> = nodes
        .iter()
        .filter_map(|n| n["textContent"].as_str())
        .collect();
    assert!(
        shown.contains(&"<img src=x onerror=alert(1)> <a href=\"http://e.test\">x</a>"),
        "{shown:?}"
    );
    assert!(shown.contains(&"second") && shown.contains(&"be brief") && shown.contains(&"done"));
}

#[test]
fn x112_text_of_another_request_is_not_shown() {
    let v = run_text_script(
        OK_ANSWER,
        "const r={capture:9,t:6};loadText(r);await tick();const html=textBlocks(r);\n\
         const nodes=fake(html);fillTexts(root(nodes),r);\n\
         console.log(JSON.stringify({html,nodes}))",
    );
    let html = v["html"].as_str().expect("html");
    assert!(html.contains("Text not available"), "{html}");
    assert!(v["nodes"].as_array().expect("nodes").is_empty());
}

#[test]
fn x112_each_not_recorded_state_has_its_words() {
    let v = run_text_script(
        "async()=>({ok:false,status:404})",
        "const off=textBlocks({capture:null,t:5});\n\
         const gone={capture:3,t:5};loadText(gone);await tick();const none=textBlocks(gone);\n\
         const live=textBlocks({t:5,status:200});\n\
         console.log(JSON.stringify({off,none,live}))",
    );
    assert!(
        v["off"].as_str().expect("off").contains(
            "Not recorded: capture was off for this request. Turn it on with <code>huddle capture on</code>."
        ),
        "{}",
        v["off"]
    );
    assert!(
        v["none"].as_str().expect("none").contains(
            "Not recorded: the text was pruned or <code>huddle capture forget</code> removed it."
        ),
        "{}",
        v["none"]
    );
    assert!(v["live"].as_str().expect("live").contains("Requests page"));
    let v = run_text_script(
        "async()=>({ok:true,status:200,json:async()=>({at_ms:5,system:[],tools:[],messages:[],answer:[],cut:false,cuts:[],flags:4})})",
        "const r={capture:3,t:5};loadText(r);await tick();console.log(JSON.stringify({html:textBlocks(r)}))",
    );
    assert!(
        v["html"]
            .as_str()
            .expect("html")
            .contains("Not readable: the answer arrived compressed."),
        "{}",
        v["html"]
    );
    let v = run_text_script(
        "async()=>{throw new Error('down')}",
        "const r={capture:3,t:5};loadText(r);await tick();console.log(JSON.stringify({html:textBlocks(r)}))",
    );
    assert!(
        v["html"]
            .as_str()
            .expect("html")
            .contains("Not readable: the text could not be loaded."),
        "{}",
        v["html"]
    );
}

#[test]
fn x112_the_old_never_keeps_wording_is_gone() {
    assert!(!PAGE.contains(&["never keeps", " the prompt"].concat()));
    assert!(!PAGE.contains("never reach this page"));
    assert!(PAGE.contains(
        "Prompt and answer text is kept only while capture is on, in a private file on this machine."
    ));
    assert!(
        PAGE.contains(
            "Prompt text is shown only in a request's drawer, and only when capture is on."
        )
    );
}

#[test]
fn x112_a_long_message_is_capped_with_show_all() {
    let v = run_text_script(
        "async()=>({ok:true,status:200,json:async()=>({at_ms:5,system:[],tools:[],messages:['a'.repeat(30000)],answer:[],cut:true,cuts:[{in:'messages',index:0,bytes:5242880}],flags:0})})",
        "const r={capture:3,t:5};loadText(r);await tick();const html=textBlocks(r);const nodes=fake(html);fillTexts(root(nodes),r);\n\
         console.log(JSON.stringify({html,len:nodes[0].textContent.length}))",
    );
    assert_eq!(v["len"], 20_000);
    let html = v["html"].as_str().expect("html");
    assert!(html.contains("data-textall"), "{html}");
    assert!(
        html.contains("5.0 MiB"),
        "a part the router cut says so: {html}"
    );
}

#[test]
fn x112_the_page_stays_under_the_size_cap() {
    assert!(
        SERVED_GZIP.len() <= 72 * 1024,
        "the served page is {} bytes gzipped",
        SERVED_GZIP.len()
    );
}

#[test]
fn x112_a_requests_page_row_carries_its_capture_id_into_the_drawer() {
    let v = run_text_script(
        OK_ANSWER,
        "const r=hrow({capture:12,at_ms:5,upstream_id:'u'},0);const off=hrow({capture:null,at_ms:5},1);\n\
         loadText(r);await tick();const html=textBlocks(r);\n\
         console.log(JSON.stringify({capture:r.capture,off:off.capture,url:calls.fetch[0][0],html,offHtml:textBlocks(off)}))",
    );
    assert_eq!(v["capture"], 12);
    assert!(v["off"].is_null());
    assert_eq!(v["url"], "/huddle-router/text?capture=12");
    assert!(
        !v["html"]
            .as_str()
            .expect("html")
            .contains("Open this request")
    );
    assert!(
        v["offHtml"]
            .as_str()
            .expect("off")
            .contains("capture was off")
    );
}

#[test]
fn x112_closing_the_drawer_drops_every_stored_text() {
    assert!(PAGE.contains("function closeDrawer(){const key=DR&&DR.key;DR=null;clearTexts();"));
    let v = run_text_script(
        OK_ANSWER,
        "const r={capture:9,t:5};loadText(r);await tick();const before=Object.keys(TEXTS).length;\n\
         const late={capture:10,t:5};loadText(late);clearTexts();await tick();\n\
         console.log(JSON.stringify({before,after:Object.keys(TEXTS).length}))",
    );
    assert_eq!(v["before"], 1);
    assert_eq!(
        v["after"], 0,
        "a read that lands after the close is dropped too"
    );
}

#[test]
fn x112_opening_another_request_drops_the_previous_text() {
    let open = PAGE.find("function openDrawer(").expect("openDrawer");
    let body = &PAGE[open..open + PAGE[open..].find("\nfunction closeDrawer").expect("end")];
    let clear = body
        .find("clearTexts()")
        .expect("openDrawer clears the texts");
    assert!(
        clear < body.find("loadText(").expect("loadText"),
        "before it loads the next"
    );
    let v = run_text_script(
        OK_ANSWER,
        "const a={capture:9,t:5};loadText(a);await tick();const had=Object.keys(TEXTS);\n\
         clearTexts();const b={capture:10,t:5};loadText(b);await tick();\n\
         console.log(JSON.stringify({had,now:Object.keys(TEXTS)}))",
    );
    assert_eq!(v["had"], serde_json::json!(["9"]));
    assert_eq!(
        v["now"],
        serde_json::json!(["10"]),
        "one request's text at most"
    );
}

#[test]
fn x112_an_in_flight_live_row_says_when_its_text_comes() {
    let v = run_text_script(
        OK_ANSWER,
        "console.log(JSON.stringify({html:textBlocks({t:5,status:null})}))",
    );
    assert!(
        v["html"]
            .as_str()
            .expect("html")
            .contains("Text is readable once the request finishes.")
    );
}

/// The text of the page that follows the first `needle`, up to `len` bytes, for checks that a call
/// carries its options.
fn x247_after(needle: &str, len: usize) -> &'static str {
    let at = PAGE
        .find(needle)
        .unwrap_or_else(|| panic!("the page has no {needle}"));
    let end = (at + len).min(PAGE.len());
    &PAGE[at..end]
}

#[test]
fn x247_the_drawer_reads_the_models_path_when_it_opens() {
    let call = x247_after("fetch('/huddle-router/models?provider='", 160);
    assert!(
        call.contains("credentials:'same-origin'"),
        "the list read sends same-origin credentials: {call}"
    );
}

#[test]
fn x247_a_tick_posts_json_to_the_models_path() {
    let call = x247_after("fetch('/huddle-router/models',", 200);
    assert!(call.contains("method:'POST'"), "the pick is a POST: {call}");
    assert!(
        call.contains("'content-type':'application/json'"),
        "the pick sends JSON: {call}"
    );
    assert!(
        call.contains("JSON.stringify({provider:"),
        "the body names the provider and the ids: {call}"
    );
}

#[test]
fn x247_the_picker_says_list_unknown() {
    assert!(PAGE.contains("List unknown: showing the built-in list."));
    assert!(PAGE.contains("Saved. Restart Claude Code to see the change in /model."));
}

#[test]
fn x247_the_commands_name_the_models_command() {
    assert!(PAGE.contains("cmd(`/huddle:${x.id}:models`)"));
}

#[test]
fn p6_the_list_read_has_no_this_machine_branch() {
    let read = x247_after("fetch('/huddle-router/models?provider='", 300);
    assert!(
        !read.contains("421") && !PAGE.contains("Pick models on this machine"),
        "a configured dashboard host gets the same list as the loopback: {read}"
    );
    assert!(
        read.contains("typeof d.error==='string'"),
        "only a text error reaches the drawer, never an error object: {read}"
    );
}

#[test]
fn p6_the_drawer_counts_models_in_model_out_of_the_list() {
    assert!(!PAGE.contains("in the picker"));
    assert!(PAGE.contains("`${x.nModels} of ${m} in /model`"));
    assert!(PAGE.contains("`${x.nModels} in /model`"));
    assert!(PAGE.contains("${inModel(x)}"));
}

#[test]
fn c06_the_page_keeps_every_row_in_view_while_config_toml_holds_the_prune() {
    assert!(!PAGE.contains("not_pruning"), "the router never answers it");
    assert!(
        !PAGE.contains("History is not being pruned"),
        "the banner says it"
    );
    assert!(PAGE.contains("if(d.config_fault){HIST.keep=Infinity}"));
    assert!(PAGE.contains("const earliest=()=>HIST.keep===Infinity?0:"));
}
