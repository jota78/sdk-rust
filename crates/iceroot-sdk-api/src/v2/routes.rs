//! The requests of the relay's routes and the readers of their answers.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, atomic::AtomicBool};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::error::{ChainMismatch, Error, from_answer};
use super::finality_routes::{block_ok, pool_transaction_ok, status_ok};
use super::records::Asked;
use super::scalar::Hash32;
use super::types::{
    AccountBalance, AccountDetails, AllBalances, Amount, BLOCKCHAIN, BlockAnswer, BlockIdentifier,
    Configuration, Currency, FeeQuery, Fees, MempoolPage, NetworkList, PartialBlockIdentifier,
    Status, Transaction, TransactionAnswer, TransactionMetadata,
};
use crate::call::check_size;
use crate::error::{ApiError, node_text};
use crate::request::{Request, Response};

/// The most fee estimates one request asks for.
pub const MAX_ESTIMATES: usize = 20;

/// The chain a client is held to: the chain id and the genesis hash, as far as they are known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChainPin {
    chain_id: Option<u64>,
    genesis_hash: Option<Hash32>,
}

impl ChainPin {
    /// A pin that holds a relay to nothing yet: the first relay checked is believed (trust on
    /// first use) and [`Api::pin`] says what it pinned.
    pub const fn unpinned() -> Self {
        ChainPin {
            chain_id: None,
            genesis_hash: None,
        }
    }

    /// A pin on whatever is known. A chain id is 1 or more.
    pub fn new(chain_id: Option<u64>, genesis_hash: Option<[u8; 32]>) -> Result<Self, Error> {
        if chain_id == Some(0) {
            return Err(Error::invalid("a chain id is 1 or more"));
        }
        Ok(ChainPin {
            chain_id,
            genesis_hash: genesis_hash.map(Hash32::from_bytes),
        })
    }

    /// The pinned chain id, if known.
    pub const fn chain_id(&self) -> Option<u64> {
        self.chain_id
    }

    /// The pinned genesis hash, if known.
    pub fn genesis_hash(&self) -> Option<[u8; 32]> {
        self.genesis_hash.map(|hash| *hash.as_bytes())
    }

    pub(super) fn check(&self, chain_id: u64, genesis_hash: &Hash32) -> Result<(), Error> {
        if let Some(expected) = self.chain_id
            && expected != chain_id
        {
            return Err(Error::WrongChain(ChainMismatch::ChainId {
                expected,
                actual: chain_id,
            }));
        }
        if let Some(expected) = self.genesis_hash
            && expected != *genesis_hash
        {
            return Err(Error::WrongChain(ChainMismatch::GenesisHash {
                expected: expected.to_hex(),
                actual: genesis_hash.to_hex(),
            }));
        }
        Ok(())
    }
}

/// A page of a list: where it starts and how many entries it holds at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paging {
    offset: u32,
    limit: u32,
}

impl Paging {
    /// The first offset the node does not serve.
    pub const MAX_OFFSET: u32 = 1_000_000;
    /// The largest page.
    pub const MAX_LIMIT: u32 = 100;

    /// A page from `offset` (0 to 1,000,000) of `limit` entries (1 to 100).
    pub fn new(offset: u32, limit: u32) -> Result<Self, Error> {
        if offset > Self::MAX_OFFSET || !(1..=Self::MAX_LIMIT).contains(&limit) {
            return Err(Error::invalid(
                "offset is 0 to 1,000,000 and limit is 1 to 100",
            ));
        }
        Ok(Paging { offset, limit })
    }

    /// The first page, with the node's defaults (offset 0, limit 100).
    pub const fn first() -> Self {
        Paging {
            offset: 0,
            limit: Self::MAX_LIMIT,
        }
    }

    /// The offset.
    pub const fn offset(&self) -> u32 {
        self.offset
    }

    /// The page size.
    pub const fn limit(&self) -> u32 {
        self.limit
    }
}

