//! The rest of a refused request body, read and thrown away, so a client still uploading can read
//! the answer: closing with unread bytes makes the kernel send a reset in its place.

use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Body, Buf};

/// How far past the body limit a refused body is still read: 64 KiB.
pub const DISCARD_SLACK: u64 = 64 * 1024;

/// The longest a refused body is read: 2 s.
pub const DISCARD_TIME: Duration = Duration::from_secs(2);

/// Reads and drops `body` until it ends, fails, `max_bytes` have been read or `max_time` has
/// passed, whichever comes first. Nothing read is kept. Returns the bytes read.
pub async fn discard<B>(mut body: B, max_bytes: u64, max_time: Duration) -> u64
where
    B: Body + Unpin,
{
    let mut read: u64 = 0;
    let reading = async {
        while read < max_bytes {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(datum) = frame.into_data() {
                        read = read.saturating_add(datum.remaining() as u64);
                    }
                }
                Some(Err(_)) | None => break,
            }
        }
    };
    // The time bound ends the read; what was read so far is the answer either way.
    let _ = tokio::time::timeout(max_time, reading).await;
    read
}
