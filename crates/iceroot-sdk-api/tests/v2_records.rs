//! The submit, validator, round, name and asset routes of the v2 client against the examples of
//! the API specification: the request of every route, the reading of every answer, the typed
//! refusals of a submission, the node's errors, the rate limit and the pin.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use iceroot_sdk_api::Response;
use iceroot_sdk_api::v2::{
    Api, Call, ChainPin, Error, ErrorCode, ExcessReason, Hash32, Paging, Refusal, Submission,
    TransactionIdentifier, Unchecked, ValidatorId, ValidatorResignation, ValidatorStatus,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const GENESIS: &str = "745c690eeb2919b8eb82643a220ac49d880e8765d9bc134aa88ca69e0c7d30eb";
const VALIDATOR: &str = "tice17x0z0jclrp5znws7xhsf032pxxqg00r8dgqamx6jnex38kgd4p3q4tq3v5";
const POOL_TX: &str = "ab5de93e311dd1430b1c69616b8b693028ba985dcfaef649f9a8071256f3c378";

fn bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2");
    fs::read(path.join(name)).unwrap()
}

fn value(name: &str) -> Value {
    serde_json::from_slice(&bytes(name)).unwrap()
}

fn answer(name: &str) -> Response {
    Response::new(200, bytes(name))
}

fn api() -> Api {
    let pin = ChainPin::new(
        Some(27668),
        Some(*Hash32::from_hex(GENESIS).unwrap().as_bytes()),
    )
    .unwrap();
    let relay = Unchecked::new(pin, "iceroot-devnet").unwrap();
    let configuration = relay
        .configuration()
        .decode(&answer("network-configuration.answer.json"))
        .unwrap();
    relay.accept(&configuration).unwrap()
}

fn sends<T>(call: &Call<T>, route: &str, fixture: &str) {
    let request = call.request();
    assert_eq!(request.path(), route);
    let body: Value = serde_json::from_str(request.body().unwrap()).unwrap();
    assert_eq!(body, value(fixture), "{route}");
}

fn loses_nothing<T: DeserializeOwned + Serialize>(fixture: &str, read: &T) {
    assert_eq!(serde_json::to_value(read).unwrap(), value(fixture));
}

/// An answer of the fixture with `edit` applied to its JSON: a well-formed answer that breaks
/// one stated rule of the route.
fn edited(fixture: &str, edit: impl FnOnce(&mut Value)) -> Response {
    let mut document = value(fixture);
    edit(&mut document);
    Response::new(200, document.to_string())
}

fn node_error<T: std::fmt::Debug>(result: Result<T, Error>) -> iceroot_sdk_api::v2::NodeError {
    match result {
        Err(Error::Node(error)) => error,
        other => panic!("{other:?}"),
    }
}

fn bad<T: std::fmt::Debug>(result: Result<T, Error>) {
    assert!(
        matches!(result, Err(Error::BadResponse { .. })),
        "{result:?}"
    );
}

#[test]
fn validators_are_listed_and_read_by_name_or_address() {
    let api = api();
    let call = api.validator_list(&[ValidatorStatus::Active], Paging::first(), false);
    sends(&call, "/validator/list", "validator-list.request.json");
    let page = call.decode(&answer("validator-list.answer.json")).unwrap();
    loses_nothing("validator-list.answer.json", &page);
    let validator = &page.validators[0];
    assert_eq!(validator.name, "exampleval");
    assert_eq!(validator.ranking.rank, Some(1));
    assert_eq!(validator.ranking.vote_weight, 250_000_000_000_000_000_000);
    assert_eq!(validator.status, ValidatorStatus::Active);
    assert_eq!(page.next_offset, None);

    let all = api.validator_list(&[], Paging::first(), false);
    let body: Value = serde_json::from_str(all.request().body().unwrap()).unwrap();
    assert!(body.get("status").is_none() && body.get("include_keys").is_none());
    assert!(all.decode(&answer("validator-list.answer.json")).is_ok());

    let by_name = ValidatorId::Name("exampleval".into());
    let call = api.validator(&by_name, false).unwrap();
    sends(&call, "/validator", "validator.request.json");
    let one = call.decode(&answer("validator.answer.json")).unwrap();
    loses_nothing("validator.answer.json", &one);
    assert_eq!(one.validator, *validator);

    // By address, written in capitals; the request carries lower case.
    let by_address = ValidatorId::Address(VALIDATOR.to_ascii_uppercase());
    let call = api.validator(&by_address, false).unwrap();
    let body: Value = serde_json::from_str(call.request().body().unwrap()).unwrap();
    assert_eq!(
        body["validator_identifier"],
        json!({ "address": VALIDATOR })
    );
    assert!(call.decode(&answer("validator.answer.json")).is_ok());

    // With keys: the keys, the pending consensus key and the terms are kept.
    let call = api.validator(&by_name, true).unwrap();
    let body: Value = serde_json::from_str(call.request().body().unwrap()).unwrap();
    assert_eq!(body["include_keys"], json!(true));
    let full = call.decode(&answer("validator.full.answer.json")).unwrap();
    loses_nothing("validator.full.answer.json", &full);
    let keys = &full.validator.keys;
    assert_eq!(
        keys.pending_consensus.as_ref().unwrap().active_from_round,
        Some(3)
    );
    assert_eq!(
        full.validator.terms.as_ref().unwrap().share_basis_points,
        2500
    );
    // Keys were asked for and the relay left them out: not the answer asked for.
    bad(api
        .validator(&by_name, true)
        .unwrap()
        .decode(&answer("validator.answer.json")));
}

#[test]
fn a_validator_answer_must_be_the_one_asked_for() {
    let api = api();
    // The relay answers another validator than the one named.
    let other = ValidatorId::Name("someoneelse".into());
    bad(api
        .validator(&other, false)
        .unwrap()
        .decode(&answer("validator.answer.json")));
    // A status the request did not ask for.
    let call = api.validator_list(
        &[ValidatorStatus::ResignedPermanent],
        Paging::first(),
        false,
    );
    bad(call.decode(&answer("validator-list.answer.json")));
    // An address of another network prefix.
    let foreign = edited("validator.answer.json", |document| {
        document["validator"]["address"] = json!(VALIDATOR.replacen("tice", "ice", 1));
    });
    bad(api
        .validator(&ValidatorId::Name("exampleval".into()), false)
        .unwrap()
        .decode(&foreign));
    // The arguments are the route's: names are 1 to 20 lowercase letters.
    for name in ["", "Upper", "digits1", &"a".repeat(21)] {
        assert!(
            api.validator(&ValidatorId::Name(name.into()), false)
                .is_err()
        );
    }
    assert!(
        api.validator(&ValidatorId::Address("not-an-address".into()), false)
            .is_err()
    );
}

