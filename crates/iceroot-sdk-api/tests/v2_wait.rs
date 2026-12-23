//! The wait for a transaction to be final, driven the way a host drives it: each answer is read
//! by the decoder of the call the machine asked for, and handed back. The answers are the
//! recorded ones of a network that does not enforce finality and answers written by hand from the
//! specification's tables for one that does. Nothing here sleeps: the machine does not.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::path::PathBuf;

use iceroot_sdk_api::Response;
use iceroot_sdk_api::v2::wait::{Next, Stop, Want, locate_conditions};
use iceroot_sdk_api::v2::{
    Api, BlockIdentifier, ChainPin, Configuration, Error, FinalityStall, Hash32, Status,
    TransactionAnswer, TransactionSearchAnswer, Unchecked, WaitFinal,
};
use serde_json::{Value, json};

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";
const TIP: &str = "a6e1edb0c522f458fa609ad9d1c8afbc3690da80b37ff91f383bbfbf6d48ccbe";
const TX: &str = "ab5de93e311dd1430b1c69616b8b693028ba985dcfaef649f9a8071256f3c378";
const GENESIS_TX: &str = "11d2fd5720628553308b0008d5b4b746246847f1e2426da7161a0a7887ef266c";

fn bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2");
    fs::read(path.join(name)).unwrap()
}

fn hash(text: &str) -> Hash32 {
    Hash32::from_hex(text).unwrap()
}

fn ok(name: &str) -> Response {
    Response::new(200, bytes(name))
}

fn failing(name: &str, status: u16) -> Response {
    Response::new(status, bytes(&format!("error-{name}.answer.json")))
}

fn api() -> Api {
    let pin = ChainPin::new(Some(27668), Some(*hash(GENESIS).as_bytes())).unwrap();
    let relay = Unchecked::new(pin, "iceroot-devnet").unwrap();
    let configuration: Configuration = relay
        .configuration()
        .decode(&ok("network-configuration.answer.json"))
        .unwrap();
    relay.accept(&configuration).unwrap()
}

fn tip() -> BlockIdentifier {
    BlockIdentifier {
        index: 2,
        hash: hash(TIP),
    }
}

fn genesis() -> BlockIdentifier {
    BlockIdentifier {
        index: 1,
        hash: hash(GENESIS),
    }
}

/// The host's side of one step: build the call the machine asked for, read what the relay said.
struct Host {
    api: Api,
}

impl Host {
    fn pool(&self, wait: &mut WaitFinal, response: &Response) -> Next {
        let answer = self.api.mempool_transaction(wait.transaction(), false);
        wait.pool(&answer.decode(response))
    }

    fn in_block(&self, wait: &mut WaitFinal, block: BlockIdentifier, response: &Response) -> Next {
        let answer = self.api.block_transaction(block, wait.transaction(), false);
        wait.in_block(&answer.decode(response))
    }

    fn status(&self, wait: &mut WaitFinal, response: &Response) -> Next {
        wait.status(&self.api.status().decode(response))
    }
}

/// What the index answers for the transaction `TX` of block 2, with the transaction view of the
/// same transaction in its block.
fn found() -> TransactionSearchAnswer {
    let transaction: Value =
        serde_json::from_slice(&bytes("block-transaction.pending.answer.json")).unwrap();
    serde_json::from_value(json!({
        "block_identifier": { "index": 2, "hash": TIP },
        "timestamp": 1_767_225_608_000_u64,
        "transactions": [{
            "block_identifier": { "index": 2, "hash": TIP },
            "transaction": transaction["transaction"],
        }],
        "total_count": 1,
    }))
    .unwrap()
}

fn empty_search() -> TransactionSearchAnswer {
    serde_json::from_value(json!({
        "block_identifier": { "index": 2, "hash": TIP },
        "timestamp": 1_767_225_608_000_u64,
        "transactions": [],
        "total_count": 0,
    }))
    .unwrap()
}

