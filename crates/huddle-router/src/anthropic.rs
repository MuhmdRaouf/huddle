//! huddle-router: anthropic.
//!
//! The model requests of a decrypted CONNECT: a request whose announced body names a claude
//! model, or a model whose lane forwards bodies without editing them, is relayed upstream as
//! the body arrives; every other body is read whole first and handed to the whole route; a
//! request that is not a model request goes to the pass-through.

use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use huddle_catalog::routing::Route;
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::header::{
    ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue, UPGRADE,
};
use hyper::http::request::Parts;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use tokio::sync::mpsc;

use crate::body;
use crate::capture::tap::RequestTap;
use crate::connect::{IdleKind, idle_close_line};
use crate::dispatch::{RequestContext, RequestEvents};
use crate::lane::{LaneTap, Logger, compressed};
use crate::server::{
    BodyCut, Handler, HandlerFuture, RespBody, anthropic_error, cut_response, empty_body,
    receive_within, safe_path,
};
use crate::sse::Usage;
use crate::telemetry::Telemetry;
use crate::trace::{Side, Target, Trace};
use crate::upstream::{
    Failure, FailureCode, RequestBody, StreamedBody, UpstreamAnswer, UpstreamClient,
    UpstreamRequest, forward_headers, response_headers, upstream_url,
};
use crate::watched::{Watched, quiet_for};

/// How much of an announced body is read before its model picks the route: the model sits at
/// the start of a Claude Code request.
pub const STREAM_HEAD_BYTES: usize = 64 * 1024;

/// The paths of model requests; the query never takes part.
const MODEL_PATHS: [&str; 2] = ["/v1/messages", "/v1/messages/count_tokens"];

/// A request that was read whole and must still be routed by model. A decision made on the
/// request's head rides in `Some`; one that still needs the whole body decides here, in `None`.
pub type WholeRoute = Arc<dyn Fn(Parts, Bytes, Option<Route>) -> HandlerFuture + Send + Sync>;

/// A model request a provider lane takes as its body arrives; the lane's provider id comes
/// from the request's one routing decision.
pub type StreamedRoute =
    Arc<dyn Fn(Parts, Arc<StreamedBody>, &'static str, String) -> HandlerFuture + Send + Sync>;

/// How one answer ended, for whatever the dispatch and the events record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The upstream's answer ended and the client got all of it.
    Finished {
        status: u16,
        bytes: u64,
        trace: Trace,
    },
    /// The upstream failed before the head; the client got the 502 or the 504.
    Failed { code: FailureCode, trace: Trace },
    /// The upstream's body broke after the head.
    Cut { code: FailureCode, bytes: u64 },
    /// The client left, before or after the head.
    ClientClosed { bytes: u64 },
}

/// Told how every answer ends, exactly once per answer.
pub type OutcomeHook = Arc<dyn Fn(AnswerOutcome) + Send + Sync>;

/// The bytes of the answer the client got, when an answer began: a finished or cut answer, or
/// a client that left after some bytes. A failed answer, and a client that left before any
/// byte, have none.
pub fn answer_bytes(outcome: AnswerOutcome) -> Option<u64> {
    match outcome {
        AnswerOutcome::Finished { bytes, .. } | AnswerOutcome::Cut { bytes, .. } => Some(bytes),
        AnswerOutcome::ClientClosed { bytes } if bytes > 0 => Some(bytes),
        AnswerOutcome::ClientClosed { .. } | AnswerOutcome::Failed { .. } => None,
    }
}

/// The route event's status and error line for one answer's outcome.
pub fn event_of(outcome: AnswerOutcome) -> (u16, Option<String>) {
    match outcome {
        AnswerOutcome::Finished { status, .. } => (status, None),
        AnswerOutcome::Failed { code, .. } => (
            if code == FailureCode::ETimedOut {
                504
            } else {
                502
            },
            Some(code.as_str().to_owned()),
        ),
        AnswerOutcome::Cut { code, .. } => (502, Some(format!("stream cut ({})", code.as_str()))),
        AnswerOutcome::ClientClosed { .. } => (499, Some("client closed".to_owned())),
    }
}

/// True for the requests the router routes by model; every other request passes through.
pub(crate) fn is_model_request<B>(req: &Request<B>) -> bool {
    req.method() == Method::POST && MODEL_PATHS.contains(&req.uri().path())
}

/// The model requests of a decrypted conversation and their routes.
pub struct AnthropicPath {
    pub client: Arc<UpstreamClient>,
    /// The Anthropic origin: the scheme, host and path every model request rides to.
    pub target: Uri,
    /// The largest body a request may announce or carry.
    pub body_limit: u64,
    /// The route of a model, decided once per request.
    pub route_of: Arc<dyn Fn(&str) -> Route + Send + Sync>,
    /// Serves a lane-bound body as it arrives.
    pub streamed_route: StreamedRoute,
    /// Serves a request read whole.
    pub whole_route: WholeRoute,
    /// Serves every non-model request inside the CONNECT.
    pub pass_through: Handler,
    /// Told how every answer ends, exactly once per answer.
    pub on_outcome: Option<OutcomeHook>,
    /// Where a streamed request's failure line goes; a whole-body request's line is written by
    /// the route that serves it.
    pub log: Option<Logger>,
}

impl AnthropicPath {
    /// The decrypted conversation's handler: the model requests take the announced-body flow
    /// below, every other request the pass-through.
    pub fn intercept_handler(self: Arc<Self>) -> Handler {
        Arc::new(move |req: Request<Incoming>| {
            let path = Arc::clone(&self);
            Box::pin(async move { path.serve(req).await })
        })
    }

    async fn serve(self: Arc<Self>, req: Request<Incoming>) -> Response<RespBody> {
        if !is_model_request(&req) {
            return (self.pass_through)(req).await;
        }
        self.model_request(req).await
    }

