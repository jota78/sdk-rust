//! The wait for a transaction to be final through the bindings' JSON forms, driven the way a host
//! drives it: each request the handle names is answered with the raw response of a fixture and the
//! next step is read back.
//!
//! The answers are the recorded and hand-written ones of the client's fixtures
//! (`iceroot-sdk-api/tests/fixtures/v2`); the ones of a network that does not enforce finality are
//! the recorded answers of the earlier chapters, which have no finality member. Nothing is
//! altered: a request is refused with a plain argument, a relay of another chain is a fixture of
//! its own, and the machine never sleeps.

// Tests may panic on a broken fixture: that is how they fail.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::PathBuf;

use iceroot_sdk::Profile;
use iceroot_sdk_bindings::id::api::Session;
use iceroot_sdk_bindings::id::indexer::IndexerSession;
use iceroot_sdk_bindings::id::wait::FinalityWait;
use iceroot_sdk_bindings::{BindingError, profile};
use serde_json::{Value, json};

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";
const TIP: &str = "a6e1edb0c522f458fa609ad9d1c8afbc3690da80b37ff91f383bbfbf6d48ccbe";
const TX: &str = "ab5de93e311dd1430b1c69616b8b693028ba985dcfaef649f9a8071256f3c378";
const GENESIS_TX: &str = "11d2fd5720628553308b0008d5b4b746246847f1e2426da7161a0a7887ef266c";

fn fixture(name: &str) -> String {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../iceroot-sdk-api/tests/fixtures/v2");
    std::fs::read_to_string(dir.join(name)).unwrap()
}

fn value(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap()
}

fn profile(chain: &str) -> Profile {
    profile::from_json(
        &json!({
            "id": "id-devnet",
            "backend": "iceroot",
            "api": { "relays": ["http://127.0.0.1:4003/api"] },
            "chain": serde_json::from_str::<Value>(chain).unwrap(),
            "keyScheme": "slip10-mldsa65",
            "coinType": 1,
        })
        .to_string(),
    )
    .unwrap()
}

fn pinned() -> Profile {
    profile(&format!(
        r#"{{"chainId":"27668","genesisHash":"{GENESIS}"}}"#
    ))
}

fn session() -> Session {
    let mut session = Session::new(&pinned(), "iceroot-devnet").unwrap();
    session
        .accept_configuration(
            200,
            "",
            fixture("network-configuration.answer.json").as_bytes(),
        )
        .unwrap();
    session
}

fn indexer() -> IndexerSession {
    let mut indexer = IndexerSession::new(&pinned(), "iceroot-devnet").unwrap();
    indexer
        .accept_configuration(
            200,
            "",
            fixture("network-configuration.answer.json").as_bytes(),
        )
        .unwrap();
    indexer
        .accept_status(200, "", fixture("indexer-status.answer.json").as_bytes())
        .unwrap();
    indexer.accept().unwrap();
    indexer
}

fn fails<T: std::fmt::Debug>(result: Result<T, BindingError>) -> BindingError {
    result.unwrap_err()
}

fn tip() -> Value {
    json!({ "index": 2, "hash": TIP })
}

