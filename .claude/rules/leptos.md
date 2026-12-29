---
paths:
  - "src/**/*.rs"
---

# Leptos Frontend

> Design (history): `docs/architecture/designs/tauri-ipc-and-frontend/design.md`

- Pass signals (not `.get()` values) for reactivity; derived signals (`move || ...`) for computed — not Effects
- `.get()` clones, `.read()` borrows — prefer `.read()` for complex types
- `#[prop(into)]` with `Signal<T>` for flexible props; component body runs ONCE — reactive logic in closures
- Async: `leptos::task::spawn_local`, with signals for `loading` and `error`; `LocalResource` for lists that reload. The app doesn't use `Action`
- An answer can arrive after the user has moved on: compare a counter before writing it to state, as `VaultActions::navigate` does
- Zero-Trace: no localStorage/sessionStorage/IndexedDB/service workers for sensitive data
- Zero-Trace: never log keys, passwords, or decrypted content; zeroize password strings before clearing UI state; clear UI state when vault locks
- All Tauri IPC via `invoke_command` / `invoke_command_with_channel` in `src/invoke.rs`, with request and response types in `src/ipc_types/` — backend handles crypto
- A command that reports `ProgressUpdate` runs with `CommandProgress::invoke` (`src/transfer.rs`), which shows its window for as long as it runs. Nothing else opens or closes that window: the user can't, and it covers the whole app
- `DestinationSelector` reports a `StorageChoice`: the complete storage, or a message with what is missing. A form keeps that as it is and never builds a storage itself
- What only one page shows is loaded by that page, not copied into a state struct, where it gets outdated. Settings asks `get_unlock_methods` when it opens, and again after each `SessionActions::note_key_change()`: call that after every attempt to change the keys or the recovery phrase
- Reuse `src/components/`. Colours are the theme names in `input.css` (`iron`, `stone`, `steel`, `rune`, `bone`), not Tailwind's own
- Hook pairs: `use_session/use_session_actions`, `use_vault/use_vault_actions`, `use_sync/use_sync_actions` — panic with `"<Provider> must wrap the component tree"` if provider missing
- Actions pattern (`VaultActions`, `SessionActions`, `SyncActions`) is the Zero-Trace enforcement point — every new field added to any state struct must be cleared in the corresponding `Actions::clear()`
- Provider hierarchy: `SessionProvider > VaultProvider > SyncProvider` in `src/app.rs`
