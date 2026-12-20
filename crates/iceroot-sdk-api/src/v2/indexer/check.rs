//! The readers of the indexer's answers: each holds an answer to what was asked and to the
//! rules and formulas the specification states.

use super::declaration::{Declaration, DeclarationField, MEMO_MAX_BYTES, value_problem};
use super::models::{
    AccountKeys, BlockEventLog, BlockSearchAnswer, DeclarationRecord, DeclarationSummary,
    DeclarationsAnswer, FundingAnswer, IndexerStatus, IntervalState, KeyEventKind,
    MissedSlotAnswer, ReceivedAnswer, ReceivedKind, ReliabilityAnswer, ReliabilityWindow,
    RoundHistory, SharingAnswer, SharingInterval, SnapshotAnswer, TermsEntry, TermsTimeline,
    TransactionSearchAnswer, VoteSearchAnswer, VoterLine,
};
use crate::request::Response;
use crate::v2::error::{ChainMismatch, Error};
use crate::v2::records::{ValidatorId, lower_hex, name_ok};
use crate::v2::routes::{Context, Paging, address_shape, check_page, check_stamp, read};
use crate::v2::scalar::Hash32;
use crate::v2::types::{BlockIdentifier, Operation, TransactionMetadata};

const SECONDS_PER_DAY: u64 = 86_400;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
/// A seat held for this long makes a reliability figure exist.
const SEATED_FOR_FIGURE: u64 = 604_800;

fn ensure(ok: bool, what: &str) -> Result<(), Error> {
    if ok {
        Ok(())
    } else {
        Err(Error::bad(200, what))
    }
}

/// A block identifier in an answer: height 1 or more, and the pinned genesis hash at height 1.
fn block_ok(context: &Context, id: &BlockIdentifier) -> Result<(), Error> {
    ensure(id.index >= 1, "a block has height 1 or more")?;
    if id.index == 1
        && let Some(expected) = context.pin.genesis_hash()
        && expected != *id.hash.as_bytes()
    {
        return Err(Error::WrongChain(ChainMismatch::GenesisHash {
            expected: Hash32::from_bytes(expected).to_hex(),
            actual: id.hash.to_hex(),
        }));
    }
    Ok(())
}

/// The block identifiers the entries of a page name, read before the paging facts so that an
/// answer of another chain comes out as [`Error::WrongChain`] whatever else it gets wrong.
fn chain_ok<'a>(
    context: &Context,
    blocks: impl IntoIterator<Item = &'a BlockIdentifier>,
) -> Result<(), Error> {
    blocks
        .into_iter()
        .try_for_each(|block| block_ok(context, block))
}

/// A block an entry names: a valid identifier, not above the block the answer is stamped with
/// (an answer is computed as if the stamped block were the tip).
fn entry_ok(context: &Context, stamp: &BlockIdentifier, id: &BlockIdentifier) -> Result<(), Error> {
    block_ok(context, id)?;
    ensure(
        id.index <= stamp.index && (id.index != stamp.index || id.hash == stamp.hash),
        "an entry names a block above the one the answer is stamped with, or another block \
         at its height",
    )
}

/// The stamp of an answer: the block asked for, if one was named, and a valid identifier.
fn stamp_ok(context: &Context, stamp: &BlockIdentifier) -> Result<(), Error> {
    check_stamp(context, stamp)?;
    block_ok(context, stamp)
}

fn address_ok(context: &Context, text: &str) -> bool {
    address_shape(&context.hrp, text)
}

fn within(value: u64, low: Option<u64>, high: Option<u64>) -> bool {
    low.is_none_or(|low| value >= low) && high.is_none_or(|high| value <= high)
}

/// The paging rules, and the entries of the page lie within the total of the selection.
fn page_ok(context: &Context, count: usize, total: u64, next: Option<u64>) -> Result<(), Error> {
    let asked = context.paging.unwrap_or_else(Paging::first);
    let end = u64::from(asked.offset()).saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
    // An offset past the end gives an empty page; a page with entries lies within the total.
    ensure(
        count == 0 || end <= total,
        "the page holds more than the total says",
    )?;
    check_page(asked, count, total, next)
}

/// Whether the sequence never rises (`strict`: always falls).
fn falling<T: PartialOrd + Copy>(items: impl IntoIterator<Item = T>, strict: bool) -> bool {
    let mut previous: Option<T> = None;
    for item in items {
        if let Some(before) = previous
            && (item > before || (strict && item == before))
        {
            return false;
        }
        previous = Some(item);
    }
    true
}

/// Whether the sequence never falls.
fn rising<T: PartialOrd + Copy>(items: impl IntoIterator<Item = T>) -> bool {
    let mut previous: Option<T> = None;
    for item in items {
        if previous.is_some_and(|before| item < before) {
            return false;
        }
        previous = Some(item);
    }
    true
}

/// Milliseconds since 1970 of `seconds` after the network epoch.
fn ms_of(epoch_unix: u64, seconds: u64) -> Option<u64> {
    epoch_unix.checked_add(seconds)?.checked_mul(1000)
}

