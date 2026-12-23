//! The work of the ID chain commands: post-quantum keys that stay here, transactions (a transfer,
//! a burn, a vote, a name registration and a name claim, the operations of the asset group and,
//! on the desktop only, a validator's own) built and previewed from the unsigned
//! bytes, signed here and sent to the profile's relay, and a holder's name authorization previewed
//! and signed for its claimant.
//!
//! The commands in [`crate::commands`] are thin: each reads its arguments and calls one function
//! of this module with the plugin's state and the page it was called from, so a native test calls
//! exactly the code a webview reaches.
//!
//! What crosses to the page is a handle (a number), an address, a public key, an id and display
//! text. A phrase or password comes in as a [`Secret`] and is wiped when the call ends; a signing
//! payload, a signature and a witness never go out: the page cannot ask for them, and the
//! summary of a signed transaction is built without them.
//!
//! The preview rule: the page shows what [`Draft::preview`] wrote from the unsigned transaction,
//! and [`sign`] signs only the draft that preview came from, then reads the signed bytes back with
//! the node's decoder and refuses (`PreviewMismatch`) when the id, the operation, the sender, the
//! nonce, the fee or the memo differ from what the holder was shown.

use iceroot_sdk::Profile;
use iceroot_sdk_bindings::id::build::{Authorization, Builder, Draft};
use iceroot_sdk_bindings::id::hex_encode;
use iceroot_sdk_bindings::id::keys::IdKey;
use iceroot_sdk_bindings::id::offer::{self, Offer, SignedOffer};
use iceroot_sdk_bindings::id::signer;
use iceroot_sdk_bindings::id::signing::sign_checked;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::codec::Secret;
use crate::error::{Error, Result};
use crate::link::{self, Link, hrp_of};
use crate::state::{HeldDraft, HeldSigned, HeldSigner, Iceroot, Page, Pending};

/// A key the plugin holds, as the page sees it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyInfo {
    pub(crate) key: u64,
    pub(crate) address: String,
    pub(crate) public_key: String,
}

/// A draft the plugin holds and what the holder is to be shown before confirming it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DraftInfo {
    pub(crate) draft: u64,
    /// JSON: `{ id, kind, sender, nonce, fee, feeFloor, memo, operation, network, chainId }`,
    /// amounts in base units as decimal strings.
    pub(crate) preview: String,
    /// For an asset creation, the id the new asset will have (64 hexadecimal digits).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) created_asset: Option<String>,
    /// For a time-locked transfer and a hash lock, the ids of the locks it opens, which a claim
    /// or a refund names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) escrow_ids: Option<Vec<String>>,
}

/// A transaction signed here.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignedInfo {
    pub(crate) signed: u64,
    pub(crate) id: String,
    /// The decoded signed bytes, in JSON (`Signed.summary`): no signature in it.
    pub(crate) summary: String,
}

/// The node's answer to a submission.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubmitInfo {
    pub(crate) id: String,
    /// Whether this call also passed the transaction on to peers (`false` when the relay did not
    /// forward it or already had it in its pool or in the chain).
    pub(crate) broadcast: bool,
}

/// A ROOT amount in both of its texts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AmountInfo {
    /// Base units as decimal digits: what a transfer's `outputs` carry.
    pub(crate) base_units: String,
    /// The amount as ROOT, without trailing zeros: what the holder reads.
    pub(crate) display: String,
}

/// The amount of the ROOT text `text` (at most 18 decimals; the most is 2^128 - 1 base units).
pub(crate) fn amount_parse(text: &str) -> Result<AmountInfo> {
    let amount = iceroot_sdk_id::amount::parse_root(text)
        .map_err(iceroot_sdk_bindings::BindingError::from)?;
    Ok(AmountInfo {
        base_units: iceroot_sdk_id::amount::base_units_text(amount),
        display: iceroot_sdk_id::amount::format_root(amount, Default::default()),
    })
}

/// The ROOT text of the base-unit text `base_units`.
pub(crate) fn amount_format(base_units: &str) -> Result<String> {
    let amount = iceroot_sdk_id::amount::parse_base_units(base_units)
        .map_err(iceroot_sdk_bindings::BindingError::from)?;
    Ok(iceroot_sdk_id::amount::format_root(
        amount,
        Default::default(),
    ))
}

pub(crate) fn hold_key(
    state: &Iceroot,
    page: &Page,
    key: IdKey,
    profile: &Profile,
) -> Result<KeyInfo> {
    let hrp = hrp_of(profile)?;
    let address = key.address(hrp)?;
    let public_key = hex_encode(&key.public_key()?);
    Ok(KeyInfo {
        key: state.add_id_key_for(page, key, crate::link::profile_tag(profile))?,
        address,
        public_key,
    })
}

