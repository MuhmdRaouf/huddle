//! The plugin carries the release version (ticket S84): `plugin.json` and the marketplace's
//! `huddle` entry both say what `VERSION` says, so Claude Code updates the plugin with a release.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn json(rel: &str) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(repo_root().join(rel)).unwrap()).unwrap()
}

#[test]
fn s84_the_plugin_and_its_marketplace_entry_carry_the_version_file() {
    let version = fs::read_to_string(repo_root().join("VERSION")).unwrap();
    let version = version.trim();
    let plugin = json("plugin/.claude-plugin/plugin.json");
    assert_eq!(plugin["version"].as_str(), Some(version), "plugin.json");
    let marketplace = json(".claude-plugin/marketplace.json");
    let entry = marketplace["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "huddle")
        .unwrap();
    assert_eq!(
        entry["version"].as_str(),
        Some(version),
        "marketplace entry"
    );
}

/// The files `scripts/pins-check.js` reads, copied into `dir`.
fn pins_tree(dir: &Path) {
    let root = repo_root();
    let mut files: Vec<PathBuf> = [
        "mise.toml",
        "package.json",
        "Dockerfile",
        ".pre-commit-config.yaml",
        "VERSION",
        "plugin/.claude-plugin/plugin.json",
        ".claude-plugin/marketplace.json",
        "plugin/dist/run",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    for entry in fs::read_dir(root.join(".github/workflows")).unwrap() {
        let name = entry.unwrap().file_name();
        files.push(Path::new(".github/workflows").join(name));
    }
    for file in files {
        let to = dir.join(&file);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(root.join(&file), to).unwrap();
    }
}

fn pins_check(dir: &Path) -> std::process::Output {
    std::process::Command::new("bun")
        .arg(repo_root().join("scripts/pins-check.js"))
        .env("PINS_ROOT", dir)
        .output()
        .expect("run bun")
}

/// Each of the three files that carry the release version fails pins:check with its own line
/// when it differs from VERSION.
#[test]
fn s84_pins_check_names_each_file_whose_version_is_not_version_file() {
    let home = huddle_testkit::temp_home::TempHome::new();
    let version = fs::read_to_string(repo_root().join("VERSION")).unwrap();
    let version = version.trim().to_string();
    let quoted = format!("\"version\": \"{version}\"");
    for (file, from, to, line) in [
        (
            "plugin/.claude-plugin/plugin.json",
            quoted.clone(),
            "\"version\": \"9.9.9\"".to_string(),
            "plugin/.claude-plugin/plugin.json: version is not VERSION",
        ),
        (
            ".claude-plugin/marketplace.json",
            quoted.clone(),
            "\"version\": \"9.9.9\"".to_string(),
            ".claude-plugin/marketplace.json: the huddle entry's version is not VERSION",
        ),
        (
            "plugin/dist/run",
            format!("\nversion={version}\n"),
            "\nversion=9.9.9\n".to_string(),
            "plugin/dist/run: version is not VERSION",
        ),
    ] {
        let dir = home.root().join(file.replace('/', "_"));
        pins_tree(&dir);
        let clean = pins_check(&dir);
        assert!(
            clean.status.success(),
            "the copied tree fails: {}",
            String::from_utf8_lossy(&clean.stderr)
        );
        let text = fs::read_to_string(dir.join(file)).unwrap();
        assert!(text.contains(&from), "{file} holds no {from}");
        fs::write(dir.join(file), text.replacen(&from, &to, 1)).unwrap();

        let out = pins_check(&dir);

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{file}: a wrong version passed");
        assert!(stderr.contains(line), "{file}: {stderr}");
    }
}