#[test]
fn a_transaction_in_the_pool_is_waited_for_and_then_found_in_a_block_until_it_is_final() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::new(hash(TX));
    assert_eq!(wait.next(), Next::Ask(Want::Pool));

    // In the pool: not in a block yet, nothing else to ask.
    assert_eq!(
        host.pool(&mut wait, &ok("mempool-transaction.answer.json")),
        Next::Ask(Want::Pool)
    );
    // The pool no longer has it: look for its block.
    assert_eq!(
        host.pool(&mut wait, &failing("transaction-not-found", 404)),
        Next::Ask(Want::Locate)
    );
    // The index has not got to it: back to the pool (it may be in between).
    assert_eq!(wait.located(&Ok(empty_search())), Next::Ask(Want::Pool));
    assert_eq!(
        host.pool(&mut wait, &failing("transaction-not-found", 404)),
        Next::Ask(Want::Locate)
    );
    // Found in block 2.
    assert_eq!(wait.located(&Ok(found())), Next::Ask(Want::InBlock(tip())));
    assert_eq!(wait.progress().block, Some(tip()));
    // Read in its block: not final. The machine asks for the finalized height.
    assert_eq!(
        host.in_block(
            &mut wait,
            tip(),
            &ok("block-transaction.pending.answer.json")
        ),
        Next::Ask(Want::Status)
    );
    // The finalized height is 1, below block 2: ask again later, and nothing says final.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced.answer.json")),
        Next::Ask(Want::Status)
    );
    assert_eq!(wait.progress().finalized_height, Some(1));
    // It reaches 2: read the transaction again, and the block says it is final.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced-two.answer.json")),
        Next::Ask(Want::InBlock(tip()))
    );
    assert_eq!(
        host.in_block(
            &mut wait,
            tip(),
            &ok("block-transaction.pending-final.answer.json")
        ),
        Next::Final { block: tip() }
    );
    // Final stays final: later answers change nothing.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced.answer.json")),
        Next::Final { block: tip() }
    );
    assert_eq!(
        host.pool(&mut wait, &failing("transaction-not-found", 404)),
        Next::Final { block: tip() }
    );
}

#[test]
fn a_transaction_below_the_finalized_height_is_final_at_the_first_reading() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::in_block_of(hash(GENESIS_TX), genesis());
    assert_eq!(wait.next(), Next::Ask(Want::InBlock(genesis())));
    assert_eq!(
        host.in_block(
            &mut wait,
            genesis(),
            &ok("block-transaction.enforced.answer.json")
        ),
        Next::Final { block: genesis() }
    );
}

#[test]
fn only_the_transactions_own_member_makes_it_final() {
    let host = Host { api: api() };
    // The finalized height has passed the block, but the block says not final (the machine reads
    // again and asks for the height again): it is not final until the reading says so.
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    host.in_block(
        &mut wait,
        tip(),
        &ok("block-transaction.pending.answer.json"),
    );
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced-two.answer.json")),
        Next::Ask(Want::InBlock(tip()))
    );
    assert_eq!(
        host.in_block(
            &mut wait,
            tip(),
            &ok("block-transaction.pending.answer.json")
        ),
        Next::Ask(Want::Status)
    );
    assert!(!matches!(wait.next(), Next::Final { .. }));
}

#[test]
fn a_network_without_finality_is_never_waited_on_and_never_called_final() {
    let host = Host { api: api() };
    // The recorded answer of a network that does not enforce finality has no member.
    let mut wait = WaitFinal::in_block_of(hash(GENESIS_TX), genesis());
    assert_eq!(
        host.in_block(&mut wait, genesis(), &ok("block-transaction.answer.json")),
        Next::Stop(Stop::NotEnforced)
    );
    // Once stopped it stays stopped.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced.answer.json")),
        Next::Stop(Stop::NotEnforced)
    );

    // A pending transaction on a status without the member: the same.
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    host.in_block(
        &mut wait,
        tip(),
        &ok("block-transaction.pending.answer.json"),
    );
    assert_eq!(
        host.status(&mut wait, &ok("network-status.answer.json")),
        Next::Stop(Stop::NotEnforced)
    );
}

#[test]
fn a_block_that_is_gone_sends_the_wait_back_to_the_pool() {
    let host = Host { api: api() };
    for gone in [
        failing("block-not-found", 404),
        failing("transaction-not-found", 404),
    ] {
        let mut wait = WaitFinal::in_block_of(hash(TX), tip());
        host.in_block(
            &mut wait,
            tip(),
            &ok("block-transaction.pending.answer.json"),
        );
        // The tip fell below the block while it waited: read the transaction again.
        assert_eq!(
            host.status(&mut wait, &ok("network-status.enforced.answer.json")),
            Next::Ask(Want::Status)
        );
        let lower = serde_json::from_slice::<Status>(&bytes("network-status.enforced.answer.json"));
        let mut lower = lower.unwrap();
        lower.current_block_identifier = genesis();
        lower.sync_status.current_index = 1;
        assert_eq!(wait.status(&Ok(lower)), Next::Ask(Want::InBlock(tip())));
        assert_eq!(
            host.in_block(&mut wait, tip(), &gone),
            Next::Ask(Want::Pool)
        );
        assert_eq!(wait.progress().block, None);
    }
}