impl MempoolPage {
    /// The page that follows this one (asked for as `asked`), or `None` when the list ends.
    pub fn next_paging(&self, asked: Paging) -> Option<Paging> {
        let offset = u32::try_from(self.next_offset?).ok()?;
        Paging::new(offset, asked.limit).ok()
    }
}

impl AccountDetails {
    /// The nonce of the account's next transaction according to this node: its highest nonce in
    /// the node's pool plus 1 (`mempool_nonce` is local to the node that answered). `None` when
    /// the nonce space is used up.
    pub fn next_nonce(&self) -> Option<u64> {
        self.mempool_nonce.checked_add(1)
    }

    /// The same, also counting `pending` transactions read from the pool (`/mempool/transaction`)
    /// that this account sent: the highest nonce among them and the node's own count, plus 1.
    pub fn next_nonce_with(&self, pending: &[Transaction]) -> Option<u64> {
        let highest = pending
            .iter()
            .filter_map(|transaction| match &transaction.metadata {
                TransactionMetadata::Transaction(details)
                    if details.sender.eq_ignore_ascii_case(&self.address) =>
                {
                    Some(details.nonce)
                }
                _ => None,
            })
            .fold(self.mempool_nonce, u64::max);
        highest.checked_add(1)
    }

    /// Whether the account's next transaction carries its key: exactly when its nonce is 1
    /// (the node's pool nonce plus 1 is 1: nothing on record and nothing in this node's pool).
    pub fn next_carries_key(&self) -> bool {
        self.next_nonce() == Some(1)
    }
}

impl Currency {
    /// ROOT, the one asset until further assets are specified.
    pub fn root() -> Self {
        Currency {
            symbol: "ROOT".to_owned(),
            decimals: 18,
            metadata: super::types::CurrencyMetadata {
                asset_id: Hash32::from_bytes([0; 32]),
            },
        }
    }
}

/// What a reader may need besides the response.
#[derive(Debug, Clone, Default)]
pub(super) struct Context {
    pub(super) history: Option<Arc<AtomicBool>>,
    pub(super) pin: ChainPin,
    pub(super) network: String,
    pub(super) hrp: String,
    pub(super) block: PartialBlockIdentifier,
    pub(super) transaction: Option<Hash32>,
    pub(super) address: String,
    pub(super) paging: Option<Paging>,
    pub(super) currencies: Vec<Hash32>,
    pub(super) estimates: Vec<FeeQuery>,
    pub(super) asked: Asked,
    pub(super) submissions: usize,
    /// Whether a submission stands in the request more than once.
    pub(super) repeated: bool,
    pub(super) pool: bool,
    pub(super) indexer: super::indexer::Asked,
}

type Reader<T> = fn(&Response, &Context) -> Result<T, Error>;

/// One v2 call, prepared but not sent: the request and the reader of its answer.
///
/// The host sends [`request`](Call::request) (a `POST` of a JSON body to the route under the
/// relay's base path) and hands the status and body to [`decode`](Call::decode). A call holds no
/// connection and no clock, and can be sent again after a rate limit.
pub struct Call<T> {
    request: Request,
    pub(super) context: Context,
    reader: Reader<T>,
}

impl<T> Call<T> {
    pub(super) fn new(route: &str, body: &Value, context: Context, reader: Reader<T>) -> Self {
        Self::with_text(route, body.to_string(), context, reader)
    }

    /// A call whose body is already written out.
    pub(super) fn with_text(
        route: &str,
        body: String,
        context: Context,
        reader: Reader<T>,
    ) -> Self {
        Call {
            request: Request::post_json(route.to_owned(), body),
            context,
            reader,
        }
    }

    /// The request to send.
    pub fn request(&self) -> &Request {
        &self.request
    }

