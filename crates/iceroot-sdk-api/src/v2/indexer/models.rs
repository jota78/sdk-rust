//! The requests and answers of the indexer's own routes, in the indexer's field names.
//!
//! Every answer type reads and writes the indexer's JSON form, so an answer read into these types
//! and written out again is the answer. Text a validator chose (a declaration, a memo) is data:
//! the SDK never interprets it and a display escapes it.

use serde::{Deserialize, Serialize};

use crate::v2::scalar::{Hash32, dec};
use crate::v2::types::{Amount, Authentication, BlockIdentifier, Currency, Transaction, VoteEntry};
use crate::v2::{TransactionIdentifier, ValidatorStatus};

/// The state of an indexer (`/indexer/status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexerState {
    /// Following the relay and caught up or close to it.
    Following,
    /// Behind the relay and applying blocks.
    CatchingUp,
    /// The configured relay is of another chain than the indexer's.
    ChainMismatch,
    /// A block was refused by the state rules and the indexer stopped.
    Halted,
}

/// The relay as the indexer last saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayView {
    /// The relay's tip.
    pub tip_index: u64,
    /// Whether the relay said it was synced.
    pub synced: bool,
}

/// The retained range of the event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRange {
    /// The oldest id kept.
    pub oldest_id: u64,
    /// The newest id.
    pub newest_id: u64,
}

/// History cleanup progress. A matching index snapshot may still serve reads during cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealing {
    /// Highest block sealed by the primary.
    pub primary_cursor: u64,
    /// Highest block processed by the index.
    pub index_cursor: u64,
    /// Number of heights the index has yet to process.
    pub lag: u64,
}

/// `/indexer/status`: the chain the indexer is bound to and how far it has come.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexerStatus {
    /// The chain id the indexer recorded at its first block.
    pub chain_id: u64,
    /// The genesis hash it recorded.
    pub genesis_hash: Hash32,
    /// The ceremony id it recorded.
    pub ceremony_id: Hash32,
    /// The indexed tip.
    pub indexed_block_identifier: BlockIdentifier,
    /// The indexed tip's time in milliseconds since 1970.
    pub indexed_timestamp: u64,
    /// The state.
    pub state: IndexerState,
    /// The relay as last seen; absent when it was never reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayView>,
    /// The retained range of the event stream; absent while it is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<EventRange>,
    /// The indexer's software version.
    pub software_version: String,
    /// Cleanup progress when the indexer reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealing: Option<Sealing>,
}

/// How the conditions of a transaction search combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Operator {
    /// Every given condition holds (the default).
    And,
    /// At least one given condition holds.
    Or,
}

/// The status filter of a transaction search: the one status the index keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationStatusFilter {
    /// `SUCCESS`.
    #[serde(rename = "SUCCESS")]
    Success,
}

/// The conditions of `/search/transactions`. Every field is optional; with none, every
/// transaction matches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransactionSearch {
    /// How the conditions combine (default `and`).
    pub operator: Option<Operator>,
    /// The lowest height, inclusive.
    pub min_block: Option<u64>,
    /// The highest height, inclusive; also reads the index as if that block were the tip.
    pub max_block: Option<u64>,
    /// A transaction id (for a block-level transaction, the block id).
    pub transaction: Option<Hash32>,
    /// An address: the operation's account (`account_identifier`).
    pub account: Option<String>,
    /// An address: the operation's account (`address`).
    pub address: Option<String>,
    /// The operation's amount is in this currency.
    pub currency: Option<Currency>,
    /// The operation's status.
    pub status: Option<OperationStatusFilter>,
    /// An operation type name, for example `TRANSFER`.
    pub operation_type: Option<String>,
    /// `true` is the same as the status `SUCCESS`; `false` matches nothing.
    pub success: Option<bool>,
    /// The transaction's sender.
    pub sender: Option<String>,
    /// An address the transaction credits, by the received table.
    pub recipient: Option<String>,
    /// The transaction's memo is exactly this text.
    pub memo: Option<String>,
}

/// A transaction a search found, with its block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundTransaction {
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// The transaction in the view form, with its confirmations.
    pub transaction: Transaction,
}

