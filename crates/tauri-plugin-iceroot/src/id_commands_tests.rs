//! Tests of the ID chain commands' work, against a relay that answers from recorded replies
//! (the first block of the file) and against a real development network (the last test, which
//! runs only when asked for). Each calls the function a command calls, with the plugin's state,
//! so what is tested is what a webview reaches.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iceroot_sdk::Profile;
use iceroot_sdk::profile::IdDevnetOptions;
use iceroot_sdk_bindings::id::keys::IdKey;
use serde_json::{Value, json};

use crate::codec::Secret;
use crate::id::{self, DraftInfo};
use crate::link;
use crate::state::{Iceroot, Page};

const PHRASE: &str =
    include_str!("../../../vectors/heartwood/id/devnet-fixtures/devnet-phrase.txt");
const CONFIGURATION: &str = include_str!("testdata/configuration.json");
const FEES: &str = include_str!("testdata/fees.json");
const GENESIS: &str = "6c682c47c636de7d1f89ec1ee80caa9b669a260ecff1e40c0f63c7d7fc2f46f0";
const OTHER: &str = "tice1a6tx5cs3yja4fnf2tya27kkkrn65f0yy6a3gjq9rxve2y2uvyzzs4j38de";

fn secret(text: &str) -> Secret {
    serde_json::from_value(json!(text.as_bytes())).unwrap()
}

/// A relay on a free loopback port that answers the routes the plugin reads from recorded
/// replies. `submit` is what `/transaction/submit` says (status, body) once `accept` is set.
struct Relay {
    url: String,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    /// The id the relay admits on `/transaction/submit`; none means it refuses.
    accept: Arc<Mutex<Option<String>>>,
    /// The nonces `/account/details` answers: (confirmed, pending).
    nonces: Arc<Mutex<(u64, u64)>>,
    /// The nonces `/account/details` answers for one address in place of `nonces`.
    account_nonces: Arc<Mutex<std::collections::HashMap<String, (u64, u64)>>>,
    /// The refusal code `/transaction/submit` names for the transaction while `accept` is none.
    refusal: Arc<Mutex<Option<String>>>,
    /// The `transaction_identifier` hash included on that refusal, when set.
    refusal_id: Arc<Mutex<Option<String>>>,
    /// A whole answer (status, body) of `/transaction/submit` in place of a verdict, when set.
    submit_answer: Arc<Mutex<Option<(u16, String)>>>,
    /// When set, `/transaction/submit` closes the connection without writing an answer.
    drop_submit: Arc<AtomicBool>,
    /// What `/network/configuration` answers.
    configuration: Arc<Mutex<String>>,
    /// A route that waits this many milliseconds before it answers.
    slow: Arc<Mutex<Option<(String, u64)>>>,
    /// What `/network/fees` answers.
    fees: Arc<Mutex<String>>,
}

impl Relay {
    fn start() -> Relay {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/api", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let accept = Arc::new(Mutex::new(None));
        let nonces = Arc::new(Mutex::new((4, 6)));
        let account_nonces = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let refusal = Arc::new(Mutex::new(None));
        let refusal_id = Arc::new(Mutex::new(None));
        let submit_answer: Arc<Mutex<Option<(u16, String)>>> = Arc::new(Mutex::new(None));
        let whole = submit_answer.clone();
        let drop_submit = Arc::new(AtomicBool::new(false));
        let drop_it = drop_submit.clone();
        let configuration = Arc::new(Mutex::new(CONFIGURATION.to_owned()));
        let slow = Arc::new(Mutex::new(None));
        let fees = Arc::new(Mutex::new(FEES.to_owned()));
        let f = fees.clone();
        let rid = refusal_id.clone();
        let (s, v, a, n, r, c, w) = (
            stop.clone(),
            seen.clone(),
            accept.clone(),
            nonces.clone(),
            refusal.clone(),
            configuration.clone(),
            slow.clone(),
        );
        let m = account_nonces.clone();
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut data = Vec::new();
                let mut chunk = [0u8; 8192];
                let body = loop {
                    let Ok(read) = stream.read(&mut chunk) else {
                        break String::new();
                    };
                    data.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|n| n.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if rest.len() >= length || read == 0 {
                            break rest.to_owned();
                        }
                    } else if read == 0 {
                        break String::new();
                    }
                };
                let head = String::from_utf8_lossy(&data).into_owned();
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .trim_start_matches("/api")
                    .to_owned();
                v.lock().unwrap().push(path.clone());
                let wait = w
                    .lock()
                    .unwrap()
                    .clone()
                    .filter(|(route, _)| *route == path)
                    .map(|(_, ms)| ms);
                if let Some(ms) = wait {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let (status, reply) = match path.as_str() {
                    "/network/list" => (
                        200,
                        json!({"network_identifiers":[{"blockchain":"iceroot","network":"devnet"}]})
                            .to_string(),
                    ),
                    "/network/configuration" => (200, c.lock().unwrap().clone()),
                    "/network/fees" => (200, f.lock().unwrap().clone()),
                    "/account/details" => {
                        let address = request["account_identifier"]["address"]
                            .as_str()
                            .unwrap_or(OTHER);
                        let (confirmed, pending) = m
                            .lock()
                            .unwrap()
                            .get(address)
                            .copied()
                            .unwrap_or(*n.lock().unwrap());
                        (
                            200,
                            json!({
                                "block_identifier": {"index": 937, "hash": "7ca894f1230e48a7d342b5d96bbc25b7ac11138e5940d6c2c03317943067c7c8"},
                                "timestamp": 1795949269000_u64,
                                "address": address,
                                "exists": true,
                                "nonce": confirmed.to_string(),
                                "mempool_nonce": pending.to_string(),
                                "authentication": {"state": "key", "key_id": "7fda9c98370a1c40b337eba160af804c2597ee9e4b1c6398d00603f9e96bdc17"},
                                "ever_validator": false
                            })
                            .to_string(),
                        )
                    }
                    "/transaction/submit" if drop_it.load(Ordering::SeqCst) => {
                        drop(stream);
                        continue;
                    }
                    "/transaction/submit" if whole.lock().unwrap().is_some() => {
                        whole.lock().unwrap().clone().unwrap()
                    }
                    "/transaction/submit" => match a.lock().unwrap().clone() {
                        Some(id) => (
                            200,
                            json!({
                                "accepted": [{"hash": id}],
                                "broadcast": [{"hash": id}],
                                "excess": [],
                                "invalid": []
                            })
                            .to_string(),
                        ),
                        None => {
                            let invalid = match r.lock().unwrap().clone() {
                                Some(code) => {
                                    let mut entry = json!({
                                        "index": 0,
                                        "error": {
                                            "code": 3000,
                                            "message": "transaction_refused",
                                            "retriable": false,
                                            "details": { "refusal": code }
                                        }
                                    });
                                    if let Some(hash) = rid.lock().unwrap().clone() {
                                        entry["transaction_identifier"] = json!({ "hash": hash });
                                    }
                                    json!([entry])
                                }
                                None => json!([]),
                            };
                            (
                                422,
                                json!({
                                    "accepted": [],
                                    "broadcast": [],
                                    "excess": [],
                                    "invalid": invalid
                                })
                                .to_string(),
                            )
                        }
                    },
                    _ => (404, "{}".to_owned()),
                };
                let text = match status {
                    200 => "OK",
                    404 => "Not Found",
                    _ => "Unprocessable Entity",
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} {text}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        Relay {
            url,
            stop,
            seen,
            accept,
            nonces,
            account_nonces,
            refusal,
            refusal_id,
            submit_answer,
            drop_submit,
            configuration,
            slow,
            fees,
        }
    }

    /// The relay states a milestone with the whole asset release on and the specification's
    /// surcharges (75 ROOT is 2,400,000 fee units at the base rate, 1 ROOT is 32,000).
    fn release_assets(&self) {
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
        *self.configuration.lock().unwrap() = configuration.to_string();
        let mut fees: Value = serde_json::from_str(FEES).unwrap();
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
        *self.fees.lock().unwrap() = fees.to_string();
    }

    /// A profile that pins the chain of the recorded replies: the holder's saved choice.
    fn profile(&self) -> Profile {
        Profile::id_devnet(IdDevnetOptions {
            relays: vec![self.url.clone()],
            chain_id: Some("27668".to_owned()),
            genesis_hash: Some(GENESIS.to_owned()),
            ..IdDevnetOptions::default()
        })
        .unwrap()
    }

    /// A profile that pins nothing: the relay would be the only word on its chain.
    fn unpinned(&self) -> Profile {
        Profile::id_devnet(IdDevnetOptions {
            relays: vec![self.url.clone()],
            ..IdDevnetOptions::default()
        })
        .unwrap()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(future)
}

fn setup(relay: &Relay) -> (Iceroot, Page, u64, u64) {
    let state = Iceroot::default();
    let page = state.page("main", "main");
    let profile = relay.profile();
    let key = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 0).unwrap();
    let opened = run(id::link_open(&state, &page, &profile)).unwrap();
    (state, page, key.key, opened.link)
}

fn transfer(state: &Iceroot, page: &Page, link: u64, key: u64, memo: Option<&str>) -> DraftInfo {
    let outputs = json!([{"address": OTHER, "amount": "1"}]).to_string();
    run(id::draft_transfer(state, page, link, key, &outputs, memo)).unwrap()
}

#[test]
fn a_phrase_makes_the_same_account_as_the_sdk_and_the_page_gets_no_secret() {
    let relay = Relay::start();
    let state = Iceroot::default();
    let page = state.page("main", "main");
    let profile = relay.profile();
    let info = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 0).unwrap();
    let direct =
        IdKey::from_phrase(&profile, PHRASE.trim().to_owned(), 0, 0, String::new()).unwrap();
    assert_eq!(
        info.public_key,
        iceroot_sdk_bindings::id::hex_encode(&direct.public_key().unwrap())
    );
    assert!(info.address.starts_with("tice1"));
    let shown = serde_json::to_string(&info).unwrap();
    for word in PHRASE.split_whitespace().take(3) {
        assert!(!shown.contains(word));
    }
    // Another index is another account; a bad phrase is refused without echoing it.
    let second = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 1).unwrap();
    assert_ne!(second.address, info.address);
    let bad = id::key_from_phrase(&state, &page, &profile, secret("not a phrase at all"), 0, 0)
        .unwrap_err();
    assert!(!bad.to_string().contains("not a phrase at all"));
}

