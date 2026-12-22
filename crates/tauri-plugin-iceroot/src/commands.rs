//! The plugin's commands: the SDK's TypeScript interface, natively.
//!
//! Each command reads the same arguments and writes the same answers as the WebAssembly module's
//! export of the same function, through the shared bindings (`iceroot-sdk-bindings`), so the
//! TypeScript guest code (`@iceroot-network/sdk/tauri`) converts them with the same code as the
//! WebAssembly wrapper. Bytes cross as lowercase hex, secrets as UTF-8 bytes, structured values as
//! JSON text; Solar keys stay in the plugin and cross as numbers ([`crate::state`]).
//!
//! Commands whose work is slow on purpose (the keystore's Argon2id) run on a blocking thread, so
//! the application's async runtime keeps serving other calls.

use iceroot_sdk::Profile;
#[cfg(feature = "legacy")]
use iceroot_sdk_bindings::legacy::{self, ProofKey};
use iceroot_sdk_bindings::{keystore, phrase, profile as profiles, vote};
use serde::Serialize;
use tauri::{Runtime, State, Webview, command};
use zeroize::Zeroizing;

use crate::codec::{Secret, SecretBytes, SecretText, from_hex, to_hex};
use crate::error::{Error, Result};
use crate::id::{self, AuthorizationInfo, DraftInfo, KeyInfo, SignedInfo, SubmitInfo};
use crate::link::LinkInfo;
use crate::state::{Iceroot, Page};
use crate::wallet::{self, Restored, Sealed};

/// Runs `f` on a blocking thread and waits for it.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|error| Error::argument(format!("the call did not complete: {error}")))?
}

/// The profile `named` stands for: its JSON, or (with a [`crate::ProfileSource`]) the id of a
/// profile the application saved.
fn resolve<R: Runtime>(state: &Iceroot, webview: &Webview<R>, named: &str) -> Result<Profile> {
    use tauri::Manager;
    let dir = webview.path().app_data_dir().ok();
    state.resolve(dir.as_deref(), named)
}

/// The page `webview` shows now, recorded with the window it is in.
fn page_of<R: Runtime>(state: &Iceroot, webview: &Webview<R>) -> Page {
    state.page(webview.label(), webview.window().label())
}

// ---- the plugin ---------------------------------------------------------------------------------

/// The plugin's version, and whether it was built with the test seams.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Version {
    plugin: &'static str,
    test_seams: bool,
}

/// The plugin's version.
#[command]
pub(crate) async fn version() -> Result<Version> {
    Ok(Version {
        plugin: env!("CARGO_PKG_VERSION"),
        test_seams: cfg!(feature = "test-seams"),
    })
}

// ---- profiles and phrases ----------------------------------------------------------------------

/// The capabilities that are a validator's own functions: this plugin has commands for them on
/// the desktop only.
const VALIDATOR_CAPABILITIES: [&str; 3] = [
    "validator-registration",
    "validator-resignation",
    "share-declare",
];

/// What this build can do of the capabilities a network has: on a phone, `names` without the
/// validator's own functions, which have no command there, so that an interface that shows a
/// function by its capability never offers one that does not exist.
pub(crate) fn platform_capabilities(mut names: Vec<String>, desktop: bool) -> Vec<String> {
    if !desktop {
        names.retain(|name| !VALIDATOR_CAPABILITIES.contains(&name.as_str()));
    }
    names
}

/// The capabilities of a profile (JSON, or with a [`crate::ProfileSource`] also the id of a
/// profile the application saved), by name, as this build can use them: the validator's own
/// functions (`validator-registration`, `validator-resignation`, `share-declare`) are listed on the
/// desktop only. The voting capability is on every platform.
#[command]
pub(crate) async fn profile_capabilities<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
) -> Result<Vec<String>> {
    use tauri::Manager;
    let dir = webview.path().app_data_dir().ok();
    let profile = state.described(dir.as_deref(), &profile)?;
    Ok(platform_capabilities(
        profiles::capabilities(&profile),
        cfg!(desktop),
    ))
}

