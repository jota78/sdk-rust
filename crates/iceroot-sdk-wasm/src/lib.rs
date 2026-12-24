//! The IceRoot SDK's WebAssembly module for the browser wallet.
//!
//! A recovery phrase, a keystore password and an ML-DSA-65 key exist only inside this module,
//! behind numbers (handles) the page holds. The module has no network code: a relay call is a
//! request the host performs and an answer the host gives back. The exports below are the whole
//! surface, an exact allow-list ([`EXPORTS`], checked against the built module by the tests); the
//! module does not export a generic "call any operation", the Go module's ABI, or the classical
//! formats. The logic is in [`ops`] as plain Rust.
//!
//! Secrets in: a phrase or password is a `Uint8Array` of UTF-8 that the call overwrites with
//! zeros whatever the outcome (the argument is copied in and the zeros are copied back out), so
//! the host holds no copy afterwards. Secrets out: only [`phraseWords`](phrase_words) and
//! [`walletReveal`](wallet_reveal) return words, as a new `Uint8Array` the host overwrites after
//! use, and the module's own copy is wiped. After every call that handled a key the host calls
//! `wipeStack`.
//!
//! Errors are JavaScript `Error`s whose `name` is the SDK's stable code (`WrongPasswordOrCorrupt`,
//! `InvalidPassword`, `ParamsOutOfRange`, `PreviewMismatch`, `WrongChain`, `WrongToken`,
//! `NotSent`, ...) and whose `details` object carries the fields; no message holds a secret.

use js_sys::Uint8Array;
use wasm_bindgen::prelude::*;
use zeroize::Zeroize;

pub mod ops;

/// The functions the built module exports: the allow-list the guard tests compare with the
/// module's own export section (`exports.txt` adds the toolchain's own names).
pub const EXPORTS: [&str; 74] = [
    "phraseNew",
    "phraseWords",
    "phraseVerify",
    "phraseDiscard",
    "phraseCheck",
    "walletSeal",
    "walletSealTyped",
    "walletUnlock",
    "walletReveal",
    "walletChangePassword",
    "walletExport",
    "walletRestore",
    "keyInfo",
    "keyRelease",
    "accountSigner",
    "lock",
    "wipeStack",
    "amountParse",
    "amountFormat",
    "linkNetworkList",
    "linkNew",
    "linkConfiguration",
    "linkAccept",
    "linkPin",
    "linkPrepare",
    "linkRelease",
    "callDecode",
    "callRelease",
    "feesNew",
    "feesRelease",
    "signingFacts",
    "draftTransfer",
    "draftAssetTransfer",
    "draftBurn",
    "draftVote",
    "draftNameRegister",
    "draftNameClaim",
    "draftNameAuthorization",
    "draftAssetCreate",
    "draftAssetMetadataUpdate",
    "draftAuthorityPropose",
    "draftAuthorityAccept",
    "draftAuthorityCancel",
    "draftAuthorityRenounce",
    "draftBurnAsset",
    "draftAssetExit",
    "draftTimeLockTransfer",
    "draftTimeLockClaim",
    "draftHtlcLock",
    "draftHtlcClaim",
    "draftHtlcRefund",
    "draftSwap",
    "draftSecondKeyRegister",
    "draftKeyRotate",
    "draftMultisigRegister",
    "draftOffer",
    "signOffer",
    "offerRead",
    "checkTimeLockMinimum",
    "checkHtlcExpiry",
    "checkOfferExpiry",
    "checkBurnMinimum",
    "htlcSecretNew",
    "htlcHashLock",
    "signNameAuthorization",
    "sign",
    "draftRelease",
    "submitRequest",
    "submitOutcome",
    "signedRelease",
    "messageSign",
    "signInCheck",
    "signInSign",
    "walletAbi",
];

/// A whole number of a parameter that JavaScript hands over as a number or as a decimal string
/// (`field` names it in the refusal). Not wasm-bindgen's own integer conversion, which wraps a
/// number that does not fit (`4294967296` becomes `0`, `-1` becomes `4294967295`) and reads text
/// as `0`: a value out of range, fractional, not a number or not a whole decimal text is refused
/// (`InvalidArgument`, details `{ problem: "out-of-range", field, max }`).
fn whole_number(value: &JsValue, field: &str, max: u32) -> Result<u32, JsValue> {
    if let Some(number) = value.as_f64() {
        return Ok(ops::whole_number(number, field, max)?);
    }
    if let Some(text) = value.as_string() {
        return Ok(ops::whole_number_text(&text, field, max)?);
    }
    Err(iceroot_sdk_bindings::BindingError::argument(format!(
        "{field} must be a whole number from 0 to {max}, as a number or a decimal string"
    ))
    .into())
}