    /// The model request: an announced body within the limit streams once its head names a
    /// model a relay serves; anything else is read whole first, an over-limit or failing body
    /// answered before anything is sent.
    async fn model_request(self: Arc<Self>, req: Request<Incoming>) -> Response<RespBody> {
        let Some(len) = announced(&req, self.body_limit) else {
            let (method, path) = (
                req.method().as_str().to_owned(),
                req.uri().path().to_owned(),
            );
            let tap = tap_of(req.extensions());
            return match receive_within(req, self.body_limit, self.client.idle()).await {
                Ok((parts, body)) => {
                    if let Some(mut tap) = tap {
                        tap.chunk(&body);
                    }
                    (self.whole_route)(parts, body, None).await
                }
                Err(answer) => self.noted_stall(&method, &path, "-", "-", answer),
            };
        };
        if !safe_path(req.uri().path_and_query().map_or("", |pq| pq.as_str())) {
            return bad_path();
        }
        let mut tap = tap_of(req.extensions());
        let (parts, mut body) = req.into_parts();
        let stream = StreamedBody::new(len);
        let idle = self.client.idle();
        let method = parts.method.as_str().to_owned();
        let path = parts.uri.path().to_owned();
        let head = match read_head(&mut body, &stream, idle, tap.as_mut()).await {
            Ok(head) => head,
            Err(answer) => return self.noted_stall(&method, &path, "-", "-", answer),
        };
        let (model, settled) = body::model_head(&head);
        // The lane is decided once for the whole request; the routes below read this decision.
        let route = (self.route_of)(&model);
        let relays = settled
            && (head.len() as u64) < len
            && match route {
                Route::Anthropic => true,
                Route::Lane(provider) => provider.strip.is_empty(),
            };
        if !relays {
            // A head that stopped inside the model name is no decision; the whole route reads
            // the model off the complete body itself.
            let decided = settled.then_some(route);
            return match fill(body, Arc::clone(&stream), idle, tap).await {
                Ok(()) => {
                    let whole = stream.take_whole();
                    drop(stream);
                    match whole {
                        Some(whole) => (self.whole_route)(parts, whole, decided).await,
                        None => cut_response(),
                    }
                }
                Err(answer) => {
                    let lane = match route {
                        Route::Anthropic => "anthropic",
                        Route::Lane(provider) => provider.id,
                    };
                    self.noted_stall(&method, &path, &model, lane, answer)
                }
            };
        }
        // The rest of the body fills the stream while the answer is already being relayed; the
        // hold keeps the filler at the upstream's pace until the route is done with the body.
        // Once the route and every reader are done, the rest of the upload is read and dropped.
        let _routing = stream.route_hold();
        tokio::spawn(fill(body, Arc::clone(&stream), idle, tap));
        match route {
            Route::Anthropic => {
                let events = RequestEvents::from_parts(&parts);
                events.track("anthropic", &model);
                let answer = self.forward_streamed(parts, stream).await;
                if let Some(log) = &self.log
                    && (answer.extensions().get::<UpstreamFailure>().is_some()
                        || answer.extensions().get::<Telemetry>().is_some())
                {
                    log(anthropic_line(&method, &path, &model, &answer));
                }
                answer
            }
            Route::Lane(provider) => (self.streamed_route)(parts, stream, provider.id, model).await,
        }
    }

    /// Writes the one log line of an answer that ended in an upload stall (a 504 carrying its
    /// failure), under `lane`; every other answer passes untouched.
    fn noted_stall(
        &self,
        method: &str,
        path: &str,
        model: &str,
        lane: &str,
        answer: Response<RespBody>,
    ) -> Response<RespBody> {
        if let Some(log) = &self.log
            && answer.extensions().get::<UpstreamFailure>().is_some()
        {
            log(failure_line(method, path, model, lane, &answer));
        }
        answer
    }

    /// A model request whose body is in hand, Anthropic-bound: the client's headers and bytes
    /// pass unchanged.
    pub async fn forward_whole(&self, parts: Parts, body: Bytes) -> Response<RespBody> {
        let events = RequestEvents::from_parts(&parts);
        let request = match self.request(&parts, RequestBody::Whole(body)) {
            Ok(request) => request,
            Err(answer) => return unsent(&events, answer),
        };
        events.note_request(&request.body);
        events.mark_sent();
        let usage_out = Arc::new(Mutex::new(None));
        let mut done = OutcomeWatch::new(Some(self.answer_hook(events.clone(), &usage_out)));
        match self.client.send(request).await {
            Ok(answer) => {
                let telemetry = events.note_attempt(&answer.trace);
                let shape = answer_shape(&answer, &events, usage_out);
                with_telemetry(
                    stream_answer(answer, self.client.idle(), done, shape),
                    telemetry,
                )
            }
            Err(failure) if failure.client_closed => {
                done.finish(AnswerOutcome::ClientClosed { bytes: 0 });
                cut_response()
            }
            Err(failure) => {
                let telemetry = events.note_attempt(&failure.trace);
                done.finish(AnswerOutcome::Failed {
                    code: failure.code,
                    trace: failure.trace,
                });
                with_telemetry(failed(failure), telemetry)
            }
        }
    }

