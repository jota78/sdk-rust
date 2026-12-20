//! The validator, round, name and asset routes: their answers in the node's own field names, the
//! requests, and the readers that hold an answer to what was asked.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::error::Error;
use super::routes::{Api, Call, Context, Paging, address_shape, check_page, check_stamp, read};
use super::scalar::{Hash32, dec};
use super::types::{BlockIdentifier, Currency};

/// The longest name of the naming rule.
const MAX_NAME: usize = 20;

/// What a request of this module asked, kept for the reader of its answer.
#[derive(Debug, Clone, Default)]
pub(super) struct Asked {
    pub(super) validator: Option<ValidatorId>,
    pub(super) statuses: Vec<ValidatorStatus>,
    pub(super) include_keys: bool,
    pub(super) round: Option<u64>,
    pub(super) name: String,
    pub(super) asset: Option<Hash32>,
    pub(super) lock: Option<Hash32>,
    pub(super) lock_role: Option<super::locks::LockRole>,
    pub(super) lock_kind: Option<super::locks::LockKind>,
}

/// The status of a validator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidatorStatus {
    /// Registered and not resigned.
    Active,
    /// Resigned for a time and able to return.
    ResignedTemporary,
    /// Resigned for good.
    ResignedPermanent,
}

/// A validator by name or by address (exactly one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatorId {
    /// The validator's name.
    Name(String),
    /// The validator's account address.
    Address(String),
}

/// A key of a validator: its id, the height it took effect, and (when asked for) the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorKey {
    /// The key's id.
    pub key_id: Hash32,
    /// The height the key took effect.
    pub since_height: u64,
    /// The key in hexadecimal, only with `include_keys`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// For a pending consensus key, the round it becomes active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_from_round: Option<u64>,
}

/// The keys of a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorKeys {
    /// The consensus key.
    pub consensus: ValidatorKey,
    /// The node key.
    pub node: ValidatorKey,
    /// The consensus key an update has announced and that is not yet active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_consensus: Option<ValidatorKey>,
}

/// A validator's current reward-sharing terms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorTerms {
    /// The share paid out, in basis points.
    pub share_basis_points: u32,
    /// The payout interval in days.
    pub interval_days: u32,
    /// The address the share is paid to.
    pub payout_address: String,
    /// The height the terms last changed.
    pub change_height: u64,
}

/// A validator's place in the latest round snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorRanking {
    /// The snapshot's round.
    pub round: u64,
    /// The rank among the active validators at the snapshot; absent if it was not active then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<u32>,
    /// Whether the rank was within the seats. A deprecated alias for `within_cutoff`.
    pub seated: bool,
    /// Whether the rank was from 1 through the seat count; older servers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within_cutoff: Option<bool>,
    /// The weight at the snapshot.
    #[serde(with = "dec")]
    pub vote_weight: u128,
    /// The number of accounts that carried weight for the validator.
    pub voters: u64,
}

/// The newest valid attestation the node holds for a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorAttestation {
    /// The round of the attestation.
    pub round: u64,
    /// The software version the validator announced.
    pub software_version: String,
    /// The release the validator announced, for display when present (an older or unstamped
    /// forger omits it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

/// The details of an automatic temporary resignation, while it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorResignation {
    /// Why the validator was resigned (`inactivity`).
    pub reason: String,
    /// The opening block that applied the status.
    pub height: u64,
    /// The final round of the qualifying run.
    pub last_inactive_round: u64,
    /// The first height a revoke can be in, or `None` when the node cannot say.
    #[serde(default)]
    pub earliest_revoke_height: Option<u64>,
}

/// A validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validator {
    /// The validator's name.
    pub name: String,
    /// Its account address.
    pub address: String,
    /// Its status.
    pub status: ValidatorStatus,
    /// The details of an automatic temporary resignation, while it stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resignation: Option<ValidatorResignation>,
    /// The height of its registration.
    pub registration_height: u64,
    /// Its keys.
    pub keys: ValidatorKeys,
    /// Its reward-sharing terms, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms: Option<ValidatorTerms>,
    /// Its ranking.
    pub ranking: ValidatorRanking,
    /// Its newest attestation, if the node holds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attestation: Option<ValidatorAttestation>,
    /// Whether this relay would refuse a vote naming the validator under its offline rule at the
    /// reported tip; absent when the relay does not say (unknown, not `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote_offline: Option<bool>,
}