/// Passes on a value that was read before a call that takes a password. When the value is refused the
/// call is not made, so the password is overwritten here, as the call would have done.
fn or_wipe<T>(read: Result<T, JsValue>, password: &mut [u8]) -> Result<T, JsValue> {
    if read.is_err() {
        password.zeroize();
    }
    read
}

/// A secret's bytes as a new `Uint8Array`, with the module's own copy wiped.
fn secret_out(mut bytes: zeroize::Zeroizing<Vec<u8>>) -> Uint8Array {
    let out = Uint8Array::from(bytes.as_slice());
    bytes.zeroize();
    out
}

/// The version of the surface (changes only with the export list or a shape). Version 2 added
/// the burn, the vote, the name registration, the name claim and the name authorization; version 3
/// the operations of the asset group (assets, authority, exit, time locks, hash locks, swaps and
/// their offers); version 4 the key operations (a second key, a key rotation, a multisig
/// registration); version 5 the pre-submit checks (`checkTimeLockMinimum`, `checkHtlcExpiry`,
/// `checkOfferExpiry`); version 6 `accountSigner` (the sender and the signing keys of an account
/// whose account key was rotated, that has a second key or that is a multisig account) and the
/// reads of the asset group's locks, assets and exits through `linkPrepare`; version 7 the check
/// of a burn's minimum (`checkBurnMinimum`), a whole-number rule for the expiry heights and the
/// decimals the checks take (a number out of range is refused, not wrapped), and `draftBurn`
/// refusing a burn below the network's minimum; version 8 `linkRelease` and `feesRelease` to drop
/// held links and fee schedules without locking, `networkOptions` through `linkPrepare` to
/// negotiate sealed-history reads (`history_version`), and `submitOutcome` treating
/// `already_in_pool` and `already_confirmed` naming the transaction as sent (`broadcast: false`,
/// spending the handle) and omitting the id as `NoVerdict`. `submitOutcome` answers `NoVerdict`
/// with `maybeSent: true` for a node error with HTTP status 500 or above (except `node_syncing`
/// and `not_supported`), for an answer without a verdict for this transaction, and for a refusal
/// or retry error after an earlier send without a verdict; `BadResponse` with `maybeSent: true`
/// for an unreadable answer; and `KeyReleased` with `maybeSent: true` when a lock or release
/// dropped the handle while the relay answered. No version has a
/// validator operation: the browser wallet does not register,
/// update, resign or revoke a validator, nor declare its reward sharing; those are for the SDKs
/// and the desktop wallet.
#[wasm_bindgen(js_name = walletAbi)]
pub fn wallet_abi() -> u32 {
    8
}

/// A new 24-word phrase held in the module: its handle.
#[wasm_bindgen(js_name = phraseNew)]
pub fn phrase_new() -> Result<u32, JsValue> {
    Ok(ops::phrase_new()?)
}

/// The words of a held phrase, once, as UTF-8 bytes to write down and overwrite.
#[wasm_bindgen(js_name = phraseWords)]
pub fn phrase_words(phrase: u32) -> Result<Uint8Array, JsValue> {
    Ok(secret_out(ops::phrase_words(phrase)?))
}

/// Whether the retyped words are the held phrase's (the bytes are overwritten).
#[wasm_bindgen(js_name = phraseVerify)]
pub fn phrase_verify(phrase: u32, typed: &mut [u8]) -> Result<bool, JsValue> {
    Ok(ops::phrase_verify(phrase, typed)?)
}

/// Drops a held phrase.
#[wasm_bindgen(js_name = phraseDiscard)]
pub fn phrase_discard(phrase: u32) -> Result<(), JsValue> {
    Ok(ops::phrase_discard(phrase)?)
}

/// What is wrong with typed words, without repeating any (the bytes are overwritten): JSON.
#[wasm_bindgen(js_name = phraseCheck)]
pub fn phrase_check(typed: &mut [u8]) -> Result<String, JsValue> {
    Ok(ops::phrase_check(typed)?)
}

