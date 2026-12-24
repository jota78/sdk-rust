//! `/transaction/submit`: the submission, and the node's verdict on each transaction as typed
//! values.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::error::{Error, ErrorCode, from_answer};
use super::routes::{Api, Call, Context};
use super::types::TransactionIdentifier;
use crate::error::node_text;
use crate::request::Response;

/// The most transactions one submission holds.
pub const MAX_SUBMISSION: usize = 40;

/// The largest request body the node reads, in bytes.
pub const MAX_BODY_BYTES: usize = 4_194_304;

/// The most characters of a refusal code (the codes of the specification are far shorter).
const MAX_REFUSAL: usize = 64;

fn hex(bytes: &[u8]) -> String {
    let digit = |nibble: u8| char::from_digit(u32::from(nibble), 16).unwrap_or('0');
    let mut text = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        text.push(digit(byte >> 4));
        text.push(digit(byte & 15));
    }
    text
}

/// One transaction to submit: its bytes, or its typed form.
#[derive(Debug, Clone, PartialEq)]
pub enum Submission {
    /// The whole transaction, unsigned part and witness, as bytes.
    Signed(Vec<u8>),
    /// The typed form of the specification (an object).
    Typed(Map<String, Value>),
}

impl Submission {
    /// A transaction as bytes (not empty).
    pub fn signed(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.is_empty() {
            return Err(Error::invalid("a signed transaction is not empty"));
        }
        Ok(Submission::Signed(bytes.to_vec()))
    }

    /// A transaction in its typed form, which must be a JSON object.
    pub fn typed(form: Value) -> Result<Self, Error> {
        match form {
            Value::Object(fields) => Ok(Submission::Typed(fields)),
            _ => Err(Error::invalid(
                "the typed form of a transaction is an object",
            )),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Submission::Signed(bytes) => json!({ "signed_transaction": hex(bytes) }),
            Submission::Typed(fields) => json!({ "transaction": fields }),
        }
    }
}

/// Why a valid transaction was not admitted to the pool. Both reasons say to retry later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExcessReason {
    /// The pool is full.
    PoolFull,
    /// The sender's share of the pool is full.
    SenderPoolLimit,
}

/// A valid transaction that was not admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Excess {
    /// The transaction.
    pub transaction_identifier: TransactionIdentifier,
    /// Why it was not admitted.
    pub reason: ExcessReason,
}

/// The stable code of a refusal inside `invalid`: a pool refusal of the specification, or the
/// code of a rule or a format of the transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// An identical transaction is in the pool.
    AlreadyInPool,
    /// The transaction is in the chain.
    AlreadyConfirmed,
    /// A vote for a validator (or a revoke by one) that the attestations do not show online.
    ValidatorOffline,
    /// A claim of a name while the holder has a transaction in the pool.
    HolderPending,
    /// A claim of a name while another claim for the same holder is in the pool.
    ClaimPending,
    /// The pool is switched off in this process.
    PoolDisabled,
    /// The signature verifier is unavailable in this process.
    VerifierUnavailable,
    /// The sender's pending transactions cannot be applied now.
    ViewUnavailable,
    /// A rule or format code of the transaction (`bad_nonce`, `fee_below_floor`, ...), as the
    /// node wrote it.
    Rule(String),
}

impl Refusal {
    /// The refusal of a code.
    pub fn from_code(code: &str) -> Self {
        match code {
            "already_in_pool" => Refusal::AlreadyInPool,
            "already_confirmed" => Refusal::AlreadyConfirmed,
            "validator_offline" => Refusal::ValidatorOffline,
            "holder_pending" => Refusal::HolderPending,
            "claim_pending" => Refusal::ClaimPending,
            "pool_disabled" => Refusal::PoolDisabled,
            "verifier_unavailable" => Refusal::VerifierUnavailable,
            "view_unavailable" => Refusal::ViewUnavailable,
            other => Refusal::Rule(other.to_owned()),
        }
    }

    /// The stable code.
    pub fn code(&self) -> &str {
        match self {
            Refusal::AlreadyInPool => "already_in_pool",
            Refusal::AlreadyConfirmed => "already_confirmed",
            Refusal::ValidatorOffline => "validator_offline",
            Refusal::HolderPending => "holder_pending",
            Refusal::ClaimPending => "claim_pending",
            Refusal::PoolDisabled => "pool_disabled",
            Refusal::VerifierUnavailable => "verifier_unavailable",
            Refusal::ViewUnavailable => "view_unavailable",
            Refusal::Rule(code) => code,
        }
    }

