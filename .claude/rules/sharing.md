---
paths:
  - "src-tauri/src/sharing/**"
  - "src-tauri/src/storage/sharing.rs"
---

# Sharing

> Design (history): `docs/architecture/designs/file-sharing/design.md`

- `SharingStore` is the sharing storage boundary in `sharing::store`; never extend `MetadataStore` with sharing-specific methods
- `sharing::` treats `vault_identity` as read-only; identity generation stays in `auth::ceremonies::create::create_vault`
- Contact fingerprints are made only in `sharing::identity`. They are 8 bytes today, which is too short: see issue 19 in `docs/known-issues.md`
- Never log X25519 public-key bytes; `Debug` must not print raw public-key bytes
- All HPKE open failures (KEM decap, CTX commitment mismatch, stream decrypt) emit `SharingError::AuthenticationFailed` with no source context; error text must not include `enc`, ciphertext, or CTX tag bytes
- `SharingError::AuthenticationFailed` → `IpcError::AuthenticationFailed` with fixed user-safe string; `ipc` adapters must never include KEM/CTX context bytes
- Contacts CRUD in `storage::sharing`; do not colocate in `storage::sqlcipher` — mirror destination-session split
- Revocation blob deletion: with `Deletions`, like all blobs; if some are left, return `SharingError::RevocationPartial { left }` with `shares.revoked_at` unchanged (retryable)
- Shares never contain the vault's own `file_key`: `sharing::cloud` re-encrypts under a fresh share key, so revocation doesn't rotate `file_key`
- A share is made in two parts: `prepare_share` does everything in the cloud, in `run`, and `NewShare::save` notes it in the vault, in `finish` together with the package file. A lock in between leaves encrypted parts and a login in the cloud that nobody has. Revoking has a fixed order, because a lock can stop it anywhere: the login, the snapshot (`remove_unshared_snapshot`), the encrypted parts, and the note about it last. Without its snapshot, no new share can use parts that are half gone: `insert_share` checks that in the same transaction
- What is finished on this computer never waits for a receipt: send it in a `run` of its own (`Receipt::send`), so that a lock can't turn a saved file or an imported share into an error
- A file that is only needed for a moment gets its path from `temporary_file` (`storage/staging.rs`), so that nothing is left when a lock stops the work
- `prepare_share` stops with `StorageEmptied` if nothing of the vault is left in its storage (`is_storage_emptied`). The app tells the user to delete the new folder that rclone may have made, and a share there would go with it
- The snapshot and the shared blobs only go with the last active share of a `file_share_id`; before that, they stay for the other recipients
- Files from others are opened and saved only with `ReceivedFiles` (`sharing/received_file.rs`). Everything in a share package comes from somebody else, so check it before it is used: the sizes decide how much memory is needed. IDs are a `Uuid`, never text, because they become names of files. The file name can be any text, also a path: only show it, or give it to `open_save_dialog`, which makes a name of it
- The other person can write in the shared folder too, so give `download_blob` the exact size of a chunk or the largest one of a receipt (`fetch_received_share_to_local`, `read_receipt`)
- Connect to the cloud of somebody else only with `connect_to_sender`: it gets its own rclone, and its login is checked in `sharing/received_remote.rs`. The receiver's login for a share is made and removed in `storage/cloud/share_login.rs`
