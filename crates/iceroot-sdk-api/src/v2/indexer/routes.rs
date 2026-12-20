//! The pinned indexer and the requests of its routes.

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::check;
use super::models::{
    AccountKeys, BlockEventLog, BlockSearch, BlockSearchAnswer, DeclarationsAnswer, FundingAnswer,
    IndexerState, IndexerStatus, MissedSlotAnswer, MissedSlotSearch, Operator, ReceivedAnswer,
    ReceivedKind, ReceivedQuery, ReliabilityAnswer, RoundHistory, SharingAnswer, SharingQuery,
    SnapshotAnswer, TermsTimeline, TransactionSearch, TransactionSearchAnswer, VoteSearch,
    VoteSearchAnswer,
};
use super::stream::{EventStream, StreamCursor};
use crate::v2::error::{ChainMismatch, Error, IndexerProblem};
use crate::v2::records::ValidatorId;
use crate::v2::routes::{Api, Call, ChainPin, Context, Paging, Unchecked, identifier};
use crate::v2::types::{Configuration, PartialBlockIdentifier};

/// The windows of the measurements, in days.
pub const MEASUREMENT_WINDOWS: [u32; 3] = [30, 90, 365];

/// The longest memo a transaction carries.
const MAX_MEMO: usize = 255;

/// What a request of this module asked, kept for the reader of its answer.
#[derive(Debug, Clone, Default)]
pub(in crate::v2) struct Asked {
    pub(in crate::v2) epoch_unix: u64,
    pub(in crate::v2) or: bool,
    pub(in crate::v2) min_block: Option<u64>,
    pub(in crate::v2) max_block: Option<u64>,
    pub(in crate::v2) min_time_ms: Option<u64>,
    pub(in crate::v2) max_time_ms: Option<u64>,
    pub(in crate::v2) min_round: Option<u64>,
    pub(in crate::v2) max_round: Option<u64>,
    pub(in crate::v2) sender: Option<String>,
    pub(in crate::v2) memo: Option<String>,
    pub(in crate::v2) success_false: bool,
    pub(in crate::v2) account: Option<String>,
    pub(in crate::v2) address: Option<String>,
    pub(in crate::v2) asset: Option<crate::v2::Hash32>,
    pub(in crate::v2) status_success: bool,
    pub(in crate::v2) operation_type: Option<String>,
    pub(in crate::v2) kinds: Vec<ReceivedKind>,
    pub(in crate::v2) voter: Option<String>,
    pub(in crate::v2) voted_for: Option<String>,
    pub(in crate::v2) window_days: Option<u32>,
    pub(in crate::v2) windows: Vec<u32>,
    pub(in crate::v2) event_offset: Option<u64>,
    pub(in crate::v2) event_limit: u32,
    pub(in crate::v2) ceremony: Option<crate::v2::Hash32>,
}

/// An indexer that has not been checked against the chain: it can be asked for its status and
/// its configuration and for nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerUnchecked {
    relay: Unchecked,
}

impl IndexerUnchecked {
    /// An indexer of the network `network` (1 to 64 characters from `a-z`, `0-9` and `-`) to be
    /// held to `pin`.
    pub fn new(pin: ChainPin, network: &str) -> Result<Self, Error> {
        Ok(IndexerUnchecked {
            relay: Unchecked::new(pin, network)?,
        })
    }

    /// The pin the indexer is held to.
    pub fn pin(&self) -> &ChainPin {
        self.relay.pin()
    }

    /// `/network/configuration` as the indexer serves it, held to the pin like a relay's.
    pub fn configuration(&self) -> Call<Configuration> {
        self.relay.configuration()
    }

    /// `/indexer/status`. Its answer is returned only when the chain id and genesis hash the
    /// indexer is bound to are the pinned ones.
    pub fn status(&self) -> Call<IndexerStatus> {
        status_call(*self.relay.pin(), self.relay.network(), None)
    }

