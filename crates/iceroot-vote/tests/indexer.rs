//! A snapshot built from an indexer's data: what each field of the indexer's record becomes,
//! and what a snapshot of the same validators from a relay shares with it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use iceroot_vote::{
    Declarations, IndexerPayouts, IndexerSnapshot, IndexerValidator, Mode, Payouts, Production,
    RelaySnapshot, RelayValidator, Resignation, SelectRequest, SnapshotError, SnapshotSource,
    ValidatorStatus, VoteRules, VoteSnapshot, Voter, select,
};

fn validator(name: &str) -> IndexerValidator {
    IndexerValidator {
        name: name.to_owned(),
        address: format!("tice1addr{name}"),
        resignation: None,
        registration_height: 1,
        rank: Some(1),
        seated: true,
        seated_seconds: 1_905_000,
        vote_weight: 2_000_000_000_000_000_000_000,
        voters: 3,
        production: Production {
            forged: 6000,
            assigned: 6003,
        },
        declarations: Some(Declarations {
            operator: Some("Example Operator".to_owned()),
            hosting: Some("Example Hosting".to_owned()),
            country: Some("DE".to_owned()),
            complete: true,
        }),
        payouts: Some(IndexerPayouts {
            intervals: 1,
            per_weight_ppb: Some(169_700),
        }),
        self_funded_bp: 0,
    }
}

fn snapshot(validators: Vec<IndexerValidator>) -> IndexerSnapshot {
    IndexerSnapshot {
        height: 238_126,
        window_days: 30,
        seats: 1,
        block_time_seconds: 8,
        validators,
    }
}

#[test]
fn the_fields_of_the_indexers_record_become_the_records_of_the_snapshot() {
    let built = VoteSnapshot::from_indexer(snapshot(vec![validator("exampleval")])).unwrap();
    assert_eq!(built.source, SnapshotSource::Indexer);
    assert_eq!(
        (built.height, built.window_days, built.seats),
        (238_126, 30, 1)
    );
    assert_eq!(built.block_time_seconds, 8);
    let record = built.record("exampleval").unwrap();
    assert_eq!(record.address, "tice1addrexampleval");
    assert_eq!(record.rank, Some(1));
    assert!(record.seated);
    assert_eq!(record.status, ValidatorStatus::Active);
    assert_eq!(record.registered_height, Some(1));
    // 1,905,000 seconds are 22 whole days and 4,200 seconds.
    assert_eq!(record.seated_days_in_window, Some(22));
    assert_eq!(record.vote_weight, 2_000_000_000_000_000_000_000);
    assert_eq!(record.voters, 3);
    assert_eq!(
        record.production,
        Some(Production {
            forged: 6000,
            assigned: 6003
        })
    );
    assert_eq!(record.penalties, None);
    assert_eq!(
        record.declarations.as_ref().unwrap().hosting.as_deref(),
        Some("Example Hosting")
    );
    assert_eq!(
        record.payouts,
        Some(Payouts {
            per_unit_weight: 169_700,
            intervals: 1
        })
    );
    assert_eq!(record.self_funded_weight_bp, Some(0));
}

#[test]
fn a_validator_without_a_seat_is_standby_and_a_resigned_one_keeps_its_account() {
    let mut standby = validator("standby");
    standby.seated = false;
    standby.rank = Some(7);
    standby.seated_seconds = 0;
    let mut temporary = validator("temporary");
    temporary.resignation = Some(Resignation::Temporary);
    temporary.seated = false;
    temporary.rank = None;
    let mut permanent = validator("permanent");
    permanent.resignation = Some(Resignation::Permanent);
    permanent.seated = false;
    permanent.rank = None;
    permanent.declarations = None;
    permanent.payouts = None;
    let built = VoteSnapshot::from_indexer(snapshot(vec![
        validator("active"),
        standby,
        temporary,
        permanent,
    ]))
    .unwrap();
    let status = |name: &str| built.record(name).unwrap().status;
    assert_eq!(status("active"), ValidatorStatus::Active);
    assert_eq!(status("standby"), ValidatorStatus::Standby);
    assert_eq!(status("temporary"), ValidatorStatus::ResignedTemporary);
    assert_eq!(status("permanent"), ValidatorStatus::ResignedPermanent);
    // Every account is kept, so the rule that a validator's account may not vote can be judged.
    assert_eq!(built.voter("tice1addractive"), Voter::Validator);
    assert_eq!(built.voter("tice1addrtemporary"), Voter::Validator);
    assert_eq!(built.voter("tice1addrpermanent"), Voter::Ordinary);
    assert_eq!(built.voter("tice1someoneelse"), Voter::Ordinary);
    assert_eq!(built.record("permanent").unwrap().declarations, None);
    assert_eq!(built.record("permanent").unwrap().payouts, None);
}

