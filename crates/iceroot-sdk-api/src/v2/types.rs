//! The models and answers of the node API, in the node's own field names.
//!
//! Every type reads and writes the node's JSON form (lower-case names with underscores, 64-bit
//! and wider numbers as decimal strings), so an answer read into these types and written out
//! again is the answer. A field the specification lists is a field here; a field a later release
//! adds is kept in `other` where the specification says the object grows, and ignored elsewhere.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::scalar::{AmountValue, Hash32, dec};

/// The blockchain name of every identifier.
pub const BLOCKCHAIN: &str = "iceroot";

/// `{ "blockchain": "iceroot", "network": name }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkIdentifier {
    /// The text `iceroot`.
    pub blockchain: String,
    /// The network's name from its description.
    pub network: String,
}

/// A block by height and id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockIdentifier {
    /// The height; the genesis block has height 1.
    pub index: u64,
    /// The block id.
    pub hash: Hash32,
}

/// A block named by a height, an id, both, or neither (the tip).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialBlockIdentifier {
    /// The height, if named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
    /// The id, if named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<Hash32>,
}

/// A transaction id (for a block-level transaction, the block id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionIdentifier {
    /// The id.
    pub hash: Hash32,
}

/// The position of an operation in its transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationIdentifier {
    /// From 0, without gaps.
    pub index: u32,
}

/// An account by address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountIdentifier {
    /// Bech32m text with the network's prefix.
    pub address: String,
}

/// The asset id of a currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyMetadata {
    /// The asset id; ROOT is 64 zeros.
    pub asset_id: Hash32,
}

/// An asset as an amount's currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Currency {
    /// The symbol (`ROOT`).
    pub symbol: String,
    /// The decimal places (18).
    pub decimals: u32,
    /// Holds the asset id.
    pub metadata: CurrencyMetadata,
}

/// An amount of a currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amount {
    /// Base units; negative only for a debit in an operation.
    pub value: AmountValue,
    /// The currency.
    pub currency: Currency,
}

/// The type of an operation: the operations of the operation registry (`Evidence` only on a
/// network that enforces finality, the thirteen of the asset group only where their feature is in
/// force) and the three the node adds. A type this SDK does not know is
/// kept as `Other`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum OperationType {
    /// `GENESIS_ISSUE`.
    GenesisIssue,
    /// `EVIDENCE`: proof that a validator contradicted itself, on a network that enforces
    /// finality. It has no fee and no sender account; the account of its operation is the accused
    /// validator's.
    Evidence,
    /// `SECOND_KEY_REGISTER`.
    SecondKeyRegister,
    /// `VALIDATOR_REGISTER`.
    ValidatorRegister,
    /// `TRANSFER`.
    Transfer,
    /// `VALIDATOR_RESIGN`.
    ValidatorResign,
    /// `BURN`.
    Burn,
    /// `VOTE`.
    Vote,
    /// `KEY_ROTATE`.
    KeyRotate,
    /// `VALIDATOR_UPDATE`.
    ValidatorUpdate,
    /// `MULTISIG_REGISTER`.
    MultisigRegister,
    /// `NAME_REGISTER`.
    NameRegister,
    /// `NAME_CLAIM`.
    NameClaim,
    /// `SHARE_DECLARE`.
    ShareDeclare,
    /// `ASSET_CREATE`: an operation of the asset group, on a network where its feature is in force.
    AssetCreate,
    /// `ASSET_METADATA_UPDATE`: an operation of the asset group, on a network where its feature is in force.
    AssetMetadataUpdate,
    /// `AUTHORITY_PROPOSE`: an operation of the asset group, on a network where its feature is in force.
    AuthorityPropose,
    /// `AUTHORITY_ACCEPT`: an operation of the asset group, on a network where its feature is in force.
    AuthorityAccept,
    /// `AUTHORITY_CANCEL`: an operation of the asset group, on a network where its feature is in force.
    AuthorityCancel,
    /// `AUTHORITY_RENOUNCE`: an operation of the asset group, on a network where its feature is in force.
    AuthorityRenounce,
    /// `ASSET_EXIT`: an operation of the asset group, on a network where its feature is in force.
    AssetExit,
    /// `TIME_LOCK_TRANSFER`: an operation of the asset group, on a network where its feature is in force.
    TimeLockTransfer,
    /// `TIME_LOCK_CLAIM`: an operation of the asset group, on a network where its feature is in force.
    TimeLockClaim,
    /// `HTLC_LOCK`: an operation of the asset group, on a network where its feature is in force.
    HtlcLock,
    /// `HTLC_CLAIM`: an operation of the asset group, on a network where its feature is in force.
    HtlcClaim,
    /// `HTLC_REFUND`: an operation of the asset group, on a network where its feature is in force.
    HtlcRefund,
    /// `SWAP`: an operation of the asset group, on a network where its feature is in force.
    Swap,
    /// `FEE`.
    Fee,
    /// `REWARD`.
    Reward,
    /// `DONATION`.
    Donation,
    /// A type a later release adds.
    Other(String),
}

