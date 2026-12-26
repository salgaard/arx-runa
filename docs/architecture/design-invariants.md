# Global Design Invariants

These are the rules the code must always follow. This page is kept up to date with the code. The linked design documents explain the reasons behind the rules, but they are history.

## Invariants

### 1) Chunk AEAD AAD rule (`file_id || chunk_index`)

**Invariant**: Every chunk AEAD encrypt/decrypt operation includes AAD as `file_id || chunk_index` (`chunk_index` encoded as big-endian `u32`) to bind ciphertext to both file identity and chunk position.

**Source designs**:
- [Cryptographic Primitives](designs/cryptographic-primitives/design.md)
- [Chunking & Manifest](designs/chunking-and-manifest/design.md)

### 2) Nonce policy (CSPRNG, non-sequential)

**Invariant**: Nonces for XChaCha20-Poly1305 are random 24-byte values generated via CSPRNG. Sequential, counter-based, or derived nonce strategies are disallowed.

**Source designs**:
- [Cryptographic Primitives](designs/cryptographic-primitives/design.md)

### 3) HKDF constants (`arx-runa-v1` + info strings)

**Invariant**: Vault key derivation uses HKDF-SHA256 with fixed salt `b"arx-runa-v1"` and canonical info strings `b"arx-runa-key-encryption"`, `b"arx-runa-sqlcipher"`, and `b"arx-runa-manifest-backup"`. New derived keys must use distinct new info strings without changing existing constants.

**Source designs**:
- [Cryptographic Primitives](designs/cryptographic-primitives/design.md)
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 4) Chunk size contract (`chunk_size_bytes`)

**Invariant**: `chunk_size_bytes` is set at vault creation, stored in `manifest_meta`, and validated at vault open. Default is 4 MiB (4,194,304 bytes). Configurable range is 128 KiB (131,072 bytes) to 64 MiB (67,108,864 bytes).

**Source designs**:
- [Chunking & Manifest](designs/chunking-and-manifest/design.md)

### 5) Vault path validation contract (allowlist + root-escape rejection)

**Invariant**: User-supplied vault-relative paths must pass centralized allowlist validation before use and must reject traversal segments (`..`), absolute paths, and control characters.

**Source designs**:
- [Tauri IPC & Frontend](designs/tauri-ipc-and-frontend/design.md)
- [Cloud Synchronisation](designs/cloud-synchronisation/design.md)

### 6) IPC sensitive-input handling at Rust boundary

**Invariant**: IPC handlers that receive sensitive `String` inputs (passwords) must immediately copy them into `Zeroizing<Vec<u8>>`, scrub the Rust `String` backing bytes, and drop the original `String` before calling deeper services.

**Source designs**:
- [Tauri IPC & Frontend](designs/tauri-ipc-and-frontend/design.md)
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 7) Zero-Trace persistence rule

**Invariant**: Decrypted plaintext may exist transiently in active memory, but plaintext, keys, and passwords must never be persisted or emitted to disk, logs, telemetry, or developer-tooling outputs. Frontend sensitive state must be cleared when the vault/session locks.

**Accepted limitation — video buffer handoff**: The video streaming handler (`video_stream.rs`) copies decrypted frame bytes into a plain `Vec<u8>` via `.to_vec()` before passing them to Tauri's URI-scheme `ResponseBuilder::body()`. Once Tauri takes ownership the bytes cannot be zeroized; no `Zeroizing` wrapper or explicit wipe is possible within the current Tauri URI-scheme responder API. This is a known, scoped exception to the in-memory transient-plaintext rule. The inline source comment marks the site for future review if the Tauri API gains a zeroize-after-send callback.

**Source designs**:
- [Tauri IPC & Frontend](designs/tauri-ipc-and-frontend/design.md)
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 8) Hybrid epoch routing contract (`epoch_buffer_enabled`)

**Invariant**: `epoch_buffer_enabled` is opt-in at vault creation (default `false`). When enabled, routing is hybrid: files smaller than `chunk_size_bytes` are staged for epoch packing, while files `>= chunk_size_bytes` continue on the immediate standalone chunk path (including trailing partial chunks).

**Source designs**:
- [Chunking & Manifest](designs/chunking-and-manifest/design.md)
- [Tauri IPC & Frontend](designs/tauri-ipc-and-frontend/design.md)

### 9) Argon2 vault-header trust contract

**Invariant**: New vaults are created with Argon2id defaults `m=65536 KiB`, `t=3`, `p=4`. On existing devices, downloaded vault-header Argon2 parameters must exactly match locally cached trusted parameters before derivation proceeds. On first bootstrap for a new device (no local cache), OWASP floors (`19456/2/1`) are accepted as a minimum. The app doesn't warn when they are below the Arx defaults, see issue 38 in [Known Issues](../known-issues.md).

**Source designs**:
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)
- [Cloud Synchronisation](designs/cloud-synchronisation/design.md)

### 10) Durable cloud deletion retry (`pending_deletions`)

**Invariant**: File deletion must enqueue blob names into `pending_deletions` within the same committed manifest transaction as node/chunk removal. Sync drains this queue and removes rows only after confirmed cloud deletion, so interrupted deletes are retried.

**Source designs**:
- [Chunking & Manifest](designs/chunking-and-manifest/design.md)
- [Cloud Synchronisation](designs/cloud-synchronisation/design.md)

### 11) Share package/import key-handling contract