#[test]
fn voters_page_by_weight() {
    let api = api();
    let id = ValidatorId::Name("exampleval".into());
    let call = api.validator_voters(&id, Paging::first()).unwrap();
    sends(&call, "/validator/voters", "validator-voters.request.json");
    let page = call
        .decode(&answer("validator-voters.answer.json"))
        .unwrap();
    loses_nothing("validator-voters.answer.json", &page);
    assert_eq!(page.total_count, 2);
    assert!(page.voters[0].weight > page.voters[1].weight && page.voters.iter().all(|v| v.counts));
    // A page that is not in the order of the specification (weight descending).
    let reversed = edited("validator-voters.answer.json", |document| {
        document["voters"].as_array_mut().unwrap().reverse();
    });
    bad(api
        .validator_voters(&id, Paging::first())
        .unwrap()
        .decode(&reversed));
    // Paging follows the rules: a second page says where the first ended.
    let second = Paging::new(1, 1).unwrap();
    let more = edited("validator-voters.answer.json", |document| {
        document["voters"].as_array_mut().unwrap().remove(0);
    });
    assert!(
        api.validator_voters(&id, second)
            .unwrap()
            .decode(&more)
            .is_ok()
    );
    let first_of_two = Paging::new(0, 1).unwrap();
    bad(api
        .validator_voters(&id, first_of_two)
        .unwrap()
        .decode(&answer("validator-voters.answer.json")));
    let error = node_error(api.validator_voters(&id, Paging::first()).unwrap().decode(
        &Response::new(404, bytes("error-validator-not-found.answer.json")),
    ));
    assert_eq!(
        (error.code, error.retriable),
        (ErrorCode::ValidatorNotFound, false)
    );
}

#[test]
fn the_round_is_the_one_the_relay_holds() {
    let api = api();
    let call = api.round_validators(None).unwrap();
    sends(&call, "/round/validators", "round-validators.request.json");
    let round = call
        .decode(&answer("round-validators.answer.json"))
        .unwrap();
    loses_nothing("round-validators.answer.json", &round);
    assert_eq!((round.round, round.first_height, round.seats), (2, 2, 1));
    assert_eq!(round.validators[0].blocks_produced, 1);

    let asked = api.round_validators(Some(2)).unwrap();
    let body: Value = serde_json::from_str(asked.request().body().unwrap()).unwrap();
    assert_eq!(body["round"], json!(2));
    assert!(
        asked
            .decode(&answer("round-validators.answer.json"))
            .is_ok()
    );
    // Another round than the one asked for.
    bad(api
        .round_validators(Some(3))
        .unwrap()
        .decode(&answer("round-validators.answer.json")));
    // A round the relay does not hold names the current one.
    let error = node_error(
        api.round_validators(Some(1))
            .unwrap()
            .decode(&Response::new(
                404,
                bytes("error-round-not-found.answer.json"),
            )),
    );
    assert_eq!(
        (error.code, error.current_round),
        (ErrorCode::RoundNotFound, Some(2))
    );
    // Round 0 is a number the request may carry; the relay answers it.
    assert!(api.round_validators(Some(0)).is_ok());
    // More seated validators than seats.
    let crowded = edited("round-validators.answer.json", |document| {
        document["seats"] = json!(0);
    });
    bad(api.round_validators(None).unwrap().decode(&crowded));
}

#[test]
fn names_are_read_and_their_refusals_are_typed() {
    let api = api();
    let call = api.name("exampleval").unwrap();
    sends(&call, "/name", "name.request.json");
    let found = call.decode(&answer("name.answer.json")).unwrap();
    loses_nothing("name.answer.json", &found);
    assert!(found.name.validator && found.name.registration_height == 1);
    assert_eq!(
        (found.name.transfer_count, found.name.last_claim_height),
        (0, 0)
    );
    // The relay answers another name than the one asked for.
    bad(api
        .name("another")
        .unwrap()
        .decode(&answer("name.answer.json")));
    // The name rule is checked before anything is sent.
    for name in ["", "Exampleval", "example1", &"a".repeat(21)] {
        assert!(api.name(name).is_err(), "{name:?}");
    }
    let missing = node_error(api.name("unheldname").unwrap().decode(&Response::new(
        404,
        bytes("error-name-not-found.answer.json"),
    )));
    assert_eq!(missing.code, ErrorCode::NameNotFound);
    let refused = node_error(
        api.name("exampleval")
            .unwrap()
            .decode(&Response::new(400, bytes("error-bad-name.answer.json"))),
    );
    assert_eq!(
        (
            refused.code,
            refused.refusal.as_deref(),
            refused.field.as_deref()
        ),
        (ErrorCode::InvalidRequest, Some("bad_name"), Some("name"))
    );
}

#[test]
fn assets_are_read_with_their_counters() {
    let api = api();
    let root = Hash32::from_bytes([0; 32]);
    let call = api.asset(root);
    sends(&call, "/asset", "asset.request.json");
    let one = call.decode(&answer("asset.answer.json")).unwrap();
    loses_nothing("asset.answer.json", &one);
    assert_eq!(one.asset.currency.symbol, "ROOT");
    assert_eq!(one.asset.counters.hosted, one.asset.supply);
    assert_eq!(
        one.asset.root.unwrap().block_rewards,
        1_800_000_000_000_000_000
    );

    let list = api.asset_list(Paging::first());
    sends(&list, "/asset/list", "asset-list.request.json");
    let page = list.decode(&answer("asset-list.answer.json")).unwrap();
    loses_nothing("asset-list.answer.json", &page);
    assert_eq!(page.total_count, 1);

    // The asset answered is the one asked for.
    bad(api
        .asset(Hash32::from_bytes([1; 32]))
        .decode(&answer("asset.answer.json")));
    // The counters hold hosted = issued - burned - migrated_out; ROOT never exits.
    let off_by_one = edited("asset.answer.json", |document| {
        document["asset"]["counters"]["burned"] = json!("1");
    });
    bad(api.asset(root).decode(&off_by_one));
    let exits = edited("asset.answer.json", |document| {
        document["asset"]["counters"]["migrated_out"] = json!("1");
        document["asset"]["counters"]["hosted"] = json!("100000000800000000000000000");
        document["asset"]["supply"] = json!("100000000800000000000000000");
    });
    bad(api.asset(root).decode(&exits));
    let missing = node_error(
        api.asset(Hash32::from_bytes([1; 32]))
            .decode(&Response::new(
                404,
                bytes("error-asset-not-found.answer.json"),
            )),
    );
    assert_eq!(missing.code, ErrorCode::AssetNotFound);
}

#[test]
fn every_record_route_holds_the_relay_to_the_pinned_chain() {
    let api = api();
    // A well-formed answer of another chain: stamped with a genesis block of another hash.
    let other = "5c97".repeat(16);
    let stamp = |document: &mut Value| {
        document["block_identifier"] = json!({ "index": 1, "hash": other });
    };
    let id = ValidatorId::Name("exampleval".into());
    let wrong = |result: Result<(), Error>| assert!(matches!(result, Err(Error::WrongChain(_))));
    wrong(
        api.validator_list(&[], Paging::first(), false)
            .decode(&edited("validator-list.answer.json", stamp))
            .map(drop),
    );
    wrong(
        api.validator(&id, false)
            .unwrap()
            .decode(&edited("validator.answer.json", stamp))
            .map(drop),
    );
    wrong(
        api.validator_voters(&id, Paging::first())
            .unwrap()
            .decode(&edited("validator-voters.answer.json", stamp))
            .map(drop),
    );
    wrong(
        api.round_validators(None)
            .unwrap()
            .decode(&edited("round-validators.answer.json", stamp))
            .map(drop),
    );
    wrong(
        api.name("exampleval")
            .unwrap()
            .decode(&edited("name.answer.json", stamp))
            .map(drop),
    );
    wrong(
        api.asset_list(Paging::first())
            .decode(&edited("asset-list.answer.json", stamp))
            .map(drop),
    );
    wrong(
        api.asset(Hash32::from_bytes([0; 32]))
            .decode(&edited("asset.answer.json", stamp))
            .map(drop),
    );
    // A route answered before the relay's configuration was checked has no decoder: the only
    // request of an unchecked relay is its configuration, and a client made from the
    // configuration of another chain is refused.
    let relay = Unchecked::new(*api.pin(), "iceroot-devnet").unwrap();
    let foreign: iceroot_sdk_api::v2::Configuration =
        serde_json::from_slice(&bytes("network-configuration.other-genesis.answer.json")).unwrap();
    assert!(matches!(relay.accept(&foreign), Err(Error::WrongChain(_))));
}

