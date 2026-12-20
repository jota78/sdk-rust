//! Answers the node and the indexer give by their own code and specification, which the readers
//! must accept. Each test edits a fixture of this crate in memory (plain words and numbers, and
//! addresses that are already in the fixtures).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::path::PathBuf;

use iceroot_sdk_api::Response;
use iceroot_sdk_api::v2::wait::Next;
use iceroot_sdk_api::v2::{
    Api, BlockIdentifier, ChainPin, Hash32, Indexer, IndexerUnchecked, Paging, ReceivedKind,
    ReceivedQuery, SyncStage, Unchecked, ValidatorId, WaitFinal,
};
use serde_json::{Value, json};

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";
const ALICE: &str = "tice1wehryftvx7hd6wgmx846x6u562f4gq6lzeupy0uxvnasz0rnkujqg27fry";
const BOB: &str = "tice1clkfm76tejny4mk93mwzu7pstkxtc90j6tcnsv0cwkz9tu9kn7nqz9jaye";
const TIP: &str = "a6e1edb0c522f458fa609ad9d1c8afbc3690da80b37ff91f383bbfbf6d48ccbe";
const POOL_TX: &str = "ab5de93e311dd1430b1c69616b8b693028ba985dcfaef649f9a8071256f3c378";

fn bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2");
    fs::read(path.join(name)).unwrap()
}

fn answer(name: &str) -> Response {
    Response::new(200, bytes(name))
}

fn edited(fixture: &str, edit: impl FnOnce(&mut Value)) -> Response {
    let mut document: Value = serde_json::from_slice(&bytes(fixture)).unwrap();
    edit(&mut document);
    Response::new(200, document.to_string())
}

fn pin() -> ChainPin {
    ChainPin::new(
        Some(27668),
        Some(*Hash32::from_hex(GENESIS).unwrap().as_bytes()),
    )
    .unwrap()
}

fn api() -> Api {
    let relay = Unchecked::new(pin(), "iceroot-devnet").unwrap();
    let configuration = relay
        .configuration()
        .decode(&answer("network-configuration.answer.json"))
        .unwrap();
    relay.accept(&configuration).unwrap()
}

fn indexer() -> Indexer {
    let unchecked = IndexerUnchecked::new(pin(), "iceroot-devnet").unwrap();
    let configuration = unchecked
        .configuration()
        .decode(&answer("network-configuration.answer.json"))
        .unwrap();
    let status = unchecked
        .status()
        .decode(&answer("indexer-status.answer.json"))
        .unwrap();
    unchecked.accept(&status, &configuration).unwrap()
}

/// This crate's received fixture with the two block-level rows removed and the word `transfer`
/// of one row replaced by `kind`. The rows of the asset group are of scope "transaction" and name
/// a sender (`indexer.md`, section 3), as the transfer row does.
fn received_with(kind: &str) -> Response {
    edited("indexer-account-received.kinds.answer.json", |d| {
        let rows = d["rows"].as_array_mut().unwrap();
        rows.remove(0);
        rows.remove(0);
        rows[0]["kind"] = json!(kind);
        d["total_count"] = json!(2);
    })
}

#[test]
fn the_default_received_listing_reads_the_rows_of_the_asset_group() {
    let indexer = indexer();
    for kind in [
        "transfer",
        "asset_create",
        "time_lock_claim",
        "htlc_claim",
        "htlc_refund",
        "swap",
    ] {
        let read = indexer
            .account_received(ALICE, &ReceivedQuery::default(), Paging::first())
            .unwrap()
            .decode(&received_with(kind))
            .unwrap_or_else(|error| panic!("a {kind} row: {error}"));
        assert_eq!(read.rows[0].kind, ReceivedKind::from(kind.to_owned()));
    }
    // The kinds can be asked for by name; a kind the release does not know cannot.
    let by_name = ReceivedQuery {
        kinds: vec![ReceivedKind::TimeLockClaim, ReceivedKind::Swap],
        ..ReceivedQuery::default()
    };
    assert!(
        indexer
            .account_received(ALICE, &by_name, Paging::first())
            .is_ok()
    );
    let unknown = ReceivedQuery {
        kinds: vec![ReceivedKind::Other("burn".into())],
        ..ReceivedQuery::default()
    };
    assert!(
        indexer
            .account_received(ALICE, &unknown, Paging::first())
            .is_err()
    );
}