/// `/search/transactions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionSearchAnswer {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The matches, newest block first.
    pub transactions: Vec<FoundTransaction>,
    /// How many match.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// Whether the log entry is a block added or one removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockEventKind {
    /// A block was applied.
    BlockAdded,
    /// A block was reverted.
    BlockRemoved,
}

/// An entry of the block event log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockEvent {
    /// The sequence number, from 0 without gaps.
    pub sequence: u64,
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Added or removed.
    #[serde(rename = "type")]
    pub kind: BlockEventKind,
}

/// `/events/blocks`: the log a client reads after a `reset` of the stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockEventLog {
    /// The highest sequence number available.
    pub max_sequence: u64,
    /// The events in sequence order.
    pub events: Vec<BlockEvent>,
}

/// The conditions of `/search/blocks`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockSearch {
    /// Only blocks produced by this validator.
    pub validator: Option<crate::v2::ValidatorId>,
    /// The lowest height, inclusive.
    pub min_block: Option<u64>,
    /// The highest height, inclusive.
    pub max_block: Option<u64>,
    /// The earliest block time in milliseconds since 1970, inclusive.
    pub min_time_ms: Option<u64>,
    /// The latest block time in milliseconds since 1970, inclusive.
    pub max_time_ms: Option<u64>,
}

/// A block as the block search lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockSummary {
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Its time in milliseconds since 1970.
    pub timestamp: u64,
    /// The producer's address.
    pub producer: String,
    /// The block's round.
    pub round: u64,
    /// The number of transactions.
    pub number_of_transactions: u64,
    /// The payload length in bytes.
    pub payload_length: u64,
    /// The fees in the block.
    #[serde(with = "dec")]
    pub total_fee: u128,
    /// The block reward.
    #[serde(with = "dec")]
    pub reward: u128,
    /// What the producer received.
    #[serde(with = "dec")]
    pub forger_payout: u128,
}

/// `/search/blocks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockSearchAnswer {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The blocks, newest first.
    pub blocks: Vec<BlockSummary>,
    /// How many match.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The conditions of `/search/missed-slots`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MissedSlotSearch {
    /// Only slots scheduled for this validator.
    pub validator: Option<crate::v2::ValidatorId>,
    /// The lowest height of the block that followed the gap.
    pub min_block: Option<u64>,
    /// The highest height of the block that followed the gap.
    pub max_block: Option<u64>,
    /// The earliest slot start in milliseconds since 1970.
    pub min_time_ms: Option<u64>,
    /// The latest slot start in milliseconds since 1970.
    pub max_time_ms: Option<u64>,
}

/// The validator scheduled for a missed slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotValidator {
    /// Its name.
    pub name: String,
    /// Its account address.
    pub address: String,
}

/// A slot with no block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedSlot {
    /// The slot number.
    pub slot: u64,
    /// The slot's start in milliseconds since 1970.
    pub time_ms: u64,
    /// The slot's start in seconds since the network epoch.
    pub time_seconds: u64,
    /// The validator scheduled for it.
    pub validator: SlotValidator,
    /// The block that followed the gap.
    pub next_block_identifier: BlockIdentifier,
}

/// `/search/missed-slots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedSlotAnswer {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The missed slots, newest first.
    pub missed_slots: Vec<MissedSlot>,
    /// How many match.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The conditions of `/search/votes`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoteSearch {
    /// Only votes sent by this address.
    pub voter: Option<String>,
    /// Only votes whose list names this validator.
    pub validator: Option<crate::v2::ValidatorId>,
    /// The lowest height, inclusive.
    pub min_block: Option<u64>,
    /// The highest height, inclusive.
    pub max_block: Option<u64>,
}

/// One applied `VOTE` transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteRecord {
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The transaction.
    pub transaction_identifier: TransactionIdentifier,
    /// Its index in the block.
    pub position: u64,
    /// The sender.
    pub voter: String,
    /// The vote's list; empty for a withdrawal.
    pub votes: Vec<VoteEntry>,
}

/// `/search/votes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteSearchAnswer {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The votes, newest first.
    pub votes: Vec<VoteRecord>,
    /// How many match.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The kind of a row of the received table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ReceivedKind {
    /// A record of a genesis issuance.
    Issue,
    /// An output of a transfer.
    Transfer,
    /// A donation payout of a block.
    Donation,
    /// A block's forger payout.
    Reward,
    /// A list entry of an asset creation, or the creator's remainder.
    AssetCreate,
    /// An entry a time-lock claim claims.
    TimeLockClaim,
    /// A hash-lock claim.
    HtlcClaim,
    /// A hash-lock refund.
    HtlcRefund,
    /// A credit of a swap, to the taker or the maker.
    Swap,
    /// A kind a later release adds.
    Other(String),
}