#[test]
fn rate_limits_and_errors_of_every_new_route_are_values() {
    let api = api();
    let limited = Response::new(429, bytes("rate-limited.answer.json"));
    let expected = Error::RateLimited {
        retry_after: Some(Duration::from_secs(60)),
    };
    let id = ValidatorId::Name("exampleval".into());
    let submission = [Submission::signed(&[1, 2, 3]).unwrap()];
    assert_eq!(
        api.submit(&submission)
            .unwrap()
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.validator_list(&[], Paging::first(), false)
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.validator(&id, false)
            .unwrap()
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.validator_voters(&id, Paging::first())
            .unwrap()
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.round_validators(None)
            .unwrap()
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.name("exampleval")
            .unwrap()
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.asset_list(Paging::first())
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert_eq!(
        api.asset(Hash32::from_bytes([0; 32]))
            .decode(&limited)
            .unwrap_err(),
        expected
    );
    assert!(expected.is_retryable());
}

fn tx(text: &str) -> TransactionIdentifier {
    TransactionIdentifier {
        hash: Hash32::from_hex(&text.repeat(64 / text.len())).unwrap(),
    }
}

fn thirteen() -> Vec<Submission> {
    (0u8..13)
        .map(|n| Submission::signed(&[n, 1, 2]).unwrap())
        .collect()
}

fn pair() -> [Submission; 2] {
    [
        Submission::signed(&[1, 2, 3, 4, 5]).unwrap(),
        Submission::signed(&[6, 7, 8, 9]).unwrap(),
    ]
}

#[test]
fn a_submission_is_built_and_its_verdict_is_read() {
    let api = api();
    let pair = pair();
    let call = api.submit(&pair).unwrap();
    sends(
        &call,
        "/transaction/submit",
        "transaction-submit.request.json",
    );

    // The specification's example: one accepted, one duplicate refused.
    let verdict = call
        .decode(&answer("transaction-submit.answer.json"))
        .unwrap();
    loses_nothing("transaction-submit.answer.json", &verdict);
    let pooled = TransactionIdentifier {
        hash: Hash32::from_hex(POOL_TX).unwrap(),
    };
    assert!(verdict.any_accepted() && verdict.is_accepted(&pooled));
    assert_eq!(verdict.broadcast, verdict.accepted);
    assert_eq!(verdict.refusal_at(1), Some(Refusal::AlreadyInPool));
    assert_eq!(verdict.refusal_at(0), None);
    // The typed form is passed as an object, untouched.
    let typed = Submission::typed(json!({ "format": 1 })).unwrap();
    let call = api.submit(&[typed]).unwrap();
    let body: Value = serde_json::from_str(call.request().body().unwrap()).unwrap();
    assert_eq!(
        body["transactions"],
        json!([{ "transaction": { "format": 1 } }])
    );
}

#[test]
fn every_refusal_the_specification_lists_is_a_typed_value() {
    let api = api();
    let call = api.submit(&thirteen()).unwrap();
    let verdict = call
        .decode(&answer("transaction-submit.refusals.answer.json"))
        .unwrap();
    loses_nothing("transaction-submit.refusals.answer.json", &verdict);
    // The eight pool refusals inside `invalid`, in the order of the specification's table.
    let listed = [
        (Refusal::AlreadyInPool, "already_in_pool", false),
        (Refusal::AlreadyConfirmed, "already_confirmed", false),
        (Refusal::ValidatorOffline, "validator_offline", false),
        (Refusal::HolderPending, "holder_pending", false),
        (Refusal::ClaimPending, "claim_pending", false),
        (Refusal::PoolDisabled, "pool_disabled", false),
        (Refusal::VerifierUnavailable, "verifier_unavailable", true),
        (Refusal::ViewUnavailable, "view_unavailable", true),
    ];
    for (offset, (refusal, code, again)) in listed.iter().enumerate() {
        let index = u32::try_from(offset + 1).unwrap();
        let got = verdict.refusal_at(index).unwrap();
        assert_eq!(&got, refusal, "{code}");
        assert_eq!(got.code(), *code);
        assert_eq!(Refusal::from_code(code), *refusal);
        assert_eq!(got.send_again_later(), *again, "{code}");
        // The error inside is code 3000, never a retriable one.
        let error = &verdict.invalid[offset].error;
        assert_eq!(
            (error.code, error.message.as_str(), error.retriable),
            (3000, "transaction_refused", false)
        );
    }
    // The rules of the transaction keep the node's own code.
    assert_eq!(
        verdict.refusal_at(9),
        Some(Refusal::Rule("bad_nonce".into()))
    );
    assert_eq!(
        verdict.refusal_at(10),
        Some(Refusal::Rule("fee_too_low".into()))
    );
    assert!(!verdict.refusal_at(9).unwrap().send_again_later());
    // The two reasons of `excess`; both say to try again later.
    assert_eq!(
        verdict.excess_reason(&tx("d1")),
        Some(ExcessReason::PoolFull)
    );
    assert_eq!(
        verdict.excess_reason(&tx("d2")),
        Some(ExcessReason::SenderPoolLimit)
    );
    assert_eq!(verdict.excess_reason(&tx("ee")), None);
}

#[test]
fn http_status_and_the_answer_must_agree() {
    let api = api();
    let two = pair();
    // 422: none was accepted.
    let none = Response::new(422, bytes("transaction-submit.none-accepted.answer.json"));
    let verdict = api.submit(&two).unwrap().decode(&none).unwrap();
    assert!(!verdict.any_accepted());
    loses_nothing("transaction-submit.none-accepted.answer.json", &verdict);
    assert_eq!(verdict.refusal_at(0), Some(Refusal::AlreadyConfirmed));
    // A 200 with nothing accepted, and a 422 with something accepted, break that rule.
    let wrong_ok = Response::new(200, bytes("transaction-submit.none-accepted.answer.json"));
    bad(api.submit(&two).unwrap().decode(&wrong_ok));
    let wrong_unprocessable = Response::new(422, bytes("transaction-submit.answer.json"));
    bad(api.submit(&two).unwrap().decode(&wrong_unprocessable));
    // An index the request did not have (the example refuses the second of two).
    let one = [Submission::signed(&[1]).unwrap()];
    bad(api
        .submit(&one)
        .unwrap()
        .decode(&answer("transaction-submit.answer.json")));
    // More verdicts than submissions.
    bad(api
        .submit(&one)
        .unwrap()
        .decode(&answer("transaction-submit.refusals.answer.json")));
    // A pool reason in the wrong list, and a broadcast of what was not accepted.
    let reason_in_invalid = edited("transaction-submit.answer.json", |document| {
        document["invalid"][0]["error"]["details"]["refusal"] = json!("pool_full");
    });
    bad(api.submit(&two).unwrap().decode(&reason_in_invalid));
    let ghost = edited("transaction-submit.answer.json", |document| {
        document["broadcast"] = json!([{ "hash": "cc".repeat(32) }]);
    });
    bad(api.submit(&two).unwrap().decode(&ghost));
}

#[test]
fn a_submission_answer_gives_one_verdict_for_each_transaction() {
    let api = api();
    let one = [Submission::signed(&[1]).unwrap()];
    let two = pair();
    let pooled = TransactionIdentifier {
        hash: Hash32::from_hex(POOL_TX).unwrap(),
    };

    // Two submissions with only one accepted verdict: missing verdict is refused.
    let missing = json!({
        "accepted": [{ "hash": POOL_TX }],
        "broadcast": [{ "hash": POOL_TX }],
        "excess": [],
        "invalid": [],
    });
    bad(api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(200, missing.to_string())));

    // One submission with zero verdicts (empty HTTP 422) is refused.
    let empty = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [],
        "invalid": [],
    });
    bad(api
        .submit(&one)
        .unwrap()
        .decode(&Response::new(422, empty.to_string())));

    // Two submissions with only one invalid entry: missing verdict is refused.
    let short_422 = edited("transaction-submit.none-accepted.answer.json", |doc| {
        doc["excess"] = json!([]);
    });
    bad(api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(422, short_422.body().to_vec())));

    // The same valid transaction submitted twice while the pool is full gets two excess entries
    // naming its hash (as the node answers without deduplicating `excess`).
    let duplicate_excess = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [
            { "transaction_identifier": { "hash": POOL_TX }, "reason": "pool_full" },
            { "transaction_identifier": { "hash": POOL_TX }, "reason": "pool_full" },
        ],
        "invalid": [],
    });
    let verdict = api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(422, duplicate_excess.to_string()))
        .unwrap();
    assert_eq!(verdict.excess.len(), 2);
    assert_eq!(verdict.excess_reason(&pooled), Some(ExcessReason::PoolFull));

    // A duplicate in the same batch can still appear in `accepted` and in `invalid`
    // (`already_in_pool`).
    let accepted_and_duplicate = api
        .submit(&two)
        .unwrap()
        .decode(&answer("transaction-submit.answer.json"))
        .unwrap();
    assert!(accepted_and_duplicate.is_accepted(&pooled));
    assert_eq!(
        accepted_and_duplicate.refusal_at(1),
        Some(Refusal::AlreadyInPool)
    );
}

