//! The wait for a transaction to be final, as a state machine the host drives.
//!
//! [`WaitFinal`] is given the transaction's id and the answers the host gets, one at a time. It
//! says what to ask next ([`Next::Ask`]) and when the transaction is final ([`Next::Final`]). It
//! holds no connection and no clock and it never sleeps: how long to wait between two requests,
//! and when to give up, are the host's. A transport that waits after a rate limit does so below
//! it, as everywhere in this client.
//!
//! # What the machine asks
//!
//! | [`Want`] | The host sends | The answer goes to |
//! |---|---|---|
//! | `Pool` | [`Api::mempool_transaction`](super::Api::mempool_transaction) | [`WaitFinal::pool`] |
//! | `Locate` | [`Indexer::search_transactions`](super::Indexer::search_transactions) with the transaction's id, one entry | [`WaitFinal::located`] |
//! | `InBlock(block)` | [`Api::block_transaction`](super::Api::block_transaction) with `block` | [`WaitFinal::in_block`] |
//! | `Status` | [`Api::status`](super::Api::status) | [`WaitFinal::status`] |
//!
//! Decode options on the indexer and relay separately. Both history reads use the version
//! advertised by the corresponding client. A sans-IO host can use
//! [Call::history_retry](super::Call::history_retry) before handing the result to the machine.
//! Pass the final result, including any refusal or decoding error, to the step that asked.
//!
//! A host that already knows the block starts with [`WaitFinal::in_block_of`]. A host with an
//! event stream feeds a `block.finalized` notice to [`WaitFinal::finalized_block`] and
//! `/finality/stall` answers to [`WaitFinal::stall`]; neither is needed.
//!
//! # When it is final
//!
//! Only the `finalized` member of the transaction's own view, read in the block it is in
//! ([`Transaction::finalized`](super::Transaction::finalized)), makes it final. A finalized height alone does not: it tells the
//! machine when to read the transaction again, and the reading decides. A block that is no longer
//! there ([`ErrorCode::BlockNotFound`] or [`ErrorCode::TransactionNotFound`]) sends the machine
//! back to look for the transaction, in the pool and then in a new block.
//!
//! # A replaced block
//!
//! A status answer names the hash of the tip only, so the machine cannot tell from it that the
//! block the transaction was read in has been replaced by a branch whose tip is at or above that
//! block's height. It notices when the finalized height reaches the block, when the tip is below
//! the block, or on a `block.finalized` notice at or above it, and then reads the transaction
//! again: a block that is gone answers as above and the machine goes back to look for the
//! transaction. Until then [`WaitFinal::progress`] keeps naming the block it last read. This is a
//! delay and never a wrong answer: the transaction is final only when its own view, read in its
//! block, says so. A host that wants to know sooner can start the wait again with
//! [`WaitFinal::new`], which looks for the transaction from the pool.
//!
//! A network that does not enforce finality never says `finalized`: the machine then stops with
//! [`Stop::NotEnforced`]. It never reads the missing member as `false` and waits, and never reads
//! it as `true`.

use super::TransactionSearchAnswer;
use super::error::{Error, ErrorCode, NOT_A_NODE_ERROR};
use super::finality::{FinalityStall, StallState};
use super::scalar::Hash32;
use super::types::{BlockIdentifier, Status, TransactionAnswer, TransactionMetadata};

/// What the host is asked to fetch next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    /// The transaction in the node's pool (`/mempool/transaction`).
    Pool,
    /// The block the transaction is in, from an indexer (`/search/transactions` with the
    /// transaction's id).
    Locate,
    /// The transaction as the block shows it (`/block/transaction`).
    InBlock(BlockIdentifier),
    /// The network status (`/network/status`), for the finalized height.
    Status,
}

/// Why the machine stopped without the transaction being final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// The network does not enforce finality: its answers carry no `finalized` member, so there
    /// is nothing to wait for.
    NotEnforced,
    /// An answer was an error that repeating the request does not mend (another chain, a route the
    /// process does not serve, an answer that is not of the documented shape).
    Failed(Error),
}

/// What the machine says after the answer it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Send this request, when the host's schedule says so, and give the answer back.
    Ask(Want),
    /// The transaction is final in this block.
    Final {
        /// The block the transaction is in.
        block: BlockIdentifier,
    },
    /// The wait is over and the transaction is not final.
    Stop(Stop),
}