    /// Reads the node's answer to [`request`](Call::request).
    ///
    /// # Errors
    ///
    /// [`Error::RateLimited`] for HTTP 429, [`Error::Node`] for an error of the node's table,
    /// [`Error::WrongChain`] for a relay that is not the pinned chain, and [`Error::BadResponse`]
    /// for an answer that is too long, not of the documented shape, or contradicts the request.
    pub fn decode(&self, response: &Response) -> Result<T, Error> {
        if let Err(ApiError::BadResponse { status, detail }) = check_size(response) {
            // A rate limit is a rate limit whatever page the edge wrote with it.
            if status == 429 {
                return Err(from_answer(status, &[], response.header("Retry-After")));
            }
            return Err(Error::bad(status, &detail));
        }
        (self.reader)(response, &self.context).inspect_err(|error| {
            self.context.forget_unknown_version(&self.request, error);
        })
    }
}

impl<T> Clone for Call<T> {
    fn clone(&self) -> Self {
        Call {
            request: self.request.clone(),
            context: self.context.clone(),
            reader: self.reader,
        }
    }
}

impl<T> fmt::Debug for Call<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// The body of an answer of status 200 as `T`; any other status is an error.
pub(super) fn read<T: DeserializeOwned>(response: &Response) -> Result<T, Error> {
    let status = response.status();
    if status != 200 {
        return Err(from_answer(
            status,
            response.body(),
            response.header("Retry-After"),
        ));
    }
    serde_json::from_slice(response.body())
        .map_err(|failure| Error::bad(status, &failure.to_string()))
}

fn network_ok(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) fn identifier(network: &str) -> Value {
    json!({ "blockchain": BLOCKCHAIN, "network": network })
}

/// `/network/list`: the name of the network a relay serves. It needs no network name, so the
/// answer is only a name to put in an [`Unchecked`]; nothing in it is a fact of the chain.
pub fn network_list() -> Call<NetworkList> {
    Call::new(
        "/network/list",
        &json!({}),
        Context::default(),
        |response, _| {
            let list: NetworkList = read(response)?;
            let one = matches!(
                list.network_identifiers.as_slice(),
                [only] if only.blockchain == BLOCKCHAIN && network_ok(&only.network)
            );
            if one {
                Ok(list)
            } else {
                Err(Error::bad(
                    response.status(),
                    "the list holds exactly one iceroot network",
                ))
            }
        },
    )
}

/// A relay whose configuration has not been checked against the chain: it can be asked for that
/// configuration and for nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unchecked {
    pin: ChainPin,
    network: String,
}

impl Unchecked {
    /// A relay of the network `network` (1 to 64 characters from `a-z`, `0-9` and `-`) to be
    /// held to `pin`.
    pub fn new(pin: ChainPin, network: &str) -> Result<Self, Error> {
        if !network_ok(network) {
            return Err(Error::invalid(
                "a network name is 1 to 64 characters from a-z, 0-9 and -",
            ));
        }
        Ok(Unchecked {
            pin,
            network: network.to_owned(),
        })
    }

    /// The pin the relay is held to.
    pub fn pin(&self) -> &ChainPin {
        &self.pin
    }

    /// The network's name.
    pub fn network(&self) -> &str {
        &self.network
    }

    /// `/network/configuration`. Its answer is returned only when its chain id, genesis hash and
    /// network name are the ones this relay is held to.
    pub fn configuration(&self) -> Call<Configuration> {
        configuration_call(self.pin, &self.network)
    }

    /// The client of a relay whose checked configuration is `configuration`. The configuration is
    /// checked again here, so one read for another relay is refused too.
    pub fn accept(&self, configuration: &Configuration) -> Result<Api, Error> {
        check_configuration(configuration, &self.pin, &self.network)?;
        let pin = ChainPin {
            chain_id: Some(configuration.chain_id),
            genesis_hash: Some(configuration.genesis_hash),
        };
        Ok(Api {
            history: Arc::default(),
            pin,
            network: self.network.clone(),
            hrp: configuration.hrp.clone(),
        })
    }
}