#[test]
fn a_transaction_twice_in_one_submission_may_get_two_different_verdicts() {
    let api = api();
    let of = |ids: &[u8]| -> Vec<Submission> {
        ids.iter()
            .map(|id| Submission::signed(&[*id, 1]).unwrap())
            .collect()
    };
    let (x, y) = ("aa".repeat(32), "bb".repeat(32));
    let refused = |index: u32, hash: &str, refusal: &str| {
        json!({
            "index": index,
            "transaction_identifier": { "hash": hash },
            "error": {
                "code": 3000,
                "message": "transaction_refused",
                "retriable": false,
                "details": { "refusal": refusal },
            },
        })
    };

    // X has nonce 2 and Y nonce 1: X is refused, Y is admitted, and then X is admitted.
    let later = json!({
        "accepted": [{ "hash": y }, { "hash": x }],
        "broadcast": [{ "hash": y }, { "hash": x }],
        "excess": [],
        "invalid": [refused(0, &x, "bad_nonce")],
    });
    let later = Response::new(200, later.to_string());
    let verdict = api.submit(&of(&[1, 2, 1])).unwrap().decode(&later).unwrap();
    assert_eq!(verdict.accepted.len(), 2);
    assert_eq!(
        verdict.refusal_at(0),
        Some(Refusal::Rule("bad_nonce".into()))
    );
    // The same answer to three different transactions contradicts itself.
    bad(api.submit(&of(&[1, 2, 3])).unwrap().decode(&later));

    // A full pool: X finds no room, and is admitted the second time.
    let room = json!({
        "accepted": [{ "hash": x }],
        "broadcast": [{ "hash": x }],
        "excess": [{ "transaction_identifier": { "hash": x }, "reason": "pool_full" }],
        "invalid": [],
    });
    let room = Response::new(200, room.to_string());
    assert!(api.submit(&of(&[1, 1])).unwrap().decode(&room).is_ok());
    bad(api.submit(&of(&[1, 2])).unwrap().decode(&room));

    // A verdict for each submission is needed all the same.
    let missing = json!({
        "accepted": [{ "hash": y }],
        "broadcast": [{ "hash": y }],
        "excess": [],
        "invalid": [refused(0, &x, "bad_nonce")],
    });
    bad(api
        .submit(&of(&[1, 2, 1]))
        .unwrap()
        .decode(&Response::new(200, missing.to_string())));
}

