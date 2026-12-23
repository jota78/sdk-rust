//! Typed errors of the v2 client: the node's error table, a relay of another chain, and the
//! rate limit.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::error::node_text;

macro_rules! error_table {
    ($($name:ident = $code:literal, $message:literal, $status:literal, $retriable:literal;)*) => {
        /// A code of the node's error table (specification, section 3).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum ErrorCode {
            $(#[doc = concat!("`", $message, "` (", stringify!($code), ").")] $name,)*
            /// A code the table of this SDK does not list.
            Unlisted(u32),
        }

        impl ErrorCode {
            /// The code of the table, or `Unlisted` for a number the table does not hold.
            pub const fn from_code(code: u32) -> ErrorCode {
                match code {
                    $($code => ErrorCode::$name,)*
                    other => ErrorCode::Unlisted(other),
                }
            }

            /// The number.
            pub const fn code(self) -> u32 {
                match self {
                    $(ErrorCode::$name => $code,)*
                    ErrorCode::Unlisted(code) => code,
                }
            }

            /// The stable message of the table, `None` for an unlisted code.
            pub const fn message(self) -> Option<&'static str> {
                match self {
                    $(ErrorCode::$name => Some($message),)*
                    ErrorCode::Unlisted(_) => None,
                }
            }

            /// The HTTP status of the table, `None` for an unlisted code.
            pub const fn http_status(self) -> Option<u16> {
                match self {
                    $(ErrorCode::$name => Some($status),)*
                    ErrorCode::Unlisted(_) => None,
                }
            }

            /// Whether the table says the same request may succeed later; false when unlisted.
            pub const fn retriable(self) -> bool {
                match self {
                    $(ErrorCode::$name => $retriable,)*
                    ErrorCode::Unlisted(_) => false,
                }
            }

            /// Every listed code, in the order of the table.
            pub const LISTED: &'static [ErrorCode] = &[$(ErrorCode::$name,)*];
        }
    };
}

error_table! {
    InvalidRequest = 1000, "invalid_request", 400, false;
    NetworkMismatch = 1001, "network_mismatch", 400, false;
    UnsupportedMediaType = 1002, "unsupported_media_type", 415, false;
    PayloadTooLarge = 1003, "payload_too_large", 413, false;
    BlockIdentifierConflict = 1004, "block_identifier_conflict", 400, false;
    CurrencyUnknown = 1005, "currency_unknown", 400, false;
    CurrencyMismatch = 1006, "currency_mismatch", 400, false;
    SubAccountUnknown = 1007, "sub_account_unknown", 400, false;
    HistoricalLookupUnsupported = 1008, "historical_lookup_unsupported", 400, false;
    BlockNotFound = 2000, "block_not_found", 404, true;
    TransactionNotFound = 2001, "transaction_not_found", 404, true;
    ValidatorNotFound = 2002, "validator_not_found", 404, false;
    NameNotFound = 2003, "name_not_found", 404, false;
    AssetNotFound = 2004, "asset_not_found", 404, false;
    RoundNotFound = 2005, "round_not_found", 404, false;
    LockNotFound = 2006, "lock_not_found", 404, false;
    TransactionRefused = 3000, "transaction_refused", 422, false;
    NodeSyncing = 4000, "node_syncing", 503, true;
    IndexerBehind = 4001, "indexer_behind", 503, true;
    RateLimited = 5000, "rate_limited", 429, true;
    RouteNotFound = 5001, "route_not_found", 404, false;
    MethodNotAllowed = 5002, "method_not_allowed", 405, false;
    NotSupported = 5003, "not_supported", 501, false;
    InternalError = 6000, "internal_error", 500, false;
    Unavailable = 6001, "unavailable", 503, true;
}

/// An error the node answered (a Mesh `Error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeError {
    /// The HTTP status of the answer.
    pub status: u16,
    /// The code.
    pub code: ErrorCode,
    /// Whether the table (or the node, for an unlisted 502, 503 or 504 code) says the same request
    /// may succeed later.
    pub retriable: bool,
    /// The stable refusal code of the specification (`details.refusal`), bounded and escaped.
    pub refusal: Option<String>,
    /// The field a refusal names (`details.field`), bounded and escaped.
    pub field: Option<String>,
    /// For `round_not_found`, the round the process holds (`details.current_round`).
    pub current_round: Option<u64>,
    /// For `not_supported`, the process that serves the route (`details.served_by`), bounded
    /// and escaped.
    pub served_by: Option<String>,
}

