//! The module's operations on real code: the same tests run natively and, under Node, inside
//! WebAssembly (`wasm-bindgen-test-runner`), so a secret-bearing answer is checked against the
//! code the browser runs and not against a mock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use iceroot_sdk::Profile;
use iceroot_sdk::profile::IdDevnetOptions;
use iceroot_sdk_wasm::ops;
use serde_json::{Value, json};

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test as test;

const PHRASE: &str = include_str!("data/devnet-phrase.txt");
const CONFIGURATION: &str = include_str!("data/configuration.json");
const FEES: &str = include_str!("data/fees.json");
const PASSWORD: &str = "correct horse battery";
const GENESIS: &str = "6c682c47c636de7d1f89ec1ee80caa9b669a260ecff1e40c0f63c7d7fc2f46f0";
/// The addresses of the genesis accounts 0, 1 and 2 of the devnet phrase (the last two are also
/// the donation addresses of the configuration the node serves).
const ADDRESSES: [&str; 3] = [
    "tice1a6tx5cs3yja4fnf2tya27kkkrn65f0yy6a3gjq9rxve2y2uvyzzs4j38de",
    "tice1xrrcjmrhxnpuf7c6sxm3g6p8gj87kfufdz22gu4ln36fefxdrmwq2cpjpk",
    "tice1agtt88gymt5gya9zpxkrn2r664mz8psp3eaef7lwfz44u8g8tfnqmmga4p",
];

fn profile() -> String {
    let profile = Profile::id_devnet(IdDevnetOptions {
        chain_id: Some("27668".to_owned()),
        genesis_hash: Some(GENESIS.to_owned()),
        ..IdDevnetOptions::default()
    })
    .unwrap();
    iceroot_sdk_bindings::profile::to_json(&profile)
}

fn unpinned() -> String {
    iceroot_sdk_bindings::profile::to_json(&Profile::id_devnet(IdDevnetOptions::default()).unwrap())
}

fn bytes(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn code(error: &iceroot_sdk_bindings::BindingError) -> &'static str {
    error.code()
}

/// The keystore of the fixture phrase at the web preset, written by the module.
fn sealed() -> Value {
    let mut phrase = bytes(PHRASE.trim());
    let mut password = bytes(PASSWORD);
    parse(&ops::wallet_seal_typed(&profile(), &mut phrase, &mut password).unwrap())
}

#[test]
fn the_fixture_phrase_gives_the_genesis_addresses_and_the_secrets_are_wiped() {
    let mut phrase = bytes(PHRASE.trim());
    let mut password = bytes(PASSWORD);
    let sealed = parse(&ops::wallet_seal_typed(&profile(), &mut phrase, &mut password).unwrap());
    // Both secrets were overwritten by the call.
    assert!(phrase.iter().all(|byte| *byte == 0));
    assert!(password.iter().all(|byte| *byte == 0));
    assert_eq!(sealed["address"], ADDRESSES[0]);
    let keystore = sealed["keystore"].as_str().unwrap();
    assert!(keystore.starts_with("irks:"));
    // At the web preset: 64 MiB, 4 passes, 4 lanes.
    let header = iceroot_sdk_bindings::keystore::keystore_inspect(
        &iceroot_sdk_bindings::keystore::keystore_dearmor(keystore).unwrap(),
    )
    .unwrap();
    let header = parse(&header);
    assert_eq!(header["memoryKib"], 64 * 1024);
    assert_eq!(header["iterations"], 4);
    assert_eq!(header["parallelism"], 4);

    let mut password = bytes(PASSWORD);
    let listed = ops::wallet_unlock(&profile(), keystore, &mut password, 3).unwrap();
    assert!(password.iter().all(|byte| *byte == 0));
    let listed = parse(&listed);
    for (index, expected) in ADDRESSES.iter().enumerate() {
        assert_eq!(listed[index]["address"], *expected);
    }
    // The answer holds handles, addresses and public keys: no word of the phrase, no password.
    let raw = listed.to_string();
    assert!(!raw.contains(PASSWORD));
    for word in PHRASE.split_whitespace() {
        if word.len() > 4 {
            assert!(!raw.contains(word), "a recovery word is in the answer");
        }
    }
    ops::lock().unwrap();
}

#[test]
fn a_wrong_password_has_one_stable_code_and_a_short_password_is_refused_on_every_write() {
    let sealed = sealed();
    let keystore = sealed["keystore"].as_str().unwrap().to_owned();
    let mut wrong = bytes("not the password!");
    let refused = ops::wallet_unlock(&profile(), &keystore, &mut wrong, 1).unwrap_err();
    assert_eq!(code(&refused), "WrongPasswordOrCorrupt");
    assert!(wrong.iter().all(|byte| *byte == 0));

    let short = || bytes("elevenchars");
    // Seal (typed), change, export and restore are the writes; each refuses 11 characters.
    let mut phrase = bytes(PHRASE.trim());
    let refused = ops::wallet_seal_typed(&profile(), &mut phrase, &mut short()).unwrap_err();
    assert_eq!(code(&refused), "InvalidPassword");
    let refused =
        ops::wallet_change_password(&profile(), &keystore, &mut bytes(PASSWORD), &mut short())
            .unwrap_err();
    assert_eq!(code(&refused), "InvalidPassword");
    let refused = ops::wallet_export(&keystore, &mut short()).unwrap_err();
    assert_eq!(code(&refused), "InvalidPassword");
    // A restore under a password of this wallet's rule moves nothing of a web keystore. The caller
    // stores what a restore returns, so a keystore that opens only under a short password is
    // refused at every preset, moved or not.
    let kept = parse(&ops::wallet_restore(&profile(), &keystore, &mut bytes(PASSWORD)).unwrap());
    assert_eq!(kept["moved"], false);
    assert_eq!(kept["keystore"], keystore);
    for preset in [
        iceroot_sdk::keystore::Preset::Web,
        iceroot_sdk::keystore::Preset::Mobile,
    ] {
        let params = format!(
            "{{\"memoryKib\":{},\"iterations\":{},\"parallelism\":{}}}",
            preset.params().memory_kib(),
            preset.params().iterations(),
            preset.params().parallelism()
        );
        let weak = iceroot_sdk_bindings::keystore::keystore_encrypt(
            &mut bytes(PHRASE.trim()),
            &mut short(),
            &params,
        )
        .unwrap();
        let weak = iceroot_sdk_bindings::keystore::keystore_armor(&weak);
        let mut password = short();
        let refused = ops::wallet_restore(&profile(), &weak, &mut password).unwrap_err();
        assert_eq!(code(&refused), "InvalidPassword");
        assert!(password.iter().all(|byte| *byte == 0));
    }
}

#[test]
fn change_password_and_export_open_with_the_new_password_only() {
    let sealed = sealed();
    let keystore = sealed["keystore"].as_str().unwrap().to_owned();
    let changed = parse(
        &ops::wallet_change_password(
            &profile(),
            &keystore,
            &mut bytes(PASSWORD),
            &mut bytes("another long password"),
        )
        .unwrap(),
    );
    assert_eq!(changed["address"], ADDRESSES[0]);
    let moved = changed["keystore"].as_str().unwrap().to_owned();
    assert_ne!(moved, keystore);
    let refused = ops::wallet_unlock(&profile(), &moved, &mut bytes(PASSWORD), 1).unwrap_err();
    assert_eq!(code(&refused), "WrongPasswordOrCorrupt");
    let listed = ops::wallet_unlock(&profile(), &moved, &mut bytes("another long password"), 1);
    assert_eq!(parse(&listed.unwrap())[0]["address"], ADDRESSES[0]);
    let exported = ops::wallet_export(&moved, &mut bytes("another long password")).unwrap();
    assert!(exported.starts_with("irks:"));
    ops::lock().unwrap();
}

