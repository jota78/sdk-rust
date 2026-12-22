//! The wait for a transaction to be final, as a handle the host drives, in JSON.
//!
//! [`FinalityWait`] holds the SDK's state machine for the wait ([`WaitFinal`]) and nothing else: no
//! connection, no clock, no sleep. The host asks it what to fetch next, fetches it, hands the
//! answer back and sleeps between two requests as it sees fit. A request that is outstanding
//! keeps the decoder of its answer, so the host hands over the raw response (the status, the
//! headers as a JSON array of `[name, value]` pairs, the body) as it does for any other call; an
//! answer that is an error of the node is fed to the machine as such, and the machine decides
//! whether it ends the wait.
//!
//! | Step | Call | Result |
//! |---|---|---|
//! | start | [`FinalityWait::new`] (the transaction's hash), or [`FinalityWait::in_block_of`] (and the block it is known to be in) | the handle |
//! | what next | [`FinalityWait::next`] | the next step, below |
//! | the request | [`FinalityWait::request`] with the relay's [`Session`]; for the step `locate`, [`FinalityWait::request_locate`] with the indexer's session | the request, as [`super::api::PreparedCall::request`] writes it |
//! | the answer | [`FinalityWait::feed`] | the next step, and `retryAfterSeconds` after a rate limit that named a wait |
//! | an event | [`FinalityWait::finalized_block`] with the `data` of a `block.finalized` event of the indexer's stream | the next step |
//! | the stall | [`FinalityWait::stall`] with the answer of `finalityStall` | nothing: it is shown and ends nothing |
//!
//! The next step is `{ "next": "ask", "want": "pool" | "locate" | "status" }`, `{ "next": "ask",
//! "want": "inBlock", "block": { "index", "hash" } }`, `{ "next": "final", "block": { "index",
//! "hash" } }` or `{ "next": "stop", "reason": "notEnforced" }` (the network does not enforce
//! finality: its answers carry no `finalized` member, so there is nothing to wait for) or `{ "next":
//! "stop", "reason": "failed", "error": { "code", "message", "details" } }` (an error that
//! repeating the request does not mend). A transaction is final only when its own view, read in
//! its block, says `finalized`; the finalized height only tells the machine when to read it again.
//!
//! A missing history version keeps the current step and server. The next request reads that
//! server's options. Only an advertised version permits one more attempt at the original read.
//!
//! The relay has no route from a transaction's id to its block. The step `locate` asks the
//! indexer's `searchTransactions`; a host with no indexer starts the wait with
//! [`FinalityWait::in_block_of`] and the block it knows.
//!
//! [`FinalityWait::progress`] is `{ "block": { "index", "hash" } | null, "finalizedHeight": number
//! | null, "stall": null | { "enforced": false } | { "enforced": true, "level", "roundsSinceProgress",
//! "lastFinalizedAt" } }`. `level` is `ok`, `stalled` or `paused`: the chain's own state, apart from
//! the state of any connection.

use iceroot_sdk::api::v2::wait::{Next, Stop, WaitFinal, Want, locate_conditions};
use iceroot_sdk::api::v2::{
    BlockIdentifier, Call, Error, FinalityStall, FinalizedNotice, Options, Paging, StallState,
    Status, TransactionAnswer, TransactionSearchAnswer,
};
use serde_json::{Map, Value, json};

use super::api::{Session, hash, height};
use super::indexer::IndexerSession;
use super::only;
use crate::api::{request_json, response};
use crate::error::{BindingError, Result};
use crate::json;

/// The decoder of the request that is outstanding.
enum Pending {
    Pool(Call<TransactionAnswer>),
    Locate(Call<TransactionSearchAnswer>),
    InBlock(Call<TransactionAnswer>),
    Status(Call<Status>),
    Options(Call<Options>),
}

// Keep the host on the same server and the same logical step throughout negotiation.
enum HistoryStep {
    First,
    Refresh(Error),
    Retry,
}

impl HistoryStep {
    fn needs_options<T>(&mut self, answer: &std::result::Result<T, Error>) -> bool {
        if matches!(self, Self::First)
            && let Err(Error::Node(node)) = answer
            && node.is_history_version_required()
        {
            *self = Self::Refresh(Error::Node(node.clone()));
            return true;
        }
        *self = Self::First;
        false
    }
}

/// The wait for one transaction to be final. See the module for how it is driven.
pub struct FinalityWait {
    machine: WaitFinal,
    pending: Option<Pending>,
    history: HistoryStep,
}

impl std::fmt::Debug for FinalityWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FinalityWait")
            .field("machine", &self.machine)
            .field("outstanding", &self.pending.is_some())
            .finish()
    }
}

