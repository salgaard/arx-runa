---
paths:
  - "src-tauri/src/memory/**"
---

# Memory protection

Platform-specific mlock/VirtualLock. Isolate unsafe in minimal submodules; expose only safe interfaces.

- Unsafe in smallest submodule (e.g., `src-tauri/src/memory/platform/unix.rs`); outer module wraps in safe RAII types (`SecureBytes<N>`)
- Safety comments: see rust.md
- Safe wrapper: lock on construction, unlock on drop; `ZeroizeOnDrop` — clear before unlock; no raw pointer exposure in public API
- Locked memory comes from `key_pages.rs`, never from the heap: one unlock ends the lock of everything on the page. Lock as few pages as possible, because some Linux systems only allow 64 KB and SQLCipher takes most of it
- mlock failure for session keys = hard error (no silent degradation); return `Result::Err` with actionable guidance, not panic
- mlock/VirtualLock wrapper exposes `Result<(), MemoryLockError>`; callers map into their own error enum (e.g., `AuthenticationError::MemoryLockFailed`)
- Zero-Trace: decrypted plaintext is RAM-only — never write decrypted file content to temp files, OS caches, thumbnails, or any disk path; transient in-memory existence is the only permitted form
