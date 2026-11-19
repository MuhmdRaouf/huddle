//! Request capture: what the router keeps per request while capture is on.

pub mod budget;
pub mod ids;
pub mod tap;

use hyper::body::Bytes;

use budget::Budget;

/// The most request-body bytes one request may hand to the sink: 8 MiB.
pub const PER_REQUEST_BYTES: u64 = 8 * 1024 * 1024;

/// The most bytes in flight between the tap and the recorder, over every request: 64 MiB.
pub const TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// What the request path hands the recorder. Bodies only: no header map and no header value
/// is part of a message.
#[derive(Debug)]
pub enum CaptureMsg {
    /// Request body bytes of one request, in order.
    Request { capture: u64, data: Bytes },
    /// The request's capture is incomplete: its budget ran out. Nothing more follows for it.
    Dropped { capture: u64 },
}

/// Where the tap sends messages. `send` never blocks and never fails the request: a sink that
/// cannot take a message drops it, and hands the bytes of a dropped `Request` back with
/// `Budget::release`.
pub trait CaptureSink: Send + Sync {
    /// The bytes in flight, shared by every request; the tap reserves here before it sends.
    fn budget(&self) -> &Budget;
    fn send(&self, msg: CaptureMsg);
}
