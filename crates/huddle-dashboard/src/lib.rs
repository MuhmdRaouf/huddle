//! The dashboard: the page (the files in `src/dashboard/`, joined, minified and gzipped by `build.rs`)
//! and everything that answers it: the state snapshot, the live feed, the history views, the quota
//! fetcher, the model-list fetcher, the model picker's answers and the text endpoint.

pub mod dashboard;
pub mod feed;
pub mod history_cache;
pub mod history_view;
pub mod join;
pub mod live_view;
pub mod model_list;
pub mod model_pick_answer;
pub mod quota;
pub mod text_answer;

/// The joined page, unminified. Only tests read this; the router serves `PAGE_GZIP`, so the plain
/// text is not part of the binary.
pub const PAGE: &str = include_str!(concat!(env!("OUT_DIR"), "/page.html"));

/// The page gzipped at build time: the only copy the binary holds.
pub const PAGE_GZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html.gz"));

#[cfg(test)]
#[path = "../build_support/minify_plan.rs"]
mod minify_plan;

#[cfg(test)]
#[path = "../build_support/esbuild_locate.rs"]
mod esbuild_locate;

#[cfg(test)]
mod served_page_tests {
    use std::io::Read;
    use std::process::Command;

    use flate2::read::GzDecoder;
    use huddle_testkit::temp_home::TempHome;

    use super::{PAGE, PAGE_GZIP};

    fn served() -> String {
        let mut text = String::new();
        GzDecoder::new(PAGE_GZIP)
            .read_to_string(&mut text)
            .expect("the served bytes are gzip");
        text
    }

    fn script_of(page: &str) -> &str {
        let open = page.find("<script>\n").expect("a script tag") + "<script>\n".len();
        let close = page.rfind("</script>").expect("a closing script tag");
        &page[open..close]
    }

    #[test]
    fn e8_minified_page_parses_and_boots() {
        let served = served();
        assert!(served.starts_with("<!doctype html>"));
        assert!(served.contains("<title>Huddle Admin</title>"));
        // The markup is untouched, so every id the script reads is still in the page.
        let markup_start = PAGE.find("<body>").expect("body");
        let markup_end = PAGE.find("<script>").expect("script");
        assert!(served.contains(&PAGE[markup_start..markup_end]));
        // Minifying never grows the page.
        assert!(served.len() <= PAGE.len());

        // The same parse check `mise run dashboard:check` runs: bun builds the served script.
        let home = TempHome::new();
        let file = home.root().join("page-script.js");
        std::fs::write(&file, script_of(&served)).expect("write the script");
        let out = Command::new("bun")
            .args(["build", "--no-bundle"])
            .arg(&file)
            .output()
            .expect("bun is not installed: run `mise run setup`");
        assert!(
            out.status.success(),
            "bun build failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