/// What the machine knows, for a host that shows the wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The block the transaction was found in, if it was.
    pub block: Option<BlockIdentifier>,
    /// The last finalized height the host fed the machine. A status answer replaces it, so it can
    /// step back; a `block.finalized` notice only raises it.
    pub finalized_height: Option<u64>,
    /// The last stall state the host fed the machine. This is the chain's own state, apart from
    /// the state of any connection.
    pub stall: Option<StallState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Pool,
    Locate,
    Read(BlockIdentifier),
    Height(BlockIdentifier),
    Final(BlockIdentifier),
    Stopped(Stop),
}

/// The wait for one transaction to be final. See the [module](self) for how it is driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitFinal {
    transaction: Hash32,
    phase: Phase,
    finalized_height: Option<u64>,
    stall: Option<StallState>,
}

impl WaitFinal {
    /// A wait for the transaction `transaction`, whose block is not known: the machine looks for
    /// it in the pool and then in a block.
    pub fn new(transaction: Hash32) -> Self {
        WaitFinal {
            transaction,
            phase: Phase::Pool,
            finalized_height: None,
            stall: None,
        }
    }

    /// A wait for a transaction whose block is known (from an event or an earlier read).
    pub fn in_block_of(transaction: Hash32, block: BlockIdentifier) -> Self {
        WaitFinal {
            phase: Phase::Read(block),
            ..WaitFinal::new(transaction)
        }
    }

    /// The transaction waited for.
    pub fn transaction(&self) -> Hash32 {
        self.transaction
    }

    /// What the machine knows.
    pub fn progress(&self) -> Progress {
        Progress {
            block: match &self.phase {
                Phase::Read(block) | Phase::Height(block) | Phase::Final(block) => Some(*block),
                _ => None,
            },
            finalized_height: self.finalized_height,
            stall: self.stall,
        }
    }

    /// What to ask next, or the end of the wait.
    pub fn next(&self) -> Next {
        match &self.phase {
            Phase::Pool => Next::Ask(Want::Pool),
            Phase::Locate => Next::Ask(Want::Locate),
            Phase::Read(block) => Next::Ask(Want::InBlock(*block)),
            Phase::Height(_) => Next::Ask(Want::Status),
            Phase::Final(block) => Next::Final { block: *block },
            Phase::Stopped(stop) => Next::Stop(stop.clone()),
        }
    }

    fn stop(&mut self, error: &Error) {
        self.phase = Phase::Stopped(Stop::Failed(error.clone()));
    }

    /// Whether `error` is one repeating the request may mend, as the node marks it (a rate limit,
    /// a node that is syncing, `unavailable`, an indexer that is behind), or as a web server in
    /// front of it says with a page of its own while the node is away (HTTP 502, 503 or 504). An
    /// error of the node that contradicts its HTTP status is not one of these.
    fn transient(error: &Error) -> bool {
        match error {
            Error::BadResponse { status, detail } => {
                matches!(status, 502..=504) && detail == NOT_A_NODE_ERROR
            }
            error => error.is_retryable(),
        }
    }

    fn is_not_found(error: &Error) -> bool {
        matches!(
            error,
            Error::Node(node)
                if node.status == 404
                    && matches!(node.code, ErrorCode::TransactionNotFound | ErrorCode::BlockNotFound)
        )
    }

    /// The answer to [`Want::Pool`]. A transaction in the pool is not yet in a block; one the
    /// pool does not hold is looked for in a block.
    pub fn pool(&mut self, answer: &Result<TransactionAnswer, Error>) -> Next {
        if self.phase == Phase::Pool {
            match answer {
                Ok(found) => {
                    if found.transaction.transaction_identifier.hash != self.transaction {
                        self.stop(&Error::bad(200, "the transaction is not the one asked for"));
                    }
                }
                Err(error) if Self::is_not_found(error) => self.phase = Phase::Locate,
                Err(error) if Self::transient(error) => {}
                Err(error) => self.stop(error),
            }
        }
        self.next()
    }

