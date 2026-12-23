//! The plugin's link to a profile's relay: the one place the plugin talks to a node.
//!
//! A link is opened for a profile, to the first relay the profile names and to no other address:
//! the client is made with that relay alone, so a request for any other host is refused before it
//! leaves, and it never follows a redirect. The relay is held to the profile's chain (its chain
//! id and genesis hash, whichever the profile pins; a profile that pins neither pins by the first
//! relay, and the link says what it found so the application can keep it). A relay of another
//! chain is refused with `WrongChain`; nothing is read from it and nothing is sent.
//!
//! Everything a link sends is a read of an account's nonce, the next block's fees and the relay's
//! configuration, and the submission of a transaction this plugin signed. No key, phrase or password is ever part of a
//! request.

use std::sync::Arc;

use iceroot_sdk::Profile;
use iceroot_sdk::api::v2::{Refusal, Submission, Unchecked};
use iceroot_sdk::api::{CheckedRelay, HttpClient, Relay, V2SendError};
use iceroot_sdk::profile::Hrp;
use iceroot_sdk_bindings::BindingError;
use iceroot_sdk_bindings::id::chain::{FeeScheduleHandle, IdChainHandle};
use iceroot_sdk_bindings::id::hex_encode;
use iceroot_sdk_bindings::id::signing::check_token;
use iceroot_sdk_id::relay;
use serde::Serialize;
use serde_json::json;

use crate::error::{Error, Result};
use crate::state::{Iceroot, Page};

/// The address prefix of an IceRoot profile, which it must name.
pub(crate) fn hrp_of(profile: &Profile) -> Result<Hrp> {
    profile
        .chain()
        .hrp
        .ok_or_else(|| Error::argument("the profile names no address prefix"))
}

/// What names a profile for the binding of a key to a link: its address prefix, its first relay
/// and the chain it pins. A key opened for one profile is never used on a link of another.
pub(crate) fn profile_tag(profile: &Profile) -> String {
    let endpoints = profile.endpoints();
    let pin = |value: Option<String>| value.unwrap_or_default();
    format!(
        "{}|{}|{}|{}",
        profile
            .chain()
            .hrp
            .map(|hrp| hrp.as_str().to_owned())
            .unwrap_or_default(),
        endpoints.relays.first().cloned().unwrap_or_default(),
        pin(profile
            .chain()
            .pinned_chain_id()
            .ok()
            .flatten()
            .map(|id| id.to_string())),
        pin(profile
            .chain()
            .pinned_genesis_hash()
            .ok()
            .flatten()
            .map(|hash| hex_encode(&hash))),
    )
}

/// A checked relay with the chain it serves. Cheap to copy: the client is shared.
#[derive(Clone)]
pub(crate) struct Link {
    client: Arc<HttpClient>,
    checked: CheckedRelay,
    pub(crate) chain: IdChainHandle,
    pub(crate) hrp: Hrp,
    pub(crate) network: String,
    pub(crate) chain_id: String,
    pub(crate) genesis_hash: String,
    /// The chain id and genesis hash the profile pins (the holder's saved choice, not the relay's
    /// word), when it pins both. A transaction is built only on a pinned chain, and its preview
    /// names these values.
    pub(crate) pin: Option<(u64, [u8; 32])>,
    /// The profile the link was opened for ([`profile_tag`]).
    pub(crate) tag: String,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("network", &self.network)
            .finish_non_exhaustive()
    }
}

/// What the page learns when a link is opened.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LinkInfo {
    pub(crate) link: u64,
    network: String,
    chain_id: String,
    genesis_hash: String,
    hrp: &'static str,
    /// The token as the SDK defines it (symbol and decimals): the relay's own statement is checked
    /// against it, and the page writes amounts with this one.
    token: TokenInfo,
    /// Whether the profile already pinned the chain; when not, the application keeps `chain_id`
    /// and `genesis_hash` with the profile so that a later change is refused.
    pinned: bool,
}

/// The token of every IceRoot network, as the SDK defines it.
#[derive(Debug, Serialize)]
pub(crate) struct TokenInfo {
    symbol: &'static str,
    decimals: u8,
}