/// Seals a held phrase under a password (overwritten): JSON `{ address, publicKey, keystore }`.
#[wasm_bindgen(js_name = walletSeal)]
pub fn wallet_seal(profile: &str, phrase: u32, password: &mut [u8]) -> Result<String, JsValue> {
    Ok(ops::wallet_seal(profile, phrase, password)?)
}

/// Seals a typed phrase under a password (both overwritten): JSON as [`walletSeal`](wallet_seal).
#[wasm_bindgen(js_name = walletSealTyped)]
pub fn wallet_seal_typed(
    profile: &str,
    phrase: &mut [u8],
    password: &mut [u8],
) -> Result<String, JsValue> {
    Ok(ops::wallet_seal_typed(profile, phrase, password)?)
}

/// Opens a keystore and holds the keys of its first `count` accounts: JSON `[{ key, address,
/// publicKey }]`.
#[wasm_bindgen(js_name = walletUnlock)]
pub fn wallet_unlock(
    profile: &str,
    keystore: &str,
    password: &mut [u8],
    count: JsValue,
) -> Result<String, JsValue> {
    let count = or_wipe(whole_number(&count, "count", u32::MAX), password)?;
    Ok(ops::wallet_unlock(profile, keystore, password, count)?)
}

/// The words of a keystore's phrase, behind its password and the address of the account at
/// `index`, as UTF-8 bytes to show and overwrite.
#[wasm_bindgen(js_name = walletReveal)]
pub fn wallet_reveal(
    profile: &str,
    keystore: &str,
    password: &mut [u8],
    index: JsValue,
    expected: &str,
) -> Result<Uint8Array, JsValue> {
    let index = or_wipe(whole_number(&index, "index", u32::MAX), password)?;
    Ok(secret_out(ops::wallet_reveal(
        profile, keystore, password, index, expected,
    )?))
}

/// The keystore under a new password: JSON `{ address, publicKey, keystore }`.
#[wasm_bindgen(js_name = walletChangePassword)]
pub fn wallet_change_password(
    profile: &str,
    keystore: &str,
    old_password: &mut [u8],
    new_password: &mut [u8],
) -> Result<String, JsValue> {
    Ok(ops::wallet_change_password(
        profile,
        keystore,
        old_password,
        new_password,
    )?)
}

/// The keystore for another wallet, at the web preset.
#[wasm_bindgen(js_name = walletExport)]
pub fn wallet_export(keystore: &str, password: &mut [u8]) -> Result<String, JsValue> {
    Ok(ops::wallet_export(keystore, password)?)
}

/// Restores a wallet from a keystore: JSON `{ address, publicKey, keystore, moved }`.
#[wasm_bindgen(js_name = walletRestore)]
pub fn wallet_restore(
    profile: &str,
    keystore: &str,
    password: &mut [u8],
) -> Result<String, JsValue> {
    Ok(ops::wallet_restore(profile, keystore, password)?)
}

/// The address and public key of a held key: JSON.
#[wasm_bindgen(js_name = keyInfo)]
pub fn key_info(key: u32) -> Result<String, JsValue> {
    Ok(ops::key_info(key)?)
}

/// The signer of an account from its record (`accountDetails`, decoded) and the held keys (a JSON
/// array of key handles): a handle that stands for the account in every draft, offer and
/// authorization, with the account's own address as sender and every key the account needs.
/// JSON `{ key, address, members, state, confirmedNonce }` (`confirmedNonce`: the record's nonce, a
/// decimal string or `null`); `BuildRefused` (problem `missing-signers`) when the keys
/// held are not enough.
#[wasm_bindgen(js_name = accountSigner)]
pub fn account_signer(link: u32, details: &str, keys: &str) -> Result<String, JsValue> {
    Ok(ops::account_signer(link, details, keys)?)
}

/// Releases a held key, or an account signer.
#[wasm_bindgen(js_name = keyRelease)]
pub fn key_release(key: u32) -> Result<(), JsValue> {
    Ok(ops::key_release(key)?)
}

/// Wipes and forgets everything held.
#[wasm_bindgen]
pub fn lock() -> Result<(), JsValue> {
    Ok(ops::lock()?)
}

/// Overwrites 64 KiB of the stack below the caller: call after every call that handled a key.
#[wasm_bindgen(js_name = wipeStack)]
pub fn wipe_stack() {
    ops::wipe_stack();
}

