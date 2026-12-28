---
paths:
  - "src-tauri/src/crypto/**"
---

# Crypto

> Design (history): `docs/architecture/designs/cryptographic-primitives/design.md`

- Cipher: `XChaCha20Poly1305` only (192-bit nonce); AES-GCM rejected
- Nonces: 24 bytes via CSPRNG per chunk — never sequential/derived
- Chunk AAD: `file_id || chunk_index` (big-endian); `file_key_wrapped` AAD = `file_id.as_bytes()` (16-byte UUID, same identity as the node); manifest backup AAD = `vault_id.as_bytes()` (16 bytes)
- Recovery slot AAD (mandatory): `b"arx-runa recovery v1" || vault_id_bytes` — use `wrap_master_key_for_recovery`/`unwrap_master_key_from_recovery`, never `wrap_file_key`
- A chunk with the wrong AAD can't be decrypted; without AAD, chunks could be swapped or reordered unnoticed
- Wire format: `[24B nonce | ciphertext | 16B tag]`; BLAKE3 checksum over encrypted blob (not plaintext)
- `verify_checksum` returns `VerifiedBlob`; `decrypt_chunk` accepts only `VerifiedBlob` — skipping is a compile error. `decrypt_chunk_without_checksum` is only for files from others, because a share package has no checksums
- Key derivation: never use `master_key` directly — derive via HKDF; per-file: random `file_key` wrapped with `key_encryption_key`
- HKDF info strings: globally unique per derived key — reuse = silent key collision; format `b"arx-runa-<purpose>"`; check invariant 3 in `docs/architecture/design-invariants.md` and the constants in `crypto/hkdf.rs` before adding one, and add the new one to invariant 3
- Argon2id: m=65536 KiB, t=3, p=4 (RFC 9106 §4)
- Memory/safety: see rust.md