    /// The client of an indexer whose status and configuration were read just now.
    ///
    /// # Errors
    ///
    /// [`Error::WrongChain`] when either answer is of another chain than the pin or they
    /// disagree on the chain id, the genesis hash or the ceremony id; [`Error::Indexer`] when
    /// the indexer's state is `chain_mismatch` or `halted`.
    pub fn accept(
        &self,
        status: &IndexerStatus,
        configuration: &Configuration,
    ) -> Result<Indexer, Error> {
        let api = self.relay.accept(configuration)?;
        api.pin().check(status.chain_id, &status.genesis_hash)?;
        if status.ceremony_id != configuration.ceremony_id {
            return Err(Error::WrongChain(ChainMismatch::CeremonyId {
                expected: configuration.ceremony_id.to_hex(),
                actual: status.ceremony_id.to_hex(),
            }));
        }
        match status.state {
            IndexerState::ChainMismatch => Err(Error::Indexer(IndexerProblem::RelayOfOtherChain)),
            IndexerState::Halted => Err(Error::Indexer(IndexerProblem::Halted)),
            IndexerState::Following | IndexerState::CatchingUp => Ok(Indexer {
                api,
                epoch_unix: configuration.epoch_unix,
                ceremony: configuration.ceremony_id,
            }),
        }
    }
}

fn status_call(
    pin: ChainPin,
    network: &str,
    ceremony: Option<crate::v2::Hash32>,
) -> Call<IndexerStatus> {
    let body = json!({ "network_identifier": identifier(network) });
    let context = Context {
        pin,
        network: network.to_owned(),
        indexer: Asked {
            ceremony,
            ..Asked::default()
        },
        ..Context::default()
    };
    Call::new("/indexer/status", &body, context, check::status)
}

impl IndexerStatus {
    /// Whether the indexer can serve a request that needs `height`: it must be following or
    /// catching up, and have indexed at least that height.
    pub fn reaches(&self, height: u64) -> Result<(), Error> {
        match self.state {
            IndexerState::ChainMismatch => Err(Error::Indexer(IndexerProblem::RelayOfOtherChain)),
            IndexerState::Halted => Err(Error::Indexer(IndexerProblem::Halted)),
            _ if self.indexed_block_identifier.index < height => {
                Err(Error::Indexer(IndexerProblem::Behind {
                    needed: height,
                    indexed: self.indexed_block_identifier.index,
                }))
            }
            _ => Ok(()),
        }
    }

    /// How many blocks the relay is ahead of the indexed tip, as last seen; `None` when the
    /// relay was never reached.
    pub fn lag(&self) -> Option<u64> {
        self.relay.map(|relay| {
            relay
                .tip_index
                .saturating_sub(self.indexed_block_identifier.index)
        })
    }
}

/// The client of an indexer that was found to serve the pinned chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indexer {
    api: Api,
    epoch_unix: u64,
    ceremony: crate::v2::Hash32,
}

/// Puts an optional value under a key.
fn put<T: Serialize>(body: &mut Map<String, Value>, key: &str, value: Option<T>) {
    if let Some(value) = value {
        body.insert(key.to_owned(), json!(value));
    }
}

fn paged(body: &mut Map<String, Value>, paging: Paging) {
    body.insert("offset".to_owned(), json!(paging.offset()));
    body.insert("limit".to_owned(), json!(paging.limit()));
}

fn window_ok(days: u32) -> bool {
    MEASUREMENT_WINDOWS.contains(&days)
}

impl Indexer {
    /// The checked relay-style client for the routes the indexer shares with the relay
    /// (`/block`, `/block/transaction`, `/network/*`, `/account/balance`,
    /// `/account/all-balances`, `/asset`, `/asset/list`).
    pub fn api(&self) -> &Api {
        &self.api
    }

    /// One connection of the event stream (`GET /events`), resuming at `cursor`
    /// ([`StreamCursor::new`] for a first connection). See the module documentation of the
    /// stream for the rules it holds the indexer to.
    pub fn event_stream(&self, cursor: StreamCursor) -> EventStream {
        EventStream::new(self.api.network(), self.api.hrp(), *self.api.pin(), cursor)
    }

    /// The chain the indexer was found to serve.
    pub fn pin(&self) -> &ChainPin {
        self.api.pin()
    }