#[test]
fn an_error_that_repeating_does_not_mend_ends_the_wait_and_one_that_may_does_not() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::new(hash(TX));
    // Rate limited, syncing, unavailable: ask the same again.
    for transient in [
        failing("rate-limited-no-wait", 429),
        failing("node-syncing", 503),
        failing("unavailable", 503),
    ] {
        assert_eq!(host.pool(&mut wait, &transient), Next::Ask(Want::Pool));
    }
    // A route the process does not serve is no state of the wait.
    let next = host.pool(&mut wait, &failing("not-supported", 501));
    assert!(matches!(next, Next::Stop(Stop::Failed(Error::Node(_)))));
    assert_eq!(wait.next(), next);

    // An answer of another transaction is not believed.
    let mut wait = WaitFinal::new(hash(TX));
    let other: TransactionAnswer =
        serde_json::from_slice(&bytes("block-transaction.answer.json")).unwrap();
    assert!(matches!(
        wait.pool(&Ok(other)),
        Next::Stop(Stop::Failed(Error::BadResponse { .. }))
    ));

    // An answer of the wrong shape (a block where a transaction was asked for) ends the wait.
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    let wrong = host
        .api
        .block_transaction(tip(), hash(TX), false)
        .decode(&Response::new(200, bytes("block-two.answer.json")));
    assert!(wrong.is_err());
    assert!(matches!(wait.in_block(&wrong), Next::Stop(Stop::Failed(_))));
}

#[test]
fn an_answer_that_was_not_asked_for_changes_nothing() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::new(hash(TX));
    // Asked for the pool; a block reading, a search and a height of no use do not move it.
    assert_eq!(
        host.in_block(
            &mut wait,
            tip(),
            &ok("block-transaction.pending-final.answer.json")
        ),
        Next::Ask(Want::Pool)
    );
    assert_eq!(wait.located(&Ok(found())), Next::Ask(Want::Pool));
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced-two.answer.json")),
        Next::Ask(Want::Pool)
    );
    // The height is remembered for the display and for nothing else.
    assert_eq!(wait.progress().finalized_height, Some(2));
}

#[test]
fn a_finalized_notice_of_an_event_stream_prompts_the_next_reading() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    host.in_block(
        &mut wait,
        tip(),
        &ok("block-transaction.pending.answer.json"),
    );
    // A notice for a block below ours: keep waiting.
    assert_eq!(wait.finalized_block(&genesis()), Next::Ask(Want::Status));
    // A notice at our block: read the transaction.
    assert_eq!(
        wait.finalized_block(&tip()),
        Next::Ask(Want::InBlock(tip()))
    );
    assert_eq!(wait.progress().finalized_height, Some(2));
}

#[test]
fn a_stall_is_shown_apart_and_does_not_end_the_wait() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    host.in_block(
        &mut wait,
        tip(),
        &ok("block-transaction.pending.answer.json"),
    );
    assert_eq!(wait.progress().stall, None);
    let stalled: FinalityStall =
        serde_json::from_slice(&bytes("finality-stall.stalled.answer.json")).unwrap();
    wait.stall(&Ok(stalled));
    assert!(wait.progress().stall.unwrap().is_stalled());
    assert_eq!(wait.next(), Next::Ask(Want::Status));
    // A failed stall reading changes nothing.
    wait.stall(&Err(Error::BadResponse {
        status: 503,
        detail: "no".into(),
    }));
    assert!(wait.progress().stall.unwrap().is_stalled());
}

#[test]
fn the_search_for_the_block_names_the_transaction_and_nothing_else() {
    let conditions = locate_conditions(hash(TX));
    assert_eq!(conditions.transaction, Some(hash(TX)));
    assert!(conditions.account.is_none() && conditions.min_block.is_none());
    // A search that holds other transactions only does not find ours.
    let mut wait = WaitFinal::new(hash(GENESIS_TX));
    wait.pool(&Err(Error::Node(iceroot_sdk_api::v2::NodeError {
        status: 404,
        code: iceroot_sdk_api::v2::ErrorCode::TransactionNotFound,
        retriable: true,
        refusal: None,
        field: None,
        current_round: None,
        served_by: None,
    })));
    assert_eq!(wait.next(), Next::Ask(Want::Locate));
    assert_eq!(wait.located(&Ok(found())), Next::Ask(Want::Pool));
}

