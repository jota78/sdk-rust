//! The indexer's event stream: the frames of the `text/event-stream` format, the typed events,
//! the rules of the stream and the resumption after a dropped connection.
//!
//! `indexer-events.spec.frame.txt` is the specification's example frame, byte for byte. In
//! `indexer-events.stream.txt` that frame is event 3; the other events and every `hello` are
//! hand written from the specification's tables (the test names say `hand_written_from_the_spec`
//! where a test rests on them). Only recorded, well-formed frames are fed in: a test of a
//! refusal feeds a recorded stream to a client that held another position, never an edited
//! frame (the cases that would need one are in the list of security tests kept apart).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::path::PathBuf;

use iceroot_sdk_api::Method;
use iceroot_sdk_api::v2::{
    ChainMismatch, ChainPin, Configuration, DEFAULT_RETRY_MS, Error, EventStream, Hash32, Indexer,
    IndexerStatus, IndexerUnchecked, MAX_RETRY_MS, MIN_RETRY_MS, SseItem, SseParser, StreamCursor,
    StreamError, StreamEvent, StreamOutput,
};
use serde_json::{Value, json};

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";
const EPOCH: &str = "0123456789abcdef";
const OTHER_EPOCH: &str = "fedcba9876543210";

fn bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2");
    fs::read(path.join(name)).unwrap()
}

fn text(name: &str) -> String {
    String::from_utf8(bytes(name)).unwrap()
}

fn answer(name: &str) -> iceroot_sdk_api::Response {
    iceroot_sdk_api::Response::new(200, bytes(name))
}

fn pin() -> ChainPin {
    ChainPin::new(
        Some(27668),
        Some(*Hash32::from_hex(GENESIS).unwrap().as_bytes()),
    )
    .unwrap()
}

fn unchecked() -> IndexerUnchecked {
    IndexerUnchecked::new(pin(), "iceroot-devnet").unwrap()
}

fn indexer() -> Indexer {
    let configuration: Configuration = unchecked()
        .configuration()
        .decode(&answer("network-configuration.answer.json"))
        .unwrap();
    let status: IndexerStatus = unchecked()
        .status()
        .decode(&answer("indexer-status.answer.json"))
        .unwrap();
    unchecked().accept(&status, &configuration).unwrap()
}

/// The recorded events, 1 to 10, with a keepalive comment and a `retry` block between them.
fn recorded() -> String {
    text("indexer-events.stream.txt")
}

/// The blocks of the recording (an event, a comment or a `retry` block each).
fn blocks(recording: &str) -> Vec<String> {
    recording
        .split_inclusive("\n\n")
        .map(str::to_owned)
        .collect()
}

fn block_id(block: &str) -> Option<u64> {
    block
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .map(|id| id.parse().unwrap())
}

/// The recorded blocks from the event `first` on, to the end.
fn from_event(first: u64) -> String {
    let all = blocks(&recorded());
    let start = all
        .iter()
        .position(|block| block_id(block) == Some(first))
        .unwrap();
    all[start..].concat()
}

/// The recorded blocks up to and including the event `last`.
fn through_event(last: u64) -> String {
    let all = blocks(&recorded());
    let end = all
        .iter()
        .position(|block| block_id(block) == Some(last))
        .unwrap();
    all[..=end].concat()
}

fn hello(epoch: &str, oldest: u64, newest: u64) -> String {
    format!(
        "event: hello\ndata: {{\"epoch\":\"{epoch}\",\"oldest_id\":{oldest},\"newest_id\":{newest}}}\n\n"
    )
}

fn reset(oldest: u64, newest: u64) -> String {
    format!("event: reset\ndata: {{\"oldest_id\":{oldest},\"newest_id\":{newest}}}\n\n")
}

/// Feeds `data` in chunks of `chunk` bytes (all at once when 0); stops at the first error.
fn feed(
    stream: &mut EventStream,
    data: &str,
    chunk: usize,
) -> (Vec<StreamOutput>, Option<StreamError>) {
    let mut outputs = Vec::new();
    let pieces: Vec<&[u8]> = if chunk == 0 {
        vec![data.as_bytes()]
    } else {
        data.as_bytes().chunks(chunk).collect()
    };
    for piece in pieces {
        let pushed = stream.push(piece);
        outputs.extend(pushed.outputs);
        if pushed.error.is_some() {
            return (outputs, pushed.error);
        }
    }
    (outputs, None)
}

fn events(outputs: &[StreamOutput]) -> Vec<&iceroot_sdk_api::v2::StreamItem> {
    outputs
        .iter()
        .filter_map(|output| match output {
            StreamOutput::Event(item) => Some(item),
            _ => None,
        })
        .collect()
}

fn ids(outputs: &[StreamOutput]) -> Vec<u64> {
    events(outputs).iter().filter_map(|item| item.id).collect()
}

fn names(outputs: &[StreamOutput]) -> Vec<String> {
    events(outputs)
        .iter()
        .map(|item| item.event.name().to_owned())
        .collect()
}