    /// `/indexer/status`, read again and held to the chain id, the genesis hash and the
    /// ceremony id the indexer was accepted with. The state is the caller's to read:
    /// [`IndexerStatus::reaches`] says whether the indexer is usable and has come far enough.
    pub fn status(&self) -> Call<IndexerStatus> {
        status_call(*self.api.pin(), self.api.network(), Some(self.ceremony))
    }

    fn context(&self, asked: Asked) -> Context {
        Context {
            indexer: Asked {
                epoch_unix: self.epoch_unix,
                ..asked
            },
            ..self.api.context()
        }
    }

    fn account(&self, address: &str) -> Result<String, Error> {
        self.api.address(address)
    }

    fn optional_account(&self, address: Option<&str>) -> Result<Option<String>, Error> {
        address.map(|text| self.account(text)).transpose()
    }

    /// `/search/transactions`: the transactions that match `search`, newest block first, a page
    /// at a time. The conditions combine by `search.operator` (default `and`).
    pub fn search_transactions(
        &self,
        search: &TransactionSearch,
        paging: Paging,
    ) -> Result<Call<TransactionSearchAnswer>, Error> {
        self.search_transactions_with_history(search, paging, self.api.history_version())
    }

    /// As [search_transactions](Self::search_transactions), requesting a specific version
    /// only if the indexer advertised it. Pass `None` to omit the version.
    pub fn search_transactions_with_history(
        &self,
        search: &TransactionSearch,
        paging: Paging,
        history_version: Option<u32>,
    ) -> Result<Call<TransactionSearchAnswer>, Error> {
        if search.operation_type.as_ref().is_some_and(|kind| {
            kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        }) {
            return Err(Error::invalid(
                "an operation type is upper-case letters and underscores",
            ));
        }
        if search
            .memo
            .as_ref()
            .is_some_and(|memo| memo.len() > MAX_MEMO)
        {
            return Err(Error::invalid("a memo is at most 255 bytes"));
        }
        let account = self.optional_account(search.account.as_deref())?;
        let address = self.optional_account(search.address.as_deref())?;
        let sender = self.optional_account(search.sender.as_deref())?;
        let recipient = self.optional_account(search.recipient.as_deref())?;
        let mut body = self.api.common();
        put(&mut body, "operator", search.operator);
        put(&mut body, "max_block", search.max_block);
        put(&mut body, "min_block", search.min_block);
        paged(&mut body, paging);
        put(
            &mut body,
            "transaction_identifier",
            search.transaction.map(|hash| json!({ "hash": hash })),
        );
        put(
            &mut body,
            "account_identifier",
            account
                .as_ref()
                .map(|address| json!({ "address": address })),
        );
        put(&mut body, "address", address.as_ref());
        put(&mut body, "currency", search.currency.as_ref());
        put(&mut body, "status", search.status);
        put(&mut body, "type", search.operation_type.as_ref());
        put(&mut body, "success", search.success);
        put(&mut body, "sender", sender.as_ref());
        put(&mut body, "recipient", recipient);
        put(&mut body, "memo", search.memo.as_ref());
        self.api.history_field(&mut body, history_version);
        let mut context = self.context(Asked {
            or: search.operator == Some(Operator::Or),
            min_block: search.min_block,
            max_block: search.max_block,
            sender,
            memo: search.memo.clone(),
            success_false: search.success == Some(false),
            account,
            address,
            asset: search
                .currency
                .as_ref()
                .map(|currency| currency.metadata.asset_id),
            status_success: search.status.is_some() || search.success == Some(true),
            operation_type: search.operation_type.clone(),
            ..Asked::default()
        });
        context.transaction = search.transaction;
        context.paging = Some(paging);
        Ok(Call::new(
            "/search/transactions",
            &Value::Object(body),
            context,
            check::transactions,
        ))
    }

