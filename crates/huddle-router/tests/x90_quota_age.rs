// X90: every quota cell shows its age in words; a reading over 15 minutes reads stale.
use huddle_router::dashboard::PAGE;

const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const PROVIDERS_JS: &str = include_str!("../src/dashboard/pages/providers.js");
const USAGE_JS: &str = include_str!("../src/dashboard/pages/usage.js");

#[test]
fn x90_quota_cells_show_their_age() {
    assert!(
        PROVIDERS_JS.contains("quotaAge("),
        "the Providers quota cell shows how old its reading is"
    );
    assert!(
        USAGE_JS.contains("quotaAge("),
        "the Usage plan cell shows how old its reading is"
    );
    assert!(
        CORE_JS.contains("const quotaAge="),
        "the age helper is defined next to quotaBody"
    );
    assert!(
        CORE_JS.contains("stale"),
        "a reading over 15 minutes reads stale"
    );
    assert!(
        CORE_JS.contains("<span class=\"warnc\">"),
        "the stale mark wears the warn colour (warnc on an inner span: cs would mute it)"
    );
    assert!(
        PAGE.contains("quotaAge("),
        "the served page carries the age helper"
    );
}