impl NodeError {
    fn invalid_request(&self, refusal: &str) -> bool {
        self.status == 400
            && self.code == ErrorCode::InvalidRequest
            && self.refusal.as_deref() == Some(refusal)
    }

    /// The server requires negotiation for this block or search page.
    pub fn is_history_version_required(&self) -> bool {
        self.invalid_request("history_version_required")
            && self.field.as_deref() == Some(super::history::FIELD)
    }

    /// The server does not accept a field. [field](Self::field) names it.
    pub fn is_unknown_field(&self) -> bool {
        self.invalid_request("unknown_field")
    }
}

/// What a relay said that does not fit the chain the client is held to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChainMismatch {
    /// The relay serves another chain id.
    ChainId {
        /// The pinned chain id.
        expected: u64,
        /// The relay's.
        actual: u64,
    },
    /// The relay serves another genesis block.
    GenesisHash {
        /// The pinned genesis hash, in hexadecimal.
        expected: String,
        /// The relay's.
        actual: String,
    },
    /// The relay serves another network name than the one the client asked for.
    Network {
        /// The name asked for.
        expected: String,
        /// The relay's.
        actual: String,
    },
    /// The relay's address prefix is not the one its configuration named.
    AddressPrefix {
        /// The prefix of the checked configuration.
        expected: String,
    },
    /// An indexer reports another ceremony id than the configuration it serves.
    CeremonyId {
        /// The ceremony id of the checked configuration, in hexadecimal.
        expected: String,
        /// The indexer's, in hexadecimal.
        actual: String,
    },
}

/// Why an indexer cannot be used for the chain, though it answers well-formed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum IndexerProblem {
    /// The indexer says its configured relay is of another chain than its own.
    #[error("the indexer's relay is of another chain")]
    RelayOfOtherChain,
    /// The indexer refused a block by the state rules and stopped following.
    #[error("the indexer halted")]
    Halted,
    /// The indexer has not indexed up to the height the client needs.
    #[error("the indexer has indexed to height {indexed}, the client needs {needed}")]
    Behind {
        /// The height the client needs.
        needed: u64,
        /// The indexed tip.
        indexed: u64,
    },
}

/// An error from building a request or reading an answer of the v2 client.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The request could not be built: an argument the route does not accept.
    #[error("invalid request: {reason}")]
    InvalidRequest {
        /// What was wrong.
        reason: String,
    },

    /// The edge limited this client (HTTP 429): the transport waits and sends again. The client
    /// itself never sleeps.
    #[error("rate limited by the node{}", retry_hint(*.retry_after))]
    RateLimited {
        /// The wait the node asked for (`details.retry_after_seconds`, else `Retry-After`).
        retry_after: Option<Duration>,
    },

    /// The node answered with an error of its table.
    #[error("the node answered with error {}", .0.code.code())]
    Node(NodeError),

    /// The relay is not the chain the client is held to. Nothing else it said is used.
    #[error("the relay does not serve the pinned chain")]
    WrongChain(ChainMismatch),

    /// The indexer is of the pinned chain but cannot be used now.
    #[error("the indexer cannot be used: {0}")]
    Indexer(IndexerProblem),

    /// The answer does not have the documented shape, or contradicts what was asked.
    #[error("bad response (HTTP {status}): {detail}")]
    BadResponse {
        /// HTTP status code of the answer.
        status: u16,
        /// What did not match, bounded and escaped.
        detail: String,
    },
}

/// What an error answer says that the node did not write: a page of a proxy in front of it.
pub(super) const NOT_A_NODE_ERROR: &str = "the answer is not a node error";

fn retry_hint(retry_after: Option<Duration>) -> String {
    match retry_after {
        Some(wait) => format!(" (retry after {} s)", wait.as_secs()),
        None => String::new(),
    }
}

