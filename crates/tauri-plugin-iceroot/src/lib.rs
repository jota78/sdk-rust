//! The IceRoot SDK as a Tauri 2 plugin, for the desktop and mobile wallets.
//!
//! The plugin is the native implementation of the SDK's TypeScript interface: the application's
//! webview imports `@iceroot-network/sdk/tauri` instead of `@iceroot-network/sdk`, and the same
//! calls run here, in Rust, instead of in WebAssembly inside the webview. It carries the parts of
//! the SDK that need no node: the recovery phrase, the keystore, the vote library and the
//! ownership proofs of Solar addresses.
//!
//! - **Keys stay in Rust.** The Solar keys of ownership proofs are held by the plugin; the webview
//!   holds opaque numbers and receives public keys, addresses and signatures only. Keys are held
//!   for the webview that opened them, and wiped when it releases them, when it loads another page
//!   and when its window closes (the window it was in when it last opened a key).
//! - **One implementation.** Arguments are read and answers written by `iceroot-sdk-bindings`,
//!   the code the WebAssembly module uses, and every vote selection, keystore and proof comes from
//!   the SDK's crates.
//!
//! # Use
//!
//! ```no_run
//! fn register<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
//!     // In the application: tauri::Builder::default().plugin(tauri_plugin_iceroot::init())
//!     builder.plugin(tauri_plugin_iceroot::init())
//! }
//! ```
//!
//! The application's capability grants the plugin's commands with the permission
//! `iceroot:default`:
//!
//! ```json
//! {
//!   "identifier": "main",
//!   "windows": ["main"],
//!   "permissions": ["iceroot:default"]
//! }
//! ```

use tauri::plugin::{Builder, TauriPlugin};
use tauri::webview::PageLoadEvent;
use tauri::{Manager, RunEvent, Runtime, WindowEvent};

mod codec;
mod commands;
mod error;
mod id;
#[cfg(test)]
mod id_commands_tests;
mod link;
#[cfg(feature = "test-seams")]
mod seams;
mod state;
mod wallet;

/// Where an application keeps the profiles its wallets are saved under. Registered with
/// [`init_with_source`], it makes every command that takes a profile take a profile id instead:
/// the relay, the indexer and the chain pin are what the application saved, never what the page
/// says. `data_dir` is the application's data directory.
pub trait ProfileSource: Send + Sync + 'static {
    /// The profile (JSON) saved under `id`, or none. `profile_capabilities`, which only reads a
    /// profile, also takes one the page writes out, and then asks for none here.
    fn profile(&self, data_dir: Option<&std::path::Path>, id: &str) -> Option<String>;
}

pub use crate::codec::Secret;
pub use crate::error::{Error, Result};
pub use crate::state::Iceroot;

/// Locks every wallet of the application from native code: each key, draft, signed transaction and
/// held phrase of every webview is wiped before this returns, and the lock generation of each
/// moves on, so a send or a reveal still working is refused after it. It is the same lock the
/// `wallet_lock` command runs, for the platform's own lifecycle code (a phone going to the
/// background) that cannot count on the webview to run script. A call before the plugin is set up
/// does nothing. It is not a command: no page can call it.
pub fn lock_all<R: Runtime, M: Manager<R>>(app: &M) {
    if let Some(state) = app.try_state::<Iceroot>() {
        state.lock_all();
    }
}

