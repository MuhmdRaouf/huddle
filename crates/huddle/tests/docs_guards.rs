use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Finds `crates/x/...rs:test_name` references in a document.
fn rust_refs(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for raw in
        text.split(|c: char| c.is_whitespace() || c == '|' || c == '`' || c == ',' || c == ')')
    {
        if let Some(rest) = raw.strip_prefix("crates/")
            && let Some((path, name)) = rest.split_once(".rs:")
        {
            let test = name
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
                .to_string();
            found.push((format!("crates/{path}.rs"), test));
        }
    }
    found
}

fn assert_refs_exist(doc: &str) {
    let root = repo_root();
    let text = fs::read_to_string(root.join(doc)).expect("read doc");
    let refs = rust_refs(&text);
    assert!(!refs.is_empty(), "{doc} names no Rust test");
    for (path, test) in refs {
        let source = fs::read_to_string(root.join(&path))
            .unwrap_or_else(|_| panic!("{doc}: missing {path}"));
        assert!(
            source.contains(&format!("fn {test}")),
            "{doc}: no test {test} in {path}"
        );
    }
}

#[test]
fn every_test_the_test_plan_names_exists() {
    assert_refs_exist("docs/TESTPLAN.md");
}

#[test]
fn every_guard_an_incident_names_exists() {
    assert_refs_exist("docs/INCIDENTS.md");
}

#[test]
fn x173_the_incidents_hold_the_three_new_cases() {
    let incidents = doc("docs/INCIDENTS.md");
    let cases: Vec<&str> = incidents
        .split("\n## ")
        .filter(|section| section.starts_with("2026-11-20"))
        .collect();
    for word in ["health", "encoded answer", "proxy"] {
        let section = cases
            .iter()
            .find(|section| {
                section
                    .lines()
                    .next()
                    .is_some_and(|heading| heading.to_lowercase().contains(word))
            })
            .copied()
            .unwrap_or_else(|| panic!("INCIDENTS has no 2026-11-20 heading about {word}"));
        assert!(
            section.contains("Guard:"),
            "the 2026-11-20 {word} case holds no Guard: line"
        );
    }
}

#[test]
fn every_relative_markdown_link_resolves() {
    let root = repo_root();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read").flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == "target" || name == "node_modules" || name == ".agents" {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if name.ends_with(".md") {
                check_links(&path);
            }
        }
    }
}

fn check_links(file: &Path) {
    let text = fs::read_to_string(file).expect("read");
    let dir = file.parent().expect("parent");
    let mut rest = text.as_str();
    while let Some(at) = rest.find("](") {
        rest = &rest[at + 2..];
        let Some(end) = rest.find(')') else { break };
        let target = &rest[..end];
        rest = &rest[end..];
        if target.starts_with("http") || target.starts_with('#') || target.starts_with("mailto:") {
            continue;
        }
        let path = target.split('#').next().unwrap_or(target);
        if path.is_empty() {
            continue;
        }
        assert!(
            dir.join(path).exists(),
            "{}: broken link {target}",
            file.display()
        );
    }
}

fn doc(path: &str) -> String {
    fs::read_to_string(repo_root().join(path)).unwrap_or_else(|_| panic!("read {path}"))
}

/// Whether a line says the database holds no prompt text; the case does not matter.
fn says_no_prompt(line: &str) -> bool {
    line.to_lowercase().contains("no prompt")
}

#[test]
fn l34_docs_state_the_release_changes() {
    let changelog = doc("CHANGELOG.md");
    let release = changelog
        .split("\n## ")
        .find(|section| section.starts_with("0.0.9"))
        .expect("CHANGELOG has a 0.0.9 section");
    for phrase in [
        "replay prefix + window + one frame",
        "4 runtime threads",
        "no `huddle mcp` process",
        "without forking `ps`",
        "about 3 seconds faster",
    ] {
        assert!(release.contains(phrase), "CHANGELOG 0.0.9 lacks: {phrase}");
    }

    let incidents = doc("docs/INCIDENTS.md");
    for phrase in [
        "the history fill recreated a removed home",
        "the history fill held whole session logs in memory",
        "a drain that hit its limit did not say what held it",
    ] {
        assert!(incidents.contains(phrase), "INCIDENTS lacks: {phrase}");
    }

    let adr = doc("docs/adr/0004-router-process.md");
    assert!(
        adr.contains("4 worker threads"),
        "ADR 4 lacks the worker threads"
    );
    assert!(
        adr.contains("current-thread"),
        "ADR 4 lacks the supervisor runtime"
    );

    let decisions = doc("docs/DECISIONS.md");
    for phrase in [
        "an upstream never receives a second request it could process",
        "replay prefix + window + one frame",
    ] {
        assert!(decisions.contains(phrase), "DECISIONS lacks: {phrase}");
    }

    let readme = doc("README.md");
    assert!(
        readme.contains("replay prefix + window + one frame"),
        "README lacks the request body bound"
    );
}