#[test]
fn a_submission_answer_refuses_contradictory_verdicts_for_the_same_transaction() {
    let api = api();
    let two = pair();
    let three: Vec<Submission> = (0u8..3)
        .map(|n| Submission::signed(&[n, 1]).unwrap())
        .collect();
    let hash_a = "aa".repeat(32);
    let hash_b = "bb".repeat(32);
    let hash_c = "cc".repeat(32);
    let invalid_entry = |index: u32, hash: &str, refusal: &str| {
        json!({
            "index": index,
            "transaction_identifier": { "hash": hash },
            "error": {
                "code": 3000,
                "message": "transaction_refused",
                "retriable": false,
                "details": { "refusal": refusal },
            },
        })
    };

    // Accepted and refused at index 0 with `bad_nonce`: one transaction gets two verdicts and
    // the second transaction gets none.
    let accepted_and_bad_nonce_at_0 = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [],
        "invalid": [invalid_entry(0, &hash_a, "bad_nonce")],
    });
    bad(api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(200, accepted_and_bad_nonce_at_0.to_string())));

    // Accepted and refused at index 1 with any non-duplicate refusal.
    for refusal in [
        "bad_nonce",
        "fee_too_low",
        "already_confirmed",
        "holder_pending",
    ] {
        let answer = json!({
            "accepted": [{ "hash": hash_a }],
            "broadcast": [{ "hash": hash_a }],
            "excess": [],
            "invalid": [invalid_entry(1, &hash_a, refusal)],
        });
        bad(api
            .submit(&two)
            .unwrap()
            .decode(&Response::new(200, answer.to_string())));
    }

    // Accepted and `already_in_pool` at index 0: nothing preceded index 0 to admit it first.
    let dup_at_zero = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [],
        "invalid": [invalid_entry(0, &hash_a, "already_in_pool")],
    });
    bad(api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(200, dup_at_zero.to_string())));

    // Three submissions: index 0 is invalid (another tx) and index 1 is `already_in_pool` for X,
    // leaving only index 2 for X's acceptance (after the duplicate).
    let dup_before_acceptance = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [],
        "invalid": [
            invalid_entry(0, &hash_b, "bad_nonce"),
            invalid_entry(1, &hash_a, "already_in_pool"),
        ],
    });
    bad(api
        .submit(&three)
        .unwrap()
        .decode(&Response::new(200, dup_before_acceptance.to_string())));

    // Three submissions: `accepted` is `[B, A]` in request order and index 1 is `already_in_pool`
    // for A, so only index 0 preceded index 1 (not enough slots for both B and A before index 1).
    let dup_before_second_accepted = json!({
        "accepted": [{ "hash": hash_b }, { "hash": hash_a }],
        "broadcast": [{ "hash": hash_b }, { "hash": hash_a }],
        "excess": [],
        "invalid": [invalid_entry(1, &hash_a, "already_in_pool")],
    });
    bad(api
        .submit(&three)
        .unwrap()
        .decode(&Response::new(200, dup_before_second_accepted.to_string())));

    // Same transaction in both `excess` and `invalid` (`bad_nonce`).
    let excess_and_bad_nonce = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [{ "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" }],
        "invalid": [invalid_entry(0, &hash_a, "bad_nonce")],
    });
    bad(api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(422, excess_and_bad_nonce.to_string())));

    // Same transaction in `excess` and `invalid` (`already_in_pool`) with nothing accepted:
    // nothing could have admitted and then displaced it in the same batch.
    let excess_and_dup_none_accepted = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [{ "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" }],
        "invalid": [invalid_entry(1, &hash_a, "already_in_pool")],
    });
    bad(api.submit(&two).unwrap().decode(&Response::new(
        422,
        excess_and_dup_none_accepted.to_string(),
    )));

    // `sender_pool_limit` never evicts an earlier-admitted transaction, so it cannot pair with
    // `already_in_pool` for the same transaction.
    let sender_limit_and_dup = json!({
        "accepted": [{ "hash": hash_b }],
        "broadcast": [{ "hash": hash_b }],
        "excess": [{ "transaction_identifier": { "hash": hash_a }, "reason": "sender_pool_limit" }],
        "invalid": [invalid_entry(1, &hash_a, "already_in_pool")],
    });
    bad(api
        .submit(&three)
        .unwrap()
        .decode(&Response::new(200, sender_limit_and_dup.to_string())));

    // Displaced-repeat `already_in_pool` at index 0 (no prior slot to admit) or at index 2 (no
    // later slot for an accepted transaction to evict it).
    for bad_index in [0_u32, 2] {
        let bad_slot = json!({
            "accepted": [{ "hash": hash_b }],
            "broadcast": [{ "hash": hash_b }],
            "excess": [{ "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" }],
            "invalid": [invalid_entry(bad_index, &hash_a, "already_in_pool")],
        });
        bad(api
            .submit(&three)
            .unwrap()
            .decode(&Response::new(200, bad_slot.to_string())));
    }

    // Same transaction in both `accepted` and `excess`.
    let accepted_and_excess = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [{ "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" }],
        "invalid": [],
    });
    bad(api
        .submit(&two)
        .unwrap()
        .decode(&Response::new(200, accepted_and_excess.to_string())));

    // Unrelated third hash in `accepted` still works when `invalid` names a different hash.
    let unrelated_ok = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [],
        "invalid": [invalid_entry(0, &hash_c, "bad_nonce")],
    });
    assert!(
        api.submit(&two)
            .unwrap()
            .decode(&Response::new(200, unrelated_ok.to_string()))
            .is_ok()
    );
}

