//! The vote library's snapshot from the pages of the indexer's snapshot route, read from the
//! recorded answers of the indexer client's fixtures.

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
    ChainPin, Configuration, Hash32, Indexer, IndexerUnchecked, Paging, SnapshotAnswer,
};
use iceroot_sdk_id::vote::{SnapshotProblem, vote_snapshot};
use iceroot_vote::{
    RelaySnapshot, RelayValidator, Resignation, SnapshotSource, ValidatorStatus, VoteSnapshot,
    Voter,
};

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";
const EXAMPLEVAL: &str = "tice17x0z0jclrp5znws7xhsf032pxxqg00r8dgqamx6jnex38kgd4p3q4tq3v5";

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
    // The recorded first page of two was read with a limit of one.
    let paging = if name.contains(".page.") {
        Paging::new(0, 1).unwrap()
    } else {
        Paging::first()
    };
    indexer()
        .validator_snapshot(None, paging)
        .decode(&Response::new(200, fixture(name)))
        .unwrap()
}

#[test]
fn the_specifications_snapshot_becomes_a_vote_snapshot() {
    let answer = page("indexer-validator-snapshot.answer.json");
    let snapshot = vote_snapshot(&[answer]).unwrap();
    assert_eq!(snapshot.source, SnapshotSource::Indexer);
    assert_eq!(snapshot.height, 238_126);
    assert_eq!((snapshot.seats, snapshot.block_time_seconds), (1, 8));
    assert_eq!(snapshot.records.len(), 1);
    let record = snapshot.record("exampleval").unwrap();
    assert_eq!(record.address, EXAMPLEVAL);
    assert_eq!(record.status, ValidatorStatus::Active);
    assert_eq!(record.seated_days_in_window, Some(22));
    assert_eq!(record.voters, 3);
    assert_eq!(record.production.unwrap().assigned, 6003);
    let declared = record.declarations.as_ref().unwrap();
    assert_eq!(declared.operator.as_deref(), Some("Example Operator"));
    assert_eq!(declared.hosting.as_deref(), Some("Example Hosting"));
    assert!(declared.complete);
    assert_eq!(record.payouts.unwrap().per_unit_weight, 169_700);
    assert_eq!(record.self_funded_weight_bp, Some(0));
}

#[test]
fn a_resigned_validator_is_kept_with_its_account_hand_written_from_the_spec() {
    let snapshot = vote_snapshot(&[page("indexer-validator-snapshot.two.answer.json")]).unwrap();
    assert_eq!(snapshot.records.len(), 2);
    let gone = snapshot.record("zzval").unwrap();
    assert_eq!(gone.status, ValidatorStatus::ResignedPermanent);
    assert_eq!(gone.rank, None);
    assert_eq!(snapshot.voter(EXAMPLEVAL), Voter::Validator);
    assert_eq!(snapshot.voter(&gone.address), Voter::Ordinary);
}

#[test]
fn the_pages_of_one_read_join_and_a_missing_page_is_named_hand_written_from_the_spec() {
    let both = page("indexer-validator-snapshot.two.answer.json");
    let mut first = both.clone();
    first.validators.truncate(1);
    first.next_offset = Some(1);
    let mut second = both.clone();
    second.validators.remove(0);
    let joined = vote_snapshot(&[first.clone(), second]).unwrap();
    assert_eq!(joined, vote_snapshot(&[both]).unwrap());
    // The recorded first page of two alone says two validators and holds one.
    let recorded_first = page("indexer-validator-snapshot.page.answer.json");
    assert_eq!(
        vote_snapshot(&[recorded_first]),
        Err(SnapshotProblem::Incomplete { held: 1, total: 2 })
    );
    assert_eq!(vote_snapshot(&[]), Err(SnapshotProblem::NoPages));
}

#[test]
fn pages_that_are_not_the_successive_pages_of_one_read_are_named_hand_written_from_the_spec() {
    let both = page("indexer-validator-snapshot.two.answer.json");
    let mut first = both.clone();
    first.validators.truncate(1);
    first.next_offset = Some(1);
    let mut second = both.clone();
    second.validators.remove(0);
    // The same page twice, and the pages the wrong way round.
    assert_eq!(
        vote_snapshot(&[first.clone(), first.clone()]),
        Err(SnapshotProblem::PagesOutOfOrder)
    );
    assert_eq!(
        vote_snapshot(&[second.clone(), first.clone()]),
        Err(SnapshotProblem::PagesOutOfOrder)
    );
    // A validator out of its place in a page.
    let mut swapped = both.clone();
    swapped.validators.reverse();
    assert_eq!(
        vote_snapshot(&[swapped]),
        Err(SnapshotProblem::PagesOutOfOrder)
    );
    // A first page whose content is right but whose `next_offset` points elsewhere than where
    // it ends (a plain-number edit of the offset).
    let mut misdirected = first.clone();
    misdirected.next_offset = Some(5);
    assert_eq!(
        vote_snapshot(&[misdirected, second.clone()]),
        Err(SnapshotProblem::PagesOutOfOrder)
    );
    assert!(vote_snapshot(&[first, second]).is_ok());
}