#[test]
fn key_info_gives_the_address_for_a_prefix_and_refuses_a_released_key() {
    let relay = Relay::start();
    let (state, _page, key, _link) = setup(&relay);
    let (address, public) = id::key_info(&state, "main", key, "tice").unwrap();
    let (ice, same) = id::key_info(&state, "main", key, "ice").unwrap();
    assert!(address.starts_with("tice1") && ice.starts_with("ice1"));
    assert_eq!(public, same);
    assert!(id::key_info(&state, "main", key, "btc").is_err());
    assert_eq!(
        id::key_info(&state, "other", key, "tice")
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    state.release_id_key("main", key);
    assert_eq!(
        id::key_info(&state, "main", key, "tice")
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    // Releasing again is not an error.
    state.release_id_key("main", key);
}

#[test]
fn a_keystore_opens_to_a_held_key_and_a_wrong_password_holds_nothing() {
    let relay = Relay::start();
    let profile = relay.profile();
    let mut phrase = PHRASE.trim().as_bytes().to_vec();
    let mut password = b"correct horse battery".to_vec();
    let params = json!({"memoryKib": 64 * 1024, "iterations": 4, "parallelism": 4}).to_string();
    let keystore =
        iceroot_sdk_bindings::keystore::keystore_encrypt(&mut phrase, &mut password, &params)
            .unwrap();
    let key = id::derive_from_keystore(
        &profile,
        &keystore,
        secret("correct horse battery"),
        0,
        0,
        None,
    )
    .unwrap();
    let direct =
        IdKey::from_phrase(&profile, PHRASE.trim().to_owned(), 0, 0, String::new()).unwrap();
    assert_eq!(key.public_key().unwrap(), direct.public_key().unwrap());
    let wrong = id::derive_from_keystore(
        &profile,
        &keystore,
        secret("wrong horse battery"),
        0,
        0,
        None,
    )
    .unwrap_err();
    assert!(!wrong.to_string().contains("wrong horse"));
    // A keystore that asks for more memory than the caller allows is refused before the work.
    assert!(
        id::derive_from_keystore(
            &profile,
            &keystore,
            secret("correct horse battery"),
            0,
            0,
            Some(1024)
        )
        .is_err()
    );
}

#[test]
fn a_link_reads_the_chain_and_a_relay_of_another_chain_is_refused() {
    let relay = Relay::start();
    let state = Iceroot::default();
    let page = state.page("main", "main");
    let opened = run(link::open(&state, &page, &relay.unpinned())).unwrap();
    let value = serde_json::to_value(&opened).unwrap();
    assert_eq!(value["network"], "devnet");
    assert_eq!(value["chainId"], "27668");
    assert_eq!(value["hrp"], "tice");
    assert_eq!(value["pinned"], false);
    assert_eq!(value["token"], json!({"symbol": "ROOT", "decimals": 18}));
    // A profile that pins another chain id is refused, and nothing is held.
    let pinned = Profile::id_devnet(IdDevnetOptions {
        relays: vec![relay.url.clone()],
        chain_id: Some("1".to_owned()),
        genesis_hash: Some("00".repeat(32)),
        ..IdDevnetOptions::default()
    })
    .unwrap();
    let refused = run(link::open(&state, &page, &pinned)).unwrap_err();
    assert_eq!(refused.code(), "WrongChain");
    state.release_link("main", value["link"].as_u64().unwrap());
    assert_eq!(
        run(id::pending_nonce(
            &state,
            "main",
            value["link"].as_u64().unwrap(),
            OTHER
        ))
        .unwrap_err()
        .code(),
        "KeyReleased"
    );
}

#[test]
fn the_pending_nonce_counts_the_relays_pool() {
    let relay = Relay::start();
    let (state, _page, _key, link) = setup(&relay);
    assert_eq!(
        run(id::pending_nonce(&state, "main", link, OTHER)).unwrap(),
        "7"
    );
    *relay.nonces.lock().unwrap() = (9, 9);
    assert_eq!(
        run(id::pending_nonce(&state, "main", link, OTHER)).unwrap(),
        "10"
    );
    // Another webview cannot use the link, and a bad address is refused before any request.
    assert!(run(id::pending_nonce(&state, "other", link, OTHER)).is_err());
    let before = relay.seen.lock().unwrap().len();
    assert!(run(id::pending_nonce(&state, "main", link, "not-an-address")).is_err());
    assert_eq!(relay.seen.lock().unwrap().len(), before);
}

#[test]
fn a_transfer_is_previewed_signed_and_read_back_as_the_same_transaction() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let draft = transfer(&state, &page, link, key, Some("rent"));
    let preview: Value = serde_json::from_str(&draft.preview).unwrap();
    assert_eq!(preview["kind"], "transfer");
    assert_eq!(preview["nonce"], "7");
    assert_eq!(preview["memo"], "rent");
    assert_eq!(preview["network"], "devnet");
    assert_eq!(preview["chainId"], "27668");
    assert_eq!(preview["operation"]["outputs"][0]["amount"], "1");
    assert_eq!(preview["operation"]["outputs"][0]["address"], OTHER);
    assert!(preview["fee"].is_string() && preview["feeFloor"].is_string());
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    let summary: Value = serde_json::from_str(&signed.summary).unwrap();
    for member in ["id", "kind", "sender", "nonce", "fee", "memo", "operation"] {
        assert_eq!(summary[member], preview[member], "{member}");
    }
    assert_eq!(signed.id, preview["id"].as_str().unwrap());
    // The draft is spent, and nothing of a signature reaches the page.
    assert_eq!(
        id::sign(&state, &page, draft.draft).unwrap_err().code(),
        "KeyReleased"
    );
    let text = format!("{} {}", draft.preview, signed.summary);
    assert!(
        !text.contains("\"signature\"")
            && !text.contains("signingPayload")
            && !text.contains("witness")
    );
}

/// Signs `draft` and checks that what was signed reads back as its preview, with nothing of a
/// signature in either, and that the draft is spent.
fn confirm(state: &Iceroot, page: &Page, draft: &DraftInfo) -> Value {
    let preview: Value = serde_json::from_str(&draft.preview).unwrap();
    let signed = id::sign(state, page, draft.draft).unwrap();
    let summary: Value = serde_json::from_str(&signed.summary).unwrap();
    for member in ["id", "kind", "sender", "nonce", "fee", "memo", "operation"] {
        assert_eq!(summary[member], preview[member], "{member}");
    }
    assert_eq!(signed.id, preview["id"].as_str().unwrap());
    assert_eq!(
        id::sign(state, page, draft.draft).unwrap_err().code(),
        "KeyReleased"
    );
    let text = format!("{} {}", draft.preview, signed.summary);
    assert!(
        !text.contains("\"signature\"")
            && !text.contains("signingPayload")
            && !text.contains("witness")
    );
    preview
}

/// The address of the fixture phrase's account 1.
const SECOND: &str = "tice1xrrcjmrhxnpuf7c6sxm3g6p8gj87kfufdz22gu4ln36fefxdrmwq2cpjpk";

#[test]
fn a_burn_a_vote_and_a_name_are_previewed_signed_and_read_back() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let burn = run(id::draft_burn(
        &state,
        &page,
        link,
        key,
        "20000000000000000",
        Some("gone"),
    ))
    .unwrap();
    let preview = confirm(&state, &page, &burn);
    assert_eq!(preview["kind"], "burn");
    assert_eq!(preview["nonce"], "7");
    assert_eq!(preview["memo"], "gone");
    assert_eq!(preview["network"], "devnet");
    assert_eq!(preview["chainId"], "27668");
    assert_eq!(
        preview["operation"],
        json!({ "amount": "20000000000000000" })
    );

    let entries: Vec<Value> = (0..20u8)
        .map(|i| json!({ "validator": format!("v{}", char::from(b'a' + i)), "basisPoints": 500 }))
        .collect();
    let entries = Value::Array(entries).to_string();
    let vote = run(id::draft_vote(&state, &page, link, key, &entries, None)).unwrap();
    let preview = confirm(&state, &page, &vote);
    assert_eq!(preview["kind"], "vote");
    assert_eq!(
        preview["operation"]["entries"].as_array().unwrap().len(),
        20
    );
    let few = json!([{ "validator": "va", "basisPoints": 10_000 }]).to_string();
    assert_eq!(
        run(id::draft_vote(&state, &page, link, key, &few, None))
            .unwrap_err()
            .code(),
        "BuildRefused"
    );

    let name = run(id::draft_name_register(
        &state, &page, link, key, "alice", None,
    ))
    .unwrap();
    let preview = confirm(&state, &page, &name);
    assert_eq!(preview["kind"], "name-register");
    assert_eq!(preview["operation"], json!({ "name": "alice" }));
    // The configuration was read again for the name lists in force.
    assert!(
        relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|path| *path == "/network/configuration")
            .count()
            >= 2
    );
    for refused in ["Alice", "iceroothq"] {
        let error = run(id::draft_name_register(
            &state, &page, link, key, refused, None,
        ))
        .unwrap_err();
        assert_eq!(error.code(), "InvalidName", "{refused}");
    }
    assert_eq!(
        run(id::draft_burn(&state, &page, link, key, "0", None))
            .unwrap_err()
            .code(),
        "BuildRefused"
    );
}

#[test]
fn an_asset_transfer_is_built_only_under_the_asset_release_the_relay_states() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let asset = "ab".repeat(32);
    let outputs = json!([{ "address": SECOND, "amount": "700" }]).to_string();
    // The fixture's milestone has no asset release: nothing is built or held.
    let refused = run(id::draft_asset_transfer(
        &state, &page, link, key, &asset, &outputs, None,
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    assert_eq!(refused.details()["reason"], "asset_not_accepted");
    assert!(state.with("main", |handles| handles.drafts.is_empty()));

    // The relay's configuration now states a milestone with the release on; it is read again.
    let mut configuration: Value = serde_json::from_str(CONFIGURATION).unwrap();
    configuration["milestone"]["seedbed.assets"] = json!(true);
    *relay.configuration.lock().unwrap() = configuration.to_string();
    let drafted = run(id::draft_asset_transfer(
        &state,
        &page,
        link,
        key,
        &asset,
        &outputs,
        Some("stock"),
    ))
    .unwrap();
    let preview = confirm(&state, &page, &drafted);
    assert_eq!(preview["kind"], "transfer");
    assert_eq!(preview["memo"], "stock");
    assert_eq!(preview["operation"]["asset"], asset);
    assert_eq!(preview["operation"]["outputs"][0]["amount"], "700");
    // The fee is in ROOT, at the floor of a ROOT transfer of the same length, which names no
    // asset.
    let root = run(id::draft_transfer(
        &state,
        &page,
        link,
        key,
        &outputs,
        Some("stock"),
    ))
    .unwrap();
    let root: Value = serde_json::from_str(&root.preview).unwrap();
    assert_eq!(root["fee"], preview["fee"]);
    assert!(root["operation"].get("asset").is_none());
    assert_eq!(
        run(id::draft_asset_transfer(
            &state,
            &page,
            link,
            key,
            &"AB".repeat(32),
            &outputs,
            None,
        ))
        .unwrap_err()
        .code(),
        "InvalidAsset"
    );
}

#[test]
fn the_asset_group_is_previewed_signed_and_read_back_and_never_before_its_release() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let asset = "cd".repeat(32);
    let spec =
        json!({ "name": "Gold", "symbol": "GOLD", "decimals": 6, "supply": "1000" }).to_string();
    // Before the release nothing is built or held.
    let refused = run(id::draft_asset_create(
        &state, &page, link, key, &spec, None,
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    assert!(
        run(id::draft_burn_asset(
            &state, &page, link, key, &asset, "5", None
        ))
        .is_err()
    );
    assert!(state.with("main", |handles| handles.drafts.is_empty()));

    relay.release_assets();
    // A creation names the id of the new asset before it is signed.
    let created = run(id::draft_asset_create(
        &state, &page, link, key, &spec, None,
    ))
    .unwrap();
    assert_eq!(created.created_asset.as_ref().unwrap().len(), 64);
    let preview = confirm(&state, &page, &created);
    assert_eq!(preview["kind"], "asset-create");
    assert_eq!(preview["operation"]["symbol"], "GOLD");

    // An exit needs its destination.
    assert!(
        run(id::draft_asset_exit(
            &state, &page, link, key, &asset, "5", None
        ))
        .is_err()
    );
    let exit = run(id::draft_asset_exit(
        &state,
        &page,
        link,
        key,
        &asset,
        "5",
        Some("bridge:0xabc"),
    ))
    .unwrap();
    assert_eq!(confirm(&state, &page, &exit)["memo"], "bridge:0xabc");

    // Locks name their ids, and a claim carries them.
    let entries = json!([{ "address": SECOND, "amount": "10", "unlockSlot": 1000 }]).to_string();
    let lock = run(id::draft_time_lock_transfer(
        &state, &page, link, key, &asset, &entries, None,
    ))
    .unwrap();
    let ids = lock.escrow_ids.clone().unwrap();
    assert_eq!(ids.len(), 1);
    confirm(&state, &page, &lock);
    let claim = run(id::draft_time_lock_claim(
        &state,
        &page,
        link,
        key,
        &asset,
        &json!(ids).to_string(),
        None,
    ))
    .unwrap();
    assert_eq!(
        confirm(&state, &page, &claim)["operation"]["ids"],
        json!(ids)
    );
    let secret = id::htlc_secret_new().unwrap();
    let hash = id::htlc_hash_lock(&secret).unwrap();
    let htlc = run(id::draft_htlc_lock(
        &state, &page, link, key, &asset, SECOND, "7", &hash, 5_000, None,
    ))
    .unwrap();
    let lock_id = htlc.escrow_ids.clone().unwrap().remove(0);
    confirm(&state, &page, &htlc);
    for drafted in [
        run(id::draft_htlc_claim(
            &state, &page, link, key, &asset, &lock_id, &secret, None,
        )),
        run(id::draft_htlc_refund(
            &state, &page, link, key, &asset, &lock_id, None,
        )),
        run(id::draft_authority_propose(
            &state, &page, link, key, &asset, SECOND, None,
        )),
        run(id::draft_authority_accept(
            &state, &page, link, key, &asset, None,
        )),
        run(id::draft_authority_cancel(
            &state, &page, link, key, &asset, None,
        )),
        run(id::draft_authority_renounce(
            &state, &page, link, key, &asset, None,
        )),
        run(id::draft_burn_asset(
            &state, &page, link, key, &asset, "5", None,
        )),
        run(id::draft_asset_metadata_update(
            &state, &page, link, key, &asset, "null", None,
        )),
    ] {
        confirm(&state, &page, &drafted.unwrap());
    }
}

#[test]
fn a_swap_offer_is_confirmed_signed_by_its_maker_and_taken() {
    let relay = Relay::start();
    relay.release_assets();
    let (state, page, maker, link) = setup(&relay);
    let profile = relay.profile();
    let taker = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 1)
        .unwrap()
        .key;
    let terms = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
        "makerNonce": "2",
    })
    .to_string();
    let named = json!({ "maker": SECOND, "give": {}, "want": {} }).to_string();
    assert!(run(id::draft_offer(&state, &page, link, maker, &named)).is_err());
    let drafted = run(id::draft_offer(&state, &page, link, maker, &terms)).unwrap();
    let preview: Value = serde_json::from_str(&drafted.preview).unwrap();
    assert_eq!(preview["kind"], "offer");
    assert_eq!(preview["maker"], OTHER);
    // Terms without a nonce name the relay's confirmed nonce (4), not the next one (7: the
    // pool's 6 plus 1): the node binds an offer to the confirmed nonce.
    let bare = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
    })
    .to_string();
    let computed = run(id::draft_offer(&state, &page, link, maker, &bare)).unwrap();
    let computed: Value = serde_json::from_str(&computed.preview).unwrap();
    assert_eq!(computed["makerNonce"], "4");
    // An offer is not a transaction.
    assert!(id::sign(&state, &page, drafted.draft).is_err());
    let signed = id::sign_offer(&state, &page, drafted.draft, false).unwrap();
    assert_eq!(
        id::sign_offer(&state, &page, drafted.draft, false)
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    let read: Value =
        serde_json::from_str(&id::read_offer(&state, &page, link, &signed.offer).unwrap()).unwrap();
    assert_eq!(read["maker"], OTHER);
    let swap = run(id::draft_swap(
        &state,
        &page,
        link,
        taker,
        &signed.offer,
        None,
    ))
    .unwrap();
    let preview = confirm(&state, &page, &swap);
    assert_eq!(preview["kind"], "swap");
    assert_eq!(preview["operation"]["offer"]["id"], read["id"]);
    // The maker cannot take its own offer.
    assert!(
        run(id::draft_swap(
            &state,
            &page,
            link,
            maker,
            &signed.offer,
            None
        ))
        .is_err()
    );
}

