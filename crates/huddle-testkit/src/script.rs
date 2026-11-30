//! Executable files a test writes and then runs.

use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes `contents` to `path` with mode 755, from a child `sh`.
///
/// A test that writes the file itself holds a write fd for a moment. A fork in
/// another test thread inherits that fd until it execs, and an exec of the file
/// meanwhile fails with ETXTBSY. Here this process never opens the file for
/// writing, so no fork can inherit a writer.
pub fn write_executable(path: &Path, contents: &str) -> io::Result<()> {
    let mut child = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(contents.as_bytes()),
        None => Ok(()),
    };
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "write {}: sh exited {}: {}",
            path.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    written
}

/// The system tools `plugin/dist/run` and its test stand-ins call, never `gh`.
const DIST_RUN_TOOLS: &[&str] = &[
    "sh",
    "mkdir",
    "chmod",
    "mv",
    "rm",
    "ln",
    "readlink",
    "sed",
    "grep",
    "dirname",
    "sleep",
    "shasum",
    "sha256sum",
    "cp",
    "cat",
    "curl",
    "env",
];

/// A folder under `root` of links to the system tools `plugin/dist/run` calls, for a test's
/// PATH in place of `/usr/bin:/bin`: no tool the test did not name, so a real `gh` (which CI
/// runners ship in `/usr/bin`) never runs. A fake `gh` goes in the test's own shims folder.
pub fn dist_run_tools(root: &Path) -> io::Result<std::path::PathBuf> {
    let dir = root.join("system-tools");
    std::fs::create_dir_all(&dir)?;
    for tool in DIST_RUN_TOOLS {
        let link = dir.join(tool);
        if link.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(found) = ["/bin", "/usr/bin"]
            .iter()
            .map(|folder| Path::new(folder).join(tool))
            .find(|path| path.exists())
        {
            std::os::unix::fs::symlink(found, link)?;
        }
    }
    if dir.join("gh").symlink_metadata().is_ok() {
        return Err(io::Error::other("a gh link in the test tools"));
    }
    Ok(dir)
}
