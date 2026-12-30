---
paths:
  - "src-tauri/src/auth/ceremonies/**"
---

# Auth ceremonies

> Loads in addition to auth.md.

- `master_key` must not escape ceremony function body — no struct may hold `master_key`/`MasterKey`; bind as `Zeroizing<[u8; 32]>` in ceremony-local scope only
- A new `master_key` changes every derived key. Update everything encrypted with the old ones (database, wrapped file, share and identity keys, recovery slots, header, manifest backup), and make sure the vault still opens if any step fails. The code doesn't do this everywhere yet: see issue 4 in `docs/known-issues.md`
- Give a vault new keys only with `change_vault_keys` (`ceremonies/helpers.rs`): it saves the new header as `vault-header-next.json`, changes the database in one transaction, and then puts the header in place. `unlock_vault` and `recover_with_phrase` try the waiting header when the normal one doesn't fit
- Replace a saved `vault-header.json` with `auth::local_header::replace_header`, never by writing over it. Read it with `read_current_header` before changing keys or sending it to the cloud: it refuses while a header with other keys is waiting
- Every key change makes a new salt, and `change_vault_keys` saves the old one in the vault, in the same transaction as the new keys (`note_key_change` in `storage/cloud/folder_check.rs`). It also notes there that the cloud needs the new keys, because the upload can stop at any moment
- The commands that change the keys or the recovery phrase take `lock_out_sync`: a sync that started with the old header would put it back in the cloud
- The `vault_id` of a header becomes a folder name, and the storage isn't trusted. Call `validate_structure` on a downloaded header before a path is made from it
- Call `check_storage_before_key_change` before anything changes. It refuses if the cloud has newer files, because new keys replace the list of files there (`CloudHasNewerFiles`). A salt in the cloud that the vault never had can belong to a newer copy, and must not be overwritten (`KeysChangedElsewhere`). Versions up to 0.1.10 saved no salts, so the vault on this computer can also be the newest: never guess, and never tell the user to delete it without that condition
- After the keys have changed, a failed upload is not an error: the note stays in the vault, and the next sync repairs the cloud. Send new keys with `VaultToSend::replace_keys`, so that the copy in the cloud opens wherever the upload stops. Never send only the header if it doesn't fit a manifest backup in the cloud (`StoredCopy::fits_current_keys`; `setup_recovery` returns `SyncNeeded`)
- A new key file: call `check_place_for_new_key_file` before anything changes. It refuses a place that has a file already, and the folder with the vaults, because folders there are moved and deleted. When a ceremony fails, remove only what it made itself
- Fetching a vault never deletes a database that is on the computer, because it can have files that are nowhere else. `recover_vault` and `recover_with_phrase` first try it with `find_fitting_header`, which opens it as the app does, so a damaged one doesn't fit. "Can't tell now" (a file in use, a full disk, no memory) is an error there and never a "no", because a good copy would be put aside. Otherwise `FetchedVault` (`ceremonies/fetched_vault.rs`) makes the whole vault in a folder of its own. Do everything that can fail there: `put_in_place` only moves the old folder to `replaced-vaults`, puts the new one in its place, and opens the vault. It moves nothing back after an error, because the next fetch must be able to go on from any step anyway. Never put a new database into the old folder: `prepare_vault_storage` deletes the waiting files that the database doesn't know
- `recover_with_phrase` makes new keys, so in the storage's copy it must know the newest list first (`take_over_newer_list`). It may only note a salt as replaced if this vault had it: the salt in the storage can be from another device
- `finalize_session_install` and `OpenVault::replace_keys` accept pre-derived keys; neither re-runs KDF
- A key change has three parts: the check of the cloud and the new keys in `run`, with `hold_back_lock_for` for each set of keys that is derived, the change on this computer in `finish`, and the upload with `send_changed_keys`, which a lock may stop. Then the change is still done, and the answer is that the cloud doesn't have it yet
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
