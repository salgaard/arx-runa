---
paths:
  - "src-tauri/src/storage/**"
---

# Storage

> Design (history): `docs/architecture/designs/chunking-and-manifest/design.md`

## Manifest (SQLCipher)
- Keyed with `sqlcipher_key` — never `master_key`, never unencrypted
- Tables and migrations: `storage/schema.rs` (the canonical schema is version 1; later tables come from the migrations); `ON DELETE CASCADE` for node → chunks

## Chunking
- Chunk size immutable per vault (set at creation): 128 KiB–64 MiB, default 4 MiB
- `epoch_buffer_enabled`: opt-in per vault (default `false`); when enabled: files `< chunk_size_bytes` staged and packed; files `>= chunk_size_bytes` immediate standalone upload (including trailing partial chunks)
- Zero-pad each chunk to `chunk_size_bytes` (no CDC — leaks size info); `chunk_index` 0-based (used as AAD); blob names: random UUID v4

## Pipeline
- `storage::pipeline::{encrypt_file,decrypt_file}` owns streaming chunk transforms; `storage::vault_ops::{upload_file,download_file}` owns orchestration
- There is one decryption of files in chunks, `EncryptedFile` in `storage/pipeline/encrypted_file.rs`, also for files from others: `decrypt_to_memory` for a preview, `decrypt_to_file` for a file that the user saves. What the user saves is written with `DestinationFile`, which never touches another file and leaves nothing behind if it fails
- Plaintext buffers must be `Zeroizing<Vec<u8>>`; decrypt flow: `verify_checksum` before `decrypt_chunk` (`VerifiedBlob` enforces this — skipping is compile error); only files from others have no checksum
- Decrypted content must never be written to temp files, OS caches, or thumbnails — RAM only; no exceptions for previews or intermediate processing steps
- Read a file that is added to the vault only with `read_into` and `read_all` in `storage/pipeline/source_file.rs`. They report each piece that arrives, and the automatic lock goes by that
- Hybrid routing decision: `storage::vault_ops::routing::decide`
- Storage must never depend on `tauri::`: it reports progress through a callback, and the command in `ui` sends it on with a `Channel<T>`

## Choosing a storage
- `ChosenStorage` (`storage/cloud/chosen_storage.rs`) is what the window sends for a new vault, a backup or a vault to fetch. `into_destination` is the only way to use it and does all checks, so don't make a `DestinationSession` by hand or check parts of it in a command. Its error texts are for the user
- `StorageFolder` (`storage/cloud/storage_folder.rs`) is the only check of a storage folder's path, also when a saved one is connected. There were two before, and a folder that only one of them accepted gave a vault that couldn't sync. The app and rclone must always mean the same folder: `parse` refuses names that Windows changes, such as `name.`, and `Login::for_folder` sets `encoding = Raw`, because rclone would rename others. So get the login of a folder only from there

## Connections (Decision-015)
- One `RcloneTransport` is one running rclone for one storage, with its login only in memory. rclone starts at the first use, so making a connection does nothing yet, and an error then is about the destination itself
- For an open vault, connect only with `connector(&state)` in `ui/commands_common.rs`: `Connector::connect` for a destination, `connect_to_sender` for somebody else's cloud. The lock closes those, and whoever still has one gets `ConnectionClosed`. Without an open vault (a new one, or a fetch), use a `RcloneTransport` that is dropped when the work ends
- `Login` (`storage/cloud/login.rs`) is the only form of a login: rclone's settings, saved as JSON. Only `Login::from_section` reads rclone's config format, for what the user pastes. Never write a login to the disk, and never log rclone's `input` or its log: both can have the login. Errors come from `rclone_error::error_from`, which hides it
- Send commands only through `Connection::run`: it starts rclone again if it is gone, tries a failure again twice (after a second, or half a minute if the storage is `Unreachable`), and stops at a lock. Work with a cloud's own API goes through `with_its_api`, so that a lock stops it too. Don't keep the `Login` that `Connection::login` returns
- There is one rule for when a storage has stopped: nothing has moved for five minutes (`while_it_moves` in `storage/cloud/movement.rs`). `RunningRclone` applies it to every command and download, so don't add other limits, also not around a key change that holds back a lock: every limit in total was too short for somebody. Only work with a cloud's own API has a limit, because it is short
- The only exception is a pause that the cloud asks for: it may take as long as it wants, and the window says so. Only rclone's detailed log names it, and `storage/cloud/pause.rs` reads it there. That log is turned on after rclone has the login, and nothing of it may be saved or shown. rclone writes similar lines when nothing answers, so don't look for others without trying that. Pauses reach the window as `SessionEvent::CloudPause`
- Work with many steps in a cloud runs in `run_until_locked`, as a backup does. Otherwise it goes on after a lock, and every step that is left fails. A list or a header that it writes into the staging folder must be in `discard_lists_of_stopped_work`, because a stopped step can't remove it
- Test a new option for rclone with the bundled one: it ignores unknown names without an error

