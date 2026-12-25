---
paths:
  - "src-tauri/**/*.rs"
---

# Rust

- Layout: one concern per file; `mod.rs` re-exports only + `error.rs` + `types/` subfolder
- Newtypes in `types/`: `FileKey`, `ChunkIndex`, `NodeId`, `VaultId`, `BlobName`
- `ZeroizeOnDrop` + `secrecy::SecretBox<T>` for all key types; encrypt/decrypt in-place on `&mut [u8]`
- Borrowed signatures: `&[u8]` not `&Vec<u8>`, `&str` not `&String`
- Trait boundaries: `CloudTransport`, `KeySource`, `MetadataStore`
- The app's own folders come from `platform::application_directories`, never from `dirs` directly, so tests stay out of the real ones
- No `unwrap()`/`expect()` in production — use `?`; errors are `thiserror` enums
- `///` on public items, and on private ones where something isn't obvious; `//` in function bodies only to explain why, never what
- Stream via `BufReader`/`BufWriter`; all I/O async (`tokio::io`) — never block Tauri thread
- `unsafe` requires `// SAFETY:` comment explaining soundness and invariants
- Test naming: `test_<unit>_<scenario>_<expected_outcome>`; `unwrap()`/`expect()` allowed only in `#[cfg(test)]`
- Every `thiserror` variant must have a test that triggers it
- `cargo fmt --all` + `cargo clippy --workspace --all-targets --all-features -- -D warnings` before commit
