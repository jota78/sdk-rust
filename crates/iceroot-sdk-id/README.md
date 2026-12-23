# iceroot-sdk-id

Keys, signing and the formats of the IceRoot network's own chain, whose accounts and validators use ML-DSA-65: addresses, ROOT amounts and the chain identity.

- `derive`: a 32-byte ML-DSA-65 seed from a BIP39 seed by hardened derivation. The master node is `HMAC-SHA512("ML-DSA-65 seed", seed)`, a step at index `i` (at least 2^31) is `HMAC-SHA512(chain code, 0x00 || key || i)`, and the seed is the key part of the last node. Non-hardened steps do not exist.
- `MlDsaKey`: a seed with its public key, key id, node id and address. It signs messages and transaction witness entries through Heartwood Core, and shows nothing of its seed.
- `IdAccount`: the key at `m/44'/coin'/account'/0'/index'` of a recovery phrase of 18, 21 or 24 words, with the coin type of the profile.
- `IdAddress`: an account address (32 bytes) and its Bech32m text, `tice1...` on every network but mainnet and `ice1...` on mainnet. The text is lower case; all-upper-case text is read as lower case; mixed case, the other network's prefix, a wrong checksum or length, or a Base58Check address is refused with a stable code.
- `amount`: ROOT amounts, 128 bits at 18 decimals. The display text (`1.5`) and the base-unit text of the wire (`1500000000000000000`) are separate functions and are not interchangeable.
- `IdBuilder`, `IdDraft`, `IdTransaction`: transactions. A builder holds the sender, its nonce, the memo, the fee choice and the members that will sign; its methods build a transfer (memo, 1 to 256 recipients), a burn, a vote, a second key, a key rotation, a multisig registration, a name registration and claim, reward-sharing terms and a validator's registration and key update through Heartwood Core's builder, which writes the body and reads it back under the decoder's rules. The fee is the floor of the specification for the transaction as it will be signed (length with the planned witness, signatures including proofs of possession), from a `FeeSchedule` the application takes from the node's configuration. A draft gives `signing_payload`, makes one member's witness entry (`witness`), and `attach` puts the entries together into the transaction Heartwood Core's decoder reads back; a payment of a two-of-three account is signed by two holders that never meet.
- `message`, `signin`: message signatures of the chain's format (ML-DSA-65 over the off-chain message tag, the chain id and the genesis hash) and the sign-in message of version 2 (thirteen lines: the network's name, `Algorithm: ml-dsa-65`, the 3,904-digit public key and the Bech32m address; the text and its forms are `iceroot_sdk_core::signin::v2`). `signin::sign` signs only after checking the asking page's origin, the key's own identity, the network and the time; `signin::verify` is the server's check of the message and the signature; `message::sign`, the plain path, refuses bytes that are not text, an ownership proof's or an account link's text, and any sign-in message of version 1 or 2.
- `NameRules`, `NameAuthorization`: the rules a new name must meet (syntax, protected words, reserved names, banned list, by list version) and the holder's signed permission for a name claim, which goes stale when the holder's nonce moves on.
- `IdCeremony`: the context of the signatures inside the genesis block. `IdBuilder::for_ceremony` builds the registrations a genesis block admits (validator, name, multisig), bound to the ceremony id, with no fee.
- `FeeSchedule`: the minimum fee, the free bytes per signature and the surcharge of each operation.
- `IdChain`: the network description (`network.json`) read with Heartwood Core's strict loader and bound to an ID profile. The first load pins the chain id and genesis hash in the profile; a later load of another chain is refused, and `check_identity` holds a node's reported chain id and genesis hash to the pinned ones. `signing_scope` gives the chain and context that signatures are made under.

The account API never derives a validator's consensus or node key from a phrase: they are made from 32-byte seeds (`MlDsaKey::from_seed`). The development fixture derives its validator seeds at the generator's test-only paths.

The profile's chain identity can also be set by hand: `Profile::with_chain_id` (a decimal number from 1 to 2^64 - 1) and `Profile::with_genesis_hash` (64 hex digits).

The derivation is checked against the reference of Heartwood Core's specification tools: its published vectors, and the whole public development seed fixture (three allocation accounts and the account, consensus and node seeds of 53 validators) in `vectors/heartwood/id/devnet-fixtures/`. The public keys, key ids, node ids and addresses of 30 keys with known seeds are checked against the copy of the `I01` class, which also supplies the address texts and the BIP-350 strings; the `I14` class supplies the amount texts, asset ids and ROOT's constants.

## Status

The keystore does not yet write or read the payload kind `ml-dsa-65-seed` (the kind is reserved in the format; see [the format](../../docs/keystore-format.md)). A phrase account is kept in a keystore as its phrase entropy, as before.

## Reading the current validator roster

Read the current round from a checked relay and fetch every validator snapshot page from the same network at that block, pinned by height and hash. Pass the pages and round answer to `vote::vote_snapshot_with_roster`. Retry the whole read if the block changes. On networks that count rounds by height, a tip that ends a round already carries the next round's roster (`first_height == tip + 1` with zero blocks produced on every seat), which `vote_snapshot_with_roster` accepts. An incumbent can remain seated while another validator has a higher vote rank.

For a live selection, also read every page of the relay's `/validator/list` at that block and call `vote::vote_snapshot_with_relay`. It fills `vote_offline`, so that no mode names a validator whose node stopped: the relay refuses such a vote, and the indexer does not know it.

Use `vote::vote_snapshot` alone only when the indexer reports the actual round membership. For relay-only snapshots, supply `RelayValidator.seated` from the round roster. Keep vote rank and resignation status separate.