fn configuration_call(pin: ChainPin, network: &str) -> Call<Configuration> {
    let body = json!({ "network_identifier": identifier(network) });
    let context = Context {
        pin,
        network: network.to_owned(),
        ..Context::default()
    };
    Call::new(
        "/network/configuration",
        &body,
        context,
        |response, context| {
            let configuration: Configuration = read(response)?;
            check_configuration(&configuration, &context.pin, &context.network)?;
            Ok(configuration)
        },
    )
}

/// The identity first, then the rest: nothing else of a relay of another chain is looked at.
fn check_configuration(
    configuration: &Configuration,
    pin: &ChainPin,
    network: &str,
) -> Result<(), Error> {
    pin.check(configuration.chain_id, &configuration.genesis_hash)?;
    if configuration.network != network {
        return Err(Error::WrongChain(ChainMismatch::Network {
            expected: network.to_owned(),
            actual: node_text(&configuration.network),
        }));
    }
    let heights: Vec<u64> = configuration.milestones.iter().map(|m| m.height).collect();
    let ordered = heights.first() == Some(&1)
        && heights
            .windows(2)
            .all(|pair| matches!(pair, [a, b] if a < b));
    let next_ok = configuration
        .next_milestone
        .is_none_or(|next| heights.last().is_some_and(|last| next.height > *last));
    let hrp_ok = !configuration.hrp.is_empty()
        && configuration
            .hrp
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if configuration.chain_id == 0 || !ordered || !next_ok || !hrp_ok {
        return Err(Error::bad(
            200,
            "the configuration's chain id, prefix or milestones are not valid",
        ));
    }
    Ok(())
}

/// The client of a relay whose configuration was checked against the pinned chain.
#[derive(Debug, Clone)]
pub struct Api {
    pub(super) history: Arc<AtomicBool>,
    pub(super) pin: ChainPin,
    pub(super) network: String,
    pub(super) hrp: String,
}

// The negotiated capability can change without changing the identity of a checked client.
impl PartialEq for Api {
    fn eq(&self, other: &Self) -> bool {
        self.pin == other.pin && self.network == other.network && self.hrp == other.hrp
    }
}

impl Eq for Api {}

impl Api {
    /// The chain the relay was found to serve: both parts are known now. A first contact keeps
    /// it for the profile.
    pub fn pin(&self) -> &ChainPin {
        &self.pin
    }

    /// The network's name.
    pub fn network(&self) -> &str {
        &self.network
    }

    /// The address prefix of the checked configuration.
    pub fn hrp(&self) -> &str {
        &self.hrp
    }

    pub(super) fn context(&self) -> Context {
        Context {
            history: Some(Arc::clone(&self.history)),
            pin: self.pin,
            network: self.network.clone(),
            hrp: self.hrp.clone(),
            ..Context::default()
        }
    }

    pub(super) fn common(&self) -> serde_json::Map<String, Value> {
        let mut body = serde_json::Map::new();
        body.insert("network_identifier".to_owned(), identifier(&self.network));
        body
    }

    /// An address of this network (its prefix, all lower case or all upper case) in lower case.
    pub(super) fn address(&self, text: &str) -> Result<String, Error> {
        let lower = text.to_ascii_lowercase();
        let single_case = text == lower || text == text.to_ascii_uppercase();
        if !single_case || !address_shape(&self.hrp, &lower) {
            return Err(Error::invalid(format!(
                "not an address with the prefix {}",
                self.hrp
            )));
        }
        Ok(lower)
    }

    /// `/network/configuration`, read again and held to the pin like the first time.
    pub fn configuration(&self) -> Call<Configuration> {
        configuration_call(self.pin, &self.network)
    }

