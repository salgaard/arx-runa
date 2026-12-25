# Arx Runa

Zero-knowledge bring-your-own-cloud file encryption. Client encrypts before upload; cloud receives opaque blobs only — no keys, names, or metadata.

Design sources: `docs/architecture/designs/*/design.md` · `docs/architecture/design-invariants.md`. Canonical contract: each `## Contract Surface` section. If a change makes a doc, diagram or rule wrong, fix it in the same change.

## Naming
No abbreviations: `chunk_index` not `chunk_idx`. Rust keywords and acronyms (AEAD, KDF, HKDF) exempt.

## Hard rules
- Never write unencrypted sensitive data to disk
- User handles git — don't commit
- Finish what you start: no TODOs and no "deferred" parts. The project is in its final stage, so the work is fixing errors and hardening.

## Known issues and report
- `docs/known-issues.md` lists every known bug and improvement. Check it before looking into a bug. Don't start anything under "Ideas for later" unless asked.
- "The report" / "rapporten" is `docs/report/arx-runa-bachelorrapport.md`. It is handed in: read it, but don't change it.

## Commands
Run from the repo root. Without `--workspace`, cargo skips the whole backend (`src-tauri`).
- Test: `cargo test --workspace --all-targets --all-features`
- Lint: `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- Format: `cargo fmt --all`
- e2e (Windows and Linux): `npm test` in `src-tauri/tests/e2e`. It builds the app first; `E2E_SKIP_BUILD=1` reuses the last build. Setup: `docs/guides/development.md`.

## Platform
Targets Win/macOS/Linux; preserve behavior across all three; platform-specific code requires equivalent or documented limitation.

## Output
- Simple, precise and short: no filler, sycophantic openers, closing fluff, preamble before tool calls, or summaries nobody needs
- Multi-step: `step → result → next`

## Lookup
- Library APIs → context7
- Rust definitions, callers and types → the LSP tool; text and docs → Grep