**Invariant**: The shared file is encrypted again with a new key that is only used for the share. The package uses HPKE (RFC 9180) and has that key as `file_key`, plus `sender_public_key`, inside the encrypted JSON payload. Recipient import must wrap raw `file_key` immediately into `received_shares.file_key_wrapped` for at-rest storage and zeroize the raw bytes after wrapping. The file's own key in the vault and the vault-wide keys (`master_key`, `sqlcipher_key`, `manifest_key`) are never given to the recipient.

**Source designs**:
- [File Sharing](designs/file-sharing/design.md)

### 12) Share revocation semantics

**Invariant**: Revocation defaults to future-fetch blocking and does not claim recall of plaintext already fetched/decrypted. Soft revocation sets `revoked_at` in the DB and deletes the shared cloud blobs (when this is the last active share for the file), and always revokes the cloud-level download credential (GDrive permission or B2 key). Re-encryption revocation is not implemented — the threat model does not justify the complexity given that a determined recipient can retain plaintext during the download window.

**Source designs**:
- [File Sharing](designs/file-sharing/design.md)
- [Cloud Synchronisation](designs/cloud-synchronisation/design.md)

### 13) Vault identity ownership and read-only sharing access

**Invariant**: Exactly one `vault_identity` row exists per vault (`id = 1`). Identity creation is owned by `auth::ceremonies::create_vault`, credential rotations re-wrap the existing row in place, and sharing code may read `vault_identity.public_key` only. The schema enforces `id INTEGER PRIMARY KEY CHECK (id = 1)`, so the single-row guarantee is a DB-level constraint independent of application logic.

**Source designs**:
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)
- [File Sharing](designs/file-sharing/design.md)

### 14) Recovery slot key-handling contract (`arx-runa recovery v1`)

**Invariant**: Recovery slots wrap `master_key` independently of the primary credential slot using XChaCha20-Poly1305 with AAD `b"arx-runa recovery v1" || vault_id_bytes`. The recovery phrase (BIP-39 24-word mnemonic, 256-bit entropy, English wordlist) is returned to the UI exactly once and never stored by Arx Runa. The standard BIP-39 PBKDF2 derivation step is intentionally bypassed — the space-joined mnemonic is passed directly to Argon2id with the same parameters as the primary slot. `recover_with_phrase` is a single atomic ceremony with no intermediate authenticated session. Recovery is opt-in; users without a recovery slot cannot recover a lost vault.

**Source designs**:
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 15) Auth tier input construction and non-oracular failure semantics

**Invariant**: `master_key` derivation input is tier-dependent and fixed: Tier 1 uses password bytes only; Tier 2 concatenates password bytes with exactly 32 key-file bytes. All ceremonies that re-derive `master_key` (create, unlock, change-password, recover-with-phrase) must follow this construction. Authentication failure responses (`InvalidCredentials`) must not distinguish a wrong password from a wrong key file to prevent oracle attacks.

**Source designs**:
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 16) SQLCipher key handling from protected wrappers

**Invariant**: SQLCipher keys (`sqlcipher_key`) must be applied to database open, create, and rekey operations exclusively from protected wrappers. No by-value raw copies of `sqlcipher_key` may appear on the Rust stack during these operations.

**Source designs**:
- [Chunking & Manifest](designs/chunking-and-manifest/design.md)
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 17) Session key memory lifecycle (`mlock` + zeroize)

**Invariant**: Active `SessionKeys` must be memory-locked (`mlock`/`VirtualLock`) immediately after derivation. On vault lock or session timeout, all session key material must be zeroized before deallocation. `master_key` is scope-limited to the derivation ceremony and zeroized immediately after session keys are installed.

**Source designs**:
- [Authentication & Session Management](designs/authentication-and-session-management/design.md)

### 18) Vault header and database change together

**Invariant**: The saved vault header holds the salt for the database's key, so the vault must open with either the old or the new credentials wherever a key change stops, also after a crash or power cut. The new header is saved next to the old one before the database changes, the file keys and the database key change in one transaction, and the old header is replaced last. Unlock and phrase recovery try the waiting header when the normal one doesn't fit. A failed upload must never undo or fail a key change that has reached the database. While a header with other keys is waiting, the normal one is not sent to any storage.

**Source code**: `src-tauri/src/auth/local_header.rs` and `change_vault_keys` in `src-tauri/src/auth/ceremonies/helpers.rs`

---

## Limits that are chosen

1. **The operating system is trusted.** Encryption can't protect files on a computer that someone else controls. The same goes for the bundled Rclone program, if it comes from the official release.
2. **On Windows, SYSTEM and administrators can read the app's files.** `set_file_private_permissions` applies `D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)`. Leaving the two out breaks Windows Defender, Volume Shadow Copy and system recovery, and they are part of the trusted operating system.
3. **The cloud provider isn't trusted with the contents, only to keep the files.** Changed blobs are found by the BLAKE3 checksum and the encryption, but nothing can stop a provider from deleting them.
4. **One vault is open at a time.** A device can have several vaults, but `SessionManager` holds one session.
5. **No codes from authenticator apps.** The key is derived from the login, so every factor must give the same value each time. The key file does, and a time-based code doesn't.
6. **A share is a copy from the moment it was made.** Later changes to the file aren't shared.
7. **The cloud can see the vault's tier** (password only, or password and key file). Recovery on a new device needs it to ask for the right things.
8. **Hidden photo data is only removed from JPEG and PNG.** TIFF, HEIC and videos are stored unchanged.

What we want to improve is in [Known Issues](../known-issues.md).