/// The account at `account` and `index` of a recovery phrase, held by the plugin. This creates an
/// account from a phrase `phrase_generate` made and the holder wrote down, and imports one the
/// holder typed. The phrase is wiped when the call ends. No BIP39 passphrase is used.
pub(crate) fn key_from_phrase(
    state: &Iceroot,
    page: &Page,
    profile: &Profile,
    mut phrase: Secret,
    account: u32,
    index: u32,
) -> Result<KeyInfo> {
    let key = IdKey::from_phrase_secrets(profile, phrase.bytes_mut(), account, index, &mut [])?;
    hold_key(state, page, key, profile)
}

/// The key at `account` and `index` of the phrase a keystore holds, opened with `password` (kind
/// 1, Argon2id): the phrase is made and wiped inside this call, and only the key comes out, to be
/// held with [`hold_key`]. `max_memory_kib` lowers the memory the keystore may ask for. The key
/// derivation is slow on purpose: call this off the async runtime.
pub(crate) fn derive_from_keystore(
    profile: &Profile,
    keystore: &[u8],
    mut password: Secret,
    account: u32,
    index: u32,
    max_memory_kib: Option<u32>,
) -> Result<IdKey> {
    Ok(IdKey::from_keystore(
        profile,
        keystore,
        password.bytes_mut(),
        account,
        index,
        &mut [],
        max_memory_kib,
    )?)
}

/// The address (with the prefix `hrp`) and public key of a held key.
pub(crate) fn key_info(
    state: &Iceroot,
    label: &str,
    key: u64,
    hrp: &str,
) -> Result<(String, String)> {
    let hrp = iceroot_sdk_bindings::id::parse_hrp(hrp)?;
    // A signer answers its account's address and the public key of its first member.
    state.with_signing(label, key, |address, keys| {
        let (_, first) = keys.first().ok_or_else(Error::key_released)?;
        let address = match address {
            Some(address) => address.to_owned(),
            None => first.address(hrp)?,
        };
        Ok((address, hex_encode(&first.public_key()?)))
    })
}

/// An account's signer as the page sees it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SignerInfo {
    /// The number to use in place of a key's number in the drafts, offers and authorizations of
    /// the account.
    pub(crate) key: u64,
    /// The account's own address: the sender, whichever key signs.
    pub(crate) address: String,
    /// The members that sign, in increasing order.
    pub(crate) members: Vec<u8>,
    /// The account's state: `none`, `key`, `key_and_second` or `multisig`.
    pub(crate) state: String,
    /// The record's confirmed nonce, a decimal string, or `null` when the details state none: the
    /// nonce an offer of the account names.
    pub(crate) confirmed_nonce: Option<String>,
}

/// Makes the signer of an account from its record (`details`, the decoded `accountDetails`
/// answer, which the page reads) and the held keys `keys`: the sender is the account's own
/// address, and the keys that sign are the ones the record names (the account key after a
/// rotation, both keys of an account with a second key, a threshold of a multisig account's
/// members). `BuildRefused` (problem `missing-signers`) when the keys held are not those the
/// record names. The keys must be plain keys opened for the link's profile. The record is the
/// confirmed one: after a key operation, read it again once it is confirmed.
pub(crate) fn account_signer(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    details: &str,
    keys: &[u64],
) -> Result<SignerInfo> {
    let link = state.link(&page.label, link_number)?;
    if link.pin.is_none() {
        return Err(Error::coded(
            "ChainNotPinned",
            "the network's chain is not pinned: connect to it and confirm its chain first",
        ));
    }
    let plan = state.with(&page.label, |handles| {
        let mut candidates: Vec<(u64, &IdKey)> = Vec::new();
        for number in keys {
            // A key named twice is one key; a signer is not a key.
            if candidates.iter().any(|(held, _)| held == number) {
                continue;
            }
            let key = handles
                .id_keys
                .get(number)
                .ok_or_else(Error::key_released)?;
            if handles.key_tags.get(number).map_or("", String::as_str) != link.tag {
                return Err(Error::coded(
                    "InvalidProfile",
                    "this key was not opened for this network's profile",
                ));
            }
            candidates.push((*number, key));
        }
        Ok(signer::plan(details, link.hrp, &candidates)?)
    })?;
    let members = plan.member_numbers();
    let number = state.add_signer(
        page,
        HeldSigner {
            address: plan.address.clone(),
            members: plan.members,
            tag: link.tag.clone(),
        },
    )?;
    Ok(SignerInfo {
        key: number,
        address: plan.address,
        members,
        state: plan.state,
        confirmed_nonce: plan.confirmed_nonce.map(|nonce| nonce.to_string()),
    })
}

