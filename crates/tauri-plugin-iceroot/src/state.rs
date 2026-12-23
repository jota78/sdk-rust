//! What the plugin holds for each webview: its ID chain keys, the node links, drafts and signed
//! transactions made with them, and (with the feature `legacy`) its Solar keys.
//!
//! Every value is held for the webview that made it and is reachable only from that webview,
//! through an opaque number. When the webview loads a page (a navigation or a reload) or its
//! window is destroyed, everything it held is dropped, which wipes its keys: a key never outlives
//! the page that opened it. A command that was still working when its page went away finds a new
//! page and drops what it made instead of handing it over ([`Page`]).
//!
//! A window usually has one webview with the window's label. A window with several webviews
//! (Tauri's multi-webview windows) has webviews with labels of their own: each webview's values
//! record the window it was in when it last held one, and a destroyed window drops the values of
//! every webview recorded in it. Tauri reports no event when one webview of such a window closes
//! on its own, so its page should release its keys first. The window is recorded only by a
//! command that holds a value, so a webview moved to another window goes with its old window
//! until it next holds one.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};

use iceroot_sdk::phrase::Mnemonic;
use iceroot_sdk_bindings::id::build::{Authorization, Draft, Signed};
use iceroot_sdk_bindings::id::chain::IdChainHandle;
use iceroot_sdk_bindings::id::keys::IdKey;
use iceroot_sdk_bindings::id::offer::Offer;
#[cfg(feature = "legacy")]
use iceroot_sdk_bindings::legacy::ProofKey;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::link::Link;

/// The most drafts, signed transactions and links one page holds at once: a page that asks for
/// more has to release some first.
const MOST_HELD: usize = 32;

/// The most new phrases one page holds at once (a new wallet needs one, and a screen that shows
/// decoy words another).
const MOST_PHRASES: usize = 4;

/// What a held draft is: a transaction, a name authorization (signed off chain by a holder for a
/// claimant) or a swap offer (signed off chain by its maker for a taker).
pub(crate) enum Pending {
    Transaction(Box<Draft>),
    Authorization(Box<Authorization>),
    /// A swap offer, signed off chain by its maker for a taker.
    Offer(Box<Offer>),
}

/// A transaction or a name authorization built and shown, waiting for the holder's confirmation:
/// what will be signed, the key that will sign it, and the preview the holder was shown.
pub(crate) struct HeldDraft {
    pub(crate) pending: Pending,
    pub(crate) key: u64,
    pub(crate) chain: IdChainHandle,
    pub(crate) link: u64,
    pub(crate) preview: Value,
}

/// An account that more than one key signs for, or whose signing key is not the one its address
/// came from: the account's address and the held keys that sign, by member. It takes the place of
/// a key's number in a draft, and holds no secret: the keys it names stay held as keys.
pub(crate) struct HeldSigner {
    pub(crate) address: String,
    pub(crate) members: Vec<(u8, u64)>,
    /// The profile the keys were opened for.
    pub(crate) tag: String,
}

/// A new recovery phrase made here, not yet sealed in a keystore: its words are shown once.
pub(crate) struct HeldPhrase {
    pub(crate) mnemonic: Mnemonic,
    pub(crate) shown: bool,
}

/// A transaction signed here and not yet accepted by the node.
pub(crate) struct HeldSigned {
    pub(crate) signed: Signed,
    pub(crate) link: u64,
    /// An earlier send ended without a verdict (or stopped mid-send): the node may have the
    /// transaction.
    pub(crate) unsettled: bool,
    /// Sends currently waiting on `/transaction/submit` for this signed transaction.
    pub(crate) in_flight: usize,
}

/// Removes a registered send switch from [`Handles::sending`] when the send ends or is dropped.
pub(crate) struct SendGuard<'a> {
    state: &'a Iceroot,
    label: &'a str,
    send_id: u64,
}

impl Drop for SendGuard<'_> {
    fn drop(&mut self) {
        self.state.end_send(self.label, self.send_id);
    }
}

/// Tracks an active `/transaction/submit` call for a signed transaction. If dropped before
/// [`SubmitFlight::finish`] (for instance when the future is cancelled or aborted mid-request),
/// the signed transaction is marked unsettled so a later refusal never says `NotSent`.
pub(crate) struct SubmitFlight<'a> {
    state: &'a Iceroot,
    label: &'a str,
    signed: u64,
    armed: bool,
}

impl SubmitFlight<'_> {
    pub(crate) fn finish(mut self) {
        self.armed = false;
    }
}

impl Drop for SubmitFlight<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.state.with(self.label, |handles| {
            if let Some(held) = handles.signed.get_mut(&self.signed) {
                held.in_flight = held.in_flight.saturating_sub(1);
                held.unsettled = true;
            }
        });
    }
}