const ROOT_TOKEN: TokenInfo = TokenInfo {
    symbol: iceroot_sdk_id::amount::ROOT_SYMBOL,
    decimals: iceroot_sdk_id::amount::ROOT_DECIMALS,
};

/// The refusal for an answer the node gave: its code from the SDK's table, never its text as a
/// decision.
fn answer(error: V2SendError) -> Error {
    match error {
        V2SendError::Answer(error) => BindingError::from(error).into(),
        other => BindingError::new(other.code(), "the relay did not answer").into(),
    }
}

/// As [`answer`], for the submission of a transaction: a relay that gave no answer may still have
/// received the transaction, and the message says what to do (send the same signed transaction
/// again; the node admits a transaction once, so it can never be applied twice).
fn submit_answer(error: V2SendError) -> Error {
    match error {
        V2SendError::Transport(error) => BindingError::with_details(
            error.code(),
            "the relay gave no answer: the transaction may not have been received; send the \
             same signed transaction again, it cannot be applied twice",
            json!({ "maybeSent": true }),
        )
        .into(),
        // A server error is no verdict: a relay that waited too long for its own node answers
        // `unavailable` while the transaction is still queued there. `node_syncing` and
        // `not_supported` come before the transaction is read.
        V2SendError::Answer(iceroot_sdk::api::v2::Error::Node(node))
            if node.status >= 500
                && !matches!(
                    node.code,
                    iceroot_sdk::api::v2::ErrorCode::NodeSyncing
                        | iceroot_sdk::api::v2::ErrorCode::NotSupported
                ) =>
        {
            BindingError::with_details(
                "NodeUnavailable",
                "the relay did not finish: it may have received the transaction; send the same \
                 signed transaction again, it cannot be applied twice",
                json!({ "maybeSent": true, "status": node.status, "code": node.code.code() }),
            )
            .into()
        }
        other => answer(other),
    }
}

fn api_error(error: iceroot_sdk::api::ApiError) -> Error {
    BindingError::new(error.code(), "the relay address is not usable").into()
}

/// Opens a link to the first relay of `profile`, checks it against the profile's chain and holds
/// it for `page`.
pub(crate) async fn open(state: &Iceroot, page: &Page, profile: &Profile) -> Result<LinkInfo> {
    let hrp = hrp_of(profile)?;
    let text = profile
        .endpoints()
        .relays
        .first()
        .ok_or_else(|| Error::argument("the profile names no relay"))?;
    let relay = Relay::parse(text).map_err(api_error)?;
    let client = Arc::new(HttpClient::new(vec![relay.clone()]).map_err(api_error)?);

    let listed = client.network_list_v2(&relay).await.map_err(answer)?;
    let name = listed
        .network_identifiers
        .first()
        .ok_or_else(|| Error::coded("BadResponse", "the relay serves no network"))?
        .network
        .clone();
    let pin = relay::pin_of_profile(profile).map_err(BindingError::from)?;
    let pinned = profile
        .chain()
        .pinned_chain_id()
        .map_err(BindingError::from)?
        .is_some()
        && profile
            .chain()
            .pinned_genesis_hash()
            .map_err(BindingError::from)?
            .is_some();
    let unchecked = Unchecked::new(pin, &name).map_err(BindingError::from)?;
    // The relay is held to the pin here: another chain's relay is `WrongChain`.
    let checked = client
        .connect_v2(&relay, &unchecked)
        .await
        .map_err(answer)?;
    // The configuration is read again through the checked relay, held to what the first read
    // found, and the chain is made from it.
    let call = checked.api().configuration();
    let configuration = client
        .exchange_v2(&checked, call.request(), |response| call.decode(response))
        .await
        .map_err(answer)?;
    // The relay's statement of its token is held to the SDK's ROOT: amounts are parsed and written
    // with 18 decimals, so another symbol or scale would make every amount on screen wrong.
    check_token(&configuration.token.symbol, configuration.token.decimals)?;
    let description = json!({
        "name": configuration.network,
        "chainId": configuration.chain_id,
        "hrp": configuration.hrp,
        "genesisHash": configuration.genesis_hash.to_hex(),
        "epoch": configuration.epoch,
        "token": {"symbol": ROOT_TOKEN.symbol, "decimals": ROOT_TOKEN.decimals},
        "slip44": profile.coin_type(),
    });
    let chain = IdChainHandle::load(profile, &description.to_string())?;
    relay::check_configuration(chain.chain(), &configuration).map_err(BindingError::from)?;
    // What the profile pins, read from the profile itself.
    let pin = match (
        profile
            .chain()
            .pinned_chain_id()
            .map_err(BindingError::from)?,
        profile
            .chain()
            .pinned_genesis_hash()
            .map_err(BindingError::from)?,
    ) {
        (Some(id), Some(genesis)) => Some((id, genesis)),
        _ => None,
    };
    if let Some((id, genesis)) = pin
        && (configuration.chain_id != id || configuration.genesis_hash.as_bytes() != &genesis)
    {
        return Err(Error::coded(
            "WrongChain",
            "the relay is not on the chain the profile pins",
        ));
    }

    let link = Link {
        client,
        checked,
        chain,
        hrp,
        network: configuration.network.clone(),
        chain_id: configuration.chain_id.to_string(),
        genesis_hash: configuration.genesis_hash.to_hex(),
        pin,
        tag: profile_tag(profile),
    };
    let info = LinkInfo {
        link: 0,
        network: link.network.clone(),
        chain_id: link.chain_id.clone(),
        genesis_hash: link.genesis_hash.clone(),
        hrp: hrp.as_str(),
        token: ROOT_TOKEN,
        pinned,
    };
    let number = state.add_link(page, link)?;
    Ok(LinkInfo {
        link: number,
        ..info
    })
}

