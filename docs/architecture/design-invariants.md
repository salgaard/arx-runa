# Global Design Invariants

These are the rules the code must always follow. This page is kept up to date with the code. Paths are in `src-tauri/src/`, and each rule names the tests that protect it. The reasons behind the rules are in the [design documents](designs/), but those are history.

## Invariants

### 1) Chunk AEAD AAD rule (`file_id || chunk_index`)

**Invariant**: Every chunk AEAD encrypt/decrypt operation includes AAD as `file_id || chunk_index` (`chunk_index` encoded as big-endian `u32`) to bind ciphertext to both file identity and chunk position.

**Code**: `crypto/types/mod.rs` (`build_chunk_aad`), `crypto/encrypt_chunk.rs`, `crypto/decrypt_chunk.rs`

**Tests**: `test_decrypt_chunk_wrong_file_id_fails_with_decryption_failed`, `test_decrypt_chunk_wrong_chunk_index_fails_with_decryption_failed`

### 2) Nonce policy (CSPRNG, non-sequential)

**Invariant**: Nonces for XChaCha20-Poly1305 are random 24-byte values generated via CSPRNG. Sequential, counter-based, or derived nonce strategies are disallowed.

**Code**: `crypto/nonce.rs` (`generate_nonce`)

**Tests**: `test_generate_nonce_thousand_samples_are_unique`, `test_encrypt_chunk_two_calls_same_plaintext_produce_different_blobs`

### 3) HKDF constants (`arx-runa-v1` + info strings)

**Invariant**: Vault key derivation uses HKDF-SHA256 with fixed salt `b"arx-runa-v1"` and canonical info strings `b"arx-runa-key-encryption"`, `b"arx-runa-sqlcipher"`, and `b"arx-runa-manifest-backup"`. New derived keys must use distinct new info strings without changing existing constants.

**Code**: `crypto/hkdf.rs`

**Tests**: `test_derive_vault_keys_single_input_produces_distinct_keys`

### 4) Chunk size contract (`chunk_size_bytes`)

**Invariant**: `chunk_size_bytes` is set at vault creation, stored in `manifest_meta`, and validated at vault open. Default is 4 MiB (4,194,304 bytes). Configurable range is 128 KiB (131,072 bytes) to 64 MiB (67,108,864 bytes).

**Code**: `storage/validation.rs` (`parse_chunk_size_bytes`), `storage/schema.rs` (`validate_manifest_meta`)

**Tests**: `test_validate_manifest_meta_rejects_out_of_range_chunk_size`, `test_parse_chunk_size_bytes_rejects_out_of_range`

### 5) Vault path validation contract (allowlist + root-escape rejection)

**Invariant**: User-supplied vault-relative paths must pass centralized allowlist validation before use and must reject traversal segments (`..`), absolute paths, and control characters.

**Code**: `ui/validation.rs` (`validate_vault_path`)

**Tests**: `test_validate_vault_path_rejects_double_dot_segment`, `test_validate_vault_path_rejects_absolute_path`, `test_validate_vault_path_rejects_control_character`

### 6) IPC sensitive-input handling at Rust boundary

**Invariant**: IPC handlers that receive sensitive `String` inputs (passwords) must immediately copy them into `Zeroizing<Vec<u8>>`, scrub the Rust `String` backing bytes, and drop the original `String` before calling deeper services.

**Code**: `ui/commands_common.rs` (`sanitise_password`)

**Tests**: `test_password_string_zeroized_before_ipc_dispatch`

### 7) Zero-Trace persistence rule

**Invariant**: Decrypted plaintext may exist transiently in active memory, but plaintext, keys, and passwords must never be persisted or emitted to disk, logs, telemetry, or developer-tooling outputs. Frontend sensitive state must be cleared when the vault/session locks.

**Exceptions on disk**, and there are no others:

- A file that the user saves from the vault, in the folder they chose.
- The key file, where the user chose to save it, but never in the folder with the vaults.
- The new login while the user signs in to OneDrive or Google Drive, in a folder in the system's temporary folder. After a crash, the next start of the app removes it. Issue 141 in [Known Issues](../known-issues.md) will end this.

