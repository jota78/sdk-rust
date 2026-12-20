//! The roster a relay gives at a round-ending tip of a network that counts its rounds by height
//! (`api.md`, 4.17: "at a round-ending tip the state's round is already the next one"; the node's
//! `controllers/rounds.rs`: `first_height` is then the tip's height plus one). Helpers as in
//! `tests/vote_snapshot.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::path::PathBuf;

use iceroot_sdk_api::Response;
use iceroot_sdk_api::v2::{
    ChainPin, Configuration, Hash32, Indexer, IndexerUnchecked, Paging, RoundAnswer,
    SnapshotAnswer, ValidatorStatus,
};
use iceroot_sdk_id::vote::vote_snapshot_with_roster;

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../iceroot-sdk-api/tests/fixtures/v2")
        .join(name);
    fs::read(path).unwrap()
}

fn indexer() -> Indexer {
    let pin = ChainPin::new(
        Some(27668),
        Some(*Hash32::from_hex(GENESIS).unwrap().as_bytes()),
    )
    .unwrap();
    let unchecked = IndexerUnchecked::new(pin, "iceroot-devnet").unwrap();
    let configuration: Configuration = unchecked
        .configuration()
        .decode(&Response::new(
            200,
            fixture("network-configuration.answer.json"),
        ))
        .unwrap();
    let status = unchecked
        .status()
        .decode(&Response::new(200, fixture("indexer-status.answer.json")))
        .unwrap();
    unchecked.accept(&status, &configuration).unwrap()
}

fn page(name: &str) -> SnapshotAnswer {
    indexer()
        .validator_snapshot(None, Paging::first())
        .decode(&Response::new(200, fixture(name)))
        .unwrap()
}

#[test]
fn the_roster_of_a_round_ending_tip_builds_a_snapshot() {
    // The same preparation as `legacy_cutoff_flags_are_replaced_only_with_a_complete_matching_roster`.
    let mut both = page("indexer-validator-snapshot.two.answer.json");
    let mut roster: RoundAnswer =
        serde_json::from_slice(&fixture("round-validators.answer.json")).unwrap();
    let incumbent = &mut both.validators[1];
    incumbent.status = ValidatorStatus::Active;
    incumbent.rank = Some(2);
    roster.block_identifier = both.block_identifier;
    roster.timestamp = both.timestamp;
    roster.validators[0].address.clone_from(&incumbent.address);
    roster.validators[0].name.clone_from(&incumbent.name);
    assert!(vote_snapshot_with_roster(vec![both.clone()], &roster).is_ok());
    // The tip ends its round: the state is already in the next round, which no block has opened.
    roster.round += 1;
    roster.first_height = roster.block_identifier.index + 1;
    roster.validators[0].blocks_produced = 0;
    assert!(vote_snapshot_with_roster(vec![both.clone()], &roster).is_ok());
    // A roster that begins later still is not of this block.
    roster.first_height = roster.block_identifier.index + 2;
    assert!(vote_snapshot_with_roster(vec![both], &roster).is_err());
}