## Cloud backup
- Manifest encrypted with `manifest_key`; singleton blob; AAD = `vault_id.as_bytes()` (16 bytes); vault header stays plaintext JSON at cloud root
- Backup blob path: `manifest/manifest-backup.blob` (constant `storage::cloud::manifest_backup::MANIFEST_BACKUP_BLOB_NAME`)
- Before anything is written to a storage folder, `check_folder_before_writing` (for a backup or a new folder: `check_backup_before_writing`) must have checked it: it stops for another vault, and for this vault with keys that this device never had. Only after that check may a push replace a manifest that it can't read
- Never judge the copy in the storage by its header alone. `StoredCopy` also says what the manifest holds: files from another sync (`Newer`: a push reports a conflict, a key change is refused), or something this device can't read. Replaced keys may only be overwritten if the manifest is still the one this device saw last (`last_seen_manifest`, a checksum in `manifest_meta`), otherwise `OldKeysSyncedElsewhere`. So call `remember_seen_manifest` after each upload of the manifest to the vault's storage, but not for a backup, and `note_fetched_copy` when a downloaded manifest becomes the vault's database. `forget_seen_manifest` belongs in the transaction that gives the vault another storage, and only if it really is another one. After that, drop the old connection before you make the new one (`reset_cloud_transport`): a sync that still goes to the old storage could replace a list there. The check itself never writes to the copy it downloads: a failed write would look like a damaged manifest
- Push: upload manifest backup, then vault header idempotently; each push increments `snapshot_counter` and adds a random ID to the table `syncs` in the same transaction (`storage/list_history.rs`). A list is `Newer` if it has a sync that this device doesn't know. Don't compare counters for that: two devices that sync at the same moment get the same one, and it is too high after a sync that was stopped. If the copy in the cloud doesn't fit the current keys (`StoredCopy::fits_current_keys`), `VaultToSend::replace_keys` goes before the blobs, so that devices with other keys are stopped. After the blobs, the folder is checked again, because their upload can take hours. Nothing locks the cloud, so a list sent in the seconds after that check can still be replaced. The device it came from notices it at its next sync
- An upload only counts when the storage shows it (invariant 23). Send a list or a header only with `upload_and_read_back` (`storage/cloud/confirmed_upload.rs`), and remove waiting blobs only at the end of `push_vault`: the folder can go into the trash at any moment before that, and rclone then makes a new one. An empty folder is only a first sync if `last_seen_manifest` is empty; otherwise `check_folder_before_writing` returns `StorageEmptied`, so call it before you send a list or a header, and `is_storage_emptied` before you send anything else. A test that syncs a vault to a second cloud calls `forget_seen_manifest` first. `send_blobs` first looks which ones are there already, so an interrupted sync goes on where it stopped. `upload_blob` alone says nothing about whether others can see the file
- rclone skips a file that looks the same, without an error. So upload only with `send` in `storage/cloud/rclone.rs`, which sets `IgnoreTimes`: a new list often has the size of the old one, and some storages keep no times
- rclone remembers folders, also when another device has put them in the trash. So every look at the storage calls `forget_folders` first, and `make_folder` makes each folder before the first upload into it, one at a time. Otherwise uploads at the same moment each make their own on Google Drive, and only the files in one of them are seen
- `download_blob` is the only download, and has a largest size: the storage can hold anything, also a file that fills the disk
- Pull: `complete_pulled_database` (`storage/cloud/pull.rs`) adds the files that only this device has to the downloaded database, before that replaces the local one. A failure must leave the vault as it was. A file that isn't on the cloud's list was deleted if that list's `deleted_nodes` has it, and is new otherwise. Don't judge by the blobs in the cloud: a storage can keep deleted ones, and a new one can be missing in a listing. The local database is gone after a pull, so what must stay known goes along: its history (`add_list_history`) and its queue of deletions (`replace_queued_deletions`). Each device only deletes the blobs of files that were deleted on it. Don't queue other blobs because they aren't on the list: another list can still need them, and a leftover is better than a lost file. Only files with blobs come along, so small files are packed first. During the download the user can open another vault, or give this one new keys with a recovery. So `complete_pull` checks with `begin_vault_operation` that it still has the right one, and reads the key again: the list with the old keys must not open. A lock doesn't stop a pull, so remove what it left only with `lock_out_sync`, as `prepare_opened_vault` does. Remove a downloaded list with `remove_pulled_database`, never only the `.db` file: SQLite would play a leftover journal back into the next one
- Never replace the header of a copy with other keys on its own: `storage/cloud/key_upload.rs` first sends the manifest that fits it under its own name (the next manifest), so the copy opens wherever the upload stops. Fetch a vault with `download_manifest_for_header`, and only with the salt of the header in the storage. A pull uses `download_manifest_to_pull`, because a next manifest that isn't newer would undo changes. `remember_seen_manifest` is only for the checksum of the usual manifest. Every push and backup ends with `remove_next_manifests`, without a note of what is left: it only removes those of salts that this vault knows, because another device can be changing the keys
- Deleting in the cloud (invariant 22): headers and lists with `delete_for_good`, blobs with `move_to_trash`. Delete several blobs only with `Deletions` (`storage/cloud/deletions.rs`): one after another takes hours, and rclone's `job/batch` isn't faster. It never says which ones failed, so keep every path that it doesn't return. The queue is read before the list is sent, because a blob that is queued later is still on that list. On Backblaze B2, `delete_for_good` doesn't use rclone, because that only deletes the newest version and the one before it comes back. B2 also keeps what was replaced, so whoever sends a header and a list calls `remove_old_lists` (`storage/cloud/old_versions.rs`) when both are there, next to `remove_next_manifests`. Deleted blobs go after 30 days (`empty_trash_once_a_day`). A new kind of file in the vault's folder must be added to `old_versions_of` in `storage/cloud/b2_versions.rs`, and to `is_partial_upload` in `storage/cloud/rclone.rs`
- Backup destinations (`storage/cloud/backup.rs`): `push_vault` puts the blobs in the queue (`pending_backup`) before it uploads the first one, so that the backups get them wherever the sync stops. Each backup also gets the blobs that its folder turns out to miss, and loses those that the vault no longer has, but only once the new manifest is there. There is only this one kind of backup: the key of a deleted file is gone, so a backup that kept its blobs would keep something that nobody can open
- Everything in a backup that fails is saved with `record_backup_failure` and tried again, never only logged: blobs, manifest, header and the check of the folder
- `syncs` and `deleted_nodes` are never emptied, because a device can stay away for years. A trigger on `nodes` fills `deleted_nodes`, also for everything in a deleted folder
- `rollback_snapshot_counter`: SQLCipher-specific on `SqlCipherMetadataStore` (not `MetadataStore`); push-only after manifest-upload failure; enforce current counter = previous+1 before rollback. The ID of the sync stays: the list can have arrived although the answer was lost
- `list_sync_chunks`: SQLCipher-specific on `SqlCipherMetadataStore`; returns alphabetical `(blob_name, blake3_checksum)` pairs
- Fisher-Yates upload-order randomisation: `rand::rngs::SysRng` in production; deterministic seeding only under `#[cfg(test)]`
- Remote paths pass `^[a-zA-Z0-9._/-]+$` (reject `..` and leading `/`); error texts of rclone lose the lines that match `token|key|secret|password|credential|auth`

