//! The indexer's event stream (`GET /api/events`, `text/event-stream`) as a sans-IO state
//! machine: the host opens the connection with the [`StreamRequest`], feeds every chunk of bytes
//! it reads to [`EventStream::push`], and sends the next request when the connection ends.
//! Nothing here reads a clock or sleeps; the delay before a reconnection is a value
//! ([`Reconnect::delay_ms`]).
//!
//! Three layers:
//!
//! 1. [`SseParser`] cuts bytes into the frames of the `text/event-stream` format (lines ending in
//!    CR, LF or CRLF; the fields `id`, `event`, `data` and `retry`; comments; several `data`
//!    lines joined by a line feed). What it returns does not depend on how the bytes were cut
//!    into chunks, one byte at a time included. A frame that is not complete when the
//!    connection ends is dropped, as the format says.
//! 2. [`StreamEvent`] types the frames the specification lists (`block.applied`,
//!    `block.reverted`, `transaction.applied`, `transaction.reverted`, `block.finalized`,
//!    `hello`, `reset`) and keeps any other event untyped ([`StreamEvent::Other`]).
//! 3. [`EventStream`] holds the rules of the stream: the first thing after a request that
//!    carries `epoch` is `hello`; event ids rise by exactly one, so a missing id is a
//!    [`StreamError::Gap`] and an id seen again is a [`StreamError::Duplicate`]; a stream
//!    started with another epoch than the indexer's file begins with `reset`; every event names
//!    the network and chain the indexer was accepted for.
//!
//! # Resuming
//!
//! The [`StreamCursor`] is what survives a connection: the id of the last event delivered, the
//! stream epoch of the last `hello` and the server's reconnection time. A cursor moves only on
//! an event that was delivered whole, on a `hello` that opens a stream (the stream goes on after
//! the newest event it names) and on a `reset`, so a frame cut off by a dropped connection is sent again
//! by the indexer (`after` the last delivered id) and nothing is lost or delivered twice. After
//! a `reset` the ids mean nothing any more: the host reads what it missed from
//! [`Indexer::events_blocks`](super::Indexer) or a search and carries on from the stream.
//!
//! The request always carries `epoch` (empty on the first connection), so the indexer's `hello`
//! lets the client keep the file's epoch and detect a file that was built again. In-place
//! history conversion keeps the epoch. A rebuilt index uses the same reset path as any new file.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::request::{Method, Request, Response};
use crate::v2::error::{ChainMismatch, Error, from_answer};
use crate::v2::routes::{ChainPin, address_shape};
use crate::v2::scalar::Hash32;
use crate::v2::types::{BlockIdentifier, NetworkIdentifier, TransactionIdentifier};

/// The seconds of silence after which the indexer sends a comment line (`: keepalive`).
pub const KEEPALIVE_SECONDS: u64 = 15;

/// The wait before a reconnection when the indexer named none, in milliseconds.
pub const DEFAULT_RETRY_MS: u64 = 3_000;

/// The shortest wait before a reconnection the client advises, in milliseconds: a `retry` of
/// the indexer below it (0 included) is lengthened to it.
pub const MIN_RETRY_MS: u64 = 1_000;

/// The longest wait before a reconnection the client advises, in milliseconds: a longer
/// `retry` of the indexer is shortened to it.
pub const MAX_RETRY_MS: u64 = 300_000;

/// The longest line the parser holds, in bytes.
pub const MAX_LINE_BYTES: usize = 65_536;

/// The most data bytes of one event the parser holds.
pub const MAX_EVENT_BYTES: usize = 262_144;

// ---- layer 1: the text/event-stream format ----

/// One event as the format carries it, before it is typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    /// The `id` field of this frame, if it had one. The format also lets a reader carry the last
    /// id on to frames without one; this parser does not, because the stream states the id of
    /// every event that has one and `hello` and `reset` have none.
    pub id: Option<String>,
    /// The `event` field; `None` when the frame had none (the format's name for it is
    /// `message`).
    pub event: Option<String>,
    /// The `data` lines joined by a line feed.
    pub data: String,
}

