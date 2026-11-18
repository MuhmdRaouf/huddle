//! X84: one wording table words a waiting session and its agents the same on every page.

const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const AGENTS_JS: &str = include_str!("../src/dashboard/pages/agents.js");
const SESSIONS_JS: &str = include_str!("../src/dashboard/pages/sessions.js");

#[test]
fn x84_one_wording_table() {
    assert!(
        CORE_JS.contains("WAIT_WORD"),
        "core.js holds the one wording table next to sstate"
    );
    for word in [
        "needs_you:'Needs you'",
        "your_turn:'Your turn'",
        "working:'Working'",
        "background:'Background'",
        "idle:'Idle'",
    ] {
        assert!(CORE_JS.contains(word), "the table words {word}");
    }
    assert!(
        CORE_JS.contains("waitWord="),
        "one function reads the table"
    );
    for (name, js) in [("Agents", AGENTS_JS), ("Sessions", SESSIONS_JS)] {
        assert!(
            js.contains("WAIT_WORD"),
            "{name} words through the shared table"
        );
    }
    assert!(
        AGENTS_JS.contains("agentStatePill") && AGENTS_JS.contains("a.s.state"),
        "agentStatePill words a waiting agent by its session's state"
    );
    assert!(
        SESSIONS_JS.contains("sessPill") && SESSIONS_JS.contains("WAIT_WORD[k]"),
        "sessPill words the five states from the table"
    );
    assert!(
        !AGENTS_JS.contains("Waiting on you"),
        "no page words a waiting agent its own way"
    );
}