/// A phone and a browser wallet are not offered a validator's own functions by their capability
/// list: the desktop lists them, a phone does not, and the voting capability stays everywhere.
#[test]
fn the_capability_list_of_a_phone_has_no_validator_function() {
    use crate::commands::platform_capabilities;
    let profile =
        iceroot_sdk::Profile::id_devnet(iceroot_sdk::profile::IdDevnetOptions::default()).unwrap();
    let all = iceroot_sdk_bindings::profile::capabilities(&profile);
    for name in [
        "validator-registration",
        "validator-resignation",
        "share-declare",
    ] {
        assert!(
            all.iter().any(|have| have == name),
            "{name} is on the network"
        );
        assert!(
            platform_capabilities(all.clone(), true)
                .iter()
                .any(|have| have == name)
        );
        assert!(
            !platform_capabilities(all.clone(), false)
                .iter()
                .any(|have| have == name)
        );
    }
    let phone = platform_capabilities(all.clone(), false);
    for name in ["vote", "transfer", "second-key", "key-rotation", "multisig"] {
        assert!(phone.iter().any(|have| have == name), "{name}");
    }
    assert_eq!(platform_capabilities(all.clone(), true), all);
}

#[test]
fn what_the_node_would_refuse_at_submit_is_asked_before_anything_is_built() {
    let relay = Relay::start();
    relay.release_assets();
    let (state, page, key, link) = setup(&relay);
    // The relay's account details read at block 937: the next block is 938, and a hash lock must
    // expire 10 blocks later (948) at the earliest.
    run(id::check_htlc_expiry(&state, &page, link, key, 948)).unwrap();
    let refused = run(id::check_htlc_expiry(&state, &page, link, key, 947)).unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    // A swap's offer is open while the next block is below its expiry.
    run(id::check_offer_expiry(&state, &page, link, key, 939)).unwrap();
    let refused = run(id::check_offer_expiry(&state, &page, link, key, 938)).unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    // An entry of an asset with 6 decimals is at least 1 whole unit.
    let entry = |amount: &str| {
        json!([{ "address": SECOND, "amount": amount, "unlockSlot": 1000 }]).to_string()
    };
    run(id::check_time_lock_minimum(
        &state,
        &page,
        link,
        key,
        6,
        &entry("1000000"),
    ))
    .unwrap();
    let refused = run(id::check_time_lock_minimum(
        &state,
        &page,
        link,
        key,
        6,
        &entry("999999"),
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    // A burn of ROOT is at least `burn.minimumAmount` of the relay's configuration (0.02 ROOT); a
    // burn of another asset has no minimum; the draft refuses a burn below it by itself.
    let root = "00".repeat(32);
    run(id::check_burn_minimum(
        &state,
        &page,
        link,
        key,
        &root,
        "20000000000000000",
    ))
    .unwrap();
    let refused = run(id::check_burn_minimum(
        &state,
        &page,
        link,
        key,
        &root,
        "19999999999999999",
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    assert_eq!(refused.details()["problem"], "burn-below-minimum");
    assert_eq!(refused.details()["minimum"], "20000000000000000");
    // The other checks name their problems too, not "other".
    let soon = run(id::check_htlc_expiry(&state, &page, link, key, 947)).unwrap_err();
    assert_eq!(soon.details()["problem"], "htlc-expiry-too-soon");
    let late = run(id::check_offer_expiry(&state, &page, link, key, 938)).unwrap_err();
    assert_eq!(late.details()["problem"], "offer-expired");
    run(id::check_burn_minimum(
        &state,
        &page,
        link,
        key,
        &"ab".repeat(32),
        "1",
    ))
    .unwrap();
    let draft = run(id::draft_burn(&state, &page, link, key, "1", None)).unwrap_err();
    assert_eq!(draft.code(), "BuildRefused");
    // Nothing was held by any of it.
    assert_eq!(
        run(id::check_htlc_expiry(&state, &page, link, 9_999, 948))
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
}

/// The key id of a held key's public key, as the previews of the key operations write it.
fn key_id_of(public_key: &str) -> String {
    use iceroot_sdk_id::wire::{AnyPublicKey, SchemeId};
    let bytes: Vec<u8> = (0..public_key.len() / 2)
        .map(|at| u8::from_str_radix(&public_key[2 * at..2 * at + 2], 16).unwrap())
        .collect();
    let key = AnyPublicKey::from_bytes(SchemeId::MlDsa65, &bytes).unwrap();
    key.key_id()
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn a_second_key_a_rotation_and_a_multisig_are_previewed_with_their_keys_and_signed() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let profile = relay.profile();
    let held: Vec<_> = (1..=3)
        .map(|index| {
            id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, index).unwrap()
        })
        .collect();

    let second = run(id::draft_second_key_register(
        &state,
        &page,
        link,
        key,
        held[0].key,
        None,
    ))
    .unwrap();
    let preview = confirm(&state, &page, &second);
    assert_eq!(preview["kind"], "second-key-register");
    assert_eq!(
        preview["operation"],
        json!({ "keyId": key_id_of(&held[0].public_key) })
    );
    // A key that is not held builds nothing.
    assert_eq!(
        run(id::draft_second_key_register(
            &state, &page, link, key, 9_999, None
        ))
        .unwrap_err()
        .code(),
        "KeyReleased"
    );

    for target in ["account", "second"] {
        let rotation = run(id::draft_key_rotate(
            &state,
            &page,
            link,
            key,
            target,
            held[1].key,
            None,
        ))
        .unwrap();
        let preview = confirm(&state, &page, &rotation);
        assert_eq!(preview["kind"], "key-rotate");
        assert_eq!(
            preview["operation"],
            json!({ "target": target, "newKeyId": key_id_of(&held[1].public_key) })
        );
    }
    assert_eq!(
        run(id::draft_key_rotate(
            &state,
            &page,
            link,
            key,
            "node",
            held[1].key,
            None
        ))
        .unwrap_err()
        .code(),
        "InvalidArgument"
    );

    let members = json!([held[0].public_key, held[1].public_key, held[2].public_key]).to_string();
    let registration = run(id::draft_multisig_register(
        &state, &page, link, key, 2, &members, None,
    ))
    .unwrap();
    let preview = confirm(&state, &page, &registration);
    assert_eq!(preview["kind"], "multisig-register");
    assert_eq!(
        preview["operation"],
        json!({
            "threshold": 2,
            "memberCount": 3,
            "members": [
                key_id_of(&held[0].public_key),
                key_id_of(&held[1].public_key),
                key_id_of(&held[2].public_key),
            ],
        })
    );
    // A threshold above the members is refused.
    assert!(
        run(id::draft_multisig_register(
            &state, &page, link, key, 4, &members, None
        ))
        .is_err()
    );
}

#[test]
fn an_account_after_its_key_operations_is_built_for_its_address_and_signed_by_the_keys_it_needs() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let profile = relay.profile();
    // The account is account 0's address (OTHER); keys 1 to 4 are other keys of the wallet.
    let held: Vec<_> = (1..=4)
        .map(|index| {
            id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, index).unwrap()
        })
        .collect();
    let id_of = |at: usize| key_id_of(&held[at].public_key);
    let details = |authentication: Value| {
        json!({ "address": OTHER, "authentication": authentication }).to_string()
    };
    let outputs = json!([{"address": SECOND, "amount": "1"}]).to_string();

    // After a rotation of the account key (held[2] is the account key now): the sender is the
    // account's address, and the new key signs for it.
    let rotated = details(json!({ "state": "key", "key_id": id_of(2) }));
    let signer = id::account_signer(&state, &page, link, &rotated, &[key, held[2].key]).unwrap();
    assert_eq!(signer.address, OTHER);
    assert_eq!(signer.members, vec![0]);
    assert_eq!(signer.state, "key");
    let draft = run(id::draft_transfer(
        &state, &page, link, signer.key, &outputs, None,
    ))
    .unwrap();
    let preview = confirm(&state, &page, &draft);
    assert_eq!(preview["sender"], OTHER);
    // The new key by itself would have sent from its own address, another account.
    let alone = run(id::draft_transfer(
        &state,
        &page,
        link,
        held[2].key,
        &outputs,
        None,
    ))
    .unwrap();
    let alone_preview: Value = serde_json::from_str(&alone.preview).unwrap();
    assert_eq!(alone_preview["sender"], held[2].address.as_str());
    assert_eq!(
        id::key_info(&state, "main", signer.key, "tice").unwrap().0,
        OTHER
    );
    // The old key is not the account key any more.
    let refused = id::account_signer(&state, &page, link, &rotated, &[key]).unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");

    // A second key: both keys sign, for a transfer and for the rotation of the second key.
    let second = details(json!({
        "state": "key_and_second",
        "key_id": key_id_of(&profile_key_public(&state, key)),
        "second_key_id": id_of(0),
    }));
    let signer = id::account_signer(
        &state,
        &page,
        link,
        &second,
        &[held[0].key, key, held[3].key],
    )
    .unwrap();
    assert_eq!(signer.members, vec![0, 1]);
    let draft = run(id::draft_transfer(
        &state, &page, link, signer.key, &outputs, None,
    ))
    .unwrap();
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    let summary: Value = serde_json::from_str(&signed.summary).unwrap();
    assert_eq!(summary["members"], json!([0, 1]));
    assert_eq!(summary["signatureCount"], 2);
    assert_eq!(summary["sender"], OTHER);
    let rotation = run(id::draft_key_rotate(
        &state,
        &page,
        link,
        signer.key,
        "second",
        held[3].key,
        None,
    ))
    .unwrap();
    let signed = id::sign(&state, &page, rotation.draft).unwrap();
    let summary: Value = serde_json::from_str(&signed.summary).unwrap();
    assert_eq!(summary["kind"], "key-rotate");
    assert_eq!(summary["members"], json!([0, 1]));
    let refused = id::account_signer(&state, &page, link, &second, &[key]).unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");

    // A multisig account: the lowest members of the threshold.
    let multisig = details(json!({
        "state": "multisig",
        "threshold": 2,
        "members": [
            { "member": 0, "key_id": id_of(0) },
            { "member": 1, "key_id": id_of(1) },
            { "member": 2, "key_id": id_of(3) },
        ],
    }));
    let signer =
        id::account_signer(&state, &page, link, &multisig, &[held[3].key, held[1].key]).unwrap();
    assert_eq!(signer.members, vec![1, 2]);
    let draft = run(id::draft_transfer(
        &state, &page, link, signer.key, &outputs, None,
    ))
    .unwrap();
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    let summary: Value = serde_json::from_str(&signed.summary).unwrap();
    assert_eq!(summary["members"], json!([1, 2]));
    assert_eq!(
        id::account_signer(&state, &page, link, &multisig, &[held[3].key])
            .unwrap_err()
            .code(),
        "BuildRefused"
    );

    // An offer of the account names the account as its maker; a name authorization its holder.
    let terms = json!({
        "give": { "asset": "ab".repeat(32), "amount": "100" },
        "want": { "asset": "00".repeat(32), "amount": "5" },
        "expiryHeight": 9_000,
        "makerNonce": "7",
    })
    .to_string();
    let offer = run(id::draft_offer(&state, &page, link, signer.key, &terms)).unwrap();
    let preview: Value = serde_json::from_str(&offer.preview).unwrap();
    assert_eq!(preview["maker"], OTHER);
    id::sign_offer(&state, &page, offer.draft, false).unwrap();

    // A signer goes with any key it names, and with it its drafts; its own number drops it only.
    let pending = run(id::draft_transfer(
        &state, &page, link, signer.key, &outputs, None,
    ))
    .unwrap();
    state.release_id_key("main", held[1].key);
    assert_eq!(
        id::sign(&state, &page, pending.draft).unwrap_err().code(),
        "KeyReleased"
    );
    assert_eq!(
        run(id::draft_transfer(
            &state, &page, link, signer.key, &outputs, None
        ))
        .unwrap_err()
        .code(),
        "KeyReleased"
    );
    let signer = id::account_signer(&state, &page, link, &rotated, &[held[2].key]).unwrap();
    state.release_id_key("main", signer.key);
    assert!(id::key_info(&state, "main", held[2].key, "tice").is_ok());
    assert_eq!(
        id::key_info(&state, "main", signer.key, "tice")
            .unwrap_err()
            .code(),
        "KeyReleased"
    );

    // A signer is not a key: it cannot be named as one of a signer's keys, and a lock drops it.
    let signer = id::account_signer(&state, &page, link, &rotated, &[held[2].key]).unwrap();
    assert_eq!(
        id::account_signer(&state, &page, link, &rotated, &[signer.key])
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    state.lock_wallets("main");
    assert_eq!(
        id::key_info(&state, "main", signer.key, "tice")
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
}

/// The public key of the held key `key`.
fn profile_key_public(state: &Iceroot, key: u64) -> String {
    state
        .with_id_key("main", key, |held| {
            Ok(iceroot_sdk_bindings::id::hex_encode(&held.public_key()?))
        })
        .unwrap()
}

#[test]
fn the_signer_command_is_for_every_platform_and_refuses_what_is_no_accounts_record() {
    let lib = include_str!("lib.rs");
    let default = include_str!("../permissions/default.toml");
    let at = lib.find("commands::id_account_signer,").unwrap();
    assert!(!lib[..at].trim_end().ends_with(')'));
    assert!(default.contains("\"allow-id-account-signer\""));
    // Details that are no account's record make no signer.
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    for (details, code) in [
        ("{}", "InvalidArgument"),
        ("nope", "InvalidArgument"),
        (
            r#"{"address":"x","authentication":{"state":"none"}}"#,
            "InvalidAddress",
        ),
    ] {
        assert_eq!(
            id::account_signer(&state, &page, link, details, &[key])
                .unwrap_err()
                .code(),
            code,
            "{details}"
        );
    }
}

/// The three key operations are for every platform: in the handler with no platform condition and
/// in the default permission set.
#[test]
fn the_key_operations_are_in_the_handler_and_the_default_set_for_every_platform() {
    let lib = include_str!("lib.rs");
    let default = include_str!("../permissions/default.toml");
    for name in [
        "id_draft_second_key_register",
        "id_draft_key_rotate",
        "id_draft_multisig_register",
    ] {
        let at = lib.find(&format!("commands::{name},")).unwrap();
        assert!(
            !lib[..at].trim_end().ends_with(')'),
            "{name} has a platform condition"
        );
        assert!(default.contains(&format!("\"allow-{}\"", name.replace('_', "-"))));
    }
}

#[cfg(desktop)]
#[test]
fn a_validator_resigns_and_declares_its_share_on_the_desktop() {
    let relay = Relay::start();
    relay.release_assets();
    let (state, page, key, link) = setup(&relay);
    for (kind, text) in [
        ("temporary", "temporary"),
        ("permanent", "permanent"),
        ("revoke", "revoke"),
    ] {
        let drafted = run(id::draft_validator_resign(
            &state, &page, link, key, kind, None,
        ))
        .unwrap();
        let preview = confirm(&state, &page, &drafted);
        assert_eq!(preview["kind"], "validator-resign");
        assert_eq!(preview["operation"]["kind"], text);
        assert_eq!(preview["fee"], "0");
    }
    let declared = run(id::draft_share_declare(
        &state, &page, link, key, 2_500, 7, OTHER, None,
    ))
    .unwrap();
    assert_eq!(confirm(&state, &page, &declared)["kind"], "share-declare");
    // The registration proves the possession of two more held keys.
    let profile = relay.profile();
    let consensus = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 1)
        .unwrap()
        .key;
    let node = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 2)
        .unwrap()
        .key;
    let registered = run(id::draft_validator_register(
        &state,
        &page,
        link,
        key,
        Some("alice"),
        consensus,
        node,
        None,
    ))
    .unwrap();
    assert_eq!(
        confirm(&state, &page, &registered)["kind"],
        "validator-register"
    );
    let updated = run(id::draft_validator_update(
        &state, &page, link, key, "node", node, None,
    ))
    .unwrap();
    assert_eq!(confirm(&state, &page, &updated)["kind"], "validator-update");
}

/// A phone and a browser wallet have no validator functions. Their commands and
/// handler entries are compiled for the desktop only, and none is in the default permission set.
#[test]
fn the_validator_commands_exist_for_the_desktop_only_and_are_in_no_default_set() {
    let lib = include_str!("lib.rs");
    let commands = include_str!("commands.rs");
    let id_source = include_str!("id.rs");
    let default = include_str!("../permissions/default.toml");
    for name in [
        "id_draft_validator_resign",
        "id_draft_share_declare",
        "id_draft_validator_register",
        "id_draft_validator_update",
    ] {
        let entry = format!("commands::{name},");
        let at = lib.find(&entry).unwrap();
        assert!(
            lib[..at].trim_end().ends_with("#[cfg(desktop)]"),
            "{name} is in the handler for the desktop only"
        );
        let function = format!("pub(crate) async fn {name}<R: Runtime>");
        let at = commands.find(&function).unwrap();
        assert!(commands[..at].contains("#[cfg(desktop)]"), "{name}");
        assert!(
            !default.contains(&format!("\"allow-{}\"", name.replace('_', "-"))),
            "{name} is in the default permission set"
        );
    }
    // Every function of the validator block of id.rs is for the desktop.
    let block = id_source
        .split("the validator's own operations")
        .nth(1)
        .unwrap();
    let block = block.split("fn preview_of").next().unwrap();
    assert_eq!(
        block.matches("pub(crate) async fn ").count(),
        block.matches("#[cfg(desktop)]").count()
    );
}

#[test]
fn a_name_moves_to_a_new_account_on_an_authorization_the_holder_confirmed() {
    let relay = Relay::start();
    let (state, page, holder, link) = setup(&relay);
    let profile = relay.profile();
    let claimant = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 1)
        .unwrap()
        .key;
    // The holder (account 0) has sent four transactions; the claimant (account 1) none.
    relay
        .account_nonces
        .lock()
        .unwrap()
        .insert(OTHER.to_owned(), (4, 4));
    relay
        .account_nonces
        .lock()
        .unwrap()
        .insert(SECOND.to_owned(), (0, 0));

    let drafted = run(id::draft_name_authorization(
        &state, &page, link, holder, "alice", SECOND, 2_000,
    ))
    .unwrap();
    let preview: Value = serde_json::from_str(&drafted.preview).unwrap();
    assert_eq!(preview["kind"], "name-authorization");
    assert_eq!(preview["name"], "alice");
    assert_eq!(preview["holder"], OTHER);
    assert_eq!(preview["claimant"], SECOND);
    assert_eq!(preview["holderNonce"], "4");
    assert_eq!(preview["expiry"], 2_000);
    assert_eq!(preview["chainId"], "27668");
    // An authorization is not a transaction.
    assert_eq!(
        id::sign(&state, &page, drafted.draft).unwrap_err().code(),
        "InvalidArgument"
    );
    // A preview changed after it was shown signs nothing.
    let changed = run(id::draft_name_authorization(
        &state, &page, link, holder, "alice", SECOND, 2_000,
    ))
    .unwrap();
    state.with("main", |handles| {
        let held = handles.drafts.get_mut(&changed.draft).unwrap();
        held.preview["claimant"] = json!(OTHER);
    });
    assert_eq!(
        id::sign_name_authorization(&state, &page, changed.draft)
            .unwrap_err()
            .code(),
        "PreviewMismatch"
    );
    let signed = id::sign_name_authorization(&state, &page, drafted.draft).unwrap();
    let carried: Value = serde_json::from_str(&signed.authorization).unwrap();
    assert_eq!(carried["holder"], OTHER);
    assert_eq!(carried["claimant"], SECOND);
    assert_eq!(carried["holderNonce"], "4");
    assert_eq!(carried["entries"][0]["member"], 0);
    assert_eq!(
        id::sign_name_authorization(&state, &page, drafted.draft)
            .unwrap_err()
            .code(),
        "KeyReleased"
    );

    // The holder's own key cannot claim; the claimant's can, at its first transaction.
    let refused = run(id::draft_name_claim(
        &state,
        &page,
        link,
        holder,
        &signed.authorization,
        None,
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "BuildRefused");
    let claim = run(id::draft_name_claim(
        &state,
        &page,
        link,
        claimant,
        &signed.authorization,
        None,
    ))
    .unwrap();
    assert_eq!(
        id::sign_name_authorization(&state, &page, claim.draft)
            .unwrap_err()
            .code(),
        "InvalidArgument"
    );
    let preview = confirm(&state, &page, &claim);
    assert_eq!(preview["kind"], "name-claim");
    assert_eq!(preview["sender"], SECOND);
    assert_eq!(preview["nonce"], "1");
    assert_eq!(
        preview["operation"],
        json!({ "name": "alice", "holder": OTHER, "holderNonce": "4", "expiry": 2_000 })
    );

    // The holder's nonce moved on: the authorization is stale, and nothing is built.
    relay
        .account_nonces
        .lock()
        .unwrap()
        .insert(OTHER.to_owned(), (5, 5));
    let stale = run(id::draft_name_claim(
        &state,
        &page,
        link,
        claimant,
        &signed.authorization,
        None,
    ))
    .unwrap_err();
    assert_eq!(stale.code(), "BuildRefused");
    assert_eq!(stale.details()["problem"], "stale-authorization");
    // An authorization void from a height the chain has reached is refused as well (the relay's
    // tip is 937).
    relay
        .account_nonces
        .lock()
        .unwrap()
        .insert(OTHER.to_owned(), (4, 4));
    let short = run(id::draft_name_authorization(
        &state, &page, link, holder, "alice", SECOND, 938,
    ))
    .unwrap();
    let short = id::sign_name_authorization(&state, &page, short.draft).unwrap();
    let expired = run(id::draft_name_claim(
        &state,
        &page,
        link,
        claimant,
        &short.authorization,
        None,
    ))
    .unwrap_err();
    assert_eq!(expired.code(), "BuildRefused");
    assert_eq!(expired.details()["problem"], "authorization-expired");
}

#[test]
fn a_draft_cannot_be_signed_once_its_key_or_link_is_gone_or_by_another_webview() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let one = transfer(&state, &page, link, key, None);
    state.release_id_key("main", key);
    assert_eq!(
        id::sign(&state, &page, one.draft).unwrap_err().code(),
        "KeyReleased"
    );
    let relay2 = Relay::start();
    let (state, page, key, link) = setup(&relay2);
    let two = transfer(&state, &page, link, key, None);
    state.release_link("main", link);
    assert_eq!(
        id::sign(&state, &page, two.draft).unwrap_err().code(),
        "KeyReleased"
    );
    let three = {
        let outputs = json!([{"address": OTHER, "amount": "1"}]).to_string();
        run(id::draft_transfer(&state, &page, link, key, &outputs, None))
            .unwrap_err()
            .code()
            .to_owned()
    };
    assert_eq!(three, "KeyReleased");
}

#[test]
fn a_signed_transaction_that_does_not_match_its_preview_is_refused() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let draft = transfer(&state, &page, link, key, Some("a"));
    // The held preview is changed after it was shown: signing must refuse.
    state.with("main", |handles| {
        let held = handles.drafts.get_mut(&draft.draft).unwrap();
        held.preview["memo"] = json!("b");
    });
    assert_eq!(
        id::sign(&state, &page, draft.draft).unwrap_err().code(),
        "PreviewMismatch"
    );
}