**Cloud logins** are otherwise only in the vault's encrypted database, and in memory while the vault is open: in the app, and in the rclone of each connection ([Decision-015](../architecture-decisions/015-rclone-runs-in-the-background.md)). A lock closes every connection and waits until its rclone has ended. So connect only with the `Connector` of the open vault, or with a `RcloneTransport` that is dropped when the work ends. rclone's log and the `input` in its errors can have the login, so they are never logged or shown. The app only looks in the log for pauses that a cloud asks for (`storage/cloud/pause.rs`).

**Accepted limitation — video buffer handoff**: The video streaming handler (`video_stream.rs`) copies decrypted frame bytes into a plain `Vec<u8>` via `.to_vec()` before passing them to Tauri's URI-scheme `ResponseBuilder::body()`. Once Tauri takes ownership the bytes cannot be zeroized; no `Zeroizing` wrapper or explicit wipe is possible within the current Tauri URI-scheme responder API. This is a known, scoped exception to the in-memory transient-plaintext rule. The inline source comment marks the site for future review if the Tauri API gains a zeroize-after-send callback.

**Code**: `storage/pipeline/encrypted_file.rs`, `sharing/received_file.rs`, `ui/video_stream.rs`, `storage/cloud/connection.rs`, `storage/cloud/running_rclone.rs`, `src/state` in the window

**Tests**: all of `ui/security_audit.rs` and `tests/scenarios_login.rs`

### 8) Hybrid epoch routing contract (`epoch_buffer_enabled`)

**Invariant**: `epoch_buffer_enabled` is opt-in at vault creation (default `false`). When enabled, routing is hybrid: files smaller than `chunk_size_bytes` are staged for epoch packing, while files `>= chunk_size_bytes` continue on the immediate standalone chunk path (including trailing partial chunks).

**Code**: `storage/vault_ops/routing.rs` (`decide`)

**Tests**: `test_decide_epoch_disabled_small_file_returns_immediate`, `test_decide_epoch_enabled_exactly_chunk_size_returns_immediate`

### 9) Argon2 vault-header trust contract

**Invariant**: New vaults are created with Argon2id defaults `m=65536 KiB`, `t=3`, `p=4`. A vault that is on the computer is unlocked with the header saved there, never with the one in the cloud. A header from the cloud is only used to fetch a vault to a new device, and is refused if its Argon2 parameters are below the OWASP floors (`19456/2/1`). The app doesn't warn when they are between the floors and the defaults, see issue 38 in [Known Issues](../known-issues.md).

**Code**: `auth/ceremonies/unlock.rs`, `storage/cloud/vault_header.rs` (`validate_trust_policy`)

**Tests**: `test_recover_vault_downloaded_header_argon2_params_below_floor_returns_vault_header_invalid`, `test_recover_with_phrase_downloaded_header_argon2_params_below_floor_returns_vault_header_invalid`

### 10) Durable cloud deletion retry (`pending_deletions`)

**Invariant**: File deletion must enqueue blob names into `pending_deletions` within the same committed manifest transaction as node/chunk removal. Sync drains this queue and removes rows only after confirmed cloud deletion, so interrupted deletes are retried.

**Code**: `storage/sqlcipher.rs` (`delete_node`), `storage/cloud/sync.rs` (`delete_queued`), `storage/cloud/deletions.rs`

**Tests**: `test_delete_node_transaction_commits_pending_deletions_and_cascades`, `test_failed_deletion_stays_in_the_queue`, `test_files_are_deleted_at_the_same_time_and_failures_are_left_out`

### 11) Share package/import key-handling contract

**Invariant**: The shared file is encrypted again with a new key that is only used for the share. The package uses HPKE (RFC 9180) and has that key as `file_key`, plus `sender_public_key`, inside the encrypted JSON payload. Recipient import must wrap raw `file_key` immediately into `received_shares.file_key_wrapped` for at-rest storage and zeroize the raw bytes after wrapping. The file's own key in the vault and the vault-wide keys (`master_key`, `sqlcipher_key`, `manifest_key`) are never given to the recipient.