/// A new 24-word recovery phrase, to show the holder once to write down. The plugin's copy of the
/// answer is overwritten with zeros once it is written into the IPC message.
#[command]
pub(crate) async fn phrase_generate() -> Result<SecretText> {
    let mnemonic = phrase::generate_phrase()?;
    Ok(SecretText(Zeroizing::new(mnemonic.phrase().to_owned())))
}

/// What is wrong with `text` as a recovery phrase, in JSON.
#[command]
pub(crate) async fn phrase_check(text: Secret) -> Result<String> {
    Ok(phrase::check_phrase(text.into_string("the phrase")?))
}

// ---- the vote library -----------------------------------------------------------------------

/// One of the vote library's JSON functions, as the WebAssembly module's `voteCall`.
#[command]
pub(crate) async fn vote_call(
    operation: String,
    first: String,
    second: String,
    third: String,
) -> Result<String> {
    blocking(move || Ok(vote::vote_call(&operation, &first, &second, &third)?)).await
}

// ---- the keystore ---------------------------------------------------------------------------

/// A new keystore (hex) of a recovery phrase under a password.
#[command]
pub(crate) async fn keystore_encrypt(
    phrase: Secret,
    password: Secret,
    params: String,
) -> Result<String> {
    blocking(move || {
        let (mut phrase, mut password) = (phrase, password);
        let stored = keystore::keystore_encrypt(phrase.bytes_mut(), password.bytes_mut(), &params)?;
        Ok(to_hex(&stored))
    })
    .await
}

/// The recovery phrase a keystore holds, as UTF-8 bytes. The page that asks sees the phrase, so
/// the default permission set does not allow this command.
#[command]
pub(crate) async fn keystore_decrypt(
    keystore: String,
    password: Secret,
    max_memory_kib: Option<u32>,
) -> Result<SecretBytes> {
    let stored = from_hex(&keystore, "the keystore")?;
    blocking(move || {
        let mut password = password;
        let mnemonic =
            self::keystore::keystore_decrypt(&stored, password.bytes_mut(), max_memory_kib)?;
        Ok(SecretBytes(Zeroizing::new(
            mnemonic.phrase().as_bytes().to_vec(),
        )))
    })
    .await
}

/// A keystore's header, in JSON.
#[command]
pub(crate) async fn keystore_inspect(keystore: String) -> Result<String> {
    Ok(self::keystore::keystore_inspect(&from_hex(
        &keystore,
        "the keystore",
    )?)?)
}

/// The keystore encrypted again under a new password. `max_memory_kib` lowers the memory the old
/// keystore and the new parameters may ask for, as for `keystore_decrypt`.
#[command]
pub(crate) async fn keystore_change_password(
    keystore: String,
    old_password: Secret,
    new_password: Secret,
    params: String,
    max_memory_kib: Option<u32>,
) -> Result<String> {
    let stored = from_hex(&keystore, "the keystore")?;
    blocking(move || {
        let (mut old, mut new) = (old_password, new_password);
        let changed = self::keystore::keystore_change_password_with_bounds(
            &stored,
            old.bytes_mut(),
            new.bytes_mut(),
            &params,
            max_memory_kib,
        )?;
        Ok(to_hex(&changed))
    })
    .await
}

/// The keystore encrypted again under the same password with new parameters. `max_memory_kib`
/// as for `keystore_change_password`.
#[command]
pub(crate) async fn keystore_reencrypt(
    keystore: String,
    password: Secret,
    params: String,
    max_memory_kib: Option<u32>,
) -> Result<String> {
    let stored = from_hex(&keystore, "the keystore")?;
    blocking(move || {
        let mut password = password;
        let changed = self::keystore::keystore_reencrypt_with_bounds(
            &stored,
            password.bytes_mut(),
            &params,
            max_memory_kib,
        )?;
        Ok(to_hex(&changed))
    })
    .await
}

/// The text form of a keystore.
#[command]
pub(crate) async fn keystore_armor(keystore: String) -> Result<String> {
    Ok(self::keystore::keystore_armor(&from_hex(
        &keystore,
        "the keystore",
    )?))
}

/// The bytes (hex) of a keystore's text form.
#[command]
pub(crate) async fn keystore_dearmor(text: String) -> Result<String> {
    Ok(to_hex(&self::keystore::keystore_dearmor(&text)?))
}

