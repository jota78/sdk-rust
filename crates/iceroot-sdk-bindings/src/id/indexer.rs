//! The client of the IceRoot indexer: history search, the received table, the key history, the
//! validator measurements and the validator snapshot, as JSON.
//!
//! The client is sans-IO like [`super::api`]. An [`IndexerSession`] holds one indexer's state: the
//! pin it is held to (the profile's chain id and genesis hash, as far as it has them) and, once its
//! configuration and its status were both read and agree with each other and with the pin, the
//! checked client of the routes. Until then the only calls that can be prepared are the
//! configuration and the status; every other call is refused with `RelayNotChecked`, so an
//! indexer of another chain is never sent a route request and none of its facts is used. A
//! [`PreparedCall`] gives the request to send and decodes the answer, written in the node's own
//! field names (`snake_case`), with 64-bit and wider integers as the node writes them.
//!
//! Errors keep the codes of the node Session (`InvalidRequest`, `RateLimited`, `Node`,
//! `WrongChain`, `BadResponse`) and add `Indexer` for an indexer that cannot be used
//! (`details.problem`: `relay-of-other-chain`, `halted` or `behind`, with `needed` and `indexed`).
//! A request that names a block above the indexed tip is answered `indexer_behind` (4001,
//! retriable) by the indexer: that is a `Node` error whose `details.retriable` is true.
//!
//! | Operation | Arguments | Answer |
//! |---|---|---|
//! | `searchTransactions` | `operator?` (`and`, `or`), `minBlock?`, `maxBlock?`, `transaction?`, `account?`, `address?`, `currency?`, `status?` (`SUCCESS`), `type?`, `success?`, `sender?`, `recipient?`, `memo?`, `page?`, `historyVersion?` | `TransactionSearchAnswer` |
//! | `eventsBlocks` | `offset?`, `limit?` | `BlockEventLog` |
//! | `searchBlocks`, `searchMissedSlots` | `validator?`, `minBlock?`, `maxBlock?`, `minTimeMs?`, `maxTimeMs?`, `page?` | `BlockSearchAnswer`, `MissedSlotAnswer` |
//! | `searchVotes` | `voter?`, `validator?`, `minBlock?`, `maxBlock?`, `page?` | `VoteSearchAnswer` |
//! | `accountReceived` | `address`, `kinds?` (`issue`, `transfer`, `donation`, `reward`), `currency?`, `minBlock?`, `maxBlock?`, `page?` | `ReceivedAnswer` |
//! | `accountKeys` | `address`, `includeKeys?`, `minBlock?`, `maxBlock?` | `AccountKeys` |
//! | `validatorRounds` | `validator`, `minRound?`, `maxRound?`, `page?` | `RoundHistory` |
//! | `validatorTerms`, `validatorDeclarations` | `validator`, `block?`, `page?` | `TermsTimeline`, `DeclarationsAnswer` |
//! | `validatorSharing` | `validator`, `block?`, `voter?`, `windowDays?` (30, 90, 365), `page?` | `SharingAnswer` |
//! | `validatorFunding` | `validator`, `block?` | `FundingAnswer` |
//! | `validatorReliability` | `validator`, `block?`, `windows?` | `ReliabilityAnswer` |
//! | `validatorSnapshot` | `block?`, `page?` | `SnapshotAnswer` |
//!
//! The routes the indexer shares with the relay are prepared with the arguments of
//! [`super::api`]: `networkStatus`, `networkOptions`, `networkFees`, `block`, `blockTransaction`,
//! `accountBalance` and `accountAllBalances`. The configuration is read with
//! [`IndexerSession::configuration`] and [`IndexerSession::accept_configuration`], which hold it to
//! the ceremony the indexer was accepted with. The pool and live-state operations (`mempool`,
//! `mempoolTransaction`, `accountDetails`, `submit`, `validatorList`, `validator`,
//! `validatorVoters`, `roundValidators`, `name`), the asset reads (`assetList`, `asset`, which
//! `indexer.md` section 1 lists among the routes the relay serves) and the finality routes (`finalityStatus`,
//! `finalityStall`, `finalityValidator`, `finalityElection`, `finalityConfiguration`) are the
//! relay's: the indexer answers them `not_supported`, so a session refuses them at the call.
//!
//! A `validator` is `{ name }` or `{ address }`; `block` is `{ index?, hash? }`; `page` is
//! `{ offset, limit }`; `currency` is `"ROOT"` (or 64 zeros); heights are numbers or decimal strings.