#[test]
fn the_loop_of_the_guide_runs_to_the_end_on_a_relay_that_has_the_block() {
    // The loop the crate's README shows, against a relay that answers from a script (the
    // recorded order of a wait: pending, the height one short, the height at the block, final).
    let api = api();
    let id = hash(TX);
    let mut blocks = vec![
        "block-transaction.pending-final.answer.json",
        "block-transaction.pending.answer.json",
    ];
    let mut heights = vec![
        "network-status.enforced-two.answer.json",
        "network-status.enforced.answer.json",
    ];
    let mut asked = Vec::new();
    let mut wait = WaitFinal::in_block_of(id, tip());
    let block = loop {
        match wait.next() {
            Next::Ask(Want::InBlock(block)) => {
                let call = api.block_transaction(block, id, false);
                asked.push(call.request().path().to_owned());
                wait.in_block(&call.decode(&ok(blocks.pop().unwrap())));
            }
            Next::Ask(Want::Status) => {
                let call = api.status();
                asked.push(call.request().path().to_owned());
                wait.status(&call.decode(&ok(heights.pop().unwrap())));
            }
            Next::Final { block } => break block,
            other => panic!("{other:?}"),
        }
        assert!(asked.len() < 20);
    };
    assert_eq!(block, tip());
    assert_eq!(
        asked,
        [
            "/block/transaction",
            "/network/status",
            "/network/status",
            "/block/transaction"
        ]
    );
}

#[test]
fn a_finalized_height_that_does_not_move_keeps_the_wait_asking_for_the_status() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    host.in_block(
        &mut wait,
        tip(),
        &ok("block-transaction.pending.answer.json"),
    );
    // The same finalized height (1, below the block at 2) again and again: the machine has no
    // clock and no deadline, so it asks again each time and neither ends nor calls the
    // transaction final.
    for _ in 0..50 {
        assert_eq!(
            host.status(&mut wait, &ok("network-status.enforced.answer.json")),
            Next::Ask(Want::Status)
        );
        assert_eq!(wait.progress().finalized_height, Some(1));
        assert_eq!(wait.progress().block, Some(tip()));
    }
    // The chain's stall answer is shown apart and changes nothing in what is asked.
    let stalled: FinalityStall =
        serde_json::from_slice(&bytes("finality-stall.stalled.answer.json")).unwrap();
    wait.stall(&Ok(stalled));
    assert!(wait.progress().stall.unwrap().is_stalled());
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced.answer.json")),
        Next::Ask(Want::Status)
    );
    assert_eq!(wait.next(), Next::Ask(Want::Status));
    // When the height does move to the block, the transaction is read again.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced-two.answer.json")),
        Next::Ask(Want::InBlock(tip()))
    );
}

#[test]
fn a_replaced_block_is_noticed_when_the_finalized_height_reaches_it_not_before() {
    let host = Host { api: api() };
    let mut wait = WaitFinal::in_block_of(hash(TX), tip());
    host.in_block(
        &mut wait,
        tip(),
        &ok("block-transaction.pending.answer.json"),
    );
    // The tip is at the block's height (the block may already be replaced by a branch of the same
    // height): nothing in a status answer says so, the machine keeps the block it knew.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced.answer.json")),
        Next::Ask(Want::Status)
    );
    assert_eq!(wait.progress().block, Some(tip()));
    // Once the finalized height reaches the block, the reading finds the block gone and the wait
    // goes back to look for the transaction.
    assert_eq!(
        host.status(&mut wait, &ok("network-status.enforced-two.answer.json")),
        Next::Ask(Want::InBlock(tip()))
    );
    assert_eq!(
        host.in_block(&mut wait, tip(), &failing("block-not-found", 404)),
        Next::Ask(Want::Pool)
    );
    assert_eq!(wait.progress().block, None);
}