/// The plugin's commands, with the legacy proofs' under the feature `legacy` and the test
/// seams' in the test build.
macro_rules! handler {
    ($($seam:path),* $(,)?) => {
        tauri::generate_handler![
            commands::version,
            commands::profile_capabilities,
            commands::phrase_generate,
            commands::phrase_check,
            commands::vote_call,
            commands::keystore_encrypt,
            commands::keystore_decrypt,
            commands::keystore_inspect,
            commands::keystore_change_password,
            commands::keystore_reencrypt,
            commands::keystore_armor,
            commands::keystore_dearmor,
            commands::keystore_check_params,
            commands::keystore_is_weaker,
            #[cfg(feature = "legacy")]
            commands::ownership_call,
            #[cfg(feature = "legacy")]
            commands::proof_key_from_passphrase,
            #[cfg(feature = "legacy")]
            commands::proof_key_sign,
            #[cfg(feature = "legacy")]
            commands::proof_key_release,
            commands::id_key_from_phrase,
            commands::id_key_unlock,
            commands::id_key_info,
            commands::id_key_release,
            commands::id_account_signer,
            commands::wallet_lock,
            commands::wallet_phrase_new,
            commands::wallet_phrase_words,
            commands::wallet_phrase_discard,
            commands::wallet_seal_new,
            commands::wallet_seal_typed,
            commands::wallet_unlock,
            commands::wallet_reveal,
            commands::wallet_export,
            commands::wallet_restore,
            commands::id_link_open,
            commands::id_link_close,
            commands::id_pending_nonce,
            commands::id_draft_transfer,
            commands::id_draft_asset_transfer,
            commands::id_draft_asset_create,
            commands::id_draft_asset_metadata_update,
            commands::id_draft_authority_propose,
            commands::id_draft_authority_accept,
            commands::id_draft_authority_cancel,
            commands::id_draft_authority_renounce,
            commands::id_draft_burn_asset,
            commands::id_draft_asset_exit,
            commands::id_draft_time_lock_transfer,
            commands::id_draft_time_lock_claim,
            commands::id_draft_htlc_lock,
            commands::id_draft_htlc_claim,
            commands::id_draft_htlc_refund,
            commands::id_draft_swap,
            commands::id_draft_second_key_register,
            commands::id_draft_key_rotate,
            commands::id_draft_multisig_register,
            commands::id_draft_offer,
            commands::id_offer_sign,
            commands::id_offer_read,
            commands::id_check_time_lock_minimum,
            commands::id_check_htlc_expiry,
            commands::id_check_offer_expiry,
            commands::id_check_burn_minimum,
            commands::id_htlc_secret_new,
            commands::id_htlc_hash_lock,
            commands::id_draft_burn,
            commands::id_draft_vote,
            commands::id_draft_name_register,
            commands::id_draft_name_claim,
            commands::id_draft_name_authorization,
            commands::id_name_authorization_sign,
            commands::id_draft_sign,
            commands::id_draft_release,
            commands::id_signed_submit,
            commands::id_signed_release,
            commands::id_amount_parse,
            commands::id_amount_format,
            #[cfg(desktop)]
            commands::id_draft_validator_resign,
            #[cfg(desktop)]
            commands::id_draft_share_declare,
            #[cfg(desktop)]
            commands::id_draft_validator_register,
            #[cfg(desktop)]
            commands::id_draft_validator_update,
            $($seam,)*
        ]
    };
}

/// The plugin, named `iceroot`: register it with `tauri::Builder::plugin`. Commands that take a
/// profile take its JSON.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    plugin(None)
}

/// The plugin with a [`ProfileSource`]: commands that take a profile take a profile id the source
/// resolves.
pub fn init_with_source<R: Runtime>(source: impl ProfileSource) -> TauriPlugin<R> {
    plugin(Some(Box::new(source)))
}

fn plugin<R: Runtime>(source: Option<Box<dyn ProfileSource>>) -> TauriPlugin<R> {
    let builder = Builder::new("iceroot");
    #[cfg(not(feature = "test-seams"))]
    let builder = builder.invoke_handler(handler!());
    #[cfg(feature = "test-seams")]
    let builder = builder.invoke_handler(handler!(
        seams::seam_sha256,
        seams::seam_proof_key_sign_with_aux,
        seams::seam_vote_library,
        seams::seam_vote_snapshot_from_relay,
        seams::seam_keystore_constants,
        seams::seam_keystore_encrypt_with_salt_and_nonce,
        seams::seam_keystore_decrypt_with_bounds,
        seams::seam_keystore_check_params_with_bounds,
    ));
    builder
        .setup(move |app, _api| {
            app.manage(Iceroot::new(source));
            Ok(())
        })
        // A page that starts loading in a webview drops everything the previous page held there.
        .on_page_load(|webview, payload| {
            if payload.event() == PageLoadEvent::Started
                && let Some(state) = webview.try_state::<Iceroot>()
            {
                state.clear(webview.label());
            }
        })
        // A destroyed window drops everything its webviews held: the webview with its label and
        // any other webview recorded in it (a multi-webview window).
        .on_event(|app, event| {
            if let RunEvent::WindowEvent {
                label,
                event: WindowEvent::Destroyed,
                ..
            } = event
                && let Some(state) = app.try_state::<Iceroot>()
            {
                state.clear_window(label);
            }
        })
        .build()
}

#[cfg(test)]
mod tests {
    /// The default permission set lets a page seal a phrase in a keystore, never read the
    /// recovery phrase out of one: an application that shows the phrase grants `keystore_decrypt`
    /// itself.
    #[test]
    fn the_default_permission_set_never_hands_the_page_a_phrase_from_a_keystore() {
        let default = include_str!("../permissions/default.toml");
        assert!(default.contains("\"allow-keystore-encrypt\""));
        assert!(!default.contains("\"allow-keystore-decrypt\""));
        let reference = include_str!("../permissions/autogenerated/reference.md");
        assert!(reference.contains("`iceroot:allow-keystore-decrypt`"));
    }
}