/// Checks keystore parameters (JSON) against the format's bounds.
#[command]
pub(crate) async fn keystore_check_params(
    params: String,
    max_memory_kib: Option<u32>,
) -> Result<()> {
    Ok(self::keystore::keystore_check_params(
        &params,
        max_memory_kib,
    )?)
}

/// Whether keystore parameters are weaker than others.
#[command]
pub(crate) async fn keystore_is_weaker(params: String, than: String) -> Result<bool> {
    Ok(self::keystore::keystore_is_weaker(&params, &than)?)
}

// ---- the ID chain: keys that stay here -------------------------------------------------------

/// The account at `account` and `index` of a recovery phrase, held by the plugin: the page gets a
/// handle, the address and the public key. Creates an account from a phrase the holder wrote down
/// and imports one the holder typed. The phrase is wiped when the command ends.
#[command]
pub(crate) async fn id_key_from_phrase<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    phrase: Secret,
    account: u32,
    index: u32,
) -> Result<KeyInfo> {
    let page = page_of(&state, &webview);
    let profile = resolve(&state, &webview, &profile)?;
    id::key_from_phrase(&state, &page, &profile, phrase, account, index)
}

/// The account at `account` and `index` of the phrase a keystore (hex, version 1) holds, held by
/// the plugin. The phrase is made and wiped natively; the page never receives it. `max_memory_kib`
/// lowers the memory the keystore may ask for.
// Each argument is one named member of the page's call, so they cannot be grouped.
#[allow(clippy::too_many_arguments)]
#[command]
pub(crate) async fn id_key_unlock<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    keystore: String,
    password: Secret,
    account: u32,
    index: u32,
    max_memory_kib: Option<u32>,
) -> Result<KeyInfo> {
    let page = page_of(&state, &webview);
    let profile = resolve(&state, &webview, &profile)?;
    let stored = from_hex(&keystore, "the keystore")?;
    let for_key = profile.clone();
    let key = blocking(move || {
        id::derive_from_keystore(&for_key, &stored, password, account, index, max_memory_kib)
    })
    .await?;
    id::hold_key(&state, &page, key, &profile)
}

/// The address with the prefix `hrp` and the public key (hex) of a held key.
#[command]
pub(crate) async fn id_key_info<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    key: u64,
    hrp: String,
) -> Result<IdKeyAddress> {
    let (address, public_key) = id::key_info(&state, webview.label(), key, &hrp)?;
    Ok(IdKeyAddress {
        address,
        public_key,
    })
}

/// Makes the signer of an account from its record and the held keys: `details` is the decoded
/// `accountDetails` answer the page read, `keys` the numbers of the held keys that may sign. The
/// answer's `key` is used in place of a key's number in every draft, offer and authorization of
/// the account; its sender is the account's own address and its keys are the ones the record
/// names (after a rotation, with a second key, as a multisig account). `BuildRefused` (problem
/// `missing-signers`) when the keys held are not those. `id_key_release` on the signer's number
/// drops the signer only.
#[command]
pub(crate) async fn id_account_signer<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    details: String,
    keys: Vec<u64>,
) -> Result<id::SignerInfo> {
    let page = page_of(&state, &webview);
    id::account_signer(&state, &page, link, &details, &keys)
}

/// An address and a public key.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IdKeyAddress {
    address: String,
    public_key: String,
}

/// Locks the wallets of this webview: every key, draft and signed transaction it holds is wiped
/// before the answer, and nothing a command that was still working makes afterwards is kept. The
/// answer is the new lock generation.
#[command]
pub(crate) async fn wallet_lock<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
) -> Result<u64> {
    Ok(state.lock_wallets(webview.label()))
}

/// Wipes a held key, and the drafts made for it. Releasing a key that is gone is not an
/// error.
#[command]
pub(crate) async fn id_key_release<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    key: u64,
) -> Result<()> {
    state.release_id_key(webview.label(), key);
    Ok(())
}

// ---- the ID chain: the profile's relay ------------------------------------------------------

