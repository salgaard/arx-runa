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
- All I/O commands `async`; long-running ops use `tauri::ipc::Channel<T>` for streaming
- `get_file_content` non-streaming; reject files > 50 MiB with `InvalidInput`
- Validate vault-relative paths: allowlist + explicit traversal/absolute-path rejection (not denylist-only)
- Password-bearing IPC: immediately convert `String` to `Zeroizing<Vec<u8>>`, scrub String backing bytes, drop original
- `tauri::State<T>` for config — never for keys (mlocked memory)
- `From<StorageError>` maps real variants (`Database`, `NotFound`, `ChecksumMismatch`, `Io`, `WrongKey`, `ConstraintViolation`)
- `storage::SyncError` and `storage::CloudTransportError` are the canonical cloud-error inputs for IPC sanitisation
- `AppState.database` is `Arc<RwLock<Option<SqlCipherMetadataStore>>>`; no separate `DatabaseConnection` type
- `AppState.cloud_transport` is `Arc<RwLock<Arc<dyn CloudTransport>>>`; `NoOpCloudTransport` default; `RcloneTransport` installed on `authenticate`/`create_vault`, reset on `lock`/`delete_vault`; write lock held only during swap — never across long ops
- `"device-event"` Tauri event: `{ kind: "mounted" | "unmounted", mountPath: String }` (camelCase serde); emitted from `DeviceMonitor::watch()` via `Builder::setup()` subscriber; `emit` errors logged at `warn!`, don't terminate loop
- Zero-Trace audit tests: `src-tauri/src/ui/security_audit.rs` `#[cfg(test)] mod security_audit`; `cargo test -p arx-runa-tauri ui::security`; must NOT embed real secret data

## Config / Capabilities / Build / Plugins
- CSP: `default-src 'self'` with explicit local-only directives; `withGlobalTauri: true` for Leptos WASM IPC + strict CSP; never `dangerousRemoteDomainIpcAccess`; explicit `security.capabilities`; sign release builds
- Capabilities: deny-by-default; never `"windows": ["*"]` with sensitive permissions; no remote URLs; scope `$APPDATA`, `$DOCUMENT` only
- Command whitelist: `AppManifest::commands()` in `src-tauri/build.rs`; a new command goes there, in `generate_handler!`, and as `allow-<command>` in `src-tauri/capabilities/default.json`
- Never expose: key material, internal paths, debug commands
- Plugins: minimal surface; never `shell` (general), `http`, `clipboard`, unrestricted FS; `tauri-plugin-shell` allowed only with scoped `shell:allow-execute` for `rclone` sidecar (`{ "name": "rclone", "sidecar": true }`); OAuth via `tauri_plugin_opener`; `tauri-plugin-dialog` for `dialog:allow-open`; `dialog:allow-save` only where command-contracted destination path is required