    /// A model request relayed as its body arrives: the upstream reads the stream while the
    /// client fills it. A client that stopped short ends the call with no answer.
    async fn forward_streamed(
        &self,
        parts: Parts,
        stream: Arc<StreamedBody>,
    ) -> Response<RespBody> {
        let events = RequestEvents::from_parts(&parts);
        let request = match self.request(&parts, RequestBody::Streamed(Arc::clone(&stream))) {
            Ok(request) => request,
            Err(answer) => return unsent(&events, answer),
        };
        events.note_request(&request.body);
        events.mark_sent();
        let usage_out = Arc::new(Mutex::new(None));
        let mut done = OutcomeWatch::new(Some(self.answer_hook(events.clone(), &usage_out)));
        match self.client.send(request).await {
            Ok(answer) => {
                let telemetry = events.note_attempt(&answer.trace);
                let shape = answer_shape(&answer, &events, usage_out);
                with_telemetry(
                    stream_answer(answer, self.client.idle(), done, shape),
                    telemetry,
                )
            }
            Err(failure) if stream.client_stalled() => {
                let failure = Failure {
                    code: FailureCode::ETimedOut,
                    client_closed: false,
                    trace: failure.trace.stalled(Side::Client),
                    stale_full_send: false,
                };
                let telemetry = events.note_attempt(&failure.trace);
                done.finish(AnswerOutcome::Failed {
                    code: failure.code,
                    trace: failure.trace,
                });
                with_telemetry(failed(failure), telemetry)
            }
            Err(failure) if failure.client_closed || stream.client_failed() => {
                done.finish(AnswerOutcome::ClientClosed { bytes: 0 });
                cut_response()
            }
            Err(failure) => {
                let telemetry = events.note_attempt(&failure.trace);
                done.finish(AnswerOutcome::Failed {
                    code: failure.code,
                    trace: failure.trace,
                });
                with_telemetry(failed(failure), telemetry)
            }
        }
    }

    /// The per-request outcome hook: the path's shared hook first, then the request's route
    /// event, with the usage the answer's tap read when the answer ended whole.
    fn answer_hook(
        &self,
        events: RequestEvents,
        usage_out: &Arc<Mutex<Option<Usage>>>,
    ) -> OutcomeHook {
        let shared = self.on_outcome.clone();
        let usage_out = Arc::clone(usage_out);
        Arc::new(move |outcome| {
            if let Some(shared) = shared.as_ref() {
                shared(outcome);
            }
            if events.active() {
                if let AnswerOutcome::Finished { .. } = outcome {
                    events.set_usage(
                        usage_out
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone(),
                    );
                }
                if let Some(bytes) = answer_bytes(outcome) {
                    events.note_answer_bytes(bytes);
                }
                let (status, error) = event_of(outcome);
                events.emit(status, error);
            }
        })
    }

    /// The upstream call for a body bound for Anthropic: the destination and the announced
    /// length, the client's headers with the hop-by-hop ones dropped, and `accept-encoding:
    /// identity` in place of the client's, so the answer arrives readable.
    // The err side is the whole answer; the 128-byte move only happens on a failure path.
    #[allow(clippy::result_large_err)]
    fn request(
        &self,
        parts: &Parts,
        body: RequestBody,
    ) -> Result<UpstreamRequest, Response<RespBody>> {
        let path_and_query = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
        let url = upstream_url(&self.target, path_and_query).map_err(|code| {
            failed(Failure {
                code,
                client_closed: false,
                trace: Trace::default(),
                stale_full_send: false,
            })
        })?;
        let len = match &body {
            RequestBody::Whole(bytes) => bytes.len() as u64,
            RequestBody::Streamed(stream) => stream.len(),
        };
        let mut headers = forward_headers(&parts.headers, &self.target, len);
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        Ok(UpstreamRequest {
            url,
            method: parts.method.clone(),
            headers,
            body,
        })
    }
}

/// The one log line of a request Anthropic answered: method, path without the query, model, the
/// status, and for a failed upstream call its code and trace. Nothing of the request's headers,
/// query or body.
pub(crate) fn anthropic_line(
    method: &str,
    path: &str,
    model: &str,
    answer: &Response<RespBody>,
) -> String {
    failure_line(method, path, model, "anthropic", answer)
}

/// The shape of `anthropic_line` for any lane.
pub(crate) fn failure_line(
    method: &str,
    path: &str,
    model: &str,
    lane: &str,
    answer: &Response<RespBody>,
) -> String {
    let telemetry = answer.extensions().get::<Telemetry>();
    // A failure's trace holds the connection kind and the dial times; an answer carries the
    // three numbers on their own.
    let why = match (answer.extensions().get::<UpstreamFailure>(), telemetry) {
        (Some(f), telemetry) => format!(
            " error {} {}{}{}",
            f.code.as_str(),
            f.trace.line(),
            telemetry.map_or_else(String::new, Telemetry::router_suffix),
            reason(f.stale_full_send)
        ),
        (None, Some(telemetry)) => format!(" {}", telemetry.line()),
        (None, None) => String::new(),
    };
    // A refused target is never echoed: the request's path is the refused part.
    let refused = answer
        .extensions()
        .get::<UpstreamFailure>()
        .is_some_and(|f| f.code == FailureCode::EPath);
    let path = if refused { "-" } else { path };
    format!(
        "{method} {path} model={} -> {lane} {}{why}",
        crate::dispatch::model_or_dash(model),
        answer.status().as_u16(),
    )
}

/// The answer with the numbers of the attempt that answered on its extensions, where the log
/// line reads them.
fn with_telemetry(mut answer: Response<RespBody>, telemetry: Telemetry) -> Response<RespBody> {
    answer.extensions_mut().insert(telemetry);
    answer
}

/// A request that never left: its event and its live entry end with the answer it got.
fn unsent(events: &RequestEvents, answer: Response<RespBody>) -> Response<RespBody> {
    events.emit(
        answer.status().as_u16(),
        Some("bad request path".to_owned()),
    );
    answer
}