/// What the parser takes out of the bytes, in the order of the bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseItem {
    /// A comment line, without its colon and the one space after it.
    Comment(String),
    /// A `retry` field: the reconnection time in milliseconds.
    Retry(u64),
    /// A complete event (the empty line that ends it was read).
    Event(SseFrame),
}

/// Why the bytes cannot be read as a `text/event-stream`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SseError {
    /// A line is longer than [`MAX_LINE_BYTES`].
    #[error("a line of the event stream is longer than the client reads")]
    LineTooLong,
    /// The data of one event is longer than [`MAX_EVENT_BYTES`].
    #[error("an event of the stream is longer than the client reads")]
    EventTooLarge,
    /// A line is not well-formed UTF-8.
    #[error("a line of the event stream is not UTF-8")]
    NotUtf8,
}

/// The reader of the `text/event-stream` format, fed bytes in chunks of any size. A block of
/// fields that has no `data` line is no event, and its `id` and `event` fields are dropped with
/// it (the format would carry the id on to the next event; the stream states the id of every
/// event itself).
#[derive(Debug, Clone)]
pub struct SseParser {
    line: Vec<u8>,
    after_carriage_return: bool,
    first_line: bool,
    id: Option<String>,
    event: Option<String>,
    data: String,
    has_data: bool,
}

impl Default for SseParser {
    fn default() -> Self {
        SseParser::new()
    }
}

impl SseParser {
    /// A parser at the start of a stream.
    pub fn new() -> SseParser {
        SseParser {
            line: Vec::new(),
            after_carriage_return: false,
            first_line: true,
            id: None,
            event: None,
            data: String::new(),
            has_data: false,
        }
    }

    /// Whether a frame has been started and not ended: bytes of a line, or fields without
    /// their empty line.
    pub fn is_partial(&self) -> bool {
        !self.line.is_empty() || self.has_data || self.id.is_some() || self.event.is_some()
    }

    /// Reads a chunk of bytes, appending what it completes to `out`. The items before an
    /// error are in `out`; after an error the parser must not be used again.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<SseItem>) -> Result<(), SseError> {
        for &byte in chunk {
            if self.after_carriage_return {
                self.after_carriage_return = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.after_carriage_return = true;
                    self.end_line(out)?;
                }
                b'\n' => self.end_line(out)?,
                _ => {
                    if self.line.len() >= MAX_LINE_BYTES {
                        return Err(SseError::LineTooLong);
                    }
                    self.line.push(byte);
                }
            }
        }
        Ok(())
    }

    fn end_line(&mut self, out: &mut Vec<SseItem>) -> Result<(), SseError> {
        let bytes = core::mem::take(&mut self.line);
        let mut text = String::from_utf8(bytes).map_err(|_| SseError::NotUtf8)?;
        if core::mem::take(&mut self.first_line)
            && let Some(rest) = text.strip_prefix('\u{feff}')
        {
            text = rest.to_owned();
        }
        if text.is_empty() {
            self.dispatch(out);
            return Ok(());
        }
        if let Some(comment) = text.strip_prefix(':') {
            out.push(SseItem::Comment(
                comment.strip_prefix(' ').unwrap_or(comment).to_owned(),
            ));
            return Ok(());
        }
        let (name, value) = match text.split_once(':') {
            Some((name, value)) => (name, value.strip_prefix(' ').unwrap_or(value)),
            None => (text.as_str(), ""),
        };
        match name {
            // An empty event name is the format's default one, and an empty id is no id.
            "event" => self.event = (!value.is_empty()).then(|| value.to_owned()),
            "data" => {
                // The separator that joins the lines counts.
                if self
                    .data
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(1)
                    > MAX_EVENT_BYTES
                {
                    return Err(SseError::EventTooLarge);
                }
                self.data.push_str(value);
                self.data.push('\n');
                self.has_data = true;
            }
            "id" => {
                if !value.contains('\0') {
                    self.id = (!value.is_empty()).then(|| value.to_owned());
                }
            }
            "retry" => {
                if !value.is_empty()
                    && value.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(milliseconds) = value.parse::<u64>()
                {
                    out.push(SseItem::Retry(milliseconds));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch(&mut self, out: &mut Vec<SseItem>) {
        let id = self.id.take();
        let event = self.event.take();
        let has_data = core::mem::take(&mut self.has_data);
        let mut data = core::mem::take(&mut self.data);
        if !has_data {
            return;
        }
        data.pop();
        out.push(SseItem::Event(SseFrame { id, event, data }));
    }
}

// ---- layer 2: the events ----

/// The data of `block.applied` and `block.reverted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockNotice {
    /// The network.
    pub network_identifier: NetworkIdentifier,
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Its time in milliseconds since 1970.
    pub timestamp: u64,
    /// How many transactions it holds.
    pub number_of_transactions: u64,
}

/// The data of `transaction.applied` and `transaction.reverted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionNotice {
    /// The network.
    pub network_identifier: NetworkIdentifier,
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// The transaction.
    pub transaction_identifier: TransactionIdentifier,
    /// Its position in the block.
    pub position: u64,
    /// The operation's name.
    pub type_name: String,
    /// The sender's address.
    pub sender: String,
}

/// The data of `block.finalized`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalizedNotice {
    /// The network.
    pub network_identifier: NetworkIdentifier,
    /// The block.
    pub block_identifier: BlockIdentifier,
}

