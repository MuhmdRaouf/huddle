//! The request body tap: hands each body byte of one request to the capture sink once.

use std::sync::Arc;

use hyper::body::Bytes;

use super::{CaptureMsg, CaptureSink, PER_REQUEST_BYTES};

/// Reads one request's body on its way to the upstream. It clones each chunk (a reference
/// count, no copy) and sends it; the request's own bytes are never touched.
pub struct RequestTap {
    capture: u64,
    sink: Arc<dyn CaptureSink>,
    sent: u64,
    dropped: bool,
}

impl RequestTap {
    pub fn new(capture: u64, sink: Arc<dyn CaptureSink>) -> RequestTap {
        RequestTap {
            capture,
            sink,
            sent: 0,
            dropped: false,
        }
    }

    /// Sends `data`. Past this request's budget, or when the shared budget is spent, the request
    /// is marked dropped once and nothing more is sent for it.
    pub fn chunk(&mut self, data: &Bytes) {
        if self.dropped || data.is_empty() {
            return;
        }
        let len = data.len() as u64;
        if self.sent.saturating_add(len) > PER_REQUEST_BYTES || !self.sink.budget().take(len) {
            self.dropped = true;
            self.sink.send(CaptureMsg::Dropped {
                capture: self.capture,
            });
            return;
        }
        self.sent += len;
        self.sink.send(CaptureMsg::Request {
            capture: self.capture,
            data: data.clone(),
        });
    }
}