#[test]
fn a_submission_the_relay_does_not_admit_is_not_sent_and_the_signed_transaction_is_kept() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let draft = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    // A reply that says nothing about this transaction is not "not sent": it may have been taken.
    let silent = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(silent.code(), "BadResponse");
    assert_eq!(silent.details()["maybeSent"], true);
    // A refusal after it is about this send only: the earlier one may have been taken.
    *relay.refusal.lock().unwrap() = Some("bad_nonce".to_owned());
    let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(refused.code(), "BadResponse");
    assert_eq!(refused.details()["maybeSent"], true);
    assert_eq!(refused.details()["refusal"], "bad_nonce");
    // A refusal of a signed transaction with no earlier open send is "not sent", with the node's
    // stable code.
    let draft = transfer(&state, &page, link, key, Some("fresh"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *relay.refusal.lock().unwrap() = Some("fee_below_floor".to_owned());
    let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(refused.code(), "NotSent");
    *relay.refusal.lock().unwrap() = None;
    // Kept: it can be sent again, and this time the relay admits it.
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    let sent = run(id::submit(&state, &page, signed.signed)).unwrap();
    assert_eq!(sent.id, signed.id);
    assert!(sent.broadcast);
    // Spent on success.
    assert_eq!(
        run(id::submit(&state, &page, signed.signed))
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
}

#[test]
fn the_state_never_shows_what_it_holds() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let draft = transfer(&state, &page, link, key, None);
    let shown = format!("{state:?}");
    assert!(!shown.contains(&draft.preview) && !shown.contains(OTHER));
}

/// Sends one valid transfer on a development network through the code the commands call. Run
/// with `-- --ignored --nocapture` and `ICEROOT_RELAY` (the relay's API URL), `ICEROOT_FUNDED_SEED`
/// (a development key's seed, 64 hex digits) and `ICEROOT_FUNDED_ADDRESS`.
#[test]
#[ignore = "needs a development network: see the doc comment"]
fn live_a_valid_transfer_is_accepted_on_a_development_network() {
    let relay_url = std::env::var("ICEROOT_RELAY").expect("ICEROOT_RELAY");
    let seed = std::env::var("ICEROOT_FUNDED_SEED").expect("ICEROOT_FUNDED_SEED");
    let expected = std::env::var("ICEROOT_FUNDED_ADDRESS").expect("ICEROOT_FUNDED_ADDRESS");
    let profile = Profile::id_devnet(IdDevnetOptions {
        relays: vec![relay_url],
        ..IdDevnetOptions::default()
    })
    .unwrap();
    let state = Iceroot::default();
    let page = state.page("main", "main");
    let mut bytes: Vec<u8> = (0..seed.len() / 2)
        .map(|i| u8::from_str_radix(&seed[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let funded = IdKey::from_seed(&mut bytes).unwrap();
    let held = id::hold_key(&state, &page, funded, &profile).unwrap();
    assert_eq!(
        held.address, expected,
        "the seed does not give the funded address"
    );
    let opened = run(id::link_open(&state, &page, &profile)).unwrap();
    // A fresh throwaway recipient, made natively.
    let recipient = id::hold_key(&state, &page, IdKey::generate().unwrap(), &profile).unwrap();
    let nonce = run(id::pending_nonce(
        &state,
        "main",
        opened.link,
        &held.address,
    ))
    .unwrap();
    // The amount is typed as ROOT and parsed by the SDK, as the screen does.
    let amount = id::amount_parse("1").unwrap().base_units;
    let outputs = json!([{"address": recipient.address, "amount": amount}]).to_string();
    let draft = run(id::draft_transfer(
        &state,
        &page,
        opened.link,
        held.key,
        &outputs,
        Some("live test"),
    ))
    .unwrap();
    let preview: Value = serde_json::from_str(&draft.preview).unwrap();
    assert_eq!(preview["nonce"], json!(nonce));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    let sent = run(id::submit(&state, &page, signed.signed)).unwrap();
    println!(
        "LIVE tx {} broadcast {} nonce {nonce}",
        sent.id, sent.broadcast
    );
    // The next pending nonce moved on, then wait for the recipient to hold the amount.
    let next = run(id::pending_nonce(
        &state,
        "main",
        opened.link,
        &held.address,
    ))
    .unwrap();
    assert_eq!(
        next.parse::<u64>().unwrap(),
        nonce.parse::<u64>().unwrap() + 1
    );
    println!("LIVE next nonce {next}");
}

#[test]
fn amounts_are_parsed_by_the_sdk_from_one_base_unit_to_the_maximum() {
    let one = id::amount_parse("0.000000000000000001").unwrap();
    assert_eq!(one.base_units, "1");
    assert_eq!(one.display, "0.000000000000000001");
    let maximum = id::amount_parse("340282366920938463463.374607431768211455").unwrap();
    assert_eq!(maximum.base_units, u128::MAX.to_string());
    assert_eq!(maximum.display, "340282366920938463463.374607431768211455");
    assert_eq!(
        id::amount_format(&u128::MAX.to_string()).unwrap(),
        maximum.display
    );
    assert_eq!(id::amount_format("1").unwrap(), one.display);
    assert_eq!(
        id::amount_parse("1.5").unwrap().base_units,
        "1500000000000000000"
    );
    for bad in [
        "",
        "-1",
        "+1",
        "1e3",
        "1,5",
        "1.",
        ".5",
        " 1",
        "1 ",
        "1.2.3",
        "0.0000000000000000001",
        "340282366920938463463.374607431768211456",
    ] {
        assert!(id::amount_parse(bad).is_err(), "{bad:?} must be refused");
    }
    for bad in [
        "",
        "-1",
        "01",
        "1.5",
        "340282366920938463463374607431768211456",
    ] {
        assert!(id::amount_format(bad).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn a_refusal_of_the_transaction_reaches_the_page_as_the_nodes_stable_code_only() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let draft = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *relay.refusal.lock().unwrap() = Some("fee_below_floor".to_owned());
    let error = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(error.code(), "NotSent");
    assert_eq!(error.details()["refusal"], "fee_below_floor");
    assert_eq!(error.details()["reason"], "fee_below_floor");
    // Kept for another send, as after any failure.
    *relay.refusal.lock().unwrap() = None;
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    assert_eq!(
        run(id::submit(&state, &page, signed.signed)).unwrap().id,
        signed.id
    );
}

#[test]
fn a_transaction_the_relay_already_has_counts_as_sent_only_when_the_answer_names_it() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let other_hash = "ab".repeat(32);

    // `already_in_pool` and `already_confirmed` with this transaction's own id succeed with
    // `broadcast: false` and spend the signed handle.
    for code in ["already_in_pool", "already_confirmed"] {
        let draft = transfer(&state, &page, link, key, Some(code));
        let signed = id::sign(&state, &page, draft.draft).unwrap();
        *relay.refusal.lock().unwrap() = Some(code.to_owned());
        *relay.refusal_id.lock().unwrap() = Some(signed.id.clone());
        let sent = run(id::submit(&state, &page, signed.signed))
            .unwrap_or_else(|error| panic!("{code} with matching id failed: {error:?}"));
        assert_eq!(sent.id, signed.id, "{code}");
        assert!(!sent.broadcast, "{code}");
        assert_eq!(
            run(id::submit(&state, &page, signed.signed))
                .unwrap_err()
                .code(),
            "KeyReleased",
            "{code} must spend the signed handle"
        );
    }

    // Without an id, or with another transaction's id, `already_in_pool` and `already_confirmed`
    // are never reported as "not sent" and do not spend the handle: the outcome stays unknown.
    let draft = transfer(&state, &page, link, key, Some("unknown-id"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    for code in ["already_in_pool", "already_confirmed"] {
        for given in [None, Some(other_hash.clone())] {
            *relay.refusal.lock().unwrap() = Some(code.to_owned());
            *relay.refusal_id.lock().unwrap() = given.clone();
            let error = run(id::submit(&state, &page, signed.signed)).unwrap_err();
            assert_eq!(
                error.code(),
                "BadResponse",
                "{code} with id {given:?} must be BadResponse, not {:?}",
                error.code()
            );
        }
    }

    // Control: another refusal (`fee_below_floor`) of a signed transaction with no open send still
    // reports `NotSent` and keeps the handle.
    let draft = transfer(&state, &page, link, key, Some("control"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *relay.refusal.lock().unwrap() = Some("fee_below_floor".to_owned());
    *relay.refusal_id.lock().unwrap() = Some(signed.id.clone());
    let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(refused.code(), "NotSent");
    assert_eq!(refused.details()["refusal"], "fee_below_floor");
    *relay.refusal.lock().unwrap() = None;
    *relay.refusal_id.lock().unwrap() = None;
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    assert_eq!(
        run(id::submit(&state, &page, signed.signed)).unwrap().id,
        signed.id
    );
}

#[test]
fn unknown_submission_outcomes_are_never_told_as_not_sent() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let node_err = |error_code: u32, message: &str, retriable: bool| {
        json!({ "code": error_code, "message": message, "retriable": retriable }).to_string()
    };

    // 1. A server error (>= 500 other than node_syncing/not_supported), a proxy HTML page, or a
    //    dropped transport leaves the outcome unknown with `maybeSent: true`.
    for (memo, first, expected_code, expected_message) in [
        (
            "6001",
            Some((503, node_err(6001, "unavailable", true))),
            "NodeUnavailable",
            "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
        ),
        (
            "6000",
            Some((500, node_err(6000, "internal_error", false))),
            "NodeUnavailable",
            "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
        ),
        (
            "4001",
            Some((503, node_err(4001, "indexer_behind", true))),
            "NodeUnavailable",
            "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
        ),
        (
            "html",
            Some((502, "<html>Bad Gateway</html>".to_owned())),
            "BadResponse",
            "the relay's answer could not be read: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
        ),
        (
            "drop",
            None,
            "NodeUnavailable",
            "the relay gave no answer: the transaction may not have been received; send the same signed transaction again, it cannot be applied twice",
        ),
    ] {
        let draft = transfer(&state, &page, link, key, Some(memo));
        let signed = id::sign(&state, &page, draft.draft).unwrap();
        match first {
            Some(answer) => {
                relay.drop_submit.store(false, Ordering::SeqCst);
                *relay.submit_answer.lock().unwrap() = Some(answer);
            }
            None => {
                *relay.submit_answer.lock().unwrap() = None;
                relay.drop_submit.store(true, Ordering::SeqCst);
            }
        }
        let open = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(open.code(), expected_code, "{memo}");
        assert_eq!(open.message(), expected_message, "{memo}");
        assert_eq!(open.details()["maybeSent"], true, "{memo}");

        relay.drop_submit.store(false, Ordering::SeqCst);
        *relay.submit_answer.lock().unwrap() = None;

        // A later `bad_nonce` refusal stays `BadResponse` with `maybeSent: true`.
        *relay.refusal.lock().unwrap() = Some("bad_nonce".to_owned());
        *relay.refusal_id.lock().unwrap() = Some(signed.id.clone());
        let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(refused.code(), "BadResponse", "{memo}");
        assert_eq!(
            refused.message(),
            "the relay refuses the transaction now, but an earlier send of it got no answer: it may have been received, so look at the activity before sending again",
            "{memo}"
        );
        assert_eq!(refused.details()["maybeSent"], true, "{memo}");
        assert_eq!(refused.details()["refusal"], "bad_nonce", "{memo}");

        // A later `excess` (`pool_full`) also stays `BadResponse` with `maybeSent: true`.
        *relay.submit_answer.lock().unwrap() = Some((
            422,
            json!({
                "accepted": [],
                "broadcast": [],
                "excess": [{
                    "transaction_identifier": { "hash": signed.id },
                    "reason": "pool_full"
                }],
                "invalid": []
            })
            .to_string(),
        ));
        let full = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(full.code(), "BadResponse", "{memo} excess");
        assert_eq!(full.details()["maybeSent"], true, "{memo} excess");
        assert_eq!(full.details()["reason"], "pool_full", "{memo} excess");

        // A later `node_syncing` or `429` retry error does not erase the earlier uncertainty.
        *relay.submit_answer.lock().unwrap() = Some((503, node_err(4000, "node_syncing", true)));
        let syncing = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(syncing.code(), "NodeUnavailable", "{memo} syncing");
        assert_eq!(
            syncing.message(),
            "the relay did not take the retry, but an earlier send of the transaction got no answer: it may have been received, so look at the activity before sending again",
            "{memo} syncing"
        );
        assert_eq!(syncing.details()["maybeSent"], true, "{memo} syncing");
        assert_eq!(syncing.details()["code"], 4000, "{memo} syncing");

        *relay.submit_answer.lock().unwrap() = Some((
            429,
            json!({
                "code": 5000,
                "message": "rate_limited",
                "retriable": true,
                "details": { "retry_after_seconds": 90 }
            })
            .to_string(),
        ));
        let limited = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(limited.code(), "NodeUnavailable", "{memo} 429");
        assert_eq!(limited.details()["maybeSent"], true, "{memo} 429");
        assert_eq!(limited.details()["retryAfterSeconds"], 90, "{memo} 429");

        // `already_confirmed` naming this transaction still succeeds and spends the handle.
        *relay.submit_answer.lock().unwrap() = None;
        *relay.refusal.lock().unwrap() = Some("already_confirmed".to_owned());
        let sent = run(id::submit(&state, &page, signed.signed)).unwrap();
        assert_eq!((sent.id, sent.broadcast), (signed.id, false), "{memo}");
    }

    // 2. If `recheck()` meets `WrongChain` after an earlier unsettled send, `WrongChain` is kept
    //    with `maybeSent: true` and does not claim "nothing was sent".
    let draft = transfer(&state, &page, link, key, Some("recheck-after-open"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *relay.submit_answer.lock().unwrap() = Some((503, node_err(6001, "unavailable", true)));
    assert_eq!(
        run(id::submit(&state, &page, signed.signed))
            .unwrap_err()
            .code(),
        "NodeUnavailable"
    );
    *relay.submit_answer.lock().unwrap() = None;
    let mut wrong_chain: Value = serde_json::from_str(CONFIGURATION).unwrap();
    wrong_chain["chain_id"] = json!(99999);
    *relay.configuration.lock().unwrap() = wrong_chain.to_string();
    let mismatch = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(mismatch.code(), "WrongChain");
    assert_eq!(mismatch.details()["maybeSent"], true);
    assert!(!mismatch.message().contains("nothing was sent"));
    *relay.configuration.lock().unwrap() = CONFIGURATION.to_owned();

    // 3. Controls: answers the node gives before reading the transaction stay plain errors and a
    //    subsequent refusal stays `NotSent`.
    for (memo, status, body, expected_code) in [
        ("syncing", 503, node_err(4000, "node_syncing", true), "Node"),
        (
            "not-supported",
            501,
            node_err(5003, "not_supported", false),
            "Node",
        ),
        (
            "rate",
            429,
            json!({
                "code": 5000,
                "message": "rate_limited",
                "retriable": true,
                "details": { "retry_after_seconds": 90 }
            })
            .to_string(),
            "RateLimited",
        ),
    ] {
        let draft = transfer(&state, &page, link, key, Some(memo));
        let signed = id::sign(&state, &page, draft.draft).unwrap();
        *relay.submit_answer.lock().unwrap() = Some((status, body));
        let first = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(first.code(), expected_code, "{memo}");
        assert_ne!(first.details()["maybeSent"], true, "{memo}");
        *relay.submit_answer.lock().unwrap() = None;
        *relay.refusal.lock().unwrap() = Some("bad_nonce".to_owned());
        *relay.refusal_id.lock().unwrap() = Some(signed.id.clone());
        let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(refused.code(), "NotSent", "{memo}");
        assert_ne!(refused.details()["maybeSent"], true, "{memo}");
    }
}

#[test]
fn overlapping_or_aborted_sends_never_report_not_sent_and_a_lock_stops_all_of_them() {
    use std::sync::Barrier;

    // A tiny multi-threaded loopback server so two `/transaction/submit` calls can overlap.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let submit_mode = Arc::new(Mutex::new(String::from("overlap-refuse")));
    let accept_id = Arc::new(Mutex::new(String::new()));
    let release_first = Arc::new(Barrier::new(2));
    let release_second = Arc::new(Barrier::new(2));

    let s = stop.clone();
    let mode = submit_mode.clone();
    let acc = accept_id.clone();
    let barrier = release_first.clone();
    let barrier_two = release_second.clone();
    let submit_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_count = submit_seen.clone();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        while !s.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let mode = mode.clone();
            let acc = acc.clone();
            let barrier = barrier.clone();
            let barrier_two = barrier_two.clone();
            let seen_count = seen_count.clone();
            std::thread::spawn(move || {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut data = Vec::new();
                let mut chunk = [0u8; 8192];
                while let Ok(read) = stream.read(&mut chunk) {
                    data.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&data);
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|n| n.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if rest.len() >= length || read == 0 {
                            break;
                        }
                    } else if read == 0 {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&data);
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .trim_start_matches("/api")
                    .to_owned();
                let (status, reply) = match path.as_str() {
                    "/network/list" => (
                        200,
                        json!({"network_identifiers":[{"blockchain":"iceroot","network":"devnet"}]})
                            .to_string(),
                    ),
                    "/network/configuration" => (200, CONFIGURATION.to_owned()),
                    "/network/fees" => (200, FEES.to_owned()),
                    "/account/details" => (
                        200,
                        json!({
                            "block_identifier": {"index": 937, "hash": "7ca894f1230e48a7d342b5d96bbc25b7ac11138e5940d6c2c03317943067c7c8"},
                            "timestamp": 1795949269000_u64,
                            "address": OTHER,
                            "exists": true,
                            "nonce": "4",
                            "mempool_nonce": "6",
                            "authentication": {"state": "key", "key_id": "7fda9c98370a1c40b337eba160af804c2597ee9e4b1c6398d00603f9e96bdc17"},
                            "ever_validator": false
                        })
                        .to_string(),
                    ),
                    "/transaction/submit" => {
                        let n = seen_count.fetch_add(1, Ordering::SeqCst);
                        let current = mode.lock().unwrap().clone();
                        let id = acc.lock().unwrap().clone();
                        if n == 0 && matches!(current.as_str(), "both-refuse" | "lose-first") {
                            // First send stays in flight until the second got its `bad_nonce`.
                            barrier.wait();
                        }
                        match (current.as_str(), n) {
                            ("overlap-refuse", 0) => {
                                // First send stays in flight while second send gets `bad_nonce`.
                                barrier.wait();
                                (
                                    200,
                                    json!({
                                        "accepted": [{"hash": id}],
                                        "broadcast": [{"hash": id}],
                                        "excess": [],
                                        "invalid": []
                                    })
                                    .to_string(),
                                )
                            }
                            ("overlap-refuse" | "both-refuse" | "refuse", _)
                            | ("lose-first", 1..) => (
                                422,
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
                                            "details": { "refusal": "bad_nonce" }
                                        }
                                    }]
                                })
                                .to_string(),
                            ),
                            ("spent-then-refuse", _) => {
                                // First arrival waits for the caller to let it finish with
                                // `bad_nonce` AFTER the other send already succeeded and spent
                                // the handle.
                                if n.is_multiple_of(2) {
                                    barrier_two.wait();
                                    (
                                        422,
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
                                                    "details": { "refusal": "bad_nonce" }
                                                }
                                            }]
                                        })
                                        .to_string(),
                                    )
                                } else {
                                    (
                                        200,
                                        json!({
                                            "accepted": [{"hash": id}],
                                            "broadcast": [{"hash": id}],
                                            "excess": [],
                                            "invalid": []
                                        })
                                        .to_string(),
                                    )
                                }
                            }
                            ("slow", _) => {
                                std::thread::sleep(Duration::from_millis(800));
                                (
                                    200,
                                    json!({
                                        "accepted": [{"hash": id}],
                                        "broadcast": [{"hash": id}],
                                        "excess": [],
                                        "invalid": []
                                    })
                                    .to_string(),
                                )
                            }
                            _ => (503, json!({"code": 6001, "message": "unavailable", "retriable": true}).to_string()),
                        }
                    }
                    _ => (404, "{}".to_owned()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            });
        }
    });

    let profile = Profile::id_devnet(IdDevnetOptions {
        relays: vec![url],
        chain_id: Some("27668".to_owned()),
        genesis_hash: Some(GENESIS.to_owned()),
        ..IdDevnetOptions::default()
    })
    .unwrap();
    let state = Iceroot::default();
    let page = state.page("main", "main");
    let key = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 0).unwrap();
    let link = run(link::open(&state, &page, &profile)).unwrap().link;

    // Case A: While send 1 is in flight on `/transaction/submit`, send 2 receives `bad_nonce`.
    // Send 2 must NOT report `NotSent`.
    let draft = transfer(&state, &page, link, key.key, Some("overlap"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *accept_id.lock().unwrap() = signed.id.clone();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| run(id::submit(&state, &page, signed.signed)));
        while submit_seen.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let second = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        release_first.wait();
        let first = first.join().unwrap().unwrap();
        assert_eq!(first.id, signed.id);
        assert_eq!(second.code(), "BadResponse");
        assert_eq!(second.details()["maybeSent"], true);
    });

    // Case E: Two overlapping sends of which the second is refused while the first is in flight.
    // When the first is refused too, no send is open any more: it and every later refusal are
    // `NotSent`. When the first ends without a verdict, a later refusal stays open.
    for (mode, first_code, later_code) in [
        ("both-refuse", "NotSent", "NotSent"),
        ("lose-first", "NodeUnavailable", "BadResponse"),
    ] {
        *submit_mode.lock().unwrap() = mode.to_owned();
        submit_seen.store(0, Ordering::SeqCst);
        let draft = transfer(&state, &page, link, key.key, Some(mode));
        let signed = id::sign(&state, &page, draft.draft).unwrap();
        *accept_id.lock().unwrap() = signed.id.clone();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| run(id::submit(&state, &page, signed.signed)));
            while submit_seen.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            let second = run(id::submit(&state, &page, signed.signed)).unwrap_err();
            release_first.wait();
            let first = first.join().unwrap().unwrap_err();
            assert_eq!(second.code(), "BadResponse", "{mode}");
            assert_eq!(second.details()["maybeSent"], true, "{mode}");
            assert_eq!(first.code(), first_code, "{mode}");
        });
        let later = run(id::submit(&state, &page, signed.signed)).unwrap_err();
        assert_eq!(later.code(), later_code, "{mode}");
    }

    // Case D: One overlapping send succeeds and spends the signed handle while another send of
    // the same handle is still awaiting `/transaction/submit`, which then receives `bad_nonce`.
    // The late send must return `KeyReleased` with `maybeSent: true`, never `NotSent`.
    *submit_mode.lock().unwrap() = "spent-then-refuse".to_owned();
    submit_seen.store(0, Ordering::SeqCst);
    let draft = transfer(&state, &page, link, key.key, Some("spent-then-refuse"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *accept_id.lock().unwrap() = signed.id.clone();
    std::thread::scope(|scope| {
        let slow_refused = scope.spawn(|| run(id::submit(&state, &page, signed.signed)));
        while submit_seen.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let winner = run(id::submit(&state, &page, signed.signed)).unwrap();
        assert_eq!(winner.id, signed.id);
        release_second.wait();
        let late = slow_refused.join().unwrap().unwrap_err();
        assert_eq!(late.code(), "KeyReleased");
        assert_eq!(late.details()["maybeSent"], true);
        assert_eq!(
            late.message(),
            "the signed transaction was released while the relay answered: it may have been received, so look at the activity before sending again"
        );
    });

    // Case B: An `id::submit` future dropped mid-send marks the handle unsettled so a later
    // `bad_nonce` never says `NotSent`.
    *submit_mode.lock().unwrap() = "slow".to_owned();
    let draft = transfer(&state, &page, link, key.key, Some("dropped-future"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *accept_id.lock().unwrap() = signed.id.clone();
    let before = submit_seen.load(Ordering::SeqCst);
    let waker_slot: Arc<Mutex<Option<std::task::Waker>>> = Arc::new(Mutex::new(None));
    let waker_notify = waker_slot.clone();
    let seen_notify = submit_seen.clone();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            while seen_notify.load(Ordering::SeqCst) == before {
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Some(waker) = waker_notify.lock().unwrap().take() {
                waker.wake();
            }
        });
        run(async {
            let mut fut = std::pin::pin!(id::submit(&state, &page, signed.signed));
            std::future::poll_fn(|cx| {
                if submit_seen.load(Ordering::SeqCst) > before {
                    return std::task::Poll::Ready(());
                }
                *waker_slot.lock().unwrap() = Some(cx.waker().clone());
                if submit_seen.load(Ordering::SeqCst) > before {
                    return std::task::Poll::Ready(());
                }
                match fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(_) => std::task::Poll::Ready(()),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;
        });
    });
    assert!(submit_seen.load(Ordering::SeqCst) > before);
    *submit_mode.lock().unwrap() = "refuse".to_owned();
    let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert_eq!(refused.code(), "BadResponse");
    assert_eq!(refused.details()["maybeSent"], true);

    // Case C: Locking while TWO sends of the same signed transaction are in flight stops BOTH
    // promptly with `KeyReleased` and `maybeSent: true`.
    *submit_mode.lock().unwrap() = "slow".to_owned();
    let draft = transfer(&state, &page, link, key.key, Some("two-in-flight"));
    let signed = id::sign(&state, &page, draft.draft).unwrap();
    *accept_id.lock().unwrap() = signed.id.clone();
    let before = submit_seen.load(Ordering::SeqCst);
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        let a = scope.spawn(|| run(id::submit(&state, &page, signed.signed)).unwrap_err());
        let b = scope.spawn(|| run(id::submit(&state, &page, signed.signed)).unwrap_err());
        while submit_seen.load(Ordering::SeqCst) < before + 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
        state.lock_wallets("main");
        for err in [a.join().unwrap(), b.join().unwrap()] {
            assert_eq!(err.code(), "KeyReleased");
            assert_eq!(err.details()["maybeSent"], true);
            assert_eq!(
                err.message(),
                "the signed transaction was released while the relay answered: it may have been received, so look at the activity before sending again"
            );
        }
    });
    assert!(started.elapsed() < Duration::from_millis(600));

    stop.store(true, Ordering::SeqCst);
}

