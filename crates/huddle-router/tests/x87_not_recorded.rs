// X87: a row with no recorded tokens says "not recorded", not 0.
// The shared token cell carries an explicit unknown branch, and the Models and Usage
// token cells route through it.
const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const MODELS_JS: &str = include_str!("../src/dashboard/pages/models.js");
const USAGE_JS: &str = include_str!("../src/dashboard/pages/usage.js");

#[test]
fn x87_a_token_cell_has_a_not_recorded_branch() {
    assert!(
        CORE_JS.contains("tokCell"),
        "core.js defines the shared token cell"
    );
    assert!(
        CORE_JS.contains("not recorded"),
        "the unknown branch prints not recorded"
    );
    assert!(
        CORE_JS.contains("known===false"),
        "the branch tests the flag itself, never truthiness"
    );
    assert!(
        CORE_JS.contains("n_unknown<t.n"),
        "history rows read their unknown count, never a bare zero"
    );
    assert!(
        MODELS_JS.contains("tokCell("),
        "the Models tokens and cache-hit cells use tokCell"
    );
    assert!(
        USAGE_JS.contains("tokCell("),
        "the Usage cache-read cell uses tokCell"
    );
}