/// How an Anthropic answer is read on its way out: the live feed sees every frame, and the
/// usage is read only off an uncompressed success. The router asks Anthropic for `identity`, so
/// a compressed body comes only from a server that ignores it; it is not parsed and passes
/// through untouched. Bytes and headers are never changed.
fn answer_shape(
    answer: &UpstreamAnswer,
    events: &RequestEvents,
    usage_out: Arc<Mutex<Option<Usage>>>,
) -> StreamShape {
    events.note_answer(&answer.headers);
    events.note_head(answer);
    let tap = (answer.status.is_success() && !compressed(&answer.headers))
        .then(|| Box::new(LaneTap::new(&answer.headers, usage_out)) as Box<dyn AnswerTap>);
    StreamShape {
        prefix: Bytes::new(),
        tap: events.capture_tap(
            answer.status.as_u16(),
            &answer.headers,
            events.live_tap(tap),
        ),
    }
}

/// The announced body length: a Content-Length in `1..=limit`. A chunked body, an absent
/// length, a zero one and one over the limit announce nothing.
fn announced(req: &Request<Incoming>, limit: u64) -> Option<u64> {
    req.headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&len| (1..=limit).contains(&len))
}

/// A request path the router may not forward.
fn bad_path() -> Response<RespBody> {
    anthropic_error(
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
        "huddle-router router: bad request path",
    )
}

/// The tap of the request that carries a capture context, when capture is on for it.
fn tap_of(extensions: &hyper::http::Extensions) -> Option<RequestTap> {
    extensions
        .get::<Arc<RequestContext>>()
        .and_then(|context| context.request_tap())
}

/// The client stopped short: the stream never fills, and the conversation ends with no
/// answer.
fn cut_client(stream: &StreamedBody) -> Response<RespBody> {
    stream.fail();
    cut_response()
}

/// The client sent nothing for the idle limit: the stream never fills, and the answer is a 504
/// that names the upload and the client.
fn stalled_client(stream: &StreamedBody) -> Response<RespBody> {
    stream.stall_client();
    client_stalled_answer()
}

/// The 504 of a client whose body stopped moving, carrying its failure so the caller can log it.
pub(crate) fn client_stalled_answer() -> Response<RespBody> {
    failed(Failure {
        code: FailureCode::ETimedOut,
        client_closed: false,
        trace: Trace::default().stalled(Side::Client),
        stale_full_send: false,
    })
}

/// Reads the announced body's first frames: every frame pushed into the stream unchanged,
/// the first `STREAM_HEAD_BYTES` bytes also copied into the head. Ends when the head is in
/// or the body is whole; a client that stops before either cuts the connection.
// The err side is the whole answer; the 128-byte move only happens on a failure path.
#[allow(clippy::result_large_err)]
async fn read_head<B>(
    body: &mut B,
    stream: &StreamedBody,
    idle: Duration,
    mut tap: Option<&mut RequestTap>,
) -> Result<Vec<u8>, Response<RespBody>>
where
    B: Body<Data = Bytes> + Unpin,
{
    let target = stream.len().min(STREAM_HEAD_BYTES as u64);
    let mut head = Vec::with_capacity(target as usize);
    while stream.filled() < target {
        let Ok(next) = tokio::time::timeout(idle, body.frame()).await else {
            return Err(stalled_client(stream));
        };
        let Some(Ok(frame)) = next else {
            return Err(cut_client(stream));
        };
        let Some(data) = frame.data_ref() else {
            continue;
        };
        stream.push(data.clone()).await;
        if let Some(tap) = tap.as_deref_mut() {
            tap.chunk(data);
        }
        let room = STREAM_HEAD_BYTES - head.len();
        if room > 0 {
            head.extend_from_slice(&data[..data.len().min(room)]);
        }
    }
    Ok(head)
}

/// Reads the rest of the body into the stream: every frame pushed unchanged, in order, each
/// push waiting while the stream's send window is full. A client that stops short, or a frame
/// that fails, marks the stream failed; the relay ends with no answer.
// The err side is the whole answer; the 128-byte move only happens on a failure path.
#[allow(clippy::result_large_err)]
async fn fill<B>(
    mut body: B,
    stream: Arc<StreamedBody>,
    idle: Duration,
    mut tap: Option<RequestTap>,
) -> Result<(), Response<RespBody>>
where
    B: Body<Data = Bytes> + Unpin,
{
    while !stream.is_whole() {
        let Ok(next) = tokio::time::timeout(idle, body.frame()).await else {
            return Err(stalled_client(&stream));
        };
        let Some(Ok(frame)) = next else {
            return Err(cut_client(&stream));
        };
        let Some(data) = frame.data_ref() else {
            continue;
        };
        stream.push(data.clone()).await;
        if let Some(tap) = tap.as_mut() {
            tap.chunk(data);
        }
    }
    Ok(())
}

/// Reads a passing answer without touching or delaying it: a usage tap.
pub trait AnswerTap: Send {
    /// Reads a frame on its way to the client; the frame itself is not touched or delayed.
    fn chunk(&mut self, chunk: &Bytes);
    /// Called once when the upstream ended (not on a cut).
    fn end(&mut self);
    /// Reads bytes a judge held back before releasing the answer; they are sent to the client
    /// ahead of the frames. Taps that read the answer's content only (usage) ignore them.
    fn prefix(&mut self, _chunk: &Bytes) {}
}

/// How one answer is shaped on its way out: bytes a judge read first, then a tap that only
/// reads.
#[derive(Default)]
pub struct StreamShape {
    /// Bytes already read from the upstream, sent first (the tap reads them through `prefix`).
    pub prefix: Bytes,
    pub tap: Option<Box<dyn AnswerTap>>,
}