/// The link on which `key` builds a transaction for `page`, and the key's address there: the
/// chain must be pinned, and the key opened for the link's profile.
fn link_for(state: &Iceroot, page: &Page, link_number: u64, key: u64) -> Result<(Link, String)> {
    let link = state.link(&page.label, link_number)?;
    // A transaction is built only on the chain the holder pinned: the preview names that chain, not
    // the one the relay says it is.
    if link.pin.is_none() {
        return Err(Error::coded(
            "ChainNotPinned",
            "the network's chain is not pinned: connect to it and confirm its chain first",
        ));
    }
    // The key and the link must come from the same profile: a key opened for one wallet is never
    // used on the relay of another.
    if state.key_tag(&page.label, key)? != link.tag {
        return Err(Error::coded(
            "InvalidProfile",
            "this key was not opened for this network's profile",
        ));
    }
    // The account's own address for a signer, the key's for a key alone.
    let sender = state.with_signing(&page.label, key, |address, keys| match address {
        Some(address) => Ok(address.to_owned()),
        None => {
            let (_, key) = keys.first().ok_or_else(Error::key_released)?;
            Ok(key.address(link.hrp)?)
        }
    })?;
    Ok((link, sender))
}

/// Holds `pending` with its `preview` for `page` and answers its number and the preview's text.
fn hold(
    state: &Iceroot,
    page: &Page,
    link: &Link,
    link_number: u64,
    key: u64,
    pending: Pending,
    preview: Value,
) -> Result<DraftInfo> {
    let text = preview.to_string();
    let number = state.add_draft(
        page,
        HeldDraft {
            pending,
            key,
            chain: link.chain.clone(),
            link: link_number,
            preview,
        },
    )?;
    Ok(DraftInfo {
        draft: number,
        preview: text,
        created_asset: None,
        escrow_ids: None,
    })
}

/// How a draft's builder is set up besides the sender, the nonce and the memo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Milestone {
    /// The builder's own rules (a transfer of ROOT, a burn, a vote).
    Builder,
    /// The rules the milestone of the relay's configuration states (a name).
    Relay,
}

/// Builds a transaction of the held key's account with `make`: reads the account's next nonce
/// (pending transactions counted) and the next block's fee floor from the link's relay, builds the
/// transaction at the floor, and previews it. `memo` is at most 255 bytes.
async fn draft_with(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    memo: Option<&str>,
    milestone: Milestone,
    make: impl FnOnce(&Builder, &Link) -> Result<Draft>,
) -> Result<DraftInfo> {
    let (link, sender) = link_for(state, page, link_number, key)?;
    let nonce = link.next_nonce(&sender).await?;
    let fees = link.next_block_fees().await?;
    let facts = match milestone {
        Milestone::Builder => None,
        Milestone::Relay => Some(link.milestone_facts().await?),
    };
    // The memo, and the members that sign when they are not the account key alone: the fee is
    // worked out for exactly these witness entries.
    let members = state.with_signing(&page.label, key, |_, keys| {
        Ok(keys.iter().map(|(member, _)| *member).collect::<Vec<u8>>())
    })?;
    let mut options = Map::new();
    if let Some(memo) = memo {
        options.insert("memo".to_owned(), json!(memo));
    }
    if members != [0] {
        options.insert("signers".to_owned(), json!(members));
    }
    let options = match options.is_empty() {
        true => String::new(),
        false => Value::Object(options).to_string(),
    };
    let mut builder = Builder::new(&link.chain, &fees, &sender, &nonce.to_string(), &options)?;
    if let Some(facts) = facts {
        builder = builder.with_milestone(facts)?;
    }
    let draft = make(&builder, &link)?;
    let preview = state.with_signing(&page.label, key, |_, keys| {
        preview_of(&draft, &link, first_key(keys))
    })?;
    // What the transaction will make, known before it is signed: the id of a new asset, the ids
    // of the locks it opens.
    let created_asset = draft.created_asset();
    let escrow_ids: Vec<String> = serde_json::from_str(&draft.escrow_ids()).unwrap_or_default();
    let mut info = hold(
        state,
        page,
        &link,
        link_number,
        key,
        Pending::Transaction(Box::new(draft)),
        preview,
    )?;
    info.created_asset = created_asset;
    info.escrow_ids = (!escrow_ids.is_empty()).then_some(escrow_ids);
    Ok(info)
}

/// The refusals the node would give at submit that a wallet can know before it builds anything:
/// a time-locked entry below the network's minimum for the asset, a hash lock that expires too
/// soon, a swap of an offer that has expired. Each reads the network's rules from the link's
/// relay (the milestone's facts and, where the height counts, the next block's height) and
/// builds and holds nothing. They answer nothing when the check holds and `BuildRefused` when it
/// does not.
pub(crate) async fn check_time_lock_minimum(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    decimals: u8,
    entries: &str,
) -> Result<()> {
    let (link, sender) = link_for(state, page, link_number, key)?;
    let builder = check_builder(&link, &sender).await?;
    Ok(builder.check_time_lock_minimum(decimals, entries)?)
}