#[test]
fn node_answers_for_repeated_transactions_excess_and_partial_refusals_stay_readable() {
    let api = api();
    let batch = |n: usize| -> Vec<Submission> {
        (0..n)
            .map(|i| Submission::signed(&[u8::try_from(i).unwrap(), 9]).unwrap())
            .collect()
    };
    let hash_a = "aa".repeat(32);
    let hash_b = "bb".repeat(32);
    let hash_c = "cc".repeat(32);
    let id_a = tx("aa");
    let id_b = tx("bb");
    let invalid_entry = |index: u32, hash: Option<&str>, refusal: &str| {
        let mut object = json!({
            "index": index,
            "error": {
                "code": 3000,
                "message": "transaction_refused",
                "retriable": false,
                "details": { "refusal": refusal },
            },
        });
        if let Some(hash) = hash {
            object["transaction_identifier"] = json!({ "hash": hash });
        }
        object
    };

    // Repeated valid transaction: `[X, X, X]` -> accepted once, `already_in_pool` for each repeat.
    let triple_repeat = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [],
        "invalid": [
            invalid_entry(1, Some(&hash_a), "already_in_pool"),
            invalid_entry(2, Some(&hash_a), "already_in_pool"),
        ],
    });
    let verdict = api
        .submit(&batch(3))
        .unwrap()
        .decode(&Response::new(200, triple_repeat.to_string()))
        .unwrap();
    assert!(verdict.is_accepted(&id_a));
    assert_eq!(verdict.refusal_at(1), Some(Refusal::AlreadyInPool));
    assert_eq!(verdict.refusal_at(2), Some(Refusal::AlreadyInPool));

    // Repeated valid transaction preceded by an invalid entry: `[bad, X, X]`.
    let invalid_then_repeat = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [],
        "invalid": [
            invalid_entry(0, None, "bad_hex"),
            invalid_entry(2, Some(&hash_a), "already_in_pool"),
        ],
    });
    let verdict = api
        .submit(&batch(3))
        .unwrap()
        .decode(&Response::new(200, invalid_then_repeat.to_string()))
        .unwrap();
    assert!(verdict.is_accepted(&id_a));
    assert_eq!(verdict.refusal_at(0), Some(Refusal::Rule("bad_hex".into())));
    assert_eq!(verdict.refusal_at(2), Some(Refusal::AlreadyInPool));

    // Repeated transaction already in pool, already confirmed, or rule-refused (`[X, X]`, 422).
    for (first_refusal, second_refusal) in [
        ("already_in_pool", "already_in_pool"),
        ("already_confirmed", "already_confirmed"),
        ("bad_nonce", "bad_nonce"),
        ("bad_nonce", "view_unavailable"),
    ] {
        let repeated_invalid = json!({
            "accepted": [],
            "broadcast": [],
            "excess": [],
            "invalid": [
                invalid_entry(0, Some(&hash_a), first_refusal),
                invalid_entry(1, Some(&hash_a), second_refusal),
            ],
        });
        let verdict = api
            .submit(&batch(2))
            .unwrap()
            .decode(&Response::new(422, repeated_invalid.to_string()))
            .unwrap();
        assert!(!verdict.any_accepted());
        assert_eq!(
            verdict.refusal_at(0),
            Some(Refusal::from_code(first_refusal))
        );
        assert_eq!(
            verdict.refusal_at(1),
            Some(Refusal::from_code(second_refusal))
        );
    }

    // Repeated undecodable transaction (`[bad, bad]`, 422, `transaction_identifier` absent).
    let repeated_undecodable = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [],
        "invalid": [
            invalid_entry(0, None, "bad_json"),
            invalid_entry(1, None, "bad_json"),
        ],
    });
    let verdict = api
        .submit(&batch(2))
        .unwrap()
        .decode(&Response::new(422, repeated_undecodable.to_string()))
        .unwrap();
    assert_eq!(verdict.invalid.len(), 2);
    assert!(
        verdict
            .invalid
            .iter()
            .all(|e| e.transaction_identifier.is_none())
    );

    // Repeated valid transaction hitting `sender_pool_limit` (`[X, X]`, 422).
    let repeated_sender_limit = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [
            { "transaction_identifier": { "hash": hash_a }, "reason": "sender_pool_limit" },
            { "transaction_identifier": { "hash": hash_a }, "reason": "sender_pool_limit" },
        ],
        "invalid": [],
    });
    let verdict = api
        .submit(&batch(2))
        .unwrap()
        .decode(&Response::new(422, repeated_sender_limit.to_string()))
        .unwrap();
    assert_eq!(verdict.excess.len(), 2);
    assert_eq!(
        verdict.excess_reason(&id_a),
        Some(ExcessReason::SenderPoolLimit)
    );

    // Repeated transaction admitted at 0, duplicated as `already_in_pool` at 1, then displaced
    // for pool room by Y at 2 (`[X, X, Y]`, 200).
    let repeat_displaced_for_room = json!({
        "accepted": [{ "hash": hash_b }],
        "broadcast": [{ "hash": hash_b }],
        "excess": [{ "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" }],
        "invalid": [invalid_entry(1, Some(&hash_a), "already_in_pool")],
    });
    let verdict = api
        .submit(&batch(3))
        .unwrap()
        .decode(&Response::new(200, repeat_displaced_for_room.to_string()))
        .unwrap();
    assert!(verdict.is_accepted(&id_b));
    assert_eq!(verdict.excess_reason(&id_a), Some(ExcessReason::PoolFull));
    assert_eq!(verdict.refusal_at(1), Some(Refusal::AlreadyInPool));

    // Repeated transaction admitted at 0, duplicated at 1, then displaced by holder / replacement
    // at 2 (`[X, X, Y]`, 200): both entries for X end in `invalid`.
    for cause in ["holder_pending", "nonce_reserved", "escrow_claim_pending"] {
        let repeat_displaced_invalid = json!({
            "accepted": [{ "hash": hash_b }],
            "broadcast": [{ "hash": hash_b }],
            "excess": [],
            "invalid": [
                invalid_entry(0, Some(&hash_a), cause),
                invalid_entry(1, Some(&hash_a), "already_in_pool"),
            ],
        });
        let verdict = api
            .submit(&batch(3))
            .unwrap()
            .decode(&Response::new(200, repeat_displaced_invalid.to_string()))
            .unwrap();
        assert!(verdict.is_accepted(&id_b));
        assert_eq!(verdict.refusal_at(0), Some(Refusal::from_code(cause)));
        assert_eq!(verdict.refusal_at(1), Some(Refusal::AlreadyInPool));
    }

    // Repeated transaction admitted at 0, displaced for room by Y at 1, and sent again at 2
    // (`[X, Y, X]`, 200): Y accepted, two `pool_full` excess entries for X.
    let displaced_then_repeated = json!({
        "accepted": [{ "hash": hash_b }],
        "broadcast": [{ "hash": hash_b }],
        "excess": [
            { "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" },
            { "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" },
        ],
        "invalid": [],
    });
    let verdict = api
        .submit(&batch(3))
        .unwrap()
        .decode(&Response::new(200, displaced_then_repeated.to_string()))
        .unwrap();
    assert!(verdict.is_accepted(&id_b));
    assert_eq!(verdict.excess.len(), 2);

    // Distinct transactions: all excess with mixed reasons (422).
    let all_excess = json!({
        "accepted": [],
        "broadcast": [],
        "excess": [
            { "transaction_identifier": { "hash": hash_a }, "reason": "pool_full" },
            { "transaction_identifier": { "hash": hash_b }, "reason": "sender_pool_limit" },
        ],
        "invalid": [],
    });
    let verdict = api
        .submit(&batch(2))
        .unwrap()
        .decode(&Response::new(422, all_excess.to_string()))
        .unwrap();
    assert_eq!(verdict.excess_reason(&id_a), Some(ExcessReason::PoolFull));
    assert_eq!(
        verdict.excess_reason(&id_b),
        Some(ExcessReason::SenderPoolLimit)
    );

    // Partial refusal: accepted + excess (200), including batch-internal room displacement.
    let accepted_and_excess = json!({
        "accepted": [{ "hash": hash_a }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [{ "transaction_identifier": { "hash": hash_b }, "reason": "sender_pool_limit" }],
        "invalid": [],
    });
    let verdict = api
        .submit(&batch(2))
        .unwrap()
        .decode(&Response::new(200, accepted_and_excess.to_string()))
        .unwrap();
    assert!(verdict.is_accepted(&id_a));
    assert_eq!(
        verdict.excess_reason(&id_b),
        Some(ExcessReason::SenderPoolLimit)
    );

    // Partial refusal: accepted (subset broadcast) + excess + undecodable invalid (200).
    let partial_mixed = json!({
        "accepted": [{ "hash": hash_a }, { "hash": hash_b }],
        "broadcast": [{ "hash": hash_a }],
        "excess": [{ "transaction_identifier": { "hash": hash_c }, "reason": "pool_full" }],
        "invalid": [invalid_entry(3, None, "bad_json")],
    });
    let verdict = api
        .submit(&batch(4))
        .unwrap()
        .decode(&Response::new(200, partial_mixed.to_string()))
        .unwrap();
    assert_eq!(verdict.accepted.len(), 2);
    assert_eq!(verdict.broadcast.len(), 1);
    assert_eq!(verdict.excess.len(), 1);
    assert_eq!(
        verdict.refusal_at(3),
        Some(Refusal::Rule("bad_json".into()))
    );
}

#[test]
fn a_node_that_is_behind_refuses_the_whole_request() {
    let api = api();
    let behind = Response::new(503, bytes("error-node-syncing.answer.json"));
    let error = node_error(api.submit(&thirteen()).unwrap().decode(&behind));
    assert_eq!(
        (error.code, error.retriable),
        (ErrorCode::NodeSyncing, true)
    );
    assert!(Error::Node(error).is_retryable());
    let unavailable = json!({ "code": 6001, "message": "unavailable", "retriable": true });
    let error = node_error(
        api.submit(&thirteen())
            .unwrap()
            .decode(&Response::new(503, unavailable.to_string())),
    );
    assert_eq!(error.code, ErrorCode::Unavailable);
}

#[test]
fn the_limits_of_a_submission_are_the_specifications() {
    let api = api();
    assert!(api.submit(&[]).is_err());
    let one = Submission::signed(&[1]).unwrap();
    assert!(api.submit(&vec![one.clone(); 40]).is_ok());
    assert!(api.submit(&vec![one.clone(); 41]).is_err());
    assert!(Submission::signed(&[]).is_err());
    assert!(Submission::typed(json!([1])).is_err());
}

#[test]
fn key_records_follow_what_was_asked() {
    let api = api();
    let id = ValidatorId::Name("exampleval".into());
    // The relay sends keys that were not asked for.
    bad(api
        .validator(&id, false)
        .unwrap()
        .decode(&answer("validator.full.answer.json")));
    // The pending key names the round it becomes active in; the others do not.
    let no_round = edited("validator.full.answer.json", |document| {
        document["validator"]["keys"]["pending_consensus"]
            .as_object_mut()
            .unwrap()
            .remove("active_from_round");
    });
    bad(api.validator(&id, true).unwrap().decode(&no_round));
    let stray_round = edited("validator.full.answer.json", |document| {
        document["validator"]["keys"]["node"]["active_from_round"] = json!(3);
    });
    bad(api.validator(&id, true).unwrap().decode(&stray_round));
}