    /// `/events/blocks`: the block event log, which a client reads after a `reset` of the
    /// stream. With `offset` absent the last `limit` events come back, with 0 the first.
    pub fn events_blocks(
        &self,
        offset: Option<u64>,
        limit: Option<u32>,
    ) -> Result<Call<BlockEventLog>, Error> {
        if limit.is_some_and(|limit| !(1..=Paging::MAX_LIMIT).contains(&limit)) {
            return Err(Error::invalid("limit is 1 to 100"));
        }
        let mut body = self.api.common();
        put(&mut body, "offset", offset);
        put(&mut body, "limit", limit);
        let context = self.context(Asked {
            event_offset: offset,
            event_limit: limit.unwrap_or(Paging::MAX_LIMIT),
            ..Asked::default()
        });
        Ok(Call::new(
            "/events/blocks",
            &Value::Object(body),
            context,
            check::event_log,
        ))
    }

    fn validator_filter(
        &self,
        body: &mut Map<String, Value>,
        id: Option<&ValidatorId>,
    ) -> Result<Option<ValidatorId>, Error> {
        let Some(id) = id else { return Ok(None) };
        body.insert(
            "validator_identifier".to_owned(),
            self.api.validator_identifier(id)?,
        );
        Ok(Some(match id {
            ValidatorId::Name(name) => ValidatorId::Name(name.clone()),
            ValidatorId::Address(text) => ValidatorId::Address(self.account(text)?),
        }))
    }

    /// `/search/blocks`: blocks by producer, height and time, newest first.
    pub fn search_blocks(
        &self,
        search: &BlockSearch,
        paging: Paging,
    ) -> Result<Call<BlockSearchAnswer>, Error> {
        let mut body = self.api.common();
        let validator = self.validator_filter(&mut body, search.validator.as_ref())?;
        put(&mut body, "min_block", search.min_block);
        put(&mut body, "max_block", search.max_block);
        put(&mut body, "min_time_ms", search.min_time_ms);
        put(&mut body, "max_time_ms", search.max_time_ms);
        paged(&mut body, paging);
        let mut context = self.context(Asked {
            min_block: search.min_block,
            max_block: search.max_block,
            min_time_ms: search.min_time_ms,
            max_time_ms: search.max_time_ms,
            ..Asked::default()
        });
        context.asked.validator = validator;
        context.paging = Some(paging);
        Ok(Call::new(
            "/search/blocks",
            &Value::Object(body),
            context,
            check::block_search,
        ))
    }

    /// `/search/missed-slots`: the slots that had no block, newest slot first.
    pub fn search_missed_slots(
        &self,
        search: &MissedSlotSearch,
        paging: Paging,
    ) -> Result<Call<MissedSlotAnswer>, Error> {
        let mut body = self.api.common();
        let validator = self.validator_filter(&mut body, search.validator.as_ref())?;
        put(&mut body, "min_block", search.min_block);
        put(&mut body, "max_block", search.max_block);
        put(&mut body, "min_time_ms", search.min_time_ms);
        put(&mut body, "max_time_ms", search.max_time_ms);
        paged(&mut body, paging);
        let mut context = self.context(Asked {
            min_block: search.min_block,
            max_block: search.max_block,
            min_time_ms: search.min_time_ms,
            max_time_ms: search.max_time_ms,
            ..Asked::default()
        });
        context.asked.validator = validator;
        context.paging = Some(paging);
        Ok(Call::new(
            "/search/missed-slots",
            &Value::Object(body),
            context,
            check::missed_slots,
        ))
    }

    /// `/search/votes`: the vote history, newest first.
    pub fn search_votes(
        &self,
        search: &VoteSearch,
        paging: Paging,
    ) -> Result<Call<VoteSearchAnswer>, Error> {
        let voter = self.optional_account(search.voter.as_deref())?;
        let mut body = self.api.common();
        put(&mut body, "voter", voter.as_ref());
        let validator = self.validator_filter(&mut body, search.validator.as_ref())?;
        put(&mut body, "min_block", search.min_block);
        put(&mut body, "max_block", search.max_block);
        paged(&mut body, paging);
        let mut context = self.context(Asked {
            min_block: search.min_block,
            max_block: search.max_block,
            voter,
            voted_for: match &validator {
                Some(ValidatorId::Name(name)) => Some(name.clone()),
                _ => None,
            },
            ..Asked::default()
        });
        context.asked.validator = validator;
        context.paging = Some(paging);
        Ok(Call::new(
            "/search/votes",
            &Value::Object(body),
            context,
            check::votes,
        ))
    }