/// The data of `hello`: the stream epoch of the indexer's file and its retained range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// The epoch, 16 lowercase hexadecimal digits.
    pub epoch: String,
    /// The oldest event id kept; 0 while the log is empty.
    pub oldest_id: u64,
    /// The newest event id; 0 while the log is empty.
    pub newest_id: u64,
}

/// The data of `reset`: the stream starts again after the newest event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reset {
    /// The oldest event id kept; 0 while the log is empty.
    pub oldest_id: u64,
    /// The newest event id; 0 while the log is empty.
    pub newest_id: u64,
}

/// One event of the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StreamEvent {
    /// A block was applied and saved.
    BlockApplied(BlockNotice),
    /// A block was reverted.
    BlockReverted(BlockNotice),
    /// A transaction of an applied block.
    TransactionApplied(TransactionNotice),
    /// A transaction of a reverted block.
    TransactionReverted(TransactionNotice),
    /// A block became final (sent once the chain has finality).
    BlockFinalized(FinalizedNotice),
    /// The first event of a stream whose request carries `epoch`.
    Hello(Hello),
    /// The requested id is outside the retained range, or the epoch is not the file's.
    Reset(Reset),
    /// An event the client does not know, kept untyped: its name (`message` when the frame had
    /// none) and its data text as it came.
    Other {
        /// The event name.
        name: String,
        /// The data text.
        data: String,
    },
}

impl StreamEvent {
    /// The event's name on the wire.
    pub fn name(&self) -> &str {
        match self {
            StreamEvent::BlockApplied(_) => "block.applied",
            StreamEvent::BlockReverted(_) => "block.reverted",
            StreamEvent::TransactionApplied(_) => "transaction.applied",
            StreamEvent::TransactionReverted(_) => "transaction.reverted",
            StreamEvent::BlockFinalized(_) => "block.finalized",
            StreamEvent::Hello(_) => "hello",
            StreamEvent::Reset(_) => "reset",
            StreamEvent::Other { name, .. } => name,
        }
    }

    /// The data of the event in the stream's JSON form (an unknown event's text as a string).
    pub fn data(&self) -> Value {
        fn json<T: Serialize>(data: &T) -> Value {
            serde_json::to_value(data).unwrap_or(Value::Null)
        }
        match self {
            StreamEvent::BlockApplied(data) | StreamEvent::BlockReverted(data) => json(data),
            StreamEvent::TransactionApplied(data) | StreamEvent::TransactionReverted(data) => {
                json(data)
            }
            StreamEvent::BlockFinalized(data) => json(data),
            StreamEvent::Hello(data) => json(data),
            StreamEvent::Reset(data) => json(data),
            StreamEvent::Other { data, .. } => Value::String(data.clone()),
        }
    }
}

/// An event with the id it carried: `None` for `hello` and `reset`, which have none, and for an
/// unknown event that came without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamItem {
    /// The event id (starts at 1, rises by one).
    pub id: Option<u64>,
    /// The event.
    pub event: StreamEvent,
}