## EXIF stripping
- Always done before encryption for `image/jpeg`, `image/png` (magic bytes, not extension); strips metadata in RAM — disk file never modified; MP4/QuickTime and TIFF excluded; unsupported containers pass through
- Drops only what is known to be metadata (`is_jpeg_metadata`, and the chunk names in `strip_png_metadata`). Unknown blocks and chunks stay, because they can hold data the user needs, such as the temperatures from a thermal camera. The exceptions are APP1, APP2, APP12 and APP13 in a JPEG, where metadata normally is: there, only known data stays
- Keeps the rotation, as a new EXIF block with nothing else
- Never loses the picture: if a photo can't be read up to its picture data, `strip_exif` returns the original bytes with `metadata_kept`, and the window names the photo (only while that vault is open)

## Deletion & Staging
- Transaction order: read blob names → enqueue `pending_deletions` → delete node (CASCADE removes chunks) → commit → delete local staging blobs
- `storage::vault_ops::delete_file` is the orchestration entry point
- Staging path: `vaults/<vault_id>/staging` from `ui::vault_paths::vault_staging_dir`, with `pending/` (waiting for upload) and `cache/` (downloaded). Only the two recovery ceremonies use `staging::default_staging_directory`
- Orphan cleanup runs when a vault is opened, not when the app starts. So nothing that began before a lock may still put a blob on the list: see `auth/session/vault_files.rs`. `upload_file` and `flush_epoch_buffer` don't check that, so use them only in tests or where no vault can be open
- `cleanup_orphaned_blobs`: delete only files where extension=`.blob`, stem=UUID v4, stem absent from `chunks.blob_name`; `ErrorKind::NotFound` on delete = success
- `list_all_blob_names`: SQLCipher-specific, must not be added to `MetadataStore`

## I/O, Errors, Traits
- Stream via `BufReader`/`BufWriter`; async only (`tokio::io`)
- `StorageError::from_crypto`: checksum mismatches → `ChecksumMismatch`; decryption/AEAD tag mismatches → `DecryptionFailed`; all other crypto failures → `Database`
- `MetadataStore` for manifest; `CloudTransport` for Rclone (`&str` cloud-root-relative, forward slashes; `BlobName` for chunk filenames)
- Not on `MetadataStore`: sharing/session CRUD — use `SharingStore` or SQLCipher-specific accessors
- SQLCipher-only: `rollback_snapshot_counter`, everything in `storage/list_history.rs`, `list_sync_chunks`, `list_all_blob_names`