    /// The answer to [`Want::Locate`]. A search that finds the transaction names its block; one
    /// that does not (the index may not have reached it yet, or it was dropped) sends the machine
    /// back to the pool. Even a finalized search row only locates the block. The relay's
    /// transaction read must confirm finality.
    pub fn located(&mut self, answer: &Result<TransactionSearchAnswer, Error>) -> Next {
        if self.phase == Phase::Locate {
            match answer {
                Ok(search) => {
                    let found = search.transactions.iter().find(|found| {
                        found.transaction.transaction_identifier.hash == self.transaction
                    });
                    self.phase = match found {
                        Some(found) => Phase::Read(found.block_identifier),
                        None => Phase::Pool,
                    };
                }
                Err(error) if Self::is_not_found(error) => self.phase = Phase::Pool,
                Err(error) if Self::transient(error) => {}
                Err(error) => self.stop(error),
            }
        }
        self.next()
    }

    /// The answer to [`Want::InBlock`]: the transaction as its block shows it.
    ///
    /// Only the row's own `finalized: true` ends the wait as final, including for a sealed
    /// transaction whose original signed bytes are unavailable. `false` waits for the finalized
    /// height to reach the block. No member at all is a network that does not enforce finality
    /// ([`Stop::NotEnforced`]). A block or a transaction that is not found means the block is
    /// gone: the machine looks for the transaction again, from the pool.
    pub fn in_block(&mut self, answer: &Result<TransactionAnswer, Error>) -> Next {
        let Phase::Read(block) = self.phase.clone() else {
            return self.next();
        };
        match answer {
            Ok(found) => {
                if found.transaction.transaction_identifier.hash != self.transaction {
                    self.stop(&Error::bad(200, "the transaction is not the one asked for"));
                } else if matches!(found.transaction.metadata, TransactionMetadata::Block(_)) {
                    self.stop(&Error::bad(
                        200,
                        "the id is a block-level transaction, which is never waited for",
                    ));
                } else {
                    self.phase = match found.transaction.finalized() {
                        Some(true) => Phase::Final(block),
                        Some(false) => Phase::Height(block),
                        None => Phase::Stopped(Stop::NotEnforced),
                    };
                }
            }
            Err(error) if Self::is_not_found(error) => self.phase = Phase::Pool,
            Err(error) if Self::transient(error) => {}
            Err(error) => self.stop(error),
        }
        self.next()
    }

    /// The answer to [`Want::Status`], or a status the host read anyway.
    ///
    /// The machine reads the transaction again once the finalized height has reached its block,
    /// and also when the tip is below its block (the block may have been replaced). An answer
    /// without `finalized_height` is a network that does not enforce finality. A relay holding for
    /// an unknown activation (`SyncStage::UpgradeRequired`) or reporting a future sync stage keeps
    /// the wait polling `Want::Status` while `finalized_height` stays below the block.
    pub fn status(&mut self, answer: &Result<Status, Error>) -> Next {
        match answer {
            Ok(status) => {
                let Some(height) = status.finalized_height() else {
                    if matches!(self.phase, Phase::Height(_)) {
                        self.phase = Phase::Stopped(Stop::NotEnforced);
                    }
                    return self.next();
                };
                self.finalized_height = Some(height);
                if let Phase::Height(block) = self.phase.clone()
                    && (height >= block.index
                        || status.current_block_identifier.index < block.index)
                {
                    self.phase = Phase::Read(block);
                }
            }
            Err(error) => {
                if matches!(self.phase, Phase::Height(_))
                    && !Self::transient(error)
                    && !Self::is_not_found(error)
                {
                    self.stop(error);
                }
            }
        }
        self.next()
    }

    /// A `block.finalized` notice of an event stream: the block now final. When it is at or above
    /// the transaction's block the machine reads the transaction again.
    pub fn finalized_block(&mut self, block: &BlockIdentifier) -> Next {
        self.finalized_height = Some(
            self.finalized_height
                .map_or(block.index, |h| h.max(block.index)),
        );
        if let Phase::Height(ours) = self.phase.clone()
            && block.index >= ours.index
        {
            self.phase = Phase::Read(ours);
        }
        self.next()
    }

    /// A `/finality/stall` answer the host read: kept for [`WaitFinal::progress`] and nothing
    /// else. A stall does not end the wait.
    pub fn stall(&mut self, answer: &Result<FinalityStall, Error>) {
        if let Ok(stall) = answer {
            self.stall = Some(stall.state);
        }
    }
}

/// The request for the transaction's block that [`Want::Locate`] stands for, for a host that wants
/// the conditions as a value.
pub fn locate_conditions(transaction: Hash32) -> super::TransactionSearch {
    super::TransactionSearch {
        transaction: Some(transaction),
        ..super::TransactionSearch::default()
    }
}