**Code**: `sharing/cloud.rs` (`prepare_share`), `sharing/packages.rs`

**Tests**: `test_share_epoch_packed_file_recipient_recovers_only_shared_plaintext`, `test_import_populates_file_key_wrapped_and_sender_public_key`

### 12) Share revocation semantics

**Invariant**: Revocation defaults to future-fetch blocking and does not claim recall of plaintext already fetched/decrypted. Soft revocation sets `revoked_at` in the DB and deletes the shared cloud blobs (when this is the last active share for the file), and always revokes the cloud-level download credential (GDrive permission or B2 key). The code doesn't do the last part for shares that expire, and a failure isn't shown, see issue 64 in [Known Issues](../known-issues.md). Re-encryption revocation is not implemented — the threat model does not justify the complexity given that a determined recipient can retain plaintext during the download window.

**Code**: `sharing/revocation.rs`, `storage/cloud/share_login.rs`, `ui/sharing_commands.rs` (`revoke_share`)

**Tests**: `test_revoke_share_last_active_deletes_blobs_then_marks_revoked`, `test_revoke_share_not_last_active_preserves_blobs_and_marks_revoked`, and on the real cloud `test_b2_login_of_a_share_works_until_it_is_removed`, which needs a key for the whole account. Nothing tests that the login for Google Drive is removed

### 13) Vault identity ownership and read-only sharing access

**Invariant**: Exactly one `vault_identity` row exists per vault (`id = 1`). Identity creation is owned by `auth::ceremonies::create_vault`, and credential rotations re-wrap the existing row in place. Sharing code may only read the row: the public key to identify the vault, and the wrapped private key to open share packages and receipts. The private key is unwrapped in memory and wiped after use. The schema enforces `id INTEGER PRIMARY KEY CHECK (id = 1)`, so the single-row guarantee is a DB-level constraint independent of application logic.

**Code**: `storage/schema.rs`, `auth/ceremonies/create.rs`, `auth/ceremonies/helpers.rs`

**Tests**: `test_vault_identity_second_row_is_rejected`

### 14) Recovery slot key-handling contract (`arx-runa recovery v1`)

**Invariant**: Recovery slots wrap `master_key` independently of the primary credential slot using XChaCha20-Poly1305 with AAD `b"arx-runa recovery v1" || vault_id_bytes`. The recovery phrase (BIP-39 24-word mnemonic, 256-bit entropy, English wordlist) is returned to the UI exactly once and never stored by Arx Runa. The standard BIP-39 PBKDF2 derivation step is intentionally bypassed — the space-joined mnemonic is passed directly to Argon2id with the same parameters as the primary slot. `recover_with_phrase` is a single atomic ceremony with no intermediate authenticated session. Recovery is opt-in; users without a recovery slot cannot recover a lost vault.

**Code**: `crypto/recovery_wrap.rs`, `auth/ceremonies/setup_recovery.rs`, `auth/ceremonies/recover_with_phrase.rs`

**Tests**: `test_unwrap_recovery_wrong_vault_id_fails_with_decryption_failed`, `test_recovery_phrase_never_appears_in_any_persistent_writer_output`

### 15) Auth tier input construction and non-oracular failure semantics

**Invariant**: `master_key` derivation input is tier-dependent and fixed: Tier 1 uses password bytes only; Tier 2 concatenates password bytes with exactly 32 key-file bytes. All ceremonies that re-derive `master_key` (create, unlock, change-password, recover-with-phrase) must follow this construction. Authentication failure responses (`InvalidCredentials`) must not distinguish a wrong password from a wrong key file to prevent oracle attacks.

**Code**: `auth/kdf.rs` (`derive_master_key_into`)

**Tests**: `test_derive_master_key_tier1_and_tier2_differ_for_same_password`, `test_authentication_error_invalid_credentials_display_matches_design`

### 16) SQLCipher key handling from protected wrappers

**Invariant**: SQLCipher keys (`sqlcipher_key`) must be applied to database open, create, and rekey operations exclusively from protected wrappers. If a function needs the raw bytes of this or another key, the copy is in `Zeroizing`, which wipes it after use.