/// Whether a hash lock may expire at `expiry_height`, as the next block (read from the relay)
/// would judge it. See [`check_time_lock_minimum`].
pub(crate) async fn check_htlc_expiry(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    expiry_height: u32,
) -> Result<()> {
    let (link, sender) = link_for(state, page, link_number, key)?;
    let builder = check_builder(&link, &sender).await?;
    let (_, next_height) = link.account_facts(&sender).await?;
    Ok(builder.check_htlc_expiry(&next_height.to_string(), expiry_height)?)
}

/// Whether a swap's offer, which expires at `expiry_height`, is still open at the next block (read
/// from the relay). See [`check_time_lock_minimum`].
pub(crate) async fn check_offer_expiry(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    expiry_height: u32,
) -> Result<()> {
    let (link, sender) = link_for(state, page, link_number, key)?;
    let (_, next_height) = link.account_facts(&sender).await?;
    Ok(Builder::check_offer_expiry(
        &next_height.to_string(),
        expiry_height,
    )?)
}

/// Whether a burn of `amount` of `asset` meets the network's minimum (`burn.minimumAmount`, read
/// from the relay's configuration; only a burn of ROOT has one). See [`check_time_lock_minimum`].
pub(crate) async fn check_burn_minimum(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    amount: &str,
) -> Result<()> {
    let (link, sender) = link_for(state, page, link_number, key)?;
    let builder = check_builder(&link, &sender).await?;
    Ok(builder.check_burn_minimum(asset, amount)?)
}

/// A builder under the milestone the link's relay states, for a check that builds nothing.
async fn check_builder(link: &Link, sender: &str) -> Result<Builder> {
    let fees = link.next_block_fees().await?;
    let facts = link.milestone_facts().await?;
    Ok(Builder::new(&link.chain, &fees, sender, "2", "")?.with_milestone(facts)?)
}

/// Builds a transfer of ROOT from the held key's account and previews it. `outputs` is JSON,
/// `[{ address, amount }]` with amounts as decimal strings of base units. See [`draft_with`].
pub(crate) async fn draft_transfer(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    outputs: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| Ok(builder.transfer(outputs)?),
    )
    .await
}

/// Builds a transfer of the asset `asset` (its id, 64 lower-case hexadecimal digits) and previews
/// it, the asset named in the preview's operation. Another asset than ROOT is built only when the
/// milestone the relay's configuration states has the asset release on. See [`draft_with`].
pub(crate) async fn draft_asset_transfer(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    outputs: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.transfer_asset(asset, outputs)?),
    )
    .await
}

/// Builds and previews a native asset (`spec` is JSON `{ name, symbol, decimals, supply, metadata?, distribution? }`); the answer also holds `createdAsset`, the id the asset will have. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_asset_create(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    spec: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.asset_create(spec)?),
    )
    .await
}

/// Builds and previews the pointer to the hosted document of `asset` (`metadata` is JSON `{ uri, contentHash }`, or `null` to remove it). Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_asset_metadata_update(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    metadata: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.asset_metadata_update(asset, metadata)?),
    )
    .await
}

/// Builds and previews the offer of the authority of `asset` to `holder` (address text). Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_authority_propose(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    holder: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.authority_propose(asset, holder)?),
    )
    .await
}

/// Builds and previews the acceptance of the authority of `asset` that was proposed to the held key's account. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_authority_accept(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.authority_accept(asset)?),
    )
    .await
}

/// Builds and previews the withdrawal of the pending proposal of the authority of `asset`. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_authority_cancel(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.authority_cancel(asset)?),
    )
    .await
}

/// Builds and previews the renouncement of the authority of `asset`, for good. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_authority_renounce(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.authority_renounce(asset)?),
    )
    .await
}

/// Builds the registration of the held key `second_key` as the second key of the held key's
/// account, with its proof of possession made here, and previews it. From the next transaction on,
/// every transaction of the account needs both keys' signatures. See [`draft_with`].
pub(crate) async fn draft_second_key_register(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    second_key: u64,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| {
            let proven = state.with_id_key(&page.label, second_key, |held| {
                Ok(builder.prove("second", held)?)
            })?;
            Ok(builder.second_key_register(&proven)?)
        },
    )
    .await
}

/// Builds the replacement of the `account` key or the `second` key of the held key's account by
/// the held key `new_key`, with its proof of possession made here, and previews it. See
/// [`draft_with`].
pub(crate) async fn draft_key_rotate(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    target: &str,
    new_key: u64,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| {
            // The proof is made for the target's role; any other target is refused.
            let role = match target {
                "account" | "second" => target,
                _ => {
                    return Err(Error::from(iceroot_sdk_bindings::BindingError::argument(
                        "a rotation target is \"account\" or \"second\"",
                    )));
                }
            };
            let proven =
                state.with_id_key(&page.label, new_key, |held| Ok(builder.prove(role, held)?))?;
            Ok(builder.key_rotate(target, &proven)?)
        },
    )
    .await
}