    /// `/network/status`: the tip, the genesis block and the sync state. The chain id and the
    /// genesis block it names must be the pinned ones.
    pub fn status(&self) -> Call<Status> {
        let body = Value::Object(self.common());
        Call::new(
            "/network/status",
            &body,
            self.context(),
            |response, context| {
                let status: Status = read(response)?;
                let (chain_id, genesis) =
                    (status.metadata.chain_id, status.genesis_block_identifier);
                context.pin.check(chain_id, &genesis.hash)?;
                if genesis.index != 1
                    || status.current_block_identifier.index == 0
                    || status.current_block_identifier.index != status.sync_status.current_index
                {
                    return Err(Error::bad(
                        200,
                        "the tip and the genesis block do not agree",
                    ));
                }
                check_stamp(context, &status.current_block_identifier)?;
                status_ok(&status)?;
                Ok(status)
            },
        )
    }

    /// `/network/fees`: the fee parameters for the next block, with an estimate for each of up
    /// to 20 `estimates`.
    pub fn fees(&self, estimates: &[FeeQuery]) -> Result<Call<Fees>, Error> {
        if estimates.len() > MAX_ESTIMATES
            || estimates
                .iter()
                .any(|q| q.operation.is_empty() || q.size == 0 || q.units == Some(0))
        {
            return Err(Error::invalid(
                "up to 20 estimates, each with an operation name and a size of 1 or more",
            ));
        }
        let mut body = self.common();
        if !estimates.is_empty() {
            body.insert("estimates".to_owned(), json!(estimates));
        }
        let context = Context {
            estimates: estimates.to_vec(),
            ..self.context()
        };
        Ok(Call::new(
            "/network/fees",
            &Value::Object(body),
            context,
            |response, context| {
                let fees: Fees = read(response)?;
                check_stamp(context, &fees.block_identifier)?;
                let echoed = fees.estimates.as_deref().unwrap_or_default();
                let same = echoed.len() == context.estimates.len()
                    && echoed
                        .iter()
                        .zip(&context.estimates)
                        .all(|(answer, asked)| {
                            answer.operation == asked.operation
                                && answer.size == asked.size
                                && answer.signatures == asked.signatures
                                && asked
                                    .units
                                    .is_none_or(|units| answer.units.unwrap_or(1) == units)
                        });
                if same {
                    Ok(fees)
                } else {
                    Err(Error::bad(200, "the estimates are not the ones asked for"))
                }
            },
        ))
    }

    /// `/block`: the block named by `block` (`PartialBlockIdentifier::default()` is the tip).
    /// With `include_raw`, full transactions carry their bytes. Sealed rows never do.
    pub fn block(&self, block: PartialBlockIdentifier, include_raw: bool) -> Call<BlockAnswer> {
        self.block_with_history(block, include_raw, self.history_version())
    }