/// What the stream hands the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamOutput {
    /// An event.
    Event(StreamItem),
    /// The comment `: keepalive` the indexer sends after 15 idle seconds.
    Keepalive,
    /// Any other comment line.
    Comment(String),
}

// ---- layer 3: the rules of the stream ----

/// Why the stream cannot be used any further.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StreamError {
    /// The bytes are not a `text/event-stream`.
    #[error("the event stream is not well formed: {0}")]
    Framing(SseError),
    /// An event id is not a number of 1 or more.
    #[error("an event id is not a number of 1 or more")]
    BadId,
    /// An event that has an id came without one.
    #[error("an event came without the id it has")]
    MissingId {
        /// The event.
        event: String,
    },
    /// `hello` or `reset` came with an id.
    #[error("an event that has no id came with one")]
    UnexpectedId {
        /// The event.
        event: String,
    },
    /// The data of an event is not what the event carries.
    #[error("the data of an event is not what the event carries")]
    BadEvent {
        /// The event.
        event: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// An event names another network than the indexer's.
    #[error("an event names another network than the indexer's")]
    OtherNetwork,
    /// An event names the first block with another hash than the pinned genesis hash.
    #[error("an event names another genesis block than the pinned one")]
    Chain(ChainMismatch),
    /// Event ids skipped: the id after the last delivered one is not the next.
    #[error("event {got} came where {expected} was due: events are missing")]
    Gap {
        /// The id due.
        expected: u64,
        /// The id that came.
        got: u64,
    },
    /// An event id came again.
    #[error("event {got} came where {expected} was due: an event came twice")]
    Duplicate {
        /// The id due.
        expected: u64,
        /// The id that came.
        got: u64,
    },
    /// The first event of the stream was not `hello` although the request carried `epoch`.
    #[error("the stream did not begin with hello")]
    HelloMissing,
    /// `hello` came after another event.
    #[error("hello came after another event")]
    HelloLate,
    /// The stream names another epoch than the client holds but did not follow `hello` with
    /// `reset`.
    #[error("the stream's epoch is not the client's and no reset followed")]
    ResetMissing,
    /// `reset` came after an event with an id, or twice.
    #[error("reset came where the stream does not send it")]
    ResetUnexpected,
    /// A retained range that cannot be one.
    #[error("the retained range of the event log cannot be")]
    BadRange,
    /// The response head was refused by [`EventStream::open`]: no event was read from this
    /// connection.
    #[error("the connection was refused and no event stream was opened")]
    NotOpened,
}

impl From<SseError> for StreamError {
    fn from(error: SseError) -> Self {
        StreamError::Framing(error)
    }
}

/// What survives a connection of the stream: where to resume.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamCursor {
    last_id: Option<u64>,
    epoch: Option<String>,
    retry_ms: Option<u64>,
}

impl StreamCursor {
    /// The cursor of a stream not yet opened: it starts at the newest event.
    pub fn new() -> StreamCursor {
        StreamCursor::default()
    }

    /// A cursor that resumes after the event `last_id` the host saw before (and, if it kept it,
    /// the stream epoch of that session; 16 lowercase hexadecimal digits). `None` for an epoch
    /// that is not 16 lowercase hexadecimal digits. An id of 0 means that no event was seen: the
    /// indexer sends its whole retained log, or starts with a `reset` when it keeps no event
    /// from the first. `None` also for an id that no event can follow (`u64::MAX`).
    pub fn resuming(last_id: u64, epoch: Option<&str>) -> Option<StreamCursor> {
        let epoch = match epoch {
            Some(text) if epoch_ok(text) => Some(text.to_owned()),
            Some(_) => return None,
            None => None,
        };
        (last_id < u64::MAX).then_some(StreamCursor {
            last_id: Some(last_id),
            epoch,
            retry_ms: None,
        })
    }

    /// The id of the last event delivered, or the newest id the stream started after (0 when the
    /// indexer's log was empty); `None` for a stream not yet opened.
    pub fn last_id(&self) -> Option<u64> {
        self.last_id
    }

    /// The stream epoch of the last `hello`.
    pub fn epoch(&self) -> Option<&str> {
        self.epoch.as_deref()
    }
}

