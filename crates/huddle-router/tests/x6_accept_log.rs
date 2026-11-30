use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use huddle_router::crashlog::Logger;
use huddle_router::health::{FdGauge, health_answer};
use huddle_router::server::{ACCEPT_LOG_EVERY, AcceptLog};

fn collecting() -> (Logger, Arc<Mutex<Vec<String>>>) {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&lines);
    let log: Logger = Arc::new(move |line| sink.lock().expect("lines").push(line));
    (log, lines)
}

#[test]
fn x6_an_accept_error_logs_one_line_per_minute() {
    let (log, lines) = collecting();
    let mut accept_log = AcceptLog::new(log);
    let start = Instant::now();
    let error = io::Error::from_raw_os_error(libc::EMFILE);

    accept_log.failed(start, &error);
    accept_log.failed(start + Duration::from_secs(1), &error);
    accept_log.failed(start + ACCEPT_LOG_EVERY - Duration::from_millis(1), &error);
    {
        let lines = lines.lock().expect("lines");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("huddle-router: accept failed: "),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains(&format!("(os error {})", libc::EMFILE)),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains(&format!("{:?}", error.kind())),
            "{}",
            lines[0]
        );
    }

    accept_log.failed(start + ACCEPT_LOG_EVERY, &error);
    assert_eq!(lines.lock().expect("lines").len(), 2);
}

async fn body_text(gauge: &FdGauge) -> String {
    let answer = health_answer(&[], gauge, None, &[]);
    let bytes = BodyExt::collect(answer.into_body())
        .await
        .expect("body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

#[tokio::test]
async fn x6_health_shows_the_limit_and_the_open_count() {
    let gauge = FdGauge::default();
    assert!(
        body_text(&gauge)
            .await
            .contains(r#""open_files_limit":null,"open_files":null"#),
        "before the first sample"
    );
    gauge.set(8192, 41);
    assert!(
        body_text(&gauge)
            .await
            .contains(r#""open_files_limit":8192,"open_files":41,"#)
    );
}