    /// As [block](Self::block), requesting a specific version only if advertised.
    /// Pass `None` to omit the version.
    pub fn block_with_history(
        &self,
        block: PartialBlockIdentifier,
        include_raw: bool,
        history_version: Option<u32>,
    ) -> Call<BlockAnswer> {
        let mut body = self.common();
        body.insert("block_identifier".to_owned(), json!(block));
        raw_flag(&mut body, include_raw);
        self.history_field(&mut body, history_version);
        let context = Context {
            block,
            ..self.context()
        };
        Call::new(
            "/block",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: BlockAnswer = read(response)?;
                let found = answer.block.block_identifier;
                let parent = answer.block.parent_block_identifier;
                check_stamp(context, &found)?;
                let asked_index = context.block.index.is_none_or(|index| index == found.index);
                let asked_hash = context.block.hash.is_none_or(|hash| hash == found.hash);
                let linked = if found.index == 1 {
                    parent == found
                } else {
                    found.index.checked_sub(1) == Some(parent.index)
                };
                if found.index == 0 || !asked_index || !asked_hash || !linked {
                    return Err(Error::bad(200, "the block is not the one asked for"));
                }
                block_ok(&answer.block)?;
                Ok(answer)
            },
        )
    }

    /// `/block/transaction`: one transaction of the block `block`.
    pub fn block_transaction(
        &self,
        block: BlockIdentifier,
        transaction: Hash32,
        include_raw: bool,
    ) -> Call<TransactionAnswer> {
        self.block_transaction_with_history(block, transaction, include_raw, self.history_version())
    }

    /// As [block_transaction](Self::block_transaction), requesting a specific version only
    /// if advertised. Pass `None` to omit the version.
    pub fn block_transaction_with_history(
        &self,
        block: BlockIdentifier,
        transaction: Hash32,
        include_raw: bool,
        history_version: Option<u32>,
    ) -> Call<TransactionAnswer> {
        let mut body = self.common();
        body.insert("block_identifier".to_owned(), json!(block));
        body.insert(
            "transaction_identifier".to_owned(),
            json!({ "hash": transaction }),
        );
        raw_flag(&mut body, include_raw);
        self.history_field(&mut body, history_version);
        self.transaction_call("/block/transaction", body, transaction, false)
    }

    /// `/mempool`: a page of the transaction ids in the pool, in order of arrival.
    pub fn mempool(&self, paging: Paging) -> Call<MempoolPage> {
        let mut body = self.common();
        body.insert("offset".to_owned(), json!(paging.offset));
        body.insert("limit".to_owned(), json!(paging.limit));
        let context = Context {
            paging: Some(paging),
            ..self.context()
        };
        Call::new(
            "/mempool",
            &Value::Object(body),
            context,
            |response, context| {
                let page: MempoolPage = read(response)?;
                let asked = context.paging.unwrap_or_else(Paging::first);
                let count = page.transaction_identifiers.len();
                check_page(asked, count, page.total_count, page.next_offset)?;
                Ok(page)
            },
        )
    }

    /// `/mempool/transaction`: a transaction in the pool.
    pub fn mempool_transaction(
        &self,
        transaction: Hash32,
        include_raw: bool,
    ) -> Call<TransactionAnswer> {
        let mut body = self.common();
        body.insert(
            "transaction_identifier".to_owned(),
            json!({ "hash": transaction }),
        );
        raw_flag(&mut body, include_raw);
        self.transaction_call("/mempool/transaction", body, transaction, true)
    }

    fn transaction_call(
        &self,
        route: &str,
        body: serde_json::Map<String, Value>,
        transaction: Hash32,
        pool: bool,
    ) -> Call<TransactionAnswer> {
        let context = Context {
            transaction: Some(transaction),
            pool,
            ..self.context()
        };
        Call::new(route, &Value::Object(body), context, |response, context| {
            let answer: TransactionAnswer = read(response)?;
            if Some(answer.transaction.transaction_identifier.hash) != context.transaction {
                return Err(Error::bad(200, "the transaction is not the one asked for"));
            }
            if context.pool {
                pool_transaction_ok(&answer.transaction)?;
            }
            Ok(answer)
        })
    }

    fn account_body(
        &self,
        address: &str,
        block: Option<PartialBlockIdentifier>,
        currencies: &[Currency],
    ) -> Result<(serde_json::Map<String, Value>, Context), Error> {
        let address = self.address(address)?;
        let mut body = self.common();
        body.insert(
            "account_identifier".to_owned(),
            json!({ "address": address }),
        );
        if let Some(block) = block {
            body.insert("block_identifier".to_owned(), json!(block));
        }
        if !currencies.is_empty() {
            body.insert("currencies".to_owned(), json!(currencies));
        }
        let context = Context {
            address,
            block: block.unwrap_or_default(),
            currencies: currencies.iter().map(|c| c.metadata.asset_id).collect(),
            ..self.context()
        };
        Ok((body, context))
    }

    /// `/account/balance`: the balances of an account, at the tip or at `block` (the relay keeps
    /// no history and refuses another block than the tip). With `currencies`, exactly those, in
    /// order; without, ROOT first and every other asset the account holds, each once.
    pub fn account_balance(
        &self,
        address: &str,
        block: Option<PartialBlockIdentifier>,
        currencies: &[Currency],
    ) -> Result<Call<AccountBalance>, Error> {
        let (body, context) = self.account_body(address, block, currencies)?;
        Ok(Call::new(
            "/account/balance",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: AccountBalance = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                let listed = spendable_listed(&answer.balances, &context.currencies);
                let credit = answer
                    .balances
                    .iter()
                    .all(|b| b.value.non_negative().is_some());
                if !listed || !credit || (!answer.metadata.exists && answer.metadata.nonce != 0) {
                    return Err(Error::bad(200, "the balances are not the ones asked for"));
                }
                Ok(answer)
            },
        ))
    }

    /// `/account/all-balances`: the balances of an account by kind (`spendable` first, followed by
    /// `locked_as_sender` and `locked_as_recipient` where locks are in force). With `currencies`,
    /// `spendable` holds exactly those in order; without, ROOT first and every other asset held,
    /// each once. Lock groups hold one entry per locked asset and are not filtered by `currencies`.
    pub fn account_all_balances(
        &self,
        address: &str,
        block: Option<PartialBlockIdentifier>,
        currencies: &[Currency],
    ) -> Result<Call<AllBalances>, Error> {
        let (body, context) = self.account_body(address, block, currencies)?;
        Ok(Call::new(
            "/account/all-balances",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: AllBalances = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                let credit = answer
                    .account_balances
                    .iter()
                    .flat_map(|group| &group.balances)
                    .all(|b| b.value.non_negative().is_some());
                if !credit {
                    return Err(Error::bad(200, "a balance is negative"));
                }
                let mut kinds = BTreeSet::new();
                let groups_ok = answer
                    .account_balances
                    .first()
                    .is_some_and(|first| first.balance_type == "spendable")
                    && answer.account_balances.iter().all(|group| {
                        if !kinds.insert(group.balance_type.as_str()) {
                            return false;
                        }
                        if group.balance_type == "spendable" {
                            spendable_listed(&group.balances, &context.currencies)
                        } else {
                            unique_assets(&group.balances)
                        }
                    });
                if !groups_ok {
                    return Err(Error::bad(200, "the balances are not the ones asked for"));
                }
                Ok(answer)
            },
        ))
    }

    /// `/account/details`: the nonces, the authentication record and the name, vote and
    /// validator record of an account. With `include_keys`, the public keys too.
    pub fn account_details(
        &self,
        address: &str,
        include_keys: bool,
    ) -> Result<Call<AccountDetails>, Error> {
        let (mut body, context) = self.account_body(address, None, &[])?;
        if include_keys {
            body.insert("include_keys".to_owned(), json!(true));
        }
        Ok(Call::new(
            "/account/details",
            &Value::Object(body),
            context,
            |response, context| {
                let answer: AccountDetails = read(response)?;
                check_stamp(context, &answer.block_identifier)?;
                let consistent = answer.address.eq_ignore_ascii_case(&context.address)
                    && answer.mempool_nonce >= answer.nonce
                    && (answer.exists || answer.nonce == 0);
                if consistent {
                    Ok(answer)
                } else {
                    Err(Error::bad(200, "the account is not the one asked for"))
                }
            },
        ))
    }
}