use iceroot_sdk::Profile;
use iceroot_sdk::api::v2::{
    BlockSearch, ChainMismatch, Configuration, Currency, Error, Indexer, IndexerStatus,
    IndexerUnchecked, MissedSlotSearch, OperationStatusFilter, Operator, Paging, ReceivedKind,
    ReceivedQuery, SharingQuery, TransactionSearch, ValidatorId, VoteSearch,
};
use iceroot_sdk_id::relay;
use serde_json::{Map, Value};

use super::api::{
    PreparedCall, currency_of, erase, flag, hash, height, history_version, optional_block, paging,
    pin_json, prepare_relay,
};
use super::stream::IndexerStream;
use super::{decimal_u64, only};
use crate::api::{response, to_text};
use crate::error::{BindingError, Result};
use crate::json;

/// The operations the indexer shares with the relay, prepared by the node Session's code.
const SHARED: [&str; 7] = [
    "networkStatus",
    "networkOptions",
    "networkFees",
    "block",
    "blockTransaction",
    "accountBalance",
    "accountAllBalances",
];

/// The operations of the relay's pool and live state and of its finality routes, which the indexer
/// does not serve.
const RELAY_ONLY: [&str; 19] = [
    "mempool",
    "mempoolTransaction",
    "accountDetails",
    "submit",
    "validatorList",
    "validator",
    "validatorVoters",
    "roundValidators",
    "name",
    "assetList",
    "asset",
    "finalityStatus",
    "finalityStall",
    "finalityValidator",
    "finalityElection",
    "finalityConfiguration",
    "assetExits",
    "lock",
    "accountLocks",
];

enum Held {
    /// The answers read so far; the indexer is not usable yet.
    Unchecked {
        indexer: IndexerUnchecked,
        configuration: Option<Box<Configuration>>,
        status: Option<Box<IndexerStatus>>,
    },
    /// Both answers were read and held to the pin and to each other.
    Checked {
        indexer: Indexer,
        configuration: Box<Configuration>,
        status: Box<IndexerStatus>,
    },
}

/// The state of one indexer: held to the profile's chain, and checked once its configuration and
/// its status were read. Keep one per indexer.
pub struct IndexerSession {
    held: Held,
}

impl std::fmt::Debug for IndexerSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexerSession")
            .field("checked", &self.is_checked())
            .finish_non_exhaustive()
    }
}

impl IndexerSession {
    /// A session for an indexer of the network `network` (1 to 64 characters from `a-z`, `0-9` and
    /// `-`) held to the chain id and genesis hash `profile` pins, whichever it has.
    pub fn new(profile: &Profile, network: &str) -> Result<IndexerSession> {
        let pin = relay::pin_of_profile(profile)?;
        Ok(IndexerSession {
            held: Held::Unchecked {
                indexer: IndexerUnchecked::new(pin, network)?,
                configuration: None,
                status: None,
            },
        })
    }

    /// Whether both answers were read and the indexer was accepted. It stays true when a later
    /// status shows the indexer unusable: [`IndexerSession::accept`] and
    /// [`IndexerSession::reaches`] judge the status held, the calls stay available.
    pub fn is_checked(&self) -> bool {
        matches!(self.held, Held::Checked { .. })
    }

    /// The configuration request (`/network/configuration`), one of the two calls an unchecked
    /// indexer can be asked.
    pub fn configuration(&self) -> PreparedCall {
        match &self.held {
            Held::Unchecked { indexer, .. } => erase(indexer.configuration()),
            Held::Checked { indexer, .. } => erase(indexer.api().configuration()),
        }
    }

