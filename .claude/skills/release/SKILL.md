---
description: Release a new version of Arx Runa, from the checks to the published installers.
argument-hint: "[version | check]"
disable-model-invocation: true
allowed-tools: Bash(gh pr create *) Bash(gh pr checks *) Bash(gh pr merge *) Bash(gh pr view *) Bash(gh run *) Bash(gh release *) Bash(git tag *) Bash(curl *)
---

# Release

Argument: "$ARGUMENTS"

- Empty: pick the version yourself.
- A version, such as `0.2.0`: use that one.
- `check`: do steps 1 and 2, change nothing, and say what a release would contain.

By starting this skill, the user has approved the push, the pull request, the merge and the tag, so don't ask along the way. If anything fails, stop and say what failed and how far the release got.

**The tag is the point of no return.** It publishes the installers, and every installed app is offered the update.

## 1. Check that it's ready

1. `git fetch --tags`. Nothing may be uncommitted. The release contains `origin/master` plus the commits on the current branch.
2. Read "Before a release" in `docs/known-issues.md`. Stop if something there isn't done, and say what.
3. List the commits and the diff since the last tag. Stop if something looks unfinished, or if nothing has changed for users (only docs, tests, CI or Claude files).
4. Run in the repo root, and stop at the first failure:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
   - `cargo test --workspace --all-targets --all-features`
   - `npm test` in `src-tauri/tests/e2e`
   - `cargo test -p arx-runa-tauri real_cloud -- --ignored`. If it only fails because a login isn't set, go on, and say at the end that the real clouds weren't tested.
5. No test covers the real file dialogs, a real USB drive, signing in to a cloud, or a recovery in the window. If the changes touch one of them, stop and ask the user to try it, with the matching points from `docs/notes/pre-release-checklist.md`.
6. If the vault format or database schema changed, a test must show that a vault from the last version still opens.

## 2. Version and website

1. Version: the next patch number for fixes, and the next minor number for new features. It must be higher than the last tag, or installed apps ignore it.
2. Read the diff against `docs/how-it-works`, `docs/use-cases`, `docs/guides`, `docs/download.md` and `docs/known-issues.md`. Correct what is no longer true (with `check`: list it).
3. Compare "Unreleased" in `CHANGELOG.md` with the commits since the last tag. Add what users would notice and is missing, and correct what is no longer true (with `check`: list it). Links must be full addresses, because the text is also used in another repo.

## 3. Pull request

1. `git switch -c release/vX.Y.Z`, and merge `origin/master` into it if it's behind.
2. Set `[workspace.package].version` in the root `Cargo.toml`, and run `cargo update --workspace` so `Cargo.lock` follows. In `CHANGELOG.md`, change "Unreleased" to the version and today's date, as the older versions have it, and add a new, empty "Unreleased" above it.
3. Commit as `chore(release): bump version to X.Y.Z`, push, and open a pull request to `master` with the same title. The text is the version's part of `CHANGELOG.md`.
4. `gh pr checks --watch` (about 4 minutes). It fails if the checks haven't started yet, so try again after a few seconds.
5. `gh pr merge --merge`.

## 4. Tag

1. Find the CI run for the merge commit on `master`. It tests Windows, macOS and Linux and takes about 12 minutes: `gh run watch <id> --exit-status --interval 30` in the background.
2. Only when it has passed: tag that merge commit as `vX.Y.Z` and push only the tag.
3. Follow the Release run the same way (about 25 minutes).

If the Release run fails because of the network or GitHub, use `gh run rerun <id> --failed`. If the code must change, fix it and release the next patch version. Never move or reuse a tag.

## 5. Check what users get

1. `https://github.com/salgaard/arx-runa-releases/releases/latest/download/latest.json` shows the new version, and every `url` in it answers 200.
2. The release in `salgaard/arx-runa-releases` has installers for all three systems.
3. Use the version's part of `CHANGELOG.md` as its text, with `gh release edit --notes-file`, and keep the line that links to the changelog at the end.
4. Switch to `master` and pull.

Finish with the version, what is new, the link to the release, and anything that wasn't tested.