/// The upstream answer for the client: the head passes as it arrived, the body streams frame
/// by frame as it arrives. The pump owns the answer body and its connection.
pub(crate) fn stream_answer(
    answer: UpstreamAnswer,
    idle: Duration,
    done: OutcomeWatch,
    shape: StreamShape,
) -> Response<RespBody> {
    let (tx, rx) = mpsc::channel(8);
    let mut response = Response::new(StreamingBody { rx }.boxed());
    *response.status_mut() = answer.status;
    *response.headers_mut() = response_headers(&answer.headers);
    tokio::spawn(pump(answer, idle, tx, done, shape));
    response
}

/// Reads the upstream body under the same silence budget the request had, and forwards every
/// frame the moment it arrives. Ends: the body ends, the client leaves (which ends the
/// upstream call too, at once, even while the upstream is silent), or the upstream breaks,
/// when an event stream ends with the terminal error event and any other answer is cut.
async fn pump(
    answer: UpstreamAnswer,
    idle: Duration,
    tx: mpsc::Sender<Result<Frame<Bytes>, BodyCut>>,
    mut done: OutcomeWatch,
    mut shape: StreamShape,
) {
    let status = answer.status.as_u16();
    let sse = is_event_stream(&answer.headers);
    let mut body = answer.body;
    let conn = answer.conn;
    let trace = answer.trace;
    let mut tail = BoundaryTail::new();
    let mut bytes = 0u64;
    // Bytes the judge held back before releasing the answer reach the client first, as they
    // arrived; the tap sees them once, as a prefix, and then what the pump reads itself.
    let prefix = shape.prefix;
    if !prefix.is_empty() {
        bytes += prefix.len() as u64;
        if let Some(tap) = shape.tap.as_mut() {
            tap.prefix(&prefix);
        }
        if tx.send(Ok(Frame::data(prefix))).await.is_err() {
            done.finish(AnswerOutcome::ClientClosed { bytes });
            return;
        }
    }
    match relay(&mut body, idle, &tx, &mut shape.tap, &mut tail, &mut bytes).await {
        Relayed::Whole => {
            conn.finish();
            if let Some(tap) = shape.tap.as_mut() {
                tap.end();
            }
            done.finish(AnswerOutcome::Finished {
                status,
                bytes,
                trace,
            });
        }
        Relayed::ClientLeft => {
            // Dropping the body and the connection ends the upstream call too.
            done.finish(AnswerOutcome::ClientClosed { bytes });
        }
        Relayed::Broken(code) => end_failed(code, sse, &tail, bytes, &tx, &mut done).await,
    }
}

/// How the relay of an answer body ended.
#[derive(Debug, PartialEq, Eq)]
enum Relayed {
    /// The upstream body reached its end.
    Whole,
    /// The client's side closed before the body ended.
    ClientLeft,
    /// The upstream body broke or fell silent past the idle limit.
    Broken(FailureCode),
}

/// Forwards every frame of the upstream body the moment it arrives, under the silence budget.
async fn relay<B>(
    body: &mut B,
    idle: Duration,
    tx: &mpsc::Sender<Result<Frame<Bytes>, BodyCut>>,
    tap: &mut Option<Box<dyn AnswerTap>>,
    tail: &mut BoundaryTail,
    bytes: &mut u64,
) -> Relayed
where
    B: Body<Data = Bytes> + Unpin,
{
    let closed = tx.closed();
    tokio::pin!(closed);
    loop {
        // A body that announced its length is whole at its last byte. The server drops the
        // client's side the moment it wrote that byte, often before the upstream body reports
        // its end; that close is the answer delivered, not a client that left. An HTTP/2 body
        // reports its end only with the END_STREAM flag, which can trail the last bytes, so a
        // remaining size of exactly 0 counts as the end too.
        if body.is_end_stream() || body.size_hint().exact() == Some(0) {
            return Relayed::Whole;
        }
        let next = tokio::select! {
            biased;
            // The client's side of the channel closes when its connection ends, so a silent
            // upstream does not hold the request until the idle limit.
            () = &mut closed => return Relayed::ClientLeft,
            next = tokio::time::timeout(idle, body.frame()) => next,
        };
        match next {
            Ok(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    *bytes += data.len() as u64;
                    tail.push(data);
                    if let Some(tap) = tap.as_mut() {
                        tap.chunk(data);
                    }
                }
                if tx.send(Ok(frame)).await.is_err() {
                    return Relayed::ClientLeft;
                }
            }
            Ok(None) => return Relayed::Whole,
            Ok(Some(Err(_))) => return Relayed::Broken(FailureCode::EAborted),
            Err(_) => return Relayed::Broken(FailureCode::ETimedOut),
        }
    }
}

/// Ends a broken answer after its head: an event stream gets one terminal error event, on an
/// event boundary, and then ends cleanly; any other answer reports a body error, which cuts
/// the connection.
async fn end_failed(
    code: FailureCode,
    sse: bool,
    tail: &BoundaryTail,
    bytes: u64,
    tx: &mpsc::Sender<Result<Frame<Bytes>, BodyCut>>,
    done: &mut OutcomeWatch,
) {
    if sse {
        let prefix = if tail.at_boundary() { "" } else { "\n\n" };
        let _ = tx
            .send(Ok(Frame::data(Bytes::from(format!(
                "{prefix}{}",
                cut_event(code)
            )))))
            .await;
    } else {
        let _ = tx.send(Err(BodyCut)).await;
    }
    done.finish(AnswerOutcome::Cut { code, bytes });
}

/// The terminal event a cut event stream ends with: one typed error the client reads instead
/// of a cut socket. The shape is fixed and the code is one of a known set, so the JSON needs
/// no escaping.
fn cut_event(code: FailureCode) -> String {
    format!(
        "event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"api_error\",\"message\":\"upstream connection failed ({})\"}}}}\n\n",
        code.as_str()
    )
}

/// Whether the answer's content type names an event stream.
pub(crate) fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"))
}