/// Seconds after the network epoch of a time in milliseconds since 1970 (whole seconds only).
fn seconds_of(epoch_unix: u64, ms: u64) -> Option<u64> {
    if ms.is_multiple_of(1000) {
        (ms / 1000).checked_sub(epoch_unix)
    } else {
        None
    }
}

/// `floor(value * numerator / 10,000)` without overflow, for a numerator up to 10,000.
fn basis_points(value: u128, numerator: u128) -> u128 {
    (value / 10_000)
        .saturating_mul(numerator)
        .saturating_add((value % 10_000).saturating_mul(numerator) / 10_000)
}

/// `floor(scale * part / whole)`; `None` when the product does not fit or `whole` is 0.
fn scaled_ratio(scale: u128, part: u128, whole: u128) -> Option<u128> {
    part.checked_mul(scale)?.checked_div(whole)
}

fn ppm(part: u128, whole: u128) -> Option<u64> {
    if whole == 0 {
        Some(1_000_000)
    } else {
        scaled_ratio(1_000_000, part, whole).and_then(|value| u64::try_from(value).ok())
    }
}

pub(super) fn status(response: &Response, context: &Context) -> Result<IndexerStatus, Error> {
    let status: IndexerStatus = read(response)?;
    context.pin.check(status.chain_id, &status.genesis_hash)?;
    if let Some(ceremony) = context.indexer.ceremony
        && ceremony != status.ceremony_id
    {
        return Err(Error::WrongChain(ChainMismatch::CeremonyId {
            expected: ceremony.to_hex(),
            actual: status.ceremony_id.to_hex(),
        }));
    }
    let tip = status.indexed_block_identifier;
    block_ok(context, &tip)?;
    ensure(
        status.chain_id != 0 && (tip.index != 1 || tip.hash == status.genesis_hash),
        "the indexed tip and the genesis hash do not agree",
    )?;
    ensure(
        status.relay.is_none_or(|relay| relay.tip_index >= 1)
            && status
                .events
                .is_none_or(|events| events.oldest_id >= 1 && events.oldest_id <= events.newest_id),
        "the status does not follow the specification",
    )?;
    Ok(status)
}

/// Whether one operation satisfies every operation condition of a search.
fn operation_meets(operation: &Operation, asked: &super::routes::Asked) -> bool {
    let account = operation.account.address.as_str();
    [&asked.account, &asked.address]
        .into_iter()
        .flatten()
        .all(|want| account.eq_ignore_ascii_case(want))
        && asked.asset.is_none_or(|want| {
            operation
                .amount
                .as_ref()
                .is_some_and(|amount| amount.currency.metadata.asset_id == want)
        })
        && (!asked.status_success || operation.status.as_deref() == Some("SUCCESS"))
        && asked
            .operation_type
            .as_ref()
            .is_none_or(|want| String::from(operation.kind.clone()) == *want)
}

pub(super) fn transactions(
    response: &Response,
    context: &Context,
) -> Result<TransactionSearchAnswer, Error> {
    let answer: TransactionSearchAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer
            .transactions
            .iter()
            .map(|found| &found.block_identifier),
    )?;
    page_ok(
        context,
        answer.transactions.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let asked = &context.indexer;
    let mut places = Vec::with_capacity(answer.transactions.len());
    for found in &answer.transactions {
        entry_ok(context, &answer.block_identifier, &found.block_identifier)?;
        let (position, sender, memo, shown) = match &found.transaction.metadata {
            TransactionMetadata::Transaction(details) => (
                details.position,
                Some(details.sender.as_str()),
                Some(details.memo.as_str()),
                details.confirmations.is_some(),
            ),
            TransactionMetadata::Block(level) => (Some(level.position), None, None, true),
        };
        let Some(position) = position.filter(|_| shown) else {
            return Err(Error::bad(
                200,
                "a found transaction has no position or confirmations",
            ));
        };
        places.push((found.block_identifier.index, position));
        // `min_block` and `max_block` are filters common to searches, not conditions: they hold
        // under `or` too. With `or` a transaction need not meet every other condition.
        ensure(
            within(
                found.block_identifier.index,
                asked.min_block,
                asked.max_block,
            ),
            "a found transaction is outside the heights asked for",
        )?;
        if !asked.or {
            ensure(
                context
                    .transaction
                    .is_none_or(|hash| found.transaction.transaction_identifier.hash == hash)
                    && asked.sender.as_ref().is_none_or(|want| {
                        sender.is_some_and(|got| got.eq_ignore_ascii_case(want))
                    })
                    && asked
                        .memo
                        .as_ref()
                        .is_none_or(|want| memo == Some(want.as_str())),
                "a found transaction does not meet the conditions asked for",
            )?;
            // One single operation satisfies every operation condition given.
            let operation_asked = asked.account.is_some()
                || asked.address.is_some()
                || asked.asset.is_some()
                || asked.status_success
                || asked.operation_type.is_some();
            ensure(
                !operation_asked
                    || found
                        .transaction
                        .operations
                        .iter()
                        .any(|operation| operation_meets(operation, asked)),
                "no single operation of a found transaction meets the operation conditions asked \
                 for",
            )?;
        }
    }
    ensure(
        falling(places, true),
        "the transactions are not newest first",
    )?;
    ensure(
        asked.or || !asked.success_false || answer.transactions.is_empty(),
        "a search for success false matches nothing",
    )?;
    Ok(answer)
}