    /// The status request (`/indexer/status`). Its answer is returned only when the chain id and
    /// genesis hash the indexer is bound to are the pinned ones (and, once checked, the ceremony
    /// it was accepted with).
    pub fn status(&self) -> PreparedCall {
        match &self.held {
            Held::Unchecked { indexer, .. } => erase(indexer.status()),
            Held::Checked { indexer, .. } => erase(indexer.status()),
        }
    }

    /// Reads the answer to [`IndexerSession::configuration`] and keeps it: an indexer of another
    /// chain id, genesis hash or network name is refused (`WrongChain`) before anything else of it
    /// is returned. On a checked session it is a later read, held to the pin and to the ceremony
    /// the indexer was accepted with; the checks of the routes keep the epoch and ceremony of the
    /// first read.
    pub fn accept_configuration(
        &mut self,
        status: u16,
        headers: &str,
        body: &[u8],
    ) -> Result<String> {
        let response = response(status, headers, body)?;
        let read = match &self.held {
            Held::Unchecked { indexer, .. } => indexer.configuration().decode(&response)?,
            Held::Checked {
                indexer,
                configuration,
                ..
            } => {
                let read = indexer.api().configuration().decode(&response)?;
                // A later read names the ceremony the indexer was accepted with.
                if read.ceremony_id != configuration.ceremony_id {
                    return Err(Error::WrongChain(ChainMismatch::CeremonyId {
                        expected: configuration.ceremony_id.to_hex(),
                        actual: read.ceremony_id.to_hex(),
                    })
                    .into());
                }
                read
            }
        };
        let text = to_text(&read)?;
        match &mut self.held {
            Held::Unchecked { configuration, .. } => *configuration = Some(Box::new(read)),
            Held::Checked { configuration, .. } => **configuration = read,
        }
        Ok(text)
    }

    /// Reads the answer to [`IndexerSession::status`] and keeps it as the status
    /// [`IndexerSession::reaches`] and [`IndexerSession::lag`] speak of. An indexer bound to
    /// another chain id or genesis hash is refused (`WrongChain`) before anything else of it is
    /// returned. A status whose state is `chain_mismatch` or `halted` is returned and kept: it
    /// is [`IndexerSession::accept`] (or [`IndexerSession::reaches`]) that refuses to use the
    /// indexer.
    pub fn accept_status(&mut self, status: u16, headers: &str, body: &[u8]) -> Result<String> {
        let response = response(status, headers, body)?;
        let read = match &self.held {
            Held::Unchecked { indexer, .. } => indexer.status().decode(&response)?,
            Held::Checked { indexer, .. } => indexer.status().decode(&response)?,
        };
        let text = to_text(&read)?;
        match &mut self.held {
            Held::Unchecked { status, .. } => *status = Some(Box::new(read)),
            Held::Checked { status, .. } => **status = read,
        }
        Ok(text)
    }

    /// Accepts the indexer once both answers are held: they must name the same chain, genesis
    /// block and ceremony, the pin must hold, and the state must be `following` or `catching_up`
    /// (`WrongChain`, or `Indexer` with `problem` `relay-of-other-chain` or `halted`). Returns the
    /// pin as [`super::api::Session::pin`] does. A session that is checked judges the status it
    /// holds again, so a later status of a halted indexer, or of one whose relay is of another
    /// chain, is refused here as well as by [`IndexerSession::reaches`]; the calls it can
    /// prepare stay available (the state is the host's to read before a request).
    pub fn accept(&mut self) -> Result<String> {
        let checked = match &self.held {
            Held::Checked {
                indexer, status, ..
            } => {
                status.reaches(0)?;
                return Ok(pin_json(indexer.api()));
            }
            Held::Unchecked {
                indexer,
                configuration: Some(configuration),
                status: Some(status),
            } => (
                indexer.accept(status, configuration)?,
                configuration,
                status,
            ),
            Held::Unchecked { .. } => {
                return Err(BindingError::new(
                    "RelayNotChecked",
                    "the indexer's configuration and status were not both read yet",
                ));
            }
        };
        let (indexer, configuration, status) = (checked.0, checked.1.clone(), checked.2.clone());
        let pin = pin_json(indexer.api());
        self.held = Held::Checked {
            indexer,
            configuration,
            status,
        };
        Ok(pin)
    }

