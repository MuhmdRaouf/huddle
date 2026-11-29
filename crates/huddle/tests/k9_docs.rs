use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn h2(text: &str) -> Vec<String> {
    let mut code = false;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with("```") {
            code = !code;
        } else if !code && let Some(title) = line.strip_prefix("## ") {
            out.push(title.trim().to_string());
        }
    }
    out
}

#[test]
fn k9_readme_sections_follow_the_approved_order() {
    let text = read("README.md");
    assert_eq!(
        h2(&text),
        [
            "Quick start",
            "Installation",
            "Providers",
            "Delegation",
            "MCP",
            "Dashboard",
            "Commands",
            "How it works",
            "Troubleshooting",
            "Development",
            "Support",
            "License",
        ]
    );
    let base = base_readme(&repo()).unwrap_or_else(|e| panic!("{e}"));
    // The top block is kept as main has it, except the Rust badge, which names the pinned toolchain.
    let top = |s: &str| {
        s.lines()
            .take(16)
            .map(|line| match line.split_once("badge/Rust-") {
                Some((head, tail)) => {
                    let rest = tail.split_once('-').map_or("", |(_, rest)| rest);
                    format!("{head}badge/Rust-<pinned>-{rest}")
                }
                None => line.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(top(&text), top(&base));
    let mise: toml::Table = std::fs::read_to_string(repo().join("mise.toml"))
        .expect("mise.toml")
        .parse()
        .expect("mise.toml is TOML");
    let rust = &mise["tools"]["rust"];
    let pinned = rust
        .as_str()
        .or_else(|| rust.get("version").and_then(toml::Value::as_str))
        .expect("mise.toml pins rust");
    assert!(
        text.contains(&format!("badge/Rust-{pinned}-")),
        "the README's Rust badge names {pinned}"
    );
}

/// The README as the base has it: local `main`, else `origin/main` (a clone of one branch, a CI run on a pull
/// request). An error names every ref tried, so a checkout with no base fails instead of passing.
fn base_readme(dir: &Path) -> Result<String, String> {
    let refs = ["main", "origin/main"];
    for base in refs {
        let out = Command::new("git")
            .args(["show", &format!("{base}:README.md")])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .map_err(|e| format!("git show: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    Err(format!(
        "no base README: git show <ref>:README.md failed for {}; fetch main first",
        refs.join(", ")
    ))
}

#[test]
fn p10_the_base_readme_comes_from_origin_main_when_no_local_main_exists() {
    let home = huddle_testkit::temp_home::TempHome::new();
    let repo = home.make_repo().expect("repo");
    for args in [
        &["update-ref", "refs/remotes/origin/main", "HEAD"][..],
        &["checkout", "-q", "-b", "feature"],
        &["branch", "-q", "-D", "main"],
    ] {
        home.git(&repo, args).expect("git");
    }
    assert_eq!(base_readme(&repo).as_deref(), Ok("# test repo\n"));
}

#[test]
fn p10_a_checkout_with_no_base_ref_fails_and_names_the_refs_it_tried() {
    let home = huddle_testkit::temp_home::TempHome::new();
    let repo = home.make_repo().expect("repo");
    home.git(&repo, &["checkout", "-q", "-b", "feature"])
        .expect("git");
    home.git(&repo, &["branch", "-q", "-D", "main"])
        .expect("git");
    let err = base_readme(&repo).expect_err("no base ref");
    assert!(err.contains("main, origin/main"), "{err}");
}

const OLD: &[&str] = &["-plugin-cc", "/zai:", "/<p>:", "zai:glm"];

fn assert_no_old_names(rel: &str, text: &str) {
    for old in OLD {
        assert!(!text.contains(old), "{rel} still names {old}");
    }
}

fn markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            markdown_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
}

#[test]
fn k9_no_doc_names_a_provider_plugin_or_an_old_command() {
    for rel in ["README.md", "AGENTS.md", "CLAUDE.md"] {
        assert_no_old_names(rel, &read(rel));
    }
    let mut files = Vec::new();
    for dir in ["docs", "plugin"] {
        markdown_files(&repo().join(dir), &mut files);
    }
    for file in files {
        let rel = file.strip_prefix(repo()).expect("under repo");
        assert_no_old_names(&rel.display().to_string(), &read(&rel.to_string_lossy()));
    }
    let changelog = read("CHANGELOG.md");
    let current = changelog.split("\n## 0.0.5").next().expect("split");
    assert_no_old_names("CHANGELOG.md (0.0.6)", current);
}

#[test]
fn k9_the_catalog_has_no_key_file() {
    let source = read("crates/huddle-catalog/src/providers.rs");
    assert!(!source.contains("key_file"), "the catalog names a key file");
    let tests = read("crates/huddle-catalog/tests/catalog.rs");
    assert!(
        !tests.contains("key_file"),
        "a catalog test names a key file"
    );
}