/// Whether a `Content-Type` value is `text/event-stream`, with or without parameters.
fn event_stream_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

fn epoch_ok(text: &str) -> bool {
    text.len() == 16
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The request that opens (or reopens) the stream: a `GET` of `/events`, with the query
/// `after` (the last id delivered, if any) and `epoch` (empty before the first `hello`), and
/// the header `Last-Event-ID` with the same id. Where the host cannot set a header it sends
/// the query alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequest {
    request: Request,
    last_event_id: Option<String>,
}

impl StreamRequest {
    pub(super) fn new(cursor: &StreamCursor) -> StreamRequest {
        let mut request = Request::get("/events".to_owned());
        if let Some(id) = cursor.last_id {
            request = request.with_query("after", id);
        }
        request = request.with_query("epoch", cursor.epoch.as_deref().unwrap_or(""));
        StreamRequest {
            request,
            last_event_id: cursor.last_id.map(|id| id.to_string()),
        }
    }

    /// Always `GET`; there is no body.
    pub fn method(&self) -> Method {
        self.request.method()
    }

    /// The route path relative to the indexer's base (which includes `/api`).
    pub fn path(&self) -> &str {
        self.request.path()
    }

    /// The query parameters in order, not yet encoded.
    pub fn query(&self) -> &[(String, String)] {
        self.request.query()
    }

    /// The path and encoded query string.
    pub fn path_and_query(&self) -> String {
        self.request.path_and_query()
    }

    /// The headers to send besides the host's own.
    pub fn headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = vec![
            ("Accept", "text/event-stream".to_owned()),
            ("Cache-Control", "no-cache".to_owned()),
        ];
        if let Some(id) = &self.last_event_id {
            headers.push(("Last-Event-ID", id.clone()));
        }
        headers
    }
}

/// What to do when a connection of the stream ended or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconnect {
    /// Milliseconds to wait before the request: the indexer's last `retry`, or
    /// [`DEFAULT_RETRY_MS`], at most [`MAX_RETRY_MS`].
    pub delay_ms: u64,
    /// Where the next connection resumes.
    pub cursor: StreamCursor,
    /// The request of the next connection.
    pub request: StreamRequest,
}

/// What a chunk gave: the outputs in order, and the error that stopped the stream, if one did.
/// The outputs before an error are as good as any other and were counted into the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushed {
    /// What the chunk completed.
    pub outputs: Vec<StreamOutput>,
    /// The cursor as it stood right after each output, one per output and in the same order. A
    /// host that stops reading partway through a chunk resumes from the cursor of the last
    /// output it handled, not from [`EventStream::cursor`], which has already counted every
    /// output of the chunk.
    pub cursors: Vec<StreamCursor>,
    /// Why the stream cannot go on; the host closes the connection and reconnects from
    /// [`EventStream::reconnect`].
    pub error: Option<StreamError>,
}

/// How a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEnd {
    /// The advice for the next connection.
    pub reconnect: Reconnect,
    /// Whether the connection ended inside a frame; the frame was dropped and the indexer sends
    /// it again.
    pub partial_dropped: bool,
}

/// One connection of the event stream.
#[derive(Debug, Clone)]
pub struct EventStream {
    network: String,
    hrp: String,
    pin: ChainPin,
    request: StreamRequest,
    parser: SseParser,
    cursor: StreamCursor,
    expected_next: Option<u64>,
    hello_seen: bool,
    reset_seen: bool,
    id_seen: bool,
    awaiting_reset: Option<String>,
    failed: Option<StreamError>,
    /// The wait that the refusal of this connection named.
    refused_ms: Option<u64>,
}

impl EventStream {
    pub(super) fn new(
        network: &str,
        hrp: &str,
        pin: ChainPin,
        cursor: StreamCursor,
    ) -> EventStream {
        EventStream {
            network: network.to_owned(),
            hrp: hrp.to_owned(),
            pin,
            request: StreamRequest::new(&cursor),
            parser: SseParser::new(),
            expected_next: cursor.last_id.and_then(|id| id.checked_add(1)),
            cursor,
            hello_seen: false,
            reset_seen: false,
            id_seen: false,
            awaiting_reset: None,
            failed: None,
            refused_ms: None,
        }
    }

