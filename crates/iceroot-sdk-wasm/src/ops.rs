//! The module's operations as plain Rust: what every export calls, so that one body of code runs
//! natively in the tests and in WebAssembly in the browser.
//!
//! Everything secret stays in a table of this module and is named by a handle, a number that is
//! never reused: phrases (held until sealed), keys, signed transactions. What an operation
//! returns is a handle, an address, a public key, an id, display text or a request for a relay to
//! answer; the words of a phrase leave only from [`phrase_words`] and [`wallet_reveal`], as bytes
//! the caller overwrites, and a signature, a witness or a signing payload never leave at all.
//!
//! The rules of the wallet are those of `iceroot_sdk_bindings::id::wallet` (12-character password
//! on every write, web preset at rest, memory ceiling before any derivation, never weaker,
//! reopened before trusted) and of `iceroot_sdk_bindings::id::signing` (the preview digest a
//! confirmation carries, the preview written again from the unsigned bytes, the signed bytes read
//! back). The module has no network code: a call is a request the host performs and an answer the
//! host hands back.

use std::cell::RefCell;
use std::collections::HashMap;

use iceroot_sdk::Profile;
use iceroot_sdk::api::v2::{Refusal, SubmitAnswer};
use iceroot_sdk::phrase::Mnemonic;
use iceroot_sdk_bindings::BindingError;
use iceroot_sdk_bindings::id::api::{PreparedCall, Session};
use iceroot_sdk_bindings::id::build::{Authorization, Builder, Draft, Signed};
use iceroot_sdk_bindings::id::chain::{self, FeeScheduleHandle, IdChainHandle};
use iceroot_sdk_bindings::id::hex_encode;
use iceroot_sdk_bindings::id::keys::IdKey;
use iceroot_sdk_bindings::id::offer::{self, Offer, SignedOffer};
use iceroot_sdk_bindings::id::signer;
use iceroot_sdk_bindings::id::signing::{preview_digest, sign_checked};
use iceroot_sdk_bindings::id::wallet::{self, Policy};
use serde_json::{Map, Value, json};
use zeroize::{Zeroize, Zeroizing};

type Result<T> = std::result::Result<T, BindingError>;

/// The policy of the browser wallet: the web preset at rest, keystores of the desktop preset's
/// memory or less opened.
const POLICY: Policy = Policy::WEB;

/// The most values of one kind held at once.
const MAX_HELD: usize = 64;

/// The operations a link may prepare for the host. The submission is not among them: it is
/// prepared from a signed handle only ([`submit_request`]).
const READ_OPERATIONS: [&str; 18] = [
    "networkStatus",
    "networkOptions",
    "networkConfiguration",
    "networkFees",
    "block",
    "blockTransaction",
    "mempool",
    "mempoolTransaction",
    "accountBalance",
    "accountAllBalances",
    "accountDetails",
    "finalityStatus",
    "finalityConfiguration",
    // The reads a wallet needs to use the asset group: the locks it can claim or has opened
    // (`accountLocks`, `lock`: the kind, the unlock slot or the expiry, the counterparty), an
    // asset's name, authority state and pending holder (`asset`), the asset list and an asset's
    // exits.
    "accountLocks",
    "lock",
    "asset",
    "assetList",
    "assetExits",
];

struct Table<T> {
    items: HashMap<u32, T>,
}

impl<T> Table<T> {
    fn new() -> Table<T> {
        Table {
            items: HashMap::new(),
        }
    }
}

struct HeldPhrase {
    mnemonic: Mnemonic,
    shown: bool,
}

struct HeldKey {
    key: IdKey,
    address: String,
    public_key: String,
}

/// An account that more than one key signs for, or whose signing key is not the one its address
/// came from: the account's address and the held keys that sign, by member. It is used wherever a
/// key handle is, and the keys it names stay where they are held.
struct HeldAccount {
    address: String,
    members: Vec<(u8, u32)>,
    /// The account's confirmed nonce from the record the signer was made from, when it states
    /// one: what an offer of the account names when its terms leave `makerNonce` out.
    confirmed_nonce: Option<u64>,
}

struct HeldLink {
    session: Session,
    profile: Profile,
    chain: Option<IdChainHandle>,
}

/// What a held draft is: a transaction, a name authorization (signed off chain by a holder for a
/// claimant) or a swap offer (signed off chain by its maker for a taker).
enum Pending {
    Transaction(Box<Draft>),
    Authorization(Box<Authorization>),
    /// A swap offer, signed off chain by its maker for a taker.
    Offer(Box<Offer>),
}

struct HeldDraft {
    pending: Pending,
    key: u32,
    chain: IdChainHandle,
    preview: Value,
    digest: String,
}

struct HeldSigned {
    signed: Signed,
    /// Calls prepared for this transaction that have not yet settled as a refusal or pre-read
    /// error: an earlier unanswered call may have reached the relay.
    asked: Vec<u32>,
    /// An earlier send of these bytes ended without a verdict: the relay may have it.
    unsettled: bool,
    id: String,
}

struct State {
    next: u32,
    phrases: Table<HeldPhrase>,
    keys: Table<HeldKey>,
    accounts: Table<HeldAccount>,
    links: Table<HeldLink>,
    fees: Table<FeeScheduleHandle>,
    drafts: Table<HeldDraft>,
    signed: Table<HeldSigned>,
    calls: Table<PreparedCall>,
    /// Which signed transaction each submission call was prepared for.
    submit_calls: HashMap<u32, u32>,
}

impl State {
    fn new() -> State {
        State {
            next: 1,
            phrases: Table::new(),
            keys: Table::new(),
            accounts: Table::new(),
            links: Table::new(),
            fees: Table::new(),
            drafts: Table::new(),
            signed: Table::new(),
            calls: Table::new(),
            submit_calls: HashMap::new(),
        }
    }

    fn number(&mut self) -> u32 {
        let number = self.next;
        self.next = self.next.saturating_add(1);
        number
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::new());
}

fn with<R>(body: impl FnOnce(&mut State) -> Result<R>) -> Result<R> {
    STATE.with(|state| {
        let mut state = state
            .try_borrow_mut()
            .map_err(|_| BindingError::new("Busy", "the module is in the middle of a call"))?;
        body(&mut state)
    })
}

/// A whole number from 0 to `max` as the host's number gave it. JavaScript hands the module a
/// double, and wasm-bindgen's own conversion to an integer wraps it (4294967296 becomes 0, -1
/// becomes 4294967295, 1.5 becomes 1, "abc" becomes 0), so a height or a count that is a plain
/// `u32` parameter would be built from a value the caller never wrote. A number that is not a
/// whole number in range, infinite or not a number is refused instead: `InvalidArgument` with the
/// details `{ problem: "out-of-range", field, max }`.
pub fn whole_number(value: f64, field: &str, max: u32) -> Result<u32> {
    if value.is_finite() && value.fract() == 0.0 && value >= 0.0 && value <= f64::from(max) {
        // Checked above: a whole number from 0 to a u32; the cast is exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return Ok(value as u32);
    }
    Err(out_of_range(field, max))
}

/// [`whole_number`] for a decimal string (digits only, no sign, no space, no exponent).
pub fn whole_number_text(text: &str, field: &str, max: u32) -> Result<u32> {
    if !text.is_empty()
        && text.len() <= 10
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(value) = text.parse::<u32>()
        && value <= max
    {
        return Ok(value);
    }
    Err(out_of_range(field, max))
}

fn out_of_range(field: &str, max: u32) -> BindingError {
    BindingError::with_details(
        "InvalidArgument",
        format!("{field} must be a whole number from 0 to {max}"),
        json!({ "problem": "out-of-range", "field": field, "max": max }),
    )
}

/// `details` with the member that says the relay may have received the transaction.
fn maybe_sent(details: &Value) -> Value {
    let mut details = details.as_object().cloned().unwrap_or_default();
    details.insert("maybeSent".to_owned(), Value::Bool(true));
    Value::Object(details)
}

fn released_while_answering() -> BindingError {
    BindingError::with_details(
        released().code(),
        "the signed transaction was released while the relay answered: it may have been received, so look at the activity before sending again",
        maybe_sent(&Value::Null),
    )
}

fn released() -> BindingError {
    iceroot_sdk::Error::KeyReleased.into()
}

fn full(what: &'static str) -> BindingError {
    BindingError::argument(format!("too many {what} are held: release some first"))
}