#[test]
fn a_resigned_incumbent_keeps_the_seat_until_replaced() {
    let mut resigned = validator("resigned");
    resigned.resignation = Some(Resignation::Temporary);
    assert!(resigned.seated);
    let built = VoteSnapshot::from_indexer(snapshot(vec![resigned])).unwrap();
    let record = built.record("resigned").unwrap();
    assert!(record.seated);
    assert_eq!(record.status, ValidatorStatus::ResignedTemporary);
}

#[test]
fn seated_seconds_count_whole_days() {
    for (seconds, days) in [
        (0, 0),
        (86_399, 0),
        (86_400, 1),
        (172_799, 1),
        (2_591_999, 29),
        (2_592_000, 30),
    ] {
        let mut one = validator("days");
        one.seated_seconds = seconds;
        let built = VoteSnapshot::from_indexer(snapshot(vec![one])).unwrap();
        assert_eq!(
            built.record("days").unwrap().seated_days_in_window,
            Some(days),
            "{seconds}"
        );
    }
    // More than the window is a contradiction of the data.
    let mut over = validator("over");
    over.seated_seconds = 2_592_000 + 86_400;
    assert_eq!(
        VoteSnapshot::from_indexer(snapshot(vec![over])),
        Err(SnapshotError::Inconsistent {
            name: "over".to_owned(),
            field: "seated days"
        })
    );
}

#[test]
fn a_payout_the_indexer_leaves_without_a_per_weight_figure_is_not_a_measured_payout() {
    let mut none = validator("none");
    none.payouts = Some(IndexerPayouts {
        intervals: 2,
        per_weight_ppb: None,
    });
    let mut absent = validator("absent");
    absent.payouts = None;
    let built = VoteSnapshot::from_indexer(snapshot(vec![absent, none])).unwrap();
    assert_eq!(built.record("none").unwrap().payouts, None);
    assert_eq!(built.record("absent").unwrap().payouts, None);
}

#[test]
fn counts_too_large_for_the_library_are_refused_by_name_and_field() {
    let big = u64::from(u32::MAX) + 1;
    let case = |edit: fn(&mut IndexerValidator, u64), field: &'static str| {
        let mut one = validator("big");
        edit(&mut one, big);
        assert_eq!(
            VoteSnapshot::from_indexer(snapshot(vec![one])),
            Err(SnapshotError::Inconsistent {
                name: "big".to_owned(),
                field
            }),
            "{field}"
        );
    };
    case(|v, n| v.voters = n, "voters");
    case(|v, n| v.seated_seconds = n * 86_400, "seated days");
    case(
        |v, n| {
            v.payouts = Some(IndexerPayouts {
                intervals: n,
                per_weight_ppb: Some(1),
            });
        },
        "payouts",
    );
    let mut share = validator("share");
    share.self_funded_bp = 10_001;
    assert!(VoteSnapshot::from_indexer(snapshot(vec![share])).is_err());
    let mut full = validator("full");
    full.self_funded_bp = 10_000;
    assert!(VoteSnapshot::from_indexer(snapshot(vec![full])).is_ok());
}

#[test]
fn the_snapshot_is_checked_like_any_other() {
    let mut other_window = snapshot(vec![validator("a")]);
    other_window.window_days = 90;
    assert_eq!(
        VoteSnapshot::from_indexer(other_window),
        Err(SnapshotError::Window { days: 90 })
    );
    assert_eq!(
        VoteSnapshot::from_indexer(snapshot(vec![validator("a"), validator("a")])),
        Err(SnapshotError::DuplicateName {
            name: "a".to_owned()
        })
    );
    let mut no_seats = snapshot(vec![validator("a")]);
    no_seats.seats = 0;
    assert_eq!(
        VoteSnapshot::from_indexer(no_seats),
        Err(SnapshotError::NoSeats)
    );
    let mut forged_more = validator("a");
    forged_more.production.forged = 6004;
    assert!(matches!(
        VoteSnapshot::from_indexer(snapshot(vec![forged_more])),
        Err(SnapshotError::Inconsistent {
            field: "production",
            ..
        })
    ));
}

