# Arx Runa

Zero-knowledge bring-your-own-cloud file encryption. Client encrypts before upload; cloud receives opaque blobs only — no keys, names, or metadata.

## Hard rules
- Never write unencrypted sensitive data to disk
- `docs/architecture/design-invariants.md` has the rules the code must always follow
- Finish what you start: no TODOs and no "deferred" parts.
- Fix the cause, not the symptom. Choose the design you would choose if you started today: it solves the whole problem, and it is logical, easy to understand, hard to use wrong and easy to build on. Don't judge it by its number of lines or by how little it changes.
- Until version 1.0, nothing has to stay compatible: app versions, vaults and the files in the cloud may all change. Don't write code just to support older ones. Remove this rule at 1.0.
- If a better design needs more than the task, don't build it unasked, and don't stay silent about it: show both options with their price, and let the user choose.
- No abbreviations in names: `chunk_index` not `chunk_idx`. Rust keywords, acronyms (AEAD, KDF, HKDF) and `db`, `conn` and `tx` are fine.
- Targets Win/macOS/Linux; preserve behavior across all three; platform-specific code requires equivalent or documented limitation

## Working on your own
- Decide small things yourself. Ask first if something changes the security design, what users see, or can lose data.
- Work on a local branch from `master`, and leave the changes uncommitted. Don't commit, push or open pull requests: the user reads the changes first and does all three. The exception is `/release`. Merge to `master` only in `/release` or when the user says so.
- Never push a version tag outside `/release`: it publishes the app to users.
- Stay on the task. Write other problems and doubts you find in `docs/known-issues.md`, by the rules at its top, instead of fixing them, and tell the user directly if one can lose data. Problems in your own change get fixed, not listed.
- Fixing something in a command file (`src-tauri/src/ui/*_commands.rs`)? First move the logic you need to change to `auth`, `storage` or `sharing`, without changing what it does. Then fix it there, with a scenario test. Move only what the fix touches. Issue 61 in `docs/known-issues.md` has the plan.
- A bug fix starts with a test that fails. All tests pass before you say you're done (about a minute). If you changed how the app talks to a cloud, run the tests on the real clouds too.
- After a change to the window, look at it with `run-app`.

## Docs
- Always correct: `docs/how-it-works`, `docs/use-cases`, `docs/guides`, `docs/download.md`, `docs/known-issues.md`, `docs/architecture/design-invariants.md` and `.claude/rules`. If a change makes one of them wrong, fix it in the same change.
- `CHANGELOG.md` says what users notice in each version. If they would notice your change, add a line under "Unreleased" in the same change, in words that a user understands. Leave out problems that no released version had.
- History, not updated: everything else in `docs/`. It explains why things are as they are. If it disagrees with the code, the code is right. A big new decision gets a new, short record in `docs/architecture-decisions`.
- `docs/known-issues.md` lists every known bug and improvement, and is the only plan for what to do next. Check it before looking into a bug. Don't start anything under "Ideas for later" unless asked.

## Commands
Run from the repo root. Without `--workspace`, cargo skips the whole backend (`src-tauri`).
- Test: `cargo test --workspace --all-targets --all-features`
- Test on the real clouds (about a minute, needs the logins from `docs/guides/development.md`): `cargo test -p arx-runa-tauri real_cloud -- --ignored`
- Lint: `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- Format: `cargo fmt --all`
- e2e (Windows and Linux): `npm test` in `src-tauri/tests/e2e`. It builds the app first; `E2E_SKIP_BUILD=1` reuses the last build, but never after `cargo test` or `cargo build`: they leave an app with an empty window. Setup: `docs/guides/development.md`.

## Lookup
- Library APIs → context7
- Rust definitions, callers and types → the LSP tool. The first lookup after a start can come back empty: try again, and check an empty answer with Grep.
- Text and docs → Grep

## Compact instructions
When the conversation is summarized, always keep:
- what the user decided and why, and what they said no to
- the limits and risks that the work must take into account
- what is done, what is left, and what isn't tested
- problems that aren't fixed or written down yet

## Replies
- Simple, precise and short: no filler, sycophantic openers, closing fluff, preamble before tool calls, or summaries nobody needs
- Use plain words, and explain technical terms