impl ReceivedKind {
    /// Whether the row belongs to a transaction (as opposed to a block). A kind this release does
    /// not know is not one.
    pub fn is_transaction_borne(&self) -> bool {
        !matches!(
            self,
            ReceivedKind::Donation | ReceivedKind::Reward | ReceivedKind::Other(_)
        )
    }

    /// Whether the row names the account the units came from: every transaction kind but a
    /// genesis issue (`indexer.md`, section 3).
    pub fn has_sender(&self) -> bool {
        self.is_transaction_borne() && *self != ReceivedKind::Issue
    }
}

impl From<String> for ReceivedKind {
    fn from(name: String) -> Self {
        match name.as_str() {
            "issue" => ReceivedKind::Issue,
            "transfer" => ReceivedKind::Transfer,
            "donation" => ReceivedKind::Donation,
            "reward" => ReceivedKind::Reward,
            "asset_create" => ReceivedKind::AssetCreate,
            "time_lock_claim" => ReceivedKind::TimeLockClaim,
            "htlc_claim" => ReceivedKind::HtlcClaim,
            "htlc_refund" => ReceivedKind::HtlcRefund,
            "swap" => ReceivedKind::Swap,
            _ => ReceivedKind::Other(name),
        }
    }
}

impl From<ReceivedKind> for String {
    fn from(kind: ReceivedKind) -> String {
        match kind {
            ReceivedKind::Issue => "issue".to_owned(),
            ReceivedKind::Transfer => "transfer".to_owned(),
            ReceivedKind::Donation => "donation".to_owned(),
            ReceivedKind::Reward => "reward".to_owned(),
            ReceivedKind::AssetCreate => "asset_create".to_owned(),
            ReceivedKind::TimeLockClaim => "time_lock_claim".to_owned(),
            ReceivedKind::HtlcClaim => "htlc_claim".to_owned(),
            ReceivedKind::HtlcRefund => "htlc_refund".to_owned(),
            ReceivedKind::Swap => "swap".to_owned(),
            ReceivedKind::Other(name) => name,
        }
    }
}

/// The conditions of `/account/received` besides the account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceivedQuery {
    /// The row kinds; empty is the node's default, the transaction-borne kinds.
    pub kinds: Vec<ReceivedKind>,
    /// Only credits in this currency.
    pub currency: Option<Currency>,
    /// The lowest height, inclusive.
    pub min_block: Option<u64>,
    /// The highest height, inclusive.
    pub max_block: Option<u64>,
}

/// One credit of the received table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedRow {
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The transaction, or the block id for a block-level kind.
    pub transaction_identifier: TransactionIdentifier,
    /// The transaction's position in the block for `issue` and `transfer`; the block's number of
    /// transactions for `donation` and `reward`.
    pub index: u64,
    /// The kind.
    pub kind: ReceivedKind,
    /// The credited address.
    pub address: String,
    /// The sender; absent for rows that have no sending account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    /// The amount credited (positive).
    pub amount: Amount,
}

/// `/account/received`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedAnswer {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The rows, newest block first.
    pub rows: Vec<ReceivedRow>,
    /// How many match.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// What happened to an account's keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum KeyEventKind {
    /// The key a nonce-1 transaction carried.
    AccountKeyCarried,
    /// The account key was replaced.
    AccountKeyRotated,
    /// A second key was registered.
    SecondKeyRegistered,
    /// The second key was replaced.
    SecondKeyRotated,
    /// The account became a multisig account.
    MultisigRegistered,
    /// An event a later release adds.
    Other(String),
}

const KEY_EVENTS: [(&str, KeyEventKind); 5] = [
    ("account_key_carried", KeyEventKind::AccountKeyCarried),
    ("account_key_rotated", KeyEventKind::AccountKeyRotated),
    ("second_key_registered", KeyEventKind::SecondKeyRegistered),
    ("second_key_rotated", KeyEventKind::SecondKeyRotated),
    ("multisig_registered", KeyEventKind::MultisigRegistered),
];