pub(super) fn event_log(response: &Response, context: &Context) -> Result<BlockEventLog, Error> {
    let log: BlockEventLog = read(response)?;
    let asked = &context.indexer;
    for event in &log.events {
        block_ok(context, &event.block_identifier)?;
    }
    let consecutive = log
        .events
        .windows(2)
        .all(|pair| matches!(pair, [a, b] if a.sequence.checked_add(1) == Some(b.sequence)));
    let first = log.events.first().map(|event| event.sequence);
    // The page starts at the offset asked for, or `limit` events before the end; it holds
    // every event from there to the end, up to `limit`. (An empty log gives an empty page.)
    let start = asked.event_offset.unwrap_or_else(|| {
        log.max_sequence
            .saturating_add(1)
            .saturating_sub(u64::from(asked.event_limit))
    });
    let available = log.max_sequence.saturating_add(1).saturating_sub(start);
    let expected = available.min(u64::from(asked.event_limit));
    let held = u64::try_from(log.events.len()).ok();
    // A page holds every event from its start to the end, up to `limit`; it is empty only
    // past the end. (The specification does not say what `max_sequence` is for a log with no
    // event: such a log reads as a refusal here, and `/indexer/status` shows it as no `events`.)
    let placed = if log.events.is_empty() {
        expected == 0
    } else {
        first == Some(start) && held == Some(expected)
    };
    ensure(
        consecutive && placed,
        "the event log does not follow the specification",
    )?;
    Ok(log)
}

pub(super) fn block_search(
    response: &Response,
    context: &Context,
) -> Result<BlockSearchAnswer, Error> {
    let answer: BlockSearchAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer.blocks.iter().map(|block| &block.block_identifier),
    )?;
    page_ok(
        context,
        answer.blocks.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let asked = &context.indexer;
    for block in &answer.blocks {
        entry_ok(context, &answer.block_identifier, &block.block_identifier)?;
        let by_address = match &context.asked.validator {
            Some(ValidatorId::Address(address)) => block.producer == *address,
            _ => true,
        };
        ensure(
            address_ok(context, &block.producer)
                && by_address
                && within(
                    block.block_identifier.index,
                    asked.min_block,
                    asked.max_block,
                )
                && within(block.timestamp, asked.min_time_ms, asked.max_time_ms),
            "a block does not meet the conditions asked for",
        )?;
    }
    ensure(
        falling(answer.blocks.iter().map(|b| b.block_identifier.index), true),
        "the blocks are not newest first",
    )?;
    Ok(answer)
}

pub(super) fn missed_slots(
    response: &Response,
    context: &Context,
) -> Result<MissedSlotAnswer, Error> {
    let answer: MissedSlotAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer
            .missed_slots
            .iter()
            .map(|slot| &slot.next_block_identifier),
    )?;
    page_ok(
        context,
        answer.missed_slots.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let asked = &context.indexer;
    for slot in &answer.missed_slots {
        entry_ok(
            context,
            &answer.block_identifier,
            &slot.next_block_identifier,
        )?;
        let who = match &context.asked.validator {
            Some(ValidatorId::Name(name)) => slot.validator.name == *name,
            Some(ValidatorId::Address(address)) => slot.validator.address == *address,
            None => true,
        };
        ensure(
            name_ok(&slot.validator.name)
                && address_ok(context, &slot.validator.address)
                && who
                && ms_of(asked.epoch_unix, slot.time_seconds) == Some(slot.time_ms)
                && within(
                    slot.next_block_identifier.index,
                    asked.min_block,
                    asked.max_block,
                )
                && within(slot.time_ms, asked.min_time_ms, asked.max_time_ms),
            "a missed slot does not meet the conditions asked for",
        )?;
    }
    ensure(
        falling(answer.missed_slots.iter().map(|slot| slot.slot), true),
        "the missed slots are not newest first",
    )?;
    Ok(answer)
}