/// Whether the bytes seen so far end on an event boundary: nothing seen yet, or the stream
/// ends with a blank line, tracked across chunks and both line endings.
struct BoundaryTail {
    tail: [u8; 4],
    seen: u64,
}

impl BoundaryTail {
    fn new() -> Self {
        BoundaryTail {
            tail: [0; 4],
            seen: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.seen += data.len() as u64;
        let fresh = &data[data.len().saturating_sub(4)..];
        self.tail.rotate_left(fresh.len());
        self.tail[4 - fresh.len()..].copy_from_slice(fresh);
    }

    fn at_boundary(&self) -> bool {
        self.seen == 0 || &self.tail[2..] == b"\n\n" || self.tail == *b"\r\n\r\n"
    }
}

/// Fires the answer's outcome exactly once: at the end the pump saw, or, when the answer's
/// future is dropped first, as a client that left before anything was sent.
pub(crate) struct OutcomeWatch {
    hook: Option<Box<dyn FnOnce(AnswerOutcome) + Send>>,
}

impl OutcomeWatch {
    pub(crate) fn new(hook: Option<OutcomeHook>) -> Self {
        OutcomeWatch {
            hook: hook.map(|hook| {
                Box::new(move |outcome| hook(outcome)) as Box<dyn FnOnce(AnswerOutcome) + Send>
            }),
        }
    }

    fn finish(&mut self, outcome: AnswerOutcome) {
        if let Some(hook) = self.hook.take() {
            hook(outcome);
        }
    }
}

impl Drop for OutcomeWatch {
    fn drop(&mut self) {
        self.finish(AnswerOutcome::ClientClosed { bytes: 0 });
    }
}

/// The answer's body: the frames the pump forwards, in order; a body error cuts the
/// connection. The dashboard's live feed streams through it too.
pub struct StreamingBody {
    pub rx: mpsc::Receiver<Result<Frame<Bytes>, BodyCut>>,
}

impl Body for StreamingBody {
    type Data = Bytes;
    type Error = BodyCut;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.get_mut().rx.poll_recv(cx)
    }
}

/// An upstream failure that is not the client's leaving: one Anthropic-shaped error, 400 for a
/// refused request path, 504 when the upstream stayed silent, 502 for the rest.
fn failed(failure: Failure) -> Response<RespBody> {
    if failure.code == FailureCode::EPath {
        let mut answer = anthropic_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "huddle-router router: request path refused",
        );
        answer.extensions_mut().insert(UpstreamFailure {
            code: failure.code,
            trace: failure.trace,
            stale_full_send: failure.stale_full_send,
        });
        return answer;
    }
    let status = match failure.code {
        FailureCode::ETimedOut => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    let mut answer = anthropic_error(
        status,
        "api_error",
        &format!(
            "huddle-router router: anthropic unreachable ({})",
            failure.code.as_str()
        ),
    );
    answer.extensions_mut().insert(UpstreamFailure {
        code: failure.code,
        trace: failure.trace,
        stale_full_send: failure.stale_full_send,
    });
    answer
}

/// Rides on the 502 or 504 a failed upstream call answers with, so the caller that logs the
/// request can name the code and the phase.
#[derive(Debug, Clone, Copy)]
pub struct UpstreamFailure {
    pub code: FailureCode,
    pub trace: Trace,
    /// A reused socket closed after the full send, with no answer byte.
    pub stale_full_send: bool,
}

/// The end of a failure line whose reused socket closed after the full send.
const STALE_FULL_SEND: &str = " reason=stale-socket-after-full-send";

/// The reason a failure line ends with: the stale full send's, else nothing.
pub(crate) fn reason(stale_full_send: bool) -> &'static str {
    if stale_full_send { STALE_FULL_SEND } else { "" }
}

/// What the pass-through needs: the upstream client, the Anthropic origin, the body limit,
/// and where the log line goes.
pub struct PassCtx {
    pub client: Arc<UpstreamClient>,
    /// The Anthropic origin every passed request rides to.
    pub target: Uri,
    pub body_limit: u64,
    /// Receives one metadata-only log line per request.
    pub note: Arc<dyn Fn(&str) + Send + Sync>,
    /// Told how every passed request ends, exactly once per request.
    pub on_outcome: Option<OutcomeHook>,
}

/// Serves every request that is not a model request: it reaches Anthropic with only its host
/// changed, its answer streams back as it arrives, an upgrade is relayed both ways, and one
/// metadata-only line is logged per request.
pub fn pass_through_handler(ctx: Arc<PassCtx>) -> Handler {
    Arc::new(move |req: Request<Incoming>| {
        let ctx = ctx.clone();
        Box::pin(async move { pass(ctx, req).await }) as HandlerFuture
    })
}