    /// The chain the indexer was found to serve, once it is checked, in JSON: `{ chainId,
    /// genesisHash, network, hrp }`.
    pub fn pin(&self) -> Option<String> {
        match &self.held {
            Held::Checked { indexer, .. } => Some(pin_json(indexer.api())),
            Held::Unchecked { .. } => None,
        }
    }

    /// Whether the indexer, as its latest status read says, can serve a request that needs
    /// `height` (a decimal string): it must be following or catching up and have indexed that
    /// height (`Indexer` with `problem` `behind` and `needed`, `indexed`, or `halted`). Read the
    /// status again ([`IndexerSession::status`], [`IndexerSession::accept_status`]) first when
    /// the height may have been reached since.
    pub fn reaches(&self, height: &str) -> Result<()> {
        let Held::Checked { status, .. } = &self.held else {
            return Err(unchecked());
        };
        let needed = decimal_u64(&Value::String(height.to_owned()), "a height")?;
        status.reaches(needed)?;
        Ok(())
    }

    /// How many blocks the indexer is behind its relay by the latest status read (a decimal
    /// string), if it says.
    pub fn lag(&self) -> Result<Option<String>> {
        let Held::Checked { status, .. } = &self.held else {
            return Err(unchecked());
        };
        Ok(status.lag().map(|lag| lag.to_string()))
    }

    /// One connection of the event stream (`GET /events`), resuming at `cursor` (JSON `{ lastId?,
    /// epoch? }`, the shape [`IndexerStream::reconnect`] writes; empty for a first connection).
    /// Refused with `RelayNotChecked` until the indexer was accepted. A stream made from a cursor
    /// starts with the default reconnection delay: the host keeps the last `delayMs` it was given
    /// by [`IndexerStream::reconnect`] and decides on the wait itself.
    pub fn event_stream(&self, cursor: &str) -> Result<IndexerStream> {
        let Held::Checked { indexer, .. } = &self.held else {
            return Err(unchecked());
        };
        IndexerStream::new(indexer, cursor)
    }

    /// The checked client, for the pieces of this family that decode into typed answers (the wait
    /// for finality asks the indexer where a transaction is). Refused with `RelayNotChecked` until
    /// the indexer was accepted.
    pub(super) fn indexer(&self) -> Result<&Indexer> {
        match &self.held {
            Held::Checked { indexer, .. } => Ok(indexer),
            Held::Unchecked { .. } => Err(unchecked()),
        }
    }

    /// Prepares `operation` with its arguments `args` (a JSON object; see the module's table).
    /// Refused with `RelayNotChecked` until the indexer was accepted.
    pub fn prepare(&self, operation: &str, args: &str) -> Result<PreparedCall> {
        let Held::Checked { indexer, .. } = &self.held else {
            return Err(unchecked());
        };
        if SHARED.contains(&operation) {
            return prepare_relay(indexer.api(), operation, args);
        }
        if operation == "networkConfiguration" {
            return Err(BindingError::argument(
                "the configuration is read with configuration() and accept_configuration(), \
                 which hold it to the ceremony the indexer was accepted with",
            ));
        }
        if RELAY_ONLY.contains(&operation) {
            return Err(BindingError::argument(format!(
                "{operation:?} is served by the relay; the indexer answers it not_supported"
            )));
        }
        let args = json::parse_object(args, "the arguments")?;
        only(&args, arguments(operation)?, "the arguments")?;
        prepare_own(indexer, operation, &args)
    }
}

fn unchecked() -> BindingError {
    BindingError::new(
        "RelayNotChecked",
        "the indexer's configuration and status were not both read and accepted yet; only the \
         configuration and the status can be asked",
    )
}

