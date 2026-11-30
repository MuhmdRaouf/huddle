//! The `[router]` table of `config.toml`: the router's own settings, read once at start.

use std::path::Path;

/// `[router] http2`: whether the router offers HTTP/2 to the API host. True when the file, the
/// table or the key is missing, when the value is not a boolean, and when the file does not parse.
pub fn http2_enabled(config_path: &Path) -> bool {
    huddle_config::fault::read_config(config_path)
        .ok()
        .flatten()
        .and_then(|read| read.table.get("router")?.get("http2")?.as_bool())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_testkit::temp_home::TempHome;

    #[test]
    fn x52_http2_enabled_reads_config() {
        let home = TempHome::new();
        let config = home.root().join("config.toml");
        assert!(http2_enabled(&config), "a missing file");
        std::fs::write(&config, "[history]\nkeep_days = 7\n").expect("write");
        assert!(http2_enabled(&config), "a missing key");
        std::fs::write(&config, "[router]\nhttp2 = false\n").expect("write");
        assert!(!http2_enabled(&config), "switched off");
        std::fs::write(&config, "[router]\nhttp2 = \"no\"\n").expect("write");
        assert!(http2_enabled(&config), "a malformed value");
    }
}