#[test]
fn only_the_sealed_rows_own_finality_can_end_a_wait_as_final() {
    let api = api();
    api.options()
        .decode(&ok("sealed-v1/options.history.indexer.json"))
        .unwrap();
    let page: TransactionSearchAnswer =
        serde_json::from_slice(&bytes("sealed-v1/search.mixed.json")).unwrap();
    let row = &page.transactions[2];
    let block = row.block_identifier;
    let tx = row.transaction.transaction_identifier.hash;
    let mut wait = WaitFinal::new(tx);
    wait.pool(
        &api.mempool_transaction(tx, false)
            .decode(&failing("transaction-not-found", 404)),
    );
    assert_eq!(wait.located(&Ok(page)), Next::Ask(Want::InBlock(block)));
    let call = api.block_transaction(block, tx, true);
    let body: Value = serde_json::from_str(call.request().body().unwrap()).unwrap();
    assert_eq!(body["history_version"], 1);
    assert_eq!(body["include_raw"], true);
    let file = "sealed-v1/block-transaction.sealed-unknown-size.json";
    let mut pending: Value = serde_json::from_slice(&bytes(file)).unwrap();
    pending["transaction"]["metadata"]["finalized"] = json!(false);
    assert_eq!(
        wait.in_block(&call.decode(&Response::new(200, pending.to_string()))),
        Next::Ask(Want::Status)
    );
    assert_eq!(
        wait.finalized_block(&block),
        Next::Ask(Want::InBlock(block))
    );
    assert_eq!(
        wait.in_block(&call.decode(&ok(file))),
        Next::Final { block }
    );

    let sealed = "sealed-v1/block-transaction.sealed.json";
    let relay_view: TransactionAnswer = serde_json::from_slice(&bytes(sealed)).unwrap();
    let tx = relay_view.transaction.transaction_identifier.hash;
    let relay_block = serde_json::from_slice::<iceroot_sdk_api::v2::BlockAnswer>(&bytes(
        "sealed-v1/block.sealed.json",
    ))
    .unwrap()
    .block
    .block_identifier;
    let mut wait = WaitFinal::in_block_of(tx, relay_block);
    let call = api.block_transaction(relay_block, tx, true);
    assert_eq!(
        wait.in_block(&call.decode(&ok(sealed))),
        Next::Stop(Stop::NotEnforced)
    );
}

#[test]
fn a_malformed_sealed_row_or_a_terminal_refusal_fails_the_wait() {
    let api = api();
    let file = "sealed-v1/block-transaction.sealed-unknown-size.json";
    let row: TransactionAnswer = serde_json::from_slice(&bytes(file)).unwrap();
    let tx = row.transaction.transaction_identifier.hash;
    let block =
        serde_json::from_slice::<TransactionSearchAnswer>(&bytes("sealed-v1/search.mixed.json"))
            .unwrap()
            .block_identifier;
    let call = api.block_transaction(block, tx, true);
    for key in ["unsigned", "witness_digest", "witness_status"] {
        let mut malformed: Value = serde_json::from_slice(&bytes(file)).unwrap();
        malformed["transaction"]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        let mut wait = WaitFinal::in_block_of(tx, block);
        let result = call.decode(&Response::new(200, malformed.to_string()));
        assert!(matches!(
            wait.in_block(&result),
            Next::Stop(Stop::Failed(Error::BadResponse { .. }))
        ));
    }
    for name in [
        "sealed-v1/error-unknown-field.json",
        "sealed-v1/error-history-version-required.json",
    ] {
        let mut wait = WaitFinal::in_block_of(tx, block);
        let result = call.decode(&Response::new(400, bytes(name)));
        assert!(matches!(
            wait.in_block(&result),
            Next::Stop(Stop::Failed(Error::Node(_)))
        ));
        assert!(matches!(
            wait.in_block(&call.decode(&ok(file))),
            Next::Stop(Stop::Failed(_))
        ));
    }
    // A conflicting body on HTTP 400 is a bad response and cannot turn into a transient error.
    for name in [
        "error-block-not-found.answer.json",
        "error-rate-limited-no-wait.answer.json",
        "error-unavailable.answer.json",
    ] {
        let mut wait = WaitFinal::in_block_of(tx, block);
        let result = call.decode(&Response::new(400, bytes(name)));
        assert!(matches!(
            wait.in_block(&result),
            Next::Stop(Stop::Failed(Error::BadResponse { status: 400, .. }))
        ));
        assert!(matches!(
            wait.in_block(&call.decode(&ok(file))),
            Next::Stop(Stop::Failed(_))
        ));
    }
}