fn profile_of(json: &str) -> Result<Profile> {
    iceroot_sdk_bindings::profile::from_json(json)
}

fn secret_bytes(bytes: Vec<u8>) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(bytes)
}

/// The handle number and JSON object `{ call, request }` for a prepared call, held under a number.
fn hold_call_number(state: &mut State, call: PreparedCall) -> Result<(u32, String)> {
    if state.calls.items.len() >= MAX_HELD {
        return Err(full("calls"));
    }
    let request = call.request();
    let number = state.number();
    state.calls.items.insert(number, call);
    let request: Value = serde_json::from_str(&request)
        .map_err(|_| BindingError::new("BadResponse", "the request could not be read"))?;
    Ok((
        number,
        json!({ "call": number, "request": request }).to_string(),
    ))
}

/// The JSON object `{ call, request }` for a prepared call, held under a number.
fn hold_call(state: &mut State, call: PreparedCall) -> Result<String> {
    hold_call_number(state, call).map(|(_, json)| json)
}

// ---- phrases ------------------------------------------------------------------------------------

/// A new 24-word phrase, held under a number.
pub fn phrase_new() -> Result<u32> {
    let mnemonic = iceroot_sdk_bindings::phrase::generate_phrase()?;
    with(|state| {
        if state.phrases.items.len() >= MAX_HELD {
            return Err(full("phrases"));
        }
        let number = state.number();
        state.phrases.items.insert(
            number,
            HeldPhrase {
                mnemonic,
                shown: false,
            },
        );
        Ok(number)
    })
}

/// The words of a held phrase, once, as UTF-8 bytes the caller overwrites. A second ask is
/// `AlreadyShown`.
pub fn phrase_words(phrase: u32) -> Result<Zeroizing<Vec<u8>>> {
    with(|state| {
        let held = state.phrases.items.get_mut(&phrase).ok_or_else(released)?;
        if held.shown {
            return Err(BindingError::new(
                "AlreadyShown",
                "the words of this phrase were shown once and are not shown again",
            ));
        }
        held.shown = true;
        Ok(secret_bytes(held.mnemonic.phrase().as_bytes().to_vec()))
    })
}

/// Whether the words the holder retyped are the held phrase's. The typed bytes are overwritten.
pub fn phrase_verify(phrase: u32, typed: &mut [u8]) -> Result<bool> {
    let parsed = Mnemonic::parse_utf8(typed);
    typed.zeroize();
    let Ok(parsed) = parsed else {
        // A phrase that is not one is not the held phrase, and the check says so, as no.
        with(|state| {
            state
                .phrases
                .items
                .get(&phrase)
                .map(|_| ())
                .ok_or_else(released)
        })?;
        return Ok(false);
    };
    with(|state| {
        let held = state.phrases.items.get(&phrase).ok_or_else(released)?;
        let (a, b) = (
            held.mnemonic.phrase().as_bytes(),
            parsed.phrase().as_bytes(),
        );
        // Compared without stopping at the first difference.
        let mut difference = a.len() ^ b.len();
        for (x, y) in a.iter().zip(b.iter()) {
            difference |= usize::from(x ^ y);
        }
        Ok(difference == 0)
    })
}

/// Drops a held phrase.
pub fn phrase_discard(phrase: u32) -> Result<()> {
    with(|state| {
        state.phrases.items.remove(&phrase);
        Ok(())
    })
}

/// What is wrong with the typed words, for feedback while they are typed (JSON: `{ ok, words,
/// reason?, position? }`; no word is ever repeated). The typed bytes are overwritten.
pub fn phrase_check(typed: &mut [u8]) -> Result<String> {
    let text = core::str::from_utf8(typed).map(|text| Zeroizing::new(text.to_owned()));
    typed.zeroize();
    match text {
        Ok(text) => Ok(iceroot_sdk_bindings::phrase::check_phrase(text.to_string())),
        Err(_) => Ok(json!({ "ok": false, "words": 0, "reason": "not-text" }).to_string()),
    }
}

// ---- the wallet ---------------------------------------------------------------------------------

fn to_json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|_| BindingError::new("BadResponse", "the answer could not be written"))
}

/// Seals the held phrase `phrase` under `password` (overwritten) for a new wallet at index 0 at
/// the web preset: JSON `{ address, publicKey, keystore }`. The held phrase is dropped once its
/// keystore opened again to its own address.
pub fn wallet_seal(profile: &str, phrase: u32, password: &mut [u8]) -> Result<String> {
    let profile = profile_of(profile);
    let held = with(|state| {
        let held = state.phrases.items.get(&phrase).ok_or_else(released)?;
        Mnemonic::parse(held.mnemonic.phrase()).map_err(BindingError::from)
    });
    let (profile, mnemonic) = match (profile, held) {
        (Ok(profile), Ok(mnemonic)) => (profile, mnemonic),
        (profile, held) => {
            password.zeroize();
            return Err(profile.err().or(held.err()).unwrap_or_else(released));
        }
    };
    let sealed = wallet::seal(&profile, &mnemonic, password, POLICY)?;
    phrase_discard(phrase)?;
    to_json(&sealed)
}

/// Seals a phrase the holder typed (an import). Phrase and password are overwritten.
pub fn wallet_seal_typed(profile: &str, phrase: &mut [u8], password: &mut [u8]) -> Result<String> {
    let profile = match profile_of(profile) {
        Ok(profile) => profile,
        Err(error) => {
            phrase.zeroize();
            password.zeroize();
            return Err(error);
        }
    };
    to_json(&wallet::seal_typed(&profile, phrase, password, POLICY)?)
}

/// Opens the keystore `keystore` with `password` (overwritten) and holds the keys at indexes
/// `0..count`: JSON `[{ key, address, publicKey }]`. One derivation of the password serves them
/// all. Slow on purpose.
pub fn wallet_unlock(
    profile: &str,
    keystore: &str,
    password: &mut [u8],
    count: u32,
) -> Result<String> {
    let profile = match profile_of(profile) {
        Ok(profile) => profile,
        Err(error) => {
            password.zeroize();
            return Err(error);
        }
    };
    let hrp = wallet::hrp_of(&profile)?;
    let keys = wallet::derive_many(&profile, keystore, password, count, POLICY)?;
    with(|state| {
        if state.keys.items.len() + keys.len() > MAX_HELD {
            return Err(full("keys"));
        }
        let mut listed = Vec::new();
        for key in keys {
            let address = key.address(hrp)?;
            let public_key = hex_encode(&key.public_key()?);
            let number = state.number();
            listed.push(json!({ "key": number, "address": address, "publicKey": public_key }));
            state.keys.items.insert(
                number,
                HeldKey {
                    key,
                    address,
                    public_key,
                },
            );
        }
        Ok(Value::Array(listed).to_string())
    })
}

/// The words of the keystore's phrase, behind its password (overwritten) and the address of the
/// account at `index`, as bytes the caller overwrites. Slow on purpose.
pub fn wallet_reveal(
    profile: &str,
    keystore: &str,
    password: &mut [u8],
    index: u32,
    expected: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    let profile = match profile_of(profile) {
        Ok(profile) => profile,
        Err(error) => {
            password.zeroize();
            return Err(error);
        }
    };
    let mnemonic = wallet::reveal(&profile, keystore, password, index, expected, POLICY)?;
    Ok(secret_bytes(mnemonic.phrase().as_bytes().to_vec()))
}

/// The keystore under a new password: JSON `{ address, publicKey, keystore }`. Both passwords are
/// overwritten.
pub fn wallet_change_password(
    profile: &str,
    keystore: &str,
    old_password: &mut [u8],
    new_password: &mut [u8],
) -> Result<String> {
    let profile = match profile_of(profile) {
        Ok(profile) => profile,
        Err(error) => {
            old_password.zeroize();
            new_password.zeroize();
            return Err(error);
        }
    };
    to_json(&wallet::change_password(
        &profile,
        keystore,
        old_password,
        new_password,
        POLICY,
    )?)
}

/// The keystore for another wallet to open, at the web preset (password overwritten).
pub fn wallet_export(keystore: &str, password: &mut [u8]) -> Result<String> {
    wallet::export(keystore, password, POLICY)
}