async fn pass(ctx: Arc<PassCtx>, req: Request<Incoming>) -> Response<RespBody> {
    let started = Instant::now();
    let host = ctx
        .target
        .authority()
        .map_or_else(String::new, |a| a.as_str().to_owned());
    let upgraded = req.headers().contains_key(UPGRADE);
    // An upgrade request has no body to read; its tunnel is taken before the answer, or the
    // upgrade has nowhere to land.
    let mut client_tunnel = None;
    let (parts, body) = if upgraded {
        let mut req = req;
        client_tunnel = Some(hyper::upgrade::on(&mut req));
        let (parts, _) = req.into_parts();
        (parts, Bytes::new())
    } else {
        let (method, path) = (
            req.method().as_str().to_owned(),
            req.uri().path().to_owned(),
        );
        match receive_within(req, ctx.body_limit, ctx.client.idle()).await {
            Ok(whole) => whole,
            Err(resp) => {
                if let Some(stall) = resp.extensions().get::<UpstreamFailure>() {
                    // The line and the outcome are the stall's; the client gets its 504.
                    let _ = pass_error(
                        &ctx,
                        &started,
                        &method,
                        &path,
                        &host,
                        Failure {
                            code: stall.code,
                            client_closed: false,
                            trace: stall.trace,
                            stale_full_send: false,
                        },
                    );
                }
                return resp;
            }
        }
    };
    let method = parts.method.as_str().to_owned();
    let path = parts.uri.path().to_owned();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", |pq| pq.as_str())
        .to_owned();
    let url = match upstream_url(&ctx.target, &path_and_query) {
        Ok(url) => url,
        Err(code) => {
            return pass_error(
                &ctx,
                &started,
                &method,
                &path,
                &host,
                Failure {
                    code,
                    client_closed: false,
                    trace: Trace::default(),
                    stale_full_send: false,
                },
            );
        }
    };
    let mut headers = forward_headers(&parts.headers, &ctx.target, body.len() as u64);
    if upgraded {
        // forward_headers drops the connection headers; the handshake must survive the hop.
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        if let Some(value) = parts.headers.get(UPGRADE) {
            headers.insert(UPGRADE, value.clone());
        }
    }
    let request = UpstreamRequest {
        url,
        method: parts.method.clone(),
        headers,
        body: RequestBody::Whole(body),
    };
    match ctx.client.send(request).await {
        Err(failure) => pass_error(&ctx, &started, &method, &path, &host, failure),
        Ok(mut answer) if answer.status == StatusCode::SWITCHING_PROTOCOLS => {
            match (client_tunnel, answer.upgrade.take()) {
                (Some(client), Some(upstream)) => {
                    // The sender must outlive the upgrade: dropping it ends the connection
                    // before the tunnel is in. It drops, unpoolled, when the relay ends.
                    let conn = answer.conn;
                    let idle = ctx.client.idle();
                    let note = Arc::clone(&ctx.note);
                    tokio::spawn(async move {
                        if let (Ok(client), Ok(upstream)) = tokio::join!(client, upstream) {
                            let activity = Arc::new(AtomicU64::new(0));
                            let mut client =
                                Watched::new(TokioIo::new(client), Arc::clone(&activity));
                            let mut upstream =
                                Watched::new(TokioIo::new(upstream), Arc::clone(&activity));
                            let mut idle_closed = false;
                            tokio::select! {
                                _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
                                _ = quiet_for(&activity, idle) => idle_closed = true,
                            }
                            if idle_closed {
                                (note)(&idle_close_line(IdleKind::Relay, idle, Target::Api));
                            }
                        }
                        drop(conn);
                    });
                }
                // The upstream answered an upgrade the client never asked for, or its tunnel
                // never arrived: the answer carries nothing.
                _ => {
                    return pass_error(
                        &ctx,
                        &started,
                        &method,
                        &path,
                        &host,
                        Failure {
                            code: FailureCode::EUpstream,
                            client_closed: false,
                            trace: answer.trace,
                            stale_full_send: false,
                        },
                    );
                }
            }
            let mut response = Response::new(empty_body());
            *response.status_mut() = answer.status;
            *response.headers_mut() = response_headers(&answer.headers);
            response
        }
        Ok(answer) => {
            let status = answer.status.as_u16();
            let note = Arc::clone(&ctx.note);
            let hook = ctx.on_outcome.clone();
            let report = move |outcome: AnswerOutcome| {
                if let Some(hook) = &hook {
                    hook(outcome);
                }
                let ms = started.elapsed().as_millis() as u64;
                let line = match outcome {
                    AnswerOutcome::Finished { status, bytes, .. } => format!(
                        "{method} {path} host={host} \u{2192} anthropic-pass {status} bytes={bytes} ms={ms}"
                    ),
                    AnswerOutcome::Cut { code, bytes } => format!(
                        "{method} {path} host={host} \u{2192} anthropic-pass cut ({}) status={status} bytes={bytes} ms={ms} phase=body",
                        code.as_str()
                    ),
                    AnswerOutcome::ClientClosed { bytes } => format!(
                        "{method} {path} host={host} \u{2192} anthropic-pass cancelled bytes={bytes} ms={ms}"
                    ),
                    AnswerOutcome::Failed { code, trace } => format!(
                        "{method} {path} host={host} \u{2192} anthropic-pass error {} ms={ms} {}",
                        code.as_str(),
                        trace.line()
                    ),
                };
                (note)(&line);
            };
            let done = OutcomeWatch::new(Some(Arc::new(report)));
            stream_answer(answer, ctx.client.idle(), done, StreamShape::default())
        }
    }
}

/// A passed request that never got a head: one log line with the code, then a plain 502 whose
/// body names nothing else, since any Anthropic client may be on the other end.
fn pass_error(
    ctx: &PassCtx,
    started: &Instant,
    method: &str,
    path: &str,
    host: &str,
    failure: Failure,
) -> Response<RespBody> {
    let Failure { code, trace, .. } = failure;
    let ms = started.elapsed().as_millis() as u64;
    let refused = code == FailureCode::EPath;
    let path = if refused { "-" } else { path };
    let line = format!(
        "{method} {path} host={host} \u{2192} anthropic-pass error {} ms={ms} {}{}",
        code.as_str(),
        trace.line(),
        reason(failure.stale_full_send)
    );
    (ctx.note)(&line);
    if let Some(hook) = &ctx.on_outcome {
        hook(AnswerOutcome::Failed { code, trace });
    }
    if refused {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "huddle-router router: request path refused",
        );
    }
    unreachable_answer()
}