/// The validators as a relay lists them: the same names, accounts, ranks, weights and voters.
fn relay_of(validators: &[IndexerValidator]) -> RelaySnapshot {
    RelaySnapshot {
        height: 238_126,
        seats: 1,
        block_time_seconds: 8,
        validators: validators
            .iter()
            .map(|v| RelayValidator {
                name: v.name.clone(),
                address: v.address.clone(),
                rank: v.rank,
                seated: v.seated,
                resignation: v.resignation,
                vote_weight: v.vote_weight,
                voters: u32::try_from(v.voters).unwrap(),
                produced_blocks: v.production.forged,
                missed_blocks: Some(v.production.assigned - v.production.forged),
                registered_height: Some(v.registration_height),
                first_forged_height: None,
                vote_offline: None,
            })
            .collect(),
    }
}

#[test]
fn a_snapshot_from_an_indexer_and_one_from_a_relay_agree_on_what_both_know() {
    let mut second = validator("second");
    second.seated = false;
    second.rank = Some(2);
    let mut third = validator("third");
    third.resignation = Some(Resignation::Permanent);
    third.seated = false;
    third.rank = None;
    third.vote_weight = 0;
    third.voters = 0;
    // The top vote getter waits for the second-ranked incumbent to leave.
    let mut first = validator("exampleval");
    first.seated = false;
    second.seated = true;
    let validators = vec![first, second, third];
    let from_indexer = VoteSnapshot::from_indexer(snapshot(validators.clone())).unwrap();
    let from_relay = VoteSnapshot::from_relay(relay_of(&validators));
    assert!(!from_relay.record("exampleval").unwrap().seated);
    assert!(from_relay.record("second").unwrap().seated);
    // What the two sources report alike is the same.
    assert_eq!(
        (
            from_indexer.height,
            from_indexer.seats,
            from_indexer.block_time_seconds
        ),
        (
            from_relay.height,
            from_relay.seats,
            from_relay.block_time_seconds
        )
    );
    assert_eq!(from_indexer.window_days, from_relay.window_days);
    assert_eq!(from_indexer.records.len(), from_relay.records.len());
    for (indexed, relayed) in from_indexer.records.iter().zip(&from_relay.records) {
        assert_eq!(indexed.name, relayed.name);
        assert_eq!(indexed.address, relayed.address);
        assert_eq!(indexed.rank, relayed.rank);
        assert_eq!(indexed.seated, relayed.seated);
        assert_eq!(indexed.status, relayed.status);
        assert_eq!(indexed.registered_height, relayed.registered_height);
        assert_eq!(indexed.vote_weight, relayed.vote_weight);
        assert_eq!(indexed.voters, relayed.voters);
        // The lifetime counters of a relay and the window of an indexer are different figures:
        // here the window and the lifetime coincide, so the production is the same too.
        assert_eq!(indexed.production, relayed.production);
    }
    // What only the indexer knows stays out of the relay's snapshot.
    assert_eq!(from_indexer.source, SnapshotSource::Indexer);
    assert_eq!(from_relay.source, SnapshotSource::RelayApproximate);
    for (indexed, relayed) in from_indexer.records.iter().zip(&from_relay.records) {
        assert_eq!(relayed.declarations, None);
        assert_eq!(relayed.payouts, None);
        assert_eq!(relayed.self_funded_weight_bp, None);
        assert_eq!(indexed.self_funded_weight_bp, Some(0));
    }
    assert_eq!(
        from_indexer.voter("tice1addrthird"),
        from_relay.voter("tice1addrthird")
    );
    assert_eq!(
        from_indexer.voter("tice1addrexampleval"),
        from_relay.voter("tice1addrexampleval")
    );
}

#[test]
fn a_selection_can_be_made_from_an_indexer_snapshot() {
    let validators: Vec<IndexerValidator> = (0..30u8)
        .map(|i| {
            let mut v = validator("x");
            v.name = format!(
                "val{}{}",
                char::from(b'a' + i % 26),
                char::from(b'a' + i / 26)
            );
            v.address = format!("tice1addr{i}");
            v.rank = Some(u32::from(i) + 1);
            v.seated_seconds = 2_592_000;
            v.production = Production {
                forged: 100,
                assigned: 100,
            };
            v
        })
        .collect();
    let mut indexed = snapshot(validators);
    indexed.seats = 53;
    let built = VoteSnapshot::from_indexer(indexed).unwrap();
    let picked = select(
        &built,
        &SelectRequest {
            rules: VoteRules::ICEROOT,
            ..SelectRequest::new(Mode::Diversity, "tice1holder")
        },
    );
    assert!(picked.is_ok(), "{picked:?}");
}