/// A first connection: the log held no event when the stream was opened.
fn fresh_connection() -> String {
    format!("{}{}", hello(EPOCH, 0, 0), recorded())
}

// ---- the frames of the format ----

#[test]
fn the_parser_reads_the_fields_of_the_format_and_keeps_the_order_of_what_it_reads() {
    let mut parser = SseParser::new();
    let mut items = Vec::new();
    let input = ": a comment\nretry: 1500\nid: 7\nevent: x\ndata: one\ndata: two\n\ndata\n\nid: 8\nnoise: ignored\n\n";
    parser.push(input.as_bytes(), &mut items).unwrap();
    assert_eq!(
        items,
        vec![
            SseItem::Comment("a comment".to_owned()),
            SseItem::Retry(1500),
            SseItem::Event(iceroot_sdk_api::v2::SseFrame {
                id: Some("7".to_owned()),
                event: Some("x".to_owned()),
                data: "one\ntwo".to_owned(),
            }),
            // A field without a colon is a field with an empty value: an event with empty data.
            SseItem::Event(iceroot_sdk_api::v2::SseFrame {
                id: None,
                event: None,
                data: String::new(),
            }),
        ]
    );
    // A block without data is no event, and an unknown field is ignored.
    assert!(!parser.is_partial());
}

#[test]
fn an_empty_event_name_is_the_default_one_and_an_empty_id_is_no_id() {
    let mut parser = SseParser::new();
    let mut items = Vec::new();
    parser
        .push(b"event:\nid:\ndata: x\n\n", &mut items)
        .unwrap();
    assert_eq!(
        items,
        vec![SseItem::Event(iceroot_sdk_api::v2::SseFrame {
            id: None,
            event: None,
            data: "x".to_owned(),
        })]
    );
}

#[test]
fn the_parser_gives_the_same_items_for_every_cutting_of_the_bytes_hand_written_from_the_spec() {
    let input = format!(
        "\u{feff}{}retry: 20\n{}: tail\n",
        hello(EPOCH, 0, 0),
        recorded()
    );
    let whole = {
        let mut parser = SseParser::new();
        let mut items = Vec::new();
        parser.push(input.as_bytes(), &mut items).unwrap();
        items
    };
    assert!(whole.len() > 12);
    let bytes = input.as_bytes();
    // One byte at a time, and two chunks at every position.
    let cuttings: Vec<Vec<&[u8]>> = std::iter::once(bytes.chunks(1).collect())
        .chain((0..=bytes.len()).map(|at| vec![&bytes[..at], &bytes[at..]]))
        .collect();
    for cutting in cuttings {
        let mut parser = SseParser::new();
        let mut items = Vec::new();
        for piece in cutting {
            parser.push(piece, &mut items).unwrap();
        }
        assert_eq!(items, whole);
    }
}

#[test]
fn the_three_line_endings_of_the_format_give_the_same_items_hand_written_from_the_spec() {
    let lf = format!("{}{}", hello(EPOCH, 0, 0), recorded());
    let read = |input: &str, chunk: usize| {
        let mut parser = SseParser::new();
        let mut items = Vec::new();
        for piece in input.as_bytes().chunks(chunk) {
            parser.push(piece, &mut items).unwrap();
        }
        items
    };
    let expected = read(&lf, lf.len());
    for ending in ["\r\n", "\r"] {
        let changed = lf.replace('\n', ending);
        for chunk in [changed.len(), 1, 2, 5] {
            assert_eq!(read(&changed, chunk), expected, "{ending:?} {chunk}");
        }
    }
}

// ---- the typed events ----