/// Restores a wallet from a keystore and its password (overwritten): JSON `{ address, publicKey,
/// keystore, moved }`.
pub fn wallet_restore(profile: &str, keystore: &str, password: &mut [u8]) -> Result<String> {
    let profile = match profile_of(profile) {
        Ok(profile) => profile,
        Err(error) => {
            password.zeroize();
            return Err(error);
        }
    };
    // The browser stores what a restore returns, moved or not, so its password must be one the
    // wallet accepts for a new keystore: checked before any key derivation. (The bindings' restore
    // only reads a keystore that does not move, which the desktop relies on.)
    if let Err(error) = wallet::new_password(password) {
        password.zeroize();
        return Err(error);
    }
    to_json(&wallet::restore(&profile, keystore, password, POLICY)?)
}

/// The address and public key of a held key: JSON `{ address, publicKey }`.
pub fn key_info(key: u32) -> Result<String> {
    with(|state| {
        if let Some(account) = state.accounts.items.get(&key) {
            // An account signer: the account's address, and the public key of its first member.
            let first = account
                .members
                .first()
                .and_then(|(_, handle)| state.keys.items.get(handle))
                .ok_or_else(released)?;
            let members: Vec<u8> = account.members.iter().map(|(member, _)| *member).collect();
            return Ok(json!({
                "address": account.address,
                "publicKey": first.public_key,
                "members": members,
            })
            .to_string());
        }
        let held = state.keys.items.get(&key).ok_or_else(released)?;
        Ok(json!({ "address": held.address, "publicKey": held.public_key }).to_string())
    })
}

/// Releases a held key (wiped where it is held), or an account signer (the keys it names are not
/// released with it).
pub fn key_release(key: u32) -> Result<()> {
    with(|state| {
        state.accounts.items.remove(&key);
        if let Some(mut held) = state.keys.items.remove(&key) {
            held.key.release();
        }
        Ok(())
    })
}

/// Wipes and forgets everything held: phrases, keys, links, drafts, signed transactions. Handle
/// numbers are never reused, so a number from before the lock stays refused.
pub fn lock() -> Result<()> {
    with(|state| {
        for held in state.keys.items.values_mut() {
            held.key.release();
        }
        let next = state.next;
        *state = State::new();
        state.next = next;
        Ok(())
    })?;
    wipe_stack();
    Ok(())
}

/// Overwrites 64 KiB of the stack below the caller: the host calls it after every operation that
/// handled a key.
#[inline(never)]
pub fn wipe_stack() {
    let mut stack = [0u8; 65536];
    stack.zeroize();
    std::hint::black_box(&mut stack);
}

// ---- amounts ------------------------------------------------------------------------------------

/// The ROOT text `text` (at most 18 decimals) as JSON `{ baseUnits, display }`.
pub fn amount_parse(text: &str) -> Result<String> {
    let base_units = chain::parse_root(text)?;
    let display = chain::format_root(&base_units, None, false)?;
    Ok(json!({ "baseUnits": base_units, "display": display }).to_string())
}

/// The ROOT text of the base-unit text `base_units`.
pub fn amount_format(base_units: &str) -> Result<String> {
    chain::format_root(base_units, None, false)
}

// ---- the link to a relay (no network code: requests out, answers in) ----------------------------

/// The request that asks a relay which network it serves, held as a call.
pub fn link_network_list() -> Result<String> {
    with(|state| hold_call(state, PreparedCall::network_list()))
}

/// A link for `profile` to a relay of `network`, held to the profile's chain. Nothing is asked
/// of the relay until its configuration was read and accepted.
pub fn link_new(profile: &str, network: &str) -> Result<u32> {
    let profile = profile_of(profile)?;
    let session = Session::new(&profile, network)?;
    with(|state| {
        if state.links.items.len() >= MAX_HELD {
            return Err(full("links"));
        }
        let number = state.number();
        state.links.items.insert(
            number,
            HeldLink {
                session,
                profile,
                chain: None,
            },
        );
        Ok(number)
    })
}

/// The configuration request of a link, held as a call.
pub fn link_configuration(link: u32) -> Result<String> {
    with(|state| {
        let call = state
            .links
            .items
            .get(&link)
            .ok_or_else(released)?
            .session
            .configuration();
        hold_call(state, call)
    })
}

/// Reads the relay's answer to the configuration request. A relay of another chain, or whose
/// token is not ROOT with 18 decimals, is refused (`WrongChain`, `WrongToken`) before anything
/// else of it is used. Returns the configuration in JSON.
pub fn link_accept(link: u32, status: u16, headers: &str, body: &[u8]) -> Result<String> {
    with(|state| {
        let held = state.links.items.get_mut(&link).ok_or_else(released)?;
        let configuration = held.session.accept_configuration(status, headers, body)?;
        // The chain is made from the checked configuration and held to the profile.
        held.chain = Some(held.session.id_chain(&held.profile)?);
        Ok(configuration)
    })
}

/// The chain the relay was found to serve, JSON `{ chainId, genesisHash, network, hrp }`, or
/// `null` before the configuration was accepted.
pub fn link_pin(link: u32) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        Ok(held.session.pin().unwrap_or_else(|| "null".to_owned()))
    })
}

/// Prepares a read of the relay (`operation` and its JSON arguments), held as a call. The
/// submission of a transaction is not one of them.
pub fn link_prepare(link: u32, operation: &str, args: &str) -> Result<String> {
    if !READ_OPERATIONS.contains(&operation) {
        return Err(BindingError::argument(
            "this operation is not one the wallet asks a relay",
        ));
    }
    with(|state| {
        let call = state
            .links
            .items
            .get(&link)
            .ok_or_else(released)?
            .session
            .prepare(operation, args)?;
        hold_call(state, call)
    })
}

/// Drops a held link. Keys, drafts and signed transactions stay held.
pub fn link_release(link: u32) -> Result<()> {
    with(|state| {
        state.links.items.remove(&link);
        Ok(())
    })
}

/// Decodes the answer a relay gave to a held call: JSON in the node's own field names. The HTTP
/// status, the response headers (a JSON array of `[name, value]` pairs) and the body.
pub fn call_decode(call: u32, status: u16, headers: &str, body: &[u8]) -> Result<String> {
    with(|state| {
        state
            .calls
            .items
            .get(&call)
            .ok_or_else(released)?
            .decode(status, headers, body)
    })
}

/// Drops a held call.
pub fn call_release(call: u32) -> Result<()> {
    with(|state| {
        state.calls.items.remove(&call);
        state.submit_calls.remove(&call);
        Ok(())
    })
}

/// The fee schedule that judges the next block, from the decoded `networkFees` answer.
pub fn fees_new(fees: &str) -> Result<u32> {
    let schedule = FeeScheduleHandle::from_next_block_fees(fees)?;
    with(|state| {
        if state.fees.items.len() >= MAX_HELD {
            return Err(full("fee schedules"));
        }
        let number = state.number();
        state.fees.items.insert(number, schedule);
        Ok(number)
    })
}

/// Drops a held fee schedule.
pub fn fees_release(fees: u32) -> Result<()> {
    with(|state| {
        state.fees.items.remove(&fees);
        Ok(())
    })
}

/// The nonce, whether the transaction carries the account key, and the fee floor of an account's
/// next transaction (JSON `{ nonce, confirmedNonce, carriesKey, feeFloor }`; `confirmedNonce` is
/// the one an offer names), from the decoded `accountDetails`
/// answer and the account's pending transactions. `detail` is the JSON object
/// `{ burnsRoot?, entries? }` that states what decides the floor of a `burn` (is the asset ROOT)
/// and of a `time-lock-transfer` (its entries); without it the floor is the kind's alone (a ROOT
/// burn, one entry).
pub fn signing_facts(
    details: &str,
    pending: &str,
    fees: u32,
    kind: &str,
    length: u32,
    signatures: u32,
    detail: Option<&str>,
) -> Result<String> {
    with(|state| {
        let schedule = state.fees.items.get(&fees).ok_or_else(released)?;
        iceroot_sdk_bindings::id::api::signing_facts_for(
            details, pending, schedule, kind, length, signatures, detail,
        )
    })
}

// ---- a message and a sign-in: signed for a website, never a transaction --------------------------

/// The most bytes of text [`message_sign`] signs.
pub const MAX_MESSAGE_BYTES: usize = 4_096;