fn unique_assets(balances: &[Amount]) -> bool {
    let mut seen = BTreeSet::new();
    balances
        .iter()
        .all(|b| seen.insert(b.currency.metadata.asset_id))
}

fn spendable_listed(balances: &[Amount], asked: &[Hash32]) -> bool {
    if asked.is_empty() {
        balances
            .first()
            .is_some_and(|first| first.currency.metadata.asset_id == Hash32::from_bytes([0; 32]))
            && unique_assets(balances)
    } else {
        balances
            .iter()
            .map(|b| b.currency.metadata.asset_id)
            .eq(asked.iter().copied())
    }
}

/// The Bech32 characters of the data part of an address.
const BECH32_CHARSET: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// Whether lower-case `text` has the shape of an address with the prefix `hrp`: the prefix, `1`,
/// and a data part of Bech32 characters long enough to hold a checksum. The checksum itself is
/// the key crate's to verify.
pub(super) fn address_shape(hrp: &str, text: &str) -> bool {
    text.strip_prefix(hrp)
        .and_then(|rest| rest.strip_prefix('1'))
        .is_some_and(|data| data.len() > 6 && data.chars().all(|c| BECH32_CHARSET.contains(c)))
}

/// Whether two lower-case addresses with prefix `hrp` are strictly ordered by their decoded
/// address bytes, as `/validator/voters` breaks equal-weight ties. Compares the 5-bit Bech32 data
/// symbols before the 6-character checksum without allocating.
pub(super) fn address_bytes_less(hrp: &str, left: &str, right: &str) -> bool {
    fn payload<'a>(hrp: &str, text: &'a str) -> Option<&'a [u8]> {
        let rest = text.strip_prefix(hrp)?.strip_prefix('1')?;
        let bytes = rest.as_bytes();
        let data_len = bytes.len().checked_sub(6)?;
        if data_len == 0
            || !bytes
                .iter()
                .all(|byte| BECH32_CHARSET.as_bytes().contains(byte))
        {
            return None;
        }
        bytes.get(..data_len)
    }
    let (Some(left), Some(right)) = (payload(hrp, left), payload(hrp, right)) else {
        return false;
    };
    let symbol = |byte: &u8| {
        BECH32_CHARSET
            .as_bytes()
            .iter()
            .position(|candidate| candidate == byte)
    };
    left.iter()
        .map(symbol)
        .cmp(right.iter().map(symbol))
        .is_lt()
}