    /// The request that opens this connection.
    pub fn request(&self) -> &StreamRequest {
        &self.request
    }

    /// Where a new connection resumes: after the last event this connection delivered.
    pub fn cursor(&self) -> &StreamCursor {
        &self.cursor
    }

    /// Reads the head of the response to [`request`](EventStream::request) before any body
    /// byte is pushed. The stream route answers like every route of the indexer: a refusal is a
    /// JSON error answer of the table (`invalid_request` with the refusal `bad_hex` or
    /// `bad_length` for `epoch`, `rate_limited`, `unavailable`, `internal_error`,
    /// `method_not_allowed`), not a stream, and a success has the `Content-Type`
    /// `text/event-stream` (a media type parameter such as `charset` is allowed). Call it with
    /// the status and headers before the first [`push`](EventStream::push); the body of an error
    /// answer is read here and never pushed.
    ///
    /// A `Retry-After` of the answer (or the `retry_after_seconds` of a rate limit) becomes the
    /// delay of the next [`reconnect`](EventStream::reconnect), at most [`MAX_RETRY_MS`]. It is
    /// this connection's alone: the cursor does not carry it to the connections after.
    ///
    /// # Errors
    ///
    /// The error the answer carries, as for any other route ([`Error::RateLimited`],
    /// [`Error::Node`], [`Error::BadResponse`]); [`Error::BadResponse`] also for a status of 200
    /// that is not an event stream or any other success status. After an error the stream reads
    /// no body: [`push`](EventStream::push) reports [`StreamError::NotOpened`].
    pub fn open(&mut self, response: &Response) -> Result<(), Error> {
        let status = response.status();
        let outcome = if status != 200 {
            let error = from_answer(status, response.body(), response.header("Retry-After"));
            let wait = match &error {
                Error::RateLimited { retry_after } => retry_after.map(|wait| wait.as_secs()),
                _ => response
                    .header("Retry-After")
                    .and_then(|text| text.trim().parse::<u64>().ok()),
            };
            if let Some(seconds) = wait {
                self.refused_ms = Some(seconds.saturating_mul(1_000).min(MAX_RETRY_MS));
            }
            Err(error)
        } else if response
            .header("Content-Type")
            .is_some_and(event_stream_type)
        {
            Ok(())
        } else {
            Err(Error::bad(
                status,
                "the answer is not an event stream (Content-Type text/event-stream)",
            ))
        };
        if outcome.is_err() {
            self.failed = Some(StreamError::NotOpened);
        }
        outcome
    }

    /// The error that stopped the stream, if one did.
    pub fn error(&self) -> Option<&StreamError> {
        self.failed.as_ref()
    }

    /// The advice for the next connection (valid at any time; the host asks when the
    /// connection ended or failed). A stream that failed on a rule of the protocol (a gap, a
    /// duplicate, an event of another chain) fails the same way from the same cursor if the
    /// indexer is at fault: the host decides how often to try again, or starts a stream without
    /// a position ([`StreamCursor::new`]) and reads what it missed from the block event log. The
    /// delay is at least [`DEFAULT_RETRY_MS`] after a failure.
    pub fn reconnect(&self) -> Reconnect {
        let advised = self
            .refused_ms
            .or(self.cursor.retry_ms)
            .unwrap_or(DEFAULT_RETRY_MS)
            .clamp(MIN_RETRY_MS, MAX_RETRY_MS);
        Reconnect {
            delay_ms: if self.failed.is_some() {
                advised.max(DEFAULT_RETRY_MS)
            } else {
                advised
            },
            cursor: self.cursor.clone(),
            request: StreamRequest::new(&self.cursor),
        }
    }

    /// The connection ended (the host read to the end of the body, or it dropped): the advice
    /// for the next one and whether a frame was cut off.
    pub fn end(&self) -> StreamEnd {
        StreamEnd {
            partial_dropped: self.parser.is_partial(),
            reconnect: self.reconnect(),
        }
    }