/// Opens a link to the first relay of a profile (JSON) and holds it to the profile's chain.
#[command]
pub(crate) async fn id_link_open<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
) -> Result<LinkInfo> {
    let page = page_of(&state, &webview);
    let profile = resolve(&state, &webview, &profile)?;
    id::link_open(&state, &page, &profile).await
}

/// Closes a link, and drops the drafts and signed transactions made on it.
#[command]
pub(crate) async fn id_link_close<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
) -> Result<()> {
    state.release_link(webview.label(), link);
    Ok(())
}

/// The nonce of the next transaction of `address`, pending transactions counted (a decimal
/// string).
#[command]
pub(crate) async fn id_pending_nonce<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    address: String,
) -> Result<String> {
    id::pending_nonce(&state, webview.label(), link, &address).await
}

// ---- the ID chain: transactions -----------------------------------------------------------------

/// Builds a transfer from a held key's account and previews it from the unsigned bytes. `outputs`
/// is JSON, `[{ address, amount }]`, amounts as decimal strings of base units.
#[command]
pub(crate) async fn id_draft_transfer<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    outputs: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_transfer(&state, &page, link, key, &outputs, memo.as_deref()).await
}

/// Builds a transfer of another asset than ROOT from a held key's account and previews it from
/// the unsigned bytes, the asset named in the preview's operation. `asset` is the asset id (64
/// lower-case hexadecimal digits), `outputs` as for `id_draft_transfer` in the asset's base units;
/// the fee is in ROOT. Built only when the milestone the relay's configuration states has the
/// asset release on.
#[command]
pub(crate) async fn id_draft_asset_transfer<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    outputs: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_asset_transfer(&state, &page, link, key, &asset, &outputs, memo.as_deref()).await
}

/// Builds and previews a native asset (`spec` is JSON `{ name, symbol, decimals, supply, metadata?, distribution? }`); the answer also holds `createdAsset`, the id the asset will have.
#[command]
pub(crate) async fn id_draft_asset_create<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    spec: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_asset_create(&state, &page, link, key, &spec, memo.as_deref()).await
}

/// Builds and previews the pointer to the hosted document of `asset` (`metadata` is JSON `{ uri, contentHash }`, or `null` to remove it).
#[command]
pub(crate) async fn id_draft_asset_metadata_update<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    metadata: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_asset_metadata_update(&state, &page, link, key, &asset, &metadata, memo.as_deref())
        .await
}

/// Builds and previews the offer of the authority of `asset` to `holder` (address text).
#[command]
pub(crate) async fn id_draft_authority_propose<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    holder: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_authority_propose(&state, &page, link, key, &asset, &holder, memo.as_deref()).await
}

/// Builds and previews the acceptance of the authority of `asset` that was proposed to the held key's account.
#[command]
pub(crate) async fn id_draft_authority_accept<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_authority_accept(&state, &page, link, key, &asset, memo.as_deref()).await
}

/// Builds and previews the withdrawal of the pending proposal of the authority of `asset`.
#[command]
pub(crate) async fn id_draft_authority_cancel<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_authority_cancel(&state, &page, link, key, &asset, memo.as_deref()).await
}

/// Builds and previews the renouncement of the authority of `asset`, for good.
#[command]
pub(crate) async fn id_draft_authority_renounce<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_authority_renounce(&state, &page, link, key, &asset, memo.as_deref()).await
}

/// Builds and previews the registration of the held key `second_key` as the account's second key;
/// its proof of possession is made here.
#[command]
pub(crate) async fn id_draft_second_key_register<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    second_key: u64,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_second_key_register(&state, &page, link, key, second_key, memo.as_deref()).await
}

/// Builds and previews the replacement of the `account` key or the `second` key by the held key
/// `new_key`; its proof of possession is made here.
#[command]
pub(crate) async fn id_draft_key_rotate<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    target: String,
    new_key: u64,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_key_rotate(&state, &page, link, key, &target, new_key, memo.as_deref()).await
}

/// Builds and previews the conversion of the account to `threshold` of `members` (a JSON array of 2
/// to 5 public keys in hexadecimal text).
#[command]
pub(crate) async fn id_draft_multisig_register<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    threshold: u8,
    members: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_multisig_register(
        &state,
        &page,
        link,
        key,
        threshold,
        &members,
        memo.as_deref(),
    )
    .await
}