/// The pass-through's unreachable answer: always 502, and the message carries no code.
fn unreachable_answer() -> Response<RespBody> {
    anthropic_error(
        StatusCode::BAD_GATEWAY,
        "api_error",
        "huddle-router router: anthropic unreachable",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::NextChunk;
    use hyper::body::SizeHint;
    use std::convert::Infallible;

    const KIB64: usize = 64 * 1024;

    /// A client body fed from a channel; dropping the sender stops it short.
    struct ClientBody(mpsc::UnboundedReceiver<Bytes>);

    impl Body for ClientBody {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            self.get_mut()
                .0
                .poll_recv(cx)
                .map(|chunk| chunk.map(|chunk| Ok(Frame::data(chunk))))
        }
    }

    /// An upstream body that hands over its last announced byte and has not yet reported its
    /// end: hyper's body knows it is at its end from the length alone.
    struct LastByteSent(Option<Bytes>);

    impl Body for LastByteSent {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            match self.get_mut().0.take() {
                Some(last) => Poll::Ready(Some(Ok(Frame::data(last)))),
                None => Poll::Pending,
            }
        }

        fn is_end_stream(&self) -> bool {
            self.0.is_none()
        }
    }

    #[tokio::test]
    async fn s66_a_short_body_reserves_only_its_own_length_for_the_head() {
        let len = 2 * 1024;
        let stream = StreamedBody::new(len as u64);
        let (client, rx) = mpsc::unbounded_channel();
        client.send(Bytes::from(vec![b'x'; len])).expect("send");
        let mut body = ClientBody(rx);
        let Ok(head) = read_head(&mut body, &stream, crate::upstream::IDLE_TIMEOUT, None).await
        else {
            panic!("the head is read");
        };
        assert_eq!(head.len(), len);
        assert_eq!(head.capacity(), len, "the head reserved more than the body");
    }

    #[tokio::test]
    async fn x256_a_body_at_its_announced_length_is_whole_when_the_server_drops_its_side() {
        let (tx, mut rx) = mpsc::channel(8);
        // The server writes the last announced byte, then drops its side of the answer.
        let server = tokio::spawn(async move { rx.recv().await.is_some() });
        let mut body = LastByteSent(Some(Bytes::from_static(b"{}")));
        let (mut tap, mut tail, mut bytes) = (None, BoundaryTail::new(), 0);

        let relayed = relay(
            &mut body,
            Duration::from_secs(5),
            &tx,
            &mut tap,
            &mut tail,
            &mut bytes,
        )
        .await;

        assert!(server.await.expect("server"), "the client got the byte");
        assert_eq!((relayed, bytes), (Relayed::Whole, 2));
    }

    /// An HTTP/2 upstream body that hands over its last announced byte while its END_STREAM
    /// flag has not arrived: its remaining size is 0, and it does not report its end.
    struct LastH2DataSent(Option<Bytes>);

    impl Body for LastH2DataSent {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            match self.get_mut().0.take() {
                Some(last) => Poll::Ready(Some(Ok(Frame::data(last)))),
                None => Poll::Pending,
            }
        }

        fn is_end_stream(&self) -> bool {
            false
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.0.as_ref().map_or(0, |last| last.len() as u64))
        }
    }

    #[tokio::test]
    async fn x256_an_h2_body_with_no_bytes_owed_is_whole_before_its_end_stream_flag() {
        let (tx, mut rx) = mpsc::channel(8);
        // The server writes the last announced byte, then drops its side of the answer.
        let server = tokio::spawn(async move { rx.recv().await.is_some() });
        let mut body = LastH2DataSent(Some(Bytes::from_static(b"{}")));
        let (mut tap, mut tail, mut bytes) = (None, BoundaryTail::new(), 0);

        let relayed = relay(
            &mut body,
            Duration::from_secs(5),
            &tx,
            &mut tap,
            &mut tail,
            &mut bytes,
        )
        .await;

        assert!(server.await.expect("server"), "the client got the byte");
        assert_eq!((relayed, bytes), (Relayed::Whole, 2));
    }

    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(std::task::Waker::noop()))
    }

    #[test]
    fn x46_a_stale_full_send_ends_the_model_line_with_its_reason() {
        let stale = failed(Failure {
            code: FailureCode::EUpstream,
            client_closed: false,
            trace: Trace::default(),
            stale_full_send: true,
        });
        let line = failure_line(
            "POST",
            "/v1/messages",
            "claude-opus-5-5",
            "anthropic",
            &stale,
        );
        assert!(
            line.ends_with(" reason=stale-socket-after-full-send"),
            "{line}"
        );
        let other = failed(Failure {
            code: FailureCode::EUpstream,
            client_closed: false,
            trace: Trace::default(),
            stale_full_send: false,
        });
        let line = failure_line(
            "POST",
            "/v1/messages",
            "claude-opus-5-5",
            "anthropic",
            &other,
        );
        assert!(!line.contains("reason="), "{line}");
    }

    #[tokio::test]
    async fn l3_a_client_that_stops_while_push_waits_still_ends_the_request() {
        let stream = StreamedBody::with_limits(5 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let _routing = stream.hold();
        let (client, frames) = mpsc::unbounded_channel();
        for _ in 0..4 {
            client
                .send(Bytes::from(vec![b'x'; KIB64]))
                .expect("the channel");
        }
        let mut filling = std::pin::pin!(fill(
            ClientBody(frames),
            Arc::clone(&stream),
            crate::upstream::IDLE_TIMEOUT,
            None
        ));
        assert!(poll_once(filling.as_mut()).is_pending());
        assert_eq!(stream.filled(), 3 * KIB64 as u64, "the third push waits");
        drop(client);
        let mut reader = stream.reader();
        let mut ended = None;
        for _ in 0..5 {
            assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
            if let Poll::Ready(result) = poll_once(filling.as_mut()) {
                ended = Some(result);
                break;
            }
        }
        let Some(Err(answer)) = ended else {
            panic!("fill ends with the cut answer");
        };
        assert_eq!(answer.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(stream.client_failed());
    }
}
