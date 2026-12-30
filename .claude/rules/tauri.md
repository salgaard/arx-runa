---
paths:
  - "src-tauri/src/ui/**"
  - "src-tauri/tauri.conf.json"
  - "src-tauri/capabilities/**"
  - "src-tauri/build.rs"
---

# Tauri

> Design (history): `docs/architecture/designs/tauri-ipc-and-frontend/design.md`

## IPC / UI (`src/ui/`)
- Commands stay thin: check input, call the backend, map the error. New logic and SQL go in `auth`, `storage` or `sharing`
- Sanitise before IPC: no key material, no paths, no stack traces; return generic message; log details server-side (`RUST_LOG=debug`)
- UI knows: `vault_id`, status, display metadata — never raw keys
- Decrypted files stay in memory, also for previews and for files from others: never a temporary file. Only a file that the user saves is written, and only to the folder they chose
- Long commands (sync, backup, upload, download, sharing) must hold back the automatic lock, but not the lock button: see `.claude/rules/auth.md`. Only adding files does so far (`SessionManager::add_file`)
- Commands that sync, replace the database, or change the primary storage, the keys or the recovery phrase take `sync_mutex` with `lock_out_sync(&state)?`, so they never run at the same time
- All I/O commands `async`; long-running ops use `tauri::ipc::Channel<T>` for streaming
- `get_file_content` non-streaming; reject files > 50 MiB with `InvalidInput`
- Validate vault-relative paths: allowlist + explicit traversal/absolute-path rejection (not denylist-only)
- Password-bearing IPC: immediately convert `String` to `Zeroizing<Vec<u8>>`, scrub String backing bytes, drop original
- `tauri::State<T>` for config — never for keys (mlocked memory)
- Errors reach the window only as `IpcError`: map them in `ui/error.rs`, not in each command
- The open database belongs to the session, not to `AppState`: get it with `session_manager.get_metadata_store()`, which returns `Option<Arc<SqlCipherMetadataStore>>` (`None` when the vault is locked)
- `AppState.cloud_transport` is `Arc<RwLock<Arc<dyn CloudTransport>>>`; `NoOpCloudTransport` default; `RcloneTransport` installed on `authenticate`/`create_vault`, reset by `lock_session` and `delete_vault`, and before another vault is connected. After the idle-timeout lock it is still there, but closed; a command that is useless without a storage gets it with `connected_storage(&state)`, which tells the user how to add one; write lock held only during swap — never across long ops
- `"device-event"` Tauri event: `{ kind: "mounted" | "unmounted", mountPath: String }` (camelCase serde); emitted from `DeviceMonitor::watch()` via `Builder::setup()` subscriber; `emit` errors logged at `warn!`, don't terminate loop
- Zero-Trace audit tests: `src-tauri/src/ui/security_audit.rs` `#[cfg(test)] mod security_audit`; `cargo test -p arx-runa-tauri ui::security`; must NOT embed real secret data

## Config / Capabilities / Build / Plugins
- CSP: `default-src 'self'` with explicit local-only directives; `withGlobalTauri: true` for Leptos WASM IPC + strict CSP; never `dangerousRemoteDomainIpcAccess`; explicit `security.capabilities`. Updates are signed with the updater key; the app itself isn't code-signed
- Capabilities: deny-by-default; never `"windows": ["*"]` with sensitive permissions; no remote URLs. The window gets `core:default`, the two file dialogs and the app's own commands, nothing else: a test in `ui/security_audit.rs` checks it
- Command whitelist: `AppManifest::commands()` in `src-tauri/build.rs`; a new command goes there, in `generate_handler!`, and as `allow-<command>` in `src-tauri/capabilities/default.json`
- Never expose: key material, internal paths, debug commands
- Plugins: minimal surface; never `shell`, `http`, `clipboard` or file system access. Only the backend starts rclone, with `ProgramOfTheApp` (`platform/program_of_the_app.rs`), so that it ends with the app, also after a crash. Links open through the `open_url` command; `dialog:allow-save` only where a command needs a destination path