#[test]
fn pages_of_two_blocks_are_not_joined_plain_number_edit_of_the_height_hand_written_from_the_spec() {
    let both = page("indexer-validator-snapshot.two.answer.json");
    let mut first = both.clone();
    first.validators.truncate(1);
    let mut second = both.clone();
    second.validators.remove(0);
    second.block_identifier.index += 1;
    assert_eq!(
        vote_snapshot(&[first, second]),
        Err(SnapshotProblem::MixedPages)
    );
}

#[test]
fn the_indexers_snapshot_and_a_relay_list_of_the_same_validators_agree_on_what_both_know_hand_written_from_the_spec()
 {
    let answer = page("indexer-validator-snapshot.two.answer.json");
    let from_indexer = vote_snapshot(std::slice::from_ref(&answer)).unwrap();
    // The relay lists the same validators with the same names, accounts, ranks, weights and
    // voters; its counters are the lifetime ones, which here are the window's.
    let relay = RelaySnapshot {
        height: answer.block_identifier.index,
        seats: answer.seats,
        block_time_seconds: answer.block_time_seconds,
        validators: answer
            .validators
            .iter()
            .map(|v| RelayValidator {
                name: v.name.clone(),
                address: v.address.clone(),
                rank: v.rank,
                seated: v.seated,
                resignation: match v.status {
                    iceroot_sdk_api::v2::ValidatorStatus::Active => None,
                    iceroot_sdk_api::v2::ValidatorStatus::ResignedTemporary => {
                        Some(Resignation::Temporary)
                    }
                    iceroot_sdk_api::v2::ValidatorStatus::ResignedPermanent => {
                        Some(Resignation::Permanent)
                    }
                },
                vote_weight: v.vote_weight,
                voters: u32::try_from(v.voters).unwrap(),
                produced_blocks: v.production.forged,
                missed_blocks: Some(v.production.assigned - v.production.forged),
                registered_height: Some(v.registration_height),
                first_forged_height: None,
                vote_offline: None,
            })
            .collect(),
    };
    let from_relay = VoteSnapshot::from_relay(relay);
    assert_eq!(from_indexer.records.len(), from_relay.records.len());
    for (indexed, relayed) in from_indexer.records.iter().zip(&from_relay.records) {
        assert_eq!(indexed.name, relayed.name);
        assert_eq!(indexed.address, relayed.address);
        assert_eq!(indexed.rank, relayed.rank);
        assert_eq!(indexed.status, relayed.status);
        assert_eq!(indexed.seated, relayed.seated);
        assert_eq!(indexed.vote_weight, relayed.vote_weight);
        assert_eq!(indexed.voters, relayed.voters);
        assert_eq!(indexed.registered_height, relayed.registered_height);
        // A relay keeps no record for a validator with no assigned slot; the indexer states
        // zero of zero, and the library treats the two alike.
        assert_eq!(
            indexed
                .production
                .filter(|production| production.assigned > 0),
            relayed.production
        );
    }
    assert_eq!(from_indexer.height, from_relay.height);
    assert_eq!(from_indexer.seats, from_relay.seats);
    assert_eq!(
        from_indexer.block_time_seconds,
        from_relay.block_time_seconds
    );
    // The windowed facts only the indexer has.
    assert!(from_indexer.records[0].declarations.is_some());
    assert!(from_relay.records[0].declarations.is_none());
    for address in [EXAMPLEVAL, from_indexer.records[1].address.as_str()] {
        assert_eq!(from_indexer.voter(address), from_relay.voter(address));
    }
}