/// The chain of a link, once its configuration was read and checked against the profile's pin.
fn checked_chain(held: &HeldLink) -> Result<IdChainHandle> {
    let pinned = (
        held.profile.chain().pinned_chain_id()?,
        held.profile.chain().pinned_genesis_hash()?,
    );
    if pinned.0.is_none() || pinned.1.is_none() {
        return Err(BindingError::new(
            "ChainNotPinned",
            "the network's chain is not pinned: connect to it and confirm its chain first",
        ));
    }
    held.chain.clone().ok_or_else(|| {
        BindingError::new(
            "RelayNotChecked",
            "the relay's configuration was not read and checked yet",
        )
    })
}

/// A public answer: the signature, the key that made it, its address and the network.
fn signature_answer(text: &str, address: &str) -> Result<String> {
    let mut answer: Map<String, Value> = serde_json::from_str(text)
        .map_err(|_| BindingError::new("BadResponse", "the signature could not be read"))?;
    answer.insert("address".to_owned(), json!(address));
    Ok(Value::Object(answer).to_string())
}

/// Signs `text` as a message for the held key, on the chain of the link. The text is at most
/// [`MAX_MESSAGE_BYTES`] bytes (`MessageTooLong`); a sign-in message, an ownership proof's text and
/// an account link's text are refused (`InvalidArgument`): a sign-in is signed only by
/// [`sign_in_sign`]. Returns JSON `{ address, publicKey, signature, algorithm, network }`, all
/// public: the signature is meant for the website that asked.
pub fn message_sign(link: u32, key: u32, text: &str) -> Result<String> {
    // A sign-in message is longer than the limit (it carries a public key in hex): it is named
    // for what it is before its length is read.
    if iceroot_sdk::signin::is_sign_in_text(text) {
        return Err(BindingError::argument(
            "a sign-in message is signed only by a sign-in, never as a plain message",
        ));
    }
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(BindingError::new(
            "MessageTooLong",
            "a message to sign is at most 4096 bytes of text",
        ));
    }
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let chain = checked_chain(held)?;
        let signer = state.keys.items.get(&key).ok_or_else(released)?;
        let signed = signer.key.sign_message(&chain, text.as_bytes())?;
        signature_answer(&signed, &signer.address)
    })
}

/// Checks a sign-in message of version 2 for a website of `origin` (as the browser reports it) and
/// the held key, at `now_ms` from the host's clock, and returns its fields as JSON `{ origin, uri,
/// network, publicKey, address, nonce, issuedAtMs, expiresAtMs }`. Any message that is not for this
/// origin, this key and address, this network and this time is `InvalidSignIn`. Nothing is signed.
pub fn sign_in_check(
    link: u32,
    key: u32,
    message: &str,
    origin: &str,
    now_ms: f64,
) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let chain = checked_chain(held)?;
        let signer = state.keys.items.get(&key).ok_or_else(released)?;
        let expected = json!({
            "origin": origin,
            "publicKey": signer.public_key,
            "address": signer.address,
        })
        .to_string();
        iceroot_sdk_bindings::id::signin::parse_sign_in(&chain, message, &expected, now_ms)
    })
}

/// Signs a sign-in message of version 2 for the held key. Every check of [`sign_in_check`] runs
/// again inside this call, so a page cannot skip the check step. Returns JSON as [`message_sign`].
pub fn sign_in_sign(
    link: u32,
    key: u32,
    message: &str,
    origin: &str,
    now_ms: f64,
) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let chain = checked_chain(held)?;
        let signer = state.keys.items.get(&key).ok_or_else(released)?;
        let signed = signer.key.sign_sign_in(&chain, message, origin, now_ms)?;
        signature_answer(&signed, &signer.address)
    })
}

// ---- transactions: draft, preview, sign, submission ----------------------------------------------

/// The chain of a link on which a transaction is built: checked against the relay, and pinned by
/// the profile (its chain id and genesis hash, which the preview names).
fn pinned_chain(held: &HeldLink) -> Result<(IdChainHandle, u64, [u8; 32])> {
    let chain = held.chain.clone().ok_or_else(|| {
        BindingError::new(
            "RelayNotChecked",
            "the relay's configuration was not read and checked yet",
        )
    })?;
    let pinned = (
        held.profile.chain().pinned_chain_id()?,
        held.profile.chain().pinned_genesis_hash()?,
    );
    let (Some(chain_id), Some(genesis)) = pinned else {
        return Err(BindingError::new(
            "ChainNotPinned",
            "the network's chain is not pinned: connect to it and confirm its chain first",
        ));
    };
    Ok((chain, chain_id, genesis))
}

/// Holds `pending` with the preview `text` (JSON written from the draft's own bytes, or from the
/// authorization), completed with the chain the profile pins, and answers `{ draft, preview,
/// digest }`.
fn hold_preview(
    state: &mut State,
    link: u32,
    key: u32,
    pending: Pending,
    text: &str,
) -> Result<String> {
    let held = state.links.items.get(&link).ok_or_else(released)?;
    let (chain, chain_id, genesis) = pinned_chain(held)?;
    let mut preview: Map<String, Value> = serde_json::from_str(text)
        .map_err(|_| BindingError::new("BadResponse", "the preview could not be read"))?;
    // The chain the preview names is the profile's pin, held against the relay when the
    // configuration was accepted, never a value the relay gave for this draft.
    let network = held
        .session
        .pin()
        .and_then(|pin| serde_json::from_str::<Value>(&pin).ok())
        .and_then(|pin| pin.get("network").cloned())
        .unwrap_or(Value::Null);
    preview.insert("network".to_owned(), network);
    preview.insert("chainId".to_owned(), json!(chain_id.to_string()));
    preview.insert("genesisHash".to_owned(), json!(hex_encode(&genesis)));
    let preview = Value::Object(preview);
    let text = preview.to_string();
    if state.drafts.items.len() >= MAX_HELD {
        return Err(full("drafts"));
    }
    let digest = preview_digest(&text);
    let number = state.number();
    state.drafts.items.insert(
        number,
        HeldDraft {
            pending,
            key,
            chain,
            preview,
            digest: digest.clone(),
        },
    );
    Ok(json!({ "draft": number, "preview": text, "digest": digest }).to_string())
}

/// What signs for a key handle: the sender's address and the (member, key) pairs. A plain key is
/// its own account's member 0; an account signer ([`account_signer`]) names the account's address
/// and the keys of its members.
struct Signing<'a> {
    address: &'a str,
    signers: Vec<(u8, &'a IdKey)>,
}

impl Signing<'_> {
    /// The key of member 0, which the first transaction of an account carries.
    fn first_key(&self) -> Option<&IdKey> {
        self.signers
            .iter()
            .find_map(|(member, key)| (*member == 0).then_some(*key))
    }
}

fn signing_of<'a>(
    keys: &'a Table<HeldKey>,
    accounts: &'a Table<HeldAccount>,
    handle: u32,
) -> Result<Signing<'a>> {
    if let Some(account) = accounts.items.get(&handle) {
        let signers = account
            .members
            .iter()
            .map(|(member, key)| {
                let held = keys.items.get(key).ok_or_else(released)?;
                Ok((*member, &held.key))
            })
            .collect::<Result<Vec<_>>>()?;
        return Ok(Signing {
            address: &account.address,
            signers,
        });
    }
    let held = keys.items.get(&handle).ok_or_else(released)?;
    Ok(Signing {
        address: &held.address,
        signers: vec![(0, &held.key)],
    })
}

/// The builder's options: the memo, and the members that sign when they are not the account key
/// alone (the fee is worked out for exactly these witness entries).
fn builder_options(memo: Option<&str>, signing: &Signing<'_>) -> String {
    let mut options = Map::new();
    if let Some(memo) = memo {
        options.insert("memo".to_owned(), json!(memo));
    }
    let members: Vec<u8> = signing.signers.iter().map(|(member, _)| *member).collect();
    if members != [0] {
        options.insert("signers".to_owned(), json!(members));
    }
    if options.is_empty() {
        String::new()
    } else {
        Value::Object(options).to_string()
    }
}