/// A ROOT amount text as JSON `{ baseUnits, display }`.
#[wasm_bindgen(js_name = amountParse)]
pub fn amount_parse(text: &str) -> Result<String, JsValue> {
    Ok(ops::amount_parse(text)?)
}

/// The ROOT text of a base-unit amount.
#[wasm_bindgen(js_name = amountFormat)]
pub fn amount_format(base_units: &str) -> Result<String, JsValue> {
    Ok(ops::amount_format(base_units)?)
}

/// The request that asks a relay which network it serves: JSON `{ call, request }`.
#[wasm_bindgen(js_name = linkNetworkList)]
pub fn link_network_list() -> Result<String, JsValue> {
    Ok(ops::link_network_list()?)
}

/// A link for a profile to a relay of a network: its handle.
#[wasm_bindgen(js_name = linkNew)]
pub fn link_new(profile: &str, network: &str) -> Result<u32, JsValue> {
    Ok(ops::link_new(profile, network)?)
}

/// The configuration request of a link: JSON `{ call, request }`.
#[wasm_bindgen(js_name = linkConfiguration)]
pub fn link_configuration(link: u32) -> Result<String, JsValue> {
    Ok(ops::link_configuration(link)?)
}

/// Accepts the relay's configuration (chain, pin and ROOT token checked): JSON.
#[wasm_bindgen(js_name = linkAccept)]
pub fn link_accept(link: u32, status: u16, headers: &str, body: &[u8]) -> Result<String, JsValue> {
    Ok(ops::link_accept(link, status, headers, body)?)
}

/// The chain the relay serves: JSON or `null`.
#[wasm_bindgen(js_name = linkPin)]
pub fn link_pin(link: u32) -> Result<String, JsValue> {
    Ok(ops::link_pin(link)?)
}

/// Prepares a read of the relay: JSON `{ call, request }`.
#[wasm_bindgen(js_name = linkPrepare)]
pub fn link_prepare(link: u32, operation: &str, args: &str) -> Result<String, JsValue> {
    Ok(ops::link_prepare(link, operation, args)?)
}

/// Drops a held link.
#[wasm_bindgen(js_name = linkRelease)]
pub fn link_release(link: u32) -> Result<(), JsValue> {
    Ok(ops::link_release(link)?)
}

/// Decodes a relay's answer to a held call: JSON.
#[wasm_bindgen(js_name = callDecode)]
pub fn call_decode(call: u32, status: u16, headers: &str, body: &[u8]) -> Result<String, JsValue> {
    Ok(ops::call_decode(call, status, headers, body)?)
}

/// Drops a held call.
#[wasm_bindgen(js_name = callRelease)]
pub fn call_release(call: u32) -> Result<(), JsValue> {
    Ok(ops::call_release(call)?)
}

/// A fee schedule from the decoded `networkFees` answer: its handle.
#[wasm_bindgen(js_name = feesNew)]
pub fn fees_new(fees: &str) -> Result<u32, JsValue> {
    Ok(ops::fees_new(fees)?)
}

/// Drops a held fee schedule.
#[wasm_bindgen(js_name = feesRelease)]
pub fn fees_release(fees: u32) -> Result<(), JsValue> {
    Ok(ops::fees_release(fees)?)
}

/// The nonce, key carriage and fee floor of an account's next transaction: JSON. `detail` is the
/// JSON object `{ burnsRoot?, entries? }` for a `burn` (is the asset ROOT) and a
/// `time-lock-transfer` (its entries), whose floor the kind alone does not decide.
#[wasm_bindgen(js_name = signingFacts)]
pub fn signing_facts(
    details: &str,
    pending: &str,
    fees: u32,
    kind: &str,
    length: JsValue,
    signatures: JsValue,
    detail: Option<String>,
) -> Result<String, JsValue> {
    let length = whole_number(&length, "length", u32::MAX)?;
    let signatures = whole_number(&signatures, "signatures", u32::MAX)?;
    Ok(ops::signing_facts(
        details,
        pending,
        fees,
        kind,
        length,
        signatures,
        detail.as_deref(),
    )?)
}

/// Builds and previews a transfer: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftTransfer)]
pub fn draft_transfer(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    outputs: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_transfer(
        link,
        fees,
        key,
        nonce,
        outputs,
        memo.as_deref(),
    )?)
}