#[test]
fn checked_snapshot_keeps_the_roster_separate_from_rank_and_eligibility() {
    use iceroot_vote::{Mode, Reason, Shortfall, evaluate};

    for (rank, status) in [
        (Some(2), "active"),
        (None, "active"),
        (None, "resigned_temporary"),
    ] {
        let mut wire: serde_json::Value =
            serde_json::from_slice(&fixture("indexer-validator-snapshot.two.answer.json")).unwrap();
        let rows = &mut wire["validators"];
        rows[0]["seated"] = false.into();
        rows[1]["seated"] = true.into();
        rows[1]["rank"] = rank.into();
        rows[1]["status"] = status.into();
        let api = indexer();
        let checked = api.validator_snapshot(None, Paging::first());
        let answer = checked
            .decode(&Response::new(200, wire.to_string()))
            .unwrap();
        let snapshot = vote_snapshot(&[answer]).unwrap();
        let judged = evaluate(&snapshot, Mode::MaximumRewards).unwrap();
        let waiter = &judged[0];
        let incumbent = &judged[1];
        assert!(waiter.shortfalls.contains(&Shortfall::NotSeated));
        assert!(!incumbent.shortfalls.contains(&Shortfall::NotSeated));
        assert!(matches!(
            waiter.reasons[0],
            Reason::Status {
                rank: Some(1),
                seated: false,
                ..
            }
        ));
        assert!(
            matches!(incumbent.reasons[0], Reason::Status { rank: actual, seated: true, .. } if actual == rank)
        );
        if status != "active" {
            assert!(!incumbent.eligible);
            assert!(
                incumbent
                    .shortfalls
                    .iter()
                    .any(|s| matches!(s, Shortfall::Resigned { .. }))
            );
        }

        for (key, bad) in [
            ("rank", 0.into()),
            ("address", "invalid".into()),
            ("seated_seconds", u64::MAX.into()),
        ] {
            let mut invalid = wire.clone();
            invalid["validators"][1][key] = bad;
            assert!(
                api.validator_snapshot(None, Paging::first())
                    .decode(&Response::new(200, invalid.to_string()))
                    .is_err()
            );
        }
    }
}

#[test]
fn legacy_cutoff_flags_are_replaced_only_with_a_complete_matching_roster() {
    use iceroot_sdk_api::v2::RoundAnswer;
    use iceroot_sdk_id::vote::vote_snapshot_with_roster;
    use iceroot_vote::{Mode, Shortfall, evaluate};

    let mut both = page("indexer-validator-snapshot.two.answer.json");
    let mut roster: RoundAnswer =
        serde_json::from_slice(&fixture("round-validators.answer.json")).unwrap();
    let incumbent = &mut both.validators[1];
    incumbent.status = iceroot_sdk_api::v2::ValidatorStatus::Active;
    incumbent.rank = Some(2);
    roster.block_identifier = both.block_identifier;
    roster.timestamp = both.timestamp;
    roster.validators[0].address.clone_from(&incumbent.address);
    roster.validators[0].name.clone_from(&incumbent.name);
    let snapshot = vote_snapshot_with_roster(vec![both.clone()], &roster).unwrap();
    let judged = evaluate(&snapshot, Mode::MaximumRewards).unwrap();
    assert!(judged[0].shortfalls.contains(&Shortfall::NotSeated));
    assert!(!judged[1].shortfalls.contains(&Shortfall::NotSeated));
    assert_eq!(snapshot.records[1].rank, Some(2));

    let mut conflicting = roster.clone();
    conflicting.block_identifier.hash = Hash32::from_hex(&"ee".repeat(32)).unwrap();
    assert_eq!(
        vote_snapshot_with_roster(vec![both.clone()], &conflicting),
        Err(SnapshotProblem::MixedPages)
    );
    let mut missing = roster.clone();
    missing.validators.clear();
    assert_eq!(
        vote_snapshot_with_roster(vec![both.clone()], &missing),
        Err(SnapshotProblem::Roster)
    );
    let mut duplicate = roster.clone();
    duplicate.validators.push(roster.validators[0].clone());
    assert_eq!(
        vote_snapshot_with_roster(vec![both.clone()], &duplicate),
        Err(SnapshotProblem::Roster)
    );
    let mut unknown = roster.clone();
    unknown.validators[0].name = "unknown".into();
    assert_eq!(
        vote_snapshot_with_roster(vec![both.clone()], &unknown),
        Err(SnapshotProblem::Roster)
    );
    both.validators[0].seated = false;
    assert_eq!(vote_snapshot(&[both]), Err(SnapshotProblem::Roster));
}