#[test]
fn a_row_of_the_asset_group_still_needs_its_sender() {
    let response = edited("indexer-account-received.kinds.answer.json", |d| {
        let rows = d["rows"].as_array_mut().unwrap();
        rows.remove(0);
        rows.remove(0);
        rows[0]["kind"] = json!("swap");
        rows[0].as_object_mut().unwrap().remove("sender");
        d["total_count"] = json!(2);
    });
    let call = indexer()
        .account_received(ALICE, &ReceivedQuery::default(), Paging::first())
        .unwrap();
    assert!(call.decode(&response).is_err());
}

/// The node's order (`controllers/validators.rs`): the active validators that hold a rank in the
/// latest snapshot by rank, then every other one by name. `newcomer` became active after the
/// snapshot, so it has no rank yet and sorts by name after `goneaway`.
#[test]
fn a_validator_newer_than_the_snapshot_is_listed_by_name_among_the_others() {
    let list = |newcomer_first: bool| {
        edited("validator-list.answer.json", move |d| {
            let mut gone = d["validators"][0].clone();
            gone["name"] = json!("goneaway");
            gone["address"] = json!(ALICE);
            gone["status"] = json!("resigned_temporary");
            gone["ranking"] =
                json!({ "round": 2, "seated": false, "vote_weight": "0", "voters": 0 });
            gone.as_object_mut().unwrap().remove("attestation");
            let mut new = gone.clone();
            new["name"] = json!("newcomer");
            new["address"] = json!(BOB);
            new["status"] = json!("active");
            let validators = d["validators"].as_array_mut().unwrap();
            if newcomer_first {
                validators.push(new);
                validators.push(gone);
            } else {
                validators.push(gone);
                validators.push(new);
            }
            d["total_count"] = json!(3);
        })
    };
    let call = || api().validator_list(&[], Paging::first(), false);
    assert!(call().decode(&list(false)).is_ok());
    // Before `goneaway` is not the node's order: the two sort by name.
    assert!(call().decode(&list(true)).is_err());
}

/// The node's order of voters (`views.rs`, `page_of_voters`): weight descending, then the bytes of
/// the address. ALICE's bytes are below BOB's (`w` is 14 and `c` is 24 in the Bech32 alphabet),
/// while the text `tice1w…` is above `tice1c…`.
#[test]
fn voters_of_one_weight_are_in_the_order_of_their_address_bytes() {
    let voters = |first: &str, second: &str| {
        let (first, second) = (first.to_owned(), second.to_owned());
        edited("validator-voters.answer.json", move |d| {
            for (index, address) in [first, second].into_iter().enumerate() {
                d["voters"][index]["address"] = json!(address);
                d["voters"][index]["balance"] = json!("1000000000000000000000");
                d["voters"][index]["basis_points"] = json!(500);
                d["voters"][index]["weight"] = json!("50000000000000000000");
            }
        })
    };
    let call = || {
        api()
            .validator_voters(&ValidatorId::Name("exampleval".into()), Paging::first())
            .unwrap()
    };
    assert!(call().decode(&voters(ALICE, BOB)).is_ok());
    assert!(call().decode(&voters(BOB, ALICE)).is_err());
}

/// The status of a relay that holds below an activation its software does not know (`api.md`,
/// `SyncStatus` and 4.2; the node's `controllers/blockchain.rs`): stage `upgrade_required`,
/// `synced: false` and `metadata.unknown_activation`.
fn held_status() -> Response {
    edited("network-status.enforced.answer.json", |d| {
        d["sync_status"]["stage"] = json!("upgrade_required");
        d["sync_status"]["synced"] = json!(false);
        d["metadata"]["unknown_activation"] = json!({
            "height": 500, "protocol_version": 2, "seats": 1, "of": 1, "quorum": 1,
            "upgrade_required": true
        });
    })
}