#[test]
fn nothing_is_built_on_a_chain_the_profile_does_not_pin() {
    let relay = Relay::start();
    let state = Iceroot::default();
    let page = state.page("main", "main");
    let profile = relay.unpinned();
    let key = id::key_from_phrase(&state, &page, &profile, secret(PHRASE.trim()), 0, 0).unwrap();
    let opened = run(id::link_open(&state, &page, &profile)).unwrap();
    let outputs = json!([{"address": OTHER, "amount": "1"}]).to_string();
    let refused = run(id::draft_transfer(
        &state,
        &page,
        opened.link,
        key.key,
        &outputs,
        None,
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "ChainNotPinned");
    assert!(
        !relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/account/details")
    );
}

#[test]
fn the_preview_names_the_pinned_chain_and_is_read_back_from_the_unsigned_bytes() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let preview: Value =
        serde_json::from_str(&transfer(&state, &page, link, key, Some("hi")).preview).unwrap();
    assert_eq!(preview["chainId"], "27668");
    assert_eq!(preview["genesisHash"], GENESIS);
    assert_eq!(preview["network"], "devnet");
    assert_eq!(preview["memo"], "hi");
    assert_eq!(preview["operation"]["outputs"][0]["amount"], "1");
}

#[test]
fn a_relay_whose_token_is_not_root_is_refused() {
    let relay = Relay::start();
    let state = Iceroot::default();
    let page = state.page("main", "main");
    for (symbol, decimals) in [("GOLD", 18), ("ROOT", 8)] {
        let mut configuration: Value = serde_json::from_str(CONFIGURATION).unwrap();
        configuration["token"] = json!({"symbol": symbol, "decimals": decimals});
        *relay.configuration.lock().unwrap() = configuration.to_string();
        let refused = run(link::open(&state, &page, &relay.profile())).unwrap_err();
        assert_eq!(refused.code(), "WrongToken");
    }
}