/// `/validator/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorPage {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The page of validators.
    pub validators: Vec<Validator>,
    /// The number of validators that match, exact.
    pub total_count: u64,
    /// Where the next page starts, present only when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// `/validator`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorAnswer {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The validator.
    pub validator: Validator,
}

/// An account whose recorded vote names a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Voter {
    /// The voter.
    pub address: String,
    /// Its liquid ROOT balance at the tip.
    #[serde(with = "dec")]
    pub balance: u128,
    /// The share of its vote that names the validator.
    pub basis_points: u32,
    /// Its weight for the validator, from the balance at the tip.
    #[serde(with = "dec")]
    pub weight: u128,
    /// False when the voter carries no weight in the current round.
    pub counts: bool,
}

/// `/validator/voters`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoterPage {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The page of voters, by weight descending and then address.
    pub voters: Vec<Voter>,
    /// The number of voters, exact.
    pub total_count: u64,
    /// Where the next page starts, present only when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// A seated validator of a round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundSeat {
    /// The rank, from 1.
    pub rank: u32,
    /// The validator's name.
    pub name: String,
    /// Its address.
    pub address: String,
    /// Its index in the round's forging order.
    pub forging_position: u32,
    /// The blocks it has produced in the round so far.
    pub blocks_produced: u64,
}

/// `/round/validators`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundAnswer {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The round.
    pub round: u64,
    /// The first height of the round.
    pub first_height: u64,
    /// The number of seats.
    pub seats: u32,
    /// The seated validators in rank order.
    pub validators: Vec<RoundSeat>,
}

/// The record of a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRecord {
    /// The name.
    pub name: String,
    /// The holder's address.
    pub holder: String,
    /// The height of the registration (1 for a genesis name).
    pub registration_height: u64,
    /// The number of claims; 0 at registration.
    pub transfer_count: u64,
    /// The height of the latest claim; 0 if never claimed.
    pub last_claim_height: u64,
    /// True when the holder is or was a validator, so the name never moves.
    pub validator: bool,
}

/// `/name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameAnswer {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The name.
    pub name: NameRecord,
}

/// The counters of an asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetCounters {
    /// Issued in all.
    #[serde(with = "dec")]
    pub issued: u128,
    /// Burned.
    #[serde(with = "dec")]
    pub burned: u128,
    /// Migrated out.
    #[serde(with = "dec")]
    pub migrated_out: u128,
    /// Hosted on this chain.
    #[serde(with = "dec")]
    pub hosted: u128,
}

/// The informational subtotals of ROOT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootTotals {
    /// Block rewards.
    #[serde(with = "dec")]
    pub block_rewards: u128,
    /// Burned fees.
    #[serde(with = "dec")]
    pub burned_fees: u128,
    /// Donations.
    #[serde(with = "dec")]
    pub donations: u128,
}

/// An asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    /// The asset's currency.
    pub currency: Currency,
    /// Its counters.
    pub counters: AssetCounters,
    /// `issued - burned - migrated_out`, which is `hosted`.
    #[serde(with = "dec")]
    pub supply: u128,
    /// For ROOT only: the subtotals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<RootTotals>,
    /// Where the asset layer is in force: the asset's name as text (ROOT: `Root`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where the asset layer is in force: `fixed` for a native asset, `protocol` for ROOT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_policy: Option<String>,
    /// Where the asset layer is in force: the pointer to the hosted metadata document, `null`
    /// (here `None`) when the asset has none, always `None` for ROOT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<AssetMetadataPointer>,
    /// Where the asset layer is in force: who holds the authority, as the node writes it
    /// (`{ "asset": { "holder", "pending" } }`, the text `renounced`, or `protocol`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorities: Option<Value>,
    /// Where the asset layer is in force: the units in open locks.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "dec_option")]
    pub locked: Option<u128>,
    /// Where the asset layer is in force: the creating transaction, absent for ROOT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<AssetCreated>,
}