    /// `/account/received`: the credits of the received table for an address, newest block
    /// first. Without `query.kinds` the node lists the transaction-borne kinds (every kind but
    /// `donation` and `reward`).
    pub fn account_received(
        &self,
        address: &str,
        query: &ReceivedQuery,
        paging: Paging,
    ) -> Result<Call<ReceivedAnswer>, Error> {
        if query
            .kinds
            .iter()
            .any(|kind| matches!(kind, ReceivedKind::Other(_)))
        {
            return Err(Error::invalid(
                "the kinds of the received table are issue, transfer, donation, reward, asset_create, \
                 time_lock_claim, htlc_claim, htlc_refund and swap",
            ));
        }
        let address = self.account(address)?;
        let mut body = self.api.common();
        body.insert(
            "account_identifier".to_owned(),
            json!({ "address": address }),
        );
        if !query.kinds.is_empty() {
            body.insert("kinds".to_owned(), json!(query.kinds));
        }
        put(&mut body, "currency", query.currency.as_ref());
        put(&mut body, "min_block", query.min_block);
        put(&mut body, "max_block", query.max_block);
        paged(&mut body, paging);
        let mut context = self.context(Asked {
            min_block: query.min_block,
            max_block: query.max_block,
            kinds: query.kinds.clone(),
            ..Asked::default()
        });
        context.address = address;
        context.paging = Some(paging);
        context.currencies = query
            .currency
            .iter()
            .map(|currency| currency.metadata.asset_id)
            .collect();
        Ok(Call::new(
            "/account/received",
            &Value::Object(body),
            context,
            check::received,
        ))
    }

    /// `/account/keys`: the key history of an account in chronological order. With
    /// `include_keys` the events carry the public keys.
    pub fn account_keys(
        &self,
        address: &str,
        include_keys: bool,
        min_block: Option<u64>,
        max_block: Option<u64>,
    ) -> Result<Call<AccountKeys>, Error> {
        let address = self.account(address)?;
        let mut body = self.api.common();
        body.insert(
            "account_identifier".to_owned(),
            json!({ "address": address }),
        );
        if include_keys {
            body.insert("include_keys".to_owned(), json!(true));
        }
        put(&mut body, "min_block", min_block);
        put(&mut body, "max_block", max_block);
        let mut context = self.context(Asked {
            min_block,
            max_block,
            ..Asked::default()
        });
        context.address = address;
        context.asked.include_keys = include_keys;
        Ok(Call::new(
            "/account/keys",
            &Value::Object(body),
            context,
            check::keys,
        ))
    }

    fn validator_call(
        &self,
        id: &ValidatorId,
        block: Option<PartialBlockIdentifier>,
        asked: Asked,
    ) -> Result<(Map<String, Value>, Context), Error> {
        let mut body = self.api.common();
        body.insert(
            "validator_identifier".to_owned(),
            self.api.validator_identifier(id)?,
        );
        put(&mut body, "block_identifier", block);
        let mut context = self.api.validator_context(id)?;
        context.indexer = Asked {
            epoch_unix: self.epoch_unix,
            ..asked
        };
        context.block = block.unwrap_or_default();
        Ok((body, context))
    }

    /// `/validator/rounds`: the rounds a validator was ranked in, newest first.
    pub fn validator_rounds(
        &self,
        id: &ValidatorId,
        min_round: Option<u64>,
        max_round: Option<u64>,
        paging: Paging,
    ) -> Result<Call<RoundHistory>, Error> {
        let (mut body, mut context) = self.validator_call(
            id,
            None,
            Asked {
                min_round,
                max_round,
                ..Asked::default()
            },
        )?;
        put(&mut body, "min_round", min_round);
        put(&mut body, "max_round", max_round);
        paged(&mut body, paging);
        context.paging = Some(paging);
        Ok(Call::new(
            "/validator/rounds",
            &Value::Object(body),
            context,
            check::rounds,
        ))
    }