#[test]
fn the_first_transaction_of_an_account_previews_too() {
    // Nonce 1 carries the account key in its first witness entry: the read-back must cope.
    let relay = Relay::start();
    *relay.nonces.lock().unwrap() = (0, 0);
    let (state, page, key, link) = setup(&relay);
    let preview: Value =
        serde_json::from_str(&transfer(&state, &page, link, key, None).preview).unwrap();
    assert_eq!(preview["nonce"], "1");
}

#[test]
fn a_lock_drops_the_draft_and_the_signed_transaction_and_nothing_can_be_signed_or_sent_after() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let drafted = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, drafted.draft).unwrap();
    let second = transfer(&state, &page, link, key, None);
    state.lock_wallets("main");
    // The signed transaction is gone: it is not sent, and the relay saw no submission.
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    assert_eq!(
        run(id::submit(&state, &page, signed.signed))
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    assert!(
        !relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/transaction/submit")
    );
    // The second draft is gone, and so is the key.
    assert_eq!(
        id::sign(&state, &page, second.draft).unwrap_err().code(),
        "KeyReleased"
    );
    // A command that began before the lock cannot hold its result after it.
    let outputs = json!([{"address": OTHER, "amount": "1"}]).to_string();
    let old_page = page.clone();
    let fresh_page = state.page("main", "main");
    let k = id::key_from_phrase(
        &state,
        &fresh_page,
        &relay.profile(),
        secret(PHRASE.trim()),
        0,
        0,
    )
    .unwrap();
    state.lock_wallets("main");
    let refused = run(id::draft_transfer(
        &state,
        &fresh_page,
        link,
        k.key,
        &outputs,
        None,
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "KeyReleased");
    drop(old_page);
}

#[test]
fn a_lock_from_native_code_wipes_every_webview_and_a_send_in_flight_is_refused_after_it() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let drafted = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, drafted.draft).unwrap();
    let second = transfer(&state, &page, link, key, None);
    // A second webview holds a key and a phrase, and a held phrase of the first is kept too.
    let side = state.page("side", "side");
    let side_key =
        id::key_from_phrase(&state, &side, &relay.profile(), secret(PHRASE.trim()), 0, 0).unwrap();
    let held = crate::wallet::phrase_new(&state, &page).unwrap();
    let before_lock = state.page("main", "main");
    assert_eq!(state.lock_all(), 2);
    // Keys, drafts, the signed transaction and the phrase are gone, for both webviews.
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    assert_eq!(
        run(id::submit(&state, &page, signed.signed))
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    assert!(
        !relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/transaction/submit")
    );
    assert_eq!(
        id::sign(&state, &page, second.draft).unwrap_err().code(),
        "KeyReleased"
    );
    assert_eq!(
        id::key_info(&state, "side", side_key.key, "tice")
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    assert_eq!(
        state.copy_phrase("main", held).unwrap_err().code(),
        "KeyReleased"
    );
    // A command that began before the lock cannot hold its result after it.
    assert_eq!(
        state
            .add_id_key(
                &before_lock,
                IdKey::from_phrase(
                    &relay.profile(),
                    PHRASE.trim().to_owned(),
                    0,
                    0,
                    String::new()
                )
                .unwrap()
            )
            .unwrap_err()
            .code(),
        "KeyReleased"
    );
    // The same webview holds again from a new command.
    id::key_from_phrase(
        &state,
        &state.page("main", "main"),
        &relay.profile(),
        secret(PHRASE.trim()),
        0,
        0,
    )
    .unwrap();
}

#[test]
fn the_public_native_lock_reaches_the_plugin_state_of_an_app_and_does_nothing_before_setup() {
    let app = tauri::test::mock_builder()
        .plugin(crate::init())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let state = tauri::Manager::state::<Iceroot>(&app);
    let page = state.page("main", "main");
    let held = crate::wallet::phrase_new(&state, &page).unwrap();
    crate::lock_all(&app);
    assert_eq!(
        state.copy_phrase("main", held).unwrap_err().code(),
        "KeyReleased"
    );
    let bare = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    crate::lock_all(&bare);
}

struct Saved(Vec<(&'static str, String)>);

impl crate::ProfileSource for Saved {
    fn profile(&self, _dir: Option<&std::path::Path>, id: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(name, _)| *name == id)
            .map(|(_, json)| json.clone())
    }
}

#[test]
fn with_a_profile_source_a_command_names_a_saved_profile_and_never_sends_a_relay_or_a_pin() {
    let relay = Relay::start();
    let saved = iceroot_sdk_bindings::profile::to_json(&relay.profile());
    let state = Iceroot::new(Some(Box::new(Saved(vec![("saved", saved.clone())]))));
    // The saved id resolves to the saved profile (its relay and pin).
    let profile = state.resolve(None, "saved").unwrap();
    assert_eq!(profile.endpoints().relays, vec![relay.url.clone()]);
    // A profile the page writes out, its own relay and pin in it, is not an id the app saved.
    for forged in [saved.as_str(), "other", ""] {
        assert_eq!(
            state.resolve(None, forged).unwrap_err().code(),
            "InvalidProfile"
        );
    }
    // Without a source the same text is the profile's JSON, as before.
    assert!(Iceroot::default().resolve(None, &saved).is_ok());
}

#[test]
fn profile_capabilities_accepts_a_saved_profile_id_as_well_as_json() {
    use tauri::Manager;

    let relay = Relay::start();
    let saved = iceroot_sdk_bindings::profile::to_json(&relay.profile());
    let state = Iceroot::new(Some(Box::new(Saved(vec![("saved", saved.clone())]))));

    // `described` resolves saved ids and still accepts JSON, while refusing unknown ids as
    // `InvalidProfile`.
    let by_id = state.described(None, "saved").unwrap();
    assert_eq!(by_id.endpoints().relays, vec![relay.url.clone()]);
    let by_json = state.described(None, &saved).unwrap();
    assert_eq!(by_json.endpoints().relays, vec![relay.url.clone()]);
    assert!(state.described(None, &format!("  {saved}")).is_ok());
    for unknown in ["other", ""] {
        assert_eq!(
            state.described(None, unknown).unwrap_err().code(),
            "InvalidProfile"
        );
    }
    assert_eq!(
        state.described(None, "{}").unwrap_err().code(),
        "InvalidArgument"
    );
    assert!(Iceroot::default().described(None, &saved).is_ok());
    assert_eq!(
        Iceroot::default()
            .described(None, "other")
            .unwrap_err()
            .code(),
        "InvalidArgument"
    );

    // End-to-end through the `profile_capabilities` command with a registered `ProfileSource`.
    let app = tauri::test::mock_builder()
        .plugin(crate::init_with_source(Saved(vec![(
            "saved",
            saved.clone(),
        )])))
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let webview: tauri::Webview<_> = window.as_ref().clone();
    let from_id = run(crate::commands::profile_capabilities(
        webview.clone(),
        app.state::<Iceroot>(),
        "saved".to_owned(),
    ))
    .unwrap();
    let from_json = run(crate::commands::profile_capabilities(
        webview.clone(),
        app.state::<Iceroot>(),
        saved.clone(),
    ))
    .unwrap();
    assert_eq!(from_id, from_json);
    assert!(!from_id.is_empty());
    assert_eq!(
        run(crate::commands::profile_capabilities(
            webview,
            app.state::<Iceroot>(),
            "other".to_owned(),
        ))
        .unwrap_err()
        .code(),
        "InvalidProfile"
    );

    // Without a `ProfileSource`, JSON works and a bare name is refused as invalid JSON.
    let plain = tauri::test::mock_builder()
        .plugin(crate::init())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let plain_window = tauri::WebviewWindowBuilder::new(&plain, "main", Default::default())
        .build()
        .unwrap();
    let plain_webview: tauri::Webview<_> = plain_window.as_ref().clone();
    assert_eq!(
        run(crate::commands::profile_capabilities(
            plain_webview.clone(),
            plain.state::<Iceroot>(),
            saved,
        ))
        .unwrap(),
        from_json
    );
    assert_eq!(
        run(crate::commands::profile_capabilities(
            plain_webview,
            plain.state::<Iceroot>(),
            "saved".to_owned(),
        ))
        .unwrap_err()
        .code(),
        "InvalidArgument"
    );
}

#[test]
fn a_relay_that_answers_as_another_chain_after_the_signing_is_not_handed_the_transaction() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let drafted = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, drafted.draft).unwrap();
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    // The relay now says it is another chain.
    let mut configuration: Value = serde_json::from_str(CONFIGURATION).unwrap();
    configuration["chain_id"] = json!(1);
    *relay.configuration.lock().unwrap() = configuration.to_string();
    let refused = run(id::submit(&state, &page, signed.signed)).unwrap_err();
    assert!(
        matches!(refused.code(), "WrongChain" | "ChainMismatch"),
        "{}",
        refused.code()
    );
    assert!(
        !relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/transaction/submit")
    );
    // The signed transaction is kept: when the relay is itself again it goes.
    *relay.configuration.lock().unwrap() = CONFIGURATION.to_owned();
    assert!(run(id::submit(&state, &page, signed.signed)).is_ok());
}