/// The switch that stops a send that is waiting on the relay. A lock (or a page that goes away) turns
/// it on; a request that has not been written yet, and every retry of one, is then never made.
#[derive(Default)]
pub(crate) struct Cancel {
    stopped: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Cancel {
    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Runs `work` until it ends or the switch is turned on; `None` when it was stopped (the work
    /// is dropped at its next await point, so what it had not yet sent is never sent).
    pub(crate) async fn run<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = std::pin::pin!(work);
        std::future::poll_fn(|cx| {
            if self.stopped.load(Ordering::SeqCst) {
                return Poll::Ready(None);
            }
            *self.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
            // A lock that ran between the two looks at the switch.
            if self.stopped.load(Ordering::SeqCst) {
                return Poll::Ready(None);
            }
            work.as_mut().poll(cx).map(Some)
        })
        .await
    }
}

/// The switches of the sends in flight for one page. Dropping them (a lock, a reload, a closed
/// window) turns each one on.
#[derive(Default)]
pub(crate) struct Sending(HashMap<u64, Arc<Cancel>>);

impl Drop for Sending {
    fn drop(&mut self) {
        for cancel in self.0.values() {
            cancel.stop();
        }
    }
}

/// The page a command was called from: the webview's label and the number of the page it showed
/// when the command started. Values are held only for the page that is still there.
#[derive(Debug, Clone)]
pub(crate) struct Page {
    pub(crate) label: String,
    number: u64,
    /// The lock generation of the webview when the command started: a key, draft or signed
    /// transaction made after a lock that ran meanwhile is dropped, never handed over.
    lock: u64,
}

/// The values one page of a webview holds.
#[derive(Default)]
pub(crate) struct Handles {
    /// The page's number, never used for another page in this process.
    page: u64,
    /// How many times the wallets of this page were locked ([`Iceroot::lock_wallets`]).
    lock: u64,
    /// The label of the window the webview was in when it last asked to hold a value.
    window: Option<String>,
    #[cfg(feature = "legacy")]
    pub(crate) proof_keys: HashMap<u64, ProofKey>,
    pub(crate) id_keys: HashMap<u64, IdKey>,
    /// The accounts made with [`Iceroot::add_signer`], by number: used wherever a key's number is.
    pub(crate) signers: HashMap<u64, HeldSigner>,
    /// The profile each key was opened for ([`crate::link::profile_tag`]); a draft needs the same
    /// tag on its key and on its link.
    pub(crate) key_tags: HashMap<u64, String>,
    pub(crate) phrases: HashMap<u64, HeldPhrase>,
    pub(crate) links: HashMap<u64, Link>,
    pub(crate) drafts: HashMap<u64, HeldDraft>,
    pub(crate) signed: HashMap<u64, HeldSigned>,
    /// The sends that wait on a relay, by the signed transaction they carry.
    sending: Sending,
}

/// The plugin's state: the handles of every webview.
#[derive(Default)]
pub struct Iceroot {
    next: AtomicU64,
    webviews: Mutex<HashMap<String, Handles>>,
    /// Where the application's profiles come from, when it registered a source: the profile of a
    /// command is then named by id, and its relays, indexer and pin are the application's saved
    /// values, never ones the page sends.
    source: Option<Box<dyn crate::ProfileSource>>,
}

/// The (member, key) pairs that sign.
pub(crate) type Signers<'a> = Vec<(u8, &'a IdKey)>;

impl Handles {
    /// What signs for the number `id`: the account's address (none for a key alone, which is its
    /// own address's) and the (member, key) pairs. `KeyReleased` when the key, or a key the signer
    /// names, is gone.
    pub(crate) fn signing(&self, id: u64) -> Result<(Option<&str>, Signers<'_>)> {
        if let Some(signer) = self.signers.get(&id) {
            let keys = signer
                .members
                .iter()
                .map(|(member, key)| {
                    self.id_keys
                        .get(key)
                        .map(|key| (*member, key))
                        .ok_or_else(Error::key_released)
                })
                .collect::<Result<Vec<_>>>()?;
            return Ok((Some(signer.address.as_str()), keys));
        }
        let key = self.id_keys.get(&id).ok_or_else(Error::key_released)?;
        Ok((None, vec![(0, key)]))
    }

    /// Whether this webview still shows `page` and no lock has run since it was captured.
    pub(crate) fn is_current(&self, page: &Page) -> bool {
        self.page == page.number && self.lock == page.lock
    }

    /// Refuses when this page already holds as many signed transactions as it may.
    pub(crate) fn room_for_signed(&self) -> Result<()> {
        if self.signed.len() >= MOST_HELD {
            Err(Error::too_many("signed transactions"))
        } else {
            Ok(())
        }
    }
}

impl Iceroot {
    /// State whose commands resolve a profile id with `source`, when there is one.
    pub fn new(source: Option<Box<dyn crate::ProfileSource>>) -> Iceroot {
        Iceroot {
            source,
            ..Iceroot::default()
        }
    }

    /// The profile a command names. Without a registered source `named` is the profile's JSON;
    /// with one it is a profile id the source resolves (an unknown id is refused), so the page
    /// cannot point the plugin at a relay or a pin of its own.
    pub(crate) fn resolve(
        &self,
        data_dir: Option<&std::path::Path>,
        named: &str,
    ) -> Result<iceroot_sdk::Profile> {
        let json = match &self.source {
            None => named.to_owned(),
            Some(source) => source.profile(data_dir, named).ok_or_else(|| {
                Error::coded("InvalidProfile", "the profile is not one this wallet saved")
            })?,
        };
        Ok(iceroot_sdk_bindings::profile::from_json(&json)?)
    }