impl Link {
    /// The nonce of the account's next transaction: one above the highest nonce the relay has
    /// for it, pending transactions in its pool included, so two sends in a row use two nonces.
    pub(crate) async fn next_nonce(&self, address: &str) -> Result<u64> {
        let call = self
            .checked
            .api()
            .account_details(address, false)
            .map_err(BindingError::from)?;
        let details = self
            .client
            .exchange_v2(&self.checked, call.request(), |response| {
                call.decode(response)
            })
            .await
            .map_err(answer)?;
        details
            .next_nonce()
            .ok_or_else(|| Error::coded("NonceExhausted", "the account has no nonce left"))
    }

    /// The confirmed nonce of `address` and the height of the next block (the block the relay
    /// read the account at, plus 1): what a name authorization is bound to and checked against.
    pub(crate) async fn account_facts(&self, address: &str) -> Result<(u64, u64)> {
        let call = self
            .checked
            .api()
            .account_details(address, false)
            .map_err(BindingError::from)?;
        let details = self
            .client
            .exchange_v2(&self.checked, call.request(), |response| {
                call.decode(response)
            })
            .await
            .map_err(answer)?;
        let next_height = details
            .block_identifier
            .index
            .checked_add(1)
            .ok_or_else(|| Error::coded("BadResponse", "the relay's height is out of range"))?;
        Ok((details.nonce, next_height))
    }

    /// What the milestone in force says besides the fee floor (whether the asset release is on,
    /// the name lists' version), read from the relay's configuration again and held to this
    /// link's chain first.
    pub(crate) async fn milestone_facts(&self) -> Result<relay::MilestoneFacts> {
        let call = self.checked.api().configuration();
        let configuration = self
            .client
            .exchange_v2(&self.checked, call.request(), |response| {
                call.decode(response)
            })
            .await
            .map_err(answer)?;
        relay::check_configuration(self.chain.chain(), &configuration)
            .map_err(BindingError::from)?;
        Ok(relay::milestone_facts(&configuration).map_err(BindingError::from)?)
    }

    /// The fee schedule that judges the next block, from the relay's `networkFees`.
    pub(crate) async fn next_block_fees(&self) -> Result<FeeScheduleHandle> {
        let call = self.checked.api().fees(&[]).map_err(BindingError::from)?;
        let fees = self
            .client
            .exchange_v2(&self.checked, call.request(), |response| {
                call.decode(response)
            })
            .await
            .map_err(answer)?;
        let text = serde_json::to_string(&fees)
            .map_err(|error| Error::argument(format!("the fees cannot be read: {error}")))?;
        Ok(FeeScheduleHandle::from_next_block_fees(&text)?)
    }