impl Error {
    /// The stable code: `InvalidRequest`, `RateLimited`, `Node`, `WrongChain`, `Indexer` or
    /// `BadResponse`.
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidRequest { .. } => "InvalidRequest",
            Error::RateLimited { .. } => "RateLimited",
            Error::Node(_) => "Node",
            Error::WrongChain(_) => "WrongChain",
            Error::Indexer(_) => "Indexer",
            Error::BadResponse { .. } => "BadResponse",
        }
    }

    /// Whether the same request may succeed later: a rate limit, or an error the node marks
    /// retriable.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::RateLimited { .. } => true,
            Error::Node(node) => node.retriable,
            Error::Indexer(problem) => matches!(problem, IndexerProblem::Behind { .. }),
            _ => false,
        }
    }

    pub(crate) fn invalid(reason: impl Into<String>) -> Self {
        Error::InvalidRequest {
            reason: reason.into(),
        }
    }

    pub(crate) fn bad(status: u16, detail: &str) -> Self {
        Error::BadResponse {
            status,
            detail: node_text(detail),
        }
    }
}

/// A Mesh `Error` as the node writes it.
#[derive(Deserialize)]
struct WireError {
    code: u32,
    message: String,
    retriable: bool,
    #[serde(default)]
    details: Map<String, Value>,
}

/// The error an answer with a status other than the route's own carries.
///
/// HTTP 429 is a rate limit whatever else the body says; its wait comes from
/// `details.retry_after_seconds` when the body carries code 5000, else from the `Retry-After`
/// header. Any other answer must parse as a Mesh `Error` whose `message` and HTTP status match the
/// error table for listed codes, or [`Error::BadResponse`] is returned. For an unlisted code,
/// `retriable` is kept only on HTTP 502, 503 and 504.
pub(crate) fn from_answer(status: u16, body: &[u8], header_wait: Option<&str>) -> Error {
    let parsed = serde_json::from_slice::<WireError>(body).ok();
    if status == 429 {
        let seconds = parsed
            .as_ref()
            .filter(|error| error.code == ErrorCode::RateLimited.code())
            .and_then(|error| error.details.get("retry_after_seconds"))
            .and_then(Value::as_u64)
            .or_else(|| header_wait.and_then(|v| v.trim().parse().ok()));
        return Error::RateLimited {
            retry_after: seconds.map(Duration::from_secs),
        };
    }
    let Some(error) = parsed else {
        return Error::bad(status, NOT_A_NODE_ERROR);
    };
    let code = ErrorCode::from_code(error.code);
    if let Some(message) = code.message()
        && message != error.message
    {
        return Error::bad(status, "the message does not belong to the error code");
    }
    if let Some(expected) = code.http_status()
        && expected != status
    {
        return Error::bad(status, "the error code does not belong to the HTTP status");
    }
    let text = |name: &str| {
        error
            .details
            .get(name)
            .and_then(Value::as_str)
            .map(node_text)
    };
    Error::Node(NodeError {
        status,
        code,
        // For a code of the table, the table says whether to try again, not the body. For an
        // unlisted code, only gateway or unavailable statuses (502, 503, 504) may retry.
        retriable: if code.message().is_some() {
            code.retriable()
        } else {
            error.retriable && matches!(status, 502..=504)
        },
        refusal: text("refusal"),
        field: text("field"),
        current_round: error
            .details
            .get("current_round")
            .and_then(Value::as_u64)
            .filter(|_| code == ErrorCode::RoundNotFound),
        served_by: text("served_by").filter(|_| code == ErrorCode::NotSupported),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_25_codes_and_each_round_trips() {
        assert_eq!(ErrorCode::LISTED.len(), 25);
        for code in ErrorCode::LISTED {
            assert_eq!(ErrorCode::from_code(code.code()), *code);
            assert!(code.message().is_some() && code.http_status().is_some());
        }
        assert_eq!(ErrorCode::from_code(2006), ErrorCode::LockNotFound);
        assert_eq!(ErrorCode::LockNotFound.message(), Some("lock_not_found"));
        assert_eq!(ErrorCode::LockNotFound.http_status(), Some(404));
        assert!(!ErrorCode::LockNotFound.retriable());
        assert_eq!(ErrorCode::from_code(7777), ErrorCode::Unlisted(7777));
        assert!(ErrorCode::BlockNotFound.retriable());
        assert!(!ErrorCode::InvalidRequest.retriable());
    }
}