/// Builds and previews a burn of `amount` base units of `asset`.
#[command]
pub(crate) async fn id_draft_burn_asset<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    amount: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_burn_asset(&state, &page, link, key, &asset, &amount, memo.as_deref()).await
}

/// Builds and previews the exit of `amount` base units of `asset` from this chain; the memo names the destination and is required.
#[command]
pub(crate) async fn id_draft_asset_exit<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    amount: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_asset_exit(&state, &page, link, key, &asset, &amount, memo.as_deref()).await
}

/// Builds and previews a time-locked transfer of `asset` (`entries` is JSON `[{ address, amount, unlockSlot }]`); the answer also holds `escrowIds`, the id of each entry's lock.
#[command]
pub(crate) async fn id_draft_time_lock_transfer<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    entries: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_time_lock_transfer(&state, &page, link, key, &asset, &entries, memo.as_deref()).await
}

/// Builds and previews the claim of time-locked entries of `asset` (`ids` is JSON `[lock id]`).
#[command]
pub(crate) async fn id_draft_time_lock_claim<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    ids: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_time_lock_claim(&state, &page, link, key, &asset, &ids, memo.as_deref()).await
}

/// Builds and previews a hash time-locked transfer of `amount` of `asset` to `recipient`; the answer also holds `escrowIds`, the one id of the lock.
#[command]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn id_draft_htlc_lock<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    recipient: String,
    amount: String,
    hash_lock: String,
    expiry_height: u32,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_htlc_lock(
        &state,
        &page,
        link,
        key,
        &asset,
        &recipient,
        &amount,
        &hash_lock,
        expiry_height,
        memo.as_deref(),
    )
    .await
}

/// Builds and previews the claim of the hash lock `lock_id` with `secret` (the claim makes the secret public).
#[command]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn id_draft_htlc_claim<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    lock_id: String,
    secret: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_htlc_claim(
        &state,
        &page,
        link,
        key,
        &asset,
        &lock_id,
        &secret,
        memo.as_deref(),
    )
    .await
}

/// Builds and previews the refund of the hash lock `lock_id` to its sender, once its expiry is final.
#[command]
pub(crate) async fn id_draft_htlc_refund<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    lock_id: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_htlc_refund(&state, &page, link, key, &asset, &lock_id, memo.as_deref()).await
}

/// Builds and previews the swap that takes the maker's offer file (as `id_offer_sign` answers it).
#[command]
pub(crate) async fn id_draft_swap<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    offer_file: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_swap(&state, &page, link, key, &offer_file, memo.as_deref()).await
}

/// Prepares the held key's account's swap offer as maker and previews it from the offer itself.
/// `terms` is JSON `{ give: { asset, amount }, want: { asset, amount }, expiryHeight, makerNonce }`;
/// `makerNonce` is the maker's confirmed nonce (not the next one) and, left out, is read from the
/// relay.
#[command]
pub(crate) async fn id_draft_offer<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    terms: String,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_offer(&state, &page, link, key, &terms).await
}

/// Signs an offer after its preview was confirmed: the offer file the taker's wallet takes.
#[command]
pub(crate) async fn id_offer_sign<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    draft: u64,
    carry_key: bool,
) -> Result<id::OfferInfo> {
    let page = page_of(&state, &webview);
    id::sign_offer(&state, &page, draft, carry_key)
}

/// What an offer file says, read for a link's chain: JSON.
#[command]
pub(crate) async fn id_offer_read<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    offer_file: String,
) -> Result<String> {
    let page = page_of(&state, &webview);
    id::read_offer(&state, &page, link, &offer_file)
}

/// Whether every entry of a time-locked transfer (`entries`, as for `id_draft_time_lock_transfer`)
/// is at least the network's minimum for an asset of `decimals` decimals; `BuildRefused` when not.
/// Builds nothing.
#[command]
pub(crate) async fn id_check_time_lock_minimum<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    decimals: u8,
    entries: String,
) -> Result<()> {
    let page = page_of(&state, &webview);
    id::check_time_lock_minimum(&state, &page, link, key, decimals, &entries).await
}