#[test]
fn the_specifications_example_frame_is_read_hand_written_hello_before_it() {
    let frame = text("indexer-events.spec.frame.txt");
    assert!(frame.starts_with("id: 3\nevent: block.applied\ndata: {"));
    let cursor = StreamCursor::resuming(2, None).unwrap();
    let mut stream = indexer().event_stream(cursor);
    let (outputs, error) = feed(&mut stream, &format!("{}{frame}\n", hello(EPOCH, 1, 3)), 0);
    assert_eq!(error, None);
    assert_eq!(ids(&outputs), vec![3]);
    let item = events(&outputs)[1];
    let StreamEvent::BlockApplied(notice) = &item.event else {
        panic!("{item:?}");
    };
    assert_eq!(notice.block_identifier.index, 2);
    assert_eq!(
        notice.block_identifier.hash.to_hex(),
        "a6e1edb0c522f458fa609ad9d1c8afbc3690da80b37ff91f383bbfbf6d48ccbe"
    );
    assert_eq!(notice.timestamp, 1_767_225_608_000);
    assert_eq!(notice.number_of_transactions, 0);
    // The data written out again is the data of the frame.
    let data: Value = serde_json::from_str(
        frame
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(item.event.data(), data);
    assert_eq!(stream.cursor().last_id(), Some(3));
    assert_eq!(stream.cursor().epoch(), Some(EPOCH));
}

#[test]
fn every_recorded_event_is_typed_and_its_data_is_written_out_again_unchanged_hand_written_from_the_spec()
 {
    let mut stream = indexer().event_stream(StreamCursor::new());
    let (outputs, error) = feed(&mut stream, &fresh_connection(), 0);
    assert_eq!(error, None);
    assert_eq!(ids(&outputs), (1..=10).collect::<Vec<u64>>());
    assert_eq!(
        names(&outputs),
        [
            "hello",
            "block.applied",
            "transaction.applied",
            "block.applied",
            "block.applied",
            "transaction.applied",
            "transaction.reverted",
            "block.reverted",
            "block.applied",
            "block.finalized",
            "peer.seen",
        ]
    );
    // The keepalive comment is its own output, between the events it was sent between.
    let at = outputs
        .iter()
        .position(|output| *output == StreamOutput::Keepalive)
        .unwrap();
    assert!(matches!(
        &outputs[at - 1],
        StreamOutput::Event(item) if item.id == Some(5)
    ));
    assert!(matches!(
        &outputs[at + 1],
        StreamOutput::Event(item) if item.id == Some(6)
    ));
    // Each event's data is the recorded frame's data.
    for output in &outputs {
        let StreamOutput::Event(item) = output else {
            continue;
        };
        if matches!(item.event, StreamEvent::Hello(_)) {
            continue;
        }
        let block = blocks(&recorded())
            .into_iter()
            .find(|block| block_id(block) == item.id)
            .unwrap();
        let data = block
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        // An unknown event's data is kept as text, a known one's is its JSON.
        let expected = if matches!(item.event, StreamEvent::Other { .. }) {
            Value::String(data.to_owned())
        } else {
            serde_json::from_str::<Value>(data).unwrap()
        };
        assert_eq!(item.event.data(), expected, "{:?}", item.id);
    }
    // The unknown event is kept as it came, with its id; the finality event is typed.
    let last = events(&outputs).last().copied().unwrap();
    assert_eq!(
        last.event,
        StreamEvent::Other {
            name: "peer.seen".to_owned(),
            data: "{\"count\":1}".to_owned()
        }
    );
    assert!(matches!(
        events(&outputs)[9].event,
        StreamEvent::BlockFinalized(_)
    ));
    assert_eq!(stream.cursor().last_id(), Some(10));
}

#[test]
fn the_parse_result_does_not_depend_on_how_the_bytes_were_cut_hand_written_from_the_spec() {
    let data = fresh_connection();
    let mut whole_stream = indexer().event_stream(StreamCursor::new());
    let (whole, error) = feed(&mut whole_stream, &data, 0);
    assert_eq!(error, None);
    for chunk in [1usize, 2, 3, 7, 64, 1000] {
        let mut stream = indexer().event_stream(StreamCursor::new());
        let (cut, error) = feed(&mut stream, &data, chunk);
        assert_eq!(error, None, "{chunk}");
        assert_eq!(cut, whole, "{chunk}");
        assert_eq!(stream.cursor(), whole_stream.cursor(), "{chunk}");
    }
    // Two chunks at every position.
    for at in 0..=data.len() {
        let mut stream = indexer().event_stream(StreamCursor::new());
        let mut cut = Vec::new();
        for piece in [&data.as_bytes()[..at], &data.as_bytes()[at..]] {
            let pushed = stream.push(piece);
            assert_eq!(pushed.error, None, "{at}");
            cut.extend(pushed.outputs);
        }
        assert_eq!(cut, whole, "{at}");
    }
}

// ---- resuming ----

#[test]
fn a_resumed_stream_continues_with_no_gap_and_no_duplicate_hand_written_from_the_spec() {
    let node = indexer();
    // The uninterrupted connection.
    let mut whole = node.event_stream(StreamCursor::new());
    let (all, error) = feed(&mut whole, &fresh_connection(), 0);
    assert_eq!(error, None);
    let all_events: Vec<_> = events(&all)
        .into_iter()
        .filter(|item| item.id.is_some())
        .cloned()
        .collect();
    // The first request has no position: it carries an empty epoch to be given the file's.
    let first = node.event_stream(StreamCursor::new());
    assert_eq!(first.request().method(), Method::Get);
    assert_eq!(first.request().path(), "/events");
    assert_eq!(first.request().path_and_query(), "/events?epoch=");
    assert!(
        first
            .request()
            .headers()
            .iter()
            .all(|(name, _)| *name != "Last-Event-ID")
    );

    for chunk in [0usize, 1, 3, 17] {
        // The connection drops in the middle of the frame of event 6.
        let sent = format!("{}{}", hello(EPOCH, 0, 0), through_event(5));
        let next = from_event(6);
        let cut_at = next.find("data: ").unwrap() + 10;
        let mut one = node.event_stream(StreamCursor::new());
        let (mut got, error) = feed(&mut one, &format!("{sent}{}", &next[..cut_at]), chunk);
        assert_eq!(error, None);
        assert_eq!(one.cursor().last_id(), Some(5), "{chunk}");
        let end = one.end();
        assert!(end.partial_dropped);
        assert_eq!(end.reconnect.delay_ms, DEFAULT_RETRY_MS);
        assert_eq!(
            end.reconnect.request.path_and_query(),
            format!("/events?after=5&epoch={EPOCH}")
        );
        assert!(
            end.reconnect
                .request
                .headers()
                .contains(&("Last-Event-ID", "5".to_owned()))
        );
        // The indexer sends what follows event 5, event 6 again in full.
        let mut two = node.event_stream(end.reconnect.cursor.clone());
        assert_eq!(two.request(), &end.reconnect.request);
        let (more, error) = feed(&mut two, &format!("{}{next}", hello(EPOCH, 1, 10)), chunk);
        assert_eq!(error, None, "{chunk}");
        got.extend(more);
        let joined: Vec<_> = events(&got)
            .into_iter()
            .filter(|item| item.id.is_some())
            .cloned()
            .collect();
        assert_eq!(joined, all_events, "{chunk}");
        assert_eq!(ids(&got), (1..=10).collect::<Vec<u64>>(), "{chunk}");
        assert_eq!(two.cursor().last_id(), Some(10));
        assert!(!two.end().partial_dropped);
    }
}

#[test]
fn the_reconnection_time_of_the_indexer_is_advice_and_is_kept_across_connections_hand_written_from_the_spec()
 {
    let node = indexer();
    let mut stream = node.event_stream(StreamCursor::new());
    assert_eq!(stream.reconnect().delay_ms, DEFAULT_RETRY_MS);
    // The recording holds `retry: 5000` after event 7.
    let (_, error) = feed(&mut stream, &fresh_connection(), 0);
    assert_eq!(error, None);
    let advice = stream.reconnect();
    assert_eq!(advice.delay_ms, 5000);
    assert_eq!(advice.cursor.last_id(), Some(10));
    // A new connection from that cursor still advises 5000 until the indexer says otherwise.
    let next = node.event_stream(advice.cursor.clone());
    assert_eq!(next.reconnect().delay_ms, 5000);
    // A very long `retry` is shortened to the bound.
    let mut stream = node.event_stream(StreamCursor::new());
    let pushed = stream.push(b"retry: 99999999999\n\n");
    assert_eq!(pushed.error, None);
    assert_eq!(stream.reconnect().delay_ms, MAX_RETRY_MS);
    // A `retry` of 0 is lengthened to the shortest wait the client advises.
    let mut stream = node.event_stream(StreamCursor::new());
    assert_eq!(stream.push(b"retry: 0\n\n").error, None);
    assert_eq!(stream.reconnect().delay_ms, MIN_RETRY_MS);
    // After a failure the wait is at least the default one.
    let mut stream = node.event_stream(StreamCursor::new());
    assert_eq!(stream.push(b"retry: 1500\n\n").error, None);
    assert_eq!(stream.reconnect().delay_ms, 1500);
    let pushed = stream.push(recorded().as_bytes());
    assert_eq!(pushed.error, Some(StreamError::HelloMissing));
    assert_eq!(stream.reconnect().delay_ms, DEFAULT_RETRY_MS);
}

#[test]
fn a_cursor_names_a_position_the_indexer_could_hold_and_nothing_else() {
    // Nothing seen yet: the indexer sends the whole retained log.
    let nothing = StreamCursor::resuming(0, None).unwrap();
    assert_eq!(
        indexer().event_stream(nothing).request().path_and_query(),
        "/events?after=0&epoch="
    );
    // No event can follow the largest number.
    assert!(StreamCursor::resuming(u64::MAX, None).is_none());
    assert!(StreamCursor::resuming(u64::MAX - 1, None).is_some());
    assert!(StreamCursor::resuming(1, Some("0123456789abcde")).is_none());
    assert!(StreamCursor::resuming(1, Some("0123456789ABCDEF")).is_none());
    let cursor = StreamCursor::resuming(41, Some(EPOCH)).unwrap();
    assert_eq!(cursor.last_id(), Some(41));
    assert_eq!(cursor.epoch(), Some(EPOCH));
    let request = indexer().event_stream(cursor).request().clone();
    assert_eq!(
        request.query(),
        [
            ("after".to_owned(), "41".to_owned()),
            ("epoch".to_owned(), EPOCH.to_owned())
        ]
    );
    // A cursor of a stream not yet opened holds nothing.
    assert!(StreamCursor::new().last_id().is_none() && StreamCursor::new().epoch().is_none());
}

#[test]
fn a_client_that_held_event_one_is_not_served_from_event_three_without_notice_hand_written_from_the_spec()
 {
    // The recorded stream from event 3, as a client that saw only event 1 reads it: event 2
    // is missing.
    let cursor = StreamCursor::resuming(1, Some(EPOCH)).unwrap();
    let mut stream = indexer().event_stream(cursor);
    let data = format!("{}{}", hello(EPOCH, 1, 10), from_event(3));
    let (outputs, error) = feed(&mut stream, &data, 0);
    assert_eq!(
        error,
        Some(StreamError::Gap {
            expected: 2,
            got: 3
        })
    );
    // Nothing of the broken connection counted: the cursor is where it was.
    assert_eq!(ids(&outputs), Vec::<u64>::new());
    assert_eq!(stream.cursor().last_id(), Some(1));
    // The stream stays stopped, and says why again.
    let again = stream.push(b": keepalive\n\n");
    assert_eq!(again.error, error);
    assert!(again.outputs.is_empty());
    assert_eq!(stream.error(), error.as_ref());
    // The advice is still to resume after the last event that counted.
    assert_eq!(
        stream.reconnect().request.path_and_query(),
        format!("/events?after=1&epoch={EPOCH}")
    );
}

#[test]
fn an_event_seen_again_is_a_duplicate_not_a_second_delivery_hand_written_from_the_spec() {
    // A client that saw event 3 reads the recorded stream from event 3 again.
    let cursor = StreamCursor::resuming(3, Some(EPOCH)).unwrap();
    let mut stream = indexer().event_stream(cursor);
    let data = format!("{}{}", hello(EPOCH, 1, 10), from_event(3));
    let (outputs, error) = feed(&mut stream, &data, 1);
    assert_eq!(
        error,
        Some(StreamError::Duplicate {
            expected: 4,
            got: 3
        })
    );
    assert_eq!(ids(&outputs), Vec::<u64>::new());
    assert_eq!(stream.cursor().last_id(), Some(3));
}

#[test]
fn a_fresh_connection_goes_on_after_the_newest_event_hand_written_from_the_spec() {
    // The log held events 1 to 3 when the client opened the stream: the first event it is sent
    // is event 4.
    let mut stream = indexer().event_stream(StreamCursor::new());
    let data = format!("{}{}", hello(EPOCH, 1, 3), from_event(4));
    let (outputs, error) = feed(&mut stream, &data, 0);
    assert_eq!(error, None);
    assert_eq!(ids(&outputs), (4..=10).collect::<Vec<u64>>());
    // The whole recording read as a fresh connection that says the log holds three events is a
    // duplicate of event 1.
    let mut stream = indexer().event_stream(StreamCursor::new());
    let data = format!("{}{}", hello(EPOCH, 1, 3), recorded());
    let (_, error) = feed(&mut stream, &data, 0);
    assert_eq!(
        error,
        Some(StreamError::Duplicate {
            expected: 4,
            got: 1
        })
    );
}

#[test]
fn a_stream_of_another_epoch_begins_with_a_reset_and_the_ids_start_again_hand_written_from_the_spec()
 {
    let node = indexer();
    // The client held events up to 5 of the file with EPOCH; the indexer's file has OTHER_EPOCH
    // and 10 events, so it sends `hello`, `reset`, and goes on after event 10.
    let cursor = StreamCursor::resuming(5, Some(EPOCH)).unwrap();
    let mut stream = node.event_stream(cursor);
    let data = format!(
        "{}{}{}",
        hello(OTHER_EPOCH, 1, 10),
        reset(1, 10),
        // Events 11 and 12 of the other file, as the recorded blocks of events 8 and 9 with
        // their ids moved on.
        from_event(8)
            .replace("id: 8\n", "id: 11\n")
            .replace("id: 9\n", "id: 12\n")
            .replace("id: 10\n", "id: 13\n")
    );
    let (outputs, error) = feed(&mut stream, &data, 1);
    assert_eq!(error, None);
    assert_eq!(names(&outputs)[..2], ["hello", "reset"]);
    assert_eq!(ids(&outputs), vec![11, 12, 13]);
    assert_eq!(stream.cursor().epoch(), Some(OTHER_EPOCH));
    assert_eq!(stream.cursor().last_id(), Some(13));
    // The ids of the old file are gone from the cursor before the first event of the new one.
    let mut stream = node.event_stream(StreamCursor::resuming(5, Some(EPOCH)).unwrap());
    let (outputs, error) = feed(
        &mut stream,
        &format!("{}{}", hello(OTHER_EPOCH, 1, 10), reset(1, 10)),
        0,
    );
    assert_eq!(error, None);
    assert_eq!(names(&outputs), ["hello", "reset"]);
    // The stream goes on after the newest event of the new file; the client reads what it
    // missed from the block event log.
    assert_eq!(stream.cursor().last_id(), Some(10));
    assert_eq!(
        stream.reconnect().request.path_and_query(),
        format!("/events?after=10&epoch={OTHER_EPOCH}")
    );
}

#[test]
fn a_connection_that_drops_before_the_first_event_or_the_reset_loses_no_position_hand_written_from_the_spec()
 {
    let node = indexer();
    // A fresh stream opened on a log of three events, dropped before an event: the next
    // connection resumes after event 3, so events 4 to 30 written meanwhile are not skipped.
    let mut stream = node.event_stream(StreamCursor::new());
    let (_, error) = feed(&mut stream, &hello(EPOCH, 1, 3), 0);
    assert_eq!(error, None);
    assert_eq!(
        stream.end().reconnect.request.path_and_query(),
        format!("/events?after=3&epoch={EPOCH}")
    );
    // The same on an empty log: the whole log is asked for.
    let mut stream = node.event_stream(StreamCursor::new());
    let (_, error) = feed(&mut stream, &hello(EPOCH, 0, 0), 0);
    assert_eq!(error, None);
    assert_eq!(
        stream.reconnect().request.path_and_query(),
        format!("/events?after=0&epoch={EPOCH}")
    );
    // A `hello` of another file, dropped before its `reset`: the position and the epoch held
    // stay, so the next connection asks the same question and is told to reset again.
    let held = StreamCursor::resuming(5, Some(EPOCH)).unwrap();
    let mut stream = node.event_stream(held);
    let (_, error) = feed(&mut stream, &hello(OTHER_EPOCH, 1, 10), 0);
    assert_eq!(error, None);
    assert_eq!(stream.cursor().last_id(), Some(5));
    assert_eq!(stream.cursor().epoch(), Some(EPOCH));
    assert_eq!(
        stream.reconnect().request.path_and_query(),
        format!("/events?after=5&epoch={EPOCH}")
    );
}

#[test]
fn a_stream_from_an_indexer_that_sends_no_hello_is_not_used_hand_written_from_the_spec() {
    // An indexer from before the stream epoch sends events and no hello.
    let mut stream = indexer().event_stream(StreamCursor::new());
    let (outputs, error) = feed(&mut stream, &recorded(), 0);
    assert_eq!(error, Some(StreamError::HelloMissing));
    assert!(outputs.is_empty());
    assert_eq!(stream.cursor().last_id(), None);
}

// ---- the stream is held to the chain ----

#[test]
fn an_event_of_another_network_is_refused_plain_word_edit_of_the_network_name_hand_written_from_the_spec()
 {
    let node = indexer();
    let changed = through_event(1).replace("iceroot-devnet", "iceroot-other");
    let mut stream = node.event_stream(StreamCursor::new());
    let (outputs, error) = feed(&mut stream, &format!("{}{changed}", hello(EPOCH, 0, 0)), 0);
    assert_eq!(error, Some(StreamError::OtherNetwork));
    assert!(ids(&outputs).is_empty());
    // Only the position `hello` gave: nothing of the refused event counted.
    assert_eq!(stream.cursor().last_id(), Some(0));
}

#[test]
fn an_event_that_names_the_first_block_of_another_chain_is_refused_hand_written_from_the_spec() {
    // The genesis hash of the other chain is the one the recorded status of another genesis
    // block states.
    let other: Value =
        serde_json::from_slice(&bytes("indexer-status.other-genesis.answer.json")).unwrap();
    let other_hash = other["genesis_hash"].as_str().unwrap();
    assert_ne!(other_hash, GENESIS);
    let frame = format!(
        "id: 1\nevent: block.finalized\ndata: {}\n\n",
        json!({
            "network_identifier": { "blockchain": "iceroot", "network": "iceroot-devnet" },
            "block_identifier": { "index": 1, "hash": other_hash }
        })
    );
    let mut stream = indexer().event_stream(StreamCursor::new());
    let (_, error) = feed(&mut stream, &format!("{}{frame}", hello(EPOCH, 0, 0)), 0);
    assert!(matches!(
        error,
        Some(StreamError::Chain(ChainMismatch::GenesisHash { .. }))
    ));
}

#[test]
fn the_events_exist_only_on_an_accepted_indexer() {
    // `event_stream` is a method of `Indexer`, which only `IndexerUnchecked::accept` makes; the
    // unchecked indexer has the status and the configuration and nothing else.
    let unchecked = unchecked();
    let _status = unchecked.status();
    let _configuration = unchecked.configuration();
    assert_eq!(indexer().pin().genesis_hash(), pin().genesis_hash());
}

// ---- the head of the response ----

fn head(status: u16, content_type: Option<&str>, body: Vec<u8>) -> iceroot_sdk_api::Response {
    let response = iceroot_sdk_api::Response::new(status, body);
    match content_type {
        Some(value) => response.with_header("Content-Type", value),
        None => response,
    }
}

fn opened(response: &iceroot_sdk_api::Response) -> (EventStream, Result<(), Error>) {
    let mut stream = indexer().event_stream(StreamCursor::new());
    let result = stream.open(response);
    (stream, result)
}

#[test]
fn a_success_answer_is_an_event_stream_or_it_is_not_used_hand_written_from_the_spec() {
    for good in [
        "text/event-stream",
        "Text/Event-Stream",
        "text/event-stream; charset=utf-8",
        " text/event-stream ;charset=utf-8",
    ] {
        let (mut stream, result) = opened(&head(200, Some(good), Vec::new()));
        assert_eq!(result, Ok(()), "{good}");
        let (outputs, error) = feed(&mut stream, &fresh_connection(), 0);
        assert_eq!(error, None);
        assert_eq!(ids(&outputs).len(), 10);
    }
    for other in [
        Some("application/json"),
        Some("text/event-streams"),
        Some("text/html; charset=utf-8"),
        None,
    ] {
        let (mut stream, result) = opened(&head(200, other, recorded().into_bytes()));
        assert!(
            matches!(result, Err(Error::BadResponse { status: 200, .. })),
            "{other:?}"
        );
        // No body is read from a connection that was refused.
        let pushed = stream.push(fresh_connection().as_bytes());
        assert!(pushed.outputs.is_empty());
        assert_eq!(pushed.error, Some(StreamError::NotOpened));
        assert_eq!(stream.error(), Some(&StreamError::NotOpened));
    }
    // Any other success status is no stream either.
    let (_, result) = opened(&head(204, Some("text/event-stream"), Vec::new()));
    assert!(matches!(
        result,
        Err(Error::BadResponse { status: 204, .. })
    ));
}

#[test]
fn a_refusal_of_the_epoch_is_the_error_of_the_table_hand_written_from_the_spec() {
    let (stream, result) = opened(&head(
        400,
        Some("application/json"),
        bytes("indexer-events.invalid-epoch.answer.json"),
    ));
    let Err(Error::Node(node)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(node.status, 400);
    assert_eq!(node.refusal.as_deref(), Some("bad_hex"));
    assert_eq!(node.field.as_deref(), Some("epoch"));
    assert!(!node.retriable);
    assert_eq!(stream.error(), Some(&StreamError::NotOpened));
    // The wait is the advice's own: the answer named none.
    assert_eq!(stream.reconnect().delay_ms, DEFAULT_RETRY_MS);

    // The recorded refusal of an unknown field reads the same way.
    let (_, result) = opened(&head(
        400,
        Some("application/json"),
        bytes("error-invalid-request.answer.json"),
    ));
    let Err(Error::Node(node)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(node.refusal.as_deref(), Some("unknown_field"));
}

#[test]
fn a_node_that_is_overloaded_is_retriable_and_its_wait_is_kept_hand_written_from_the_spec() {
    let (stream, result) = opened(
        &head(
            503,
            Some("application/json"),
            bytes("indexer-events.unavailable.answer.json"),
        )
        .with_header("Retry-After", "12"),
    );
    let Err(Error::Node(node)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(node.status, 503);
    assert!(node.retriable);
    assert_eq!(stream.reconnect().delay_ms, 12_000);
    assert_eq!(stream.reconnect().cursor, *stream.cursor());
}

#[test]
fn a_rate_limit_carries_its_wait_into_the_next_connection_hand_written_from_the_spec() {
    // The wait is in the header only.
    let (stream, result) = opened(
        &head(
            429,
            Some("application/json"),
            bytes("error-rate-limited-no-wait.answer.json"),
        )
        .with_header("Retry-After", "7"),
    );
    assert_eq!(
        result,
        Err(Error::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(7)),
        })
    );
    assert_eq!(stream.reconnect().delay_ms, 7_000);

    // The wait is in the recorded body.
    let (stream, result) = opened(&head(
        429,
        Some("application/json"),
        bytes("rate-limited.answer.json"),
    ));
    assert_eq!(
        result,
        Err(Error::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(60)),
        })
    );
    assert_eq!(stream.reconnect().delay_ms, 60_000);

    // A wait beyond the bound is shortened to it, and no wait leaves the default.
    let (stream, _) = opened(
        &head(
            429,
            Some("application/json"),
            bytes("error-rate-limited-no-wait.answer.json"),
        )
        .with_header("Retry-After", "86400"),
    );
    assert_eq!(stream.reconnect().delay_ms, MAX_RETRY_MS);
    let (stream, result) = opened(&head(
        429,
        Some("application/json"),
        bytes("error-rate-limited-no-wait.answer.json"),
    ));
    assert_eq!(result, Err(Error::RateLimited { retry_after: None }));
    assert_eq!(stream.reconnect().delay_ms, DEFAULT_RETRY_MS);
}