/// Runs `work` on this thread while another thread locks the webview `label` after `after`.
fn lock_after<T>(state: &Iceroot, label: &str, after: Duration, work: impl FnOnce() -> T) -> T {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(after);
            state.lock_wallets(label);
        });
        work()
    })
}

#[test]
fn a_lock_while_the_relay_is_asked_to_confirm_stops_the_send_before_any_submit() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let drafted = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, drafted.draft).unwrap();
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    // The relay is slow to answer who it is: the lock arrives while the page waits for that.
    *relay.slow.lock().unwrap() = Some(("/network/configuration".to_owned(), 700));
    let started = std::time::Instant::now();
    let refused = lock_after(&state, "main", Duration::from_millis(150), || {
        run(id::submit(&state, &page, signed.signed)).unwrap_err()
    });
    assert_eq!(refused.code(), "KeyReleased");
    // The page was not held until the slow answer came.
    assert!(started.elapsed() < Duration::from_millis(600));
    std::thread::sleep(Duration::from_millis(900));
    assert!(
        !relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/transaction/submit"),
        "no submit may be made after the lock"
    );
    // The signed transaction is gone too.
    assert!(!state.signed_is_current(&page, signed.signed));
}

#[test]
fn a_lock_while_the_submit_waits_stops_the_wait_and_the_answer_is_not_trusted() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let drafted = transfer(&state, &page, link, key, None);
    let signed = id::sign(&state, &page, drafted.draft).unwrap();
    *relay.accept.lock().unwrap() = Some(signed.id.clone());
    *relay.slow.lock().unwrap() = Some(("/transaction/submit".to_owned(), 700));
    let started = std::time::Instant::now();
    let refused = lock_after(&state, "main", Duration::from_millis(250), || {
        run(id::submit(&state, &page, signed.signed)).unwrap_err()
    });
    // The page is told the wallet was locked and that the node may have the transaction: never a
    // success, and it does not wait for the slow relay.
    assert_eq!(refused.code(), "KeyReleased");
    assert_eq!(refused.details()["maybeSent"], true);
    assert!(started.elapsed() < Duration::from_millis(600));
    assert!(!state.signed_is_current(&page, signed.signed));
}