/// Builds the conversion of the held key's account to `threshold` of `members` (a JSON array of 2
/// to 5 public keys in hexadecimal text, in the member numbering) and previews it. See
/// [`draft_with`].
pub(crate) async fn draft_multisig_register(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    threshold: u8,
    members: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| Ok(builder.multisig_register(threshold, members)?),
    )
    .await
}

/// Builds and previews a burn of `amount` base units of `asset`. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_burn_asset(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    amount: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.burn_asset(asset, amount)?),
    )
    .await
}

/// Builds and previews the exit of `amount` base units of `asset` from this chain; the memo names the destination and is required. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_asset_exit(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    amount: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.asset_exit(asset, amount)?),
    )
    .await
}

/// Builds and previews a time-locked transfer of `asset` (`entries` is JSON `[{ address, amount, unlockSlot }]`); the answer also holds `escrowIds`, the id of each entry's lock. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_time_lock_transfer(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    entries: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.time_lock_transfer(asset, entries)?),
    )
    .await
}

/// Builds and previews the claim of time-locked entries of `asset` (`ids` is JSON `[lock id]`). Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_time_lock_claim(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    ids: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.time_lock_claim(asset, ids)?),
    )
    .await
}

/// Builds and previews a hash time-locked transfer of `amount` of `asset` to `recipient`; the answer also holds `escrowIds`, the one id of the lock. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn draft_htlc_lock(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    recipient: &str,
    amount: &str,
    hash_lock: &str,
    expiry_height: u32,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.htlc_lock(asset, recipient, amount, hash_lock, expiry_height)?),
    )
    .await
}

/// Builds and previews the claim of the hash lock `lock_id` with `secret` (the claim makes the secret public). Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn draft_htlc_claim(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    lock_id: &str,
    secret: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.htlc_claim(asset, lock_id, secret)?),
    )
    .await
}

/// Builds and previews the refund of the hash lock `lock_id` to its sender, once its expiry is final. Built only where the milestone the relay's configuration states has
/// the operation's switch on. See [`draft_with`].
pub(crate) async fn draft_htlc_refund(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    asset: &str,
    lock_id: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.htlc_refund(asset, lock_id)?),
    )
    .await
}

/// Builds and previews the swap that takes the maker's offer file `offer_file` (a file the maker's
/// wallet made with `id_offer_sign`). The taker is the held key's account; the maker cannot be
/// the taker. Built only where the milestone has swaps on. See [`draft_with`].
pub(crate) async fn draft_swap(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    offer_file: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, link| Ok(builder.swap(&SignedOffer::from_file(&link.chain, offer_file)?)?),
    )
    .await
}

/// Prepares the offer of the held key's account as a swap maker: `terms` is JSON `{ give: { asset,
/// amount }, want: { asset, amount }, expiryHeight, makerNonce }` (the maker is the held key's
/// account), previewed from the offer itself. Nothing is signed until [`sign_offer`]. The offer
/// holds only while the maker's nonce is `makerNonce`: any transaction of the maker that confirms
/// cancels it. `makerNonce` is the maker's **confirmed** nonce (`nonce` of the account's details),
/// not the nonce of its next transaction, which is one more and which the node refuses at the swap
/// (`offer_nonce_mismatch`). Leave it out and the plugin reads the confirmed nonce from the link's
/// relay, so an offer made from the terms alone holds. A maker with a transaction in the relay's
/// pool should wait for it: its confirmation raises the nonce and cancels the offer.
pub(crate) async fn draft_offer(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    terms: &str,
) -> Result<DraftInfo> {
    let (link, sender) = link_for(state, page, link_number, key)?;
    let mut object: Map<String, Value> = serde_json::from_str(terms)
        .map_err(|error| Error::argument(format!("the offer is not JSON: {error}")))?;
    if object.contains_key("maker") {
        return Err(Error::argument(
            "the maker of an offer is the held key's account: leave it out",
        ));
    }
    if !object.contains_key("makerNonce") {
        let (nonce, _) = link.account_facts(&sender).await?;
        object.insert("makerNonce".to_owned(), json!(nonce.to_string()));
    }
    object.insert("maker".to_owned(), json!(sender));
    let offer = Offer::new(&link.chain, &Value::Object(object).to_string())?;
    let preview = chain_preview(&offer.preview(), &link)?;
    hold(
        state,
        page,
        &link,
        link_number,
        key,
        Pending::Offer(Box::new(offer)),
        preview,
    )
}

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

/// An offer signed here, as the taker's wallet takes it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OfferInfo {
    /// The offer file: sorted-key JSON the taker's `id_draft_swap` reads.
    pub(crate) offer: String,
}