    /// Reads the next chunk of the response body.
    pub fn push(&mut self, chunk: &[u8]) -> Pushed {
        let mut pushed = Pushed {
            outputs: Vec::new(),
            cursors: Vec::new(),
            error: None,
        };
        if let Some(error) = &self.failed {
            pushed.error = Some(error.clone());
            return pushed;
        }
        let mut items = Vec::new();
        let framing = self.parser.push(chunk, &mut items);
        for item in items {
            match self.take(item) {
                Ok(Some(output)) => {
                    pushed.outputs.push(output);
                    pushed.cursors.push(self.cursor.clone());
                }
                Ok(None) => {}
                Err(error) => {
                    self.failed = Some(error.clone());
                    pushed.error = Some(error);
                    return pushed;
                }
            }
        }
        if let Err(error) = framing {
            let error = StreamError::from(error);
            self.failed = Some(error.clone());
            pushed.error = Some(error);
        }
        pushed
    }

    fn take(&mut self, item: SseItem) -> Result<Option<StreamOutput>, StreamError> {
        match item {
            SseItem::Comment(text) => Ok(Some(if text == "keepalive" {
                StreamOutput::Keepalive
            } else {
                StreamOutput::Comment(text)
            })),
            SseItem::Retry(milliseconds) => {
                self.cursor.retry_ms = Some(milliseconds.min(MAX_RETRY_MS));
                Ok(None)
            }
            SseItem::Event(frame) => self
                .event(&frame)
                .map(|item| Some(StreamOutput::Event(item))),
        }
    }