/// The pointer to the hosted metadata document of an asset (`asset-metadata.md`): consensus keeps
/// it and never reads the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMetadataPointer {
    /// `https://` or `ipfs://`.
    pub uri: String,
    /// The SHA-256 of the document, in hexadecimal.
    pub content_hash: Hash32,
}

/// Where an asset came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetCreated {
    /// The creating transaction.
    pub transaction_identifier: super::types::TransactionIdentifier,
    /// The height of its block.
    pub height: u64,
    /// The creator's address.
    pub creator: String,
}

mod dec_option {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<u128>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_str(&value.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u128>, D::Error> {
        let text: Option<String> = Option::deserialize(deserializer)?;
        text.map(|text| {
            text.parse::<u128>()
                .map_err(|_| serde::de::Error::custom("an amount is a decimal string"))
        })
        .transpose()
    }
}

/// `/asset/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetPage {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The assets, by asset id.
    pub assets: Vec<Asset>,
    /// The number of assets, exact.
    pub total_count: u64,
    /// Where the next page starts, present only when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// `/asset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetAnswer {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The asset.
    pub asset: Asset,
}

pub(super) fn name_ok(text: &str) -> bool {
    (1..=MAX_NAME).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase())
}

pub(super) fn lower_hex(text: &str) -> bool {
    text.len().is_multiple_of(2)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// An address in an answer: lower case, the checked configuration's prefix.
fn address_ok(hrp: &str, text: &str) -> bool {
    address_shape(hrp, text)
}

/// The order of two addresses of one network as the node sorts them: by their bytes. Bech32
/// writes the bytes five bits to a character in its own alphabet (`q` is 0, `p` is 1), so the
/// text order is not the byte order. The characters' values, compared in turn, are.
fn address_bytes_order(a: &str, b: &str) -> std::cmp::Ordering {
    const ALPHABET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let values = |text: &str| {
        let data = text.rsplit_once('1').map_or(text, |(_, data)| data);
        data.bytes()
            .map(|c| ALPHABET.iter().position(|&x| x == c.to_ascii_lowercase()))
            .collect::<Vec<_>>()
    };
    values(a).cmp(&values(b))
}

fn disagree(what: &str) -> Error {
    Error::bad(200, what)
}

/// A key record: the key is there exactly when the keys were asked for, and the round it
/// becomes active is there exactly for the pending consensus key.
fn key_ok(key: &ValidatorKey, include_keys: bool, pending: bool) -> bool {
    let key_ok = match &key.public_key {
        Some(text) => include_keys && lower_hex(text) && !text.is_empty(),
        None => !include_keys,
    };
    key_ok && key.active_from_round.is_some() == pending
}

fn validator_ok(validator: &Validator, context: &Context) -> Result<(), Error> {
    let hrp = context.hrp.as_str();
    let with_keys = context.asked.include_keys;
    let keys = &validator.keys;
    let keys_ok = key_ok(&keys.consensus, with_keys, false)
        && key_ok(&keys.node, with_keys, false)
        && keys
            .pending_consensus
            .as_ref()
            .is_none_or(|key| key_ok(key, with_keys, true));
    let terms_ok = validator
        .terms
        .as_ref()
        .is_none_or(|terms| address_ok(hrp, &terms.payout_address));
    let ranking = &validator.ranking;
    // `seated` is the deprecated alias of `within_cutoff`: when both appear they agree.
    let rank_ok = ranking.rank != Some(0)
        && (!ranking.seated || ranking.rank.is_some())
        && ranking
            .within_cutoff
            .is_none_or(|within| within == ranking.seated);
    if name_ok(&validator.name)
        && address_ok(hrp, &validator.address)
        && validator.registration_height >= 1
        && keys_ok
        && terms_ok
        && rank_ok
    {
        Ok(())
    } else {
        Err(disagree("a validator does not follow the specification"))
    }
}

/// Active validators first by rank, then the others by name. As the node sorts them, a validator
/// is ranked only when it is active and has a rank in the latest round snapshot: one that became
/// active after the snapshot has none yet and is listed by name among the others.
fn validator_order_ok(validators: &[Validator]) -> bool {
    let rank = |validator: &Validator| {
        (validator.status == ValidatorStatus::Active)
            .then_some(validator.ranking.rank)
            .flatten()
    };
    let mut previous: Option<&Validator> = None;
    for validator in validators {
        if let Some(before) = previous {
            let ordered = match (rank(before), rank(validator)) {
                (Some(a), Some(b)) => a < b,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => before.name < validator.name,
            };
            if !ordered {
                return false;
            }
        }
        previous = Some(validator);
    }
    true
}

fn asset_ok(asset: &Asset) -> Result<(), Error> {
    let counters = asset.counters;
    let hosted = counters
        .issued
        .checked_sub(counters.burned)
        .and_then(|rest| rest.checked_sub(counters.migrated_out));
    let is_root = asset.currency.metadata.asset_id == Hash32::from_bytes([0; 32]);
    let consistent = hosted == Some(counters.hosted)
        && asset.supply == counters.hosted
        && is_root == asset.root.is_some()
        && (!is_root || counters.migrated_out == 0);
    if consistent {
        Ok(())
    } else {
        Err(disagree(
            "an asset's counters do not satisfy hosted = issued - burned - migrated_out",
        ))
    }
}

impl Api {
    /// `/validator/list`: validators by `statuses` (all when empty), a page at a time. The
    /// public keys come with `include_keys`.
    pub fn validator_list(
        &self,
        statuses: &[ValidatorStatus],
        paging: Paging,
        include_keys: bool,
    ) -> Call<ValidatorPage> {
        let mut body = self.common();
        if !statuses.is_empty() {
            body.insert("status".to_owned(), json!(statuses));
        }
        body.insert("offset".to_owned(), json!(paging.offset()));
        body.insert("limit".to_owned(), json!(paging.limit()));
        if include_keys {
            body.insert("include_keys".to_owned(), json!(true));
        }
        let context = Context {
            paging: Some(paging),
            asked: Asked {
                statuses: statuses.to_vec(),
                include_keys,
                ..Asked::default()
            },
            ..self.context()
        };
        Call::new(
            "/validator/list",
            &Value::Object(body),
            context,
            |response, context| {
                let page: ValidatorPage = read(response)?;
                check_stamp(context, &page.block_identifier)?;
                let asked = context.paging.unwrap_or_else(Paging::first);
                check_page(
                    asked,
                    page.validators.len(),
                    page.total_count,
                    page.next_offset,
                )?;
                for validator in &page.validators {
                    validator_ok(validator, context)?;
                }
                let wanted = &context.asked.statuses;
                let in_filter =
                    wanted.is_empty() || page.validators.iter().all(|v| wanted.contains(&v.status));
                let mut names: Vec<&str> =
                    page.validators.iter().map(|v| v.name.as_str()).collect();
                names.sort_unstable();
                names.dedup();
                if !in_filter || names.len() != page.validators.len() {
                    return Err(disagree("the validators are not the ones asked for"));
                }
                if !validator_order_ok(&page.validators) {
                    return Err(disagree("the validators are not in the specified order"));
                }
                Ok(page)
            },
        )
    }

    pub(super) fn validator_identifier(&self, id: &ValidatorId) -> Result<Value, Error> {
        match id {
            ValidatorId::Name(name) if name_ok(name) => Ok(json!({ "name": name })),
            ValidatorId::Name(_) => Err(Error::invalid("a name is 1 to 20 lowercase letters")),
            ValidatorId::Address(text) => Ok(json!({ "address": self.address(text)? })),
        }
    }

    pub(super) fn validator_context(&self, id: &ValidatorId) -> Result<Context, Error> {
        let id = match id {
            ValidatorId::Name(name) => ValidatorId::Name(name.clone()),
            ValidatorId::Address(text) => ValidatorId::Address(self.address(text)?),
        };
        Ok(Context {
            asked: Asked {
                validator: Some(id),
                ..Asked::default()
            },
            ..self.context()
        })
    }

    /// `/validator`: one validator, by name or by address. The public keys come with
    /// `include_keys`.
    pub fn validator(
        &self,
        id: &ValidatorId,
        include_keys: bool,
    ) -> Result<Call<ValidatorAnswer>, Error> {
        let mut body = self.common();
        body.insert(
            "validator_identifier".to_owned(),
            self.validator_identifier(id)?,
        );
        body.insert("include_keys".to_owned(), json!(include_keys));
        let mut context = self.validator_context(id)?;
        context.asked.include_keys = include_keys;
        Ok(Call::new(
            "/validator",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: ValidatorAnswer = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                validator_ok(&answer.validator, context)?;
                let same = match &context.asked.validator {
                    Some(ValidatorId::Name(name)) => *name == answer.validator.name,
                    Some(ValidatorId::Address(address)) => *address == answer.validator.address,
                    None => false,
                };
                if same {
                    Ok(answer)
                } else {
                    Err(disagree("the validator is not the one asked for"))
                }
            },
        ))
    }

    /// `/validator/voters`: the accounts whose vote names the validator, a page at a time.
    pub fn validator_voters(
        &self,
        id: &ValidatorId,
        paging: Paging,
    ) -> Result<Call<VoterPage>, Error> {
        let mut body = self.common();
        body.insert(
            "validator_identifier".to_owned(),
            self.validator_identifier(id)?,
        );
        body.insert("offset".to_owned(), json!(paging.offset()));
        body.insert("limit".to_owned(), json!(paging.limit()));
        let context = Context {
            paging: Some(paging),
            ..self.validator_context(id)?
        };
        Ok(Call::new(
            "/validator/voters",
            &Value::Object(body),
            context,
            |response, context| {
                let page: VoterPage = read(response)?;
                check_stamp(context, &page.block_identifier)?;
                let asked = context.paging.unwrap_or_else(Paging::first);
                check_page(asked, page.voters.len(), page.total_count, page.next_offset)?;
                let weighed = page.voters.windows(2).all(|pair| match pair {
                    [a, b] => {
                        a.weight > b.weight
                            || (a.weight == b.weight
                                && address_bytes_order(&a.address, &b.address).is_lt())
                    }
                    _ => true,
                });
                let plain = page.voters.iter().all(|voter| {
                    address_ok(&context.hrp, &voter.address) && voter.basis_points <= 10_000
                });
                if !plain {
                    return Err(disagree("a voter's address or share is not valid"));
                }
                if weighed {
                    Ok(page)
                } else {
                    Err(disagree("the voters are not in the specified order"))
                }
            },
        ))
    }

    /// `/round/validators`: the seated validators of `round`, or of the current round. The relay
    /// holds the current round only; another is `round_not_found` with the current round named.
    pub fn round_validators(&self, round: Option<u64>) -> Result<Call<RoundAnswer>, Error> {
        let mut body = self.common();
        if let Some(round) = round {
            body.insert("round".to_owned(), json!(round));
        }
        let context = Context {
            asked: Asked {
                round,
                ..Asked::default()
            },
            ..self.context()
        };
        Ok(Call::new(
            "/round/validators",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: RoundAnswer = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                let count = u32::try_from(answer.validators.len()).unwrap_or(u32::MAX);
                let ranked = answer.validators.iter().zip(1u32..).all(|(seat, rank)| {
                    seat.rank == rank && address_ok(&context.hrp, &seat.address)
                });
                let in_order = answer
                    .validators
                    .iter()
                    .all(|seat| seat.forging_position < answer.seats);
                let mut positions: Vec<u32> = answer
                    .validators
                    .iter()
                    .map(|s| s.forging_position)
                    .collect();
                positions.sort_unstable();
                positions.dedup();
                let asked_round = context.asked.round.is_none_or(|r| r == answer.round);
                if !(asked_round
                    && answer.round >= 1
                    && answer.first_height >= 1
                    && answer.seats >= 1
                    && count <= answer.seats
                    && ranked
                    && in_order
                    && positions.len() == answer.validators.len())
                {
                    return Err(disagree("the round is not the one asked for"));
                }
                Ok(answer)
            },
        ))
    }

    /// `/name`: the record of a name (1 to 20 lowercase letters).
    pub fn name(&self, name: &str) -> Result<Call<NameAnswer>, Error> {
        if !name_ok(name) {
            return Err(Error::invalid("a name is 1 to 20 lowercase letters"));
        }
        let mut body = self.common();
        body.insert("name".to_owned(), json!(name));
        let context = Context {
            asked: Asked {
                name: name.to_owned(),
                ..Asked::default()
            },
            ..self.context()
        };
        Ok(Call::new(
            "/name",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: NameAnswer = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                let record = &answer.name;
                let claims_agree = (record.transfer_count == 0) == (record.last_claim_height == 0)
                    && (record.last_claim_height == 0
                        || record.last_claim_height >= record.registration_height);
                if record.name == context.asked.name
                    && address_ok(&context.hrp, &record.holder)
                    && record.registration_height >= 1
                    && claims_agree
                {
                    Ok(answer)
                } else {
                    Err(disagree("the name is not the one asked for"))
                }
            },
        ))
    }

    /// `/asset/list`: the assets by asset id, a page at a time.
    pub fn asset_list(&self, paging: Paging) -> Call<AssetPage> {
        self.asset_list_with(self.common(), paging)
    }

    /// `/asset/list` with the filters of the asset layer: the assets `creator` (an address of the
    /// network) made, and the assets whose `symbol` (1 to 12 of `A-Z` and `0-9`) it is. A node
    /// where the layer is not in force refuses a request that carries a filter (`unknown_field`).
    pub fn asset_list_filtered(
        &self,
        paging: Paging,
        creator: Option<&str>,
        symbol: Option<&str>,
    ) -> Result<Call<AssetPage>, Error> {
        let mut body = self.common();
        if let Some(creator) = creator {
            let creator = self.address(creator)?;
            body.insert("creator".to_owned(), json!(creator));
        }
        if let Some(symbol) = symbol {
            let valid = (1..=12).contains(&symbol.len())
                && symbol
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            if !valid {
                return Err(Error::invalid(
                    "a symbol is 1 to 12 characters from A-Z and 0-9",
                ));
            }
            body.insert("symbol".to_owned(), json!(symbol));
        }
        Ok(self.asset_list_with(body, paging))
    }

    fn asset_list_with(
        &self,
        mut body: serde_json::Map<String, Value>,
        paging: Paging,
    ) -> Call<AssetPage> {
        body.insert("offset".to_owned(), json!(paging.offset()));
        body.insert("limit".to_owned(), json!(paging.limit()));
        let context = Context {
            paging: Some(paging),
            ..self.context()
        };
        Call::new(
            "/asset/list",
            &Value::Object(body),
            context,
            |response, context| {
                let page: AssetPage = read(response)?;
                check_stamp(context, &page.block_identifier)?;
                let asked = context.paging.unwrap_or_else(Paging::first);
                check_page(asked, page.assets.len(), page.total_count, page.next_offset)?;
                for asset in &page.assets {
                    asset_ok(asset)?;
                }
                let ordered = page.assets.windows(2).all(|pair| match pair {
                    [a, b] => a.currency.metadata.asset_id < b.currency.metadata.asset_id,
                    _ => true,
                });
                if ordered {
                    Ok(page)
                } else {
                    Err(disagree("the assets are not in the order of their ids"))
                }
            },
        )
    }

    /// `/asset`: one asset by its id (ROOT is 64 zeros).
    pub fn asset(&self, asset_id: Hash32) -> Call<AssetAnswer> {
        let mut body = self.common();
        body.insert("asset_id".to_owned(), json!(asset_id));
        let context = Context {
            asked: Asked {
                asset: Some(asset_id),
                ..Asked::default()
            },
            ..self.context()
        };
        Call::new(
            "/asset",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: AssetAnswer = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                asset_ok(&answer.asset)?;
                if Some(answer.asset.currency.metadata.asset_id) == context.asked.asset {
                    Ok(answer)
                } else {
                    Err(disagree("the asset is not the one asked for"))
                }
            },
        )
    }
}