/// Whether a hash lock may expire at `expiry_height`, judged against the next block's height the
/// relay states; `BuildRefused` when it is too soon. Builds nothing.
#[command]
pub(crate) async fn id_check_htlc_expiry<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    expiry_height: u32,
) -> Result<()> {
    let page = page_of(&state, &webview);
    id::check_htlc_expiry(&state, &page, link, key, expiry_height).await
}

/// Whether a swap's offer (its `expiryHeight` from `id_offer_read`) is still open at the next
/// block's height the relay states; `BuildRefused` when it has expired. Builds nothing.
#[command]
pub(crate) async fn id_check_offer_expiry<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    expiry_height: u32,
) -> Result<()> {
    let page = page_of(&state, &webview);
    id::check_offer_expiry(&state, &page, link, key, expiry_height).await
}

/// Whether a burn of `amount` (base units, a decimal string) of `asset` (64 hexadecimal digits; ROOT
/// is 64 zeros) meets the network's minimum, which only a burn of ROOT has (`burn.minimumAmount`,
/// read from the relay's configuration); `BuildRefused` (problem `burn-below-minimum`) when not.
/// Builds nothing.
#[command]
pub(crate) async fn id_check_burn_minimum<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    asset: String,
    amount: String,
) -> Result<()> {
    let page = page_of(&state, &webview);
    id::check_burn_minimum(&state, &page, link, key, &asset, &amount).await
}

/// A new random secret for a hash lock: 64 hexadecimal digits.
#[command]
pub(crate) async fn id_htlc_secret_new() -> Result<String> {
    id::htlc_secret_new()
}

/// The hash lock of a secret: 64 hexadecimal digits.
#[command]
pub(crate) async fn id_htlc_hash_lock(secret: String) -> Result<String> {
    id::htlc_hash_lock(&secret)
}

/// Builds a burn of ROOT from a held key's account and previews it from the unsigned bytes.
/// `amount` is a decimal string of base units.
#[command]
pub(crate) async fn id_draft_burn<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    amount: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_burn(&state, &page, link, key, &amount, memo.as_deref()).await
}

/// Builds a held key's account's vote and previews it from the unsigned bytes. `entries` is
/// JSON, `[{ validator, basisPoints }]`; `[]` withdraws the vote.
#[command]
pub(crate) async fn id_draft_vote<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    entries: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_vote(&state, &page, link, key, &entries, memo.as_deref()).await
}

/// Builds the registration of a name by a held key's account and previews it from the unsigned
/// bytes.
#[command]
pub(crate) async fn id_draft_name_register<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    name: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_name_register(&state, &page, link, key, &name, memo.as_deref()).await
}

/// Builds the claim of a name a holder authorized (JSON, as `id_name_authorization_sign` answers
/// it) by a held key's new account, and previews it from the unsigned bytes.
#[command]
pub(crate) async fn id_draft_name_claim<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    authorization: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_name_claim(&state, &page, link, key, &authorization, memo.as_deref()).await
}

/// Prepares a held key's account's permission for `claimant` to claim its name, void from the
/// height `expiry`, and previews it. Nothing is signed yet.
#[command]
pub(crate) async fn id_draft_name_authorization<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    name: String,
    claimant: String,
    expiry: u32,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_name_authorization(&state, &page, link, key, &name, &claimant, expiry).await
}

/// Signs a name authorization after its preview was confirmed, for the claimant's wallet.
#[command]
pub(crate) async fn id_name_authorization_sign<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    draft: u64,
) -> Result<AuthorizationInfo> {
    let page = page_of(&state, &webview);
    id::sign_name_authorization(&state, &page, draft)
}

/// Signs a draft after its preview was confirmed. The signature stays in the plugin.
#[command]
pub(crate) async fn id_draft_sign<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    draft: u64,
) -> Result<SignedInfo> {
    let page = page_of(&state, &webview);
    id::sign(&state, &page, draft)
}

/// Drops a draft that was not confirmed.
#[command]
pub(crate) async fn id_draft_release<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    draft: u64,
) -> Result<()> {
    state.release_draft(webview.label(), draft);
    Ok(())
}