    /// The profile described by `named`, for commands that only inspect it: a saved profile id
    /// when a source knows it, or the profile's JSON otherwise. Without a registered source `named`
    /// is always JSON; with one, text that is neither a saved id nor a JSON object is refused with
    /// `InvalidProfile`.
    pub(crate) fn described(
        &self,
        data_dir: Option<&std::path::Path>,
        named: &str,
    ) -> Result<iceroot_sdk::Profile> {
        if let Some(source) = &self.source {
            if let Some(json) = source.profile(data_dir, named) {
                return Ok(iceroot_sdk_bindings::profile::from_json(&json)?);
            }
            if !named.trim_start().starts_with('{') {
                return Err(Error::coded(
                    "InvalidProfile",
                    "the profile is not one this wallet saved",
                ));
            }
        }
        Ok(iceroot_sdk_bindings::profile::from_json(named)?)
    }

    /// A new number for a handle, never used before in this process.
    pub(crate) fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed).saturating_add(1)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Handles>> {
        // A panic while the lock was held leaves the maps consistent: every change is one
        // insertion or removal.
        self.webviews.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` with the handles of the webview `label`.
    pub(crate) fn with<T>(&self, label: &str, f: impl FnOnce(&mut Handles) -> T) -> T {
        let mut webviews = self.lock();
        let handles = webviews.entry(label.to_owned()).or_insert_with(|| Handles {
            page: self.next_id(),
            ..Handles::default()
        });
        f(handles)
    }

    /// The page the webview `label`, in the window `window`, shows now, for a command that holds
    /// a value when it is done. The window is recorded, so that destroying it drops the values.
    pub(crate) fn page(&self, label: &str, window: &str) -> Page {
        let (number, lock) = self.with(label, |handles| {
            if handles.window.as_deref() != Some(window) {
                handles.window = Some(window.to_owned());
            }
            (handles.page, handles.lock)
        });
        Page {
            label: label.to_owned(),
            number,
            lock,
        }
    }

    /// Whether the webview still shows `page` and no lock has run since the command started.
    pub(crate) fn is_current(&self, page: &Page) -> bool {
        self.with(&page.label, |handles| {
            handles.page == page.number && handles.lock == page.lock
        })
    }

    /// Whether the signed transaction `signed` is still held by `page` (no lock has run since the
    /// command started).
    #[cfg(test)]
    pub(crate) fn signed_is_current(&self, page: &Page, signed: u64) -> bool {
        self.with(&page.label, |handles| {
            handles.page == page.number
                && handles.lock == page.lock
                && handles.signed.contains_key(&signed)
        })
    }

    /// Hands `value` to the command's caller only if no lock has run since the command started and
    /// the page is still shown; otherwise it is dropped (and wiped) and the refusal is `KeyReleased`.
    /// A secret answer goes through here as its last step.
    pub(crate) fn deliver<T>(&self, page: &Page, value: T) -> Result<T> {
        if self.is_current(page) {
            Ok(value)
        } else {
            drop(value);
            Err(Error::key_released())
        }
    }

    /// Registers a send of the signed transaction `signed` and returns its unique send id and
    /// switch, only if `page` is current and still holds it. Registering and the check are one
    /// step under the state's lock, so a lock either comes first (nothing is registered) or finds
    /// every send in flight and stops them all.
    pub(crate) fn begin_send(&self, page: &Page, signed: u64) -> Result<(u64, Arc<Cancel>)> {
        let send_id = self.next_id();
        self.with(&page.label, |handles| {
            if handles.page != page.number
                || handles.lock != page.lock
                || !handles.signed.contains_key(&signed)
            {
                return Err(Error::key_released());
            }
            let cancel = Arc::new(Cancel::default());
            handles.sending.0.insert(send_id, cancel.clone());
            Ok((send_id, cancel))
        })
    }

    /// Guard that forgets `send_id` from `handles.sending` when the send returns or is dropped.
    pub(crate) fn send_guard<'a>(&'a self, label: &'a str, send_id: u64) -> SendGuard<'a> {
        SendGuard {
            state: self,
            label,
            send_id,
        }
    }

    /// Marks the start of `/transaction/submit` for `signed` (after `recheck()`). Returns
    /// `KeyReleased` if the signed transaction was already released before submission began.
    pub(crate) fn enter_submit<'a>(
        &'a self,
        label: &'a str,
        signed: u64,
    ) -> Result<SubmitFlight<'a>> {
        self.with(label, |handles| {
            let held = handles
                .signed
                .get_mut(&signed)
                .ok_or_else(Error::key_released)?;
            held.in_flight = held.in_flight.saturating_add(1);
            Ok(SubmitFlight {
                state: self,
                label,
                signed,
                armed: true,
            })
        })
    }

    /// Refusal when a signed transaction was dropped (by a lock, a release, or a concurrent send)
    /// while the relay answered: carries `maybeSent: true`.
    pub(crate) fn released_while_answering() -> Error {
        iceroot_sdk_bindings::BindingError::with_details(
            "KeyReleased",
            "the signed transaction was released while the relay answered: it may have been received, so look at the activity before sending again",
            serde_json::json!({ "maybeSent": true }),
        )
        .into()
    }

    /// What a failed `/transaction/submit` says: a refusal is `NotSent` (and a pre-read `Node` or
    /// `RateLimited` stays as it is) only when no earlier send of the same bytes ended without a
    /// verdict and no other send of them is in flight. If the signed handle disappeared while the
    /// relay answered, returns `KeyReleased` with `maybeSent: true`.
    pub(crate) fn settle_send(&self, label: &str, signed: u64, error: Error) -> Error {
        let unknown = error.details().get("maybeSent") == Some(&Value::Bool(true))
            || error.code() == "BadResponse";
        self.with(label, |handles| {
            let Some(held) = handles.signed.get_mut(&signed) else {
                return Self::released_while_answering();
            };
            held.in_flight = held.in_flight.saturating_sub(1);
            if unknown {
                held.unsettled = true;
                return error;
            }
            // A send still in flight makes only this answer open: it marks the transaction itself
            // when it ends without a verdict.
            if held.unsettled || held.in_flight > 0 {
                let mut details = error.details().as_object().cloned().unwrap_or_default();
                details.insert("maybeSent".to_owned(), Value::Bool(true));
                if error.code() == "NotSent" {
                    return iceroot_sdk_bindings::BindingError::with_details(
                        "BadResponse",
                        "the relay refuses the transaction now, but an earlier send of it got no answer: it may have been received, so look at the activity before sending again",
                        Value::Object(details),
                    )
                    .into();
                }
                return iceroot_sdk_bindings::BindingError::with_details(
                    "NodeUnavailable",
                    "the relay did not take the retry, but an earlier send of the transaction got no answer: it may have been received, so look at the activity before sending again",
                    Value::Object(details),
                )
                .into();
            }
            error
        })
    }

    /// What a failed `recheck()` says before `/transaction/submit`: unchanged when no earlier send
    /// of the same bytes is open or unsettled; when one is, preserves `WrongChain` and `WrongToken`
    /// with `maybeSent: true` (never claiming nothing was sent) and keeps the outcome unknown for
    /// any other failure.
    pub(crate) fn settle_recheck(&self, label: &str, signed: u64, error: Error) -> Error {
        self.with(label, |handles| {
            let Some(held) = handles.signed.get(&signed) else {
                return error;
            };
            if !held.unsettled && held.in_flight == 0 {
                return error;
            }
            let mut details = error.details().as_object().cloned().unwrap_or_default();
            details.insert("maybeSent".to_owned(), Value::Bool(true));
            let details = Value::Object(details);
            match error.code() {
                "WrongChain" => iceroot_sdk_bindings::BindingError::with_details(
                    "WrongChain",
                    "the relay is not on the chain the profile pins: this retry was not sent, but an earlier send of the transaction got no answer, so look at the activity before sending again",
                    details,
                )
                .into(),
                "WrongToken" => iceroot_sdk_bindings::BindingError::with_details(
                    "WrongToken",
                    "the relay does not report ROOT with 18 decimals: this retry was not sent, but an earlier send of the transaction got no answer, so look at the activity before sending again",
                    details,
                )
                .into(),
                "Timeout" | "NodeUnavailable" | "BadResponse" => {
                    iceroot_sdk_bindings::BindingError::with_details(
                        error.code(),
                        error.message().to_owned(),
                        details,
                    )
                    .into()
                }
                _ => iceroot_sdk_bindings::BindingError::with_details(
                    "NodeUnavailable",
                    "the relay did not take the retry, but an earlier send of the transaction got no answer: it may have been received, so look at the activity before sending again",
                    details,
                )
                .into(),
            }
        })
    }

    /// Forgets the switch of a send that ended.
    pub(crate) fn end_send(&self, label: &str, send_id: u64) {
        let removed = self.with(label, |handles| handles.sending.0.remove(&send_id));
        drop(removed);
    }

    /// Runs `insert` with the handles of `page` if the webview still shows it and `room` finds
    /// space for the value, and returns a new number for the value; otherwise the value is dropped
    /// (a key is wiped) and the refusal is the one `room` gave, or `gone` for a page that has
    /// gone. `room` and the insertion are one step under the state's lock, so concurrent commands
    /// cannot pass the same check and then all insert.
    fn hold<T>(
        &self,
        page: &Page,
        value: T,
        room: impl FnOnce(&Handles) -> Result<()>,
        insert: impl FnOnce(&mut Handles, u64, T),
        gone: impl FnOnce() -> Error,
    ) -> Result<u64> {
        let id = self.next_id();
        let refused = self.with(&page.label, |handles| {
            if let Err(error) = room(handles) {
                return Some((value, error));
            }
            // A lock that ran since the command started leaves no key, draft or signed
            // transaction behind: the value of a command that started before it is dropped.
            if handles.page == page.number && handles.lock == page.lock {
                insert(handles, id, value);
                None
            } else {
                Some((value, gone()))
            }
        });
        match refused {
            None => Ok(id),
            Some((value, error)) => {
                drop(value);
                Err(error)
            }
        }
    }

    /// Locks the wallets of the webview `label`: every key, draft and signed transaction it holds is
    /// dropped (the keys are wiped) before this returns, and the lock generation moves on, so what
    /// a command that is still working makes afterwards is dropped too. Links stay: they hold no
    /// secret. Returns the new generation.
    pub(crate) fn lock_wallets(&self, label: &str) -> u64 {
        let (keys, drafts, signed, sending, lock) = self.with(label, |handles| {
            handles.lock = handles.lock.saturating_add(1);
            drop(std::mem::take(&mut handles.phrases));
            drop(std::mem::take(&mut handles.signers));
            (
                std::mem::take(&mut handles.id_keys),
                std::mem::take(&mut handles.drafts),
                std::mem::take(&mut handles.signed),
                std::mem::take(&mut handles.sending),
                handles.lock,
            )
        });
        // Dropping the switches stops every send that waits on a relay.
        drop((keys, drafts, signed, sending));
        lock
    }

    /// Locks the wallets of every webview, as [`Iceroot::lock_wallets`] does for one: for a caller
    /// that is not a webview (the platform's own lifecycle code). Everything is wiped before this
    /// returns. Returns how many webviews were locked.
    pub(crate) fn lock_all(&self) -> usize {
        let taken: Vec<_> = {
            let mut webviews = self.lock();
            webviews
                .values_mut()
                .map(|handles| {
                    handles.lock = handles.lock.saturating_add(1);
                    drop(std::mem::take(&mut handles.signers));
                    (
                        std::mem::take(&mut handles.phrases),
                        std::mem::take(&mut handles.id_keys),
                        std::mem::take(&mut handles.drafts),
                        std::mem::take(&mut handles.signed),
                        std::mem::take(&mut handles.sending),
                    )
                })
                .collect()
        };
        let count = taken.len();
        // Dropped outside the map's lock; the keys are wiped as they drop.
        drop(taken);
        count
    }

    /// Drops everything the webview `label` holds; its keys are wiped.
    pub(crate) fn clear(&self, label: &str) {
        let removed = self.lock().remove(label);
        drop(removed);
    }

    /// Drops everything the webviews of the destroyed window `window` hold: the webview with the
    /// window's label and every webview recorded in it. Their keys are wiped.
    pub(crate) fn clear_window(&self, window: &str) {
        let mut webviews = self.lock();
        let gone: Vec<String> = webviews
            .iter()
            .filter(|(label, handles)| {
                label.as_str() == window || handles.window.as_deref() == Some(window)
            })
            .map(|(label, _)| label.clone())
            .collect();
        let removed: Vec<Handles> = gone
            .iter()
            .filter_map(|label| webviews.remove(label))
            .collect();
        drop(webviews);
        drop(removed);
    }

    /// Holds an ID chain key for `page` and returns its number; a page that has gone gets
    /// `KeyReleased`, and the key is wiped.
    #[cfg(test)]
    pub(crate) fn add_id_key(&self, page: &Page, key: IdKey) -> Result<u64> {
        self.add_id_key_for(page, key, String::new())
    }

    /// As [`Iceroot::add_id_key`], for the profile named by `tag`: the key can then be used only
    /// with a link opened for that same profile.
    pub(crate) fn add_id_key_for(&self, page: &Page, key: IdKey, tag: String) -> Result<u64> {
        self.hold(
            page,
            (key, tag),
            |_| Ok(()),
            |handles, id, (key, tag)| {
                handles.key_tags.insert(id, tag);
                drop(handles.id_keys.insert(id, key));
            },
            Error::key_released,
        )
    }

    /// The profile tag the key `id` was opened for; `KeyReleased` when the key is gone.
    pub(crate) fn key_tag(&self, label: &str, id: u64) -> Result<String> {
        self.with(label, |handles| {
            if let Some(signer) = handles.signers.get(&id) {
                return Ok(signer.tag.clone());
            }
            match handles.id_keys.contains_key(&id) {
                true => Ok(handles.key_tags.get(&id).cloned().unwrap_or_default()),
                false => Err(Error::key_released()),
            }
        })
    }

    /// Holds the signer of an account for `page` and returns its number. The keys it names must
    /// be held by the page and opened for the signer's profile; a signer is dropped with any of
    /// them.
    pub(crate) fn add_signer(&self, page: &Page, signer: HeldSigner) -> Result<u64> {
        let named: Vec<u64> = signer.members.iter().map(|(_, key)| *key).collect();
        self.hold(
            page,
            signer,
            |handles| {
                if handles.signers.len() >= MOST_HELD {
                    return Err(Error::too_many("account signers"));
                }
                // A key released since the signer was planned is not one it can name.
                match named.iter().all(|key| handles.id_keys.contains_key(key)) {
                    true => Ok(()),
                    false => Err(Error::key_released()),
                }
            },
            |handles, id, signer| drop(handles.signers.insert(id, signer)),
            Error::key_released,
        )
    }

    /// Runs `f` with what signs for the number `id` of the webview `label` (see
    /// [`Handles::signing`]).
    pub(crate) fn with_signing<T>(
        &self,
        label: &str,
        id: u64,
        f: impl FnOnce(Option<&str>, &[(u8, &IdKey)]) -> Result<T>,
    ) -> Result<T> {
        self.with(label, |handles| {
            let (address, keys) = handles.signing(id)?;
            f(address, &keys)
        })
    }

    /// Runs `f` with the ID chain key `id` of the webview `label`; `KeyReleased` when it has none.
    pub(crate) fn with_id_key<T>(
        &self,
        label: &str,
        id: u64,
        f: impl FnOnce(&IdKey) -> Result<T>,
    ) -> Result<T> {
        self.with(label, |handles| match handles.id_keys.get(&id) {
            Some(key) => f(key),
            None => Err(Error::key_released()),
        })
    }

    /// Drops the ID chain key `id` of the webview `label`, which wipes it, and with it every
    /// signer that names it and every draft made for it or for such a signer: a draft cannot
    /// outlive the keys that will sign it. A signer's number drops the signer only.
    pub(crate) fn release_id_key(&self, label: &str, id: u64) {
        let removed = self.with(label, |handles| {
            let key = handles.id_keys.remove(&id);
            handles.key_tags.remove(&id);
            handles.signers.remove(&id);
            let gone: Vec<u64> = handles
                .signers
                .iter()
                .filter(|(_, signer)| signer.members.iter().any(|(_, key)| *key == id))
                .map(|(number, _)| *number)
                .collect();
            for number in &gone {
                handles.signers.remove(number);
            }
            handles
                .drafts
                .retain(|_, held| held.key != id && !gone.contains(&held.key));
            key
        });
        drop(removed);
    }

    /// Holds a new phrase for `page`.
    pub(crate) fn add_phrase(&self, page: &Page, mnemonic: Mnemonic) -> Result<u64> {
        self.hold(
            page,
            HeldPhrase {
                mnemonic,
                shown: false,
            },
            |handles| {
                if handles.phrases.len() >= MOST_PHRASES {
                    Err(Error::too_many("new phrases"))
                } else {
                    Ok(())
                }
            },
            |handles, id, phrase| drop(handles.phrases.insert(id, phrase)),
            Error::key_released,
        )
    }

    /// The words of the held phrase `id`, once.
    pub(crate) fn show_phrase(&self, label: &str, id: u64) -> Result<crate::codec::SecretText> {
        self.with(label, |handles| {
            let held = handles
                .phrases
                .get_mut(&id)
                .ok_or_else(Error::key_released)?;
            if held.shown {
                return Err(Error::coded(
                    "AlreadyShown",
                    "the words of this phrase were shown once, and are not shown again",
                ));
            }
            held.shown = true;
            Ok(crate::codec::SecretText(zeroize::Zeroizing::new(
                held.mnemonic.phrase().to_owned(),
            )))
        })
    }

    /// A copy of the held phrase `id` (wiped when dropped).
    pub(crate) fn copy_phrase(&self, label: &str, id: u64) -> Result<Mnemonic> {
        self.with(label, |handles| {
            let held = handles.phrases.get(&id).ok_or_else(Error::key_released)?;
            Ok(Mnemonic::from_entropy(held.mnemonic.entropy())?)
        })
    }

    /// Drops the held phrase `id`, which wipes it.
    pub(crate) fn drop_phrase(&self, label: &str, id: u64) {
        let removed = self.with(label, |handles| handles.phrases.remove(&id));
        drop(removed);
    }

    /// Holds a node link for `page`.
    pub(crate) fn add_link(&self, page: &Page, link: Link) -> Result<u64> {
        self.hold(
            page,
            link,
            |handles| {
                if handles.links.len() >= MOST_HELD {
                    Err(Error::too_many("links"))
                } else {
                    Ok(())
                }
            },
            |handles, id, link| drop(handles.links.insert(id, link)),
            Error::key_released,
        )
    }

    /// A copy of the link `id` of the webview `label`; `KeyReleased` when it has none.
    pub(crate) fn link(&self, label: &str, id: u64) -> Result<Link> {
        self.with(label, |handles| {
            handles
                .links
                .get(&id)
                .cloned()
                .ok_or_else(Error::key_released)
        })
    }

    /// Drops the link `id` of the webview `label`, and the drafts and signed transactions that
    /// belong to it.
    pub(crate) fn release_link(&self, label: &str, id: u64) {
        let removed = self.with(label, |handles| {
            handles.drafts.retain(|_, held| held.link != id);
            handles.signed.retain(|_, held| held.link != id);
            handles.links.remove(&id)
        });
        drop(removed);
    }

    /// Holds a draft for `page`.
    pub(crate) fn add_draft(&self, page: &Page, draft: HeldDraft) -> Result<u64> {
        self.hold(
            page,
            draft,
            |handles| {
                if handles.drafts.len() >= MOST_HELD {
                    Err(Error::too_many("drafts"))
                } else {
                    Ok(())
                }
            },
            |handles, id, draft| drop(handles.drafts.insert(id, draft)),
            Error::key_released,
        )
    }

    /// Drops the draft `id` of the webview `label`.
    pub(crate) fn release_draft(&self, label: &str, id: u64) {
        let removed = self.with(label, |handles| handles.drafts.remove(&id));
        drop(removed);
    }

    /// Drops the signed transaction `id` of the webview `label`.
    pub(crate) fn release_signed(&self, label: &str, id: u64) {
        let removed = self.with(label, |handles| handles.signed.remove(&id));
        drop(removed);
    }

    #[cfg(feature = "legacy")]
    /// Holds a Solar key for `page` and returns its number; a page that has gone gets
    /// `KeyReleased`, and the key is wiped.
    pub(crate) fn add_proof_key(&self, page: &Page, key: ProofKey) -> Result<u64> {
        self.hold(
            page,
            key,
            |_| Ok(()),
            |handles, id, key| drop(handles.proof_keys.insert(id, key)),
            Error::key_released,
        )
    }

    #[cfg(feature = "legacy")]
    /// Runs `f` with the Solar key `id` of the webview `label`; `KeyReleased` when it has none.
    pub(crate) fn with_proof_key<T>(
        &self,
        label: &str,
        id: u64,
        f: impl FnOnce(&ProofKey) -> Result<T>,
    ) -> Result<T> {
        self.with(label, |handles| match handles.proof_keys.get(&id) {
            Some(key) => f(key),
            None => Err(Error::key_released()),
        })
    }

    #[cfg(feature = "legacy")]
    /// Drops the Solar key `id` of the webview `label`, which wipes it.
    pub(crate) fn release_proof_key(&self, label: &str, id: u64) {
        let removed = self.with(label, |handles| handles.proof_keys.remove(&id));
        drop(removed);
    }
}

impl std::fmt::Debug for Iceroot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never shows key material: only how many values each webview holds.
        let webviews = self.lock();
        let mut out = f.debug_map();
        for (label, handles) in webviews.iter() {
            #[cfg(feature = "legacy")]
            let proofs = handles.proof_keys.len();
            #[cfg(not(feature = "legacy"))]
            let proofs = 0;
            out.entry(
                label,
                &(
                    proofs,
                    handles.id_keys.len(),
                    handles.links.len(),
                    handles.drafts.len(),
                    handles.signed.len(),
                ),
            );
        }
        out.finish()
    }
}

#[cfg(all(test, feature = "legacy"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn key(text: &str) -> ProofKey {
        ProofKey::from_passphrase(&mut text.as_bytes().to_vec()).unwrap()
    }

    #[test]
    fn keys_belong_to_their_webview_and_go_with_its_page() {
        let state = Iceroot::default();
        let id = state
            .add_proof_key(&state.page("main", "main"), key("probe passphrase"))
            .unwrap();
        let address = state
            .with_proof_key("main", id, |key| Ok(key.address()?))
            .unwrap();
        assert!(address.starts_with('S'));
        // Another webview cannot use it.
        let error = state.with_proof_key("other", id, |_| Ok(())).unwrap_err();
        assert_eq!(error.code(), "KeyReleased");
        // A new page drops it.
        state.clear("main");
        let error = state.with_proof_key("main", id, |_| Ok(())).unwrap_err();
        assert_eq!(error.code(), "KeyReleased");

        let second = state
            .add_proof_key(&state.page("main", "main"), key("x"))
            .unwrap();
        assert_ne!(second, id);
        state.release_proof_key("main", second);
        assert!(state.with_proof_key("main", second, |_| Ok(())).is_err());
        assert!(format!("{state:?}").contains("main"));
    }

    #[test]
    fn a_command_whose_page_went_away_holds_nothing() {
        let state = Iceroot::default();
        // A command starts on a page, which loads another page before the key is derived.
        let page = state.page("main", "main");
        state.clear("main");
        assert_eq!(
            state.add_proof_key(&page, key("late")).unwrap_err().code(),
            "KeyReleased"
        );
        // Nothing was held: the webview shows zero of every kind.
        assert!(format!("{state:?}").contains("(0, 0, 0, 0, 0)"));
        // The new page holds what it asks for.
        let fresh = state.page("main", "main");
        let id = state.add_proof_key(&fresh, key("fresh")).unwrap();
        assert!(state.with_proof_key("main", id, |_| Ok(())).is_ok());
        // A window with the same label later is another page too.
        state.clear("main");
        assert!(state.with_proof_key("main", id, |_| Ok(())).is_err());
        assert_ne!(state.page("main", "main").number, fresh.number);
    }

    #[test]
    fn concurrent_commands_never_hold_more_than_the_cap_of_phrases() {
        let state = Iceroot::default();
        let page = state.page("main", "main");
        let held = std::thread::scope(|scope| {
            let attempts: Vec<_> = (0..16)
                .map(|_| {
                    scope.spawn(|| {
                        let mnemonic = Mnemonic::from_entropy(&[7u8; 32]).unwrap();
                        state.add_phrase(&page, mnemonic)
                    })
                })
                .collect();
            attempts
                .into_iter()
                .map(|attempt| attempt.join().unwrap())
                .collect::<Vec<_>>()
        });
        let accepted = held.iter().filter(|result| result.is_ok()).count();
        assert_eq!(accepted, MOST_PHRASES);
        for refused in held.iter().filter_map(|result| result.as_ref().err()) {
            assert_eq!(refused.code(), "InvalidArgument");
        }
        assert_eq!(
            state.with("main", |handles| handles.phrases.len()),
            MOST_PHRASES
        );
        // A page that has gone gets KeyReleased.
        state.clear("main");
        assert_eq!(
            state
                .add_phrase(&page, Mnemonic::from_entropy(&[7u8; 32]).unwrap())
                .unwrap_err()
                .code(),
            "KeyReleased"
        );
    }

    #[test]
    fn a_command_that_began_before_a_lock_is_no_longer_current_after_it() {
        let state = Iceroot::default();
        let before = state.page("main", "main");
        assert!(state.is_current(&before));
        state.lock_wallets("main");
        assert!(!state.is_current(&before));
        assert!(state.is_current(&state.page("main", "main")));
        // A new page of the webview ends the old one too.
        let page = state.page("main", "main");
        state.clear("main");
        assert!(!state.is_current(&page));
        // A signed transaction that is not held is never current.
        assert!(!state.signed_is_current(&state.page("main", "main"), 99));
    }

    #[test]
    fn a_destroyed_window_drops_the_values_of_every_webview_in_it() {
        let state = Iceroot::default();
        // A window "main" with its own webview and a child webview "panel", and another window.
        let own = state
            .add_proof_key(&state.page("main", "main"), key("a"))
            .unwrap();
        let child = state
            .add_proof_key(&state.page("panel", "main"), key("b"))
            .unwrap();
        let other = state
            .add_proof_key(&state.page("side", "side"), key("c"))
            .unwrap();
        state.clear_window("main");
        assert!(state.with_proof_key("main", own, |_| Ok(())).is_err());
        assert!(state.with_proof_key("panel", child, |_| Ok(())).is_err());
        assert!(state.with_proof_key("side", other, |_| Ok(())).is_ok());
        // A command that started before the window went away holds nothing.
        let page = state.page("panel", "main");
        state.clear_window("main");
        assert_eq!(
            state.add_proof_key(&page, key("d")).unwrap_err().code(),
            "KeyReleased"
        );
        // A webview moved to another window is dropped with that window.
        let moved = state
            .add_proof_key(&state.page("panel", "main"), key("e"))
            .unwrap();
        let later = state
            .add_proof_key(&state.page("panel", "side"), key("f"))
            .unwrap();
        state.clear_window("main");
        assert!(state.with_proof_key("panel", moved, |_| Ok(())).is_ok());
        state.clear_window("side");
        assert!(state.with_proof_key("panel", later, |_| Ok(())).is_err());
        assert!(state.with_proof_key("side", other, |_| Ok(())).is_err());
    }
}

#[cfg(test)]
mod id_tests {
    use super::*;

    fn key(label: &str) -> IdKey {
        let mut seed = [7u8; 32];
        seed[0] = label.bytes().next().unwrap_or(0);
        IdKey::from_seed(&mut seed).unwrap()
    }

    fn open(state: &Iceroot, label: &str, window: &str, who: &str) -> u64 {
        state
            .add_id_key(&state.page(label, window), key(who))
            .unwrap()
    }

    #[test]
    fn id_keys_belong_to_their_webview_and_go_with_its_page() {
        let state = Iceroot::default();
        let id = open(&state, "main", "main", "a");
        assert!(
            state
                .with_id_key("main", id, |key| Ok(key.public_key()?))
                .is_ok()
        );
        // Another webview cannot use it.
        let refused = state.with_id_key("other", id, |_| Ok(())).unwrap_err();
        assert_eq!(refused.code(), "KeyReleased");
        // A new page of the same webview drops it.
        state.clear("main");
        assert!(state.with_id_key("main", id, |_| Ok(())).is_err());
        // A released key is gone, and its number is not reused.
        let second = open(&state, "main", "main", "b");
        assert_ne!(second, id);
        state.release_id_key("main", second);
        assert!(state.with_id_key("main", second, |_| Ok(())).is_err());
    }

    #[test]
    fn a_command_whose_page_went_away_holds_no_key() {
        let state = Iceroot::default();
        let page = state.page("main", "main");
        state.clear("main");
        assert_eq!(
            state.add_id_key(&page, key("late")).unwrap_err().code(),
            "KeyReleased"
        );
        let fresh = state.page("main", "main");
        let id = state.add_id_key(&fresh, key("fresh")).unwrap();
        assert!(state.with_id_key("main", id, |_| Ok(())).is_ok());
    }

    #[test]
    fn a_lock_drops_every_key_and_a_key_still_deriving_is_dropped_too() {
        let state = Iceroot::default();
        let id = open(&state, "main", "main", "a");
        let other = open(&state, "side", "side", "b");
        // A derivation that started before the lock finishes after it.
        let before = state.page("main", "main");
        assert_eq!(state.lock_wallets("main"), 1);
        assert_eq!(
            state
                .with_id_key("main", id, |_| Ok(()))
                .unwrap_err()
                .code(),
            "KeyReleased"
        );
        assert_eq!(
            state.add_id_key(&before, key("late")).unwrap_err().code(),
            "KeyReleased"
        );
        // Another webview is not locked, and the same webview holds again from a new command.
        assert!(state.with_id_key("side", other, |_| Ok(())).is_ok());
        let again = state
            .add_id_key(&state.page("main", "main"), key("c"))
            .unwrap();
        assert!(state.with_id_key("main", again, |_| Ok(())).is_ok());
    }

    #[test]
    fn a_destroyed_window_drops_the_keys_of_every_webview_in_it() {
        let state = Iceroot::default();
        let own = open(&state, "main", "main", "a");
        let child = open(&state, "panel", "main", "b");
        let other = open(&state, "side", "side", "c");
        state.clear_window("main");
        assert!(state.with_id_key("main", own, |_| Ok(())).is_err());
        assert!(state.with_id_key("panel", child, |_| Ok(())).is_err());
        assert!(state.with_id_key("side", other, |_| Ok(())).is_ok());
    }

    #[test]
    fn the_debug_output_counts_values_and_shows_no_key() {
        let state = Iceroot::default();
        let id = open(&state, "main", "main", "a");
        let shown = format!("{state:?}");
        assert!(shown.contains("main") && shown.contains('1'));
        let public = state
            .with_id_key("main", id, |key| Ok(key.identity()?))
            .unwrap();
        assert!(!shown.contains(&public));
    }
}