impl From<String> for KeyEventKind {
    fn from(name: String) -> Self {
        KEY_EVENTS
            .iter()
            .find(|(known, _)| *known == name)
            .map_or(KeyEventKind::Other(name), |(_, kind)| kind.clone())
    }
}

impl From<KeyEventKind> for String {
    fn from(kind: KeyEventKind) -> String {
        match kind {
            KeyEventKind::Other(name) => name,
            known => KEY_EVENTS
                .iter()
                .find(|(_, candidate)| *candidate == known)
                .map(|(name, _)| (*name).to_owned())
                .unwrap_or_default(),
        }
    }
}

/// One event of an account's key history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The transaction.
    pub transaction_identifier: TransactionIdentifier,
    /// What happened.
    pub event: KeyEventKind,
    /// The new key's id; not for `multisig_registered`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<Hash32>,
    /// The key a rotation replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_key_id: Option<Hash32>,
    /// For `multisig_registered`, the threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u32>,
    /// For `multisig_registered`, the member key ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<Hash32>>,
    /// The key in hexadecimal, only with `include_keys`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// `/account/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountKeys {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The account's record at the stamp.
    pub authentication: Authentication,
    /// The key history in chronological order.
    pub events: Vec<KeyEvent>,
}

/// A validator's seat in one round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorRound {
    /// The round.
    pub round: u64,
    /// The block after which the round's snapshot was taken.
    pub snapshot_block_identifier: BlockIdentifier,
    /// Its time in milliseconds since 1970.
    pub snapshot_time_ms: u64,
    /// Its time in seconds since the network epoch.
    pub snapshot_time_seconds: u64,
    /// The rank among the active validators at the snapshot.
    pub rank: u32,
    /// Whether the rank was within the seats.
    pub seated: bool,
    /// The weight at the snapshot.
    #[serde(with = "dec")]
    pub vote_weight: u128,
    /// The accounts that carried weight for the validator.
    pub voters: u64,
}

/// `/validator/rounds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundHistory {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The rounds, newest first.
    pub rounds: Vec<ValidatorRound>,
    /// How many match.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// One `SHARE_DECLARE` of a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermsEntry {
    /// The declaring transaction's block.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The declaring transaction.
    pub transaction_identifier: TransactionIdentifier,
    /// The share, in basis points.
    pub share_basis_points: u32,
    /// The interval in days (1 or 7).
    pub interval_days: u32,
    /// Where the share is paid from.
    pub payout_address: String,
    /// When the terms take effect, in milliseconds since 1970.
    pub effective_from_ms: u64,
    /// When the terms take effect, in seconds since the network epoch.
    pub effective_from_seconds: u64,
}

/// `/validator/terms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermsTimeline {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The entry in force at the stamp's time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_force: Option<TermsEntry>,
    /// Every declaration, oldest first.
    pub terms: Vec<TermsEntry>,
    /// How many there are.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The state of a reward-sharing interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntervalState {
    /// Ended, with the receipt window still open.
    Settling,
    /// Ended and past its receipt window.
    Closed,
}

/// The terms in force for an interval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntervalTerms {
    /// The share, in basis points.
    pub share_basis_points: u32,
    /// The interval in days.
    pub interval_days: u32,
    /// Where the share is paid from.
    pub payout_address: String,
}

/// One voter's line of an interval or a summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoterLine {
    /// What the voter was owed.
    #[serde(with = "dec")]
    pub expected: u128,
    /// What the voter received.
    #[serde(with = "dec")]
    pub credited: u128,
    /// `expected - credited`.
    #[serde(with = "dec")]
    pub shortfall: u128,
}

