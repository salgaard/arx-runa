---
paths:
  - "src-tauri/src/auth/ceremonies/**"
---

# Auth ceremonies

> Loads in addition to auth.md.

- `master_key` must not escape ceremony function body — no struct may hold `master_key`/`MasterKey`; bind as `Zeroizing<[u8; 32]>` in ceremony-local scope only
- A new `master_key` changes every derived key. Update everything encrypted with the old ones (database, wrapped file, share and identity keys, recovery slots, header, manifest backup), and make sure the vault still opens if any step fails. The code doesn't do this everywhere yet: see issues 2 and 4 in `docs/known-issues.md`
- Give a vault new keys only with `change_vault_keys` (`ceremonies/helpers.rs`): it saves the new header as `vault-header-next.json`, changes the database in one transaction, and then puts the header in place. `unlock_vault` and `recover_with_phrase` try the waiting header when the normal one doesn't fit
- Replace a saved `vault-header.json` with `auth::local_header::replace_header`, never by writing over it. Read it with `read_current_header` before changing keys or sending it to the cloud: it refuses while a header with other keys is waiting
- After the keys have changed, a failed upload is not an error: `upload_changed_keys` notes it in the vault, and the next sync repairs the cloud. Until then, never send only the header: it must fit the manifest backup in the cloud (`setup_recovery` returns `SyncNeeded`)
- A new key file: call `refuse_existing_key_file` before anything changes. When a ceremony fails, remove only what it made itself: `recover_with_phrase` may only remove a database that it downloaded
- `install_session` and `swap_active_session` accept pre-derived keys; neither re-runs KDF
- `MANIFEST_BACKUP_BLOB_NAME` is owned by `storage::cloud::manifest_backup` — do not re-declare in `auth::ceremonies`
- `vault_identity` is written once in `create_vault`, re-wrapped in `change_password`/`rotate_key_file`; sharing code may only read that row (the wrapped private key is needed to open share packages) — never insert, update, or delete it
- Recovery: opt-in post-creation via `setup_recovery`; no slot = no recovery path
- BIP-39 (English wordlist) only; validate with `Mnemonic::parse_in(Language::English, phrase)` before any Argon2id derivation
- Canonical Argon2id input: `mnemonic.words().collect::<Vec<_>>().join(" ")` — not `to_string()` or other separators
- Recovery slot AEAD: `wrap_master_key_for_recovery`/`unwrap_master_key_from_recovery` with AAD = `b"arx-runa recovery v1" || vault_id_bytes` — never `wrap_file_key`
- Recovery slot Argon2 parameters stored per-slot; default to primary slot values at `setup_recovery` time
- `recover_with_phrase` returns `InvalidRecoveryPhrase` (no Argon2id) on checksum failure, `NoRecoverySlot` on empty slots, `InvalidCredentials` when all slots fail AEAD decrypt
- `setup_recovery` returns the phrase only when the slot is saved, both in the cloud and on the computer
- The 24-word phrase is returned once, wrapped in `Zeroizing<String>`. Display, require acknowledgement, drop. Never log, write to disk, or include in error messages.