const TYPE_NAMES: [(&str, OperationType); 30] = [
    ("GENESIS_ISSUE", OperationType::GenesisIssue),
    ("EVIDENCE", OperationType::Evidence),
    ("SECOND_KEY_REGISTER", OperationType::SecondKeyRegister),
    ("VALIDATOR_REGISTER", OperationType::ValidatorRegister),
    ("TRANSFER", OperationType::Transfer),
    ("VALIDATOR_RESIGN", OperationType::ValidatorResign),
    ("BURN", OperationType::Burn),
    ("VOTE", OperationType::Vote),
    ("KEY_ROTATE", OperationType::KeyRotate),
    ("VALIDATOR_UPDATE", OperationType::ValidatorUpdate),
    ("MULTISIG_REGISTER", OperationType::MultisigRegister),
    ("NAME_REGISTER", OperationType::NameRegister),
    ("NAME_CLAIM", OperationType::NameClaim),
    ("SHARE_DECLARE", OperationType::ShareDeclare),
    ("ASSET_CREATE", OperationType::AssetCreate),
    ("ASSET_METADATA_UPDATE", OperationType::AssetMetadataUpdate),
    ("AUTHORITY_PROPOSE", OperationType::AuthorityPropose),
    ("AUTHORITY_ACCEPT", OperationType::AuthorityAccept),
    ("AUTHORITY_CANCEL", OperationType::AuthorityCancel),
    ("AUTHORITY_RENOUNCE", OperationType::AuthorityRenounce),
    ("ASSET_EXIT", OperationType::AssetExit),
    ("TIME_LOCK_TRANSFER", OperationType::TimeLockTransfer),
    ("TIME_LOCK_CLAIM", OperationType::TimeLockClaim),
    ("HTLC_LOCK", OperationType::HtlcLock),
    ("HTLC_CLAIM", OperationType::HtlcClaim),
    ("HTLC_REFUND", OperationType::HtlcRefund),
    ("SWAP", OperationType::Swap),
    ("FEE", OperationType::Fee),
    ("REWARD", OperationType::Reward),
    ("DONATION", OperationType::Donation),
];

impl From<String> for OperationType {
    fn from(name: String) -> Self {
        TYPE_NAMES
            .iter()
            .find(|(known, _)| *known == name)
            .map_or(OperationType::Other(name), |(_, kind)| kind.clone())
    }
}

impl From<OperationType> for String {
    fn from(kind: OperationType) -> String {
        match kind {
            OperationType::Other(name) => name,
            known => TYPE_NAMES
                .iter()
                .find(|(_, candidate)| *candidate == known)
                .map(|(name, _)| (*name).to_owned())
                .unwrap_or_default(),
        }
    }
}

/// One change of one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    /// Its position in the transaction.
    pub operation_identifier: OperationIdentifier,
    /// Earlier operations it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_operations: Option<Vec<OperationIdentifier>>,
    /// The type.
    #[serde(rename = "type")]
    pub kind: OperationType,
    /// `SUCCESS`; absent on a pool transaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The one account it changes.
    pub account: AccountIdentifier,
    /// The signed change of the balance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Amount>,
    /// Fields per operation type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

/// One witness entry in the view form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessEntry {
    /// The member index.
    pub member: u32,
    /// The signature scheme id.
    pub scheme: u32,
    /// The signature length in bytes.
    pub signature_length: u32,
    /// The account key's id, only for an entry that carries the account key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<Hash32>,
}

/// Whether the node still holds the original witnesses of a history entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WitnessStatus {
    /// The original witness entries are available.
    Full,
    /// Only a digest of the witnesses and any carried key remain.
    Sealed,
}