#[test]
fn the_wait_of_one_refusal_is_not_the_wait_of_every_later_reconnection() {
    let node = indexer();
    let limited = head(
        429,
        Some("application/json"),
        bytes("rate-limited.answer.json"),
    );
    // Without a time of the indexer's own, and with one: the refusal's wait is for the next
    // connection, and after it the time is what it was before.
    for (retry, after) in [("", DEFAULT_RETRY_MS), ("retry: 1500\n\n", 1500)] {
        let mut stream = node.event_stream(StreamCursor::new());
        assert_eq!(stream.push(retry.as_bytes()).error, None);
        let mut refused = node.event_stream(stream.reconnect().cursor);
        assert!(refused.open(&limited).is_err());
        let next = refused.reconnect();
        assert_eq!(next.delay_ms, 60_000);
        let mut good = node.event_stream(next.cursor);
        good.open(&head(200, Some("text/event-stream"), Vec::new()))
            .unwrap();
        assert_eq!(good.end().reconnect.delay_ms, after);
    }
}

#[test]
fn a_refused_connection_keeps_the_position_of_the_stream_hand_written_from_the_spec() {
    let mut stream = indexer().event_stream(StreamCursor::resuming(5, Some(EPOCH)).unwrap());
    let result = stream.open(&head(
        429,
        Some("application/json"),
        bytes("rate-limited.answer.json"),
    ));
    assert!(result.is_err());
    let next = stream.reconnect();
    assert_eq!(next.cursor.last_id(), Some(5));
    assert_eq!(next.cursor.epoch(), Some(EPOCH));
    assert!(next.request.path_and_query().contains("after=5"));
}

