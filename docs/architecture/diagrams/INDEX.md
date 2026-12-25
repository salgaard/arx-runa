# Diagram Index

> **History:** the diagrams were made while the app was designed, and they aren't kept up to date. If something here disagrees with the code, the code is right.

Mermaid diagrams for Arx Runa architecture and flows.

## Organization

**Design-specific diagrams** are co-located with their design documents:
- See `docs/architecture/designs/<design-name>/diagrams/` for diagrams specific to that design
- Examples: Authentication Flow, Chunk Pipeline, Cloud Sync Sequence, etc.

**Cross-cutting diagrams** (below) remain in this central directory:
- End-to-End Encryption Flow — spans auth, crypto, storage

## Cross-Cutting Diagrams

| Diagram | Type | File | Related modules |
|---------|------|------|----------------|
| [End-to-End Encryption Flow](end-to-end-encryption-flow.md) | `sequenceDiagram` | `end-to-end-encryption-flow.md` | `src-tauri/src/auth/`, `src-tauri/src/crypto/`, `src-tauri/src/storage/` |
| [Module Dependency Graph](module-dependency-graph.md) | `flowchart TD` | `module-dependency-graph.md` | All modules (cross-cutting) |

## Design-Specific Diagrams

Design-specific diagrams have been moved to their respective design folders:

| Diagram | Location | Related Design |
|---------|----------|----------------|
| Authentication Flow | [`authentication-flow.md`](../designs/authentication-and-session-management/diagrams/authentication-flow.md) | Authentication & Session Management |
| Chunk Pipeline | [`chunk-pipeline.md`](../designs/chunking-and-manifest/diagrams/chunk-pipeline.md) | Chunking & Manifest |
| Cloud Sync Sequence | [`cloud-sync-sequence.md`](../designs/cloud-synchronisation/diagrams/cloud-sync-sequence.md) | Cloud Synchronisation |
| Key Derivation Tree | [`key-derivation-tree.md`](../designs/cryptographic-primitives/diagrams/key-derivation-tree.md) | Cryptographic Primitives |
| Key Derivation — Recovery Slot | [`key-derivation-recovery-slot.md`](../designs/cryptographic-primitives/diagrams/key-derivation-recovery-slot.md) | Cryptographic Primitives |
| Chunk Encryption Flow | [`chunk-encryption-flow.md`](../designs/cryptographic-primitives/diagrams/chunk-encryption-flow.md) | Cryptographic Primitives |
| Key Derivation Flow | [`key-derivation-flow.md`](../designs/cryptographic-primitives/diagrams/key-derivation-flow.md) | Cryptographic Primitives |
| Manifest Schema | [`manifest-schema.md`](../designs/chunking-and-manifest/diagrams/manifest-schema.md) | Chunking & Manifest |
| File Sharing Flow | [`file-sharing-flow.md`](../designs/file-sharing/diagrams/file-sharing-flow.md) | File Sharing |

---