/// Builds and previews a transfer of another asset (under the asset release the relay's
/// milestone states): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAssetTransfer)]
pub fn draft_asset_transfer(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    outputs: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_asset_transfer(
        link,
        fees,
        key,
        nonce,
        asset,
        outputs,
        memo.as_deref(),
    )?)
}

/// Builds and previews a burn of ROOT: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftBurn)]
pub fn draft_burn(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    amount: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_burn(
        link,
        fees,
        key,
        nonce,
        amount,
        memo.as_deref(),
    )?)
}

/// Builds and previews the account's vote (`[]` withdraws it): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftVote)]
pub fn draft_vote(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    entries: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_vote(
        link,
        fees,
        key,
        nonce,
        entries,
        memo.as_deref(),
    )?)
}

/// Builds and previews a name registration: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftNameRegister)]
pub fn draft_name_register(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    name: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_name_register(
        link,
        fees,
        key,
        nonce,
        name,
        memo.as_deref(),
    )?)
}

/// Builds and previews the claim of a name a holder authorized (the account's first
/// transaction): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftNameClaim)]
pub fn draft_name_claim(
    link: u32,
    fees: u32,
    key: u32,
    authorization: &str,
    holder_nonce_now: &str,
    next_height: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_name_claim(
        link,
        fees,
        key,
        authorization,
        holder_nonce_now,
        next_height,
        memo.as_deref(),
    )?)
}

/// Prepares and previews the held key's permission for another account to claim its name: JSON
/// `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftNameAuthorization)]
pub fn draft_name_authorization(
    link: u32,
    key: u32,
    name: &str,
    claimant: &str,
    holder_nonce: &str,
    expiry: JsValue,
) -> Result<String, JsValue> {
    let expiry = whole_number(&expiry, "expiry", u32::MAX)?;
    Ok(ops::draft_name_authorization(
        link,
        key,
        name,
        claimant,
        holder_nonce,
        expiry,
    )?)
}

/// Builds and previews a native asset (`spec` is JSON `{ name, symbol, decimals, supply, metadata?, distribution? }`); the answer also holds `createdAsset`, the id the asset will have: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAssetCreate)]
pub fn draft_asset_create(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    spec: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_asset_create(
        link,
        fees,
        key,
        nonce,
        spec,
        memo.as_deref(),
    )?)
}

/// Builds and previews the pointer to the hosted document of `asset` (`metadata` is JSON `{ uri, contentHash }`, or `null` to remove it): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAssetMetadataUpdate)]
pub fn draft_asset_metadata_update(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    metadata: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_asset_metadata_update(
        link,
        fees,
        key,
        nonce,
        asset,
        metadata,
        memo.as_deref(),
    )?)
}

/// Builds and previews the offer of the authority of `asset` to `holder` (address text): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAuthorityPropose)]
pub fn draft_authority_propose(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    holder: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_authority_propose(
        link,
        fees,
        key,
        nonce,
        asset,
        holder,
        memo.as_deref(),
    )?)
}

/// Builds and previews the acceptance of the authority of `asset` that was proposed to the held key's account: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAuthorityAccept)]
pub fn draft_authority_accept(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_authority_accept(
        link,
        fees,
        key,
        nonce,
        asset,
        memo.as_deref(),
    )?)
}

/// Builds and previews the withdrawal of the pending proposal of the authority of `asset`: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAuthorityCancel)]
pub fn draft_authority_cancel(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_authority_cancel(
        link,
        fees,
        key,
        nonce,
        asset,
        memo.as_deref(),
    )?)
}

/// Builds and previews the renouncement of the authority of `asset`, for good: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAuthorityRenounce)]
pub fn draft_authority_renounce(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_authority_renounce(
        link,
        fees,
        key,
        nonce,
        asset,
        memo.as_deref(),
    )?)
}

/// Builds and previews the registration of the held key `second_key` as the account's second key
/// (its proof of possession is made inside the module): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftSecondKeyRegister)]
pub fn draft_second_key_register(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    second_key: u32,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_second_key_register(
        link,
        fees,
        key,
        nonce,
        second_key,
        memo.as_deref(),
    )?)
}