#[test]
fn x96_d12_names_every_column() {
    let decisions = doc("docs/DECISIONS.md");
    let d12 = decisions
        .split("\n## ")
        .find(|section| section.starts_with("D12"))
        .expect("DECISIONS has a D12 section");
    let d12 = d12.split_whitespace().collect::<Vec<_>>().join(" ");
    for column in huddle_history::COLUMNS {
        let words: &[&str] = match column {
            "id" => continue,
            "at_ms" => &["time"],
            "session" => &["session"],
            "project" => &["project"],
            "agent" => &["agent"],
            "model" => &["model"],
            "lane" => &["lane"],
            "status" => &["status"],
            "reason" => &["reason"],
            "ttft_ms" => &["time to first token"],
            "dur_ms" => &["duration"],
            "tokens_in" | "cache_read" | "cache_write" | "tokens_out" => &["tokens", "cache"],
            "stop" => &["stop reason"],
            "upstream_id" => &["upstream id"],
            "stream" => &["whether it streamed"],
            "router_us" => &["router time in microseconds"],
            "conn" => &["connection kind"],
            "dial_ms" => &["dial time"],
            "req_bytes" | "resp_bytes" => &["request and answer bytes"],
            "attempts" => &["attempts"],
            "capture" => &["capture id"],
            "cache_write_1h" => &["one-hour cache writes"],
            "msgs" | "tools" | "tool_uses" | "tool_results" | "system_bytes"
            | "last_user_bytes" | "images" | "docs" | "max_tokens" | "thinking"
            | "thinking_budget" | "answer_tool_calls" => &["shape numbers"],
            other => panic!("no D12 words for column {other}"),
        };
        for word in words {
            assert!(d12.contains(word), "D12 lacks `{word}` for column {column}");
        }
    }
}

#[test]
fn x106_the_docs_say_where_text_lives() {
    let decisions = doc("docs/DECISIONS.md");
    let d12 = decisions
        .split("\n## ")
        .find(|section| section.starts_with("D12"))
        .expect("DECISIONS has a D12 section");
    for (name, text) in [
        ("docs/DECISIONS.md D12", d12.to_string()),
        ("AGENTS.md", doc("AGENTS.md")),
        ("docs/USAGE.md", doc("docs/USAGE.md")),
        ("README.md", doc("README.md")),
    ] {
        assert!(text.contains("text.db"), "{name} does not name text.db");
    }
    for name in [
        "AGENTS.md",
        "docs/DECISIONS.md",
        "docs/USAGE.md",
        "README.md",
    ] {
        for line in doc(name).lines().filter(|line| says_no_prompt(line)) {
            assert!(
                line.contains("text.db"),
                "{name}: a line says no prompt without naming text.db: {line}"
            );
        }
    }
}

/// The blanked prefixes live once in `redact.rs`; README must list each of them, so a shape
/// cannot land without its doc line.
#[test]
fn x196_the_readme_lists_every_blanked_prefix() {
    let source = fs::read_to_string(repo_root().join("crates/huddle-router/src/capture/redact.rs"))
        .expect("read redact.rs");
    let readme = doc("README.md");
    let mut prefixes = Vec::new();
    for marker in ["token(b\"", "text: b\""] {
        let mut rest = source.as_str();
        while let Some(at) = rest.find(marker) {
            let tail = &rest[at + marker.len()..];
            let Some(end) = tail.find('"') else { break };
            prefixes.push(&tail[..end]);
            rest = &tail[end..];
        }
    }
    assert!(
        prefixes.len() >= 21,
        "found {} prefixes in redact.rs, expected at least 21: {prefixes:?}",
        prefixes.len()
    );
    for prefix in prefixes {
        assert!(
            readme.contains(&format!("`{prefix}`")),
            "README does not list the blanked prefix `{prefix}`"
        );
    }
}

#[test]
fn x157_the_docs_guard_matches_no_prompt_in_any_case() {
    for line in [
        "No prompt, key or header value is stored.",
        "NO PROMPT, KEY OR HEADER VALUE IS STORED.",
        "no prompt, key or header value is stored",
        "huddle.db holds No Prompt of any request",
    ] {
        assert!(says_no_prompt(line), "the docs guard misses: {line}");
    }
    assert!(!says_no_prompt(
        "text.db holds the prompt text with capture on"
    ));
}