fn genesis() -> Value {
    json!({ "index": 1, "hash": GENESIS })
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// What the host does for one step: send the request the wait names and hand the answer back.
fn answer(wait: &mut FinalityWait, session: &Session, status: u16, name: &str) -> Value {
    wait.request(session).unwrap();
    json_of(&wait.feed(status, "", fixture(name).as_bytes()).unwrap())
}

fn ask(want: &str) -> Value {
    json!({ "next": "ask", "want": want })
}

fn in_block(block: Value) -> Value {
    json!({ "next": "ask", "want": "inBlock", "block": block })
}

/// The body of the request the wait names next, as the host sends it.
fn body_of(wait: &mut FinalityWait, session: &Session) -> (String, Value) {
    let sent = json_of(&wait.request(session).unwrap());
    let target = sent["target"].as_str().unwrap().to_owned();
    (target, json_of(sent["body"].as_str().unwrap()))
}

#[test]
fn the_requests_of_the_wait_name_the_transaction_and_never_ask_for_its_raw_bytes() {
    let session = session();
    let mut pool = FinalityWait::new(TX).unwrap();
    let (target, body) = body_of(&mut pool, &session);
    assert_eq!(target, "/mempool/transaction");
    assert_eq!(body["transaction_identifier"]["hash"], TX);
    assert!(body.get("include_raw").is_none(), "{body}");
    let mut in_block = FinalityWait::in_block_of(TX, &tip().to_string()).unwrap();
    let (target, body) = body_of(&mut in_block, &session);
    assert_eq!(target, "/block/transaction");
    assert_eq!(body["transaction_identifier"]["hash"], TX);
    assert!(body.get("include_raw").is_none(), "{body}");
}

#[test]
fn a_transaction_is_waited_for_from_the_pool_to_a_final_block_with_the_hosts_own_sleeping() {
    let session = session();
    let indexer = indexer();
    let mut wait = FinalityWait::new(TX).unwrap();
    assert_eq!(json_of(&wait.next()), ask("pool"));

    // In the pool: not in a block yet.
    let sent = json_of(&wait.request(&session).unwrap());
    assert_eq!(sent["target"], "/mempool/transaction");
    assert_eq!(
        json_of(
            &wait
                .feed(
                    200,
                    "",
                    fixture("mempool-transaction.answer.json").as_bytes()
                )
                .unwrap()
        ),
        ask("pool")
    );
    // The pool no longer has it: its block is asked of the indexer, never of the relay.
    assert_eq!(
        answer(
            &mut wait,
            &session,
            404,
            "error-transaction-not-found.answer.json"
        ),
        ask("locate")
    );
    let error = fails(wait.request(&session));
    assert_eq!(error.code(), "InvalidArgument");
    let sent = json_of(&wait.request_locate(&indexer).unwrap());
    assert_eq!(sent["target"], "/search/transactions");
    let body: Value = serde_json::from_str(sent["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["transaction_identifier"]["hash"], TX);
    assert_eq!(body["limit"], 1);
    // The index found it in block 2.
    let transaction = value("block-transaction.pending.answer.json");
    let found = json!({
        "block_identifier": tip(),
        "timestamp": 1_767_225_608_000_u64,
        "transactions": [{ "block_identifier": tip(), "transaction": transaction["transaction"] }],
        "total_count": 1,
    });
    assert_eq!(
        json_of(&wait.feed(200, "", found.to_string().as_bytes()).unwrap()),
        in_block(tip())
    );
    assert_eq!(json_of(&wait.progress())["block"], tip());
    // Read in its block: not final; the finalized height is asked for.
    let sent = json_of(&wait.request(&session).unwrap());
    assert_eq!(sent["target"], "/block/transaction");
    assert_eq!(
        json_of(
            &wait
                .feed(
                    200,
                    "",
                    fixture("block-transaction.pending.answer.json").as_bytes()
                )
                .unwrap()
        ),
        ask("status")
    );
    // The finalized height is 1, below block 2: ask again, after the host's sleep.
    assert_eq!(
        answer(
            &mut wait,
            &session,
            200,
            "network-status.enforced.answer.json"
        ),
        ask("status")
    );
    assert_eq!(json_of(&wait.progress())["finalizedHeight"], 1);
    // It reaches 2: read the transaction again.
    assert_eq!(
        answer(
            &mut wait,
            &session,
            200,
            "network-status.enforced-two.answer.json"
        ),
        in_block(tip())
    );
    // The transaction's own view says it is final.
    assert_eq!(
        answer(
            &mut wait,
            &session,
            200,
            "block-transaction.pending-final.answer.json"
        ),
        json!({ "next": "final", "block": tip() })
    );
    // Final stays final and has nothing to ask.
    assert_eq!(
        json_of(&wait.next()),
        json!({ "next": "final", "block": tip() })
    );
    assert_eq!(fails(wait.request(&session)).code(), "InvalidArgument");
    assert_eq!(
        fails(wait.request_locate(&indexer)).code(),
        "InvalidArgument"
    );
}

#[test]
fn a_transaction_in_a_block_below_the_finalized_height_is_final_at_the_first_reading() {
    let session = session();
    let mut wait = FinalityWait::in_block_of(
        GENESIS_TX,
        &json!({ "index": "1", "hash": GENESIS }).to_string(),
    )
    .unwrap();
    assert_eq!(json_of(&wait.next()), in_block(genesis()));
    assert_eq!(
        answer(
            &mut wait,
            &session,
            200,
            "block-transaction.enforced.answer.json"
        ),
        json!({ "next": "final", "block": genesis() })
    );
}

#[test]
fn a_network_that_does_not_enforce_finality_ends_the_wait_and_never_reads_final() {
    let session = session();
    let mut wait = FinalityWait::in_block_of(GENESIS_TX, &genesis().to_string()).unwrap();
    assert_eq!(
        answer(&mut wait, &session, 200, "block-transaction.answer.json"),
        json!({ "next": "stop", "reason": "notEnforced" })
    );
    // Once stopped it stays stopped, and a status that has the member changes nothing.
    assert!(wait.request(&session).is_err());
    assert_eq!(
        json_of(&wait.next()),
        json!({ "next": "stop", "reason": "notEnforced" })
    );

    // A pending transaction on a status without the height: the same.
    let mut wait = FinalityWait::in_block_of(TX, &tip().to_string()).unwrap();
    answer(
        &mut wait,
        &session,
        200,
        "block-transaction.pending.answer.json",
    );
    assert_eq!(
        answer(&mut wait, &session, 200, "network-status.answer.json"),
        json!({ "next": "stop", "reason": "notEnforced" })
    );
}

#[test]
fn a_rate_limit_that_names_a_wait_is_handed_to_the_host_and_ends_nothing() {
    let session = session();
    let mut wait = FinalityWait::new(TX).unwrap();
    // The node named the wait in the answer.
    wait.request(&session).unwrap();
    let next = json_of(
        &wait
            .feed(429, "", fixture("rate-limited.answer.json").as_bytes())
            .unwrap(),
    );
    assert_eq!(next["next"], "ask");
    assert_eq!(next["want"], "pool");
    assert_eq!(next["retryAfterSeconds"], 60);
    // Or in the Retry-After header.
    wait.request(&session).unwrap();
    let next = json_of(
        &wait
            .feed(
                429,
                r#"[["Retry-After","7"]]"#,
                fixture("error-rate-limited-no-wait.answer.json").as_bytes(),
            )
            .unwrap(),
    );
    assert_eq!(next["want"], "pool");
    assert_eq!(next["retryAfterSeconds"], 7);
    // One that named none asks the same again, with nothing to wait for named.
    wait.request(&session).unwrap();
    let next = json_of(
        &wait
            .feed(
                429,
                "",
                fixture("error-rate-limited-no-wait.answer.json").as_bytes(),
            )
            .unwrap(),
    );
    assert_eq!(next, ask("pool"));
    // A node that is syncing, or unavailable, is asked the same again.
    assert_eq!(
        answer(&mut wait, &session, 503, "error-node-syncing.answer.json"),
        ask("pool")
    );
    assert_eq!(
        answer(&mut wait, &session, 503, "error-unavailable.answer.json"),
        ask("pool")
    );
}

#[test]
fn an_error_that_repeating_does_not_mend_ends_the_wait_with_its_code() {
    let session = session();
    let mut wait = FinalityWait::new(TX).unwrap();
    let next = answer(&mut wait, &session, 501, "error-not-supported.answer.json");
    assert_eq!(next["next"], "stop");
    assert_eq!(next["reason"], "failed");
    assert_eq!(next["error"]["code"], "Node");
    assert_eq!(next["error"]["details"]["status"], 501);
    assert_eq!(json_of(&wait.next()), next);
    assert!(wait.request(&session).is_err());

    // An answer of another transaction is not believed.
    let mut wait = FinalityWait::new(TX).unwrap();
    wait.request(&session).unwrap();
    let next = json_of(
        &wait
            .feed(200, "", fixture("block-transaction.answer.json").as_bytes())
            .unwrap(),
    );
    assert_eq!(next["reason"], "failed");
    assert_eq!(next["error"]["code"], "BadResponse");
}

#[test]
fn a_block_that_is_gone_sends_the_wait_back_to_the_pool() {
    let session = session();
    let mut wait = FinalityWait::in_block_of(TX, &tip().to_string()).unwrap();
    assert_eq!(
        answer(
            &mut wait,
            &session,
            200,
            "block-transaction.pending.answer.json"
        ),
        ask("status")
    );
    // The finalized height reaches the block: the transaction is read again, and the block is gone.
    assert_eq!(
        answer(
            &mut wait,
            &session,
            200,
            "network-status.enforced-two.answer.json"
        ),
        in_block(tip())
    );
    assert_eq!(
        answer(
            &mut wait,
            &session,
            404,
            "error-block-not-found.answer.json"
        ),
        ask("pool")
    );
    assert_eq!(json_of(&wait.progress())["block"], Value::Null);
}

#[test]
fn a_finalized_notice_of_the_event_stream_makes_the_wait_read_again_and_the_stall_is_only_shown() {
    let session = session();
    let mut wait = FinalityWait::in_block_of(TX, &tip().to_string()).unwrap();
    answer(
        &mut wait,
        &session,
        200,
        "block-transaction.pending.answer.json",
    );
    assert_eq!(json_of(&wait.next()), ask("status"));
    // The data of a block.finalized event of the indexer's stream.
    let below = json!({
        "network_identifier": { "blockchain": "iceroot", "network": "iceroot-devnet" },
        "block_identifier": genesis(),
    });
    assert_eq!(
        json_of(&wait.finalized_block(&below.to_string()).unwrap()),
        ask("status")
    );
    assert_eq!(json_of(&wait.progress())["finalizedHeight"], 1);
    let at = json!({
        "network_identifier": { "blockchain": "iceroot", "network": "iceroot-devnet" },
        "block_identifier": tip(),
    });
    assert_eq!(
        json_of(&wait.finalized_block(&at.to_string()).unwrap()),
        in_block(tip())
    );
    assert_eq!(json_of(&wait.progress())["finalizedHeight"], 2);
    assert_eq!(fails(wait.finalized_block("{}")).code(), "InvalidArgument");

    // The stall level is the chain's own state: kept for display, it ends nothing.
    assert_eq!(json_of(&wait.progress())["stall"], Value::Null);
    wait.stall(&fixture("finality-stall.paused.answer.json"))
        .unwrap();
    let stall = json_of(&wait.progress())["stall"].clone();
    assert_eq!(stall["enforced"], true);
    assert_eq!(stall["level"], "paused");
    assert!(stall["roundsSinceProgress"].is_u64());
    assert_eq!(json_of(&wait.next()), in_block(tip()));
    wait.stall(&fixture("finality-stall.not-enforced.answer.json"))
        .unwrap();
    assert_eq!(
        json_of(&wait.progress())["stall"],
        json!({ "enforced": false })
    );
    assert_eq!(fails(wait.stall("{}")).code(), "InvalidArgument");
}

#[test]
fn the_handle_refuses_what_it_was_not_asked_for() {
    let session = session();
    // No request is outstanding: an answer has nothing to be read as.
    let mut wait = FinalityWait::new(TX).unwrap();
    let error = fails(wait.feed(200, "", b"{}"));
    assert_eq!(error.code(), "InvalidArgument");
    assert!(error.message().contains("outstanding"));
    // An answer is read once: a second feed after one answer has no request either.
    wait.request(&session).unwrap();
    wait.feed(
        200,
        "",
        fixture("mempool-transaction.answer.json").as_bytes(),
    )
    .unwrap();
    assert_eq!(fails(wait.feed(200, "", b"{}")).code(), "InvalidArgument");
    // The headers are pairs of text.
    wait.request(&session).unwrap();
    assert_eq!(fails(wait.feed(200, "{}", b"{}")).code(), "InvalidArgument");
    // The request is still outstanding after a refused feed, and can be answered.
    assert!(
        wait.feed(
            200,
            "",
            fixture("mempool-transaction.answer.json").as_bytes()
        )
        .is_ok()
    );
    // A transaction is 64 hexadecimal digits; a block is an index and a hash and nothing else.
    assert_eq!(fails(FinalityWait::new("abc")).code(), "InvalidArgument");
    for block in [
        r#"{"index":2}"#,
        r#"{"hash":"a6e1edb0c522f458fa609ad9d1c8afbc3690da80b37ff91f383bbfbf6d48ccbe"}"#,
        r#"{"index":2,"hash":"zz"}"#,
        r#"{"index":2,"hash":"a6e1edb0c522f458fa609ad9d1c8afbc3690da80b37ff91f383bbfbf6d48ccbe","x":1}"#,
        "[]",
    ] {
        assert_eq!(
            fails(FinalityWait::in_block_of(TX, block)).code(),
            "InvalidArgument",
            "{block}"
        );
    }
    // An unchecked relay cannot be asked: the wait holds no relay of its own.
    let unchecked = Session::new(&pinned(), "iceroot-devnet").unwrap();
    let mut wait = FinalityWait::new(TX).unwrap();
    assert_eq!(fails(wait.request(&unchecked)).code(), "RelayNotChecked");
}

#[test]
fn a_wait_negotiates_the_indexer_and_relay_separately() {
    let relay = session();
    let index = indexer();
    let search = value("sealed-v1/search.sealed.json");
    let tx = search["transactions"][0]["transaction"]["transaction_identifier"]["hash"]
        .as_str()
        .unwrap();
    let mut wait = FinalityWait::new(tx).unwrap();
    assert_eq!(
        answer(
            &mut wait,
            &relay,
            404,
            "error-transaction-not-found.answer.json"
        ),
        ask("locate")
    );
    let request = json_of(&wait.request_locate(&index).unwrap());
    assert!(
        json_of(request["body"].as_str().unwrap())
            .get("history_version")
            .is_none()
    );
    let feed = |wait: &mut FinalityWait, status, name| {
        json_of(&wait.feed(status, "", fixture(name).as_bytes()).unwrap())
    };
    assert_eq!(
        feed(
            &mut wait,
            400,
            "sealed-v1/error-search-history-version-required.json"
        ),
        ask("locate")
    );
    assert_eq!(
        json_of(&wait.request_locate(&index).unwrap())["target"],
        "/network/options"
    );
    assert_eq!(
        feed(&mut wait, 200, "sealed-v1/options.history.indexer.json"),
        ask("locate")
    );
    let request = json_of(&wait.request_locate(&index).unwrap());
    assert_eq!(
        json_of(request["body"].as_str().unwrap())["history_version"],
        1
    );
    let block = search["block_identifier"].clone();
    let ask_block = in_block(block.clone());
    assert_eq!(
        feed(&mut wait, 200, "sealed-v1/search.sealed.json"),
        ask_block
    );
    assert!(
        body_of(&mut wait, &relay)
            .1
            .get("history_version")
            .is_none()
    );

    // The individual block read in the same index snapshot covers a different transaction.
    let row = value("sealed-v1/block-transaction.sealed-unknown-size.json");
    let tx = row["transaction"]["transaction_identifier"]["hash"]
        .as_str()
        .unwrap();
    let mut wait = FinalityWait::in_block_of(tx, &block.to_string()).unwrap();
    assert!(
        body_of(&mut wait, &relay)
            .1
            .get("history_version")
            .is_none()
    );
    assert_eq!(
        feed(
            &mut wait,
            400,
            "sealed-v1/error-history-version-required.json"
        ),
        ask_block
    );
    // The options read is rate limited like any other: its wait reaches the host.
    assert_eq!(body_of(&mut wait, &relay).0, "/network/options");
    let mut limited = ask_block.clone();
    limited["retryAfterSeconds"] = json!(60);
    assert_eq!(feed(&mut wait, 429, "rate-limited.answer.json"), limited);
    wait.request(&relay).unwrap();
    assert_eq!(
        feed(
            &mut wait,
            400,
            "sealed-v1/error-history-version-required.json"
        ),
        ask_block
    );
    assert_eq!(body_of(&mut wait, &relay).0, "/network/options");
    assert_eq!(
        feed(&mut wait, 200, "sealed-v1/options.history.relay.json"),
        ask_block
    );
    let (path, body) = body_of(&mut wait, &relay);
    assert_eq!(path, "/block/transaction");
    assert_eq!(body["history_version"], 1);
    assert_eq!(
        feed(
            &mut wait,
            200,
            "sealed-v1/block-transaction.sealed-unknown-size.json"
        ),
        json!({"next":"final", "block":block})
    );
}

#[test]
fn a_wait_stops_on_unsupported_options_bad_answers_or_a_second_refusal() {
    for (options, last) in [
        ("sealed-v1/options.unconfigured.relay.json", None),
        ("sealed-v1/block.sealed.json", None),
        (
            "sealed-v1/options.history.relay.json",
            Some("sealed-v1/error-history-version-required.json"),
        ),
        (
            "sealed-v1/options.history.relay.json",
            Some("sealed-v1/error-unknown-field.json"),
        ),
    ] {
        let relay = session();
        let mut wait = FinalityWait::in_block_of(TX, &tip().to_string()).unwrap();
        answer(
            &mut wait,
            &relay,
            400,
            "sealed-v1/error-history-version-required.json",
        );
        assert_eq!(body_of(&mut wait, &relay).0, "/network/options");
        let mut result = answer(&mut wait, &relay, 200, options);
        if let Some(file) = last {
            assert_eq!(body_of(&mut wait, &relay).1["history_version"], 1);
            result = answer(&mut wait, &relay, 400, file);
        }
        assert_eq!(result["reason"], "failed");
        if result["error"]["code"] == "Node" {
            assert_eq!(result["error"]["details"]["field"], "history_version");
        } else {
            assert_eq!(result["error"]["code"], "BadResponse");
        }
        assert!(wait.request(&relay).is_err());
    }
}