#[test]
fn the_cursor_after_each_output_is_the_same_whatever_the_chunking_hand_written_from_the_spec() {
    let data = fresh_connection();
    // One byte at a time: every push completes at most one output, so the cursor of the stream
    // after the push is the cursor right after that output.
    let mut slow = indexer().event_stream(StreamCursor::new());
    let mut slow_cursors = Vec::new();
    for byte in data.as_bytes() {
        let pushed = slow.push(std::slice::from_ref(byte));
        assert_eq!(pushed.error, None);
        assert_eq!(pushed.outputs.len(), pushed.cursors.len());
        assert!(pushed.outputs.len() <= 1);
        if !pushed.outputs.is_empty() {
            assert_eq!(pushed.cursors, vec![slow.cursor().clone()]);
        }
        slow_cursors.extend(pushed.cursors);
    }
    assert!(!slow_cursors.is_empty());
    for chunk in [0usize, 3, 17, 64, 1000] {
        let mut stream = indexer().event_stream(StreamCursor::new());
        let pieces: Vec<&[u8]> = if chunk == 0 {
            vec![data.as_bytes()]
        } else {
            data.as_bytes().chunks(chunk).collect()
        };
        let mut cursors = Vec::new();
        for piece in pieces {
            let pushed = stream.push(piece);
            assert_eq!(pushed.error, None, "{chunk}");
            assert_eq!(pushed.outputs.len(), pushed.cursors.len(), "{chunk}");
            cursors.extend(pushed.cursors);
        }
        assert_eq!(cursors, slow_cursors, "{chunk}");
        assert_eq!(cursors.last(), Some(stream.cursor()), "{chunk}");
    }
    // The cursors rise with the events: the hello names the newest event (none yet), each event
    // moves the position to its own id.
    let last_ids: Vec<Option<u64>> = slow_cursors
        .iter()
        .map(iceroot_sdk_api::v2::StreamCursor::last_id)
        .collect();
    let event_positions: Vec<u64> = last_ids.iter().flatten().copied().collect();
    assert!(event_positions.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(last_ids.last(), Some(&Some(10)));
}

#[test]
fn resuming_from_the_cursor_of_the_last_output_handled_has_no_gap_and_no_duplicate_hand_written_from_the_spec()
 {
    let node = indexer();
    let mut stream = node.event_stream(StreamCursor::new());
    // Hello and events 1 to 10 in one chunk; the host handles the hello and events 1 to 3 only.
    let pushed = stream.push(fresh_connection().as_bytes());
    assert_eq!(pushed.error, None);
    let handled = pushed
        .outputs
        .iter()
        .position(|output| matches!(output, StreamOutput::Event(item) if item.id == Some(3)))
        .unwrap();
    // The stream itself has counted the whole chunk; the cursor of the output has not.
    assert_eq!(stream.cursor().last_id(), Some(10));
    let resume = pushed.cursors[handled].clone();
    assert_eq!(resume.last_id(), Some(3));
    assert_eq!(resume.epoch(), Some(EPOCH));
    let mut two = node.event_stream(resume);
    assert_eq!(
        two.request().path_and_query(),
        format!("/events?after=3&epoch={EPOCH}")
    );
    let (more, error) = feed(
        &mut two,
        &format!("{}{}", hello(EPOCH, 1, 10), from_event(4)),
        0,
    );
    assert_eq!(error, None);
    let mut delivered = ids(&pushed.outputs[..=handled]);
    delivered.extend(ids(&more));
    assert_eq!(delivered, (1..=10).collect::<Vec<u64>>());
}

#[test]
fn history_cleanup_preserves_the_cursor_until_the_stream_reports_a_new_epoch() {
    let node = indexer();
    let status: IndexerStatus =
        serde_json::from_slice(&bytes("sealed-v1/indexer-status.sealing.json")).unwrap();
    let range = status.events.unwrap();
    let cursor = StreamCursor::resuming(range.newest_id, Some(EPOCH)).unwrap();
    let mut stream = node.event_stream(cursor);
    let (outputs, error) = feed(
        &mut stream,
        &hello(EPOCH, range.oldest_id, range.newest_id),
        1,
    );
    assert_eq!(error, None);
    assert_eq!(names(&outputs), ["hello"]);
    assert_eq!(stream.cursor().last_id(), Some(range.newest_id));

    let mut rebuilt = node.event_stream(stream.cursor().clone());
    let data = format!(
        "{}{}",
        hello(OTHER_EPOCH, range.oldest_id, range.newest_id),
        reset(range.oldest_id, range.newest_id)
    );
    let (outputs, error) = feed(&mut rebuilt, &data, 1);
    assert_eq!(error, None);
    assert_eq!(names(&outputs), ["hello", "reset"]);
    assert_eq!(rebuilt.cursor().epoch(), Some(OTHER_EPOCH));
    assert_eq!(rebuilt.cursor().last_id(), Some(range.newest_id));
}