#[test]
fn the_status_of_a_relay_that_holds_for_an_unknown_activation_is_read() {
    let status = api().status().decode(&held_status()).unwrap();
    assert_eq!(status.sync_status.stage, SyncStage::UpgradeRequired);
    assert!(!status.sync_status.synced);
    // A stage a later release adds is read too.
    let later = edited("network-status.enforced.answer.json", |d| {
        d["sync_status"]["stage"] = json!("pruning");
    });
    assert_eq!(
        api().status().decode(&later).unwrap().sync_status.stage,
        SyncStage::Other
    );
}

/// A wait for finality that asks a relay that holds: the transaction is in block 2 and not final
/// yet, so the machine asks for the status, and it keeps asking instead of stopping.
#[test]
fn a_wait_for_finality_keeps_asking_a_relay_that_holds() {
    let api = api();
    let tip = BlockIdentifier {
        index: 2,
        hash: Hash32::from_hex(TIP).unwrap(),
    };
    let id = Hash32::from_hex(POOL_TX).unwrap();
    let mut wait = WaitFinal::in_block_of(id, tip);
    let pending = api
        .block_transaction(tip, id, false)
        .decode(&answer("block-transaction.pending.answer.json"));
    assert!(matches!(wait.in_block(&pending), Next::Ask(_)));
    let next = wait.status(&api.status().decode(&held_status()));
    assert!(matches!(next, Next::Ask(_)), "the wait ended: {next:?}");
}

/// The members of a `Validator` that `api.md` 4.14 documents survive reading and writing the
/// answer, as the bindings do for Go and TypeScript.
#[test]
fn a_validator_keeps_the_members_the_node_documents() {
    let response = edited("validator-list.answer.json", |d| {
        let validator = &mut d["validators"][0];
        validator["vote_offline"] = json!(true);
        let seated = validator["ranking"]["seated"].clone();
        validator["ranking"]["within_cutoff"] = seated;
        validator["attestation"]["release"] = json!("v0.2.0-testnet.1");
        validator["resignation"] = json!({
            "reason": "inactivity", "height": 40, "last_inactive_round": 7, "earliest_revoke_height": null
        });
    });
    let read = api()
        .validator_list(&[], Paging::first(), false)
        .decode(&response)
        .unwrap();
    let validator = &read.validators[0];
    assert_eq!(validator.vote_offline, Some(true));
    assert_eq!(
        validator.ranking.within_cutoff,
        Some(validator.ranking.seated)
    );
    assert_eq!(
        validator.attestation.as_ref().unwrap().release.as_deref(),
        Some("v0.2.0-testnet.1")
    );
    let resignation = validator.resignation.as_ref().unwrap();
    assert_eq!(
        (
            resignation.reason.as_str(),
            resignation.height,
            resignation.earliest_revoke_height
        ),
        ("inactivity", 40, None)
    );
    let written = serde_json::to_string(&read).unwrap();
    for member in [
        "vote_offline",
        "within_cutoff",
        "release",
        "resignation",
        "earliest_revoke_height",
    ] {
        assert!(
            written.contains(&format!("\"{member}\"")),
            "{member} was lost"
        );
    }
}

/// `ranking.seated` is a deprecated alias for `ranking.within_cutoff`: when both appear they agree.
#[test]
fn seated_and_within_cutoff_must_agree() {
    let response = edited("validator-list.answer.json", |d| {
        let ranking = &mut d["validators"][0]["ranking"];
        let seated = ranking["seated"].as_bool().unwrap();
        ranking["within_cutoff"] = json!(!seated);
    });
    assert!(
        api()
            .validator_list(&[], Paging::first(), false)
            .decode(&response)
            .is_err()
    );
}