/// The description of a transaction submitted by an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionDetails {
    /// The index in its block; absent in the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u64>,
    /// The transaction format number.
    pub format: u32,
    /// The operation group.
    pub type_group: u32,
    /// The operation number.
    #[serde(rename = "type")]
    pub type_number: u32,
    /// The operation's name.
    pub type_name: String,
    /// The sender's nonce.
    #[serde(with = "dec")]
    pub nonce: u64,
    /// The sender's address.
    pub sender: String,
    /// The fee in base units of ROOT.
    #[serde(with = "dec")]
    pub fee: u128,
    /// The memo text, which a client displays escaped and never interprets.
    pub memo: String,
    /// Original length in bytes, absent when sealing leaves it ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The operation's body in the view form.
    pub body: Value,
    /// Witness entries, absent on sealed transactions. An empty list is a known empty witness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<Vec<WitnessEntry>>,
    /// How the node stores this transaction, present with history v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness_status: Option<WitnessStatus>,
    /// Unsigned transaction in hexadecimal. Never pass this to a signed transaction decoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsigned: Option<String>,
    /// Digest of the original witness bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness_digest: Option<Hash32>,
    /// Public key in hexadecimal when the first send carried it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_key: Option<String>,
    /// `tip - height + 1`; absent in the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<u64>,
    /// In a block of a network that enforces finality: whether the block is at or below the
    /// finalized height of the answering process. Absent in the pool and on every other network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finalized: Option<bool>,
    /// The whole transaction in hexadecimal, only when requested and still available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

impl TransactionDetails {
    /// Whether the original signed bytes have been discarded.
    pub fn is_sealed(&self) -> bool {
        self.witness_status == Some(WitnessStatus::Sealed)
    }
}

// Preserve the required fields of a legacy or full answer. A sealed projection must never
// expose purported signed bytes, even when the caller requested raw transactions.
fn transaction_details<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Box<TransactionDetails>, D::Error> {
    use serde::de::Error;
    let details = Box::<TransactionDetails>::deserialize(deserializer)?;
    if details.is_sealed() {
        if details.witness.is_some() || details.raw.is_some() {
            return Err(D::Error::custom(
                "sealed transaction contains witnesses or raw bytes",
            ));
        }
    } else if details.witness.is_none() || details.size.is_none() {
        return Err(D::Error::custom("transaction lacks witnesses or size"));
    }
    let hex = |text: &str| !text.is_empty() && super::records::lower_hex(text);
    if details.witness_status.is_some()
        && (!details.unsigned.as_deref().is_some_and(hex)
            || details.witness_digest.is_none()
            || details.carried_key.as_deref().is_some_and(|key| !hex(key)))
    {
        return Err(D::Error::custom("invalid transaction history fields"));
    }
    Ok(details)
}

/// The block-level transaction's metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockLevel {
    /// The block's `number_of_transactions`.
    pub position: u64,
}

/// What a transaction is: one an account submitted, or the block's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TransactionMetadata {
    /// A transaction of an account.
    Transaction(#[serde(deserialize_with = "transaction_details")] Box<TransactionDetails>),
    /// The block-level transaction (rewards and donations).
    Block(BlockLevel),
}

/// A transaction as operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    /// Its id.
    pub transaction_identifier: TransactionIdentifier,
    /// Its operations in index order.
    pub operations: Vec<Operation>,
    /// What it is.
    pub metadata: TransactionMetadata,
}

/// The header of a block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockMetadata {
    /// The header version.
    pub header_version: u32,
    /// Seconds since the network epoch.
    pub timestamp_seconds: u64,
    /// The header's `previous_block` (at height 1, the ceremony id).
    pub previous_block: Hash32,
    /// The count in the header.
    pub number_of_transactions: u64,
    /// Fees in the block.
    #[serde(with = "dec")]
    pub total_fee: u128,
    /// The block reward.
    #[serde(with = "dec")]
    pub reward: u128,
    /// The part of the fees that is burned.
    #[serde(with = "dec")]
    pub burned_fees: u128,
    /// What the producer receives.
    #[serde(with = "dec")]
    pub forger_payout: u128,
    /// The length of the payload.
    pub payload_length: u64,
    /// The payload root.
    pub payload_root: Hash32,
    /// The witness root.
    pub witness_root: Hash32,
    /// The economics hash.
    pub economics_hash: Hash32,
    /// The producer's address.
    pub producer: String,
    /// The block's round.
    pub round: u64,
    /// `tip - height + 1`.
    pub confirmations: u64,
    /// The block's length in bytes.
    pub size: u64,
    /// Fields a later release adds.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// A block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    /// Its height and id.
    pub block_identifier: BlockIdentifier,
    /// Its parent (the genesis block's parent is itself).
    pub parent_block_identifier: BlockIdentifier,
    /// Milliseconds since 1970.
    pub timestamp: u64,
    /// The transactions in block order, then the block-level one if it has operations.
    pub transactions: Vec<Transaction>,
    /// The header.
    pub metadata: BlockMetadata,
    /// Fields a later release adds.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Block {
    /// Whether the block is at or below the finalized height of the answering process
    /// ([`BlockMetadata::finalized`]).
    pub fn finalized(&self) -> Option<bool> {
        self.metadata.finalized()
    }
}