#[test]
fn a_key_of_one_profile_is_not_used_on_the_link_of_another() {
    let relay = Relay::start();
    let (state, page, _key, link) = setup(&relay);
    // A key opened for a profile with another relay address (the same chain, another wallet's profile).
    let other = Profile::id_devnet(IdDevnetOptions {
        relays: vec![format!("{}/", relay.url)],
        chain_id: Some("27668".to_owned()),
        genesis_hash: Some(GENESIS.to_owned()),
        ..IdDevnetOptions::default()
    })
    .unwrap();
    let foreign = id::key_from_phrase(&state, &page, &other, secret(PHRASE.trim()), 0, 0).unwrap();
    let outputs = json!([{"address": OTHER, "amount": "1"}]).to_string();
    let refused = run(id::draft_transfer(
        &state,
        &page,
        link,
        foreign.key,
        &outputs,
        None,
    ))
    .unwrap_err();
    assert_eq!(refused.code(), "InvalidProfile");
    assert!(
        !relay
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/account/details")
    );
}

#[test]
fn a_secret_answer_is_handed_over_only_while_no_lock_has_run_since_the_command_began() {
    let state = Iceroot::default();
    let page = state.page("main", "main");
    // Nothing locked: handed over.
    assert_eq!(state.deliver(&page, 7_u8).unwrap(), 7);
    // A lock between the work and the answer (the reveal's last step): refused, value dropped.
    let during = state.page("main", "main");
    state.lock_wallets("main");
    assert_eq!(
        state.deliver(&during, 7_u8).unwrap_err().code(),
        "KeyReleased"
    );
    // A command that begins after the lock is current again.
    let after = state.page("main", "main");
    assert_eq!(state.deliver(&after, 7_u8).unwrap(), 7);
}

#[test]
fn a_confirmed_draft_stays_held_when_the_table_of_signed_transactions_is_full() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let mut held = Vec::with_capacity(32);
    for n in 0..32 {
        let draft = transfer(&state, &page, link, key, Some(&format!("fill-{n}")));
        let signed = id::sign(&state, &page, draft.draft).unwrap();
        held.push(signed.signed);
    }

    // With 32 signed transactions held, the 33rd is refused and its confirmed draft is not lost.
    let extra = transfer(&state, &page, link, key, Some("keep"));
    let refused = id::sign(&state, &page, extra.draft).unwrap_err();
    assert_eq!(refused.code(), "InvalidArgument");
    assert!(refused.message().contains("signed transactions"));

    // After releasing one signed transaction, the same draft signs cleanly and is then spent.
    state.release_signed("main", held[0]);
    let signed = id::sign(&state, &page, extra.draft)
        .unwrap_or_else(|error| panic!("kept draft failed to sign after release: {error:?}"));
    assert_eq!(state.with("main", |handles| handles.signed.len()), 32);
    assert_eq!(
        id::sign(&state, &page, extra.draft).unwrap_err().code(),
        "KeyReleased"
    );
    assert!(!signed.id.is_empty());
}

#[test]
fn concurrent_signing_at_the_last_signed_slot_keeps_refused_drafts() {
    let relay = Relay::start();
    let (state, page, key, link) = setup(&relay);
    let mut held = Vec::with_capacity(31);
    for n in 0..31 {
        let draft = transfer(&state, &page, link, key, Some(&format!("pre-{n}")));
        let signed = id::sign(&state, &page, draft.draft).unwrap();
        held.push(signed.signed);
    }
    let drafts: Vec<u64> = (0..4)
        .map(|n| transfer(&state, &page, link, key, Some(&format!("race-{n}"))).draft)
        .collect();
    let barrier = std::sync::Barrier::new(drafts.len());
    let outcomes: Vec<(u64, crate::Result<id::SignedInfo>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = drafts
            .iter()
            .copied()
            .map(|draft| {
                let state = &state;
                let page = &page;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    (draft, id::sign(state, page, draft))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });

    let mut succeeded = Vec::new();
    let mut refused = Vec::new();
    for (draft, outcome) in outcomes {
        match outcome {
            Ok(info) => succeeded.push(info.signed),
            Err(error) => {
                assert_eq!(error.code(), "InvalidArgument");
                refused.push(draft);
            }
        }
    }
    assert_eq!(succeeded.len(), 1);
    assert_eq!(refused.len(), 3);
    assert_eq!(state.with("main", |handles| handles.signed.len()), 32);

    // Every refused draft is still held and signs once room is freed.
    for (draft, slot) in refused.into_iter().zip(held.iter().copied()) {
        state.release_signed("main", slot);
        id::sign(&state, &page, draft)
            .unwrap_or_else(|error| panic!("refused draft {draft} was lost: {error:?}"));
    }
}