/// Builds and previews the replacement of the account key (`target` `account`) or the second key
/// (`second`) by the held key `new_key` (its proof is made inside the module): JSON `{ draft,
/// preview, digest }`.
#[wasm_bindgen(js_name = draftKeyRotate)]
pub fn draft_key_rotate(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    target: &str,
    new_key: u32,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_key_rotate(
        link,
        fees,
        key,
        nonce,
        target,
        new_key,
        memo.as_deref(),
    )?)
}

/// Builds and previews the conversion of the account to `threshold` of `members` (a JSON array of
/// 2 to 5 public keys in hexadecimal text): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftMultisigRegister)]
pub fn draft_multisig_register(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    threshold: u8,
    members: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_multisig_register(
        link,
        fees,
        key,
        nonce,
        threshold,
        members,
        memo.as_deref(),
    )?)
}

/// Builds and previews a burn of `amount` base units of `asset`: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftBurnAsset)]
pub fn draft_burn_asset(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    amount: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_burn_asset(
        link,
        fees,
        key,
        nonce,
        asset,
        amount,
        memo.as_deref(),
    )?)
}

/// Builds and previews the exit of `amount` base units of `asset` from this chain; the memo names the destination and is required: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftAssetExit)]
pub fn draft_asset_exit(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    amount: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_asset_exit(
        link,
        fees,
        key,
        nonce,
        asset,
        amount,
        memo.as_deref(),
    )?)
}

/// Builds and previews a time-locked transfer of `asset` (`entries` is JSON `[{ address, amount, unlockSlot }]`); the answer also holds `escrowIds`, the id of each entry's lock: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftTimeLockTransfer)]
pub fn draft_time_lock_transfer(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    entries: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_time_lock_transfer(
        link,
        fees,
        key,
        nonce,
        asset,
        entries,
        memo.as_deref(),
    )?)
}

/// Builds and previews the claim of time-locked entries of `asset` (`ids` is JSON `[lock id]`): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftTimeLockClaim)]
pub fn draft_time_lock_claim(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    ids: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_time_lock_claim(
        link,
        fees,
        key,
        nonce,
        asset,
        ids,
        memo.as_deref(),
    )?)
}

/// Builds and previews a hash time-locked transfer of `amount` of `asset` to `recipient`; the answer also holds `escrowIds`, the one id of the lock: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftHtlcLock)]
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
    expiry_height: JsValue,
    memo: Option<String>,
) -> Result<String, JsValue> {
    let expiry_height = whole_number(&expiry_height, "expiryHeight", u32::MAX)?;
    Ok(ops::draft_htlc_lock(
        link,
        fees,
        key,
        nonce,
        asset,
        recipient,
        amount,
        hash_lock,
        expiry_height,
        memo.as_deref(),
    )?)
}

/// Builds and previews the claim of the hash lock `lock_id` with `secret` (the claim makes the secret public): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftHtlcClaim)]
#[allow(clippy::too_many_arguments)]
pub fn draft_htlc_claim(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    lock_id: &str,
    secret: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_htlc_claim(
        link,
        fees,
        key,
        nonce,
        asset,
        lock_id,
        secret,
        memo.as_deref(),
    )?)
}

/// Builds and previews the refund of the hash lock `lock_id` to its sender, once its expiry is final: JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftHtlcRefund)]
pub fn draft_htlc_refund(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    asset: &str,
    lock_id: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_htlc_refund(
        link,
        fees,
        key,
        nonce,
        asset,
        lock_id,
        memo.as_deref(),
    )?)
}

/// Builds and previews the swap that takes the maker's offer file `offer_file` (the offer's signatures are checked against the maker's key it carries, or left to the node): JSON `{ draft, preview, digest }`.
#[wasm_bindgen(js_name = draftSwap)]
pub fn draft_swap(
    link: u32,
    fees: u32,
    key: u32,
    nonce: &str,
    offer_file: &str,
    memo: Option<String>,
) -> Result<String, JsValue> {
    Ok(ops::draft_swap(
        link,
        fees,
        key,
        nonce,
        offer_file,
        memo.as_deref(),
    )?)
}

/// Prepares the offer of the held key's account as a swap maker and previews it: JSON `{ draft,
/// preview, digest }`. The terms' `makerNonce` is the maker's confirmed nonce (`nonce` of
/// `accountDetails`, `confirmedNonce` of `signingFacts`), not the next one; it may be left out for
/// a signer made by `accountSigner`, which then supplies it.
#[wasm_bindgen(js_name = draftOffer)]
pub fn draft_offer(link: u32, key: u32, terms: &str) -> Result<String, JsValue> {
    Ok(ops::draft_offer(link, key, terms)?)
}

