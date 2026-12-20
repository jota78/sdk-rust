//! A sans-IO client for the IceRoot chain's own node API (API version 2): every route is an HTTP
//! `POST` of a JSON object, and the answers are in the node's own field names.
//!
//! # Holding a relay to the chain
//!
//! A client knows the chain it wants from a [`ChainPin`]: the chain id and the genesis hash, as
//! far as they are known (the profile's pinned values; a first contact knows neither and learns
//! both from the first relay it checks, as the other clients of the SDK do). The type system
//! carries the check:
//!
//! 1. An [`Unchecked`] relay has one request, [`Unchecked::configuration`]. Reading its answer
//!    ([`Call::decode`]) refuses a relay of another chain id, genesis hash or network name with
//!    [`Error::WrongChain`] before any other fact of it is returned.
//! 2. [`Unchecked::accept`] turns the checked [`Configuration`] into an [`Api`], the only type
//!    that builds the other routes. A route answered by a relay whose configuration was not
//!    checked therefore has no decoder.
//! 3. The answers that carry the chain's identity ([`Api::status`]) or the genesis block
//!    ([`Api::block`] and every answer stamped with a block identifier) are held to the pin again.
//!
//! Keep one [`Unchecked`] (and the [`Api`] it makes) per relay: the check is a fact about one
//! relay, and a relay that cannot be checked now is simply not used.
//!
//! # Reading transaction history
//!
//! Keep a separate checked client for each base URL, including the indexer. Decode
//! [options](Api::options) on that client to enable advertised history versions. Block reads
//! and transaction searches then include the negotiated version. If a server starts requiring
//! a version, [Call::history_retry] provides a single refresh and retry. An unknown history
//! field clears the version for future calls and returns the error to the caller.
//!
//! # Submitting and reading the verdict
//!
//! [`Api::submit`] sends 1 to 40 transactions (bytes or the typed form). The answer is a
//! [`SubmitAnswer`]: what was accepted and broadcast, what was valid but not admitted
//! ([`ExcessReason`], retry later) and what was refused with the typed [`Refusal`] of each. The
//! HTTP status must agree with the body (200 when one was accepted, 422 when none was).
//!
//! # No clock, no sleep
//!
//! A rate limit (HTTP 429) is [`Error::RateLimited`] with the wait the node asked for; the
//! transport waits and sends the same [`Call`] again.

mod bodies;
mod error;
mod finality;
mod finality_routes;
mod history;
mod indexer;
mod locks;
mod name_facts;
mod records;
mod routes;
mod scalar;
mod submit;
mod types;
pub mod wait;

pub use bodies::*;
pub use error::{ChainMismatch, Error, ErrorCode, IndexerProblem, NodeError};
pub use finality::{
    ElectionChange, ElectionEntry, ElectionFinality, ElectionRanking, FinalityConfiguration,
    FinalityCounters, FinalityElection, FinalityMode, FinalityStall, FinalityStatus,
    FinalityValidator, FinalityValues, Jail, PendingChange, PendingRole, StallLevel, StallState,
    ValidatorFinality,
};
pub use history::HistoryRetry;
pub use indexer::*;
pub use locks::{
    AccountLock, AccountLockSummary, AccountLocks, AssetExit, AssetExits, AtHeight, ExitMemo, Lock,
    LockAnswer, LockKind, LockRole, LockState, RecipientLock, SenderLock,
};
pub use name_facts::NameFacts;
pub use records::{
    Asset, AssetAnswer, AssetCounters, AssetCreated, AssetMetadataPointer, AssetPage, NameAnswer,
    NameRecord, RootTotals, RoundAnswer, RoundSeat, Validator, ValidatorAnswer,
    ValidatorAttestation, ValidatorId, ValidatorKey, ValidatorKeys, ValidatorPage,
    ValidatorRanking, ValidatorResignation, ValidatorStatus, ValidatorTerms, Voter, VoterPage,
};
pub use routes::{Api, Call, ChainPin, Paging, Unchecked, network_list};
pub use scalar::{AmountValue, Hash32};
pub use submit::{
    Excess, ExcessReason, Invalid, MAX_BODY_BYTES, MAX_SUBMISSION, Refusal, RefusedError,
    Submission, SubmitAnswer,
};
pub use types::*;
pub use wait::WaitFinal;