    /// Whether the specification says to send the same transaction again later: the two
    /// refusals about the process (`verifier_unavailable`, `view_unavailable`).
    pub const fn send_again_later(&self) -> bool {
        matches!(
            self,
            Refusal::VerifierUnavailable | Refusal::ViewUnavailable
        )
    }
}

/// The error inside `invalid`: code 3000, `transaction_refused`, and the refusal in `details`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedError {
    /// 3000.
    pub code: u32,
    /// `transaction_refused`.
    pub message: String,
    /// Optional generic text; not part of any check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// As the node wrote it; the table says no.
    pub retriable: bool,
    /// `refusal` and whatever else the node adds (`index`).
    pub details: Map<String, Value>,
}

/// A submission the node refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invalid {
    /// The submission's position in the request, from 0.
    pub index: u32,
    /// The transaction's id, present when it could be decoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_identifier: Option<TransactionIdentifier>,
    /// The error.
    pub error: RefusedError,
}

impl Invalid {
    /// The refusal, as a typed value. Text the node chose is bounded and escaped.
    pub fn refusal(&self) -> Refusal {
        let code = self
            .error
            .details
            .get("refusal")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Refusal::from_code(&node_text(code))
    }
}

/// `/transaction/submit`: one verdict per submitted transaction across `accepted`, `excess` and
/// `invalid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitAnswer {
    /// The transactions admitted to the pool, in request order.
    pub accepted: Vec<TransactionIdentifier>,
    /// The accepted transactions that were forwarded to peers.
    pub broadcast: Vec<TransactionIdentifier>,
    /// The transactions that were valid and not admitted.
    pub excess: Vec<Excess>,
    /// The submissions that were refused.
    pub invalid: Vec<Invalid>,
}

impl SubmitAnswer {
    /// Whether the node admitted at least one transaction (HTTP 200; 422 when none).
    pub fn any_accepted(&self) -> bool {
        !self.accepted.is_empty()
    }

    /// The refusal of the submission at `index`, if the node refused it.
    pub fn refusal_at(&self, index: u32) -> Option<Refusal> {
        self.invalid
            .iter()
            .find(|entry| entry.index == index)
            .map(Invalid::refusal)
    }

    /// Whether the node admitted the transaction with this id.
    pub fn is_accepted(&self, transaction: &TransactionIdentifier) -> bool {
        self.accepted.contains(transaction)
    }

    /// The reason the node did not admit a valid transaction with this id, if so.
    pub fn excess_reason(&self, transaction: &TransactionIdentifier) -> Option<ExcessReason> {
        self.excess
            .iter()
            .find(|entry| entry.transaction_identifier == *transaction)
            .map(|entry| entry.reason)
    }
}

fn refusal_shape_ok(entry: &Invalid) -> bool {
    let error = &entry.error;
    let code = error.details.get("refusal").and_then(Value::as_str);
    // The error is the table's: not retriable, and `details.index`, when given, is the entry's.
    let index_ok = error
        .details
        .get("index")
        .is_none_or(|index| index.as_u64() == Some(u64::from(entry.index)));
    !error.retriable
        && index_ok
        && error.code == ErrorCode::TransactionRefused.code()
        && Some(error.message.as_str()) == ErrorCode::TransactionRefused.message()
        && code.is_some_and(|text| {
            !text.is_empty()
                && text.len() <= MAX_REFUSAL
                && text
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                // The two reasons of `excess` are not refusals inside `invalid`.
                && !matches!(text, "pool_full" | "sender_pool_limit")
        })
}