#[test]
fn a_status_mismatch_in_an_error_answer_stops_the_wait() {
    let api = api();
    let tx = hash(TX);
    let block = tip();
    let call = api.block_transaction(block, tx, false);

    for (status, fixture) in [
        (403, "error-unavailable.answer.json"),
        (405, "error-unavailable.answer.json"),
        (422, "error-unavailable.answer.json"),
        (500, "error-unavailable.answer.json"),
        (403, "error-rate-limited-no-wait.answer.json"),
        (500, "error-rate-limited-no-wait.answer.json"),
        (503, "error-invalid-request.answer.json"),
    ] {
        let mut wait = WaitFinal::in_block_of(tx, block);
        let result = call.decode(&Response::new(status, bytes(fixture)));
        assert!(
            matches!(
                wait.in_block(&result),
                Next::Stop(Stop::Failed(Error::BadResponse { status: got, .. })) if got == status
            ),
            "HTTP {status} with {fixture}: {result:?}"
        );
    }

    // Unlisted code claiming `retriable: true` on 403 is not retried.
    let unlisted =
        serde_json::json!({ "code": 7777, "message": "something_new", "retriable": true })
            .to_string();
    let mut wait = WaitFinal::in_block_of(tx, block);
    let result = call.decode(&Response::new(403, unlisted));
    assert!(matches!(
        wait.in_block(&result),
        Next::Stop(Stop::Failed(Error::Node(node))) if !node.retriable
    ));

    // A web server in front of the node answers for it while it restarts: ask the same again, in
    // every phase of the wait. Its other pages say nothing of the kind.
    let page = b"<html><h1>Bad Gateway</h1></html>".to_vec();
    for status in [502, 503, 504] {
        for body in [page.clone(), Vec::new(), br#"{"error":"timeout"}"#.to_vec()] {
            let away = Response::new(status, body);
            let mut wait = WaitFinal::in_block_of(tx, block);
            assert_eq!(
                wait.in_block(&call.decode(&away)),
                Next::Ask(Want::InBlock(block))
            );
            let mut wait = WaitFinal::new(tx);
            let pooled = api.mempool_transaction(tx, false).decode(&away);
            assert_eq!(wait.pool(&pooled), Next::Ask(Want::Pool));
            let missing = Response::new(404, bytes("error-transaction-not-found.answer.json"));
            let missing = api.mempool_transaction(tx, false).decode(&missing);
            assert_eq!(wait.pool(&missing), Next::Ask(Want::Locate));
            let failed = Err(call.decode(&away).unwrap_err());
            assert_eq!(wait.located(&failed), Next::Ask(Want::Locate));
        }
    }
    for status in [400, 403, 404, 500, 501] {
        let mut wait = WaitFinal::in_block_of(tx, block);
        let result = call.decode(&Response::new(status, page.clone()));
        assert!(
            matches!(wait.in_block(&result), Next::Stop(Stop::Failed(_))),
            "HTTP {status}"
        );
    }

    // Matching 503 unavailable and non-JSON 429 still retry.
    let mut wait = WaitFinal::in_block_of(tx, block);
    let transient = call.decode(&Response::new(503, bytes("error-unavailable.answer.json")));
    assert_eq!(wait.in_block(&transient), Next::Ask(Want::InBlock(block)));
    let limited = call.decode(&Response::new(429, b"too many requests".to_vec()));
    assert_eq!(wait.in_block(&limited), Next::Ask(Want::InBlock(block)));
}

#[test]
fn wait_final_keeps_polling_when_status_reports_upgrade_required() {
    let api = api();
    let tx = hash(TX);
    let block = tip();
    let mut wait = WaitFinal::in_block_of(tx, block);
    let unfinal = api
        .block_transaction(block, tx, false)
        .decode(&ok("block-transaction.pending.answer.json"));
    assert_eq!(wait.in_block(&unfinal), Next::Ask(Want::Status));

    let mut held: serde_json::Value =
        serde_json::from_slice(&bytes("network-status.enforced.answer.json")).unwrap();
    held["sync_status"]["stage"] = serde_json::json!("upgrade_required");
    held["sync_status"]["synced"] = serde_json::json!(false);
    held["metadata"]["unknown_activation"] = serde_json::json!({
        "height": 3,
        "protocol_version": 2,
        "seats": 3,
        "of": 4,
        "quorum": 3,
        "upgrade_required": true
    });
    let status = api.status().decode(&Response::new(200, held.to_string()));
    assert_eq!(wait.status(&status), Next::Ask(Want::Status));
}