**Code**: `storage/sqlcipher.rs` (`open_sqlcipher`), `auth/ceremonies/helpers.rs` (`rekey_sqlcipher`)

**Tests**: `test_key_copies_in_production_code_are_zeroized`

### 17) Session key memory lifecycle (`mlock` + zeroize)

**Invariant**: Active `SessionKeys` must be memory-locked (`mlock`/`VirtualLock`) immediately after derivation. They are on memory pages that hold nothing but keys (`SecureBytes`), and a page is only unlocked when its last key is gone. The system locks whole pages and doesn't count how often, so one unlock ends the protection of everything on the page. The keys share pages, because some Linux systems let a program lock only 64 KB, and SQLCipher takes most of that. Work that needs a key shares it (`share()`) and never copies it. Some other keys are for a moment in memory that isn't locked, see issue 111 in [Known Issues](../known-issues.md). Everything of an open vault that can hold a key, its database or a login has a marker (`InUse`), and a lock is only done when all of them are gone, also in other threads. All session key material must be zeroized before deallocation. There is only one way to lock, for the button, the timer, an update and the end of the app. `master_key` is scope-limited to the derivation ceremony and zeroized immediately after session keys are installed.

**Code**: `auth/session/keys.rs`, `auth/session/place.rs` (`lock`), `auth/session/open_vault.rs`, `crypto/types/vault_key.rs`, `memory/in_use.rs`, `memory/secure_buffer.rs`, `memory/key_pages.rs`

**Tests**: `test_session_keys_derive_returns_memory_lock_failed_when_lock_is_forced_to_fail`, `test_session_keys_buffers_are_zeroed_after_lock`, `test_change_password_new_keys_stay_locked_in_memory`, `test_secure_bytes_drop_keeps_the_other_buffers_locked`, and all in `crypto/types/vault_key.rs`, `memory/key_pages.rs` and `tests/scenarios_lock_anywhere.rs`. No test asks macOS if a page is locked

### 18) Vault header and database change together

**Invariant**: The saved vault header holds the salt for the database's key, so the vault must open with either the old or the new credentials wherever a key change stops, also after a crash or power cut. The new header is saved next to the old one before the database changes, the file keys and the database key change in one transaction, and the old header is replaced last. Unlock and phrase recovery try the waiting header when the normal one doesn't fit. A failed upload must never undo or fail a key change that has reached the database. While a header with other keys is waiting, the normal one is not sent to any storage.

**Code**: `auth/local_header.rs`, `auth/ceremonies/helpers.rs` (`change_vault_keys`)

**Tests**: all of `tests/scenarios_key_change.rs`

### 19) A copy in a storage always opens

**Invariant**: The header and the manifest backup in a storage folder must fit each other, but only one file can be replaced at a time. So when a copy gets other keys, the new manifest is first sent under a name that belongs to the new header's salt. Then the header follows, then the usual manifest, and last the extra file is removed. This goes for the vault's storage, backups and a folder that the vault is moved to. Whoever fetches a vault tries the usual manifest first, and then the one that belongs to the header in the storage. The next manifest of any other header must not be used, because the usual one can have newer files. A device only removes next manifests of keys that it knows, because the header of another device may need the others.

**Code**: `storage/cloud/key_upload.rs`

**Tests**: all of `tests/scenarios_interrupted_key_upload.rs`

### 20) No file is lost when two devices sync

**Invariant**: The list of files in the cloud is one file without a lock, so a device can replace the list of another one. Each list has the random IDs of all syncs that it includes. A device that finds a list with a sync that it doesn't know must not replace it. It checks this before it uploads files and again after that. When it then fetches the list, files that only this device has are added before the list replaces its own. That includes files that are already uploaded. Files that were deleted on another device stay deleted. To tell the two apart, each list also has the random IDs of what was deleted from it ([Decision-012](../architecture-decisions/012-the-list-of-files-has-a-history.md)).

A list sent in the seconds between the second check and the upload can still be replaced. The device it came from notices that at its next sync, and adds its files again.

**Code**: `storage/list_history.rs`, `storage/cloud/folder_check.rs` (`read_manifest_contents`), `storage/cloud/sync.rs` (`push_vault`), `storage/cloud/pull.rs`