impl BlockMetadata {
    /// The `finalized` member of the header's description: whether the block is at or below the
    /// finalized height of the answering process. `None` when the answer does not carry it,
    /// which is every answer of a network that does not enforce finality: a client never reads
    /// that as `false`.
    pub fn finalized(&self) -> Option<bool> {
        self.other.get(FINALIZED).and_then(Value::as_bool)
    }
}

impl Transaction {
    /// The `finalized` member of a transaction an account submitted: `None` in the pool, on a
    /// block-level transaction and on a network that does not enforce finality.
    pub fn finalized(&self) -> Option<bool> {
        match &self.metadata {
            TransactionMetadata::Transaction(details) => details.finalized,
            TransactionMetadata::Block(_) => None,
        }
    }
}

/// The name of the member that says a block is final.
pub(super) const FINALIZED: &str = "finalized";

/// The name of the status member that holds the finalized height.
pub(super) const FINALIZED_HEIGHT: &str = "finalized_height";

/// A peer, listed only when the operator switched peer disclosure on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    /// The peer's node id.
    pub peer_id: Hash32,
    /// Its version and height, both optional.
    pub metadata: Map<String, Value>,
}

/// Whether a node is catching up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStage {
    /// Not catching up.
    Idle,
    /// Catching up.
    Syncing,
    /// Holding below an activation its software does not know (`metadata.unknown_activation`):
    /// not synced until it runs a release that knows the activation.
    UpgradeRequired,
    /// A stage a later release adds.
    #[serde(other)]
    Other,
}

/// The sync state of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatus {
    /// The height of the last applied block.
    pub current_index: u64,
    /// The highest height among connected peers, absent without a peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_index: Option<u64>,
    /// The stage.
    pub stage: SyncStage,
    /// True when `current_index` is not below `target_index`.
    pub synced: bool,
}

/// The metadata of the status answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusMetadata {
    /// The chain id.
    pub chain_id: u64,
    /// The protocol version at the tip.
    pub protocol_version: u32,
    /// The node's software version.
    pub software_version: String,
    /// The round of the tip block.
    pub round: u64,
    /// The active validator seats.
    pub seats: u32,
    /// Fields a later release adds.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl StatusMetadata {
    /// The `finalized_height` member: the finalized height of the answering process at the tip,
    /// on a network that enforces finality. `None` when the answer does not carry it, which is
    /// every answer of a network that does not enforce finality: it is never read as 0. The
    /// figure can step back after a branch switch above it.
    pub fn finalized_height(&self) -> Option<u64> {
        self.other.get(FINALIZED_HEIGHT).and_then(Value::as_u64)
    }
}

impl Status {
    /// The finalized height of the answer ([`StatusMetadata::finalized_height`]).
    pub fn finalized_height(&self) -> Option<u64> {
        self.metadata.finalized_height()
    }
}

/// `/network/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The tip.
    pub current_block_identifier: BlockIdentifier,
    /// The tip's time in milliseconds since 1970.
    pub current_block_timestamp: u64,
    /// The genesis block.
    pub genesis_block_identifier: BlockIdentifier,
    /// The sync state.
    pub sync_status: SyncStatus,
    /// The peers, when disclosed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<Vec<Peer>>,
    /// The chain id and versions.
    pub metadata: StatusMetadata,
}

/// `/network/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkList {
    /// The networks the process serves (one).
    pub network_identifiers: Vec<NetworkIdentifier>,
}

/// The versions of `/network/options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// The API version (`2`).
    pub api_version: String,
    /// The node's version.
    pub node_version: String,
    /// The indexer's own version, from an indexer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middleware_version: Option<String>,
}