/// Sends a signed transaction to its link's relay.
#[command]
pub(crate) async fn id_signed_submit<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    signed: u64,
) -> Result<SubmitInfo> {
    let page = page_of(&state, &webview);
    id::submit(&state, &page, signed).await
}

/// Drops a signed transaction that is not to be sent.
#[command]
pub(crate) async fn id_signed_release<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    signed: u64,
) -> Result<()> {
    state.release_signed(webview.label(), signed);
    Ok(())
}

// ---- the ID chain: amounts ---------------------------------------------------------------------

/// The base units of the ROOT amount a person typed (`1.5`), by the SDK's own parser, and the
/// amount written back in its canonical form. Nothing is guessed: a sign, an exponent, a group
/// separator, a second point or more than 18 decimals is refused.
#[command]
pub(crate) async fn id_amount_parse(text: String) -> Result<id::AmountInfo> {
    id::amount_parse(&text)
}

/// The ROOT text of an amount in base units (decimal digits), in the SDK's own writing.
#[command]
pub(crate) async fn id_amount_format(base_units: String) -> Result<String> {
    id::amount_format(&base_units)
}

// ---- ownership proofs -----------------------------------------------------------------------

#[cfg(feature = "legacy")]
/// One of the ownership proof functions, as the WebAssembly module's `ownershipCall`.
#[command]
pub(crate) async fn ownership_call(
    operation: String,
    first: String,
    second: String,
    now_ms: f64,
) -> Result<String> {
    Ok(legacy::ownership_call(&operation, &first, &second, now_ms)?)
}

#[cfg(feature = "legacy")]
/// A Solar key the plugin holds, as the webview sees it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProofKeyInfo {
    key: u64,
    address: String,
    public_key: String,
}

#[cfg(feature = "legacy")]
/// The Solar key of a passphrase, held by the plugin.
#[command]
pub(crate) async fn proof_key_from_passphrase<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    passphrase: Secret,
) -> Result<ProofKeyInfo> {
    // The page the call came from is read first: a key made after the page went away is dropped.
    let page = page_of(&state, &webview);
    let mut passphrase = passphrase;
    let key = ProofKey::from_passphrase(passphrase.bytes_mut())?;
    let address = key.address()?;
    let public_key = key.public_key()?;
    Ok(ProofKeyInfo {
        key: state.add_proof_key(&page, key)?,
        address,
        public_key,
    })
}

#[cfg(feature = "legacy")]
/// An ownership proof (JSON) signed with a Solar key the plugin holds.
#[command]
pub(crate) async fn proof_key_sign<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    key: u64,
    message: String,
    now_ms: f64,
) -> Result<String> {
    state.with_proof_key(webview.label(), key, |key| {
        Ok(key.sign_proof(&message, now_ms)?)
    })
}

#[cfg(feature = "legacy")]
/// Wipes a Solar key the plugin holds.
#[command]
pub(crate) async fn proof_key_release<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    key: u64,
) -> Result<()> {
    state.release_proof_key(webview.label(), key);
    Ok(())
}

// ---- the wallet: phrases and keystores under the wallet's own rules ----------------------------

/// A new recovery phrase, held here under the number in the answer: its words are asked for once,
/// to be written down, and the phrase is sealed by its number.
#[command]
pub(crate) async fn wallet_phrase_new<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
) -> Result<u64> {
    let page = page_of(&state, &webview);
    wallet::phrase_new(&state, &page)
}

/// The words of a held phrase, once.
#[command]
pub(crate) async fn wallet_phrase_words<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    phrase: u64,
) -> Result<SecretText> {
    wallet::phrase_words(&state, webview.label(), phrase)
}

/// Drops a held phrase that will not be sealed.
#[command]
pub(crate) async fn wallet_phrase_discard<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    phrase: u64,
) -> Result<()> {
    state.drop_phrase(webview.label(), phrase);
    Ok(())
}