fn read_submit(response: &Response, context: &Context) -> Result<SubmitAnswer, Error> {
    let status = response.status();
    if status != 200 && status != 422 {
        return Err(from_answer(
            status,
            response.body(),
            response.header("Retry-After"),
        ));
    }
    let Ok(answer) = serde_json::from_slice::<SubmitAnswer>(response.body()) else {
        // A 422 that is not a verdict is an error of the node's (an edge or a proxy may say so).
        return Err(if status == 422 {
            from_answer(status, response.body(), response.header("Retry-After"))
        } else {
            Error::bad(status, "the answer is not a submission answer")
        });
    };
    let submitted = context.submissions;
    // A transaction that stands in the request more than once gets a verdict for each time, and they
    // may differ (refused first and admitted later, or admitted and then displaced).
    let repeated = context.repeated;
    let accepted_pos: BTreeMap<_, _> = answer
        .accepted
        .iter()
        .enumerate()
        .map(|(position, tx)| (tx.hash, position))
        .collect();
    let broadcast_set: BTreeSet<_> = answer.broadcast.iter().map(|t| t.hash).collect();
    let excess_set: BTreeSet<_> = answer
        .excess
        .iter()
        .map(|entry| entry.transaction_identifier.hash)
        .collect();
    let indexes: BTreeSet<u32> = answer.invalid.iter().map(|entry| entry.index).collect();
    let in_range = answer
        .invalid
        .iter()
        .all(|entry| usize::try_from(entry.index).is_ok_and(|index| index < submitted));
    let counted = answer
        .accepted
        .len()
        .checked_add(answer.excess.len())
        .and_then(|total| total.checked_add(answer.invalid.len()))
        == Some(submitted);
    let invalid_ok = answer.invalid.iter().all(|entry| {
        if !refusal_shape_ok(entry) {
            return false;
        }
        let Some(id) = entry.transaction_identifier else {
            return true;
        };
        if repeated {
            return true;
        }
        let Ok(index) = usize::try_from(entry.index) else {
            return false;
        };
        let in_accepted = accepted_pos.get(&id.hash).copied();
        let in_excess = excess_set.contains(&id.hash);
        if in_accepted.is_none() && !in_excess {
            return true;
        }
        if entry.refusal() != Refusal::AlreadyInPool {
            return false;
        }
        let invalid_before = indexes.range(..entry.index).count();
        let non_invalid_before = index.saturating_sub(invalid_before);
        if let Some(position) = in_accepted {
            // A repeat of an accepted transaction can only appear as `already_in_pool` after
            // `accepted[0..=position]` were admitted in request order.
            return non_invalid_before > position;
        }
        // A transaction admitted earlier in the batch, duplicated as `already_in_pool`, and then
        // displaced for pool room by a later accepted transaction appears in `excess`
        // (`pool_full` only) and in `invalid` (`already_in_pool`), with a non-invalid slot before
        // it (its admission) and after it (the evicting admission).
        let invalid_after = indexes
            .range((Bound::Excluded(entry.index), Bound::Unbounded))
            .count();
        let non_invalid_after = submitted
            .saturating_sub(1)
            .saturating_sub(index)
            .saturating_sub(invalid_after);
        let pool_full_only = answer
            .excess
            .iter()
            .filter(|excess| excess.transaction_identifier.hash == id.hash)
            .all(|excess| excess.reason == ExcessReason::PoolFull);
        !answer.accepted.is_empty()
            && pool_full_only
            && non_invalid_before >= 1
            && non_invalid_after >= 1
    });
    let consistent = (status == 200) == answer.any_accepted()
        && accepted_pos.len() == answer.accepted.len()
        && broadcast_set.len() == answer.broadcast.len()
        && broadcast_set
            .iter()
            .all(|hash| accepted_pos.contains_key(hash))
        && (repeated
            || !excess_set
                .iter()
                .any(|hash| accepted_pos.contains_key(hash)))
        && indexes.len() == answer.invalid.len()
        && in_range
        && counted
        && invalid_ok;
    if consistent {
        Ok(answer)
    } else {
        Err(Error::bad(
            status,
            "the answer does not follow the rules of a submission answer",
        ))
    }
}

impl Api {
    /// `/transaction/submit`: 1 to 40 transactions in one request, the body at most 4 MiB.
    ///
    /// The answer holds one verdict for each submitted transaction across
    /// [`SubmitAnswer::accepted`], `excess` (retry later) and `invalid` with the typed [`Refusal`]
    /// of each; an answer whose verdict counts do not add up to the submission count, or whose
    /// verdicts contradict each other, is rejected as [`Error::BadResponse`]. A node far behind
    /// its peers refuses the whole request (`node_syncing`, retriable).
    pub fn submit(&self, transactions: &[Submission]) -> Result<Call<SubmitAnswer>, Error> {
        if transactions.is_empty() || transactions.len() > MAX_SUBMISSION {
            return Err(Error::invalid("a submission holds 1 to 40 transactions"));
        }
        let mut body = self.common();
        body.insert(
            "transactions".to_owned(),
            Value::Array(transactions.iter().map(Submission::to_json).collect()),
        );
        let text = Value::Object(body).to_string();
        if text.len() > MAX_BODY_BYTES {
            return Err(Error::invalid("the request is over 4,194,304 bytes"));
        }
        let context = Context {
            submissions: transactions.len(),
            repeated: transactions
                .iter()
                .enumerate()
                .any(|(at, one)| transactions.iter().take(at).any(|earlier| earlier == one)),
            ..self.context()
        };
        Ok(Call::with_text(
            "/transaction/submit",
            text,
            context,
            read_submit,
        ))
    }
}
