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
- Tests run at the same time as each other and as other test runs. Save files in `tempfile` folders or the app's own folders (each `#[tokio::test]` has its own), never under a fixed name in a shared folder. A busy computer must not make a test fail: one with a short timeout uses `#[tokio::test(start_paused = true)]`, or a generous limit if it starts a real program, because the paused clock doesn't wait for that
- Test the errors that a user can meet or that the code reacts to, not every variant
- `cargo fmt --all` + `cargo clippy --workspace --all-targets --all-features -- -D warnings` before commit