impl FinalityWait {
    /// A wait for the transaction `transaction` (64 hexadecimal digits) whose block is not known:
    /// it is looked for in the pool, then in a block.
    pub fn new(transaction: &str) -> Result<FinalityWait> {
        Ok(FinalityWait {
            machine: WaitFinal::new(hash(transaction)?),
            pending: None,
            history: HistoryStep::First,
        })
    }

    /// A wait for a transaction whose block is known: `block` is `{ "index", "hash" }`.
    pub fn in_block_of(transaction: &str, block: &str) -> Result<FinalityWait> {
        Ok(FinalityWait {
            machine: WaitFinal::in_block_of(hash(transaction)?, block_of(block)?),
            pending: None,
            history: HistoryStep::First,
        })
    }

    /// What to ask next, or the end of the wait, in JSON.
    pub fn next(&self) -> String {
        next_json(&self.machine.next(), None).to_string()
    }

    /// What the wait knows, in JSON.
    pub fn progress(&self) -> String {
        let progress = self.machine.progress();
        let stall = progress.stall.map(|state| match state {
            StallState::NotEnforced => json!({ "enforced": false }),
            StallState::Enforced {
                level,
                rounds_since_progress,
                last_finalized_at,
            } => json!({
                "enforced": true,
                "level": level,
                "roundsSinceProgress": rounds_since_progress,
                "lastFinalizedAt": last_finalized_at,
            }),
        });
        json!({
            "block": progress.block,
            "finalizedHeight": progress.finalized_height,
            "stall": stall,
        })
        .to_string()
    }

    /// The request for the step `pool`, `inBlock` or `status`, to send to the relay `session` is
    /// held to. The step `locate` is the indexer's ([`FinalityWait::request_locate`]); a wait that
    /// is over has nothing to ask.
    pub fn request(&mut self, session: &Session) -> Result<String> {
        let api = session.api()?;
        let transaction = self.machine.transaction();
        let (pending, request) = match self.machine.next() {
            Next::Ask(Want::Pool) => {
                let call = api.mempool_transaction(transaction, false);
                let request = request_json(call.request());
                (Pending::Pool(call), request)
            }
            Next::Ask(Want::InBlock(_)) if matches!(self.history, HistoryStep::Refresh(_)) => {
                return Ok(self.request_options(api.options()));
            }
            Next::Ask(Want::InBlock(block)) => {
                let call = api.block_transaction(block, transaction, false);
                let request = request_json(call.request());
                (Pending::InBlock(call), request)
            }
            Next::Ask(Want::Status) => {
                let call = api.status();
                let request = request_json(call.request());
                (Pending::Status(call), request)
            }
            Next::Ask(Want::Locate) => {
                return Err(BindingError::argument(
                    "the transaction's block is asked of the indexer: use the request for the indexer",
                ));
            }
            Next::Final { .. } | Next::Stop(_) => return Err(over()),
        };
        self.pending = Some(pending);
        Ok(request.to_string())
    }

    /// The request for the step `locate`: the indexer's search for the transaction by its id.
    pub fn request_locate(&mut self, indexer: &IndexerSession) -> Result<String> {
        let indexer = indexer.indexer()?;
        match self.machine.next() {
            Next::Ask(Want::Locate) => {}
            Next::Final { .. } | Next::Stop(_) => return Err(over()),
            Next::Ask(_) => {
                return Err(BindingError::argument(
                    "the step is not the search of the indexer: use the request for the relay",
                ));
            }
        }
        if matches!(self.history, HistoryStep::Refresh(_)) {
            return Ok(self.request_options(indexer.api().options()));
        }
        let paging = Paging::new(0, 1)?;
        let call =
            indexer.search_transactions(&locate_conditions(self.machine.transaction()), paging)?;
        let request = request_json(call.request());
        self.pending = Some(Pending::Locate(call));
        Ok(request.to_string())
    }

    fn request_options(&mut self, call: Call<Options>) -> String {
        let request = request_json(call.request());
        self.pending = Some(Pending::Options(call));
        request.to_string()
    }