#[test]
fn round_ending_roster_at_next_height_is_accepted_only_with_zero_blocks_produced() {
    use iceroot_sdk_api::v2::RoundAnswer;
    use iceroot_sdk_id::vote::vote_snapshot_with_roster;

    let mut both = page("indexer-validator-snapshot.two.answer.json");
    let mut roster: RoundAnswer =
        serde_json::from_slice(&fixture("round-validators.answer.json")).unwrap();
    let incumbent = &mut both.validators[1];
    incumbent.status = iceroot_sdk_api::v2::ValidatorStatus::Active;
    incumbent.rank = Some(2);
    roster.block_identifier = both.block_identifier;
    roster.timestamp = both.timestamp;
    roster.first_height = both.block_identifier.index + 1;
    roster.validators[0].address.clone_from(&incumbent.address);
    roster.validators[0].name.clone_from(&incumbent.name);
    roster.validators[0].blocks_produced = 0;

    let snapshot = vote_snapshot_with_roster(vec![both.clone()], &roster).unwrap();
    assert!(!snapshot.record("exampleval").unwrap().seated);
    assert!(snapshot.record("zzval").unwrap().seated);

    // Non-zero blocks_produced contradicts a round that has not yet opened at tip + 1.
    let mut produced = roster.clone();
    produced.validators[0].blocks_produced = 1;
    assert_eq!(
        vote_snapshot_with_roster(vec![both.clone()], &produced),
        Err(SnapshotProblem::MixedPages)
    );

    // A roster starting past tip + 1 is never valid at this tip.
    let mut too_far = roster;
    too_far.first_height = both.block_identifier.index + 2;
    assert_eq!(
        vote_snapshot_with_roster(vec![both], &too_far),
        Err(SnapshotProblem::MixedPages)
    );
}

#[test]
fn a_live_snapshot_takes_over_which_validators_the_relay_reports_offline() {
    use iceroot_sdk_api::v2::{RoundAnswer, ValidatorPage};
    use iceroot_sdk_id::vote::{vote_snapshot_with_relay, vote_snapshot_with_roster};

    let mut both = page("indexer-validator-snapshot.two.answer.json");
    let mut roster: RoundAnswer =
        serde_json::from_slice(&fixture("round-validators.answer.json")).unwrap();
    let incumbent = &mut both.validators[1];
    incumbent.status = iceroot_sdk_api::v2::ValidatorStatus::Active;
    incumbent.rank = Some(2);
    roster.block_identifier = both.block_identifier;
    roster.timestamp = both.timestamp;
    roster.validators[0].address.clone_from(&incumbent.address);
    roster.validators[0].name.clone_from(&incumbent.name);

    let mut whole: ValidatorPage =
        serde_json::from_slice(&fixture("validator-list.answer.json")).unwrap();
    whole.block_identifier = both.block_identifier;
    whole.timestamp = both.timestamp;
    let one = whole.validators[0].clone();
    whole.validators = both
        .validators
        .iter()
        .map(|validator| {
            let mut live = one.clone();
            live.name.clone_from(&validator.name);
            live.address.clone_from(&validator.address);
            live
        })
        .collect();
    whole.total_count = 2;
    whole.next_offset = None;
    let build =
        |listed: &[ValidatorPage]| vote_snapshot_with_relay(vec![both.clone()], &roster, listed);
    let states = |listed: &[ValidatorPage]| -> Vec<Option<bool>> {
        build(listed)
            .unwrap()
            .records
            .iter()
            .map(|record| record.vote_offline)
            .collect()
    };

    whole.validators[0].vote_offline = Some(true);
    whole.validators[1].vote_offline = Some(false);
    assert_eq!(states(&[whole.clone()]), [Some(true), Some(false)]);
    // The relay's order is by rank, not by name.
    let mut turned = whole.clone();
    turned.validators.reverse();
    assert_eq!(states(&[turned]), [Some(true), Some(false)]);
    // An older relay says nothing: unknown, and the rest is as from the roster alone.
    let mut silent = whole.clone();
    for validator in &mut silent.validators {
        validator.vote_offline = None;
    }
    assert_eq!(
        build(&[silent]),
        vote_snapshot_with_roster(vec![both.clone()], &roster)
    );

    // In two pages.
    let mut first = whole.clone();
    let mut second = whole.clone();
    first.validators.truncate(1);
    first.next_offset = Some(1);
    second.validators.remove(0);
    assert_eq!(
        states(&[first.clone(), second.clone()]),
        [Some(true), Some(false)]
    );
    assert_eq!(build(&[]), Err(SnapshotProblem::NoPages));
    assert_eq!(
        build(&[first.clone()]),
        Err(SnapshotProblem::PagesOutOfOrder)
    );
    assert_eq!(
        build(&[second.clone(), first.clone()]),
        Err(SnapshotProblem::PagesOutOfOrder)
    );
    assert_eq!(
        build(&[second.clone()]),
        Err(SnapshotProblem::Incomplete { held: 1, total: 2 })
    );
    let mut later = second;
    later.block_identifier.index += 1;
    assert_eq!(build(&[first, later]), Err(SnapshotProblem::MixedPages));
    let mut twice = whole.clone();
    twice.validators[1] = twice.validators[0].clone();
    assert_eq!(build(&[twice]), Err(SnapshotProblem::PagesOutOfOrder));
    let mut other = whole;
    other.validators[1].name = "unknown".into();
    assert_eq!(build(&[other]), Err(SnapshotProblem::Roster));
}
