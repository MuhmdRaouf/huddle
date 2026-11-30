use std::fs;
use std::path::PathBuf;

fn plugin(rel: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join("plugin").join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn front_matter(text: &str) -> &str {
    let rest = text.strip_prefix("---\n").expect("front matter");
    let end = rest.find("\n---\n").expect("closing fence");
    &rest[..end]
}

#[test]
fn run_tells_claude_to_run_the_word_through_dist_run() {
    let text = plugin("commands/run.md");
    let fm = front_matter(&text);
    assert!(fm.contains("allowed-tools: Bash(sh:*)"), "{fm}");
    assert!(
        !fm.contains("disable-model-invocation"),
        "Claude invokes run itself"
    );
    assert!(
        text.contains(r#"sh "${CLAUDE_PLUGIN_ROOT}/dist/run" run <harness>"#),
        "{text}"
    );
}

#[test]
fn status_result_and_cancel_are_user_only_and_run_their_word() {
    for (file, word) in [
        ("commands/status.md", "status"),
        ("commands/result.md", "result"),
        ("commands/cancel.md", "cancel"),
    ] {
        let text = plugin(file);
        let fm = front_matter(&text);
        assert!(
            fm.contains("disable-model-invocation: true"),
            "{file}: {fm}"
        );
        assert!(fm.contains("allowed-tools: Bash(sh:*)"), "{file}: {fm}");
        let call = format!(r#"!`sh "${{CLAUDE_PLUGIN_ROOT}}/dist/run" {word} $ARGUMENTS 2>&1`"#);
        assert!(text.contains(&call), "{file} must run its word: {text}");
    }
}

#[test]
fn status_and_result_hand_back_verbatim() {
    assert!(plugin("commands/status.md").contains("Do not summarize or condense it."));
    assert!(plugin("commands/result.md").contains("Do not summarize or condense it."));
}

#[test]
fn the_delegate_agent_is_a_thin_verbatim_forwarder() {
    let text = plugin("agents/delegate.md");
    let fm = front_matter(&text);
    assert!(fm.contains("name: delegate"));
    assert!(fm.contains("tools: Bash"));
    assert!(text.contains("exactly as it is"), "{text}");
    assert!(text.contains("Never turn a failed delegation into your own attempt."));
}

#[test]
fn the_delegate_skill_says_how_to_accept_or_return() {
    let text = plugin("skills/delegate/SKILL.md");
    let fm = front_matter(&text);
    assert!(fm.contains("name: delegate"));
    assert!(text.contains("result <id> --accept"));
    assert!(text.contains("result <id> --return"));
    assert!(text.contains("Never turn a failed or incomplete job into your own implementation"));
}

/// Every command file under `plugin/commands/`, as a path relative to `plugin/`.
fn command_files() -> Vec<String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugin");
    let mut found = Vec::new();
    let mut dirs = vec![root.join("commands")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read commands") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                let rel = path.strip_prefix(&root).expect("under plugin");
                found.push(rel.display().to_string());
            }
        }
    }
    found.sort();
    found
}

/// Only the user starts a huddle command: a prompt injection cannot make Claude run setup,
/// update or a provider's remove. `run` stays open to Claude: delegation is its purpose.
#[test]
fn s51_every_command_but_run_is_user_only() {
    let files = command_files();
    assert!(files.len() > 20, "{files:?}");
    let open: Vec<&String> = files
        .iter()
        .filter(|file| file.as_str() != "commands/run.md")
        .filter(|file| !front_matter(&plugin(file)).contains("disable-model-invocation: true"))
        .collect();
    assert!(
        open.is_empty(),
        "Claude can invoke these by itself: {open:?}"
    );
    assert!(!front_matter(&plugin("commands/run.md")).contains("disable-model-invocation"));
}

/// The frontmatter faults a strict YAML parser refuses: a repeated key, an unquoted value that
/// holds `: ` or ` #` or starts with a YAML indicator, and a quoted value that is not closed.
fn frontmatter_faults(front: &str) -> Vec<String> {
    let mut faults = Vec::new();
    let mut keys: Vec<&str> = Vec::new();
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else {
            faults.push(format!("not a key: {line}"));
            continue;
        };
        if keys.contains(&key) {
            faults.push(format!("repeated key {key}"));
        }
        keys.push(key);
        let value = value.trim();
        match value.chars().next() {
            Some(quote @ ('\'' | '"')) => {
                if value.len() < 2 || !value.ends_with(quote) {
                    faults.push(format!("{key}: an unclosed quote"));
                }
            }
            Some(first) => {
                if "[]{},&*!|>%@`#".contains(first) {
                    faults.push(format!("{key}: starts with {first} unquoted"));
                }
                if value.contains(": ") || value.contains(" #") {
                    faults.push(format!("{key}: holds `: ` or ` #` unquoted"));
                }
            }
            None => {}
        }
    }
    faults
}

#[test]
fn s82_every_command_has_valid_yaml_frontmatter() {
    let faults: Vec<String> = command_files()
        .iter()
        .flat_map(|file| {
            frontmatter_faults(front_matter(&plugin(file)))
                .into_iter()
                .map(move |fault| format!("{file}: {fault}"))
        })
        .collect();
    assert!(
        faults.is_empty(),
        "invalid frontmatter:\n{}",
        faults.join("\n")
    );
}

#[test]
fn c04_every_agent_and_skill_has_valid_yaml_frontmatter() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugin");
    let mut files: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("agents")).expect("read agents") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".md") {
            files.push(format!("agents/{name}"));
        }
    }
    for entry in fs::read_dir(root.join("skills")).expect("read skills") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if root.join("skills").join(&name).join("SKILL.md").is_file() {
            files.push(format!("skills/{name}/SKILL.md"));
        }
    }
    assert!(files.iter().any(|f| f.starts_with("agents/")), "{files:?}");
    assert!(files.iter().any(|f| f.starts_with("skills/")), "{files:?}");
    let faults: Vec<String> = files
        .iter()
        .flat_map(|file| {
            frontmatter_faults(front_matter(&plugin(file)))
                .into_iter()
                .map(move |fault| format!("{file}: {fault}"))
        })
        .collect();
    assert!(
        faults.is_empty(),
        "invalid frontmatter:\n{}",
        faults.join("\n")
    );
}