/// The members each of the indexer's own operations reads.
fn arguments(operation: &str) -> Result<&'static [&'static str]> {
    Ok(match operation {
        "searchTransactions" => &[
            "historyVersion",
            "history_version",
            "operator",
            "minBlock",
            "maxBlock",
            "transaction",
            "account",
            "address",
            "currency",
            "status",
            "type",
            "success",
            "sender",
            "recipient",
            "memo",
            "page",
        ],
        "eventsBlocks" => &["offset", "limit"],
        "searchBlocks" | "searchMissedSlots" => &[
            "validator",
            "minBlock",
            "maxBlock",
            "minTimeMs",
            "maxTimeMs",
            "page",
        ],
        "searchVotes" => &["voter", "validator", "minBlock", "maxBlock", "page"],
        "accountReceived" => &[
            "address", "kinds", "currency", "minBlock", "maxBlock", "page",
        ],
        "accountKeys" => &["address", "includeKeys", "minBlock", "maxBlock"],
        "validatorRounds" => &["validator", "minRound", "maxRound", "page"],
        "validatorTerms" | "validatorDeclarations" => &["validator", "block", "page"],
        "validatorSharing" => &["validator", "block", "voter", "windowDays", "page"],
        "validatorFunding" => &["validator", "block"],
        "validatorReliability" => &["validator", "block", "windows"],
        "validatorSnapshot" => &["block", "page"],
        other => {
            return Err(BindingError::argument(format!(
                "no indexer operation is named {other:?}"
            )));
        }
    })
}

fn prepare_own(
    indexer: &Indexer,
    operation: &str,
    args: &Map<String, Value>,
) -> Result<PreparedCall> {
    let page = || paging(args);
    let block = || optional_block(args);
    let validator = || required_validator(args);
    Ok(match operation {
        "searchTransactions" => erase(indexer.search_transactions_with_history(
            &transaction_search(args)?,
            page()?,
            history_version(indexer.api(), args)?,
        )?),
        "eventsBlocks" => {
            erase(indexer.events_blocks(optional_u64(args, "offset")?, small(args, "limit")?)?)
        }
        "searchBlocks" => erase(indexer.search_blocks(
            &BlockSearch {
                validator: optional_validator(args)?,
                min_block: optional_u64(args, "minBlock")?,
                max_block: optional_u64(args, "maxBlock")?,
                min_time_ms: optional_u64(args, "minTimeMs")?,
                max_time_ms: optional_u64(args, "maxTimeMs")?,
            },
            page()?,
        )?),
        "searchMissedSlots" => erase(indexer.search_missed_slots(
            &MissedSlotSearch {
                validator: optional_validator(args)?,
                min_block: optional_u64(args, "minBlock")?,
                max_block: optional_u64(args, "maxBlock")?,
                min_time_ms: optional_u64(args, "minTimeMs")?,
                max_time_ms: optional_u64(args, "maxTimeMs")?,
            },
            page()?,
        )?),
        "searchVotes" => erase(indexer.search_votes(
            &VoteSearch {
                voter: optional_text(args, "voter")?,
                validator: optional_validator(args)?,
                min_block: optional_u64(args, "minBlock")?,
                max_block: optional_u64(args, "maxBlock")?,
            },
            page()?,
        )?),
        "accountReceived" => erase(indexer.account_received(
            json::string(args, "address")?,
            &ReceivedQuery {
                kinds: kinds(args)?,
                currency: currency(args)?,
                min_block: optional_u64(args, "minBlock")?,
                max_block: optional_u64(args, "maxBlock")?,
            },
            page()?,
        )?),
        "accountKeys" => erase(indexer.account_keys(
            json::string(args, "address")?,
            flag(args, "includeKeys")?,
            optional_u64(args, "minBlock")?,
            optional_u64(args, "maxBlock")?,
        )?),
        "validatorRounds" => erase(indexer.validator_rounds(
            &validator()?,
            optional_u64(args, "minRound")?,
            optional_u64(args, "maxRound")?,
            page()?,
        )?),
        "validatorTerms" => erase(indexer.validator_terms(&validator()?, block()?, page()?)?),
        "validatorSharing" => erase(indexer.validator_sharing(
            &validator()?,
            &SharingQuery {
                block: block()?,
                voter: optional_text(args, "voter")?,
                window_days: small(args, "windowDays")?,
            },
            page()?,
        )?),
        "validatorDeclarations" => {
            erase(indexer.validator_declarations(&validator()?, block()?, page()?)?)
        }
        "validatorFunding" => erase(indexer.validator_funding(&validator()?, block()?)?),
        "validatorReliability" => {
            erase(indexer.validator_reliability(&validator()?, block()?, &windows(args)?)?)
        }
        "validatorSnapshot" => erase(indexer.validator_snapshot(block()?, page()?)),
        other => {
            return Err(BindingError::argument(format!(
                "no indexer operation is named {other:?}"
            )));
        }
    })
}