/// Signs the offer the maker confirmed with the key it was made for, as member 0. The draft is
/// spent. Refuses (`PreviewMismatch`) when the offer no longer reads as its preview. `carry_key` is
/// for a maker whose account has never sent a transaction.
pub(crate) fn sign_offer(
    state: &Iceroot,
    page: &Page,
    draft: u64,
    carry_key: bool,
) -> Result<OfferInfo> {
    let offer = state.with(&page.label, |handles| {
        let held = handles.drafts.get(&draft).ok_or_else(Error::key_released)?;
        let Pending::Offer(offer) = &held.pending else {
            return Err(Error::argument(
                "this draft is not an offer: a transaction is signed by id_draft_sign",
            ));
        };
        let again: Value = serde_json::from_str(&offer.preview())
            .map_err(|_| Error::coded("BadResponse", "the preview could not be read"))?;
        if OFFER_SHARED
            .iter()
            .any(|member| again.get(member) != held.preview.get(member))
        {
            return Err(Error::coded(
                "PreviewMismatch",
                "the offer is not the one that was shown: nothing was signed",
            ));
        }
        let (_, signers) = handles.signing(held.key)?;
        let file = offer
            .sign(&signers, carry_key)
            .map_err(Error::from)?
            .to_file();
        handles.drafts.remove(&draft);
        Ok::<_, Error>(file)
    })?;
    state.deliver(page, OfferInfo { offer })
}

/// What an offer file says, in JSON `{ id, maker, give, want, expiryHeight, makerNonce, signers,
/// carriedKey }`, read for the link's chain. The file's signatures are not checked here.
pub(crate) fn read_offer(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    offer_file: &str,
) -> Result<String> {
    let link = state.link(&page.label, link_number)?;
    Ok(SignedOffer::from_file(&link.chain, offer_file)?.summary())
}

/// A new random secret for a hash lock, 64 hexadecimal digits. The application keeps it in its
/// sealed storage until the claim and shows it to nobody before.
pub(crate) fn htlc_secret_new() -> Result<String> {
    Ok(offer::new_secret()?)
}

/// The hash lock of `secret` (64 hexadecimal digits), 64 hexadecimal digits.
pub(crate) fn htlc_hash_lock(secret: &str) -> Result<String> {
    Ok(offer::hash_lock(secret)?)
}

/// Builds a burn of `amount` (base units as a decimal string) of ROOT and previews it. A burn below
/// the network's minimum (`burn.minimumAmount`, from the relay's configuration) builds nothing:
/// `BuildRefused`, problem `burn-below-minimum`. See [`draft_with`].
pub(crate) async fn draft_burn(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    amount: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.burn(amount)?),
    )
    .await
}

/// Builds the account's vote and previews it: `entries` is JSON `[{ validator, basisPoints }]`,
/// 20 to 53 validators summing to 10,000 basis points; `[]` withdraws the vote. See
/// [`draft_with`].
pub(crate) async fn draft_vote(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    entries: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| Ok(builder.vote(entries)?),
    )
    .await
}

/// Builds the registration of `name` and previews it, judged by the name lists of the milestone
/// the relay's configuration states. See [`draft_with`].
pub(crate) async fn draft_name_register(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    name: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| Ok(builder.name_register(name)?),
    )
    .await
}

/// Builds the claim of the name `authorization` (JSON `{ name, holder, claimant, holderNonce,
/// expiry, entries }`, as [`sign_name_authorization`] answers it on the holder's side) gives the
/// held key's account, and previews it. The claim is the account's first transaction. The
/// holder's confirmed nonce and the next block's height are read from the relay: a stale or
/// expired authorization is refused here. See [`draft_with`].
pub(crate) async fn draft_name_claim(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    authorization: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    let link = state.link(&page.label, link_number)?;
    let authorization = Authorization::from_json(&link.chain, authorization)?;
    let (holder_nonce, next_height) = link
        .account_facts(&authorization.holder(&link.chain))
        .await?;
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Relay,
        |builder, _| {
            Ok(builder.name_claim(
                &authorization,
                &holder_nonce.to_string(),
                &next_height.to_string(),
            )?)
        },
    )
    .await
}

/// Prepares the held key's account's permission for `claimant` (address text) to claim its name
/// `name`, void from the height `expiry`, and previews it. It is bound to the account's confirmed
/// nonce, read from the relay. Nothing is signed until [`sign_name_authorization`].
pub(crate) async fn draft_name_authorization(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    name: &str,
    claimant: &str,
    expiry: u32,
) -> Result<DraftInfo> {
    let (link, holder) = link_for(state, page, link_number, key)?;
    let (holder_nonce, _) = link.account_facts(&holder).await?;
    let authorization = Authorization::new(
        &link.chain,
        name,
        &holder,
        claimant,
        &holder_nonce.to_string(),
        expiry,
    )?;
    let preview = chain_preview(&authorization.preview(&link.chain), &link)?;
    hold(
        state,
        page,
        &link,
        link_number,
        key,
        Pending::Authorization(Box::new(authorization)),
        preview,
    )
}