    /// Reads the relay's configuration again and holds it to the chain this link was opened for
    /// (chain id, genesis hash, prefix, network name, epoch, token) and to the profile's pin, so
    /// that a relay that now answers as another chain, or as another token, is never handed a
    /// transaction. `WrongChain` or `WrongToken`; nothing is sent.
    pub(crate) async fn recheck(&self) -> Result<()> {
        let call = self.checked.api().configuration();
        let configuration = self
            .client
            .exchange_v2(&self.checked, call.request(), |response| {
                call.decode(response)
            })
            .await
            .map_err(answer)?;
        check_token(&configuration.token.symbol, configuration.token.decimals)?;
        relay::check_configuration(self.chain.chain(), &configuration)
            .map_err(BindingError::from)?;
        if let Some((id, genesis)) = self.pin
            && (configuration.chain_id != id || configuration.genesis_hash.as_bytes() != &genesis)
        {
            return Err(Error::coded(
                "WrongChain",
                "the relay is not on the chain the profile pins: nothing was sent",
            ));
        }
        Ok(())
    }

    /// Sends one signed transaction to the relay. `Ok` means the node admitted it to its pool or
    /// already has it (waiting in its pool or confirmed, named by this transaction's id); the
    /// second member says whether this call passed it on to peers (`false` when the node already
    /// had it). Any other refusal is `NotSent`; an answer that does not name what became of this
    /// transaction (including `already_in_pool` or `already_confirmed` without its id) is
    /// `BadResponse`, never `NotSent`.
    pub(crate) async fn submit(&self, bytes: &[u8], id: &str) -> Result<bool> {
        let submission = Submission::signed(bytes).map_err(BindingError::from)?;
        let call = self
            .checked
            .api()
            .submit(&[submission])
            .map_err(BindingError::from)?;
        let answer = self
            .client
            .exchange_v2(&self.checked, call.request(), |response| {
                call.decode(response)
            })
            .await
            .map_err(submit_answer)?;
        let ours = |list: &[iceroot_sdk::api::v2::TransactionIdentifier]| {
            list.iter().any(|entry| entry.hash.to_hex() == id)
        };
        if !ours(&answer.accepted) {
            // Only a verdict about this very transaction says it was not sent: an excess entry with
            // its id, or an invalid entry for its position (the only one) that names it or no one. A
            // reply that says nothing about it (an empty verdict, or other ids) may still mean the node
            // took it, so it counts as an answer that could not be read, never as "not sent".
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
            // (not broadcast by this call); if it omits the id, the outcome stays unknown.
            if excess.is_none()
                && let Some(entry) = invalid
                && matches!(
                    entry.refusal(),
                    Refusal::AlreadyInPool | Refusal::AlreadyConfirmed
                )
            {
                if entry.transaction_identifier.as_ref().is_some_and(&theirs) {
                    return Ok(false);
                }
                return Err(BindingError::new(
                    "BadResponse",
                    "the relay's answer did not say what became of the transaction: it may have been received, so look at the activity before sending again",
                )
                .into());
            }
            if excess.is_none() && invalid.is_none() {
                return Err(BindingError::new(
                    "BadResponse",
                    "the relay's answer did not say what became of the transaction: it may have been received, so look at the activity before sending again",
                )
                .into());
            }
            // A refusal of the transaction's own: the node's stable code (`bad_nonce`,
            // `fee_below_floor` and the like), bounded and escaped by the SDK's reader, never
            // the node's text.
            let refusal = invalid.map(|entry| entry.refusal().code().to_owned());
            let reason = excess
                .clone()
                .or_else(|| refusal.clone())
                .unwrap_or_else(|| "refused".to_owned());
            let details = match refusal {
                Some(refusal) if excess.is_none() => {
                    json!({ "reason": reason, "refusal": refusal })
                }
                _ => json!({ "reason": reason }),
            };
            return Err(BindingError::with_details(
                "NotSent",
                "the relay did not take the transaction: it was not sent",
                details,
            )
            .into());
        }
        Ok(ours(&answer.broadcast))
    }
}