pub(super) fn votes(response: &Response, context: &Context) -> Result<VoteSearchAnswer, Error> {
    let answer: VoteSearchAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer.votes.iter().map(|vote| &vote.block_identifier),
    )?;
    page_ok(
        context,
        answer.votes.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let asked = &context.indexer;
    for vote in &answer.votes {
        entry_ok(context, &answer.block_identifier, &vote.block_identifier)?;
        ensure(
            address_ok(context, &vote.voter)
                && asked
                    .voter
                    .as_ref()
                    .is_none_or(|want| vote.voter.eq_ignore_ascii_case(want))
                && asked
                    .voted_for
                    .as_ref()
                    .is_none_or(|name| vote.votes.iter().any(|entry| entry.validator == *name))
                && vote.votes.iter().all(|entry| name_ok(&entry.validator))
                && within(
                    vote.block_identifier.index,
                    asked.min_block,
                    asked.max_block,
                ),
            "a vote does not meet the conditions asked for",
        )?;
    }
    ensure(
        falling(
            answer
                .votes
                .iter()
                .map(|vote| (vote.block_identifier.index, vote.position)),
            true,
        ),
        "the votes are not newest first",
    )?;
    Ok(answer)
}

pub(super) fn received(response: &Response, context: &Context) -> Result<ReceivedAnswer, Error> {
    let answer: ReceivedAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(context, answer.rows.iter().map(|row| &row.block_identifier))?;
    page_ok(
        context,
        answer.rows.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let asked = &context.indexer;
    for row in &answer.rows {
        entry_ok(context, &answer.block_identifier, &row.block_identifier)?;
        // A kind this release does not know is judged by what every row shares.
        let known = !matches!(row.kind, ReceivedKind::Other(_));
        let kind_ok = if asked.kinds.is_empty() {
            row.kind.is_transaction_borne() || !known
        } else {
            asked.kinds.contains(&row.kind)
        };
        // Every transaction kind but `issue` names the account the units came from (the creator,
        // the lock's sender, the other party of a swap); a block-level row names the block as its
        // transaction; ROOT is the currency of every block-level row.
        let sender_ok = match &row.sender {
            Some(sender) => (row.kind.has_sender() || !known) && address_ok(context, sender),
            None => !row.kind.has_sender(),
        };
        // `issue` rows come from the genesis block alone; every other kind begins at height 2.
        let height_ok = (row.kind == ReceivedKind::Issue) == (row.block_identifier.index == 1);
        let tx_ok = row.kind.is_transaction_borne()
            || !known
            || row.transaction_identifier.hash == row.block_identifier.hash;
        let root_ok = row.kind.is_transaction_borne()
            || !known
            || row.amount.currency.metadata.asset_id == Hash32::from_bytes([0; 32]);
        let currency_ok = context.currencies.is_empty()
            || context
                .currencies
                .contains(&row.amount.currency.metadata.asset_id);
        ensure(
            kind_ok
                && sender_ok
                && height_ok
                && tx_ok
                && root_ok
                && currency_ok
                && row.address == context.address
                && row
                    .amount
                    .value
                    .non_negative()
                    .is_some_and(|value| value > 0)
                && within(row.block_identifier.index, asked.min_block, asked.max_block),
            "a row does not meet the conditions asked for",
        )?;
    }
    // Newest block first; within a block the reverse of the table order: the reward, the
    // donations, then the transactions' rows from the last position to the first.
    let rank = |row: &super::models::ReceivedRow| match row.kind {
        ReceivedKind::Reward => 0_u8,
        ReceivedKind::Donation => 1,
        _ => 2,
    };
    let in_order = answer.rows.windows(2).all(|pair| {
        matches!(pair, [a, b] if {
            let (a_block, b_block) = (a.block_identifier.index, b.block_identifier.index);
            a_block > b_block
                || (a_block == b_block
                    && (rank(a) < rank(b) || (rank(a) == rank(b) && (rank(a) < 2 || a.index >= b.index))))
        })
    });
    ensure(
        in_order,
        "the rows are not in the reverse of the table order",
    )?;
    Ok(answer)
}

pub(super) fn keys(response: &Response, context: &Context) -> Result<AccountKeys, Error> {
    let answer: AccountKeys = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    let asked = &context.indexer;
    let with_keys = context.asked.include_keys;
    for event in &answer.events {
        entry_ok(context, &answer.block_identifier, &event.block_identifier)?;
        let multisig = event.event == KeyEventKind::MultisigRegistered;
        let known = !matches!(event.event, KeyEventKind::Other(_));
        let shape_ok = !known
            || if multisig {
                let count = event.members.as_ref().map_or(0, Vec::len);
                event.key_id.is_none()
                    && count >= 2
                    && event
                        .threshold
                        .is_some_and(|threshold| (1..=count).contains(&(threshold as usize)))
            } else {
                event.key_id.is_some() && event.threshold.is_none() && event.members.is_none()
            };
        let key_ok = match &event.public_key {
            Some(text) => {
                with_keys && event.key_id.is_some() && !text.is_empty() && lower_hex(text)
            }
            None => true,
        };
        ensure(
            shape_ok
                && key_ok
                && within(
                    event.block_identifier.index,
                    asked.min_block,
                    asked.max_block,
                ),
            "a key event does not meet the conditions asked for",
        )?;
    }
    ensure(
        rising(
            answer
                .events
                .iter()
                .map(|event| event.block_identifier.index),
        ),
        "the key events are not in chronological order",
    )?;
    Ok(answer)
}

pub(super) fn rounds(response: &Response, context: &Context) -> Result<RoundHistory, Error> {
    let answer: RoundHistory = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer
            .rounds
            .iter()
            .map(|round| &round.snapshot_block_identifier),
    )?;
    page_ok(
        context,
        answer.rounds.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let asked = &context.indexer;
    for round in &answer.rounds {
        entry_ok(
            context,
            &answer.block_identifier,
            &round.snapshot_block_identifier,
        )?;
        ensure(
            round.round >= 1
                && round.rank >= 1
                && (round.vote_weight == 0 || round.voters > 0)
                && (round.round != 1 || round.snapshot_block_identifier.index == 1)
                && ms_of(asked.epoch_unix, round.snapshot_time_seconds)
                    == Some(round.snapshot_time_ms)
                && within(round.round, asked.min_round, asked.max_round),
            "a round does not meet the conditions asked for",
        )?;
    }
    ensure(
        falling(answer.rounds.iter().map(|round| round.round), true),
        "the rounds are not newest first",
    )?;
    Ok(answer)
}

/// The effective time of a declaration: the first multiple of its interval at least one day
/// after the declaring block.
fn effective_from(declared: u64, days: u32) -> Option<u64> {
    let length = u64::from(days).checked_mul(SECONDS_PER_DAY)?;
    declared
        .checked_add(SECONDS_PER_DAY)?
        .checked_add(length.checked_sub(1)?)?
        .checked_div(length)?
        .checked_mul(length)
}

fn terms_entry_ok(
    context: &Context,
    stamp: &BlockIdentifier,
    entry: &TermsEntry,
) -> Result<u64, Error> {
    entry_ok(context, stamp, &entry.block_identifier)?;
    let epoch = context.indexer.epoch_unix;
    let effective = seconds_of(epoch, entry.timestamp)
        .and_then(|declared| effective_from(declared, entry.interval_days));
    ensure(
        matches!(entry.interval_days, 1 | 7)
            && entry.share_basis_points <= 10_000
            && address_ok(context, &entry.payout_address)
            && effective == Some(entry.effective_from_seconds)
            && ms_of(epoch, entry.effective_from_seconds) == Some(entry.effective_from_ms),
        "a terms entry does not follow the specification",
    )?;
    Ok(entry.effective_from_seconds)
}

pub(super) fn terms(response: &Response, context: &Context) -> Result<TermsTimeline, Error> {
    let answer: TermsTimeline = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer
            .terms
            .iter()
            .chain(answer.in_force.iter())
            .map(|entry| &entry.block_identifier),
    )?;
    page_ok(
        context,
        answer.terms.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let now = seconds_of(context.indexer.epoch_unix, answer.timestamp)
        .ok_or_else(|| Error::bad(200, "the stamp is not a whole second"))?;
    let mut effective = Vec::with_capacity(answer.terms.len());
    for entry in &answer.terms {
        effective.push(terms_entry_ok(context, &answer.block_identifier, entry)?);
    }
    ensure(
        rising(
            answer
                .terms
                .iter()
                .map(|entry| entry.block_identifier.index),
        ),
        "the terms are not oldest first",
    )?;
    let in_force = match &answer.in_force {
        Some(entry) => Some((
            entry,
            terms_entry_ok(context, &answer.block_identifier, entry)?,
        )),
        None => None,
    };
    ensure(
        in_force.is_none_or(|(_, effective)| effective <= now),
        "the entry in force takes effect after the stamp",
    )?;
    let whole =
        context.paging.is_none_or(|paging| paging.offset() == 0) && answer.next_offset.is_none();
    if whole {
        let expected = answer
            .terms
            .iter()
            .zip(&effective)
            .rfind(|(_, effective)| **effective <= now)
            .map(|(entry, _)| entry);
        ensure(
            expected == answer.in_force.as_ref(),
            "the entry in force is not the latest that has taken effect",
        )?;
    }
    Ok(answer)
}

fn line_ok(line: &VoterLine) -> bool {
    line.credited <= line.expected && line.expected - line.credited == line.shortfall
}

fn interval_ok(
    context: &Context,
    stamp_seconds: u64,
    interval: &SharingInterval,
) -> Result<(), Error> {
    let epoch = context.indexer.epoch_unix;
    let days = u64::from(interval.terms.interval_days);
    let length = days.saturating_mul(SECONDS_PER_DAY);
    let closed = stamp_seconds
        >= interval
            .start_seconds
            .saturating_add(length.saturating_mul(2));
    let state_ok = match interval.state {
        IntervalState::Closed => closed,
        IntervalState::Settling => !closed,
    };
    let shows_ok = match interval.state {
        IntervalState::Closed => interval.shows_shortfall == Some(interval.shortfall > 0),
        IntervalState::Settling => interval.shows_shortfall.is_none(),
    };
    ensure(
        matches!(interval.terms.interval_days, 1 | 7)
            && interval.terms.share_basis_points <= 10_000
            && address_ok(context, &interval.terms.payout_address)
            && interval.start_seconds.is_multiple_of(length)
            && interval.end_seconds.checked_sub(interval.start_seconds) == Some(length)
            && interval.end_seconds <= stamp_seconds
            && ms_of(epoch, interval.start_seconds) == Some(interval.start_ms)
            && ms_of(epoch, interval.end_seconds) == Some(interval.end_ms)
            && state_ok
            && shows_ok
            && interval.owed
                == basis_points(interval.pool, u128::from(interval.terms.share_basis_points))
            && interval.expected <= interval.owed
            && (interval.snapshots > 0 || interval.expected == 0)
            && interval.credited <= interval.expected
            && interval.expected - interval.credited == interval.shortfall
            && ppm(interval.credited, interval.expected) == Some(interval.ratio_ppm)
            && interval.voter.is_some() == context.indexer.voter.is_some()
            && interval.voter.as_ref().is_none_or(|line| {
                line_ok(line)
                    && line.expected <= interval.expected
                    && line.credited <= interval.credited
            }),
        "an interval does not follow the specification",
    )
}

pub(super) fn sharing(response: &Response, context: &Context) -> Result<SharingAnswer, Error> {
    let answer: SharingAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    page_ok(
        context,
        answer.intervals.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    let now = seconds_of(context.indexer.epoch_unix, answer.timestamp)
        .ok_or_else(|| Error::bad(200, "the stamp is not a whole second"))?;
    for interval in &answer.intervals {
        interval_ok(context, now, interval)?;
        if let Some(days) = context.indexer.window_days {
            ensure(
                interval.end_seconds >= now.saturating_sub(u64::from(days) * SECONDS_PER_DAY),
                "an interval ended before the window",
            )?;
        }
    }
    ensure(
        falling(answer.intervals.iter().map(|i| i.start_seconds), true),
        "the intervals are not newest first",
    )?;
    let summary = &answer.summary;
    let line_present = summary.voter.is_some() == context.indexer.voter.is_some();
    ensure(
        line_present
            && summary.expected - summary.credited.min(summary.expected) == summary.shortfall
            && summary.credited <= summary.expected
            && ppm(summary.credited, summary.expected) == Some(summary.ratio_ppm)
            && summary.voter.as_ref().is_none_or(line_ok)
            && summary.intervals_with_shortfall <= summary.closed_intervals,
        "the summary does not follow the specification",
    )?;
    // The summary covers the whole selection, so it is at least what the page's closed
    // intervals add up to.
    let page_closed = answer
        .intervals
        .iter()
        .filter(|i| i.state == IntervalState::Closed);
    ensure(
        usize::try_from(summary.closed_intervals)
            .is_ok_and(|count| count >= page_closed.clone().count())
            && page_closed
                .clone()
                .try_fold(0u128, |total, i| total.checked_add(i.expected))
                .is_some_and(|total| summary.expected >= total),
        "the summary is smaller than the intervals of the page",
    )?;
    // When the page holds the whole selection the summary is the sum of its closed intervals.
    let whole =
        context.paging.is_none_or(|paging| paging.offset() == 0) && answer.next_offset.is_none();
    if whole {
        let closed: Vec<&SharingInterval> = answer
            .intervals
            .iter()
            .filter(|i| i.state == IntervalState::Closed)
            .collect();
        let sum = |pick: fn(&SharingInterval) -> u128| -> Option<u128> {
            closed
                .iter()
                .try_fold(0u128, |total, i| total.checked_add(pick(i)))
        };
        let shortfalls = closed.iter().filter(|i| i.shortfall > 0).count();
        ensure(
            usize::try_from(summary.closed_intervals).ok() == Some(closed.len())
                && usize::try_from(summary.intervals_with_shortfall).ok() == Some(shortfalls)
                && sum(|i| i.expected) == Some(summary.expected)
                && sum(|i| i.credited) == Some(summary.credited),
            "the summary is not the sum of the closed intervals",
        )?;
        if let Some(line) = &summary.voter {
            let voter_sum = |pick: fn(&VoterLine) -> u128| -> Option<u128> {
                closed.iter().try_fold(0u128, |total, i| {
                    total.checked_add(i.voter.as_ref().map(pick)?)
                })
            };
            ensure(
                voter_sum(|l| l.expected) == Some(line.expected)
                    && voter_sum(|l| l.credited) == Some(line.credited),
                "the summary's voter line is not the sum of the intervals' lines",
            )?;
        }
    }
    Ok(answer)
}

/// A declared text meets the rules of the values of the declaration memo.
fn declared_ok(field: DeclarationField, text: Option<&String>) -> bool {
    text.is_none_or(|text| value_problem(field, text).is_none())
}

fn declaration_ok(
    context: &Context,
    stamp: &BlockIdentifier,
    record: &DeclarationRecord,
) -> Result<(), Error> {
    entry_ok(context, stamp, &record.block_identifier)?;
    let fields = [&record.operator, &record.host, &record.country];
    let shape_ok = match Declaration::parse(&record.memo) {
        // The fields are the memo's, and `complete` says whether all three are there.
        Ok(declared) => {
            record.parsed
                && declared
                    == Declaration {
                        operator: record.operator.clone(),
                        host: record.host.clone(),
                        country: record.country.clone(),
                    }
                && record.complete == Some(declared.complete())
        }
        // An unparsed memo declares nothing.
        Err(_) => {
            !record.parsed
                && record.complete.is_none()
                && fields.iter().all(|field| field.is_none())
        }
    };
    ensure(
        !record.memo.is_empty() && record.memo.len() <= MEMO_MAX_BYTES && shape_ok,
        "a declaration does not follow the specification",
    )
}

pub(super) fn declarations(
    response: &Response,
    context: &Context,
) -> Result<DeclarationsAnswer, Error> {
    let answer: DeclarationsAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    chain_ok(
        context,
        answer
            .declarations
            .iter()
            .chain(answer.current.iter())
            .map(|record| &record.block_identifier),
    )?;
    page_ok(
        context,
        answer.declarations.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    for record in &answer.declarations {
        declaration_ok(context, &answer.block_identifier, record)?;
    }
    if let Some(current) = &answer.current {
        declaration_ok(context, &answer.block_identifier, current)?;
        ensure(
            current.parsed,
            "the declaration that applies is a parsed one",
        )?;
    }
    ensure(
        falling(
            answer.declarations.iter().map(|d| d.block_identifier.index),
            false,
        ),
        "the declarations are not newest first",
    )?;
    // `current` is the newest parsed declaration: on the first page it is the first parsed
    // entry, and when that page holds the whole list and none is parsed there is no `current`.
    let first_page = context.paging.is_none_or(|paging| paging.offset() == 0);
    let newest = answer.declarations.iter().find(|d| d.parsed);
    if first_page && (newest.is_some() || answer.next_offset.is_none()) {
        ensure(
            answer.current.as_ref() == newest,
            "the declaration that applies is not the newest parsed one",
        )?;
    }
    Ok(answer)
}

pub(super) fn funding(response: &Response, context: &Context) -> Result<FundingAnswer, Error> {
    let answer: FundingAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    let funding = &answer.funding;
    let share = if funding.vote_weight == 0 {
        Some(0)
    } else {
        scaled_ratio(10_000, funding.self_funded_weight, funding.vote_weight)
    };
    ensure(
        funding.self_funded_weight <= funding.vote_weight
            && share == Some(u128::from(funding.self_funded_bp))
            && (funding.funded_voters == 0) == (funding.self_funded_weight == 0),
        "the self-funded share does not follow the specification",
    )?;
    Ok(answer)
}

pub(super) fn reliability(
    response: &Response,
    context: &Context,
) -> Result<ReliabilityAnswer, Error> {
    let answer: ReliabilityAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    ensure(
        seconds_of(context.indexer.epoch_unix, answer.timestamp) == Some(answer.as_of_seconds),
        "the as-of time is not the stamp's",
    )?;
    let mut days: Vec<u32> = answer.windows.iter().map(|window| window.days).collect();
    days.sort_unstable();
    ensure(
        days == context.indexer.windows,
        "the windows are not the ones asked for",
    )?;
    for window in &answer.windows {
        let slots = u128::from(window.produced) + u128::from(window.missed);
        // The window is [max(0, T - L days), T]: a seat cannot have been held for longer.
        let covered = answer
            .as_of_seconds
            .min(u64::from(window.days) * SECONDS_PER_DAY);
        // The figure exists when the seat was held for 7 days and there is a slot; without a
        // slot after 7 days the reason is `no_slots`, before 7 days `insufficient_history`.
        let figure_ok = window.seated_seconds <= covered
            && match (window.ppm, window.reason) {
                (Some(figure), None) => {
                    window.seated_seconds >= SEATED_FOR_FIGURE
                        && slots > 0
                        && scaled_ratio(1_000_000, u128::from(window.produced), slots)
                            == Some(u128::from(figure))
                }
                (None, Some(super::models::NoFigure::NoSlots)) => {
                    window.seated_seconds >= SEATED_FOR_FIGURE && slots == 0
                }
                (None, Some(super::models::NoFigure::InsufficientHistory)) => {
                    window.seated_seconds < SEATED_FOR_FIGURE
                }
                _ => false,
            };
        ensure(
            figure_ok,
            "a reliability figure does not follow the specification",
        )?;
    }
    // The windows are nested ranges ending at the as-of time: counts and seat time do not
    // fall as the window grows, and windows that begin at the epoch are the same window.
    let mut nested: Vec<&ReliabilityWindow> = answer.windows.iter().collect();
    nested.sort_by_key(|window| window.days);
    let span = |window: &ReliabilityWindow| {
        answer
            .as_of_seconds
            .min(u64::from(window.days) * SECONDS_PER_DAY)
    };
    ensure(
        nested.windows(2).all(|pair| {
            matches!(pair, [a, b] if a.produced <= b.produced
                && a.missed <= b.missed
                && a.seated_seconds <= b.seated_seconds
                && (span(a) != span(b)
                    || (a.produced, a.missed, a.seated_seconds)
                        == (b.produced, b.missed, b.seated_seconds)))
        }),
        "the reliability windows contradict each other",
    )?;
    Ok(answer)
}

fn summary_ok(declaration: &DeclarationSummary) -> bool {
    let fields = [
        &declaration.operator,
        &declaration.host,
        &declaration.country,
    ];
    declaration.complete == fields.iter().all(|field| field.is_some())
        && declared_ok(DeclarationField::Operator, declaration.operator.as_ref())
        && declared_ok(DeclarationField::Host, declaration.host.as_ref())
        && declared_ok(DeclarationField::Country, declaration.country.as_ref())
}

pub(super) fn snapshot(response: &Response, context: &Context) -> Result<SnapshotAnswer, Error> {
    let answer: SnapshotAnswer = read(response)?;
    stamp_ok(context, &answer.block_identifier)?;
    page_ok(
        context,
        answer.validators.len(),
        answer.total_count,
        answer.next_offset,
    )?;
    ensure(
        answer.window_days == 30
            && answer.source == "indexer"
            && answer.seats >= 1
            && answer.block_time_seconds >= 1,
        "the snapshot's window, source, seats or block time do not follow the specification",
    )?;
    let now = seconds_of(context.indexer.epoch_unix, answer.timestamp)
        .ok_or_else(|| Error::bad(200, "the stamp is not a whole second"))?;
    let window_seconds = now.min(u64::from(answer.window_days) * SECONDS_PER_DAY);
    for validator in &answer.validators {
        let payouts_ok = validator.payouts.as_ref().is_none_or(|payouts| {
            let per_weight = if payouts.weight_days == 0 {
                None
            } else {
                scaled_ratio(1_000_000_000, payouts.credited, payouts.weight_days)
                    .and_then(|value| u64::try_from(value).ok())
                    .filter(|value| *value <= MAX_SAFE_INTEGER)
            };
            payouts.intervals >= 1
                && payouts.credited <= payouts.expected
                && payouts.per_weight_ppb == per_weight
        });
        ensure(
            name_ok(&validator.name)
                && address_ok(context, &validator.address)
                && validator.registration_height >= 1
                && validator.rank != Some(0)
                && validator.seated_seconds <= window_seconds
                && (validator.vote_weight == 0 || validator.voters > 0)
                && validator.production.forged <= validator.production.assigned
                && validator.self_funded_bp <= 10_000
                && payouts_ok
                && validator.declarations.as_ref().is_none_or(summary_ok),
            "a validator record does not follow the specification",
        )?;
    }
    ensure(
        answer
            .validators
            .windows(2)
            .all(|pair| matches!(pair, [a, b] if a.name < b.name)),
        "the validators are not ordered by name",
    )?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_declarations_effective_time_follows_the_worked_example_of_the_specification() {
        // Daily terms declared at second 100,000 take effect at 259,200 (day 3); weekly terms
        // declared at second 264,200 take effect at 604,800 (day 7).
        assert_eq!(effective_from(100_000, 1), Some(259_200));
        assert_eq!(effective_from(264_200, 7), Some(604_800));
        // Exactly 24 hours before a boundary is the boundary; one second later is the next.
        assert_eq!(effective_from(86_400, 1), Some(172_800));
        assert_eq!(effective_from(86_401, 1), Some(259_200));
        assert_eq!(effective_from(u64::MAX, 1), None);
    }

    #[test]
    fn the_stated_floors_are_exact() {
        // 5.32 ROOT at 2,000 basis points is 1.064 ROOT.
        assert_eq!(
            basis_points(5_320_000_000_000_000_000, 2000),
            1_064_000_000_000_000_000
        );
        assert_eq!(basis_points(9_999, 1), 0);
        assert_eq!(basis_points(10_001, 5000), 5000);
        // The measured payout ratio of the worked example, and 1 when nothing was expected.
        assert_eq!(
            ppm(339_400_000_000_000_000, 1_064_000_000_000_000_000),
            Some(318_984)
        );
        assert_eq!(ppm(0, 0), Some(1_000_000));
        assert_eq!(ppm(u128::MAX, 1), None);
        assert_eq!(scaled_ratio(10_000, 50, 250), Some(2000));
    }

    #[test]
    fn times_convert_between_the_epoch_and_milliseconds() {
        assert_eq!(ms_of(1_767_225_600, 24), Some(1_767_225_624_000));
        assert_eq!(seconds_of(1_767_225_600, 1_767_225_624_000), Some(24));
        assert_eq!(seconds_of(1_767_225_600, 1_767_225_624_001), None);
        assert_eq!(seconds_of(1_767_225_600, 1_000), None);
    }
}
