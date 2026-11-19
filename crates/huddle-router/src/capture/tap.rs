//! The request body tap: hands each body byte of one request to the capture sink once.

use std::sync::Arc;

use hyper::body::Bytes;

use super::{CaptureMsg, CaptureSink, PER_ANSWER_BYTES, PER_REQUEST_BYTES};
use crate::anthropic::AnswerTap;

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

/// What the answer's head says: the facts `End` carries and `Answer` flags.
#[derive(Clone, Copy)]
pub struct AnswerHead {
    pub status: u16,
    pub sse: bool,
    pub encoded: bool,
}

/// Reads one answer on its way to the client, in front of the taps behind it. Every frame, the
/// bytes a judge held first included, is cloned (a reference count, no copy) and sent under the
/// shared budget; the frames are never touched. The capture ends when the tap is dropped, which
/// the pump does on a whole answer, a cut and a client that left alike.
pub struct AnswerCaptureTap {
    capture: u64,
    sink: Arc<dyn CaptureSink>,
    head: AnswerHead,
    seen: u64,
    sent: u64,
    dropped: bool,
    inner: Option<Box<dyn AnswerTap>>,
}

impl AnswerCaptureTap {
    pub fn new(
        capture: u64,
        sink: Arc<dyn CaptureSink>,
        head: AnswerHead,
        inner: Option<Box<dyn AnswerTap>>,
    ) -> AnswerCaptureTap {
        AnswerCaptureTap {
            capture,
            sink,
            head,
            seen: 0,
            sent: 0,
            dropped: false,
            inner,
        }
    }

    /// A tap that sends no answer byte: the capture is marked dropped now, and `End` follows when
    /// the tap is dropped. For an answer that leaves the router without its key blanked.
    pub fn withholding(
        capture: u64,
        sink: Arc<dyn CaptureSink>,
        head: AnswerHead,
        inner: Option<Box<dyn AnswerTap>>,
    ) -> AnswerCaptureTap {
        let mut tap = AnswerCaptureTap::new(capture, sink, head, inner);
        tap.dropped = true;
        tap.sink.send(CaptureMsg::Dropped { capture });
        tap
    }

    /// Sends `data`. Past this answer's budget, or when the shared budget is spent, the capture
    /// is marked dropped once and nothing more is sent for it.
    fn send(&mut self, data: &Bytes) {
        let len = data.len() as u64;
        self.seen += len;
        if self.dropped || len == 0 {
            return;
        }
        if self.sent.saturating_add(len) > PER_ANSWER_BYTES || !self.sink.budget().take(len) {
            self.dropped = true;
            self.sink.send(CaptureMsg::Dropped {
                capture: self.capture,
            });
            return;
        }
        self.sent += len;
        self.sink.send(CaptureMsg::Answer {
            capture: self.capture,
            data: data.clone(),
            encoded: self.head.encoded,
        });
    }
}

impl AnswerTap for AnswerCaptureTap {
    fn chunk(&mut self, chunk: &Bytes) {
        self.send(chunk);
        if let Some(inner) = &mut self.inner {
            inner.chunk(chunk);
        }
    }

    fn prefix(&mut self, chunk: &Bytes) {
        self.send(chunk);
        if let Some(inner) = &mut self.inner {
            inner.prefix(chunk);
        }
    }

    fn end(&mut self) {
        if let Some(inner) = &mut self.inner {
            inner.end();
        }
    }
}

impl Drop for AnswerCaptureTap {
    fn drop(&mut self) {
        self.sink.send(CaptureMsg::End {
            capture: self.capture,
            bytes: self.seen,
            sse: self.head.sse,
            status: self.head.status,
        });
    }
}