// ---- the validator's own operations: the desktop only ------------------------------------------
//
// Phones and the browser do not register, update, resign or revoke a validator and do not declare
// a reward share: these functions, their commands and their handler entries exist only where
// `cfg(desktop)` holds. Voting is not among them and is on every platform.

/// Builds the resignation of the held key's account, a validator: `kind` is `temporary`,
/// `permanent` or `revoke` (take back a temporary resignation). The fee is 0. See [`draft_with`].
#[cfg(desktop)]
pub(crate) async fn draft_validator_resign(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    kind: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| Ok(builder.validator_resign(kind)?),
    )
    .await
}

/// Builds the declaration of the validator's reward sharing: `share_basis_points` 0 to 10,000,
/// `interval_days` 1 or 7, paid from `payout` (address text). See [`draft_with`].
#[cfg(desktop)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn draft_share_declare(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    share_basis_points: u16,
    interval_days: u8,
    payout: &str,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| Ok(builder.share_declare(share_basis_points, interval_days, payout)?),
    )
    .await
}

/// Builds the registration of the held key's account as a validator, with `name` (or none) and
/// the held keys `consensus_key` and `node_key`, each proving its possession for its role. See
/// [`draft_with`].
#[cfg(desktop)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn draft_validator_register(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    name: Option<&str>,
    consensus_key: u64,
    node_key: u64,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| {
            let consensus = state.with_id_key(&page.label, consensus_key, |held| {
                Ok(builder.prove("consensus", held)?)
            })?;
            let node = state.with_id_key(&page.label, node_key, |held| {
                Ok(builder.prove("node", held)?)
            })?;
            Ok(builder.validator_register(name, &consensus, &node)?)
        },
    )
    .await
}

/// Builds the update of one key of the held key's account, a validator: `slot` is `consensus` or
/// `node` and `new_key` the held key that takes its place, proving its possession. See
/// [`draft_with`].
#[cfg(desktop)]
pub(crate) async fn draft_validator_update(
    state: &Iceroot,
    page: &Page,
    link_number: u64,
    key: u64,
    slot: &str,
    new_key: u64,
    memo: Option<&str>,
) -> Result<DraftInfo> {
    draft_with(
        state,
        page,
        link_number,
        key,
        memo,
        Milestone::Builder,
        |builder, _| {
            let proven =
                state.with_id_key(&page.label, new_key, |held| Ok(builder.prove(slot, held)?))?;
            Ok(builder.validator_update(slot, &proven)?)
        },
    )
    .await
}

/// The key of member 0, which the first transaction of an account carries.
fn first_key<'a>(keys: &[(u8, &'a IdKey)]) -> Option<&'a IdKey> {
    keys.iter()
        .find_map(|(member, key)| (*member == 0).then_some(*key))
}

fn preview_of(draft: &Draft, link: &Link, key: Option<&IdKey>) -> Result<Value> {
    chain_preview(&draft.preview_for(link.hrp.as_str(), key)?, link)
}

/// The preview `text` with the chain the profile pins.
fn chain_preview(text: &str, link: &Link) -> Result<Value> {
    let mut preview: Map<String, Value> = serde_json::from_str(text)
        .map_err(|_| Error::coded("BadResponse", "the preview could not be read"))?;
    // The chain the preview names is the profile's pin (checked against the relay when the link
    // opened), never a value the relay or the page gave for this draft.
    let (chain_id, genesis) = link
        .pin
        .ok_or_else(|| Error::coded("ChainNotPinned", "the network's chain is not pinned"))?;
    preview.insert("network".to_owned(), json!(link.network));
    preview.insert("chainId".to_owned(), json!(chain_id.to_string()));
    preview.insert("genesisHash".to_owned(), json!(hex_encode(&genesis)));
    Ok(Value::Object(preview))
}

