//! The vote library's snapshot from the indexer's `/validator/snapshot` route.
//!
//! The indexer keeps what a relay does not: the window's production, the declaration that
//! applies, the measured payouts and the self-funded share. [`vote_snapshot`] joins the pages of
//! one read of the route into an [`IndexerSnapshot`] and builds the snapshot with
//! [`VoteSnapshot::from_indexer`]. For a live selection, use [`vote_snapshot_with_relay`] so the
//! snapshot takes both the current round roster and each validator's live `vote_offline` status
//! from the relay's `/validator/list` at the same block. Every registered validator is kept,
//! resigned ones included, with its account, so [`VoteSnapshot::voter`] knows which accounts may
//! not vote.

use std::collections::BTreeMap;

use iceroot_sdk_api::v2::{RoundAnswer, SnapshotAnswer, ValidatorPage, ValidatorStatus};
use iceroot_vote::{
    Declarations, IndexerPayouts, IndexerSnapshot, IndexerValidator, Production, Resignation,
    SnapshotError, VoteSnapshot,
};
use thiserror::Error;

/// Why the pages of the snapshot route do not make a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SnapshotProblem {
    /// No page was given.
    #[error("no page of the snapshot was given")]
    NoPages,
    /// The pages are not of one read: another block, window, seat count, block time or source.
    #[error("the pages of the snapshot are not of one block")]
    MixedPages,
    /// The pages are not the successive pages of one read: a page (but the last) whose
    /// `next_offset` is not the number of validators up to and including it, or names that do
    /// not rise from one validator to the next.
    #[error("the pages of the snapshot are not successive pages of one read")]
    PagesOutOfOrder,
    /// The pages do not hold every validator the first page counts.
    #[error("the pages hold {held} validators of {total}")]
    Incomplete {
        /// The validators in the pages.
        held: u64,
        /// The count the indexer states.
        total: u64,
    },
    /// The seat count, roster or account identities do not agree.
    #[error("the snapshot does not account for the complete round roster")]
    Roster,
    /// The data is not a snapshot the vote library accepts.
    #[error("the vote library refuses the snapshot: {0}")]
    Vote(#[from] SnapshotError),
}

/// Build from checked snapshot pages and the current `/round/validators` answer on the same
/// chain. Use this when the indexer may still report the vote cutoff. Read the relay roster
/// first and request every page at that block, including its hash. Retry the complete read
/// on a mismatch. On a network that counts its rounds by height, a tip that ends a round
/// already reports the next round's roster (`first_height == index + 1` with zero blocks
/// produced on every seat), which is accepted. The indexer supplies rank and historical
/// measurements independently. It does not report which validators are offline: for a live
/// selection use [`vote_snapshot_with_relay`].
pub fn vote_snapshot_with_roster(
    mut pages: Vec<SnapshotAnswer>,
    roster: &RoundAnswer,
) -> Result<VoteSnapshot, SnapshotProblem> {
    let first = pages.first().ok_or(SnapshotProblem::NoPages)?;
    let next_round_at_tip = first
        .block_identifier
        .index
        .checked_add(1)
        .is_some_and(|next| roster.first_height == next)
        && roster
            .validators
            .iter()
            .all(|seat| seat.blocks_produced == 0);
    if first.block_identifier != roster.block_identifier
        || first.timestamp != roster.timestamp
        || first.seats != roster.seats
        || (roster.first_height > first.block_identifier.index && !next_round_at_tip)
    {
        return Err(SnapshotProblem::MixedPages);
    }
    let mut remaining: BTreeMap<_, _> = roster
        .validators
        .iter()
        .map(|seat| (seat.address.as_str(), seat.name.as_str()))
        .collect();
    if usize::try_from(roster.seats) != Ok(remaining.len())
        || remaining.len() != roster.validators.len()
    {
        return Err(SnapshotProblem::Roster);
    }
    for validator in pages.iter_mut().flat_map(|page| &mut page.validators) {
        let name = remaining.remove(validator.address.as_str());
        if name.is_some_and(|name| validator.name != name) {
            return Err(SnapshotProblem::Roster);
        }
        validator.seated = name.is_some();
    }
    if !remaining.is_empty() {
        return Err(SnapshotProblem::Roster);
    }
    vote_snapshot(&pages)
}