#[test]
fn the_error_inside_a_refusal_is_the_tables() {
    let api = api();
    let two = pair();
    let mut calls = Vec::new();
    for edit in [
        |document: &mut Value| document["invalid"][0]["error"]["retriable"] = json!(true),
        |document: &mut Value| document["invalid"][0]["error"]["details"]["index"] = json!(7),
    ] {
        calls.push(edited("transaction-submit.answer.json", edit));
    }
    for response in calls {
        bad(api.submit(&two).unwrap().decode(&response));
    }
    // A 422 that is a node error matching 422 keeps the node's code; a mismatched code is bad.
    let refused =
        json!({ "code": 3000, "message": "transaction_refused", "retriable": false }).to_string();
    let error = node_error(
        api.submit(&two)
            .unwrap()
            .decode(&Response::new(422, refused)),
    );
    assert_eq!(error.code, ErrorCode::TransactionRefused);
    let edge = json!({ "code": 6001, "message": "unavailable", "retriable": true }).to_string();
    bad(api.submit(&two).unwrap().decode(&Response::new(422, edge)));
    // An index inside the details that is the entry's own is fine.
    let own = edited("transaction-submit.answer.json", |document| {
        document["invalid"][0]["error"]["details"]["index"] = json!(1);
    });
    assert!(api.submit(&two).unwrap().decode(&own).is_ok());
}

#[test]
fn a_round_names_its_current_round_only_when_it_is_not_found() {
    let api = api();
    let other = json!({ "code": 6000, "message": "internal_error", "retriable": false,
        "details": { "current_round": 5 } })
    .to_string();
    let error = node_error(
        api.round_validators(None)
            .unwrap()
            .decode(&Response::new(500, other)),
    );
    assert_eq!(error.current_round, None);
    // A forging position is an index below the number of seats.
    let beyond = edited("round-validators.answer.json", |document| {
        document["validators"][0]["forging_position"] = json!(1);
    });
    bad(api.round_validators(None).unwrap().decode(&beyond));
}

#[test]
fn validator_list_orders_ranked_actives_first_and_all_others_by_name() {
    let api = api();
    let template = value("validator-list.answer.json")["validators"][0].clone();
    let make = |name: &str, status: &str, rank: Option<u32>, seated: bool| {
        let mut entry = template.clone();
        entry["name"] = json!(name);
        entry["status"] = json!(status);
        entry["ranking"]["seated"] = json!(seated);
        if let Some(rank) = rank {
            entry["ranking"]["rank"] = json!(rank);
        } else {
            entry["ranking"].as_object_mut().unwrap().remove("rank");
        }
        entry
    };
    let page = |entries: Vec<Value>| {
        let count = entries.len();
        edited("validator-list.answer.json", |document| {
            document["validators"] = Value::Array(entries);
            document["total_count"] = json!(count);
        })
    };

    // Node sort key (`validators.rs`): active with snapshot rank first by rank, then all others
    // (resigned even if carrying a snapshot rank, and newly active without a rank) together by name.
    let ranked = make("rankedone", "active", Some(1), true);
    let resigned_with_rank = make("goneaway", "resigned_temporary", Some(2), true);
    let unranked_active = make("newcomer", "active", None, false);
    let resigned_permanent = make("zretired", "resigned_permanent", None, false);

    let valid = page(vec![
        ranked.clone(),
        resigned_with_rank.clone(),
        unranked_active.clone(),
        resigned_permanent.clone(),
    ]);
    let decoded = api
        .validator_list(&[], Paging::first(), false)
        .decode(&valid)
        .unwrap();
    let names: Vec<&str> = decoded.validators.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["rankedone", "goneaway", "newcomer", "zretired"]);

    // Two unranked actives sort by name; reversing them is refused.
    let alpha = make("alphaactive", "active", None, false);
    let beta = make("betaactive", "active", None, false);
    assert!(
        api.validator_list(&[], Paging::first(), false)
            .decode(&page(vec![alpha.clone(), beta.clone()]))
            .is_ok()
    );
    bad(api
        .validator_list(&[], Paging::first(), false)
        .decode(&page(vec![beta, alpha])));

    // Putting an unranked active ahead of a ranked active or reversing unranked names is refused.
    bad(api
        .validator_list(&[], Paging::first(), false)
        .decode(&page(vec![unranked_active.clone(), ranked.clone()])));
    bad(api
        .validator_list(&[], Paging::first(), false)
        .decode(&page(vec![
            ranked.clone(),
            unranked_active,
            resigned_with_rank,
        ])));
    // Reversing ranked actives is refused.
    let ranked_two = make("rankedtwo", "active", Some(2), true);
    bad(api
        .validator_list(&[], Paging::first(), false)
        .decode(&page(vec![ranked_two, ranked])));
}

#[test]
fn voters_of_equal_weight_are_ordered_by_address_bytes() {
    let api = api();
    let id = ValidatorId::Name("exampleval".into());
    // Real Bech32m addresses whose byte order ('q'=0 < 'w'=14 < 'c'=24 < '7'=30) differs from
    // ASCII order ('7' < 'c' < 'q' < 'w').
    let voter_q = "tice1qqqsyqcyq5rqwzqfpg9scrgwpugpzysnzs23v9ccrydpk8qarc0sfws6vj";
    let voter_w = "tice1wehryftvx7hd6wgmx846x6u562f4gq6lzeupy0uxvnasz0rnkujqg27fry";
    let voter_c = "tice1clkfm76tejny4mk93mwzu7pstkxtc90j6tcnsv0cwkz9tu9kn7nqz9jaye";
    let voter_7 = VALIDATOR;

    let make_page = |addresses: &[&str], weight: &str| {
        edited("validator-voters.answer.json", |document| {
            let voters: Vec<Value> = addresses
                .iter()
                .map(|address| {
                    json!({
                        "address": address,
                        "balance": "1000000000000000000000",
                        "basis_points": 500,
                        "weight": weight,
                        "counts": true
                    })
                })
                .collect();
            document["total_count"] = json!(voters.len());
            document["voters"] = Value::Array(voters);
        })
    };

    // Equal positive weight and equal zero weight both follow byte order.
    for weight in ["50000000000000000000", "0"] {
        let valid = make_page(&[voter_q, voter_w, voter_c, voter_7], weight);
        let decoded = api
            .validator_voters(&id, Paging::first())
            .unwrap()
            .decode(&valid)
            .unwrap();
        let addresses: Vec<&str> = decoded.voters.iter().map(|v| v.address.as_str()).collect();
        assert_eq!(addresses, [voter_q, voter_w, voter_c, voter_7]);
    }

    // ASCII order ('c' before 'q') disagrees with byte order and is refused.
    let ascii_order = make_page(&[voter_c, voter_q], "50000000000000000000");
    bad(api
        .validator_voters(&id, Paging::first())
        .unwrap()
        .decode(&ascii_order));

    // Duplicate equal-weight voter (even with a differing checksum tail) is refused.
    let dup = make_page(&[voter_q, voter_q], "50000000000000000000");
    bad(api
        .validator_voters(&id, Paging::first())
        .unwrap()
        .decode(&dup));
    let same_data_other_checksum = format!("{}pppppp", &voter_q[..voter_q.len() - 6]);
    let fake_tie = make_page(
        &[voter_q, &same_data_other_checksum],
        "50000000000000000000",
    );
    bad(api
        .validator_voters(&id, Paging::first())
        .unwrap()
        .decode(&fake_tie));
}