fn transaction_search(args: &Map<String, Value>) -> Result<TransactionSearch> {
    Ok(TransactionSearch {
        operator: match json::optional_string(args, "operator")? {
            None => None,
            Some("and") => Some(Operator::And),
            Some("or") => Some(Operator::Or),
            Some(_) => return Err(BindingError::argument("operator is \"and\" or \"or\"")),
        },
        min_block: optional_u64(args, "minBlock")?,
        max_block: optional_u64(args, "maxBlock")?,
        transaction: json::optional_string(args, "transaction")?
            .map(hash)
            .transpose()?,
        account: optional_text(args, "account")?,
        address: optional_text(args, "address")?,
        currency: currency(args)?,
        status: match json::optional_string(args, "status")? {
            None => None,
            Some("SUCCESS") => Some(OperationStatusFilter::Success),
            Some(_) => return Err(BindingError::argument("status is \"SUCCESS\"")),
        },
        operation_type: optional_text(args, "type")?,
        success: optional_flag(args, "success")?,
        sender: optional_text(args, "sender")?,
        recipient: optional_text(args, "recipient")?,
        memo: optional_text(args, "memo")?,
    })
}

fn optional_text(args: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    Ok(json::optional_string(args, key)?.map(str::to_owned))
}

fn optional_flag(args: &Map<String, Value>, key: &str) -> Result<Option<bool>> {
    json::optional(args, key)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| BindingError::argument(format!("{key} is not true or false")))
        })
        .transpose()
}

/// A height or count: a number or a decimal string.
fn optional_u64(args: &Map<String, Value>, key: &str) -> Result<Option<u64>> {
    json::optional(args, key).map(height).transpose()
}

fn small(args: &Map<String, Value>, key: &str) -> Result<Option<u32>> {
    json::optional(args, key)
        .map(|_| {
            u32::try_from(json::unsigned(args, key, u64::from(u32::MAX))?)
                .map_err(|_| BindingError::argument(format!("{key} is out of range")))
        })
        .transpose()
}

/// The currency filter: `ROOT` (or 64 zeros).
fn currency(args: &Map<String, Value>) -> Result<Option<Currency>> {
    json::optional_string(args, "currency")?
        .map(currency_of)
        .transpose()
}

fn kinds(args: &Map<String, Value>) -> Result<Vec<ReceivedKind>> {
    let Some(list) = json::optional(args, "kinds") else {
        return Ok(Vec::new());
    };
    list.as_array()
        .ok_or_else(|| BindingError::argument("kinds is not an array"))?
        .iter()
        .map(|kind| match kind.as_str() {
            Some("issue") => Ok(ReceivedKind::Issue),
            Some("transfer") => Ok(ReceivedKind::Transfer),
            Some("donation") => Ok(ReceivedKind::Donation),
            Some("reward") => Ok(ReceivedKind::Reward),
            Some("asset_create") => Ok(ReceivedKind::AssetCreate),
            Some("time_lock_claim") => Ok(ReceivedKind::TimeLockClaim),
            Some("htlc_claim") => Ok(ReceivedKind::HtlcClaim),
            Some("htlc_refund") => Ok(ReceivedKind::HtlcRefund),
            Some("swap") => Ok(ReceivedKind::Swap),
            _ => Err(BindingError::argument(
                "a kind is \"issue\", \"transfer\", \"donation\", \"reward\", \"asset_create\", \
                 \"time_lock_claim\", \"htlc_claim\", \"htlc_refund\" or \"swap\"",
            )),
        })
        .collect()
}