    /// Hands the machine the answer to the request that is outstanding: the HTTP status, the
    /// response headers (a JSON array of `[name, value]` pairs, or empty) and the body. Returns the
    /// next step; after a rate limit that named a wait it also has `retryAfterSeconds`. An answer
    /// that is an error of the node is not an error of this call: the machine says what it ends.
    pub fn feed(&mut self, status: u16, headers: &str, body: &[u8]) -> Result<String> {
        if self.pending.is_none() {
            return Err(BindingError::argument(
                "no request is outstanding: ask for the request first",
            ));
        }
        let response = response(status, headers, body)?;
        let Some(pending) = self.pending.take() else {
            return Err(over());
        };
        let (next, retry_after) = match pending {
            Pending::Pool(call) => {
                let answer = call.decode(&response);
                (self.machine.pool(&answer), waited(&answer))
            }
            Pending::Options(call) => {
                let HistoryStep::Refresh(refusal) =
                    std::mem::replace(&mut self.history, HistoryStep::First)
                else {
                    return Err(over());
                };
                let answer = call.decode(&response);
                let retry_after = waited(&answer);
                let error = match answer {
                    Ok(options) if options.history_version().is_some() => {
                        self.history = HistoryStep::Retry;
                        return Ok(self.next());
                    }
                    Ok(_) => refusal,
                    Err(error) => error,
                };
                let next = match self.machine.next() {
                    Next::Ask(Want::Locate) => self.machine.located(&Err(error)),
                    Next::Ask(Want::InBlock(_)) => self.machine.in_block(&Err(error)),
                    _ => return Err(over()),
                };
                (next, retry_after)
            }
            Pending::Locate(call) => {
                let answer = call.decode(&response);
                if self.history.needs_options(&answer) {
                    return Ok(self.next());
                }
                (self.machine.located(&answer), waited(&answer))
            }
            Pending::InBlock(call) => {
                let answer = call.decode(&response);
                if self.history.needs_options(&answer) {
                    return Ok(self.next());
                }
                (self.machine.in_block(&answer), waited(&answer))
            }
            Pending::Status(call) => {
                let answer = call.decode(&response);
                (self.machine.status(&answer), waited(&answer))
            }
        };
        Ok(next_json(&next, retry_after).to_string())
    }

    /// A `block.finalized` event of the indexer's stream: `data` is the event's data (JSON). A
    /// block at or above the transaction's makes the machine read the transaction again.
    pub fn finalized_block(&mut self, data: &str) -> Result<String> {
        let notice: FinalizedNotice = serde_json::from_str(data).map_err(|error| {
            BindingError::argument(format!(
                "the data is not that of a block.finalized event: {error}"
            ))
        })?;
        let next = self.machine.finalized_block(&notice.block_identifier);
        Ok(next_json(&next, None).to_string())
    }

    /// The answer of `finalityStall` (JSON, as the call decodes it): kept for
    /// [`FinalityWait::progress`] and nothing else. A stall does not end the wait.
    pub fn stall(&mut self, answer: &str) -> Result<()> {
        let stall: FinalityStall = serde_json::from_str(answer).map_err(|error| {
            BindingError::argument(format!("the answer is not that of finalityStall: {error}"))
        })?;
        self.machine.stall(&Ok(stall));
        Ok(())
    }
}

fn over() -> BindingError {
    BindingError::argument("the wait is over: there is nothing to ask")
}

/// The seconds a rate limit named, when the answer is one that did.
fn waited<T>(answer: &std::result::Result<T, Error>) -> Option<u64> {
    match answer {
        Err(Error::RateLimited {
            retry_after: Some(wait),
        }) => Some(wait.as_secs()),
        _ => None,
    }
}

/// A block of the host: `{ "index", "hash" }`, the index a number or a decimal string.
fn block_of(text: &str) -> Result<BlockIdentifier> {
    let object = json::parse_object(text, "the block")?;
    only(&object, &["index", "hash"], "the block")?;
    Ok(BlockIdentifier {
        index: height(json::member(&object, "index")?)?,
        hash: hash(json::string(&object, "hash")?)?,
    })
}

fn next_json(next: &Next, retry_after: Option<u64>) -> Value {
    let mut out = Map::new();
    match next {
        Next::Ask(want) => {
            out.insert("next".into(), json!("ask"));
            match want {
                Want::Pool => out.insert("want".into(), json!("pool")),
                Want::Locate => out.insert("want".into(), json!("locate")),
                Want::Status => out.insert("want".into(), json!("status")),
                Want::InBlock(block) => {
                    out.insert("want".into(), json!("inBlock"));
                    out.insert("block".into(), json!(block))
                }
            };
        }
        Next::Final { block } => {
            out.insert("next".into(), json!("final"));
            out.insert("block".into(), json!(block));
        }
        Next::Stop(stop) => {
            out.insert("next".into(), json!("stop"));
            match stop {
                Stop::NotEnforced => out.insert("reason".into(), json!("notEnforced")),
                Stop::Failed(error) => {
                    let error = BindingError::from(error.clone());
                    out.insert("reason".into(), json!("failed"));
                    out.insert(
                        "error".into(),
                        json!({
                            "code": error.code(),
                            "message": error.message(),
                            "details": error.details(),
                        }),
                    )
                }
            };
        }
    }
    if let Some(seconds) = retry_after {
        out.insert("retryAfterSeconds".into(), json!(seconds));
    }
    Value::Object(out)
}