#[test]
fn validator_answers_keep_vote_offline_release_resignation_and_within_cutoff() {
    let api = api();
    let by_name = ValidatorId::Name("exampleval".into());

    // `/validator` with all four fields populated (`api.md` section 4.14).
    let mut one_doc = value("validator.answer.json");
    one_doc["validator"]["ranking"]["within_cutoff"] = json!(true);
    one_doc["validator"]["attestation"]["release"] = json!("v0.2.0-testnet.1");
    one_doc["validator"]["vote_offline"] = json!(true);
    let one = api
        .validator(&by_name, false)
        .unwrap()
        .decode(&Response::new(200, one_doc.to_string()))
        .unwrap();
    assert_eq!(serde_json::to_value(&one).unwrap(), one_doc);
    assert_eq!(one.validator.ranking.within_cutoff, Some(true));
    assert_eq!(
        one.validator
            .attestation
            .as_ref()
            .unwrap()
            .release
            .as_deref(),
        Some("v0.2.0-testnet.1")
    );
    assert_eq!(one.validator.vote_offline, Some(true));

    // `/validator/list` with automatic resignations carrying both integer and null
    // `earliest_revoke_height` (`state_read.rs:add_resignation`).
    let mut list_doc = value("validator-list.answer.json");
    list_doc["validators"][0]["ranking"]["within_cutoff"] = json!(true);
    list_doc["validators"][0]["attestation"]["release"] = json!("v0.2.0-testnet.1");
    list_doc["validators"][0]["vote_offline"] = json!(false);

    let mut auto_with_height = value("validator.answer.json")["validator"].clone();
    auto_with_height["name"] = json!("quietone");
    auto_with_height["status"] = json!("resigned_temporary");
    auto_with_height["resignation"] = json!({
        "reason": "inactivity",
        "height": 50,
        "last_inactive_round": 12,
        "earliest_revoke_height": 151
    });
    auto_with_height["ranking"] = json!({
        "round": 12,
        "within_cutoff": false,
        "seated": false,
        "vote_weight": "0",
        "voters": 0
    });
    auto_with_height
        .as_object_mut()
        .unwrap()
        .remove("attestation");
    auto_with_height["vote_offline"] = json!(true);

    let mut auto_with_null = auto_with_height.clone();
    auto_with_null["name"] = json!("quiettwo");
    auto_with_null["resignation"]["earliest_revoke_height"] = Value::Null;

    list_doc["validators"]
        .as_array_mut()
        .unwrap()
        .push(auto_with_height);
    list_doc["validators"]
        .as_array_mut()
        .unwrap()
        .push(auto_with_null);
    list_doc["total_count"] = json!(3);

    let list = api
        .validator_list(&[], Paging::first(), false)
        .decode(&Response::new(200, list_doc.to_string()))
        .unwrap();
    assert_eq!(serde_json::to_value(&list).unwrap(), list_doc);
    assert_eq!(
        list.validators[1].resignation,
        Some(ValidatorResignation {
            reason: "inactivity".to_owned(),
            height: 50,
            last_inactive_round: 12,
            earliest_revoke_height: Some(151),
        })
    );
    assert_eq!(
        list.validators[2].resignation,
        Some(ValidatorResignation {
            reason: "inactivity".to_owned(),
            height: 50,
            last_inactive_round: 12,
            earliest_revoke_height: None,
        })
    );

    // Legacy answers omitting all four fields still decode and do not invent them.
    let legacy = api
        .validator(&by_name, false)
        .unwrap()
        .decode(&answer("validator.answer.json"))
        .unwrap();
    loses_nothing("validator.answer.json", &legacy);

    // `within_cutoff` must agree with `seated` when both appear.
    let disagree = edited("validator.answer.json", |doc| {
        doc["validator"]["ranking"]["within_cutoff"] = json!(false);
    });
    bad(api.validator(&by_name, false).unwrap().decode(&disagree));

    // `resignation` requires `resigned_temporary`, non-empty reason, positive height and round,
    // and `earliest_revoke_height > height` when present.
    let valid_resign = json!({
        "reason": "inactivity",
        "height": 50,
        "last_inactive_round": 12,
        "earliest_revoke_height": 151
    });
    for edit in [
        Box::new(|doc: &mut Value| {
            doc["validator"]["resignation"] = valid_resign.clone();
        }) as Box<dyn FnOnce(&mut Value)>,
        Box::new(|doc: &mut Value| {
            doc["validator"]["status"] = json!("resigned_permanent");
            doc["validator"]["resignation"] = valid_resign.clone();
        }),
        Box::new(|doc: &mut Value| {
            doc["validator"]["status"] = json!("resigned_temporary");
            doc["validator"]["resignation"] = valid_resign.clone();
            doc["validator"]["resignation"]["height"] = json!(0);
        }),
        Box::new(|doc: &mut Value| {
            doc["validator"]["status"] = json!("resigned_temporary");
            doc["validator"]["resignation"] = valid_resign.clone();
            doc["validator"]["resignation"]["last_inactive_round"] = json!(0);
        }),
        Box::new(|doc: &mut Value| {
            doc["validator"]["status"] = json!("resigned_temporary");
            doc["validator"]["resignation"] = valid_resign.clone();
            doc["validator"]["resignation"]["earliest_revoke_height"] = json!(50);
        }),
        Box::new(|doc: &mut Value| {
            doc["validator"]["status"] = json!("resigned_temporary");
            doc["validator"]["resignation"] = valid_resign.clone();
            doc["validator"]["resignation"]["reason"] = json!("");
        }),
    ] {
        bad(api
            .validator(&by_name, false)
            .unwrap()
            .decode(&edited("validator.answer.json", edit)));
    }
}

#[test]
fn round_validators_keep_by_slot_fields() {
    let api = api();
    let key_id = "3c1f6a0e9b7d4852a1c0e6f3d97b2845e0a6c1d7f39b8e24056ad1c7f3e9b802";
    let mut by_slot = value("round-validators.answer.json");
    by_slot["validators"][0]["consensus_key_id"] = json!(key_id);
    by_slot["validators"][0]["vote_weight"] = json!("250000000000000000000");
    // On an enforced by-slot chain, `ranking_rank` can differ from seated `rank` (`round_slots.rs`).
    by_slot["validators"][0]["ranking_rank"] = json!(4);

    let decoded = api
        .round_validators(None)
        .unwrap()
        .decode(&Response::new(200, by_slot.to_string()))
        .unwrap();
    assert_eq!(serde_json::to_value(&decoded).unwrap(), by_slot);
    let seat = &decoded.validators[0];
    assert_eq!(seat.consensus_key_id, Hash32::from_hex(key_id));
    assert_eq!(seat.vote_weight, Some(250_000_000_000_000_000_000));
    assert_eq!(seat.ranking_rank, Some(4));

    // `ranking_rank` must be >= 1, and partial by-slot seat fields are refused.
    let mut zero_rank = by_slot.clone();
    zero_rank["validators"][0]["ranking_rank"] = json!(0);
    bad(api
        .round_validators(None)
        .unwrap()
        .decode(&Response::new(200, zero_rank.to_string())));

    let mut partial = by_slot.clone();
    partial["validators"][0]
        .as_object_mut()
        .unwrap()
        .remove("vote_weight");
    bad(api
        .round_validators(None)
        .unwrap()
        .decode(&Response::new(200, partial.to_string())));

    let mut bad_weight = by_slot;
    bad_weight["validators"][0]["vote_weight"] = json!("01");
    bad(api
        .round_validators(None)
        .unwrap()
        .decode(&Response::new(200, bad_weight.to_string())));
}