fn windows(args: &Map<String, Value>) -> Result<Vec<u32>> {
    let Some(list) = json::optional(args, "windows") else {
        return Ok(Vec::new());
    };
    list.as_array()
        .ok_or_else(|| BindingError::argument("windows is not an array"))?
        .iter()
        .map(|days| {
            days.as_u64()
                .and_then(|days| u32::try_from(days).ok())
                .ok_or_else(|| BindingError::argument("a window is a number of days"))
        })
        .collect()
}

/// A validator in the member `validator`: `{ name }` or `{ address }`.
fn validator_of(value: &Value) -> Result<ValidatorId> {
    let object = json::object(value, "validator")?;
    only(object, &["name", "address"], "validator")?;
    match (
        json::optional_string(object, "name")?,
        json::optional_string(object, "address")?,
    ) {
        (Some(name), None) => Ok(ValidatorId::Name(name.to_owned())),
        (None, Some(address)) => Ok(ValidatorId::Address(address.to_owned())),
        _ => Err(BindingError::argument(
            "a validator is named by exactly one of name and address",
        )),
    }
}

fn required_validator(args: &Map<String, Value>) -> Result<ValidatorId> {
    validator_of(json::member(args, "validator")?)
}

fn optional_validator(args: &Map<String, Value>) -> Result<Option<ValidatorId>> {
    json::optional(args, "validator")
        .map(validator_of)
        .transpose()
}

/// The page that follows the one that was asked for, as `{ offset, limit }` JSON, for a host that
/// reads a listing to its end: `answer` is a paged answer of a route (one with `total_count`:
/// every search, the rounds, terms, sharing, declarations and snapshot routes) in the node's JSON
/// and `asked` the page it was asked for (`{ offset, limit }` as given to `page`; empty for the
/// first page of 100 that a call without `page` asks for). `None` when the list ends.
///
/// A listing the node's paging does not reach (an offset above 1,000,000) is `InvalidRequest`, not
/// the end. An answer that is not a paged answer, or whose `next_offset` does not move past the
/// offset asked for (a loop), is `InvalidArgument`.
pub fn next_page(answer: &str, asked: &str) -> Result<Option<String>> {
    let answer: Value = serde_json::from_str(answer)
        .map_err(|error| BindingError::argument(format!("the answer is not JSON: {error}")))?;
    let asked = if asked.trim().is_empty() {
        Paging::first()
    } else {
        let mut args = Map::new();
        args.insert(
            "page".to_owned(),
            Value::Object(json::parse_object(asked, "the page")?),
        );
        paging(&args)?
    };
    if !answer.get("total_count").is_some_and(Value::is_number) {
        return Err(BindingError::argument(
            "the answer is not a paged answer: it has no total_count",
        ));
    }
    let Some(next) = answer.get("next_offset").filter(|next| !next.is_null()) else {
        return Ok(None);
    };
    let next = next
        .as_u64()
        .ok_or_else(|| BindingError::argument("next_offset is not a number"))?;
    if next <= u64::from(asked.offset()) {
        return Err(BindingError::argument(
            "next_offset does not move past the page that was asked for",
        ));
    }
    let page = u32::try_from(next)
        .ok()
        .and_then(|offset| Paging::new(offset, asked.limit()).ok())
        .ok_or_else(|| {
            BindingError::new(
                "InvalidRequest",
                "the next page starts beyond the offset the node serves (1,000,000)",
            )
        })?;
    Ok(Some(
        serde_json::json!({ "offset": page.offset(), "limit": page.limit() }).to_string(),
    ))
}