/// A page follows the paging rules: at most `limit` entries, any non-empty page lies within
/// `total`, `next_offset` is present exactly when entries remain and equals the offset plus the
/// entries returned, and a page that says more remain holds at least one entry (so paging ends).
pub(super) fn check_page(
    asked: Paging,
    count: usize,
    total: u64,
    next_offset: Option<u64>,
) -> Result<(), Error> {
    let count = u64::try_from(count).unwrap_or(u64::MAX);
    let end = u64::from(asked.offset).saturating_add(count);
    let continues = end < total;
    let next_ok = match next_offset {
        Some(next) => continues && next == end,
        None => !continues,
    };
    if count > u64::from(asked.limit)
        || (count > 0 && end > total)
        || !next_ok
        || (continues && count == 0)
    {
        return Err(Error::bad(200, "the page does not follow the paging rules"));
    }
    Ok(())
}

pub(super) fn raw_flag(body: &mut serde_json::Map<String, Value>, include_raw: bool) {
    if include_raw {
        body.insert("include_raw".to_owned(), json!(true));
    }
}

/// The block an answer is stamped with: the genesis block (height 1) is the pinned one, and a
/// block the request named is the block answered.
pub(super) fn check_stamp(context: &Context, stamp: &BlockIdentifier) -> Result<(), Error> {
    match context.pin.genesis_hash {
        Some(expected) if stamp.index == 1 && stamp.hash != expected => {
            return Err(Error::WrongChain(ChainMismatch::GenesisHash {
                expected: expected.to_hex(),
                actual: stamp.hash.to_hex(),
            }));
        }
        _ => {}
    }
    let named_index = context.block.index.is_none_or(|index| index == stamp.index);
    let named_hash = context.block.hash.is_none_or(|hash| hash == stamp.hash);
    if named_index && named_hash {
        Ok(())
    } else {
        Err(Error::bad(
            200,
            "the answer is stamped with another block than the one asked for",
        ))
    }
}