**Tests**: all of `tests/scenarios_simultaneous_sync.rs`, and those in the files above

### 21) Fetching a vault never removes files from the computer

**Invariant**: A vault's folder can have a database although the app doesn't show the vault, because its header is missing or damaged. That database can have files that are nowhere else. So when the vault is fetched, its database is tried first, with the header from the storage and with one that an interrupted key change left. A database or header that is in use or can't be read stops the fetch, because that says nothing about its keys. If neither fits, or the database is damaged or gone, the vault is made in another folder, with the files from the old one that still wait for upload if they are on the fetched list and undamaged. Nothing in the old folder changes until the new one is complete. Then the old one goes to `replaced-vaults`, in the folder with the vaults, and the new one takes its place. Only deleting the vault removes the old one. Nothing is moved back after an error, because the app can also be stopped between any two steps, and the next fetch goes on from there. A key file may not be in a folder that moves: a new one is never saved in the folder with the vaults, and the fetch stops if the user's key file is in the old folder. A recovery with the phrase first takes over a newer list from the storage, because its new keys can't read that one.

**Code**: `auth/ceremonies/fetched_vault.rs`, `auth/replaced_vaults.rs`, `check_place_for_new_key_file` in `auth/ceremonies/helpers.rs`, `storage/cloud/pull.rs` (`take_over_newer_list`)

**Tests**: all of `tests/scenarios_fetch_vault.rs`

### 22) Lists are deleted for good, blobs go to the trash

**Invariant**: A replaced password still opens an old header and an old list of files, so those are deleted for good (`delete_for_good`). Blobs go to the provider's trash (`move_to_trash`), as a safety net against mistakes in the app. Every deletion must choose one of the two. If a provider refuses to delete for good, for example because of the rights of the login, the file goes to the trash, and it still counts as an error. The app only deletes what it made itself: never call `rclone cleanup`, because it empties the user's whole trash on Google Drive.

Backblaze B2 keeps every version of every file forever, and a deleted file is only hidden. So there the app does more:

- **Old headers and lists** are removed by whoever has sent new ones, as soon as both are there: a sync, a backup, a key change or a recovery with the phrase. What fails, or doesn't fit in 30 seconds, is tried again at the next sync.
- **Deleted blobs** are removed 30 days after they were hidden, once a day, at the end of a sync or backup. This goes by B2's time, because the computer's clock can be wrong. It takes at most a minute, and the next sync goes on where it stopped.
- **The newest version of a file is only deleted after all others.** B2 would show the one before it again. rclone's `hard_delete` for B2 only deletes the newest one, so never use it.

An upload to a folder that was stopped can leave a part of a header, a list or a blob there, named `<name>.<letters>.partial`. The next sync removes those of a header or a list, and the daily look for deleted blobs those of blobs. Only if they are older than an hour, because another device can be sending one.

**Limits**: Google Drive and OneDrive keep old versions of the header and the list for a while, because those are still replaced (issue 94 in [Known Issues](../known-issues.md)). Local folders and S3-compatible storages have no trash, so there blobs are gone at once. If an S3 bucket keeps versions, everything stays there. That is the default for B2 when it is connected through its S3 address. Some other providers have a trash that rclone can't avoid, such as Box, Dropbox and pCloud. The app knows those that rclone has an option for (`TRASH_SETTINGS`), and a test compares them with rclone's own list.

**Code**: `storage/cloud/mod.rs` (`CloudTransport`), `storage/cloud/rclone.rs`, `storage/cloud/b2_versions.rs`, `storage/cloud/old_versions.rs`

**Tests**: all in `storage/cloud/b2_versions.rs` and `storage/cloud/old_versions.rs`, `test_nothing_that_the_old_password_opens_is_left_after_a_password_change`, `test_nothing_that_the_old_password_opens_is_left_after_a_recovery`, `test_a_backup_keeps_no_old_lists`, `test_deleted_files_go_to_the_trash_in_the_storage_and_the_backup`, `test_a_file_that_cannot_be_deleted_for_good_goes_to_the_trash`, and on the real clouds those with `deleted_list_is_gone` and `test_b2_nothing_that_the_old_password_opens` in their name

