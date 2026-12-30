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
- A command that can take long has a `VaultHandle` as an argument, and works in `run` or `finish`: see `.claude/rules/auth.md`. If no vault is open, Tauri answers with `vaultLocked` before the command begins (`ui/vault_argument.rs`). Give a new command one too
- Commands that sync, replace the database, or change the primary storage, the keys or the recovery phrase take `lock_out_sync(&vault)?`, so they never run at the same time
- All I/O commands `async`; long-running ops use `tauri::ipc::Channel<T>` for streaming
- `get_file_content` non-streaming; reject files > 50 MiB with `InvalidInput`
- Validate vault-relative paths: allowlist + explicit traversal/absolute-path rejection (not denylist-only)
- Password-bearing IPC: immediately convert `String` to `Zeroizing<Vec<u8>>`, scrub String backing bytes, drop original
- `tauri::State<T>` for config — never for keys (mlocked memory)
- Errors reach the window only as `IpcError`: map them in `ui/error.rs`, not in each command
- `AppState` holds nothing of the open vault. The database, keys, storage and folders come from the `OpenVault` that `run` and `finish` give. Short commands still get the database with `session_manager.get_metadata_store()`, see issue 134
- Without a storage, `OpenVault::storage()` is `NoStorage`, and `is_configured()` is `false`. A command that is useless without one gets it with `connected_storage(vault)`, which tells the user how to add one. Whoever changes the primary storage calls `connect_storage`
- `"device-event"` Tauri event: `{ kind: "mounted" | "unmounted", mountPath: String }` (camelCase serde); emitted from `DeviceMonitor::watch()` via `Builder::setup()` subscriber; `emit` errors logged at `warn!`, don't terminate loop
- Zero-Trace audit tests: `src-tauri/src/ui/security_audit.rs` `#[cfg(test)] mod security_audit`; `cargo test -p arx-runa-tauri ui::security`; must NOT embed real secret data

## Config / Capabilities / Build / Plugins
- CSP: `default-src 'self'` with explicit local-only directives; `withGlobalTauri: true` for Leptos WASM IPC + strict CSP; never `dangerousRemoteDomainIpcAccess`; explicit `security.capabilities`. Updates are signed with the updater key; the app itself isn't code-signed
- Capabilities: deny-by-default; never `"windows": ["*"]` with sensitive permissions; no remote URLs. The window gets `core:default`, the two file dialogs and the app's own commands, nothing else: a test in `ui/security_audit.rs` checks it
- Command whitelist: `AppManifest::commands()` in `src-tauri/build.rs`; a new command goes there, in `generate_handler!`, and as `allow-<command>` in `src-tauri/capabilities/default.json`
- Never expose: key material, internal paths, debug commands
- Plugins: minimal surface; never `shell`, `http`, `clipboard` or file system access. Only the backend starts rclone, with `ProgramOfTheApp` (`platform/program_of_the_app.rs`), so that it ends with the app, also after a crash. Links open through the `open_url` command; `dialog:allow-save` only where a command needs a destination path
