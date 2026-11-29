//! Request capture: what the router keeps per request while capture is on.

pub mod blocks;
pub mod budget;
pub mod ids;
pub mod parse;
pub mod recorder;
pub mod redact;
pub mod shape;
pub mod tap;
pub mod zip;

use hyper::body::Bytes;
use tokio::sync::oneshot;

use budget::Budget;

/// The most request-body bytes one request may hand to the sink: 8 MiB.
pub const PER_REQUEST_BYTES: u64 = 8 * 1024 * 1024;

/// The most answer bytes one request may hand to the sink: 8 MiB.
pub const PER_ANSWER_BYTES: u64 = 8 * 1024 * 1024;

/// The most bytes in flight between the tap and the recorder, over every request: 64 MiB.
pub const TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// What the request path hands the recorder. Bodies only: no header map and no header value
/// is part of a message.
#[derive(Debug)]
pub enum CaptureMsg {
    /// Request body bytes of one request, in order.
    Request { capture: u64, data: Bytes },
    /// Answer bytes of one request, in order, as the upstream sent them (after the router's key
    /// blanking). `encoded` is true when the answer's `content-encoding` is not `identity`.
    Answer {
        capture: u64,
        data: Bytes,
        encoded: bool,
    },
    /// The answer is over: it ended, was cut, or the client left. `bytes` counts every answer
    /// byte the tap saw, sent or not; nothing more follows for this capture.
    End {
        capture: u64,
        bytes: u64,
        sse: bool,
        status: u16,
    },
    /// The request's capture is incomplete: its budget ran out. Nothing more follows for it.
    Dropped { capture: u64 },
}

/// Where the tap sends messages. `send` never blocks and never fails the request: a sink that
/// cannot take a message drops it, and hands the bytes of a dropped `Request` or `Answer` back with
/// `Budget::release`.
pub trait CaptureSink: Send + Sync {
    /// The bytes in flight, shared by every request; the tap reserves here before it sends.
    fn budget(&self) -> &Budget;
    fn send(&self, msg: CaptureMsg);
    /// Stores no text for a capture id below `before`, whether its bytes have arrived or not.
    /// The receiver answers once that holds; `None` means the sink holds nothing.
    fn forget(&self, _before: u64) -> Option<oneshot::Receiver<()>> {
        None
    }
}