/// A reward-sharing interval and what was measured in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingInterval {
    /// The start, in seconds since the network epoch.
    pub start_seconds: u64,
    /// The end (exclusive).
    pub end_seconds: u64,
    /// The start in milliseconds since 1970.
    pub start_ms: u64,
    /// The end in milliseconds since 1970.
    pub end_ms: u64,
    /// Settling or closed.
    pub state: IntervalState,
    /// The terms in force.
    pub terms: IntervalTerms,
    /// The validator's forger payouts in the interval.
    #[serde(with = "dec")]
    pub pool: u128,
    /// `pool * share / 10,000`, rounded down.
    #[serde(with = "dec")]
    pub owed: u128,
    /// The sum of the voters' expected shares.
    #[serde(with = "dec")]
    pub expected: u128,
    /// The sum of the voters' credits.
    #[serde(with = "dec")]
    pub credited: u128,
    /// `expected - credited`.
    #[serde(with = "dec")]
    pub shortfall: u128,
    /// Every ROOT output the payout address paid in the receipt window.
    #[serde(with = "dec")]
    pub paid_total: u128,
    /// `1,000,000 * credited / expected`, rounded down; 1,000,000 when nothing was expected.
    pub ratio_ppm: u64,
    /// Present only when the interval is closed: whether `shortfall > 0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shows_shortfall: Option<bool>,
    /// The round snapshots in the interval.
    pub snapshots: u64,
    /// The asked voter's line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voter: Option<VoterLine>,
}

/// The sums over the closed intervals of the selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingSummary {
    /// How many closed intervals.
    pub closed_intervals: u64,
    /// How many of them show a shortfall.
    pub intervals_with_shortfall: u64,
    /// The sum of `expected`.
    #[serde(with = "dec")]
    pub expected: u128,
    /// The sum of `credited`.
    #[serde(with = "dec")]
    pub credited: u128,
    /// `expected - credited`.
    #[serde(with = "dec")]
    pub shortfall: u128,
    /// The measured payout ratio, in parts per million.
    pub ratio_ppm: u64,
    /// The asked voter's sums.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voter: Option<VoterLine>,
}

/// `/validator/sharing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingAnswer {
    /// The block the measurement was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The intervals, newest first.
    pub intervals: Vec<SharingInterval>,
    /// The sums over the whole selection.
    pub summary: SharingSummary,
    /// How many intervals the selection holds.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// One candidate declaration memo of a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationRecord {
    /// The block.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The transaction that carried the memo.
    pub transaction_identifier: TransactionIdentifier,
    /// The memo text, which a client displays escaped and never interprets.
    pub memo: String,
    /// Whether the memo is a well-formed declaration.
    pub parsed: bool,
    /// The operator, when parsed and declared (text the validator chose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    /// The host, when parsed and declared (text the validator chose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The country, when parsed and declared (two capital letters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Present when parsed: all three fields were declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
}

/// `/validator/declarations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationsAnswer {
    /// The block the index was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The newest parsed declaration, which applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<DeclarationRecord>,
    /// Every candidate memo, newest first.
    pub declarations: Vec<DeclarationRecord>,
    /// How many there are.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The self-funded vote share of a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Funding {
    /// The round of the snapshot used.
    pub snapshot_round: u64,
    /// The validator's weight at the snapshot.
    #[serde(with = "dec")]
    pub vote_weight: u128,
    /// The part of it from voters funded directly by the validator's account.
    #[serde(with = "dec")]
    pub self_funded_weight: u128,
    /// `10,000 * self_funded_weight / vote_weight`, rounded down.
    pub self_funded_bp: u32,
    /// The number of such voters.
    pub funded_voters: u64,
}

/// `/validator/funding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FundingAnswer {
    /// The block the measurement was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The figures.
    pub funding: Funding,
}

/// Why a reliability figure does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoFigure {
    /// The validator has not been seated for the window.
    InsufficientHistory,
    /// The window holds no slot of the validator.
    NoSlots,
}

/// One reliability window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReliabilityWindow {
    /// 30, 90 or 365.
    pub days: u32,
    /// Blocks produced.
    pub produced: u64,
    /// Slots missed.
    pub missed: u64,
    /// Seconds the validator held a seat inside the window.
    pub seated_seconds: u64,
    /// `1,000,000 * produced / (produced + missed)`, rounded down, when the figure exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ppm: Option<u32>,
    /// Why there is no figure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NoFigure>,
}

/// `/validator/reliability`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReliabilityAnswer {
    /// The block the figures were read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The as-of time in seconds since the network epoch.
    pub as_of_seconds: u64,
    /// One entry per requested window.
    pub windows: Vec<ReliabilityWindow>,
}

/// What a validator produced in the 30-day window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Production {
    /// Blocks produced.
    pub forged: u64,
    /// Blocks produced plus slots missed.
    pub assigned: u64,
}

