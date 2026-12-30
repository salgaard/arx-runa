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
- `create_share` stops with `StorageEmptied` if nothing of the vault is left in its storage (`is_storage_emptied`). The app tells the user to delete the new folder that rclone may have made, and a share there would go with it
- `revoke_share` deletes the shared blobs and the `file_shares` snapshot only for the last active share of a `file_share_id`; before that, they stay for the other recipients
- Files from others are opened and saved only with `ReceivedFiles` (`sharing/received_file.rs`). Everything in a share package comes from somebody else, so check it before it is used: the sizes decide how much memory is needed. IDs are a `Uuid`, never text, because they become names of files. The file name can be any text, also a path: only show it, or give it to `open_save_dialog`, which makes a name of it
- The other person can write in the shared folder too, so give `download_blob` the exact size of a chunk or the largest one of a receipt (`fetch_received_share_to_local`, `read_receipt`)
- Connect to the cloud of somebody else only with `connect_to_sender`: it gets its own rclone, and its login is checked in `sharing/received_remote.rs`. The receiver's login for a share is made and removed in `storage/cloud/share_login.rs`
