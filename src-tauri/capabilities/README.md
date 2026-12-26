# Capabilities

Arx Runa follows a strict deny-by-default capability model. Only the minimum
required permissions are declared; everything else is absent by design.

## What is not permitted

### Clipboard access

`tauri-plugin-clipboard-manager` is **not** declared in `Cargo.toml` and has
no capability entry in `default.json`. Clipboard write access is intentionally
withheld to prevent decrypted content from leaking into the system clipboard
where it could be read by other applications or persisted by clipboard managers.

### Outbound HTTP

`tauri-plugin-http` is **not** declared. The backend starts the bundled
`rclone` program for all cloud storage operations. The frontend never makes
direct HTTP requests.

### Programs

`tauri-plugin-shell` is **not** declared, so the window can't start any
program, not even `rclone`. Only the backend does that.

### Files and links

The window has no file system permissions, and can't open links with
`tauri-plugin-opener` directly. It uses the app's own commands, which check
the input first, for example `open_url`.

## What is permitted

| Permission                | Scope                              | Reason                                  |
|---------------------------|------------------------------------|-----------------------------------------|
| `core:default`            | Tauri's default set                | Window and events                       |
| `allow-<command>`         | The app's own commands, one by one | Everything the window asks the backend  |
| `dialog:allow-open`       | Native file picker (read)          | Vault selection, key-file selection     |
| `dialog:allow-save`       | Native file picker (write)         | Export destinations only                |

A test in `src/ui/security_audit.rs` fails if a permission of another kind is added.

## Design reference

See `docs/architecture/designs/tauri-ipc-and-frontend/design.md` §Capability
Model and §Threat Model for the full rationale.