#[test]
fn a_new_phrase_is_shown_once_verified_and_sealed_by_its_handle() {
    let handle = ops::phrase_new().unwrap();
    let words = ops::phrase_words(handle).unwrap();
    assert_eq!(words.split(|byte| *byte == b' ').count(), 24);
    assert_eq!(
        code(&ops::phrase_words(handle).unwrap_err()),
        "AlreadyShown"
    );
    // The retyped words verify; a wrong one does not, and a typed copy is overwritten.
    let mut typed = words.to_vec();
    assert!(ops::phrase_verify(handle, &mut typed).unwrap());
    assert!(typed.iter().all(|byte| *byte == 0));
    let mut wrong = bytes(PHRASE.trim());
    assert!(!ops::phrase_verify(handle, &mut wrong).unwrap());
    let sealed = parse(&ops::wallet_seal(&profile(), handle, &mut bytes(PASSWORD)).unwrap());
    // The phrase is spent by its keystore.
    assert_eq!(code(&ops::phrase_words(handle).unwrap_err()), "KeyReleased");
    // And the words come back only through the password: reveal gives the same 24 words.
    let again = ops::wallet_reveal(
        &profile(),
        sealed["keystore"].as_str().unwrap(),
        &mut bytes(PASSWORD),
        0,
        sealed["address"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(again.as_slice(), words.as_slice());
    // Another wallet's address refuses.
    let refused = ops::wallet_reveal(
        &profile(),
        sealed["keystore"].as_str().unwrap(),
        &mut bytes(PASSWORD),
        0,
        ADDRESSES[1],
    )
    .unwrap_err();
    assert_eq!(code(&refused), "WrongWallet");
}

/// A decoded answer for a prepared call, from a fixture body.
fn answer(call: &str, body: &str) -> String {
    let call = parse(call)["call"].as_u64().unwrap() as u32;
    let decoded = ops::call_decode(call, 200, "[]", body.as_bytes()).unwrap();
    ops::call_release(call).unwrap();
    decoded
}

/// A link accepted against the configuration fixture, with the fee schedule and the key of
/// account 0 held.
fn linked(profile: &str) -> (u32, u32, u32, u32) {
    let link = ops::link_new(profile, "devnet").unwrap();
    let call = ops::link_configuration(link).unwrap();
    let call = parse(&call)["call"].as_u64().unwrap() as u32;
    ops::link_accept(link, 200, "[]", CONFIGURATION.as_bytes()).unwrap();
    let _ = call;
    let fees = ops::link_prepare(link, "networkFees", "{}").unwrap();
    let fees = ops::fees_new(&answer(&fees, FEES)).unwrap();
    let listed = parse(
        &ops::wallet_unlock(
            profile,
            sealed()["keystore"].as_str().unwrap(),
            &mut bytes(PASSWORD),
            2,
        )
        .unwrap(),
    );
    let key = listed[0]["key"].as_u64().unwrap() as u32;
    let other = listed[1]["key"].as_u64().unwrap() as u32;
    (link, fees, key, other)
}

#[test]
fn a_transfer_is_previewed_confirmed_by_digest_signed_and_read_back() {
    let (link, fees, key, _) = linked(&profile());
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1000000000000000000" }]).to_string();
    let first = parse(&ops::draft_transfer(link, fees, key, "1", &outputs, Some("hello")).unwrap());
    let second = parse(&ops::draft_transfer(link, fees, key, "2", &outputs, None).unwrap());
    let preview = parse(first["preview"].as_str().unwrap());
    assert_eq!(preview["sender"], ADDRESSES[0]);
    assert_eq!(preview["nonce"], "1");
    assert_eq!(preview["memo"], "hello");
    assert_eq!(preview["kind"], "transfer");
    assert_eq!(preview["chainId"], "27668");
    assert_eq!(preview["genesisHash"], GENESIS);
    assert_eq!(preview["network"], "devnet");
    assert_eq!(
        preview["operation"]["outputs"][0]["amount"],
        "1000000000000000000"
    );
    // The confirmation of the first preview does not sign the second draft.
    let refused = ops::sign(
        second["draft"].as_u64().unwrap() as u32,
        first["digest"].as_str().unwrap(),
    )
    .unwrap_err();
    assert_eq!(code(&refused), "PreviewMismatch");
    // A made-up digest signs nothing either.
    let refused = ops::sign(first["draft"].as_u64().unwrap() as u32, &"0".repeat(64)).unwrap_err();
    assert_eq!(code(&refused), "PreviewMismatch");

    let signed = parse(
        &ops::sign(
            first["draft"].as_u64().unwrap() as u32,
            first["digest"].as_str().unwrap(),
        )
        .unwrap(),
    );
    assert_eq!(signed["id"], preview["id"]);
    // The summary read back from the signed bytes agrees with what was shown, and holds no
    // signature: nothing of the answer is long enough to be one.
    for member in ["id", "kind", "sender", "nonce", "fee", "memo", "operation"] {
        assert_eq!(signed["summary"][member], preview[member], "{member}");
    }
    let raw = signed.to_string();
    assert!(
        !raw.contains("\"signature\"") && !raw.contains("witness"),
        "{raw}"
    );
    assert!(raw.len() < 2000);
    // The draft was spent.
    let refused = ops::sign(
        first["draft"].as_u64().unwrap() as u32,
        first["digest"].as_str().unwrap(),
    )
    .unwrap_err();
    assert_eq!(code(&refused), "KeyReleased");

    // The submission is a request carrying the signed bytes, from the handle only.
    let request = ops::submit_request(link, signed["signed"].as_u64().unwrap() as u32).unwrap();
    let request = parse(&request);
    assert!(
        request["request"].to_string().len() > 6000,
        "a first transaction is large"
    );
    let refused = ops::link_prepare(link, "submit", "{\"transactions\":[\"00\"]}").unwrap_err();
    assert_eq!(code(&refused), "InvalidArgument");

    // A relay's answer that holds no verdict for this transaction is not a refusal of it: the
    // outcome stays unknown (`NoVerdict`), and the signed transaction is kept to be looked up.
    let held = request["call"].as_u64().unwrap() as u32;
    let other = "ab".repeat(32);
    let none =
        format!(r#"{{"accepted":[{{"hash":"{other}"}}],"broadcast":[],"excess":[],"invalid":[]}}"#);
    let silent = ops::submit_outcome(
        signed["signed"].as_u64().unwrap() as u32,
        held,
        200,
        "[]",
        none.as_bytes(),
    )
    .unwrap_err();
    assert_eq!(code(&silent), "NoVerdict", "{silent:?}");
    ops::lock().unwrap();
    // After a lock every number is refused.
    assert_eq!(code(&ops::sign(1, "x").unwrap_err()), "KeyReleased");
}

#[test]
fn a_transaction_the_relay_already_has_counts_as_sent_only_when_the_answer_names_it() {
    let (link, fees, key, _) = linked(&profile());
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1000000000000000000" }]).to_string();
    let other_hash = "ab".repeat(32);

    let sign_tx = |nonce: &str| {
        let drafted = parse(&ops::draft_transfer(link, fees, key, nonce, &outputs, None).unwrap());
        let signed = parse(
            &ops::sign(
                drafted["draft"].as_u64().unwrap() as u32,
                drafted["digest"].as_str().unwrap(),
            )
            .unwrap(),
        );
        let handle = signed["signed"].as_u64().unwrap() as u32;
        let id = signed["id"].as_str().unwrap().to_owned();
        let req = parse(&ops::submit_request(link, handle).unwrap());
        let call = req["call"].as_u64().unwrap() as u32;
        (handle, id, call)
    };

    let refusal_body = |refusal: &str, hash: Option<&str>| {
        let mut entry = json!({
            "index": 0,
            "error": {
                "code": 3000,
                "message": "transaction_refused",
                "retriable": false,
                "details": { "refusal": refusal }
            }
        });
        if let Some(hash) = hash {
            entry["transaction_identifier"] = json!({ "hash": hash });
        }
        json!({
            "accepted": [],
            "broadcast": [],
            "excess": [],
            "invalid": [entry]
        })
        .to_string()
    };

    // `already_in_pool` and `already_confirmed` with this transaction's own id return
    // `{ id, broadcast: false }` and spend the signed handle.
    for (nonce, refusal) in [("1", "already_in_pool"), ("2", "already_confirmed")] {
        let (handle, id, call) = sign_tx(nonce);
        let body = refusal_body(refusal, Some(&id));
        let outcome = parse(
            &ops::submit_outcome(handle, call, 422, "[]", body.as_bytes())
                .unwrap_or_else(|error| panic!("{refusal} with matching id failed: {error:?}")),
        );
        assert_eq!(outcome["id"], id, "{refusal}");
        assert_eq!(outcome["broadcast"], false, "{refusal}");
        assert_eq!(
            code(&ops::submit_request(link, handle).unwrap_err()),
            "KeyReleased",
            "{refusal} must spend the signed handle"
        );
        ops::call_release(call).unwrap();
    }

    // Without an id, or with another transaction's id, `already_in_pool` and `already_confirmed`
    // return `NoVerdict` (never `NotSent`) and leave the signed handle alive.
    let (handle, id, call) = sign_tx("3");
    for refusal in ["already_in_pool", "already_confirmed"] {
        for given in [None, Some(other_hash.as_str())] {
            let body = refusal_body(refusal, given);
            let error = ops::submit_outcome(handle, call, 422, "[]", body.as_bytes()).unwrap_err();
            assert_eq!(
                code(&error),
                "NoVerdict",
                "{refusal} with id {given:?} must be NoVerdict, got {error:?}"
            );
        }
    }

    // Control: another refusal (`fee_below_floor`) on a signed transaction with no prior unknown
    // outcome still returns `NotSent` and keeps the handle.
    let (fresh, fresh_id, fresh_call) = sign_tx("4");
    for given in [Some(fresh_id.as_str()), None] {
        let body = refusal_body("fee_below_floor", given);
        let error = ops::submit_outcome(fresh, fresh_call, 422, "[]", body.as_bytes()).unwrap_err();
        assert_eq!(code(&error), "NotSent");
        assert_eq!(error.details()["refusal"], "fee_below_floor");
    }
    // The handles are still alive after all non-accepting outcomes.
    for (signed_handle, tx_id, tx_call) in [(handle, id, call), (fresh, fresh_id, fresh_call)] {
        let accepted = json!({
            "accepted": [{ "hash": tx_id }],
            "broadcast": [{ "hash": tx_id }],
            "excess": [],
            "invalid": []
        })
        .to_string();
        let sent = parse(
            &ops::submit_outcome(signed_handle, tx_call, 200, "[]", accepted.as_bytes()).unwrap(),
        );
        assert_eq!(sent["id"], tx_id);
        assert_eq!(sent["broadcast"], true);
    }
    ops::lock().unwrap();
}

#[test]
fn unknown_submission_outcomes_are_never_told_as_not_sent() {
    let (link, fees, key, _) = linked(&profile());
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1000000000000000000" }]).to_string();
    let handle = |value: &Value, name: &str| u32::try_from(value[name].as_u64().unwrap()).unwrap();
    let sign_tx = |nonce: &str| {
        let draft = parse(&ops::draft_transfer(link, fees, key, nonce, &outputs, None).unwrap());
        let signed =
            parse(&ops::sign(handle(&draft, "draft"), draft["digest"].as_str().unwrap()).unwrap());
        (
            handle(&signed, "signed"),
            signed["id"].as_str().unwrap().to_owned(),
        )
    };
    let send = |signed: u32| handle(&parse(&ops::submit_request(link, signed).unwrap()), "call");
    let refusal = |id: &str, refusal_code: &str| {
        json!({
            "accepted": [],
            "broadcast": [],
            "excess": [],
            "invalid": [{
                "index": 0,
                "transaction_identifier": { "hash": id },
                "error": {
                    "code": 3000,
                    "message": "transaction_refused",
                    "retriable": false,
                    "details": { "refusal": refusal_code }
                }
            }]
        })
        .to_string()
    };
    let excess = |id: &str, reason: &str| {
        json!({
            "accepted": [],
            "broadcast": [],
            "excess": [{
                "transaction_identifier": { "hash": id },
                "reason": reason
            }],
            "invalid": []
        })
        .to_string()
    };
    let node = |error_code: u32, message: &str, retriable: bool| {
        json!({ "code": error_code, "message": message, "retriable": retriable }).to_string()
    };
    let outcome = |signed: u32, call: u32, status: u16, body: &str| {
        ops::submit_outcome(signed, call, status, "[]", body.as_bytes())
    };

    // 1. A lost answer, a server error (>= 500 other than node_syncing/not_supported), a proxy
    //    HTML page, or a verdict naming another transaction each leave the outcome unknown:
    //    later `bad_nonce`, `pool_full`, `node_syncing`, or `429` must never tell the wallet
    //    that nothing was sent.
    let other_hash = "ab".repeat(32);
    let other_verdict = json!({
        "accepted": [{ "hash": other_hash }],
        "broadcast": [{ "hash": other_hash }],
        "excess": [],
        "invalid": []
    })
    .to_string();
    for (nonce, first) in [
        ("1", None),
        (
            "2",
            Some((
                503,
                node(6001, "unavailable", true),
                "NoVerdict",
                "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
            )),
        ),
        (
            "3",
            Some((
                500,
                node(6000, "internal_error", false),
                "NoVerdict",
                "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
            )),
        ),
        (
            "4",
            Some((
                503,
                node(4001, "indexer_behind", true),
                "NoVerdict",
                "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
            )),
        ),
        (
            "5",
            Some((
                502,
                "<html>Bad Gateway</html>".to_owned(),
                "BadResponse",
                "the relay's answer could not be read: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
            )),
        ),
        (
            "6",
            Some((
                200,
                other_verdict,
                "NoVerdict",
                "the relay's answer did not say what became of the transaction: it may have been received, so look at the activity before sending again",
            )),
        ),
    ] {
        let (signed, id) = sign_tx(nonce);
        let first_call = send(signed);
        let mut calls = vec![first_call];
        let had_answer = first.is_some();
        if let Some((status, body, expected_code, expected_message)) = first {
            let error = outcome(signed, first_call, status, &body).unwrap_err();
            assert_eq!(code(&error), expected_code, "{nonce}");
            assert_eq!(error.message(), expected_message, "{nonce}");
            assert_eq!(error.details()["maybeSent"], true, "{nonce}");
        }
        // A later `bad_nonce` refusal is `NoVerdict` with `maybeSent: true`.
        let c = send(signed);
        calls.push(c);
        let refused = outcome(signed, c, 422, &refusal(&id, "bad_nonce")).unwrap_err();
        assert_eq!(code(&refused), "NoVerdict", "{nonce}");
        assert_eq!(
            refused.message(),
            "the relay refuses the transaction now, but an earlier send of it got no answer: it may have been received, so look at the activity before sending again",
            "{nonce}"
        );
        assert_eq!(refused.details()["maybeSent"], true, "{nonce}");
        assert_eq!(refused.details()["refusal"], "bad_nonce", "{nonce}");
        // Reusing the earlier call handle after an unsettled outcome also stays `NoVerdict`.
        if had_answer {
            let reused = outcome(signed, first_call, 422, &refusal(&id, "bad_nonce")).unwrap_err();
            assert_eq!(code(&reused), "NoVerdict", "{nonce} reused");
            assert_eq!(reused.details()["maybeSent"], true, "{nonce} reused");
        }
        // `pool_full` excess after an unsettled send also stays `NoVerdict` with `maybeSent: true`.
        let c = send(signed);
        calls.push(c);
        let full = outcome(signed, c, 422, &excess(&id, "pool_full")).unwrap_err();
        assert_eq!(code(&full), "NoVerdict", "{nonce} excess");
        assert_eq!(full.details()["maybeSent"], true, "{nonce} excess");
        assert_eq!(full.details()["reason"], "pool_full", "{nonce} excess");
        // A subsequent `node_syncing` or `429` retry error does not erase the earlier uncertainty.
        let c = send(signed);
        calls.push(c);
        let syncing = outcome(signed, c, 503, &node(4000, "node_syncing", true)).unwrap_err();
        assert_eq!(code(&syncing), "NoVerdict", "{nonce} syncing");
        assert_eq!(
            syncing.message(),
            "the relay did not take the retry, but an earlier send of the transaction got no answer: it may have been received, so look at the activity before sending again",
            "{nonce} syncing"
        );
        assert_eq!(syncing.details()["maybeSent"], true, "{nonce} syncing");
        assert_eq!(syncing.details()["code"], 4000, "{nonce} syncing");

        let c = send(signed);
        calls.push(c);
        let limited = ops::submit_outcome(
            signed,
            c,
            429,
            r#"[["Retry-After","12"]]"#,
            node(5000, "rate_limited", true).as_bytes(),
        )
        .unwrap_err();
        assert_eq!(code(&limited), "NoVerdict", "{nonce} 429");
        assert_eq!(limited.details()["maybeSent"], true, "{nonce} 429");
        assert_eq!(limited.details()["retryAfterSeconds"], 12, "{nonce} 429");

        // `already_confirmed` naming this transaction still succeeds and spends the handle.
        let c = send(signed);
        calls.push(c);
        let sent = parse(&outcome(signed, c, 422, &refusal(&id, "already_confirmed")).unwrap());
        assert_eq!(sent["id"], id, "{nonce}");
        assert_eq!(sent["broadcast"], false, "{nonce}");
        for c in calls {
            ops::call_release(c).unwrap();
        }
    }

    // 2. Controls: answers the node gives before reading the transaction stay plain errors and
    //    a later refusal stays `NotSent`.
    for (nonce, status, body, expected_code) in [
        ("10", 503, node(4000, "node_syncing", true), "Node"),
        ("11", 501, node(5003, "not_supported", false), "Node"),
        ("12", 429, node(5000, "rate_limited", true), "RateLimited"),
        ("13", 400, node(1000, "invalid_request", false), "Node"),
        ("14", 422, String::new(), "NotSent"),
    ] {
        let draft = parse(&ops::draft_transfer(link, fees, key, nonce, &outputs, None).unwrap());
        let signed_obj =
            parse(&ops::sign(handle(&draft, "draft"), draft["digest"].as_str().unwrap()).unwrap());
        let signed = handle(&signed_obj, "signed");
        let id = signed_obj["id"].as_str().unwrap().to_owned();
        let body = if body.is_empty() {
            refusal(&id, "fee_below_floor")
        } else {
            body
        };
        let c1 = handle(&parse(&ops::submit_request(link, signed).unwrap()), "call");
        let first = outcome(signed, c1, status, &body).unwrap_err();
        assert_eq!(code(&first), expected_code, "{nonce}");
        assert_ne!(first.details()["maybeSent"], true, "{nonce}");
        let c2 = handle(&parse(&ops::submit_request(link, signed).unwrap()), "call");
        let second = outcome(signed, c2, 422, &refusal(&id, "bad_nonce")).unwrap_err();
        assert_eq!(code(&second), "NotSent", "{nonce}");
        assert_ne!(second.details()["maybeSent"], true, "{nonce}");
        ops::call_release(c1).unwrap();
        ops::call_release(c2).unwrap();
    }

    // 3. Two calls asked at the same time: the first answer is open while the other call has none.
    //    When that one is refused too, nothing is open any more and `NotSent` holds again; when it
    //    gets no verdict, a later refusal stays `NoVerdict`.
    let answer = |status: u16, id: &str| match status {
        429 => node(5000, "rate_limited", true),
        503 => node(6001, "unavailable", true),
        _ => refusal(id, "fee_below_floor"),
    };
    for (nonce, first, second, expected_code) in [
        ("15", 422, 422, "NotSent"),
        ("16", 429, 422, "NotSent"),
        ("17", 422, 503, "NoVerdict"),
    ] {
        let (signed, id) = sign_tx(nonce);
        let calls = [send(signed), send(signed)];
        let open = outcome(signed, calls[0], first, &answer(first, &id)).unwrap_err();
        assert_eq!(code(&open), "NoVerdict", "{nonce}");
        assert_eq!(open.details()["maybeSent"], true, "{nonce}");
        let last = outcome(signed, calls[1], second, &answer(second, &id)).unwrap_err();
        assert_eq!(code(&last), expected_code, "{nonce}");
        let call = send(signed);
        let later = outcome(signed, call, 422, &answer(422, &id)).unwrap_err();
        assert_eq!(code(&later), expected_code, "{nonce} later");
        for call in calls.into_iter().chain([call]) {
            ops::call_release(call).unwrap();
        }
    }

    // 4. A call prepared for one signed transaction cannot settle another signed transaction.
    let d_a = parse(&ops::draft_transfer(link, fees, key, "20", &outputs, None).unwrap());
    let s_a = parse(&ops::sign(handle(&d_a, "draft"), d_a["digest"].as_str().unwrap()).unwrap());
    let d_b = parse(&ops::draft_transfer(link, fees, key, "21", &outputs, None).unwrap());
    let s_b = parse(&ops::sign(handle(&d_b, "draft"), d_b["digest"].as_str().unwrap()).unwrap());
    let h_a = handle(&s_a, "signed");
    let h_b = handle(&s_b, "signed");
    let c_a = handle(&parse(&ops::submit_request(link, h_a).unwrap()), "call");
    let wrong = outcome(
        h_b,
        c_a,
        422,
        &refusal(s_a["id"].as_str().unwrap(), "bad_nonce"),
    )
    .unwrap_err();
    assert_eq!(code(&wrong), "InvalidArgument");

    // 5. A lock while the relay answers drops the handle and says `maybeSent: true`.
    let id_a = s_a["id"].as_str().unwrap().to_owned();
    ops::lock().unwrap();
    let accepted = json!({
        "accepted": [{ "hash": id_a }],
        "broadcast": [{ "hash": id_a }],
        "excess": [],
        "invalid": []
    })
    .to_string();
    let dropped = outcome(h_a, c_a, 200, &accepted).unwrap_err();
    assert_eq!(code(&dropped), "KeyReleased");
    assert_eq!(
        dropped.message(),
        "the signed transaction was released while the relay answered: it may have been received, so look at the activity before sending again"
    );
    assert_eq!(dropped.details()["maybeSent"], true);
}

#[test]
fn a_full_table_of_signed_transactions_refuses_before_the_draft_is_spent() {
    let (link, fees, key, _) = linked(&profile());
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1000000000000000000" }]).to_string();
    let draft_at = |nonce: u32| {
        parse(&ops::draft_transfer(link, fees, key, &nonce.to_string(), &outputs, None).unwrap())
    };
    let confirm_at = |drafted: &Value| {
        ops::sign(
            drafted["draft"].as_u64().unwrap() as u32,
            drafted["digest"].as_str().unwrap(),
        )
    };
    // The table holds 64 signed transactions.
    let mut held = Vec::new();
    for nonce in 1..=64 {
        let signed = parse(&confirm_at(&draft_at(nonce)).unwrap());
        held.push(signed["signed"].as_u64().unwrap() as u32);
    }
    let waiting = draft_at(65);
    let refused = confirm_at(&waiting).unwrap_err();
    assert_eq!(code(&refused), "InvalidArgument");
    // Nothing was spent: after one signed transaction is released the same preview confirms.
    ops::signed_release(held[0]).unwrap();
    let signed = parse(&confirm_at(&waiting).unwrap());
    assert_eq!(
        signed["id"],
        parse(waiting["preview"].as_str().unwrap())["id"]
    );
    // The tests of this file share one table when they run in WebAssembly: leave it empty.
    held.push(signed["signed"].as_u64().unwrap() as u32);
    for number in held {
        ops::signed_release(number).unwrap();
    }
}

#[test]
fn links_and_fee_schedules_can_be_released_without_locking() {
    let profile = profile();
    let (first_link, first_fees, key, _) = linked(&profile);
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1000000000000000000" }]).to_string();
    let drafted =
        parse(&ops::draft_transfer(first_link, first_fees, key, "1", &outputs, None).unwrap());

    // Decode the fees fixture once so we can hold 64 schedules in total.
    let fees_call = ops::link_prepare(first_link, "networkFees", "{}").unwrap();
    let decoded_fees = answer(&fees_call, FEES);

    // Fill links up to the 64-handle limit; #65 is refused.
    let mut links = vec![first_link];
    while links.len() < 64 {
        links.push(ops::link_new(&profile, "devnet").unwrap());
    }
    let full_links = ops::link_new(&profile, "devnet").unwrap_err();
    assert_eq!(code(&full_links), "InvalidArgument");

    // Release the first link; releasing again or releasing an unknown handle is a no-op.
    ops::link_release(first_link).unwrap();
    ops::link_release(first_link).unwrap();
    ops::link_release(999_999).unwrap();
    assert_eq!(code(&ops::link_pin(first_link).unwrap_err()), "KeyReleased");

    // A fresh link now fits, with a handle number never reused.
    let max_link = *links.iter().max().unwrap();
    let replacement_link = ops::link_new(&profile, "devnet").unwrap();
    assert!(replacement_link > max_link);
    links.push(replacement_link);

    // Fill fee schedules up to the 64-handle limit; #65 is refused.
    let mut schedules = vec![first_fees];
    while schedules.len() < 64 {
        schedules.push(ops::fees_new(&decoded_fees).unwrap());
    }
    let full_fees = ops::fees_new(&decoded_fees).unwrap_err();
    assert_eq!(code(&full_fees), "InvalidArgument");

    // Release the first fee schedule; double release is a no-op and use after release fails.
    ops::fees_release(first_fees).unwrap();
    ops::fees_release(first_fees).unwrap();
    ops::fees_release(999_999).unwrap();
    let details = json!({
        "block_identifier": { "index": 1, "hash": "00".repeat(32) },
        "timestamp": 1,
        "address": ADDRESSES[0],
        "exists": true,
        "nonce": "1",
        "authentication": { "state": "none" },
        "ever_validator": false
    })
    .to_string();
    assert_eq!(
        code(
            &ops::signing_facts(&details, "[]", first_fees, "transfer", 100, 1, None).unwrap_err()
        ),
        "KeyReleased"
    );

    // A fresh fee schedule now fits, with a handle number never reused.
    let max_fees = *schedules.iter().max().unwrap();
    let replacement_fees = ops::fees_new(&decoded_fees).unwrap();
    assert!(replacement_fees > max_fees);
    schedules.push(replacement_fees);

    // Releasing links and fee schedules did not disturb held keys or drafts.
    assert_eq!(parse(&ops::key_info(key).unwrap())["address"], ADDRESSES[0]);
    let signed = parse(
        &ops::sign(
            drafted["draft"].as_u64().unwrap() as u32,
            drafted["digest"].as_str().unwrap(),
        )
        .unwrap(),
    );
    assert_eq!(
        signed["id"],
        parse(drafted["preview"].as_str().unwrap())["id"]
    );

    // Leave the shared table clean for other tests in WebAssembly.
    for handle in links {
        ops::link_release(handle).unwrap();
    }
    for handle in schedules {
        ops::fees_release(handle).unwrap();
    }
    ops::lock().unwrap();
}

/// Signs a drafted transaction (`{ draft, preview, digest }`) by its digest, after the digest of
/// another preview signed nothing, and checks that what was signed reads back as the preview.
fn confirm(drafted: &Value) -> Value {
    let draft = drafted["draft"].as_u64().unwrap() as u32;
    let refused = ops::sign(draft, &"0".repeat(64)).unwrap_err();
    assert_eq!(code(&refused), "PreviewMismatch");
    let preview = parse(drafted["preview"].as_str().unwrap());
    let signed = parse(&ops::sign(draft, drafted["digest"].as_str().unwrap()).unwrap());
    for member in ["id", "kind", "sender", "nonce", "fee", "memo", "operation"] {
        assert_eq!(signed["summary"][member], preview[member], "{member}");
    }
    let raw = signed.to_string();
    assert!(
        !raw.contains("\"signature\"") && !raw.contains("witness"),
        "{raw}"
    );
    // The draft was spent.
    assert_eq!(
        code(&ops::sign(draft, drafted["digest"].as_str().unwrap()).unwrap_err()),
        "KeyReleased"
    );
    signed
}

#[test]
fn a_burn_a_vote_and_a_name_are_previewed_confirmed_by_digest_and_signed() {
    let (link, fees, key, _) = linked(&profile());
    let burn =
        parse(&ops::draft_burn(link, fees, key, "2", "20000000000000000", Some("gone")).unwrap());
    let preview = parse(burn["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "burn");
    assert_eq!(preview["nonce"], "2");
    assert_eq!(preview["memo"], "gone");
    assert_eq!(
        preview["operation"],
        json!({ "amount": "20000000000000000" })
    );
    assert_eq!(preview["chainId"], "27668");
    assert_eq!(preview["genesisHash"], GENESIS);
    assert_eq!(preview["network"], "devnet");
    confirm(&burn);

    let entries: Vec<Value> = (0..20u8)
        .map(|i| json!({ "validator": format!("v{}", char::from(b'a' + i)), "basisPoints": 500 }))
        .collect();
    let entries = Value::Array(entries).to_string();
    let vote = parse(&ops::draft_vote(link, fees, key, "3", &entries, None).unwrap());
    let preview = parse(vote["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "vote");
    assert_eq!(
        preview["operation"]["entries"].as_array().unwrap().len(),
        20
    );
    confirm(&vote);
    // A vote that breaks the rules is refused before anything is held; no entries withdraws it.
    let few = json!([{ "validator": "va", "basisPoints": 10_000 }]).to_string();
    assert_eq!(
        code(&ops::draft_vote(link, fees, key, "3", &few, None).unwrap_err()),
        "BuildRefused"
    );
    let withdrawal = parse(&ops::draft_vote(link, fees, key, "4", "[]", None).unwrap());
    confirm(&withdrawal);

    // A name is judged by the lists of the milestone the relay's configuration states.
    let name = parse(&ops::draft_name_register(link, fees, key, "5", "alice", None).unwrap());
    let preview = parse(name["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "name-register");
    assert_eq!(preview["operation"], json!({ "name": "alice" }));
    confirm(&name);
    for refused in ["Alice", "iceroothq"] {
        let error = ops::draft_name_register(link, fees, key, "5", refused, None).unwrap_err();
        assert_eq!(code(&error), "InvalidName", "{refused}");
    }
    // A zero burn is refused by the body reader.
    assert_eq!(
        code(&ops::draft_burn(link, fees, key, "6", "0", None).unwrap_err()),
        "BuildRefused"
    );
    ops::lock().unwrap();
    assert_eq!(
        code(&ops::draft_burn(link, fees, key, "6", "1", None).unwrap_err()),
        "KeyReleased"
    );
}

#[test]
fn an_asset_transfer_is_built_only_under_the_asset_release_the_relay_states() {
    let (link, fees, key, other) = linked(&profile());
    let to = parse(&ops::key_info(other).unwrap())["address"]
        .as_str()
        .unwrap()
        .to_owned();
    let asset = "ab".repeat(32);
    let outputs = json!([{ "address": to, "amount": "700" }]).to_string();
    // The configuration fixture's milestone has no asset release: nothing is built or held.
    let refused = ops::draft_asset_transfer(link, fees, key, "2", &asset, &outputs, None);
    let refused = refused.unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    assert_eq!(refused.details()["reason"], "asset_not_accepted");
    // The asset id of ROOT is the transfer of ROOT, the same transaction as `draftTransfer`'s.
    let root = parse(
        &ops::draft_asset_transfer(link, fees, key, "2", &"0".repeat(64), &outputs, None).unwrap(),
    );
    let plain = parse(&ops::draft_transfer(link, fees, key, "2", &outputs, None).unwrap());
    let (root_preview, plain_preview) = (
        parse(root["preview"].as_str().unwrap()),
        parse(plain["preview"].as_str().unwrap()),
    );
    assert_eq!(root_preview["id"], plain_preview["id"]);
    assert!(root_preview["operation"].get("asset").is_none());

    // A relay whose milestone has the asset release on.
    let mut configuration: Value = serde_json::from_str(CONFIGURATION).unwrap();
    configuration["milestone"]["seedbed.assets"] = json!(true);
    let released = ops::link_new(&profile(), "devnet").unwrap();
    ops::link_configuration(released).unwrap();
    ops::link_accept(released, 200, "[]", configuration.to_string().as_bytes()).unwrap();
    let drafted = parse(
        &ops::draft_asset_transfer(released, fees, key, "2", &asset, &outputs, Some("stock"))
            .unwrap(),
    );
    let preview = parse(drafted["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "transfer");
    assert_eq!(preview["memo"], "stock");
    assert_eq!(preview["operation"]["asset"], asset);
    assert_eq!(preview["operation"]["outputs"][0]["amount"], "700");
    // The fee is in ROOT, at the floor of a ROOT transfer of the same length.
    let same =
        parse(&ops::draft_transfer(released, fees, key, "2", &outputs, Some("stock")).unwrap());
    assert_eq!(
        preview["fee"],
        parse(same["preview"].as_str().unwrap())["fee"]
    );
    let signed = confirm(&drafted);
    assert_eq!(signed["summary"]["operation"]["asset"], asset);
    // An asset id that is not 64 lower-case hexadecimal digits is refused.
    for bad in ["AB".repeat(32), "ab".repeat(31)] {
        assert!(
            ops::draft_asset_transfer(released, fees, key, "2", &bad, &outputs, None).is_err(),
            "{bad}"
        );
    }
}

/// [`confirm`], then the signed transaction is released: the tests of one module run in one
/// WebAssembly instance and share its tables.
fn confirm_released(drafted: &Value) -> Value {
    let signed = confirm(drafted);
    ops::signed_release(signed["signed"].as_u64().unwrap() as u32).unwrap();
    signed
}

/// A link accepted against a configuration whose milestone has the whole asset release on, and the
/// fee schedule of the release (the specification's surcharges at the base rate).
fn released_link(profile: &str) -> (u32, u32) {
    let mut configuration: Value = serde_json::from_str(CONFIGURATION).unwrap();
    let milestone = &mut configuration["milestone"];
    for switch in [
        "seedbed.assets",
        "seedbed.timeLocks",
        "seedbed.htlc",
        "seedbed.swaps",
    ] {
        milestone[switch] = json!(true);
    }
    milestone["timeLocks.maxEntries"] = json!(256);
    milestone["timeLocks.minEntryWholeUnits"] = json!(1);
    milestone["htlc.minLockBlocks"] = json!(10);
    let link = ops::link_new(profile, "devnet").unwrap();
    ops::link_configuration(link).unwrap();
    ops::link_accept(link, 200, "[]", configuration.to_string().as_bytes()).unwrap();
    let mut fees: Value = serde_json::from_str(FEES).unwrap();
    // 75 ROOT is 2,400,000 fee units at the base rate and 1 ROOT is 32,000.
    for (name, bytes) in [
        ("ASSET_CREATE", 2_400_000),
        ("ASSET_METADATA_UPDATE", 32_000),
        ("AUTHORITY_PROPOSE", 32_000),
        ("AUTHORITY_ACCEPT", 32_000),
        ("AUTHORITY_CANCEL", 32_000),
        ("AUTHORITY_RENOUNCE", 32_000),
        ("TIME_LOCK_TRANSFER", 32_000),
        ("TIME_LOCK_CLAIM", 0),
        ("HTLC_LOCK", 32_000),
        ("HTLC_CLAIM", 0),
        ("HTLC_REFUND", 0),
        ("SWAP", 0),
        ("ASSET_EXIT", 0),
    ] {
        fees["fees"]["add_on_bytes"][name] = json!(bytes);
    }
    let call = ops::link_prepare(link, "networkFees", "{}").unwrap();
    let schedule = ops::fees_new(&answer(&call, &fees.to_string())).unwrap();
    (link, schedule)
}

#[test]
fn the_asset_group_is_previewed_confirmed_by_digest_and_signed_and_never_before_its_release() {
    let (link, fees, key, other) = linked(&profile());
    let to = parse(&ops::key_info(other).unwrap())["address"]
        .as_str()
        .unwrap()
        .to_owned();
    let asset = "cd".repeat(32);
    // The configuration fixture's milestone has none of it: nothing is built or held.
    let spec =
        json!({ "name": "Gold", "symbol": "GOLD", "decimals": 6, "supply": "1000" }).to_string();
    let refused = ops::draft_asset_create(link, fees, key, "2", &spec, None).unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    assert!(ops::draft_burn_asset(link, fees, key, "2", &asset, "5", None).is_err());

    let (released, fees) = released_link(&profile());
    // A creation names the id of the new asset before it is signed.
    let created = parse(&ops::draft_asset_create(released, fees, key, "2", &spec, None).unwrap());
    assert_eq!(created["createdAsset"].as_str().unwrap().len(), 64);
    let preview = parse(created["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "asset-create");
    assert_eq!(preview["operation"]["symbol"], "GOLD");
    let signed = confirm_released(&created);
    assert_eq!(signed["summary"]["operation"]["supply"], "1000");

    // An exit needs its destination in the memo.
    assert!(ops::draft_asset_exit(released, fees, key, "3", &asset, "5", None).is_err());
    let exit = parse(
        &ops::draft_asset_exit(released, fees, key, "3", &asset, "5", Some("bridge:0xabc"))
            .unwrap(),
    );
    assert_eq!(
        parse(exit["preview"].as_str().unwrap())["memo"],
        "bridge:0xabc"
    );
    confirm_released(&exit);

    // A time lock and a hash lock say the ids of their locks, and a claim names them.
    let entries = json!([{ "address": to, "amount": "10", "unlockSlot": 1000 }]).to_string();
    let lock = parse(
        &ops::draft_time_lock_transfer(released, fees, key, "4", &asset, &entries, None).unwrap(),
    );
    let ids = lock["escrowIds"].clone();
    assert_eq!(ids.as_array().unwrap().len(), 1);
    confirm_released(&lock);
    let claim = parse(
        &ops::draft_time_lock_claim(released, fees, other, "2", &asset, &ids.to_string(), None)
            .unwrap(),
    );
    assert_eq!(
        parse(claim["preview"].as_str().unwrap())["operation"]["ids"],
        ids
    );
    confirm_released(&claim);
    let secret = ops::htlc_secret_new().unwrap();
    let hash = ops::htlc_hash_lock(&secret).unwrap();
    let htlc = parse(
        &ops::draft_htlc_lock(
            released, fees, key, "5", &asset, &to, "7", &hash, 5_000, None,
        )
        .unwrap(),
    );
    let lock_id = htlc["escrowIds"][0].as_str().unwrap().to_owned();
    confirm_released(&htlc);
    for drafted in [
        ops::draft_htlc_claim(released, fees, other, "2", &asset, &lock_id, &secret, None),
        ops::draft_htlc_refund(released, fees, key, "6", &asset, &lock_id, None),
        ops::draft_authority_propose(released, fees, key, "7", &asset, &to, None),
        ops::draft_authority_accept(released, fees, other, "2", &asset, None),
        ops::draft_authority_cancel(released, fees, key, "8", &asset, None),
        ops::draft_authority_renounce(released, fees, key, "9", &asset, None),
        ops::draft_burn_asset(released, fees, key, "10", &asset, "5", None),
        ops::draft_asset_metadata_update(released, fees, key, "11", &asset, "null", None),
    ] {
        confirm_released(&parse(&drafted.unwrap()));
    }
}

#[test]
fn what_the_node_would_refuse_at_submit_is_asked_before_anything_is_built() {
    let (released, fees) = released_link(&profile());
    let (_, _, key, _) = linked(&profile());
    // The fixture milestone: a hash lock must expire 10 blocks after the next block.
    ops::check_htlc_expiry(released, fees, key, "100", 110).unwrap();
    let refused = ops::check_htlc_expiry(released, fees, key, "100", 109).unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    // An asset with 6 decimals: the least entry is 1 whole unit, 1,000,000 base units.
    let entry = |amount: &str| {
        json!([{ "address": ADDRESSES[1], "amount": amount, "unlockSlot": 1000 }]).to_string()
    };
    ops::check_time_lock_minimum(released, fees, key, 6, &entry("1000000")).unwrap();
    let refused =
        ops::check_time_lock_minimum(released, fees, key, 6, &entry("999999")).unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    // An offer is open while the next block is below its expiry.
    ops::check_offer_expiry("100", 101).unwrap();
    assert_eq!(
        code(&ops::check_offer_expiry("100", 100).unwrap_err()),
        "BuildRefused"
    );
    assert_eq!(
        code(&ops::check_offer_expiry("soon", 100).unwrap_err()),
        "InvalidArgument"
    );
    // The link of the fixture configuration states no hash-lock parameter: nothing is checked.
    let (link, plain_fees, _, _) = linked(&profile());
    ops::check_htlc_expiry(link, plain_fees, key, "100", 100).unwrap();
}

#[test]
fn a_burn_of_root_below_the_minimum_the_configuration_states_is_refused_by_name() {
    let (link, fees, key, _) = linked(&profile());
    let root = "00".repeat(32);
    let other = "ab".repeat(32);
    // The configuration's `burn.minimumAmount` is 20,000,000,000,000,000 (0.02 ROOT).
    ops::check_burn_minimum(link, fees, key, &root, "20000000000000000").unwrap();
    let refused = ops::check_burn_minimum(link, fees, key, &root, "19999999999999999").unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    assert_eq!(refused.details()["problem"], "burn-below-minimum");
    assert_eq!(refused.details()["amount"], "19999999999999999");
    assert_eq!(refused.details()["minimum"], "20000000000000000");
    // Another asset has no minimum.
    ops::check_burn_minimum(link, fees, key, &other, "1").unwrap();
    // The draft refuses it by itself, and holds nothing.
    let refused = ops::draft_burn(link, fees, key, "2", "1", None).unwrap_err();
    assert_eq!(refused.details()["problem"], "burn-below-minimum");
    ops::draft_burn(link, fees, key, "2", "20000000000000000", None).unwrap();
}

#[test]
fn the_refusals_of_the_checks_name_their_problem_and_fields() {
    let (released, fees) = released_link(&profile());
    let (_, _, key, _) = linked(&profile());
    let refused = ops::check_htlc_expiry(released, fees, key, "100", 109).unwrap_err();
    assert_eq!(refused.details()["problem"], "htlc-expiry-too-soon");
    assert_eq!(refused.details()["earliest"], "110");
    let entry = json!([{ "address": ADDRESSES[1], "amount": "999999", "unlockSlot": 1000 }]);
    let refused =
        ops::check_time_lock_minimum(released, fees, key, 6, &entry.to_string()).unwrap_err();
    assert_eq!(
        refused.details()["problem"],
        "time-lock-entry-below-minimum"
    );
    assert_eq!(refused.details()["minimum"], "1000000");
    let refused = ops::check_offer_expiry("100", 100).unwrap_err();
    assert_eq!(refused.details()["problem"], "offer-expired");
    // An exit without a destination, in each of its forms, is refused by name: nothing is held.
    let asset = "ab".repeat(32);
    for memo in [
        None,
        Some(""),
        Some(" "),
        Some("\u{3164}"),
        Some("\u{2800}"),
        Some("\u{200B}"),
    ] {
        let refused =
            ops::draft_asset_exit(released, fees, key, "3", &asset, "5", memo).unwrap_err();
        assert_eq!(code(&refused), "BuildRefused", "{memo:?}");
        assert_eq!(refused.details()["problem"], "exit-needs-memo", "{memo:?}");
    }
    let refused = ops::draft_asset_exit(released, fees, key, "3", &"00".repeat(32), "5", Some("x"))
        .unwrap_err();
    assert_eq!(refused.details()["problem"], "root-cannot-exit");
    ops::draft_asset_exit(released, fees, key, "3", &asset, "5", Some("bridge:0x1")).unwrap();
}

#[test]
fn a_second_key_a_rotation_and_a_multisig_are_previewed_with_their_keys_and_signed() {
    let (link, fees, key, _) = linked(&profile());
    let listed = parse(
        &ops::wallet_unlock(
            &profile(),
            sealed()["keystore"].as_str().unwrap(),
            &mut bytes(PASSWORD),
            5,
        )
        .unwrap(),
    );
    let handle = |index: usize| listed[index]["key"].as_u64().unwrap() as u32;
    let public = |index: usize| listed[index]["publicKey"].as_str().unwrap().to_owned();
    let key_id = |index: usize| {
        let bytes = hex::decode(public(index)).unwrap();
        let key = iceroot_sdk_id::wire::AnyPublicKey::from_bytes(
            iceroot_sdk_id::wire::SchemeId::MlDsa65,
            &bytes,
        )
        .unwrap();
        hex::encode(key.key_id().0)
    };

    // A second key: the key held under another handle, its proof of possession made inside.
    let second =
        parse(&ops::draft_second_key_register(link, fees, key, "2", handle(2), None).unwrap());
    let preview = parse(second["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "second-key-register");
    assert_eq!(preview["operation"], json!({ "keyId": key_id(2) }));
    let signed = confirm(&second);
    assert_eq!(signed["summary"]["operation"], preview["operation"]);
    // A key that is not held builds nothing.
    assert_eq!(
        code(&ops::draft_second_key_register(link, fees, key, "2", 9_999, None).unwrap_err()),
        "KeyReleased"
    );

    // A rotation names its target and the new key; a target that is neither is refused.
    for target in ["account", "second"] {
        let rotation =
            parse(&ops::draft_key_rotate(link, fees, key, "3", target, handle(3), None).unwrap());
        let preview = parse(rotation["preview"].as_str().unwrap());
        assert_eq!(preview["kind"], "key-rotate");
        assert_eq!(
            preview["operation"],
            json!({ "target": target, "newKeyId": key_id(3) })
        );
        confirm(&rotation);
    }
    assert_eq!(
        code(&ops::draft_key_rotate(link, fees, key, "3", "node", handle(3), None).unwrap_err()),
        "InvalidArgument"
    );

    // A multisig registration: the threshold and the members' key ids, in member order.
    let members = json!([public(2), public(3), public(4)]).to_string();
    let registration =
        parse(&ops::draft_multisig_register(link, fees, key, "4", 2, &members, None).unwrap());
    let preview = parse(registration["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "multisig-register");
    assert_eq!(
        preview["operation"],
        json!({ "threshold": 2, "memberCount": 3, "members": [key_id(2), key_id(3), key_id(4)] })
    );
    confirm(&registration);
    // One member is not a multisig, and a threshold above the members is refused.
    let one = json!([public(2)]).to_string();
    assert!(ops::draft_multisig_register(link, fees, key, "4", 1, &one, None).is_err());
    assert!(ops::draft_multisig_register(link, fees, key, "4", 4, &members, None).is_err());
}

/// The key id of a public key in hexadecimal, as an account's record names it.
fn key_id_of(public: &str) -> String {
    let bytes = hex::decode(public).unwrap();
    let key = iceroot_sdk_id::wire::AnyPublicKey::from_bytes(
        iceroot_sdk_id::wire::SchemeId::MlDsa65,
        &bytes,
    )
    .unwrap();
    hex::encode(key.key_id().0)
}

#[test]
fn an_account_after_its_key_operations_is_built_for_its_address_and_signed_by_the_keys_it_needs() {
    let (link, fees, _, _) = linked(&profile());
    let listed = parse(
        &ops::wallet_unlock(
            &profile(),
            sealed()["keystore"].as_str().unwrap(),
            &mut bytes(PASSWORD),
            5,
        )
        .unwrap(),
    );
    let handle = |index: usize| listed[index]["key"].as_u64().unwrap() as u32;
    let id = |index: usize| key_id_of(listed[index]["publicKey"].as_str().unwrap());
    let all: Vec<u32> = (0..5).map(handle).collect();
    let keys_of = |indexes: &[usize]| {
        json!(
            indexes
                .iter()
                .map(|index| handle(*index))
                .collect::<Vec<_>>()
        )
        .to_string()
    };
    let details = |authentication: Value| {
        json!({ "address": ADDRESSES[0], "nonce": "9", "authentication": authentication })
            .to_string()
    };
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1000" }]).to_string();

    // After a rotation of the account key (key 3 now): the sender is the account's address and
    // the new key signs, whose own address is another.
    let rotated = details(json!({ "state": "key", "key_id": id(3) }));
    let signer = parse(&ops::account_signer(link, &rotated, &keys_of(&[0, 3])).unwrap());
    assert_eq!(signer["address"], ADDRESSES[0]);
    assert_eq!(signer["members"], json!([0]));
    assert_eq!(signer["state"], "key");
    let account = signer["key"].as_u64().unwrap() as u32;
    let info = parse(&ops::key_info(account).unwrap());
    assert_eq!(info["address"], ADDRESSES[0]);
    let drafted = parse(&ops::draft_transfer(link, fees, account, "5", &outputs, None).unwrap());
    let preview = parse(drafted["preview"].as_str().unwrap());
    assert_eq!(preview["sender"], ADDRESSES[0]);
    let signed = confirm(&drafted);
    assert_eq!(signed["summary"]["sender"], ADDRESSES[0]);
    assert_eq!(signed["summary"]["members"], json!([0]));
    // The new key alone as a plain handle would have been sent from its own address.
    let alone = parse(&ops::draft_transfer(link, fees, handle(3), "5", &outputs, None).unwrap());
    assert_ne!(
        parse(alone["preview"].as_str().unwrap())["sender"],
        ADDRESSES[0]
    );
    ops::draft_release(alone["draft"].as_u64().unwrap() as u32).unwrap();
    // The old key is no longer the account key, and keys that are not held are refused.
    let refused = ops::account_signer(link, &rotated, &keys_of(&[0])).unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    assert_eq!(refused.details()["problem"], "missing-signers");
    assert_eq!(
        code(&ops::account_signer(link, &rotated, "[9999]").unwrap_err()),
        "KeyReleased"
    );
    ops::key_release(account).unwrap();
    assert_eq!(
        code(&ops::draft_transfer(link, fees, account, "5", &outputs, None).unwrap_err()),
        "KeyReleased"
    );

    // A second key: both keys sign, in their members, for a transfer and for the rotation of the
    // second key itself, which is only valid once the second key exists.
    let second = details(json!({
        "state": "key_and_second",
        "key_id": id(0),
        "second_key_id": id(2),
    }));
    let signer = parse(&ops::account_signer(link, &second, &json!(all).to_string()).unwrap());
    assert_eq!(signer["members"], json!([0, 1]));
    let account = signer["key"].as_u64().unwrap() as u32;
    let drafted = parse(&ops::draft_transfer(link, fees, account, "6", &outputs, None).unwrap());
    let signed = confirm(&drafted);
    assert_eq!(signed["summary"]["members"], json!([0, 1]));
    assert_eq!(signed["summary"]["signatureCount"], 2);
    let rotation =
        parse(&ops::draft_key_rotate(link, fees, account, "7", "second", handle(4), None).unwrap());
    let signed = confirm(&rotation);
    assert_eq!(signed["summary"]["kind"], "key-rotate");
    assert_eq!(signed["summary"]["members"], json!([0, 1]));
    // The second key's fee is worked out for two signatures: dearer than one key's.
    let single = parse(&ops::draft_transfer(link, fees, handle(0), "6", &outputs, None).unwrap());
    let two_fee = parse(drafted["preview"].as_str().unwrap())["fee"]
        .as_str()
        .unwrap()
        .parse::<u128>()
        .unwrap();
    let one_fee = parse(single["preview"].as_str().unwrap())["fee"]
        .as_str()
        .unwrap()
        .parse::<u128>()
        .unwrap();
    assert!(two_fee > one_fee);
    ops::draft_release(single["draft"].as_u64().unwrap() as u32).unwrap();
    // Only one of the two keys held: nothing is built.
    let refused = ops::account_signer(link, &second, &keys_of(&[0, 1])).unwrap_err();
    assert_eq!(refused.details()["problem"], "missing-signers");
    ops::key_release(account).unwrap();

    // A multisig account: the threshold's worth of its members, the lowest numbers first.
    let multisig = details(json!({
        "state": "multisig",
        "threshold": 2,
        "members": [
            { "member": 0, "key_id": id(1) },
            { "member": 1, "key_id": id(2) },
            { "member": 2, "key_id": id(3) },
        ],
    }));
    let signer = parse(&ops::account_signer(link, &multisig, &keys_of(&[3, 1, 4])).unwrap());
    assert_eq!(signer["members"], json!([0, 2]));
    let account = signer["key"].as_u64().unwrap() as u32;
    let drafted = parse(&ops::draft_transfer(link, fees, account, "8", &outputs, None).unwrap());
    let signed = confirm(&drafted);
    assert_eq!(signed["summary"]["members"], json!([0, 2]));
    assert_eq!(signed["summary"]["sender"], ADDRESSES[0]);
    assert_eq!(
        parse(&ops::account_signer(link, &multisig, &keys_of(&[1, 2])).unwrap())["members"],
        json!([0, 1])
    );
    let refused = ops::account_signer(link, &multisig, &keys_of(&[3])).unwrap_err();
    assert_eq!(refused.details()["problem"], "missing-signers");
    ops::key_release(account).unwrap();

    // An account that has no record yet is signed by the key of its address, as before.
    let fresh = details(json!({ "state": "none" }));
    let signer = parse(&ops::account_signer(link, &fresh, &keys_of(&[1, 0])).unwrap());
    assert_eq!(signer["members"], json!([0]));
    let account = signer["key"].as_u64().unwrap() as u32;
    let drafted = parse(&ops::draft_transfer(link, fees, account, "1", &outputs, None).unwrap());
    let signed = confirm(&drafted);
    assert_eq!(signed["summary"]["carriedKey"], true);
    ops::key_release(account).unwrap();
    // Details that are not an account's record are refused.
    assert_eq!(
        code(&ops::account_signer(link, "{}", &keys_of(&[0])).unwrap_err()),
        "InvalidArgument"
    );
    assert_eq!(
        code(&ops::account_signer(link, &fresh, "nope").unwrap_err()),
        "InvalidArgument"
    );
}

#[test]
fn the_offer_of_a_rotated_account_names_the_account_as_maker_and_is_signed_by_its_new_key() {
    let (released, _) = released_link(&profile());
    let listed = parse(
        &ops::wallet_unlock(
            &profile(),
            sealed()["keystore"].as_str().unwrap(),
            &mut bytes(PASSWORD),
            2,
        )
        .unwrap(),
    );
    let handles: Vec<u32> = (0..2)
        .map(|index| listed[index]["key"].as_u64().unwrap() as u32)
        .collect();
    let new_id = key_id_of(listed[1]["publicKey"].as_str().unwrap());
    let details = json!({
        "address": ADDRESSES[0],
        "authentication": { "state": "key", "key_id": new_id },
    })
    .to_string();
    let signer =
        parse(&ops::account_signer(released, &details, &json!(handles).to_string()).unwrap());
    let account = signer["key"].as_u64().unwrap() as u32;
    let terms = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
        "makerNonce": "2",
    })
    .to_string();
    let drafted = parse(&ops::draft_offer(released, account, &terms).unwrap());
    assert_eq!(
        parse(drafted["preview"].as_str().unwrap())["maker"],
        ADDRESSES[0]
    );
    let file = ops::sign_offer(
        drafted["draft"].as_u64().unwrap() as u32,
        drafted["digest"].as_str().unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(
        parse(&ops::offer_read(released, &file).unwrap())["maker"],
        ADDRESSES[0]
    );
    ops::key_release(account).unwrap();
}

#[test]
fn an_offer_names_the_confirmed_nonce_which_a_signer_supplies_and_a_plain_key_must_state() {
    let (released, _) = released_link(&profile());
    let (_, _, maker, _) = linked(&profile());
    let bare = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
    })
    .to_string();
    // A plain key handle knows no nonce: the terms must name it, and the refusal says which.
    let refused = ops::draft_offer(released, maker, &bare).unwrap_err();
    assert_eq!(code(&refused), "InvalidArgument");
    assert!(refused.to_string().contains("confirmed nonce"));
    // The signer of an account's record knows the record's confirmed nonce (the details' `nonce`,
    // not the next one), and the offer names it.
    let details = json!({
        "address": ADDRESSES[0],
        "nonce": "4",
        "mempool_nonce": "6",
        "authentication": { "state": "none" },
    })
    .to_string();
    let signer =
        parse(&ops::account_signer(released, &details, &json!([maker]).to_string()).unwrap());
    assert_eq!(signer["confirmedNonce"], "4");
    let account = signer["key"].as_u64().unwrap() as u32;
    let drafted = parse(&ops::draft_offer(released, account, &bare).unwrap());
    let preview = parse(drafted["preview"].as_str().unwrap());
    assert_eq!(preview["makerNonce"], "4");
    // A nonce the terms state is used as stated.
    let stated = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
        "makerNonce": "9",
    })
    .to_string();
    let drafted = parse(&ops::draft_offer(released, account, &stated).unwrap());
    assert_eq!(
        parse(drafted["preview"].as_str().unwrap())["makerNonce"],
        "9"
    );
    ops::key_release(account).unwrap();
}

#[test]
fn an_offer_height_that_is_not_a_whole_number_in_range_is_refused_with_its_field_and_limit() {
    let (released, _) = released_link(&profile());
    let (_, _, maker, _) = linked(&profile());
    for bad in [
        json!(4_294_967_296_u64),
        json!(-1),
        json!(1.5),
        json!("300"),
        json!(null),
    ] {
        let terms = json!({
            "give": { "asset": "ab".repeat(32), "amount": "100" },
            "want": { "asset": "00".repeat(32), "amount": "5" },
            "expiryHeight": bad,
            "makerNonce": "4",
        })
        .to_string();
        let refused = ops::draft_offer(released, maker, &terms).unwrap_err();
        assert_eq!(code(&refused), "InvalidArgument", "{bad}");
        assert_eq!(refused.details()["problem"], "out-of-range", "{bad}");
        assert_eq!(refused.details()["field"], "expiryHeight", "{bad}");
        assert_eq!(refused.details()["max"], u32::MAX, "{bad}");
    }
}

#[test]
fn the_reads_of_locks_and_assets_are_asked_of_a_relay_and_a_submission_is_not() {
    let (link, _, _, _) = linked(&profile());
    let id = "22".repeat(32);
    for (operation, args, path) in [
        (
            "accountLocks",
            json!({ "address": ADDRESSES[0], "role": "recipient", "kind": "time-lock" }),
            "/account/locks",
        ),
        ("lock", json!({ "lockId": id }), "/lock"),
        ("asset", json!({ "assetId": id }), "/asset"),
        (
            "assetList",
            json!({ "creator": ADDRESSES[0] }),
            "/asset/list",
        ),
        ("assetExits", json!({ "assetId": id }), "/asset/exits"),
    ] {
        let prepared = parse(&ops::link_prepare(link, operation, &args.to_string()).unwrap());
        assert_eq!(prepared["request"]["path"], path, "{operation}");
        ops::call_release(prepared["call"].as_u64().unwrap() as u32).unwrap();
    }
    // The arguments are still held to the bindings' shapes, and what a wallet does not read from a
    // relay stays out (a submission, a validator's list).
    assert_eq!(
        code(&ops::link_prepare(link, "lock", "{}").unwrap_err()),
        "InvalidArgument"
    );
    for operation in ["submit", "validatorList", "finalityStall"] {
        assert_eq!(
            code(&ops::link_prepare(link, operation, "{}").unwrap_err()),
            "InvalidArgument",
            "{operation}"
        );
    }
}

#[test]
fn network_options_can_be_prepared_and_negotiates_history_version() {
    let profile = profile();
    // Before the relay's configuration is accepted, `networkOptions` is refused as unchecked, not
    // as an unknown operation.
    let unchecked = ops::link_new(&profile, "devnet").unwrap();
    assert_eq!(
        code(&ops::link_prepare(unchecked, "networkOptions", "{}").unwrap_err()),
        "RelayNotChecked"
    );
    ops::link_release(unchecked).unwrap();

    let (link, _, _, _) = linked(&profile);
    // Before reading options, block reads do not ask for a history version.
    let before = parse(&ops::link_prepare(link, "block", r#"{"block":{"index":1}}"#).unwrap());
    let before_body = parse(before["request"]["body"].as_str().unwrap());
    assert!(before_body.get("history_version").is_none());
    ops::call_release(before["call"].as_u64().unwrap() as u32).unwrap();

    // `networkOptions` prepares `/network/options` and rejects unexpected arguments.
    assert_eq!(
        code(&ops::link_prepare(link, "networkOptions", r#"{"extra":1}"#).unwrap_err()),
        "InvalidArgument"
    );
    let options_call = parse(&ops::link_prepare(link, "networkOptions", "{}").unwrap());
    assert_eq!(options_call["request"]["method"], "POST");
    assert_eq!(options_call["request"]["path"], "/network/options");
    let options_body = json!({
        "version": { "api_version": "2", "node_version": "0.2.0" },
        "allow": {
            "operation_statuses": [{ "status": "SUCCESS", "successful": true }],
            "operation_types": ["TRANSFER"],
            "errors": [],
            "historical_balance_lookup": false,
            "call_methods": [],
            "balance_exemptions": [],
            "mempool_coins": false,
            "block_hash_case": "lower_case",
            "transaction_hash_case": "lower_case"
        },
        "metadata": {
            "transaction_formats": [1],
            "header_versions": [1],
            "operations": []
        },
        "history_versions": [1]
    })
    .to_string();
    let decoded = parse(&answer(&options_call.to_string(), &options_body));
    assert_eq!(decoded["history_versions"], json!([1]));

    // Once options advertised history version 1, subsequent block and blockTransaction reads carry
    // `history_version: 1`.
    let after = parse(&ops::link_prepare(link, "block", r#"{"block":{"index":1}}"#).unwrap());
    let after_body = parse(after["request"]["body"].as_str().unwrap());
    assert_eq!(after_body["history_version"], 1);
    ops::call_release(after["call"].as_u64().unwrap() as u32).unwrap();

    let hash = "11".repeat(32);
    let tx_args = json!({
        "block": { "index": 1, "hash": hash },
        "transaction": "22".repeat(32),
    })
    .to_string();
    let tx_call = parse(&ops::link_prepare(link, "blockTransaction", &tx_args).unwrap());
    let tx_body = parse(tx_call["request"]["body"].as_str().unwrap());
    assert_eq!(tx_body["history_version"], 1);
    ops::call_release(tx_call["call"].as_u64().unwrap() as u32).unwrap();
    ops::lock().unwrap();
}

#[test]
fn a_swap_offer_is_confirmed_by_digest_signed_by_its_maker_and_taken() {
    let (released, fees) = released_link(&profile());
    let (_, _, maker, taker) = linked(&profile());
    let terms = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
        "makerNonce": "2",
    })
    .to_string();
    // The maker is the held key's account: an offer that names another maker is refused.
    let named = json!({ "maker": ADDRESSES[1], "give": {}, "want": {} }).to_string();
    assert!(ops::draft_offer(released, maker, &named).is_err());
    let drafted = parse(&ops::draft_offer(released, maker, &terms).unwrap());
    let preview = parse(drafted["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "offer");
    assert_eq!(preview["maker"], ADDRESSES[0]);
    let draft = drafted["draft"].as_u64().unwrap() as u32;
    let digest = drafted["digest"].as_str().unwrap();
    // A made-up digest signs nothing, and an offer is not a transaction.
    assert_eq!(
        code(&ops::sign_offer(draft, &"0".repeat(64), false).unwrap_err()),
        "PreviewMismatch"
    );
    assert!(ops::sign(draft, digest).is_err());
    let file = ops::sign_offer(draft, digest, false).unwrap();
    // The draft is spent.
    assert!(ops::sign_offer(draft, digest, false).is_err());
    let read = parse(&ops::offer_read(released, &file).unwrap());
    assert_eq!(read["maker"], ADDRESSES[0]);
    assert_eq!(read["want"]["amount"], "5");

    let swap = parse(&ops::draft_swap(released, fees, taker, "2", &file, None).unwrap());
    let preview = parse(swap["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "swap");
    assert_eq!(preview["operation"]["offer"]["id"], read["id"]);
    confirm_released(&swap);
    // The maker cannot take its own offer.
    assert!(ops::draft_swap(released, fees, maker, "3", &file, None).is_err());
}

#[test]
fn a_name_moves_to_a_new_account_on_an_authorization_the_holder_confirmed() {
    let (link, fees, holder, claimant) = linked(&profile());
    let drafted = parse(
        &ops::draft_name_authorization(link, holder, "alice", ADDRESSES[1], "4", 1_000).unwrap(),
    );
    let preview = parse(drafted["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "name-authorization");
    assert_eq!(preview["name"], "alice");
    assert_eq!(preview["holder"], ADDRESSES[0]);
    assert_eq!(preview["claimant"], ADDRESSES[1]);
    assert_eq!(preview["holderNonce"], "4");
    assert_eq!(preview["expiry"], 1_000);
    assert_eq!(preview["chainId"], "27668");
    assert_eq!(preview["genesisHash"], GENESIS);
    let draft = drafted["draft"].as_u64().unwrap() as u32;
    let digest = drafted["digest"].as_str().unwrap();
    // An authorization is not a transaction, and a made-up digest signs nothing.
    assert_eq!(
        code(&ops::sign(draft, digest).unwrap_err()),
        "InvalidArgument"
    );
    assert_eq!(
        code(&ops::sign_name_authorization(draft, &"0".repeat(64)).unwrap_err()),
        "PreviewMismatch"
    );
    let authorization = ops::sign_name_authorization(draft, digest).unwrap();
    let carried = parse(&authorization);
    assert_eq!(carried["holder"], ADDRESSES[0]);
    assert_eq!(carried["claimant"], ADDRESSES[1]);
    assert_eq!(carried["entries"][0]["member"], 0);
    // Spent.
    assert_eq!(
        code(&ops::sign_name_authorization(draft, digest).unwrap_err()),
        "KeyReleased"
    );
    // The holder cannot be the claimant, in the authorization or in the claim.
    assert_eq!(
        code(
            &ops::draft_name_authorization(link, holder, "alice", ADDRESSES[0], "4", 1_000)
                .unwrap_err()
        ),
        "BuildRefused"
    );
    let refused =
        ops::draft_name_claim(link, fees, holder, &authorization, "4", "10", None).unwrap_err();
    assert_eq!(code(&refused), "BuildRefused");
    // A holder whose nonce moved on, or a height at the expiry, voids it.
    let stale =
        ops::draft_name_claim(link, fees, claimant, &authorization, "5", "10", None).unwrap_err();
    assert_eq!(stale.details()["problem"], "stale-authorization");
    let expired =
        ops::draft_name_claim(link, fees, claimant, &authorization, "4", "1000", None).unwrap_err();
    assert_eq!(expired.details()["problem"], "authorization-expired");

    let claim = parse(
        &ops::draft_name_claim(link, fees, claimant, &authorization, "4", "10", None).unwrap(),
    );
    let preview = parse(claim["preview"].as_str().unwrap());
    assert_eq!(preview["kind"], "name-claim");
    assert_eq!(preview["sender"], ADDRESSES[1]);
    assert_eq!(preview["nonce"], "1");
    assert_eq!(
        preview["operation"],
        json!({ "name": "alice", "holder": ADDRESSES[0], "holderNonce": "4", "expiry": 1_000 })
    );
    // A transaction draft is not an authorization.
    let claim_draft = claim["draft"].as_u64().unwrap() as u32;
    assert_eq!(
        code(
            &ops::sign_name_authorization(claim_draft, claim["digest"].as_str().unwrap())
                .unwrap_err()
        ),
        "InvalidArgument"
    );
    confirm(&claim);
    ops::lock().unwrap();
}

/// The chain the fixture link serves, made the way a website's server makes it.
fn server_chain() -> iceroot_sdk_bindings::id::chain::IdChainHandle {
    let network = format!(
        r#"{{"name":"devnet","chainId":27668,"hrp":"tice","genesisHash":"{GENESIS}","epoch":"2026-01-01T00:00:00Z","token":{{"symbol":"ROOT","decimals":18}},"slip44":1}}"#
    );
    let profile = iceroot_sdk_bindings::profile::from_json(&profile()).unwrap();
    iceroot_sdk_bindings::id::chain::IdChainHandle::load(&profile, &network).unwrap()
}

const ORIGIN: &str = "https://validators.example";
const NONCE: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const ISSUED: u64 = 1_790_426_096;
const NOW: f64 = 1_790_426_097_000.0;

fn sign_in_text(public_key: &str, origin: &str) -> String {
    iceroot_sdk_bindings::id::signin::build_sign_in(
        &server_chain(),
        &json!({
            "origin": origin, "publicKey": public_key, "nonce": NONCE,
            "issuedAt": ISSUED, "expiresAt": ISSUED + 300,
        })
        .to_string(),
    )
    .unwrap()
}

#[test]
fn a_message_is_signed_for_the_held_key_and_verifies_and_a_sign_in_is_refused_here() {
    let (link, _fees, key, other) = linked(&profile());
    let info = parse(&ops::key_info(key).unwrap());
    let signed = parse(&ops::message_sign(link, key, "hello website").unwrap());
    assert_eq!(signed["address"], ADDRESSES[0]);
    assert_eq!(signed["publicKey"], info["publicKey"]);
    assert_eq!(signed["algorithm"], "ml-dsa-65");
    assert_eq!(signed["network"], "devnet");
    assert!(iceroot_sdk_bindings::id::signin::verify_message(
        &server_chain(),
        b"hello website",
        signed["publicKey"].as_str().unwrap(),
        signed["signature"].as_str().unwrap(),
    ));
    // Not the signature of another text, and not of the other key's.
    assert!(!iceroot_sdk_bindings::id::signin::verify_message(
        &server_chain(),
        b"hello websitf",
        signed["publicKey"].as_str().unwrap(),
        signed["signature"].as_str().unwrap(),
    ));
    let other_info = parse(&ops::key_info(other).unwrap());
    assert!(!iceroot_sdk_bindings::id::signin::verify_message(
        &server_chain(),
        b"hello website",
        other_info["publicKey"].as_str().unwrap(),
        signed["signature"].as_str().unwrap(),
    ));
    // Control characters are signed as given; the screen of the wallet shows them escaped.
    ops::message_sign(link, key, "line one\nline\u{202e}two").unwrap();

    // The answer is public data only: no seed, no phrase word, nothing but the five members.
    let members: Vec<&String> = signed.as_object().unwrap().keys().collect();
    assert_eq!(members.len(), 5, "{members:?}");
    for word in PHRASE.split_whitespace() {
        if word.len() > 4 {
            assert!(!signed.to_string().contains(word));
        }
    }

    // The size limit: 4096 bytes are signed, one byte more has one stable code.
    ops::message_sign(link, key, &"a".repeat(4096)).unwrap();
    let refused = ops::message_sign(link, key, &"a".repeat(4097)).unwrap_err();
    assert_eq!(code(&refused), "MessageTooLong");
    // Bytes, not characters.
    let refused = ops::message_sign(link, key, &"\u{e9}".repeat(2049)).unwrap_err();
    assert_eq!(code(&refused), "MessageTooLong");

    // A sign-in message is signed by the sign-in call only.
    let text = sign_in_text(info["publicKey"].as_str().unwrap(), ORIGIN);
    let refused = ops::message_sign(link, key, &text).unwrap_err();
    assert_eq!(code(&refused), "InvalidArgument");
    // Released handles and a link whose relay was not read are refused.
    let fresh = ops::link_new(&profile(), "devnet").unwrap();
    assert_eq!(
        code(&ops::message_sign(fresh, key, "x").unwrap_err()),
        "RelayNotChecked"
    );
    ops::lock().unwrap();
    assert_eq!(
        code(&ops::message_sign(link, key, "x").unwrap_err()),
        "KeyReleased"
    );
}

#[test]
fn a_sign_in_is_checked_for_origin_key_network_and_time_and_signed_only_when_every_check_passes() {
    let (link, _fees, key, other) = linked(&profile());
    let info = parse(&ops::key_info(key).unwrap());
    let public_key = info["publicKey"].as_str().unwrap().to_owned();
    let text = sign_in_text(&public_key, ORIGIN);

    let fields = parse(&ops::sign_in_check(link, key, &text, ORIGIN, NOW).unwrap());
    assert_eq!(fields["origin"], ORIGIN);
    assert_eq!(fields["uri"], format!("{ORIGIN}/login"));
    assert_eq!(fields["network"], "devnet");
    assert_eq!(fields["address"], ADDRESSES[0]);
    assert_eq!(fields["publicKey"], public_key);

    let signed = parse(&ops::sign_in_sign(link, key, &text, ORIGIN, NOW).unwrap());
    assert_eq!(signed["address"], ADDRESSES[0]);
    let verified = iceroot_sdk_bindings::id::signin::verify_sign_in(
        &server_chain(),
        &text,
        &json!({ "origin": ORIGIN, "publicKey": public_key, "address": ADDRESSES[0] }).to_string(),
        NOW,
        signed["signature"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(parse(&verified)["nonce"], NONCE);

    // Every refusal is InvalidSignIn, from the check and again from the signing call.
    let refuse = |message: &str, origin: &str, key: u32, now: f64| {
        let check = ops::sign_in_check(link, key, message, origin, now).unwrap_err();
        let sign = ops::sign_in_sign(link, key, message, origin, now).unwrap_err();
        assert_eq!(code(&check), "InvalidSignIn", "{check:?}");
        assert_eq!(code(&sign), "InvalidSignIn", "{sign:?}");
    };
    // Another origin than the page's: the text names a site that is not the one asking.
    refuse(&text, "https://evil.example", key, NOW);
    refuse(&text, "https://validators.example.evil.example", key, NOW);
    refuse(&text, "http://validators.example", key, NOW);
    refuse(&text, "https://validators.example:8443", key, NOW);
    // A text for another site, asked by this one.
    let elsewhere = sign_in_text(&public_key, "https://other.example");
    refuse(&elsewhere, ORIGIN, key, NOW);
    // The text's URI is not the origin's login page.
    let moved = text.replace(&format!("{ORIGIN}/login"), &format!("{ORIGIN}/steal"));
    refuse(&moved, ORIGIN, key, NOW);
    // Another key than the one named.
    refuse(&text, ORIGIN, other, NOW);
    // Expired, and not yet issued.
    refuse(&text, ORIGIN, key, NOW + 400_000.0);
    refuse(&text, ORIGIN, key, NOW - 120_000.0);
    // Another network.
    let network = text.replace("Network: devnet", "Network: mainnet");
    refuse(&network, ORIGIN, key, NOW);
    // Not a sign-in at all.
    refuse("hello", ORIGIN, key, NOW);
    // A time that is not a whole number of milliseconds.
    assert!(ops::sign_in_sign(link, key, &text, ORIGIN, 1.5).is_err());
    ops::lock().unwrap();
}

#[test]
fn a_relay_that_is_not_root_with_eighteen_decimals_is_refused_and_an_unpinned_chain_signs_nothing()
{
    let link = ops::link_new(&profile(), "devnet").unwrap();
    let eight = CONFIGURATION.replacen("\"decimals\":18", "\"decimals\":8", 1);
    assert_ne!(eight, CONFIGURATION);
    let refused = ops::link_accept(link, 200, "[]", eight.as_bytes()).unwrap_err();
    assert_eq!(code(&refused), "WrongToken");
    // Nothing else of that relay can be asked.
    let refused = ops::link_prepare(link, "networkFees", "{}").unwrap_err();
    assert_eq!(code(&refused), "RelayNotChecked");

    // A profile that pins nothing builds no transaction.
    let (link, fees, key, _) = linked(&unpinned());
    let outputs = json!([{ "address": ADDRESSES[1], "amount": "1" }]).to_string();
    let refused = ops::draft_transfer(link, fees, key, "1", &outputs, None).unwrap_err();
    assert_eq!(code(&refused), "ChainNotPinned");
    ops::lock().unwrap();
}

#[test]
fn amounts_use_eighteen_decimals() {
    let parsed = parse(&ops::amount_parse("0.000000000000000001").unwrap());
    assert_eq!(parsed["baseUnits"], "1");
    assert_eq!(ops::amount_format("1000000000000000000").unwrap(), "1");
    assert_eq!(
        code(&ops::amount_parse("0.0000000000000000001").unwrap_err()),
        "InvalidAmount"
    );
}

/// The Argon2 time of a web-preset keystore, written and opened in the same build, printed for the
/// report (the browser's own time is measured in the wallet's tests).
#[test]
fn the_web_preset_is_timed() {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let now = js_sys::Date::now;
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
    };
    let start = now();
    let sealed = sealed();
    let sealed_ms = now() - start;
    let start = now();
    ops::wallet_unlock(
        &profile(),
        sealed["keystore"].as_str().unwrap(),
        &mut bytes(PASSWORD),
        1,
    )
    .unwrap();
    let unlock_ms = now() - start;
    ops::lock().unwrap();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web_sys_log(&format!(
        "ARGON2-WEB seal+reopen {sealed_ms:.0} ms, unlock {unlock_ms:.0} ms"
    ));
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    println!("ARGON2-WEB native seal+reopen {sealed_ms:.0} ms, unlock {unlock_ms:.0} ms");
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn web_sys_log(text: &str) {
    // Printed by the test runner as the test's output.
    wasm_bindgen_test::console_log!("{text}");
}

// ---- keystores across builds -------------------------------------------------------------------

const RUST_WEB: &str = include_str!("data/rust-web.irks");
const RUST_MOBILE: &str = include_str!("data/rust-mobile.irks");
const RUST_DESKTOP: &str = include_str!("data/rust-desktop.irks");
const WASM_WEB: &str = include_str!("data/wasm-web.irks");

/// Writes the pinned devnet profile the Node tests use (`tests/data/profile.json`).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
#[ignore = "writes the profile fixture"]
fn write_profile_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/profile.json");
    std::fs::write(path, profile()).unwrap();
}

/// Writes the keystores of the fixture phrase at the three presets with native Rust (the
/// keystore crate directly). Run by hand to renew the fixtures:
/// `cargo test -p iceroot-sdk-wasm --release --test flows -- --ignored write_rust_fixtures`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
#[ignore = "writes the byte fixtures"]
fn write_rust_fixtures() {
    use iceroot_sdk::keystore::{self, Payload, Preset};
    let mnemonic = iceroot_sdk::phrase::Mnemonic::parse(PHRASE.trim()).unwrap();
    let payload = Payload::bip39_entropy(mnemonic.entropy()).unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    for (name, preset) in [
        ("rust-web.irks", Preset::Web),
        ("rust-mobile.irks", Preset::Mobile),
        ("rust-desktop.irks", Preset::Desktop),
    ] {
        let stored = keystore::encrypt(&payload, PASSWORD, preset.params()).unwrap();
        std::fs::write(dir.join(name), keystore::armor(&stored)).unwrap();
    }
}

fn opens_to_the_first_address(keystore: &str) {
    let listed = ops::wallet_unlock(&profile(), keystore.trim(), &mut bytes(PASSWORD), 1).unwrap();
    assert_eq!(parse(&listed)[0]["address"], ADDRESSES[0]);
    ops::lock().unwrap();
}

#[test]
fn keystores_written_by_native_rust_at_the_web_and_mobile_presets_open_here() {
    opens_to_the_first_address(RUST_WEB);
    opens_to_the_first_address(RUST_MOBILE);
}

#[test]
fn a_keystore_at_the_desktop_preset_opens_in_the_browser_up_to_its_ceiling() {
    // 256 MiB is the browser's ceiling: opened as it is, and kept byte for byte by a restore.
    opens_to_the_first_address(RUST_DESKTOP);
    let kept =
        parse(&ops::wallet_restore(&profile(), RUST_DESKTOP.trim(), &mut bytes(PASSWORD)).unwrap());
    assert_eq!(kept["moved"], false);
    assert_eq!(kept["keystore"], RUST_DESKTOP.trim());
}

#[test]
fn a_keystore_written_by_the_wasm_module_opens_in_native_rust_and_in_wasm() {
    // The committed file was written by the built module (tests/node, UPDATE_FIXTURES=1); here it
    // is opened by whichever build runs this test, natively and in WebAssembly.
    opens_to_the_first_address(WASM_WEB);
    let bytes = iceroot_sdk_bindings::keystore::keystore_dearmor(WASM_WEB.trim()).unwrap();
    let header = parse(&iceroot_sdk_bindings::keystore::keystore_inspect(&bytes).unwrap());
    assert_eq!(header["memoryKib"], 64 * 1024);
}

#[test]
fn a_whole_number_of_a_parameter_is_in_range_or_refused() {
    use iceroot_sdk_wasm::ops::{whole_number, whole_number_text};
    assert_eq!(whole_number(0.0, "x", u32::MAX).unwrap(), 0);
    assert_eq!(
        whole_number(4_294_967_295.0, "x", u32::MAX).unwrap(),
        u32::MAX
    );
    assert_eq!(whole_number(18.0, "x", 18).unwrap(), 18);
    for bad in [
        4_294_967_296.0,
        -1.0,
        1.5,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let refused = whole_number(bad, "expiryHeight", u32::MAX).unwrap_err();
        assert_eq!(code(&refused), "InvalidArgument", "{bad}");
        assert_eq!(refused.details()["problem"], "out-of-range");
        assert_eq!(refused.details()["field"], "expiryHeight");
    }
    assert!(whole_number(19.0, "decimals", 18).is_err());
    assert_eq!(
        whole_number_text("4294967295", "x", u32::MAX).unwrap(),
        u32::MAX
    );
    assert_eq!(whole_number_text("007", "x", u32::MAX).unwrap(), 7);
    for bad in [
        "",
        "-1",
        "+1",
        "1.5",
        "4294967296",
        "abc",
        " 7",
        "7 ",
        "1e3",
        "99999999999",
    ] {
        assert!(whole_number_text(bad, "x", u32::MAX).is_err(), "{bad:?}");
    }
}