/// Signs the offer whose preview the maker confirmed (by its digest): the offer file.
#[wasm_bindgen(js_name = signOffer)]
pub fn sign_offer(draft: u32, digest: &str, carry_key: bool) -> Result<String, JsValue> {
    Ok(ops::sign_offer(draft, digest, carry_key)?)
}

/// What an offer file says, for the link's checked chain: JSON.
#[wasm_bindgen(js_name = offerRead)]
pub fn offer_read(link: u32, offer_file: &str) -> Result<String, JsValue> {
    Ok(ops::offer_read(link, offer_file)?)
}

/// Whether every entry of a time-locked transfer is at least the network's minimum for an asset of
/// `decimals` decimals; an error (`BuildRefused`) when not. Builds nothing.
#[wasm_bindgen(js_name = checkTimeLockMinimum)]
pub fn check_time_lock_minimum(
    link: u32,
    fees: u32,
    key: u32,
    decimals: JsValue,
    entries: &str,
) -> Result<(), JsValue> {
    let decimals = u8::try_from(whole_number(&decimals, "decimals", 18)?).unwrap_or(u8::MAX);
    Ok(ops::check_time_lock_minimum(
        link, fees, key, decimals, entries,
    )?)
}

/// Whether a burn of `amount` (base units, a decimal string) of `asset` (64 hexadecimal digits)
/// meets the network's minimum, which only a burn of ROOT has (the id of ROOT is 64 zeros); an
/// error (`BuildRefused`, problem `burn-below-minimum`) when it is below it. Builds nothing.
#[wasm_bindgen(js_name = checkBurnMinimum)]
pub fn check_burn_minimum(
    link: u32,
    fees: u32,
    key: u32,
    asset: &str,
    amount: &str,
) -> Result<(), JsValue> {
    Ok(ops::check_burn_minimum(link, fees, key, asset, amount)?)
}

/// Whether a hash lock may expire at `expiry_height` when the next block is at `next_height` (a
/// decimal string); an error (`BuildRefused`) when it is too soon. Builds nothing.
#[wasm_bindgen(js_name = checkHtlcExpiry)]
pub fn check_htlc_expiry(
    link: u32,
    fees: u32,
    key: u32,
    next_height: &str,
    expiry_height: JsValue,
) -> Result<(), JsValue> {
    let expiry_height = whole_number(&expiry_height, "expiryHeight", u32::MAX)?;
    Ok(ops::check_htlc_expiry(
        link,
        fees,
        key,
        next_height,
        expiry_height,
    )?)
}

/// Whether a swap's offer is still open when the next block is at `next_height` (a decimal
/// string); an error (`BuildRefused`) when it has expired.
#[wasm_bindgen(js_name = checkOfferExpiry)]
pub fn check_offer_expiry(next_height: &str, expiry_height: JsValue) -> Result<(), JsValue> {
    let expiry_height = whole_number(&expiry_height, "expiryHeight", u32::MAX)?;
    Ok(ops::check_offer_expiry(next_height, expiry_height)?)
}

/// A new random secret for a hash lock: 64 hexadecimal digits.
#[wasm_bindgen(js_name = htlcSecretNew)]
pub fn htlc_secret_new() -> Result<String, JsValue> {
    Ok(ops::htlc_secret_new()?)
}

/// The hash lock of a secret: 64 hexadecimal digits.
#[wasm_bindgen(js_name = htlcHashLock)]
pub fn htlc_hash_lock(secret: &str) -> Result<String, JsValue> {
    Ok(ops::htlc_hash_lock(secret)?)
}

/// Signs the name authorization whose preview the holder confirmed (by its digest): the JSON the
/// claimant's wallet takes.
#[wasm_bindgen(js_name = signNameAuthorization)]
pub fn sign_name_authorization(draft: u32, digest: &str) -> Result<String, JsValue> {
    Ok(ops::sign_name_authorization(draft, digest)?)
}

/// Signs the draft whose preview the holder confirmed (by its digest): JSON `{ signed, id,
/// summary }`.
#[wasm_bindgen]
pub fn sign(draft: u32, digest: &str) -> Result<String, JsValue> {
    Ok(ops::sign(draft, digest)?)
}