    /// `/validator/terms`: the timeline of a validator's reward-sharing terms, oldest first.
    pub fn validator_terms(
        &self,
        id: &ValidatorId,
        block: Option<PartialBlockIdentifier>,
        paging: Paging,
    ) -> Result<Call<TermsTimeline>, Error> {
        let (mut body, mut context) = self.validator_call(id, block, Asked::default())?;
        paged(&mut body, paging);
        context.paging = Some(paging);
        Ok(Call::new(
            "/validator/terms",
            &Value::Object(body),
            context,
            check::terms,
        ))
    }

    /// `/validator/sharing`: the reward-sharing measurement, intervals newest first.
    pub fn validator_sharing(
        &self,
        id: &ValidatorId,
        query: &SharingQuery,
        paging: Paging,
    ) -> Result<Call<SharingAnswer>, Error> {
        if query.window_days.is_some_and(|days| !window_ok(days)) {
            return Err(Error::invalid("window_days is 30, 90 or 365"));
        }
        let voter = self.optional_account(query.voter.as_deref())?;
        let (mut body, mut context) = self.validator_call(
            id,
            query.block,
            Asked {
                voter: voter.clone(),
                window_days: query.window_days,
                ..Asked::default()
            },
        )?;
        put(&mut body, "voter", voter);
        put(&mut body, "window_days", query.window_days);
        paged(&mut body, paging);
        context.paging = Some(paging);
        Ok(Call::new(
            "/validator/sharing",
            &Value::Object(body),
            context,
            check::sharing,
        ))
    }

    /// `/validator/declarations`: the identity declarations of a validator, newest first. The
    /// texts are the validator's own statement and untrusted.
    pub fn validator_declarations(
        &self,
        id: &ValidatorId,
        block: Option<PartialBlockIdentifier>,
        paging: Paging,
    ) -> Result<Call<DeclarationsAnswer>, Error> {
        let (mut body, mut context) = self.validator_call(id, block, Asked::default())?;
        paged(&mut body, paging);
        context.paging = Some(paging);
        Ok(Call::new(
            "/validator/declarations",
            &Value::Object(body),
            context,
            check::declarations,
        ))
    }

    /// `/validator/funding`: the self-funded vote share.
    pub fn validator_funding(
        &self,
        id: &ValidatorId,
        block: Option<PartialBlockIdentifier>,
    ) -> Result<Call<FundingAnswer>, Error> {
        let (body, context) = self.validator_call(id, block, Asked::default())?;
        Ok(Call::new(
            "/validator/funding",
            &Value::Object(body),
            context,
            check::funding,
        ))
    }

    /// `/validator/reliability`: produced and missed blocks over the windows (30, 90 and 365
    /// days; none given asks for all three).
    pub fn validator_reliability(
        &self,
        id: &ValidatorId,
        block: Option<PartialBlockIdentifier>,
        windows: &[u32],
    ) -> Result<Call<ReliabilityAnswer>, Error> {
        let mut sorted = windows.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() != windows.len() || !windows.iter().copied().all(window_ok) {
            return Err(Error::invalid(
                "windows are distinct values of 30, 90 and 365",
            ));
        }
        let (mut body, context) = self.validator_call(
            id,
            block,
            Asked {
                windows: if sorted.is_empty() {
                    MEASUREMENT_WINDOWS.to_vec()
                } else {
                    sorted
                },
                ..Asked::default()
            },
        )?;
        if !windows.is_empty() {
            body.insert("windows".to_owned(), json!(windows));
        }
        Ok(Call::new(
            "/validator/reliability",
            &Value::Object(body),
            context,
            check::reliability,
        ))
    }

    /// `/validator/snapshot`: the record of every registered validator that a wallet reads to
    /// fill a vote, ordered by name, a page at a time.
    pub fn validator_snapshot(
        &self,
        block: Option<PartialBlockIdentifier>,
        paging: Paging,
    ) -> Call<SnapshotAnswer> {
        let mut body = self.api.common();
        put(&mut body, "block_identifier", block);
        paged(&mut body, paging);
        let mut context = self.context(Asked::default());
        context.block = block.unwrap_or_default();
        context.paging = Some(paging);
        Call::new(
            "/validator/snapshot",
            &Value::Object(body),
            context,
            check::snapshot,
        )
    }
}
