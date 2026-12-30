---
paths:
  - "src-tauri/src/auth/**"
---

# Auth

> Design (history): `docs/architecture/designs/authentication-and-session-management/design.md`

- Tier 1: `master_key = Argon2id(password, salt)`; Tier 2: `master_key = Argon2id(password || key_file_bytes, salt)` — selected at vault creation, applies to entire vault
- USB key file (Tier 2): 32 bytes random entropy, not device serial; mandatory factor — no password-only fallback; no TOTP (must be deterministic for KDF)
- Salt in unencrypted vault header (cloud) — needed before derivation; HKDF-SHA256 derives vault keys from `master_key` — see crypto.md for Argon2id parameters
- Session: read key file once at start; hold derived keys in mlocked memory; timeout = zeroize all keys then drop; never persist to disk
- While a vault is open, the session remembers its ID and what opens it (`OpenVault`, made from its header), so the window never reads the header file. Installing or swapping keys needs one. A change of the header without new keys, such as a new recovery phrase, must call `update_open_vault`
- Check session state before any session-scoped work; re-auth while `Active` returns `SessionAlreadyActive` — call `lock()` first
- `reset_timer()` must be called by IPC dispatcher on every Tauri command invocation while session is `Active`
- What must be finished once it has begun, such as a key change, holds `let _guard = session_manager.begin_operation()?;`. Every lock waits for it, without a limit, and it fails once a lock has begun. So never hold one while something can take long or stand still, such as a transfer or reading the user's file. That runs in `run_until_locked`, and each piece of data that arrives calls `reset_timer()`, so the automatic lock only comes when nothing arrives any more: `add_file` shows how. Don't go by finished parts: a photo is read completely before its first part, which can take long on a slow drive. Sync, backup and download don't do this yet, see issue 58 in `docs/known-issues.md`
- Work that writes a login to disk or changes the vault after something slow holds `begin_vault_operation(vault_id)`: it fails if the vault was locked meanwhile, and the lock waits for it. Slow work that can be dropped halfway, such as checking a backup, runs in `run_until_locked`, and the lock is only done when that work has been dropped. But the database and `spawn_blocking` work on another thread, which goes on when the work is dropped. So a step that must be done or not begun before the vault opens again goes after `run_until_locked`, under a guard that the work takes at its end
- Files from the computer come into an open vault only through `add_file` and `pack_small_files` (`auth/session/vault_files.rs`). Opening a vault removes parts that aren't on the list, so a file that is put on the list after a lock has no contents
- A lock that has begun always finishes. Activity only takes back a timeout that still waits for an operation
- `SessionEvent` must never contain secret material
- Auth backoff: delay = min(30s, 2^(attempts-1) s) before returning `InvalidCredentials`; counts consecutive failures after KDF derivation; resets on successful session installation
- Key accessor methods invoke closures under session read lock — no key buffer may escape the closure
- Errors: `InvalidCredentials` (wrong password or key file — caller cannot distinguish); `KeyFileNotFound` (no 32-byte file matches vault header BLAKE3 hash — does not reveal password status); other: `MemoryLockFailed`, `VaultHeaderInvalid`, `InvalidRecoveryPhrase`, `NoRecoverySlot`, `SessionAlreadyActive`, `KeyChangeUnfinished` (a header with other keys is waiting; unlocking finishes the change), `SyncNeeded` (the copy in the cloud doesn't have the current keys), `KeysChangedElsewhere` (the cloud has keys that this vault never had), `KeyChangeUnfinishedElsewhere` (the same, but the other device hasn't sent everything yet), `OldKeysSyncedElsewhere` (another device has synced with keys that this vault has replaced), `StorageEmptied` (the vault was in its storage, and nothing of it is there now, so nothing may be written there), `CloudHasNewerFiles` (sync before changing the keys), `KeyFileAlreadyExists` (a new key file never replaces a file; checked before anything changes), `NewKeyFileInVaultsFolder` (nor is it saved among the vaults), `KeyFileMustMove` (the key file is in a vault's folder that a fetch has to move), `VaultAlreadyOnThisComputer` (fetching a vault that has a header here, so the app already shows it), `VaultFilesInUse` (the files on this computer can't be read or moved now; never take that for other keys or damage), `RecoveredVaultInUse` (a recovery has already changed the vault, but its files are in use, so it couldn't be opened: never tell the user then that nothing was changed), `OldCopyPutAside` (a recovery has failed, but the old copy is in `replaced-vaults` already)
- Never log key file contents or derived keys
- Ceremony and recovery slot rules: see auth-ceremonies.md (loads automatically on src-tauri/src/auth/ceremonies/**)