/// One operation status the node reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationStatus {
    /// The status text.
    pub status: String,
    /// Whether it counts as success.
    pub successful: bool,
}

/// One entry of the node's error table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEntry {
    /// The code.
    pub code: u32,
    /// The stable message.
    pub message: String,
    /// Whether the same request may succeed later.
    pub retriable: bool,
}

/// What the node allows and reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allow {
    /// The operation statuses.
    pub operation_statuses: Vec<OperationStatus>,
    /// The operation types in the order of the specification.
    pub operation_types: Vec<String>,
    /// The error table.
    pub errors: Vec<ErrorEntry>,
    /// False on the relay, true on the indexer.
    pub historical_balance_lookup: bool,
    /// Never present on this chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_start_index: Option<u64>,
    /// Empty.
    pub call_methods: Vec<Value>,
    /// Empty.
    pub balance_exemptions: Vec<Value>,
    /// False.
    pub mempool_coins: bool,
    /// `lower_case`.
    pub block_hash_case: String,
    /// `lower_case`.
    pub transaction_hash_case: String,
}

/// One operation active at the next height.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveOperation {
    /// The operation group.
    pub type_group: u32,
    /// The operation number.
    #[serde(rename = "type")]
    pub type_number: u32,
    /// The operation's name.
    pub type_name: String,
}

/// What a signer reads online.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionsMetadata {
    /// The transaction formats in force at the next height.
    pub transaction_formats: Vec<u32>,
    /// The header versions in force at the next height.
    pub header_versions: Vec<u32>,
    /// The operations active at the next height.
    pub operations: Vec<ActiveOperation>,
}

/// `/network/options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    /// The versions.
    pub version: Version,
    /// What the node allows.
    pub allow: Allow,
    /// The formats and operations at the next height.
    pub metadata: OptionsMetadata,
    /// History versions this server accepts on block reads and transaction searches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_versions: Option<Vec<u32>>,
}

/// The token of a network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    /// The symbol.
    pub symbol: String,
    /// The decimal places.
    pub decimals: u32,
}

/// The signature scheme the network uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CryptoSummary {
    /// `ml-dsa-65`.
    pub signature_scheme: String,
    /// The scheme id.
    pub scheme_id: u32,
    /// The public key length.
    pub public_key_bytes: u32,
    /// The signature length.
    pub signature_bytes: u32,
    /// The address length.
    pub address_bytes: u32,
}

/// One applied entry of the milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneEntry {
    /// The entry's height.
    pub height: u64,
    /// The entry's fingerprint.
    pub fingerprint: Hash32,
}

/// The first milestone above the tip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextMilestone {
    /// Its height.
    pub height: u64,
}

/// `/network/configuration`: the network's identity and the consensus values at the tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Configuration {
    /// The chain id.
    pub chain_id: u64,
    /// The network's name.
    pub network: String,
    /// The address prefix.
    pub hrp: String,
    /// The epoch as `YYYY-MM-DDTHH:MM:SSZ`.
    pub epoch: String,
    /// The epoch in seconds since 1970.
    pub epoch_unix: u64,
    /// The genesis block id.
    pub genesis_hash: Hash32,
    /// The genesis ceremony id.
    pub ceremony_id: Hash32,
    /// The token.
    pub token: Token,
    /// The signature scheme.
    pub crypto: CryptoSummary,
    /// The applied entries in height order.
    pub milestones: Vec<MilestoneEntry>,
    /// The first entry above the tip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_milestone: Option<NextMilestone>,
    /// The consensus values in force at the tip, in the spelling of `milestones.json`.
    pub milestone: Map<String, Value>,
}

/// The witness allowance per scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessAllowance {
    /// Bytes of allowance per ML-DSA-65 signature.
    #[serde(rename = "ml-dsa-65")]
    pub ml_dsa_65: u64,
}

/// The fee parameters for the next block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeParameters {
    /// Base units of ROOT per fee unit.
    #[serde(with = "dec")]
    pub min_fee: u128,
    /// Allowance per signature.
    pub witness_allowance: WitnessAllowance,
    /// The burned part of every fee.
    pub fee_basis_points: u32,
    /// The smallest ROOT burn.
    #[serde(with = "dec")]
    pub burn_minimum: u128,
    /// Add-on bytes by operation name.
    pub add_on_bytes: Map<String, Value>,
}