/// Makes the signer of an account from the account's record: which of the held keys `keys` (a JSON
/// array of key handles, from `walletUnlock`) sign for it, as the record states (`accountDetails`,
/// decoded, as `details`): the key of its address before it has a record, its account key (after a
/// rotation, another key than the address's), both its keys when it has a second key, a threshold
/// of the members of a multisig account. Returns JSON `{ key, address, members, state,
/// confirmedNonce }` (`confirmedNonce`, a decimal string or `null`, is the record's nonce, which
/// an offer of the account names): `key`
/// is a handle that takes the place of a key handle in every draft, offer and authorization, makes
/// the account's own address the sender (not the address of the key that signs) and signs with
/// every member the account needs, so that no transaction the node would refuse as
/// `witness_members` is built. The keys held are not enough when the record names keys that are
/// not among them: `BuildRefused` (problem `missing-signers`) and nothing is held.
///
/// The record is the confirmed one: after a key operation, ask for the account's details again
/// once it is confirmed and make a new signer. Release the signer (`keyRelease`) when done; the
/// keys it names are not released with it.
pub fn account_signer(link: u32, details: &str, keys: &str) -> Result<String> {
    let handles: Vec<u32> = serde_json::from_str(keys)
        .map_err(|_| BindingError::argument("keys is a JSON array of key handles"))?;
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let (chain, _, _) = pinned_chain(held)?;
        if state.accounts.items.len() >= MAX_HELD {
            return Err(full("account signers"));
        }
        let mut candidates: Vec<(u32, &IdKey)> = Vec::new();
        for handle in &handles {
            // A handle named twice is one key; an account signer is not a key.
            if candidates.iter().any(|(held, _)| held == handle) {
                continue;
            }
            let key = state.keys.items.get(handle).ok_or_else(released)?;
            candidates.push((*handle, &key.key));
        }
        let plan = signer::plan(details, chain.hrp(), &candidates)?;
        let members: Vec<u8> = plan.member_numbers();
        let number = state.number();
        let answer = json!({
            "key": number,
            "address": plan.address,
            "members": members,
            "state": plan.state,
            "confirmedNonce": plan.confirmed_nonce.map(|nonce| nonce.to_string()),
        });
        state.accounts.items.insert(
            number,
            HeldAccount {
                address: plan.address,
                members: plan.members,
                confirmed_nonce: plan.confirmed_nonce,
            },
        );
        Ok(answer.to_string())
    })
}

/// How a draft's builder is set up besides the sender, the nonce and the memo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Milestone {
    /// The builder's own rules (a transfer of ROOT, a burn, a vote).
    Builder,
    /// The rules the milestone of the relay's checked configuration states (a name).
    Relay,
}

/// Builds a transaction of the held key's account with `make` and previews it. `nonce` comes from
/// the signing facts; `memo` is at most 255 bytes. The chain must be pinned by the profile. Returns
/// JSON `{ draft, preview, digest }`: the preview is text, written from the draft's own unsigned
/// bytes, and the digest is what a confirmation of exactly this preview carries.
fn draft_with(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    memo: Option<&str>,
    milestone: Milestone,
    make: impl FnOnce(&Builder, &IdChainHandle) -> Result<Draft>,
) -> Result<String> {
    draft_with_keys(
        link,
        fees,
        key,
        nonce,
        memo,
        milestone,
        |builder, chain, _| make(builder, chain),
    )
}

/// [`draft_with`] for an operation that carries another held key (a second key, a rotation's new
/// key): `make` is also given the held keys, to take that key's proof of possession from.
fn draft_with_keys(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    memo: Option<&str>,
    milestone: Milestone,
    make: impl FnOnce(&Builder, &IdChainHandle, &Table<HeldKey>) -> Result<Draft>,
) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let (chain, _, _) = pinned_chain(held)?;
        let facts = match milestone {
            Milestone::Builder => None,
            Milestone::Relay => Some(held.session.milestone_facts()?),
        };
        let schedule = state.fees.items.get(&fees).ok_or_else(released)?;
        let signing = signing_of(&state.keys, &state.accounts, key)?;
        let hrp = chain.hrp();
        let options = builder_options(memo, &signing);
        let mut builder = Builder::new(&chain, schedule, signing.address, nonce, &options)?;
        if let Some(facts) = facts {
            builder = builder.with_milestone(facts)?;
        }
        let draft = make(&builder, &chain, &state.keys)?;
        let text = draft.preview_for(hrp.as_str(), signing.first_key())?;
        // What the transaction will make, known before it is signed: the id of a new asset, the
        // ids of the locks it opens. A host needs them to name the asset or to claim the locks.
        let created = draft.created_asset();
        let escrows: Value = serde_json::from_str(&draft.escrow_ids()).unwrap_or(Value::Null);
        let answer = hold_preview(
            state,
            link,
            key,
            Pending::Transaction(Box::new(draft)),
            &text,
        )?;
        if created.is_none() && escrows.as_array().is_none_or(Vec::is_empty) {
            return Ok(answer);
        }
        let mut answer: Map<String, Value> = serde_json::from_str(&answer)
            .map_err(|_| BindingError::new("BadResponse", "the draft could not be read"))?;
        if let Some(created) = created {
            answer.insert("createdAsset".to_owned(), json!(created));
        }
        if escrows.as_array().is_some_and(|ids| !ids.is_empty()) {
            answer.insert("escrowIds".to_owned(), escrows);
        }
        Ok(Value::Object(answer).to_string())
    })
}

/// The proof of possession of the held key `new_key` for the slot `role`, as the builders take it.
fn proof_of(builder: &Builder, keys: &Table<HeldKey>, new_key: u32, role: &str) -> Result<String> {
    let held = keys.items.get(&new_key).ok_or_else(released)?;
    builder.prove(role, &held.key)
}

/// Builds the registration of the held key `second_key` as the second key of the held key's
/// account, with its proof of possession made here, and previews it. From the next transaction on,
/// every transaction of the account needs both keys' signatures. See `draft_with`.
pub fn draft_second_key_register(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    second_key: u32,
    memo: Option<&str>,
) -> Result<String> {
    draft_with_keys(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Builder,
        |builder, _, keys| {
            let proven = proof_of(builder, keys, second_key, "second")?;
            builder.second_key_register(&proven)
        },
    )
}

/// Builds the replacement of the `account` key or the `second` key of the held key's account by the
/// held key `new_key`, with its proof of possession made here, and previews it. See `draft_with`.
pub fn draft_key_rotate(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    target: &str,
    new_key: u32,
    memo: Option<&str>,
) -> Result<String> {
    draft_with_keys(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Builder,
        |builder, _, keys| {
            // The role of the proof is the target's: an unknown target is refused by the builder.
            let role = match target {
                "account" | "second" => target,
                _ => {
                    return Err(BindingError::argument(
                        "a rotation target is \"account\" or \"second\"",
                    ));
                }
            };
            let proven = proof_of(builder, keys, new_key, role)?;
            builder.key_rotate(target, &proven)
        },
    )
}

/// Builds the conversion of the held key's account to `threshold` of `members` (JSON: an array of
/// public keys in hexadecimal text, 2 to 5, in the member numbering) and previews it. See
/// `draft_with`.
pub fn draft_multisig_register(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    threshold: u8,
    members: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Builder,
        |builder, _| builder.multisig_register(threshold, members),
    )
}

/// A builder of the held key's account under the milestone of the link's checked configuration,
/// for the checks a wallet makes before it builds anything: they read the network's rules, not
/// the key.
fn check_with(
    link: u32,
    fees: u32,
    key: u32,
    check: impl FnOnce(&Builder) -> Result<()>,
) -> Result<()> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let (chain, _, _) = pinned_chain(held)?;
        let facts = held.session.milestone_facts()?;
        let schedule = state.fees.items.get(&fees).ok_or_else(released)?;
        let signing = signing_of(&state.keys, &state.accounts, key)?;
        let builder =
            Builder::new(&chain, schedule, signing.address, "2", "")?.with_milestone(facts)?;
        check(&builder)
    })
}

/// Whether every entry of `entries` (JSON, as for `draft_time_lock_transfer`) is at least the
/// network's minimum for an asset of `decimals` decimals (`BuildRefused` with the problem
/// `time-lock-entry-below-minimum` when not). Nothing is built or held.
pub fn check_time_lock_minimum(
    link: u32,
    fees: u32,
    key: u32,
    decimals: u8,
    entries: &str,
) -> Result<()> {
    check_with(link, fees, key, |builder| {
        builder.check_time_lock_minimum(decimals, entries)
    })
}

/// Whether a burn of `amount` (base units, a decimal string) of `asset` (64 hexadecimal digits; the
/// id of ROOT is 64 zeros) meets the network's minimum, which only a burn of ROOT has
/// (`BuildRefused` with the problem `burn-below-minimum` when not). The floor is the milestone's
/// `burn.minimumAmount` of the link's accepted configuration. Nothing is built or held.
pub fn check_burn_minimum(link: u32, fees: u32, key: u32, asset: &str, amount: &str) -> Result<()> {
    check_with(link, fees, key, |builder| {
        builder.check_burn_minimum(asset, amount)
    })
}