/// Signs the draft with the key it was made for, after the holder confirmed its preview, and
/// holds the signed transaction. The check for room, the removal of the draft and the insertion
/// of the signed transaction happen as one step: when the table of signed transactions is full,
/// nothing is signed and the draft stays held. Refuses (`PreviewMismatch`) when the signed bytes
/// do not read back as what the preview said, and (`InvalidSignature`) when the signature does
/// not verify.
pub(crate) fn sign(state: &Iceroot, page: &Page, draft: u64) -> Result<SignedInfo> {
    state.with(&page.label, |handles| {
        if !handles.is_current(page) {
            return Err(Error::key_released());
        }
        let held = handles.drafts.get(&draft).ok_or_else(Error::key_released)?;
        let Pending::Transaction(transaction) = &held.pending else {
            return Err(Error::argument(
                "this draft is not a transaction: a name authorization is signed by id_name_authorization_sign, an offer by id_offer_sign",
            ));
        };
        handles.room_for_signed()?;
        let (_, signers) = handles.signing(held.key)?;
        let (signed, read) =
            sign_checked(transaction, &signers, &held.chain, &held.preview).map_err(Error::from)?;
        let link = held.link;
        let id = signed.id();
        let number = state.next_id();
        handles.drafts.remove(&draft);
        drop(handles.signed.insert(number, HeldSigned { signed, link, unsettled: false }));
        Ok(SignedInfo {
            signed: number,
            id,
            summary: read.to_string(),
        })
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

/// A name authorization signed here, as the claimant's wallet takes it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AuthorizationInfo {
    /// JSON `{ name, holder, claimant, holderNonce, expiry, entries }`: the entry's signature is
    /// meant for the claimant, like a message signature for a website.
    pub(crate) authorization: String,
}

/// Signs the name authorization the holder confirmed with the key it was made for, as member 0.
/// The draft is spent. Refuses (`PreviewMismatch`) when the authorization no longer reads as its
/// preview.
pub(crate) fn sign_name_authorization(
    state: &Iceroot,
    page: &Page,
    draft: u64,
) -> Result<AuthorizationInfo> {
    let authorization = state.with(&page.label, |handles| {
        let held = handles.drafts.get(&draft).ok_or_else(Error::key_released)?;
        let Pending::Authorization(authorization) = &held.pending else {
            return Err(Error::argument(
                "this draft is not a name authorization: a transaction is signed by id_draft_sign",
            ));
        };
        // The preview is written again from the authorization and must still be the one shown.
        let again: Value = serde_json::from_str(&authorization.preview(&held.chain))
            .map_err(|_| Error::coded("BadResponse", "the preview could not be read"))?;
        if AUTHORIZATION_SHARED
            .iter()
            .any(|member| again.get(member) != held.preview.get(member))
        {
            return Err(Error::coded(
                "PreviewMismatch",
                "the authorization is not the one that was shown: nothing was signed",
            ));
        }
        let (_, signers) = handles.signing(held.key)?;
        let signed = authorization
            .sign(&signers)
            .map_err(Error::from)?
            .to_json(&held.chain);
        handles.drafts.remove(&draft);
        Ok::<_, Error>(signed)
    })?;
    state.deliver(page, AuthorizationInfo { authorization })
}

/// Sends the signed transaction to its link's relay. On admission, or when the relay answers
/// `already_in_pool` or `already_confirmed` naming this transaction, the call succeeds
/// (`broadcast` is `false` when already known) and the signed transaction is spent; on any failure
/// it is kept, so the holder can send the same bytes again (a transaction the node already has is
/// never applied twice).
pub(crate) async fn submit(state: &Iceroot, page: &Page, signed: u64) -> Result<SubmitInfo> {
    let (bytes, id, link) = state.with(&page.label, |handles| {
        handles
            .signed
            .get(&signed)
            .map(|held| (held.signed.bytes(), held.signed.id(), held.link))
            .ok_or_else(Error::key_released)
    })?;
    let link = state.link(&page.label, link)?;
    // The relay is asked who it is once more before it gets a transaction: the signed bytes stay
    // held when it answers as another chain.
    // The send holds a switch that a lock turns on, so a lock that runs while the relay is asked, or
    // while a request waits or is retried, stops it: nothing is sent after the lock. The switch is
    // registered together with the check that the signed transaction is still held.
    let cancel = state.begin_send(page, signed)?;
    let sent = cancel
        .run(async {
            link.recheck().await.map_err(|error| (false, error))?;
            link.submit(&bytes, &id)
                .await
                .map_err(|error| (true, error))
        })
        .await;
    state.end_send(&page.label, signed);
    let broadcast = match sent {
        Some(Ok(broadcast)) => broadcast,
        Some(Err((false, error))) => return Err(error),
        Some(Err((true, error))) => return Err(state.settle_send(&page.label, signed, error)),
        None => {
            return Err(iceroot_sdk_bindings::BindingError::with_details(
                "KeyReleased",
                "the wallet was locked while the transaction was being sent: it may have reached the node, so check the activity before sending again",
                json!({ "maybeSent": true }),
            )
            .into());
        }
    };
    // A lock that ran after the reply but before this point has released the transaction already.
    state.release_signed(&page.label, signed);
    Ok(SubmitInfo { id, broadcast })
}

/// The next nonce of `address` at the link's relay, pending transactions counted.
pub(crate) async fn pending_nonce(
    state: &Iceroot,
    label: &str,
    link: u64,
    address: &str,
) -> Result<String> {
    let link = state.link(label, link)?;
    let address = link.chain.parse_address(address)?;
    let address = link.chain.address_text(&address)?;
    Ok(link.next_nonce(&address).await?.to_string())
}

/// Opens a link to the profile's relay; see [`link::open`].
pub(crate) async fn link_open(
    state: &Iceroot,
    page: &Page,
    profile: &Profile,
) -> Result<link::LinkInfo> {
    link::open(state, page, profile).await
}