### 23) An upload only counts when the storage shows it

**Invariant**: An upload without an error isn't enough. If the vault's folder was put in the trash meanwhile, a file can go there without an error, or into a new folder without the older files. So the copies of blobs on this computer stay until the sync is done: the storage has shown all of them after the last upload, each with the right size, and has the new list and header. Each blob has a name of its own and never changes, so its size is enough. A list of files or a header replaces an older one, often of the same size, so it is read back and must have the same contents. Whoever looks always asks the provider, and never answers from memory. rclone remembers where each folder is, and goes on writing in one that is in the trash. So the connection lets rclone forget that before every listing, every look for files, and every download that isn't a blob (`forget_folders`). A blob never changes.

**A storage that was filled is never used as a new one**: if the vault has seen its list in its storage (`last_seen_manifest`), and there is neither a list nor a header now, every sync, pull, key change and new share stops with `StorageEmptied`, before anything is written. If only one of the two is missing, the next sync sends it again. It stays so until the folder is back or the user chooses another storage. The app tells the user to delete the new folder that rclone may have made, so its files must still be on this computer.

**Limits**: If the folder goes in the seconds between the last check and sending the list or the header, the new folder gets it, and the app doesn't notice. The files are then in the trash. That was accepted because it is so rare. A copy in a backup isn't looked up after each upload: the next backup lists the folder, and sends what is missing. Backups that were emptied are filled again (issue 72 in [Known Issues](../known-issues.md)). Shared files aren't looked up.

**Code**: `storage/cloud/confirmed_upload.rs`, `storage/cloud/folder_check.rs` (`check_folder_before_writing`, `is_storage_emptied`), `storage/cloud/sync.rs` (`push_vault`, `send_blobs`), `look_up` in `storage/cloud/mod.rs` (`CloudTransport`), `storage/cloud/rclone.rs`

**Tests**: `test_gdrive_folder_in_the_trash_is_noticed_and_nothing_is_lost` on the real cloud, all of `tests/scenarios_folder_in_trash.rs` and `storage/cloud/confirmed_upload.rs`, `test_send_blobs_only_sends_what_is_not_there_yet`, `test_send_blobs_finishes_what_has_begun_after_a_failure`, `test_backup_that_does_not_show_its_files_is_a_failure_until_it_does`, `test_file_is_not_shared_from_a_storage_that_was_emptied`, `test_fetch_with_the_phrase_uses_the_copy_here_if_the_cloud_has_no_list`

---

## Limits that are chosen

1. **The operating system is trusted.** Encryption can't protect files on a computer that someone else controls. The same goes for the bundled Rclone program, if it comes from the official release.
2. **On Windows, SYSTEM and administrators can read the app's files.** `set_file_private_permissions` applies `D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)`. Leaving the two out breaks Windows Defender, Volume Shadow Copy and system recovery, and they are part of the trusted operating system.
3. **The cloud provider isn't trusted with the contents, only to keep the files.** Changed blobs are found by the BLAKE3 checksum and the encryption, but nothing can stop a provider from deleting them.
4. **One vault is open at a time.** A device can have several vaults, but `SessionManager` holds one open vault.
5. **No codes from authenticator apps.** The key is derived from the login, so every factor must give the same value each time. The key file does, and a time-based code doesn't.
6. **A share is a copy from the moment it was made.** Later changes to the file aren't shared.
7. **The cloud can see the vault's tier** (password only, or password and key file). Recovery on a new device needs it to ask for the right things.
8. **Hidden photo data is only removed from JPEG and PNG.** The rotation and the colour profile are kept, because the photo looks wrong without them. TIFF, HEIC and videos are stored unchanged. So is a JPEG or PNG that can't be read, because losing it would be worse; the app says so after the upload. Most blocks in a photo that the app doesn't know are kept too, because they can hold data the user needs, such as the temperatures from a thermal camera. Only the JPEG blocks where metadata normally is (APP1, APP2, APP12 and APP13) are removed when they are unknown.

What we want to improve is in [Known Issues](../known-issues.md).