/// Whether a hash lock may expire at `expiry_height` when the next block is at `next_height` (a
/// decimal string; `BuildRefused` with the problem `htlc-expiry-too-soon` when not). Nothing is built
/// or held.
pub fn check_htlc_expiry(
    link: u32,
    fees: u32,
    key: u32,
    next_height: &str,
    expiry_height: u32,
) -> Result<()> {
    check_with(link, fees, key, |builder| {
        builder.check_htlc_expiry(next_height, expiry_height)
    })
}

/// Whether a swap's offer is still open when the next block is at `next_height` (a decimal
/// string; `BuildRefused` with the problem `offer-expired` when not).
pub fn check_offer_expiry(next_height: &str, expiry_height: u32) -> Result<()> {
    Builder::check_offer_expiry(next_height, expiry_height)
}

/// Builds a transfer of ROOT from the held key's account and previews it. `outputs` is JSON `[{
/// address, amount }]` with amounts in base units as decimal strings. See `draft_with`.
pub fn draft_transfer(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    outputs: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Builder,
        |builder, _| builder.transfer(outputs),
    )
}

/// Builds a transfer of the asset `asset` (its id, 64 lower-case hexadecimal digits) from the held
/// key's account and previews it, the asset named in the preview's operation. `outputs` is as for
/// [`draft_transfer`], amounts in the asset's base units; the fee is in ROOT. Another asset than
/// ROOT is built only when the milestone the relay's checked configuration states has the asset
/// release on (`seedbed.assets`). See `draft_with`.
pub fn draft_asset_transfer(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    outputs: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.transfer_asset(asset, outputs),
    )
}

/// Builds a burn of `amount` (base units as a decimal string) of ROOT and previews it. A burn below
/// the network's minimum (`burn.minimumAmount`, from the relay's checked configuration) builds
/// nothing: `BuildRefused`, problem `burn-below-minimum`. See `draft_with`.
pub fn draft_burn(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    amount: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.burn(amount),
    )
}

/// Builds the account's vote and previews it: `entries` is JSON `[{ validator, basisPoints }]`, 20
/// to 53 validators summing to 10,000 basis points; `[]` withdraws the vote. See `draft_with`.
pub fn draft_vote(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    entries: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Builder,
        |builder, _| builder.vote(entries),
    )
}

/// Builds the registration of `name` and previews it, judged by the name lists of the milestone
/// the relay's checked configuration states. See `draft_with`.
pub fn draft_name_register(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    name: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.name_register(name),
    )
}

/// Builds the claim of the name `authorization` (JSON `{ name, holder, claimant, holderNonce,
/// expiry, entries }`, as [`sign_name_authorization`] answers it on the holder's side) gives the
/// held key's account, and previews it. The claim is the account's first transaction (nonce 1).
/// `holder_nonce_now` (the holder's confirmed nonce) and `next_height` (the tip's height plus 1)
/// are decimal strings from the relay's answers: a stale or expired authorization is refused
/// here. See `draft_with`.
pub fn draft_name_claim(
    link: u32,
    fees: u32,
    key: u32,
    authorization: &str,
    holder_nonce_now: &str,
    next_height: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        "1",
        memo,
        Milestone::Relay,
        |builder, chain| {
            let authorization = Authorization::from_json(chain, authorization)?;
            builder.name_claim(&authorization, holder_nonce_now, next_height)
        },
    )
}

/// Builds and previews a native asset (`spec` is JSON `{ name, symbol, decimals, supply, metadata?, distribution? }`); the answer also holds `createdAsset`, the id the asset will have. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_asset_create(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    spec: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.asset_create(spec),
    )
}

/// Builds and previews the pointer to the hosted document of `asset` (`metadata` is JSON `{ uri, contentHash }`, or `null` to remove it). Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_asset_metadata_update(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    metadata: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.asset_metadata_update(asset, metadata),
    )
}

/// Builds and previews the offer of the authority of `asset` to `holder` (address text). Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_authority_propose(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    holder: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.authority_propose(asset, holder),
    )
}

/// Builds and previews the acceptance of the authority of `asset` that was proposed to the held key's account. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_authority_accept(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.authority_accept(asset),
    )
}

/// Builds and previews the withdrawal of the pending proposal of the authority of `asset`. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_authority_cancel(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.authority_cancel(asset),
    )
}

/// Builds and previews the renouncement of the authority of `asset`, for good. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_authority_renounce(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.authority_renounce(asset),
    )
}

/// Builds and previews a burn of `amount` base units of `asset`. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_burn_asset(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    amount: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.burn_asset(asset, amount),
    )
}

/// Builds and previews the exit of `amount` base units of `asset` from this chain; the memo names the destination and is required. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_asset_exit(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    amount: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.asset_exit(asset, amount),
    )
}

/// Builds and previews a time-locked transfer of `asset` (`entries` is JSON `[{ address, amount, unlockSlot }]`); the answer also holds `escrowIds`, the id of each entry's lock. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_time_lock_transfer(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    entries: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.time_lock_transfer(asset, entries),
    )
}

/// Builds and previews the claim of time-locked entries of `asset` (`ids` is JSON `[lock id]`). Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_time_lock_claim(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    ids: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.time_lock_claim(asset, ids),
    )
}

/// Builds and previews a hash time-locked transfer of `amount` of `asset` to `recipient`; the answer also holds `escrowIds`, the one id of the lock. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
#[allow(clippy::too_many_arguments)]
pub fn draft_htlc_lock(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    recipient: &str,
    amount: &str,
    hash_lock: &str,
    expiry_height: u32,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.htlc_lock(asset, recipient, amount, hash_lock, expiry_height),
    )
}

/// Builds and previews the claim of the hash lock `lock_id` with `secret` (the claim makes the secret public). Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
#[allow(clippy::too_many_arguments)]
pub fn draft_htlc_claim(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    lock_id: &str,
    secret: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.htlc_claim(asset, lock_id, secret),
    )
}

/// Builds and previews the refund of the hash lock `lock_id` to its sender, once its expiry is final. Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_htlc_refund(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    lock_id: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, _| builder.htlc_refund(asset, lock_id),
    )
}

/// Builds and previews the swap that takes the maker's offer file `offer_file` (the offer's signatures are checked against the maker's key it carries, or left to the node). Built only where the milestone the relay's checked configuration
/// states has the operation's switch on. See `draft_with`.
pub fn draft_swap(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    offer_file: &str,
    memo: Option<&str>,
) -> Result<String> {
    draft_with(
        link,
        fees,
        key,
        nonce,
        memo,
        Milestone::Relay,
        |builder, chain| builder.swap(&SignedOffer::from_file(chain, offer_file)?),
    )
}

/// Prepares the offer of the held key's account as maker: `terms` is JSON `{ give: { asset, amount
/// }, want: { asset, amount }, expiryHeight, makerNonce }` (the maker is the held key's account),
/// and previews it. Nothing is signed until [`sign_offer`] gets the preview's digest. The offer
/// holds only while the maker's nonce is `makerNonce`: any transaction of the maker that confirms
/// cancels it. `makerNonce` is the maker's **confirmed** nonce (`nonce` of `accountDetails`,
/// `confirmedNonce` of `signingFacts`), not the nonce of its next transaction, which is one more
/// and which the node refuses at the swap (`offer_nonce_mismatch`). Leave it out when `key` is a
/// signer made by [`account_signer`]: the offer then names the confirmed nonce of the record the
/// signer was made from. A plain key handle knows no nonce, so there it is required. Returns JSON
/// `{ draft, preview, digest }`.
pub fn draft_offer(link: u32, key: u32, terms: &str) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let (chain, _, _) = pinned_chain(held)?;
        let signing = signing_of(&state.keys, &state.accounts, key)?;
        let mut object: Map<String, Value> = serde_json::from_str(terms)
            .map_err(|error| BindingError::argument(format!("the offer is not JSON: {error}")))?;
        if object.contains_key("maker") {
            return Err(BindingError::argument(
                "the maker of an offer is the held key's account: leave it out",
            ));
        }
        if !object.contains_key("makerNonce") {
            let nonce = state
                .accounts
                .items
                .get(&key)
                .and_then(|account| account.confirmed_nonce)
                .ok_or_else(|| BindingError::argument(MAKER_NONCE_REQUIRED))?;
            object.insert("makerNonce".to_owned(), json!(nonce.to_string()));
        }
        // The same refusal as the direct expiry arguments: a height that is not a whole number
        // from 0 to 4294967295 names its field and its limit.
        if let Some(height) = object.get("expiryHeight")
            && !height
                .as_u64()
                .is_some_and(|height| height <= u64::from(u32::MAX))
        {
            return Err(out_of_range("expiryHeight", u32::MAX));
        }
        object.insert("maker".to_owned(), json!(signing.address));
        let offer = Offer::new(&chain, &Value::Object(object).to_string())?;
        let text = offer.preview();
        hold_preview(state, link, key, Pending::Offer(Box::new(offer)), &text)
    })
}