/// Drops a held draft.
#[wasm_bindgen(js_name = draftRelease)]
pub fn draft_release(draft: u32) -> Result<(), JsValue> {
    Ok(ops::draft_release(draft)?)
}

/// Signs a text message for the held key on the link's checked chain (at most 4,096 bytes; a
/// sign-in text is refused): JSON `{ address, publicKey, signature, algorithm, network }`.
#[wasm_bindgen(js_name = messageSign)]
pub fn message_sign(link: u32, key: u32, text: &str) -> Result<String, JsValue> {
    Ok(ops::message_sign(link, key, text)?)
}

/// Checks a sign-in message of version 2 against the origin of the page that asks, the held key,
/// the network and the time (`now_ms` from the host's clock): the message's fields as JSON.
#[wasm_bindgen(js_name = signInCheck)]
pub fn sign_in_check(
    link: u32,
    key: u32,
    message: &str,
    origin: &str,
    now_ms: f64,
) -> Result<String, JsValue> {
    Ok(ops::sign_in_check(link, key, message, origin, now_ms)?)
}

/// Signs a sign-in message of version 2 after running every check again: JSON as [`message_sign`].
#[wasm_bindgen(js_name = signInSign)]
pub fn sign_in_sign(
    link: u32,
    key: u32,
    message: &str,
    origin: &str,
    now_ms: f64,
) -> Result<String, JsValue> {
    Ok(ops::sign_in_sign(link, key, message, origin, now_ms)?)
}

/// The request that submits a signed transaction: JSON `{ call, request }`. Every send needs its
/// own request: one that is sent twice hides from [`submit_outcome`] that the first got no answer.
#[wasm_bindgen(js_name = submitRequest)]
pub fn submit_request(link: u32, signed: u32) -> Result<String, JsValue> {
    Ok(ops::submit_request(link, signed)?)
}

/// Reads the relay's answer to a submission: JSON `{ id, broadcast }` (including `broadcast: false`
/// when the relay answers `already_in_pool` or `already_confirmed` naming this transaction, which
/// spends the handle), `NoVerdict` or `BadResponse` with `maybeSent: true` when the outcome is
/// unknown (including a server error of HTTP 500 or above other than `node_syncing` or
/// `not_supported`, an unreadable answer, an answer without a verdict for this transaction, or a
/// refusal or retry error after an earlier send without a verdict), `KeyReleased` with
/// `maybeSent: true` when the handle was released while the relay answered, or `NotSent` for a
/// refusal with no earlier send without a verdict.
#[wasm_bindgen(js_name = submitOutcome)]
pub fn submit_outcome(
    signed: u32,
    call: u32,
    status: u16,
    headers: &str,
    body: &[u8],
) -> Result<String, JsValue> {
    Ok(ops::submit_outcome(signed, call, status, headers, body)?)
}

/// Drops a held signed transaction.
#[wasm_bindgen(js_name = signedRelease)]
pub fn signed_release(signed: u32) -> Result<(), JsValue> {
    Ok(ops::signed_release(signed)?)
}

#[cfg(test)]
mod tests {
    use super::EXPORTS;

    #[test]
    fn the_allow_list_file_names_exactly_the_exports() {
        let file = include_str!("../exports.txt");
        let listed: Vec<&str> = file
            .lines()
            .filter(|line| !line.starts_with('#') && !line.starts_with("runtime:"))
            .collect();
        assert_eq!(listed, EXPORTS);
        // A name once; and the functions of this file are exactly the ones this crate declares.
        let mut sorted = listed.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), EXPORTS.len());
        let source = include_str!("lib.rs");
        assert_eq!(source.matches("\n#[wasm_bindgen").count(), EXPORTS.len());
    }

    /// The browser wallet has no validator functions: none is exported, whatever
    /// else is added later.
    #[test]
    fn no_validator_function_is_exported() {
        for name in EXPORTS {
            let lower = name.to_ascii_lowercase();
            for word in ["validator", "resign", "revoke", "sharedeclare"] {
                assert!(!lower.contains(word), "{name} is a validator function");
            }
        }
    }

    #[test]
    fn wallet_abi_and_release_exports_are_declared() {
        assert_eq!(super::wallet_abi(), 8);
        assert!(EXPORTS.contains(&"linkRelease"));
        assert!(EXPORTS.contains(&"feesRelease"));
    }
}