/// Seals a held phrase under a password at the desktop preset, opens the keystore again to the
/// phrase's own address, and spends the phrase.
#[command]
pub(crate) async fn wallet_seal_new<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    phrase: u64,
    password: Secret,
) -> Result<Sealed> {
    let page = page_of(&state, &webview);
    let profile = resolve(&state, &webview, &profile)?;
    let mnemonic = state.copy_phrase(&page.label, phrase)?;
    let sealed = blocking(move || wallet::seal(&profile, &mnemonic, &password)).await?;
    state.drop_phrase(&page.label, phrase);
    Ok(sealed)
}

/// Seals a phrase the holder typed, as [`wallet_seal_new`].
#[command]
pub(crate) async fn wallet_seal_typed<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    phrase: Secret,
    password: Secret,
) -> Result<Sealed> {
    let profile = resolve(&state, &webview, &profile)?;
    blocking(move || wallet::seal_typed(&profile, phrase, &password)).await
}

/// Opens the key at `index` of a keystore (text) for the session, only if it is the saved address.
#[command]
pub(crate) async fn wallet_unlock<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    keystore: String,
    password: Secret,
    index: u32,
    address: String,
) -> Result<KeyInfo> {
    let page = page_of(&state, &webview);
    let profile = resolve(&state, &webview, &profile)?;
    let for_key = profile.clone();
    let key =
        blocking(move || wallet::derive(&for_key, &keystore, password, index, &address)).await?;
    wallet::hold(&state, &page, key, &profile)
}

/// The words of a keystore's recovery phrase, behind its password and its saved address.
#[command]
pub(crate) async fn wallet_reveal<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    keystore: String,
    password: Secret,
    index: u32,
    address: String,
) -> Result<SecretText> {
    let page = page_of(&state, &webview);
    let profile = resolve(&state, &webview, &profile)?;
    let words =
        blocking(move || wallet::reveal(&profile, &keystore, password, index, &address)).await?;
    // A lock that ran while the keystore was opening leaves no words to hand over: they are
    // dropped (and wiped) here, as the last step before the answer is written.
    state.deliver(&page, words)
}

/// The keystore (text) for another wallet to open, at the web preset.
#[command]
pub(crate) async fn wallet_export(keystore: String, password: Secret) -> Result<String> {
    blocking(move || wallet::export(&keystore, password)).await
}

/// Restores a wallet from a keystore (text) and its password.
#[command]
pub(crate) async fn wallet_restore<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    profile: String,
    keystore: String,
    password: Secret,
) -> Result<Restored> {
    let profile = resolve(&state, &webview, &profile)?;
    blocking(move || wallet::restore(&profile, &keystore, password)).await
}

// ---- the validator's own operations: the desktop only ------------------------------------------

/// Builds the resignation of a held key's account, a validator (`temporary`, `permanent` or
/// `revoke`), and previews it. Desktop only.
#[cfg(desktop)]
#[command]
pub(crate) async fn id_draft_validator_resign<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    kind: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_validator_resign(&state, &page, link, key, &kind, memo.as_deref()).await
}

/// Builds a validator's reward-sharing declaration and previews it. Desktop only.
#[cfg(desktop)]
#[command]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn id_draft_share_declare<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    share_basis_points: u16,
    interval_days: u8,
    payout: String,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_share_declare(
        &state,
        &page,
        link,
        key,
        share_basis_points,
        interval_days,
        &payout,
        memo.as_deref(),
    )
    .await
}

/// Builds the registration of a held key's account as a validator, with the held keys
/// `consensus_key` and `node_key`, and previews it. Desktop only.
#[cfg(desktop)]
#[command]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn id_draft_validator_register<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    name: Option<String>,
    consensus_key: u64,
    node_key: u64,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_validator_register(
        &state,
        &page,
        link,
        key,
        name.as_deref(),
        consensus_key,
        node_key,
        memo.as_deref(),
    )
    .await
}

/// Builds the update of a validator's `consensus` or `node` key to the held key `new_key`, and
/// previews it. Desktop only.
#[cfg(desktop)]
#[command]
pub(crate) async fn id_draft_validator_update<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Iceroot>,
    link: u64,
    key: u64,
    slot: String,
    new_key: u64,
    memo: Option<String>,
) -> Result<DraftInfo> {
    let page = page_of(&state, &webview);
    id::draft_validator_update(&state, &page, link, key, &slot, new_key, memo.as_deref()).await
}