/// Why an offer without `makerNonce` is refused where no confirmed nonce is known.
const MAKER_NONCE_REQUIRED: &str = "makerNonce is missing: it is the maker's confirmed nonce (the nonce of accountDetails, not the next one), which only a signer made by accountSigner from the account's details can supply";

/// The members an offer's preview is written with, which must still hold when it is signed.
const OFFER_SHARED: [&str; 7] = [
    "kind",
    "id",
    "maker",
    "give",
    "want",
    "expiryHeight",
    "makerNonce",
];

/// Signs the offer whose preview the maker confirmed (by its digest) with the held key as member
/// 0. A different digest is `PreviewMismatch` and nothing is signed. The draft is spent. Returns
/// the offer file the taker's wallet takes. A first transaction of the maker's account is not yet
/// made, so an offer of an account that has never sent carries its key.
pub fn sign_offer(draft: u32, digest: &str, carry_key: bool) -> Result<String> {
    with(|state| {
        let held = state.drafts.items.get(&draft).ok_or_else(released)?;
        if held.digest != digest {
            return Err(BindingError::new(
                "PreviewMismatch",
                "the confirmation is not of the preview of this draft: nothing was signed",
            ));
        }
        let Pending::Offer(offer) = &held.pending else {
            return Err(BindingError::argument(
                "this draft is not an offer: transactions are signed by sign",
            ));
        };
        let again: Value = serde_json::from_str(&offer.preview())
            .map_err(|_| BindingError::new("BadResponse", "the preview could not be read"))?;
        if OFFER_SHARED
            .iter()
            .any(|member| again.get(member) != held.preview.get(member))
        {
            return Err(BindingError::new(
                "PreviewMismatch",
                "the offer is not the one that was shown: nothing was signed",
            ));
        }
        let signing = signing_of(&state.keys, &state.accounts, held.key)?;
        let signed = offer.sign(&signing.signers, carry_key)?;
        let file = signed.to_file();
        state.drafts.items.remove(&draft);
        Ok(file)
    })
}

/// What a received offer file says, in JSON `{ id, maker, give, want, expiryHeight, makerNonce,
/// signers, carriedKey }`, read for the link's checked chain. The file's signatures are not
/// checked here: the swap's own preview is what a taker confirms.
pub fn offer_read(link: u32, offer_file: &str) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let (chain, _, _) = pinned_chain(held)?;
        Ok(SignedOffer::from_file(&chain, offer_file)?.summary())
    })
}

/// A new random secret for a hash lock, 64 hexadecimal digits. The caller keeps it in the
/// wallet's sealed storage until the claim and shows it to nobody before.
pub fn htlc_secret_new() -> Result<String> {
    offer::new_secret()
}

/// The hash lock of `secret` (64 hexadecimal digits): 64 hexadecimal digits.
pub fn htlc_hash_lock(secret: &str) -> Result<String> {
    offer::hash_lock(secret)
}

/// Prepares the held key's account's permission for `claimant` (address text) to claim its name
/// `name`, bound to the account's confirmed nonce `holder_nonce` (a decimal string from the
/// relay's `accountDetails`) and void from the height `expiry`, and previews it. Nothing is
/// signed until [`sign_name_authorization`] gets the preview's digest. Returns JSON `{ draft,
/// preview, digest }`.
pub fn draft_name_authorization(
    link: u32,
    key: u32,
    name: &str,
    claimant: &str,
    holder_nonce: &str,
    expiry: u32,
) -> Result<String> {
    with(|state| {
        let held = state.links.items.get(&link).ok_or_else(released)?;
        let (chain, _, _) = pinned_chain(held)?;
        let signing = signing_of(&state.keys, &state.accounts, key)?;
        let authorization = Authorization::new(
            &chain,
            name,
            signing.address,
            claimant,
            holder_nonce,
            expiry,
        )?;
        let text = authorization.preview(&chain);
        hold_preview(
            state,
            link,
            key,
            Pending::Authorization(Box::new(authorization)),
            &text,
        )
    })
}

/// The members a name authorization's preview is written with, which must still hold when it is
/// signed.
const AUTHORIZATION_SHARED: [&str; 6] = [
    "kind",
    "name",
    "holder",
    "claimant",
    "holderNonce",
    "expiry",
];

/// Signs the name authorization whose preview the holder confirmed (by its digest) with the held
/// key as member 0. A different digest is `PreviewMismatch` and nothing is signed. The draft is
/// spent. Returns the authorization the claimant's wallet takes, JSON `{ name, holder, claimant,
/// holderNonce, expiry, entries }`: its signature is meant for the claimant, like a message
/// signature for a website.
pub fn sign_name_authorization(draft: u32, digest: &str) -> Result<String> {
    with(|state| {
        let held = state.drafts.items.get(&draft).ok_or_else(released)?;
        if held.digest != digest {
            return Err(BindingError::new(
                "PreviewMismatch",
                "the confirmation is not of the preview of this draft: nothing was signed",
            ));
        }
        let Pending::Authorization(authorization) = &held.pending else {
            return Err(BindingError::argument(
                "this draft is not a name authorization: a transaction is signed by sign",
            ));
        };
        // The preview is written again from the authorization and must still be the one shown.
        let again: Value = serde_json::from_str(&authorization.preview(&held.chain))
            .map_err(|_| BindingError::new("BadResponse", "the preview could not be read"))?;
        if AUTHORIZATION_SHARED
            .iter()
            .any(|member| again.get(member) != held.preview.get(member))
        {
            return Err(BindingError::new(
                "PreviewMismatch",
                "the authorization is not the one that was shown: nothing was signed",
            ));
        }
        let signing = signing_of(&state.keys, &state.accounts, held.key)?;
        let signed = authorization.sign(&signing.signers)?;
        let answer = signed.to_json(&held.chain);
        state.drafts.items.remove(&draft);
        Ok(answer)
    })
}

/// Signs the draft after the holder confirmed its preview: `digest` is the digest the draft's
/// preview came with. A different digest is `PreviewMismatch` and nothing is signed; so is a
/// signed transaction that does not read back as what was shown. The draft is spent. Returns
/// JSON `{ signed, id, summary }`, with no signature in it.
pub fn sign(draft: u32, digest: &str) -> Result<String> {
    with(|state| {
        let held = state.drafts.items.get(&draft).ok_or_else(released)?;
        if held.digest != digest {
            return Err(BindingError::new(
                "PreviewMismatch",
                "the confirmation is not of the preview of this draft: nothing was signed",
            ));
        }
        let Pending::Transaction(transaction) = &held.pending else {
            return Err(BindingError::argument(
                "this draft is not a transaction: a name authorization is signed by signNameAuthorization, an offer by signOffer",
            ));
        };
        // A full table is refused before anything is signed, and the draft stays held, so the
        // holder can release a signed transaction and confirm the same preview again.
        if state.signed.items.len() >= MAX_HELD {
            return Err(full("signed transactions"));
        }
        let signing = signing_of(&state.keys, &state.accounts, held.key)?;
        let (signed, read) =
            sign_checked(transaction, &signing.signers, &held.chain, &held.preview)?;
        state.drafts.items.remove(&draft);
        let id = signed.id();
        let number = state.number();
        state.signed.items.insert(
            number,
            HeldSigned {
                signed,
                asked: Vec::new(),
                unsettled: false,
                id: id.clone(),
            },
        );
        Ok(json!({ "signed": number, "id": id, "summary": read }).to_string())
    })
}

/// Drops a held draft.
pub fn draft_release(draft: u32) -> Result<()> {
    with(|state| {
        state.drafts.items.remove(&draft);
        Ok(())
    })
}

