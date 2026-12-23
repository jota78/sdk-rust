# tauri-plugin-iceroot

The IceRoot SDK as a Tauri 2 plugin, for desktop and mobile applications (tested on Linux and built for Android so far; see [Platforms](#platforms)). It is the native implementation of the SDK's TypeScript interface: the application's page imports `@iceroot-network/sdk/tauri` from [sdk-typescript](https://github.com/iceroot-network/sdk-typescript) instead of `@iceroot-network/sdk`, and the same calls run here, in Rust, instead of in WebAssembly inside the webview.

- **Keys stay in Rust.** The Solar keys of ownership proofs are held by the plugin. The page holds opaque numbers and receives public keys, addresses and signatures only. A key is held for the webview that opened it, reachable from that webview only, and wiped when the page releases it, when the webview loads another page and when its window closes (for a webview closed on its own or moved to another window, see [What the plugin does not protect](#what-the-plugin-does-not-protect)).
- **The keystore runs natively.** Argon2id with the desktop or mobile preset (256 or 128 MiB) runs on a blocking thread, off the webview. The recovery phrase is generated and checked here, and `keystore_encrypt` seals it without the page keeping a copy.
- **The vote library and the ownership proofs.** The vote selection library runs natively, as does the legacy proof package, which makes and checks the ownership proofs of Solar addresses.
- **Post-quantum accounts (ID chain).** `id_*` commands make an ML-DSA-65 key from a recovery phrase or open one from a keystore (version 1) into a handle, and give back only the handle, the address and the public key. A link (`id_link_open`) is held to a profile's relay and chain pin; `id_pending_nonce` reads an account's next nonce (pool counted); `id_draft_transfer`, `id_draft_asset_transfer` (another asset than ROOT, named in the preview, only when the milestone has the asset release on), `id_draft_burn`, `id_draft_vote`, `id_draft_name_register`, `id_draft_name_claim` and the operations of the asset group (`id_draft_asset_create`, `id_draft_asset_metadata_update`, `id_draft_authority_propose`, `-accept`, `-cancel`, `-renounce`, `id_draft_burn_asset`, `id_draft_asset_exit` (the memo is the destination and is required), `id_draft_time_lock_transfer`, `id_draft_time_lock_claim`, `id_draft_htlc_lock`, `-claim`, `-refund`, `id_draft_swap`; each only when the milestone has its switch on; an asset creation answers `createdAsset` and a lock `escrowIds`) build a transaction at the fee floor and preview it from the unsigned bytes (`Draft.preview`), names judged by the name lists of the milestone the relay's configuration states; `id_draft_sign` signs only that draft, keeps it held when the table of signed transactions is full, and refuses when the signed bytes read back differently; a holder gives its name to a new account with `id_draft_name_authorization` (previewed, bound to the holder's confirmed nonce read from the relay) and `id_name_authorization_sign`, whose answer the claimant's `id_draft_name_claim` takes (the holder's nonce and the next height are read from the relay, so a stale or expired authorization builds nothing); a swap maker prepares an offer with `id_draft_offer` (its `makerNonce` is the maker's confirmed nonce, not the next one, and is read from the relay when the terms leave it out) and signs it with `id_offer_sign` (the offer file the taker passes to `id_draft_swap`; `id_offer_read` shows it); `id_check_time_lock_minimum`, `id_check_htlc_expiry`, `id_check_offer_expiry` and `id_check_burn_minimum` ask, before anything is built, what the node would refuse at submit (an entry below the asset's minimum, a hash lock that expires too soon, an expired offer, a burn of ROOT below `burn.minimumAmount`; `id_draft_burn` refuses such a burn itself; they read the network's rules and the next height from the relay and answer `BuildRefused` when the check fails); `id_htlc_secret_new` and `id_htlc_hash_lock` make a hash lock's secret and its lock; the key operations `id_draft_second_key_register`, `id_draft_key_rotate` (the new key is another held key; its proof of possession is made here) and `id_draft_multisig_register` (a threshold and the members' public keys; the preview names the keys by their key ids; after a key operation is confirmed, `id_account_signer` (the link, the decoded `accountDetails` the page read, and the numbers of the held keys) makes the signer of the account from its record: its `key` is used in place of a key's number in every draft, offer and authorization, the sender is the account's own address (not the address of the key that signs after a rotation), the fee is worked out for the witness entries the account needs and `id_draft_sign` makes all of them, in their members: the account key, the second key, a threshold of a multisig account's members; `BuildRefused` with the problem `missing-signers` when the keys held are not the ones the record names; `id_key_release` on the signer drops the signer only, and releasing a key it names drops the signer and its drafts); `id_signed_submit` sends it to that relay (and succeeds with `broadcast: false`, spending the signed handle, when the relay answers `already_in_pool` or `already_confirmed` naming this transaction; an answer that omits its id or names another is `BadResponse`, never `NotSent`); `id_amount_parse` and `id_amount_format` read and write ROOT amounts with the SDK's own parser. No phrase, password, seed, signature or signing payload crosses to the page. The ownership proofs of Solar addresses are the feature `legacy`, off by default.
- **One implementation.** Arguments are read and answered by [`iceroot-sdk-bindings`](../iceroot-sdk-bindings/README.md), the code the WebAssembly module uses, and every vote selection, keystore and proof comes from the SDK's crates. The IceRoot chain's own formats (ML-DSA-65 keys, addresses, transactions and the node API) are in the WebAssembly module's ID entry; here the `id_*` commands above use them.

The crate forbids unsafe code. It is a workspace of its own, with its own `Cargo.lock`, because it builds against Tauri and the platform's webview libraries (WebKitGTK on Linux), which the SDK's other crates never need.

## Using it

In the application's `src-tauri/Cargo.toml`, at a release tag of this repository:

```toml
[dependencies]
tauri-plugin-iceroot = { git = "https://github.com/iceroot-network/sdk-rust", tag = "v0.1.0" }
```

Register the plugin:

```rust
// src-tauri/src/lib.rs
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_iceroot::init())
        .run(tauri::generate_context!())
        .expect("error while running the application");
}
```

Grant its commands in a capability (`src-tauri/capabilities/main.json`, listed in `app.security.capabilities` of `tauri.conf.json`):

```json
{
  "identifier": "main",
  "windows": ["main"],
  "permissions": ["iceroot:default"]
}
```

`iceroot:default` allows every command of the SDK (including `wallet_lock`) except `keystore_decrypt`, which hands the recovery phrase a keystore holds to the page and needs `iceroot:allow-keystore-decrypt` (see [Commands and permissions](#commands-and-permissions)), the desktop-only validator commands (`id_draft_validator_*` and `id_draft_share_declare`), and the other `wallet_*` commands (`wallet_phrase_*`, `wallet_seal_*`, `wallet_unlock`, `wallet_reveal`, `wallet_export`, `wallet_restore`, which a wallet application grants itself). Add Tauri's own permissions (`core:default` and the like) only for what the application's page uses itself. The plugin makes no network request.

The page then uses the SDK as with the WebAssembly entry, awaiting each call; see the Tauri quickstart of sdk-typescript.

## Commands and permissions

Each command reads the arguments and writes the answers of the WebAssembly module's export of the same function, so the TypeScript guest code converts them with the same code: bytes cross as lowercase hex, secrets (phrases, passphrases, passwords) as arrays of UTF-8 bytes that the plugin overwrites with zeros when the command ends, structured values as JSON text, and the Solar keys the plugin holds as numbers. A refusal carries the SDK error's stable code, message and details, and becomes the SDK's error class of that code in the page. [`permissions/autogenerated/reference.md`](permissions/autogenerated/reference.md) lists every command's permission.

| Group | Commands |
|---|---|
| Profiles and phrases | `profile_capabilities` (takes profile JSON, or a saved profile id when `init_with_source` is registered; on a phone without the validator's own capabilities, `validator-registration`, `validator-resignation` and `share-declare`, whose commands are for the desktop only), `phrase_generate`, `phrase_check` |
| Vote library | `vote_call` |
| Keystore | `keystore_encrypt`, `keystore_decrypt`, `keystore_inspect`, `keystore_change_password`, `keystore_reencrypt`, `keystore_armor`, `keystore_dearmor`, `keystore_check_params`, `keystore_is_weaker` |
| Ownership proofs | `ownership_call`, `proof_key_from_passphrase`, `proof_key_sign`, `proof_key_release` |
| The plugin | `version` |

`keystore_decrypt` is the one command that hands a recovery phrase back to the page, so `iceroot:default` leaves it out: an application grants `iceroot:allow-keystore-decrypt` only for a backup screen that shows the phrase.

## Wallet commands, the native lock and saved profiles

An application that keeps wallets grants the `wallet_*` commands instead of the raw phrase and keystore ones (`wallet_lock` is already in `iceroot:default`), so the rules of a keystore are decided here and not by its page:

| Group | Commands |
|---|---|
| New phrases | `wallet_phrase_new` (made and held here, answered with a number), `wallet_phrase_words` (its words, once), `wallet_phrase_discard` |
| Sealing | `wallet_seal_new` (a held phrase, by its number) and `wallet_seal_typed` (an import) write a keystore at the desktop preset, open it again to the phrase's own address and only then return its text. A password has at least 12 characters |
| Opening | `wallet_unlock` opens the key at an index only if it gives the saved address; `wallet_reveal` returns the words behind the password and the address; `wallet_restore` moves a keystore to the desktop preset when it is weaker (never to less memory) and reopens it before returning it; `wallet_export` writes the web preset for another wallet |
| Lock | `wallet_lock` wipes every key, draft, signed transaction and held phrase of the webview before it answers, and what a command that was still running makes afterwards is dropped |

Only keystores written with one of the three presets (desktop, mobile, web) and holding a phrase's entropy are opened, under a 256 MiB ceiling, before any key derivation.

### Feature `mobile`

An application for a phone turns on the cargo feature `mobile` (off by default; the desktop build never enables it). New keystores are then written at the mobile preset (128 MiB, 3 passes, 4 lanes), the open ceiling is 128 MiB, so a desktop-preset keystore is refused with `ParamsOutOfRange` before any key derivation, and a weaker keystore (the web preset) moves up to the mobile preset, never down. `wallet_export` still writes the web preset. The keystore format does not change: the preset is a header value.

### Locking from native code

`tauri_plugin_iceroot::lock_all(&app)` (a function, not a command, so no page can call it) runs the same lock as `wallet_lock` for every webview: keys, drafts, signed transactions and held phrases are wiped before it returns, and a send or a reveal that was still working is refused after it. A phone's own lifecycle code (the app going to the background) calls it from Kotlin through the app's JNI, because a suspended webview cannot be counted on to run script.

`init_with_source` registers a `ProfileSource`: the commands that take a profile (`id_key_from_phrase`, `id_key_unlock`, `id_link_open`, `wallet_unlock`, `wallet_seal_*`, `wallet_reveal`, `wallet_restore`) then take the id of a profile the application saved, and the relay, the indexer and the chain pin are the application's, never the page's; `profile_capabilities`, which only inspects a profile, accepts either a saved id or JSON. A transfer is built only on a pinned chain; the preview names that chain and is read back from the unsigned bytes; the relay is asked who it is again before a submission, and its token must be ROOT with 18 decimals. The plugin's HTTP client takes no proxy.

## What the plugin does not protect

- **The page itself.** Code running in the application's page can ask the plugin to sign an ownership proof with the Solar keys that page opened. The plugin keeps keys out of the page's memory and out of other webviews, not out of reach of a compromised page; the application's content security policy and review screens still matter.
- **The IPC messages.** A phrase or password the page sends travels in Tauri's IPC message, which neither the page nor the plugin can wipe. Keep secrets out of the page where possible: create a phrase, show it once and encrypt it with `keystore_encrypt`. An application built with Tauri's `tracing` feature records every IPC request, secrets included, in its traces: never enable it in a build that ships.
- **A key the page never releases** stays in the plugin until the page's object is collected (the guest code asks the plugin to drop it), the page navigates or reloads, or the window closes.
- **A webview closed on its own, or moved.** In a window with several webviews (Tauri's multi-webview windows, behind its `unstable` feature), each webview's keys are wiped with its page and with its window, but Tauri reports no event when one webview closes while its window stays open: its keys stay until the window closes. Release them before closing such a webview. A webview's window is recorded when it opens a key, so a webview moved to another window goes with its old window until it next does: its keys are wiped when the old window closes, not the new one.
- **Remote pages.** Never grant `iceroot` permissions in a capability with a `remote` entry (pages loaded from a URL). The plugin's handles are numbers counted up from 1, and every frame of a webview's page can use that page's handles: that is safe only when every page and frame the webview shows is the application's own code.
- **Memory below the heap.** The plugin wipes the keys it holds and the secrets it receives. Deriving a key or signing can leave copies of intermediate values on the thread's stack, which the plugin does not overwrite (the WebAssembly entry overwrites its stack after such calls).

## Platforms

| Target | State |
|---|---|
| Linux (`x86_64-unknown-linux-gnu`, WebKitGTK) | Built and tested: the SDK's TypeScript suites run through the plugin in the Tauri example of sdk-typescript under `tauri-driver` (`npm run test:tauri-plugin`) |
| Android (`aarch64-linux-android`) | Builds with the Android NDK (r29, API level 24), the plugin alone and the example application as the library an Android project loads; not yet run on a device or an emulator |
| macOS (`aarch64-apple-darwin`), iOS (`aarch64-apple-ios`) | Builds in CI on a macOS runner with Xcode, the plugin alone, linked as a shared library for each target; not yet run in an application, on a device or in a simulator |
| Windows | Not built yet. WebView2 reports a page load when the navigation starts, before the old page stops, so the page-bound wiping needs another check there (for example, again when the load finishes) before Windows is supported |

## Development

The toolchain is sdk-rust's (`rust-toolchain.toml`). On Linux the build needs the development files of WebKitGTK 4.1 and GTK 3 (Debian and Ubuntu: `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libxdo-dev libssl-dev`); sdk-typescript's Tauri container (`test/contexts/tauri/Dockerfile`) has them. From this directory:

```sh
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features
# Android, with the NDK's clang for the C code (libsecp256k1) and as the linker:
CC_aarch64_linux_android=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang \
AR_aarch64_linux_android=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar \
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang \
  cargo build --locked --release --target aarch64-linux-android
# macOS and iOS, on a Mac with Xcode:
cargo build --locked --release --target aarch64-apple-darwin
cargo build --locked --release --target aarch64-apple-ios
```

`tools/check-deps.sh` checks the plugin's dependency tree with the workspace's, and `NOTICE` covers the crates it links besides Tauri. The build script writes the permissions of the commands (`permissions/autogenerated`, `permissions/schemas`); commit them with a change to the commands.

The feature `test-seams` is the plugin's test build: ownership proofs with fixed auxiliary randomness, the keystore vectors' salts and nonces under lowered bounds, and the vote library's and the keystore's constants, as commands granted by the permission `iceroot:test-seams`, so the SDK's TypeScript tests compare the plugin with native Rust byte for byte. No application enables it.

**Validator functions are for the desktop only.** `id_draft_validator_resign` (temporary, permanent, revoke), `id_draft_share_declare`, `id_draft_validator_register` and `id_draft_validator_update` are compiled under `cfg(desktop)`: a phone build has no such command, and a webview there cannot call one. They are in no default permission set either; a desktop application grants `allow-id-draft-validator-*` and `allow-id-draft-share-declare` itself. Voting (`id_draft_vote`) is on every platform. The code that builds them is not in a phone's build either: the plugin asks the bindings for their cargo feature `validator-builders` for the desktop targets only (`cfg(not(any(target_os = "android", target_os = "ios")))` in `Cargo.toml`), so a build for Android or iOS resolves the bindings without it (the CI job checks that with `cargo tree`).