/// A fee estimate asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeQuery {
    /// An operation name.
    pub operation: String,
    /// The length of the whole transaction in bytes.
    pub size: u64,
    /// The number of ML-DSA-65 signatures in it.
    pub signatures: u32,
    /// The fee units of the operation, for the asset group: the number of entries of a
    /// `TIME_LOCK_TRANSFER`, 1 for every other type. Left out it is 1 (the node refuses the
    /// member where no feature of the asset release is in force).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<u32>,
}

/// A fee estimate answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeEstimate {
    /// The operation name asked for.
    pub operation: String,
    /// The size asked for.
    pub size: u64,
    /// The signature count asked for.
    pub signatures: u32,
    /// The units asked for, when the node echoes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units: Option<u32>,
    /// The fee units of the floor.
    pub fee_units: u64,
    /// The fee floor in base units.
    #[serde(with = "dec")]
    pub fee: u128,
}

/// `/network/fees`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fees {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The parameters for the next block.
    pub fees: FeeParameters,
    /// The estimates, when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimates: Option<Vec<FeeEstimate>>,
}

/// `/block`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockAnswer {
    /// The block.
    pub block: Block,
    /// The ids of the transactions left out, to be read with `/block/transaction`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_transactions: Option<Vec<TransactionIdentifier>>,
}

/// `/block/transaction` and `/mempool/transaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionAnswer {
    /// The transaction.
    pub transaction: Transaction,
}

/// `/mempool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MempoolPage {
    /// The pool's transactions in order of arrival.
    pub transaction_identifiers: Vec<TransactionIdentifier>,
    /// The number of entries, exact.
    pub total_count: u64,
    /// Where the next page starts, present only when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The nonce and existence of an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalanceMetadata {
    /// The confirmed nonce.
    #[serde(with = "dec")]
    pub nonce: u64,
    /// False for an address never credited.
    pub exists: bool,
}

/// `/account/balance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBalance {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The balances, all zero or positive.
    pub balances: Vec<Amount>,
    /// The nonce and existence.
    pub metadata: BalanceMetadata,
}

/// One kind of balance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalanceGroup {
    /// The balances of this kind.
    pub balances: Vec<Amount>,
    /// `spendable` today.
    pub balance_type: String,
    /// Fields per kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

/// `/account/all-balances`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllBalances {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// One entry per kind of balance.
    pub account_balances: Vec<BalanceGroup>,
}

/// How an account authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    /// No key on record yet.
    None,
    /// One account key.
    Key,
    /// An account key and a second key.
    KeyAndSecond,
    /// A multisig account.
    Multisig,
}

/// A member of a multisig account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMember {
    /// The member index.
    pub member: u32,
    /// The member key's id.
    pub key_id: Hash32,
    /// The key in hexadecimal, only when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// The authentication record of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authentication {
    /// The state.
    pub state: AuthState,
    /// The account key's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<Hash32>,
    /// The account key in hexadecimal, only when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The second key's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_key_id: Option<Hash32>,
    /// The second key in hexadecimal, only when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_key: Option<String>,
    /// The threshold of a multisig account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u32>,
    /// The members of a multisig account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<AuthMember>>,
}

/// One share of an account's vote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteEntry {
    /// The validator's name.
    pub validator: String,
    /// The share in basis points.
    pub basis_points: u32,
}

/// The validator record of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorSummary {
    /// The validator's name.
    pub name: String,
    /// `active`, `resigned_temporary` or `resigned_permanent`.
    pub status: String,
}

/// `/account/details`: what a signer reads before it builds a transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDetails {
    /// The block it was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The address.
    pub address: String,
    /// False for an address never credited.
    pub exists: bool,
    /// The confirmed nonce.
    #[serde(with = "dec")]
    pub nonce: u64,
    /// The highest nonce among the account's transactions in this node's pool, or `nonce`.
    #[serde(with = "dec")]
    pub mempool_nonce: u64,
    /// The authentication record.
    pub authentication: Authentication,
    /// The name the account holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The account's vote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<Vec<VoteEntry>>,
    /// The validator record, when the account is or was a validator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validator: Option<ValidatorSummary>,
    /// Whether the account ever was a validator.
    pub ever_validator: bool,
    /// Where the asset layer is in force: the account's balances (`/account/balance` without
    /// `currencies`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balances: Option<Vec<Amount>>,
    /// Where a time-lock or hash-lock feature is in force: the account's open locks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locks: Option<super::locks::AccountLockSummary>,
}