    fn id_of(frame: &SseFrame) -> Result<Option<u64>, StreamError> {
        let Some(text) = &frame.id else {
            return Ok(None);
        };
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(StreamError::BadId);
        }
        match text.parse::<u64>() {
            Ok(id) if (1..u64::MAX).contains(&id) => Ok(Some(id)),
            _ => Err(StreamError::BadId),
        }
    }

    fn event(&mut self, frame: &SseFrame) -> Result<StreamItem, StreamError> {
        let name = frame.event.as_deref().unwrap_or("message");
        // The request carries `epoch`, so `hello` comes first; nothing else is read before it.
        if name != "hello" && !self.hello_seen {
            return Err(StreamError::HelloMissing);
        }
        let id = Self::id_of(frame)?;
        let event = self.typed(name, &frame.data)?;
        match &event {
            StreamEvent::Hello(hello) => {
                if id.is_some() {
                    return Err(StreamError::UnexpectedId {
                        event: name.to_owned(),
                    });
                }
                if self.hello_seen {
                    return Err(StreamError::HelloLate);
                }
                self.range_ok(hello.oldest_id, hello.newest_id)?;
                if !epoch_ok(&hello.epoch) {
                    return Err(StreamError::BadEvent {
                        event: name.to_owned(),
                        reason: "the epoch is not 16 lowercase hexadecimal digits",
                    });
                }
                if self
                    .cursor
                    .epoch
                    .as_deref()
                    .is_some_and(|held| held != hello.epoch)
                {
                    // Another file: the ids held mean nothing in it, and a reset must follow.
                    // The cursor keeps its old position and epoch until it does, so a
                    // connection that drops before the reset asks the same question again.
                    self.awaiting_reset = Some(hello.epoch.clone());
                    self.expected_next = None;
                } else {
                    self.cursor.epoch = Some(hello.epoch.clone());
                    if self.cursor.last_id.is_none() {
                        // A fresh start: the stream goes on after the newest event, so a
                        // reconnection before the first event resumes from there.
                        self.cursor.last_id = Some(hello.newest_id);
                        self.expected_next = hello.newest_id.checked_add(1);
                    }
                }
                self.hello_seen = true;
            }
            StreamEvent::Reset(reset) => {
                if id.is_some() {
                    return Err(StreamError::UnexpectedId {
                        event: name.to_owned(),
                    });
                }
                if self.reset_seen || self.id_seen {
                    return Err(StreamError::ResetUnexpected);
                }
                self.range_ok(reset.oldest_id, reset.newest_id)?;
                self.reset_seen = true;
                if let Some(epoch) = self.awaiting_reset.take() {
                    self.cursor.epoch = Some(epoch);
                }
                // The stream goes on after the newest event; what came before is read from the
                // block event log.
                self.cursor.last_id = Some(reset.newest_id);
                self.expected_next = reset.newest_id.checked_add(1);
            }
            StreamEvent::Other { .. } => {
                if let Some(id) = id {
                    self.accept_id(id)?;
                }
            }
            _ => {
                let Some(id) = id else {
                    return Err(StreamError::MissingId {
                        event: name.to_owned(),
                    });
                };
                self.accept_id(id)?;
            }
        }
        Ok(StreamItem { id, event })
    }

    fn range_ok(&self, oldest: u64, newest: u64) -> Result<(), StreamError> {
        if newest < u64::MAX && ((oldest == 0 && newest == 0) || (oldest >= 1 && oldest <= newest))
        {
            Ok(())
        } else {
            Err(StreamError::BadRange)
        }
    }

    fn accept_id(&mut self, id: u64) -> Result<(), StreamError> {
        if self.awaiting_reset.is_some() {
            return Err(StreamError::ResetMissing);
        }
        if let Some(expected) = self.expected_next {
            if id < expected {
                return Err(StreamError::Duplicate { expected, got: id });
            }
            if id > expected {
                return Err(StreamError::Gap { expected, got: id });
            }
        }
        self.id_seen = true;
        self.cursor.last_id = Some(id);
        self.expected_next = id.checked_add(1);
        Ok(())
    }

    fn typed(&self, name: &str, data: &str) -> Result<StreamEvent, StreamError> {
        let bad = |reason: &'static str| StreamError::BadEvent {
            event: name.to_owned(),
            reason,
        };
        let form = "the data is not the event's JSON form";
        Ok(match name {
            "block.applied" | "block.reverted" => {
                let notice: BlockNotice = serde_json::from_str(data).map_err(|_| bad(form))?;
                self.network_ok(&notice.network_identifier)?;
                self.block_ok(&notice.block_identifier)?;
                if name == "block.applied" {
                    StreamEvent::BlockApplied(notice)
                } else {
                    StreamEvent::BlockReverted(notice)
                }
            }
            "transaction.applied" | "transaction.reverted" => {
                let notice: TransactionNotice =
                    serde_json::from_str(data).map_err(|_| bad(form))?;
                self.network_ok(&notice.network_identifier)?;
                self.block_ok(&notice.block_identifier)?;
                if notice.type_name.is_empty() || !address_shape(&self.hrp, &notice.sender) {
                    return Err(bad(
                        "the operation's name or the sender is missing or wrong",
                    ));
                }
                if name == "transaction.applied" {
                    StreamEvent::TransactionApplied(notice)
                } else {
                    StreamEvent::TransactionReverted(notice)
                }
            }
            "block.finalized" => {
                let notice: FinalizedNotice = serde_json::from_str(data).map_err(|_| bad(form))?;
                self.network_ok(&notice.network_identifier)?;
                self.block_ok(&notice.block_identifier)?;
                StreamEvent::BlockFinalized(notice)
            }
            "hello" => StreamEvent::Hello(serde_json::from_str(data).map_err(|_| bad(form))?),
            "reset" => StreamEvent::Reset(serde_json::from_str(data).map_err(|_| bad(form))?),
            other => StreamEvent::Other {
                name: other.to_owned(),
                data: data.to_owned(),
            },
        })
    }

    fn network_ok(&self, network: &NetworkIdentifier) -> Result<(), StreamError> {
        if network.blockchain == "iceroot" && network.network == self.network {
            Ok(())
        } else {
            Err(StreamError::OtherNetwork)
        }
    }

    fn block_ok(&self, block: &BlockIdentifier) -> Result<(), StreamError> {
        if block.index < 1 {
            return Err(StreamError::BadEvent {
                event: "block".to_owned(),
                reason: "a block has height 1 or more",
            });
        }
        if block.index == 1
            && let Some(expected) = self.pin.genesis_hash()
            && expected != *block.hash.as_bytes()
        {
            return Err(StreamError::Chain(ChainMismatch::GenesisHash {
                expected: Hash32::from_bytes(expected).to_hex(),
                actual: block.hash.to_hex(),
            }));
        }
        Ok(())
    }
}
