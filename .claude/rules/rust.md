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
- Errors are `thiserror` enums, passed on with `?`. No `unwrap()` in production; `expect("why it can't fail")` only where failure is impossible, such as a fixed regex
- `///` on public items, and on private ones where something isn't obvious; `//` in function bodies only to explain why, never what
- Stream via `BufReader`/`BufWriter`; all I/O async (`tokio::io`) — never block Tauri thread
- `unsafe` requires `// SAFETY:` comment explaining soundness and invariants
- Test naming: `test_<unit>_<scenario>_<expected_outcome>`; tests may use `unwrap()` and `expect()` freely
- Test the errors that a user can meet or that the code reacts to, not every variant
- `cargo fmt --all` + `cargo clippy --workspace --all-targets --all-features -- -D warnings` before commit