/// The request that submits a signed transaction to the link's relay, held as a call. The signed
/// bytes are in the request and nowhere else; the host sends it and gives the answer back to
/// [`submit_outcome`].
pub fn submit_request(link: u32, signed: u32) -> Result<String> {
    with(|state| {
        let held = state.signed.items.get(&signed).ok_or_else(released)?;
        let args = json!({ "transactions": [held.signed.to_hex()] }).to_string();
        let call = state
            .links
            .items
            .get(&link)
            .ok_or_else(released)?
            .session
            .prepare("submit", &args)?;
        let (number, answer) = hold_call_number(state, call)?;
        if let Some(held) = state.signed.items.get_mut(&signed) {
            held.asked.push(number);
        }
        state.submit_calls.insert(number, signed);
        Ok(answer)
    })
}

/// Reads the relay's answer to a submission of the signed transaction `signed`: JSON `{ id,
/// broadcast }` when the node admitted it or already has it (`already_in_pool` or
/// `already_confirmed` naming this transaction, with `broadcast: false`; the signed transaction is
/// spent). Any outcome where the relay may have received the transaction carries
/// `maybeSent: true` in `details` and keeps the handle: `NoVerdict` for a node error with HTTP
/// status 500 or above (except `node_syncing` and `not_supported`, which the node returns before
/// reading the transaction), for an answer with no verdict for this transaction (including
/// `already_in_pool` or `already_confirmed` without its id), and for any refusal or retry error
/// after an earlier send without a verdict; `BadResponse` when the relay's answer could not be
/// read; `KeyReleased` when a lock or release dropped the handle while the relay answered. A
/// refusal with no earlier send without a verdict is `NotSent` with the node's stable refusal
/// code (the signed transaction is kept, to be sent again: a node admits a transaction once, so it
/// is never applied twice).
pub fn submit_outcome(
    signed: u32,
    call: u32,
    status: u16,
    headers: &str,
    body: &[u8],
) -> Result<String> {
    with(|state| {
        // The request may have been sent before a lock, release, or earlier outcome dropped the
        // signed transaction or call.
        if !state.signed.items.contains_key(&signed) || !state.calls.items.contains_key(&call) {
            return Err(released_while_answering());
        }
        if state.submit_calls.get(&call) != Some(&signed) {
            return Err(BindingError::argument(
                "this call is not a submission of this signed transaction",
            ));
        }
        let decoded = state
            .calls
            .items
            .get(&call)
            .ok_or_else(released_while_answering)?
            .decode(status, headers, body);
        let answer = match decoded {
            Ok(answer) => answer,
            // A server error is no verdict: a relay that waited too long for its own node answers
            // `unavailable` while the transaction is still queued there. `node_syncing` (4000)
            // and `not_supported` (5003) are returned before the transaction is read.
            Err(error)
                if error.code() == "Node"
                    && status >= 500
                    && !matches!(
                        error.details().get("code").and_then(Value::as_u64),
                        Some(4000 | 5003)
                    ) =>
            {
                if let Some(held) = state.signed.items.get_mut(&signed) {
                    held.unsettled = true;
                }
                return Err(BindingError::with_details(
                    "NoVerdict",
                    "the relay did not finish: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
                    maybe_sent(error.details()),
                ));
            }
            Err(error) if error.code() == "BadResponse" => {
                if let Some(held) = state.signed.items.get_mut(&signed) {
                    held.unsettled = true;
                }
                return Err(BindingError::with_details(
                    "BadResponse",
                    "the relay's answer could not be read: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
                    maybe_sent(error.details()),
                ));
            }
            Err(error) => {
                if matches!(error.code(), "Node" | "RateLimited") {
                    let open = state.signed.items.get_mut(&signed).is_some_and(|held| {
                        held.asked.retain(|asked| *asked != call);
                        held.unsettled || !held.asked.is_empty()
                    });
                    if open {
                        return Err(BindingError::with_details(
                            "NoVerdict",
                            "the relay did not take the retry, but an earlier send of the transaction got no answer: it may have been received, so look at the activity before sending again",
                            maybe_sent(error.details()),
                        ));
                    }
                }
                return Err(error);
            }
        };
        let Ok(answer) = serde_json::from_str::<SubmitAnswer>(&answer) else {
            if let Some(held) = state.signed.items.get_mut(&signed) {
                held.unsettled = true;
            }
            return Err(BindingError::with_details(
                "BadResponse",
                "the relay's answer could not be read: it may have received the transaction; send the same signed transaction again, it cannot be applied twice",
                maybe_sent(&Value::Null),
            ));
        };
        let id = state
            .signed
            .items
            .get(&signed)
            .ok_or_else(released_while_answering)?
            .id
            .clone();
        let ours = |list: &[iceroot_sdk::api::v2::TransactionIdentifier]| {
            list.iter().any(|entry| entry.hash.to_hex() == id)
        };
        if !ours(&answer.accepted) {
            // A verdict is the node's word about THIS transaction: an `excess` entry with its id or
            // the refusal of its position (it is the only one sent, so index 0, and when the
            // entry names an id, this one's). An answer with neither says nothing about it, so
            // the outcome stays unknown.
            let theirs =
                |entry: &iceroot_sdk::api::v2::TransactionIdentifier| entry.hash.to_hex() == id;
            let excess = answer
                .excess
                .iter()
                .find(|entry| theirs(&entry.transaction_identifier))
                .and_then(|entry| serde_json::to_value(entry.reason).ok())
                .and_then(|value| value.as_str().map(str::to_owned));
            let invalid = answer.invalid.iter().find(|entry| {
                entry.index == 0 && entry.transaction_identifier.as_ref().is_none_or(&theirs)
            });
            // A transaction the relay already has (waiting in its pool or confirmed in the chain)
            // is never "not sent": if the refusal names this very transaction it counts as sent
            // (not broadcast by this call) and spends the handle; if it omits the id, the outcome
            // stays unknown.
            if excess.is_none()
                && let Some(entry) = invalid
                && matches!(
                    entry.refusal(),
                    Refusal::AlreadyInPool | Refusal::AlreadyConfirmed
                )
            {
                if entry.transaction_identifier.as_ref().is_some_and(&theirs) {
                    state.signed.items.remove(&signed);
                    return Ok(json!({ "id": id, "broadcast": false }).to_string());
                }
                if let Some(held) = state.signed.items.get_mut(&signed) {
                    held.unsettled = true;
                }
                return Err(BindingError::with_details(
                    "NoVerdict",
                    "the relay's answer did not say what became of the transaction: it may have been received, so look at the activity before sending again",
                    maybe_sent(&Value::Null),
                ));
            }
            let refusal = invalid.map(|entry| entry.refusal().code().to_owned());
            let Some(reason) = excess.clone().or_else(|| refusal.clone()) else {
                if let Some(held) = state.signed.items.get_mut(&signed) {
                    held.unsettled = true;
                }
                return Err(BindingError::with_details(
                    "NoVerdict",
                    "the relay's answer did not say what became of the transaction: it may have been received, so look at the activity before sending again",
                    maybe_sent(&Value::Null),
                ));
            };
            let details = match refusal {
                Some(refusal) if excess.is_none() => {
                    json!({ "reason": reason, "refusal": refusal })
                }
                _ => json!({ "reason": reason }),
            };
            // A refusal settles this call only: an earlier unanswered call or unsettled outcome
            // means the transaction may already have been received. A call that is still
            // unanswered stays in `asked`, so once it is refused too, nothing is open any more.
            let open = state.signed.items.get_mut(&signed).is_some_and(|held| {
                held.asked.retain(|asked| *asked != call);
                held.unsettled || !held.asked.is_empty()
            });
            if open {
                return Err(BindingError::with_details(
                    "NoVerdict",
                    "the relay refuses the transaction now, but an earlier send of it got no answer: it may have been received, so look at the activity before sending again",
                    maybe_sent(&details),
                ));
            }
            return Err(BindingError::with_details(
                "NotSent",
                "the relay did not take the transaction: it was not sent",
                details,
            ));
        }
        let broadcast = ours(&answer.broadcast);
        state.signed.items.remove(&signed);
        Ok(json!({ "id": id, "broadcast": broadcast }).to_string())
    })
}

/// Drops a held signed transaction.
pub fn signed_release(signed: u32) -> Result<()> {
    with(|state| {
        state.signed.items.remove(&signed);
        Ok(())
    })
}