/// The declaration that applies to a validator, as the snapshot carries it. The texts are
/// optional; `complete` is always present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationSummary {
    /// The operator (text the validator chose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    /// The host (text the validator chose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The country (two capital letters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Whether all three were declared.
    pub complete: bool,
}

/// What a validator's voters received in the 30-day window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payouts {
    /// The closed intervals in the window.
    pub intervals: u64,
    /// The sum of `expected`.
    #[serde(with = "dec")]
    pub expected: u128,
    /// The sum of `credited`.
    #[serde(with = "dec")]
    pub credited: u128,
    /// The vote weight times days.
    #[serde(with = "dec")]
    pub weight_days: u128,
    /// ROOT credited per unit of weight per day, in parts per billion; absent when
    /// `weight_days` is 0 or the value is above 2^53 - 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_weight_ppb: Option<u64>,
}

/// A validator as the snapshot carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotValidator {
    /// Its name.
    pub name: String,
    /// Its account address.
    pub address: String,
    /// Its status.
    pub status: ValidatorStatus,
    /// The height of its registration.
    pub registration_height: u64,
    /// The rank at the latest snapshot; absent when not ranked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<u32>,
    /// Membership in the effective roster, independent of the optional vote rank.
    /// For older indexers reporting the cutoff, cross-check the current relay roster.
    pub seated: bool,
    /// Seconds seated inside the 30-day window.
    pub seated_seconds: u64,
    /// The weight at the latest snapshot.
    #[serde(with = "dec")]
    pub vote_weight: u128,
    /// The accounts that carried weight.
    pub voters: u64,
    /// Blocks produced and assigned in the 30-day window.
    pub production: Production,
    /// The declaration that applies; absent for a validator with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declarations: Option<DeclarationSummary>,
    /// What its voters received; absent when no interval closed in the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payouts: Option<Payouts>,
    /// The self-funded vote share, in basis points.
    pub self_funded_bp: u32,
}

/// `/validator/snapshot`: what a wallet reads to fill a vote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotAnswer {
    /// The block the snapshot was read at.
    pub block_identifier: BlockIdentifier,
    /// Its time.
    pub timestamp: u64,
    /// The window of the measurements (30).
    pub window_days: u32,
    /// The active seats.
    pub seats: u32,
    /// The block time in seconds.
    pub block_time_seconds: u32,
    /// `indexer`.
    pub source: String,
    /// One record per registered validator, ordered by name.
    pub validators: Vec<SnapshotValidator>,
    /// How many validators there are.
    pub total_count: u64,
    /// Where the next page starts, when entries remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// The conditions of `/validator/sharing` besides the validator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharingQuery {
    /// Measure as of this block (default the indexed tip).
    pub block: Option<crate::v2::PartialBlockIdentifier>,
    /// Also report this voter's line.
    pub voter: Option<String>,
    /// Only intervals that ended within this many days before the stamp: 30, 90 or 365.
    pub window_days: Option<u32>,
}

macro_rules! next_paging {
    ($($answer:ident),* $(,)?) => {$(
        impl $answer {
            /// The page that follows this one (asked for as `asked`): `Ok(None)` when the list
            /// ends.
            ///
            /// # Errors
            ///
            /// [`Error::InvalidRequest`](crate::v2::Error::InvalidRequest) when entries remain but the node's paging does not
            /// reach them (an offset above 1,000,000): the listing is truncated, not complete.
            pub fn next_paging(
                &self,
                asked: crate::v2::Paging,
            ) -> Result<Option<crate::v2::Paging>, crate::v2::Error> {
                let Some(next) = self.next_offset else {
                    return Ok(None);
                };
                u32::try_from(next)
                    .map_err(|_| ())
                    .and_then(|offset| crate::v2::Paging::new(offset, asked.limit()).map_err(|_| ()))
                    .map(Some)
                    .map_err(|()| {
                        crate::v2::Error::invalid(
                            "the next page starts beyond the offset the node serves (1,000,000)",
                        )
                    })
            }
        }
    )*};
}

next_paging!(
    TransactionSearchAnswer,
    BlockSearchAnswer,
    MissedSlotAnswer,
    VoteSearchAnswer,
    ReceivedAnswer,
    RoundHistory,
    TermsTimeline,
    SharingAnswer,
    DeclarationsAnswer,
    SnapshotAnswer,
);