/// [`vote_snapshot_with_roster`] for a live selection: also takes over which validators the relay
/// reports offline (`vote_offline`). `listed` is every page of the same relay's `/validator/list`,
/// in order, read at the roster's block and timestamp with no status filter (`&[]`), resigned
/// validators included. Every page must match the roster's block and timestamp and share one
/// `total_count`, cover every validator once without gaps or out-of-order paging, and name the
/// exact same validators (by address and name) as the indexer snapshot. The indexer does not know
/// live offline status, so without this a mode can name a validator whose node stopped and the
/// relay refuses the vote. A validator the relay says nothing about (an older relay, or a view
/// without a pool record) keeps `None`, which means unknown and not offline.
pub fn vote_snapshot_with_relay(
    pages: Vec<SnapshotAnswer>,
    roster: &RoundAnswer,
    listed: &[ValidatorPage],
) -> Result<VoteSnapshot, SnapshotProblem> {
    let total = listed.first().ok_or(SnapshotProblem::NoPages)?.total_count;
    let mut held = 0u64;
    for (at, page) in listed.iter().enumerate() {
        if page.block_identifier != roster.block_identifier
            || page.timestamp != roster.timestamp
            || page.total_count != total
        {
            return Err(SnapshotProblem::MixedPages);
        }
        held = held.saturating_add(u64::try_from(page.validators.len()).unwrap_or(u64::MAX));
        let is_last = at + 1 == listed.len();
        if !is_last && (page.validators.is_empty() || page.next_offset != Some(held)) {
            return Err(SnapshotProblem::PagesOutOfOrder);
        }
    }
    if held != total {
        return Err(SnapshotProblem::Incomplete { held, total });
    }
    if listed.last().is_some_and(|page| page.next_offset.is_some()) {
        return Err(SnapshotProblem::PagesOutOfOrder);
    }
    let mut offline = BTreeMap::new();
    for validator in listed.iter().flat_map(|page| &page.validators) {
        let live = (validator.name.as_str(), validator.vote_offline);
        if offline.insert(validator.address.as_str(), live).is_some() {
            return Err(SnapshotProblem::Roster);
        }
    }
    let mut snapshot = vote_snapshot_with_roster(pages, roster)?;
    for record in &mut snapshot.records {
        match offline.remove(record.address.as_str()) {
            Some((name, vote_offline)) if name == record.name => {
                record.vote_offline = vote_offline;
            }
            _ => return Err(SnapshotProblem::Roster),
        }
    }
    if !offline.is_empty() {
        return Err(SnapshotProblem::Roster);
    }
    Ok(snapshot)
}

/// The vote snapshot of one read of `/validator/snapshot`, given as all its pages in order (read
/// every page at the block the first one was read at: `block` of the later requests is the first
/// answer's `block_identifier`). This uses the indexer's seat flags directly and leaves
/// `vote_offline` unknown (`None`). For a live selection use [`vote_snapshot_with_relay`]; when
/// only the current round roster is available, use [`vote_snapshot_with_roster`].
pub fn vote_snapshot(pages: &[SnapshotAnswer]) -> Result<VoteSnapshot, SnapshotProblem> {
    let first = pages.first().ok_or(SnapshotProblem::NoPages)?;
    if pages.iter().any(|page| {
        page.block_identifier != first.block_identifier
            || page.timestamp != first.timestamp
            || page.window_days != first.window_days
            || page.seats != first.seats
            || page.block_time_seconds != first.block_time_seconds
            || page.source != first.source
            || page.total_count != first.total_count
    }) {
        return Err(SnapshotProblem::MixedPages);
    }
    // Each page but the last says where the next one starts, and the names rise throughout.
    let mut held = 0u64;
    let mut last_name: Option<&str> = None;
    for (at, page) in pages.iter().enumerate() {
        held = held.saturating_add(u64::try_from(page.validators.len()).unwrap_or(u64::MAX));
        let is_last = at + 1 == pages.len();
        if !is_last && page.next_offset != Some(held) {
            return Err(SnapshotProblem::PagesOutOfOrder);
        }
        for validator in &page.validators {
            if last_name.is_some_and(|previous| previous >= validator.name.as_str()) {
                return Err(SnapshotProblem::PagesOutOfOrder);
            }
            last_name = Some(validator.name.as_str());
        }
    }
    if held != first.total_count {
        return Err(SnapshotProblem::Incomplete {
            held,
            total: first.total_count,
        });
    }
    let seated = pages
        .iter()
        .flat_map(|page| &page.validators)
        .filter(|v| v.seated)
        .count();
    if usize::try_from(first.seats) != Ok(seated) {
        return Err(SnapshotProblem::Roster);
    }
    if pages.last().is_some_and(|page| page.next_offset.is_some()) {
        return Err(SnapshotProblem::PagesOutOfOrder);
    }
    let validators = pages
        .iter()
        .flat_map(|page| page.validators.iter())
        .map(|validator| IndexerValidator {
            name: validator.name.clone(),
            address: validator.address.clone(),
            resignation: match validator.status {
                ValidatorStatus::Active => None,
                ValidatorStatus::ResignedTemporary => Some(Resignation::Temporary),
                ValidatorStatus::ResignedPermanent => Some(Resignation::Permanent),
            },
            registration_height: validator.registration_height,
            rank: validator.rank,
            seated: validator.seated,
            seated_seconds: validator.seated_seconds,
            vote_weight: validator.vote_weight,
            voters: validator.voters,
            production: Production {
                forged: validator.production.forged,
                assigned: validator.production.assigned,
            },
            declarations: validator
                .declarations
                .as_ref()
                .map(|declared| Declarations {
                    operator: declared.operator.clone(),
                    hosting: declared.host.clone(),
                    country: declared.country.clone(),
                    complete: declared.complete,
                }),
            payouts: validator.payouts.as_ref().map(|payouts| IndexerPayouts {
                intervals: payouts.intervals,
                per_weight_ppb: payouts.per_weight_ppb,
            }),
            self_funded_bp: validator.self_funded_bp,
        })
        .collect();
    Ok(VoteSnapshot::from_indexer(IndexerSnapshot {
        height: first.block_identifier.index,
        window_days: first.window_days,
        seats: first.seats,
        block_time_seconds: first.block_time_seconds,
        validators,
    })?)
}
